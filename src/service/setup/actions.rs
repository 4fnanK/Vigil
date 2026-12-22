//! The real wizard and menu environment: what setup actually does on this PC. The dialogs that
//! drive it are in `wizard.rs` and `menu.rs`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::super::commands::{self, DataCtx, describe_token_error, service_state};
use super::super::install;
use super::super::legacy;
use super::super::runtime::{TokenLoad, TokenSource, load_token_from};
use super::super::winsec::{self, DirTrust, Secret};
use super::PAIR_TTL_SECS;
use super::desktop;
use super::files::{self, Images};
use super::menu::{MenuEnv, MenuState};
use super::style::{self, Tone};
use super::tailscale::{self as ts, TailscaleCheck};
use super::wizard::{BotInfo, WizardEnv};
use crate::config::{AddUserOutcome, AuthorizedUser, UserRole};
use crate::ipc::{IpcRequest, IpcResponse};
use crate::paths::{SERVICE_EXE, SERVICE_NAME};
use crate::sys::ServiceState;
use crate::telegram::api::TelegramApi;

/// How long service start/stop may take.
const SERVICE_TIMEOUT: Duration = Duration::from_secs(40);

/// This PC, as seen by setup.
pub(crate) struct Machine<'a> {
    data: &'a DataCtx,
    install_dir: PathBuf,
    /// Windows account that started setup (becomes the tray owner). Differs from `my_sid` when
    /// another administrator's credentials were entered in the UAC prompt.
    invoking_sid: Option<String>,
    /// Account this elevated process runs as (needed for the non-elevated shell launch).
    my_sid: Option<String>,
    images: Option<Images>,
    update_available: Option<bool>,
    earlier: Option<legacy::Legacy>,
}

impl<'a> Machine<'a> {
    pub(crate) fn new(
        data: &'a DataCtx,
        install_dir: PathBuf,
        invoking_sid: Option<String>,
        my_sid: Option<String>,
    ) -> Self {
        Self { data, install_dir, invoking_sid, my_sid, images: None, update_available: None, earlier: None }
    }

    fn images(&mut self) -> Result<&Images, String> {
        if self.images.is_none() {
            self.images = Some(Images::load()?);
        }
        self.images.as_ref().ok_or_else(|| "internal error: program image missing".to_string())
    }

    fn trusted_data(&self) -> bool {
        winsec::assess_data_dir(&self.data.paths.root, true) == DirTrust::Trusted
    }

    /// The installed program (also the tray icon).
    fn exe(&self) -> PathBuf {
        self.install_dir.join(SERVICE_EXE)
    }

    fn tray_line(&self) -> String {
        desktop::wait_for_tray(&self.exe()).describe()
    }

    /// The running program is not the installed one and has different bytes.
    fn compute_update_available(&self) -> bool {
        let installed = self.exe();
        let Ok(running) = std::env::current_exe() else { return false };
        if desktop::same_path(&running, &installed) {
            return false;
        }
        if !installed.is_file() {
            // Deleted or quarantined while the service is registered: the update repairs it.
            return self.install_dir.is_dir();
        }
        match (files::sha256_file(&running), files::sha256_file(&installed)) {
            (Ok(a), Ok(b)) => a != b,
            // An unreadable installed file is worth replacing.
            (Ok(_), Err(_)) => true,
            _ => false,
        }
    }

    fn add_admin_user(&self, telegram_id: i64) -> Result<(), String> {
        self.data.ensure()?;
        let store = self.data.settings()?;
        let user = AuthorizedUser::new(telegram_id, "", UserRole::Admin, crate::util::time::now_unix());
        match store.add_user(user)? {
            AddUserOutcome::Added => {}
            AddUserOutcome::AlreadyAuthorized => {
                store
                    .update(|s| {
                        if let Some(u) = s.authorized_users.iter_mut().find(|u| u.id == telegram_id) {
                            u.role = UserRole::Admin;
                        }
                    })
                    .map_err(|e| commands::io_error(&self.data.paths.settings(), &e))?;
            }
            AddUserOutcome::LimitReached => {
                return Err(format!(
                    "{} Telegram accounts are already authorized; remove one first.",
                    crate::config::MAX_AUTHORIZED_USERS
                ));
            }
        }
        commands::tell_service_settings_changed(self.data);
        Ok(())
    }

    fn store_token_in_data(&self, token: &Secret, bot: &BotInfo) -> Result<(), String> {
        self.data.ensure()?;
        crate::secrets::save_token(&self.data.paths.token(), token.expose(), crate::secrets::Scope::Machine)?;
        let username = bot.username.clone();
        self.data
            .settings()?
            .update(move |s| s.bot_username = username)
            .map_err(|e| commands::io_error(&self.data.paths.settings(), &e))?;
        // A running service must re-read settings.json, or it writes its old copy back later.
        commands::tell_service_settings_changed(self.data);
        Ok(())
    }

