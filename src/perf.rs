//! Per-run performance telemetry (E5.2):
//!
//! - **Frame pacing (FPS, 1% low, frametime avg/p50/p95/p99/max, stalls):**
//!   - Primary: real-time **DXGI ETW** (`Microsoft-Windows-DXGI` Present events,
//!     the same provider PresentMon uses), filtered by the run's PIDs. Requires
//!     Administrator rights or membership in the `Performance Log Users` group.
//!   - Non-admin fallback: **WGC frame arrival timing** (`src/wgc.rs`, using
//!     DWM's `SystemRelativeTime` 100 ns clock per window) + **DWM composition
//!     timing** (`DwmGetCompositionTimingInfo`). Works cleanly for a standard,
//!     non-elevated agent and explains clearly when ETW is unavailable.
//! - **GPU utilization and VRAM per process:** PDH counters
//!   (`\GPU Process Memory(*)\Dedicated Usage`, `\GPU Process Memory(*)\Shared Usage`,
//!   `\GPU Engine(*)\Utilization Percentage`) using English counter names so
//!   localized Windows installs work identically, without Administrator rights.
//! - **Present vs capture correlation:** combines WGC health, ETW presents (when
//!   available), DWM composition, `IsHungAppWindow`, GPU utilization, and last
//!   input time to distinguish "the app stopped presenting" from "vink stopped
//!   capturing".

use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex, Once};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, HWND};
use windows::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo};
use windows::Win32::System::Diagnostics::Etw::{
    CONTROLTRACE_HANDLE, CloseTrace, ControlTraceW, EVENT_CONTROL_CODE_ENABLE_PROVIDER,
    EVENT_RECORD, EVENT_TRACE_CONTROL_STOP, EVENT_TRACE_LOGFILEW, EVENT_TRACE_PROPERTIES,
    EVENT_TRACE_REAL_TIME_MODE, EnableTraceEx2, OpenTraceW, PROCESS_TRACE_MODE_EVENT_RECORD,
    PROCESS_TRACE_MODE_REAL_TIME, ProcessTrace, QueryAllTracesW, StartTraceW,
    TRACE_LEVEL_INFORMATION, WNODE_FLAG_TRACED_GUID,
};
use windows::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE,
    PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery,
    PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW, QueryPerformanceFrequency,
};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsIconic, IsWindow};
use windows::core::{GUID, PCWSTR, PWSTR, w};

/// `INVALID_PROCESSTRACE_HANDLE` (`(TRACEHANDLE)-1` on 64-bit Windows).
const INVALID_PROCESSTRACE_HANDLE_VAL: u64 = u64::MAX;

/// `Microsoft-Windows-DXGI` ETW provider (`{CA11C036-0102-4A2D-A6AD-F03CFED5D3C9}`).
const DXGI_PROVIDER_GUID: GUID = GUID::from_u128(0xca11c036_0102_4a2d_a6ad_f03cfed5d3c9);
/// DXGI ETW event IDs for Present start (Present_Start = 42, PresentMultiplaneOverlay_Start = 55).
const DXGI_PRESENT_START_IDS: [u16; 2] = [42, 55];
/// Name of the agent's real-time DXGI session. It is fixed so a restarted
/// agent reclaims the session a killed one left running: ETW sessions outlive
/// their process, and a leaked one keeps its provider enabled with no consumer.
const ETW_SESSION_NAME: &str = "vink-dxgi-etw";
/// Default stall threshold in milliseconds.
pub const DEFAULT_STALL_MS: f64 = 100.0;
/// Maximum ETW timestamps kept per PID.
const ETW_HISTORY_PER_PID: usize = 4096;
/// Maximum PIDs tracked in the ETW table.
const ETW_MAX_PIDS: usize = 64;
/// Minimum interval between PDH query collections.
const PDH_MIN_INTERVAL: Duration = Duration::from_millis(350);

// ---------------------------------------------------------------------------
// Public report types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrametimeSummary {
    pub avg: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StallSummary {
    pub count: usize,
    pub threshold_ms: f64,
    pub longest_ms: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GpuUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vram_dedicated_mb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vram_shared_mb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_util_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdh_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresentVsCapture {
    /// Classification: `"presenting"`, `"app_stopped_presenting"`, `"app_hung"`,
    /// `"vink_capture_failed"`, `"vink_capture_stalled"`, `"window_minimized"`,
    /// `"awaiting_first_frame"`, `"no_visible_window"`, or `"process_exited"`.
    pub diagnosis: String,
    pub capture_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_hwnd: Option<isize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_present_ago_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_capture_frame_ago_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_capture_read_ago_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_input_ago_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dwm_refresh_hz: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PerfSnapshot {
    /// `"etw_dxgi"`, `"wgc_frame_timing"`, or `"none"`.
    pub timing_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etw_note: Option<String>,
    pub sample_frames: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps_avg: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps_1pct_low: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frametime_ms: Option<FrametimeSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stalls: Option<StallSummary>,
    pub gpu: GpuUsage,
    pub present_vs_capture: PresentVsCapture,
}

// ---------------------------------------------------------------------------
// Input timestamp correlation
// ---------------------------------------------------------------------------

static LAST_INPUT: Mutex<Option<HashMap<u32, Instant>>> = Mutex::new(None);

/// Records that the agent just sent input to `pid` (used to correlate input ->
/// present -> capture).
pub fn note_input_for_pid(pid: u32) {
    let mut guard = LAST_INPUT.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    if map.len() > 256 {
        let now = Instant::now();
        map.retain(|_, t| now.saturating_duration_since(*t) < Duration::from_secs(600));
    }
    map.insert(pid, Instant::now());
}

/// Records that the agent just sent input to `hwnd`.
pub fn note_input_for_hwnd(hwnd: isize) {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid)) };
    if pid != 0 {
        note_input_for_pid(pid);
    }
}

