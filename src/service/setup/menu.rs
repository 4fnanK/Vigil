//! The management menu (service installed), written against [`Io`] and [`MenuEnv`] like the
//! wizard so every choice is tested with scripted input. The options are numbered without gaps;
//! "Update" is listed only while the running program differs from the installed one.

use std::path::PathBuf;

use super::super::winsec::Secret;
use super::io::{Io, ask_yes_no};
use super::style::{self, Tone};
use super::wizard::{BotInfo, ask_token, clean_token};
use crate::telegram::api::is_valid_token_format;

/// What the menu header shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MenuState {
    /// `Running`, `Stopped`, ...
    pub service: String,
    pub running: bool,
    pub bot: Option<String>,
    pub users: usize,
    pub install_dir: PathBuf,
    pub installed_version: Option<String>,
    /// The running program differs from the installed one ("Update" is offered).
    pub update_available: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuChoice {
    Status,
    Pair,
    Users,
    Token,
    OpenBot,
    Update,
    Uninstall,
    Exit,
}

/// The numbered options, in order (option `n` is `items[n - 1]`; 0 is Exit).
pub(crate) fn menu_items(update_available: bool) -> Vec<MenuChoice> {
    let mut v = vec![MenuChoice::Status, MenuChoice::Pair, MenuChoice::Users, MenuChoice::Token, MenuChoice::OpenBot];
    if update_available {
        v.push(MenuChoice::Update);
    }
    v.push(MenuChoice::Uninstall);
    v
}

/// Parse the typed choice against the options shown.
pub(crate) fn parse_choice(input: &str, items: &[MenuChoice]) -> Option<MenuChoice> {
    let a = input.trim();
    if matches!(a, "0" | "q" | "Q" | "exit") {
        return Some(MenuChoice::Exit);
    }
    let n = a.parse::<usize>().ok().filter(|n| *n >= 1)?;
    items.get(n - 1).copied()
}

fn label(choice: MenuChoice) -> String {
    match choice {
        MenuChoice::Status => "Status".into(),
        MenuChoice::Pair => "Pair a Telegram account".into(),
        MenuChoice::Users => "Telegram users (list / remove)".into(),
        MenuChoice::Token => "Change the bot token".into(),
        MenuChoice::OpenBot => "Open the bot in Telegram".into(),
        MenuChoice::Update => format!("Update the installed program to {}", crate::VERSION),
        MenuChoice::Uninstall => "Uninstall Vigil".into(),
        MenuChoice::Exit => "Exit".into(),
    }
}

/// Header and options.
pub(crate) fn menu_text(st: &MenuState) -> String {
    let version = st.installed_version.as_deref().map(|v| format!("  ·  version {v}")).unwrap_or_default();
    let mut lines = vec![
        style::banner("Manage", &format!("Installed in {}{version}", st.install_dir.display())),
        String::new(),
        style::row("Service", &style::dot(if st.running { Tone::Good } else { Tone::Bad }, &st.service)),
        style::row("Bot", &st.bot.as_deref().map(|b| format!("@{b}")).unwrap_or_else(|| "unknown".into())),
        style::row(
            "Telegram users",
            &match st.users {
                0 => "none paired yet".to_string(),
                1 => "1 paired".to_string(),
                n => format!("{n} paired"),
            },
        ),
    ];
    if st.update_available {
        lines.push(String::new());
        lines.push(style::warn(&format!("This file is version {}; choose Update to install it.", crate::VERSION)));
    }
    lines.push(String::new());
    for (i, item) in menu_items(st.update_available).into_iter().enumerate() {
        lines.push(style::choice(&(i + 1).to_string(), &label(item)));
    }
    lines.push(style::choice("0", &label(MenuChoice::Exit)));
    lines.join("\n")
}

/// A numeric Telegram user id (positive).
pub(crate) fn parse_user_id(input: &str) -> Option<i64> {
    input.trim().parse::<i64>().ok().filter(|id| *id > 0)
}

