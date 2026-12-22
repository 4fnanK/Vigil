//! Interactive setup of the single-file release: what runs when `Vigil.exe`
//! is started without arguments outside the Service Control Manager (double-click), or with
//! `setup`.
//!
//! * Not elevated → relaunch elevated (UAC, `runas`) with `setup --invoking-sid <SID>`. A window
//!   of its own (double-click) is hidden first and closes as soon as the elevated window is up;
//!   started from a terminal, it waits and passes the exit code on.
//! * Elevated, service not installed → the wizard (`wizard.rs`): Tailscale check, takeover of an
//!   earlier version, bot token (getMe), pairing of the first Telegram account as Admin, program
//!   file (SHA-256 verified), service registration, start (the service starts the tray icon).
//! * Elevated, installed → the management menu (`menu.rs`).
//! * `--yes` (+ `--token-file`, `--telegram-id`) → the same without any question.
//! * `uninstall-app` (Installed apps, tray menu) → elevate the same way, confirm, remove all.
//!
//! The dialogs only talk to [`io::Io`] and the `WizardEnv` / `MenuEnv` traits; `actions.rs`
//! implements those against the real machine.

mod actions;
mod desktop;
mod elevate;
pub(crate) mod files;
mod io;
mod menu;
/// SHA-256 of the program file (verifies the installed copy).
mod sha256;
mod style;
mod tailscale;
mod wizard;

pub(crate) use super::cli::{SetupOptions, UninstallAppOptions};
use std::path::Path;

use super::commands::{self, DataCtx, reject_custom_data_dir, service_state};
use super::winsec;
use crate::sys::ServiceState;
use io::Io;

/// Lifetime of a pairing code shown by setup (and the tray).
pub(crate) const PAIR_TTL_SECS: u64 = 600;

/// Entry point for `setup` and for a start without arguments outside the SCM. Returns the
/// process exit code. The window waits for Enter at the end when it belongs to this process
/// only (it would close at once otherwise) — never with `--yes`.
pub(crate) fn run(data: &DataCtx, opts: &SetupOptions) -> i32 {
    run_console("Vigil Setup", opts.yes, |con| run_inner(con, data, opts))
}

/// Entry point for `uninstall-app`. Returns the process exit code.
pub(crate) fn run_uninstall_app(data: &DataCtx, opts: &UninstallAppOptions) -> i32 {
    run_console("Uninstall Vigil", opts.yes, |con| uninstall_inner(con, data, opts))
}

/// Run a console dialog: styled console, panics reported, "Press Enter" at the end when the
/// window belongs to this process only (it would close at once otherwise) — never with `--yes`.
fn run_console(title: &str, yes: bool, f: impl FnOnce(&mut dyn Io) -> (i32, bool)) -> i32 {
    style::init_console(title);
    let mut con = io::ConsoleIo;
    let console_ours = elevate::console_is_ours();
    let (code, wants_pause) = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut con))) {
        Ok(r) => r,
        Err(_) => {
            con.say(&style::fail("Stopped because of an internal error."));
            (1, true)
        }
    };
    if wants_pause && console_ours && !yes {
        io::pause(&mut con);
    }
    code
}

