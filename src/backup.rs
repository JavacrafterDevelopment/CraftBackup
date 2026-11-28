use crate::catalog::{http_agent, http_no_redirect_agent, resolve_latest_release, CraftApp, USER_AGENT};
use crate::naming::{app_folder_name, unique_zip_path, BackupMode};
use chrono::Local;
use git2::build::{CheckoutBuilder, RepoBuilder};
use git2::{AutotagOption, FetchOptions, RemoteCallbacks};
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};
use ureq::Agent;
use walkdir::WalkDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const ZIP64_THRESHOLD_BYTES: u64 = 3_500_000_000;

#[derive(Clone, Debug)]
pub struct BackupOptions {
    pub mode: BackupMode,
    pub include_git: bool,
    pub output_dir: PathBuf,
}

#[derive(Clone, Debug)]
pub enum BackupEvent {
    Started {
        target_path: PathBuf,
        total: usize,
    },
    AppStarted {
        repo: String,
        folder_name: String,
        index: usize,
        total: usize,
    },
    AppProgress {
        repo: String,
        detail: String,
    },
    AppFinished {
        repo: String,
        files_written: usize,
        note: Option<String>,
    },
    AppFailed {
        repo: String,
        error: String,
    },
    Finished {
        zip_path: PathBuf,
        zip_size_bytes: u64,
        succeeded: usize,
        failed: usize,
    },
    Cancelled,
    FatalError(String),
}

pub fn run_backup<F>(
    apps: Vec<CraftApp>,
    options: BackupOptions,
    cancel: Arc<AtomicBool>,
    tx: Sender<BackupEvent>,
    notify_ui: F,
) where
    F: Fn() + Send + Sync + 'static,
{
    let send = |ev: BackupEvent| {
        let _ = tx.send(ev);
        notify_ui();
    };

    if apps.is_empty() {
        send(BackupEvent::FatalError("No apps selected to back up.".into()));
        return;
    }

    if let Err(err) = fs::create_dir_all(&options.output_dir) {
        send(BackupEvent::FatalError(format!(
            "Could not create output folder '{}': {err}",
            options.output_dir.display()
        )));
        return;
    }

    let today = Local::now().date_naive();
    let target_path = unique_zip_path(&options.output_dir, today);
    let tmp_zip_path = target_path.with_extension("zip.tmp");

    let file = match File::create(&tmp_zip_path) {
        Ok(f) => f,
        Err(err) => {
            send(BackupEvent::FatalError(format!(
                "Could not create archive file '{}': {err}",
                tmp_zip_path.display()
            )));
            return;
        }
    };

    let total = apps.len();
    send(BackupEvent::Started {
        target_path: target_path.clone(),
        total,
    });

    let download_agent: Agent = Agent::config_builder()
        .tls_config(crate::catalog::tls_config())
        .timeout_global(Some(Duration::from_secs(600)))
        .user_agent(USER_AGENT)
        .build()
        .into();
    let api_agent = http_agent();
    let no_redir = http_no_redirect_agent();

    let mut writer = ZipWriter::new(BufWriter::new(file));
    let mut succeeded = 0usize;
    let mut failed = 0usize;

    for (index, app) in apps.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            drop(writer);
            let _ = fs::remove_file(&tmp_zip_path);
            send(BackupEvent::Cancelled);
            return;
        }

        let mut note: Option<String> = None;
        let effective_tag = match options.mode {
            BackupMode::LatestRelease => {
                let tag = app
                    .latest_release
                    .clone()
                    .or_else(|| resolve_latest_release(&no_redir, &api_agent, &app.repo));
                if tag.is_none() {
                    note = Some("No release found — backed up main branch".into());
                }
                tag
            }
            BackupMode::MainBranch => None,
        };

        let folder_name = app_folder_name(
            &app.name,
            &app.id,
            options.mode,
            effective_tag.as_deref(),
        );

        send(BackupEvent::AppStarted {
            repo: app.repo.clone(),
            folder_name: folder_name.clone(),
            index,
            total,
        });

        let result = if options.include_git {
            backup_app_with_git(
                &mut writer,
                app,
                effective_tag.as_deref(),
                &folder_name,
                &cancel,
                |detail| {
                    send(BackupEvent::AppProgress {
                        repo: app.repo.clone(),
                        detail,
                    });
                },
            )
        } else {
            backup_app_archive(
                &mut writer,
                &download_agent,
                app,
                effective_tag.as_deref(),
                &folder_name,
                &cancel,
                |detail| {
                    send(BackupEvent::AppProgress {
                        repo: app.repo.clone(),
                        detail,
                    });
                },
            )
        };

        match result {
            Ok(files_written) => {
                succeeded += 1;
                send(BackupEvent::AppFinished {
                    repo: app.repo.clone(),
                    files_written,
                    note,
                });
            }
            Err(BackupError::Cancelled) => {
                drop(writer);
                let _ = fs::remove_file(&tmp_zip_path);
                send(BackupEvent::Cancelled);
                return;
            }
            Err(BackupError::Message(msg)) => {
                failed += 1;
                send(BackupEvent::AppFailed {
                    repo: app.repo.clone(),
                    error: msg,
                });
            }
        }
    }

    if succeeded == 0 {
        drop(writer);
        let _ = fs::remove_file(&tmp_zip_path);
        send(BackupEvent::FatalError(
            "Every app failed to back up. Check your internet connection and try again.".into(),
        ));
        return;
    }

    match writer.finish() {
        Ok(mut buf_writer) => {
            if let Err(err) = buf_writer.flush() {
                let _ = fs::remove_file(&tmp_zip_path);
                send(BackupEvent::FatalError(format!(
                    "Failed to flush zip file: {err}"
                )));
                return;
            }
            drop(buf_writer);
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp_zip_path);
            send(BackupEvent::FatalError(format!(
                "Failed to finalize zip file: {err}"
            )));
            return;
        }
    }

    if let Err(err) = fs::rename(&tmp_zip_path, &target_path) {
        let _ = fs::remove_file(&tmp_zip_path);
        send(BackupEvent::FatalError(format!(
            "Failed to save final archive '{}': {err}",
            target_path.display()
        )));
        return;
    }

    let zip_size_bytes = fs::metadata(&target_path).map(|m| m.len()).unwrap_or(0);
    send(BackupEvent::Finished {
        zip_path: target_path,
        zip_size_bytes,
        succeeded,
        failed,
    });
}

