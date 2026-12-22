//! SCM plumbing (no windows-service crate): dispatcher, `ServiceMain`, the extended control
//! handler and status reporting with checkpoints.
//!
//! `ServiceMain` registers the handler, starts the [`Runtime`], parks it in [`RUNTIME`], reports
//! `SERVICE_RUNNING` and returns — the pattern the `ServiceMain` documentation recommends. The
//! dispatcher creates that thread with the image's default 1 MiB stack, and the start-up (data
//! directory ACL through MARTA, the JSON loads, the audit-policy RPC, the monitors, the online
//! message) leaves its stack high-water mark committed. A thread kept only to wait for the rare
//! SCM controls would hold that memory (plus its TEB) for the life of the service, so it exits.
//!
//! The control handler runs on the dispatcher thread (the process's main thread). It only
//! copies `(control, event type, session id)` into [`EVENTS`] — for stop / preshutdown it also
//! reports `SERVICE_STOP_PENDING` at once — and returns. A short-lived `scm-event` thread handles
//! the queued events in arrival order and exits when the queue is empty: controls come a few
//! times a day (stop, preshutdown, resume, suspend, and the session changes of a sign-in, lock,
//! unlock or sign-out), so one thread is created per burst instead of one kept for good. Stop and
//! preshutdown run the stop sequence on that thread and end the process.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard};

use windows_sys::Win32::Foundation::{ERROR_CALL_NOT_IMPLEMENTED, ERROR_SERVICE_SPECIFIC_ERROR, NO_ERROR};
use windows_sys::Win32::System::RemoteDesktop::WTSSESSION_NOTIFICATION;
use windows_sys::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SERVICE_ACCEPT_POWEREVENT, SERVICE_ACCEPT_PRESHUTDOWN, SERVICE_ACCEPT_SESSIONCHANGE,
    SERVICE_ACCEPT_STOP, SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_POWEREVENT, SERVICE_CONTROL_PRESHUTDOWN,
    SERVICE_CONTROL_SESSIONCHANGE, SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS,
    SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING, SERVICE_STOPPED, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
    SetServiceStatus, StartServiceCtrlDispatcherW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND};
use windows_sys::core::PWSTR;

use super::runtime::{OFFLINE_SEND_BUDGET, Runtime, RuntimeOptions, StopReason, catch};
use crate::logging::{EventKind, report_system_event};
use crate::paths::{DataPaths, SERVICE_NAME};
use crate::util::win::{last_error, wide};
use crate::{log_error, log_info, log_warn};

/// Service-specific exit codes (shown by `sc query` and in SCM event 7024).
const EXIT_START_FAILED: u32 = 1;
const EXIT_CRASHED: u32 = 2;
const EXIT_NO_HANDLER: u32 = 3;
/// START_PENDING wait hint between checkpoints.
const START_WAIT_HINT_MS: u32 = 30_000;
/// STOP_PENDING wait hint between checkpoints. The stop sequence reports a checkpoint at least
/// once a second while it waits for the "going offline" send (≤ OFFLINE_SEND_BUDGET), so this
/// mainly covers stopping the monitors; the whole sequence stays well inside the 15 s
/// preshutdown timeout.
const STOP_WAIT_HINT_MS: u32 = 8_000;
const _: () = assert!(OFFLINE_SEND_BUDGET.as_millis() < STOP_WAIT_HINT_MS as u128);
/// Stack of the short-lived `scm-event` thread. Its deepest paths — the session-change fallback
/// (WTS queries, the audit-policy RPC, rendering and durably queueing an alert), the resume
/// notice and the stop sequence (whose network send runs on its own helper thread) — are the
/// same kind of work the 256 KiB `notify-sender` and `ipc-server` threads do.
const EVENT_THREAD_STACK: usize = 256 * 1024;

/// A control request copied out of the handler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControlEvent {
    Stop,
    Preshutdown,
    Resume,
    Suspend,
    SessionChange { event_type: u32, session_id: u32 },
}

