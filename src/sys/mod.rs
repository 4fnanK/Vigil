//! Windows system operations behind an explicit allowlist ([`SystemActions`]).
//!
//! Nothing in this crate ever executes a command string received from Telegram: every action is
//! a fixed Rust function, and the only programs ever started from here are the Tailscale CLI
//! (`tailscale.exe status --json --peers=false | up | down`, discovered from the registry/service
//! config), our own `Vigil.exe --lock` session helper, our own `Vigil.exe --screenshot [--wake]`
//! screen capture helper and our own `Vigil.exe ssid-helper` / `Vigil.exe perf-helper` (Wi-Fi
//! SSID lookup and performance snapshot kept out of the service process) — all with fixed
//! argument lists, created under `process::SPAWN_LOCK`.

pub mod battery;
pub mod network;
pub mod perf;
pub mod power;
pub mod privilege;
pub mod process;
pub mod scm;
pub mod screenshot;
pub mod session;
pub mod sysinfo;
pub mod tailscale;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The four power actions that require confirmation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PowerAction {
    Shutdown,
    Restart,
    Sleep,
    Hibernate,
}

impl PowerAction {
    pub const ALL: [PowerAction; 4] =
        [PowerAction::Shutdown, PowerAction::Restart, PowerAction::Sleep, PowerAction::Hibernate];

    pub fn key(self) -> &'static str {
        match self {
            PowerAction::Shutdown => "shutdown",
            PowerAction::Restart => "restart",
            PowerAction::Sleep => "sleep",
            PowerAction::Hibernate => "hibernate",
        }
    }

    pub fn from_key(k: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|a| a.key() == k)
    }

    pub fn label(self) -> &'static str {
        match self {
            PowerAction::Shutdown => "Shutdown",
            PowerAction::Restart => "Restart",
            PowerAction::Sleep => "Sleep",
            PowerAction::Hibernate => "Hibernate",
        }
    }
}

/// Physical medium of the primary connection.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum ConnectionType {
    WiFi,
    Ethernet,
    Cellular,
    /// Virtual/tunnel or unknown medium, with a description.
    Other(String),
    #[default]
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum InternetStatus {
    Connected,
    LocalOnly,
    CaptivePortal,
    Disconnected,
    #[default]
    Unknown,
}

/// Result of `/network` (deliberately minimal: no passwords, no scan results, no BSSIDs).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NetworkInfo {
    pub connection: ConnectionType,
    /// Adapter friendly name (e.g. `WiFi`, `Ethernet`).
    pub adapter: Option<String>,
    /// Connected Wi-Fi SSID (Wi-Fi only).
    pub ssid: Option<String>,
    /// Explanation when the SSID could not be read (e.g. location services off).
    pub ssid_note: Option<String>,
    /// Local IPv4 address of the primary interface.
    pub ipv4: Option<String>,
    pub internet: InternetStatus,
    /// When the default route goes through a VPN/tunnel (e.g. Tailscale exit node), its name.
    pub vpn: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AcStatus {
    Connected,
    Disconnected,
    #[default]
    Unknown,
}

/// Result of `/battery`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BatteryInfo {
    /// False on desktops without a battery.
    pub present: bool,
    pub percent: Option<u8>,
    pub charging: bool,
    /// Fully charged on AC (not charging, but not discharging either).
    pub full: bool,
    pub ac: AcStatus,
    /// Estimated remaining seconds when discharging.
    pub seconds_left: Option<u32>,
    pub battery_saver: bool,
}

/// State of a Windows service as seen by the SCM.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum ServiceState {
    NotInstalled,
    Stopped,
    StartPending,
    StopPending,
    Running,
    Paused,
    #[default]
    Unknown,
}

impl ServiceState {
    pub fn label(&self) -> &'static str {
        match self {
            ServiceState::NotInstalled => "Not installed",
            ServiceState::Stopped => "Stopped",
            ServiceState::StartPending => "Starting",
            ServiceState::StopPending => "Stopping",
            ServiceState::Running => "Running",
            ServiceState::Paused => "Paused",
            ServiceState::Unknown => "Unknown",
        }
    }
}