/// Records that the agent just sent input to a process named `process_name`.
pub fn note_input_for_process(process_name: &str) {
    for pid in crate::process::find_pids_in_current_session(process_name) {
        note_input_for_pid(pid);
    }
}

fn last_input_ago_ms(pids: &[u32]) -> Option<u64> {
    let guard = LAST_INPUT.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.as_ref()?;
    let newest = pids.iter().filter_map(|p| map.get(p)).max()?;
    Some(
        Instant::now()
            .saturating_duration_since(*newest)
            .as_millis() as u64,
    )
}

// ---------------------------------------------------------------------------
// ETW DXGI Present telemetry (best-effort when permitted)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum EtwStatus {
    NotStarted,
    Active,
    Unavailable(String),
}

struct EtwState {
    status: EtwStatus,
    qpc_freq: f64,
    /// Per-PID ring of `(qpc_timestamp, wall_instant)`.
    presents: HashMap<u32, VecDeque<(i64, Instant)>>,
    totals: HashMap<u32, u64>,
    last_present: HashMap<u32, Instant>,
    /// Every event the session delivered, of any provider.
    events_seen: u64,
    /// DXGI Present events from any process.
    presents_seen: u64,
}

static ETW_STATE: Mutex<Option<EtwState>> = Mutex::new(None);

fn etw_state() -> std::sync::MutexGuard<'static, Option<EtwState>> {
    ETW_STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn qpc_frequency() -> f64 {
    let mut freq = 0i64;
    unsafe {
        let _ = QueryPerformanceFrequency(&mut freq);
    }
    if freq > 0 { freq as f64 } else { 10_000_000.0 }
}

unsafe extern "system" fn on_etw_event(record: *mut EVENT_RECORD) {
    if record.is_null() {
        return;
    }
    let rec = unsafe { &*record };
    let mut guard = etw_state();
    let Some(state) = guard.as_mut() else {
        return;
    };
    state.events_seen += 1;
    if rec.EventHeader.ProviderId != DXGI_PROVIDER_GUID {
        return;
    }
    let id = rec.EventHeader.EventDescriptor.Id;
    if !DXGI_PRESENT_START_IDS.contains(&id) {
        return;
    }
    state.presents_seen += 1;
    let pid = rec.EventHeader.ProcessId;
    let qpc = rec.EventHeader.TimeStamp;
    let now = Instant::now();
    if !state.presents.contains_key(&pid) && state.presents.len() >= ETW_MAX_PIDS {
        // Evict the stalest PID entry.
        if let Some(oldest_pid) = state
            .last_present
            .iter()
            .min_by_key(|(_, t)| *t)
            .map(|(p, _)| *p)
        {
            state.presents.remove(&oldest_pid);
            state.totals.remove(&oldest_pid);
            state.last_present.remove(&oldest_pid);
        }
    }
    let ring = state.presents.entry(pid).or_default();
    if ring.len() >= ETW_HISTORY_PER_PID {
        ring.pop_front();
    }
    ring.push_back((qpc, now));
    *state.totals.entry(pid).or_insert(0) += 1;
    state.last_present.insert(pid, now);
}

/// Allocates a properly sized buffer holding `EVENT_TRACE_PROPERTIES` + room
/// for the session name.
fn etw_properties_buf(name_utf16_len: usize) -> Vec<u8> {
    let base = std::mem::size_of::<EVENT_TRACE_PROPERTIES>();
    let total = base + (name_utf16_len + 16) * std::mem::size_of::<u16>();
    let mut buf = vec![0u8; total];
    let props = unsafe { &mut *(buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES) };
    props.Wnode.BufferSize = total as u32;
    props.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
    props.Wnode.ClientContext = 1; // QPC clock resolution
    props.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
    props.LoggerNameOffset = base as u32;
    buf
}

