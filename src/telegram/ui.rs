//! Message/keyboard builders for every screen of the Telegram UI (pure functions).
//!
//! Every builder returns a [`Screen`] — Telegram HTML text plus an optional inline keyboard — and
//! performs no I/O, so the whole UI is unit-testable. Every dynamic value goes through
//! [`esc`] (truncate + strip control characters + HTML-escape).
//!
//! Style: `<emoji> <b>Title Case</b>` headings (the same layout as the alerts in
//! [`crate::notify::format`]), `Label: value` lines and sections separated by a blank line. One
//! emoji goes in front of each screen title, each section heading of the status and performance
//! screens, and each main-menu button; nowhere else is an emoji added for decoration. Body lines
//! use emoji only where they carry meaning: 🟢/🔴 (online/offline, on/off), 🟡 (in between) and
//! 🔒 (locked). Other buttons (Refresh, Back, Main Menu, Confirm/Cancel …) are plain text.
//!
//! Callback data scheme (all ≤ 64 bytes, see [`CallbackAction`]):
//! `nav:<screen>` · `ft:<feature index>` · `pw:<power action>` ·
//! `act:lock|logout|screenshot|shotwake` · `ts:up|down` · `cf:<nonce>` (confirm) · `cx:<nonce>`
//! (cancel) · `um:ls` (user list) · `um:rm:<telegram user id>` (remove a user, admins only).

use super::types::{InlineKeyboardButton, InlineKeyboardMarkup};
use crate::config::{AuthorizedUser, MAX_AUTHORIZED_USERS};
use crate::features::{Feature, FeatureSet};
use crate::notify::format::{esc, fmt_event_time, fmt_short_datetime, fmt_time_relative};
use crate::notify::{EventDetails, NotificationKind};
use crate::sys::perf::{DiskStats, GpuKind, MediaKind, PerfReport};
use crate::sys::screenshot::CapturedDesktop;
use crate::sys::{
    AcStatus, BatteryInfo, ConnectionType, InternetStatus, LOCK_VERIFY_TIMEOUT, LockReport, LockState, NetworkInfo,
    PowerAction, ServiceState, SessionInfo, SystemStatus, TailscaleOpResult, TailscaleStatus,
};
use crate::util::time::fmt_duration;

/// HTML text + optional inline keyboard.
pub type Screen = (String, Option<InlineKeyboardMarkup>);

/// Telegram's hard limit for `callback_data`.
pub const MAX_CALLBACK_DATA: usize = 64;
/// Longest nonce accepted in `cf:`/`cx:` callback data.
const MAX_NONCE_LEN: usize = 48;

/// Reply to unauthorized private messages (rate limited by the bot).
pub const ACCESS_DENIED: &str = "Access denied. This bot is private.";
/// Callback answer for unauthorized button presses.
pub const NOT_AUTHORIZED: &str = "Not authorized.";
/// Callback alert for a used, replaced or unknown confirmation.
pub const CONFIRMATION_INVALID: &str = "This confirmation is no longer valid.";
/// Callback answer for unrecognised callback data.
pub const UNKNOWN_BUTTON: &str = "Unknown button. Send /menu to open a fresh menu.";
/// Reply to an unknown slash command.
pub const UNKNOWN_COMMAND: &str = "Unknown command. Send /help for the list of commands.";
/// Reply when a Tailscale up/down is already running.
pub const TAILSCALE_BUSY: &str = "A Tailscale operation is already running.";
/// Reply when a screenshot is requested while another one is still being taken or sent.
pub const SCREENSHOT_BUSY: &str = "A screenshot is already being taken.";
/// Shown instead of running a state-changing button press that Telegram delivered from its
/// backlog (pressed while Vigil was offline / not polling).
pub const BACKLOG_IGNORED: &str =
    "Ignored a button press that was queued while Vigil was offline. Press it again if you still want this.";
/// The scope of the Power Management feature (every action it gates).
pub const POWER_MANAGEMENT_SCOPE: &str = "shutdown, restart, sleep, hibernate, lock and logout";
/// Reply to a pairing code (`/pair CODE`, `/start pair-CODE`) from an account that is paired.
pub const ALREADY_PAIRED: &str = "This Telegram account is already paired.";
/// Callback alert when a non-admin presses a remove button.
pub const ONLY_ADMINS: &str = "Only admins can remove users.";
/// Callback alert for an admin pressing remove on their own entry.
pub const CANNOT_REMOVE_SELF: &str = "You cannot remove your own account here. Ask another admin, or remove it on the PC \
     (Vigil.exe → Telegram users, or 'Vigil.exe users remove ID').";
/// How a new account is added (help, user list, `/pair` from a paired account).
pub const HOW_TO_PAIR: &str = "To add a Telegram account, start pairing on the PC (tray menu <b>Pair Telegram \
                               User…</b> or the setup menu), then send <code>/pair CODE</code> from the new account \
                               — or open the link shown on the PC.";

// Field limits (characters, before escaping).
const MAX_SHORT: usize = 64;
const MAX_MEDIUM: usize = 128;
const MAX_LONG: usize = 300;
const MAX_SESSIONS: usize = 10;
const MAX_HEALTH: usize = 3;
const MAX_STEPS: usize = 12;

// ───────────────────────────── callback data ─────────────────────────────

/// Screens reachable through `nav:*` callbacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Nav {
    Main,
    Status,
    Network,
    Battery,
    History,
    Features,
    Tailscale,
    Help,
    Performance,
}

impl Nav {
    pub const ALL: [Nav; 9] = [
        Nav::Main,
        Nav::Status,
        Nav::Network,
        Nav::Battery,
        Nav::History,
        Nav::Features,
        Nav::Tailscale,
        Nav::Help,
        Nav::Performance,
    ];

    /// Callback data (`nav:main`, ...).
    pub fn data(self) -> &'static str {
        match self {
            Nav::Main => "nav:main",
            Nav::Status => "nav:status",
            Nav::Network => "nav:net",
            Nav::Battery => "nav:bat",
            Nav::History => "nav:hist",
            Nav::Features => "nav:feat",
            Nav::Tailscale => "nav:ts",
            Nav::Help => "nav:help",
            Nav::Performance => "nav:perf",
        }
    }

    pub fn from_data(data: &str) -> Option<Nav> {
        Self::ALL.iter().copied().find(|n| n.data() == data)
    }
}

/// Every action a button can trigger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallbackAction {
    Nav(Nav),
    ToggleFeature(Feature),
    /// Request a power action (shows the confirmation dialog).
    Power(PowerAction),
    Lock,
    Logout,
    TailscaleUp,
    TailscaleDown,
    /// Take a screenshot and send it as a photo.
    Screenshot,
    /// Wake the display, then take a screenshot (offered when the screen was black).
    ScreenshotWake,
    /// Confirm the pending power action with this nonce.
    Confirm(String),
    /// Cancel the pending power action with this nonce.
    Cancel(String),
    /// Show (refresh) the list of authorized Telegram users.
    UsersRefresh,
    /// Remove this Telegram user id from the authorized users (admins only, immediate).
    RemoveUser(i64),
}

fn is_nonce(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_NONCE_LEN && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A positive Telegram user id written as plain digits (no sign, no leading zero).
fn parse_user_id(s: &str) -> Option<i64> {
    if s.is_empty() || s.len() > 19 || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<i64>().ok().filter(|id| *id > 0)
}

impl CallbackAction {
    /// Serialized callback data.
    pub fn data(&self) -> String {
        match self {
            CallbackAction::Nav(n) => n.data().to_string(),
            CallbackAction::ToggleFeature(f) => format!("ft:{}", f.index()),
            CallbackAction::Power(a) => format!("pw:{}", a.key()),
            CallbackAction::Lock => "act:lock".into(),
            CallbackAction::Logout => "act:logout".into(),
            CallbackAction::TailscaleUp => "ts:up".into(),
            CallbackAction::TailscaleDown => "ts:down".into(),
            CallbackAction::Screenshot => "act:screenshot".into(),
            CallbackAction::ScreenshotWake => "act:shotwake".into(),
            CallbackAction::Confirm(n) => format!("cf:{n}"),
            CallbackAction::Cancel(n) => format!("cx:{n}"),
            CallbackAction::UsersRefresh => "um:ls".into(),
            CallbackAction::RemoveUser(id) => format!("um:rm:{id}"),
        }
    }

    /// Strict parser: anything malformed or unknown yields `None`.
    pub fn parse(data: &str) -> Option<CallbackAction> {
        if data.is_empty() || data.len() > MAX_CALLBACK_DATA {
            return None;
        }
        let (prefix, rest) = data.split_once(':')?;
        match prefix {
            "nav" => Nav::from_data(data).map(CallbackAction::Nav),
            "ft" => {
                if rest.is_empty() || rest.len() > 2 || !rest.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                rest.parse::<usize>().ok().and_then(Feature::from_index).map(CallbackAction::ToggleFeature)
            }
            "pw" => PowerAction::from_key(rest).map(CallbackAction::Power),
            "act" => match rest {
                "lock" => Some(CallbackAction::Lock),
                "logout" => Some(CallbackAction::Logout),
                "screenshot" => Some(CallbackAction::Screenshot),
                "shotwake" => Some(CallbackAction::ScreenshotWake),
                _ => None,
            },
            "ts" => match rest {
                "up" => Some(CallbackAction::TailscaleUp),
                "down" => Some(CallbackAction::TailscaleDown),
                _ => None,
            },
            "cf" if is_nonce(rest) => Some(CallbackAction::Confirm(rest.to_string())),
            "cx" if is_nonce(rest) => Some(CallbackAction::Cancel(rest.to_string())),
            "um" => match rest.split_once(':') {
                None if rest == "ls" => Some(CallbackAction::UsersRefresh),
                Some(("rm", id)) => parse_user_id(id).map(CallbackAction::RemoveUser),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether pressing this button changes something on the PC or in the settings (or starts
    /// doing so, like opening a power confirmation) or takes a screenshot. Such presses are
    /// refused when Telegram delivers them from its backlog: a picture of the screen must not be
    /// taken hours after the press. Navigation and cancelling a confirmation are harmless.
    pub fn changes_state(&self) -> bool {
        match self {
            CallbackAction::Nav(_) | CallbackAction::Cancel(_) | CallbackAction::UsersRefresh => false,
            CallbackAction::ToggleFeature(_)
            | CallbackAction::Power(_)
            | CallbackAction::Lock
            | CallbackAction::Logout
            | CallbackAction::TailscaleUp
            | CallbackAction::TailscaleDown
            | CallbackAction::Screenshot
            | CallbackAction::ScreenshotWake
            | CallbackAction::Confirm(_)
            | CallbackAction::RemoveUser(_) => true,
        }
    }

    /// Callback data for log lines; confirmation nonces are never logged.
    pub fn log_label(&self) -> String {
        match self {
            CallbackAction::Confirm(_) => "cf:…".into(),
            CallbackAction::Cancel(_) => "cx:…".into(),
            other => other.data(),
        }
    }
}

fn btn(text: &str, action: CallbackAction) -> InlineKeyboardButton {
    InlineKeyboardButton::callback(text, action.data())
}

fn nav_btn(text: &str, nav: Nav) -> InlineKeyboardButton {
    InlineKeyboardButton::callback(text, nav.data())
}

/// `[Refresh] [Back]` for sub-screens.
fn refresh_back_row(nav: Nav) -> Vec<InlineKeyboardButton> {
    vec![nav_btn("Refresh", nav), nav_btn("Back", Nav::Main)]
}

fn back_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![vec![nav_btn("Back", Nav::Main)]])
}

/// Single `[Main Menu]` button.
pub fn menu_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![vec![nav_btn("Main Menu", Nav::Main)]])
}

fn refresh_back_keyboard(nav: Nav) -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![refresh_back_row(nav)])
}

// ───────────────────────────── shared helpers ─────────────────────────────

/// Human duration between two unix times (`unknown` if inconsistent).
fn since(start: i64, now: i64) -> String {
    if start <= 0 || start > now { "unknown".into() } else { fmt_duration((now - start) as u64) }
}

/// `5 minutes`, `1 minute`, `90 seconds`.
pub fn fmt_span_words(secs: u64) -> String {
    if secs >= 60 && secs.is_multiple_of(60) {
        let m = secs / 60;
        if m == 1 { "1 minute".into() } else { format!("{m} minutes") }
    } else if secs == 1 {
        "1 second".into()
    } else {
        format!("{secs} seconds")
    }
}

fn dry_run_banner() -> &'static str {
    "<i>Dry-run mode: power, lock, logout and Tailscale up/down are simulated.</i>"
}

/// The `State:` value: `🔒 Locked`, `Unlocked`, `No user signed in` or `Unknown`.
pub fn lock_state_text(state: LockState) -> &'static str {
    match state {
        LockState::Locked => "🔒 Locked",
        other => other.label(),
    }
}

// ───────────────────────────── main menu ─────────────────────────────

/// Data shown in the main menu header.
#[derive(Clone, Debug, Default)]
pub struct MenuView {
    pub computer: String,
    pub boot_unix: i64,
    pub now_unix: i64,
    /// Locked / unlocked, from the active user sessions.
    pub lock_state: LockState,
    pub dry_run: bool,
}

/// The main menu keyboard: one emoji in front of every button. The screens the navigation buttons
/// open (and the screenshot caption) carry the button's emoji on their title; the power buttons
/// open the ⚠️ confirmation.
pub fn main_keyboard() -> InlineKeyboardMarkup {
    use CallbackAction as A;
    InlineKeyboardMarkup::new(vec![
        vec![nav_btn("📊 Status", Nav::Status), nav_btn("⚡ Performance", Nav::Performance)],
        vec![nav_btn("🌐 Network", Nav::Network), nav_btn("🔋 Battery", Nav::Battery)],
        vec![nav_btn("📜 Login History", Nav::History), nav_btn("⚙️ Features", Nav::Features)],
        vec![btn("🔌 Shutdown", A::Power(PowerAction::Shutdown)), btn("🔄 Restart", A::Power(PowerAction::Restart))],
        vec![btn("💤 Sleep", A::Power(PowerAction::Sleep)), btn("🌙 Hibernate", A::Power(PowerAction::Hibernate))],
        vec![btn("🔒 Lock", A::Lock), btn("🚪 Log Out", A::Logout)],
        vec![nav_btn("🔗 Tailscale", Nav::Tailscale), btn("📸 Screenshot", A::Screenshot)],
        vec![nav_btn("❓ Help", Nav::Help)],
    ])
}

pub fn main_menu(v: &MenuView) -> Screen {
    let mut s = String::with_capacity(300);
    s.push_str("🖥️ <b>Vigil Remote Control</b>\n");
    s.push_str(&format!("\nComputer: <code>{}</code>", esc(&v.computer, MAX_SHORT)));
    s.push_str("\nStatus: 🟢 Online");
    s.push_str(&format!("\nState: {}", lock_state_text(v.lock_state)));
    s.push_str(&format!("\nUptime: {}", since(v.boot_unix, v.now_unix)));
    if v.dry_run {
        s.push_str("\n\n");
        s.push_str(dry_run_banner());
    }
    (s, Some(main_keyboard()))
}

// ───────────────────────────── system status ─────────────────────────────

/// Everything the System Status screen shows.
#[derive(Clone, Debug, Default)]
pub struct StatusView {
    pub sys: SystemStatus,
    /// Locked / unlocked, from the active user sessions.
    pub lock_state: LockState,
    /// Battery (`None` when Battery Information is switched off).
    pub battery: Option<Result<BatteryInfo, String>>,
    pub dry_run: bool,
    pub now_unix: i64,
    pub version: String,
    /// Live performance block (`None` when Performance Information is switched off).
    pub performance: Option<Result<PerfReport, String>>,
}

fn station_label(station: &str) -> String {
    let s = station.trim();
    if s.eq_ignore_ascii_case("console") {
        "Console".into()
    } else if s.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("rdp")) {
        "RDP".into()
    } else if s.is_empty() {
        "Unknown".into()
    } else {
        esc(s, MAX_SHORT)
    }
}

/// `• alice · Console · Active · 🔒 Locked` (the lock state of active sessions only).
fn session_line(si: &SessionInfo) -> String {
    let user = if si.user.trim().is_empty() { "(no user)" } else { si.user.as_str() };
    let mut line = format!("• {} · {} · {}", esc(user, MAX_SHORT), station_label(&si.station), esc(&si.state, 32));
    if let Some(addr) = si.client_address.as_deref().filter(|a| !a.trim().is_empty()) {
        line.push_str(&format!(" · from {}", esc(addr, MAX_SHORT)));
    }
    if si.state.trim().eq_ignore_ascii_case("active") {
        match si.locked {
            Some(true) => line.push_str(" · 🔒 Locked"),
            Some(false) => line.push_str(" · Unlocked"),
            None => {}
        }
    }
    line
}

/// The battery's charge, `85%` (`unknown` when not reported).
fn battery_percent(b: &BatteryInfo) -> String {
    b.percent.map(|p| format!("{}%", p.min(100))).unwrap_or_else(|| "unknown".into())
}