/// Result of `/tailscale status`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TailscaleStatus {
    pub installed: bool,
    pub exe_path: Option<PathBuf>,
    pub version: Option<String>,
    pub service: ServiceState,
    /// The Tailscale app (`tailscale-ipn.exe`, the GUI that connects a user to tailscaled) runs in
    /// some session. Without it (and without Unattended mode) the backend stays in `NoState`.
    pub app_running: bool,
    /// Raw BackendState from `tailscale status --json` (`Running`, `Stopped`, `NeedsLogin`, `NoState`, `Starting` ...).
    pub backend_state: Option<String>,
    /// True when BackendState == Running.
    pub connected: bool,
    pub ipv4: Option<String>,
    pub ipv6: Option<String>,
    pub hostname: Option<String>,
    pub tailnet: Option<String>,
    /// Health warnings reported by tailscaled.
    pub health: Vec<String>,
    /// Login URL when NeedsLogin.
    pub auth_url: Option<String>,
    /// Error text when the status could not be obtained.
    pub error: Option<String>,
}

/// Result of `/tailscale up` / `/tailscale down`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TailscaleOpResult {
    pub success: bool,
    /// Human-readable step log (`✅ Service started`, `✅ tailscale up: Success.` ...).
    pub steps: Vec<String>,
    /// Final verified status.
    pub status: TailscaleStatus,
    pub error: Option<String>,
}

/// An interactive Windows session (console or RDP).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionInfo {
    pub id: u32,
    pub user: String,
    pub domain: String,
    /// `Active`, `Disconnected`, ...
    pub state: String,
    /// `Console`, `RDP-Tcp#0`, ...
    pub station: String,
    /// Lock state when known.
    pub locked: Option<bool>,
    /// RDP client address when known.
    pub client_address: Option<String>,
}

/// Is the computer locked? Derived from the active user sessions
/// ([`session::computer_lock_state`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LockState {
    /// Every active user session is locked.
    Locked,
    /// At least one active user session is unlocked (in use).
    Unlocked,
    /// No user session is active (nobody is signed in, or every session is disconnected).
    NoUser,
    /// Windows did not report the lock state of the active session(s).
    #[default]
    Unknown,
}

impl LockState {
    /// `Locked`, `Unlocked`, `No user signed in`, `Unknown`.
    pub fn label(self) -> &'static str {
        match self {
            LockState::Locked => "Locked",
            LockState::Unlocked => "Unlocked",
            LockState::NoUser => "No user signed in",
            LockState::Unknown => "Unknown",
        }
    }

    /// The lock state of the computer with these sessions.
    pub fn from_sessions(sessions: &[SessionInfo]) -> LockState {
        session::computer_lock_state(sessions)
    }
}

/// Result of a verified lock ([`SystemActions::lock_verified`]).
#[derive(Clone, Debug, PartialEq)]
pub struct LockReport {
    /// What the lock request did, e.g. `Locked 1 session: alex (Console)`.
    pub message: String,
    /// The lock state read back after the request (after waiting for it, see
    /// [`LOCK_VERIFY_TIMEOUT`]).
    pub state: LockState,
    /// Dry-run: nothing was locked, the state was only read.
    pub simulated: bool,
}

impl LockReport {
    /// Windows reports the computer locked after a real lock request.
    pub fn verified(&self) -> bool {
        !self.simulated && self.state == LockState::Locked
    }
}

/// How long [`SystemActions::lock_verified`] waits for Windows to report the computer locked.
pub const LOCK_VERIFY_TIMEOUT: Duration = Duration::from_secs(5);
/// How often [`SystemActions::lock_verified`] reads the lock state while waiting.
pub const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Read the lock state with `read` until it is [`LockState::Locked`] or `timeout` has passed
/// (the first read happens at once, then one every `interval`). Returns the last state read.
pub fn wait_until_locked(mut read: impl FnMut() -> LockState, timeout: Duration, interval: Duration) -> LockState {
    let deadline = Instant::now() + timeout;
    loop {
        let state = read();
        let now = Instant::now();
        if state == LockState::Locked || now >= deadline {
            return state;
        }
        std::thread::sleep(interval.min(deadline - now));
    }
}

/// Result of the System Status screen.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemStatus {
    pub computer: String,
    pub os_version: String,
    /// Unix time of the last boot.
    pub boot_unix: i64,
    /// Unix time the service started.
    pub service_start_unix: i64,
    /// Private bytes of the service process.
    pub service_private_bytes: u64,
    /// Working set of the service process.
    pub service_working_set_bytes: u64,
    /// Total CPU time consumed by the service process (ms).
    pub service_cpu_ms: u64,
    pub sessions: Vec<SessionInfo>,
}