    /// Replace the installed program with this one: stage a verified copy, stop the service and
    /// the tray icons, swap the file, refresh the service configuration, start it again (it starts
    /// the tray). A version that does not start is rolled back.
    fn update_installation(&mut self) -> Result<(), String> {
        let dir = self.install_dir.clone();
        // Never write a LocalSystem program into a folder other accounts can change (they could
        // swap the verified copy before it is renamed into place).
        install::check_program_files(&dir).map_err(|e| {
            format!("The installed program folder is not protected, so it is not updated ({e}). Uninstall and run setup again.")
        })?;
        let images = self.images()?;
        let svc = files::stage(&dir, SERVICE_EXE, &images.service)?;
        if svc.is_unchanged() {
            println!("{}", style::done("The installed program is already this version."));
            self.update_available = Some(false);
            return Ok(());
        }
        let was_running = matches!(service_state().0, ServiceState::Running | ServiceState::StartPending);
        println!("{}", style::note("Stopping the service..."));
        if let Err(e) = crate::sys::scm::stop_and_wait(SERVICE_NAME, SERVICE_TIMEOUT) {
            files::discard(&svc);
            return Err(format!("Cannot stop the service for the update: {e}"));
        }
        let (stopped, failures) = files::stop_installed_trays(&self.exe());
        if stopped > 0 {
            println!("{}", style::note(&format!("Stopped {stopped} tray icon(s).")));
        }
        for f in failures {
            println!("{}", style::warn(&format!("{f} (the file is replaced anyway)")));
        }
        let restart_old = |what: &str| {
            if was_running && let Err(e) = crate::sys::scm::start_and_wait(SERVICE_NAME, SERVICE_TIMEOUT) {
                println!("{}", style::warn(&format!("The {what} service did not start again: {e}")));
            }
        };
        let svc = match files::commit(svc) {
            Ok(c) => c,
            Err(e) => {
                restart_old("previous");
                return Err(e);
            }
        };
        // The configuration of THIS version (failure actions, audit policy, Installed apps).
        if let Err(e) = install::register(self.data, &dir, None) {
            println!("{}", style::warn(&e));
        }
        println!("{}", style::note("Starting the new version..."));
        if let Err(e) = crate::sys::scm::start_and_wait(SERVICE_NAME, SERVICE_TIMEOUT) {
            if !was_running {
                // The previous version was not running either: nothing proves it worked better,
                // so the update stays (the cause is likely the configuration, see Status).
                if let Some(note) = files::finish(&svc) {
                    println!("{}", style::note(&note));
                }
                self.update_available = Some(false);
                println!("{}", style::warn(&format!("The program was updated, but the service did not start: {e}")));
                println!("{}", style::note("(It was not running before the update either; see Status.)"));
                return Ok(());
            }
            println!("{}", style::warn(&format!("The new version did not start ({e}); restoring the previous one...")));
            // A start that timed out may still be pending: stop it before the file is swapped back.
            let _ = crate::sys::scm::stop_and_wait(SERVICE_NAME, SERVICE_TIMEOUT);
            if let Err(r) = files::rollback(&svc) {
                println!("{}", style::warn(&r));
            }
            restart_old("restored");
            return Err(format!(
                "Update failed: the new version did not start ({e}). The previous version was restored."
            ));
        }
        if let Some(note) = files::finish(&svc) {
            println!("{}", style::note(&note));
        }
        self.update_available = Some(false);
        println!("{}", style::done(&format!("Tray icon: {}.", self.tray_line())));
        Ok(())
    }