impl ControlEvent {
    /// Why the service stops for this event; `None` for the events it keeps running through.
    pub(crate) fn stop_reason(self) -> Option<StopReason> {
        match self {
            ControlEvent::Stop => Some(StopReason::ServiceStopped),
            ControlEvent::Preshutdown => Some(StopReason::SystemShutdown),
            ControlEvent::Resume | ControlEvent::Suspend | ControlEvent::SessionChange { .. } => None,
        }
    }
}

/// Control events waiting to be handled, and whether a worker is handling them.
struct Pending {
    queue: VecDeque<ControlEvent>,
    /// A worker owns the queue. It is cleared only by that worker, in the same critical section
    /// in which it finds the queue empty.
    worker: bool,
}

/// FIFO of control events with at most one consumer (the "worker") at a time.
///
/// The queue and the worker flag sit under ONE lock, so no wake-up can be lost: an event pushed
/// before the worker's final empty check is popped by that worker, and an event pushed after it
/// finds the flag cleared and makes its producer start a new worker. With a single consumer the
/// events are handled strictly in arrival order — the session-change fallback (logon, lock,
/// unlock, logoff) relies on that, as it did on the channel this replaces.
struct EventQueue {
    state: Mutex<Pending>,
}

impl EventQueue {
    const fn new() -> Self {
        EventQueue { state: Mutex::new(Pending { queue: VecDeque::new(), worker: false }) }
    }

    /// Queue `ev`. Returns true when no worker was active: the caller is now responsible for
    /// running one (the flag is already set, so a later push does not start a second).
    fn push(&self, ev: ControlEvent) -> bool {
        let mut p = lock(&self.state);
        p.queue.push_back(ev);
        !std::mem::replace(&mut p.worker, true)
    }

    /// The worker: handle the events in arrival order until the queue is empty, then clear the
    /// worker flag (under the same lock as the empty check) and return. The lock is not held
    /// while `handle` runs, so the control handler can queue the next event meanwhile without
    /// waiting. `handle` must not unwind (the service wraps every event in [`catch`]): the flag
    /// would stay set and later events would never be handled.
    fn drain(&self, handle: &mut dyn FnMut(ControlEvent)) {
        loop {
            let next = {
                let mut p = lock(&self.state);
                let next = p.queue.pop_front();
                if next.is_none() {
                    p.worker = false;
                }
                next
            };
            match next {
                Some(ev) => handle(ev),
                None => return,
            }
        }
    }

    /// Control-handler side: queue `ev` and make sure a worker handles it. When no worker is
    /// active, `spawn` starts one (a thread that calls [`EventQueue::drain`]); if that fails, the
    /// queue is drained on the calling thread with `handle` — a rare fallback during which the
    /// control handler blocks (a stop still ends well inside the handler's 30 s limit).
    fn submit(
        &self,
        ev: ControlEvent,
        spawn: impl FnOnce() -> std::io::Result<()>,
        handle: &mut dyn FnMut(ControlEvent),
    ) {
        if !self.push(ev) {
            return; // the active worker handles it before it exits
        }
        if let Err(e) = spawn() {
            log_warn!("cannot start the scm-event thread ({e}); handling the control on the dispatcher thread");
            self.drain(handle);
        }
    }

    /// Nothing queued and no worker active.
    #[cfg(test)]
    fn is_idle(&self) -> bool {
        let p = lock(&self.state);
        p.queue.is_empty() && !p.worker
    }
}

/// Lock `m`, ignoring poisoning: every value guarded here stays consistent across a panic (a
/// queue push or pop is not interrupted half-way; the runtime is only borrowed or taken).
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The running service, parked here from the end of the start-up until a stop takes it out.
/// After the start only the `scm-event` worker uses it, one event at a time, so the lock is
/// never contended. (Being a `static`, this also checks at compile time that `Runtime: Send`.)
static RUNTIME: Mutex<Option<Runtime>> = Mutex::new(None);
/// Control events copied out of the handler, waiting for the `scm-event` worker.
static EVENTS: EventQueue = EventQueue::new();
static STATUS_HANDLE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static CHECKPOINT: AtomicU32 = AtomicU32::new(0);
/// Data directory override (`Vigil.exe --data-dir D` as the service binary path).
static DATA_ROOT: Mutex<Option<std::path::PathBuf>> = Mutex::new(None);