/// Everything the menu does to the machine.
pub(crate) trait MenuEnv {
    fn state(&mut self) -> MenuState;
    fn status(&mut self) -> Result<(), String>;
    fn pair(&mut self, admin: bool) -> Result<(), String>;
    fn list_users(&mut self) -> Result<(), String>;
    fn remove_user(&mut self, id: i64) -> Result<(), String>;
    fn add_admin(&mut self, id: i64) -> Result<(), String>;
    fn verify_token(&mut self, token: &str) -> Result<BotInfo, String>;
    fn store_token(&mut self, token: &Secret, bot: &BotInfo) -> Result<(), String>;
    fn service_running(&mut self) -> bool;
    fn restart_service(&mut self) -> Result<(), String>;
    fn update(&mut self) -> Result<(), String>;
    /// Open the bot chat in the user's browser; returns the link.
    fn open_bot(&mut self) -> Result<String, String>;
    /// Remove everything (service, tray, program folder, Installed apps entry; the data folder
    /// with `purge_data`).
    /// `Ok(None)` = removed; `Ok(Some(problem))` = the service is gone but a later step failed
    /// (e.g. the audit policy was not restored); `Err` = the service is still installed.
    fn uninstall(&mut self, purge_data: bool) -> Result<Option<String>, String>;
}

/// How the menu was left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuExit {
    /// 0 / Exit, or end of input.
    Exit,
    /// The program was uninstalled (the window should stay open so the result can be read).
    Uninstalled,
}

/// Show the menu until Exit, end of input or a completed uninstall.
pub(crate) fn run_menu(io: &mut dyn Io, env: &mut dyn MenuEnv) -> MenuExit {
    loop {
        let st = env.state();
        io.say(&menu_text(&st));
        let Some(answer) = io.ask(&style::prompt("Choose an option:")) else { return MenuExit::Exit };
        let Some(choice) = parse_choice(&answer, &menu_items(st.update_available)) else {
            io.say(&style::note("Please type one of the numbers shown."));
            continue;
        };
        let result = match choice {
            MenuChoice::Exit => return MenuExit::Exit,
            MenuChoice::Status => env.status(),
            MenuChoice::Pair => pair(io, env),
            MenuChoice::Users => users(io, env),
            MenuChoice::Token => change_token(io, env),
            MenuChoice::Update => update(io, env),
            MenuChoice::OpenBot => env.open_bot().map(|link| io.say(&style::done(&format!("Opened {link}")))),
            MenuChoice::Uninstall => match uninstall(io, env) {
                Ok(true) => return MenuExit::Uninstalled,
                Ok(false) => Ok(()),
                Err(e) => Err(e),
            },
        };
        if let Err(e) = result {
            io.say(&style::fail(&e));
        }
    }
}

fn pair(io: &mut dyn Io, env: &mut dyn MenuEnv) -> Result<(), String> {
    io.say(&style::section("Pair a Telegram account"));
    io.say(&style::note(
        "A one-time code is shown. The person sends /pair CODE to the bot in a private chat (or\n\
         opens the link) and gets access. The code expires after 10 minutes and works only once.",
    ));
    let Some(admin) = ask_yes_no(io, "Make this account an Admin (can also remove users)?", false) else {
        return Ok(());
    };
    env.pair(admin)
}

fn users(io: &mut dyn Io, env: &mut dyn MenuEnv) -> Result<(), String> {
    io.say(&style::section("Telegram users"));
    env.list_users()?;
    let Some(answer) = io.ask(&style::prompt("User id to remove (Enter goes back):")) else {
        return Ok(());
    };
    if answer.trim().is_empty() {
        return Ok(());
    }
    let id = parse_user_id(&answer).ok_or_else(|| format!("'{}' is not a numeric Telegram user id", answer.trim()))?;
    if ask_yes_no(io, &format!("Remove Telegram user {id}? It loses access immediately."), false) != Some(true) {
        return Ok(());
    }
    env.remove_user(id)
}