#[derive(Debug)]
enum BackupError {
    Cancelled,
    Message(String),
}

fn backup_app_archive<W: Write + io::Seek, F: Fn(String)>(
    writer: &mut ZipWriter<W>,
    agent: &Agent,
    app: &CraftApp,
    tag: Option<&str>,
    folder_name: &str,
    cancel: &Arc<AtomicBool>,
    progress: F,
) -> Result<usize, BackupError> {
    let tmp_dir = tempfile::tempdir().map_err(|e| BackupError::Message(e.to_string()))?;
    let tmp_zip = tmp_dir.path().join("source.zip");

    let primary_url = app.archive_zip_url(tag);
    let label = tag.unwrap_or(&app.default_branch);
    progress(format!("Downloading {label}..."));

    let download_result = download_to_file(agent, &primary_url, &tmp_zip, cancel, |bytes| {
        progress(format!(
            "Downloading {label} ({})...",
            format_bytes(bytes)
        ));
    });

    if let Err(err) = download_result {
        match err {
            BackupError::Cancelled => return Err(BackupError::Cancelled),
            BackupError::Message(_) if tag.is_none() => {
                // Fall back to GitHub's HEAD.zip if default branch name changed.
                let fallback_url = format!("https://github.com/{}/archive/HEAD.zip", app.repo);
                progress("Downloading default branch...".into());
                download_to_file(agent, &fallback_url, &tmp_zip, cancel, |bytes| {
                    progress(format!("Downloading ({})...", format_bytes(bytes)));
                })?;
            }
            BackupError::Message(m) => return Err(BackupError::Message(m)),
        }
    }

    progress("Packing into zip...".into());
    repack_github_zip(&tmp_zip, writer, folder_name, cancel)
}

