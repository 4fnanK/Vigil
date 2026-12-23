//! `/screenshot`: one JPEG of everything the physical display shows, taken by a short-lived
//! helper process, `Vigil.exe --screenshot [--wake]` ([`helper_main`]).
//!
//! Why a helper process: the capture needs user32/gdi32 (a desktop connection), COM and the WIC
//! JPEG codec (windowscodecs). Mapped into the long-running service — or into the tray, which
//! only runs while the owner is signed in and could never open the lock screen — they would stay
//! resident after the first use. The helper costs nothing while idle; all of its memory goes back
//! to the OS when it exits, about 0.1-0.2 s after it started (a few seconds while the display is
//! off, see step 6). The service only maps advapi32 and
//! kernel32 for it (see [`super::session::capture_console_screen`]).
//!
//! Service side ([`super::session::capture_console_screen`]): the helper runs in the console
//! session (what the monitor shows) as LocalSystem with every privilege removed, so it can open
//! the Winlogon desktop (lock screen, sign-in screen, UAC prompts). Removing the privileges is
//! defence in depth, not a security boundary (the token is still SYSTEM and Administrators at
//! System integrity): the helper is trusted because it takes no untrusted input — fixed
//! arguments, no windows and no IME, System32-only DLL loads, the WIC JPEG encoder created by
//! its CLSID (no codec enumeration), output length-capped by the service. Its stdout is read as bytes straight into
//! one buffer laid out for the multipart upload ([`JPEG_STDOUT`]: [`HEAD_ROOM`] free bytes, the
//! JPEG, [`TAIL_ROOM`] spare capacity; at most [`MAX_JPEG_BYTES`]); the last stderr line is a
//! JSON [`HelperReport`]; the exit code says what happened ([`HelperExit`]). [`capture_result`]
//! turns that into a [`ScreenCapture`] or a user-facing [`ScreenshotError`]. Never written to
//! disk by Vigil.
//!
//! Helper side, in order:
//! 1. `SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX)` and `catch_unwind` with a
//!    silent panic hook: no crash dialog can appear on the user's desktop, and the report stays
//!    the last stderr line. Stdout must be a pipe or a file (a console is refused, exit 2); the
//!    helper never uses `std::io::stdout` (line-buffered, an extra copy).
//! 2. `ImmDisableIME(-1)` before the first user32 call: no IME / Text Services Framework is loaded
//!    into a process that has no text input (as in the tray).
//! 3. `OpenInputDesktop` + `SetThreadDesktop` before any DC exists, so the capture shows the
//!    desktop that receives input — `Default`, or `Winlogon` for the lock screen, the sign-in
//!    screen and UAC prompts — whose name is reported (`GetUserObjectInformationW(UOI_NAME)`).
//! 4. With `--wake` only: `SetThreadExecutionState(ES_DISPLAY_REQUIRED)`, a relative mouse move
//!    of +1 and -1 pixel, then 1.5 s for the panel to come back, then the input desktop is
//!    attached again (the wake can switch it, e.g. a secure screen saver exiting to the lock
//!    screen, and a desktop that is no longer shown reads back black). Without it the helper never
//!    touches display power or input: Windows keeps composing the desktop while the display is
//!    off ("as if the display was powered on"), and a capture then already works.
//! 5. `SetThreadDpiAwarenessContext(PER_MONITOR_AWARE_V2)` (the program's manifest says the same,
//!    but test binaries have none), then the virtual screen (`SM_X/Y/CX/CYVIRTUALSCREEN`, every
//!    monitor as ONE image in physical pixels; gaps between monitors come out black).
//! 6. Capture in bands of at most 1 MiB ([`band_rows`]): one top-down 24 bpp DIB section in a
//!    memory DC; per band `BitBlt(SRCCOPY)` from the screen DC, `GdiFlush`, then
//!    `IWICBitmapFrameEncode::WritePixels`. No `CAPTUREBLT`: it can make the cursor flicker, and
//!    DWM already composes layered windows into the screen DC. Each screen read waits for a DWM
//!    frame (~8 ms whatever its size), so bands trade memory against time: 1920 px wide gives
//!    176-row bands, 7 reads, ~60 ms (a full frame would be +6 MiB for ~30 ms less). While the
//!    display is off DWM composes far less often: measured ~0.2-1.2 s per read on the owner's PC,
//!    the same for 16 rows as for the whole screen (1080p: 7 reads, 1.7-4.1 s). A 4K screen
//!    (27 reads) or 3x4K (135 reads) could then run into the helper timeout, so after one slow
//!    read the rest of the screen is read in at most [`SLOW_MAX_BANDS`] larger bands
//!    ([`slow_band_rows`], at most 16 MiB each); 1080p keeps its normal bands even then.
//! 7. Encoding: `CoInitializeEx(MTA)`, the encoder created directly by class
//!    (`CoCreateInstance(CLSID_WICJpegEncoder, CLSCTX_INPROC_SERVER)`) — never through codec
//!    enumeration, which could load a third-party codec DLL into a LocalSystem process —,
//!    `WICBitmapEncoderNoCache` (the only cache option the JPEG encoder supports), quality 0.85
//!    (WIC's default is 0.9: ~20 % larger; Telegram recompresses photos anyway), 24bppBGR (what
//!    GDI produces, so no conversion buffer). The encoder writes ~64 KiB chunks during
//!    `WritePixels`, strictly in order (measured: no `Seek`, no `Stat`), into [`PipeStream`], a
//!    write-through `IStream` over the stdout handle: the helper never holds the whole JPEG.
//! 8. All-black frame (every captured byte 0: display disconnected, lid closed, protected
//!    content): exit 3 ([`ScreenshotError::Black`]) instead of sending a black picture.
//!
//! Measured on the owner's PC (1920x1080 at 125 %, band 176 rows): ~3.1 MB peak private,
//! ~66 ms, 275-325 KB JPEG with the display on (design prototype); this helper, release build,
//! display off: 2.7-2.9 MB peak private, 20.2 MB peak working set (mostly shared DLL pages),
//! 1.7-4.1 s, 296 KB.
//!
//! Exit codes ([`HelperExit`]); exit 0 if and only if stdout holds exactly one complete JPEG
//! (the service ignores stdout on any other code): 0 OK, 1 internal error / panic, 2 usage or
//! console stdout, 3 black, 4 no desktop (`OpenInputDesktop` / `SetThreadDesktop` failed),
//! 5 no display, 6 capture failed, 7 encode failed, 8 output failed, 9 too large (a side above
//! 32767 px or more than 200 MP).
//!
//! The helper accepts exactly `--screenshot` or `--screenshot --wake` (any case): nothing from
//! Telegram ever reaches its command line, and it reads no input. It needs no logging and no data
//! directory.

use std::ffi::{OsStr, c_void};
use std::io::Write as _;
use std::ops::Range;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{E_NOTIMPL, S_OK, STG_E_INVALIDFUNCTION, STG_E_INVALIDPOINTER, STG_E_WRITEFAULT};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICJpegEncoder, GUID_WICPixelFormat24bppBGR, IWICBitmapEncoder, IWICBitmapFrameEncode,
    WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::StructuredStorage::{IPropertyBag2, PROPBAG2};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATSTG, STGC, STGTY_STREAM, STREAM_SEEK,
    STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET,
};
use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_R4};
use windows::core::{HRESULT, PWSTR, implement};
use windows_sys::Win32::Foundation::{
    ERROR_WRITE_FAULT, GENERIC_EXECUTE, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GdiFlush, GetDC, HBITMAP, HDC, HGDIOBJ, ReleaseDC, SRCCOPY, SelectObject,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType, WriteFile};
use windows_sys::Win32::System::Console::{GetStdHandle, STD_OUTPUT_HANDLE};
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetUserObjectInformationW, HDESK, OpenInputDesktop, SetThreadDesktop, UOI_NAME,
};
use windows_sys::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CMONITORS, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use super::process::{BinaryOutput, BinaryStdout};
use crate::util::win::{WinError, from_wide, last_error, wide};
use crate::{log_debug, log_warn};

// The `Win32_UI_Input_Ime` windows-sys feature is not enabled; this is the only IMM function used
// (the tray declares the same one).
#[link(name = "imm32", kind = "raw-dylib")]
unsafe extern "system" {
    /// `ImmDisableIME(-1)`: no IME / Text Services Framework for any thread of this process.
    fn ImmDisableIME(idthread: u32) -> i32;
}

/// First argument that selects the helper mode (`Vigil.exe --screenshot`).
pub const SCREENSHOT_ARG: &str = "--screenshot";
/// Optional second argument: wake the display before capturing.
pub const WAKE_ARG: &str = "--wake";

/// Free bytes in front of the JPEG in [`ScreenCapture::buf`], for the multipart head of the upload
/// (written there, right-aligned, so the JPEG is never moved).
pub const HEAD_ROOM: usize = 4096;
/// Spare capacity behind the JPEG in [`ScreenCapture::buf`] (the multipart closing delimiter).
pub const TAIL_ROOM: usize = 64;
/// Largest JPEG accepted from the helper (Telegram takes documents up to 50 MB; a 3x4K desktop
/// encodes to 2-6 MB). More and the read stops: "The screenshot is too large."
pub const MAX_JPEG_BYTES: usize = 20 * 1024 * 1024;
/// Capacity reserved for the JPEG up front: a 1080p desktop (0.1-0.4 MB) never reallocates;
/// larger images grow the buffer by doubling.
const INITIAL_JPEG_BYTES: usize = 512 * 1024;
/// How the service reads the helper's stdout.
pub const JPEG_STDOUT: BinaryStdout =
    BinaryStdout { head_room: HEAD_ROOM, initial: INITIAL_JPEG_BYTES, cap: MAX_JPEG_BYTES, tail_room: TAIL_ROOM };
/// Hard limit for one helper run (normally ~0.1-0.3 s, ~1.7 s with `--wake`; the rest is slack
/// for DWM stalls while Windows switches sessions or desktops).
pub const SCREENSHOT_HELPER_TIMEOUT: Duration = Duration::from_secs(15);

