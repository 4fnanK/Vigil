//! `/performance`: a real-time snapshot of CPU, GPUs, memory, temperatures, storage and network,
//! collected ONLY on demand.
//!
//! * Nothing runs between calls. A call starts a short-lived child process,
//!   `Vigil.exe perf-helper` (fixed argument, no input; hidden, kill-on-close job,
//!   [`HELPER_TIMEOUT`]), so the libraries it needs — gdi32/win32u for the D3DKMT GPU
//!   statistics — are never mapped into the long-running service. The helper prints one JSON line
//!   ([`PerfReport`]) and exits; the service only parses it.
//! * The helper takes two snapshots [`SAMPLE`] apart (Task Manager also refreshes once a
//!   second) and derives rates from the differences. Slower one-off reads (disk models, GPU
//!   names) happen inside that window, so they add no latency.
//! * Every section degrades on its own: a section that cannot be read is left out with a note.
//! * Sources (no WMI, no kernel driver, no per-engine performance-counter enumeration):
//!   - CPU: `GetSystemTimes` (kernel time includes idle time); process/thread/handle counts
//!     from `K32GetPerformanceInfo` (the kernel32 export; psapi.dll is not imported at all).
//!   - Memory: `GlobalMemoryStatusEx`, commit charge and system cache from `K32GetPerformanceInfo`.
//!   - GPUs: `D3DKMTEnumAdapters2` (every adapter, software/display-only ones skipped), name
//!     from `KMTQAITYPE_DRIVER_DESCRIPTION` (Device Manager name), engine running times from
//!     `D3DKMTQueryStatistics` (utilization = busiest engine, like Task Manager), memory from the
//!     segment statistics, temperature from the physical-adapter statistics (`AdapterPerfData`,
//!     the value Task Manager shows; reported by WDDM 2.4+ drivers, mostly discrete GPUs).
//!   - Temperatures: the ACPI thermal zones from Windows' built-in `Thermal Zone Information`
//!     counter set (the source desktop widgets and Performance Monitor use), read with the
//!     PerfLib V2 consumer API of advapi32 — one query of one counter set, no PDH (PDH loads the
//!     whole counter-name catalogue: measured +3.8 MB and ~1 s), no WMI — plus the GPU
//!     temperatures above. Deliberately NOT read: disk SMART/temperature data
//!     (a pass-through command to the device; some RAID drivers hang on it) and the CPU package
//!     temperature (needs a kernel driver).
//!   - Storage: fixed/removable volumes (`GetDiskFreeSpaceExW`), the physical disk behind each
//!     (`IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS`), model / bus / SSD-vs-HDD
//!     (`IOCTL_STORAGE_QUERY_PROPERTY`), active time and read/write speed (`IOCTL_DISK_PERFORMANCE`,
//!     the counters behind Task Manager's disk graphs). Devices are opened with no access rights;
//!     none of these touches the media, so a sleeping HDD stays asleep.
//!   - Network: `GetIfTable2Ex` octet counters of the hardware adapters that are up.

use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::process;

/// Hidden subcommand of Vigil.exe that runs [`perf_helper_main`].
pub const PERF_HELPER_ARG: &str = "perf-helper";
/// Distance between the two snapshots.
pub const SAMPLE: Duration = Duration::from_millis(1000);
/// Upper bound for the helper (normally ~1.1 s including process start).
const HELPER_TIMEOUT: Duration = Duration::from_secs(12);
/// Largest helper output accepted (a report is ~2–4 KB).
const MAX_OUTPUT: usize = 64 * 1024;
const MAX_GPUS: usize = 8;
const MAX_VOLUMES: usize = 26;
const MAX_ADAPTERS: usize = 8;
const MAX_ZONES: usize = 16;
const MAX_NOTES: usize = 8;
const MAX_NAME_CHARS: usize = 64;
/// Plausible sensor range (°C); anything outside is a sensor/driver glitch and is dropped.
const MIN_TEMP_C: f64 = 1.0;
const MAX_TEMP_C: f64 = 150.0;

// ───────────────────────────── data model ─────────────────────────────