fn download_to_file<F: Fn(u64)>(
    agent: &Agent,
    url: &str,
    dest: &Path,
    cancel: &Arc<AtomicBool>,
    progress: F,
) -> Result<(), BackupError> {
    let mut resp = agent
        .get(url)
        .call()
        .map_err(|e| BackupError::Message(format!("Download failed: {e}")))?;

    let mut reader = resp.body_mut().as_reader();
    let mut out = File::create(dest)
        .map_err(|e| BackupError::Message(format!("Could not create temp file: {e}")))?;

    let mut buf = vec![0u8; 128 * 1024];
    let mut total = 0u64;
    let mut last_report = Instant::now();

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(BackupError::Cancelled);
        }
        let n = reader
            .read(&mut buf)
            .map_err(|e| BackupError::Message(format!("Read error: {e}")))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])
            .map_err(|e| BackupError::Message(format!("Write error: {e}")))?;
        total += n as u64;
        if last_report.elapsed() >= Duration::from_millis(120) {
            progress(total);
            last_report = Instant::now();
        }
    }
    out.flush()
        .map_err(|e| BackupError::Message(format!("Flush error: {e}")))?;
    progress(total);
    Ok(())
}

/// Copies all files from a GitHub archive `.zip` into `writer`, stripping GitHub's auto-generated
/// root folder (`repo-ref/`) and placing everything under `{folder_name}/`.
fn repack_github_zip<W: Write + io::Seek>(
    source_zip_path: &Path,
    writer: &mut ZipWriter<W>,
    folder_name: &str,
    cancel: &Arc<AtomicBool>,
) -> Result<usize, BackupError> {
    let src_file = File::open(source_zip_path)
        .map_err(|e| BackupError::Message(format!("Failed to open downloaded zip: {e}")))?;
    let mut archive = ZipArchive::new(src_file)
        .map_err(|e| BackupError::Message(format!("Invalid zip from GitHub: {e}")))?;

    let mut files_written = 0usize;
    let mut buf = vec![0u8; 64 * 1024];

    for i in 0..archive.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err(BackupError::Cancelled);
        }

        let mut entry = archive
            .by_index(i)
            .map_err(|e| BackupError::Message(format!("Zip entry error: {e}")))?;

        let raw_name = entry.name().replace('\\', "/");
        let Some(rel_path) = strip_first_component(&raw_name) else {
            continue;
        };
        if rel_path.is_empty() {
            continue;
        }

        let target_name = format!("{folder_name}/{rel_path}");
        let mut opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .large_file(entry.size() >= ZIP64_THRESHOLD_BYTES);

        if let Some(mode) = entry.unix_mode() {
            opts = opts.unix_permissions(mode);
        }
        if let Some(dt) = entry.last_modified() {
            opts = opts.last_modified_time(dt);
        }

        if entry.is_dir() || target_name.ends_with('/') {
            let dir_name = if target_name.ends_with('/') {
                target_name
            } else {
                format!("{target_name}/")
            };
            writer
                .add_directory(dir_name, opts)
                .map_err(|e| BackupError::Message(format!("Zip write error: {e}")))?;
        } else {
            writer
                .start_file(target_name, opts)
                .map_err(|e| BackupError::Message(format!("Zip write error: {e}")))?;
            loop {
                let n = entry
                    .read(&mut buf)
                    .map_err(|e| BackupError::Message(format!("Zip read error: {e}")))?;
                if n == 0 {
                    break;
                }
                writer
                    .write_all(&buf[..n])
                    .map_err(|e| BackupError::Message(format!("Zip write error: {e}")))?;
            }
            files_written += 1;
        }
    }

    Ok(files_written)
}