/// Every system operation the bot can perform. Implemented by [`RealSystem`] and by mocks.
pub trait SystemActions: Send + Sync {
    /// Is this power action supported right now (capabilities, hibernation enabled ...)?
    fn check_power(&self, action: PowerAction) -> Result<(), String>;
    /// Execute an (already confirmed) power action. Returns a success message once Windows has
    /// accepted the request. Sleep/hibernate return immediately and suspend on a worker thread.
    fn execute_power(&self, action: PowerAction) -> Result<String, String>;
    /// Lock every active interactive session.
    fn lock(&self) -> Result<String, String>;
    /// Is the computer locked right now? Derived from the active user sessions.
    fn lock_state(&self) -> LockState {
        LockState::from_sessions(&self.system_status().sessions)
    }
    /// `/lock`: [`SystemActions::lock`], then wait (up to [`LOCK_VERIFY_TIMEOUT`]) until Windows
    /// reports the computer locked, so the reply can say whether the lock really happened.
    /// Sessions that were locked already count as locked. In dry-run mode nothing is locked and
    /// the state is only read once.
    fn lock_verified(&self) -> Result<LockReport, String> {
        let message = self.lock()?;
        if self.is_dry_run() {
            return Ok(LockReport { message, state: self.lock_state(), simulated: true });
        }
        let state = wait_until_locked(|| self.lock_state(), LOCK_VERIFY_TIMEOUT, LOCK_POLL_INTERVAL);
        Ok(LockReport { message, state, simulated: false })
    }
    /// Log off the active interactive user session.
    fn logout(&self) -> Result<String, String>;
    fn network(&self) -> Result<NetworkInfo, String>;
    fn battery(&self) -> Result<BatteryInfo, String>;
    fn tailscale_status(&self) -> TailscaleStatus;
    fn tailscale_up(&self) -> TailscaleOpResult;
    fn tailscale_down(&self) -> TailscaleOpResult;
    fn system_status(&self) -> SystemStatus;
    /// Real-time performance snapshot (CPU, GPUs, memory, temperatures, storage, network),
    /// measured on demand by the short-lived `perf-helper` child process (~1 s).
    fn performance(&self) -> Result<perf::PerfReport, String> {
        Err("performance information is not available here".into())
    }
    /// `/screenshot`: a JPEG of everything the physical display shows (all monitors as one
    /// image, including the lock / sign-in screen), taken by the short-lived
    /// `Vigil.exe --screenshot` helper ([`screenshot`] module). `wake`: wake the display first
    /// (visible to anyone at the PC; only on request). Never simulated: a screenshot changes
    /// nothing.
    fn screenshot(&self, wake: bool) -> Result<screenshot::ScreenCapture, screenshot::ScreenshotError> {
        let _ = wake;
        Err(screenshot::ScreenshotError::Failed("Screenshots are not available here.".into()))
    }
    /// True when power, lock, logout and Tailscale up/down are simulated.
    fn is_dry_run(&self) -> bool;
}

/// Grace period (seconds) between accepting shutdown/restart and Windows starting it, so the
/// Telegram confirmation edit is delivered first.
pub const SHUTDOWN_GRACE_SECS: u32 = 5;

/// The production implementation. With `dry_run` every destructive action (power, lock, logout,
/// tailscale up/down) is simulated and only reported.
pub struct RealSystem {
    dry_run: bool,
    service_start_unix: i64,
    /// Cache of the last Tailscale status (time, value) — status is relatively expensive
    /// (spawns tailscale.exe) so the tray/menus reuse a recent value.
    ts_cache: Mutex<Option<(i64, TailscaleStatus)>>,
}

impl RealSystem {
    pub fn new(dry_run: bool, service_start_unix: i64) -> Arc<Self> {
        Arc::new(Self { dry_run, service_start_unix, ts_cache: Mutex::new(None) })
    }

    /// Cached Tailscale status if younger than `max_age_secs`, otherwise refreshed.
    pub fn tailscale_status_cached(&self, max_age_secs: i64) -> TailscaleStatus {
        let now = crate::util::time::now_unix();
        if let Some((t, s)) = self.ts_cache.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            && now - *t <= max_age_secs
        {
            return s.clone();
        }
        self.tailscale_status()
    }

    fn remember_ts(&self, s: &TailscaleStatus) {
        *self.ts_cache.lock().unwrap_or_else(|e| e.into_inner()) = Some((crate::util::time::now_unix(), s.clone()));
    }
}

impl SystemActions for RealSystem {
    fn check_power(&self, action: PowerAction) -> Result<(), String> {
        power::capability(action)
    }