/// Upper bound of one capture band (the DIB section), in bytes.
const BAND_BUDGET_BYTES: usize = 1024 * 1024;
/// A screen read slower than this means DWM is not composing at the display's rate (display
/// off: measured ~0.25-1.2 s per read instead of ~8 ms).
const SLOW_READ: Duration = Duration::from_millis(100);
/// After a slow read, the rest of the screen is read in at most this many bands ...
const SLOW_MAX_BANDS: u32 = 6;
/// ... of at most this many bytes each.
const SLOW_BAND_BUDGET_BYTES: usize = 16 * 1024 * 1024;
/// Band heights are multiples of the JPEG 4:2:0 MCU height.
const MCU_ROWS: u32 = 16;
/// Largest side WIC / JPEG can encode (JPEG stores 16-bit sizes; GDI coordinates are signed).
const MAX_SIDE: u32 = 32_767;
/// Largest picture captured (200 MP: more than 3x8K).
const MAX_PIXELS: u64 = 200_000_000;
/// WIC `ImageQuality` (0..1).
const JPEG_QUALITY: f32 = 0.85;
/// `--wake`: how long the panel gets to come back before the capture.
const WAKE_SETTLE: Duration = Duration::from_millis(1500);
/// Longest helper error text shown to the user.
const MAX_ERROR_CHARS: usize = 240;

/// `WTSGetActiveConsoleSessionId` reported no session (the console is being switched).
pub(crate) const SWITCHING_USERS: &str = "Windows is switching users, try again in a few seconds.";
/// Generic failure text (internal error, usage error, crash).
const HELPER_FAILED: &str = "The screen capture helper failed.";
/// Exit 0 without a valid JPEG on stdout.
const INVALID_IMAGE: &str = "The screen capture helper returned no valid image.";
/// The JPEG was larger than [`MAX_JPEG_BYTES`].
const TOO_LARGE_FILE: &str = "The screenshot is too large.";

// ---------------------------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------------------------

/// The desktop the helper captured (the input desktop at that moment).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapturedDesktop {
    /// The normal desktop (`Default`).
    Desktop,
    /// `Winlogon`: the lock screen, the sign-in screen, Ctrl+Alt+Del or a UAC prompt.
    SecureDesktop,
    /// `Screen-saver`.
    ScreenSaver,
    /// Any other desktop (or the name was not reported).
    Other,
}

impl CapturedDesktop {
    /// `Desktop`, `Lock or sign-in screen`, `Screen saver`, `Other desktop`.
    pub fn label(&self) -> &'static str {
        match self {
            CapturedDesktop::Desktop => "Desktop",
            CapturedDesktop::SecureDesktop => "Lock or sign-in screen",
            CapturedDesktop::ScreenSaver => "Screen saver",
            CapturedDesktop::Other => "Other desktop",
        }
    }

    /// From the desktop name the helper reports (`GetUserObjectInformationW(UOI_NAME)`).
    pub fn from_name(name: &str) -> Self {
        let name = name.trim();
        if name.eq_ignore_ascii_case("Default") {
            CapturedDesktop::Desktop
        } else if name.eq_ignore_ascii_case("Winlogon") {
            CapturedDesktop::SecureDesktop
        } else if name.eq_ignore_ascii_case("Screen-saver") {
            CapturedDesktop::ScreenSaver
        } else {
            CapturedDesktop::Other
        }
    }
}

/// A screenshot, already laid out for the upload: `buf` = `[HEAD_ROOM spare bytes][JPEG]` with at
/// least [`TAIL_ROOM`] spare capacity, `buf[jpeg]` = the complete JPEG (`jpeg.start == HEAD_ROOM`).
#[derive(Clone, PartialEq, Eq)]
pub struct ScreenCapture {
    pub buf: Vec<u8>,
    pub jpeg: Range<usize>,
    /// Size in physical pixels (read from the JPEG's frame header).
    pub width: u32,
    pub height: u32,
    /// Number of monitors on the captured virtual screen.
    pub monitors: u32,
    pub desktop: CapturedDesktop,
    /// The Windows session that was captured (the console session, or our own in console mode).
    pub session_id: u32,
    /// Capture + encode time inside the helper (milliseconds).
    pub helper_ms: u32,
    /// The helper's peak private (pagefile-backed) bytes.
    pub helper_peak_private: u64,
    /// The helper's peak working set (bytes, mostly shared system DLLs).
    pub helper_peak_working_set: u64,
}

impl ScreenCapture {
    /// The JPEG file.
    pub fn jpeg_bytes(&self) -> &[u8] {
        &self.buf[self.jpeg.clone()]
    }
}

impl std::fmt::Debug for ScreenCapture {
    // Never dump the image (it is screen content, and large).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScreenCapture")
            .field("jpeg", &self.jpeg)
            .field("jpeg_bytes", &self.jpeg.len())
            .field("capacity", &self.buf.capacity())
            .field("width", &self.width)
            .field("height", &self.height)
            .field("monitors", &self.monitors)
            .field("desktop", &self.desktop)
            .field("session_id", &self.session_id)
            .field("helper_ms", &self.helper_ms)
            .field("helper_peak_private", &self.helper_peak_private)
            .field("helper_peak_working_set", &self.helper_peak_working_set)
            .finish()
    }
}

/// Why no screenshot was taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScreenshotError {
    /// Every captured pixel is black (display disconnected, lid closed, protected content). A
    /// retry with `wake` may help when the display was off.
    Black,
    /// Anything else, as a complete user-facing sentence.
    Failed(String),
}

impl std::fmt::Display for ScreenshotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ScreenshotError::Black => f.write_str(
                "The screen is completely black. The display may be disconnected (lid closed or monitor \
                 unplugged), or protected content covers it.",
            ),
            ScreenshotError::Failed(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for ScreenshotError {}

// ---------------------------------------------------------------------------------------------
// Arguments, exit codes, report (pure)
// ---------------------------------------------------------------------------------------------

/// Parsed helper arguments.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HelperArgs {
    /// `--wake`: wake the display before capturing.
    pub wake: bool,
}

/// `Some` when `args` (without the program name) select the helper mode, i.e. start with
/// `--screenshot` (any case): `Ok` for exactly `--screenshot` or `--screenshot --wake`, `Err`
/// (usage error, exit 2) for anything else after it. `None`: not the helper.
pub fn parse_invocation<S: AsRef<OsStr>>(args: &[S]) -> Option<Result<HelperArgs, String>> {
    let first = args.first()?.as_ref().to_str()?;
    if !first.eq_ignore_ascii_case(SCREENSHOT_ARG) {
        return None;
    }
    let rest: Vec<Option<&str>> = args[1..].iter().map(|a| a.as_ref().to_str()).collect();
    Some(match rest.as_slice() {
        [] => Ok(HelperArgs { wake: false }),
        [Some(a)] if a.eq_ignore_ascii_case(WAKE_ARG) => Ok(HelperArgs { wake: true }),
        _ => Err(format!("usage: Vigil.exe {SCREENSHOT_ARG} [{WAKE_ARG}]")),
    })
}

/// The helper's arguments (after the program name).
pub fn helper_args(wake: bool) -> &'static [&'static str] {
    if wake { &[SCREENSHOT_ARG, WAKE_ARG] } else { &[SCREENSHOT_ARG] }
}

/// The helper's exit codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelperExit {
    /// Stdout holds exactly one complete JPEG.
    Ok,
    /// Panic or unexpected internal error.
    Internal,
    /// Bad arguments, or stdout is a console.
    Usage,
    /// Every captured byte is 0.
    Black,
    /// `OpenInputDesktop` / `SetThreadDesktop` failed.
    NoDesktop,
    /// No monitor or an empty virtual screen.
    NoDisplay,
    /// Screen DC, memory DC, DIB section or `BitBlt` failed.
    CaptureFailed,
    /// COM or WIC failed.
    EncodeFailed,
    /// Writing to stdout failed (the reader went away, e.g. over the size cap).
    OutputFailed,
    /// A side above 32767 px or more than 200 MP.
    TooLarge,
}

impl HelperExit {
    const ALL: [HelperExit; 10] = [
        HelperExit::Ok,
        HelperExit::Internal,
        HelperExit::Usage,
        HelperExit::Black,
        HelperExit::NoDesktop,
        HelperExit::NoDisplay,
        HelperExit::CaptureFailed,
        HelperExit::EncodeFailed,
        HelperExit::OutputFailed,
        HelperExit::TooLarge,
    ];

    /// The process exit code.
    pub const fn code(self) -> u32 {
        match self {
            HelperExit::Ok => 0,
            HelperExit::Internal => 1,
            HelperExit::Usage => 2,
            HelperExit::Black => 3,
            HelperExit::NoDesktop => 4,
            HelperExit::NoDisplay => 5,
            HelperExit::CaptureFailed => 6,
            HelperExit::EncodeFailed => 7,
            HelperExit::OutputFailed => 8,
            HelperExit::TooLarge => 9,
        }
    }

    pub fn from_code(code: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.code() == code)
    }
}

/// The helper's last stderr line: what it saw and what it cost. Every field is optional on the
/// wire (`#[serde(default)]`), so a partial report still parses.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HelperReport {
    /// Virtual screen size and origin (physical pixels).
    pub w: u32,
    pub h: u32,
    pub x: i32,
    pub y: i32,
    pub monitors: u32,
    /// Input desktop name: `Default`, `Winlogon`, `Screen-saver`, ...
    pub desktop: String,
    pub band_rows: u32,
    pub bands: u32,
    /// Helper run time (milliseconds).
    pub ms: u32,
    /// Peak private bytes and peak working set of the helper.
    pub peak_private: u64,
    pub peak_ws: u64,
    /// What failed (none on success).
    pub error: Option<String>,
}

/// The report from the helper's stderr: the last line that parses as one.
pub fn parse_report(stderr: &str) -> Option<HelperReport> {
    stderr
        .lines()
        .rev()
        .map(str::trim)
        .filter(|l| l.starts_with('{'))
        .find_map(|l| serde_json::from_str::<HelperReport>(l).ok())
}

/// The helper's failure detail for a message: one line, at most [`MAX_ERROR_CHARS`], without a
/// final period (the sentence adds its own).
fn error_detail(report: Option<&HelperReport>) -> String {
    let raw = report.and_then(|r| r.error.as_deref()).map(str::trim).filter(|e| !e.is_empty());
    match raw {
        Some(e) => {
            let one_line: String = e.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
            crate::util::truncate_chars(one_line.trim().trim_end_matches('.'), MAX_ERROR_CHARS)
        }
        None => "unknown error".into(),
    }
}

