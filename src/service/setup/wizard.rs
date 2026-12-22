//! The first-run wizard (service not installed yet): Tailscale check, confirmation, takeover of
//! an earlier version, bot token, pairing, program file + service, start. The dialog is written
//! against [`Io`] and [`WizardEnv`] so every path — cancel, bad token, failed pairing, missing
//! Tailscale, unattended mode — is tested with scripted input and a fake environment; the real
//! environment is in `actions.rs`.

use std::path::PathBuf;

use super::super::winsec::Secret;
use super::io::{Io, ask_yes_no};
use super::style;
use super::tailscale::{self as ts, TailscaleCheck, TsState};
use crate::config::AuthorizedUser;
use crate::telegram::api::is_valid_token_format;

/// The bot behind a token (from getMe).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BotInfo {
    pub username: Option<String>,
    pub name: String,
}

impl BotInfo {
    /// `@ExampleBot`, or the display name when the bot has no username.
    pub(crate) fn label(&self) -> String {
        match &self.username {
            Some(u) if !u.is_empty() => format!("@{u}"),
            _ => self.name.clone(),
        }
    }
}

/// How to get a token, shown before the prompt.
pub(crate) const BOTFATHER_GUIDE: &str = "\
Vigil talks to you through your own Telegram bot (free, takes a minute). If you have none yet:
  1. In Telegram, open a chat with @BotFather (the official bot with the blue check mark).
  2. Send /newbot, choose a display name, then a username that ends in \"bot\".
  3. BotFather answers with a token like 123456789:AAH...  Copy it and paste it below.
The token is stored encrypted (DPAPI). Keep it secret: whoever has it controls your bot.";

/// How many tokens are tried before setup gives up.
pub(crate) const MAX_TOKEN_ATTEMPTS: usize = 5;

/// Whitespace removed (a pasted token often carries a trailing newline or spaces).
pub(crate) fn clean_token(raw: &Secret) -> Secret {
    Secret::new(raw.expose().chars().filter(|c| !c.is_whitespace()).collect())
}

/// Ask for the bot token until Telegram accepts one (format check first, then `verify` = getMe).
/// `Ok(None)` = the user entered nothing (cancel).
pub(crate) fn ask_token(
    io: &mut dyn Io,
    verify: &mut dyn FnMut(&str) -> Result<BotInfo, String>,
) -> Result<Option<(Secret, BotInfo)>, String> {
    io.say(&style::note(BOTFATHER_GUIDE));
    for _ in 0..MAX_TOKEN_ATTEMPTS {
        let Some(raw) = io.ask(&style::prompt(&format!("Bot token {}", style::dim("(Enter alone cancels):")))) else {
            return Ok(None);
        };
        let token = clean_token(&Secret::new(raw));
        if token.expose().is_empty() {
            return Ok(None);
        }
        if !is_valid_token_format(token.expose()) {
            io.say(&style::fail("That does not look like a bot token (expected 123456789:AAH... from @BotFather)."));
            continue;
        }
        io.say(&style::note("Checking the token with Telegram..."));
        match verify(token.expose()) {
            Ok(bot) => {
                io.say(&style::done(&format!("Connected to {} ({}).", bot.label(), bot.name)));
                return Ok(Some((token, bot)));
            }
            Err(e) => io.say(&style::fail(&e)),
        }
    }
    Err(format!("No working bot token after {MAX_TOKEN_ATTEMPTS} attempts."))
}