/// Where the power comes from, e.g. `Charging` or `On battery · 2h 10m left`.
fn power_source(b: &BatteryInfo) -> String {
    if b.full {
        return "Fully charged (plugged in)".into();
    }
    if b.charging {
        return "Charging".into();
    }
    if b.ac == AcStatus::Connected {
        return "Plugged in, not charging".into();
    }
    let on = if b.ac == AcStatus::Disconnected { "On battery" } else { "Discharging" };
    match b.seconds_left {
        Some(left) if left > 0 => format!("{on} · {} left", remaining(left)),
        _ => on.to_string(),
    }
}

/// One-line battery summary for the status screen, e.g. `85% · Charging`.
fn battery_summary(r: &Result<BatteryInfo, String>) -> String {
    match r {
        Ok(b) if !b.present => "None (AC power)".into(),
        Ok(b) => {
            let mut s = format!("{} · {}", battery_percent(b), power_source(b));
            if b.battery_saver {
                s.push_str(" · Battery saver on");
            }
            s
        }
        Err(e) => format!("Unavailable ({})", esc(e, MAX_MEDIUM)),
    }
}

/// `v1.1.0 · running for 2h 5m`.
fn vigil_line(version: &str, service_start_unix: i64, now: i64) -> String {
    let running = (service_start_unix > 0 && service_start_unix <= now)
        .then(|| format!("running for {}", fmt_duration((now - service_start_unix) as u64)));
    let version = version.trim();
    match (version.is_empty(), running) {
        (true, Some(r)) => r,
        (true, None) => "running".into(),
        (false, Some(r)) => format!("v{} · {r}", esc(version, 32)),
        (false, None) => format!("v{}", esc(version, 32)),
    }
}

pub fn status_screen(v: &StatusView) -> Screen {
    let st = &v.sys;
    let mut s = String::with_capacity(2048);
    s.push_str("📊 <b>System Status</b>\n");
    if v.dry_run {
        s.push('\n');
        s.push_str(dry_run_banner());
        s.push('\n');
    }
    s.push_str(&format!("\nComputer: <code>{}</code>", esc(&st.computer, MAX_SHORT)));
    s.push_str(&format!("\nState: {}", lock_state_text(v.lock_state)));
    if let Some(b) = &v.battery {
        s.push_str(&format!("\nBattery: {}", battery_summary(b)));
    }
    s.push_str(&format!("\nUptime: {}", since(st.boot_unix, v.now_unix)));
    let os = if st.os_version.trim().is_empty() { "Windows (version unknown)" } else { st.os_version.as_str() };
    s.push_str(&format!("\nOS: {}", esc(os, MAX_MEDIUM)));
    s.push_str(&format!("\nVigil: {}", vigil_line(&v.version, st.service_start_unix, v.now_unix)));

    s.push_str("\n\n👤 <b>Sessions</b>");
    if st.sessions.is_empty() {
        s.push_str("\nNo user is signed in.");
    } else {
        for si in st.sessions.iter().take(MAX_SESSIONS) {
            s.push('\n');
            s.push_str(&session_line(si));
        }
        if st.sessions.len() > MAX_SESSIONS {
            s.push_str(&format!("\n• … and {} more", st.sessions.len() - MAX_SESSIONS));
        }
    }
    match &v.performance {
        Some(Ok(p)) => {
            s.push_str("\n\n");
            s.push_str(&perf_block(p, MAX_STATUS_VOLUMES));
        }
        Some(Err(e)) => s.push_str(&format!("\n\n⚡ <b>Performance</b>\nUnavailable: {}", esc(e, MAX_LONG))),
        None => {}
    }
    (s, Some(refresh_back_keyboard(Nav::Status)))
}

// ───────────────────────────── performance ─────────────────────────────

/// Most drives listed on the performance screen / in the status screen (the rest are counted).
const MAX_PERF_VOLUMES: usize = 10;
const MAX_STATUS_VOLUMES: usize = 6;

/// `31.84 GB` — binary units, like Task Manager.
pub fn fmt_bytes(b: u64) -> String {
    const K: f64 = 1024.0;
    let v = b as f64;
    if v >= K * K * K * K {
        format!("{:.2} TB", v / (K * K * K * K))
    } else if v >= K * K * K {
        format!("{:.2} GB", v / (K * K * K))
    } else if v >= K * K {
        format!("{:.1} MB", v / (K * K))
    } else if v >= K {
        format!("{:.0} KB", v / K)
    } else {
        format!("{b} B")
    }
}

/// `731 B/s`, `7.77 KB/s`, `16.4 KB/s`, `120 MB/s` (three significant digits).
pub fn fmt_rate(bps: f64) -> String {
    let bps = if bps.is_finite() && bps > 0.0 { bps } else { 0.0 };
    if bps < 1000.0 {
        return format!("{bps:.0} B/s");
    }
    let mut v = bps / 1024.0;
    let units = ["KB/s", "MB/s", "GB/s"];
    for (i, unit) in units.iter().enumerate() {
        if v < 1000.0 || i + 1 == units.len() {
            return if v < 10.0 {
                format!("{v:.2} {unit}")
            } else if v < 100.0 {
                format!("{v:.1} {unit}")
            } else {
                format!("{v:.0} {unit}")
            };
        }
        v /= 1024.0;
    }
    format!("{v:.0} GB/s")
}

fn fmt_pct(v: f64) -> String {
    format!("{:.1}%", if v.is_finite() { v.clamp(0.0, 100.0) } else { 0.0 })
}

/// `74.9 °C (166.8 °F)`.
pub fn fmt_temp(c: f64) -> String {
    format!("{c:.1} °C ({:.1} °F)", crate::sys::perf::celsius_to_fahrenheit(c))
}

fn media_label(d: &DiskStats) -> String {
    let media = match d.media {
        MediaKind::Ssd => "SSD",
        MediaKind::Hdd => "HDD",
        MediaKind::Unknown => "Disk",
    };
    if d.bus.trim().is_empty() { media.to_string() } else { format!("{media} ({})", esc(&d.bus, 32)) }
}

/// Branch glyphs of a tree item: (`├`/`└`, continuation for its children).
fn branch(last: bool) -> (&'static str, &'static str) {
    if last { ("└", "   ") } else { ("├", "│  ") }
}

/// The performance tree (CPU, GPU, Memory, Temperature, Storage, Network): one section per
/// part, separated by a blank line, no trailing newline.
pub fn perf_block(r: &PerfReport, max_volumes: usize) -> String {
    let mut sections: Vec<String> = Vec::with_capacity(6);
    if let Some(c) = &r.cpu {
        sections.push(format!(
            "🧠 <b>CPU: {}</b>\n├ User: {}\n├ Kernel: {}\n└ Available: {}",
            fmt_pct(c.total_pct),
            fmt_pct(c.user_pct),
            fmt_pct(c.kernel_pct),
            fmt_pct(100.0 - c.total_pct)
        ));
    }
    if !r.gpus.is_empty() {
        let n = r.gpus.len() as f64;
        let avg = r.gpus.iter().map(|g| g.utilization_pct).sum::<f64>() / n;
        let max = r.gpus.iter().map(|g| g.utilization_pct).fold(0.0, f64::max);
        let mut s = format!("🎮 <b>GPU</b>\n├ Average: {}\n├ Maximum: {}", fmt_pct(avg), fmt_pct(max));
        for (i, g) in r.gpus.iter().enumerate() {
            let (b, cont) = branch(i + 1 == r.gpus.len());
            s.push_str(&format!("\n{b} GPU {} · {}: {}", g.index, esc(&g.name, MAX_SHORT), fmt_pct(g.utilization_pct)));
            if let Some(e) = g.busiest_engine.as_deref().filter(|e| !e.is_empty()) {
                s.push_str(&format!(" ({})", esc(e, 32)));
            }
            if let Some(t) = g.temperature_c {
                s.push_str(&format!(" · {t:.0} °C"));
            }
            if g.kind == GpuKind::Discrete && g.dedicated_total > 0 {
                s.push_str(&format!(
                    "\n{cont}└ Dedicated memory: {} / {}",
                    fmt_bytes(g.dedicated_used),
                    fmt_bytes(g.dedicated_total)
                ));
            } else if g.shared_used > 0 {
                s.push_str(&format!("\n{cont}└ Shared memory in use: {}", fmt_bytes(g.shared_used)));
            }
        }
        sections.push(s);
    }
    if let Some(m) = &r.memory {
        sections.push(format!(
            "💾 <b>Memory: {:.0}%</b>\n├ Total: {}\n├ Used: {}\n└ Available: {}",
            m.used_pct(),
            fmt_bytes(m.total),
            fmt_bytes(m.used()),
            fmt_bytes(m.available)
        ));
    }
    let mut sensors: Vec<(String, f64)> = Vec::new();
    for (i, z) in r.thermal_zones_c.iter().enumerate() {
        let name =
            if r.thermal_zones_c.len() == 1 { "Thermal zone".to_string() } else { format!("Thermal zone {}", i + 1) };
        sensors.push((name, *z));
    }
    for g in &r.gpus {
        if let Some(t) = g.temperature_c {
            sensors.push((format!("GPU {}", g.index), t));
        }
    }
    if sensors.is_empty() {
        sections.push("🌡️ <b>Temperature</b>\n└ <i>No temperature sensor reported by this PC</i>".into());
    } else {
        let avg = sensors.iter().map(|(_, t)| t).sum::<f64>() / sensors.len() as f64;
        let max = sensors.iter().map(|(_, t)| *t).fold(f64::MIN, f64::max);
        let list: Vec<String> = sensors.iter().map(|(n, t)| format!("{n} {t:.0} °C")).collect();
        sections.push(format!(
            "🌡️ <b>Temperature</b>\n├ Average: {}\n├ Maximum: {}\n└ Sensors: {}",
            fmt_temp(avg),
            fmt_temp(max),
            list.join(" · ")
        ));
    }
    if !r.volumes.is_empty() {
        let mut s = String::from("💽 <b>Storage</b>");
        let shown = r.volumes.len().min(max_volumes);
        let more = r.volumes.len() - shown;
        // activity and speed are per physical disk: shown once, under its first volume
        let mut disks_shown: Vec<u32> = Vec::new();
        for (i, v) in r.volumes.iter().take(shown).enumerate() {
            let (b, cont) = branch(i + 1 == shown && more == 0);
            let label = if v.label.trim().is_empty() { String::new() } else { format!(" {}", esc(&v.label, 32)) };
            s.push_str(&format!("\n{b} <b>{}:</b>{label} · {}", esc(&v.letter, 2), fmt_pct(v.used_pct())));
            s.push_str(&format!("\n{cont}├ Used: {}", fmt_bytes(v.used())));
            match &v.disk {
                Some(d) => {
                    s.push_str(&format!("\n{cont}├ Available: {}", fmt_bytes(v.free)));
                    let model = if d.model.trim().is_empty() {
                        String::new()
                    } else {
                        format!(" · {}", esc(&d.model, MAX_SHORT))
                    };
                    let first_on_disk = !disks_shown.contains(&d.number);
                    disks_shown.push(d.number);
                    match (d.active_pct, d.read_bps, d.write_bps) {
                        (Some(a), Some(rd), Some(wr)) if first_on_disk => {
                            s.push_str(&format!("\n{cont}├ {}{model}", media_label(d)));
                            s.push_str(&format!(
                                "\n{cont}└ Disk {} · Active {a:.0}% · Read {} · Write {}",
                                d.number,
                                fmt_rate(rd),
                                fmt_rate(wr)
                            ));
                        }
                        _ => s.push_str(&format!("\n{cont}└ {}{model}", media_label(d))),
                    }
                }
                None => s.push_str(&format!("\n{cont}└ Available: {}", fmt_bytes(v.free))),
            }
        }
        if more > 0 {
            s.push_str(&format!("\n└ … and {more} more"));
        }
        sections.push(s);
    }
    if !r.network.is_empty() {
        let sent: f64 = r.network.iter().map(|n| n.sent_bps).sum();
        let recv: f64 = r.network.iter().map(|n| n.received_bps).sum();
        let s = if r.network.len() == 1 {
            format!(
                "🌐 <b>Network</b> · {}\n├ Sent: {}\n└ Received: {}",
                esc(&r.network[0].name, MAX_SHORT),
                fmt_rate(sent),
                fmt_rate(recv)
            )
        } else {
            let mut s = format!("🌐 <b>Network</b>\n├ Sent: {}\n├ Received: {}", fmt_rate(sent), fmt_rate(recv));
            for (i, n) in r.network.iter().enumerate() {
                let (b, _) = branch(i + 1 == r.network.len());
                s.push_str(&format!(
                    "\n{b} {}: ↑ {} · ↓ {}",
                    esc(&n.name, MAX_SHORT),
                    fmt_rate(n.sent_bps),
                    fmt_rate(n.received_bps)
                ));
            }
            s
        };
        sections.push(s);
    }
    sections.join("\n\n")
}

/// `/performance`: the live snapshot.
pub fn performance_screen(r: &Result<PerfReport, String>, computer: &str) -> Screen {
    let mut s = format!("⚡ <b>Live Performance</b> · <code>{}</code>\n\n", esc(computer, MAX_SHORT));
    match r {
        Ok(p) => s.push_str(&perf_block(p, MAX_PERF_VOLUMES)),
        Err(e) => s.push_str(&format!("Could not measure the performance: {}", esc(e, MAX_LONG))),
    }
    (s, Some(refresh_back_keyboard(Nav::Performance)))
}

/// Plain text of a screen (console / command line): tags removed, entities decoded.
pub fn plain_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&amp;", "&")
}

// ───────────────────────────── network ─────────────────────────────

fn connection_label(c: &ConnectionType) -> String {
    match c {
        ConnectionType::WiFi => "Wi-Fi".into(),
        ConnectionType::Ethernet => "Ethernet".into(),
        ConnectionType::Cellular => "Cellular".into(),
        ConnectionType::Other(d) if !d.trim().is_empty() => esc(d, MAX_SHORT),
        ConnectionType::Other(_) => "Other".into(),
        ConnectionType::None => "None (not connected)".into(),
    }
}

fn internet_label(i: InternetStatus) -> &'static str {
    match i {
        InternetStatus::Connected => "🟢 Connected",
        InternetStatus::LocalOnly => "🟡 Local network only",
        InternetStatus::CaptivePortal => "🟡 Captive portal (sign-in required)",
        InternetStatus::Disconnected => "🔴 Disconnected",
        InternetStatus::Unknown => "Unknown",
    }
}

pub fn network_screen(r: &Result<NetworkInfo, String>) -> Screen {
    let mut s = String::from("🌐 <b>Network Status</b>\n");
    match r {
        Ok(n) => {
            s.push_str(&format!("\nConnection: {}", connection_label(&n.connection)));
            if n.connection == ConnectionType::WiFi {
                match n.ssid.as_deref().filter(|x| !x.is_empty()) {
                    Some(ssid) => s.push_str(&format!("\nSSID: {}", esc(ssid, MAX_SHORT))),
                    None => {
                        let note = n.ssid_note.as_deref().filter(|x| !x.trim().is_empty()).unwrap_or("unavailable");
                        s.push_str(&format!("\nSSID: <i>{}</i>", esc(note, MAX_LONG)));
                    }
                }
            }
            let ip = n.ipv4.as_deref().filter(|x| !x.trim().is_empty()).unwrap_or("not available");
            s.push_str(&format!("\nIP Address: {}", esc(ip, MAX_SHORT)));
            s.push_str(&format!("\nInternet: {}", internet_label(n.internet)));
            if let Some(vpn) = n.vpn.as_deref().filter(|x| !x.trim().is_empty()) {
                s.push_str(&format!("\nVPN: {}", esc(vpn, MAX_SHORT)));
            }
        }
        Err(e) => s.push_str(&format!("\nCould not read the network status: {}", esc(e, MAX_LONG))),
    }
    (s, Some(refresh_back_keyboard(Nav::Network)))
}

// ───────────────────────────── battery ─────────────────────────────

fn remaining(secs: u32) -> String {
    let (h, m) = (secs / 3600, (secs % 3600) / 60);
    if h > 0 { format!("{h}h {m}m") } else { format!("{m}m") }
}

pub fn battery_screen(r: &Result<BatteryInfo, String>) -> Screen {
    let mut s = String::from("🔋 <b>Battery Status</b>\n");
    match r {
        Ok(b) if !b.present => s.push_str("\nNo battery detected. This PC runs on AC power."),
        Ok(b) => {
            s.push_str(&format!("\nCharge: {}", battery_percent(b)));
            let status = if b.full {
                "Fully charged"
            } else if b.charging {
                "Charging"
            } else if b.ac == AcStatus::Connected {
                "Plugged in, not charging"
            } else {
                "Discharging"
            };
            s.push_str(&format!("\nStatus: {status}"));
            let power = match b.ac {
                AcStatus::Connected => "AC connected",
                AcStatus::Disconnected => "On battery",
                AcStatus::Unknown => "Unknown",
            };
            s.push_str(&format!("\nPower: {power}"));
            if !b.charging
                && !b.full
                && b.ac != AcStatus::Connected
                && let Some(left) = b.seconds_left.filter(|l| *l > 0)
            {
                s.push_str(&format!("\nTime left: about {}", remaining(left)));
            }
            if b.battery_saver {
                s.push_str("\nBattery saver: On");
            }
        }
        Err(e) => s.push_str(&format!("\nCould not read the battery status: {}", esc(e, MAX_LONG))),
    }
    (s, Some(refresh_back_keyboard(Nav::Battery)))
}