/// One snapshot. Crosses the process boundary as a single JSON line.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PerfReport {
    /// Actual distance between the two snapshots.
    pub sample_ms: u64,
    pub cpu: Option<CpuStats>,
    pub memory: Option<MemoryStats>,
    pub gpus: Vec<GpuStats>,
    /// ACPI thermal zones (°C).
    pub thermal_zones_c: Vec<f64>,
    pub volumes: Vec<VolumeStats>,
    pub network: Vec<NetStats>,
    /// The helper's own peak working set / peak private memory, measured just before it exits:
    /// what one call costs (the service itself only parses the reply).
    pub helper_peak_working_set: u64,
    pub helper_peak_private: u64,
    /// Sections that could not be read (short, for the user).
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CpuStats {
    pub total_pct: f64,
    pub user_pct: f64,
    pub kernel_pct: f64,
    pub logical_cpus: u32,
    pub processes: u32,
    pub threads: u32,
    pub handles: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MemoryStats {
    pub total: u64,
    pub available: u64,
    pub commit_used: u64,
    pub commit_limit: u64,
    pub cached: u64,
}

impl MemoryStats {
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.available)
    }

    pub fn used_pct(&self) -> f64 {
        if self.total == 0 { 0.0 } else { self.used() as f64 * 100.0 / self.total as f64 }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GpuKind {
    Integrated,
    Discrete,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GpuStats {
    /// Position in Windows' adapter order (Task Manager's "GPU 0", "GPU 1").
    pub index: u32,
    pub name: String,
    pub kind: GpuKind,
    /// Utilization of the busiest engine (Task Manager's GPU %).
    pub utilization_pct: f64,
    /// Name of that engine ("3D", "Copy", "Video Decode" ...) when it did any work.
    pub busiest_engine: Option<String>,
    pub temperature_c: Option<f64>,
    pub dedicated_used: u64,
    pub dedicated_total: u64,
    pub shared_used: u64,
    pub shared_total: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    Ssd,
    Hdd,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VolumeStats {
    /// Drive letter, e.g. `C`.
    pub letter: String,
    pub label: String,
    pub total: u64,
    pub free: u64,
    pub disk: Option<DiskStats>,
}

impl VolumeStats {
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.free)
    }

    pub fn used_pct(&self) -> f64 {
        if self.total == 0 { 0.0 } else { self.used() as f64 * 100.0 / self.total as f64 }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiskStats {
    /// `N` of `\\.\PhysicalDriveN` (Task Manager's "Disk N").
    pub number: u32,
    pub model: String,
    pub media: MediaKind,
    /// Interesting bus only: "RAID", "NVMe", "USB", "Storage Spaces", "Virtual" or "".
    pub bus: String,
    pub active_pct: Option<f64>,
    pub read_bps: Option<f64>,
    pub write_bps: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetStats {
    /// Windows' interface name ("Wi-Fi", "Ethernet 2").
    pub name: String,
    /// "Wi-Fi", "Ethernet", "Mobile broadband" or "Network".
    pub kind: String,
    pub sent_bps: f64,
    pub received_bps: f64,
    pub link_bps: u64,
}

// ───────────────────────────── pure helpers (unit-tested) ─────────────────────────────

/// CPU percentages from `GetSystemTimes` deltas (100 ns units). Kernel time INCLUDES idle time.
/// Returns (total, user, kernel) busy percentages; `None` for an empty interval.
pub fn cpu_percentages(d_idle: u64, d_kernel: u64, d_user: u64) -> Option<(f64, f64, f64)> {
    let total = d_kernel.checked_add(d_user)?;
    if total == 0 {
        return None;
    }
    let idle = d_idle.min(d_kernel);
    let kernel_busy = d_kernel - idle;
    let pct = |v: u64| (v as f64 * 100.0 / total as f64).clamp(0.0, 100.0);
    Some((pct(kernel_busy + d_user), pct(d_user), pct(kernel_busy)))
}

/// Busy share of one GPU engine: running time (100 ns) during `elapsed`.
pub fn engine_utilization(d_running_100ns: i64, elapsed: Duration) -> f64 {
    let window = elapsed.as_nanos() as f64 / 100.0;
    if window <= 0.0 || d_running_100ns <= 0 {
        return 0.0;
    }
    (d_running_100ns as f64 * 100.0 / window).clamp(0.0, 100.0)
}

/// Disk active time from `DISK_PERFORMANCE` deltas (both 100 ns units).
pub fn active_pct(d_idle: i64, d_query: i64) -> Option<f64> {
    if d_query <= 0 || d_idle < 0 {
        return None;
    }
    Some((100.0 - d_idle as f64 * 100.0 / d_query as f64).clamp(0.0, 100.0))
}

/// Bytes per second.
pub fn rate(delta: u64, elapsed: Duration) -> f64 {
    let s = elapsed.as_secs_f64();
    if s <= 0.0 { 0.0 } else { delta as f64 / s }
}

pub fn kelvin_to_celsius(k: f64) -> f64 {
    k - 273.15
}

pub fn celsius_to_fahrenheit(c: f64) -> f64 {
    c * 9.0 / 5.0 + 32.0
}

/// A plausible sensor reading in °C, else `None`.
pub fn plausible_temp(c: f64) -> Option<f64> {
    (c.is_finite() && (MIN_TEMP_C..=MAX_TEMP_C).contains(&c)).then_some(c)
}

/// Interesting part of a `STORAGE_BUS_TYPE` ("" for the plain ones: SATA, SCSI, ATA, SAS ...).
pub fn bus_label(bus: i32) -> &'static str {
    match bus {
        7 => "USB",
        8 => "RAID",
        14 | 15 => "Virtual",
        16 => "Storage Spaces",
        17 => "NVMe",
        12 | 13 => "SD card",
        _ => "",
    }
}

/// Network interface kind from `MIB_IF_ROW2.Type`.
pub fn if_kind(if_type: u32) -> &'static str {
    match if_type {
        71 => "Wi-Fi",
        6 => "Ethernet",
        243 | 244 => "Mobile broadband",
        _ => "Network",
    }
}

/// Task Manager's name of a GPU engine type (`DXGK_ENGINE_TYPE`); "" for "other".
pub fn engine_type_name(engine_type: i32) -> &'static str {
    match engine_type {
        1 => "3D",
        2 => "Video Decode",
        3 => "Video Encode",
        4 => "Video Processing",
        5 => "Scene Assembly",
        6 => "Copy",
        7 => "Overlay",
        8 => "Crypto",
        _ => "",
    }
}

/// Trimmed, control-character-free text of at most [`MAX_NAME_CHARS`] characters.
fn clean_name(s: &str) -> String {
    let c: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    crate::util::truncate_chars(c.split_whitespace().collect::<Vec<_>>().join(" ").trim(), MAX_NAME_CHARS)
}

/// NUL-terminated ASCII string at `offset` of a descriptor buffer (`None` for offset 0 /
/// out of range / empty).
pub fn ascii_at(buf: &[u8], offset: u32) -> Option<String> {
    let start = offset as usize;
    if start == 0 || start >= buf.len() {
        return None;
    }
    let bytes = &buf[start..];
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let s = clean_name(&String::from_utf8_lossy(&bytes[..end]));
    (!s.is_empty()).then_some(s)
}

/// Clamp and bound everything that came from the helper (defence in depth: the parent never
/// trusts sizes or text from another process).
pub fn sanitize(mut r: PerfReport) -> PerfReport {
    let pct = |v: f64| if v.is_finite() { v.clamp(0.0, 100.0) } else { 0.0 };
    let temp = |v: Option<f64>| v.and_then(plausible_temp);
    if let Some(c) = r.cpu.as_mut() {
        c.total_pct = pct(c.total_pct);
        c.user_pct = pct(c.user_pct);
        c.kernel_pct = pct(c.kernel_pct);
    }
    r.gpus.truncate(MAX_GPUS);
    for g in &mut r.gpus {
        g.name = clean_name(&g.name);
        g.utilization_pct = pct(g.utilization_pct);
        g.busiest_engine = g.busiest_engine.as_deref().map(clean_name).filter(|s| !s.is_empty());
        g.temperature_c = temp(g.temperature_c);
    }
    r.thermal_zones_c.retain(|c| plausible_temp(*c).is_some());
    r.thermal_zones_c.truncate(MAX_ZONES);
    r.volumes.truncate(MAX_VOLUMES);
    for v in &mut r.volumes {
        v.letter = v.letter.chars().filter(char::is_ascii_alphabetic).take(1).collect::<String>().to_ascii_uppercase();
        v.label = clean_name(&v.label);
        v.free = v.free.min(v.total);
        if let Some(d) = v.disk.as_mut() {
            d.model = clean_name(&d.model);
            d.bus = clean_name(&d.bus);
            d.active_pct = d.active_pct.map(pct);
            d.read_bps = d.read_bps.filter(|v| v.is_finite() && *v >= 0.0);
            d.write_bps = d.write_bps.filter(|v| v.is_finite() && *v >= 0.0);
        }
    }
    r.volumes.retain(|v| !v.letter.is_empty());
    r.network.truncate(MAX_ADAPTERS);
    for n in &mut r.network {
        n.name = clean_name(&n.name);
        n.kind = clean_name(&n.kind);
        let ok = |v: f64| if v.is_finite() && v >= 0.0 { v } else { 0.0 };
        n.sent_bps = ok(n.sent_bps);
        n.received_bps = ok(n.received_bps);
    }
    r.notes.truncate(MAX_NOTES);
    r.notes = r.notes.iter().map(|n| crate::util::truncate_chars(&clean_name(n), 120)).collect();
    r
}

/// The helper's stdout: the last line that parses as a report.
pub fn parse_helper_output(stdout: &str) -> Option<PerfReport> {
    stdout
        .lines()
        .rev()
        .map(str::trim)
        .filter(|l| l.starts_with('{'))
        .find_map(|l| serde_json::from_str::<PerfReport>(l).ok())
        .map(sanitize)
}

// ───────────────────────────── service side ─────────────────────────────

/// Run the helper and return its snapshot (takes ~[`SAMPLE`] plus process start).
pub fn performance() -> Result<PerfReport, String> {
    let exe = std::env::current_exe().unwrap_or_else(|_| crate::paths::service_exe_path());
    run_helper(&exe)
}

fn run_helper(exe: &Path) -> Result<PerfReport, String> {
    let out = process::run_with_timeout_capped(exe, &[PERF_HELPER_ARG], HELPER_TIMEOUT, MAX_OUTPUT)
        .map_err(|e| format!("the performance sampler could not be started: {e}"))?;
    if out.timed_out {
        return Err("Windows did not answer in time".into());
    }
    parse_helper_output(&out.stdout).ok_or_else(|| {
        crate::log_warn!(
            "performance: the sampler gave no answer (exit {:?}): {}",
            out.exit_code,
            crate::util::truncate_chars(&out.combined(), 200)
        );
        "the performance sampler failed".to_string()
    })
}

// ───────────────────────────── helper process ─────────────────────────────

/// Entry point of `Vigil.exe perf-helper`: take the snapshot and print it as one JSON
/// line. Always exit code 0; failures become notes. Needs no logging or data directory.
pub fn perf_helper_main() -> i32 {
    use std::io::Write;
    // Never show "There is no disk in the drive" style dialogs (card readers, empty drives).
    // SAFETY: plain flag setter.
    unsafe {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            SEM_FAILCRITICALERRORS, SEM_NOOPENFILEERRORBOX, SetErrorMode,
        };
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX);
    }
    let mut report = std::panic::catch_unwind(|| collect(SAMPLE)).unwrap_or_else(|_| PerfReport {
        notes: vec!["internal error in the performance sampler".into()],
        ..Default::default()
    });
    let (peak_ws, peak_private) = own_peak_memory();
    report.helper_peak_working_set = peak_ws;
    report.helper_peak_private = peak_private;
    // Non-finite numbers would be written as `null`, which the parent rejects: clean first.
    let report = sanitize(report);
    let line = serde_json::to_string(&report).unwrap_or_else(|_| "{}".into());
    let mut out = std::io::stdout().lock();
    // Nothing useful can be done if the parent closed the pipe.
    let _ = out.write_all(line.as_bytes()).and_then(|()| out.write_all(b"\n")).and_then(|()| out.flush());
    0
}

/// This process's peak working set and peak private (pagefile-backed) memory.
pub fn own_peak_memory() -> (u64, u64) {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: pseudo handle; `c` is a PROCESS_MEMORY_COUNTERS_EX whose size is passed in `cb`.
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut c as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            c.cb,
        )
    };
    if ok == 0 { (0, 0) } else { (c.PeakWorkingSetSize as u64, c.PeakPagefileUsage as u64) }
}

/// Take both snapshots `sample` apart and build the report.
pub fn collect(sample: Duration) -> PerfReport {
    let mut r = PerfReport::default();
    let start = Instant::now();

    // ── first snapshots (cheap) ──
    let cpu0 = cpu::times();
    let mut gpus = match gpu::Adapters::open() {
        Ok(a) => a,
        Err(e) => {
            r.notes.push(format!("GPU: {e}"));
            gpu::Adapters::default()
        }
    };
    let gpu0 = gpus.running_times();
    let gpu0_at = Instant::now();
    let mut storage = storage::Volumes::open();
    let disk0 = storage.perf();
    let disk0_at = Instant::now();
    let net0 = net::snapshot();
    let net0_at = Instant::now();

    // ── one-off reads inside the window ──
    match thermal::zones() {
        Ok(z) => r.thermal_zones_c = z,
        Err(e) => r.notes.push(format!("Temperature: {e}")),
    }
    gpus.read_static();
    storage.read_static();
    r.memory = cpu::memory();
    let counts = cpu::counts();

    let spent = start.elapsed();
    if spent < sample {
        std::thread::sleep(sample - spent);
    }

    // ── second snapshots ──
    let cpu1 = cpu::times();
    let gpu1 = gpus.running_times();
    let gpu_elapsed = gpu0_at.elapsed();
    let disk1 = storage.perf();
    let disk_elapsed = disk0_at.elapsed();
    let net1 = net::snapshot();
    let net_elapsed = net0_at.elapsed();
    r.sample_ms = gpu_elapsed.as_millis() as u64;

    // ── results ──
    match (cpu0, cpu1) {
        (Some(a), Some(b)) => {
            let d = |x: u64, y: u64| y.saturating_sub(x);
            if let Some((total, user, kernel)) =
                cpu_percentages(d(a.idle, b.idle), d(a.kernel, b.kernel), d(a.user, b.user))
            {
                let (processes, threads, handles) = counts;
                r.cpu = Some(CpuStats {
                    total_pct: total,
                    user_pct: user,
                    kernel_pct: kernel,
                    logical_cpus: cpu::logical_cpus(),
                    processes,
                    threads,
                    handles,
                });
            }
        }
        _ => r.notes.push("CPU: GetSystemTimes failed".into()),
    }
    if r.memory.is_none() {
        r.notes.push("Memory: GlobalMemoryStatusEx failed".into());
    }
    r.gpus = gpus.results(&gpu0, &gpu1, gpu_elapsed);
    r.volumes = storage.results(&disk0, &disk1, disk_elapsed);
    match (net0, net1) {
        (Ok(a), Ok(b)) => r.network = net::results(&a, &b, net_elapsed),
        (Err(e), _) | (_, Err(e)) => r.notes.push(format!("Network: {e}")),
    }
    r
}