/// Stops the per-PID `vink-dxgi-etw-<pid>` sessions earlier agents started.
/// Nothing stopped them when their agent was killed, so they kept the DXGI
/// provider enabled with no consumer until the next reboot.
fn stop_legacy_sessions() {
    const MAX_SESSIONS: usize = 64;
    const NAME_CHARS: usize = 1024;
    let mut bufs: Vec<Vec<u8>> = (0..MAX_SESSIONS)
        .map(|_| {
            let mut b = etw_properties_buf(NAME_CHARS);
            let base = std::mem::size_of::<EVENT_TRACE_PROPERTIES>();
            let props = unsafe { &mut *(b.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES) };
            props.LogFileMode = Default::default();
            props.Wnode.Flags = Default::default();
            props.Wnode.ClientContext = 0;
            // Room for two names of NAME_CHARS / 2 UTF-16 units: logger, then log file.
            props.LoggerNameOffset = base as u32;
            props.LogFileNameOffset = (base + NAME_CHARS) as u32;
            b
        })
        .collect();
    let mut ptrs: Vec<*mut EVENT_TRACE_PROPERTIES> = bufs
        .iter_mut()
        .map(|b| b.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES)
        .collect();
    let mut count = 0u32;
    if unsafe { QueryAllTracesW(&mut ptrs, &mut count) } != ERROR_SUCCESS {
        return;
    }
    let prefix = format!("{ETW_SESSION_NAME}-");
    for buf in bufs.iter().take(count as usize) {
        let props = unsafe { &*(buf.as_ptr() as *const EVENT_TRACE_PROPERTIES) };
        let offset = props.LoggerNameOffset as usize;
        if offset == 0 || offset >= buf.len() {
            continue;
        }
        let units: Vec<u16> = buf[offset..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .take_while(|&u| u != 0)
            .collect();
        let name = String::from_utf16_lossy(&units);
        if !is_legacy_session_name(&name, &prefix) {
            continue;
        }
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut stop_buf = etw_properties_buf(wide.len());
        let err = unsafe {
            ControlTraceW(
                CONTROLTRACE_HANDLE::default(),
                PCWSTR(wide.as_ptr()),
                stop_buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES,
                EVENT_TRACE_CONTROL_STOP,
            )
        };
        eprintln!("[vink-agent] stopped leaked ETW session {name} ({})", err.0);
    }
}

/// `vink-dxgi-etw-<digits>`: the per-PID name agents used before the session
/// name became fixed.
fn is_legacy_session_name(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()))
}

fn start_etw_thread() {
    stop_legacy_sessions();
    let mut name_wide: Vec<u16> = ETW_SESSION_NAME
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut props_buf = etw_properties_buf(name_wide.len());
    let mut session_handle = CONTROLTRACE_HANDLE::default();

    let mut err = unsafe {
        StartTraceW(
            &mut session_handle,
            PCWSTR(name_wide.as_ptr()),
            props_buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES,
        )
    };
    if err == ERROR_ALREADY_EXISTS {
        let mut stop_buf = etw_properties_buf(name_wide.len());
        let _ = unsafe {
            ControlTraceW(
                CONTROLTRACE_HANDLE::default(),
                PCWSTR(name_wide.as_ptr()),
                stop_buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES,
                EVENT_TRACE_CONTROL_STOP,
            )
        };
        props_buf = etw_properties_buf(name_wide.len());
        err = unsafe {
            StartTraceW(
                &mut session_handle,
                PCWSTR(name_wide.as_ptr()),
                props_buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES,
            )
        };
    }

    if err == ERROR_ACCESS_DENIED {
        let msg = "DXGI ETW unavailable (access denied: requires Administrator or Performance Log Users group); using WGC frame timing".to_string();
        eprintln!("[vink-agent] {msg}");
        if let Some(s) = etw_state().as_mut() {
            s.status = EtwStatus::Unavailable(msg);
        }
        return;
    }
    if err != ERROR_SUCCESS {
        let msg = format!(
            "DXGI ETW unavailable (StartTraceW error {}); using WGC frame timing",
            err.0
        );
        eprintln!("[vink-agent] {msg}");
        if let Some(s) = etw_state().as_mut() {
            s.status = EtwStatus::Unavailable(msg);
        }
        return;
    }

    let enable_err = unsafe {
        EnableTraceEx2(
            session_handle,
            &DXGI_PROVIDER_GUID,
            EVENT_CONTROL_CODE_ENABLE_PROVIDER.0,
            TRACE_LEVEL_INFORMATION as u8,
            0,
            0,
            0,
            None,
        )
    };
    if enable_err != ERROR_SUCCESS {
        let msg = format!(
            "DXGI ETW provider enable failed (error {}); using WGC frame timing",
            enable_err.0
        );
        if let Some(s) = etw_state().as_mut() {
            s.status = EtwStatus::Unavailable(msg);
        }
        let mut stop_buf = etw_properties_buf(name_wide.len());
        let _ = unsafe {
            ControlTraceW(
                session_handle,
                PCWSTR::null(),
                stop_buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES,
                EVENT_TRACE_CONTROL_STOP,
            )
        };
        return;
    }

    let mut logfile = EVENT_TRACE_LOGFILEW {
        LoggerName: PWSTR(name_wide.as_mut_ptr()),
        ..Default::default()
    };
    logfile.Anonymous1.ProcessTraceMode =
        PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
    logfile.Anonymous2.EventRecordCallback = Some(on_etw_event);

    let trace_handle = unsafe { OpenTraceW(&mut logfile) };
    if trace_handle.Value == INVALID_PROCESSTRACE_HANDLE_VAL {
        let msg = "DXGI ETW OpenTraceW failed; using WGC frame timing".to_string();
        if let Some(s) = etw_state().as_mut() {
            s.status = EtwStatus::Unavailable(msg);
        }
        return;
    }

    if let Some(s) = etw_state().as_mut() {
        s.status = EtwStatus::Active;
    }
    eprintln!("[vink-agent] DXGI ETW present monitoring active");
    let err = unsafe { ProcessTrace(&[trace_handle], None, None) };
    let _ = unsafe { CloseTrace(trace_handle) };
    // Real-time processing only returns when the session stops (or fails).
    let msg = format!(
        "DXGI ETW session ended (ProcessTrace returned {}); using WGC frame timing",
        err.0
    );
    eprintln!("[vink-agent] {msg}");
    if let Some(s) = etw_state().as_mut() {
        s.status = EtwStatus::Unavailable(msg);
    }
}