/// Everything the wizard does to the machine.
pub(crate) trait WizardEnv {
    fn install_dir(&self) -> PathBuf;
    fn data_dir(&self) -> PathBuf;
    /// Tailscale: installed? version? signed-in account? connected?
    fn tailscale(&mut self) -> TailscaleCheck;
    /// Open an https link in the signed-in user's browser (not elevated).
    fn open_link(&mut self, url: &str) -> Result<(), String>;
    /// Start the Tailscale app for the signed-in user (to sign in).
    fn open_tailscale_app(&mut self) -> Result<(), String>;
    /// An installation of version 1 (different internal names) is on this PC: what was found.
    fn earlier_version(&mut self) -> Option<String>;
    /// Take the earlier version over: remove its service, tray autostart and program folder, move
    /// its data folder (token, Telegram users, settings) to the current one.
    fn take_over_earlier_version(&mut self) -> Result<(), String>;
    /// A token already stored in a TRUSTED data folder: `Some(bot username if known)`.
    fn stored_token(&mut self) -> Option<Option<String>>;
    fn verify_token(&mut self, token: &str) -> Result<BotInfo, String>;
    /// Trust check of the data folder (an untrusted one is moved aside) + protected ACL.
    fn prepare_data(&mut self) -> Result<(), String>;
    fn store_token(&mut self, token: &Secret, bot: &BotInfo) -> Result<(), String>;
    /// Authorized Telegram users in a trusted data folder.
    fn users(&mut self) -> Vec<AuthorizedUser>;
    /// Interactive pairing of a Telegram account as Admin (direct polling, service not running).
    fn pair_admin(&mut self) -> Result<(), String>;
    /// `--telegram-id N`: authorize N as Admin without pairing.
    fn add_admin(&mut self, telegram_id: i64) -> Result<(), String>;
    fn install_files(&mut self) -> Result<(), String>;
    /// Service registration, failure actions, audit policy, tray owner SID, Installed apps entry.
    fn register_service(&mut self) -> Result<(), String>;
    fn start_service(&mut self) -> Result<(), String>;
    /// Wait for the tray icon the service starts in this session; returns a status text.
    fn wait_for_tray(&mut self) -> String;
}

/// Options of an unattended (`--yes`) or partly scripted run.
#[derive(Default)]
pub(crate) struct WizardOptions {
    /// Token read from `--token-file`.
    pub token: Option<Secret>,
    pub telegram_id: Option<i64>,
    pub yes: bool,
}

/// How the wizard ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WizardEnd {
    /// Installed; `false` when something needs attention (e.g. the service did not start).
    Done {
        ok: bool,
    },
    Cancelled,
}

/// `--yes` cannot ask anything: it needs a token and a Telegram id up front (or what a kept data
/// folder already has).
pub(crate) fn unattended_problem(opts: &WizardOptions, have_token: bool, have_users: bool) -> Option<String> {
    if !opts.yes {
        return None;
    }
    if opts.token.is_none() && !have_token {
        return Some("--yes needs --token-file FILE (a text file with the bot token).".into());
    }
    if opts.telegram_id.is_none() && !have_users {
        return Some("--yes needs --telegram-id ID (your numeric Telegram user id).".into());
    }
    None
}

/// Number of steps shown as `STEP n OF STEPS`.
const STEPS: u32 = 5;

fn users_line(users: &[AuthorizedUser]) -> String {
    if users.is_empty() {
        return "none".into();
    }
    users.iter().map(|u| format!("{} ({}, {})", u.label(), u.id, u.role.label())).collect::<Vec<_>>().join(", ")
}

/// Ask `question` (unattended: take `unattended`). `None` = end of input.
fn confirm(io: &mut dyn Io, yes: bool, question: &str, default: bool, unattended: bool) -> Option<bool> {
    if yes { Some(unattended) } else { ask_yes_no(io, question, default) }
}

/// Ask for one of the numbered `choices` (`(key, label)`); returns the key. `None` = end of input.
pub(crate) fn pick(io: &mut dyn Io, choices: &[(&str, &str)]) -> Option<String> {
    for (key, label) in choices {
        io.say(&style::choice(key, label));
    }
    loop {
        let answer = io.ask(&style::prompt("Choose:"))?;
        let a = answer.trim();
        if let Some((key, _)) = choices.iter().find(|(k, _)| k.eq_ignore_ascii_case(a)) {
            return Some(key.to_string());
        }
        io.say(&style::note("Please type one of the numbers shown."));
    }
}