/// The user-facing error of a helper run without a usable screenshot. `console_mode`: the helper
/// ran as the current user (not LocalSystem), which cannot open the lock screen.
pub fn exit_error(
    exit_code: Option<u32>,
    timed_out: bool,
    report: Option<&HelperReport>,
    console_mode: bool,
) -> ScreenshotError {
    use ScreenshotError::Failed;
    if timed_out {
        return Failed(format!(
            "The screen capture did not finish within {} seconds.",
            SCREENSHOT_HELPER_TIMEOUT.as_secs()
        ));
    }
    let Some(code) = exit_code else { return Failed(HELPER_FAILED.into()) };
    match HelperExit::from_code(code) {
        Some(HelperExit::Black) => ScreenshotError::Black,
        Some(HelperExit::NoDesktop) if console_mode => Failed(
            "Cannot open the screen: the PC is locked or shows a Windows security prompt. Console mode cannot \
             capture those screens (the installed service can)."
                .into(),
        ),
        Some(HelperExit::NoDesktop) => {
            Failed(format!("Cannot open the screen ({}). Try again in a few seconds.", error_detail(report)))
        }
        Some(HelperExit::NoDisplay) => Failed("No display is active.".into()),
        Some(HelperExit::CaptureFailed | HelperExit::OutputFailed) => {
            Failed(format!("Screen capture failed: {}.", error_detail(report)))
        }
        Some(HelperExit::EncodeFailed) => Failed(format!("JPEG encoding failed: {}.", error_detail(report))),
        Some(HelperExit::TooLarge) => Failed("The screen is too large to capture.".into()),
        Some(HelperExit::Ok) => Failed(INVALID_IMAGE.into()),
        Some(HelperExit::Internal | HelperExit::Usage) => Failed(HELPER_FAILED.into()),
        None => Failed(format!("The screen capture helper failed (exit code {code:#x}).")),
    }
}

/// The error for a helper that could not be started (or supervised); `detail` is the cause.
pub(crate) fn start_failure(detail: String) -> ScreenshotError {
    let detail = detail.trim().trim_end_matches('.');
    // The process helpers already phrase their errors as "Cannot start Vigil.exe ...".
    if detail.starts_with("Cannot start") {
        ScreenshotError::Failed(format!("{detail}."))
    } else {
        ScreenshotError::Failed(format!("Cannot start the screen capture helper: {detail}."))
    }
}

/// Turn a finished helper run into a [`ScreenCapture`] (exit 0 with exactly one complete JPEG on
/// stdout) or the matching [`ScreenshotError`]. Logs the outcome (sizes and the helper's memory
/// on success, the helper's report on failure).
pub(crate) fn capture_result(
    out: BinaryOutput,
    session_id: u32,
    console_mode: bool,
) -> Result<ScreenCapture, ScreenshotError> {
    let report = parse_report(&out.stderr);
    if out.stdout_overflow {
        log_warn!("screenshot: the helper wrote more than {MAX_JPEG_BYTES} bytes; reading stopped");
        return Err(ScreenshotError::Failed(TOO_LARGE_FILE.into()));
    }
    if out.timed_out || out.exit_code != Some(0) {
        log_warn!(
            "screenshot: the helper failed in session {session_id} (exit {:?}, timed out {}): {}",
            out.exit_code,
            out.timed_out,
            crate::util::truncate_chars(out.stderr.trim(), 400)
        );
        return Err(exit_error(out.exit_code, out.timed_out, report.as_ref(), console_mode));
    }
    let BinaryOutput { stdout: buf, stdout_complete, .. } = out;
    let jpeg = HEAD_ROOM..buf.len();
    let dimensions = (stdout_complete && buf.len() > HEAD_ROOM && is_complete_jpeg(&buf[jpeg.clone()]))
        .then(|| jpeg_dimensions(&buf[jpeg.clone()]))
        .flatten();
    let Some((width, height)) = dimensions else {
        log_warn!("screenshot: exit 0 but no complete JPEG ({} bytes, complete {stdout_complete})", buf.len());
        return Err(ScreenshotError::Failed(INVALID_IMAGE.into()));
    };
    let report = report.unwrap_or_default();
    if report.w != 0 && (report.w, report.h) != (width, height) {
        log_warn!("screenshot: the helper reported {}x{} but the JPEG is {width}x{height}", report.w, report.h);
    }
    let capture = ScreenCapture {
        jpeg,
        width,
        height,
        monitors: report.monitors,
        desktop: CapturedDesktop::from_name(&report.desktop),
        session_id,
        helper_ms: report.ms,
        helper_peak_private: report.peak_private,
        helper_peak_working_set: report.peak_ws,
        buf,
    };
    // Debug only: the caller (the bot) logs one INFO line with the same figures, who asked and
    // the upload time.
    log_debug!(
        "screenshot: {width}x{height}, {} JPEG bytes, {}, {} monitor(s), session {session_id}; helper {} ms, \
         peak private {} KB, peak working set {} KB",
        capture.jpeg.len(),
        capture.desktop.label(),
        capture.monitors,
        capture.helper_ms,
        capture.helper_peak_private / 1024,
        capture.helper_peak_working_set / 1024
    );
    Ok(capture)
}

// ---------------------------------------------------------------------------------------------
// Geometry and JPEG parsing (pure)
// ---------------------------------------------------------------------------------------------

/// Bytes per row of a 24 bpp DIB `width` pixels wide (rows are padded to 4 bytes).
pub fn stride_24(width: u32) -> usize {
    (width as usize * 3 + 3) & !3
}

/// Rows per capture band: as many as fit into [`BAND_BUDGET_BYTES`], rounded down to a multiple
/// of 16 (the JPEG MCU height), at least 16 and at most the height rounded up to 16. 1920 px →
/// 176 rows (0.97 MiB), 3840 → 80, 5760 → 48, 11520 → 16. Above 21845 px even 16 rows exceed the
/// budget (16 is the floor).
pub fn band_rows(width: u32, height: u32) -> u32 {
    let fit = (BAND_BUDGET_BYTES / stride_24(width).max(1)).min(u32::MAX as usize) as u32 & !(MCU_ROWS - 1);
    let max = height.div_ceil(MCU_ROWS).max(1) * MCU_ROWS;
    fit.clamp(MCU_ROWS, max)
}

/// Rows per band for the `remaining` rows once a screen read was slow ([`SLOW_READ`]): few enough
/// bands ([`SLOW_MAX_BANDS`]) that a large screen cannot run into the helper timeout, a multiple
/// of 16, never more than [`SLOW_BAND_BUDGET_BYTES`] (or the remaining height rounded up to 16)
/// allow, and never fewer than the normal `rows` (then nothing changes). 1080p: the normal 176
/// rows stay; 3840 px: 352 rows (3.9 MiB); 11520 px: 368 rows (12.1 MiB).
pub fn slow_band_rows(width: u32, remaining: u32, rows: u32) -> u32 {
    let wanted = remaining.div_ceil(SLOW_MAX_BANDS).div_ceil(MCU_ROWS) * MCU_ROWS;
    let budget = ((SLOW_BAND_BUDGET_BYTES / stride_24(width).max(1)).min(u32::MAX as usize) as u32 & !(MCU_ROWS - 1))
        .max(MCU_ROWS);
    let max = remaining.div_ceil(MCU_ROWS).max(1) * MCU_ROWS;
    wanted.min(budget).min(max).max(rows)
}

/// The virtual screen as reported by the system metrics: the checked size, or the exit code
/// that applies (no monitor or an empty screen → [`HelperExit::NoDisplay`], too large →
/// [`HelperExit::TooLarge`]).
fn checked_size(width: i32, height: i32, monitors: i32) -> Result<(u32, u32), HelperExit> {
    if monitors <= 0 || width <= 0 || height <= 0 {
        return Err(HelperExit::NoDisplay);
    }
    let (w, h) = (width as u32, height as u32);
    if w > MAX_SIDE || h > MAX_SIDE || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err(HelperExit::TooLarge);
    }
    Ok((w, h))
}

/// Width and height from a JPEG's frame header (SOF0-SOF15 except DHT/JPG/DAC), walking the
/// marker segments from the start. `None` when the data is not a JPEG, is truncated before the
/// frame header, or reaches the scan (SOS) / EOI without one.
pub fn jpeg_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    if !data.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut i = 2;
    loop {
        // Markers start with 0xFF; any number of 0xFF fill bytes may precede the marker code.
        if *data.get(i)? != 0xFF {
            return None;
        }
        while *data.get(i)? == 0xFF {
            i += 1;
        }
        let marker = data[i];
        i += 1;
        match marker {
            // Stand-alone markers without a length: TEM, RST0-RST7.
            0x01 | 0xD0..=0xD7 => continue,
            // Start of scan or end of image before any frame header.
            0xD9 | 0xDA => return None,
            _ => {}
        }
        let len = usize::from(u16::from_be_bytes([*data.get(i)?, *data.get(i + 1)?]));
        if len < 2 {
            return None;
        }
        let is_frame = matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
        if is_frame {
            // length (2), precision (1), height (2), width (2)
            let segment = data.get(i..i + len)?;
            if segment.len() < 7 {
                return None;
            }
            let height = u32::from(u16::from_be_bytes([segment[3], segment[4]]));
            let width = u32::from(u16::from_be_bytes([segment[5], segment[6]]));
            return (width > 0 && height > 0).then_some((width, height));
        }
        i += len;
    }
}

/// A complete JPEG file: starts with SOI (`FF D8`), ends with EOI (`FF D9`) and has a frame
/// header with a size.
pub fn is_complete_jpeg(data: &[u8]) -> bool {
    data.len() >= 4 && data.ends_with(&[0xFF, 0xD9]) && jpeg_dimensions(data).is_some()
}

/// True when every byte is 0 (the OR of each 4 KiB chunk vectorises; stops at the first
/// non-zero chunk).
fn is_all_zero(bytes: &[u8]) -> bool {
    bytes.chunks(4096).all(|c| c.iter().fold(0u8, |acc, &b| acc | b) == 0)
}

// ---------------------------------------------------------------------------------------------
// Memory
// ---------------------------------------------------------------------------------------------

/// This process's `(peak working set, peak private bytes)` (zeros when the query fails). Reported
/// by the helper and printed by `Vigil.exe screenshot`. Shared with the perf helper; it uses the
/// kernel32 export `K32GetProcessMemoryInfo`, so psapi.dll never becomes an import of Vigil.exe.
pub use super::perf::own_peak_memory;