/// Starts background performance telemetry (ETW probe + PDH priming) once per
/// agent. Non-fatal when ETW is denied for a standard user.
pub fn start() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        {
            let mut guard = etw_state();
            *guard = Some(EtwState {
                status: EtwStatus::NotStarted,
                qpc_freq: qpc_frequency(),
                presents: HashMap::new(),
                totals: HashMap::new(),
                last_present: HashMap::new(),
                events_seen: 0,
                presents_seen: 0,
            });
        }
        let _ = std::thread::Builder::new()
            .name("vink-etw-dxgi".into())
            .spawn(start_etw_thread);
        // Prime PDH rate counters on a background thread so the first query is instant.
        let _ = std::thread::Builder::new()
            .name("vink-pdh-prime".into())
            .spawn(|| {
                let mut guard = PDH_SAMPLER.lock().unwrap_or_else(|e| e.into_inner());
                let _ = guard.ensure_ready();
            });
    });
}

fn etw_deltas_for_pids(
    pids: &[u32],
    window: Option<Duration>,
) -> (bool, Option<String>, Vec<f64>, u64, Option<u64>) {
    let guard = etw_state();
    let Some(state) = guard.as_ref() else {
        return (
            false,
            Some("DXGI ETW not started; using WGC frame timing".into()),
            Vec::new(),
            0,
            None,
        );
    };
    match &state.status {
        EtwStatus::Unavailable(msg) => (false, Some(msg.clone()), Vec::new(), 0, None),
        EtwStatus::NotStarted => (
            false,
            Some("DXGI ETW initializing; using WGC frame timing".into()),
            Vec::new(),
            0,
            None,
        ),
        EtwStatus::Active => {
            let now = Instant::now();
            let mut best_pid = None;
            let mut best_count = 0usize;
            for &pid in pids {
                let count = state.presents.get(&pid).map_or(0, VecDeque::len);
                if count > best_count {
                    best_count = count;
                    best_pid = Some(pid);
                }
            }
            let total: u64 = pids.iter().filter_map(|p| state.totals.get(p)).sum();
            let last_ago = pids
                .iter()
                .filter_map(|p| state.last_present.get(p))
                .max()
                .map(|t| now.saturating_duration_since(*t).as_millis() as u64);

            let Some(pid) = best_pid else {
                let note = format!(
                    "DXGI ETW active but saw no Present events from this run's processes \
                     (session events {}, presents from any process {}); using WGC frame timing",
                    state.events_seen, state.presents_seen
                );
                return (true, Some(note), Vec::new(), total, last_ago);
            };
            let samples: Vec<i64> = state
                .presents
                .get(&pid)
                .into_iter()
                .flatten()
                .filter(|(_, t)| window.is_none_or(|w| now.saturating_duration_since(*t) <= w))
                .map(|(qpc, _)| *qpc)
                .collect();
            let mut deltas = Vec::with_capacity(samples.len().saturating_sub(1));
            for pair in samples.windows(2) {
                let dt_ms = (pair[1] - pair[0]) as f64 * 1000.0 / state.qpc_freq;
                if dt_ms > 0.0 && dt_ms < 60_000.0 {
                    deltas.push(dt_ms);
                }
            }
            (true, None, deltas, total, last_ago)
        }
    }
}