const ACCEPTED: u32 =
    SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_PRESHUTDOWN | SERVICE_ACCEPT_POWEREVENT | SERVICE_ACCEPT_SESSIONCHANGE;

/// Pure mapping of a control request to (event to forward, handler return code).
pub(crate) fn classify_control(control: u32, event_type: u32, session_id: Option<u32>) -> (Option<ControlEvent>, u32) {
    match control {
        SERVICE_CONTROL_STOP => (Some(ControlEvent::Stop), NO_ERROR),
        SERVICE_CONTROL_PRESHUTDOWN => (Some(ControlEvent::Preshutdown), NO_ERROR),
        SERVICE_CONTROL_INTERROGATE => (None, NO_ERROR),
        SERVICE_CONTROL_POWEREVENT => match event_type {
            PBT_APMRESUMEAUTOMATIC => (Some(ControlEvent::Resume), NO_ERROR),
            PBT_APMSUSPEND => (Some(ControlEvent::Suspend), NO_ERROR),
            _ => (None, NO_ERROR),
        },
        SERVICE_CONTROL_SESSIONCHANGE => match session_id {
            Some(id) => (Some(ControlEvent::SessionChange { event_type, session_id: id }), NO_ERROR),
            None => (None, NO_ERROR),
        },
        _ => (None, ERROR_CALL_NOT_IMPLEMENTED),
    }
}

/// HandlerEx: copy, hand over to the `scm-event` worker and return immediately (a queue push and
/// at most one thread creation; never long work). Never panics across the FFI boundary.
unsafe extern "system" fn control_handler(
    control: u32,
    event_type: u32,
    event_data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    std::panic::catch_unwind(|| {
        let session_id = if control == SERVICE_CONTROL_SESSIONCHANGE && !event_data.is_null() {
            // SAFETY: for SESSIONCHANGE the SCM passes a WTSSESSION_NOTIFICATION valid during the call.
            Some(unsafe { (*(event_data as *const WTSSESSION_NOTIFICATION)).dwSessionId })
        } else {
            None
        };
        let (event, rc) = classify_control(control, event_type, session_id);
        if let Some(ev) = event {
            if ev.stop_reason().is_some() {
                // Acknowledge the stop at once, as the HandlerEx/ServiceMain documentation
                // recommends; this also stops the SCM from offering further controls. Reported
                // BEFORE queueing: a worker that is already running could otherwise finish the
                // stop and report SERVICE_STOPPED ahead of this STOP_PENDING.
                report(SERVICE_STOP_PENDING, STOP_WAIT_HINT_MS, NO_ERROR, 0);
            }
            EVENTS.submit(ev, spawn_event_worker, &mut handle_event);
        }
        rc
    })
    .unwrap_or(NO_ERROR)
}

/// Start the short-lived `scm-event` thread that drains [`EVENTS`] and exits.
fn spawn_event_worker() -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("scm-event".into())
        .stack_size(EVENT_THREAD_STACK)
        .spawn(|| EVENTS.drain(&mut handle_event))
        .map(drop)
}

/// Handle one control event on the worker. A panic while stopping ends the process with
/// [`EXIT_CRASHED`] (the SCM then applies its recovery policy), as before. A panic in the resume
/// or session-change handling is logged and the service keeps running: the runtime threads are
/// unaffected and the next event is handled normally.
fn handle_event(ev: ControlEvent) {
    if let Err(e) = catch(|| dispatch_event(ev)) {
        if ev.stop_reason().is_some() {
            exit_crashed(&e);
        }
        log_error!("handling the service control {ev:?} crashed: {e}");
    }
}

fn dispatch_event(ev: ControlEvent) {
    if let Some(reason) = ev.stop_reason() {
        stop_service(reason);
    }
    match ev {
        ControlEvent::Resume => with_runtime(Runtime::on_resume),
        ControlEvent::Suspend => log_info!("system is suspending"),
        ControlEvent::SessionChange { event_type, session_id } => {
            with_runtime(|rt| rt.on_session_change(event_type, session_id))
        }
        ControlEvent::Stop | ControlEvent::Preshutdown => {} // handled above (does not return)
    }
}