// ───────────────────────────── login history ─────────────────────────────

/// One compact history line, e.g. `• 25 Nov 14:30 · alice · Sign-in · Interactive`. Failed
/// attempts start with 🔴 so they stand out.
pub fn history_line(e: &EventDetails) -> String {
    let when = fmt_short_datetime(e.event_unix);
    let user = if e.user.trim().is_empty() { "unknown" } else { e.user.as_str() };
    let user = esc(user, 40);
    let ip = e.source_ip.as_deref().filter(|x| !x.trim().is_empty()).map(|x| esc(x, 45));
    let method = (!e.method.trim().is_empty()).then(|| esc(&e.method, 40));
    let with_ip = |base: &str| match &ip {
        Some(ip) => format!("{base} · {ip}"),
        None => base.to_string(),
    };
    let (marker, what) = match e.kind {
        NotificationKind::Login => match &method {
            Some(m) => ("•", with_ip(&format!("Sign-in · {m}"))),
            None => ("•", with_ip("Sign-in")),
        },
        NotificationKind::FailedLogin => ("🔴", with_ip("Failed sign-in")),
        NotificationKind::Logout => ("•", "Sign-out".to_string()),
        NotificationKind::SshLogin => ("•", with_ip("SSH login")),
        NotificationKind::SshFailed => ("🔴", with_ip("Failed SSH login")),
        NotificationKind::SshLogout => ("•", "SSH logout".to_string()),
        NotificationKind::System | NotificationKind::Security => ("•", method.unwrap_or_else(|| "Event".to_string())),
    };
    format!("{marker} {when} · {user} · {what}")
}

/// `entries` newest first (callers pass `LoginHistory::recent(10)`).
pub fn history_screen(entries: &[EventDetails]) -> Screen {
    let mut s = String::from("📜 <b>Login History</b>\n");
    if entries.is_empty() {
        s.push_str("\n<i>No login events recorded yet.</i>");
    } else {
        s.push_str(&format!("<i>Last {} events, newest first</i>\n", entries.len()));
        for e in entries {
            s.push('\n');
            s.push_str(&history_line(e));
        }
    }
    (s, Some(refresh_back_keyboard(Nav::History)))
}

// ───────────────────────────── features ─────────────────────────────

fn dot(on: bool) -> &'static str {
    if on { "🟢" } else { "🔴" }
}

pub fn features_keyboard(fs: &FeatureSet) -> InlineKeyboardMarkup {
    let buttons: Vec<InlineKeyboardButton> = fs
        .iter()
        .map(|(f, on)| btn(&format!("{} {}", dot(on), f.short_label()), CallbackAction::ToggleFeature(f)))
        .collect();
    let mut rows: Vec<Vec<InlineKeyboardButton>> = buttons.chunks(2).map(<[InlineKeyboardButton]>::to_vec).collect();
    rows.push(vec![nav_btn("Back", Nav::Main)]);
    InlineKeyboardMarkup::new(rows)
}

pub fn features_screen(fs: &FeatureSet) -> Screen {
    let mut s = String::from("⚙️ <b>Features</b>\n");
    for (f, on) in fs.iter() {
        s.push_str(&format!("\n{} {}", dot(on), f.label()));
    }
    s.push_str("\n\n<i>Tap a button to switch a feature on or off. Changes take effect immediately.</i>");
    s.push_str(&format!("\n<i>{} covers {POWER_MANAGEMENT_SCOPE}.</i>", Feature::PowerManagement.label()));
    (s, Some(features_keyboard(fs)))
}

/// Callback answer after a toggle, e.g. `SSH Monitoring disabled`.
pub fn feature_toggled_text(f: Feature, on: bool) -> String {
    format!("{} {}", f.label(), if on { "enabled" } else { "disabled" })
}

/// Rejection for a command/button whose feature is switched off.
pub fn disabled_screen(f: Feature) -> Screen {
    let kb = InlineKeyboardMarkup::new(vec![vec![nav_btn("Features", Nav::Features), nav_btn("Back", Nav::Main)]]);
    (format!("<b>{} is disabled</b>\nEnable it in /features.", f.label()), Some(kb))
}

// ───────────────────────────── tailscale ─────────────────────────────

/// Why Tailscale cannot be connected because its Windows service is not running, e.g.
/// `stopped`; `None` while the service runs (or its state is unknown). `sys::tailscale` reports
/// a non-running service as a backend state such as `Service stopped`, which is recognised too.
fn tailscale_service_down(st: &TailscaleStatus) -> Option<String> {
    let reason = match st.service {
        ServiceState::Running | ServiceState::Unknown => None,
        ServiceState::Stopped => Some("stopped"),
        ServiceState::StartPending => Some("starting"),
        ServiceState::StopPending => Some("stopping"),
        ServiceState::Paused => Some("paused"),
        ServiceState::NotInstalled => Some("not installed"),
    };
    if let Some(r) = reason {
        return Some(r.to_string());
    }
    // "Service stopped", "Service not installed", ... (never a real tailscaled BackendState).
    let backend = st.backend_state.as_deref().map(str::trim).unwrap_or_default();
    let (head, rest) = (backend.get(..7)?, backend.get(7..)?);
    if !head.eq_ignore_ascii_case("service") || !(rest.is_empty() || rest.starts_with(char::is_whitespace)) {
        return None;
    }
    let rest = rest.trim();
    Some(if rest.is_empty() { "stopped".to_string() } else { esc(&rest.to_lowercase(), 32) })
}

/// The `Connection:` line. 🔴 whenever the Tailscale service is not running (also right after a
/// successful `/tailscale down`); 🟡 only for states that resolve themselves or need a user
/// (starting, connecting, needs login/approval) while the service runs.
fn tailscale_connection(st: &TailscaleStatus) -> String {
    if let Some(why) = tailscale_service_down(st) {
        return format!("🔴 Disconnected (Tailscale service {why})");
    }
    if st.connected {
        return "🟢 Connected".into();
    }
    match st.backend_state.as_deref().map(str::trim) {
        Some("Running") => "🟢 Connected".into(),
        Some("Stopped") => "🔴 Disconnected".into(),
        Some("NeedsLogin") => "🟡 Needs login".into(),
        Some("NeedsMachineAuth") => "🟡 Needs admin approval (tailnet admin must approve this device)".into(),
        Some("InUseOtherUser") => "🟡 In use by another Windows user".into(),
        Some("Starting") => "🟡 Starting…".into(),
        Some("NoState") => "🟡 Connecting…".into(),
        Some(other) if !other.is_empty() => esc(other, 32),
        _ => {
            if st.service == ServiceState::Running {
                "Unknown".into()
            } else {
                "🔴 Disconnected".into()
            }
        }
    }
}

/// The `App:` line: is the Tailscale app (`tailscale-ipn.exe`, which connects tailscaled for the
/// logged-on user) running?
fn tailscale_app(st: &TailscaleStatus) -> &'static str {
    if st.app_running { "🟢 Running" } else { "Not running" }
}

fn tailscale_body(st: &TailscaleStatus) -> String {
    let mut s = String::new();
    if !st.installed {
        s.push_str("\nInstalled: No — Tailscale is not installed on this PC.");
        if let Some(e) = st.error.as_deref().filter(|e| !e.trim().is_empty()) {
            s.push_str(&format!("\nError: {}", esc(e, MAX_LONG)));
        }
        return s;
    }
    match st.version.as_deref().filter(|v| !v.trim().is_empty()) {
        Some(v) => s.push_str(&format!("\nInstalled: Yes (v{})", esc(v, 32))),
        None => s.push_str("\nInstalled: Yes"),
    }
    s.push_str(&format!("\nService: {}", st.service.label()));
    s.push_str(&format!("\nApp: {}", tailscale_app(st)));
    s.push_str(&format!("\nConnection: {}", tailscale_connection(st)));
    if let Some(ip) = st.ipv4.as_deref().filter(|x| !x.trim().is_empty()) {
        s.push_str(&format!("\nTailscale IP: <code>{}</code>", esc(ip, MAX_SHORT)));
    }
    if let Some(h) = st.hostname.as_deref().filter(|x| !x.trim().is_empty()) {
        s.push_str(&format!("\nHostname: <code>{}</code>", esc(h, MAX_SHORT)));
    }
    if let Some(t) = st.tailnet.as_deref().filter(|x| !x.trim().is_empty()) {
        s.push_str(&format!("\nTailnet: {}", esc(t, MAX_SHORT)));
    }
    let health: Vec<&String> = st.health.iter().filter(|h| !h.trim().is_empty()).collect();
    if !health.is_empty() {
        s.push_str("\n\n<b>Health Warnings</b>");
        for h in health.iter().take(MAX_HEALTH) {
            s.push_str(&format!("\n• {}", esc(h, MAX_LONG)));
        }
        if health.len() > MAX_HEALTH {
            s.push_str(&format!("\n• … and {} more", health.len() - MAX_HEALTH));
        }
    }
    if let Some(url) = st.auth_url.as_deref().filter(|x| !x.trim().is_empty()) {
        s.push_str(&format!(
            "\n\nLogin URL: {}\n<i>Whoever opens this link binds this PC to their tailnet.</i>",
            esc(url, MAX_LONG)
        ));
    }
    if let Some(e) = st.error.as_deref().filter(|e| !e.trim().is_empty()) {
        s.push_str(&format!("\nError: {}", esc(e, MAX_LONG)));
    }
    s
}

pub fn tailscale_keyboard(st: &TailscaleStatus) -> InlineKeyboardMarkup {
    let mut rows = Vec::with_capacity(2);
    if st.installed {
        rows.push(vec![btn("Up", CallbackAction::TailscaleUp), btn("Down", CallbackAction::TailscaleDown)]);
    }
    rows.push(refresh_back_row(Nav::Tailscale));
    InlineKeyboardMarkup::new(rows)
}

pub fn tailscale_screen(st: &TailscaleStatus) -> Screen {
    let mut s = String::from("🔗 <b>Tailscale</b>\n");
    s.push_str(&tailscale_body(st));
    (s, Some(tailscale_keyboard(st)))
}

/// `Bringing Tailscale up…` (no keyboard while the worker runs).
pub fn tailscale_progress(up: bool) -> Screen {
    (format!("Bringing Tailscale {}…", if up { "up" } else { "down" }), None)
}

fn tailscale_op(up: bool) -> &'static str {
    if up { "Up" } else { "Down" }
}

pub fn tailscale_result(up: bool, r: &TailscaleOpResult) -> Screen {
    let (mark, outcome) = if r.success { ("✅", "Completed") } else { ("❌", "Failed") };
    let mut s = format!("{mark} <b>Tailscale {} {outcome}</b>\n", tailscale_op(up));
    if !r.steps.is_empty() {
        for step in r.steps.iter().take(MAX_STEPS) {
            s.push_str(&format!("\n{}", esc(step, MAX_LONG)));
        }
        if r.steps.len() > MAX_STEPS {
            s.push_str(&format!("\n… and {} more steps", r.steps.len() - MAX_STEPS));
        }
        s.push('\n');
    }
    if let Some(e) = r.error.as_deref().filter(|e| !e.trim().is_empty()) {
        s.push_str(&format!("\nError: {}\n", esc(e, MAX_LONG)));
    }
    s.push_str("\n<b>Current Status</b>");
    s.push_str(&tailscale_body(&r.status));
    (s, Some(tailscale_keyboard(&r.status)))
}

/// Shown when the worker could not run at all.
pub fn tailscale_failed(up: bool, error: &str) -> Screen {
    (
        format!("❌ <b>Tailscale {} Failed</b>\n\n{}", tailscale_op(up), esc(error, MAX_LONG)),
        Some(refresh_back_keyboard(Nav::Tailscale)),
    )
}

/// `/tailscale` with an unknown sub-command.
pub fn tailscale_usage() -> Screen {
    (
        "Usage: <code>/tailscale</code>, <code>/tailscale status</code>, <code>/tailscale up</code> or \
         <code>/tailscale down</code>."
            .into(),
        None,
    )
}

// ───────────────────────────── help ─────────────────────────────

pub fn help_screen(confirm_secs: u64, stale_secs: u64) -> Screen {
    help_screen_with(confirm_secs, stale_secs, None)
}

/// The "Chat" section of the help: what is cleaned automatically (`clean_after` = seconds of
/// inactivity, `None` when automatic cleaning is switched off) and what is always kept.
fn chat_help(clean_after: Option<u64>) -> String {
    match clean_after {
        Some(secs) => format!(
            "/clear — delete menus, replies and your commands from this chat now\n\
             <i>They are also deleted automatically when you send the next command or after {} without \
             use, like status notices (online, offline …). Login, logout and security alerts are always kept.</i>",
            fmt_span_words(secs)
        ),
        None => "/clear — delete menus and replies from this chat\n\
                 <i>Automatic chat cleaning is switched off (<code>auto_clean_chat</code> in settings.json).</i>"
            .to_string(),
    }
}

/// Help screen; `clean_after` describes the automatic chat cleaning (see [`chat_help`]).
pub fn help_screen_with(confirm_secs: u64, stale_secs: u64, clean_after: Option<u64>) -> Screen {
    let s = format!(
        "❓ <b>Help</b>\n\
         \n<b>Information</b>\n\
         /menu — control panel with buttons\n\
         /status — lock state, battery, sessions and live performance\n\
         /performance — live CPU, GPU, memory, temperature, disk and network\n\
         /network — network information\n\
         /battery — battery status\n\
         /history — last 10 login events\n\
         /features — switch features on or off\n\
         \n<b>Screenshot</b>\n\
         /screenshot — photo of everything the PC display shows, also the lock screen\n\
         /screenshot file — the same picture as a file, in full resolution\n\
         <i>Needs the {screenshot} feature.</i>\n\
         \n<b>Power</b>\n\
         /shutdown · /restart · /sleep · /hibernate\n\
         /cancel — cancel a pending confirmation\n\
         \n<b>Session</b>\n\
         /lock — lock the PC\n\
         /logout — log off the active user\n\
         <i>The {power} feature covers {scope}: switching it off disables all six.</i>\n\
         \n<b>Tailscale</b>\n\
         /tailscale — status with Up and Down buttons\n\
         /tailscale status · /tailscale up · /tailscale down\n\
         <i>Needs the {tailscale} feature.</i>\n\
         \n<b>Users</b>\n\
         /users — paired Telegram accounts (admins can remove them)\n\
         /pair CODE — pair a new account with the code shown on the PC\n\
         <i>{how_to_pair}</i>\n\
         \n<b>Chat</b>\n\
         {chat}\n\
         \n<b>Confirmation Policy</b>\n\
         Only shutdown, restart, sleep and hibernate ask for confirmation; a confirmation expires after {confirm} \
         and can only be confirmed by the user who asked for it. Everything else (lock, logout, screenshots, \
         Tailscale, feature switches, removing a user) runs immediately.\n\
         \n<b>Security</b>\n\
         Only paired Telegram accounts (checked by numeric user ID) can use this bot. Everyone else is \
         refused and reported to every paired user. Commands that change something or take a screenshot are \
         ignored when they are older than {stale} (for example, sent while the PC was offline). Button presses \
         that change something or take a screenshot are ignored when Telegram delivers them late, after Vigil \
         was offline — press them again.",
        power = Feature::PowerManagement.label(),
        scope = POWER_MANAGEMENT_SCOPE,
        tailscale = Feature::TailscaleManagement.label(),
        screenshot = Feature::Screenshot.label(),
        how_to_pair = HOW_TO_PAIR,
        chat = chat_help(clean_after),
        confirm = fmt_span_words(confirm_secs),
        stale = fmt_span_words(stale_secs),
    );
    (s, Some(back_keyboard()))
}

// ───────────────────────────── users / pairing ─────────────────────────────

/// Longest user name inside a button label (button texts are plain text, not HTML).
const MAX_BUTTON_NAME: usize = 32;

fn user_line(u: &AuthorizedUser, viewer: i64) -> String {
    let added = if u.added_unix > 0 {
        format!(" · added {}", crate::util::time::fmt_date(u.added_unix))
    } else {
        String::new()
    };
    let you = if u.id == viewer { " <i>(you)</i>" } else { "" };
    format!("• <b>{}</b> · <code>{}</code> · {}{added}{you}", esc(&u.label(), MAX_SHORT), u.id, u.role.label())
}