fn backup_app_with_git<W: Write + io::Seek, F: Fn(String)>(
    writer: &mut ZipWriter<W>,
    app: &CraftApp,
    tag: Option<&str>,
    folder_name: &str,
    cancel: &Arc<AtomicBool>,
    progress: F,
) -> Result<usize, BackupError> {
    let tmp_dir = tempfile::tempdir().map_err(|e| BackupError::Message(e.to_string()))?;
    let clone_path = tmp_dir.path().join("repo");

    progress("Cloning git repository...".into());

    let cancel_clone = Arc::clone(cancel);
    let last_report = std::cell::RefCell::new(Instant::now() - Duration::from_secs(1));

    let mut callbacks = RemoteCallbacks::new();
    callbacks.transfer_progress(|stats| {
        if cancel_clone.load(Ordering::Relaxed) {
            return false;
        }
        let mut last = last_report.borrow_mut();
        if last.elapsed() >= Duration::from_millis(150) {
            let total = stats.total_objects();
            let recv = stats.received_objects();
            let bytes = stats.received_bytes() as u64;
            if let Some(pct) = (recv * 100).checked_div(total) {
                progress(format!(
                    "Cloning ({pct}% · {} · {recv}/{total} objects)...",
                    format_bytes(bytes)
                ));
            } else {
                progress(format!("Cloning ({})...", format_bytes(bytes)));
            }
            *last = Instant::now();
        }
        true
    });

    let mut fetch_opts = FetchOptions::new();
    fetch_opts.remote_callbacks(callbacks);
    fetch_opts.download_tags(AutotagOption::All);

    let mut builder = RepoBuilder::new();
    builder.fetch_options(fetch_opts);

    let clone_url = app.clone_url();
    let repo = match builder.clone(&clone_url, &clone_path) {
        Ok(r) => r,
        Err(err) => {
            remove_dir_all_force(&clone_path);
            if cancel.load(Ordering::Relaxed) {
                return Err(BackupError::Cancelled);
            }
            return Err(BackupError::Message(format!("Git clone failed: {err}")));
        }
    };

    if cancel.load(Ordering::Relaxed) {
        drop(repo);
        remove_dir_all_force(&clone_path);
        return Err(BackupError::Cancelled);
    }

    if let Some(tag_name) = tag {
        progress(format!("Checking out {tag_name}..."));
        let ref_spec = format!("refs/tags/{tag_name}");
        let obj = repo
            .revparse_single(&ref_spec)
            .or_else(|_| repo.revparse_single(tag_name))
            .map_err(|e| {
                BackupError::Message(format!("Could not find release tag '{tag_name}': {e}"))
            })?;
        let commit = obj
            .peel_to_commit()
            .map_err(|e| BackupError::Message(format!("Tag '{tag_name}' has no commit: {e}")))?;

        let mut co = CheckoutBuilder::new();
        co.force();
        repo.checkout_tree(commit.as_object(), Some(&mut co))
            .map_err(|e| {
                BackupError::Message(format!("Checkout of '{tag_name}' failed: {e}"))
            })?;
        repo.set_head_detached(commit.id())
            .map_err(|e| BackupError::Message(format!("Failed to set HEAD to '{tag_name}': {e}")))?;
    }

    drop(repo);

    progress("Packing source & .git into zip...".into());
    let pack_result = pack_directory_to_zip(&clone_path, writer, folder_name, cancel, |count| {
        progress(format!("Packing ({count} files)..."));
    });

    remove_dir_all_force(&clone_path);
    pack_result
}

/// Walks `source_dir` (including `.git/` and all hidden files) and writes every entry into
/// `writer` under `{folder_name}/...`.
fn pack_directory_to_zip<W: Write + io::Seek, F: Fn(usize)>(
    source_dir: &Path,
    writer: &mut ZipWriter<W>,
    folder_name: &str,
    cancel: &Arc<AtomicBool>,
    progress: F,
) -> Result<usize, BackupError> {
    let mut files_written = 0usize;
    let mut buf = vec![0u8; 64 * 1024];
    let mut last_report = Instant::now();

    for entry_res in WalkDir::new(source_dir).follow_links(false) {
        if cancel.load(Ordering::Relaxed) {
            return Err(BackupError::Cancelled);
        }

        let entry = entry_res
            .map_err(|e| BackupError::Message(format!("Directory walk error: {e}")))?;
        let path = entry.path();
        if path == source_dir {
            continue;
        }

        let rel = path
            .strip_prefix(source_dir)
            .map_err(|e| BackupError::Message(e.to_string()))?;
        let rel_str = path_to_zip_slashes(rel);
        if rel_str.is_empty() {
            continue;
        }

        let zip_entry_name = format!("{folder_name}/{rel_str}");
        let file_type = entry.file_type();

        if file_type.is_symlink() {
            let link_target = fs::read_link(path)
                .map_err(|e| BackupError::Message(format!("Symlink read error: {e}")))?;
            let target_str = link_target.to_string_lossy().replace('\\', "/");
            writer
                .add_symlink(&zip_entry_name, &target_str, SimpleFileOptions::default())
                .map_err(|e| BackupError::Message(format!("Zip symlink error: {e}")))?;
            files_written += 1;
            continue;
        }

        if file_type.is_dir() {
            let dir_name = format!("{zip_entry_name}/");
            writer
                .add_directory(dir_name, SimpleFileOptions::default())
                .map_err(|e| BackupError::Message(format!("Zip dir error: {e}")))?;
            continue;
        }

        if file_type.is_file() {
            let meta = entry
                .metadata()
                .map_err(|e| BackupError::Message(format!("Metadata error: {e}")))?;

            let mut opts = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .large_file(meta.len() >= ZIP64_THRESHOLD_BYTES);

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                opts = opts.unix_permissions(meta.permissions().mode());
            }

            writer
                .start_file(&zip_entry_name, opts)
                .map_err(|e| BackupError::Message(format!("Zip write error: {e}")))?;

            let mut f = File::open(path)
                .map_err(|e| BackupError::Message(format!("Could not read '{}': {e}", path.display())))?;
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err(BackupError::Cancelled);
                }
                let n = f
                    .read(&mut buf)
                    .map_err(|e| BackupError::Message(format!("Read error: {e}")))?;
                if n == 0 {
                    break;
                }
                writer
                    .write_all(&buf[..n])
                    .map_err(|e| BackupError::Message(format!("Zip write error: {e}")))?;
            }

            files_written += 1;
            if last_report.elapsed() >= Duration::from_millis(150) {
                progress(files_written);
                last_report = Instant::now();
            }
        }
    }

    Ok(files_written)
}

