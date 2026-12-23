//! Running the few allowlisted external programs with a hard timeout, no window and output
//! capture; process lookup helpers.
//!
//! Design:
//! * the child is started directly (no shell) with `DETACHED_PROCESS`, stdin = NUL and piped
//!   stdout/stderr, and is put into a job object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, so
//!   neither it nor anything it starts can outlive the call. `DETACHED_PROCESS` (no console at
//!   all) rather than `CREATE_NO_WINDOW` (a console without a window): every console a child gets
//!   is a `conhost.exe` process of its own (measured ~1.2-1.4 MB private, ~7.8 MB working set per
//!   child), and the pipes work without a console. The one rule this sets: such a child must not
//!   start a console program of its own without `CREATE_NO_WINDOW` — having no console to share,
//!   that grandchild would get a new console, visible when it runs in a user session. None of the
//!   allowlisted programs (Vigil's own helpers, `tailscale status | up | down`) starts any;
//! * every child process of this crate is created while holding [`SPAWN_LOCK`]: handles are only
//!   ever inheritable while that lock is held (see `session.rs`), so no concurrent spawn can
//!   inherit another child's pipe ends (KB315939);
//! * two short-lived reader threads (small stacks) drain the pipes, keeping at most
//!   [`MAX_CAPTURE_BYTES`] per stream (the rest is read and discarded so the child never blocks);
//! * binary output (the screenshot helper's JPEG, [`run_binary_with_timeout`]) is read instead
//!   straight into one caller-shaped buffer ([`BinaryStdout`]: room in front for a header, a hard
//!   cap, spare capacity behind) without UTF-8 conversion or chunk copies; its stderr stays a
//!   small capped text stream;
//! * the calling thread blocks in `WaitForSingleObject` on the process handle (no polling) and
//!   terminates the whole job when the timeout expires.

use std::io::{ErrorKind, Read};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStderr, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, HANDLE, INVALID_HANDLE_VALUE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    DETACHED_PROCESS, GetCurrentProcessId, GetExitCodeProcess, INFINITE, OpenProcess, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};

use crate::util::win::{OwnedHandle, WinError, from_wide, last_error};
use crate::{log_debug, log_error, log_warn};

/// Crate-wide lock held by every code path that creates a child process (and for as long as any
/// handle of this process is inheritable). `std::process::Command` serialises only its own
/// spawns; without this lock a concurrent spawn with `bInheritHandles = TRUE` could inherit the
/// pipe ends prepared for another child, which then never sees EOF on its output pipes.
///
/// Use [`spawn_lock`] to acquire it (poison-tolerant).
pub(crate) static SPAWN_LOCK: Mutex<()> = Mutex::new(());

/// Acquire [`SPAWN_LOCK`]. A poisoned lock is still usable: it guards no data, only ordering.
pub(crate) fn spawn_lock() -> MutexGuard<'static, ()> {
    SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Maximum number of bytes kept per captured stream (stdout / stderr).
pub const MAX_CAPTURE_BYTES: usize = 1024 * 1024;
/// Maximum number of stderr bytes kept from a child whose stdout is binary
/// ([`run_binary_with_timeout`]): there stderr only carries a short diagnostic report.
pub const MAX_BINARY_STDERR_BYTES: usize = 4096;
/// Stack size of the short-lived pipe reader threads.
const READER_STACK_BYTES: usize = 64 * 1024;
/// Read chunk size of the pipe readers.
const READ_CHUNK_BYTES: usize = 4096;
/// After the main process exited: how long the readers may take to reach EOF before leftover
/// processes of the job (which still hold the pipes) are killed.
const DRAIN_GRACE: Duration = Duration::from_secs(2);
/// After a kill: how long to wait for the process to disappear and the readers to finish.
const KILL_GRACE: Duration = Duration::from_secs(3);
/// Exit code given to processes we terminate.
const KILLED_EXIT_CODE: u32 = 1;
/// How long `terminate_process` waits for the victim to actually disappear.
const TERMINATE_WAIT: Duration = Duration::from_secs(5);

/// Captured result of a child process.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProcessOutput {
    /// Exit code, `None` when killed due to timeout.
    pub exit_code: Option<u32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// How a child's stdout is read as bytes ([`run_binary_with_timeout`]): one buffer shaped for the
/// caller, so the output never has to be moved again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BinaryStdout {
    /// Zero bytes reserved in front of the output (`stdout[..head_room]`), for a header the caller
    /// writes there later without moving the output.
    pub head_room: usize,
    /// Capacity allocated up front for the output itself (a larger output grows the buffer).
    pub initial: usize,
    /// Most output bytes accepted. One byte more and the reader stops: it frees the buffer and
    /// closes its end of the pipe (so the child's next write fails instead of blocking), and the
    /// result is marked [`BinaryOutput::stdout_overflow`].
    pub cap: usize,
    /// Spare capacity guaranteed behind the output once it has been read (for a trailer).
    pub tail_room: usize,
}

/// Result of a child whose stdout was read as bytes ([`run_binary_with_timeout`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BinaryOutput {
    /// Exit code, `None` when killed due to timeout.
    pub exit_code: Option<u32>,
    pub timed_out: bool,
    /// `[head_room zero bytes][stdout]` with at least `tail_room` spare capacity, once stdout was
    /// read to its end within the cap; empty otherwise.
    pub stdout: Vec<u8>,
    /// Stdout was read to its end (EOF) within the cap.
    pub stdout_complete: bool,
    /// Stdout was larger than [`BinaryStdout::cap`] (reading stopped there).
    pub stdout_overflow: bool,
    /// Stderr as lossy UTF-8, at most [`MAX_BINARY_STDERR_BYTES`].
    pub stderr: String,
}