// ---------------------------------------------------------------------------------------------
// Helper process
// ---------------------------------------------------------------------------------------------

/// Why the helper stopped: the exit code and the report's `error` text.
#[derive(Debug)]
struct HelperFailure {
    exit: HelperExit,
    error: String,
}

impl HelperFailure {
    fn new(exit: HelperExit, error: impl Into<String>) -> Self {
        Self { exit, error: error.into() }
    }

    /// `exit` with `GetLastError()` of the call `what`.
    fn last(exit: HelperExit, what: &str) -> Self {
        Self::new(exit, WinError::last(what).to_string())
    }
}

/// Entry point of `Vigil.exe --screenshot [--wake]` (see the module notes). `parsed` comes from
/// [`parse_invocation`]. Writes the JPEG to stdout and the [`HelperReport`] as the last stderr
/// line; returns the [`HelperExit`] code.
pub fn helper_main(parsed: Result<HelperArgs, String>) -> i32 {
    // Never show a "no disk" or crash dialog on the user's desktop (or the secure desktop).
    // SAFETY: plain flag setter.
    unsafe {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode,
        };
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
    }
    let started = Instant::now();
    let mut report = HelperReport::default();
    let exit = match parsed {
        Err(usage) => {
            report.error = Some(usage);
            HelperExit::Usage
        }
        Ok(args) => {
            // A panic is reported in the JSON line, never printed: the report must stay last.
            std::panic::set_hook(Box::new(|_| {}));
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_helper(args, &mut report))) {
                Ok(Ok(())) => HelperExit::Ok,
                Ok(Err(f)) => {
                    report.error = Some(f.error);
                    f.exit
                }
                Err(payload) => {
                    let what = payload
                        .downcast_ref::<&str>()
                        .map(|s| s.to_string())
                        .or_else(|| payload.downcast_ref::<String>().cloned())
                        .unwrap_or_default();
                    report.error = Some(format!("internal error {what}").trim().to_string());
                    HelperExit::Internal
                }
            }
        }
    };
    report.ms = started.elapsed().as_millis().min(u128::from(u32::MAX)) as u32;
    let (peak_ws, peak_private) = own_peak_memory();
    report.peak_private = peak_private;
    report.peak_ws = peak_ws;
    let line = serde_json::to_string(&report).unwrap_or_else(|_| "{}".into());
    // Nothing useful can be done if the parent closed the pipe.
    let _ = writeln!(std::io::stderr().lock(), "{line}");
    exit.code() as i32
}

/// The capture itself (see the module notes for the steps); fills `report` as it goes.
fn run_helper(args: HelperArgs, report: &mut HelperReport) -> Result<(), HelperFailure> {
    let stdout = stdout_handle()?;
    // Before the first user32 call: this process has no text input.
    // SAFETY: plain call; -1 = every thread of this process. Failure leaves the IME enabled.
    unsafe { ImmDisableIME(u32::MAX) };
    // SendInput (for `--wake`) also needs the input desktop, so attach before waking.
    let mut desktop = InputDesktop::attach()?;
    if args.wake {
        wake_display();
        // The wake can switch the input desktop (a secure screen saver exits to the Winlogon
        // lock screen), and a desktop that is no longer shown reads back black: attach to the
        // current one again. The thread still owns no windows or hooks, so SetThreadDesktop is
        // allowed; the new desktop is attached before the old handle is closed. If the switch
        // is still in progress, keep the old one: the capture then shows what it can.
        if let Ok(fresh) = InputDesktop::attach() {
            desktop = fresh;
        }
    }
    report.desktop = desktop.name.clone();
    // SAFETY: plain call on this thread; returns the previous context (NULL when unsupported,
    // then the process-wide awareness from the manifest applies).
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    // SAFETY: plain metric queries.
    let (x, y, cx, cy, monitors) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
            GetSystemMetrics(SM_CMONITORS),
        )
    };
    report.x = x;
    report.y = y;
    report.monitors = monitors.max(0) as u32;
    report.w = cx.max(0) as u32;
    report.h = cy.max(0) as u32;
    let (width, height) = checked_size(cx, cy, monitors).map_err(|exit| {
        let what = if exit == HelperExit::NoDisplay { "no active display" } else { "the virtual screen is too large" };
        HelperFailure::new(exit, format!("{what} ({cx}x{cy}, {monitors} monitors)"))
    })?;
    let result = capture_and_encode(stdout, (x, y), (width, height), report);
    drop(desktop);
    result
}

/// Capture the virtual screen at `origin` in bands and stream it through the JPEG encoder to
/// `stdout`. `report.band_rows` / `report.bands`: the (last) band height and the number of reads.
fn capture_and_encode(
    stdout: HANDLE,
    origin: (i32, i32),
    (width, height): (u32, u32),
    report: &mut HelperReport,
) -> Result<(), HelperFailure> {
    let mut rows = band_rows(width, height);
    let stride = stride_24(width);
    report.band_rows = rows;
    report.bands = 0;

    let screen = ScreenDc::get()?;
    let mut band = Band::new(&screen, width, rows)?;
    // Declared before the COM objects below, so it is dropped (CoUninitialize) after them.
    let _com = ComMta::init()?;
    let stream = windows::core::ComObject::new(PipeStream::new(stdout));
    let encoder = JpegEncoder::start(&stream.to_interface(), width, height)
        .map_err(|(what, e)| encode_failure(&stream, what, &e))?;

    let mut any_light = false;
    let mut enlarged = false;
    let mut y = 0u32;
    while y < height {
        let n = rows.min(height - y);
        let read_started = Instant::now();
        let bytes = band.grab(&screen, origin.0, origin.1 + y as i32, n)?;
        let slow = read_started.elapsed() > SLOW_READ;
        any_light = any_light || !is_all_zero(bytes);
        // SAFETY: `bytes` holds `n` rows of `stride` bytes (24bppBGR, the format set on the frame).
        unsafe { encoder.frame.WritePixels(n, stride as u32, bytes) }
            .map_err(|e| encode_failure(&stream, "WritePixels", &e))?;
        y += n;
        report.bands += 1;
        if slow && !enlarged && y < height {
            enlarged = true;
            let bigger = slow_band_rows(width, height - y, rows);
            if bigger > rows {
                // The small band goes first: never both at once.
                drop(band);
                band = Band::new(&screen, width, bigger)?;
                rows = bigger;
                report.band_rows = rows;
            }
        }
    }
    if !any_light {
        // Nothing is committed: the service ignores stdout on any exit code but 0.
        return Err(HelperFailure::new(HelperExit::Black, "every captured pixel is black"));
    }
    encoder.commit().map_err(|(what, e)| encode_failure(&stream, what, &e))
}

/// An encoder error, or the stdout write error behind it ([`HelperExit::OutputFailed`]).
fn encode_failure(
    stream: &windows::core::ComObject<PipeStream>,
    what: &str,
    e: &windows::core::Error,
) -> HelperFailure {
    match stream.write_error.get() {
        Some(code) => {
            HelperFailure::new(HelperExit::OutputFailed, WinError::new(code, "WriteFile(stdout)").to_string())
        }
        None => HelperFailure::new(HelperExit::EncodeFailed, format!("{what}: {e}")),
    }
}

/// The stdout handle, which must be a pipe (the service) or a file (`> s.jpg`); a console is
/// refused (binary data would garble it).
fn stdout_handle() -> Result<HANDLE, HelperFailure> {
    // SAFETY: plain call; the handle is borrowed, never closed here.
    let h = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        return Err(HelperFailure::new(HelperExit::Usage, "no standard output"));
    }
    // SAFETY: valid handle.
    match unsafe { GetFileType(h) } {
        FILE_TYPE_PIPE | FILE_TYPE_DISK => Ok(h),
        _ => Err(HelperFailure::new(HelperExit::Usage, "standard output must be a pipe or a file, not a console")),
    }
}

/// `--wake`: turn the display back on the way a user would (see the module notes). Failures are
/// ignored: the capture shows whether the display came back.
fn wake_display() {
    use windows_sys::Win32::System::Power::{ES_DISPLAY_REQUIRED, SetThreadExecutionState};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT, SendInput,
    };
    let mouse_move = |dx: i32| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx, dy: 0, mouseData: 0, dwFlags: MOUSEEVENTF_MOVE, time: 0, dwExtraInfo: 0 },
        },
    };
    let moves = [mouse_move(1), mouse_move(-1)];
    // SAFETY: plain calls; `moves` holds two initialised INPUT structures and their size is passed.
    unsafe {
        // Without ES_CONTINUOUS: resets the display idle timer once.
        SetThreadExecutionState(ES_DISPLAY_REQUIRED);
        SendInput(moves.len() as u32, moves.as_ptr(), std::mem::size_of::<INPUT>() as i32);
    }
    std::thread::sleep(WAKE_SETTLE);
}

/// The input desktop, attached to this thread.
struct InputDesktop {
    handle: HDESK,
    /// `Default`, `Winlogon`, `Screen-saver`, ...
    name: String,
}

impl InputDesktop {
    /// `OpenInputDesktop` + `SetThreadDesktop` (no window or hook exists yet on this thread).
    fn attach() -> Result<Self, HelperFailure> {
        // SAFETY: plain call; the handle is owned below.
        let handle = unsafe { OpenInputDesktop(0, 0, GENERIC_READ | GENERIC_WRITE | GENERIC_EXECUTE) };
        if handle.is_null() {
            return Err(HelperFailure::last(HelperExit::NoDesktop, "OpenInputDesktop"));
        }
        let me = Self { handle, name: desktop_name(handle) };
        // SAFETY: valid desktop handle; this thread owns no windows or hooks.
        if unsafe { SetThreadDesktop(handle) } == 0 {
            return Err(HelperFailure::last(HelperExit::NoDesktop, "SetThreadDesktop"));
        }
        Ok(me)
    }
}

impl Drop for InputDesktop {
    fn drop(&mut self) {
        // SAFETY: handle from OpenInputDesktop, closed once. While it is still the thread's
        // desktop this fails harmlessly (the process exits right after; Windows closes it then).
        unsafe { CloseDesktop(self.handle) };
    }
}

