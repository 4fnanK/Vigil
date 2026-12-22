//! Upgrade from Vigil 1.x, which used different internal names for its Windows service, program
//! and data folders, tray autostart value and program files. Setup moves such an installation
//! over to the current names before it installs this version:
//!
//! * the old service is stopped and removed, its tray icons are stopped and its tray autostart
//!   value (HKLM Run) is deleted;
//! * the old data folder — bot token (DPAPI, machine scope, so it stays readable), Telegram
//!   users, settings, saved audit policy, history — is renamed to the new data folder when that
//!   does not exist yet (a rename on the same volume keeps its protected permissions);
//! * the old program folder is deleted.
//!
//! The logon audit policy is left as it is: the saved original moves with the data folder and is
//! restored when this version is uninstalled. Only these exact names are ever touched.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::setup::files::{remove_install_dir as remove_legacy_program_dir, stop_processes_of};
use super::winsec::{self, DirTrust};
use crate::paths::DataPaths;
use crate::sys::ServiceState;

/// Service name of version 1.
pub(crate) const SERVICE_NAME: &str = "PredatorRemoteController";
/// Folder name of version 1 below Program Files and ProgramData.
pub(crate) const DIR_NAME: &str = "Predator";
/// HKLM Run value of the version-1 tray autostart.
pub(crate) const RUN_VALUE: &str = "PredatorTray";
/// Program files of version 1.
pub(crate) const SERVICE_EXE: &str = "predator-service.exe";
pub(crate) const TRAY_EXE: &str = "predator-tray.exe";
/// Icons the old PowerShell installer copied to `<program folder>\assets`.
pub(crate) const OLD_ICONS: [&str; 2] = ["predator.ico", "predator-off.ico"];
/// Operational log file name of version 1 (renamed with the data folder).
const LOG_FILE: &str = "predator.log";

const STOP_TIMEOUT: Duration = Duration::from_secs(40);

/// What is left of a version-1 installation.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Legacy {
    pub service: bool,
    pub program_dir: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub run_value: bool,
}

impl Legacy {
    pub(crate) fn is_empty(&self) -> bool {
        !self.service && self.program_dir.is_none() && self.data_dir.is_none() && !self.run_value
    }
}

/// `<base>\<DIR_NAME>` next to a current folder (`C:\Program Files\Vigil` → `C:\Program Files\…`).
fn sibling_dir(current: &Path) -> Option<PathBuf> {
    current.parent().map(|p| p.join(DIR_NAME))
}

/// Look for a version-1 installation (read-only).
pub(crate) fn detect(install_dir: &Path, data_root: &Path) -> Legacy {
    let service = !matches!(crate::sys::scm::query(SERVICE_NAME).0, ServiceState::NotInstalled);
    let registered = std::panic::catch_unwind(|| crate::sys::scm::binary_path(SERVICE_NAME)).ok().flatten();
    let program_dir = registered
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(SERVICE_EXE)))
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .or_else(|| sibling_dir(install_dir))
        .filter(|d| d.join(SERVICE_EXE).is_file() || d.join(TRAY_EXE).is_file());
    let data_dir =
        sibling_dir(data_root).filter(|d| d.join("settings.json").is_file() || d.join("token.dat").is_file());
    let run_value = winsec::get_run_value(RUN_VALUE).is_some();
    Legacy { service, program_dir, data_dir, run_value }
}