impl ProcessOutput {
    pub fn success(&self) -> bool {
        self.exit_code == Some(0)
    }
    /// stdout + stderr joined, trimmed.
    pub fn combined(&self) -> String {
        let mut s = self.stdout.trim().to_string();
        let e = self.stderr.trim();
        if !e.is_empty() {
            if !s.is_empty() {
                s.push('\n');
            }
            s.push_str(e);
        }
        s
    }
}

/// Run `exe args...` (no shell!) without a console (`DETACHED_PROCESS`), inside a kill-on-close
/// job object, capturing stdout/stderr; kill it after `timeout`.
pub fn run_with_timeout(exe: &Path, args: &[&str], timeout: Duration) -> Result<ProcessOutput, String> {
    run_impl(exe, args, timeout, MAX_CAPTURE_BYTES).map(|(out, _pid)| out)
}

/// [`run_with_timeout`] keeping up to `max_capture_bytes` per stream instead of
/// [`MAX_CAPTURE_BYTES`] (for the rare caller that must accept a larger, still bounded, output).
pub fn run_with_timeout_capped(
    exe: &Path,
    args: &[&str],
    timeout: Duration,
    max_capture_bytes: usize,
) -> Result<ProcessOutput, String> {
    run_impl(exe, args, timeout, max_capture_bytes).map(|(out, _pid)| out)
}

/// [`run_with_timeout_capped`] that also reports the child's PID (used by tests).
fn run_impl(exe: &Path, args: &[&str], timeout: Duration, cap: usize) -> Result<(ProcessOutput, u32), String> {
    let mut child = JobChild::start(exe, args)?;
    let readers = child.start_readers(|out, err| OutputReaders::start_capped(out, err, cap))?;
    let result = supervise(child.handle(), child.job.as_ref(), readers, timeout);
    child.finish(result.as_ref().ok().map(|o| (o.exit_code, o.timed_out)), timeout);
    result.map(|out| (out, child.pid))
}

/// Run `exe args...` like [`run_with_timeout`], but read its stdout as bytes into one buffer
/// shaped by `stdout` (no UTF-8 conversion, no chunk copies, a hard size cap); stderr is kept as
/// text up to [`MAX_BINARY_STDERR_BYTES`]. Used for the screenshot helper's JPEG.
pub fn run_binary_with_timeout(
    exe: &Path,
    args: &[&str],
    timeout: Duration,
    stdout: BinaryStdout,
) -> Result<BinaryOutput, String> {
    let mut child = JobChild::start(exe, args)?;
    let readers =
        child.start_readers(|out, err| OutputReaders::start_binary(out, err, stdout, MAX_BINARY_STDERR_BYTES))?;
    let result = supervise_binary(child.handle(), child.job.as_ref(), readers, timeout);
    child.finish(result.as_ref().ok().map(|o| (o.exit_code, o.timed_out)), timeout);
    result
}

/// A child started by [`JobChild::start`]: piped, hidden, in a kill-on-close job when possible.
struct JobChild {
    child: Child,
    pid: u32,
    /// `None` when no job could be created or joined: a timeout then terminates the process only.
    job: Option<Job>,
    name: String,
}

impl JobChild {
    /// Create a kill-on-close job, start `exe args...` with [`spawn_piped`] and put it into the job.
    fn start(exe: &Path, args: &[&str]) -> Result<Self, String> {
        let name = display_name(exe);
        // Create the job first: if that fails we have not started anything yet.
        let mut job = match Job::new() {
            Ok(j) => Some(j),
            Err(e) => {
                log_warn!("process: no job object for {name} ({e}); falling back to TerminateProcess");
                None
            }
        };
        let child = spawn_piped(exe, args).map_err(|e| spawn_error_text(&name, &e))?;
        let pid = child.id();
        if let Some(j) = &job
            && let Err(e) = j.assign(child.as_raw_handle() as HANDLE)
        {
            log_warn!("process: cannot put {name} (pid {pid}) into a job ({e}); falling back to TerminateProcess");
            job = None;
        }
        Ok(Self { child, pid, job, name })
    }

    fn handle(&self) -> HANDLE {
        self.child.as_raw_handle() as HANDLE
    }

    /// Hand the child's pipes to `start`; when that fails the child is killed and reaped.
    fn start_readers(
        &mut self,
        start: impl FnOnce(Option<ChildStdout>, Option<ChildStderr>) -> Result<OutputReaders, String>,
    ) -> Result<OutputReaders, String> {
        match start(self.child.stdout.take(), self.child.stderr.take()) {
            Ok(r) => Ok(r),
            Err(e) => {
                kill(self.handle(), self.job.as_ref());
                let _ = self.child.wait();
                Err(e)
            }
        }
    }

    /// Reap the child (it has exited or was killed by now; this only closes bookkeeping) and log
    /// how it ended (`outcome` = exit code and timed out, when it was supervised successfully).
    fn finish(&mut self, outcome: Option<(Option<u32>, bool)>, timeout: Duration) {
        let _ = self.child.try_wait();
        let (name, pid) = (&self.name, self.pid);
        match outcome {
            Some((_, true)) => log_warn!("process: {name} (pid {pid}) killed after {} ms timeout", timeout.as_millis()),
            Some((code, false)) => log_debug!("process: {name} (pid {pid}) exited with {code:?}"),
            None => {}
        }
    }
}

/// Start `exe args...` without a console (stdin = NUL, stdout/stderr piped) while holding
/// [`SPAWN_LOCK`]. `DETACHED_PROCESS`, not `CREATE_NO_WINDOW`: no `conhost.exe` is created for the
/// child (see the module notes). std creates the child's pipe ends inheritable and closes them
/// before `spawn` returns, i.e. inside the lock. (Not created suspended: std exposes the main
/// thread handle only since Rust 1.100, above this crate's MSRV; the job is assigned right after
/// `spawn` returns.)
fn spawn_piped(exe: &Path, args: &[&str]) -> std::io::Result<Child> {
    let mut cmd = Command::new(exe);
    cmd.args(args).creation_flags(DETACHED_PROCESS).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let _spawn = spawn_lock();
    cmd.spawn()
}