fn change_token(io: &mut dyn Io, env: &mut dyn MenuEnv) -> Result<(), String> {
    io.say(&style::section("Change the bot token"));
    io.say(&style::note(
        "Paired users stay authorized. With the token of a DIFFERENT bot, everyone must open the\n\
         new bot and press Start once, otherwise Telegram cannot deliver its messages.",
    ));
    let mut verify = |t: &str| env.verify_token(t);
    let Some((token, bot)) = ask_token(io, &mut verify)? else { return Ok(()) };
    env.store_token(&token, &bot)?;
    drop(token);
    io.say(&style::done(&format!("Token saved for {}.", bot.label())));
    if env.service_running() {
        if ask_yes_no(io, "Restart the service now so it uses the new token?", true) == Some(true) {
            env.restart_service()?;
            io.say(&style::done("Service restarted."));
        } else {
            io.say(&style::note("The service keeps the previous token until it restarts."));
        }
    }
    Ok(())
}

fn update(io: &mut dyn Io, env: &mut dyn MenuEnv) -> Result<(), String> {
    io.say(&style::section("Update"));
    io.say(&style::note(&format!(
        "The service and the tray icon stop for a few seconds, then version {} starts.",
        crate::VERSION
    )));
    if ask_yes_no(io, "Update now?", true) != Some(true) {
        return Ok(());
    }
    env.update()?;
    io.say(&style::done("Update complete."));
    Ok(())
}

/// Confirm and remove Vigil. `Ok(true)` = uninstalled.
fn uninstall(io: &mut dyn Io, env: &mut dyn MenuEnv) -> Result<bool, String> {
    match confirm_uninstall(io) {
        Some(purge) => finish_uninstall(io, env, purge),
        None => Ok(false),
    }
}

/// Explain and ask. `Some(delete the data folder too)`; `None` = do not uninstall.
pub(crate) fn confirm_uninstall(io: &mut dyn Io) -> Option<bool> {
    io.say(&style::section("Uninstall Vigil"));
    io.say(&style::note(
        "This stops and removes the service and the tray icon, deletes the program folder and the\n\
         entry in Installed apps, and restores the original logon audit policy.",
    ));
    if ask_yes_no(io, "Uninstall Vigil?", false) != Some(true) {
        return None;
    }
    ask_yes_no(io, "Also delete the bot token, Telegram users, settings and logs? (No keeps them)", true)
}

/// Remove (already confirmed) and report.
pub(crate) fn finish_uninstall(io: &mut dyn Io, env: &mut dyn MenuEnv, purge: bool) -> Result<bool, String> {
    match env.uninstall(purge)? {
        None => io.say(&style::done("Vigil was removed from this PC.")),
        // The service is gone, so the menu (which manages it) ends either way.
        Some(problem) => {
            io.say(&style::warn(&problem));
            io.say(&style::done("Vigil was removed, but see the warning above."));
        }
    }
    Ok(true)
}

/// `--yes` on an installed PC: update when this program is newer/different, then apply
/// `--token-file` and `--telegram-id`, then show the status. Never asks anything.
pub(crate) fn run_unattended(
    io: &mut dyn Io,
    env: &mut dyn MenuEnv,
    token: Option<Secret>,
    telegram_id: Option<i64>,
) -> Result<(), String> {
    let st = env.state();
    if st.update_available {
        io.say(&style::note(&format!("Updating the installed program to version {}...", crate::VERSION)));
        env.update()?;
    }
    if let Some(token) = token {
        let token = clean_token(&token);
        if !is_valid_token_format(token.expose()) {
            return Err("The token file does not contain a valid bot token (123456789:AAH...).".into());
        }
        let bot = env.verify_token(token.expose())?;
        env.store_token(&token, &bot)?;
        io.say(&format!("Token stored for {}.", bot.label()));
        if env.service_running() {
            env.restart_service()?;
            io.say("Service restarted.");
        }
    }
    if let Some(id) = telegram_id {
        env.add_admin(id)?;
        io.say(&format!("Telegram user {id} is authorized (Admin)."));
    }
    env.status()
}

#[cfg(test)]
mod tests {
    use super::super::io::ScriptedIo;
    use super::super::wizard::tests::{TOKEN, bot};
    use super::*;

    #[derive(Default)]
    struct FakeMenu {
        calls: Vec<String>,
        update_available: bool,
        running: bool,
        fail_remove: bool,
        /// `Some(Ok(problem))` = removed with a problem; `Some(Err(e))` = not removed.
        uninstall_result: Option<Result<String, String>>,
    }