/// Move a version-1 installation over (see the module docs). `say` reports each step. Errors
/// that leave the old service in place are returned; later problems are reported and skipped.
pub(crate) fn migrate(old: &Legacy, new_data: &DataPaths, say: &mut dyn FnMut(&str)) -> Result<(), String> {
    if old.service {
        if !matches!(crate::sys::scm::query(SERVICE_NAME).0, ServiceState::Stopped | ServiceState::NotInstalled) {
            say("Stopping the old service...");
            crate::sys::scm::stop_and_wait(SERVICE_NAME, STOP_TIMEOUT)
                .map_err(|e| format!("Cannot stop the service of the earlier version: {e}"))?;
        }
        super::install::delete_service(SERVICE_NAME)
            .map_err(|e| format!("Cannot remove the service of the earlier version: {e}"))?;
        say("Removed the old service.");
    }
    if let Some(dir) = &old.program_dir {
        let (stopped, failures) = stop_processes_of(&dir.join(TRAY_EXE), TRAY_EXE);
        if stopped > 0 {
            say(&format!("Stopped {stopped} old tray icon(s)."));
        }
        for f in failures {
            say(&format!("WARNING: {f}"));
        }
    }
    match winsec::delete_run_value(RUN_VALUE) {
        Ok(true) => say("Removed the old startup entry."),
        Ok(false) => {}
        Err(e) => say(&format!("WARNING: {e}")),
    }
    if let Some(old_data) = &old.data_dir {
        move_data(old_data, new_data, say);
    }
    if let Some(dir) = &old.program_dir {
        match remove_legacy_program_dir(dir) {
            Ok(notes) => {
                say(&format!("Removed the old program folder {}.", dir.display()));
                for n in notes {
                    say(&n);
                }
            }
            Err(e) => say(&format!("WARNING: {e}")),
        }
    }
    Ok(())
}

/// Rename the old data folder to the new one (same volume: the protected ACL stays) and the log
/// files inside it. A data folder that is not trusted, or a new one that exists already, is left
/// alone (setup then works with the new folder only).
fn move_data(old: &Path, new: &DataPaths, say: &mut dyn FnMut(&str)) {
    if new.root.exists() {
        say(&format!("Keeping {} ({} exists already).", old.display(), new.root.display()));
        return;
    }
    if let DirTrust::Untrusted(why) = winsec::assess_data_dir(old, true) {
        say(&format!("WARNING: the old data folder {} is not used: {why}.", old.display()));
        return;
    }
    match std::fs::rename(old, &new.root) {
        Ok(()) => {
            rename_logs(&new.logs_dir());
            say(&format!("Moved the settings, bot token and Telegram accounts to {}.", new.root.display()));
        }
        Err(e) => say(&format!(
            "WARNING: cannot move {} to {}: {e}. The settings are not taken over.",
            old.display(),
            new.root.display()
        )),
    }
}

/// `predator.log[.N]` → `vigil.log[.N]` (best effort; old names are only cosmetic).
fn rename_logs(logs: &Path) {
    let Ok(entries) = std::fs::read_dir(logs) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(rest) = name.strip_prefix(LOG_FILE) {
            let _ = std::fs::rename(entry.path(), logs.join(format!("vigil.log{rest}")));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sibling_folders() {
        assert_eq!(
            sibling_dir(Path::new(r"C:\Program Files\Vigil")),
            Some(PathBuf::from(r"C:\Program Files").join(DIR_NAME))
        );
        assert!(Legacy::default().is_empty());
        assert!(!Legacy { run_value: true, ..Default::default() }.is_empty());
    }

    #[test]
    fn data_folder_and_logs_are_renamed() {
        let base = std::env::temp_dir().join(format!("vigil-legacy-{}", crate::util::rand::hex(4)));
        let old = base.join(DIR_NAME);
        std::fs::create_dir_all(old.join("logs")).unwrap();
        std::fs::write(old.join("settings.json"), b"{}").unwrap();
        std::fs::write(old.join("logs").join(LOG_FILE), b"x").unwrap();
        std::fs::write(old.join("logs").join(format!("{LOG_FILE}.1")), b"y").unwrap();
        let new = DataPaths::new(base.join("Vigil"));
        std::fs::rename(&old, &new.root).unwrap();
        rename_logs(&new.logs_dir());
        assert!(new.log_file().is_file());
        assert!(new.logs_dir().join("vigil.log.1").is_file());
        assert!(!new.logs_dir().join(LOG_FILE).exists());
        // An existing new folder is never replaced.
        std::fs::create_dir_all(&old).unwrap();
        let mut said = Vec::new();
        move_data(&old, &new, &mut |s| said.push(s.to_string()));
        assert!(old.exists() && said[0].starts_with("Keeping"), "{said:?}");
        std::fs::remove_dir_all(&base).ok();
    }
}