/// Resets collected timing samples (both ETW and WGC) for `pids`.
pub fn reset_for_pids(pids: &[u32]) {
    crate::wgc::reset_timing_for_pids(pids);
    if let Some(state) = etw_state().as_mut() {
        for &pid in pids {
            if let Some(ring) = state.presents.get_mut(&pid) {
                ring.clear();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// PDH GPU Engine & GPU Process Memory sampler (works non-elevated!)
// ---------------------------------------------------------------------------

struct PdhHandles {
    query: isize,
    dedicated: isize,
    shared: isize,
    engine: isize,
    last_collect: Option<Instant>,
    primed: bool,
}

impl Drop for PdhHandles {
    fn drop(&mut self) {
        if self.query != 0 {
            unsafe {
                let _ = PdhCloseQuery(PDH_HQUERY(self.query as *mut _));
            }
        }
    }
}

#[derive(Default)]
struct PdhSampler {
    handles: Option<PdhHandles>,
    init_error: Option<String>,
    /// Cached per-PID GPU stats from the most recent collection.
    cached: HashMap<u32, PidGpuStats>,
}

#[derive(Default, Clone, Copy)]
struct PidGpuStats {
    dedicated_bytes: f64,
    shared_bytes: f64,
    util_pct: f64,
}

static PDH_SAMPLER: LazyLock<Mutex<PdhSampler>> =
    LazyLock::new(|| Mutex::new(PdhSampler::default()));

impl PdhSampler {
    fn ensure_ready(&mut self) -> Result<(), String> {
        if let Some(err) = &self.init_error {
            return Err(err.clone());
        }
        if self.handles.is_some() {
            return Ok(());
        }
        let mut query = PDH_HQUERY::default();
        let status = unsafe { PdhOpenQueryW(None, 0, &mut query) };
        if status != ERROR_SUCCESS.0 {
            let msg = format!("PdhOpenQueryW failed (0x{status:08X})");
            self.init_error = Some(msg.clone());
            return Err(msg);
        }
        let mut dedicated = PDH_HCOUNTER::default();
        let mut shared = PDH_HCOUNTER::default();
        let mut engine = PDH_HCOUNTER::default();
        let s1 = unsafe {
            PdhAddEnglishCounterW(
                query,
                w!(r"\GPU Process Memory(*)\Dedicated Usage"),
                0,
                &mut dedicated,
            )
        };
        let s2 = unsafe {
            PdhAddEnglishCounterW(
                query,
                w!(r"\GPU Process Memory(*)\Shared Usage"),
                0,
                &mut shared,
            )
        };
        let s3 = unsafe {
            PdhAddEnglishCounterW(
                query,
                w!(r"\GPU Engine(*)\Utilization Percentage"),
                0,
                &mut engine,
            )
        };
        if s1 != ERROR_SUCCESS.0 && s2 != ERROR_SUCCESS.0 && s3 != ERROR_SUCCESS.0 {
            unsafe {
                let _ = PdhCloseQuery(query);
            }
            let msg = format!(
                "PDH GPU counters unavailable (dedicated=0x{s1:08X}, shared=0x{s2:08X}, engine=0x{s3:08X})"
            );
            self.init_error = Some(msg.clone());
            return Err(msg);
        }
        let mut h = PdhHandles {
            query: query.0 as isize,
            dedicated: if s1 == ERROR_SUCCESS.0 {
                dedicated.0 as isize
            } else {
                0
            },
            shared: if s2 == ERROR_SUCCESS.0 {
                shared.0 as isize
            } else {
                0
            },
            engine: if s3 == ERROR_SUCCESS.0 {
                engine.0 as isize
            } else {
                0
            },
            last_collect: None,
            primed: false,
        };
        // First baseline collection for rate counters.
        if unsafe { PdhCollectQueryData(PDH_HQUERY(h.query as *mut _)) } == ERROR_SUCCESS.0 {
            h.last_collect = Some(Instant::now());
            h.primed = true;
        }
        self.handles = Some(h);
        Ok(())
    }

    fn collect(&mut self) -> Result<(), String> {
        self.ensure_ready()?;
        let Some(h) = self.handles.as_mut() else {
            return Err("PDH handles missing".into());
        };
        let now = Instant::now();
        if let Some(last) = h.last_collect {
            if now.saturating_duration_since(last) < PDH_MIN_INTERVAL && !self.cached.is_empty() {
                return Ok(());
            }
            if !h.primed {
                std::thread::sleep(Duration::from_millis(120));
            }
        }
        let q = PDH_HQUERY(h.query as *mut _);
        if !h.primed {
            let _ = unsafe { PdhCollectQueryData(q) };
            std::thread::sleep(Duration::from_millis(120));
            h.primed = true;
        }
        let status = unsafe { PdhCollectQueryData(q) };
        if status != ERROR_SUCCESS.0 {
            return Err(format!("PdhCollectQueryData failed (0x{status:08X})"));
        }
        h.last_collect = Some(Instant::now());

        let mut per_pid: HashMap<u32, PidGpuStats> = HashMap::new();
        if h.dedicated != 0 {
            for (name, val) in read_pdh_array(h.dedicated) {
                if let Some(pid) = parse_pdh_pid(&name) {
                    per_pid.entry(pid).or_default().dedicated_bytes += val.max(0.0);
                }
            }
        }
        if h.shared != 0 {
            for (name, val) in read_pdh_array(h.shared) {
                if let Some(pid) = parse_pdh_pid(&name) {
                    per_pid.entry(pid).or_default().shared_bytes += val.max(0.0);
                }
            }
        }
        if h.engine != 0 {
            // Sum per (pid, engine_type), then take the max across engine types
            // (matches Windows Task Manager's GPU % per process).
            let mut by_eng: HashMap<(u32, String), f64> = HashMap::new();
            for (name, val) in read_pdh_array(h.engine) {
                if let Some(pid) = parse_pdh_pid(&name) {
                    let etype = parse_pdh_engine_type(&name).unwrap_or_else(|| "other".into());
                    *by_eng.entry((pid, etype)).or_insert(0.0) += val.max(0.0);
                }
            }
            for ((pid, _), pct) in by_eng {
                let entry = per_pid.entry(pid).or_default();
                entry.util_pct = entry.util_pct.max(pct.min(100.0));
            }
        }
        self.cached = per_pid;
        Ok(())
    }
}

fn read_pdh_array(counter: isize) -> Vec<(String, f64)> {
    let h = PDH_HCOUNTER(counter as *mut _);
    let mut buf_size = 0u32;
    let mut count = 0u32;
    let status =
        unsafe { PdhGetFormattedCounterArrayW(h, PDH_FMT_DOUBLE, &mut buf_size, &mut count, None) };
    if status != PDH_MORE_DATA || buf_size == 0 {
        return Vec::new();
    }
    let item_size = std::mem::size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
    let n_items = (buf_size as usize).div_ceil(item_size).max(count as usize);
    let mut items = vec![PDH_FMT_COUNTERVALUE_ITEM_W::default(); n_items];
    let mut actual_bytes = (items.len() * item_size) as u32;
    let status = unsafe {
        PdhGetFormattedCounterArrayW(
            h,
            PDH_FMT_DOUBLE,
            &mut actual_bytes,
            &mut count,
            Some(items.as_mut_ptr()),
        )
    };
    if status != ERROR_SUCCESS.0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(count as usize);
    for item in items.iter().take(count as usize) {
        if item.FmtValue.CStatus != PDH_CSTATUS_VALID_DATA
            && item.FmtValue.CStatus != PDH_CSTATUS_NEW_DATA
        {
            continue;
        }
        if item.szName.is_null() {
            continue;
        }
        let name = unsafe { item.szName.to_string() }.unwrap_or_default();
        let val = unsafe { item.FmtValue.Anonymous.doubleValue };
        if val.is_finite() {
            out.push((name, val));
        }
    }
    out
}

/// Parses the PID from a Windows GPU PDH instance name such as
/// `pid_12345_luid_0x00000000_0x00012345_phys_0_eng_0_engtype_3D`.
pub(crate) fn parse_pdh_pid(instance: &str) -> Option<u32> {
    let lower = instance.to_ascii_lowercase();
    let rest = lower.strip_prefix("pid_")?;
    let digits = rest.split('_').next()?;
    digits.parse().ok()
}

/// Parses the engine type from a `GPU Engine` instance name (`engtype_3D` -> `"3D"`).
pub(crate) fn parse_pdh_engine_type(instance: &str) -> Option<String> {
    let lower = instance.to_ascii_lowercase();
    let idx = lower.find("engtype_")?;
    Some(instance[idx + "engtype_".len()..].to_string())
}

/// Samples VRAM and GPU utilization summed across `pids`.
pub fn sample_gpu_for_pids(pids: &[u32]) -> GpuUsage {
    if pids.is_empty() {
        return GpuUsage::default();
    }
    let mut sampler = PDH_SAMPLER.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(note) = sampler.collect() {
        return GpuUsage {
            pdh_note: Some(note),
            ..Default::default()
        };
    }
    let mut ded_bytes = 0.0f64;
    let mut shr_bytes = 0.0f64;
    let mut util = 0.0f64;
    let mut found = false;
    for &pid in pids {
        if let Some(stats) = sampler.cached.get(&pid) {
            ded_bytes += stats.dedicated_bytes;
            shr_bytes += stats.shared_bytes;
            util = (util + stats.util_pct).min(100.0);
            found = true;
        }
    }
    if !found {
        return GpuUsage {
            vram_dedicated_mb: Some(0.0),
            vram_shared_mb: Some(0.0),
            gpu_util_pct: Some(0.0),
            pdh_note: None,
        };
    }
    GpuUsage {
        vram_dedicated_mb: Some(round1(ded_bytes / 1_048_576.0)),
        vram_shared_mb: Some(round1(shr_bytes / 1_048_576.0)),
        gpu_util_pct: Some(round1(util)),
        pdh_note: None,
    }
}

// ---------------------------------------------------------------------------
// DWM composition timing & frametime math
// ---------------------------------------------------------------------------

fn dwm_refresh_hz() -> Option<f64> {
    let mut info = DWM_TIMING_INFO {
        cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut info) }.ok()?;
    let den = info.rateRefresh.uiDenominator;
    if den == 0 {
        return None;
    }
    Some(round1(
        f64::from(info.rateRefresh.uiNumerator) / f64::from(den),
    ))
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Computes FPS, 1% low FPS, frametime percentiles (avg/p50/p95/p99/max), and
/// stalls from frame-to-frame deltas in milliseconds.
pub(crate) fn compute_frametime_stats(
    deltas_ms: &[f64],
    stall_threshold_ms: f64,
) -> Option<(f64, f64, FrametimeSummary, StallSummary)> {
    let valid: Vec<f64> = deltas_ms
        .iter()
        .copied()
        .filter(|d| d.is_finite() && *d > 0.0)
        .collect();
    if valid.is_empty() {
        return None;
    }
    let n = valid.len();
    let sum: f64 = valid.iter().sum();
    let avg = sum / n as f64;
    let fps_avg = round1(1000.0 / avg);

    let mut sorted = valid;
    sorted.sort_by(|a, b| a.total_cmp(b));
    let pct = |p: f64| -> f64 {
        let idx = ((n as f64 - 1.0) * p).round() as usize;
        sorted[idx.min(n - 1)]
    };
    let p50 = pct(0.50);
    let p95 = pct(0.95);
    let p99 = pct(0.99);
    let max = *sorted.last().unwrap_or(&avg);

    // 1% low FPS: mean of the slowest ceil(N * 0.01) frametimes, inverted.
    let slow_count = ((n as f64 * 0.01).ceil() as usize).max(1).min(n);
    let slow_avg: f64 = sorted[n - slow_count..].iter().sum::<f64>() / slow_count as f64;
    let fps_1pct_low = round1(1000.0 / slow_avg);

    let stall_count = sorted.iter().filter(|&&d| d >= stall_threshold_ms).count();
    Some((
        fps_avg,
        fps_1pct_low,
        FrametimeSummary {
            avg: round2(avg),
            p50: round2(p50),
            p95: round2(p95),
            p99: round2(p99),
            max: round2(max),
        },
        StallSummary {
            count: stall_count,
            threshold_ms: stall_threshold_ms,
            longest_ms: round2(max),
        },
    ))
}

fn wgc_deltas_ms(samples: &[crate::wgc::FrameSample]) -> Vec<f64> {
    let mut deltas = Vec::with_capacity(samples.len().saturating_sub(1));
    for pair in samples.windows(2) {
        let dt_ms = match (pair[0].sys_rel_100ns, pair[1].sys_rel_100ns) {
            (Some(a), Some(b)) if b > a => (b - a) as f64 / 10_000.0,
            _ => {
                pair[1]
                    .arrived
                    .saturating_duration_since(pair[0].arrived)
                    .as_secs_f64()
                    * 1000.0
            }
        };
        if dt_ms > 0.0 && dt_ms < 60_000.0 {
            deltas.push(dt_ms);
        }
    }
    deltas
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct DiagnosisInputs<'a> {
    pub alive: bool,
    pub hung: bool,
    pub has_visible_window: bool,
    pub window_minimized: bool,
    pub wgc_active: bool,
    pub wgc_error: Option<&'a str>,
    pub wgc_total_frames: u64,
    pub wgc_last_frame_ago_ms: Option<u64>,
    pub etw_available: bool,
    pub etw_last_present_ago_ms: Option<u64>,
    pub gpu_util_pct: Option<f64>,
    pub last_input_ago_ms: Option<u64>,
}

/// Classifies whether frame delivery is healthy, whether the app stopped
/// presenting, or whether vink's capture stopped receiving frames.
pub(crate) fn diagnose_present_vs_capture(i: DiagnosisInputs<'_>) -> &'static str {
    if !i.alive {
        return "process_exited";
    }
    if !i.has_visible_window {
        return "no_visible_window";
    }
    if i.window_minimized {
        return "window_minimized";
    }
    if i.hung {
        return "app_hung";
    }
    if i.wgc_error.is_some()
        || (!i.wgc_active
            && (i.etw_last_present_ago_ms.is_some_and(|a| a < 1_000)
                || i.gpu_util_pct.is_some_and(|g| g > 5.0)))
    {
        return "vink_capture_failed";
    }
    if i.etw_available
        && i.etw_last_present_ago_ms.is_some_and(|a| a < 1_000)
        && i.wgc_last_frame_ago_ms.is_none_or(|a| a > 2_000)
    {
        return "vink_capture_stalled";
    }
    if i.wgc_active && i.wgc_total_frames == 0 {
        return "awaiting_first_frame";
    }
    if i.wgc_active && i.wgc_last_frame_ago_ms.is_some_and(|a| a > 1_500) {
        if i.etw_available && i.etw_last_present_ago_ms.is_none_or(|a| a > 1_500) {
            return "app_stopped_presenting";
        }
        if i.gpu_util_pct.is_some_and(|g| g > 15.0)
            && i.last_input_ago_ms.is_some_and(|a| a < 2_000)
        {
            return "app_stopped_presenting_or_capture_stalled";
        }
        return "app_stopped_presenting";
    }
    if !i.wgc_active {
        return "capture_not_armed";
    }
    "presenting"
}

/// Collects a full performance snapshot for `pids` over `window` (default last
/// 10 s when `None`).
pub fn snapshot_for_run(
    run_id: &str,
    pids: &[u32],
    alive: bool,
    hung: bool,
    window: Option<Duration>,
) -> PerfSnapshot {
    // Ensure WGC is armed on the run's visible window if alive and not yet armed.
    let windows = crate::process::list_windows(false);
    let visible_win = windows
        .iter()
        .filter(|w| w.visible && w.width > 0 && w.height > 0 && pids.contains(&w.pid))
        .max_by_key(|w| w.width * w.height);
    let has_visible_window = visible_win.is_some();
    let window_minimized = visible_win.is_some_and(|w| unsafe {
        IsWindow(Some(HWND(w.hwnd as *mut _))).as_bool()
            && IsIconic(HWND(w.hwnd as *mut _)).as_bool()
    });
    if alive && let Some(w) = visible_win {
        crate::wgc::arm_window(w.hwnd, Some(run_id));
    }

    let wgc = crate::wgc::timing_stats_for_pids(pids, window);
    let (etw_avail, etw_note, etw_deltas, _etw_total, etw_last_ago) =
        etw_deltas_for_pids(pids, window);
    let wgc_deltas = wgc
        .as_ref()
        .map(|s| wgc_deltas_ms(&s.samples))
        .unwrap_or_default();

    let (timing_source, deltas) = if etw_avail && !etw_deltas.is_empty() {
        ("etw_dxgi".to_string(), etw_deltas)
    } else if !wgc_deltas.is_empty() {
        ("wgc_frame_timing".to_string(), wgc_deltas)
    } else if etw_avail {
        ("etw_dxgi".to_string(), Vec::new())
    } else if wgc.is_some() {
        ("wgc_frame_timing".to_string(), Vec::new())
    } else {
        ("none".to_string(), Vec::new())
    };

    let sample_frames = if deltas.is_empty() {
        wgc.as_ref().map_or(0, |s| s.samples.len())
    } else {
        deltas.len() + 1
    };
    let stats = compute_frametime_stats(&deltas, DEFAULT_STALL_MS);
    let gpu = sample_gpu_for_pids(pids);
    let input_ago = last_input_ago_ms(pids);

    let diagnosis = diagnose_present_vs_capture(DiagnosisInputs {
        alive,
        hung,
        has_visible_window,
        window_minimized,
        wgc_active: wgc.is_some(),
        wgc_error: wgc.as_ref().and_then(|s| s.capture_error.as_deref()),
        wgc_total_frames: wgc.as_ref().map_or(0, |s| s.total_frames),
        wgc_last_frame_ago_ms: wgc.as_ref().and_then(|s| s.last_frame_ago_ms),
        etw_available: etw_avail,
        etw_last_present_ago_ms: etw_last_ago,
        gpu_util_pct: gpu.gpu_util_pct,
        last_input_ago_ms: input_ago,
    });

    let last_present_ago_ms = if etw_avail {
        etw_last_ago.or_else(|| wgc.as_ref().and_then(|s| s.last_frame_ago_ms))
    } else {
        wgc.as_ref().and_then(|s| s.last_frame_ago_ms)
    };

    PerfSnapshot {
        timing_source,
        etw_note,
        sample_frames,
        fps_avg: stats.as_ref().map(|s| s.0),
        fps_1pct_low: stats.as_ref().map(|s| s.1),
        frametime_ms: stats.as_ref().map(|s| s.2.clone()),
        stalls: stats.as_ref().map(|s| s.3.clone()),
        gpu,
        present_vs_capture: PresentVsCapture {
            diagnosis: diagnosis.to_string(),
            capture_active: wgc.is_some(),
            capture_hwnd: wgc.as_ref().map(|s| s.hwnd),
            capture_error: wgc.as_ref().and_then(|s| s.capture_error.clone()),
            last_present_ago_ms,
            last_capture_frame_ago_ms: wgc.as_ref().and_then(|s| s.last_frame_ago_ms),
            last_capture_read_ago_ms: wgc.as_ref().and_then(|s| s.last_read_ago_ms),
            last_input_ago_ms: input_ago,
            dwm_refresh_hz: dwm_refresh_hz(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_fps_percentiles_1pct_low_and_stalls() {
        // 99 frames at 16.0 ms (~62.5 FPS) + 1 stall at 160.0 ms.
        let mut deltas = vec![16.0; 99];
        deltas.push(160.0);
        let (fps_avg, fps_1pct, ft, stalls) =
            compute_frametime_stats(&deltas, DEFAULT_STALL_MS).unwrap();
        assert!((fps_avg - 57.3).abs() < 0.2, "fps_avg={fps_avg}");
        assert!((fps_1pct - 6.3).abs() < 0.2, "fps_1pct={fps_1pct}");
        assert_eq!(ft.p50, 16.0);
        assert_eq!(ft.p95, 16.0);
        assert_eq!(ft.max, 160.0);
        assert_eq!(stalls.count, 1);
        assert_eq!(stalls.longest_ms, 160.0);
    }

    #[test]
    fn only_per_pid_session_names_are_legacy() {
        let prefix = format!("{ETW_SESSION_NAME}-");
        assert!(is_legacy_session_name("vink-dxgi-etw-16536", &prefix));
        assert!(!is_legacy_session_name("vink-dxgi-etw", &prefix));
        assert!(!is_legacy_session_name("vink-dxgi-etw-", &prefix));
        assert!(!is_legacy_session_name("vink-dxgi-etw-x1", &prefix));
        assert!(!is_legacy_session_name("PresentMon-1234", &prefix));
    }

    #[test]
    fn parses_pdh_gpu_instance_names() {
        let name = "pid_18420_luid_0x00000000_0x00012A34_phys_0_eng_0_engtype_3D";
        assert_eq!(parse_pdh_pid(name), Some(18420));
        assert_eq!(parse_pdh_engine_type(name).as_deref(), Some("3D"));
        assert_eq!(
            parse_pdh_pid("pid_42_luid_0x00000000_0x00012A34_phys_0"),
            Some(42)
        );
        assert_eq!(parse_pdh_pid("_Total"), None);
    }

    #[test]
    fn diagnoses_app_stopped_presenting_vs_vink_capture_stalled() {
        let base = DiagnosisInputs {
            alive: true,
            hung: false,
            has_visible_window: true,
            window_minimized: false,
            wgc_active: true,
            wgc_error: None,
            wgc_total_frames: 120,
            wgc_last_frame_ago_ms: Some(16),
            etw_available: true,
            etw_last_present_ago_ms: Some(16),
            gpu_util_pct: Some(25.0),
            last_input_ago_ms: Some(100),
        };
        assert_eq!(diagnose_present_vs_capture(base), "presenting");

        // ETW confirms app is presenting, but WGC stopped receiving frames -> vink capture stalled!
        let stalled_cap = DiagnosisInputs {
            wgc_last_frame_ago_ms: Some(3_000),
            ..base
        };
        assert_eq!(
            diagnose_present_vs_capture(stalled_cap),
            "vink_capture_stalled"
        );

        // Both WGC and ETW stopped receiving frames while WGC has no error -> app stopped presenting!
        let app_stopped = DiagnosisInputs {
            wgc_last_frame_ago_ms: Some(3_000),
            etw_last_present_ago_ms: Some(3_000),
            ..base
        };
        assert_eq!(
            diagnose_present_vs_capture(app_stopped),
            "app_stopped_presenting"
        );

        // Hung window takes precedence.
        assert_eq!(
            diagnose_present_vs_capture(DiagnosisInputs { hung: true, ..base }),
            "app_hung"
        );

        // WGC error reports capture failure.
        assert_eq!(
            diagnose_present_vs_capture(DiagnosisInputs {
                wgc_error: Some("device lost"),
                ..base
            }),
            "vink_capture_failed"
        );
    }

    #[test]
    fn pdh_gpu_sampler_works_without_admin() {
        let usage = sample_gpu_for_pids(&[std::process::id()]);
        // On a Windows desktop with a WDDM driver, PDH returns numeric counters
        // (or a clear note if running in a headless CI environment without GPU counters).
        assert!(
            usage.vram_dedicated_mb.is_some() || usage.pdh_note.is_some(),
            "unexpected gpu usage: {usage:?}"
        );
    }
}