/// Wide (UTF-16) buffer up to its first NUL.
fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

// ───────────────────────────── CPU / memory ─────────────────────────────

mod cpu {
    use super::MemoryStats;
    use windows_sys::Win32::Foundation::FILETIME;
    // kernel32's K32 export, not psapi's forwarder: keeps psapi.dll out of the import table.
    use windows_sys::Win32::System::ProcessStatus::{K32GetPerformanceInfo, PERFORMANCE_INFORMATION};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::{ALL_PROCESSOR_GROUPS, GetActiveProcessorCount, GetSystemTimes};

    #[derive(Clone, Copy, Debug)]
    pub struct Times {
        pub idle: u64,
        pub kernel: u64,
        pub user: u64,
    }

    fn ft(f: FILETIME) -> u64 {
        (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime)
    }

    pub fn times() -> Option<Times> {
        let (mut i, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        // SAFETY: three writable FILETIMEs.
        (unsafe { GetSystemTimes(&mut i, &mut k, &mut u) } != 0).then(|| Times {
            idle: ft(i),
            kernel: ft(k),
            user: ft(u),
        })
    }

    pub fn logical_cpus() -> u32 {
        // SAFETY: plain query.
        unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) }
    }

    fn perf_info() -> Option<PERFORMANCE_INFORMATION> {
        let mut p =
            PERFORMANCE_INFORMATION { cb: std::mem::size_of::<PERFORMANCE_INFORMATION>() as u32, ..Default::default() };
        // SAFETY: `p` is writable and its size is passed.
        (unsafe { K32GetPerformanceInfo(&mut p, p.cb) } != 0).then_some(p)
    }

    /// (processes, threads, handles).
    pub fn counts() -> (u32, u32, u32) {
        perf_info().map(|p| (p.ProcessCount, p.ThreadCount, p.HandleCount)).unwrap_or((0, 0, 0))
    }

    pub fn memory() -> Option<MemoryStats> {
        let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        // SAFETY: `m` is writable with dwLength set.
        if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
            return None;
        }
        let mut s = MemoryStats { total: m.ullTotalPhys, available: m.ullAvailPhys, ..Default::default() };
        if let Some(p) = perf_info() {
            let page = p.PageSize as u64;
            s.commit_used = p.CommitTotal as u64 * page;
            s.commit_limit = p.CommitLimit as u64 * page;
            s.cached = p.SystemCache as u64 * page;
        }
        Some(s)
    }
}

// ───────────────────────────── GPUs (D3DKMT) ─────────────────────────────

mod gpu {
    use std::time::Duration;

    use windows_sys::Wdk::Graphics::Direct3D::{
        D3DKMT_ADAPTERINFO, D3DKMT_ADAPTERREGISTRYINFO, D3DKMT_CLOSEADAPTER, D3DKMT_DRIVER_DESCRIPTION,
        D3DKMT_ENUMADAPTERS2, D3DKMT_NODEMETADATA, D3DKMT_QUERYADAPTERINFO, D3DKMT_QUERYSTATISTICS,
        D3DKMT_QUERYSTATISTICS_ADAPTER, D3DKMT_QUERYSTATISTICS_NODE, D3DKMT_QUERYSTATISTICS_PHYSICAL_ADAPTER,
        D3DKMT_QUERYSTATISTICS_RESULT, D3DKMT_QUERYSTATISTICS_SEGMENT, D3DKMT_QUERYSTATISTICS_TYPE, D3DKMTCloseAdapter,
        D3DKMTEnumAdapters2, D3DKMTQueryAdapterInfo, D3DKMTQueryStatistics, KMTQAITYPE_ADAPTERREGISTRYINFO,
        KMTQAITYPE_ADAPTERTYPE, KMTQAITYPE_DRIVER_DESCRIPTION, KMTQAITYPE_NODEMETADATA, KMTQUERYADAPTERINFOTYPE,
    };
    use windows_sys::Win32::Foundation::{LUID, NTSTATUS};

    use super::{GpuKind, GpuStats, MAX_GPUS, clean_name, engine_utilization, from_wide};

    const STATUS_BUFFER_TOO_SMALL: NTSTATUS = 0xC000_0023_u32 as i32;
    /// D3DKMT_ADAPTERTYPE bits.
    const TYPE_RENDER: u32 = 1 << 0;
    const TYPE_SOFTWARE: u32 = 1 << 2;
    const TYPE_HYBRID_DISCRETE: u32 = 1 << 4;
    const TYPE_HYBRID_INTEGRATED: u32 = 1 << 5;
    /// Compute-only (MCDM) adapters, e.g. NPUs: not GPUs.
    const TYPE_COMPUTE_ONLY: u32 = 1 << 11;
    /// A dedicated memory segment this large means a discrete GPU (iGPUs report a small
    /// "stolen" segment at most).
    const DISCRETE_VRAM: u64 = 1 << 30;
    const MAX_NODES: u32 = 64;
    /// Larger than any real GPU memory segment (16 TiB): such values mean "unlimited".
    const MAX_SEGMENT_BYTES: u64 = 1 << 44;
    const MAX_SEGMENTS: u32 = 32;

    struct Adapter {
        handle: u32,
        luid: LUID,
        index: u32,
        kind_bits: u32,
        name: String,
        nodes: u32,
        segments: u32,
        node_names: Vec<String>,
    }

    /// Open adapters (handles closed on drop).
    #[derive(Default)]
    pub struct Adapters(Vec<Adapter>);

    impl Drop for Adapters {
        fn drop(&mut self) {
            for a in &self.0 {
                close(a.handle);
            }
        }
    }

    fn close(handle: u32) {
        let c = D3DKMT_CLOSEADAPTER { hAdapter: handle };
        // SAFETY: closing a handle returned by D3DKMTEnumAdapters2, once.
        unsafe { D3DKMTCloseAdapter(&c) };
    }

    fn ok(s: NTSTATUS) -> bool {
        s >= 0
    }

    /// `D3DKMTQueryAdapterInfo` into `out`.
    fn query<T>(handle: u32, ty: KMTQUERYADAPTERINFOTYPE, out: &mut T) -> bool {
        let mut q = D3DKMT_QUERYADAPTERINFO {
            hAdapter: handle,
            Type: ty,
            pPrivateDriverData: (out as *mut T).cast(),
            PrivateDriverDataSize: std::mem::size_of::<T>() as u32,
        };
        // SAFETY: `out` is a writable buffer of exactly the size passed.
        ok(unsafe { D3DKMTQueryAdapterInfo(&mut q) })
    }

    /// `D3DKMTQueryStatistics` of `ty`; `set` fills the type-specific query part.
    fn stats(
        luid: LUID,
        ty: D3DKMT_QUERYSTATISTICS_TYPE,
        set: impl FnOnce(&mut D3DKMT_QUERYSTATISTICS),
    ) -> Option<D3DKMT_QUERYSTATISTICS_RESULT> {
        // SAFETY: an all-zero D3DKMT_QUERYSTATISTICS is a valid (empty) request.
        let mut q: D3DKMT_QUERYSTATISTICS = unsafe { std::mem::zeroed() };
        q.Type = ty;
        q.AdapterLuid = luid;
        set(&mut q);
        // SAFETY: `q` is a complete request; the kernel writes QueryResult inside it (the pointer
        // comes from a mutable place, so that write is allowed).
        let st = unsafe { D3DKMTQueryStatistics(std::ptr::addr_of_mut!(q).cast_const()) };
        ok(st).then_some(q.QueryResult)
    }

    fn adapter_name(handle: u32) -> String {
        // 8 KB: on the heap.
        // SAFETY: plain-data structs; all-zero is valid.
        let mut d: Box<D3DKMT_DRIVER_DESCRIPTION> = Box::new(unsafe { std::mem::zeroed() });
        if query(handle, KMTQAITYPE_DRIVER_DESCRIPTION, &mut *d) {
            let n = clean_name(&from_wide(&d.DriverDescription));
            if !n.is_empty() {
                return n;
            }
        }
        let mut r: Box<D3DKMT_ADAPTERREGISTRYINFO> = Box::new(unsafe { std::mem::zeroed() });
        if query(handle, KMTQAITYPE_ADAPTERREGISTRYINFO, &mut *r) {
            let n = clean_name(&from_wide(&r.AdapterString));
            if !n.is_empty() {
                return n;
            }
        }
        "Graphics adapter".into()
    }