/// `(exit code, whether the last screen should wait for Enter)`.
fn run_inner(io: &mut dyn Io, data: &DataCtx, opts: &SetupOptions) -> (i32, bool) {
    if let Err(e) = reject_custom_data_dir(data, "setup") {
        io.say(&style::fail(&e));
        return (2, true);
    }
    if !commands::is_elevated() {
        let sid = winsec::current_process_facts().map(|f| f.sid);
        let cwd = std::env::current_dir().unwrap_or_default();
        return relaunch(io, &elevate::elevated_args(opts, sid.as_deref(), &cwd), opts.yes);
    }
    let my_sid = winsec::current_process_facts().map(|f| f.sid);
    let invoking_sid = match resolve_invoking_sid(opts.invoking_sid.as_deref(), my_sid.as_deref()) {
        Ok(s) => s,
        Err(e) => {
            io.say(&style::fail(&e));
            return (2, true);
        }
    };
    let token = match &opts.token_file {
        Some(f) => match super::runtime::read_plain_token(f) {
            Ok(t) => Some(t),
            Err(e) => {
                io.say(&style::fail(&e));
                return (1, true);
            }
        },
        None => None,
    };

    let installed = !matches!(service_state().0, ServiceState::NotInstalled);
    if installed {
        let dir = files::installed_dir().unwrap_or_else(files::default_install_dir);
        let mut machine = actions::Machine::new(data, dir, invoking_sid, my_sid);
        if opts.yes {
            return match menu::run_unattended(io, &mut machine, token, opts.telegram_id) {
                Ok(()) => (0, false),
                Err(e) => {
                    io.say(&style::fail(&e));
                    (1, false)
                }
            };
        }
        if token.is_some() || opts.telegram_id.is_some() {
            io.say(&style::note("--token-file and --telegram-id are applied only with --yes; use the menu below."));
        }
        return match menu::run_menu(io, &mut machine) {
            menu::MenuExit::Exit => (0, false),
            menu::MenuExit::Uninstalled => (0, true),
        };
    }

    let mut machine = actions::Machine::new(data, files::default_install_dir(), invoking_sid, my_sid);
    let wopts = wizard::WizardOptions { token, telegram_id: opts.telegram_id, yes: opts.yes };
    match wizard::run_wizard(io, &mut machine, wopts) {
        Ok(wizard::WizardEnd::Done { ok }) => (if ok { 0 } else { 1 }, true),
        Ok(wizard::WizardEnd::Cancelled) => {
            io.say("");
            io.say(&style::note("Setup was cancelled. Start Vigil.exe again to continue."));
            (1, true)
        }
        Err(e) => {
            io.say("");
            io.say(&style::fail(&e));
            io.say(&style::note("Nothing was rolled back: fix the problem and start Vigil.exe again to continue."));
            (1, true)
        }
    }
}

/// `uninstall-app`: elevate, confirm, remove everything (also a half-removed installation and
/// what an earlier version left behind).
fn uninstall_inner(io: &mut dyn Io, data: &DataCtx, opts: &UninstallAppOptions) -> (i32, bool) {
    if let Err(e) = reject_custom_data_dir(data, "uninstall-app") {
        io.say(&style::fail(&e));
        return (2, true);
    }
    if !commands::is_elevated() {
        return relaunch(io, &elevate::uninstall_args(opts), opts.yes);
    }
    io.say(&style::banner("Uninstall", "Removes Vigil from this PC"));
    let dir = files::installed_dir()
        .or_else(|| std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)))
        .filter(|d| d.join(crate::paths::SERVICE_EXE).is_file())
        .unwrap_or_else(files::default_install_dir);
    let installed =
        !matches!(service_state().0, ServiceState::NotInstalled) || dir.join(crate::paths::SERVICE_EXE).is_file();
    let earlier = super::legacy::detect(&dir, &data.paths.root);
    if !installed && earlier.is_empty() {
        io.say("");
        io.say(&style::done("Vigil is not installed on this PC."));
        let _ = winsec::delete_uninstall_entry(crate::paths::UNINSTALL_KEY);
        return (0, true);
    }
    let purge = if opts.yes { Some(true) } else { menu::confirm_uninstall(io) };
    let Some(purge) = purge else {
        io.say(&style::note("Nothing was removed."));
        return (1, true);
    };
    if !earlier.is_empty() {
        // Its service, startup entry and program folder go; its data joins the current folder.
        let mut say = |line: &str| io.say(&style::note(line));
        if let Err(e) = super::legacy::migrate(&earlier, &data.paths, &mut say) {
            io.say(&style::warn(&e));
        }
    }
    let my_sid = winsec::current_process_facts().map(|f| f.sid);
    let mut machine = actions::Machine::new(data, dir, None, my_sid);
    match menu::finish_uninstall(io, &mut machine, purge) {
        Ok(_) => (0, true),
        Err(e) => {
            io.say(&style::fail(&e));
            (1, true)
        }
    }
}