/// Name of a desktop (`GetUserObjectInformationW(UOI_NAME)`), empty when unknown.
fn desktop_name(desktop: HDESK) -> String {
    let mut buf = [0u16; 64];
    let mut needed = 0u32;
    // SAFETY: `buf` is writable for the byte length passed; valid out pointer.
    let ok = unsafe {
        GetUserObjectInformationW(
            desktop,
            UOI_NAME,
            buf.as_mut_ptr().cast(),
            std::mem::size_of_val(&buf) as u32,
            &mut needed,
        )
    };
    if ok == 0 { String::new() } else { from_wide(&buf) }
}

/// The DC of the whole virtual screen of this thread's desktop (`GetDC(NULL)`).
struct ScreenDc(HDC);

impl ScreenDc {
    fn get() -> Result<Self, HelperFailure> {
        // SAFETY: plain call; released in Drop.
        let dc = unsafe { GetDC(std::ptr::null_mut()) };
        if dc.is_null() {
            return Err(HelperFailure::new(HelperExit::CaptureFailed, "GetDC failed"));
        }
        Ok(Self(dc))
    }
}

impl Drop for ScreenDc {
    fn drop(&mut self) {
        // SAFETY: DC from GetDC(NULL), released once.
        unsafe { ReleaseDC(std::ptr::null_mut(), self.0) };
    }
}

/// A memory DC (`CreateCompatibleDC`), deleted on drop.
struct MemoryDc(HDC);

impl Drop for MemoryDc {
    fn drop(&mut self) {
        // SAFETY: DC from CreateCompatibleDC, deleted once (after the band restored its selection).
        unsafe { DeleteDC(self.0) };
    }
}

/// A GDI bitmap, deleted on drop.
struct GdiBitmap(HBITMAP);

impl Drop for GdiBitmap {
    fn drop(&mut self) {
        // SAFETY: bitmap from CreateDIBSection, no longer selected into a DC, deleted once.
        unsafe { DeleteObject(self.0) };
    }
}

/// One capture band: a top-down 24 bpp DIB section of `width` x `rows` selected into a memory DC.
/// Dropped in reverse: the DC's previous bitmap is selected back (Drop), then the DIB is deleted,
/// then the DC (field order).
struct Band {
    previous: HGDIOBJ,
    /// Owns the DIB section (`bits`); only its Drop is needed.
    _bitmap: GdiBitmap,
    dc: MemoryDc,
    bits: *const u8,
    width: u32,
    stride: usize,
    rows: u32,
}

impl Band {
    fn new(screen: &ScreenDc, width: u32, rows: u32) -> Result<Self, HelperFailure> {
        // SAFETY: valid screen DC; the memory DC is owned below.
        let dc = unsafe { CreateCompatibleDC(screen.0) };
        if dc.is_null() {
            return Err(HelperFailure::new(HelperExit::CaptureFailed, "CreateCompatibleDC failed"));
        }
        let dc = MemoryDc(dc);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                // Negative: top-down rows, the order WIC expects.
                biHeight: -(rows as i32),
                biPlanes: 1,
                biBitCount: 24,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        // SAFETY: valid DC and BITMAPINFO; `bits` receives the section's memory (valid until the
        // bitmap is deleted); no file mapping.
        let bitmap = unsafe { CreateDIBSection(dc.0, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0) };
        if bitmap.is_null() || bits.is_null() {
            return Err(HelperFailure::last(HelperExit::CaptureFailed, "CreateDIBSection"));
        }
        let bitmap = GdiBitmap(bitmap);
        // SAFETY: valid DC and bitmap; the previous object is restored in Drop.
        let previous = unsafe { SelectObject(dc.0, bitmap.0) };
        if previous.is_null() {
            return Err(HelperFailure::new(HelperExit::CaptureFailed, "SelectObject failed"));
        }
        Ok(Self {
            previous,
            _bitmap: bitmap,
            dc,
            bits: bits.cast_const().cast(),
            width,
            stride: stride_24(width),
            rows,
        })
    }

    /// Copy `rows` screen rows starting at virtual-screen position (`x`, `y`) into the band and
    /// return them (`rows * stride` bytes, BGR).
    fn grab(&self, screen: &ScreenDc, x: i32, y: i32, rows: u32) -> Result<&[u8], HelperFailure> {
        let rows = rows.min(self.rows);
        // SAFETY: valid DCs; the destination rectangle lies inside the band's bitmap.
        if unsafe { BitBlt(self.dc.0, 0, 0, self.width as i32, rows as i32, screen.0, x, y, SRCCOPY) } == 0 {
            return Err(HelperFailure::last(HelperExit::CaptureFailed, "BitBlt"));
        }
        // GDI may batch drawing calls: the DIB bits are only final after a flush.
        // SAFETY: plain call.
        unsafe { GdiFlush() };
        // SAFETY: the DIB section holds `self.rows * stride` bytes, alive as long as `self`
        // (the bitmap is deleted in Drop); GDI no longer writes to it after the flush.
        Ok(unsafe { std::slice::from_raw_parts(self.bits, self.stride * rows as usize) })
    }
}

impl Drop for Band {
    fn drop(&mut self) {
        // SAFETY: valid DC; selecting the original object back releases the DIB from the DC so
        // it can be deleted (by the `_bitmap` field, dropped right after).
        unsafe { SelectObject(self.dc.0, self.previous) };
    }
}

/// COM initialised on this thread (multithreaded apartment), uninitialised on drop.
struct ComMta;

impl ComMta {
    fn init() -> Result<Self, HelperFailure> {
        // SAFETY: plain call on this thread, balanced by CoUninitialize in Drop.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_err() {
            return Err(HelperFailure::new(HelperExit::EncodeFailed, format!("CoInitializeEx: {}", hr.message())));
        }
        Ok(Self)
    }
}

impl Drop for ComMta {
    fn drop(&mut self) {
        // SAFETY: balances the successful CoInitializeEx of this thread; every COM object of the
        // capture was released before (declared after this guard).
        unsafe { CoUninitialize() };
    }
}

/// The WIC JPEG encoder with its one frame.
struct JpegEncoder {
    encoder: IWICBitmapEncoder,
    frame: IWICBitmapFrameEncode,
}

impl JpegEncoder {
    /// Create Microsoft's JPEG encoder by class (never through codec enumeration), write into
    /// `stream` without caching, one `width` x `height` 24bppBGR frame at [`JPEG_QUALITY`].
    fn start(stream: &IStream, width: u32, height: u32) -> Result<Self, (&'static str, windows::core::Error)> {
        // SAFETY (whole block): plain COM calls on valid interface pointers with live arguments;
        // COM is initialised on this thread (ComMta).
        unsafe {
            let encoder: IWICBitmapEncoder =
                CoCreateInstance(&CLSID_WICJpegEncoder, None::<&windows::core::IUnknown>, CLSCTX_INPROC_SERVER)
                    .map_err(|e| ("CoCreateInstance(WICJpegEncoder)", e))?;
            encoder.Initialize(stream, WICBitmapEncoderNoCache).map_err(|e| ("IWICBitmapEncoder::Initialize", e))?;
            let mut frame: Option<IWICBitmapFrameEncode> = None;
            let mut options: Option<IPropertyBag2> = None;
            encoder.CreateNewFrame(&mut frame, &mut options).map_err(|e| ("CreateNewFrame", e))?;
            let missing = || ("CreateNewFrame", windows::core::Error::from_hresult(E_NOTIMPL));
            let frame = frame.ok_or_else(missing)?;
            let options = options.ok_or_else(missing)?;
            set_quality(&options).map_err(|e| ("ImageQuality", e))?;
            frame.Initialize(&options).map_err(|e| ("IWICBitmapFrameEncode::Initialize", e))?;
            frame.SetSize(width, height).map_err(|e| ("SetSize", e))?;
            frame.SetResolution(96.0, 96.0).map_err(|e| ("SetResolution", e))?;
            let mut format = GUID_WICPixelFormat24bppBGR;
            frame.SetPixelFormat(&mut format).map_err(|e| ("SetPixelFormat", e))?;
            if format != GUID_WICPixelFormat24bppBGR {
                // The encoder wants another layout than GDI produces: refuse rather than convert.
                return Err((
                    "SetPixelFormat",
                    windows::core::Error::from_hresult(windows::Win32::Foundation::WINCODEC_ERR_UNSUPPORTEDPIXELFORMAT),
                ));
            }
            Ok(Self { encoder, frame })
        }
    }

    /// Finish the frame and the file (the encoder writes the rest and the EOI marker).
    fn commit(&self) -> Result<(), (&'static str, windows::core::Error)> {
        // SAFETY: plain COM calls on valid interface pointers.
        unsafe {
            self.frame.Commit().map_err(|e| ("IWICBitmapFrameEncode::Commit", e))?;
            self.encoder.Commit().map_err(|e| ("IWICBitmapEncoder::Commit", e))
        }
    }
}

/// `ImageQuality` = [`JPEG_QUALITY`] in the frame's encoder options.
fn set_quality(options: &IPropertyBag2) -> windows::core::Result<()> {
    let mut name = wide("ImageQuality");
    let option = PROPBAG2 { pstrName: PWSTR(name.as_mut_ptr()), ..Default::default() };
    // Built by hand: a VT_R4 owns nothing, and ManuallyDrop keeps VARIANT's Drop (VariantClear in
    // oleaut32) from ever running, so oleaut32 is not even loaded.
    let value = std::mem::ManuallyDrop::new(VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_R4,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 { fltVal: JPEG_QUALITY },
            }),
        },
    });
    // SAFETY: one PROPBAG2 and one VARIANT, both alive (with the name buffer) across the call.
    unsafe { options.Write(1, &option, &*value) }
}

/// A write-only, forward-only COM `IStream` over a file handle (the helper's stdout pipe): every
/// `Write` goes straight to `WriteFile`, so the encoded JPEG is never held in memory. `Seek` is
/// accepted only to the current position (the JPEG encoder writes strictly in order) and `Stat`
/// reports the bytes written; reading, copying and cloning are not implemented.
#[implement(IStream)]
struct PipeStream {
    handle: HANDLE,
    /// Bytes written so far (= the stream's position and size).
    position: std::cell::Cell<u64>,
    /// Win32 error of the first failed write (the reader went away): exit 8, not 7.
    write_error: std::cell::Cell<Option<u32>>,
}

impl PipeStream {
    fn new(handle: HANDLE) -> Self {
        Self { handle, position: std::cell::Cell::new(0), write_error: std::cell::Cell::new(None) }
    }
}