    /// The detailed Status screen of the menu.
    fn print_status(&self) {
        println!("{}", style::section("Status"));
        let (state, pid) = service_state();
        let running = state == ServiceState::Running;
        let tone = match state {
            ServiceState::Running => Tone::Good,
            ServiceState::StartPending | ServiceState::StopPending => Tone::Warn,
            ServiceState::NotInstalled | ServiceState::Unknown => Tone::Neutral,
            ServiceState::Stopped | ServiceState::Paused => Tone::Bad,
        };
        let service = if running { format!("Running (PID {pid})") } else { state.label().to_string() };
        println!("{}", style::row("Service", &style::dot(tone, &service)));
        let settings = self.data.settings().ok().map(|s| s.get());
        let mut bot = settings.as_ref().and_then(|s| s.bot_username.clone());
        let users = settings.as_ref().map(|s| s.authorized_users.len()).unwrap_or(0);
        if running {
            match crate::ipc::request(&IpcRequest::Status, Duration::from_secs(5)) {
                Ok(IpcResponse::Status(st)) => {
                    bot = st.bot_username.clone().or(bot);
                    println!("{}", style::row("Version", &st.version));
                    println!("{}", style::row("Running for", &crate::util::time::fmt_duration(st.uptime_secs)));
                    let online = st.telegram.eq_ignore_ascii_case("online");
                    let bot_text = bot.as_deref().map(|b| format!(" · @{b}")).unwrap_or_default();
                    let telegram = format!("{}{bot_text}", capitalize(&st.telegram));
                    println!(
                        "{}",
                        style::row("Telegram", &style::dot(if online { Tone::Good } else { Tone::Bad }, &telegram))
                    );
                    println!("{}", style::row("Sign-in alerts", &capitalize(&st.security_monitor)));
                    if st.dry_run {
                        println!("{}", style::warn("Test mode: power, lock, logout and Tailscale are simulated."));
                    }
                }
                Ok(IpcResponse::Denied { reason }) => println!("{}", style::note(&reason)),
                Ok(_) | Err(_) => println!("{}", style::note("The service did not answer; details unavailable.")),
            }
        } else if let Some(b) = &bot {
            println!("{}", style::row("Bot", &format!("@{b}")));
        }
        let users_text = match users {
            0 => "none paired yet".to_string(),
            1 => "1 paired".to_string(),
            n => format!("{n} paired"),
        };
        println!("{}", style::row("Telegram users", &users_text));
        if running {
            println!("{}", style::row("Tray icon", &self.tray_line()));
        }
        println!("{}", style::note("Checking Tailscale..."));
        let check = tailscale_check();
        println!("{}", style::row("Tailscale", &ts::summary(&check)));
        println!("{}", style::row("Program", &self.install_dir.display().to_string()));
        println!("{}", style::row("Data", &self.data.paths.root.display().to_string()));
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// getMe with a fresh client; errors never contain the token.
fn verify(token: &str) -> Result<BotInfo, String> {
    let api = TelegramApi::new(token).map_err(|e| describe_token_error(&e))?;
    let me = api.get_me().map_err(|e| describe_token_error(&e))?;
    if !me.is_bot {
        return Err("getMe did not return a bot account.".into());
    }
    Ok(BotInfo { username: me.username.filter(|u| !u.is_empty()), name: me.first_name })
}

/// Tailscale status plus the signed-in account.
fn tailscale_check() -> TailscaleCheck {
    let status = std::panic::catch_unwind(crate::sys::tailscale::status).unwrap_or_default();
    let account = match (&status.exe_path, status.service == ServiceState::Running) {
        (Some(cli), true) => {
            let cli = cli.clone();
            std::panic::catch_unwind(move || crate::sys::tailscale::account_login(&cli)).ok().flatten()
        }
        _ => None,
    };
    TailscaleCheck { status, account }
}

/// Delete `files` and then `dir` (only if empty) a few seconds after this process has exited: a
/// running program cannot delete its own file. `cmd.exe` from System32 runs hidden, outside the
/// folder. Paths with characters `cmd` would interpret are refused (the files are then deleted at
/// the next restart, as already scheduled).
fn delete_after_exit(dir: &Path, files: &[PathBuf]) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let unusual = |p: &Path| p.to_string_lossy().contains(['"', '%', '^', '&', '|', '<', '>', '!']);
    if unusual(dir) || files.iter().any(|f| unusual(f)) {
        return Err("the path contains characters that cannot be passed on safely".into());
    }
    let system32 = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("System32");
    let mut script = String::from("ping -n 4 127.0.0.1 >nul");
    for f in files {
        script.push_str(&format!(" & del /f /q \"{}\"", f.display()));
    }
    script.push_str(&format!(" & rmdir \"{}\"", dir.display()));
    let _spawn = crate::sys::process::spawn_lock();
    std::process::Command::new(system32.join("cmd.exe"))
        .raw_arg(format!("/d /s /c \"{script}\""))
        .current_dir(&system32)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
        .spawn()
        .map(drop)
        .map_err(|e| format!("cannot start cmd.exe: {e}"))
}

impl WizardEnv for Machine<'_> {
    fn install_dir(&self) -> PathBuf {
        self.install_dir.clone()
    }

    fn data_dir(&self) -> PathBuf {
        self.data.paths.root.clone()
    }

    fn tailscale(&mut self) -> TailscaleCheck {
        println!("{}", style::note("Checking Tailscale..."));
        tailscale_check()
    }