    fn execute_power(&self, action: PowerAction) -> Result<String, String> {
        power::capability(action)?;
        if self.dry_run {
            return Ok(format!("DRY-RUN: {} was simulated (nothing happened).", action.label()));
        }
        power::execute(action, SHUTDOWN_GRACE_SECS)
    }

    fn lock(&self) -> Result<String, String> {
        if self.dry_run {
            let n = session::list_sessions().into_iter().filter(|s| s.state == "Active" && !s.user.is_empty()).count();
            return Ok(format!("DRY-RUN: would lock {n} active session(s)."));
        }
        session::lock_active_sessions(&crate::paths::tray_exe_path())
    }

    fn lock_state(&self) -> LockState {
        LockState::from_sessions(&session::list_sessions())
    }

    fn logout(&self) -> Result<String, String> {
        if self.dry_run {
            return match session::active_user_session() {
                Some(s) => Ok(format!("DRY-RUN: would log off {} (session {}).", s.user, s.id)),
                None => Err("No user is logged in.".into()),
            };
        }
        session::logoff_active_user()
    }

    fn network(&self) -> Result<NetworkInfo, String> {
        network::network_info()
    }

    fn battery(&self) -> Result<BatteryInfo, String> {
        battery::battery_info()
    }

    fn performance(&self) -> Result<perf::PerfReport, String> {
        perf::performance()
    }

    fn screenshot(&self, wake: bool) -> Result<screenshot::ScreenCapture, screenshot::ScreenshotError> {
        // Not simulated in dry-run mode: it changes nothing. Our own program file (the image the
        // SCM started from Program Files), like the perf helper.
        let exe = std::env::current_exe().unwrap_or_else(|_| crate::paths::service_exe_path());
        session::capture_console_screen(&exe, wake)
    }

    fn tailscale_status(&self) -> TailscaleStatus {
        let s = tailscale::status();
        self.remember_ts(&s);
        s
    }

    fn tailscale_up(&self) -> TailscaleOpResult {
        if self.dry_run {
            let st = self.tailscale_status();
            return TailscaleOpResult {
                success: true,
                steps: vec![
                    "DRY-RUN: would start the Tailscale service and the Tailscale app, then run `tailscale up`".into(),
                ],
                status: st,
                error: None,
            };
        }
        let r = tailscale::up();
        self.remember_ts(&r.status);
        r
    }

    fn tailscale_down(&self) -> TailscaleOpResult {
        if self.dry_run {
            let st = self.tailscale_status();
            return TailscaleOpResult {
                success: true,
                steps: vec![
                    "DRY-RUN: would run `tailscale down`, close the Tailscale app and stop the Tailscale service"
                        .into(),
                ],
                status: st,
                error: None,
            };
        }
        let r = tailscale::down();
        self.remember_ts(&r.status);
        r
    }

    fn system_status(&self) -> SystemStatus {
        let (private, ws) = sysinfo::process_memory();
        SystemStatus {
            computer: sysinfo::computer_name(),
            os_version: sysinfo::os_version(),
            boot_unix: sysinfo::boot_unix(),
            service_start_unix: self.service_start_unix,
            service_private_bytes: private,
            service_working_set_bytes: ws,
            service_cpu_ms: sysinfo::process_cpu_ms(),
            sessions: session::list_sessions(),
        }
    }

