//! Live mirror window for one or more Child Session app windows (`vink view`).
//!
//! Each target runs its own pull thread using `AgentRequest::Screenshot` with
//! `since_frame`, so one slow target cannot stall the others and unchanged
//! windows transfer no image bytes. The UI thread only paints.
//!
//! With `--control`, or from the window's menu, the mouse and keyboard go to
//! one of the apps (`control.rs`). A second thread per target sends them.
//! The person may also record what they do to one app (`record.rs`).

pub mod control;
pub mod layout;
pub mod record;
mod window;

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::live_input::LiveInputReply;
use crate::ops::{WindowTarget, fetch_runs, format_running_copies};
use crate::protocol::{
    AgentRequest, AgentResponse, CaptureMethod, CaptureResult, ControlAction, ImageFormat,
    ProcessStatusResult, WindowInfo,
};
use crate::provenance::Area;
use crate::runs::RunInfo;
use crate::turns::Controller;
use crate::wic::WicDecoder;

use self::control::{ControlOptions, Lane, Queued, Turn};
use self::layout::{
    CellStatus, FramePacer, TargetSpec, all_targets_closed, build_target_specs,
    format_target_label, is_minimized_origin, is_minimized_window, select_matching_window,
    target_window_size,
};
use self::record::{RecordOptions, Recorder, RecordingReport};

/// How often a live worker refreshes window metadata (title changes and
/// minimized state when `since_frame` reports `unchanged`).
const META_REFRESH_INTERVAL: Duration = Duration::from_secs(1);

/// How often a worker checks whether the minimized view was restored.
const MINIMIZED_POLL: Duration = Duration::from_millis(250);

/// How many consecutive transport errors a worker tolerates before treating
/// the session as closed (~1.5 s, enough for a quick supervised restart).
const MAX_DISCONNECT_RETRIES: u32 = 6;

#[derive(Debug, Clone, Copy, Default, clap::ValueEnum)]
pub enum ViewCaptureMethod {
    #[default]
    Auto,
    Wgc,
    PrintWindow,
}

impl ViewCaptureMethod {
    fn preferred(self) -> CaptureMethod {
        match self {
            Self::Auto | Self::Wgc => CaptureMethod::Wgc,
            Self::PrintWindow => CaptureMethod::PrintWindow,
        }
    }
}

/// CLI options for `vink view`.
#[derive(Debug, Clone)]
pub struct ViewOptions {
    pub profiles: Vec<String>,
    pub instances: Vec<String>,
    pub runs: Vec<String>,
    pub hwnds: Vec<isize>,
    pub fps: u32,
    pub max_width: Option<u32>,
    /// Also show each app's own title bar and borders.
    pub window_frame: bool,
    pub format: ImageFormat,
    pub quality: Option<u8>,
    pub method: ViewCaptureMethod,
    pub control: ControlOptions,
    pub record: RecordOptions,
    pub details: DetailsOptions,
}

/// The panel over each app with its details and the view's keys.
#[derive(Debug, Clone)]
pub struct DetailsOptions {
    /// Start with it shown.
    pub shown: bool,
    /// Shows and hides it.
    pub key: control::Shortcut,
}

impl Default for DetailsOptions {
    fn default() -> Self {
        Self {
            shown: false,
            key: control::DEFAULT_DETAILS_KEY
                .parse()
                .expect("a valid default"),
        }
    }
}

impl Default for ViewOptions {
    fn default() -> Self {
        Self {
            profiles: Vec::new(),
            instances: Vec::new(),
            runs: Vec::new(),
            hwnds: Vec::new(),
            fps: layout::DEFAULT_FPS,
            max_width: None,
            window_frame: false,
            format: ImageFormat::Jpeg,
            quality: None,
            method: ViewCaptureMethod::Auto,
            control: ControlOptions::default(),
            record: RecordOptions::default(),
            details: DetailsOptions::default(),
        }
    }
}

/// Why `vink view` ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewExitReason {
    WindowClosed,
    AllTargetsClosed,
    Interrupted,
}

impl ViewExitReason {
    const fn text(self) -> &'static str {
        match self {
            Self::WindowClosed => "window closed",
            Self::AllTargetsClosed => "all targets closed",
            Self::Interrupted => "interrupted",
        }
    }
}