/// PIDs of running processes whose image name equals `name` (case-insensitive, e.g. `tailscaled.exe`).
pub fn find_processes(name: &str) -> Vec<u32> {
    let wanted = name.trim();
    if wanted.is_empty() {
        return Vec::new();
    }
    // SAFETY: plain snapshot call; the handle is owned below.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap.is_null() || snap == INVALID_HANDLE_VALUE {
        log_warn!("process: {}", WinError::last("CreateToolhelp32Snapshot"));
        return Vec::new();
    }
    let snap = OwnedHandle(snap);
    let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut pids = Vec::new();
    // SAFETY: valid snapshot handle; `entry.dwSize` is initialised as required.
    let mut ok = unsafe { Process32FirstW(snap.raw(), &mut entry) } != 0;
    while ok {
        if image_name_matches(&from_wide(&entry.szExeFile), wanted) {
            pids.push(entry.th32ProcessID);
        }
        // SAFETY: as above.
        ok = unsafe { Process32NextW(snap.raw(), &mut entry) } != 0;
    }
    pids
}

/// `(pid, parent pid)` of every running process.
fn process_parents() -> Vec<(u32, u32)> {
    // SAFETY: plain snapshot call; the handle is owned below.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap.is_null() || snap == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let snap = OwnedHandle(snap);
    let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut out = Vec::new();
    // SAFETY: valid snapshot handle; `entry.dwSize` is initialised as required.
    let mut ok = unsafe { Process32FirstW(snap.raw(), &mut entry) } != 0;
    while ok {
        out.push((entry.th32ProcessID, entry.th32ParentProcessID));
        // SAFETY: as above.
        ok = unsafe { Process32NextW(snap.raw(), &mut entry) } != 0;
    }
    out
}

/// The chain `pid`, its parent, the parent's parent, ... from a `(pid, parent)` table (stops at
/// a missing parent or a cycle created by PID reuse).
fn ancestry(pid: u32, table: &[(u32, u32)]) -> Vec<u32> {
    let mut chain = vec![pid];
    let mut cur = pid;
    while let Some(&(_, parent)) = table.iter().find(|(p, _)| *p == cur) {
        if parent == 0 || chain.contains(&parent) || !table.iter().any(|(p, _)| *p == parent) {
            break;
        }
        chain.push(parent);
        cur = parent;
    }
    chain
}

/// This process and the processes that started it (parent, grandparent, ...).
pub fn self_and_ancestors() -> Vec<u32> {
    ancestry(current_pid(), &process_parents())
}