/// Run `f` on the parked runtime. It is always there while controls are accepted: it is parked
/// before SERVICE_RUNNING is reported, and only a stop — which ends the process — takes it out.
fn with_runtime(f: impl FnOnce(&Runtime)) {
    match lock(&RUNTIME).as_ref() {
        Some(rt) => f(rt),
        None => log_warn!("service control ignored: the runtime is not running"),
    }
}

/// Stop / preshutdown: take the runtime out, run the stop sequence with SCM checkpoints, report
/// SERVICE_STOPPED and end the process. Long-poll threads are not joined; all state is already
/// persisted.
fn stop_service(reason: StopReason) -> ! {
    let runtime = lock(&RUNTIME).take();
    let checkpoint = || report(SERVICE_STOP_PENDING, STOP_WAIT_HINT_MS, NO_ERROR, 0);
    // The handler already reported STOP_PENDING; this checkpoint restarts the wait hint now that
    // the stop work begins (later than the request if an earlier event, e.g. a slow session
    // change, was still being handled).
    checkpoint();
    match runtime {
        Some(rt) => rt.shutdown(reason, &checkpoint),
        // Not expected (see `with_runtime`); stopping is still what the SCM asked for.
        None => log_warn!("stop requested, but the runtime is not running"),
    }
    report(SERVICE_STOPPED, 0, NO_ERROR, 0);
    std::process::exit(0);
}

fn report(state: u32, wait_hint_ms: u32, win32_exit: u32, specific_exit: u32) {
    let handle: SERVICE_STATUS_HANDLE = STATUS_HANDLE.load(Ordering::SeqCst);
    if handle.is_null() {
        return;
    }
    let pending = state == SERVICE_START_PENDING || state == SERVICE_STOP_PENDING;
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING { ACCEPTED } else { 0 },
        dwWin32ExitCode: win32_exit,
        dwServiceSpecificExitCode: specific_exit,
        dwCheckPoint: if pending { CHECKPOINT.fetch_add(1, Ordering::SeqCst) + 1 } else { 0 },
        dwWaitHint: if pending { wait_hint_ms } else { 0 },
    };
    // SAFETY: handle from RegisterServiceCtrlHandlerExW; `status` is fully initialised.
    if unsafe { SetServiceStatus(handle, &status) } == 0 {
        log_error!("SetServiceStatus({state}) failed: error {}", last_error());
    }
}

/// Run under the SCM. Returns `Err(win32 error)` when not started by the SCM
/// (`ERROR_FAILED_SERVICE_CONTROLLER_CONNECT`) or the dispatcher fails. Otherwise it returns
/// only once the service has reported SERVICE_STOPPED (in practice the stop ends the process).
pub(crate) fn run_dispatcher(data_root: Option<std::path::PathBuf>) -> Result<(), u32> {
    *lock(&DATA_ROOT) = data_root;
    let mut name = wide(SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: name.as_mut_ptr(), lpServiceProc: Some(service_main) },
        SERVICE_TABLE_ENTRYW { lpServiceName: null_mut(), lpServiceProc: None },
    ];
    // SAFETY: NUL-terminated table; blocks until the service stops (or fails immediately).
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        return Err(last_error());
    }
    Ok(())
}

/// Text written to the Application event log when the service cannot run.
pub(crate) fn failure_event_text(what: &str, detail: &str, code: u32) -> String {
    format!(
        "{} {what}: {detail}\r\n\r\nThe service stopped with service-specific error {code}. Windows restarts it \
         automatically according to its recovery settings; fix the cause above (details may also be in \
         %ProgramData%\\Vigil\\logs\\vigil.log) or check 'Vigil.exe selftest' from an elevated prompt.",
        crate::PRODUCT_NAME
    )
}

/// Record a fatal service error everywhere it can be seen: the file log (when it is already
/// open) and the Application event log (always — the file log may be what failed).
fn report_fatal(what: &str, detail: &str, code: u32) {
    log_error!("{what}: {detail}");
    report_system_event(EventKind::Error, &failure_event_text(what, detail, code));
}