/// The tray owner: the SID given by the non-elevated parent (validated), else this process's
/// account. LocalSystem is never an owner.
fn resolve_invoking_sid(given: Option<&str>, mine: Option<&str>) -> Result<Option<String>, String> {
    match given {
        Some(s) => match winsec::canonical_sid(s) {
            Some(c) if c != "S-1-5-18" => Ok(Some(c)),
            _ => Err(format!("--invoking-sid '{s}' is not a valid user SID")),
        },
        None => Ok(mine.filter(|s| *s != "S-1-5-18").map(str::to_string)),
    }
}

/// Not elevated: ask Windows for administrator rights by starting the elevated copy with `args`.
/// A console window of our own is hidden first (the elevated copy opens its own window) and we
/// leave as soon as it runs; it only comes back when the prompt is declined. From a terminal or
/// with `--yes` (scripts) the elevated copy is waited for and its exit code passed on.
fn relaunch(io: &mut dyn Io, args: &[String], yes: bool) -> (i32, bool) {
    let detach = elevate::console_is_ours() && !yes;
    if detach {
        elevate::show_console(false);
    } else {
        io.say(&style::note(
            "Administrator rights are needed: confirm the Windows prompt. It continues in a new window.",
        ));
    }
    let result = elevate::relaunch_elevated(args, !detach);
    if detach && !matches!(result, Ok(elevate::Relaunch::Started)) {
        elevate::show_console(true);
        io.say(&style::banner("Setup", "Sign-in alerts and remote control of this PC through Telegram"));
    }
    match result {
        Ok(elevate::Relaunch::Started) => (0, false),
        Ok(elevate::Relaunch::Exited(code)) => {
            if code != 0 {
                io.say(&style::note(&format!("The administrator window ended with exit code {code}.")));
            }
            (code as i32, false)
        }
        Ok(elevate::Relaunch::Declined) => {
            io.say("");
            io.say(&style::warn("Administrator rights were not granted, so nothing was changed."));
            io.say(&style::note("Start Vigil.exe again and choose Yes in the Windows prompt."));
            (1, true)
        }
        Err(e) => {
            io.say(&style::fail(&e));
            (1, true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invoking_sid() {
        assert_eq!(
            resolve_invoking_sid(Some("s-1-5-21-1-2-3-1001"), Some("S-1-5-21-9-9-9-500")).unwrap().as_deref(),
            Some("S-1-5-21-1-2-3-1001")
        );
        assert!(resolve_invoking_sid(Some("S-1-5-18"), None).is_err());
        assert!(resolve_invoking_sid(Some("garbage"), None).is_err());
        assert_eq!(
            resolve_invoking_sid(None, Some("S-1-5-21-1-2-3-1001")).unwrap().as_deref(),
            Some("S-1-5-21-1-2-3-1001")
        );
        assert_eq!(resolve_invoking_sid(None, Some("S-1-5-18")).unwrap(), None);
        assert_eq!(resolve_invoking_sid(None, None).unwrap(), None);
    }

    #[test]
    fn setup_refuses_a_custom_data_dir() {
        let dir = std::env::temp_dir().join(format!("vigil-setup-{}", crate::util::rand::hex(4)));
        let data = DataCtx::new(Some(&dir));
        let mut con = io::ScriptedIo::new(&[]);
        let (code, pause) = run_inner(&mut con, &data, &SetupOptions::default());
        assert_eq!((code, pause), (2, true));
        assert!(con.text().contains("--data-dir"));
        assert!(!dir.exists());
    }
}