/// `/users`: every authorized account (`name · id · role · added date`). An admin `viewer` gets
/// one `Remove <name>` button (`um:rm:<id>`) per OTHER user; everyone gets Refresh + Back.
pub fn users_screen(users: &[AuthorizedUser], viewer: i64) -> Screen {
    let viewer_is_admin = users.iter().any(|u| u.id == viewer && u.role.is_admin());
    let mut s = format!("👥 <b>Telegram Users</b> ({} of {MAX_AUTHORIZED_USERS})\n", users.len());
    if users.is_empty() {
        s.push_str("\n<i>Nobody is paired.</i>");
    }
    for u in users {
        s.push('\n');
        s.push_str(&user_line(u, viewer));
    }
    s.push_str("\n\n<i>Every user can use every command; admins can also remove users. ");
    s.push_str(if viewer_is_admin {
        "Removing takes effect at once. The last admin cannot be removed.</i>"
    } else {
        "Ask an admin to remove an account.</i>"
    });
    s.push_str(&format!("\n<i>{HOW_TO_PAIR}</i>"));
    let mut rows: Vec<Vec<InlineKeyboardButton>> = Vec::new();
    if viewer_is_admin {
        for u in users.iter().filter(|u| u.id != viewer) {
            let name = crate::util::truncate_chars(&u.label(), MAX_BUTTON_NAME);
            rows.push(vec![btn(&format!("Remove {name}"), CallbackAction::RemoveUser(u.id))]);
        }
    }
    rows.push(vec![btn("Refresh", CallbackAction::UsersRefresh), nav_btn("Back", Nav::Main)]);
    (s, Some(InlineKeyboardMarkup::new(rows)))
}

/// Reply to a successful pairing.
pub fn paired_screen(computer: &str) -> Screen {
    (
        format!("✅ <b>Pairing Complete</b>\nPaired with {}. Send /menu to start.", esc(computer, MAX_SHORT)),
        Some(menu_keyboard()),
    )
}

/// Reply to `/pair …` (or a pairing deep link) from an account that is already paired.
pub fn already_paired_screen() -> Screen {
    (format!("{ALREADY_PAIRED}\n\n<i>{HOW_TO_PAIR}</i>"), Some(menu_keyboard()))
}

// ───────────────────────────── power confirmation ─────────────────────────────

fn power_warning(action: PowerAction) -> &'static str {
    match action {
        PowerAction::Shutdown | PowerAction::Restart => "Open apps will be closed. Unsaved work may be lost.",
        PowerAction::Sleep => "The PC will be unreachable until it wakes up.",
        PowerAction::Hibernate => {
            "The PC will save its state to disk and power off; it is unreachable until it is switched on."
        }
    }
}

/// The confirmation dialog (`[Confirm Shutdown] [Cancel]`).
pub fn confirm_screen(action: PowerAction, computer: &str, timeout_secs: u64, nonce: &str) -> Screen {
    let s = format!(
        "⚠️ <b>Confirm {}</b>\n\nComputer: <code>{}</code>\n{}\nExpires in {}.",
        action.label(),
        esc(computer, MAX_SHORT),
        power_warning(action),
        fmt_span_words(timeout_secs),
    );
    let kb = InlineKeyboardMarkup::new(vec![vec![
        btn(&format!("Confirm {}", action.label()), CallbackAction::Confirm(nonce.to_string())),
        btn("Cancel", CallbackAction::Cancel(nonce.to_string())),
    ]]);
    (s, Some(kb))
}

/// Shown between confirmation and the system call.
pub fn power_progress(action: PowerAction) -> Screen {
    let s = match action {
        PowerAction::Shutdown => "Shutting down…",
        PowerAction::Restart => "Restarting…",
        PowerAction::Sleep => "Going to sleep…",
        PowerAction::Hibernate => "Hibernating…",
    };
    (s.into(), None)
}

/// Final message after `execute_power`.
pub fn power_result(
    action: PowerAction,
    computer: &str,
    grace_secs: u32,
    r: &Result<String, String>,
    dry_run: bool,
) -> Screen {
    let pc = esc(computer, MAX_SHORT);
    match r {
        Ok(msg) if dry_run => (format!("<b>Dry Run</b>\n{}", esc(msg, MAX_LONG)), Some(menu_keyboard())),
        Ok(_) => {
            let s = match action {
                PowerAction::Shutdown => {
                    format!("<b>Shutting Down</b>\n{pc} will power off in {}.", fmt_span_words(grace_secs.into()))
                }
                PowerAction::Restart => {
                    format!("<b>Restarting</b>\n{pc} will restart in {}.", fmt_span_words(grace_secs.into()))
                }
                PowerAction::Sleep => format!("<b>Going to Sleep</b>\n{pc} is going to sleep now."),
                PowerAction::Hibernate => format!("<b>Hibernating</b>\n{pc} is hibernating now."),
            };
            (s, None)
        }
        Err(e) => (format!("❌ <b>{} Failed</b>\n{}", action.label(), esc(e, MAX_LONG)), Some(menu_keyboard())),
    }
}

/// `check_power` refused the action.
pub fn power_unavailable(action: PowerAction, error: &str) -> Screen {
    (format!("<b>{} Unavailable</b>\n{}", action.label(), esc(error, MAX_LONG)), Some(menu_keyboard()))
}

pub fn power_expired(action: PowerAction) -> Screen {
    (format!("Confirmation expired. Send /{} again.", action.key()), Some(menu_keyboard()))
}

pub fn power_cancelled(action: PowerAction) -> Screen {
    (format!("{} cancelled.", action.label()), Some(menu_keyboard()))
}

/// The previous confirmation message after a newer request replaced it.
pub fn superseded(action: PowerAction) -> Screen {
    (format!("<i>Superseded: this {} request was replaced by a newer one.</i>", action.key()), None)
}

pub fn nothing_to_cancel() -> Screen {
    ("Nothing to cancel.".into(), None)
}

/// `/clear` while automatic chat cleaning is switched off (nothing is tracked, so nothing can
/// be deleted).
pub fn clear_disabled() -> Screen {
    (
        "Automatic chat cleaning is switched off (<code>auto_clean_chat</code> in settings.json), so Vigil \
         keeps no list of messages to delete."
            .into(),
        None,
    )
}

// ───────────────────────────── lock / logout ─────────────────────────────

/// Result of `/lock` and the Lock button: whether Windows reports the PC locked afterwards.
pub fn lock_result(r: &Result<LockReport, String>) -> Screen {
    let s = match r {
        Ok(rep) if rep.simulated => format!(
            "<b>Lock Simulated</b>\n\n<i>Dry-run mode: nothing was locked.</i>\nState: {}\n<i>{}</i>",
            lock_state_text(rep.state),
            esc(&rep.message, MAX_LONG)
        ),
        Ok(rep) if rep.verified() => {
            format!("🔒 <b>PC Locked</b>\n\nState: Locked (verified)\n<i>{}</i>", esc(&rep.message, MAX_LONG))
        }
        Ok(rep) => format!(
            "🟡 <b>Lock Not Confirmed</b>\n\nThe lock was requested, but Windows did not report the PC as locked \
             within {}.\nState: {}\n<i>{}</i>",
            fmt_span_words(LOCK_VERIFY_TIMEOUT.as_secs()),
            lock_state_text(rep.state),
            esc(&rep.message, MAX_LONG)
        ),
        Err(e) => format!("❌ <b>Lock Failed</b>\n\n{}", esc(e, MAX_LONG)),
    };
    (s, Some(menu_keyboard()))
}

pub fn logout_result(r: &Result<String, String>) -> Screen {
    match r {
        Ok(msg) => (format!("<b>Log Out</b>\n{}", esc(msg, MAX_LONG)), Some(menu_keyboard())),
        Err(e) => (format!("❌ <b>Log Out Failed</b>\n{}", esc(e, MAX_LONG)), Some(menu_keyboard())),
    }
}

// ───────────────────────────── screenshot ─────────────────────────────

/// What the caption of a screenshot shows.
#[derive(Clone, Debug)]
pub struct ScreenshotView {
    pub computer: String,
    /// Size of the picture in physical pixels (every monitor in one image).
    pub width: u32,
    pub height: u32,
    pub monitors: u32,
    /// The desktop that was showing (the lock and sign-in screens are captured too).
    pub desktop: CapturedDesktop,
    pub lock_state: LockState,
    pub taken_unix: i64,
}

/// The photo caption: the heading with the computer, then `Screen:` (` · N monitors` only when
/// there is more than one), `Showing:` (only when it is not the normal desktop), `State:` and
/// `Taken:`.
pub fn screenshot_caption(v: &ScreenshotView) -> String {
    let mut s = String::with_capacity(200);
    s.push_str("📸 <b>Screenshot</b>");
    if !v.computer.trim().is_empty() {
        s.push_str(&format!(" · <code>{}</code>", esc(&v.computer, MAX_SHORT)));
    }
    s.push_str(&format!("\n\nScreen: {} × {}", v.width, v.height));
    if v.monitors > 1 {
        s.push_str(&format!(" · {} monitors", v.monitors));
    }
    if v.desktop != CapturedDesktop::Desktop {
        s.push_str(&format!("\nShowing: {}", v.desktop.label()));
    }
    s.push_str(&format!("\nState: {}", lock_state_text(v.lock_state)));
    s.push_str(&format!("\nTaken: {}", fmt_event_time(v.taken_unix)));
    s
}

/// `screenshot-20261223-143025.jpg` (local time): the file name shown for a screenshot sent as a
/// file.
pub fn screenshot_file_name(taken_unix: i64) -> String {
    let t = crate::util::time::to_local(taken_unix);
    format!("screenshot-{:04}{:02}{:02}-{:02}{:02}{:02}.jpg", t.year, t.month, t.day, t.hour, t.minute, t.second)
}

/// `[New Screenshot] [Main Menu]` under a screenshot.
pub fn screenshot_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![vec![
        btn("New Screenshot", CallbackAction::Screenshot),
        nav_btn("Main Menu", Nav::Main),
    ]])
}

/// No screenshot was taken, or it could not be sent (`reason` is a complete sentence).
pub fn screenshot_failed(reason: &str) -> Screen {
    let kb = InlineKeyboardMarkup::new(vec![vec![
        btn("Try Again", CallbackAction::Screenshot),
        nav_btn("Main Menu", Nav::Main),
    ]]);
    (format!("❌ <b>Screenshot Failed</b>\n\nReason: {}", esc(reason, MAX_LONG)), Some(kb))
}

/// Every captured pixel was black (`detail` says why that can happen): offer a retry that wakes
/// the display first. Waking is visible at the PC, so it is never done without being asked.
pub fn screenshot_black(detail: &str) -> Screen {
    let kb = InlineKeyboardMarkup::new(vec![
        vec![btn("Wake Display and Retry", CallbackAction::ScreenshotWake)],
        vec![nav_btn("Main Menu", Nav::Main)],
    ]);
    (
        format!(
            "<b>Screen Is Black</b>\n\n{}\n\n<i>Wake Display and Retry switches the display on before the \
             capture; anyone at the PC will notice.</i>",
            esc(detail, MAX_LONG)
        ),
        Some(kb),
    )
}

/// `/screenshot` with an unknown argument.
pub fn screenshot_usage() -> Screen {
    (
        "Usage: <code>/screenshot</code> for a photo, or <code>/screenshot file</code> for the picture as a file \
         in full resolution."
            .into(),
        None,
    )
}

// ───────────────────────────── misc ─────────────────────────────

/// `Ignored /lock sent at 14:02:11 — older than 5 minutes (sent while the PC was offline?)`.
pub fn stale_text(command: &str, sent_unix: i64, now_unix: i64, stale_secs: u64) -> String {
    format!(
        "Ignored {} sent at {} — older than {} (sent while the PC was offline?)",
        esc(command, MAX_SHORT),
        fmt_time_relative(sent_unix, now_unix),
        fmt_span_words(stale_secs)
    )
}

/// Replaces the message of a state-changing button press that was delivered from Telegram's
/// backlog ([`BACKLOG_IGNORED`]). The keyboard offers the same button again so the user can
/// repeat the press: the features toggles (with their current state) for `ft:*`, the Tailscale
/// screen for `ts:*`, the user list for `um:rm:*`, the wake-and-retry button for
/// `act:shotwake`, the main menu (which has a Screenshot button) for everything else.
pub fn backlog_ignored_screen(action: &CallbackAction, features: &FeatureSet) -> Screen {
    let kb = match action {
        CallbackAction::ToggleFeature(_) => features_keyboard(features),
        CallbackAction::TailscaleUp | CallbackAction::TailscaleDown => {
            InlineKeyboardMarkup::new(vec![vec![nav_btn("Tailscale", Nav::Tailscale), nav_btn("Back", Nav::Main)]])
        }
        CallbackAction::RemoveUser(_) => InlineKeyboardMarkup::new(vec![vec![
            btn("Users", CallbackAction::UsersRefresh),
            nav_btn("Back", Nav::Main),
        ]]),
        CallbackAction::ScreenshotWake => InlineKeyboardMarkup::new(vec![
            vec![btn("Wake Display and Retry", CallbackAction::ScreenshotWake)],
            vec![nav_btn("Back", Nav::Main)],
        ]),
        _ => main_keyboard(),
    };
    (BACKLOG_IGNORED.to_string(), Some(kb))
}

pub fn unknown_command() -> Screen {
    (UNKNOWN_COMMAND.into(), None)
}

