//! Notification-area (system tray) icon of `Vigil.exe`. Talks to the service only via
//! [`crate::ipc`]. Also hosts the `--lock` session helper (LockWorkStation in the user's session).
//!
//! * `Vigil.exe --lock` → `LockWorkStation()`; exit code 0 or the Win32 error. No window, no
//!   mutex, nothing else (launched by the service inside the user's session).
//! * `Vigil.exe tray` → one tray icon per session (named mutex), hidden window, context menu,
//!   status refresh on menu open / after actions / when the Vigil or `Tailscale` service
//!   changes state (`NotifyServiceStatusChangeW`, no polling) / every 5 minutes for the details
//!   the SCM does not report (every 60 s while the service cannot be watched, does not answer or
//!   reports Telegram as offline, e.g. right after a start or while the network is down).
//!   A refresh = SCM queries of both services + IPC Status; it never spawns tailscale.exe. Exits
//!   silently when the service says this user is not the owner. The IME is disabled for the
//!   process (no text input), so the Text Services Framework is never loaded.
//!
//! The service starts the tray in the owner's session as that user (not elevated) and without a
//! console (`DETACHED_PROCESS`); a tray started from a terminal detaches from it at once.
//!
//! [`model`] holds the pure, unit-tested logic; `ui` and `watch` the Win32 plumbing.

pub mod model;
mod ui;
mod watch;

use std::ffi::OsStr;

use windows_sys::Win32::System::Console::FreeConsole;
use windows_sys::Win32::System::Shutdown::LockWorkStation;

use crate::util::win::last_error;

/// The argument that starts the tray icon.
pub const TRAY_ARG: &str = "tray";

/// `Vigil.exe tray` (case-insensitive; nothing else may follow).
pub fn is_tray_invocation<S: AsRef<OsStr>>(args: &[S]) -> bool {
    args.len() == 1 && args[0].as_ref().to_str().is_some_and(|a| a.eq_ignore_ascii_case(TRAY_ARG))
}

/// Entry point of the tray icon. Returns the process exit code.
pub fn main_entry() -> i32 {
    // No console: started detached by the service; a terminal it was started from is released.
    // SAFETY: plain call; failing (no console attached) is fine.
    unsafe { FreeConsole() };
    // A panic outside the window procedure (which has its own guard) must not abort with a
    // console-less crash dialog: report a failure exit code instead.
    std::panic::catch_unwind(ui::run).unwrap_or(1)
}

/// Session helper: lock this session's workstation and report the result as the exit code.
pub fn lock_main() -> i32 {
    // SAFETY: no arguments; documented to work only for processes on the interactive desktop,
    // which is where the service launches us (failure is reported via GetLastError).
    let ok = unsafe { LockWorkStation() } != 0;
    let err = if ok { 0 } else { last_error() };
    model::lock_exit_code(ok, err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_invocation() {
        assert!(is_tray_invocation(&["tray"]));
        assert!(is_tray_invocation(&["TRAY"]));
        assert!(!is_tray_invocation::<&str>(&[]));
        assert!(!is_tray_invocation(&["tray", "x"]));
        assert!(!is_tray_invocation(&["status"]));
    }
}