    impl Adapters {
        pub fn open() -> Result<Adapters, String> {
            let mut infos: Vec<D3DKMT_ADAPTERINFO> = Vec::new();
            for attempt in 0..3 {
                let mut e = D3DKMT_ENUMADAPTERS2 { NumAdapters: 0, pAdapters: std::ptr::null_mut() };
                // SAFETY: a null array asks for the count only.
                let st = unsafe { D3DKMTEnumAdapters2(&mut e) };
                if !ok(st) {
                    return Err(format!("Windows could not list the graphics adapters (0x{:08X})", st as u32));
                }
                let n = (e.NumAdapters as usize).min(32);
                infos = vec![D3DKMT_ADAPTERINFO::default(); n];
                e.NumAdapters = n as u32;
                e.pAdapters = infos.as_mut_ptr();
                // SAFETY: `infos` holds NumAdapters writable entries.
                let st = unsafe { D3DKMTEnumAdapters2(&mut e) };
                if st == STATUS_BUFFER_TOO_SMALL && attempt < 2 {
                    continue; // an adapter appeared meanwhile
                }
                if !ok(st) {
                    return Err(format!("Windows could not list the graphics adapters (0x{:08X})", st as u32));
                }
                infos.truncate(e.NumAdapters as usize);
                break;
            }
            let mut out = Adapters::default();
            for (i, info) in infos.iter().enumerate() {
                let mut bits = 0u32;
                let typed = query(info.hAdapter, KMTQAITYPE_ADAPTERTYPE, &mut bits);
                // Basic Render Driver, display-only and compute-only (NPU) adapters are not GPUs.
                let not_gpu = bits & TYPE_SOFTWARE != 0 || bits & TYPE_RENDER == 0 || bits & TYPE_COMPUTE_ONLY != 0;
                if (typed && not_gpu) || out.0.len() >= super::MAX_GPUS {
                    close(info.hAdapter);
                    continue;
                }
                let (nodes, segments) = stats(info.AdapterLuid, D3DKMT_QUERYSTATISTICS_ADAPTER, |_| {})
                    // SAFETY: the ADAPTER query fills AdapterInformation.
                    .map(|r| unsafe { (r.AdapterInformation.NodeCount, r.AdapterInformation.NbSegments) })
                    .unwrap_or((0, 0));
                out.0.push(Adapter {
                    handle: info.hAdapter,
                    luid: info.AdapterLuid,
                    index: i as u32,
                    kind_bits: bits,
                    name: String::new(),
                    nodes: nodes.min(MAX_NODES),
                    segments: segments.min(MAX_SEGMENTS),
                    node_names: Vec::new(),
                });
            }
            // Task Manager order ("GPU 0" = the adapter Windows initialised first = lowest LUID).
            out.0.sort_by_key(|a| (a.luid.HighPart, a.luid.LowPart));
            for (n, a) in out.0.iter_mut().enumerate() {
                a.index = n as u32;
            }
            Ok(out)
        }

        /// Names of the adapters and their engines (one-off, inside the sample window).
        pub fn read_static(&mut self) {
            for a in &mut self.0 {
                a.name = adapter_name(a.handle);
                a.node_names = (0..a.nodes)
                    .map(|n| {
                        // SAFETY: plain-data struct; all-zero is valid.
                        let mut m: D3DKMT_NODEMETADATA = unsafe { std::mem::zeroed() };
                        m.NodeOrdinalAndAdapterIndex = n;
                        if query(a.handle, KMTQAITYPE_NODEMETADATA, &mut m) {
                            // packed struct: copy the fields out before borrowing them
                            let name = m.NodeData.FriendlyName;
                            let engine_type = m.NodeData.EngineType;
                            let name = clean_name(&from_wide(&name));
                            if name.is_empty() { super::engine_type_name(engine_type).to_string() } else { name }
                        } else {
                            String::new()
                        }
                    })
                    .collect();
            }
        }

        /// Running time (100 ns) of every engine of every adapter.
        pub fn running_times(&self) -> Vec<Vec<Option<i64>>> {
            self.0
                .iter()
                .map(|a| {
                    (0..a.nodes)
                        .map(|n| {
                            stats(a.luid, D3DKMT_QUERYSTATISTICS_NODE, |q| q.Anonymous.QueryNode.NodeId = n)
                                // SAFETY: the NODE query fills NodeInformation.
                                .map(|r| unsafe { r.NodeInformation.GlobalInformation.RunningTime })
                        })
                        .collect()
                })
                .collect()
        }

        pub fn results(&self, t0: &[Vec<Option<i64>>], t1: &[Vec<Option<i64>>], elapsed: Duration) -> Vec<GpuStats> {
            let mut out = Vec::new();
            for (i, a) in self.0.iter().enumerate().take(MAX_GPUS) {
                let mut g = GpuStats { index: a.index, name: a.name.clone(), ..Default::default() };
                // busiest engine
                let (mut best, mut best_node) = (0.0f64, None);
                if let (Some(x), Some(y)) = (t0.get(i), t1.get(i)) {
                    for (n, (a0, a1)) in x.iter().zip(y).enumerate() {
                        if let (Some(a0), Some(a1)) = (a0, a1) {
                            let u = engine_utilization(a1.saturating_sub(*a0), elapsed);
                            if u > best {
                                best = u;
                                best_node = Some(n);
                            }
                        }
                    }
                }
                g.utilization_pct = best;
                g.busiest_engine =
                    best_node.and_then(|n| a.node_names.get(n).cloned()).filter(|s| !s.is_empty() && best >= 0.5);
                // memory segments
                for s in 0..a.segments {
                    if let Some(r) =
                        stats(a.luid, D3DKMT_QUERYSTATISTICS_SEGMENT, |q| q.Anonymous.QuerySegment.SegmentId = s)
                    {
                        // SAFETY: the SEGMENT query fills SegmentInformation.
                        let si = unsafe { r.SegmentInformation };
                        // Some segments report "no limit" (all bits set): not a size.
                        let limit = if si.CommitLimit > MAX_SEGMENT_BYTES { 0 } else { si.CommitLimit };
                        let resident = si.BytesResident.min(MAX_SEGMENT_BYTES);
                        if si.Aperture != 0 {
                            g.shared_used = g.shared_used.saturating_add(resident);
                            g.shared_total = g.shared_total.saturating_add(limit);
                        } else {
                            g.dedicated_used = g.dedicated_used.saturating_add(resident);
                            g.dedicated_total = g.dedicated_total.saturating_add(limit);
                        }
                    }
                }
                g.kind = if a.kind_bits & TYPE_HYBRID_INTEGRATED != 0 {
                    GpuKind::Integrated
                } else if a.kind_bits & TYPE_HYBRID_DISCRETE != 0 || g.dedicated_total >= DISCRETE_VRAM {
                    GpuKind::Discrete
                } else if g.shared_total > 0 {
                    GpuKind::Integrated
                } else {
                    GpuKind::Unknown
                };
                // temperature: the physical adapter's cached performance data (what Task Manager
                // shows); deci-degrees Celsius, 0 = not reported
                g.temperature_c = stats(a.luid, D3DKMT_QUERYSTATISTICS_PHYSICAL_ADAPTER, |q| {
                    q.Anonymous.QueryPhysAdapter.PhysicalAdapterIndex = 0
                })
                // SAFETY: the PHYSICAL_ADAPTER query fills PhysAdapterInformation.
                .map(|r| unsafe { r.PhysAdapterInformation.AdapterPerfData.Temperature })
                .filter(|&t| t > 0)
                .and_then(|t| super::plausible_temp(f64::from(t) / 10.0));
                out.push(g);
            }
            out
        }
    }
}

// ───────────────────────────── thermal zones (PerfLib V2) ─────────────────────────────

/// Bounds-checked little-endian reads from a counter-data buffer.
fn u32_at(b: &[u8], off: usize) -> Option<u32> {
    b.get(off..off.checked_add(4)?)?.try_into().ok().map(u32::from_le_bytes)
}

fn u64_at(b: &[u8], off: usize) -> Option<u64> {
    b.get(off..off.checked_add(8)?)?.try_into().ok().map(u64::from_le_bytes)
}