/// Terminate a process by PID.
pub fn terminate_process(pid: u32) -> Result<(), String> {
    if let Some(reason) = refuse_to_terminate(pid, current_pid()) {
        return Err(reason);
    }
    // Prefer SYNCHRONIZE too so we can wait for the process to really go away.
    // SAFETY: plain OpenProcess calls; handles are owned below.
    let mut raw = unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid) };
    let mut can_wait = true;
    if raw.is_null() && last_error() == ERROR_ACCESS_DENIED {
        raw = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
        can_wait = false;
    }
    if raw.is_null() {
        return Err(format!("Cannot open process {pid}: {}", WinError::last("OpenProcess")));
    }
    let h = OwnedHandle(raw);
    // SAFETY: valid handle with PROCESS_TERMINATE.
    if unsafe { TerminateProcess(h.raw(), KILLED_EXIT_CODE) } == 0 {
        let e = WinError::last("TerminateProcess");
        // A process that is already exiting reports ACCESS_DENIED; treat "already gone" as success.
        if can_wait && wait_handle(h.raw(), Duration::ZERO) == WaitOutcome::Signaled {
            return Ok(());
        }
        return Err(format!("Cannot terminate process {pid}: {e}"));
    }
    if can_wait && wait_handle(h.raw(), TERMINATE_WAIT) != WaitOutcome::Signaled {
        log_warn!("process: pid {pid} still running {} s after TerminateProcess", TERMINATE_WAIT.as_secs());
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Shared building blocks (also used by `session::run_as_session_user` / the lock helper).
// ---------------------------------------------------------------------------------------------

/// A job object that kills every process in it when the handle is closed (dropped).
#[derive(Debug)]
pub(crate) struct Job(OwnedHandle);

impl Job {
    /// Anonymous job with `KILL_ON_JOB_CLOSE | DIE_ON_UNHANDLED_EXCEPTION` (no WER dialog can keep
    /// a crashed child alive in session 0).
    pub(crate) fn new() -> Result<Self, WinError> {
        // SAFETY: anonymous job with default security.
        let h = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if h.is_null() {
            return Err(WinError::last("CreateJobObjectW"));
        }
        let job = Job(OwnedHandle(h));
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        // SAFETY: `info` is a properly sized JOBOBJECT_EXTENDED_LIMIT_INFORMATION.
        let ok = unsafe {
            SetInformationJobObject(
                job.0.raw(),
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(WinError::last("SetInformationJobObject"));
        }
        Ok(job)
    }

    pub(crate) fn assign(&self, process: HANDLE) -> Result<(), WinError> {
        // SAFETY: both handles are valid for the duration of the call.
        if unsafe { AssignProcessToJobObject(self.0.raw(), process) } == 0 {
            return Err(WinError::last("AssignProcessToJobObject"));
        }
        Ok(())
    }

    /// Kill every process in the job. Returns false if the call failed.
    pub(crate) fn terminate(&self) -> bool {
        // SAFETY: valid job handle.
        unsafe { TerminateJobObject(self.0.raw(), KILLED_EXIT_CODE) != 0 }
    }
}

/// Background readers draining a child's stdout/stderr into capped buffers.
pub(crate) struct OutputReaders {
    stdout: Arc<Mutex<Vec<u8>>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    /// Binary stdout mode ([`OutputReaders::start_binary`]): what the stdout reader delivered.
    binary: Arc<Mutex<BinarySlot>>,
    done: mpsc::Receiver<()>,
    pending: usize,
}

/// What a binary stdout reader delivered (filled once, when it has finished reading).
#[derive(Debug, Default)]
struct BinarySlot {
    buf: Vec<u8>,
    complete: bool,
    overflow: bool,
}

impl OutputReaders {
    /// Start one reader thread per present stream, keeping at most [`MAX_CAPTURE_BYTES`] each.
    /// With `None` for both this is a no-op set.
    pub(crate) fn start<O, E>(stdout: Option<O>, stderr: Option<E>) -> Result<Self, String>
    where
        O: Read + Send + 'static,
        E: Read + Send + 'static,
    {
        Self::start_capped(stdout, stderr, MAX_CAPTURE_BYTES)
    }

    /// [`OutputReaders::start`] keeping at most `cap` bytes per stream.
    pub(crate) fn start_capped<O, E>(stdout: Option<O>, stderr: Option<E>, cap: usize) -> Result<Self, String>
    where
        O: Read + Send + 'static,
        E: Read + Send + 'static,
    {
        let (tx, mut me) = Self::empty();
        if let Some(r) = stdout {
            spawn_reader("proc-stdout", r, me.stdout.clone(), tx.clone(), cap)?;
            me.pending += 1;
        }
        if let Some(r) = stderr {
            spawn_reader("proc-stderr", r, me.stderr.clone(), tx, cap)?;
            me.pending += 1;
        }
        Ok(me)
    }

    /// Binary mode: read `stdout` as bytes into one buffer shaped by `spec` (see [`read_binary`]),
    /// `stderr` as text keeping at most `stderr_cap` bytes. Collect with
    /// [`OutputReaders::take_binary`].
    pub(crate) fn start_binary<O, E>(
        stdout: Option<O>,
        stderr: Option<E>,
        spec: BinaryStdout,
        stderr_cap: usize,
    ) -> Result<Self, String>
    where
        O: Read + Send + 'static,
        E: Read + Send + 'static,
    {
        let (tx, mut me) = Self::empty();
        if let Some(r) = stdout {
            spawn_binary_reader(r, me.binary.clone(), tx.clone(), spec)?;
            me.pending += 1;
        }
        if let Some(r) = stderr {
            spawn_reader("proc-stderr", r, me.stderr.clone(), tx, stderr_cap)?;
            me.pending += 1;
        }
        Ok(me)
    }

    /// No streams to read (process started without captured output).
    pub(crate) fn none() -> Self {
        Self::empty().1
    }

    /// A set without readers, plus the sender the reader threads report completion on.
    fn empty() -> (mpsc::Sender<()>, Self) {
        let (tx, rx) = mpsc::channel();
        (tx, Self { stdout: Arc::default(), stderr: Arc::default(), binary: Arc::default(), done: rx, pending: 0 })
    }

    /// Wait until every reader reached EOF, at most `timeout`. Returns true when all finished.
    pub(crate) fn wait(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while self.pending > 0 {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            match self.done.recv_timeout(deadline - now) {
                Ok(()) => self.pending -= 1,
                Err(RecvTimeoutError::Timeout) => return false,
                // Every sender is gone: all reader threads have ended.
                Err(RecvTimeoutError::Disconnected) => self.pending = 0,
            }
        }
        true
    }

    /// Take what has been captured so far (lossy UTF-8).
    pub(crate) fn take(&self) -> (String, String) {
        (take_lossy(&self.stdout), take_lossy(&self.stderr))
    }

    /// Binary mode: the stdout buffer (empty unless it was read completely within its cap) and
    /// the stderr text, as a [`BinaryOutput`] with the given exit status.
    pub(crate) fn take_binary(&self, exit_code: Option<u32>, timed_out: bool) -> BinaryOutput {
        let slot = std::mem::take(&mut *self.binary.lock().unwrap_or_else(|e| e.into_inner()));
        BinaryOutput {
            exit_code,
            timed_out,
            stdout: slot.buf,
            stdout_complete: slot.complete,
            stdout_overflow: slot.overflow,
            stderr: take_lossy(&self.stderr),
        }
    }
}

fn take_lossy(buf: &Mutex<Vec<u8>>) -> String {
    let bytes = std::mem::take(&mut *buf.lock().unwrap_or_else(|e| e.into_inner()));
    String::from_utf8_lossy(&bytes).into_owned()
}

fn spawn_reader<R: Read + Send + 'static>(
    name: &str,
    mut reader: R,
    buf: Arc<Mutex<Vec<u8>>>,
    done: mpsc::Sender<()>,
    cap: usize,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name(name.to_string())
        .stack_size(READER_STACK_BYTES)
        .spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drain_capped(&mut reader, &buf, cap)));
            if r.is_err() {
                crate::log_error!("process: output reader thread panicked");
            }
            let _ = done.send(());
        })
        .map(|_| ())
        .map_err(|e| format!("Cannot start an output reader thread: {e}"))
}

