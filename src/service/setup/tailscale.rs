//! The Tailscale check of setup (pure text from a [`TailscaleCheck`], unit-tested): is Tailscale
//! installed, which version, which account is signed in, is it connected. Setup only reads the
//! state; it never runs `up` or `down`. Vigil works without Tailscale — only the /tailscale
//! commands in Telegram need it.

use super::style::{self, Tone};
use crate::sys::{ServiceState, TailscaleStatus};

/// Where Tailscale for Windows is downloaded.
pub(crate) const DOWNLOAD_URL: &str = "https://tailscale.com/download/windows";

/// Why setup looks at Tailscale at all.
pub(crate) const WHY: &str = "\
Tailscale puts this PC on your own private network, so Remote Desktop and SSH reach it from
anywhere without opening ports on the router. Vigil works without it; only the /tailscale
commands in Telegram need it.";

/// Recommended Tailscale setting (shown once it is installed).
pub(crate) const UNATTENDED: &str = "\
Tip: in the Tailscale app choose Settings -> Run unattended, so Tailscale stays connected
after a restart even before anyone signs in to Windows.";

/// What setup found.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TailscaleCheck {
    pub status: TailscaleStatus,
    /// Login name of the signed-in account (from the full status).
    pub account: Option<String>,
}

/// The state that decides what setup does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TsState {
    NotInstalled,
    /// The program is there, its Windows service is not: reinstall.
    ServiceMissing,
    /// The service is stopped; it starts with Windows (and with /tailscale up).
    ServiceStopped,
    NotSignedIn,
    /// Signed in, waiting for approval in the admin console.
    AwaitingApproval,
    Connected,
    /// Signed in, turned off (/tailscale up connects it).
    Off,
    /// Signed in or unknown, not connected right now (app not running, starting, ...).
    NotConnected,
}

impl TsState {
    /// Setup asks the user what to do (install / sign in first, or continue without).
    pub(crate) fn needs_action(self) -> bool {
        matches!(self, TsState::NotInstalled | TsState::ServiceMissing | TsState::NotSignedIn)
    }
}

pub(crate) fn classify(st: &TailscaleStatus) -> TsState {
    if !st.installed {
        return TsState::NotInstalled;
    }
    match st.service {
        ServiceState::NotInstalled => return TsState::ServiceMissing,
        ServiceState::Running => {}
        _ => return TsState::ServiceStopped,
    }
    if st.connected {
        return TsState::Connected;
    }
    match st.backend_state.as_deref() {
        Some("NeedsLogin") => TsState::NotSignedIn,
        Some("NeedsMachineAuth") => TsState::AwaitingApproval,
        Some("Stopped") => TsState::Off,
        _ => TsState::NotConnected,
    }
}

/// Account to show: the login name, else the tailnet name.
fn account(c: &TailscaleCheck) -> Option<String> {
    c.account.clone().or_else(|| c.status.tailnet.clone())
}

/// `● Connected · 100.64.0.5` and friends.
fn state_text(c: &TailscaleCheck) -> String {
    let st = &c.status;
    match classify(st) {
        TsState::NotInstalled => style::dot(Tone::Bad, "Not installed"),
        TsState::ServiceMissing => style::dot(Tone::Bad, "Installed, but its Windows service is missing"),
        TsState::ServiceStopped => style::dot(Tone::Warn, &format!("Service {}", st.service.label().to_lowercase())),
        TsState::NotSignedIn => style::dot(Tone::Bad, "Not signed in"),
        TsState::AwaitingApproval => style::dot(Tone::Warn, "Waiting for approval in the Tailscale admin console"),
        TsState::Connected => {
            let ip = st.ipv4.as_deref().map(|ip| format!(" · {ip}")).unwrap_or_default();
            style::dot(Tone::Good, &format!("Connected{ip}"))
        }
        TsState::Off => style::dot(Tone::Warn, "Turned off (/tailscale up connects it)"),
        TsState::NotConnected => style::dot(Tone::Warn, "Not connected right now"),
    }
}

/// The rows setup prints: Tailscale (state), Version, Account, Device.
pub(crate) fn rows(c: &TailscaleCheck) -> Vec<String> {
    let mut v = vec![style::row("Tailscale", &state_text(c))];
    if !c.status.installed {
        return v;
    }
    if let Some(ver) = &c.status.version {
        v.push(style::row("Version", ver));
    }
    match classify(&c.status) {
        TsState::NotSignedIn | TsState::ServiceMissing => {}
        _ => {
            if let Some(a) = account(c) {
                v.push(style::row("Account", &a));
            }
        }
    }
    if let Some(h) = &c.status.hostname
        && c.status.connected
    {
        v.push(style::row("Device", h));
    }
    v
}