/// Values of every counter block in a `PerfQueryCounterData` result: one list per added
/// counter (in the order added), one value per instance. Blocks with an error status yield an
/// empty list. Layout: PERF_DATA_HEADER (48 bytes), then per counter a PERF_COUNTER_HEADER
/// (status, type, size, reserved) followed — for PERF_MULTIPLE_INSTANCES — by PERF_MULTI_INSTANCES
/// (total size, count) and per instance a PERF_INSTANCE_HEADER (size incl. the padded name) and a
/// PERF_COUNTER_DATA (data size, block size) with the value; for PERF_SINGLE_COUNTER directly by
/// the PERF_COUNTER_DATA.
pub fn parse_counter_data(b: &[u8]) -> Vec<Vec<u64>> {
    const DATA_HEADER: usize = 48;
    const COUNTER_HEADER: usize = 16;
    const SINGLE: u32 = 1;
    const MULTIPLE_INSTANCES: u32 = 4;
    let mut out = Vec::new();
    let total = u32_at(b, 0).map_or(0, |v| v as usize).min(b.len());
    let counters = u32_at(b, 4).unwrap_or(0).min(16);
    let value = |cd: usize| -> Option<u64> {
        match u32_at(b, cd)? {
            4 => u32_at(b, cd + 8).map(u64::from),
            8 => u64_at(b, cd + 8),
            _ => None,
        }
    };
    let mut off = DATA_HEADER;
    for _ in 0..counters {
        let (Some(status), Some(kind), Some(size)) = (u32_at(b, off), u32_at(b, off + 4), u32_at(b, off + 8)) else {
            break;
        };
        let size = size as usize;
        let block_end = off.saturating_add(size);
        if size < COUNTER_HEADER || block_end > total {
            break;
        }
        let mut values = Vec::new();
        if status == 0 && kind == MULTIPLE_INSTANCES {
            let instances = u32_at(b, off + COUNTER_HEADER + 4).unwrap_or(0).min(64);
            let mut p = off + COUNTER_HEADER + 8;
            for _ in 0..instances {
                let Some(isz) = u32_at(b, p).map(|v| v as usize).filter(|&v| v >= 8) else { break };
                let cd = p + isz;
                let Some(csz) = u32_at(b, cd + 4).map(|v| v as usize).filter(|&v| v >= 8) else { break };
                if cd + csz > block_end {
                    break;
                }
                if let Some(v) = value(cd) {
                    values.push(v);
                }
                p = cd + csz;
            }
        } else if status == 0
            && kind == SINGLE
            && let Some(v) = value(off + COUNTER_HEADER)
        {
            values.push(v);
        }
        out.push(values);
        off = block_end;
    }
    out
}

/// Counter id → English name table of a PERF_REG_COUNTER_ENGLISH_NAMES answer:
/// PERF_STRING_BUFFER_HEADER (size, count), then (id, offset) pairs pointing at NUL-terminated
/// UTF-16 names inside the buffer.
pub fn parse_counter_names(b: &[u8]) -> Vec<(u32, String)> {
    let count = u32_at(b, 4).unwrap_or(0).min(64) as usize;
    (0..count)
        .filter_map(|i| {
            let id = u32_at(b, 8 + i * 8)?;
            let start = u32_at(b, 12 + i * 8)? as usize;
            let units: Vec<u16> = b
                .get(start..)?
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .take_while(|&u| u != 0)
                .take(256)
                .collect();
            Some((id, String::from_utf16_lossy(&units)))
        })
        .collect()
}

mod thermal {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Performance::{
        PERF_COUNTER_IDENTIFIER, PERF_DATA_HEADER, PERF_REG_COUNTER_ENGLISH_NAMES, PERF_REG_COUNTERSET_ENGLISH_NAME,
        PerfAddCounters, PerfCloseQueryHandle, PerfEnumerateCounterSet, PerfOpenQueryHandle, PerfQueryCounterData,
        PerfQueryCounterSetRegistrationInfo,
    };
    use windows_sys::core::GUID;

    use super::{MAX_ZONES, kelvin_to_celsius, parse_counter_data, parse_counter_names, plausible_temp};

    /// Windows' built-in "Thermal Zone Information" counter set (the same on every Windows
    /// 10/11). Should it ever be missing, the set is looked up by its English name.
    const THERMAL_ZONE_SET: GUID = GUID::from_u128(0x52bc5412_dac2_449c_8bc2_96443888fe6b);
    const SET_NAME: &str = "Thermal Zone Information";
    /// (English counter name, divisor to Kelvin), best first.
    const COUNTERS: [(&str, f64); 2] = [("High Precision Temperature", 10.0), ("Temperature", 1.0)];
    const ERROR_SUCCESS: u32 = 0;
    const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;

    struct Query(HANDLE);

    impl Drop for Query {
        fn drop(&mut self) {
            // SAFETY: a handle from PerfOpenQueryHandle, closed once.
            unsafe { PerfCloseQueryHandle(self.0) };
        }
    }

    /// A registration-info answer (UTF-16 strings / tables) into an owned buffer.
    fn reg_info(set: &GUID, code: i32) -> Option<Vec<u8>> {
        let mut buf = vec![0u8; 2048];
        let mut need = 0u32;
        // SAFETY: `buf` is writable for its length; `need` receives the size used.
        let st = unsafe {
            PerfQueryCounterSetRegistrationInfo(
                std::ptr::null(),
                set,
                code,
                0,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut need,
            )
        };
        if st != ERROR_SUCCESS {
            return None;
        }
        buf.truncate((need as usize).min(buf.len()));
        Some(buf)
    }

    /// Ids of the temperature counters of `set` (looked up by English name).
    fn counter_ids(set: &GUID) -> Vec<(u32, f64)> {
        let Some(names) = reg_info(set, PERF_REG_COUNTER_ENGLISH_NAMES) else { return Vec::new() };
        let names = parse_counter_names(&names);
        COUNTERS
            .iter()
            .filter_map(|(want, div)| {
                names.iter().find(|(_, n)| n.eq_ignore_ascii_case(want)).map(|(id, _)| (*id, *div))
            })
            .collect()
    }

    /// The counter set by English name (only when the well-known id is not registered).
    fn find_set() -> Option<GUID> {
        let mut n = 0u32;
        // SAFETY: size query.
        unsafe { PerfEnumerateCounterSet(std::ptr::null(), std::ptr::null_mut(), 0, &mut n) };
        let mut sets = vec![GUID::from_u128(0); (n as usize).min(1024)];
        // SAFETY: `sets` holds `len` writable GUIDs.
        if unsafe { PerfEnumerateCounterSet(std::ptr::null(), sets.as_mut_ptr(), sets.len() as u32, &mut n) }
            != ERROR_SUCCESS
        {
            return None;
        }
        sets.truncate(n as usize);
        sets.into_iter().find(|g| {
            reg_info(g, PERF_REG_COUNTERSET_ENGLISH_NAME).is_some_and(|b| {
                let units: Vec<u16> =
                    b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).take_while(|&u| u != 0).collect();
                String::from_utf16_lossy(&units).eq_ignore_ascii_case(SET_NAME)
            })
        })
    }

    /// Temperatures (°C) of the ACPI thermal zones; empty when the PC reports none.
    pub fn zones() -> Result<Vec<f64>, String> {
        let mut set = THERMAL_ZONE_SET;
        let mut ids = counter_ids(&set);
        if ids.is_empty() {
            match find_set() {
                Some(g) => {
                    set = g;
                    ids = counter_ids(&set);
                }
                None => return Ok(Vec::new()), // this Windows has no thermal zone counters
            }
        }
        // Best counter first; the next one is only queried when the previous gave nothing.
        // One counter per query: result blocks carry no counter id, so nothing depends on
        // their order.
        let mut last_err = None;
        for (counter, divisor) in ids {
            match query_counter(&set, counter) {
                Ok(values) => {
                    let temps: Vec<f64> = values
                        .into_iter()
                        .filter_map(|v| plausible_temp(kelvin_to_celsius(v as f64 / divisor)))
                        .take(MAX_ZONES)
                        .collect();
                    if !temps.is_empty() {
                        return Ok(temps);
                    }
                }
                Err(e) => last_err = Some(e),
            }
        }
        last_err.map_or(Ok(Vec::new()), Err)
    }

    /// Every instance's raw value of one counter of `set` (one query handle, one identifier).
    fn query_counter(set: &GUID, counter: u32) -> Result<Vec<u64>, String> {
        let mut h: HANDLE = std::ptr::null_mut();
        // SAFETY: local query; `h` receives the handle.
        let st = unsafe { PerfOpenQueryHandle(std::ptr::null(), &mut h) };
        if st != ERROR_SUCCESS {
            return Err(format!("performance counters unavailable (error {st})"));
        }
        let q = Query(h);
        // The identifier is followed by the instance name "*" (all thermal zones), padded to 8.
        let id_size = std::mem::size_of::<PERF_COUNTER_IDENTIFIER>();
        let block = (id_size + 4).div_ceil(8) * 8;
        let mut buf = vec![0u64; block / 8];
        let base = buf.as_mut_ptr().cast::<u8>();
        let ident = PERF_COUNTER_IDENTIFIER {
            CounterSetGuid: *set,
            Status: 0,
            Size: block as u32,
            CounterId: counter,
            InstanceId: u32::MAX, // PERF_WILDCARD_COUNTER: every instance
            Index: 0,
            Reserved: 0,
        };
        // SAFETY: the identifier and the 2-unit name fit in the `block` bytes of `buf`.
        unsafe {
            std::ptr::write_unaligned(base.cast::<PERF_COUNTER_IDENTIFIER>(), ident);
            std::ptr::write_unaligned(base.add(id_size).cast::<[u16; 2]>(), [u16::from(b'*'), 0]);
        }
        // SAFETY: `buf` holds one identifier block of `block` bytes.
        let st = unsafe { PerfAddCounters(q.0, base.cast(), block as u32) };
        // PerfAddCounters reports per-identifier failures in the Status field it writes back.
        // SAFETY: reading back the identifier written above (unaligned-safe).
        let status = unsafe { std::ptr::read_unaligned(base.cast::<PERF_COUNTER_IDENTIFIER>()).Status };
        if st != ERROR_SUCCESS || status != ERROR_SUCCESS {
            return Err(format!("thermal zone counters unavailable (error {})", if st != 0 { st } else { status }));
        }
        let mut need = 0u32;
        // SAFETY: size query with no buffer.
        let st = unsafe { PerfQueryCounterData(q.0, std::ptr::null_mut(), 0, &mut need) };
        if st != ERROR_NOT_ENOUGH_MEMORY || need == 0 {
            return Ok(Vec::new());
        }
        let mut data = vec![0u64; (need as usize).div_ceil(8)];
        // SAFETY: `data` is at least `need` bytes, 8-byte aligned.
        let st = unsafe { PerfQueryCounterData(q.0, data.as_mut_ptr().cast::<PERF_DATA_HEADER>(), need, &mut need) };
        if st != ERROR_SUCCESS {
            return Err(format!("thermal zone counters could not be read (error {st})"));
        }
        // SAFETY: plain bytes of the u64 buffer.
        let bytes =
            unsafe { std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), (need as usize).min(data.len() * 8)) };
        Ok(parse_counter_data(bytes).into_iter().next().unwrap_or_default())
    }
}