    impl MenuEnv for FakeMenu {
        fn state(&mut self) -> MenuState {
            MenuState {
                service: "Running".into(),
                running: true,
                bot: Some("ExampleBot".into()),
                users: 1,
                install_dir: PathBuf::from(r"C:\Program Files\Vigil"),
                installed_version: Some("1.0.0".into()),
                update_available: self.update_available,
            }
        }
        fn status(&mut self) -> Result<(), String> {
            self.calls.push("status".into());
            Ok(())
        }
        fn pair(&mut self, admin: bool) -> Result<(), String> {
            self.calls.push(format!("pair:{admin}"));
            Ok(())
        }
        fn list_users(&mut self) -> Result<(), String> {
            self.calls.push("list".into());
            Ok(())
        }
        fn remove_user(&mut self, id: i64) -> Result<(), String> {
            self.calls.push(format!("remove:{id}"));
            if self.fail_remove { Err(crate::config::LAST_ADMIN_ERROR.into()) } else { Ok(()) }
        }
        fn add_admin(&mut self, id: i64) -> Result<(), String> {
            self.calls.push(format!("add:{id}"));
            Ok(())
        }
        fn verify_token(&mut self, _token: &str) -> Result<BotInfo, String> {
            self.calls.push("verify".into());
            Ok(bot())
        }
        fn store_token(&mut self, token: &Secret, _bot: &BotInfo) -> Result<(), String> {
            assert_eq!(token.expose(), TOKEN);
            self.calls.push("store".into());
            Ok(())
        }
        fn service_running(&mut self) -> bool {
            self.running
        }
        fn restart_service(&mut self) -> Result<(), String> {
            self.calls.push("restart".into());
            Ok(())
        }
        fn update(&mut self) -> Result<(), String> {
            self.calls.push("update".into());
            Ok(())
        }
        fn open_bot(&mut self) -> Result<String, String> {
            self.calls.push("open".into());
            Ok("https://t.me/ExampleBot".into())
        }
        fn uninstall(&mut self, purge_data: bool) -> Result<Option<String>, String> {
            self.calls.push(format!("uninstall:{purge_data}"));
            match self.uninstall_result.clone() {
                None => Ok(None),
                Some(Ok(problem)) => Ok(Some(problem)),
                Some(Err(e)) => Err(e),
            }
        }
    }

    #[test]
    fn choices() {
        let plain = menu_items(false);
        let with_update = menu_items(true);
        assert_eq!(parse_choice(" 1 ", &plain), Some(MenuChoice::Status));
        assert_eq!(parse_choice("5", &plain), Some(MenuChoice::OpenBot));
        assert_eq!(parse_choice("6", &plain), Some(MenuChoice::Uninstall), "no gap without an update");
        assert_eq!(parse_choice("7", &plain), None);
        assert_eq!(parse_choice("6", &with_update), Some(MenuChoice::Update));
        assert_eq!(parse_choice("7", &with_update), Some(MenuChoice::Uninstall));
        assert_eq!(parse_choice("0", &plain), Some(MenuChoice::Exit));
        assert_eq!(parse_choice("", &plain), None);
        assert_eq!(parse_choice("-1", &plain), None);
        assert_eq!(parse_user_id(" 123456789 "), Some(123456789));
        assert_eq!(parse_user_id("-5"), None);
        assert_eq!(parse_user_id("abc"), None);
        let st = MenuState { running: true, service: "Running".into(), ..Default::default() };
        let t = menu_text(&st);
        for item in [
            "[1]  Status",
            "[2]  Pair a Telegram account",
            "[3]  Telegram users",
            "[4]  Change the bot token",
            "[5]  Open the bot",
            "[6]  Uninstall Vigil",
            "[0]  Exit",
        ] {
            assert!(t.contains(item), "{item}\n{t}");
        }
        assert!(t.contains("● Running") && t.contains("none paired yet") && !t.contains("Update"));
        let t = menu_text(&MenuState { update_available: true, users: 2, ..Default::default() });
        assert!(t.contains("[6]  Update the installed program") && t.contains("[7]  Uninstall Vigil"), "{t}");
        assert!(t.contains("2 paired"));
    }