/// Step 1: check Tailscale; offer to install it / sign in, or to go on without it.
/// `None` = cancelled; otherwise the one-line summary for the end of setup.
fn tailscale_step(io: &mut dyn Io, env: &mut dyn WizardEnv, yes: bool) -> Option<String> {
    io.say(&style::note(ts::WHY));
    loop {
        io.say("");
        let check = env.tailscale();
        for row in ts::rows(&check) {
            io.say(&row);
        }
        let state = ts::classify(&check.status);
        if let Some(p) = ts::problem(state) {
            io.say("");
            io.say(&if state.needs_action() { style::warn(p) } else { style::note(p) });
        }
        if !state.needs_action() {
            io.say(&style::note(ts::UNATTENDED));
            return Some(ts::summary(&check));
        }
        if yes {
            io.say(&style::note("Continuing without Tailscale; install it later at any time."));
            return Some(ts::summary(&check));
        }
        let open_label = match state {
            TsState::NotSignedIn => "Open Tailscale to sign in",
            _ => "Open the Tailscale download page",
        };
        io.say("");
        let choices =
            [("1", open_label), ("2", "Check again"), ("3", "Continue without Tailscale"), ("0", "Cancel setup")];
        loop {
            match pick(io, &choices)?.as_str() {
                "1" => {
                    let opened = match state {
                        TsState::NotSignedIn => match check.status.auth_url.as_deref() {
                            Some(url) if url.starts_with("https://") => env.open_link(url),
                            _ => env.open_tailscale_app(),
                        },
                        _ => env.open_link(ts::DOWNLOAD_URL),
                    };
                    match opened {
                        Ok(()) => io.say(&style::note("Install Tailscale and sign in, then choose 2 to check again.")),
                        Err(e) => io.say(&style::warn(&format!(
                            "Could not open it ({e}). Visit {} yourself.",
                            ts::DOWNLOAD_URL
                        ))),
                    }
                }
                "2" => break,
                "3" => return Some(ts::summary(&check)),
                _ => return None,
            }
        }
    }
}