    fn open_link(&mut self, url: &str) -> Result<(), String> {
        desktop::open_link(url, self.my_sid.as_deref())
    }

    fn open_tailscale_app(&mut self) -> Result<(), String> {
        let st = std::panic::catch_unwind(crate::sys::tailscale::status).unwrap_or_default();
        let app = st
            .exe_path
            .and_then(|cli| cli.parent().map(|d| d.join("tailscale-ipn.exe")))
            .filter(|p| p.is_file())
            .ok_or("the Tailscale app was not found")?;
        desktop::open_program(&app, self.my_sid.as_deref())
    }

    fn earlier_version(&mut self) -> Option<String> {
        let found = legacy::detect(&self.install_dir, &self.data.paths.root);
        if found.is_empty() {
            return None;
        }
        let mut parts = Vec::new();
        if found.service {
            parts.push("service".to_string());
        }
        if let Some(d) = &found.program_dir {
            parts.push(d.display().to_string());
        }
        if found.data_dir.is_some() {
            parts.push("settings".to_string());
        }
        self.earlier = Some(found);
        Some(if parts.is_empty() { "startup entry".to_string() } else { parts.join(", ") })
    }

    fn take_over_earlier_version(&mut self) -> Result<(), String> {
        let Some(found) = self.earlier.take() else { return Ok(()) };
        legacy::migrate(&found, &self.data.paths, &mut |line| {
            let text = line.strip_prefix("WARNING: ").map(style::warn).unwrap_or_else(|| style::note(line));
            println!("{text}");
        })
    }

    fn stored_token(&mut self) -> Option<Option<String>> {
        if !self.trusted_data() {
            return None;
        }
        match load_token_from(&TokenSource::DataDir(self.data.paths.token())) {
            TokenLoad::Loaded(_) => Some(self.data.settings().ok().and_then(|s| s.get().bot_username)),
            _ => None,
        }
    }

    fn verify_token(&mut self, token: &str) -> Result<BotInfo, String> {
        verify(token)
    }

    fn prepare_data(&mut self) -> Result<(), String> {
        install::prepare_data_dir(&self.data.paths)
    }

    fn store_token(&mut self, token: &Secret, bot: &BotInfo) -> Result<(), String> {
        self.store_token_in_data(token, bot)
    }

    fn users(&mut self) -> Vec<AuthorizedUser> {
        if !self.trusted_data() {
            return Vec::new();
        }
        self.data.settings().map(|s| s.authorized_users()).unwrap_or_default()
    }

    fn pair_admin(&mut self) -> Result<(), String> {
        commands::pair_interactive(self.data, true, PAIR_TTL_SECS)
    }

    fn add_admin(&mut self, telegram_id: i64) -> Result<(), String> {
        self.add_admin_user(telegram_id)
    }

    fn install_files(&mut self) -> Result<(), String> {
        let dir = self.install_dir.clone();
        let images = self.images()?;
        for note in files::install_program(&dir, images)? {
            println!("{}", style::note(&note));
        }
        Ok(())
    }

    fn register_service(&mut self) -> Result<(), String> {
        install::register(self.data, &self.install_dir, self.invoking_sid.as_deref())
    }

    fn start_service(&mut self) -> Result<(), String> {
        crate::sys::scm::start_and_wait(SERVICE_NAME, SERVICE_TIMEOUT)
    }

    fn wait_for_tray(&mut self) -> String {
        self.tray_line()
    }
}