    fn is_dry_run(&self) -> bool {
        self.dry_run
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn session(id: u32, state: &str, locked: Option<bool>) -> SessionInfo {
        SessionInfo {
            id,
            user: format!("user{id}"),
            state: state.into(),
            station: "Console".into(),
            locked,
            ..Default::default()
        }
    }

    #[test]
    fn lock_state_from_sessions() {
        use LockState as L;
        let from = |s: &[SessionInfo]| LockState::from_sessions(s);
        assert_eq!(from(&[]), L::NoUser);
        assert_eq!(from(&[session(1, "Active", Some(true))]), L::Locked);
        assert_eq!(from(&[session(1, "Active", Some(false))]), L::Unlocked);
        assert_eq!(from(&[session(1, "Active", None)]), L::Unknown);
        // only active sessions count: a disconnected session alone is no signed-in user
        assert_eq!(from(&[session(1, "Disconnected", Some(false))]), L::NoUser);
        assert_eq!(from(&[session(1, "Active", Some(true)), session(2, "Disconnected", Some(false))]), L::Locked);
        // one unlocked active session is enough to call the PC unlocked
        assert_eq!(from(&[session(1, "Active", Some(true)), session(2, "Active", Some(false))]), L::Unlocked);
        assert_eq!(from(&[session(1, "Active", Some(true)), session(2, "Active", None)]), L::Unknown);
        // a session without a user is not a signed-in user
        let nobody = SessionInfo { user: String::new(), ..session(1, "Active", Some(false)) };
        assert_eq!(from(&[nobody]), L::NoUser);
        assert_eq!(L::Locked.label(), "Locked");
        assert_eq!(L::NoUser.label(), "No user signed in");
    }

    #[test]
    fn waiting_for_the_lock() {
        // locked at the third read
        let reads = AtomicUsize::new(0);
        let read = || {
            if reads.fetch_add(1, Ordering::SeqCst) >= 2 { LockState::Locked } else { LockState::Unlocked }
        };
        let state = wait_until_locked(read, Duration::from_secs(5), Duration::from_millis(1));
        assert_eq!(state, LockState::Locked);
        assert_eq!(reads.load(Ordering::SeqCst), 3);
        // never locked: the last state read is returned once the time is up
        let started = Instant::now();
        let state = wait_until_locked(|| LockState::Unlocked, Duration::from_millis(30), Duration::from_millis(5));
        assert_eq!(state, LockState::Unlocked);
        assert!(started.elapsed() >= Duration::from_millis(30));
        // a zero timeout still reads once
        assert_eq!(
            wait_until_locked(|| LockState::Locked, Duration::ZERO, Duration::from_millis(5)),
            LockState::Locked
        );
    }

    /// The default `lock_verified` locks once, then reads the state until it is locked.
    #[test]
    fn lock_verified_reads_the_state_back() {
        struct Sys {
            dry_run: bool,
            locks: AtomicUsize,
            status_reads: AtomicUsize,
            lock_result: Result<String, String>,
        }
        impl SystemActions for Sys {
            fn check_power(&self, _: PowerAction) -> Result<(), String> {
                Ok(())
            }
            fn execute_power(&self, _: PowerAction) -> Result<String, String> {
                unreachable!()
            }
            fn lock(&self) -> Result<String, String> {
                self.locks.fetch_add(1, Ordering::SeqCst);
                self.lock_result.clone()
            }
            fn logout(&self) -> Result<String, String> {
                unreachable!()
            }
            fn network(&self) -> Result<NetworkInfo, String> {
                unreachable!()
            }
            fn battery(&self) -> Result<BatteryInfo, String> {
                unreachable!()
            }
            fn tailscale_status(&self) -> TailscaleStatus {
                unreachable!()
            }
            fn tailscale_up(&self) -> TailscaleOpResult {
                unreachable!()
            }
            fn tailscale_down(&self) -> TailscaleOpResult {
                unreachable!()
            }
            fn system_status(&self) -> SystemStatus {
                // Windows reports the lock from the second read on
                let n = self.status_reads.fetch_add(1, Ordering::SeqCst);
                let locked = self.locks.load(Ordering::SeqCst) > 0 && n >= 1;
                SystemStatus { sessions: vec![session(1, "Active", Some(locked))], ..Default::default() }
            }
            fn is_dry_run(&self) -> bool {
                self.dry_run
            }
        }
        let sys = |dry_run: bool, lock_result: Result<String, String>| Sys {
            dry_run,
            locks: AtomicUsize::new(0),
            status_reads: AtomicUsize::new(0),
            lock_result,
        };

        let real = sys(false, Ok("Locked 1 session: user1 (Console)".into()));
        let r = real.lock_verified().unwrap();
        assert_eq!(r.state, LockState::Locked);
        assert!(r.verified());
        assert_eq!(r.message, "Locked 1 session: user1 (Console)");
        assert_eq!(real.locks.load(Ordering::SeqCst), 1);
        assert_eq!(real.status_reads.load(Ordering::SeqCst), 2, "read until locked");

        // dry run: simulated, read once, never verified
        let dry = sys(true, Ok("DRY-RUN: would lock 1 active session(s).".into()));
        let r = dry.lock_verified().unwrap();
        assert!(r.simulated && !r.verified());
        assert_eq!(r.state, LockState::Unlocked);
        assert_eq!(dry.status_reads.load(Ordering::SeqCst), 1);

        // a failed lock request is reported as such and nothing is read
        let failed = sys(false, Err("No user is logged in — nothing to lock.".into()));
        assert_eq!(failed.lock_verified().unwrap_err(), "No user is logged in — nothing to lock.");
        assert_eq!(failed.status_reads.load(Ordering::SeqCst), 0);
    }
}
