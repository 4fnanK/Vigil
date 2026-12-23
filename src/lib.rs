//! Vigil — one program file (`Vigil.exe`) with several roles:
//!
//! * the LocalSystem Windows service (login monitor + Telegram bot), started by the SCM;
//! * the interactive setup / management console (double-click) and the command-line management
//!   interface (install / uninstall / set-token / pair / ...);
//! * the per-user notification-area (tray) icon, `Vigil.exe tray`. The service starts it in the
//!   owner's session (at sign-in and when the service starts), so it needs no startup entry and
//!   never shows a console window. It never monitors anything or talks to Telegram itself; it
//!   only talks to the service over a secured local named pipe;
//! * the `--lock` session helper (`LockWorkStation` in a user's session, started by the
//!   service), the `--screenshot [--wake]` screen capture helper (started by the service as
//!   LocalSystem in the console session; JPEG on stdout, see [`sys::screenshot`]), and the
//!   short-lived `ssid-helper` / `perf-helper` child processes.
//!
//! Design goals: near-zero idle CPU, a few MB of RAM, event-driven everything, no async runtime,
//! native Win32 APIs (WinHTTP, wevtapi, WTS, SCM) instead of large frameworks.

#![cfg(windows)]

pub mod config;
pub mod context;
pub mod features;
pub mod ipc;
pub mod logging;
pub mod monitor;
pub mod net;
pub mod notify;
pub mod pairing;
pub mod paths;
pub mod secrets;
pub mod service;
pub mod sys;
pub mod telegram;
pub mod tray;
pub mod util;

/// Product version (from Cargo.toml).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Human readable product name.
pub const PRODUCT_NAME: &str = "Vigil";

/// Entry point of `Vigil.exe`: picks the role from the arguments. Returns the process exit code.
pub fn app_main() -> i32 {
    service::restrict_dll_search();
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if tray::model::is_lock_invocation(&args) {
        return tray::lock_main();
    }
    // Before anything else maps user32/gdi32/COM: the helper needs no logging or data directory.
    if let Some(parsed) = sys::screenshot::parse_invocation(&args) {
        return sys::screenshot::helper_main(parsed);
    }
    if tray::is_tray_invocation(&args) {
        return tray::main_entry();
    }
    service::main_entry()
}