// ───────────────────────────── storage ─────────────────────────────

mod storage {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives,
        GetVolumeInformationW, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        DISK_PERFORMANCE, IOCTL_DISK_PERFORMANCE, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
        STORAGE_PROPERTY_ID, STORAGE_PROPERTY_QUERY, StorageDeviceProperty, StorageDeviceSeekPenaltyProperty,
        VOLUME_DISK_EXTENTS,
    };

    use super::{DiskStats, MAX_VOLUMES, MediaKind, VolumeStats, active_pct, ascii_at, bus_label, from_wide, rate};
    use crate::util::win::{OwnedHandle, wide};

    /// ntddvol.h: CTL_CODE(IOCTL_VOLUME_BASE 'V', 0, METHOD_BUFFERED, FILE_ANY_ACCESS) — not in
    /// windows-sys.
    const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;

    struct Disk {
        handle: OwnedHandle,
        model: String,
        media: MediaKind,
        bus: String,
    }

    #[derive(Default)]
    pub struct Volumes {
        volumes: Vec<(VolumeStats, Option<u32>)>,
        disks: BTreeMap<u32, Disk>,
    }

    /// Open a device with NO access rights: enough for the query IOCTLs used here, never touches
    /// the media and needs no administrator rights.
    fn open_device(path: &str) -> Option<OwnedHandle> {
        let p = wide(path);
        // SAFETY: NUL-terminated path; plain CreateFileW with no access rights.
        let h = unsafe {
            CreateFileW(
                p.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        (h != INVALID_HANDLE_VALUE).then(|| OwnedHandle(h))
    }

    /// DeviceIoControl with an optional input and an output buffer; returns bytes written.
    fn ioctl<I>(h: &OwnedHandle, code: u32, input: Option<&I>, out: &mut [u8]) -> Option<usize> {
        let mut returned = 0u32;
        let (ip, il) = match input {
            Some(i) => ((i as *const I).cast(), std::mem::size_of::<I>() as u32),
            None => (std::ptr::null(), 0),
        };
        // SAFETY: valid handle; the buffers are valid for the lengths passed; synchronous call.
        let ok = unsafe {
            DeviceIoControl(
                h.raw(),
                code,
                ip,
                il,
                out.as_mut_ptr().cast(),
                out.len() as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(returned as usize)
    }

    fn property(h: &OwnedHandle, id: STORAGE_PROPERTY_ID, out: &mut [u8]) -> Option<usize> {
        let q = STORAGE_PROPERTY_QUERY { PropertyId: id, QueryType: PropertyStandardQuery, AdditionalParameters: [0] };
        ioctl(h, IOCTL_STORAGE_QUERY_PROPERTY, Some(&q), out)
    }

    /// Read a plain-data struct from the start of `buf` (zero-padded when shorter). Only for
    /// structs whose fields are all integers (VOLUME_DISK_EXTENTS, DISK_PERFORMANCE): any byte
    /// pattern is a valid value of those.
    fn read_struct<T: Copy>(buf: &[u8]) -> T {
        let mut v = std::mem::MaybeUninit::<T>::zeroed();
        let n = buf.len().min(std::mem::size_of::<T>());
        // SAFETY: copying at most size_of::<T>() bytes into zero-initialized storage of an
        // integer-only Win32 struct (callers never use it for structs with bool/enum fields).
        unsafe {
            std::ptr::copy_nonoverlapping(buf.as_ptr(), v.as_mut_ptr().cast::<u8>(), n);
            v.assume_init()
        }
    }

    fn disk_number(letter: char) -> Option<u32> {
        let h = open_device(&format!(r"\\.\{letter}:"))?;
        let mut buf = [0u8; 256]; // room for several extents (spanned / striped volumes)
        let n = ioctl::<u8>(&h, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, None, &mut buf)?;
        let e: VOLUME_DISK_EXTENTS = read_struct(&buf[..n]);
        (e.NumberOfDiskExtents > 0).then_some(e.Extents[0].DiskNumber)
    }

    fn volume_label(root: &[u16]) -> String {
        let mut name = [0u16; 261];
        // SAFETY: NUL-terminated root; `name` is writable for its length; other outputs unused.
        let ok = unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                name.as_mut_ptr(),
                name.len() as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
            )
        };
        if ok == 0 { String::new() } else { super::clean_name(&from_wide(&name)) }
    }

    impl Volumes {
        /// Every fixed / removable volume with media, and an open handle to each disk behind them.
        pub fn open() -> Volumes {
            let mut v = Volumes::default();
            // SAFETY: plain query.
            let mask = unsafe { GetLogicalDrives() };
            for i in 0..26u8 {
                if mask & (1 << i) == 0 || v.volumes.len() >= MAX_VOLUMES {
                    continue;
                }
                let letter = char::from(b'A' + i);
                let root = wide(&format!(r"{letter}:\"));
                // SAFETY: NUL-terminated root path.
                let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
                if kind != DRIVE_FIXED && kind != DRIVE_REMOVABLE {
                    continue; // network, optical, RAM disks
                }
                let (mut total, mut free) = (0u64, 0u64);
                // SAFETY: NUL-terminated root; writable outputs; the caller-quota output is unused.
                if unsafe { GetDiskFreeSpaceExW(root.as_ptr(), std::ptr::null_mut(), &mut total, &mut free) } == 0
                    || total == 0
                {
                    continue; // no media (card readers), not mounted
                }
                let stats =
                    VolumeStats { letter: letter.to_string(), label: volume_label(&root), total, free, disk: None };
                let disk = disk_number(letter);
                if let Some(n) = disk
                    && !v.disks.contains_key(&n)
                    && let Some(h) = open_device(&format!(r"\\.\PhysicalDrive{n}"))
                {
                    v.disks.insert(
                        n,
                        Disk { handle: h, model: String::new(), media: MediaKind::Unknown, bus: String::new() },
                    );
                }
                v.volumes.push((stats, disk));
            }
            v
        }

        /// Model, bus and SSD/HDD of every disk — one-off (cached descriptor data; no command to
        /// the media, no SMART / temperature pass-through).
        pub fn read_static(&mut self) {
            for d in self.disks.values_mut() {
                let mut buf = vec![0u8; 1024];
                // STORAGE_DEVICE_DESCRIPTOR fields read straight from the bytes (its BOOLEAN fields are
                // `bool` in windows-sys, which arbitrary driver bytes must not become):
                // VendorIdOffset @12, ProductIdOffset @16, BusType @28.
                if let Some(n) = property(&d.handle, StorageDeviceProperty, &mut buf)
                    && n >= 32
                {
                    let b = &buf[..n];
                    let vendor = super::u32_at(b, 12).and_then(|o| ascii_at(b, o)).unwrap_or_default();
                    let product = super::u32_at(b, 16).and_then(|o| ascii_at(b, o)).unwrap_or_default();
                    d.model = if vendor.is_empty()
                        || product.to_ascii_lowercase().starts_with(&vendor.to_ascii_lowercase())
                    {
                        product
                    } else {
                        format!("{vendor} {product}")
                    };
                    d.bus = super::u32_at(b, 28).map_or("", |v| bus_label(v as i32)).to_string();
                }
                // DEVICE_SEEK_PENALTY_DESCRIPTOR: IncursSeekPenalty is the BOOLEAN byte @8.
                let mut sp = [0u8; 16];
                if let Some(n) = property(&d.handle, StorageDeviceSeekPenaltyProperty, &mut sp)
                    && n >= 9
                {
                    d.media = if sp[8] != 0 { MediaKind::Hdd } else { MediaKind::Ssd };
                }
            }
        }

        /// `DISK_PERFORMANCE` of every disk.
        pub fn perf(&self) -> BTreeMap<u32, DISK_PERFORMANCE> {
            let mut out = BTreeMap::new();
            for (n, d) in &self.disks {
                let mut buf = [0u8; std::mem::size_of::<DISK_PERFORMANCE>()];
                if let Some(len) = ioctl::<u8>(&d.handle, IOCTL_DISK_PERFORMANCE, None, &mut buf)
                    && len >= std::mem::size_of::<DISK_PERFORMANCE>()
                {
                    out.insert(*n, read_struct::<DISK_PERFORMANCE>(&buf));
                }
            }
            out
        }

        pub fn results(
            &self,
            t0: &BTreeMap<u32, DISK_PERFORMANCE>,
            t1: &BTreeMap<u32, DISK_PERFORMANCE>,
            elapsed: Duration,
        ) -> Vec<VolumeStats> {
            self.volumes
                .iter()
                .map(|(v, disk)| {
                    let mut v = v.clone();
                    if let Some(n) = disk
                        && let Some(d) = self.disks.get(n)
                    {
                        let mut ds = DiskStats {
                            number: *n,
                            model: d.model.clone(),
                            media: d.media,
                            bus: d.bus.clone(),
                            ..Default::default()
                        };
                        if let (Some(a), Some(b)) = (t0.get(n), t1.get(n)) {
                            ds.active_pct = active_pct(b.IdleTime - a.IdleTime, b.QueryTime - a.QueryTime);
                            ds.read_bps = Some(rate((b.BytesRead - a.BytesRead).max(0) as u64, elapsed));
                            ds.write_bps = Some(rate((b.BytesWritten - a.BytesWritten).max(0) as u64, elapsed));
                        }
                        v.disk = Some(ds);
                    }
                    v
                })
                .collect()
        }
    }
}

// ───────────────────────────── network ─────────────────────────────

mod net {
    use std::time::Duration;

    use windows_sys::Win32::NetworkManagement::IpHelper::{
        FreeMibTable, GetIfTable2Ex, MIB_IF_ROW2, MIB_IF_TABLE2, MibIfTableNormal,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;

    use super::{MAX_ADAPTERS, NetStats, clean_name, from_wide, if_kind, rate};

    /// MIB_IF_ROW2.InterfaceAndOperStatusFlags bits.
    const HARDWARE: u8 = 0x01;
    const FILTER: u8 = 0x02;

    #[derive(Clone, Debug)]
    pub struct Row {
        luid: u64,
        name: String,
        kind: &'static str,
        in_octets: u64,
        out_octets: u64,
        link: u64,
    }

    /// Hardware adapters that are up (Wi-Fi, Ethernet, mobile broadband).
    pub fn snapshot() -> Result<Vec<Row>, String> {
        let mut t: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        // SAFETY: `t` receives a table that is freed with FreeMibTable below.
        let st = unsafe { GetIfTable2Ex(MibIfTableNormal, &mut t) };
        if st != 0 || t.is_null() {
            return Err(format!("interface counters unavailable (error {st})"));
        }
        // SAFETY: GetIfTable2Ex returned a table of NumEntries rows.
        let rows = unsafe {
            std::slice::from_raw_parts(std::ptr::addr_of!((*t).Table).cast::<MIB_IF_ROW2>(), (*t).NumEntries as usize)
        };
        let out = rows
            .iter()
            .filter(|r| {
                let f = r.InterfaceAndOperStatusFlags._bitfield;
                f & HARDWARE != 0 && f & FILTER == 0 && r.OperStatus == IfOperStatusUp
            })
            .map(|r| Row {
                // SAFETY: NET_LUID_LH is a 64-bit union; Value covers all of it.
                luid: unsafe { r.InterfaceLuid.Value },
                name: clean_name(&from_wide(&r.Alias)),
                kind: if_kind(r.Type),
                in_octets: r.InOctets,
                out_octets: r.OutOctets,
                link: r.ReceiveLinkSpeed.max(r.TransmitLinkSpeed),
            })
            .collect();
        // SAFETY: the table from GetIfTable2Ex, freed once.
        unsafe { FreeMibTable(t.cast()) };
        Ok(out)
    }

    pub fn results(t0: &[Row], t1: &[Row], elapsed: Duration) -> Vec<NetStats> {
        let mut out: Vec<NetStats> = t1
            .iter()
            .filter_map(|b| {
                let a = t0.iter().find(|a| a.luid == b.luid)?;
                Some(NetStats {
                    name: if b.name.is_empty() { b.kind.to_string() } else { b.name.clone() },
                    kind: b.kind.to_string(),
                    sent_bps: rate(b.out_octets.saturating_sub(a.out_octets), elapsed),
                    received_bps: rate(b.in_octets.saturating_sub(a.in_octets), elapsed),
                    link_bps: b.link,
                })
            })
            .collect();
        // busiest first
        out.sort_by(|x, y| (y.sent_bps + y.received_bps).total_cmp(&(x.sent_bps + x.received_bps)));
        out.truncate(MAX_ADAPTERS);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_formula_subtracts_idle_from_kernel_time() {
        // 1000 units of time: 600 idle (inside kernel 700), 100 kernel busy, 300 user
        let (total, user, kernel) = cpu_percentages(600, 700, 300).unwrap();
        assert!((total - 40.0).abs() < 1e-9 && (user - 30.0).abs() < 1e-9 && (kernel - 10.0).abs() < 1e-9);
        assert_eq!(cpu_percentages(0, 0, 0), None);
        // idle can never exceed kernel time (counter glitch): clamped
        let (total, _, kernel) = cpu_percentages(900, 500, 500).unwrap();
        assert!((total - 50.0).abs() < 1e-9 && kernel == 0.0);
        assert_eq!(cpu_percentages(0, 100, 0), Some((100.0, 0.0, 100.0)));
    }

    #[test]
    fn engine_and_disk_formulas() {
        let s = Duration::from_secs(1);
        assert!((engine_utilization(1_100_000, s) - 11.0).abs() < 1e-9); // 110 ms busy in 1 s
        assert_eq!(engine_utilization(20_000_000, s), 100.0, "clamped");
        assert_eq!(engine_utilization(-5, s), 0.0);
        assert_eq!(engine_utilization(5, Duration::ZERO), 0.0);
        assert!((active_pct(9_800_000, 10_000_000).unwrap() - 2.0).abs() < 1e-9);
        assert_eq!(active_pct(0, 0), None);
        assert_eq!(active_pct(20, 10), Some(0.0));
        assert_eq!(rate(1500, Duration::from_millis(500)), 3000.0);
        assert_eq!(rate(1, Duration::ZERO), 0.0);
    }

    #[test]
    fn temperatures() {
        assert!((celsius_to_fahrenheit(65.8) - 150.44).abs() < 1e-9);
        assert!((kelvin_to_celsius(348.15) - 75.0).abs() < 1e-9);
        assert!((celsius_to_fahrenheit(75.0) - 167.0).abs() < 1e-9);
        assert_eq!(plausible_temp(49.0), Some(49.0));
        assert_eq!(plausible_temp(0.0), None);
        assert_eq!(plausible_temp(-273.15), None);
        assert_eq!(plausible_temp(500.0), None);
        assert_eq!(plausible_temp(f64::NAN), None);
    }

    #[test]
    fn labels() {
        assert_eq!(bus_label(8), "RAID");
        assert_eq!(bus_label(17), "NVMe");
        assert_eq!(bus_label(11), "", "SATA needs no tag");
        assert_eq!(if_kind(71), "Wi-Fi");
        assert_eq!(if_kind(6), "Ethernet");
        assert_eq!(if_kind(53), "Network");
        assert_eq!(engine_type_name(1), "3D");
        assert_eq!(engine_type_name(2), "Video Decode");
        assert_eq!(engine_type_name(0), "");
    }

    #[test]
    fn descriptor_strings() {
        let mut buf = vec![0u8; 64];
        buf[40..46].copy_from_slice(b"WD_BLK");
        buf[50..58].copy_from_slice(b"  NVMe  ");
        assert_eq!(ascii_at(&buf, 40).as_deref(), Some("WD_BLK"));
        assert_eq!(ascii_at(&buf, 50).as_deref(), Some("NVMe"));
        assert_eq!(ascii_at(&buf, 0), None, "offset 0 = not present");
        assert_eq!(ascii_at(&buf, 64), None);
        assert_eq!(ascii_at(&buf, 30), None, "empty");
    }

    #[test]
    fn helper_output_is_parsed_and_sanitized() {
        let r = PerfReport {
            sample_ms: 1003,
            cpu: Some(CpuStats { total_pct: 140.0, user_pct: f64::NAN, ..Default::default() }),
            gpus: vec![GpuStats {
                name: "NVIDIA\u{7}GeForce   RTX".into(),
                utilization_pct: -1.0,
                temperature_c: Some(900.0),
                busiest_engine: Some("".into()),
                ..Default::default()
            }],
            volumes: vec![
                VolumeStats { letter: "c".into(), total: 10, free: 20, ..Default::default() },
                VolumeStats { letter: "1".into(), ..Default::default() },
            ],
            ..Default::default()
        };
        // NaN / out-of-range values are cleaned (the helper does this before printing) ...
        let clean = sanitize(r.clone());
        let c = clean.cpu.clone().unwrap();
        assert_eq!((c.total_pct, c.user_pct), (100.0, 0.0));
        // ... and a raw NaN reaching JSON becomes `null`, which is rejected as a whole
        assert_eq!(parse_helper_output(&serde_json::to_string(&r).unwrap()), None);
        let line = serde_json::to_string(&clean).unwrap();
        let p = parse_helper_output(&format!("noise\n{line}\r\n")).unwrap();
        assert_eq!(p.cpu.unwrap().total_pct, 100.0);
        assert_eq!(p.gpus[0].name, "NVIDIA GeForce RTX");
        assert_eq!(
            (p.gpus[0].utilization_pct, p.gpus[0].temperature_c, p.gpus[0].busiest_engine.clone()),
            (0.0, None, None)
        );
        assert_eq!(p.volumes.len(), 1, "invalid drive letters are dropped");
        assert_eq!((p.volumes[0].letter.as_str(), p.volumes[0].free), ("C", 10));
        assert_eq!(parse_helper_output("not json"), None);
        assert_eq!(parse_helper_output("{\"cpu\":5}"), None, "wrong types are rejected");
        // unknown fields from a newer helper are ignored, missing ones defaulted
        assert_eq!(parse_helper_output("{\"future\":1}"), Some(PerfReport::default()));
    }

    /// A synthetic PerfQueryCounterData answer: two counters; the first with two instances
    /// (u32 values), the second an error block.
    #[test]
    fn counter_data_parser() {
        let mut b = vec![0u8; 48];
        let push32 = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_le_bytes());
        // counter 1: header (status 0, type MULTIPLE_INSTANCES, size, reserved)
        let c1 = b.len();
        for v in [0u32, 4, 0, 0] {
            push32(&mut b, v);
        }
        push32(&mut b, 0); // PERF_MULTI_INSTANCES.dwTotalSize (unused)
        push32(&mut b, 2); // dwInstances
        for (id, kelvin) in [(0u32, 3480u32), (1, 3392)] {
            push32(&mut b, 16); // PERF_INSTANCE_HEADER.Size: header (8) + "*\0" padded (8)
            push32(&mut b, id);
            b.extend_from_slice(&[b'T', 0, b'Z', 0, 0, 0, 0, 0]);
            push32(&mut b, 4); // PERF_COUNTER_DATA.dwDataSize
            push32(&mut b, 16); // dwSize: 8 + value padded to 8
            push32(&mut b, kelvin);
            push32(&mut b, 0);
        }
        let size1 = (b.len() - c1) as u32;
        b[c1 + 8..c1 + 12].copy_from_slice(&size1.to_le_bytes());
        // counter 2: an error block (status 2), header only
        for v in [2u32, 0, 16, 0] {
            push32(&mut b, v);
        }
        let total = b.len() as u32;
        b[0..4].copy_from_slice(&total.to_le_bytes());
        b[4..8].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(parse_counter_data(&b), vec![vec![3480, 3392], vec![]]);
        // truncated / garbage input never panics or reads out of bounds
        for cut in 0..b.len() {
            let _ = parse_counter_data(&b[..cut]);
        }
        assert_eq!(parse_counter_data(&[0xFF; 64]), Vec::<Vec<u64>>::new());
    }

    #[test]
    fn counter_name_table_parser() {
        let mut b = Vec::new();
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&2u32.to_le_bytes());
        let names = ["Temperature", "High Precision Temperature"];
        let mut strings = Vec::new();
        let first = 8 + 2 * 8;
        let mut offsets = Vec::new();
        for n in names {
            offsets.push(first + strings.len());
            for u in n.encode_utf16().chain([0]) {
                strings.extend_from_slice(&u.to_le_bytes());
            }
        }
        for (id, off) in [(0u32, offsets[0]), (3u32, offsets[1])] {
            b.extend_from_slice(&id.to_le_bytes());
            b.extend_from_slice(&(off as u32).to_le_bytes());
        }
        b.extend_from_slice(&strings);
        assert_eq!(
            parse_counter_names(&b),
            vec![(0, "Temperature".to_string()), (3, "High Precision Temperature".to_string())]
        );
        assert!(parse_counter_names(&b[..10]).is_empty());
    }

    #[test]
    fn memory_and_volume_helpers() {
        let m = MemoryStats { total: 200, available: 50, ..Default::default() };
        assert_eq!((m.used(), m.used_pct()), (150, 75.0));
        assert_eq!(MemoryStats::default().used_pct(), 0.0);
        let v = VolumeStats { total: 1000, free: 180, ..Default::default() };
        assert_eq!((v.used(), v.used_pct()), (820, 82.0));
    }

    /// Runs `f` while a watchdog thread asks for 2 ms sleeps and records the longest gap between
    /// its wake-ups: a value far above ~16 ms means the whole machine stalled during `f`.
    fn with_stall_monitor<T>(name: &str, f: impl FnOnce() -> T) -> T {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        let stop = Arc::new(AtomicBool::new(false));
        let worst = Arc::new(AtomicU64::new(0));
        let (s, w) = (stop.clone(), worst.clone());
        let watchdog = std::thread::spawn(move || {
            let mut last = Instant::now();
            while !s.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(2));
                let gap = last.elapsed().as_micros() as u64;
                w.fetch_max(gap, Ordering::Relaxed);
                last = Instant::now();
            }
        });
        std::thread::sleep(Duration::from_millis(50));
        let t = Instant::now();
        let out = f();
        let took = t.elapsed();
        std::thread::sleep(Duration::from_millis(50));
        stop.store(true, Ordering::Relaxed);
        let _ = watchdog.join();
        let worst_ms = worst.load(Ordering::Relaxed) as f64 / 1000.0;
        println!("[{name}] took {took:?}; longest scheduler gap {worst_ms:.1} ms");
        assert!(worst_ms < 500.0, "{name}: the machine stalled for {worst_ms:.0} ms");
        out
    }

    /// Live, read-only, stage 1: CPU, memory and network counters. Ignored by default; run ONE
    /// stage at a time: `cargo test --lib sys::perf::tests::live_1 -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_1_cpu_memory_network() {
        with_stall_monitor("cpu/memory/network", || {
            let a = cpu::times().expect("GetSystemTimes");
            let n0 = net::snapshot().expect("GetIfTable2Ex");
            std::thread::sleep(Duration::from_millis(500));
            let b = cpu::times().expect("GetSystemTimes");
            let n1 = net::snapshot().expect("GetIfTable2Ex");
            println!("cpu: {:?}", cpu_percentages(b.idle - a.idle, b.kernel - a.kernel, b.user - a.user));
            println!("memory: {:?}", cpu::memory());
            println!("counts: {:?}, cpus {}", cpu::counts(), cpu::logical_cpus());
            for n in net::results(&n0, &n1, Duration::from_millis(500)) {
                println!(
                    "net: {} ({}) sent {:.0} B/s received {:.0} B/s link {}",
                    n.name, n.kind, n.sent_bps, n.received_bps, n.link_bps
                );
            }
        });
    }

    /// Live, read-only, stage 2: volumes, disk descriptors and disk performance counters.
    #[test]
    #[ignore]
    fn live_2_storage() {
        with_stall_monitor("storage", || {
            let mut s = storage::Volumes::open();
            let p0 = s.perf();
            s.read_static();
            std::thread::sleep(Duration::from_millis(500));
            let p1 = s.perf();
            for v in s.results(&p0, &p1, Duration::from_millis(500)) {
                println!("{}: {:?} total {} free {} disk {:?}", v.letter, v.label, v.total, v.free, v.disk);
            }
        });
    }

    /// Live, read-only, stage 3: GPU adapters, engines, memory segments and temperature.
    #[test]
    #[ignore]
    fn live_3_gpu() {
        with_stall_monitor("gpu", || {
            let mut g = gpu::Adapters::open().expect("D3DKMTEnumAdapters2");
            let t0 = g.running_times();
            let at = Instant::now();
            g.read_static();
            std::thread::sleep(Duration::from_millis(500));
            let t1 = g.running_times();
            for s in g.results(&t0, &t1, at.elapsed()) {
                println!("{s:?}");
            }
        });
    }

    /// Live, read-only, stage 5: the ACPI thermal zones alone (one PDH read).
    #[test]
    #[ignore]
    fn live_5_thermal_zones() {
        let z = with_stall_monitor("thermal zones", thermal::zones);
        println!("thermal zones: {z:?}");
    }

    /// Live, read-only, stage 6: private-memory cost of each section (in this process).
    #[test]
    #[ignore]
    fn live_6_memory_by_section() {
        let mb = |b: u64| b as f64 / 1_048_576.0;
        let (base_ws, base_peak) = own_peak_memory();
        let (p0, _) = crate::sys::sysinfo::process_memory();
        println!(
            "start: private {:.2} MB, peak ws {:.2} MB, peak private {:.2} MB",
            mb(p0),
            mb(base_ws),
            mb(base_peak)
        );
        let mut last = p0;
        let mut step = |name: &str| {
            let (p, _) = crate::sys::sysinfo::process_memory();
            println!(
                "{name:<12} +{:.2} MB private (now {:.2} MB, peak {:.2} MB)",
                mb(p.saturating_sub(last)),
                mb(p),
                mb(own_peak_memory().1)
            );
            last = p;
        };
        let _ = cpu::times();
        let _ = cpu::memory();
        step("cpu/memory");
        let _ = net::snapshot();
        step("network");
        let mut s = storage::Volumes::open();
        s.read_static();
        let _ = s.perf();
        step("storage");
        let mut g = gpu::Adapters::open().expect("gpu");
        g.read_static();
        let _ = g.running_times();
        step("gpu");
        let _ = thermal::zones();
        step("thermal");
        drop((s, g));
        step("released");
    }

    /// Live, read-only, stage 4: the whole helper path in this process.
    #[test]
    #[ignore]
    fn live_4_full_snapshot() {
        let r = with_stall_monitor("full snapshot", || collect(Duration::from_millis(1000)));
        println!("{}", serde_json::to_string_pretty(&r).unwrap());
        assert!(r.cpu.is_some() && r.memory.is_some());
    }
}