/// One line for summaries: `Connected · user@example.com · 100.64.0.5`.
pub(crate) fn summary(c: &TailscaleCheck) -> String {
    let st = &c.status;
    let state = match classify(st) {
        TsState::NotInstalled => return "not installed (/tailscale commands are unavailable)".into(),
        TsState::ServiceMissing => return "installed, service missing (reinstall Tailscale)".into(),
        TsState::NotSignedIn => return "not signed in".into(),
        TsState::ServiceStopped => format!("service {}", st.service.label().to_lowercase()),
        TsState::AwaitingApproval => "waiting for approval".into(),
        TsState::Connected => "connected".into(),
        TsState::Off => "turned off".into(),
        TsState::NotConnected => "not connected".into(),
    };
    let mut parts = vec![state];
    parts.extend(account(c));
    if st.connected {
        parts.extend(st.ipv4.clone());
    }
    parts.join(" · ")
}

/// What the user should do (shown under the rows).
pub(crate) fn problem(state: TsState) -> Option<&'static str> {
    Some(match state {
        TsState::NotInstalled => "Tailscale is not installed. Install it and sign in with your account.",
        TsState::ServiceMissing => "The Tailscale service is missing. Reinstall Tailscale.",
        TsState::NotSignedIn => "Tailscale is installed but not signed in. Open Tailscale and sign in.",
        TsState::AwaitingApproval => "Approve this device in the Tailscale admin console.",
        TsState::ServiceStopped => "The Tailscale service starts with Windows; /tailscale up starts it too.",
        TsState::NotConnected => "/tailscale up in Telegram connects it when you need it.",
        TsState::Connected | TsState::Off => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(f: impl FnOnce(&mut TailscaleStatus)) -> TailscaleCheck {
        let mut status = TailscaleStatus {
            installed: true,
            service: ServiceState::Running,
            version: Some("1.90.4".into()),
            ..Default::default()
        };
        f(&mut status);
        TailscaleCheck { status, account: None }
    }

    #[test]
    fn states() {
        assert_eq!(classify(&TailscaleStatus::default()), TsState::NotInstalled);
        assert!(classify(&TailscaleStatus::default()).needs_action());
        assert_eq!(classify(&check(|s| s.service = ServiceState::NotInstalled).status), TsState::ServiceMissing);
        assert_eq!(classify(&check(|s| s.service = ServiceState::Stopped).status), TsState::ServiceStopped);
        let c = check(|s| s.backend_state = Some("NeedsLogin".into()));
        assert_eq!(classify(&c.status), TsState::NotSignedIn);
        assert!(classify(&c.status).needs_action());
        assert_eq!(
            classify(&check(|s| s.backend_state = Some("NeedsMachineAuth".into())).status),
            TsState::AwaitingApproval
        );
        assert_eq!(classify(&check(|s| s.backend_state = Some("Stopped".into())).status), TsState::Off);
        assert_eq!(classify(&check(|s| s.backend_state = Some("NoState".into())).status), TsState::NotConnected);
        assert!(!TsState::Off.needs_action() && !TsState::ServiceStopped.needs_action());
    }

    #[test]
    fn connected_with_account() {
        let mut c = check(|s| {
            s.connected = true;
            s.backend_state = Some("Running".into());
            s.ipv4 = Some("100.64.0.5".into());
            s.hostname = Some("my-pc".into());
            s.tailnet = Some("example.com".into());
        });
        assert_eq!(summary(&c), "connected · example.com · 100.64.0.5", "tailnet when the login is unknown");
        c.account = Some("alice@example.com".into());
        assert_eq!(summary(&c), "connected · alice@example.com · 100.64.0.5");
        let r = rows(&c).join("\n");
        assert!(r.contains("● Connected · 100.64.0.5"), "{r}");
        assert!(r.contains("Version") && r.contains("1.90.4"));
        assert!(r.contains("Account") && r.contains("alice@example.com"));
        assert!(r.contains("Device") && r.contains("my-pc"));
        assert_eq!(problem(classify(&c.status)), None);
    }

    #[test]
    fn not_installed_or_signed_out() {
        let c = TailscaleCheck::default();
        assert_eq!(rows(&c), vec![style::row("Tailscale", "● Not installed")]);
        assert!(summary(&c).starts_with("not installed"));
        assert!(problem(TsState::NotInstalled).unwrap().contains("Install it"));
        let mut c = check(|s| s.backend_state = Some("NeedsLogin".into()));
        c.account = Some("stale@example.com".into());
        let r = rows(&c).join("\n");
        assert!(r.contains("Not signed in") && !r.contains("stale@"), "{r}");
        assert_eq!(summary(&c), "not signed in");
        assert!(WHY.contains("Remote Desktop") && WHY.contains("/tailscale"));
    }
}