/// `WriteFile` until all of `data` is written; the Win32 error otherwise.
fn write_all(handle: HANDLE, mut data: &[u8]) -> Result<(), u32> {
    while !data.is_empty() {
        let chunk = data.len().min(u32::MAX as usize) as u32;
        let mut written = 0u32;
        // SAFETY: `data` is readable for `chunk` bytes; synchronous write (no OVERLAPPED).
        let ok = unsafe { WriteFile(handle, data.as_ptr(), chunk, &mut written, std::ptr::null_mut()) };
        if ok == 0 {
            return Err(last_error());
        }
        if written == 0 {
            return Err(ERROR_WRITE_FAULT);
        }
        data = &data[written as usize..];
    }
    Ok(())
}

impl ISequentialStream_Impl for PipeStream_Impl {
    fn Read(&self, _pv: *mut c_void, _cb: u32, _pcbread: *mut u32) -> HRESULT {
        E_NOTIMPL
    }

    fn Write(&self, pv: *const c_void, cb: u32, pcbwritten: *mut u32) -> HRESULT {
        let report = |n: u32| {
            if !pcbwritten.is_null() {
                // SAFETY: the caller passes a writable u32 (or null, checked).
                unsafe { *pcbwritten = n };
            }
        };
        report(0);
        if cb == 0 {
            return S_OK;
        }
        if pv.is_null() {
            return STG_E_INVALIDPOINTER;
        }
        if self.write_error.get().is_some() {
            return STG_E_WRITEFAULT;
        }
        // SAFETY: the caller passes `cb` readable bytes at `pv` (checked non-null).
        let data = unsafe { std::slice::from_raw_parts(pv.cast::<u8>(), cb as usize) };
        match write_all(self.handle, data) {
            Ok(()) => {
                self.position.set(self.position.get() + u64::from(cb));
                report(cb);
                S_OK
            }
            Err(code) => {
                self.write_error.set(Some(code));
                STG_E_WRITEFAULT
            }
        }
    }
}

impl IStream_Impl for PipeStream_Impl {
    fn Seek(&self, dlibmove: i64, dworigin: STREAM_SEEK, plibnewposition: *mut u64) -> windows::core::Result<()> {
        let position = self.position.get();
        let target = match dworigin {
            // The offset is unsigned for STREAM_SEEK_SET.
            STREAM_SEEK_SET => Some(dlibmove as u64),
            // The stream's end is its current position.
            STREAM_SEEK_CUR | STREAM_SEEK_END => position.checked_add_signed(dlibmove),
            _ => None,
        };
        if target != Some(position) {
            return Err(STG_E_INVALIDFUNCTION.into());
        }
        if !plibnewposition.is_null() {
            // SAFETY: the caller passes a writable u64 (or null, checked).
            unsafe { *plibnewposition = position };
        }
        Ok(())
    }

    fn SetSize(&self, _libnewsize: u64) -> windows::core::Result<()> {
        Ok(())
    }