    #[test]
    fn menu_actions() {
        let mut env = FakeMenu { running: true, ..Default::default() };
        let mut io = ScriptedIo::new(&[
            "1", // status
            "2",
            "y", // pair as admin
            "3",
            "123456789",
            "y", // remove a user
            "3",
            "", // list only
            "4",
            TOKEN,
            "",  // token + restart
            "5", // open bot
            "7", // not offered -> retry message
            "x",
            "0",
        ]);
        assert_eq!(run_menu(&mut io, &mut env), MenuExit::Exit);
        assert_eq!(env.calls.join(","), "status,pair:true,list,remove:123456789,list,verify,store,restart,open");
        assert!(io.text().contains("Please type one of the numbers shown."));
        assert!(!io.text().contains(TOKEN));
    }

    #[test]
    fn errors_are_shown_and_the_menu_continues() {
        let mut env = FakeMenu { fail_remove: true, ..Default::default() };
        let mut io = ScriptedIo::new(&["3", "123456789", "y", "3", "abc", "0"]);
        assert_eq!(run_menu(&mut io, &mut env), MenuExit::Exit);
        let t = io.text();
        assert!(t.contains("The last admin cannot be removed"), "{t}");
        assert!(t.contains("is not a numeric Telegram user id"));
    }

    #[test]
    fn update_and_uninstall() {
        let mut env = FakeMenu { update_available: true, ..Default::default() };
        let mut io = ScriptedIo::new(&["6", "", "7", "n", "7", "y", "y"]);
        assert_eq!(run_menu(&mut io, &mut env), MenuExit::Uninstalled);
        assert_eq!(env.calls.join(","), "update,uninstall:true");
        assert!(io.text().contains("was removed"));
        // End of input leaves the menu.
        let mut io = ScriptedIo::new(&[]);
        assert_eq!(run_menu(&mut io, &mut FakeMenu::default()), MenuExit::Exit);
    }

    #[test]
    fn uninstall_with_problems_or_failure() {
        // Removed, but the audit policy was not restored: the menu ends and says so.
        let mut env = FakeMenu { uninstall_result: Some(Ok("audit policy NOT restored".into())), ..Default::default() };
        let mut io = ScriptedIo::new(&["6", "y", "n"]);
        assert_eq!(run_menu(&mut io, &mut env), MenuExit::Uninstalled);
        assert_eq!(env.calls.join(","), "uninstall:false");
        let t = io.text();
        assert!(t.contains("audit policy NOT restored") && t.contains("see the warning above"), "{t}");
        // The service could not be removed: an error, and the menu stays.
        let mut env =
            FakeMenu { uninstall_result: Some(Err("Cannot delete the service".into())), ..Default::default() };
        let mut io = ScriptedIo::new(&["6", "y", "", "0"]);
        assert_eq!(run_menu(&mut io, &mut env), MenuExit::Exit);
        let t = io.text();
        assert!(t.contains("Cannot delete the service") && !t.contains("was removed"), "{t}");
        assert_eq!(env.calls.join(","), "uninstall:true", "the data folder goes by default");
        // Declined, or no answer to the data question: nothing happens.
        let mut env = FakeMenu::default();
        let mut io = ScriptedIo::new(&["6", "n", "6", "y"]);
        assert_eq!(run_menu(&mut io, &mut env), MenuExit::Exit);
        assert!(env.calls.is_empty(), "{:?}", env.calls);
    }

    #[test]
    fn unattended_management() {
        let mut env = FakeMenu { update_available: true, running: true, ..Default::default() };
        let mut io = ScriptedIo::new(&[]);
        run_unattended(&mut io, &mut env, Some(Secret::new(format!("{TOKEN}\n"))), Some(42)).unwrap();
        assert_eq!(env.calls.join(","), "update,verify,store,restart,add:42,status");
        let mut env = FakeMenu::default();
        run_unattended(&mut io, &mut env, None, None).unwrap();
        assert_eq!(env.calls.join(","), "status");
        assert!(run_unattended(&mut io, &mut env, Some(Secret::new("bad".into())), None).is_err());
    }
}