/// A panic escaped the start-up or the stop sequence: record it, report SERVICE_STOPPED with
/// [`EXIT_CRASHED`] (non-zero exit + failure-actions flag → the SCM applies the restart policy)
/// and end the process.
fn exit_crashed(detail: &str) -> ! {
    let _ = catch(|| report_fatal("crashed", detail, EXIT_CRASHED));
    report(SERVICE_STOPPED, 0, ERROR_SERVICE_SPECIFIC_ERROR, EXIT_CRASHED);
    std::process::exit(EXIT_CRASHED as i32);
}

/// `ServiceMain`: start the service and return. The thread exits while the service keeps
/// running; the dispatcher (main thread) keeps delivering controls to [`control_handler`].
unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    if let Err(e) = catch(service_body) {
        exit_crashed(&e);
    }
}

fn service_body() {
    let name = wide(SERVICE_NAME);
    // SAFETY: NUL-terminated name (only read during the call) and a handler that lives for the
    // whole process.
    let handle = unsafe { RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(control_handler), std::ptr::null()) };
    if handle.is_null() {
        // No status handle to report to; the SCM notices the process exiting.
        let err = last_error();
        report_fatal(
            "could not register its service control handler",
            &format!("RegisterServiceCtrlHandlerExW failed with error {err}"),
            EXIT_NO_HANDLER,
        );
        std::process::exit(EXIT_NO_HANDLER as i32);
    }
    STATUS_HANDLE.store(handle, Ordering::SeqCst);
    report(SERVICE_START_PENDING, START_WAIT_HINT_MS, NO_ERROR, 0);

    let root = lock(&DATA_ROOT).clone();
    let paths = root.map(DataPaths::new).unwrap_or_else(DataPaths::default_paths);
    let opts = RuntimeOptions { paths, console: false, token_file: None, verbose: false };
    let progress = || report(SERVICE_START_PENDING, START_WAIT_HINT_MS, NO_ERROR, 0);
    let runtime = match Runtime::start(opts, &progress) {
        Ok(rt) => rt,
        Err(e) => {
            // Failures before the file logger exists (e.g. the data directory cannot be created)
            // would otherwise leave no trace except the generic SCM event.
            report_fatal("could not start", &e, EXIT_START_FAILED);
            // Non-zero exit + failure-actions flag → the SCM applies the restart policy.
            report(SERVICE_STOPPED, 0, ERROR_SERVICE_SPECIFIC_ERROR, EXIT_START_FAILED);
            std::process::exit(EXIT_START_FAILED as i32);
        }
    };
    // Parked BEFORE SERVICE_RUNNING is reported: controls other than INTERROGATE are accepted
    // only from that state on (`report`), so no event can reach a worker before the runtime.
    *lock(&RUNTIME) = Some(runtime);
    report(SERVICE_RUNNING, 0, NO_ERROR, 0);
    log_info!("service running");
    // Returning ends this thread and frees its stack; the service runs on.
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// Test events, told apart by their session id.
    fn ev(n: u32) -> ControlEvent {
        ControlEvent::SessionChange { event_type: 5, session_id: n }
    }

    fn drained(q: &EventQueue) -> Vec<ControlEvent> {
        let mut seen = Vec::new();
        q.drain(&mut |e| seen.push(e));
        seen
    }

    #[test]
    fn control_mapping() {
        assert_eq!(classify_control(SERVICE_CONTROL_STOP, 0, None), (Some(ControlEvent::Stop), NO_ERROR));
        assert_eq!(classify_control(SERVICE_CONTROL_PRESHUTDOWN, 0, None), (Some(ControlEvent::Preshutdown), NO_ERROR));
        assert_eq!(classify_control(SERVICE_CONTROL_INTERROGATE, 0, None), (None, NO_ERROR));
        assert_eq!(
            classify_control(SERVICE_CONTROL_POWEREVENT, PBT_APMRESUMEAUTOMATIC, None),
            (Some(ControlEvent::Resume), NO_ERROR)
        );
        assert_eq!(
            classify_control(SERVICE_CONTROL_POWEREVENT, PBT_APMSUSPEND, None),
            (Some(ControlEvent::Suspend), NO_ERROR)
        );
        assert_eq!(classify_control(SERVICE_CONTROL_POWEREVENT, 0xA, None), (None, NO_ERROR));
        assert_eq!(
            classify_control(SERVICE_CONTROL_SESSIONCHANGE, 5, Some(2)),
            (Some(ControlEvent::SessionChange { event_type: 5, session_id: 2 }), NO_ERROR)
        );
        assert_eq!(classify_control(0x2 /* PAUSE */, 0, None), (None, ERROR_CALL_NOT_IMPLEMENTED));
        assert_eq!(ACCEPTED, 0x1C1);
    }

    #[test]
    fn only_stop_and_preshutdown_stop_the_service() {
        assert_eq!(ControlEvent::Stop.stop_reason(), Some(StopReason::ServiceStopped));
        assert_eq!(ControlEvent::Preshutdown.stop_reason(), Some(StopReason::SystemShutdown));
        assert_eq!(ControlEvent::Resume.stop_reason(), None);
        assert_eq!(ControlEvent::Suspend.stop_reason(), None);
        assert_eq!(ev(1).stop_reason(), None);
    }

    #[test]
    fn queue_is_fifo_and_starts_one_worker_per_burst() {
        let q = EventQueue::new();
        assert!(q.is_idle());
        assert!(q.push(ev(1)), "the first event of a burst starts a worker");
        assert!(!q.push(ev(2)), "a worker is already responsible");
        assert!(!q.push(ControlEvent::Resume));
        assert!(!q.push(ControlEvent::Stop));
        assert!(!q.is_idle());
        assert_eq!(drained(&q), vec![ev(1), ev(2), ControlEvent::Resume, ControlEvent::Stop]);
        assert!(q.is_idle(), "the worker flag is cleared when the queue runs empty");
        assert!(q.push(ev(3)), "the next burst starts a new worker");
        assert_eq!(drained(&q), vec![ev(3)]);
        assert!(q.is_idle());
    }

    #[test]
    fn event_queued_while_the_worker_finishes_is_not_lost() {
        let q = EventQueue::new();
        assert!(q.push(ev(1)));
        let mut seen = Vec::new();
        q.drain(&mut |e| {
            seen.push(e);
            // The control handler queues more while the worker handles what was the last event:
            // the worker is still responsible, so no second worker is started …
            if e == ev(1) {
                assert!(!q.push(ev(2)));
            } else if e == ev(2) {
                assert!(!q.push(ev(3)));
            }
        });
        // … and this worker handles them, in order, before it exits.
        assert_eq!(seen, vec![ev(1), ev(2), ev(3)]);
        assert!(q.is_idle());
        // After the worker's final empty check (which cleared the flag) the next event must
        // start a new worker rather than wait for the one that is gone.
        assert!(q.push(ev(4)));
        assert_eq!(drained(&q), vec![ev(4)]);
    }

    #[test]
    fn submit_starts_a_worker_only_when_none_is_active() {
        let q = EventQueue::new();
        let mut spawns = 0;
        let mut inline = Vec::new();
        q.submit(
            ev(1),
            || {
                spawns += 1;
                Ok(())
            },
            &mut |e| inline.push(e),
        );
        q.submit(ev(2), || panic!("a worker is already active"), &mut |e| inline.push(e));
        assert_eq!(spawns, 1);
        assert!(inline.is_empty(), "nothing is handled on the control handler's thread");
        assert_eq!(drained(&q), vec![ev(1), ev(2)], "the started worker drains both");
        assert!(q.is_idle());
    }

    #[test]
    fn spawn_failure_drains_on_the_calling_thread() {
        let q = EventQueue::new();
        let mut inline = Vec::new();
        q.submit(ControlEvent::Resume, || Err(std::io::Error::other("no more threads")), &mut |e| inline.push(e));
        assert_eq!(inline, vec![ControlEvent::Resume]);
        assert!(q.is_idle(), "the inline drain clears the worker flag");
        let mut spawned = false;
        q.submit(
            ev(1),
            || {
                spawned = true;
                Ok(())
            },
            &mut |_| {},
        );
        assert!(spawned, "the next event starts a worker again");
    }

    #[test]
    fn concurrent_producers_one_worker_at_a_time_in_order() {
        const PRODUCERS: u32 = 4;
        const PER_PRODUCER: u32 = 2_000;
        let q = EventQueue::new();
        let seen = Mutex::new(Vec::new());
        let busy = AtomicUsize::new(0);
        let workers = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for p in 0..PRODUCERS {
                let (q, seen, busy, workers) = (&q, &seen, &busy, &workers);
                s.spawn(move || {
                    for i in 0..PER_PRODUCER {
                        if q.push(ControlEvent::SessionChange { event_type: p, session_id: i }) {
                            workers.fetch_add(1, Ordering::SeqCst);
                            s.spawn(move || {
                                q.drain(&mut |e| {
                                    assert_eq!(busy.fetch_add(1, Ordering::SeqCst), 0, "two workers at once");
                                    lock(seen).push(e);
                                    busy.fetch_sub(1, Ordering::SeqCst);
                                })
                            });
                        }
                    }
                });
            }
        });
        // Every worker has been joined by the scope: nothing may be left behind.
        assert!(q.is_idle());
        let seen = seen.into_inner().unwrap();
        assert_eq!(seen.len(), (PRODUCERS * PER_PRODUCER) as usize, "every event handled exactly once");
        for p in 0..PRODUCERS {
            let ids: Vec<u32> = seen
                .iter()
                .filter_map(|e| match *e {
                    ControlEvent::SessionChange { event_type, session_id } if event_type == p => Some(session_id),
                    _ => None,
                })
                .collect();
            assert_eq!(ids, (0..PER_PRODUCER).collect::<Vec<_>>(), "producer {p}: arrival order kept");
        }
        assert!(workers.load(Ordering::SeqCst) >= 1);
    }

    #[test]
    fn handler_returns_at_once_and_a_worker_drains_the_event() {
        // Outside the SCM: no status handle (`report` is a no-op) and no parked runtime, so the
        // `scm-event` worker only logs that the session change is ignored. (Never a stop here:
        // that would end the test process.)
        let note = WTSSESSION_NOTIFICATION { cbSize: size_of::<WTSSESSION_NOTIFICATION>() as u32, dwSessionId: 7 };
        // SAFETY: plain call of our own handler with a valid WTSSESSION_NOTIFICATION that outlives it.
        let rc = unsafe {
            control_handler(SERVICE_CONTROL_SESSIONCHANGE, 5, (&raw const note).cast_mut().cast(), null_mut())
        };
        assert_eq!(rc, NO_ERROR);
        // SAFETY: as above, without event data.
        assert_eq!(
            unsafe {
                control_handler(0x2 /* PAUSE */, 0, null_mut(), null_mut())
            },
            ERROR_CALL_NOT_IMPLEMENTED
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !EVENTS.is_idle() {
            assert!(std::time::Instant::now() < deadline, "the scm-event worker never drained the queue");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn failure_text_is_actionable() {
        let t = failure_event_text("could not start", "Cannot create the data directories in C:\\x: denied", 1);
        assert!(t.starts_with(crate::PRODUCT_NAME));
        assert!(t.contains("could not start: Cannot create the data directories"));
        assert!(t.contains("service-specific error 1"));
        assert!(t.contains("selftest"));
        let codes = [EXIT_START_FAILED, EXIT_CRASHED, EXIT_NO_HANDLER];
        assert!(codes.iter().all(|c| *c != 0));
    }

    #[test]
    fn dispatcher_outside_scm_fails_cleanly() {
        // Not started by the SCM: must return ERROR_FAILED_SERVICE_CONTROLLER_CONNECT, not hang.
        assert_eq!(run_dispatcher(None), Err(windows_sys::Win32::Foundation::ERROR_FAILED_SERVICE_CONTROLLER_CONNECT));
    }
}
