//! The service starts the tray icon (`Vigil.exe tray`, the same program file) in the owner's
//! Windows sessions: once when the service starts and at every sign-in of the owner
//! (`WTS_SESSION_LOGON`). There is no startup entry in the registry, so uninstalling the service
//! also ends the autostart. The tray allows one instance per session (named mutex), so a second
//! start is harmless. It runs as the signed-in user, not elevated, without a console.

use std::sync::Arc;
use std::time::Duration;

use crate::context::AppContext;
use crate::sys::SessionInfo;
use crate::{log_debug, log_info, log_warn};

/// `WTSSESSION_NOTIFICATION` event of a sign-in.
pub(crate) const WTS_SESSION_LOGON: u32 = 5;

/// Sessions of `owner` that can show a tray icon (have a signed-in user and are not session 0).
/// `sid_of` resolves a session's user SID.
pub(crate) fn owner_sessions(
    sessions: &[SessionInfo],
    owner: &str,
    only: Option<u32>,
    sid_of: &dyn Fn(u32) -> Option<String>,
) -> Vec<u32> {
    sessions
        .iter()
        .filter(|s| s.id != 0 && !s.user.is_empty() && only.is_none_or(|id| id == s.id))
        .filter(|s| sid_of(s.id).is_some_and(|sid| sid.eq_ignore_ascii_case(owner)))
        .map(|s| s.id)
        .collect()
}

/// Start the tray in the owner's sessions (`only`: just that session) on a short-lived thread,
/// so the SCM event thread that delivers session changes is never held up. `delay` gives Explorer a moment after a sign-in.
pub(crate) fn start_trays(ctx: &Arc<AppContext>, only: Option<u32>, delay: Duration) {
    if ctx.console_mode {
        return;
    }
    let Some(owner) = ctx.settings.get().owner_windows_sid.filter(|s| !s.trim().is_empty()) else {
        log_debug!("tray: no owner account configured; not started");
        return;
    };
    let spawned = std::thread::Builder::new().name("tray-start".into()).stack_size(128 * 1024).spawn(move || {
        std::thread::sleep(delay);
        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                log_warn!("tray: cannot find the program path: {e}");
                return;
            }
        };
        let sessions = crate::sys::session::list_sessions();
        for id in owner_sessions(&sessions, &owner, only, &crate::sys::session::session_user_sid) {
            match crate::sys::session::launch_in_session(id, &exe, &[crate::tray::TRAY_ARG]) {
                Ok(pid) => log_info!("tray: started in session {id} (pid {pid})"),
                Err(e) => log_warn!("tray: cannot start in session {id}: {e}"),
            }
        }
    });
    if let Err(e) = spawned {
        log_warn!("tray: cannot start the helper thread: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(id: u32, user: &str) -> SessionInfo {
        SessionInfo { id, user: user.into(), state: "Active".into(), ..Default::default() }
    }

    #[test]
    fn only_the_owners_sessions() {
        let sessions =
            vec![session(0, ""), session(1, "alice"), session(2, "bob"), session(3, ""), session(4, "alice")];
        let sid_of = |id: u32| match id {
            1 | 4 => Some("S-1-5-21-1-1001".to_string()),
            2 => Some("S-1-5-21-1-1002".to_string()),
            _ => None,
        };
        assert_eq!(owner_sessions(&sessions, "s-1-5-21-1-1001", None, &sid_of), vec![1, 4]);
        assert_eq!(owner_sessions(&sessions, "S-1-5-21-1-1001", Some(4), &sid_of), vec![4]);
        assert_eq!(owner_sessions(&sessions, "S-1-5-21-1-1001", Some(2), &sid_of), Vec::<u32>::new());
        assert!(owner_sessions(&sessions, "S-1-5-21-1-9999", None, &sid_of).is_empty());
    }
}