/// Reader thread of a binary stdout: runs [`read_binary`] and stores the outcome in `slot` once
/// it is complete, so [`OutputReaders::take_binary`] never waits for a reader still at work (it
/// then finds an empty, incomplete slot).
fn spawn_binary_reader<R: Read + Send + 'static>(
    reader: R,
    slot: Arc<Mutex<BinarySlot>>,
    done: mpsc::Sender<()>,
    spec: BinaryStdout,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name("proc-stdout".to_string())
        .stack_size(READER_STACK_BYTES)
        .spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read_binary(reader, spec)));
            {
                let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
                match r {
                    Ok(BinaryRead::Complete(buf)) => {
                        slot.buf = buf;
                        slot.complete = true;
                    }
                    Ok(BinaryRead::Overflow) => slot.overflow = true,
                    Ok(BinaryRead::Failed(e)) => log_warn!("process: reading a child's output failed: {e}"),
                    Err(_) => log_error!("process: output reader thread panicked"),
                }
            }
            let _ = done.send(());
        })
        .map(|_| ())
        .map_err(|e| format!("Cannot start an output reader thread: {e}"))
}

/// Outcome of [`read_binary`].
#[derive(Debug)]
enum BinaryRead {
    /// Read to EOF: `[head_room zero bytes][output]` with at least `tail_room` spare capacity.
    Complete(Vec<u8>),
    /// More than `cap` bytes: reading stopped, the buffer is already freed and the reader closed.
    Overflow,
    /// A read error other than the end of the pipe (the output is incomplete).
    Failed(std::io::Error),
}

/// Read `reader` to EOF into one buffer: `spec.head_room` zero bytes, then the output, then at
/// least `spec.tail_room` spare capacity. The buffer is allocated once with room for
/// `spec.initial` output bytes; `read_to_end` reads straight into its spare capacity (no
/// intermediate chunk, no UTF-8 conversion) and grows it by doubling only for a larger output.
/// `take(cap + 1)`: one byte more than allowed tells "over the cap" from "exactly the cap"
/// without reading anything beyond it. On overflow the buffer is dropped at once and `reader` is
/// closed, so the writer's next write fails instead of blocking on a full pipe. std reports the
/// end of a pipe (`ERROR_BROKEN_PIPE` once the writer has closed it) as EOF.
fn read_binary<R: Read>(reader: R, spec: BinaryStdout) -> BinaryRead {
    let mut buf = Vec::with_capacity(spec.head_room + spec.initial + spec.tail_room);
    buf.resize(spec.head_room, 0);
    let mut limited = reader.take((spec.cap as u64).saturating_add(1));
    if let Err(e) = limited.read_to_end(&mut buf) {
        return BinaryRead::Failed(e);
    }
    if buf.len() - spec.head_room > spec.cap {
        return BinaryRead::Overflow;
    }
    // No-op unless the output ended exactly at the end of the capacity.
    buf.reserve_exact(spec.tail_room);
    BinaryRead::Complete(buf)
}