/// Reply to plain (non-command) text.
pub fn plain_text_hint() -> Screen {
    ("I only understand commands. Open the control panel with /menu or see /help.".into(), Some(menu_keyboard()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::ServiceState;

    const T: i64 = 1_795_588_515;

    fn datas(s: &Screen) -> Vec<String> {
        s.1.as_ref().map(|k| k.callback_datas()).unwrap_or_default()
    }

    /// The main-menu buttons, row by row.
    const MAIN_MENU_BUTTONS: [&str; 15] = [
        "📊 Status",
        "⚡ Performance",
        "🌐 Network",
        "🔋 Battery",
        "📜 Login History",
        "⚙️ Features",
        "🔌 Shutdown",
        "🔄 Restart",
        "💤 Sleep",
        "🌙 Hibernate",
        "🔒 Lock",
        "🚪 Log Out",
        "🔗 Tailscale",
        "📸 Screenshot",
        "❓ Help",
    ];

    /// The emoji in `s` (variation selectors are not counted): the emoji blocks, the emoji among
    /// the arrows, geometric shapes and punctuation (▶ ◀ ▪ ◻ ↔ ↩ ⤴ ‼ ⁉ 〰 〽 ㊗ ㊙ …), and any
    /// character followed by U+FE0F. The plain arrows `↑`/`↓`, box-drawing characters and
    /// punctuation such as `·`, `•`, `…`, `—`, `×` and `°` are not emoji.
    fn emoji_in(s: &str) -> Vec<char> {
        let chars: Vec<char> = s.chars().collect();
        chars
            .iter()
            .enumerate()
            .filter(|&(i, &c)| {
                c != '\u{FE0F}'
                    && (chars.get(i + 1) == Some(&'\u{FE0F}')
                        || matches!(
                            u32::from(c),
                            0x203C
                                | 0x2049
                                | 0x2139
                                | 0x2194..=0x2199
                                | 0x21A9..=0x21AA
                                | 0x2300..=0x23FF
                                | 0x25AA..=0x25AB
                                | 0x25B6
                                | 0x25C0
                                | 0x25FB..=0x25FE
                                | 0x2600..=0x27BF
                                | 0x2934..=0x2935
                                | 0x2B00..=0x2BFF
                                | 0x3030
                                | 0x303D
                                | 0x3297
                                | 0x3299
                                | 0x1F000..=0x1FAFF
                        ))
            })
            .map(|(_, &c)| c)
            .collect()
    }

    #[test]
    fn emoji_in_finds_text_default_emoji() {
        for s in ["▶️ Up", "◀️ Back", "↩️ Back", "↪️", "↔️", "▪️", "◼️", "◽", "⤴️", "‼️", "⁉️", "〰️", "〽️", "㊗️", "㊙️"]
        {
            assert_eq!(emoji_in(s).len(), 1, "{s:?}");
        }
        // a character followed by U+FE0F is shown as an emoji
        assert_eq!(emoji_in("©\u{FE0F} 1\u{FE0F}\u{20E3}"), vec!['©', '1']);
        for s in ["↑ 1 KB/s · ↓ 2 KB/s", "├ Used: 5 GB", "└ 45°C", "a — b … c × d • e"] {
            assert!(emoji_in(s).is_empty(), "{s:?}");
        }
    }

    fn ts_full() -> TailscaleStatus {
        TailscaleStatus {
            installed: true,
            version: Some("1.104.6".into()),
            service: ServiceState::Running,
            backend_state: Some("Running".into()),
            connected: true,
            ipv4: Some("100.64.0.5".into()),
            hostname: Some("my-pc".into()),
            tailnet: Some("example.ts.net".into()),
            health: vec!["a".into(), "b".into(), "c".into(), "d".into()],
            auth_url: Some("https://login.tailscale.com/a/x?y=1&z=2".into()),
            ..Default::default()
        }
    }

    #[test]
    fn callback_roundtrip_and_size() {
        let mut all = vec![
            CallbackAction::Lock,
            CallbackAction::Logout,
            CallbackAction::TailscaleUp,
            CallbackAction::TailscaleDown,
            CallbackAction::Screenshot,
            CallbackAction::ScreenshotWake,
            CallbackAction::Confirm("0123456789abcdef0123456789abcdef".into()),
            CallbackAction::Cancel("0123456789abcdef0123456789abcdef".into()),
            CallbackAction::UsersRefresh,
            CallbackAction::RemoveUser(123_456_789),
            CallbackAction::RemoveUser(i64::MAX),
        ];
        all.extend(Nav::ALL.iter().map(|n| CallbackAction::Nav(*n)));
        all.extend(Feature::ALL.iter().map(|f| CallbackAction::ToggleFeature(*f)));
        all.extend(PowerAction::ALL.iter().map(|a| CallbackAction::Power(*a)));
        for a in all {
            let d = a.data();
            assert!(d.len() <= MAX_CALLBACK_DATA, "{d}");
            assert_eq!(CallbackAction::parse(&d), Some(a), "{d}");
        }
    }

    #[test]
    fn callback_parse_rejects_garbage() {
        for bad in [
            "",
            "nav",
            "nav:",
            "nav:xyz",
            "ft:",
            "ft:11",
            "ft:99",
            "ft:-1",
            "ft:01x",
            "ft:+1",
            "pw:reboot",
            "act:shutdown",
            "act:shot",
            "act:SCREENSHOT",
            "act:screenshot:x",
            "act:wake",
            "ts:restart",
            "cf:",
            "cf:XYZ",
            "cf:ABCDEF",
            "cf:../../",
            "cx: ",
            "zz:main",
            "nav:main:extra",
            "um",
            "um:",
            "um:list",
            "um:ls:x",
            "um:rm",
            "um:rm:",
            "um:rm:0",
            "um:rm:-5",
            "um:rm:+5",
            "um:rm:0123",
            "um:rm:12a",
            "um:rm:1:2",
            "um:rm:99999999999999999999",
            "um:add:5",
        ] {
            assert_eq!(CallbackAction::parse(bad), None, "{bad:?}");
        }
        assert_eq!(CallbackAction::parse(&format!("cf:{}", "a".repeat(49))), None);
        assert_eq!(CallbackAction::parse(&"x".repeat(65)), None);
    }

    #[test]
    fn main_menu_layout() {
        let v = MenuView {
            computer: "MY-PC".into(),
            boot_unix: T - (3 * 3600 + 12 * 60),
            now_unix: T,
            lock_state: LockState::Locked,
            dry_run: false,
        };
        let (s, kb) = main_menu(&v);
        assert_eq!(
            s,
            "🖥️ <b>Vigil Remote Control</b>\n\nComputer: <code>MY-PC</code>\nStatus: 🟢 Online\nState: 🔒 Locked\n\
             Uptime: 3h 12m"
        );
        for gone in ["Login monitor", "SSH", "Queued", "━", "Service:"] {
            assert!(!s.contains(gone), "{gone} in {s}");
        }
        for (state, line) in [
            (LockState::Unlocked, "\nState: Unlocked\n"),
            (LockState::NoUser, "\nState: No user signed in\n"),
            (LockState::Unknown, "\nState: Unknown\n"),
        ] {
            let (s, _) = main_menu(&MenuView { lock_state: state, ..v.clone() });
            assert!(s.contains(line), "{s}");
        }
        let kb = kb.unwrap();
        let rows: Vec<Vec<&str>> = kb
            .inline_keyboard
            .iter()
            .map(|r| r.iter().map(|b| b.callback_data.as_deref().unwrap()).collect())
            .collect();
        assert_eq!(
            rows,
            vec![
                vec!["nav:status", "nav:perf"],
                vec!["nav:net", "nav:bat"],
                vec!["nav:hist", "nav:feat"],
                vec!["pw:shutdown", "pw:restart"],
                vec!["pw:sleep", "pw:hibernate"],
                vec!["act:lock", "act:logout"],
                vec!["nav:ts", "act:screenshot"],
                vec!["nav:help"],
            ]
        );
        // one emoji in front of every button
        let texts: Vec<&str> = kb.inline_keyboard.iter().flatten().map(|b| b.text.as_str()).collect();
        assert_eq!(texts, MAIN_MENU_BUTTONS);
        let (s, _) = main_menu(&MenuView { dry_run: true, computer: "<x>".into(), ..v });
        assert!(s.contains("Dry-run mode"));
        assert!(s.contains("<code>&lt;x&gt;</code>"));
    }

    #[test]
    fn network_exact_layout() {
        let n = NetworkInfo {
            connection: ConnectionType::WiFi,
            ssid: Some("MyHomeWiFi".into()),
            ipv4: Some("192.168.1.105".into()),
            internet: InternetStatus::Connected,
            ..Default::default()
        };
        let (s, kb) = network_screen(&Ok(n.clone()));
        assert_eq!(
            s,
            "🌐 <b>Network Status</b>\n\nConnection: Wi-Fi\nSSID: MyHomeWiFi\nIP Address: 192.168.1.105\n\
             Internet: 🟢 Connected"
        );
        assert_eq!(kb.unwrap().callback_datas(), vec!["nav:net", "nav:main"]);

        let eth = NetworkInfo { connection: ConnectionType::Ethernet, ssid: None, vpn: Some("Tailscale".into()), ..n };
        let (s, _) = network_screen(&Ok(eth.clone()));
        assert!(s.contains("Connection: Ethernet"));
        assert!(!s.contains("SSID"));
        assert!(s.contains("\nVPN: Tailscale"));

        let wifi_no_ssid = NetworkInfo {
            connection: ConnectionType::WiFi,
            ssid: None,
            ssid_note: Some("Location services are off".into()),
            ..eth
        };
        let (s, _) = network_screen(&Ok(wifi_no_ssid));
        assert!(s.contains("\nSSID: <i>Location services are off</i>"));

        let (s, _) = network_screen(&Err("adapter <x> failed".into()));
        assert!(s.contains("\nCould not read the network status: adapter &lt;x&gt; failed"), "{s}");
        let unknown = NetworkInfo { internet: InternetStatus::Unknown, ..NetworkInfo::default() };
        assert!(network_screen(&Ok(unknown)).0.contains("\nInternet: Unknown"));
    }

    #[test]
    fn battery_variants() {
        let b = BatteryInfo {
            present: true,
            percent: Some(85),
            charging: true,
            ac: AcStatus::Connected,
            ..Default::default()
        };
        let (s, _) = battery_screen(&Ok(b.clone()));
        assert_eq!(s, "🔋 <b>Battery Status</b>\n\nCharge: 85%\nStatus: Charging\nPower: AC connected");
        let (s, _) = battery_screen(&Ok(BatteryInfo { full: true, charging: false, ..b.clone() }));
        assert!(s.contains("Status: Fully charged"));
        let dis = BatteryInfo {
            charging: false,
            ac: AcStatus::Disconnected,
            seconds_left: Some(2 * 3600 + 10 * 60),
            battery_saver: true,
            ..b.clone()
        };
        let (s, _) = battery_screen(&Ok(dis));
        assert!(
            s.contains("\nStatus: Discharging\nPower: On battery\nTime left: about 2h 10m\nBattery saver: On"),
            "{s}"
        );
        let (s, _) = battery_screen(&Ok(BatteryInfo { present: false, ..b }));
        assert_eq!(s, "🔋 <b>Battery Status</b>\n\nNo battery detected. This PC runs on AC power.");
        let (s, _) = battery_screen(&Err("no <access>".into()));
        assert!(s.contains("\nCould not read the battery status: no &lt;access&gt;"), "{s}");
    }

    #[test]
    fn history_lines() {
        let base =
            EventDetails { user: "alice".into(), method: "Interactive".into(), event_unix: T, ..Default::default() };
        let when = fmt_short_datetime(T);
        assert_eq!(history_line(&base), format!("• {when} · alice · Sign-in · Interactive"));
        let failed =
            EventDetails { kind: NotificationKind::FailedLogin, source_ip: Some("10.0.0.9".into()), ..base.clone() };
        assert_eq!(history_line(&failed), format!("🔴 {when} · alice · Failed sign-in · 10.0.0.9"));
        let logout = EventDetails { kind: NotificationKind::Logout, ..base.clone() };
        assert_eq!(history_line(&logout), format!("• {when} · alice · Sign-out"));
        let ssh = EventDetails { kind: NotificationKind::SshLogin, source_ip: Some("1.2.3.4".into()), ..base.clone() };
        assert_eq!(history_line(&ssh), format!("• {when} · alice · SSH login · 1.2.3.4"));
        let ssh_failed = EventDetails { kind: NotificationKind::SshFailed, ..base.clone() };
        assert_eq!(history_line(&ssh_failed), format!("🔴 {when} · alice · Failed SSH login"));
        let ssh_out = EventDetails { kind: NotificationKind::SshLogout, ..base.clone() };
        assert_eq!(history_line(&ssh_out), format!("• {when} · alice · SSH logout"));
        let evil = EventDetails { user: "<b>evil&".into(), ..base.clone() };
        assert!(history_line(&evil).contains("&lt;b&gt;evil&amp;"));

        let (s, kb) = history_screen(&[]);
        assert!(s.starts_with("📜 <b>Login History</b>\n"), "{s}");
        assert!(s.contains("No login events"));
        assert_eq!(kb.unwrap().callback_datas(), vec!["nav:hist", "nav:main"]);
        let many: Vec<EventDetails> = (0..10).map(|_| EventDetails { user: "u".repeat(500), ..base.clone() }).collect();
        let (s, _) = history_screen(&many);
        assert!(s.chars().count() < 4096);
    }

    #[test]
    fn features_layout() {
        let fs = FeatureSet::default();
        let (s, kb) = features_screen(&fs);
        assert!(s.starts_with("⚙️ <b>Features</b>\n"), "{s}");
        assert!(s.contains("\n🟢 Windows Login Monitoring"));
        assert!(s.contains("\n🔴 Failed Login Notifications"));
        let kb = kb.unwrap();
        assert_eq!(kb.inline_keyboard.len(), 7); // 11 toggles in rows of 2 + back
        assert!(kb.inline_keyboard[..6].iter().all(|r| r.len() <= 2));
        assert_eq!(kb.inline_keyboard[0][0].text, "🟢 Login Monitor");
        assert_eq!(kb.inline_keyboard[1][1].text, "🔴 Failed Logins");
        assert_eq!(kb.inline_keyboard[0][0].callback_data.as_deref(), Some("ft:0"));
        // the newest feature comes last, so the older callback indexes keep their meaning
        assert_eq!(
            kb.inline_keyboard[5],
            vec![btn("🟢 Screenshot", CallbackAction::ToggleFeature(Feature::Screenshot))]
        );
        assert_eq!(kb.inline_keyboard[5][0].callback_data.as_deref(), Some("ft:10"));
        assert!(s.contains("\n🟢 Screenshot\n"), "{s}");
        assert_eq!(kb.inline_keyboard[6][0].callback_data.as_deref(), Some("nav:main"));
        assert_eq!(kb.inline_keyboard[6][0].text, "Back");
        assert_eq!(feature_toggled_text(Feature::SshMonitoring, false), "SSH Monitoring disabled");
    }

    #[test]
    fn disabled_text() {
        let (s, kb) = disabled_screen(Feature::BatteryInfo);
        assert_eq!(s, "<b>Battery Information is disabled</b>\nEnable it in /features.");
        let kb = kb.unwrap();
        assert_eq!(kb.callback_datas(), vec!["nav:feat", "nav:main"]);
        assert_eq!(kb.inline_keyboard[0][0].text, "Features");
    }

    #[test]
    fn tailscale_screens() {
        let st = TailscaleStatus { app_running: true, ..ts_full() };
        let (s, kb) = tailscale_screen(&st);
        assert!(s.starts_with("🔗 <b>Tailscale</b>\n\nInstalled: Yes (v1.104.6)\n"), "{s}");
        // the App line sits right below the Service line, above the connection line
        assert!(s.contains("\nService: Running\nApp: 🟢 Running\nConnection: 🟢 Connected"), "{s}");
        assert!(s.contains("Tailscale IP: <code>100.64.0.5</code>"));
        assert!(s.contains("Hostname: <code>my-pc</code>"));
        assert_eq!(s.matches("\n• ").count(), 4); // 3 warnings + "and 1 more"
        assert!(s.contains("\n\n<b>Health Warnings</b>\n• a\n"), "{s}");
        assert!(s.contains("\n\nLogin URL: https://login.tailscale.com/a/x?y=1&amp;z=2\n"), "{s}");
        let kb = kb.unwrap();
        assert_eq!(kb.callback_datas(), vec!["ts:up", "ts:down", "nav:ts", "nav:main"]);
        let texts: Vec<&str> = kb.inline_keyboard.iter().flatten().map(|b| b.text.as_str()).collect();
        assert_eq!(texts, vec!["Up", "Down", "Refresh", "Back"]);

        let stopped = TailscaleStatus {
            connected: false,
            backend_state: Some("Stopped".into()),
            health: vec![],
            auth_url: None,
            ..st.clone()
        };
        assert!(tailscale_screen(&stopped).0.contains("Connection: 🔴 Disconnected"));
        let login = TailscaleStatus { backend_state: Some("NeedsLogin".into()), ..stopped.clone() };
        assert!(tailscale_screen(&login).0.contains("\nConnection: 🟡 Needs login"));

        // the app is not running: tailscaled waits for it (NoState) → 🟡 Connecting…
        let no_app = TailscaleStatus { app_running: false, backend_state: Some("NoState".into()), ..stopped.clone() };
        let s = tailscale_screen(&no_app).0;
        assert!(s.contains("\nService: Running\nApp: Not running\nConnection: 🟡 Connecting…"), "{s}");
        assert_eq!(tailscale_app(&no_app), "Not running");
        assert_eq!(tailscale_app(&st), "🟢 Running");

        let missing = TailscaleStatus::default();
        let (s, kb) = tailscale_screen(&missing);
        assert!(s.contains("\nInstalled: No — Tailscale is not installed on this PC."), "{s}");
        assert!(!s.contains("App:"), "{s}");
        assert_eq!(kb.unwrap().callback_datas(), vec!["nav:ts", "nav:main"]);

        assert_eq!(tailscale_progress(true).0, "Bringing Tailscale up…");
        assert_eq!(tailscale_progress(false).0, "Bringing Tailscale down…");
        let r = TailscaleOpResult {
            success: true,
            steps: vec!["✅ Service started".into(), "✅ tailscale up: Success.".into()],
            status: st,
            error: None,
        };
        let (s, kb) = tailscale_result(true, &r);
        assert!(s.starts_with("✅ <b>Tailscale Up Completed</b>\n"), "{s}");
        assert!(s.contains("\n<b>Current Status</b>\nInstalled: Yes"), "{s}");
        assert!(s.contains("\n✅ Service started\n✅ tailscale up: Success.\n"));
        assert!(s.contains("\nApp: 🟢 Running\nConnection: 🟢 Connected"), "{s}");
        assert!(kb.is_some());
        // the step lines sys::tailscale::up() adds for the app are shown as they are
        let r2 = TailscaleOpResult {
            steps: vec![
                "✅ Tailscale app started for alice".into(),
                "ℹ️ No user is logged in — relying on Tailscale Unattended mode".into(),
            ],
            ..r.clone()
        };
        let s = tailscale_result(true, &r2).0;
        assert!(
            s.contains(
                "\n✅ Tailscale app started for alice\nℹ️ No user is logged in — relying on Tailscale Unattended mode\n"
            ),
            "{s}"
        );
        let failed = TailscaleOpResult { success: false, error: Some("boom".into()), ..r };
        let (s, _) = tailscale_result(false, &failed);
        assert!(s.starts_with("❌ <b>Tailscale Down Failed</b>"));
        assert!(s.contains("\nError: boom\n"), "{s}");
        assert_eq!(tailscale_failed(true, "no <thread>").0, "❌ <b>Tailscale Up Failed</b>\n\nno &lt;thread&gt;");
        assert!(tailscale_usage().0.starts_with("Usage: <code>/tailscale</code>"));
    }

    #[test]
    fn tailscale_connection_states() {
        let running = TailscaleStatus {
            installed: true,
            service: ServiceState::Running,
            backend_state: Some("Running".into()),
            connected: true,
            ..Default::default()
        };
        let line = |st: &TailscaleStatus| tailscale_connection(st);
        let with = |service: ServiceState, backend: Option<&str>| TailscaleStatus {
            service,
            backend_state: backend.map(str::to_string),
            connected: false,
            ..running.clone()
        };
        assert_eq!(line(&running), "🟢 Connected");

        // service not running: always 🔴, whatever the backend state says (never 🟡)
        let stopped_msg = "🔴 Disconnected (Tailscale service stopped)";
        assert_eq!(line(&with(ServiceState::Stopped, Some("Service stopped"))), stopped_msg);
        assert_eq!(line(&with(ServiceState::Stopped, None)), stopped_msg);
        assert_eq!(line(&with(ServiceState::Stopped, Some("NeedsLogin"))), stopped_msg);
        assert_eq!(line(&with(ServiceState::Stopped, Some("Starting"))), stopped_msg);
        assert_eq!(line(&TailscaleStatus { connected: true, ..with(ServiceState::Stopped, None) }), stopped_msg);
        assert_eq!(
            line(&with(ServiceState::StartPending, Some("Service starting"))),
            "🔴 Disconnected (Tailscale service starting)"
        );
        assert_eq!(line(&with(ServiceState::StopPending, None)), "🔴 Disconnected (Tailscale service stopping)");
        assert_eq!(line(&with(ServiceState::Paused, None)), "🔴 Disconnected (Tailscale service paused)");
        assert_eq!(line(&with(ServiceState::NotInstalled, None)), "🔴 Disconnected (Tailscale service not installed)");
        // service state unknown, but the status layer labelled the backend "Service …"
        assert_eq!(line(&with(ServiceState::Unknown, Some("Service stopped"))), stopped_msg);
        assert_eq!(line(&with(ServiceState::Unknown, Some("service"))), stopped_msg);
        assert_eq!(
            line(&with(ServiceState::Unknown, Some("Service <paused>"))),
            "🔴 Disconnected (Tailscale service &lt;paused&gt;)"
        );
        // ... a word that merely starts with "Service" is not such a label
        assert_eq!(line(&with(ServiceState::Unknown, Some("ServiceX"))), "ServiceX");

        // service running: transient states and states that need the owner are 🟡
        assert_eq!(line(&with(ServiceState::Running, Some("Stopped"))), "🔴 Disconnected");
        assert_eq!(line(&with(ServiceState::Running, Some("Starting"))), "🟡 Starting…");
        assert_eq!(line(&with(ServiceState::Running, Some("NoState"))), "🟡 Connecting…");
        assert_eq!(line(&with(ServiceState::Running, Some("NeedsLogin"))), "🟡 Needs login");
        assert!(line(&with(ServiceState::Running, Some("NeedsMachineAuth"))).starts_with("🟡 Needs admin approval"));
        assert_eq!(line(&with(ServiceState::Running, Some("Running"))), "🟢 Connected");
        assert_eq!(line(&with(ServiceState::Running, Some("<Weird>"))), "&lt;Weird&gt;");
        assert_eq!(line(&with(ServiceState::Running, None)), "Unknown");
        assert_eq!(line(&with(ServiceState::Unknown, None)), "🔴 Disconnected");
        assert_eq!(line(&with(ServiceState::Unknown, Some("NeedsLogin"))), "🟡 Needs login");
    }

    #[test]
    fn tailscale_down_result_shows_red_disconnected() {
        // what sys::tailscale::down() returns after a successful down: the service is stopped
        let after_down = TailscaleStatus {
            installed: true,
            version: Some("1.104.6".into()),
            service: ServiceState::Stopped,
            backend_state: Some("Service stopped".into()),
            connected: false,
            ..Default::default()
        };
        let r = TailscaleOpResult {
            success: true,
            steps: vec!["✅ tailscale down".into(), "✅ Tailscale app closed".into(), "✅ Service stopped".into()],
            status: after_down.clone(),
            error: None,
        };
        let (s, _) = tailscale_result(false, &r);
        assert!(s.starts_with("✅ <b>Tailscale Down Completed</b>"));
        assert!(s.contains("\n✅ Tailscale app closed\n"), "{s}");
        assert!(
            s.contains("\nService: Stopped\nApp: Not running\nConnection: 🔴 Disconnected (Tailscale service stopped)"),
            "{s}"
        );
        assert!(!s.contains('🟡'), "{s}");
        let (s, _) = tailscale_screen(&after_down);
        assert!(s.contains("\nConnection: 🔴 Disconnected (Tailscale service stopped)"), "{s}");
        assert!(!s.contains('🟡'), "{s}");
    }

    #[test]
    fn callback_state_classification() {
        let nonce = "0123456789abcdef0123456789abcdef".to_string();
        for nav in Nav::ALL {
            assert!(!CallbackAction::Nav(nav).changes_state(), "{nav:?}");
        }
        assert!(!CallbackAction::Cancel(nonce.clone()).changes_state());
        assert!(!CallbackAction::UsersRefresh.changes_state());
        let mut changing = vec![
            CallbackAction::Lock,
            CallbackAction::Logout,
            CallbackAction::TailscaleUp,
            CallbackAction::TailscaleDown,
            CallbackAction::Screenshot,
            CallbackAction::ScreenshotWake,
            CallbackAction::Confirm(nonce.clone()),
            CallbackAction::RemoveUser(5),
        ];
        changing.extend(Feature::ALL.iter().map(|f| CallbackAction::ToggleFeature(*f)));
        changing.extend(PowerAction::ALL.iter().map(|a| CallbackAction::Power(*a)));
        for a in changing {
            assert!(a.changes_state(), "{a:?}");
        }
        // nonces never reach the log
        assert_eq!(CallbackAction::Confirm(nonce.clone()).log_label(), "cf:…");
        assert_eq!(CallbackAction::Cancel(nonce).log_label(), "cx:…");
        assert_eq!(CallbackAction::Lock.log_label(), "act:lock");
        assert_eq!(CallbackAction::Screenshot.log_label(), "act:screenshot");
        assert_eq!(CallbackAction::ScreenshotWake.log_label(), "act:shotwake");
        assert_eq!(CallbackAction::ToggleFeature(Feature::SshMonitoring).log_label(), "ft:1");
    }

    #[test]
    fn backlog_ignored_screens_offer_the_button_again() {
        let fs = FeatureSet::default();
        let cases = [
            (CallbackAction::Lock, "act:lock"),
            (CallbackAction::Logout, "act:logout"),
            (CallbackAction::Power(PowerAction::Shutdown), "pw:shutdown"),
            (CallbackAction::Confirm("abc".into()), "pw:shutdown"),
            (CallbackAction::ToggleFeature(Feature::SshMonitoring), "ft:1"),
            (CallbackAction::TailscaleUp, "nav:ts"),
            (CallbackAction::TailscaleDown, "nav:ts"),
            (CallbackAction::RemoveUser(5), "um:ls"),
            (CallbackAction::Screenshot, "act:screenshot"),
            (CallbackAction::ScreenshotWake, "act:shotwake"),
        ];
        for (action, retry) in cases {
            let sc = backlog_ignored_screen(&action, &fs);
            assert_eq!(sc.0, BACKLOG_IGNORED);
            let d = datas(&sc);
            assert!(d.iter().any(|x| x == retry), "{action:?}: {d:?}");
            // a way out: Back to the menu, or the main menu keyboard itself
            assert!(d.iter().any(|x| x == "nav:main" || x == "nav:status"), "{action:?}: {d:?}");
            for x in d {
                assert!(CallbackAction::parse(&x).is_some(), "{x}");
            }
        }
        // the features keyboard shows the current (unchanged) state
        let sc = backlog_ignored_screen(&CallbackAction::ToggleFeature(Feature::SshMonitoring), &fs);
        let kb = sc.1.unwrap();
        assert_eq!(
            kb.inline_keyboard[0][1].text,
            format!("{} SSH Monitor", dot(fs.is_enabled(Feature::SshMonitoring)))
        );
        assert_eq!(
            BACKLOG_IGNORED,
            "Ignored a button press that was queued while Vigil was offline. Press it again if you still want \
             this."
        );
    }

    #[test]
    fn help_explains_the_chat_cleanup() {
        let (on, kb) = help_screen_with(60, 300, Some(600));
        assert!(on.contains("<b>Chat</b>\n/clear — "), "{on}");
        assert!(on.contains("after 10 minutes without use"), "{on}");
        assert!(on.contains("Login, logout and security alerts are always kept"), "{on}");
        assert!(!on.contains("switched off"));
        assert_eq!(kb, Some(back_keyboard()));
        let (off, _) = help_screen_with(60, 300, None);
        assert!(off.contains("/clear"));
        assert!(off.contains("Automatic chat cleaning is switched off (<code>auto_clean_chat</code>"), "{off}");
        assert_eq!(help_screen(60, 300), help_screen_with(60, 300, None));
        // the rest of the help is unchanged
        assert!(on.contains("<b>Confirmation Policy</b>") && off.contains("<b>Confirmation Policy</b>"));
        let (t, kb) = clear_disabled();
        assert!(t.starts_with("Automatic chat cleaning is switched off") && kb.is_none());
    }

    fn users() -> Vec<AuthorizedUser> {
        use crate::config::UserRole;
        vec![
            AuthorizedUser::new(123_456_789, "@alice", UserRole::Admin, T),
            AuthorizedUser::new(987_654_321, "<b>bob&", UserRole::User, 0),
            AuthorizedUser::new(555_000_111, &"c".repeat(60), UserRole::User, T),
        ]
    }

    #[test]
    fn users_screen_lists_everyone_and_gives_admins_remove_buttons() {
        let list = users();
        let (s, kb) = users_screen(&list, 123_456_789);
        assert!(s.starts_with("👥 <b>Telegram Users</b> (3 of 20)\n"), "{s}");
        let date = crate::util::time::fmt_date(T);
        assert!(
            s.contains(&format!("• <b>@alice</b> · <code>123456789</code> · Admin · added {date} <i>(you)</i>")),
            "{s}"
        );
        assert!(s.contains("• <b>&lt;b&gt;bob&amp;</b> · <code>987654321</code> · User\n"), "{s}");
        assert!(!s.contains("<b>bob"), "names are escaped");
        assert!(s.contains("The last admin cannot be removed"));
        assert!(s.contains("Pair Telegram User…"));
        let kb = kb.unwrap();
        assert_eq!(kb.callback_datas(), vec!["um:rm:987654321", "um:rm:555000111", "um:ls", "nav:main"]);
        // one button per other user, never for the admin themselves; plain-text label, truncated
        assert_eq!(kb.inline_keyboard[0][0].text, "Remove <b>bob&");
        assert!(kb.inline_keyboard[1][0].text.chars().count() <= "Remove ".chars().count() + MAX_BUTTON_NAME);
        assert_eq!(kb.inline_keyboard[2][0].text, "Refresh");
        // a plain user sees the list but no remove buttons
        let (s, kb) = users_screen(&list, 987_654_321);
        assert!(s.contains("<code>987654321</code> · User <i>(you)</i>"), "{s}");
        assert!(s.contains("Ask an admin"));
        assert_eq!(kb.unwrap().callback_datas(), vec!["um:ls", "nav:main"]);
        // nobody paired (only reachable through the console)
        let (s, _) = users_screen(&[], 1);
        assert!(s.contains("Nobody is paired"));
        for d in datas(&users_screen(&list, 123_456_789)) {
            assert!(CallbackAction::parse(&d).is_some(), "{d}");
        }
    }

    #[test]
    fn pairing_texts() {
        let (s, kb) = paired_screen("MY-PC");
        assert_eq!(s, "✅ <b>Pairing Complete</b>\nPaired with MY-PC. Send /menu to start.");
        let kb = kb.unwrap();
        assert_eq!(kb.callback_datas(), vec!["nav:main"]);
        assert_eq!(kb.inline_keyboard[0][0].text, "Main Menu");
        assert!(paired_screen("<x>").0.contains("&lt;x&gt;"));
        let (s, _) = already_paired_screen();
        assert!(s.starts_with(ALREADY_PAIRED), "{s}");
        assert_eq!(ALREADY_PAIRED, "This Telegram account is already paired.");
        let (help, _) = help_screen(60, 300);
        assert!(help.contains("<b>Users</b>\n/users — "), "{help}");
        assert!(help.contains("/pair CODE — "), "{help}");
        assert!(help.contains("can only be confirmed by the user who asked for it"));
        assert!(help.contains("Only paired Telegram accounts (checked by numeric user ID)"));
    }

    #[test]
    fn labels_match_the_code() {
        // Power Management gates lock and logout too (bot.rs lock_screen / logout_screen)
        let (help, _) = help_screen(60, 300);
        assert!(help.contains("Power Management feature covers shutdown, restart, sleep, hibernate, lock and logout"));
        assert!(help.contains("<b>Tailscale</b>\n/tailscale — "), "{help}");
        assert!(help.contains("<i>Needs the Tailscale Management feature.</i>"), "{help}");
        assert!(help.contains("older than 5 minutes"));
        assert!(help.contains("expires after 1 minute"));
        assert!(help.contains(
            "Button presses that change something or take a screenshot are ignored when Telegram delivers them late"
        ));
        assert!(help.contains("Commands that change something or take a screenshot are ignored when they are older"));
        // screenshots run at once, need their feature, and the command list matches bot.rs
        assert!(help.contains("Everything else (lock, logout, screenshots, Tailscale, feature switches"), "{help}");
        assert!(help.contains("\n<b>Screenshot</b>\n/screenshot — "), "{help}");
        assert!(help.contains("\n/screenshot file — the same picture as a file, in full resolution\n"), "{help}");
        assert!(help.contains("<i>Needs the Screenshot feature.</i>"), "{help}");
        let (features, _) = features_screen(&FeatureSet::default());
        assert!(features.contains("Power Management covers shutdown, restart, sleep, hibernate, lock and logout."));
        // DRY-RUN simulates power, lock, logout and Tailscale up/down (sys::RealSystem)
        assert_eq!(dry_run_banner(), "<i>Dry-run mode: power, lock, logout and Tailscale up/down are simulated.</i>");
        let (menu, _) = main_menu(&MenuView { dry_run: true, ..Default::default() });
        assert!(menu.contains(dry_run_banner()));
        let (status, _) = status_screen(&StatusView { dry_run: true, ..Default::default() });
        assert!(status.contains(dry_run_banner()));
    }

    #[test]
    fn confirmation_layout() {
        let nonce = "00112233445566778899aabbccddeeff";
        let (s, kb) = confirm_screen(PowerAction::Shutdown, "MY-PC", 60, nonce);
        assert_eq!(
            s,
            "⚠️ <b>Confirm Shutdown</b>\n\nComputer: <code>MY-PC</code>\n\
             Open apps will be closed. Unsaved work may be lost.\nExpires in 1 minute."
        );
        let kb = kb.unwrap();
        assert_eq!(kb.inline_keyboard[0][0].text, "Confirm Shutdown");
        assert_eq!(kb.inline_keyboard[0][1].text, "Cancel");
        assert_eq!(kb.callback_datas(), vec![format!("cf:{nonce}"), format!("cx:{nonce}")]);
        assert!(confirm_screen(PowerAction::Restart, "PC", 90, nonce).0.contains("Expires in 90 seconds."));

        assert_eq!(power_progress(PowerAction::Shutdown).0, "Shutting down…");
        assert_eq!(
            power_result(PowerAction::Shutdown, "MY-PC", 5, &Ok("x".into()), false).0,
            "<b>Shutting Down</b>\nMY-PC will power off in 5 seconds."
        );
        assert_eq!(
            power_result(PowerAction::Sleep, "MY-PC", 5, &Ok("x".into()), false).0,
            "<b>Going to Sleep</b>\nMY-PC is going to sleep now."
        );
        assert_eq!(
            power_result(PowerAction::Shutdown, "MY-PC", 5, &Err("no <privilege>".into()), false).0,
            "❌ <b>Shutdown Failed</b>\nno &lt;privilege&gt;"
        );
        let (s, _) = power_result(PowerAction::Restart, "P", 5, &Ok("DRY-RUN: Restart was simulated".into()), true);
        assert!(s.contains("DRY-RUN: Restart was simulated"));
        assert_eq!(
            power_unavailable(PowerAction::Hibernate, "Hibernation is disabled").0,
            "<b>Hibernate Unavailable</b>\nHibernation is disabled"
        );
        assert_eq!(power_expired(PowerAction::Shutdown).0, "Confirmation expired. Send /shutdown again.");
        assert_eq!(power_cancelled(PowerAction::Shutdown).0, "Shutdown cancelled.");
        assert!(superseded(PowerAction::Sleep).0.contains("Superseded"));
        assert_eq!(nothing_to_cancel().0, "Nothing to cancel.");
    }

    #[test]
    fn stale_message() {
        let s = stale_text("/lock", T - 600, T, 300);
        assert!(s.starts_with("Ignored /lock sent at "));
        assert!(s.ends_with(" — older than 5 minutes (sent while the PC was offline?)"));
        assert!(s.contains(&crate::util::time::fmt_time(T - 600)));
    }

    #[test]
    fn span_words() {
        assert_eq!(fmt_span_words(300), "5 minutes");
        assert_eq!(fmt_span_words(60), "1 minute");
        assert_eq!(fmt_span_words(90), "90 seconds");
        assert_eq!(fmt_span_words(5), "5 seconds");
        assert_eq!(fmt_span_words(1), "1 second");
    }

    fn status_view() -> StatusView {
        StatusView {
            sys: SystemStatus {
                computer: "MY-PC".into(),
                os_version: "Windows 11 Pro 25H2 (26200)".into(),
                boot_unix: T - 3600,
                service_start_unix: T - 60,
                service_private_bytes: 3 * 1024 * 1024 + 300 * 1024,
                service_working_set_bytes: 6 * 1024 * 1024,
                service_cpu_ms: 1300,
                sessions: vec![
                    SessionInfo {
                        user: "alice".into(),
                        state: "Active".into(),
                        station: "Console".into(),
                        locked: Some(true),
                        ..Default::default()
                    },
                    SessionInfo {
                        user: "<bob>".into(),
                        state: "Disconnected".into(),
                        station: "RDP-Tcp#0".into(),
                        client_address: Some("10.0.0.2".into()),
                        locked: Some(false),
                        ..Default::default()
                    },
                ],
            },
            lock_state: LockState::Locked,
            battery: Some(Ok(BatteryInfo {
                present: true,
                percent: Some(85),
                charging: true,
                ac: AcStatus::Connected,
                ..Default::default()
            })),
            dry_run: false,
            now_unix: T,
            version: "1.0.0".into(),
            performance: None,
        }
    }

    #[test]
    fn status_layout() {
        let (s, kb) = status_screen(&status_view());
        assert_eq!(
            s,
            "📊 <b>System Status</b>\n\
             \nComputer: <code>MY-PC</code>\
             \nState: 🔒 Locked\
             \nBattery: 85% · Charging\
             \nUptime: 1h 0m\
             \nOS: Windows 11 Pro 25H2 (26200)\
             \nVigil: v1.0.0 · running for 1m 0s\
             \n\n👤 <b>Sessions</b>\
             \n• alice · Console · Active · 🔒 Locked\
             \n• &lt;bob&gt; · RDP · Disconnected · from 10.0.0.2"
        );
        assert_eq!(kb.unwrap().callback_datas(), vec!["nav:status", "nav:main"]);
        let (dry, _) = status_screen(&StatusView { dry_run: true, ..status_view() });
        assert!(dry.starts_with(&format!("📊 <b>System Status</b>\n\n{}\n\nComputer:", dry_run_banner())), "{dry}");
    }

    /// The service internals, the monitors and the alert queue are no longer on the screen.
    #[test]
    fn status_drops_the_service_details() {
        let (s, _) = status_screen(&StatusView { performance: Some(Ok(sample_perf())), ..status_view() });
        for gone in [
            "Service RAM",
            "Service CPU",
            "working set",
            "Telegram",
            "Login monitor",
            "SSH monitor",
            "Audit policy",
            "Queued",
            "Delivered",
            "Measured over",
            "sampler",
            "━",
        ] {
            assert!(!s.contains(gone), "{gone:?} still in\n{s}");
        }
    }

    #[test]
    fn status_lock_state_and_battery_lines() {
        let v = status_view();
        for (state, line) in [
            (LockState::Locked, "\nState: 🔒 Locked\n"),
            (LockState::Unlocked, "\nState: Unlocked\n"),
            (LockState::NoUser, "\nState: No user signed in\n"),
            (LockState::Unknown, "\nState: Unknown\n"),
        ] {
            let (s, _) = status_screen(&StatusView { lock_state: state, ..v.clone() });
            assert!(s.contains(line), "{state:?}: {s}");
        }
        let battery = |b: Result<BatteryInfo, String>| {
            let (s, _) = status_screen(&StatusView { battery: Some(b), ..v.clone() });
            s.lines().find(|l| l.starts_with("Battery: ")).map(str::to_string).unwrap_or_default()
        };
        let base = BatteryInfo { present: true, percent: Some(64), ..Default::default() };
        assert_eq!(
            battery(Ok(BatteryInfo {
                ac: AcStatus::Disconnected,
                seconds_left: Some(2 * 3600 + 10 * 60),
                ..base.clone()
            })),
            "Battery: 64% · On battery · 2h 10m left"
        );
        assert_eq!(
            battery(Ok(BatteryInfo { ac: AcStatus::Disconnected, ..base.clone() })),
            "Battery: 64% · On battery"
        );
        assert_eq!(
            battery(Ok(BatteryInfo { ac: AcStatus::Connected, ..base.clone() })),
            "Battery: 64% · Plugged in, not charging"
        );
        assert_eq!(
            battery(Ok(BatteryInfo { ac: AcStatus::Connected, full: true, percent: Some(100), ..base.clone() })),
            "Battery: 100% · Fully charged (plugged in)"
        );
        assert_eq!(
            battery(Ok(BatteryInfo { charging: true, battery_saver: true, ..base.clone() })),
            "Battery: 64% · Charging · Battery saver on"
        );
        assert_eq!(battery(Ok(BatteryInfo { present: false, ..base })), "Battery: None (AC power)");
        assert_eq!(battery(Err("no <access>".into())), "Battery: Unavailable (no &lt;access&gt;)");
        // Battery Information switched off: no battery line
        let (s, _) = status_screen(&StatusView { battery: None, ..v.clone() });
        assert!(!s.contains("Battery"), "{s}");
        // nobody signed in
        let empty = StatusView {
            sys: SystemStatus { sessions: vec![], ..v.sys.clone() },
            lock_state: LockState::NoUser,
            ..v.clone()
        };
        let (s, _) = status_screen(&empty);
        assert!(s.contains("\nState: No user signed in\n"), "{s}");
        assert!(s.contains("\n\n👤 <b>Sessions</b>\nNo user is signed in."), "{s}");
        // an active, unlocked session says so; an unknown lock state is left out
        let unlocked = SessionInfo {
            user: "alice".into(),
            state: "Active".into(),
            station: "Console".into(),
            locked: Some(false),
            ..Default::default()
        };
        assert_eq!(session_line(&unlocked), "• alice · Console · Active · Unlocked");
        assert_eq!(session_line(&SessionInfo { locked: None, ..unlocked }), "• alice · Console · Active");
        // the Vigil line without a version or start time
        assert_eq!(vigil_line("", 0, T), "running");
        assert_eq!(vigil_line("1.2.3", 0, T), "v1.2.3");
        assert_eq!(vigil_line(" ", T - 7200, T), "running for 2h 0m");
    }

    #[test]
    fn every_builder_keyboard_is_valid() {
        let screens = vec![
            main_menu(&MenuView::default()),
            status_screen(&StatusView::default()),
            network_screen(&Err("x".into())),
            battery_screen(&Err("x".into())),
            history_screen(&[]),
            features_screen(&FeatureSet::default()),
            tailscale_screen(&ts_full()),
            help_screen(60, 300),
            confirm_screen(PowerAction::Hibernate, "PC", 60, "abc"),
            disabled_screen(Feature::NetworkInfo),
            plain_text_hint(),
            lock_result(&Ok(LockReport { message: "ok".into(), state: LockState::Locked, simulated: false })),
            lock_result(&Err("x".into())),
            logout_result(&Err("x".into())),
            power_cancelled(PowerAction::Sleep),
            screenshot_failed("x"),
            screenshot_black("x"),
            screenshot_usage(),
            (screenshot_caption(&shot_view()), Some(screenshot_keyboard())),
            backlog_ignored_screen(&CallbackAction::ScreenshotWake, &FeatureSet::default()),
        ];
        for sc in &screens {
            for d in datas(sc) {
                assert!(d.len() <= MAX_CALLBACK_DATA);
                assert!(CallbackAction::parse(&d).is_some(), "{d}");
            }
            assert!(sc.0.chars().count() < 4096);
        }
    }

    fn sample_perf() -> PerfReport {
        use crate::sys::perf::{CpuStats, GpuStats, MemoryStats, NetStats, VolumeStats};
        PerfReport {
            sample_ms: 1040,
            cpu: Some(CpuStats {
                total_pct: 16.5,
                user_pct: 9.6,
                kernel_pct: 6.9,
                logical_cpus: 8,
                ..Default::default()
            }),
            memory: Some(MemoryStats {
                total: 32 * 1024 * 1024 * 1024,
                available: 18 * 1024 * 1024 * 1024,
                ..Default::default()
            }),
            gpus: vec![
                GpuStats {
                    index: 0,
                    name: "Example <iGPU>".into(),
                    kind: GpuKind::Integrated,
                    utilization_pct: 3.2,
                    busiest_engine: Some("3D".into()),
                    shared_used: 256 * 1024 * 1024,
                    ..Default::default()
                },
                GpuStats {
                    index: 1,
                    name: "Example dGPU".into(),
                    kind: GpuKind::Discrete,
                    utilization_pct: 0.0,
                    temperature_c: Some(49.0),
                    dedicated_used: 512 * 1024 * 1024,
                    dedicated_total: 6 * 1024 * 1024 * 1024,
                    ..Default::default()
                },
            ],
            thermal_zones_c: vec![75.0],
            volumes: vec![
                VolumeStats {
                    letter: "C".into(),
                    label: "System".into(),
                    total: 1000,
                    free: 138,
                    disk: Some(DiskStats {
                        number: 1,
                        model: "Example SSD 1TB".into(),
                        media: MediaKind::Ssd,
                        bus: "RAID".into(),
                        active_pct: Some(2.0),
                        read_bps: Some(742.0 * 1024.0),
                        write_bps: Some(447.0 * 1024.0),
                    }),
                },
                VolumeStats { letter: "D".into(), total: 1000, free: 255, disk: None, ..Default::default() },
            ],
            network: vec![NetStats {
                name: "Wi-Fi".into(),
                kind: "Wi-Fi".into(),
                sent_bps: 16.4 * 1024.0,
                received_bps: 645.0,
                link_bps: 0,
            }],
            helper_peak_private: 2 * 1024 * 1024 + 300 * 1024,
            helper_peak_working_set: 9 * 1024 * 1024,
            notes: vec![],
        }
    }

    #[test]
    fn performance_formatting_helpers() {
        assert_eq!(fmt_bytes(34_182_582_272), "31.84 GB");
        assert_eq!(fmt_bytes(512 * 1024 * 1024), "512.0 MB");
        assert_eq!(fmt_bytes(1536), "2 KB");
        assert_eq!(fmt_bytes(12), "12 B");
        assert_eq!(fmt_rate(731.0), "731 B/s");
        assert_eq!(fmt_rate(7.77 * 1024.0), "7.77 KB/s");
        assert_eq!(fmt_rate(16.4 * 1024.0), "16.4 KB/s");
        assert_eq!(fmt_rate(120.0 * 1024.0 * 1024.0), "120 MB/s");
        assert_eq!(fmt_rate(-5.0), "0 B/s");
        assert_eq!(fmt_rate(f64::NAN), "0 B/s");
        assert_eq!(fmt_temp(75.0), "75.0 °C (167.0 °F)");
        assert_eq!(plain_text("<b>A &amp; B</b> &lt;x&gt; &quot;q&quot;"), "A & B <x> \"q\"");
    }

    #[test]
    fn performance_screen_layout() {
        let (s, kb) = performance_screen(&Ok(sample_perf()), "MY-PC");
        assert!(s.starts_with("⚡ <b>Live Performance</b> · <code>MY-PC</code>\n\n🧠 <b>CPU: 16.5%</b>\n"), "{s}");
        for line in [
            "🧠 <b>CPU: 16.5%</b>",
            "├ User: 9.6%",
            "├ Kernel: 6.9%",
            "└ Available: 83.5%",
            "🎮 <b>GPU</b>",
            "├ Average: 1.6%",
            "├ Maximum: 3.2%",
            "├ GPU 0 · Example &lt;iGPU&gt;: 3.2% (3D)",
            "│  └ Shared memory in use: 256.0 MB",
            "└ GPU 1 · Example dGPU: 0.0% · 49 °C",
            "   └ Dedicated memory: 512.0 MB / 6.00 GB",
            "💾 <b>Memory: 44%</b>",
            "├ Total: 32.00 GB",
            "├ Used: 14.00 GB",
            "└ Available: 18.00 GB",
            "🌡️ <b>Temperature</b>",
            "├ Average: 62.0 °C (143.6 °F)",
            "├ Maximum: 75.0 °C (167.0 °F)",
            "└ Sensors: Thermal zone 75 °C · GPU 1 49 °C",
            "💽 <b>Storage</b>",
            "├ <b>C:</b> System · 86.2%",
            "│  ├ Used: 862 B",
            "│  ├ Available: 138 B",
            "│  ├ SSD (RAID) · Example SSD 1TB",
            "│  └ Disk 1 · Active 2% · Read 742 KB/s · Write 447 KB/s",
            "└ <b>D:</b> · 74.5%",
            "   ├ Used: 745 B",
            "   └ Available: 255 B",
            "🌐 <b>Network</b> · Wi-Fi",
            "├ Sent: 16.4 KB/s",
            "└ Received: 645 B/s",
        ] {
            assert!(s.lines().any(|l| l == line), "missing line {line:?} in\n{s}");
        }
        // sections are separated by one blank line; nothing follows the network section
        assert!(s.contains("└ Available: 83.5%\n\n🎮 <b>GPU</b>\n"), "{s}");
        assert!(s.contains("\n\n💾 <b>Memory: 44%</b>\n"), "{s}");
        assert!(s.ends_with("└ Received: 645 B/s"), "{s}");
        // no measurement footnote and no rules
        for gone in ["⏱", "Measured over", "sampler", "now closed", "service ", "📈", "━"] {
            assert!(!s.contains(gone), "{gone:?} in\n{s}");
        }
        // one emoji on the title and on each section heading, none anywhere else
        let with_emoji: Vec<&str> = s.lines().filter(|l| !emoji_in(l).is_empty()).collect();
        assert_eq!(
            with_emoji,
            vec![
                "⚡ <b>Live Performance</b> · <code>MY-PC</code>",
                "🧠 <b>CPU: 16.5%</b>",
                "🎮 <b>GPU</b>",
                "💾 <b>Memory: 44%</b>",
                "🌡️ <b>Temperature</b>",
                "💽 <b>Storage</b>",
                "🌐 <b>Network</b> · Wi-Fi",
            ]
        );
        assert!(s.len() < 4096);
        let kb = kb.unwrap();
        let data: Vec<&str> = kb.inline_keyboard.iter().flatten().filter_map(|b| b.callback_data.as_deref()).collect();
        assert_eq!(data, vec!["nav:perf", "nav:main"]);
        let (e, _) = performance_screen(&Err("timeout <x>".into()), "MY-PC");
        assert!(e.ends_with("\n\nCould not measure the performance: timeout &lt;x&gt;"), "{e}");
    }

    #[test]
    fn performance_degrades_per_section() {
        // nothing measurable: only the temperature line explains itself; sampler notes are not shown
        let s = perf_block(&PerfReport { notes: vec!["GPU: no adapters".into()], ..Default::default() }, 10);
        assert_eq!(s, "🌡️ <b>Temperature</b>\n└ <i>No temperature sensor reported by this PC</i>");
        // many drives: the list is capped and the rest counted
        let mut r = sample_perf();
        r.volumes = (0..12)
            .map(|i| crate::sys::perf::VolumeStats {
                letter: char::from(b'D' + i).to_string(),
                total: 10,
                free: 5,
                ..Default::default()
            })
            .collect();
        let s = perf_block(&r, 6);
        assert!(s.contains("└ … and 6 more"), "{s}");
        // several network adapters: totals plus one line each
        r.network.push(crate::sys::perf::NetStats { name: "Ethernet".into(), sent_bps: 1024.0, ..Default::default() });
        let s = perf_block(&r, 6);
        assert!(s.ends_with("\n\n🌐 <b>Network</b>\n├ Sent: 17.4 KB/s\n├ Received: 645 B/s\n├ Wi-Fi: ↑ 16.4 KB/s · ↓ 645 B/s\n└ Ethernet: ↑ 1.00 KB/s · ↓ 0 B/s"), "{s}");
    }

    #[test]
    fn status_shows_the_state_first_then_live_performance() {
        let base = StatusView { performance: Some(Ok(sample_perf())), ..status_view() };
        let (s, _) = status_screen(&base);
        let state = s.find("\nState: 🔒 Locked").expect("state line");
        let sessions = s.find("\n\n👤 <b>Sessions</b>\n").unwrap();
        let cpu = s.find("\n\n🧠 <b>CPU: 16.5%</b>\n").expect("performance block");
        assert!(state < sessions && sessions < cpu, "state, sessions, then live performance:\n{s}");
        assert!(s.chars().count() < 4096);
        let (off, _) = status_screen(&StatusView { performance: None, ..base.clone() });
        assert!(!off.contains("CPU:"), "feature off: no block");
        let (err, _) = status_screen(&StatusView { performance: Some(Err("timeout <x>".into())), ..base });
        assert!(err.ends_with("\n\n⚡ <b>Performance</b>\nUnavailable: timeout &lt;x&gt;"), "{err}");
    }

    #[test]
    fn lock_results() {
        let report = |state: LockState, simulated: bool| LockReport {
            message: "Locked 1 session: <alice> (Console)".into(),
            state,
            simulated,
        };
        let (s, kb) = lock_result(&Ok(report(LockState::Locked, false)));
        assert_eq!(
            s,
            "🔒 <b>PC Locked</b>\n\nState: Locked (verified)\n<i>Locked 1 session: &lt;alice&gt; (Console)</i>"
        );
        assert_eq!(kb.unwrap().callback_datas(), vec!["nav:main"]);
        // Windows still says unlocked after the wait: requested, but not confirmed
        let (s, _) = lock_result(&Ok(report(LockState::Unlocked, false)));
        assert!(s.starts_with("🟡 <b>Lock Not Confirmed</b>\n\nThe lock was requested, but Windows did not report the PC as locked within 5 seconds.\nState: Unlocked\n"), "{s}");
        assert!(!s.contains("PC Locked") && !s.contains("verified"), "{s}");
        let (s, _) = lock_result(&Ok(report(LockState::Unknown, false)));
        assert!(s.contains("Lock Not Confirmed") && s.contains("\nState: Unknown\n"), "{s}");
        // dry run: simulated, says so, never "verified"
        let (s, _) = lock_result(&Ok(LockReport {
            message: "DRY-RUN: would lock 1 active session(s).".into(),
            state: LockState::Unlocked,
            simulated: true,
        }));
        assert_eq!(
            s,
            "<b>Lock Simulated</b>\n\n<i>Dry-run mode: nothing was locked.</i>\nState: Unlocked\n\
             <i>DRY-RUN: would lock 1 active session(s).</i>"
        );
        let (s, _) = lock_result(&Err("No user is logged in — nothing to <lock>.".into()));
        assert_eq!(s, "❌ <b>Lock Failed</b>\n\nNo user is logged in — nothing to &lt;lock&gt;.");
        assert_eq!(
            logout_result(&Ok("Logged off alice (session 1).".into())).0,
            "<b>Log Out</b>\nLogged off alice (session 1)."
        );
        assert_eq!(logout_result(&Err("x".into())).0, "❌ <b>Log Out Failed</b>\nx");
    }

    fn shot_view() -> ScreenshotView {
        ScreenshotView {
            computer: "MY-PC".into(),
            width: 1920,
            height: 1080,
            monitors: 1,
            desktop: CapturedDesktop::Desktop,
            lock_state: LockState::Unlocked,
            taken_unix: T,
        }
    }

    #[test]
    fn screenshot_caption_layout() {
        let when = fmt_event_time(T);
        assert_eq!(
            screenshot_caption(&shot_view()),
            format!("📸 <b>Screenshot</b> · <code>MY-PC</code>\n\nScreen: 1920 × 1080\nState: Unlocked\nTaken: {when}")
        );
        // several monitors, the lock screen, locked
        let locked = ScreenshotView {
            width: 3840,
            monitors: 2,
            desktop: CapturedDesktop::SecureDesktop,
            lock_state: LockState::Locked,
            ..shot_view()
        };
        assert_eq!(
            screenshot_caption(&locked),
            format!(
                "📸 <b>Screenshot</b> · <code>MY-PC</code>\n\nScreen: 3840 × 1080 · 2 monitors\nShowing: Lock or sign-in \
                 screen\nState: 🔒 Locked\nTaken: {when}"
            )
        );
        let saver = screenshot_caption(&ScreenshotView { desktop: CapturedDesktop::ScreenSaver, ..shot_view() });
        assert!(saver.contains("\nShowing: Screen saver\n"), "{saver}");
        // the computer name is escaped and bounded; no name, no code block
        let evil = screenshot_caption(&ScreenshotView { computer: format!("<b>{}", "x".repeat(500)), ..shot_view() });
        assert!(evil.starts_with("📸 <b>Screenshot</b> · <code>&lt;b&gt;x"), "{evil}");
        assert!(evil.chars().count() < MAX_CAPTION_CHARS, "{evil}");
        let anon = screenshot_caption(&ScreenshotView { computer: " ".into(), ..shot_view() });
        assert!(anon.starts_with("📸 <b>Screenshot</b>\n\nScreen: "), "{anon}");
    }

    /// Telegram's caption limit (the upload shortens longer captions, but ours never get there).
    const MAX_CAPTION_CHARS: usize = crate::telegram::upload::MAX_CAPTION_LEN;

    #[test]
    fn screenshot_file_names() {
        let t = crate::util::time::to_local(T);
        let name = screenshot_file_name(T);
        assert_eq!(
            name,
            format!(
                "screenshot-{:04}{:02}{:02}-{:02}{:02}{:02}.jpg",
                t.year, t.month, t.day, t.hour, t.minute, t.second
            )
        );
        assert_eq!(name.len(), "screenshot-20261223-143025.jpg".len());
        // what an upload accepts as a file name
        assert!(name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.'), "{name}");
    }

    #[test]
    fn screenshot_screens() {
        assert_eq!(screenshot_keyboard().callback_datas(), vec!["act:screenshot", "nav:main"]);
        assert_eq!(screenshot_keyboard().inline_keyboard[0][0].text, "New Screenshot");
        assert_eq!(screenshot_keyboard().inline_keyboard[0][1].text, "Main Menu");

        let (s, kb) = screenshot_failed("Windows is switching users, try again in a few <seconds>.");
        assert_eq!(
            s,
            "❌ <b>Screenshot Failed</b>\n\nReason: Windows is switching users, try again in a few &lt;seconds&gt;."
        );
        let kb = kb.unwrap();
        assert_eq!(kb.callback_datas(), vec!["act:screenshot", "nav:main"]);
        assert_eq!(kb.inline_keyboard[0][0].text, "Try Again");

        let (s, kb) = screenshot_black("The screen is completely black.");
        assert!(s.starts_with("<b>Screen Is Black</b>\n\nThe screen is completely black.\n\n<i>"), "{s}");
        assert!(s.contains("anyone at the PC will notice"), "{s}");
        let kb = kb.unwrap();
        assert_eq!(kb.callback_datas(), vec!["act:shotwake", "nav:main"]);
        assert_eq!(kb.inline_keyboard[0][0].text, "Wake Display and Retry");

        let (s, kb) = screenshot_usage();
        assert!(s.starts_with("Usage: <code>/screenshot</code>") && s.contains("<code>/screenshot file</code>"));
        assert!(kb.is_none());
        assert_eq!(SCREENSHOT_BUSY, "A screenshot is already being taken.");
    }

    /// The emoji design, the same `<emoji> <b>Title</b>` layout as the alerts: exactly one emoji in
    /// front of every screen title, every section heading of the status and performance screens and
    /// every main-menu button. A navigation button (and Screenshot) has the emoji of the screen it
    /// opens; the power buttons open the ⚠️ confirmation. Body lines carry no emoji except the
    /// 🟢/🔴/🟡/🔒 state markers; the other buttons (feature toggles aside, which lead with 🟢/🔴),
    /// the help and Tailscale sections and the fixed notices have none. No "(immediate)" notes, no
    /// ━ rules.
    #[test]
    fn screens_follow_the_emoji_design() {
        const STATE_MARKERS: [char; 4] = ['🟢', '🔴', '🟡', '🔒'];
        // the section headings of the status and performance screens
        const SECTIONS: [&str; 8] = [
            "👤 <b>Sessions</b>",
            "⚡ <b>Performance</b>",
            "🧠 <b>CPU: ",
            "🎮 <b>GPU</b>",
            "💾 <b>Memory: ",
            "🌡️ <b>Temperature</b>",
            "💽 <b>Storage</b>",
            "🌐 <b>Network</b>",
        ];
        let decoration =
            |s: &str| -> Vec<char> { emoji_in(s).into_iter().filter(|c| !STATE_MARKERS.contains(c)).collect() };
        let main = main_keyboard();
        // buttons off the main menu: no emoji, except a feature toggle, which leads with its 🟢/🔴
        let plain_buttons = |kb: &Option<InlineKeyboardMarkup>| {
            for b in kb.iter().filter(|k| **k != main).flat_map(|k| k.inline_keyboard.iter().flatten()) {
                let toggle = matches!(
                    CallbackAction::parse(b.callback_data.as_deref().unwrap_or_default()),
                    Some(CallbackAction::ToggleFeature(_))
                );
                let label = match b.text.split_once(' ') {
                    Some((dot, label)) if toggle && (dot == "🟢" || dot == "🔴") => label,
                    _ => b.text.as_str(),
                };
                assert!(emoji_in(label).is_empty(), "emoji on button {:?}", b.text);
            }
        };

        // main menu: exactly these buttons, one emoji each; a navigation button (and Screenshot)
        // has the same emoji as the screen it opens
        let texts: Vec<&str> = main.inline_keyboard.iter().flatten().map(|b| b.text.as_str()).collect();
        assert_eq!(texts, MAIN_MENU_BUTTONS);
        let title_of = |nav: Nav| -> String {
            match nav {
                Nav::Main => main_menu(&MenuView::default()).0,
                Nav::Status => status_screen(&status_view()).0,
                Nav::Performance => performance_screen(&Ok(sample_perf()), "PC").0,
                Nav::Network => network_screen(&Ok(NetworkInfo::default())).0,
                Nav::Battery => battery_screen(&Ok(BatteryInfo::default())).0,
                Nav::History => history_screen(&[]).0,
                Nav::Features => features_screen(&FeatureSet::default()).0,
                Nav::Tailscale => tailscale_screen(&ts_full()).0,
                Nav::Help => help_screen(60, 300).0,
            }
        };
        for b in main.inline_keyboard.iter().flatten() {
            let (mark, label) = b.text.split_once(' ').expect("emoji, space, label");
            assert_eq!(emoji_in(mark).len(), 1, "{:?}", b.text);
            assert!(emoji_in(label).is_empty(), "{:?}", b.text);
            let opens = match CallbackAction::parse(b.callback_data.as_deref().unwrap_or_default()) {
                Some(CallbackAction::Nav(nav)) => Some(title_of(nav)),
                Some(CallbackAction::Screenshot) => Some(screenshot_caption(&shot_view())),
                Some(CallbackAction::Power(action)) => {
                    let (confirm, _) = confirm_screen(action, "PC", 60, "abc");
                    assert!(confirm.starts_with("⚠️ <b>Confirm "), "{:?} opens\n{confirm}", b.text);
                    None
                }
                _ => None,
            };
            if let Some(screen) = opens {
                assert!(screen.starts_with(&format!("{mark} <b>")), "{:?} opens\n{screen}", b.text);
            }
        }

        // screens with one emoji on the title: (title, screen, has status/performance sections)
        let op = |success: bool| TailscaleOpResult { success, steps: vec![], status: ts_full(), error: None };
        let lock_report =
            |state: LockState, simulated: bool| lock_result(&Ok(LockReport { message: "m".into(), state, simulated }));
        let with_perf = StatusView { performance: Some(Ok(sample_perf())), dry_run: true, ..status_view() };
        let perf_failed = StatusView { performance: Some(Err("x".into())), ..status_view() };
        let titled: Vec<(&str, Screen, bool)> = vec![
            ("🖥️ <b>Vigil Remote Control</b>", main_menu(&MenuView { dry_run: true, ..Default::default() }), false),
            ("📊 <b>System Status</b>", status_screen(&status_view()), true),
            ("📊 <b>System Status</b>", status_screen(&with_perf), true),
            ("📊 <b>System Status</b>", status_screen(&perf_failed), true),
            ("⚡ <b>Live Performance</b>", performance_screen(&Ok(sample_perf()), "PC"), true),
            ("🌐 <b>Network Status</b>", network_screen(&Ok(NetworkInfo::default())), false),
            (
                "🔋 <b>Battery Status</b>",
                battery_screen(&Ok(BatteryInfo { present: true, ..Default::default() })),
                false,
            ),
            ("📜 <b>Login History</b>", history_screen(&[]), false),
            ("⚙️ <b>Features</b>", features_screen(&FeatureSet::default()), false),
            ("🔗 <b>Tailscale</b>", tailscale_screen(&ts_full()), false),
            ("❓ <b>Help</b>", help_screen_with(60, 300, Some(600)), false),
            ("❓ <b>Help</b>", help_screen(60, 300), false),
            ("👥 <b>Telegram Users</b>", users_screen(&users(), 123_456_789), false),
            ("📸 <b>Screenshot</b>", (screenshot_caption(&shot_view()), Some(screenshot_keyboard())), false),
            ("⚠️ <b>Confirm Shutdown</b>", confirm_screen(PowerAction::Shutdown, "PC", 60, "abc"), false),
            ("✅ <b>Pairing Complete</b>", paired_screen("PC"), false),
            ("✅ <b>Tailscale Up Completed</b>", tailscale_result(true, &op(true)), false),
            ("❌ <b>Tailscale Down Failed</b>", tailscale_result(false, &op(false)), false),
            ("❌ <b>Tailscale Up Failed</b>", tailscale_failed(true, "x"), false),
            ("❌ <b>Shutdown Failed</b>", power_result(PowerAction::Shutdown, "PC", 5, &Err("x".into()), false), false),
            ("🔒 <b>PC Locked</b>", lock_report(LockState::Locked, false), false),
            ("🟡 <b>Lock Not Confirmed</b>", lock_report(LockState::Unlocked, false), false),
            ("❌ <b>Lock Failed</b>", lock_result(&Err("x".into())), false),
            ("❌ <b>Log Out Failed</b>", logout_result(&Err("x".into())), false),
            ("❌ <b>Screenshot Failed</b>", screenshot_failed("The screen capture helper failed."), false),
        ];
        for (title, (text, kb), sections) in &titled {
            assert!(!text.contains('━'), "{text}");
            let mut lines = text.lines();
            let first = lines.next().unwrap_or_default();
            assert!(first.starts_with(title), "title {title:?} expected in\n{text}");
            assert_eq!(emoji_in(first).len(), 1, "one emoji on the title: {first:?}");
            for line in lines {
                if *sections {
                    assert!(!line.starts_with("<b>"), "section heading without its emoji: {line:?}");
                    if !decoration(line).is_empty() {
                        assert!(SECTIONS.iter().any(|h| line.starts_with(h)), "emoji on a body line: {line:?}");
                        assert_eq!(emoji_in(line).len(), 1, "one emoji on a heading: {line:?}");
                    }
                } else {
                    assert!(decoration(line).is_empty(), "emoji on a body line: {line:?} in\n{text}");
                }
            }
            plain_buttons(kb);
        }
        // every section of the status screen is there, each with its emoji
        let (status, _) = status_screen(&with_perf);
        for heading in SECTIONS.iter().filter(|h| !h.contains("Performance")) {
            assert!(status.lines().any(|l| l.starts_with(heading)), "{heading:?} missing in\n{status}");
        }
        assert!(status_screen(&perf_failed).0.ends_with("\n\n⚡ <b>Performance</b>\nUnavailable: x"));
        // help and Tailscale sections stay plain
        let (help, _) = help_screen_with(60, 300, Some(600));
        assert!(!help.contains("(immediate)") && !help.contains("(asks for confirmation)"), "{help}");
        assert!(help.contains("\n<b>Power</b>\n/shutdown · /restart · /sleep · /hibernate\n"), "{help}");
        assert!(help.contains("\n<b>Session</b>\n/lock — lock the PC\n"), "{help}");
        assert!(tailscale_screen(&ts_full()).0.contains("\n\n<b>Health Warnings</b>\n"));
        assert!(tailscale_result(true, &op(true)).0.contains("\n<b>Current Status</b>\n"));

        // progress, notice and neutral result screens: no emoji at all (state markers aside)
        let fs = FeatureSet::default();
        let plain: Vec<Screen> = vec![
            power_result(PowerAction::Hibernate, "PC", 5, &Ok("x".into()), false),
            power_result(PowerAction::Restart, "PC", 5, &Ok("x".into()), true),
            power_unavailable(PowerAction::Hibernate, "x"),
            power_progress(PowerAction::Shutdown),
            power_expired(PowerAction::Shutdown),
            power_cancelled(PowerAction::Shutdown),
            superseded(PowerAction::Sleep),
            nothing_to_cancel(),
            disabled_screen(Feature::NetworkInfo),
            lock_report(LockState::Unlocked, true),
            logout_result(&Ok("m".into())),
            screenshot_black("The screen is completely black."),
            screenshot_usage(),
            tailscale_progress(true),
            tailscale_usage(),
            already_paired_screen(),
            plain_text_hint(),
            clear_disabled(),
            unknown_command(),
            backlog_ignored_screen(&CallbackAction::ToggleFeature(Feature::SshMonitoring), &fs),
            backlog_ignored_screen(&CallbackAction::TailscaleUp, &fs),
            backlog_ignored_screen(&CallbackAction::RemoveUser(5), &fs),
            backlog_ignored_screen(&CallbackAction::ScreenshotWake, &fs),
            backlog_ignored_screen(&CallbackAction::Lock, &fs),
        ];
        for (text, kb) in &plain {
            assert!(decoration(text).is_empty(), "emoji in\n{text}");
            plain_buttons(kb);
        }

        // fixed notices and answers are plain sentences
        for constant in [
            ACCESS_DENIED,
            NOT_AUTHORIZED,
            CONFIRMATION_INVALID,
            UNKNOWN_BUTTON,
            UNKNOWN_COMMAND,
            TAILSCALE_BUSY,
            SCREENSHOT_BUSY,
            BACKLOG_IGNORED,
            POWER_MANAGEMENT_SCOPE,
            ALREADY_PAIRED,
            ONLY_ADMINS,
            CANNOT_REMOVE_SELF,
            HOW_TO_PAIR,
        ] {
            assert!(constant.chars().next().is_some_and(|c| c.is_ascii_alphabetic()), "{constant}");
            assert!(emoji_in(constant).is_empty(), "{constant}");
        }
    }
}