/// Run the wizard. `Err` = a step failed (already explained); nothing is rolled back, running
/// setup again continues where it stopped.
pub(crate) fn run_wizard(io: &mut dyn Io, env: &mut dyn WizardEnv, opts: WizardOptions) -> Result<WizardEnd, String> {
    let earlier = env.earlier_version();
    if earlier.is_none()
        && let Some(problem) = unattended_problem(&opts, env.stored_token().is_some(), !env.users().is_empty())
    {
        return Err(problem);
    }

    io.say(&style::banner("Setup", "Sign-in alerts and remote control of this PC through Telegram"));
    io.say("");
    io.say(&style::row("Program", &env.install_dir().display().to_string()));
    io.say(&style::row("Settings", &format!("{} (SYSTEM and administrators only)", env.data_dir().display())));

    // 1. Tailscale.
    io.say(&style::step(1, STEPS, "Tailscale"));
    let Some(tailscale) = tailscale_step(io, env, opts.yes) else { return Ok(WizardEnd::Cancelled) };

    if let Some(found) = &earlier {
        io.say("");
        io.say(&style::warn(&format!("An earlier version of Vigil is installed ({found}).")));
        io.say(&style::note("It is replaced; its bot token, Telegram accounts and settings are kept."));
    }
    if confirm(io, opts.yes, "Install Vigil now?", true, true) != Some(true) {
        return Ok(WizardEnd::Cancelled);
    }
    if earlier.is_some() {
        env.take_over_earlier_version()?;
        io.say(&style::done("The earlier version was taken over."));
        if let Some(problem) = unattended_problem(&opts, env.stored_token().is_some(), !env.users().is_empty()) {
            return Err(problem);
        }
    }
    let stored = env.stored_token();

    // 2. Token.
    io.say(&style::step(2, STEPS, "Telegram bot"));
    let mut new_token: Option<(Secret, BotInfo)> = None;
    let bot_label: Option<String>;
    if let Some(token) = opts.token {
        let token = clean_token(&token);
        if !is_valid_token_format(token.expose()) {
            return Err("The token file does not contain a valid bot token (123456789:AAH...).".into());
        }
        io.say(&style::note("Checking the token from the token file with Telegram..."));
        let bot = env.verify_token(token.expose())?;
        io.say(&style::done(&format!("Connected to {}.", bot.label())));
        bot_label = Some(bot.label());
        new_token = Some((token, bot));
    } else {
        let keep = match &stored {
            Some(user) => {
                let who = user.as_deref().map(|u| format!(" of @{u}")).unwrap_or_default();
                io.say(&style::done(&format!("The bot token{who} is already stored on this PC.")));
                match confirm(io, opts.yes, "Keep using it?", true, true) {
                    Some(k) => k,
                    None => return Ok(WizardEnd::Cancelled),
                }
            }
            None => false,
        };
        if keep {
            bot_label = stored.flatten().map(|u| format!("@{u}"));
        } else {
            let mut verify = |t: &str| env.verify_token(t);
            match ask_token(io, &mut verify)? {
                Some((token, bot)) => {
                    bot_label = Some(bot.label());
                    new_token = Some((token, bot));
                }
                None => return Ok(WizardEnd::Cancelled),
            }
        }
    }
    env.prepare_data()?;
    if let Some((token, bot)) = &new_token {
        env.store_token(token, bot)?;
        io.say(&style::done("Token saved, encrypted (DPAPI)."));
    }
    drop(new_token);

    // 3. Telegram account.
    io.say(&style::step(3, STEPS, "Your Telegram account"));
    let users = env.users();
    if let Some(id) = opts.telegram_id {
        env.add_admin(id)?;
        io.say(&style::done(&format!("Telegram user {id} is authorized (Admin).")));
    } else if !users.is_empty() {
        io.say(&style::done(&format!("Already authorized: {}", users_line(&users))));
        if confirm(io, opts.yes, "Pair another Telegram account (as Admin) now?", false, false) == Some(true) {
            pair_with_retry(io, env, opts.yes)?;
        }
    } else {
        io.say(&style::note(
            "Link the Telegram account that will control this PC. It becomes the first Admin\n\
             (admins can also remove other users). Only accounts you pair can use the bot.",
        ));
        if !pair_with_retry(io, env, opts.yes)? {
            return Ok(WizardEnd::Cancelled);
        }
    }

    // 4. Program file + service.
    io.say(&style::step(4, STEPS, "Install"));
    env.install_files()?;
    io.say(&style::done(&format!("Program installed and verified in {}.", env.install_dir().display())));
    env.register_service()?;
    io.say(&style::done("Windows service registered (starts automatically with Windows)."));
    io.say(&style::done("Listed in Settings > Apps > Installed apps."));

    // 5. Start.
    io.say(&style::step(5, STEPS, "Start"));
    let started = env.start_service();
    let tray = match &started {
        Ok(()) => {
            io.say(&style::done("Service started."));
            let tray = env.wait_for_tray();
            io.say(&style::done(&format!("Tray icon: {tray}.")));
            tray
        }
        Err(e) => {
            io.say(&style::fail(&format!("The service did not start: {e}")));
            "starts with the service".into()
        }
    };

    // Summary.
    let users = env.users();
    io.say(&style::section("Summary"));
    io.say(&style::row(
        "Service",
        &if started.is_ok() {
            style::dot(style::Tone::Good, "Running")
        } else {
            style::dot(style::Tone::Bad, "Installed, not running")
        },
    ));
    io.say(&style::row("Bot", bot_label.as_deref().unwrap_or("stored token")));
    io.say(&style::row("Telegram users", &users_line(&users)));
    io.say(&style::row("Tray icon", &tray));
    io.say(&style::row("Tailscale", &tailscale));
    io.say(&style::row("Program", &env.install_dir().display().to_string()));
    io.say("");
    io.say(&format!("  {}", style::bold("Next: open your bot in Telegram and send /menu.")));
    io.say(&style::note(
        "Start Vigil.exe again at any time to pair more people, manage users, change the bot\n\
         token, update or uninstall.",
    ));
    if users.is_empty() {
        io.say(&style::warn("No Telegram account is paired yet: start Vigil.exe again and choose Pair."));
    }
    if let Err(e) = started {
        io.say(&style::fail(&format!("The service is installed but not running ({e}). See docs\\TROUBLESHOOTING.md.")));
        return Ok(WizardEnd::Done { ok: false });
    }
    Ok(WizardEnd::Done { ok: true })
}