/// Read `r` to EOF, appending at most `cap` bytes in total to `buf` (the rest is discarded so the
/// writer never blocks on a full pipe). Read errors (e.g. broken pipe) end the stream.
fn drain_capped<R: Read>(r: &mut R, buf: &Mutex<Vec<u8>>, cap: usize) {
    let mut chunk = [0u8; READ_CHUNK_BYTES];
    loop {
        match r.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let mut b = buf.lock().unwrap_or_else(|e| e.into_inner());
                let room = cap.saturating_sub(b.len());
                if room > 0 {
                    b.extend_from_slice(&chunk[..n.min(room)]);
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WaitOutcome {
    Signaled,
    TimedOut,
    Failed(u32),
}

/// `WaitForSingleObject` with a `Duration` (saturating, never INFINITE).
pub(crate) fn wait_handle(h: HANDLE, timeout: Duration) -> WaitOutcome {
    // SAFETY: caller passes a valid waitable handle.
    match unsafe { WaitForSingleObject(h, timeout_ms(timeout)) } {
        WAIT_OBJECT_0 => WaitOutcome::Signaled,
        WAIT_TIMEOUT => WaitOutcome::TimedOut,
        WAIT_FAILED => WaitOutcome::Failed(last_error()),
        other => WaitOutcome::Failed(other),
    }
}

/// Milliseconds for a wait call: saturates below `INFINITE`.
fn timeout_ms(d: Duration) -> u32 {
    d.as_millis().min(u128::from(INFINITE - 1)) as u32
}

/// Exit code of an exited process.
pub(crate) fn exit_code_of(process: HANDLE) -> Option<u32> {
    let mut code = 0u32;
    // SAFETY: valid process handle, valid out pointer.
    if unsafe { GetExitCodeProcess(process, &mut code) } == 0 { None } else { Some(code) }
}

/// Kill the whole job (preferred) or just the process.
pub(crate) fn kill(process: HANDLE, job: Option<&Job>) {
    if let Some(j) = job
        && j.terminate()
    {
        return;
    }
    // SAFETY: valid process handle with PROCESS_TERMINATE (we created it).
    unsafe {
        TerminateProcess(process, KILLED_EXIT_CODE);
    }
}

/// Wait for `process` up to `timeout`, kill it (and its job) on timeout, then collect output.
pub(crate) fn supervise(
    process: HANDLE,
    job: Option<&Job>,
    mut readers: OutputReaders,
    timeout: Duration,
) -> Result<ProcessOutput, String> {
    let (exit_code, timed_out) = wait_and_drain(process, job, &mut readers, timeout)?;
    let (stdout, stderr) = readers.take();
    Ok(ProcessOutput { exit_code, stdout, stderr, timed_out })
}

/// [`supervise`] for readers started with [`OutputReaders::start_binary`].
pub(crate) fn supervise_binary(
    process: HANDLE,
    job: Option<&Job>,
    mut readers: OutputReaders,
    timeout: Duration,
) -> Result<BinaryOutput, String> {
    let (exit_code, timed_out) = wait_and_drain(process, job, &mut readers, timeout)?;
    Ok(readers.take_binary(exit_code, timed_out))
}

/// The waiting part of [`supervise`]: wait for `process` up to `timeout` (kill it and its job on
/// timeout), then give the readers time to reach EOF. Returns the exit code and whether the
/// process was killed for taking too long.
fn wait_and_drain(
    process: HANDLE,
    job: Option<&Job>,
    readers: &mut OutputReaders,
    timeout: Duration,
) -> Result<(Option<u32>, bool), String> {
    let (exit_code, timed_out) = match wait_handle(process, timeout) {
        WaitOutcome::Signaled => (exit_code_of(process), false),
        WaitOutcome::TimedOut => {
            kill(process, job);
            let _ = wait_handle(process, KILL_GRACE);
            (None, true)
        }
        WaitOutcome::Failed(code) => {
            kill(process, job);
            let _ = readers.wait(KILL_GRACE);
            return Err(format!("Waiting for the process failed: {}", WinError::new(code, "WaitForSingleObject")));
        }
    };
    if !readers.wait(if timed_out { KILL_GRACE } else { DRAIN_GRACE }) {
        // Something that inherited the pipes (a grandchild) is still alive: kill the rest of the job.
        if let Some(j) = job {
            j.terminate();
        }
        if !readers.wait(KILL_GRACE) {
            log_warn!("process: output pipes still open after the process ended; returning partial output");
        }
    }
    Ok((exit_code, timed_out))
}

fn current_pid() -> u32 {
    // SAFETY: trivial call.
    unsafe { GetCurrentProcessId() }
}

/// Safety net for `terminate_process`: never kill the idle/system process or ourselves.
fn refuse_to_terminate(pid: u32, own_pid: u32) -> Option<String> {
    match pid {
        0 | 4 => Some(format!("Refusing to terminate system process {pid}.")),
        p if p == own_pid => Some("Refusing to terminate the Vigil service itself.".to_string()),
        _ => None,
    }
}

/// Case-insensitive image name comparison (`Tailscaled.EXE` == `tailscaled.exe`).
fn image_name_matches(image: &str, wanted: &str) -> bool {
    image.eq_ignore_ascii_case(wanted) || (!image.is_ascii() && image.to_lowercase() == wanted.to_lowercase())
}

/// File name of `exe` for messages (`tailscale.exe`), falling back to the full path.
fn display_name(exe: &Path) -> String {
    exe.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| exe.display().to_string())
}

fn spawn_error_text(name: &str, e: &std::io::Error) -> String {
    match e.kind() {
        ErrorKind::NotFound => format!("Cannot start {name}: the program was not found."),
        ErrorKind::PermissionDenied => format!("Cannot start {name}: access denied."),
        _ => format!("Cannot start {name}: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::path::PathBuf;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    #[test]
    fn ancestry_chain() {
        let table = [(10, 4), (20, 10), (30, 20), (40, 99), (50, 50)];
        assert_eq!(ancestry(30, &table), vec![30, 20, 10]);
        assert_eq!(ancestry(40, &table), vec![40], "parent already gone");
        assert_eq!(ancestry(50, &table), vec![50], "cycle");
        assert_eq!(ancestry(7, &table), vec![7]);
        let me = self_and_ancestors();
        assert_eq!(me[0], std::process::id());
        assert!(me.len() >= 2, "the test runner has a parent: {me:?}");
    }

    fn system32(exe: &str) -> PathBuf {
        let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        root.join("System32").join(exe)
    }

    /// A long-running hidden child (spawned under the spawn lock like production spawns).
    fn spawn_quiet_ping() -> Child {
        let _spawn = spawn_lock();
        Command::new(system32("PING.EXE"))
            .args(["-n", "30", "127.0.0.1"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    #[test]
    fn combined_and_success() {
        let o = ProcessOutput { exit_code: Some(0), stdout: " out \n".into(), stderr: "".into(), timed_out: false };
        assert!(o.success());
        assert_eq!(o.combined(), "out");
        let o = ProcessOutput { exit_code: None, stdout: "a".into(), stderr: " b ".into(), timed_out: true };
        assert!(!o.success());
        assert_eq!(o.combined(), "a\nb");
    }

    #[test]
    fn drain_respects_cap_and_reads_to_end() {
        let data = vec![b'x'; 10_000];
        let mut cur = Cursor::new(data);
        let buf = Mutex::new(Vec::new());
        drain_capped(&mut cur, &buf, 5000);
        assert_eq!(buf.lock().unwrap().len(), 5000);
        // The whole input was consumed (writer would never block).
        assert_eq!(cur.position(), 10_000);

        let mut small = Cursor::new(b"hello".to_vec());
        let buf = Mutex::new(Vec::new());
        drain_capped(&mut small, &buf, MAX_CAPTURE_BYTES);
        assert_eq!(&*buf.lock().unwrap(), b"hello");
    }

    const SPEC: BinaryStdout = BinaryStdout { head_room: 16, initial: 8, cap: 1000, tail_room: 4 };

    #[test]
    fn binary_reader_keeps_every_byte() {
        // Not UTF-8 at all: every byte value, a lone 0xFF, CR/LF that must not be translated.
        let mut data: Vec<u8> = (0..=255u8).cycle().take(900).collect();
        data.extend_from_slice(&[0xFF, 0xD9, b'\r', b'\n', 0x00]);
        let BinaryRead::Complete(buf) = read_binary(Cursor::new(data.clone()), SPEC) else { panic!("not complete") };
        assert_eq!(&buf[..16], &[0u8; 16], "head room is zero-filled");
        assert_eq!(&buf[16..], &data[..]);
        assert!(buf.capacity() - buf.len() >= SPEC.tail_room);
        // Empty output: just the head room.
        let BinaryRead::Complete(buf) = read_binary(Cursor::new(Vec::new()), SPEC) else { panic!("not complete") };
        assert_eq!(buf, vec![0u8; 16]);
        assert!(buf.capacity() >= 16 + SPEC.tail_room);
    }

    #[test]
    fn binary_reader_enforces_the_cap() {
        // Exactly the cap is fine ...
        let BinaryRead::Complete(buf) = read_binary(Cursor::new(vec![7u8; 1000]), SPEC) else { panic!("cap") };
        assert_eq!(buf.len(), 16 + 1000);
        assert!(buf.capacity() - buf.len() >= SPEC.tail_room);
        // ... one byte more is an overflow, and nothing beyond cap + 1 is read.
        let mut cur = Cursor::new(vec![7u8; 5000]);
        assert!(matches!(read_binary(&mut cur, SPEC), BinaryRead::Overflow));
        assert_eq!(cur.position(), 1001);
        // A read error is reported, not taken for the end of the output.
        struct Failing;
        impl Read for Failing {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("boom"))
            }
        }
        assert!(matches!(read_binary(Failing, SPEC), BinaryRead::Failed(_)));
    }

    #[test]
    fn binary_readers_over_a_pipe() {
        // The production shape: a pipe written by another party, a large binary output, a
        // capped text stderr.
        let spec = BinaryStdout { head_room: 4096, initial: 1024, cap: 1 << 20, tail_room: 64 };
        let data: Vec<u8> = (0..300_000u32).map(|i| (i % 253) as u8 ^ 0x80).collect();
        let (out_r, mut out_w) = std::io::pipe().unwrap();
        let (err_r, mut err_w) = std::io::pipe().unwrap();
        let mut readers = OutputReaders::start_binary(Some(out_r), Some(err_r), spec, 10).unwrap();
        let expected = data.clone();
        let writer = std::thread::spawn(move || {
            use std::io::Write;
            out_w.write_all(&data).unwrap();
            err_w.write_all(b"0123456789 and more").unwrap();
        });
        writer.join().unwrap();
        assert!(readers.wait(Duration::from_secs(10)), "readers reach EOF once the writers are gone");
        let out = readers.take_binary(Some(0), false);
        assert!(out.stdout_complete && !out.stdout_overflow);
        assert_eq!(&out.stdout[4096..], &expected[..]);
        assert!(out.stdout.capacity() - out.stdout.len() >= 64);
        assert_eq!(out.stderr, "0123456789", "stderr keeps only its cap");

        // Over the cap: reading stops, the read end is closed (the writer's next write fails
        // instead of blocking forever), nothing is kept.
        let small = BinaryStdout { cap: 1000, ..spec };
        let (out_r, mut out_w) = std::io::pipe().unwrap();
        let mut readers = OutputReaders::start_binary(Some(out_r), None::<std::io::PipeReader>, small, 10).unwrap();
        let writer = std::thread::spawn(move || {
            use std::io::Write;
            let chunk = [1u8; 4096];
            (0..1000).map(|_| out_w.write_all(&chunk)).find_map(Result::err)
        });
        assert!(readers.wait(Duration::from_secs(10)));
        assert!(writer.join().unwrap().is_some(), "the writer sees a broken pipe");
        let out = readers.take_binary(Some(8), false);
        assert!(out.stdout_overflow && !out.stdout_complete);
        assert!(out.stdout.is_empty() && out.stdout.capacity() == 0, "the buffer is freed");
    }

    #[test]
    fn run_binary_captures_a_real_child() {
        let spec = BinaryStdout { head_room: 128, initial: 16, cap: 4096, tail_room: 8 };
        let out = run_binary_with_timeout(&system32("hostname.exe"), &[], Duration::from_secs(10), spec).unwrap();
        assert_eq!(out.exit_code, Some(0), "{out:?}");
        assert!(out.stdout_complete && !out.timed_out && !out.stdout_overflow);
        assert_eq!(&out.stdout[..128], &[0u8; 128][..]);
        let host = String::from_utf8_lossy(&out.stdout[128..]).trim().to_string();
        let expected = std::env::var("COMPUTERNAME").unwrap_or_default();
        if !expected.is_empty() {
            assert!(host.eq_ignore_ascii_case(&expected), "{host} vs {expected}");
        }
        // Over the cap, with a timeout that does not trigger.
        let tiny = BinaryStdout { cap: 2, ..spec };
        let out = run_binary_with_timeout(&system32("hostname.exe"), &[], Duration::from_secs(10), tiny).unwrap();
        assert!(out.stdout_overflow && out.stdout.is_empty(), "{out:?}");
        // A timeout kills the child; whatever it wrote is not reported as complete output.
        let started = Instant::now();
        let out =
            run_binary_with_timeout(&system32("PING.EXE"), &["-n", "30", "127.0.0.1"], Duration::from_secs(1), spec)
                .unwrap();
        assert!(out.timed_out && out.exit_code.is_none());
        assert!(started.elapsed() < Duration::from_secs(6), "{:?}", started.elapsed());
        let e =
            run_binary_with_timeout(Path::new(r"C:\definitely\not\here\nope.exe"), &[], Duration::from_secs(1), spec)
                .unwrap_err();
        assert!(e.contains("not found"), "{e}");
    }

    #[test]
    fn children_get_no_console() {
        // DETACHED_PROCESS: no console, so no conhost.exe per helper (with CREATE_NO_WINDOW the
        // child starts one, a child process of its own). The pipes work without a console (see
        // run_binary_captures_a_real_child).
        let mut child = spawn_piped(&system32("PING.EXE"), &["-n", "3", "127.0.0.1"]).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let conhosts = find_processes("conhost.exe");
        let own_console: Vec<u32> = process_parents()
            .into_iter()
            .filter(|&(pid, parent)| parent == child.id() && conhosts.contains(&pid))
            .map(|(pid, _)| pid)
            .collect();
        let _ = child.kill();
        let _ = child.wait();
        assert!(own_console.is_empty(), "conhost.exe started for the child: {own_console:?}");
    }

    #[test]
    fn timeout_conversion() {
        assert_eq!(timeout_ms(Duration::from_millis(1500)), 1500);
        assert_eq!(timeout_ms(Duration::ZERO), 0);
        assert_eq!(timeout_ms(Duration::from_secs(u64::MAX)), INFINITE - 1);
    }

    #[test]
    fn name_matching() {
        assert!(image_name_matches("tailscaled.exe", "TailScaleD.EXE"));
        assert!(image_name_matches("ÄPFEL.exe", "äpfel.EXE"));
        assert!(!image_name_matches("tailscale.exe", "tailscaled.exe"));
    }

    #[test]
    fn refuses_dangerous_pids() {
        assert!(refuse_to_terminate(0, 100).is_some());
        assert!(refuse_to_terminate(4, 100).is_some());
        assert!(refuse_to_terminate(100, 100).is_some());
        assert!(refuse_to_terminate(1234, 100).is_none());
        assert!(terminate_process(current_pid()).is_err());
    }

    #[test]
    fn runs_hostname_and_captures_output() {
        let out = run_with_timeout(&system32("hostname.exe"), &[], Duration::from_secs(10)).unwrap();
        assert!(!out.timed_out);
        assert_eq!(out.exit_code, Some(0));
        assert!(out.success());
        let host = out.stdout.trim();
        assert!(!host.is_empty());
        let expected = std::env::var("COMPUTERNAME").unwrap_or_default();
        if !expected.is_empty() {
            assert!(host.eq_ignore_ascii_case(&expected), "{host} vs {expected}");
        }
    }

    #[test]
    fn nonzero_exit_code_and_stderr() {
        // `hostname.exe /?`-style errors: an invalid switch prints to stderr and exits non-zero.
        let out = run_with_timeout(&system32("hostname.exe"), &["-z", "bogus"], Duration::from_secs(10)).unwrap();
        assert!(!out.timed_out);
        assert_ne!(out.exit_code, Some(0));
        assert!(out.exit_code.is_some());
    }

    #[test]
    fn timeout_kills_child_quickly() {
        let ping = system32("PING.EXE");
        let started = Instant::now();
        let (out, pid) =
            run_impl(&ping, &["-n", "30", "127.0.0.1"], Duration::from_secs(1), MAX_CAPTURE_BYTES).unwrap();
        let elapsed = started.elapsed();
        assert!(out.timed_out);
        assert_eq!(out.exit_code, None);
        assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
        // Output produced before the kill is still captured.
        assert!(out.stdout.contains("127.0.0.1"), "{:?}", out.stdout);
        // No leftover ping.exe with our child's pid.
        assert!(!find_processes("ping.exe").contains(&pid), "ping.exe {pid} still running");
    }

    #[test]
    fn capped_capture_keeps_only_the_cap() {
        let out = run_with_timeout_capped(&system32("hostname.exe"), &[], Duration::from_secs(10), 3).unwrap();
        assert!(out.success(), "{out:?}");
        assert_eq!(out.stdout.len(), 3, "{out:?}");
        let full = run_with_timeout(&system32("hostname.exe"), &[], Duration::from_secs(10)).unwrap();
        assert!(full.stdout.starts_with(&out.stdout), "{full:?} vs {out:?}");
    }

    #[test]
    fn run_with_timeout_waits_for_the_spawn_lock() {
        // While another spawn (or an inheritable-handle window in session.rs) holds the lock, no
        // child may be created: it could inherit handles meant for someone else.
        let guard = spawn_lock();
        let (tx, rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let r = run_with_timeout(&system32("hostname.exe"), &[], Duration::from_secs(10));
            let _ = tx.send(Instant::now());
            r
        });
        assert!(rx.recv_timeout(Duration::from_millis(400)).is_err(), "child started while the lock was held");
        let released = Instant::now();
        drop(guard);
        let finished = rx.recv_timeout(Duration::from_secs(10)).expect("child never started");
        assert!(finished >= released);
        assert!(worker.join().unwrap().unwrap().success());
    }

    #[test]
    fn missing_exe_is_an_error() {
        let e =
            run_with_timeout(Path::new(r"C:\definitely\not\here\nope.exe"), &[], Duration::from_secs(1)).unwrap_err();
        assert!(e.contains("nope.exe"), "{e}");
        assert!(e.contains("not found"), "{e}");
    }

    #[test]
    fn finds_explorer_and_self() {
        assert!(!find_processes("explorer.exe").is_empty());
        assert!(find_processes("EXPLORER.EXE").len() == find_processes("explorer.exe").len());
        assert!(find_processes("").is_empty());
        assert!(find_processes("no-such-process-1234.exe").is_empty());
        let me = std::env::current_exe().unwrap();
        let my_name = me.file_name().unwrap().to_string_lossy().into_owned();
        assert!(find_processes(&my_name).contains(&current_pid()));
    }

    #[test]
    fn terminate_own_child() {
        let mut child = spawn_quiet_ping();
        terminate_process(child.id()).unwrap();
        let status = child.wait().unwrap();
        assert_eq!(status.code(), Some(KILLED_EXIT_CODE as i32));
        assert!(terminate_process(0xFFFF_FFF0).is_err());
    }

    #[test]
    fn job_kills_on_close() {
        let mut child = spawn_quiet_ping();
        let job = Job::new().unwrap();
        job.assign(child.as_raw_handle() as HANDLE).unwrap();
        let started = Instant::now();
        drop(job);
        // Kill-on-close terminates the members (Windows reports exit code 0 for them), long
        // before ping's 30 echo requests would have finished.
        child.wait().unwrap();
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    }
}