    fn CopyTo(
        &self,
        _pstm: windows::core::Ref<IStream>,
        _cb: u64,
        _pcbread: *mut u64,
        _pcbwritten: *mut u64,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Commit(&self, _grfcommitflags: &STGC) -> windows::core::Result<()> {
        Ok(())
    }

    fn Revert(&self) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn LockRegion(&self, _liboffset: u64, _cb: u64, _dwlocktype: &LOCKTYPE) -> windows::core::Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(&self, _liboffset: u64, _cb: u64, _dwlocktype: u32) -> windows::core::Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Stat(&self, pstatstg: *mut STATSTG, _grfstatflag: &STATFLAG) -> windows::core::Result<()> {
        if pstatstg.is_null() {
            return Err(STG_E_INVALIDPOINTER.into());
        }
        let stat = STATSTG { r#type: STGTY_STREAM.0 as u32, cbSize: self.position.get(), ..Default::default() };
        // SAFETY: the caller passes a writable STATSTG (checked non-null); no name is allocated.
        unsafe { *pstatstg = stat };
        Ok(())
    }

    fn Clone(&self) -> windows::core::Result<IStream> {
        Err(E_NOTIMPL.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::win::OwnedHandle;
    use std::ffi::OsString;
    use std::io::Read;
    use std::os::windows::io::FromRawHandle;

    fn parse(args: &[&str]) -> Option<Result<HelperArgs, String>> {
        parse_invocation(args)
    }

    #[test]
    fn helper_arguments() {
        assert_eq!(parse(&["--screenshot"]), Some(Ok(HelperArgs { wake: false })));
        assert_eq!(parse(&["--SCREENSHOT"]), Some(Ok(HelperArgs { wake: false })));
        assert_eq!(parse(&["--screenshot", "--wake"]), Some(Ok(HelperArgs { wake: true })));
        assert_eq!(parse(&["--Screenshot", "--WAKE"]), Some(Ok(HelperArgs { wake: true })));
        // Anything else after --screenshot is a usage error (exit 2), never ignored.
        for bad in [
            &["--screenshot", "--wake", "--wake"][..],
            &["--screenshot", "wake"],
            &["--screenshot", "--out", "x.jpg"],
            &["--screenshot", ""],
        ] {
            let e = parse(bad).unwrap().unwrap_err();
            assert!(e.contains("--screenshot [--wake]"), "{e}");
        }
        // Not the helper.
        assert_eq!(parse(&[]), None);
        assert_eq!(parse(&["screenshot"]), None, "the CLI command, not the helper");
        assert_eq!(parse(&["--wake", "--screenshot"]), None);
        assert_eq!(parse(&["--lock"]), None);
        assert_eq!(parse_invocation(&[OsString::from("--screenshot")]), Some(Ok(HelperArgs::default())));
        assert_eq!(helper_args(false), ["--screenshot"]);
        assert_eq!(helper_args(true), ["--screenshot", "--wake"]);
        // Round trip.
        assert_eq!(parse(helper_args(true)), Some(Ok(HelperArgs { wake: true })));
    }

    #[test]
    fn strides_and_bands() {
        assert_eq!(stride_24(1366), 4100);
        assert_eq!(stride_24(1920), 5760);
        assert_eq!(stride_24(1), 4);
        assert_eq!(band_rows(1920, 1080), 176);
        assert_eq!(band_rows(3840, 2160), 80);
        assert_eq!(band_rows(5760, 1080), 48);
        assert_eq!(band_rows(11520, 2160), 16);
        // Never more than the (16-rounded) height.
        assert_eq!(band_rows(1920, 100), 112);
        assert_eq!(band_rows(800, 16), 16);
        assert_eq!(band_rows(800, 1), 16);
        // Very wide: the 16-row floor wins over the budget.
        assert_eq!(band_rows(32_767, 100), 16);
        for w in (1..=21_845).step_by(97).chain([21_845, 1920, 2560, 3440, 3840, 5120, 7680]) {
            for h in [1, 15, 16, 17, 768, 1080, 1440, 2160, 4320, 32_767] {
                let rows = band_rows(w, h);
                assert_eq!(rows % 16, 0, "{w}x{h}: {rows}");
                assert!(rows >= 16, "{w}x{h}: {rows}");
                assert!(rows <= h.div_ceil(16) * 16, "{w}x{h}: {rows}");
                assert!(stride_24(w) * rows as usize <= BAND_BUDGET_BYTES, "{w}x{h}: {rows}");
            }
        }
    }

    #[test]
    fn slow_bands() {
        // 1080p keeps its normal bands: 904 rows left / 6 = 151 → 160 < 176.
        assert_eq!(slow_band_rows(1920, 1080 - 176, 176), 176);
        // 4K: 2080 rows left in ≤ 6 bands of 352 rows (3.9 MiB) instead of 26 more reads.
        assert_eq!(slow_band_rows(3840, 2160 - 80, 80), 352);
        assert!(stride_24(3840) * 352 <= SLOW_BAND_BUDGET_BYTES);
        // 3x4K: 2144 rows left in 6 bands of 368 rows (12.1 MiB) instead of 134 more reads.
        assert_eq!(slow_band_rows(11_520, 2160 - 16, 16), 368);
        // The budget caps very wide and tall screens: 32767 x 20000 → 160 rows (15.0 MiB).
        assert_eq!(slow_band_rows(32_767, 20_000, 16), 160);
        // Never more than what is left, never fewer than the normal band.
        assert_eq!(slow_band_rows(3840, 10, 80), 80);
        assert_eq!(slow_band_rows(3840, 100, 16), 32);
        for w in [640, 1366, 1920, 2560, 3840, 5120, 7680, 11_520, 21_845, 32_767] {
            for left in [1, 15, 16, 17, 500, 1000, 2000, 4000, 8000, 20_000] {
                let rows = band_rows(w, left);
                let slow = slow_band_rows(w, left, rows);
                assert_eq!(slow % 16, 0, "{w}/{left}: {slow}");
                assert!(slow >= rows, "{w}/{left}: {slow}");
                // At most SLOW_MAX_BANDS more reads, unless the memory budget forbids larger bands.
                let budget_rows = (SLOW_BAND_BUDGET_BYTES / stride_24(w)) as u32 & !15;
                assert!(slow >= budget_rows || left.div_ceil(slow) <= SLOW_MAX_BANDS, "{w}/{left}: {slow}");
                assert!(stride_24(w) * slow as usize <= SLOW_BAND_BUDGET_BYTES, "{w}/{left}: {slow}");
            }
        }
    }

    #[test]
    fn screen_size_checks() {
        assert_eq!(checked_size(1920, 1080, 1), Ok((1920, 1080)));
        assert_eq!(checked_size(32_767, 6000, 3), Ok((32_767, 6000)));
        assert_eq!(checked_size(1920, 1080, 0), Err(HelperExit::NoDisplay));
        assert_eq!(checked_size(0, 1080, 1), Err(HelperExit::NoDisplay));
        assert_eq!(checked_size(1920, -1, 1), Err(HelperExit::NoDisplay));
        assert_eq!(checked_size(32_768, 100, 1), Err(HelperExit::TooLarge));
        assert_eq!(checked_size(100, 40_000, 1), Err(HelperExit::TooLarge));
        // 20000 x 10001 = 200.02 MP
        assert_eq!(checked_size(20_000, 10_001, 4), Err(HelperExit::TooLarge));
        assert_eq!(checked_size(20_000, 10_000, 4), Ok((20_000, 10_000)));
    }

    /// A minimal JPEG: SOI, APP0 (JFIF), DQT stub, the frame header `sof`, DHT stub, SOS, data, EOI.
    fn jpeg(sof: u8, width: u16, height: u16) -> Vec<u8> {
        let mut j = vec![0xFF, 0xD8];
        j.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0, 1, 1, 0, 0, 1, 0, 1, 0, 0]);
        j.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x04, 0x00, 0x01]);
        j.extend_from_slice(&[0xFF, sof, 0x00, 0x11, 0x08]);
        j.extend_from_slice(&height.to_be_bytes());
        j.extend_from_slice(&width.to_be_bytes());
        j.extend_from_slice(&[0x03, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
        j.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x03, 0x00]);
        j.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00]);
        j.extend_from_slice(&[0x12, 0x34, 0xFF, 0x00, 0x56]);
        j.extend_from_slice(&[0xFF, 0xD9]);
        j
    }

    #[test]
    fn jpeg_frame_headers() {
        assert_eq!(jpeg_dimensions(&jpeg(0xC0, 1920, 1080)), Some((1920, 1080)));
        assert_eq!(jpeg_dimensions(&jpeg(0xC1, 3840, 2160)), Some((3840, 2160)));
        assert_eq!(jpeg_dimensions(&jpeg(0xC2, 11_520, 2160)), Some((11_520, 2160)));
        assert_eq!(jpeg_dimensions(&jpeg(0xC0, 65_535, 1)), Some((65_535, 1)));
        assert!(is_complete_jpeg(&jpeg(0xC0, 1920, 1080)));
        // Fill bytes before a marker are allowed.
        let mut filled = jpeg(0xC0, 640, 480);
        filled.splice(2..2, [0xFF, 0xFF]);
        assert_eq!(jpeg_dimensions(&filled), Some((640, 480)));
        // A zero size is no usable frame.
        assert_eq!(jpeg_dimensions(&jpeg(0xC0, 0, 1080)), None);
        // DHT (C4), JPG (C8) and DAC (CC) are not frame headers: no SOF before the scan.
        for not_a_frame in [0xC4, 0xC8, 0xCC] {
            assert_eq!(jpeg_dimensions(&jpeg(not_a_frame, 1920, 1080)), None, "{not_a_frame:#x}");
        }
        // Not a JPEG, truncated, or the scan starts before any frame header.
        assert_eq!(jpeg_dimensions(b"\x89PNG\r\n\x1a\n"), None);
        assert_eq!(jpeg_dimensions(&[]), None);
        assert_eq!(jpeg_dimensions(&[0xFF, 0xD8]), None);
        let full = jpeg(0xC0, 1920, 1080);
        for cut in 0..34 {
            assert_eq!(jpeg_dimensions(&full[..cut]), None, "cut at {cut}");
        }
        assert_eq!(jpeg_dimensions(&[0xFF, 0xD8, 0xFF, 0xDA, 0x00, 0x02, 0xFF, 0xD9]), None);
        assert_eq!(jpeg_dimensions(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x01]), None, "length below 2");
        assert_eq!(jpeg_dimensions(&[0xFF, 0xD8, 0x00, 0xE0]), None, "garbage instead of a marker");
    }

    #[test]
    fn jpeg_completeness() {
        let full = jpeg(0xC0, 1920, 1080);
        assert!(is_complete_jpeg(&full));
        // Without EOI (cut off, e.g. the helper died mid-write).
        assert!(!is_complete_jpeg(&full[..full.len() - 1]));
        assert!(!is_complete_jpeg(&full[..full.len() - 2]));
        // Trailing garbage after EOI.
        let mut trailing = full.clone();
        trailing.push(0);
        assert!(!is_complete_jpeg(&trailing));
        // SOI + EOI only: no frame.
        assert!(!is_complete_jpeg(&[0xFF, 0xD8, 0xFF, 0xD9]));
        assert!(!is_complete_jpeg(&[0xFF, 0xD9]));
        assert!(!is_complete_jpeg(&[]));
    }

    #[test]
    fn zero_detection() {
        assert!(is_all_zero(&[]));
        assert!(is_all_zero(&vec![0u8; 1024 * 1024]));
        let mut v = vec![0u8; 1024 * 1024];
        v[1024 * 1024 - 1] = 1;
        assert!(!is_all_zero(&v));
        v[1024 * 1024 - 1] = 0;
        v[5000] = 0x80;
        assert!(!is_all_zero(&v));
    }

    #[test]
    fn desktops() {
        assert_eq!(CapturedDesktop::from_name("Default"), CapturedDesktop::Desktop);
        assert_eq!(CapturedDesktop::from_name("default"), CapturedDesktop::Desktop);
        assert_eq!(CapturedDesktop::from_name("Winlogon"), CapturedDesktop::SecureDesktop);
        assert_eq!(CapturedDesktop::from_name("Screen-saver"), CapturedDesktop::ScreenSaver);
        assert_eq!(CapturedDesktop::from_name(""), CapturedDesktop::Other);
        assert_eq!(CapturedDesktop::from_name("Disconnect"), CapturedDesktop::Other);
        assert_eq!(CapturedDesktop::Desktop.label(), "Desktop");
        assert_eq!(CapturedDesktop::SecureDesktop.label(), "Lock or sign-in screen");
        assert_eq!(CapturedDesktop::ScreenSaver.label(), "Screen saver");
        assert_eq!(CapturedDesktop::Other.label(), "Other desktop");
    }

    #[test]
    fn error_texts() {
        assert_eq!(
            ScreenshotError::Black.to_string(),
            "The screen is completely black. The display may be disconnected (lid closed or monitor unplugged), \
             or protected content covers it."
        );
        assert_eq!(ScreenshotError::Failed("No display is active.".into()).to_string(), "No display is active.");
        assert_eq!(
            start_failure("Cannot start Vigil.exe: the program was not found.".into()).to_string(),
            "Cannot start Vigil.exe: the program was not found."
        );
        assert_eq!(
            start_failure("OpenProcessToken: Access is denied (error 5)".into()).to_string(),
            "Cannot start the screen capture helper: OpenProcessToken: Access is denied (error 5)."
        );
    }

    #[test]
    fn exit_codes_and_messages() {
        for e in HelperExit::ALL {
            assert_eq!(HelperExit::from_code(e.code()), Some(e));
        }
        assert_eq!(HelperExit::from_code(10), None);
        let codes: Vec<u32> = HelperExit::ALL.iter().map(|e| e.code()).collect();
        assert_eq!(codes, (0..=9).collect::<Vec<_>>());

        let report = HelperReport { error: Some("BitBlt: Access is denied (error 5).".into()), ..Default::default() };
        let msg = |code: u32, console: bool| exit_error(Some(code), false, Some(&report), console).to_string();
        assert_eq!(exit_error(Some(3), false, None, false), ScreenshotError::Black);
        assert_eq!(msg(1, false), "The screen capture helper failed.");
        assert_eq!(msg(2, false), "The screen capture helper failed.");
        assert!(msg(4, true).contains("Console mode cannot capture"), "{}", msg(4, true));
        assert_eq!(
            msg(4, false),
            "Cannot open the screen (BitBlt: Access is denied (error 5)). Try again in a few seconds."
        );
        assert_eq!(msg(5, false), "No display is active.");
        assert_eq!(msg(6, false), "Screen capture failed: BitBlt: Access is denied (error 5).");
        assert_eq!(msg(7, false), "JPEG encoding failed: BitBlt: Access is denied (error 5).");
        assert_eq!(msg(8, false), "Screen capture failed: BitBlt: Access is denied (error 5).");
        assert_eq!(msg(9, false), "The screen is too large to capture.");
        assert_eq!(msg(0, false), "The screen capture helper returned no valid image.");
        assert_eq!(msg(0xC000_0005, false), "The screen capture helper failed (exit code 0xc0000005).");
        assert_eq!(
            exit_error(None, true, None, false).to_string(),
            "The screen capture did not finish within 15 seconds."
        );
        assert_eq!(exit_error(None, false, None, false).to_string(), "The screen capture helper failed.");
        // Without a report: a generic detail; a multi-line error becomes one line.
        assert_eq!(exit_error(Some(7), false, None, false).to_string(), "JPEG encoding failed: unknown error.");
        let multi = HelperReport { error: Some("first\nsecond".into()), ..Default::default() };
        assert_eq!(exit_error(Some(6), false, Some(&multi), false).to_string(), "Screen capture failed: first second.");
        let long = HelperReport { error: Some("x".repeat(1000)), ..Default::default() };
        assert!(exit_error(Some(6), false, Some(&long), false).to_string().chars().count() < 300);
    }

    #[test]
    fn reports() {
        let line = r#"{"w":1920,"h":1080,"x":0,"y":0,"monitors":1,"desktop":"Winlogon","band_rows":176,"bands":7,"ms":63,"peak_private":3145728,"peak_ws":12582912,"error":null}"#;
        let r = parse_report(&format!("some noise\n{line}\n")).unwrap();
        assert_eq!((r.w, r.h, r.x, r.y, r.monitors), (1920, 1080, 0, 0, 1));
        assert_eq!(r.desktop, "Winlogon");
        assert_eq!((r.band_rows, r.bands, r.ms), (176, 7, 63));
        assert_eq!((r.peak_private, r.peak_ws), (3_145_728, 12_582_912));
        assert_eq!(r.error, None);
        // The last report wins; a broken last line falls back to the one before.
        let two = format!("{line}\n{{\"w\":800,\"error\":\"BitBlt failed\"}}\n");
        let r = parse_report(&two).unwrap();
        assert_eq!((r.w, r.h), (800, 0));
        assert_eq!(r.error.as_deref(), Some("BitBlt failed"));
        assert_eq!(parse_report(&format!("{line}\n{{\"w\":")).unwrap().w, 1920);
        assert_eq!(parse_report(""), None);
        assert_eq!(parse_report("not json"), None);
        // Round trip with the field names the service expects.
        let json = serde_json::to_string(&HelperReport { x: -1920, ..r.clone() }).unwrap();
        for key in
            ["\"w\"", "\"h\"", "\"x\"", "\"y\"", "\"monitors\"", "\"desktop\"", "\"band_rows\"", "\"bands\"", "\"ms\""]
        {
            assert!(json.contains(key), "{key} in {json}");
        }
        assert!(json.contains("\"peak_private\"") && json.contains("\"peak_ws\"") && json.contains("\"error\""));
        assert_eq!(parse_report(&json).unwrap(), HelperReport { x: -1920, ..r });
    }

    fn output(exit: Option<u32>, jpeg_bytes: &[u8], stderr: &str) -> BinaryOutput {
        let mut stdout = vec![0u8; HEAD_ROOM];
        stdout.extend_from_slice(jpeg_bytes);
        stdout.reserve_exact(TAIL_ROOM);
        BinaryOutput {
            exit_code: exit,
            timed_out: exit.is_none(),
            stdout,
            stdout_complete: true,
            stdout_overflow: false,
            stderr: stderr.into(),
        }
    }

    #[test]
    fn capture_results() {
        let image = jpeg(0xC0, 1920, 1080);
        let report =
            r#"{"w":1920,"h":1080,"monitors":2,"desktop":"Winlogon","ms":70,"peak_private":3000000,"peak_ws":9000000}"#;
        let c = capture_result(output(Some(0), &image, report), 1, false).unwrap();
        assert_eq!(c.jpeg, HEAD_ROOM..HEAD_ROOM + image.len());
        assert_eq!(c.jpeg_bytes(), &image[..]);
        assert!(c.buf.capacity() - c.buf.len() >= TAIL_ROOM);
        assert_eq!((c.width, c.height, c.monitors), (1920, 1080, 2));
        assert_eq!(c.desktop, CapturedDesktop::SecureDesktop);
        assert_eq!((c.session_id, c.helper_ms), (1, 70));
        assert_eq!((c.helper_peak_private, c.helper_peak_working_set), (3_000_000, 9_000_000));
        assert!(!format!("{c:?}").contains("255"), "Debug must not dump the image");

        // The JPEG's own size is what counts, even without a report.
        let c = capture_result(output(Some(0), &jpeg(0xC2, 800, 600), ""), 2, true).unwrap();
        assert_eq!((c.width, c.height, c.desktop, c.monitors), (800, 600, CapturedDesktop::Other, 0));

        // Exit 0 without a complete JPEG.
        let invalid = ScreenshotError::Failed(INVALID_IMAGE.into());
        assert_eq!(capture_result(output(Some(0), &image[..image.len() - 2], report), 1, false), Err(invalid.clone()));
        assert_eq!(capture_result(output(Some(0), &[], report), 1, false), Err(invalid.clone()));
        let mut incomplete = output(Some(0), &image, report);
        incomplete.stdout_complete = false;
        assert_eq!(capture_result(incomplete, 1, false), Err(invalid));

        // Non-zero exits ignore stdout.
        assert_eq!(capture_result(output(Some(3), &image, report), 1, false), Err(ScreenshotError::Black));
        let failed = r#"{"error":"OpenInputDesktop: Access is denied (error 5)"}"#;
        assert!(capture_result(output(Some(4), &[], failed), 1, true).unwrap_err().to_string().contains("locked"));
        assert_eq!(
            capture_result(output(None, &image, ""), 1, false).unwrap_err().to_string(),
            "The screen capture did not finish within 15 seconds."
        );
        // Over the cap: too large, whatever the exit code says.
        let mut over = output(Some(8), &[], r#"{"error":"WriteFile(stdout): The pipe is being closed"}"#);
        over.stdout_overflow = true;
        over.stdout = Vec::new();
        assert_eq!(capture_result(over, 1, false).unwrap_err().to_string(), "The screenshot is too large.");
    }

    /// `(read end, write end)` of an anonymous pipe.
    fn pipe(size: u32) -> (std::fs::File, OwnedHandle) {
        use windows_sys::Win32::System::Pipes::CreatePipe;
        let (mut r, mut w): (HANDLE, HANDLE) = (std::ptr::null_mut(), std::ptr::null_mut());
        assert_ne!(unsafe { CreatePipe(&mut r, &mut w, std::ptr::null(), size) }, 0);
        (unsafe { std::fs::File::from_raw_handle(r) }, OwnedHandle(w))
    }

    #[test]
    fn pipe_stream_round_trip() {
        use windows::Win32::System::Com::STATFLAG_NONAME;
        let (mut read_end, write_end) = pipe(0);
        let reader = std::thread::spawn(move || {
            let mut got = Vec::new();
            read_end.read_to_end(&mut got).unwrap();
            got
        });
        let object = windows::core::ComObject::new(PipeStream::new(write_end.raw()));
        let stream: IStream = object.to_interface();
        // 300 KB in 64 KiB writes (the encoder's pattern), non-UTF-8 content.
        let data: Vec<u8> = (0..300_000u32).map(|i| (i * 7 + i / 251) as u8).collect();
        for chunk in data.chunks(64 * 1024) {
            let mut written = 0u32;
            let hr = unsafe { stream.Write(chunk.as_ptr().cast(), chunk.len() as u32, Some(&mut written)) };
            assert_eq!(hr, S_OK);
            assert_eq!(written as usize, chunk.len());
        }
        let total = data.len() as u64;
        // Seeking to where the stream already is works (from every origin) and reports it ...
        let mut pos = 0u64;
        unsafe { stream.Seek(0, STREAM_SEEK_CUR, Some(&mut pos)) }.unwrap();
        assert_eq!(pos, total);
        unsafe { stream.Seek(0, STREAM_SEEK_END, None) }.unwrap();
        unsafe { stream.Seek(total as i64, STREAM_SEEK_SET, None) }.unwrap();
        // ... any other position (backwards or forwards) is refused.
        for (offset, origin) in
            [(0, STREAM_SEEK_SET), (-1, STREAM_SEEK_CUR), (1, STREAM_SEEK_CUR), (-10, STREAM_SEEK_END)]
        {
            let e = unsafe { stream.Seek(offset, origin, None) }.unwrap_err();
            assert_eq!(e.code(), STG_E_INVALIDFUNCTION, "{offset} from {origin:?}");
        }
        let mut stat = STATSTG::default();
        unsafe { stream.Stat(&mut stat, STATFLAG_NONAME) }.unwrap();
        assert_eq!(stat.cbSize, total);
        assert_eq!(stat.r#type, STGTY_STREAM.0 as u32);
        assert_eq!(unsafe { stream.Read(std::ptr::null_mut(), 1, None) }, E_NOTIMPL);
        assert!(unsafe { stream.Clone() }.is_err());
        assert_eq!(unsafe { stream.Write(data.as_ptr().cast(), 0, None) }, S_OK, "empty write");
        assert_eq!(object.write_error.get(), None);
        drop(stream);
        drop(object);
        drop(write_end);
        assert_eq!(reader.join().unwrap(), data, "every byte arrives, in order");
    }

    #[test]
    fn pipe_stream_reports_a_closed_reader() {
        let (read_end, write_end) = pipe(0);
        drop(read_end);
        let object = windows::core::ComObject::new(PipeStream::new(write_end.raw()));
        let stream: IStream = object.to_interface();
        let mut written = 1u32;
        let hr = unsafe { stream.Write([1u8, 2, 3].as_ptr().cast(), 3, Some(&mut written)) };
        assert_eq!(hr, STG_E_WRITEFAULT);
        assert_eq!(written, 0);
        // ERROR_NO_DATA (232): "The pipe is being closed".
        assert_eq!(object.write_error.get(), Some(232));
        let f = encode_failure(&object, "WritePixels", &windows::core::Error::from_hresult(STG_E_WRITEFAULT));
        assert_eq!(f.exit, HelperExit::OutputFailed);
        assert!(f.error.contains("WriteFile(stdout)"), "{}", f.error);
        // Later writes fail at once.
        assert_eq!(unsafe { stream.Write([1u8].as_ptr().cast(), 1, None) }, STG_E_WRITEFAULT);
        let clean = windows::core::ComObject::new(PipeStream::new(write_end.raw()));
        let f = encode_failure(&clean, "SetSize", &windows::core::Error::from_hresult(E_NOTIMPL));
        assert_eq!(f.exit, HelperExit::EncodeFailed);
        assert!(f.error.starts_with("SetSize: "), "{}", f.error);
    }

    #[test]
    fn peak_memory_is_reported() {
        let (ws, private) = own_peak_memory();
        assert!(ws > 0 && private > 0, "{ws} {private}");
    }

    /// Capture the real screen in-process into a pipe (the helper's code path without the process
    /// around it) and check the JPEG. Needs an interactive, unlocked desktop; the image stays in
    /// memory (it shows the screen).
    #[test]
    #[ignore = "needs an interactive desktop; captures the real screen"]
    fn captures_the_real_screen_in_process() {
        let (mut read_end, write_end) = pipe(64 * 1024);
        let reader = std::thread::spawn(move || {
            let mut got = Vec::new();
            read_end.read_to_end(&mut got).unwrap();
            got
        });
        let handle = write_end.raw() as usize;
        let worker = std::thread::spawn(move || {
            // A fresh thread: SetThreadDesktop needs a thread without windows.
            let mut report = HelperReport::default();
            let desktop = InputDesktop::attach().unwrap_or_else(|f| panic!("{f:?}"));
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
            let (x, y, w, h, n) = unsafe {
                (
                    GetSystemMetrics(SM_XVIRTUALSCREEN),
                    GetSystemMetrics(SM_YVIRTUALSCREEN),
                    GetSystemMetrics(SM_CXVIRTUALSCREEN),
                    GetSystemMetrics(SM_CYVIRTUALSCREEN),
                    GetSystemMetrics(SM_CMONITORS),
                )
            };
            let size = checked_size(w, h, n).unwrap();
            let started = Instant::now();
            let r = capture_and_encode(handle as HANDLE, (x, y), size, &mut report);
            drop(desktop);
            (r, size, report, started.elapsed())
        });
        let (result, (w, h), report, elapsed) = worker.join().unwrap();
        drop(write_end);
        let jpeg_bytes = reader.join().unwrap();
        result.unwrap_or_else(|f| panic!("{f:?}"));
        assert!(is_complete_jpeg(&jpeg_bytes));
        assert_eq!(jpeg_dimensions(&jpeg_bytes), Some((w, h)));
        assert_eq!(report.band_rows, band_rows(w, h));
        println!(
            "{w}x{h}: {} bytes, {} bands of {} rows, {elapsed:?}, peak private {} KB",
            jpeg_bytes.len(),
            report.bands,
            report.band_rows,
            own_peak_memory().1 / 1024
        );
    }
}