/// Final summary printed once `vink view` exits.
#[derive(Debug, Clone, Serialize)]
pub struct ViewReport {
    pub exit_reason: ViewExitReason,
    pub mode: &'static str,
    pub fps: u32,
    pub duration_ms: u64,
    pub targets: Vec<TargetReport>,
    /// What the person recorded.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recordings: Vec<RecordingReport>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TargetReport {
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hwnd: Option<isize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    pub state: &'static str,
    pub frames_received: u64,
    pub frames_unchanged: u64,
    /// Mouse and keyboard events the agent took. Those that waited together
    /// count as one.
    #[serde(skip_serializing_if = "is_zero")]
    pub input_events: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_error: Option<String>,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

pub(crate) struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

pub(crate) struct CellData {
    pub label: String,
    /// The run the app belongs to, when known.
    pub run_id: Option<String>,
    /// The title of the app's window, as it is now.
    pub title: Option<String>,
    pub status: CellStatus,
    pub frame: Option<DecodedFrame>,
    pub known_size: Option<(u32, u32)>,
    /// The window the frame shows, and which part of it.
    pub shows: Option<(isize, Area)>,
    /// Who controls the app; `None` when its agent does not know.
    pub controller: Option<Controller>,
    pub frames_received: u64,
    pub frames_unchanged: u64,
    pub disconnected: bool,
}

pub(crate) struct CellSlot {
    data: Mutex<CellData>,
}

impl CellSlot {
    fn new(data: CellData) -> Self {
        Self {
            data: Mutex::new(data),
        }
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, CellData> {
        self.data.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub(crate) struct ViewState {
    pub cells: Vec<Arc<CellSlot>>,
    /// The input of each cell.
    pub lanes: Vec<Arc<Lane>>,
    pub recorder: Recorder,
    ports: Vec<u16>,
    pub hwnd: AtomicIsize,
    pub repaint_pending: AtomicBool,
    stop: AtomicBool,
    stop_mu: Mutex<()>,
    stop_cv: Condvar,
    exit_reason: Mutex<Option<ViewExitReason>>,
}

impl ViewState {
    fn new(cells: Vec<Arc<CellSlot>>, ports: Vec<u16>, record: RecordOptions) -> Self {
        Self {
            lanes: cells.iter().map(|_| Arc::default()).collect(),
            recorder: Recorder::new(record),
            ports,
            cells,
            hwnd: AtomicIsize::new(0),
            repaint_pending: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            stop_mu: Mutex::new(()),
            stop_cv: Condvar::new(),
            exit_reason: Mutex::new(None),
        }
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    /// Whether every target's agent knows `live_input`.
    pub(crate) fn agents_take_input(&self) -> bool {
        let takes = |&port: &u16| crate::client::has_feature(port, "live_input");
        self.ports.iter().all(takes)
    }

    /// Who controls the app of a cell.
    pub(crate) fn turn(&self, index: usize) -> Turn {
        let has_control = self.lanes[index].answer().has_control;
        Turn::of(self.cells[index].lock().controller, has_control)
    }

    pub(crate) fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
        for lane in &self.lanes {
            lane.stop();
        }
        let _guard = self.stop_mu.lock().unwrap_or_else(|e| e.into_inner());
        self.stop_cv.notify_all();
    }

    /// Sleeps for `duration` or returns `true` immediately when shutdown is
    /// requested.
    fn wait_or_stop(&self, duration: Duration) -> bool {
        if self.is_stopped() {
            return true;
        }
        if duration.is_zero() {
            return false;
        }
        let guard = self.stop_mu.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_stopped() {
            return true;
        }
        // A condition variable may also wake by itself.
        let _ = self
            .stop_cv
            .wait_timeout_while(guard, duration, |_| !self.is_stopped());
        self.is_stopped()
    }

    pub(crate) fn record_exit_reason(&self, reason: ViewExitReason) {
        let mut guard = self.exit_reason.lock().unwrap_or_else(|e| e.into_inner());
        guard.get_or_insert(reason);
    }

    pub(crate) fn exit_reason(&self) -> ViewExitReason {
        let guard = self.exit_reason.lock().unwrap_or_else(|e| e.into_inner());
        guard.unwrap_or(ViewExitReason::WindowClosed)
    }

    pub(crate) fn all_closed(&self) -> bool {
        let statuses: Vec<CellStatus> = self.cells.iter().map(|c| c.lock().status).collect();
        all_targets_closed(&statuses)
    }
}

struct ResolvedViewTarget {
    port: u16,
    hwnd: Option<isize>,
    run_id: Option<String>,
    process: Option<String>,
    client_area: bool,
    run_label: Option<String>,
    fallback_label: String,
    initial_label: String,
    initial_status: CellStatus,
    initial_size: Option<(u32, u32)>,
    initially_found: bool,
    initial_capture_hwnd: Option<isize>,
}

fn fetch_windows(port: u16) -> Result<Vec<WindowInfo>> {
    let reply = crate::client::request(
        port,
        &AgentRequest::Windows {
            only_visible: false,
        },
        Duration::from_secs(3),
    )?;
    let data = reply.resp.into_data()?;
    serde_json::from_value(data).context("Invalid windows response from agent")
}

fn fetch_single_run(port: u16, run_id: &str) -> Result<Option<RunInfo>> {
    let reply = crate::client::request(
        port,
        &AgentRequest::Runs {
            run_id: Some(run_id.to_string()),
            label: None,
        },
        Duration::from_secs(3),
    )?;
    match reply.resp {
        AgentResponse::Ok { data } => {
            if data.get("run_id").is_some() {
                Ok(serde_json::from_value(data).ok())
            } else if let Some(arr) = data.get("runs").and_then(|v| v.as_array()) {
                Ok(arr
                    .iter()
                    .rev()
                    .find_map(|v| serde_json::from_value::<RunInfo>(v.clone()).ok())
                    .filter(|r| r.run_id == run_id))
            } else {
                Ok(None)
            }
        }
        AgentResponse::Error { .. } => Ok(None),
    }
}

fn is_process_running(port: u16, process_name: &str) -> Result<bool> {
    let reply = crate::client::request(
        port,
        &AgentRequest::ProcessStatus {
            pid: None,
            process_name: Some(process_name.to_string()),
        },
        Duration::from_secs(3),
    )?;
    let data = match reply.resp {
        AgentResponse::Ok { data } => data,
        AgentResponse::Error { .. } => return Ok(false),
    };
    let status: ProcessStatusResult =
        serde_json::from_value(data).context("Invalid process_status response from agent")?;
    Ok(status.running)
}

fn format_active_runs_hint(runs: &[RunInfo]) -> String {
    let active: Vec<&RunInfo> = runs.iter().filter(|r| r.running).collect();
    if active.is_empty() {
        "No runs are currently running.".into()
    } else {
        format!("Running copies: {}.", format_running_copies(&active))
    }
}

fn resolve_view_targets(default_port: u16, opts: &ViewOptions) -> Result<Vec<ResolvedViewTarget>> {
    let specs = build_target_specs(&opts.profiles, &opts.instances, &opts.runs, &opts.hwnds)?;

    let mut resolved_raw = Vec::with_capacity(specs.len());
    for spec in specs {
        let (target, fallback_label, explicit_run, explicit_hwnd) = match spec {
            TargetSpec::Profile { profile } => (
                WindowTarget {
                    profile: Some(profile.clone()),
                    client_area: Some(!opts.window_frame),
                    ..Default::default()
                },
                profile,
                false,
                false,
            ),
            TargetSpec::ProfileInstance { profile, instance } => (
                WindowTarget {
                    profile: Some(profile.clone()),
                    instance: Some(instance.clone()),
                    client_area: Some(!opts.window_frame),
                    ..Default::default()
                },
                format!("{profile}@{instance}"),
                false,
                false,
            ),
            TargetSpec::Run { run_id } => (
                WindowTarget {
                    run_id: Some(run_id.clone()),
                    client_area: Some(!opts.window_frame),
                    ..Default::default()
                },
                run_id,
                true,
                false,
            ),
            TargetSpec::Hwnd { hwnd } => (
                WindowTarget {
                    hwnd: Some(hwnd),
                    client_area: Some(!opts.window_frame),
                    ..Default::default()
                },
                format!("hwnd {hwnd}"),
                false,
                true,
            ),
        };
        let mut resolved = target.resolve(default_port)?;
        if resolved.hwnd.is_none() && resolved.run_id.is_none() && resolved.process.is_none() {
            resolved.process = resolved
                .profile
                .as_ref()
                .and_then(|profile| Path::new(&profile.app.launch_exe).file_name())
                .and_then(|name| name.to_str())
                .map(str::to_owned);
            if resolved.process.is_none() {
                bail!(
                    "Profile '{fallback_label}' has no process to watch. Set app.target_process or use --run."
                );
            }
        }
        resolved_raw.push((resolved, fallback_label, explicit_run, explicit_hwnd));
    }

    // Query windows and runs once per unique agent port before opening the UI.
    let mut windows_by_port: HashMap<u16, Vec<WindowInfo>> = HashMap::new();
    let mut runs_by_port: HashMap<u16, Vec<RunInfo>> = HashMap::new();
    for (t, _, explicit_run, _) in &resolved_raw {
        if let Entry::Vacant(slot) = windows_by_port.entry(t.port) {
            crate::client::require(t.port, "attachments")?;
            slot.insert(fetch_windows(t.port)?);
        }
        if (*explicit_run || t.run_id.is_some())
            && let Entry::Vacant(slot) = runs_by_port.entry(t.port)
        {
            slot.insert(fetch_runs(t.port)?);
        }
    }

    let mut out = Vec::with_capacity(resolved_raw.len());
    for (t, fallback_label, explicit_run, explicit_hwnd) in resolved_raw {
        let windows = &windows_by_port[&t.port];
        let mut run_label: Option<String> = None;

        if let Some(id) = t.run_id.as_deref()
            && let Some(runs) = runs_by_port.get(&t.port)
        {
            match runs.iter().rev().find(|r| r.run_id == id) {
                Some(r) if r.running => {
                    run_label = r.label.clone();
                }
                Some(r) if explicit_run => {
                    let state = crate::health::classify_state(false, r.hung, r.crash.is_some());
                    bail!(
                        "Run '{}' is not running ({state}). {}",
                        r.run_id,
                        format_active_runs_hint(runs)
                    );
                }
                None if explicit_run => {
                    bail!(
                        "Run '{id}' is not running (not known to this agent). {}",
                        format_active_runs_hint(runs)
                    );
                }
                _ => {}
            }
        }

        let matched =
            select_matching_window(windows, t.hwnd, t.run_id.as_deref(), t.process.as_deref());
        if explicit_hwnd && matched.is_none() {
            let h = t.hwnd.unwrap_or_default();
            bail!(
                "Window HWND {h} was not found in the Child Session. Run `vink windows` to list open windows."
            );
        }

        if run_label.is_none() {
            run_label = matched.and_then(|w| w.run_label.clone());
        }
        let initial_label = format_target_label(
            run_label.as_deref(),
            matched
                .map(|w| w.process_name.as_str())
                .or(t.process.as_deref()),
            matched.map(|w| w.title.as_str()),
            &fallback_label,
        );
        let initial_size = matched.and_then(|w| target_window_size(w, t.client_area));
        let (initial_status, initial_capture_hwnd) = match matched {
            Some(w) if is_minimized_window(w) => (CellStatus::Minimized, None),
            Some(w) if w.visible => (CellStatus::Waiting, Some(w.hwnd)),
            _ => (CellStatus::Waiting, None),
        };

        out.push(ResolvedViewTarget {
            port: t.port,
            hwnd: t.hwnd,
            run_id: t.run_id,
            process: t.process,
            client_area: t.client_area,
            run_label,
            fallback_label,
            initial_label,
            initial_status,
            initial_size,
            initially_found: matched.is_some(),
            initial_capture_hwnd,
        });
    }

    Ok(out)
}

enum ProbeResult {
    Ready {
        label: String,
        title: String,
        hwnd: isize,
        controller: Option<Controller>,
    },
    Minimized {
        label: String,
        title: String,
        controller: Option<Controller>,
    },
    Waiting,
    Closed,
    Disconnected,
}

fn probe_target(target: &ResolvedViewTarget, has_seen_window: bool) -> ProbeResult {
    let windows = match fetch_windows(target.port) {
        Ok(w) => w,
        Err(_) => return ProbeResult::Disconnected,
    };
    if let Some(w) = select_matching_window(
        &windows,
        target.hwnd,
        target.run_id.as_deref(),
        target.process.as_deref(),
    ) {
        let label = format_target_label(
            target.run_label.as_deref().or(w.run_label.as_deref()),
            Some(w.process_name.as_str()),
            Some(w.title.as_str()),
            &target.fallback_label,
        );
        // The agent only marks the windows of people.
        let controller = crate::client::has_feature(target.port, "control_turns")
            .then(|| w.controller.unwrap_or(Controller::Agent));
        let title = w.title.clone();
        if is_minimized_window(w) {
            return ProbeResult::Minimized {
                label,
                title,
                controller,
            };
        }
        return if w.visible {
            ProbeResult::Ready {
                label,
                title,
                hwnd: w.hwnd,
                controller,
            }
        } else {
            ProbeResult::Waiting
        };
    }

    // Window is not currently present: decide between Waiting and Closed.
    if let Some(run_id) = target.run_id.as_deref() {
        return match fetch_single_run(target.port, run_id) {
            Ok(Some(r)) if r.running => ProbeResult::Waiting,
            Ok(_) => ProbeResult::Closed,
            Err(_) => ProbeResult::Disconnected,
        };
    }

    if target.hwnd.is_some() {
        // An explicit HWND does not come back once destroyed.
        return ProbeResult::Closed;
    }

    if has_seen_window && let Some(proc_name) = target.process.as_deref() {
        return match is_process_running(target.port, proc_name) {
            Ok(true) => ProbeResult::Waiting,
            Ok(false) => ProbeResult::Closed,
            Err(_) => ProbeResult::Disconnected,
        };
    }

    ProbeResult::Waiting
}

/// How every target is captured.
#[derive(Clone, Copy)]
struct CaptureOptions {
    pacer: FramePacer,
    max_width: Option<u32>,
    format: ImageFormat,
    quality: Option<u8>,
    method: ViewCaptureMethod,
}

fn pull_target_loop(
    target: ResolvedViewTarget,
    cell: Arc<CellSlot>,
    state: Arc<ViewState>,
    capture: CaptureOptions,
) {
    let CaptureOptions {
        pacer,
        max_width,
        format,
        quality,
        method,
    } = capture;
    let decoder = match WicDecoder::new() {
        Ok(d) => d,
        Err(_) => {
            {
                let mut guard = cell.lock();
                guard.status = CellStatus::Closed;
            }
            window::notify_repaint(&state);
            if state.all_closed() {
                window::notify_all_closed(&state);
            }
            return;
        }
    };

    let preferred_method = method.preferred();
    let mut active_method = preferred_method;
    let mut since_frame: Option<String> = None;
    let mut has_seen_window = target.initially_found;
    let mut capture_hwnd = target.initial_capture_hwnd;
    let mut needs_probe = capture_hwnd.is_none();
    let mut last_meta_check = Instant::now();
    let mut consecutive_misses = 0u32;
    let mut consecutive_disconnects = 0u32;

    let mut due = Instant::now();

    while !state.is_stopped() {
        // Nobody sees a minimized view, so the session need not work for it.
        if window::is_minimized(&state) {
            if state.wait_or_stop(MINIMIZED_POLL) {
                break;
            }
            continue;
        }

        if needs_probe || last_meta_check.elapsed() >= META_REFRESH_INTERVAL {
            last_meta_check = Instant::now();
            match probe_target(&target, has_seen_window) {
                ProbeResult::Ready {
                    label,
                    title,
                    hwnd,
                    controller,
                } => {
                    if capture_hwnd != Some(hwnd) {
                        active_method = preferred_method;
                        capture_hwnd = Some(hwnd);
                    }
                    has_seen_window = true;
                    needs_probe = false;
                    consecutive_misses = 0;
                    consecutive_disconnects = 0;
                    let mut guard = cell.lock();
                    let title = Some(title);
                    if guard.label != label
                        || guard.controller != controller
                        || guard.title != title
                    {
                        guard.label = label;
                        guard.title = title;
                        guard.controller = controller;
                        drop(guard);
                        window::notify_repaint(&state);
                    }
                }
                ProbeResult::Minimized {
                    label,
                    title,
                    controller,
                } => {
                    has_seen_window = true;
                    needs_probe = true;
                    consecutive_disconnects = 0;
                    let changed = {
                        let mut guard = cell.lock();
                        let c = guard.status != CellStatus::Minimized
                            || guard.label != label
                            || guard.controller != controller;
                        guard.status = CellStatus::Minimized;
                        guard.label = label;
                        guard.title = Some(title);
                        guard.controller = controller;
                        c
                    };
                    if changed {
                        window::notify_repaint(&state);
                    }
                    let delay = FramePacer::idle_backoff(consecutive_misses);
                    consecutive_misses = consecutive_misses.saturating_add(1);
                    if state.wait_or_stop(delay) {
                        break;
                    }
                    continue;
                }
                ProbeResult::Waiting => {
                    needs_probe = true;
                    consecutive_disconnects = 0;
                    let changed = {
                        let mut guard = cell.lock();
                        let c = guard.status != CellStatus::Waiting;
                        guard.status = CellStatus::Waiting;
                        c
                    };
                    if changed {
                        window::notify_repaint(&state);
                    }
                    let delay = FramePacer::idle_backoff(consecutive_misses);
                    consecutive_misses = consecutive_misses.saturating_add(1);
                    if state.wait_or_stop(delay) {
                        break;
                    }
                    continue;
                }
                ProbeResult::Closed => {
                    {
                        let mut guard = cell.lock();
                        guard.status = CellStatus::Closed;
                    }
                    window::notify_repaint(&state);
                    if state.all_closed() {
                        window::notify_all_closed(&state);
                    }
                    break;
                }
                ProbeResult::Disconnected => {
                    needs_probe = true;
                    consecutive_disconnects = consecutive_disconnects.saturating_add(1);
                    if consecutive_disconnects >= MAX_DISCONNECT_RETRIES {
                        {
                            let mut guard = cell.lock();
                            guard.status = CellStatus::Closed;
                            guard.disconnected = true;
                        }
                        window::notify_repaint(&state);
                        if state.all_closed() {
                            window::notify_all_closed(&state);
                        }
                        break;
                    }
                    let changed = {
                        let mut guard = cell.lock();
                        let c = guard.status != CellStatus::Disconnected;
                        guard.status = CellStatus::Disconnected;
                        c
                    };
                    if changed {
                        window::notify_repaint(&state);
                    }
                    let delay = FramePacer::idle_backoff(consecutive_disconnects);
                    if state.wait_or_stop(delay) {
                        break;
                    }
                    continue;
                }
            }
        }

        let Some(hwnd) = capture_hwnd else {
            continue;
        };
        let req = AgentRequest::Screenshot {
            hwnd: Some(hwnd),
            process_name: None,
            title_contains: None,
            run_id: target.run_id.clone(),
            client_area: target.client_area,
            max_width,
            method: active_method,
            format,
            quality,
            since_frame: since_frame.clone(),
            transient: true,
        };

        match crate::client::request(target.port, &req, Duration::from_secs(3)) {
            Ok(reply) => match reply.resp {
                AgentResponse::Ok { data } => {
                    consecutive_disconnects = 0;
                    consecutive_misses = 0;
                    let Ok(cap) = serde_json::from_value::<CaptureResult>(data) else {
                        needs_probe = true;
                        if state.wait_or_stop(FramePacer::idle_backoff(0)) {
                            break;
                        }
                        continue;
                    };
                    if cap
                        .frame
                        .as_ref()
                        .is_some_and(|f| is_minimized_origin(f.origin))
                    {
                        needs_probe = true;
                        let changed = {
                            let mut guard = cell.lock();
                            let c = guard.status != CellStatus::Minimized;
                            guard.status = CellStatus::Minimized;
                            c
                        };
                        if changed {
                            window::notify_repaint(&state);
                        }
                        if state.wait_or_stop(FramePacer::idle_backoff(0)) {
                            break;
                        }
                        continue;
                    }

                    if cap.unchanged {
                        let changed = {
                            let mut guard = cell.lock();
                            guard.frames_unchanged += 1;
                            let c = guard.status != CellStatus::Live && guard.frame.is_some();
                            if guard.frame.is_some() {
                                guard.status = CellStatus::Live;
                            }
                            c
                        };
                        if changed {
                            window::notify_repaint(&state);
                        }
                    } else if !reply.attachment.is_empty()
                        && let Ok((width, height, bgra)) = decoder.decode_bgra(&reply.attachment)
                    {
                        since_frame = cap.frame.map(|f| f.id);
                        let area = match cap.method_used.as_str() {
                            _ if target.client_area => Area::Client,
                            "wgc" => Area::FrameBounds,
                            _ => Area::Window,
                        };
                        has_seen_window = true;
                        {
                            let mut guard = cell.lock();
                            guard.frame = Some(DecodedFrame {
                                width,
                                height,
                                bgra,
                            });
                            guard.known_size = Some((cap.orig_width, cap.orig_height));
                            guard.shows = Some((hwnd, area));
                            guard.status = CellStatus::Live;
                            guard.frames_received += 1;
                        }
                        window::notify_repaint(&state);
                    }
                }
                AgentResponse::Error { .. } => {
                    if matches!(method, ViewCaptureMethod::Auto)
                        && active_method == CaptureMethod::Wgc
                    {
                        // Screen capture can include other apps that overlap this window.
                        active_method = CaptureMethod::PrintWindow;
                        needs_probe = true;
                        continue;
                    }
                    active_method = preferred_method;
                    needs_probe = true;
                    consecutive_disconnects = 0;
                    // Probe next, to tell minimized, waiting and closed apart.
                    // The pause matters: a window that is there but cannot be
                    // captured would otherwise be asked for without end.
                    if state.wait_or_stop(FramePacer::idle_backoff(0)) {
                        break;
                    }
                    continue;
                }
            },
            Err(_) => {
                needs_probe = true;
                consecutive_disconnects = consecutive_disconnects.saturating_add(1);
                if consecutive_disconnects >= MAX_DISCONNECT_RETRIES {
                    {
                        let mut guard = cell.lock();
                        guard.status = CellStatus::Closed;
                        guard.disconnected = true;
                    }
                    window::notify_repaint(&state);
                    if state.all_closed() {
                        window::notify_all_closed(&state);
                    }
                    break;
                }
                let changed = {
                    let mut guard = cell.lock();
                    let c = guard.status != CellStatus::Disconnected;
                    guard.status = CellStatus::Disconnected;
                    c
                };
                if changed {
                    window::notify_repaint(&state);
                }
                if state.wait_or_stop(FramePacer::idle_backoff(consecutive_disconnects)) {
                    break;
                }
                continue;
            }
        }

        let now = Instant::now();
        due = pacer.next_due(due, now);
        // `sleep` uses a high-resolution timer. Waiting on the condition
        // variable would wake only on Windows' 15.6 ms ticks, which turns
        // 60 FPS into bursts that find the same frame twice. It is at most one
        // frame long, and closing the view does not wait for this thread.
        std::thread::sleep(due.saturating_duration_since(now));
    }
}

/// Sends the mouse and keyboard of one cell to its app until the view ends.
/// With a `lease_ms`, the person takes control of the app from the agent.
fn send_input_loop(
    port: u16,
    run_id: Option<String>,
    lease_ms: u64,
    index: usize,
    state: &Arc<ViewState>,
) {
    let send = |mut events: Vec<Queued>| -> Result<LiveInputReply> {
        let (status, shows) = {
            let cell = state.cells[index].lock();
            (cell.status, cell.shows)
        };
        let Some((hwnd, area)) = shows else {
            return Ok(LiveInputReply::default());
        };
        // What was down may still have to go up, and control has to be kept.
        let in_control = state.lanes[index].answer().has_control;
        if status != CellStatus::Live && events.is_empty() && !in_control {
            return Ok(LiveInputReply::default());
        }
        // An older agent refuses the whole request over a side button. The rest
        // still has to arrive: a button that goes up would stay down.
        let refused = if control::has_side_buttons(&events) {
            crate::client::require(port, "mouse_x_buttons").err()
        } else {
            None
        };
        if refused.is_some() {
            control::drop_side_buttons(&mut events);
        }
        let request = AgentRequest::LiveInput {
            hwnd,
            run_id: run_id.clone(),
            area,
            events: events.iter().map(|q| q.event.clone()).collect(),
            lease_ms: crate::live_input::DEFAULT_LEASE_MS,
            // An older agent shares the app, as it always did.
            control_lease_ms: (lease_ms > 0 && crate::client::has_feature(port, "control_turns"))
                .then_some(lease_ms),
        };
        let sent = || -> Result<LiveInputReply> {
            match crate::client::send_request(port, &request)? {
                AgentResponse::Ok { data } => {
                    serde_json::from_value(data).context("Invalid live_input response from agent")
                }
                AgentResponse::Error { message, .. } => bail!("{message}"),
            }
        };
        let reply = match sent() {
            Ok(reply) => reply,
            Err(e) => {
                state.recorder.failed(&events, &format!("{e:#}"));
                return Err(e);
            }
        };
        state.recorder.sent(hwnd, events);
        if reply.controller.is_some() {
            state.cells[index].lock().controller = reply.controller;
        }
        refused.map_or(Ok(reply), Err)
    };
    let give_back = || -> Result<()> {
        let request = AgentRequest::Control {
            action: ControlAction::Release,
            run_id: None,
            pid: None,
            process_name: None,
            title_contains: None,
            hwnd: None,
            wait_ms: 0,
        };
        if let AgentResponse::Error { message, .. } = crate::client::send_request(port, &request)? {
            bail!("{message}");
        }
        state.cells[index].lock().controller = Some(Controller::Agent);
        Ok(())
    };
    state.lanes[index].run(send, give_back, || window::notify_input(state));
}

/// Opens the native mirror window and blocks until it closes or all targets
/// end.
pub fn run(default_port: u16, opts: &ViewOptions) -> Result<ViewReport> {
    let started = Instant::now();
    let mut record = opts.record.clone();
    record.check()?;
    if opts.details.key.clashes(&opts.control.release_key) {
        bail!(
            "The details key and the release key are both {}. Choose another with --details-key or --release-key.",
            opts.details.key
        );
    }
    let pacer = FramePacer::new(opts.fps);
    let targets = resolve_view_targets(default_port, opts)?;
    if opts.control.on {
        for target in &targets {
            crate::client::require(target.port, "live_input")?;
        }
    }
    let mode = if targets.len() == 1 { "single" } else { "grid" };

    let cells: Vec<Arc<CellSlot>> = targets
        .iter()
        .map(|t| {
            Arc::new(CellSlot::new(CellData {
                label: t.initial_label.clone(),
                run_id: t.run_id.clone(),
                title: None,
                status: t.initial_status,
                frame: None,
                known_size: t.initial_size,
                shows: None,
                controller: None,
                frames_received: 0,
                frames_unchanged: 0,
                disconnected: false,
            }))
        })
        .collect();

    let report_meta: Vec<(Option<String>, Option<isize>, Option<String>)> = targets
        .iter()
        .map(|t| (t.run_id.clone(), t.hwnd, t.process.clone()))
        .collect();

    let ports = targets.iter().map(|t| t.port).collect();
    let state = Arc::new(ViewState::new(cells.clone(), ports, record));

    let capture = CaptureOptions {
        pacer,
        max_width: opts.max_width,
        format: opts.format,
        quality: opts.quality,
        method: opts.method,
    };
    // Spawn one independent pull thread per target so one slow window cannot
    // stall the others.
    for (idx, target) in targets.into_iter().enumerate() {
        let cell = Arc::clone(&cells[idx]);
        let st = Arc::clone(&state);
        let lease_ms = opts.control.lease_ms;
        let for_input = (target.port, target.run_id.clone(), Arc::clone(&state));
        let pull = std::thread::Builder::new()
            .name(format!("vink-view-{idx}"))
            .spawn(move || pull_target_loop(target, cell, st, capture));
        let send = std::thread::Builder::new()
            .name(format!("vink-view-input-{idx}"))
            .spawn(move || {
                let (port, run_id, state) = for_input;
                send_input_loop(port, run_id, lease_ms, idx, &state);
            });
        if let Err(err) = pull.and(send) {
            state.request_stop();
            return Err(err).context("Could not start viewer worker thread");
        }
    }

    let window_result = window::run_window(
        Arc::clone(&state),
        opts.control.clone(),
        opts.details.clone(),
    );
    state.request_stop();
    state.recorder.close();
    // A worker may still be waiting for a capture in the session. The view
    // process can exit as soon as its window closes.
    let exit_reason = window_result?;

    let target_reports = cells
        .iter()
        .zip(&state.lanes)
        .zip(report_meta)
        .map(|((slot, lane), (run_id, hwnd, process))| {
            let guard = slot.lock();
            let state_name = if guard.disconnected {
                "disconnected"
            } else {
                guard.status.report_name()
            };
            TargetReport {
                label: guard.label.clone(),
                run_id,
                hwnd,
                process,
                state: state_name,
                frames_received: guard.frames_received,
                frames_unchanged: guard.frames_unchanged,
                input_events: lane.sent(),
                input_error: lane.answer().error,
            }
        })
        .collect();

    Ok(ViewReport {
        exit_reason,
        mode,
        fps: pacer.fps(),
        duration_ms: started.elapsed().as_millis() as u64,
        targets: target_reports,
        recordings: state.recorder.reports(),
    })
}

/// Concise human-readable summary printed when `vink view` exits at a terminal.
pub fn render_text(report: &ViewReport) -> String {
    let secs = report.duration_ms as f64 / 1000.0;
    let mut out = format!(
        "View closed ({}) after {secs:.1} s\n",
        report.exit_reason.text()
    );
    for t in &report.targets {
        out.push_str(&format!(
            "  {}: {} ({} frames, {} unchanged)",
            t.label, t.state, t.frames_received, t.frames_unchanged
        ));
        if let Some(error) = &t.input_error {
            out.push_str(&format!(", input failed: {error}"));
        }
        out.push('\n');
    }
    for r in &report.recordings {
        out.push_str(&format!("  Recorded {} steps to {}", r.steps, r.file));
        if r.ended != crate::recorder::EndedBy::Person {
            out.push_str(&format!(", until {}", r.ended.describe()));
        }
        if let Some(detail) = &r.detail {
            out.push_str(&format!(" ({detail})"));
        }
        if r.hidden > 0 {
            out.push_str(&format!(
                ". {} of them stand for text that was left out",
                r.hidden
            ));
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// One live cell for each size, or one that waits for its window.
    pub(crate) fn state_showing(sizes: &[Option<(u32, u32)>]) -> Arc<ViewState> {
        state_recording(sizes, RecordOptions::default())
    }

    pub(crate) fn state_recording(
        sizes: &[Option<(u32, u32)>],
        record: RecordOptions,
    ) -> Arc<ViewState> {
        let cell = |size: &Option<(u32, u32)>| {
            Arc::new(CellSlot::new(CellData {
                label: "a".into(),
                run_id: None,
                title: None,
                status: size.map_or(CellStatus::Waiting, |_| CellStatus::Live),
                // Smaller than the app, as with --max-width.
                frame: size.map(|(width, height)| DecodedFrame {
                    width: width / 2,
                    height: height / 2,
                    bgra: Vec::new(),
                }),
                known_size: *size,
                shows: None,
                controller: None,
                frames_received: 0,
                frames_unchanged: 0,
                disconnected: false,
            }))
        };
        let cells: Vec<_> = sizes.iter().map(cell).collect();
        let ports = vec![0; cells.len()];
        Arc::new(ViewState::new(cells, ports, record))
    }

    #[test]
    fn renders_concise_text_summary() {
        let report = ViewReport {
            exit_reason: ViewExitReason::AllTargetsClosed,
            mode: "grid",
            fps: 30,
            duration_ms: 4_250,
            targets: vec![
                TargetReport {
                    label: "fl27".into(),
                    run_id: Some("r1-1".into()),
                    hwnd: None,
                    process: Some("FL_2027.exe".into()),
                    state: "closed",
                    frames_received: 120,
                    frames_unchanged: 5,
                    input_events: 0,
                    input_error: None,
                },
                TargetReport {
                    label: "fl27@b".into(),
                    run_id: Some("r1-2".into()),
                    hwnd: None,
                    process: Some("FL_2027.exe".into()),
                    state: "closed",
                    frames_received: 118,
                    frames_unchanged: 7,
                    input_events: 3,
                    input_error: Some("gone".into()),
                },
            ],
            recordings: vec![RecordingReport {
                file: "demo.jsonl".into(),
                steps: 4,
                hidden: 1,
                ended: crate::recorder::EndedBy::AppEnded,
                detail: Some("it crashed".into()),
            }],
        };
        let text = render_text(&report);
        assert!(text.contains("all targets closed"), "{text}");
        assert!(text.contains("4.2 s") || text.contains("4.3 s"), "{text}");
        assert!(
            text.contains("fl27: closed (120 frames, 5 unchanged)"),
            "{text}"
        );
        assert!(
            text.contains("fl27@b: closed (118 frames, 7 unchanged), input failed: gone"),
            "{text}"
        );
        assert!(
            text.contains("Recorded 4 steps to demo.jsonl, until the app ended (it crashed). 1 of"),
            "{text}"
        );
    }

    #[test]
    fn view_state_stop_wakes_waiter_immediately() {
        let state = state_showing(&[None]);
        let st = Arc::clone(&state);
        let t0 = Instant::now();
        let waiter = std::thread::spawn(move || st.wait_or_stop(Duration::from_secs(10)));
        std::thread::sleep(Duration::from_millis(20));
        state.request_stop();
        assert!(waiter.join().unwrap());
        assert!(t0.elapsed() < Duration::from_secs(1));
    }
}