impl MenuEnv for Machine<'_> {
    fn state(&mut self) -> MenuState {
        if self.update_available.is_none() {
            self.update_available = Some(self.compute_update_available());
        }
        let settings = self.data.settings().ok();
        let installed = self.exe();
        let state = service_state().0;
        MenuState {
            service: state.label().to_string(),
            running: state == ServiceState::Running,
            bot: settings.as_ref().and_then(|s| s.get().bot_username),
            users: settings.as_ref().map(|s| s.authorized_users().len()).unwrap_or(0),
            installed_version: std::panic::catch_unwind(|| crate::sys::tailscale::file_version(&installed))
                .ok()
                .flatten(),
            install_dir: self.install_dir.clone(),
            update_available: self.update_available.unwrap_or(false),
        }
    }

    fn status(&mut self) -> Result<(), String> {
        self.print_status();
        Ok(())
    }

    fn pair(&mut self, admin: bool) -> Result<(), String> {
        commands::pair_interactive(self.data, admin, PAIR_TTL_SECS)
    }

    fn list_users(&mut self) -> Result<(), String> {
        commands::users_list(self.data)
    }

    fn remove_user(&mut self, id: i64) -> Result<(), String> {
        commands::users_remove(self.data, id)
    }

    fn add_admin(&mut self, id: i64) -> Result<(), String> {
        self.add_admin_user(id)
    }

    fn verify_token(&mut self, token: &str) -> Result<BotInfo, String> {
        verify(token)
    }

    fn store_token(&mut self, token: &Secret, bot: &BotInfo) -> Result<(), String> {
        self.store_token_in_data(token, bot)
    }

    fn service_running(&mut self) -> bool {
        matches!(service_state().0, ServiceState::Running | ServiceState::StartPending)
    }

    fn restart_service(&mut self) -> Result<(), String> {
        crate::sys::scm::stop_and_wait(SERVICE_NAME, SERVICE_TIMEOUT)?;
        crate::sys::scm::start_and_wait(SERVICE_NAME, SERVICE_TIMEOUT)
    }

    fn update(&mut self) -> Result<(), String> {
        self.update_installation()
    }

    fn open_bot(&mut self) -> Result<String, String> {
        let username = self.data.settings().ok().and_then(|s| s.get().bot_username);
        let link = username
            .as_deref()
            .and_then(desktop::bot_link)
            .ok_or("The bot's username is not known yet. Choose \"Change the bot token\" to look it up.")?;
        desktop::open_link(&link, self.my_sid.as_deref()).map_err(|why| format!("{why}. Open {link} yourself."))?;
        Ok(link)
    }

    fn uninstall(&mut self, purge_data: bool) -> Result<Option<String>, String> {
        // Nothing of this process may keep the program folder open.
        if let Some(root) = std::env::var_os("SystemRoot") {
            let _ = std::env::set_current_dir(PathBuf::from(root).join("System32"));
        }
        let outcome = install::uninstall_steps(self.data, false, purge_data);
        if !outcome.service_removed {
            // The service is still registered: its program files must stay.
            return Err(outcome.result.err().unwrap_or_else(|| "the service could not be removed".into()));
        }
        let (stopped, failures) = files::stop_installed_trays(&self.exe());
        if stopped > 0 {
            println!("{}", style::note(&format!("Stopped {stopped} tray icon(s).")));
        }
        for f in failures {
            println!("{}", style::warn(&f));
        }
        let dir = self.install_dir.clone();
        let removed = files::remove_install_dir(&dir);
        match &removed {
            Ok(_) if !dir.exists() => println!("{}", style::note(&format!("Deleted {}.", dir.display()))),
            Ok(notes) => {
                // This program itself (started from that folder) is still running: its file was
                // renamed and goes as soon as it exits; the folder right after it.
                match files::only_leftovers(&dir) {
                    Some(left) => match delete_after_exit(&dir, &left) {
                        Ok(()) => println!(
                            "{}",
                            style::note(&format!("{} is deleted as soon as this window closes.", dir.display()))
                        ),
                        Err(e) => println!(
                            "{}",
                            style::note(&format!("{}: {e}; deleted at the next restart.", dir.display()))
                        ),
                    },
                    None => {
                        for n in notes {
                            println!("{}", style::note(n));
                        }
                    }
                }
            }
            Err(e) => println!("{}", style::warn(e)),
        }
        let problems: Vec<String> = [outcome.result.err(), removed.err()].into_iter().flatten().collect();
        Ok((!problems.is_empty()).then(|| problems.join(" ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_detection_in_a_scratch_install() {
        let dir = std::env::temp_dir().join(format!("vigil-upd-{}", crate::util::rand::hex(4)));
        let data = DataCtx::new(Some(&dir.join("data")));
        let m = Machine::new(&data, dir.clone(), None, None);
        assert!(!m.compute_update_available(), "nothing installed");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(m.compute_update_available(), "program file missing (e.g. quarantined): repair");
        std::fs::write(dir.join(SERVICE_EXE), b"MZ other build").unwrap();
        assert!(m.compute_update_available(), "different bytes");
        std::fs::copy(std::env::current_exe().unwrap(), dir.join(SERVICE_EXE)).unwrap();
        assert!(!m.compute_update_available(), "same bytes");
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(capitalize("online"), "Online");
        assert_eq!(capitalize(""), "");
    }

    #[test]
    fn delayed_deletion_refuses_unusual_paths() {
        let e = delete_after_exit(Path::new(r"C:\Program Files\Vi%gil"), &[]).unwrap_err();
        assert!(e.contains("characters"), "{e}");
        let e = delete_after_exit(Path::new(r"C:\X"), &[PathBuf::from(r#"C:\X\a"&b"#)]).unwrap_err();
        assert!(e.contains("characters"), "{e}");
    }
}