/// Pair; on failure offer another try or to continue without a paired account.
/// `Ok(false)` = cancelled by the user.
fn pair_with_retry(io: &mut dyn Io, env: &mut dyn WizardEnv, yes: bool) -> Result<bool, String> {
    loop {
        match env.pair_admin() {
            Ok(()) => return Ok(true),
            Err(e) => {
                io.say(&style::fail(&format!("Pairing did not complete: {e}")));
                if yes {
                    return Err(e);
                }
                match ask_yes_no(io, "Try again?", true) {
                    Some(true) => continue,
                    Some(false) => {}
                    None => return Ok(false),
                }
                return match ask_yes_no(io, "Continue without a paired account? (Pair later from the menu.)", false) {
                    Some(true) => Ok(true),
                    _ => Ok(false),
                };
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::io::ScriptedIo;
    use super::*;
    use crate::config::UserRole;
    use crate::sys::{ServiceState, TailscaleStatus};

    pub(crate) const TOKEN: &str = "123456789:AAFakeTokenForTestsOnly_0123456789a";

    pub(crate) fn bot() -> BotInfo {
        BotInfo { username: Some("ExampleBot".into()), name: "Example Bot".into() }
    }

    pub(crate) fn connected() -> TailscaleCheck {
        TailscaleCheck {
            status: TailscaleStatus {
                installed: true,
                version: Some("1.90.4".into()),
                service: ServiceState::Running,
                backend_state: Some("Running".into()),
                connected: true,
                ipv4: Some("100.64.0.5".into()),
                ..Default::default()
            },
            account: Some("alice@example.com".into()),
        }
    }

    fn signed_out(auth_url: Option<&str>) -> TailscaleCheck {
        let mut c = connected();
        c.status.connected = false;
        c.status.backend_state = Some("NeedsLogin".into());
        c.status.auth_url = auth_url.map(str::to_string);
        c.account = None;
        c
    }

    struct FakeEnv {
        calls: Vec<String>,
        stored: Option<Option<String>>,
        users: Vec<AuthorizedUser>,
        pair_failures: u32,
        start_fails: bool,
        verify_fails: u32,
        /// Results of consecutive Tailscale checks (the last one repeats).
        tailscale: Vec<TailscaleCheck>,
        earlier: Option<String>,
    }

    impl Default for FakeEnv {
        fn default() -> Self {
            Self {
                calls: Vec::new(),
                stored: None,
                users: Vec::new(),
                pair_failures: 0,
                start_fails: false,
                verify_fails: 0,
                tailscale: vec![connected()],
                earlier: None,
            }
        }
    }

    impl WizardEnv for FakeEnv {
        fn install_dir(&self) -> PathBuf {
            PathBuf::from(r"C:\Program Files\Vigil")
        }
        fn data_dir(&self) -> PathBuf {
            PathBuf::from(r"C:\ProgramData\Vigil")
        }
        fn tailscale(&mut self) -> TailscaleCheck {
            self.calls.push("tailscale".into());
            if self.tailscale.len() > 1 { self.tailscale.remove(0) } else { self.tailscale[0].clone() }
        }
        fn open_link(&mut self, url: &str) -> Result<(), String> {
            self.calls.push(format!("open:{url}"));
            Ok(())
        }
        fn open_tailscale_app(&mut self) -> Result<(), String> {
            self.calls.push("open-app".into());
            Ok(())
        }
        fn earlier_version(&mut self) -> Option<String> {
            self.earlier.clone()
        }
        fn take_over_earlier_version(&mut self) -> Result<(), String> {
            self.calls.push("take-over".into());
            self.earlier = None;
            self.stored = Some(Some("ExampleBot".into()));
            self.users.push(AuthorizedUser::new(123456789, "alice", UserRole::Admin, 1));
            Ok(())
        }
        fn stored_token(&mut self) -> Option<Option<String>> {
            self.stored.clone()
        }
        fn verify_token(&mut self, token: &str) -> Result<BotInfo, String> {
            self.calls.push("verify".into());
            assert_eq!(token, TOKEN, "whitespace is removed before the check");
            if self.verify_fails > 0 {
                self.verify_fails -= 1;
                return Err("Telegram rejected this token (401 Unauthorized).".into());
            }
            Ok(bot())
        }
        fn prepare_data(&mut self) -> Result<(), String> {
            self.calls.push("prepare".into());
            Ok(())
        }
        fn store_token(&mut self, token: &Secret, bot: &BotInfo) -> Result<(), String> {
            assert_eq!(token.expose(), TOKEN);
            self.calls.push(format!("store:{}", bot.label()));
            Ok(())
        }
        fn users(&mut self) -> Vec<AuthorizedUser> {
            self.users.clone()
        }
        fn pair_admin(&mut self) -> Result<(), String> {
            self.calls.push("pair".into());
            if self.pair_failures > 0 {
                self.pair_failures -= 1;
                return Err("no valid code arrived".into());
            }
            self.users.push(AuthorizedUser::new(123456789, "alice", UserRole::Admin, 1));
            Ok(())
        }
        fn add_admin(&mut self, telegram_id: i64) -> Result<(), String> {
            self.calls.push(format!("add:{telegram_id}"));
            self.users.push(AuthorizedUser::new(telegram_id, "", UserRole::Admin, 1));
            Ok(())
        }
        fn install_files(&mut self) -> Result<(), String> {
            self.calls.push("files".into());
            Ok(())
        }
        fn register_service(&mut self) -> Result<(), String> {
            self.calls.push("register".into());
            Ok(())
        }
        fn start_service(&mut self) -> Result<(), String> {
            self.calls.push("start".into());
            if self.start_fails { Err("error 1053".into()) } else { Ok(()) }
        }
        fn wait_for_tray(&mut self) -> String {
            self.calls.push("tray".into());
            "running".into()
        }
    }

    fn calls(env: &FakeEnv) -> String {
        env.calls.join(",")
    }

    #[test]
    fn full_interactive_install() {
        // Tailscale is fine (no question) -> install? -> token (pasted with spaces) -> pairing.
        let mut io = ScriptedIo::new(&["", &format!(" {TOKEN} \n")]);
        let mut env = FakeEnv::default();
        let end = run_wizard(&mut io, &mut env, WizardOptions::default()).unwrap();
        assert_eq!(end, WizardEnd::Done { ok: true });
        assert_eq!(calls(&env), "tailscale,verify,prepare,store:@ExampleBot,pair,files,register,start,tray");
        let t = io.text();
        assert!(t.contains("STEP 1 OF 5  ·  Tailscale") && t.contains("STEP 5 OF 5  ·  Start"), "{t}");
        assert!(t.contains("● Connected · 100.64.0.5") && t.contains("alice@example.com") && t.contains("1.90.4"));
        assert!(t.contains("@BotFather") && t.contains("/newbot"), "BotFather guidance");
        assert!(t.contains("Bot token") && !t.contains("hidden"), "the token is typed visibly");
        assert!(t.contains("alice (123456789, Admin)"), "{t}");
        assert!(t.contains("connected · alice@example.com · 100.64.0.5"), "Tailscale in the summary");
        assert!(!t.contains(TOKEN), "the token is never printed");
        assert!(!t.to_lowercase().contains("predator"));
    }

    #[test]
    fn missing_tailscale_can_be_installed_or_skipped() {
        // Not installed -> open the download page -> check again (now connected) -> install.
        let mut env = FakeEnv { tailscale: vec![TailscaleCheck::default(), connected()], ..Default::default() };
        let mut io = ScriptedIo::new(&["1", "2", "", TOKEN]);
        assert_eq!(run_wizard(&mut io, &mut env, WizardOptions::default()).unwrap(), WizardEnd::Done { ok: true });
        assert!(calls(&env).starts_with(&format!("tailscale,open:{},tailscale,verify", ts::DOWNLOAD_URL)));
        assert!(io.text().contains("Tailscale is not installed"));

        // ... or continue without it: everything else is installed.
        let mut env = FakeEnv { tailscale: vec![TailscaleCheck::default()], ..Default::default() };
        let mut io = ScriptedIo::new(&["3", "", TOKEN]);
        assert_eq!(run_wizard(&mut io, &mut env, WizardOptions::default()).unwrap(), WizardEnd::Done { ok: true });
        assert!(calls(&env).ends_with("files,register,start,tray"));
        assert!(io.text().contains("not installed (/tailscale commands are unavailable)"));

        // ... or cancel: nothing is done.
        let mut env = FakeEnv { tailscale: vec![TailscaleCheck::default()], ..Default::default() };
        let mut io = ScriptedIo::new(&["x", "0"]);
        assert_eq!(run_wizard(&mut io, &mut env, WizardOptions::default()).unwrap(), WizardEnd::Cancelled);
        assert_eq!(calls(&env), "tailscale");
        assert!(io.text().contains("Please type one of the numbers shown."));
    }

    #[test]
    fn signed_out_tailscale_opens_the_sign_in() {
        let url = "https://login.tailscale.com/a/abc123";
        let mut env = FakeEnv { tailscale: vec![signed_out(Some(url)), connected()], ..Default::default() };
        let mut io = ScriptedIo::new(&["1", "2", "n"]);
        assert_eq!(run_wizard(&mut io, &mut env, WizardOptions::default()).unwrap(), WizardEnd::Cancelled);
        assert_eq!(calls(&env), format!("tailscale,open:{url},tailscale"));
        assert!(io.text().contains("not signed in"));
        let mut env = FakeEnv { tailscale: vec![signed_out(None)], ..Default::default() };
        let mut io = ScriptedIo::new(&["1", "0"]);
        assert_eq!(run_wizard(&mut io, &mut env, WizardOptions::default()).unwrap(), WizardEnd::Cancelled);
        assert_eq!(calls(&env), "tailscale,open-app");
    }

    #[test]
    fn cancel_paths() {
        let mut env = FakeEnv::default();
        let mut io = ScriptedIo::new(&["n"]);
        assert_eq!(run_wizard(&mut io, &mut env, WizardOptions::default()).unwrap(), WizardEnd::Cancelled);
        assert_eq!(calls(&env), "tailscale", "nothing changed before the confirmation");
        // Empty token = cancel.
        let mut env = FakeEnv::default();
        let mut io = ScriptedIo::new(&["y", ""]);
        assert_eq!(run_wizard(&mut io, &mut env, WizardOptions::default()).unwrap(), WizardEnd::Cancelled);
        assert_eq!(calls(&env), "tailscale");
        // End of input at the first question.
        let mut io = ScriptedIo::new(&[]);
        assert_eq!(run_wizard(&mut io, &mut env, WizardOptions::default()).unwrap(), WizardEnd::Cancelled);
    }

    #[test]
    fn bad_tokens_are_asked_again() {
        let mut env = FakeEnv { verify_fails: 1, ..Default::default() };
        let mut io = ScriptedIo::new(&["y", "not-a-token", TOKEN, TOKEN]);
        assert_eq!(run_wizard(&mut io, &mut env, WizardOptions::default()).unwrap(), WizardEnd::Done { ok: true });
        let t = io.text();
        assert!(t.contains("does not look like a bot token"));
        assert!(t.contains("401 Unauthorized"));
        // Too many attempts.
        let mut io = ScriptedIo::new(&["x", "x", "x", "x", "x"]);
        let mut verify = |_: &str| -> Result<BotInfo, String> { unreachable!() };
        assert!(ask_token(&mut io, &mut verify).unwrap_err().contains("5 attempts"));
    }

    #[test]
    fn stored_token_and_users_are_kept() {
        let mut env = FakeEnv {
            stored: Some(Some("ExampleBot".into())),
            users: vec![AuthorizedUser::new(123456789, "alice", UserRole::Admin, 1)],
            ..Default::default()
        };
        // install? keep token? pair another? -> no.
        let mut io = ScriptedIo::new(&["", "", ""]);
        assert_eq!(run_wizard(&mut io, &mut env, WizardOptions::default()).unwrap(), WizardEnd::Done { ok: true });
        assert_eq!(calls(&env), "tailscale,prepare,files,register,start,tray");
        assert!(io.text().contains("@ExampleBot"));
    }

    #[test]
    fn an_earlier_version_is_taken_over() {
        let mut env = FakeEnv { earlier: Some("service, program folder".into()), ..Default::default() };
        // install? keep the token taken over? pair another? -> no.
        let mut io = ScriptedIo::new(&["", "", ""]);
        assert_eq!(run_wizard(&mut io, &mut env, WizardOptions::default()).unwrap(), WizardEnd::Done { ok: true });
        assert_eq!(calls(&env), "tailscale,take-over,prepare,files,register,start,tray");
        assert!(io.text().contains("An earlier version of Vigil is installed"));
        // Declined: the earlier version stays untouched.
        let mut env = FakeEnv { earlier: Some("service".into()), ..Default::default() };
        let mut io = ScriptedIo::new(&["n"]);
        assert_eq!(run_wizard(&mut io, &mut env, WizardOptions::default()).unwrap(), WizardEnd::Cancelled);
        assert_eq!(calls(&env), "tailscale");
    }

    #[test]
    fn failed_pairing_offers_retry_and_continue() {
        let mut env = FakeEnv { pair_failures: 2, ..Default::default() };
        // install, token, pair fails -> retry (fails again) -> no retry -> continue? yes
        let mut io = ScriptedIo::new(&["", TOKEN, "y", "n", "y"]);
        assert_eq!(run_wizard(&mut io, &mut env, WizardOptions::default()).unwrap(), WizardEnd::Done { ok: true });
        assert_eq!(env.calls.iter().filter(|c| *c == "pair").count(), 2);
        assert!(io.text().contains("No Telegram account is paired yet"));
        // ... or stop there.
        let mut env = FakeEnv { pair_failures: 1, ..Default::default() };
        let mut io = ScriptedIo::new(&["", TOKEN, "n", "n"]);
        assert_eq!(run_wizard(&mut io, &mut env, WizardOptions::default()).unwrap(), WizardEnd::Cancelled);
        assert!(!env.calls.contains(&"files".to_string()));
    }

    #[test]
    fn service_start_failure_is_reported() {
        let mut env = FakeEnv { start_fails: true, ..Default::default() };
        let mut io = ScriptedIo::new(&["", TOKEN]);
        assert_eq!(run_wizard(&mut io, &mut env, WizardOptions::default()).unwrap(), WizardEnd::Done { ok: false });
        assert!(io.text().contains("Installed, not running"));
        assert!(!calls(&env).contains("tray"));
    }

    #[test]
    fn unattended_install() {
        let opts = || WizardOptions { token: Some(Secret::new(TOKEN.into())), telegram_id: Some(42), yes: true };
        // Without Tailscale: noted, not asked.
        let mut env = FakeEnv { tailscale: vec![TailscaleCheck::default()], ..Default::default() };
        let mut io = ScriptedIo::new(&[]);
        assert_eq!(run_wizard(&mut io, &mut env, opts()).unwrap(), WizardEnd::Done { ok: true });
        assert_eq!(calls(&env), "tailscale,verify,prepare,store:@ExampleBot,add:42,files,register,start,tray");
        assert!(io.text().contains("Continuing without Tailscale"));
        // Missing pieces are refused before anything happens.
        let mut env = FakeEnv::default();
        let no_id = WizardOptions { telegram_id: None, ..opts() };
        assert!(run_wizard(&mut io, &mut env, no_id).unwrap_err().contains("--telegram-id"));
        let no_token = WizardOptions { token: None, ..opts() };
        assert!(run_wizard(&mut io, &mut env, no_token).unwrap_err().contains("--token-file"));
        assert!(env.calls.is_empty());
        assert_eq!(unattended_problem(&WizardOptions { yes: true, ..Default::default() }, true, true), None);
        assert_eq!(unattended_problem(&WizardOptions::default(), false, false), None);
        // A broken token file is refused.
        let bad = WizardOptions { token: Some(Secret::new("garbage".into())), ..opts() };
        assert!(run_wizard(&mut io, &mut env, bad).unwrap_err().contains("token file"));
        // An earlier version provides the token and users.
        let mut env = FakeEnv { earlier: Some("service".into()), ..Default::default() };
        let opts = WizardOptions { yes: true, ..Default::default() };
        assert_eq!(run_wizard(&mut io, &mut env, opts).unwrap(), WizardEnd::Done { ok: true });
        assert!(calls(&env).starts_with("tailscale,take-over,prepare,files"), "{}", calls(&env));
    }

    #[test]
    fn labels() {
        assert_eq!(bot().label(), "@ExampleBot");
        assert_eq!(BotInfo { username: None, name: "X".into() }.label(), "X");
        assert_eq!(clean_token(&Secret::new(" 1:a b\r\n".into())).expose(), "1:ab");
        assert_eq!(users_line(&[]), "none");
    }
}
