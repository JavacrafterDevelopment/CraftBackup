use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackupMode {
    #[default]
    LatestRelease,
    MainBranch,
}

/// Formats the backup zip filename for `date`, e.g. `ArtCraftBackup Nov 28 2026.zip`.
pub fn zip_filename(date: NaiveDate) -> String {
    format!("ArtCraftBackup {}.zip", date.format("%b %-d %Y"))
}

/// Returns `dir / "ArtCraftBackup <Mon> <D> <YYYY>.zip"`, appending ` (2)`, ` (3)`, …
/// only if a file with that exact name already exists so previous backups are never overwritten.
pub fn unique_zip_path(dir: &Path, date: NaiveDate) -> PathBuf {
    let stem = format!("ArtCraftBackup {}", date.format("%b %-d %Y"));
    let first = dir.join(format!("{stem}.zip"));
    if !first.exists() {
        return first;
    }
    for n in 2..=999 {
        let candidate = dir.join(format!("{stem} ({n}).zip"));
        if !candidate.exists() {
            return candidate;
        }
    }
    first
}

/// Extracts a clean release version string from a GitHub tag.
///
/// Strips a redundant `<app-id>-` prefix when present (for example `artcraft-v0.41.1` -> `v0.41.1`)
/// and sanitizes characters that are invalid in folder names.
pub fn format_release_number(app_id: &str, tag: &str) -> String {
    let trimmed = tag.trim();
    let stripped = if !app_id.is_empty() {
        let prefix = format!("{app_id}-");
        if trimmed.len() > prefix.len()
            && trimmed[..prefix.len()].eq_ignore_ascii_case(&prefix)
        {
            &trimmed[prefix.len()..]
        } else {
            trimmed
        }
    } else {
        trimmed
    };
    sanitize_segment(stripped)
}

/// Computes the top-level folder name inside the backup zip for a single app.
///
/// - When [`BackupMode::LatestRelease`] is selected and a release tag is available,
///   returns `<AppName> <ReleaseNumber>` (app name first, followed by release number).
/// - When [`BackupMode::MainBranch`] is selected (or no release exists),
///   returns only `<AppName>`.
pub fn app_folder_name(
    app_name: &str,
    app_id: &str,
    mode: BackupMode,
    release_tag: Option<&str>,
) -> String {
    let clean_name = sanitize_segment(app_name);
    match mode {
        BackupMode::LatestRelease => {
            if let Some(tag) = release_tag {
                let release = format_release_number(app_id, tag);
                if !release.is_empty() {
                    return format!("{clean_name} {release}");
                }
            }
            clean_name
        }
        BackupMode::MainBranch => clean_name,
    }
}

pub fn sanitize_segment(input: &str) -> String {
    let cleaned: String = input
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    cleaned.trim().trim_end_matches('.').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zip_filename_matches_expected_date_format() {
        let d1 = NaiveDate::from_ymd_opt(2026, 11, 28).unwrap();
        assert_eq!(zip_filename(d1), "ArtCraftBackup Nov 28 2026.zip");

        let d2 = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap();
        assert_eq!(zip_filename(d2), "ArtCraftBackup Jan 5 2026.zip");
    }

    #[test]
    fn folder_name_in_latest_release_mode_has_name_first_then_version() {
        assert_eq!(
            app_folder_name(
                "PhotoCraft",
                "photocraft",
                BackupMode::LatestRelease,
                Some("v0.23.1")
            ),
            "PhotoCraft v0.23.1"
        );
        assert_eq!(
            app_folder_name(
                "ArtCraft",
                "artcraft",
                BackupMode::LatestRelease,
                Some("artcraft-v0.41.1")
            ),
            "ArtCraft v0.41.1"
        );
        assert_eq!(
            app_folder_name(
                "PhotoCraft",
                "photocraft",
                BackupMode::LatestRelease,
                None
            ),
            "PhotoCraft"
        );
    }

    #[test]
    fn folder_name_in_main_branch_mode_has_only_name() {
        assert_eq!(
            app_folder_name(
                "PhotoCraft",
                "photocraft",
                BackupMode::MainBranch,
                Some("v0.23.1")
            ),
            "PhotoCraft"
        );
        assert_eq!(
            app_folder_name("ArtCraft Launcher", "craft-launcher", BackupMode::MainBranch, None),
            "ArtCraft Launcher"
        );
    }

    #[test]
    fn unique_zip_path_deduplicates_when_file_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let date = NaiveDate::from_ymd_opt(2026, 11, 28).unwrap();
        let first = unique_zip_path(tmp.path(), date);
        assert_eq!(first.file_name().unwrap(), "ArtCraftBackup Nov 28 2026.zip");

        std::fs::write(&first, b"existing").unwrap();
        let second = unique_zip_path(tmp.path(), date);
        assert_eq!(
            second.file_name().unwrap(),
            "ArtCraftBackup Nov 28 2026 (2).zip"
        );
    }
}