fn strip_first_component(path: &str) -> Option<&str> {
    let trimmed = path.trim_start_matches('/');
    let (_, rest) = trimmed.split_once('/')?;
    Some(rest)
}

fn path_to_zip_slashes(rel: &Path) -> String {
    rel.components()
        .filter_map(|c| match c {
            std::path::Component::Normal(os) => Some(os.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Removes a directory tree even when `.git/objects/pack/*` files are marked read-only on Windows.
fn remove_dir_all_force(dir: &Path) {
    if !dir.exists() {
        return;
    }
    if fs::remove_dir_all(dir).is_ok() {
        return;
    }
    for entry in WalkDir::new(dir).contents_first(true).into_iter().flatten() {
        if let Ok(meta) = entry.metadata() {
            let mut perms = meta.permissions();
            if perms.readonly() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    perms.set_mode(perms.mode() | 0o200);
                }
                #[cfg(not(unix))]
                {
                    perms.set_readonly(false);
                }
                let _ = fs::set_permissions(entry.path(), perms);
            }
        }
    }
    let _ = fs::remove_dir_all(dir);
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn repacks_github_archive_under_app_folder_name() {
        // Build a synthetic GitHub-style zip with top-level "photocraft-0.23.1/" folder.
        let tmp = tempfile::tempdir().unwrap();
        let src_path = tmp.path().join("gh.zip");
        {
            let f = File::create(&src_path).unwrap();
            let mut zw = ZipWriter::new(f);
            let opts = SimpleFileOptions::default();
            zw.add_directory("photocraft-0.23.1/", opts).unwrap();
            zw.add_directory("photocraft-0.23.1/src/", opts).unwrap();
            zw.start_file("photocraft-0.23.1/Cargo.toml", opts).unwrap();
            zw.write_all(b"[package]\nname = \"photocraft\"\n").unwrap();
            zw.start_file("photocraft-0.23.1/src/main.rs", opts).unwrap();
            zw.write_all(b"fn main() {}\n").unwrap();
            zw.finish().unwrap();
        }

        let mut out_buf = Cursor::new(Vec::new());
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut master = ZipWriter::new(&mut out_buf);
            let count = repack_github_zip(&src_path, &mut master, "PhotoCraft v0.23.1", &cancel)
                .expect("repack succeeded");
            assert_eq!(count, 2);
            master.finish().unwrap();
        }

        out_buf.set_position(0);
        let mut reader = ZipArchive::new(out_buf).unwrap();
        let mut names: Vec<String> = (0..reader.len())
            .map(|i| reader.by_index(i).unwrap().name().to_string())
            .collect();
        names.sort();
        assert!(names.contains(&"PhotoCraft v0.23.1/Cargo.toml".to_string()));
        assert!(names.contains(&"PhotoCraft v0.23.1/src/main.rs".to_string()));
    }

    #[test]
    fn packs_directory_including_git_metadata() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        fs::create_dir_all(repo_dir.join(".git/refs/heads")).unwrap();
        fs::write(repo_dir.join(".git/HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(repo_dir.join("README.md"), b"# Craft\n").unwrap();

        let mut out_buf = Cursor::new(Vec::new());
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut master = ZipWriter::new(&mut out_buf);
            let count =
                pack_directory_to_zip(&repo_dir, &mut master, "PhotoCraft", &cancel, |_| {})
                    .expect("pack succeeded");
            assert_eq!(count, 2);
            master.finish().unwrap();
        }

        out_buf.set_position(0);
        let mut reader = ZipArchive::new(out_buf).unwrap();
        let mut names: Vec<String> = (0..reader.len())
            .map(|i| reader.by_index(i).unwrap().name().to_string())
            .collect();
        names.sort();
        assert!(names.contains(&"PhotoCraft/.git/HEAD".to_string()));
        assert!(names.contains(&"PhotoCraft/README.md".to_string()));
    }

    #[test]
    #[ignore = "hits live getartcraft.com and github.com"]
    fn live_end_to_end_catalog_and_backup_both_modes() {
        let loaded = crate::catalog::fetch_artcraft_apps();
        println!(
            "Loaded {} apps ({}): {:?}",
            loaded.apps.len(),
            loaded.source_note,
            loaded
                .apps
                .iter()
                .map(|a| (&a.name, &a.latest_release))
                .collect::<Vec<_>>()
        );
        assert!(loaded.apps.len() >= 18);

        let launcher = loaded
            .apps
            .iter()
            .find(|a| a.repo == "storytold/craft-launcher")
            .expect("ArtCraft Launcher present")
            .clone();
        assert!(launcher.latest_release.is_some());

        // 1. Latest release, source archive only
        let tmp1 = tempfile::tempdir().unwrap();
        let (tx1, rx1) = std::sync::mpsc::channel();
        run_backup(
            vec![launcher.clone()],
            BackupOptions {
                mode: BackupMode::LatestRelease,
                include_git: false,
                output_dir: tmp1.path().to_path_buf(),
            },
            Arc::new(AtomicBool::new(false)),
            tx1,
            || {},
        );
        let events1: Vec<_> = rx1.try_iter().collect();
        let zip1 = events1
            .iter()
            .find_map(|e| match e {
                BackupEvent::Finished {
                    zip_path,
                    succeeded,
                    failed,
                    ..
                } => {
                    assert_eq!(*succeeded, 1);
                    assert_eq!(*failed, 0);
                    Some(zip_path.clone())
                }
                _ => None,
            })
            .expect("LatestRelease backup finished");

        let expected_prefix = format!(
            "ArtCraft Launcher {}/",
            launcher.latest_release.as_deref().unwrap()
        );
        let mut z1 = ZipArchive::new(File::open(&zip1).unwrap()).unwrap();
        assert!(z1.by_name(&format!("{expected_prefix}Cargo.toml")).is_ok());

        // 2. Main branch WITH git history via embedded libgit2
        let tmp2 = tempfile::tempdir().unwrap();
        let (tx2, rx2) = std::sync::mpsc::channel();
        run_backup(
            vec![launcher],
            BackupOptions {
                mode: BackupMode::MainBranch,
                include_git: true,
                output_dir: tmp2.path().to_path_buf(),
            },
            Arc::new(AtomicBool::new(false)),
            tx2,
            || {},
        );
        let events2: Vec<_> = rx2.try_iter().collect();
        let zip2 = events2
            .iter()
            .find_map(|e| match e {
                BackupEvent::Finished {
                    zip_path,
                    succeeded,
                    failed,
                    ..
                } => {
                    assert_eq!(*succeeded, 1);
                    assert_eq!(*failed, 0);
                    Some(zip_path.clone())
                }
                _ => None,
            })
            .expect("MainBranch + git backup finished");

        let mut z2 = ZipArchive::new(File::open(&zip2).unwrap()).unwrap();
        assert!(z2.by_name("ArtCraft Launcher/Cargo.toml").is_ok());
        assert!(z2.by_name("ArtCraft Launcher/.git/HEAD").is_ok());
    }
}
