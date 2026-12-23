//! Networking: the HTTPS client (direct SChannel transport with a WinHTTP proxy fallback) and
//! connectivity-change notifications.
//!
//! * [`http`] — `HttpClient` facade (backend selection and fallback), `HttpError`, `HttpResponse`.
//! * [`direct`] — TcpStream + SChannel HTTP/1.1 keep-alive client (the normal path).
//! * [`winhttp`] — WinHTTP client, used only for proxies; re-exports the facade types for the
//!   `net::winhttp::{HttpClient, HttpError, HttpResponse}` contract.
//! * [`multipart`] — `multipart/form-data` bodies built in place around a file (screenshot
//!   uploads), so the file is never copied.
//! * [`connectivity`] — `NotifyNetworkConnectivityHintChange` watcher.

pub mod connectivity;
pub mod direct;
pub mod http;
/// Crate-visible because `sys::tailscale` reads tailscaled's LocalAPI (HTTP over a named pipe)
/// with the same response reader.
pub(crate) mod http1;
pub mod multipart;
mod proxy;
pub mod winhttp;
