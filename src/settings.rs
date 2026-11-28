use crate::naming::BackupMode;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Settings {
    pub output_dir: PathBuf,
    pub mode: BackupMode,
    pub include_git: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            output_dir: default_output_dir(),
            mode: BackupMode::LatestRelease,
            include_git: false,
        }
    }
}

impl Settings {
    pub fn load() -> Self {
        let path = settings_file_path();
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(mut parsed) = serde_json::from_str::<Settings>(&raw) {
                if parsed.output_dir.as_os_str().is_empty() || !parsed.output_dir.exists() {
                    parsed.output_dir = default_output_dir();
                }
                return parsed;
            }
        }
        Self::default()
    }

    pub fn save(&self) {
        let path = settings_file_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = fs::write(path, json);
        }
    }
}

pub fn default_output_dir() -> PathBuf {
    dirs::download_dir()
        .or_else(dirs::desktop_dir)
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Resolves the settings file path:
/// - On Windows: portable `data/settings.json` beside `CraftBackup.exe` (preserved across
///   Javacrafter Launcher updates), falling back to `%LOCALAPPDATA%\CraftBackup\settings.json`.
/// - On macOS: `CraftBackupData/settings.json` beside `CraftBackup.app` when launched from
///   Javacrafter Launcher (or if that folder exists), otherwise `~/Library/Application Support/CraftBackup/settings.json`.
/// - On Linux: `~/.config/craftbackup/settings.json`.
fn settings_file_path() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let data_dir = dir.join("data");
                if is_dir_usable(&data_dir) {
                    return data_dir.join("settings.json");
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(exe) = std::env::current_exe() {
            // CraftBackup.app/Contents/MacOS/CraftBackup -> parent of CraftBackup.app
            if let Some(bundle_parent) = exe
                .parent()
                .and_then(|p| p.parent())
                .and_then(|p| p.parent())
                .and_then(|p| p.parent())
            {
                let portable = bundle_parent.join("CraftBackupData");
                if portable.exists() && is_dir_usable(&portable) {
                    return portable.join("settings.json");
                }
            }
        }
    }

    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("CraftBackup")
        .join("settings.json")
}

#[cfg(any(windows, target_os = "macos"))]
fn is_dir_usable(dir: &Path) -> bool {
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".write-check");
    if fs::write(&probe, b"").is_ok() {
        let _ = fs::remove_file(&probe);
        true
    } else {
        false
    }
}

#[allow(dead_code)]
fn _keep_path_import(_: &Path) {}
