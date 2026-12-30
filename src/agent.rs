use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, GetWindowRect, SM_CXSCREEN, SM_CYSCREEN,
};

use crate::app_input::AppInput;
use crate::capture::{CaptureRequest, capture_frame};
use crate::failure::Failure;
use crate::input::{
    resolve_screen_xy, send_key_sequence, send_mouse_click, send_mouse_drag, send_mouse_move,
    send_mouse_move_relative, send_mouse_scroll, send_unicode_text,
};
use crate::process::{
    LaunchSpec, exec_command, find_window, focus_window, kill_process, launch_app, list_windows,
    query_process_status, wait_for_window, window_client_screen_rect,
};
use crate::protocol::{
    ActionFrame, AgentRequest, AgentResponse, AgentStatus, BatchStep, ControlAction, ErrorCode,
    PROTOCOL_VERSION, ReplyData, RequestEnvelope, ResponseEnvelope,
};
use crate::provenance::{self, Checked, Plan};
use crate::setup::{
    active_console_session_id, child_session_id, current_session_id, enumerate_gpu_adapters,
    is_current_process_elevated,
};
use crate::transport::{Pipe, PipeAccess, PipeListener, pipe_name};
use crate::turns::{self, Place};
use crate::wire;

pub use crate::client::{send_request, send_request_with_timeout};

/// Settings an agent applies to every request.
#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub port: u16,
    pub allow_console_input: bool,
    pub only_child_session: bool,
    pub allow_exec: bool,
    pub admin_clients_only: bool,
    /// Launch only administrator-allowed apps (elevated agent, standard clients).
    pub restrict_launch: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ExecFlags {
    pub disable_exec: bool,
    pub allow_exec: bool,
}

impl AgentConfig {
    /// Applies the elevated-agent policy (see `policy.rs`) to the CLI flags.
    pub fn resolve(
        port: u16,
        allow_console_input: bool,
        only_child_session: bool,
        exec: ExecFlags,
        admin_clients_only: bool,
        elevated: bool,
    ) -> Self {
        let serves_standard_clients_elevated = elevated && !admin_clients_only;
        let allow_exec = if serves_standard_clients_elevated {
            exec.allow_exec && !exec.disable_exec
        } else {
            !exec.disable_exec
        };
        Self {
            port,
            allow_console_input,
            only_child_session,
            allow_exec,
            admin_clients_only,
            restrict_launch: serves_standard_clients_elevated,
        }
    }
}

fn build_agent_status() -> AgentStatus {
    let session_id = current_session_id();
    let console_session_id = active_console_session_id();
    let child_sid = child_session_id();
    let is_isolated_session = session_id != console_session_id && session_id != u32::MAX;
    let elevated = is_current_process_elevated();
    let (screen_width, screen_height) =
        unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    AgentStatus {
        pid: unsafe { GetCurrentProcessId() },
        session_id,
        console_session_id,
        child_session_id: child_sid,
        is_isolated_session,
        elevated,
        gpu_adapters: enumerate_gpu_adapters(),
        screen_width,
        screen_height,
        vink_version: env!("CARGO_PKG_VERSION").to_string(),
        protocol_version: PROTOCOL_VERSION,
    }
}

fn ensure_safe_for_input(allow_console_input: bool) -> Result<()> {
    let sid = current_session_id();
    let console_sid = active_console_session_id();
    if sid == console_sid && !allow_console_input {
        bail!(
            "Safety guard blocked input: vink agent is running in the active console session ({sid}), not an isolated Child Session. Launch agent inside the Child Session (or pass --allow-console-input for local debugging)."
        );
    }
    Ok(())
}

/// Focuses the main window of `process` and/or `run_id` before keyboard/mouse
/// input, unless its app has its own. Fails, so no input is sent, when that
/// window does not exist or cannot be focused.
fn focus_target_window(process: Option<&str>, run_id: Option<&str>) -> Result<Option<isize>> {
    if process.is_none() && run_id.is_none() {
        turns::aim_at_front()?;
        // It goes to the window in front, which may have its own input.
        return Ok(crate::app_input::in_front());
    }
    let Some(win) = find_window(None, process, None, run_id)? else {
        match (process, run_id) {
            (Some(p), Some(r)) => {
                bail!("No window of process {p} in run {r} found; input was not sent")
            }
            (None, Some(r)) => bail!("No window in run {r} found; input was not sent"),
            (Some(p), None) => bail!("No window of process {p} found; keys were not sent"),
            (None, None) => unreachable!(),
        }
    };
    turns::aim_at_window(win.hwnd)?;
    if !crate::app_input::ready(win.hwnd) {
        focus_window(win.hwnd)?;
        std::thread::sleep(Duration::from_millis(30));
    }
    Ok(Some(win.hwnd))
}

/// The input of the app that owns `hwnd`, if it has its own.
fn app_of(hwnd: Option<isize>) -> Option<AppInput> {
    hwnd.and_then(AppInput::of_window)
}

/// The app with its own input that a request is for. It waits only for other
/// input to that app, not for the session's keyboard and mouse. Input without
/// a target shares the session's lane, whoever gets it.
fn app_lane(req: &AgentRequest) -> Option<u32> {
    use AgentRequest as R;
    match req {
        // They use the session's focus and mouse, whatever the app.
        R::Focus { .. } | R::UiAct { .. } => None,
        R::Gamepad { pid: Some(pid), .. } => crate::app_input::has_own_input(*pid).then_some(*pid),
        // Only when all its input is for one app. Its waits are for no one.
        R::Batch { steps, .. } => {
            let mut inputs = input_steps(steps);
            let app = app_lane(inputs.next()?)?;
            inputs.all(|s| app_lane(s) == Some(app)).then_some(app)
        }
        req => crate::app_input::pid_with_own_input(target_window(req)?),
    }
}

/// The steps of a batch that send input.
fn input_steps(steps: &[AgentRequest]) -> impl Iterator<Item = &AgentRequest> {
    steps
        .iter()
        .filter(|s| crate::dispatch::lane_of(s) == crate::dispatch::Lane::Input)
}

/// The app an input request names, if it names one that is there.
fn target_place(req: &AgentRequest) -> Option<Place> {
    use AgentRequest as R;
    match req {
        R::Gamepad { pid: Some(pid), .. } => Some(turns::place_of_pid(*pid)),
        req => turns::place_of_window(target_window(req)?),
    }
}

/// The window an input request names, if it names one that is there.
fn target_window(req: &AgentRequest) -> Option<isize> {
    use AgentRequest as R;
    let (frame, hwnd, process, title, run) = match req {
        R::Key {
            frame_id,
            focus_process,
            run_id,
            ..
        }
        | R::TypeText {
            frame_id,
            focus_process,
            run_id,
            ..
        }
        | R::KeyDown {
            frame_id,
            focus_process,
            run_id,
            ..
        }
        | R::MouseMoveRelative {
            frame_id,
            focus_process,
            run_id,
            ..
        } => (frame_id.as_deref(), None, focus_process, &None, run_id),
        R::KeyUp {
            focus_process,
            run_id,
            ..
        } => (None, None, focus_process, &None, run_id),
        R::MouseMove {
            frame_id,
            relative_to_hwnd,
            relative_to_process,
            run_id,
            ..
        }
        | R::Click {
            frame_id,
            relative_to_hwnd,
            relative_to_process,
            run_id,
            ..
        }
        | R::Drag {
            frame_id,
            relative_to_hwnd,
            relative_to_process,
            run_id,
            ..
        }
        | R::Scroll {
            frame_id,
            relative_to_hwnd,
            relative_to_process,
            run_id,
            ..
        } => (
            frame_id.as_deref(),
            *relative_to_hwnd,
            relative_to_process,
            &None,
            run_id,
        ),
        R::Gamepad {
            hwnd,
            process_name,
            title_contains,
            run_id,
            ..
        }
        | R::Focus {
            hwnd,
            process_name,
            title_contains,
            run_id,
        }
        | R::UiAct {
            hwnd,
            process_name,
            title_contains,
            run_id,
            ..
        } => (None, *hwnd, process_name, title_contains, run_id),
        R::LiveInput { hwnd, run_id, .. } => (None, Some(*hwnd), &None, &None, run_id),
        _ => return None,
    };
    match frame {
        Some(id) => provenance::find(id).ok()?.info.hwnd,
        None if hwnd.is_none() && process.is_none() && title.is_none() && run.is_none() => None,
        None => find_window(hwnd, process.as_deref(), title.as_deref(), run.as_deref())
            .ok()?
            .map(|w| w.hwnd),
    }
}

fn resolve_relative_rect(
    hwnd: Option<isize>,
    process_name: Option<&str>,
    run_id: Option<&str>,
    client_area: bool,
    focus: bool,
) -> Result<Option<(RECT, isize)>> {
    if hwnd.is_none() && process_name.is_none() && run_id.is_none() {
        return Ok(None);
    }
    let Some(win) = find_window(hwnd, process_name, None, run_id)? else {
        bail!("Target window for relative mouse coordinates not found");
    };
    turns::aim_at_window(win.hwnd)?;
    if focus && !crate::app_input::ready(win.hwnd) {
        let _ = focus_window(win.hwnd);
        std::thread::sleep(Duration::from_millis(50));
    }
    let rect = if client_area {
        window_client_screen_rect(win.hwnd)?
    } else {
        unsafe {
            let mut r = RECT::default();
            GetWindowRect(HWND(win.hwnd as *mut _), &mut r).context("GetWindowRect failed")?;
            r
        }
    };
    Ok(Some((rect, win.hwnd)))
}

/// A pointer action's points, the rectangle they are relative to, the resolved
/// window HWND (when any), and the checked frame they came from.
type Resolved = (
    Vec<(i32, i32)>,
    Option<RECT>,
    Option<isize>,
    Option<Checked>,
);

/// Where a pointer action's x/y point: pixels of a captured frame, or of a
/// window (or the screen) as legacy requests give them.
struct PointerTarget<'a> {
    frame_id: Option<&'a str>,
    relative_to_hwnd: Option<isize>,
    relative_to_process: Option<&'a str>,
    run_id: Option<&'a str>,
    client_area: bool,
}

impl PointerTarget<'_> {
    /// The points to send and the rectangle they are relative to. With a
    /// frame, the points are screen pixels, every precondition is checked,
    /// and the first `hit_test` points must not be covered.
    fn resolve(&self, points: &[(i32, i32)], hit_test: usize, focus: bool) -> Result<Resolved> {
        if let Some(frame_id) = self.frame_id {
            aim_at_frame(frame_id)?;
            let checked = provenance::check(Plan {
                frame_id,
                points,
                hit_test,
                focus,
            })?;
            // A frame of the whole screen has no window of its own.
            let there = || crate::app_input::under(*checked.screen.first()?);
            let hwnd = checked.record.info.hwnd.or_else(there);
            aim_at_points(&checked.screen, hwnd)?;
            return Ok((checked.screen.clone(), None, hwnd, Some(checked)));
        }
        let resolved = resolve_relative_rect(
            self.relative_to_hwnd,
            self.relative_to_process,
            self.run_id,
            self.client_area,
            focus,
        )?;
        let (rect, hwnd) = match (resolved, points.first()) {
            (Some((r, h)), _) => (Some(r), Some(h)),
            // It goes to what is there, which may have its own input.
            (None, Some(&at)) => (None, crate::app_input::under(at)),
            (None, None) => (None, crate::app_input::in_front()),
        };
        let on_screen: Vec<_> = points
            .iter()
            .map(|&(x, y)| resolve_screen_xy(x, y, rect))
            .collect();
        aim_at_points(&on_screen, hwnd)?;
        Ok((points.to_vec(), rect, hwnd, None))
    }
}

/// The window of a frame, before anything brings it to the front. A frame that
/// is not known fails later, with its own error.
fn aim_at_frame(frame_id: &str) -> Result<()> {
    let window = provenance::find(frame_id).ok().and_then(|r| r.info.hwnd);
    Ok(window.map_or(Ok(()), turns::aim_at_window)?)
}

/// The session's mouse reaches whatever is at each point, which may be another
/// app than the window `target`.
fn aim_at_points(points: &[(i32, i32)], target: Option<isize>) -> Result<()> {
    if target
        .and_then(crate::app_input::pid_with_own_input)
        .is_some()
    {
        turns::aim_at_window(target.unwrap_or_default())?;
        return Ok(());
    }
    if points.is_empty() && target.is_none() {
        turns::aim_at_front()?;
    }
    for &point in points.iter().rev() {
        turns::aim_at_point(point)?;
    }
    Ok(())
}

/// Focuses the window keys go to: the frame's (checked), or the target's.
fn focus_for_keys(
    frame_id: Option<&str>,
    focus_process: Option<&str>,
    run_id: Option<&str>,
) -> Result<Option<isize>> {
    if let Some(frame_id) = frame_id {
        aim_at_frame(frame_id)?;
        let checked = provenance::check(Plan {
            frame_id,
            points: &[],
            hit_test: 0,
            focus: true,
        })?;
        if checked.record.info.hwnd.is_none() {
            turns::aim_at_front()?;
        }
        return Ok(checked.record.info.hwnd);
    }
    focus_target_window(focus_process, run_id)
}

/// A failed action. A stale frame carries the `stale_frame` code, and an app
/// that someone else controls the one of `turns::Refusal`. A wait that ended
/// with nothing has `timeout`.
fn action_error(e: anyhow::Error) -> AgentResponse {
    if let Some(refusal) = e.downcast_ref::<turns::Refusal>() {
        AgentResponse::err_code(refusal.code(), format!("{e:#}"))
    } else if e.downcast_ref::<provenance::StaleFrame>().is_some() {
        AgentResponse::err_code(ErrorCode::StaleFrame, format!("{e:#}"))
    } else {
        AgentResponse::Error {
            message: format!("{e:#}"),
            code: Failure::details(&e).map(|d| d.code.clone()),
        }
    }
}

/// Adds the frame an action used and its points relative to the window, so
/// a recording can replay the action without the frame.
fn action_frame(checked: &Checked) -> ActionFrame<'_> {
    ActionFrame {
        frame_id: &checked.record.info.id,
        client_area: checked.record.info.client_area,
        window_points: checked
            .window_points()
            .into_iter()
            .map(|(x, y)| [x, y])
            .collect(),
    }
}

/// The app a `control` request names; `None` when it names none.
fn control_target(
    run_id: Option<&str>,
    pid: Option<u32>,
    process: Option<&str>,
    title: Option<&str>,
    hwnd: Option<isize>,
) -> Result<Option<Place>> {
    if let Some(run_id) = run_id {
        // Fails for a run this agent does not know.
        let info = crate::runs::info(run_id)?;
        return Ok(Some(Place {
            run: Some(info.run_id),
            label: info.label,
            pid: 0,
        }));
    }
    if let Some(pid) = pid {
        return Ok(Some(turns::place_of_pid(pid)));
    }
    if process.is_none() && title.is_none() && hwnd.is_none() {
        return Ok(None);
    }
    match find_window(hwnd, process, title, None)? {
        Some(win) => Ok(Some(turns::place_of_pid(win.pid))),
        None => bail!("No matching window found"),
    }
}

struct AgentState {
    config: AgentConfig,
    /// Lanes and receipts (see `dispatch.rs`).
    dispatcher: crate::dispatch::Dispatcher,
}

pub fn run_agent_server(config: AgentConfig) -> Result<()> {
    let sid = current_session_id();
    let console_sid = active_console_session_id();
    if config.only_child_session && sid == console_sid {
        return Ok(());
    }

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let name = pipe_name(config.port)?;
    let access = if config.admin_clients_only {
        PipeAccess::AdminsOnly
    } else {
        PipeAccess::CurrentUser
    };
    let mut listener = PipeListener::bind(&name, access)?;
    // Cached COM objects (captures, OCR) outlive the request threads.
    crate::wgc::keep_mta_alive();
    crate::events::start();
    crate::dbwin::start();
    crate::perf::start();
    // Only once this agent owns the pipe: the runs an earlier one left open
    // are nobody's then.
    crate::history::start(config.port);

    let status = build_agent_status();
    eprintln!(
        "[vink-agent] Listening on {name} | PID={} | Session={} | ConsoleSession={} | Isolated={} | Elevated={} | Screen={}x{}",
        status.pid,
        status.session_id,
        status.console_session_id,
        status.is_isolated_session,
        status.elevated,
        status.screen_width,
        status.screen_height,
    );
    for adapter in &status.gpu_adapters {
        eprintln!("[vink-agent] DXGI Adapter: {adapter}");
    }

    let state = Arc::new(AgentState {
        config,
        dispatcher: crate::dispatch::Dispatcher::default(),
    });
    loop {
        match listener.accept() {
            Ok(conn) => {
                let state = Arc::clone(&state);
                // One thread per client, so a client that never sends a request
                // cannot block the others.
                std::thread::spawn(move || {
                    if let Err(e) = handle_connection(conn, state) {
                        eprintln!("[vink-agent] Connection error: {e:#}");
                    }
                });
            }
            Err(e) => {
                eprintln!("[vink-agent] Accept error: {e:#}");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// How long a new client may take to send its hello.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// Requests one connection may have running at once.
const MAX_IN_FLIGHT: usize = 64;

/// One client connection: requests run on their own threads and answer
/// through `reply`, one frame at a time.
struct Connection {
    id: u64,
    pipe: Pipe,
    write: Mutex<()>,
    in_flight: AtomicUsize,
    /// Running subscriptions by their request's seq, to stop them.
    subs: Mutex<std::collections::HashMap<u64, Arc<AtomicBool>>>,
    /// The client hung up.
    closed: AtomicBool,
}

impl Connection {
    fn send_event(&self, sub: u64, event: &serde_json::Value) -> Result<()> {
        let json = serde_json::to_value(crate::events::EventFrame { sub, event })?;
        let _turn = self.write.lock().unwrap_or_else(|e| e.into_inner());
        wire::write_frame(&self.pipe, &json, &[], Some(Duration::from_secs(30)))
    }

    fn subs(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<u64, Arc<AtomicBool>>> {
        self.subs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Answers a `subscribe`, then forwards its events until it is
    /// unsubscribed, the client hangs up, or a write fails.
    fn stream_events(&self, seq: Option<u64>, filter: crate::protocol::EventFilter) {
        let Some(sub) = seq else {
            let _ = self.reply(
                None,
                &AgentResponse::err("subscribe needs a seq"),
                None,
                &[],
            );
            return;
        };
        let stop = Arc::new(AtomicBool::new(false));
        self.subs().insert(sub, Arc::clone(&stop));
        let subscription = crate::events::subscribe(filter);
        let answer = AgentResponse::ok(ReplyData::Subscribe {
            sub,
            seq: subscription.seq,
        });
        let mut open = self.reply(seq, &answer, None, &[]).is_ok();
        while open && !stop.load(Ordering::SeqCst) && !self.closed.load(Ordering::SeqCst) {
            match subscription.events.recv_timeout(Duration::from_millis(500)) {
                Ok(event) => open = self.send_event(sub, &event).is_ok(),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => open = false,
            }
        }
        self.subs().remove(&sub);
    }

    fn unsubscribe(&self, sub: u64) -> AgentResponse {
        match self.subs().remove(&sub) {
            Some(stop) => {
                stop.store(true, Ordering::SeqCst);
                AgentResponse::ok(ReplyData::Unsubscribe { unsubscribed: sub })
            }
            None => AgentResponse::err_code(
                ErrorCode::UnknownSub,
                format!("This connection has no subscription {sub}."),
            ),
        }
    }

    fn reply(
        &self,
        seq: Option<u64>,
        resp: &AgentResponse,
        receipt: Option<&crate::dispatch::Receipt>,
        attachment: &[u8],
    ) -> Result<()> {
        let json = serde_json::to_value(ResponseEnvelope { seq, resp, receipt })?;
        let _turn = self.write.lock().unwrap_or_else(|e| e.into_inner());
        wire::write_frame(&self.pipe, &json, attachment, Some(Duration::from_secs(30)))
    }
}

/// Reads the client's hello and answers it. `false` when the client is not
/// one this agent can serve; it has been told why.
fn greet(pipe: &Pipe) -> Result<bool> {
    let mut magic = [0u8; wire::MAGIC.len()];
    if pipe.read_exact(&mut magic, Some(HELLO_TIMEOUT)).is_err() {
        return Ok(false);
    }
    if magic != wire::MAGIC {
        // A client of an older vink sends a JSON line: answer in kind.
        if magic[0] == b'{' {
            let mut line = serde_json::to_string(&AgentResponse::err(format!(
                "Protocol mismatch: this vink-agent ({}) speaks protocol {PROTOCOL_VERSION}, the client is from an older vink. Restart the session with `vink shutdown` and `vink up` so both run the same vink version.",
                env!("CARGO_PKG_VERSION")
            )))?;
            line.push('\n');
            let _ = pipe.write_all(line.as_bytes(), Some(Duration::from_secs(2)));
            pipe.flush();
        }
        return Ok(false);
    }
    let Some(frame) = wire::read_frame(pipe, Some(HELLO_TIMEOUT))? else {
        return Ok(false);
    };
    let theirs: wire::Hello = serde_json::from_value(frame.json["hello"].clone())
        .context("The client sent an invalid hello")?;
    if theirs.protocol != PROTOCOL_VERSION {
        let message = format!(
            "Protocol mismatch: this vink-agent ({}) speaks protocol {PROTOCOL_VERSION}, the client ({}) speaks protocol {}. Restart the session with `vink shutdown` and `vink up` so both run the same vink version.",
            env!("CARGO_PKG_VERSION"),
            theirs.vink_version,
            theirs.protocol
        );
        wire::write_frame(
            pipe,
            &serde_json::to_value(wire::HelloError {
                error: wire::HelloErrorMessage { message },
            })?,
            &[],
            Some(Duration::from_secs(2)),
        )?;
        pipe.flush();
        return Ok(false);
    }
    let hello = wire::Hello::new(theirs.shared_features());
    wire::write_frame(
        pipe,
        &serde_json::to_value(wire::HelloFrame { hello })?,
        &[],
        Some(HELLO_TIMEOUT),
    )?;
    Ok(true)
}

fn handle_connection(pipe: Pipe, state: Arc<AgentState>) -> Result<()> {
    static NEXT_CONN_ID: AtomicU64 = AtomicU64::new(1);
    if !greet(&pipe)? {
        return Ok(());
    }
    let conn_id = NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed);
    let conn = Arc::new(Connection {
        id: conn_id,
        pipe,
        write: Mutex::new(()),
        in_flight: AtomicUsize::new(0),
        subs: Mutex::new(Default::default()),
        closed: AtomicBool::new(false),
    });
    turns::connect(conn_id);
    let served = serve_requests(&conn, &state);
    conn.closed.store(true, Ordering::SeqCst);
    turns::disconnect(conn_id);
    crate::keys::release_for_connection(conn_id);
    crate::gamepad::release_for_connection(conn_id);
    served
}

fn serve_requests(conn: &Arc<Connection>, state: &Arc<AgentState>) -> Result<()> {
    while let Some(wire::Frame { json, bin }) = wire::read_frame(&conn.pipe, None)? {
        let seq = json.get("seq").and_then(serde_json::Value::as_u64);
        let env = match serde_json::from_value::<RequestEnvelope>(json) {
            Ok(env) => env,
            Err(e) => {
                conn.reply(
                    seq,
                    &AgentResponse::err(format!("Invalid request: {e}")),
                    None,
                    &[],
                )?;
                continue;
            }
        };
        if conn.in_flight.fetch_add(1, Ordering::SeqCst) >= MAX_IN_FLIGHT {
            conn.in_flight.fetch_sub(1, Ordering::SeqCst);
            conn.reply(
                seq,
                &AgentResponse::err_code(
                    ErrorCode::Busy,
                    format!("This connection already has {MAX_IN_FLIGHT} requests running."),
                ),
                None,
                &[],
            )?;
            continue;
        }
        let (conn, state) = (Arc::clone(conn), Arc::clone(state));
        // Before its thread and its lane: from here on, a person who takes
        // control cancels it.
        let order = turns::Order::accept(conn.id);
        std::thread::spawn(move || {
            let seq = env.seq;
            let env = match env.req {
                AgentRequest::Subscribe(filter) => {
                    drop(order);
                    conn.stream_events(seq, filter);
                    conn.in_flight.fetch_sub(1, Ordering::SeqCst);
                    return;
                }
                AgentRequest::Unsubscribe { sub } => {
                    let _ = conn.reply(seq, &conn.unsubscribe(sub), None, &[]);
                    conn.in_flight.fetch_sub(1, Ordering::SeqCst);
                    return;
                }
                req => RequestEnvelope { req, ..env },
            };
            let shutdown = matches!(env.req, AgentRequest::Shutdown);
            let (resp, receipt, attachment) = serve(&state, conn.id, &order, env, bin);
            let sent = conn.reply(seq, &resp, receipt.as_ref(), &attachment);
            conn.in_flight.fetch_sub(1, Ordering::SeqCst);
            if shutdown {
                crate::keys::release_all();
                crate::gamepad::release_all();
                conn.pipe.flush();
                crate::runs::leaving();
                crate::history::flush();
                eprintln!("[vink-agent] Shutting down.");
                std::process::exit(0);
            }
            if let Err(e) = sent {
                eprintln!("[vink-agent] Could not answer a request: {e:#}");
            }
        });
    }
    Ok(())
}

/// Runs one request: its answer, its receipt and its binary payload.
fn serve(
    state: &AgentState,
    conn_id: u64,
    order: &turns::Order,
    env: RequestEnvelope,
    mut input: Vec<u8>,
) -> (AgentResponse, Option<crate::dispatch::Receipt>, Vec<u8>) {
    match env.req {
        AgentRequest::Receipt { request_id } => (
            receipt_response(&state.dispatcher, &request_id),
            None,
            Vec::new(),
        ),
        AgentRequest::Status => (
            AgentResponse::ok(ReplyData::Status {
                agent: &build_agent_status(),
                exec_enabled: state.config.allow_exec,
                launch_restricted: state.config.restrict_launch,
                lanes: state.dispatcher.lanes(),
                event_seq: crate::events::last_seq(),
            }),
            None,
            Vec::new(),
        ),
        req => {
            let mut attachment = Vec::new();
            let _entered = order.enter();
            // Before it waits for its lane, so that an order running there
            // stops and makes room.
            take_control(&req, &state.config, conn_id);
            let watches = without_hover(&req, conn_id);
            let mut run = |id, deadline_ms, req| {
                state.dispatcher.run(id, deadline_ms, req, app_lane, |r| {
                    let input = std::mem::take(&mut input);
                    let (resp, bin) = handle_and_warn(r, input, &state.config, conn_id);
                    attachment = bin;
                    resp
                })
            };
            let (resp, receipt) = match watches {
                Some(watches) => match run(None, Some(0), req) {
                    (resp, _) if resp.code() == Some("expired") => run(None, None, watches),
                    answer => answer,
                },
                None => run(env.id, env.deadline_ms, req),
            };
            (resp, receipt, attachment)
        }
    }
}

/// When `req` only moves the mouse of someone who watches over an app, the same
/// request without moving it. It must not wait for an action of the agent: a
/// view sends one request at a time, so the click that stops that action would
/// wait behind it.
fn without_hover(req: &AgentRequest, conn_id: u64) -> Option<AgentRequest> {
    let AgentRequest::LiveInput {
        events,
        control_lease_ms: Some(_),
        ..
    } = req
    else {
        return None;
    };
    let moves =
        |e: &crate::protocol::LiveEvent| matches!(e, crate::protocol::LiveEvent::Move { .. });
    if events.is_empty() || !events.iter().all(moves) {
        return None;
    }
    // Who has control may be dragging.
    if target_place(req).is_some_and(|place| turns::controller_of(&place, conn_id).1) {
        return None;
    }
    let mut req = req.clone();
    if let AgentRequest::LiveInput { events, .. } = &mut req {
        events.clear();
    }
    Some(req)
}

/// Gives the app to a person whose live input acts on it, or keeps it theirs.
fn take_control(req: &AgentRequest, config: &AgentConfig, conn_id: u64) {
    let AgentRequest::LiveInput {
        events,
        control_lease_ms: Some(lease_ms),
        ..
    } = req
    else {
        return;
    };
    turns::renew(conn_id);
    if events.iter().any(crate::live_input::takes_control)
        && ensure_safe_for_input(config.allow_console_input).is_ok()
        && let Some(place) = target_place(req)
    {
        turns::take(&place, conn_id, *lease_ms);
    }
}

/// The `receipt` op: what happened to a request, without waiting for it.
fn receipt_response(dispatcher: &crate::dispatch::Dispatcher, id: &str) -> AgentResponse {
    match dispatcher.receipt(id) {
        Some((receipt, response)) => AgentResponse::ok(ReplyData::Receipt {
            receipt: &receipt,
            response: response.as_ref(),
        }),
        None => AgentResponse::err_code(
            ErrorCode::UnknownId,
            format!(
                "This agent knows no request with id {id}: it restarted since, or the request is older than the receipts it keeps."
            ),
        ),
    }
}

/// Handles a request: its answer and the binary payload that goes with it.
/// Whether `req` can be a step of a batch: input, waits and copying text.
fn batchable(req: &AgentRequest) -> bool {
    use AgentRequest as R;
    matches!(
        req,
        R::Focus { .. }
            | R::Key { .. }
            | R::TypeText { .. }
            | R::MouseMove { .. }
            | R::Click { .. }
            | R::Drag { .. }
            | R::Scroll { .. }
            | R::UiAct { .. }
            | R::WaitWindow { .. }
            | R::WaitVisual { .. }
            | R::WaitLog { .. }
            | R::Pause { .. }
            | R::ClipboardSet { image: false, .. }
            | R::KeyDown { .. }
            | R::KeyUp { .. }
            | R::MouseMoveRelative { .. }
            | R::Gamepad { .. }
    )
}

fn wait_log(watch: Result<crate::runs::LogWatch>, req: &AgentRequest) -> AgentResponse {
    let AgentRequest::WaitLog {
        contains,
        timeout_ms,
        ..
    } = req
    else {
        return AgentResponse::err("This is not a wait for a log line");
    };
    match watch.and_then(|w| w.wait(contains, Duration::from_millis(*timeout_ms))) {
        Ok(result) => AgentResponse::ok(ReplyData::WaitLog(&result)),
        Err(e) => action_error(e),
    }
}

/// Runs the steps of a batch in order, reporting each one. It ends at the step
/// where a person takes control of an app it acts on, whatever `stop_on_error`
/// says: the steps left were meant for what the app showed before.
fn run_batch(
    steps: Vec<AgentRequest>,
    stop_on_error: bool,
    config: &AgentConfig,
    conn_id: u64,
) -> AgentResponse {
    if steps.is_empty() {
        return AgentResponse::err("A batch needs at least one step");
    }
    if let Some((i, step)) = steps.iter().enumerate().find(|(_, s)| !batchable(s)) {
        return AgentResponse::err(format!(
            "Step {i} ({}) cannot run in a batch: steps are input, waits and clipboard_set with text",
            crate::dispatch::op_name(step)
        ));
    }
    // All its apps at once: its waits end too when a person takes one, and
    // nothing is copied for a paste that will not come.
    for place in input_steps(&steps).filter_map(target_place) {
        if let Err(refusal) = turns::aim_at(place) {
            return action_error(refusal.into());
        }
    }
    // Before the first step: the line that a step waits for may come while the
    // steps before it are still running.
    let mut watches: Vec<_> = steps
        .iter()
        .map(|step| match step {
            AgentRequest::WaitLog { run_id, since, .. } => {
                Some(crate::runs::LogWatch::new(run_id, *since))
            }
            _ => None,
        })
        .collect();
    let started = std::time::Instant::now();
    let mut results = Vec::with_capacity(steps.len());
    let mut failed_step = None;
    let mut completed = 0;
    for (i, step) in steps.into_iter().enumerate() {
        let op = crate::dispatch::op_name(&step);
        let t = std::time::Instant::now();
        let resp = match turns::check() {
            Ok(()) if let Some(watch) = watches[i].take() => wait_log(watch, &step),
            Ok(()) => handle_and_warn(step, Vec::new(), config, conn_id).0,
            Err(refusal) => action_error(refusal.into()),
        };
        let ms = t.elapsed().as_millis() as u64;
        let (ok, result) = match resp {
            // A wait that timed out did not do what the plan needs.
            AgentResponse::Ok { data } if data["met"].as_bool() == Some(false) => (
                false,
                BatchStep::WaitTimedOut {
                    op,
                    ok: false,
                    ms,
                    error: data["note"].as_str().unwrap_or("The wait timed out").into(),
                    data,
                },
            ),
            AgentResponse::Ok { data } => (
                true,
                BatchStep::Done {
                    op,
                    ok: true,
                    ms,
                    data,
                },
            ),
            AgentResponse::Error { message, code } => (
                false,
                BatchStep::Failed {
                    op,
                    ok: false,
                    ms,
                    error: message,
                    code,
                },
            ),
        };
        results.push(result);
        if ok {
            completed += 1;
        } else {
            failed_step.get_or_insert(i);
            if stop_on_error || turns::check().is_err() {
                break;
            }
        }
    }
    AgentResponse::ok(ReplyData::Batch {
        completed,
        failed_step,
        elapsed_ms: started.elapsed().as_millis() as u64,
        steps: &results,
    })
}

/// [`handle_request`], and a `warning` in the answer when the input went to a
/// window that Windows does not let the agent reach.
fn handle_and_warn(
    req: AgentRequest,
    input: Vec<u8>,
    config: &AgentConfig,
    conn_id: u64,
) -> (AgentResponse, Vec<u8>) {
    let live = matches!(req, AgentRequest::LiveInput { .. });
    let (mut resp, bin) = handle_request(req, input, config, conn_id);
    if let Some(pid) = turns::take_deaf()
        && !live
        && let AgentResponse::Ok { data } = &mut resp
        && let Some(answer) = data.as_object_mut()
    {
        let name = crate::process::process_name_for_pid(pid);
        answer.insert("warning".into(), deaf_window(&name, pid).into());
    }
    (resp, bin)
}

fn deaf_window(name: &str, pid: u32) -> String {
    format!(
        "The window belongs to {name} (pid {pid}), which has more rights than the agent, so Windows drops the input sent to it without an error. It probably did nothing: check with a screenshot. If it is an app that runs as administrator, use the elevated agent (`vink autostart install --elevated`). If it is a message of Windows, end the app that caused it"
    )
}

/// Runs `req`; `input` is the binary data that came with it. Returns the
/// answer and its binary payload.
fn handle_request(
    req: AgentRequest,
    input: Vec<u8>,
    config: &AgentConfig,
    conn_id: u64,
) -> (AgentResponse, Vec<u8>) {
    match req {
        AgentRequest::Screenshot {
            hwnd,
            process_name,
            title_contains,
            run_id,
            client_area,
            max_width,
            method,
            format,
            quality,
            since_frame,
            transient,
        } => {
            let resolved_hwnd = if hwnd.is_some()
                || process_name.is_some()
                || title_contains.is_some()
                || run_id.is_some()
            {
                match find_window(
                    hwnd,
                    process_name.as_deref(),
                    title_contains.as_deref(),
                    run_id.as_deref(),
                ) {
                    Ok(Some(w)) => Some(w.hwnd),
                    Ok(None) => {
                        return (
                            AgentResponse::err("No matching window found for screenshot"),
                            Vec::new(),
                        );
                    }
                    Err(e) => return (AgentResponse::err(format!("{e:#}")), Vec::new()),
                }
            } else {
                None
            };
            let req = CaptureRequest {
                hwnd: resolved_hwnd,
                client_area,
                max_width,
                method,
                format,
                quality,
                since_frame: since_frame.as_deref(),
                transient,
            };
            // The image travels as the answer's attachment, so the agent
            // never writes files for its clients.
            match capture_frame(&req) {
                Ok((res, image)) => (AgentResponse::ok(ReplyData::Screenshot(&res)), image),
                Err(e) => (AgentResponse::err(format!("{e:#}")), Vec::new()),
            }
        }
        AgentRequest::Batch {
            steps,
            stop_on_error,
        } => (run_batch(steps, stop_on_error, config, conn_id), Vec::new()),
        AgentRequest::ClipboardGet { image } => match crate::clipboard::get(image) {
            Ok((contents, img)) => {
                let png = match img.map(|i| crate::imagediff::encode_png(&i)).transpose() {
                    Ok(png) => png.unwrap_or_default(),
                    Err(e) => return (AgentResponse::err(format!("{e:#}")), Vec::new()),
                };
                (AgentResponse::ok(ReplyData::ClipboardGet(&contents)), png)
            }
            Err(e) => (AgentResponse::err(format!("{e:#}")), Vec::new()),
        },
        AgentRequest::ClipboardSet { text, image } => {
            let img = if image {
                if input.is_empty() {
                    return (
                        AgentResponse::err(
                            "clipboard_set with image needs the PNG as the request's attachment",
                        ),
                        Vec::new(),
                    );
                }
                match crate::imagediff::decode_png(&input) {
                    Ok(img) => Some(img),
                    Err(e) => {
                        return (
                            AgentResponse::err(format!("Not a PNG image: {e:#}")),
                            Vec::new(),
                        );
                    }
                }
            } else {
                None
            };
            let resp = match crate::clipboard::set(text.as_deref(), img.as_ref()) {
                Ok(sequence) => AgentResponse::ok(ReplyData::ClipboardSet {
                    text_chars: text.as_ref().map(|t| t.chars().count()),
                    image: img.as_ref().map(|i| [i.width, i.height]),
                    sequence,
                }),
                Err(e) => AgentResponse::err(format!("{e:#}")),
            };
            (resp, Vec::new())
        }
        AgentRequest::RunHealth {
            run_id,
            label,
            tail_lines,
            include_frame,
            max_width,
            format,
        } => match crate::health::build(
            run_id.as_deref(),
            label.as_deref(),
            tail_lines,
            include_frame,
            max_width,
            format,
        ) {
            Ok((report, frame)) => (AgentResponse::ok(ReplyData::RunHealth(&report)), frame),
            Err(e) => (AgentResponse::err(format!("{e:#}")), Vec::new()),
        },
        req => (act(req, config, conn_id), Vec::new()),
    }
}

fn act(req: AgentRequest, config: &AgentConfig, conn_id: u64) -> AgentResponse {
    let allow_console_input = config.allow_console_input;
    let allow_exec = config.allow_exec;
    match req {
        AgentRequest::Ping => AgentResponse::ok(ReplyData::Ping { pong: true }),
        AgentRequest::Receipt { .. } => {
            AgentResponse::err("receipt is answered before requests are dispatched")
        }
        AgentRequest::Status => {
            AgentResponse::err("status is answered before requests are dispatched")
        }
        AgentRequest::Windows { only_visible } => {
            AgentResponse::ok(ReplyData::Windows(&list_windows(only_visible)))
        }
        AgentRequest::Launch {
            exe,
            args,
            env,
            working_dir,
            wait_process,
            timeout_ms,
            run_as_invoker,
            elevated,
            hide_rdp,
            gamepad,
            input,
            steam,
            instance,
            capture_output,
            label,
            log_files,
            crash_monitor,
            handover_ms,
            linger_ms,
            context,
        } => {
            if config.restrict_launch && !env.is_empty() {
                return AgentResponse::err(
                    "This elevated vink-agent does not accept custom environment variables from standard clients. Register it with `vink autostart install --elevated --admin-clients-only` if an elevated app needs [instances] env.",
                );
            }
            // Held until the process exists, so the checked file is the one launched.
            let guard = if config.restrict_launch {
                match crate::policy::check_launch_allowed(
                    std::path::Path::new(&exe),
                    &args,
                    working_dir.as_deref(),
                ) {
                    Ok(g) => Some(g),
                    Err(e) => return AgentResponse::err(format!("{e:#}")),
                }
            } else {
                None
            };
            let exe = guard.as_ref().map_or(exe.as_str(), |g| g.path.as_str());
            let files = match &instance {
                Some(i) => crate::instances::Files::of(std::path::Path::new(exe), i),
                None => Ok(None),
            };
            let files = files.and_then(|files| {
                if config.restrict_launch
                    && let Some(files) = &files
                {
                    files.check_standard_user_can_write()?;
                }
                Ok(files)
            });
            let files = match files {
                Ok(f) => f,
                Err(e) => return AgentResponse::err(format!("{e:#}")),
            };
            // Marked before the app starts, so its first lines count.
            let marks: Vec<_> = log_files
                .iter()
                .map(|f| {
                    let own = files
                        .as_ref()
                        .and_then(|i| i.stored(std::path::Path::new(f)));
                    let own = own.map(|p| p.display().to_string());
                    crate::profile::LogMark::now(own.as_ref().unwrap_or(f))
                })
                .collect();
            match launch_app(LaunchSpec {
                exe,
                args: &args,
                env: &env,
                working_dir: working_dir.as_deref(),
                wait_process: wait_process.as_deref(),
                timeout_ms,
                run_as_invoker,
                elevated,
                hide_rdp,
                gamepad,
                input,
                steam,
                instance: instance.as_ref(),
                own_programs: !config.restrict_launch,
                capture_output,
                label,
                crash_monitor,
                handover_ms,
                context: context.map(|c| *c).unwrap_or_default(),
            }) {
                Ok(res) => {
                    if let Some(run_id) = &res.run_id
                        && !marks.is_empty()
                    {
                        let _ = crate::runs::set_log_marks(run_id, marks);
                    }
                    if let (Some(run_id), Some(target)) = (&res.run_id, &wait_process) {
                        let linger = linger_ms.map(Duration::from_millis);
                        let _ = crate::runs::set_target(run_id, target, linger);
                    }
                    AgentResponse::ok(ReplyData::Launch(&res))
                }
                Err(e) => AgentResponse::err(format!("{e:#}")),
            }
        }
        AgentRequest::Exec {
            command,
            shell,
            working_dir,
            timeout_ms,
        } => {
            if !allow_exec {
                return AgentResponse::err(if config.restrict_launch {
                    "`exec` is disabled on this elevated vink-agent because standard processes can reach it. Register it with `vink autostart install --elevated --allow-exec` (or `--admin-clients-only`) to enable it; Windows asks for administrator approval."
                } else {
                    "Remote `exec` is disabled on this vink-agent (--disable-exec)."
                });
            }
            match exec_command(&command, shell, working_dir.as_deref(), timeout_ms) {
                Ok(res) => AgentResponse::ok(ReplyData::Exec(&res)),
                Err(e) => AgentResponse::err(format!("{e:#}")),
            }
        }
        AgentRequest::Focus {
            hwnd,
            process_name,
            title_contains,
            run_id,
        } => {
            if let Err(e) = ensure_safe_for_input(allow_console_input) {
                return AgentResponse::err(format!("{e:#}"));
            }
            let win = match find_window(
                hwnd,
                process_name.as_deref(),
                title_contains.as_deref(),
                run_id.as_deref(),
            ) {
                Ok(Some(w)) => w,
                Ok(None) => return AgentResponse::err("No matching window found"),
                Err(e) => return AgentResponse::err(format!("{e:#}")),
            };
            if let Err(refusal) = turns::aim_at_window(win.hwnd) {
                return action_error(refusal.into());
            }
            match focus_window(win.hwnd) {
                Ok(()) => AgentResponse::ok(ReplyData::Focus(&win)),
                Err(e) => action_error(e),
            }
        }
        AgentRequest::WaitWindow {
            process_name,
            title_contains,
            run_id,
            gone,
            timeout_ms,
        } => match wait_for_window(
            process_name.as_deref(),
            title_contains.as_deref(),
            run_id.as_deref(),
            gone,
            timeout_ms,
        ) {
            Ok(Some(win)) => AgentResponse::ok(ReplyData::WaitWindowFound {
                found: true,
                window: &win,
            }),
            Ok(None) => AgentResponse::ok(ReplyData::WaitWindowGone { gone: true }),
            Err(e) => action_error(e),
        },
        AgentRequest::WaitVisual {
            hwnd,
            process_name,
            title_contains,
            run_id,
            condition,
            quiet_ms,
            threshold,
            timeout_ms,
        } => {
            let target = crate::visual::Target {
                hwnd,
                process_name: process_name.as_deref(),
                title_contains: title_contains.as_deref(),
                run_id: run_id.as_deref(),
            };
            match crate::visual::wait(&target, condition, quiet_ms, threshold, timeout_ms) {
                Ok(res) => AgentResponse::ok(ReplyData::WaitVisual(&res)),
                Err(e) => action_error(e),
            }
        }
        AgentRequest::WaitLog {
            ref run_id, since, ..
        } => wait_log(crate::runs::LogWatch::new(run_id, since), &req),
        AgentRequest::Pause { ms } => match turns::pause(Duration::from_millis(ms)) {
            Ok(()) => AgentResponse::ok(ReplyData::Pause { paused_ms: ms }),
            Err(refusal) => action_error(refusal.into()),
        },
        AgentRequest::ProcessStatus { pid, process_name } => {
            match query_process_status(pid, process_name.as_deref()) {
                Ok(res) => AgentResponse::ok(ReplyData::ProcessStatus(&res)),
                Err(e) => AgentResponse::err(format!("{e:#}")),
            }
        }
        AgentRequest::Screenshot { .. }
        | AgentRequest::Batch { .. }
        | AgentRequest::ClipboardGet { .. }
        | AgentRequest::ClipboardSet { .. }
        | AgentRequest::RunHealth { .. } => {
            AgentResponse::err("this request is answered by handle_request")
        }
        AgentRequest::Key {
            keys,
            hold_ms,
            delay_ms,
            focus_process,
            run_id,
            frame_id,
        } => {
            if let Err(e) = ensure_safe_for_input(allow_console_input) {
                return AgentResponse::err(format!("{e:#}"));
            }
            let focused_hwnd = match focus_for_keys(
                frame_id.as_deref(),
                focus_process.as_deref(),
                run_id.as_deref(),
            ) {
                Ok(h) => h,
                Err(e) => return action_error(e),
            };
            let sent = match app_of(focused_hwnd) {
                Some(app) => app.key_sequence(&keys, hold_ms, delay_ms),
                None => send_key_sequence(&keys, hold_ms, delay_ms),
            };
            match sent {
                Ok(()) => {
                    if let Some(h) = focused_hwnd {
                        crate::perf::note_input_for_hwnd(h);
                    } else if let Some(p) = focus_process.as_deref() {
                        crate::perf::note_input_for_process(p);
                    }
                    AgentResponse::ok(ReplyData::Key { sent: &keys })
                }
                Err(e) => action_error(e),
            }
        }
        AgentRequest::TypeText {
            text,
            hold_ms,
            delay_ms,
            focus_process,
            run_id,
            frame_id,
        } => {
            if let Err(e) = ensure_safe_for_input(allow_console_input) {
                return AgentResponse::err(format!("{e:#}"));
            }
            let focused_hwnd = match focus_for_keys(
                frame_id.as_deref(),
                focus_process.as_deref(),
                run_id.as_deref(),
            ) {
                Ok(h) => h,
                Err(e) => return action_error(e),
            };
            let typed = match app_of(focused_hwnd) {
                Some(app) => app.text(&text, hold_ms, delay_ms),
                None => send_unicode_text(&text, hold_ms, delay_ms),
            };
            match typed {
                Ok(chars) => {
                    if let Some(h) = focused_hwnd {
                        crate::perf::note_input_for_hwnd(h);
                    } else if let Some(p) = focus_process.as_deref() {
                        crate::perf::note_input_for_process(p);
                    }
                    AgentResponse::ok(ReplyData::TypeText { typed_chars: chars })
                }
                Err(e) => action_error(e),
            }
        }
        AgentRequest::MouseMove {
            x,
            y,
            relative_to_process,
            relative_to_hwnd,
            run_id,
            client_area,
            frame_id,
        } => {
            if let Err(e) = ensure_safe_for_input(allow_console_input) {
                return AgentResponse::err(format!("{e:#}"));
            }
            let target = PointerTarget {
                frame_id: frame_id.as_deref(),
                relative_to_hwnd,
                relative_to_process: relative_to_process.as_deref(),
                run_id: run_id.as_deref(),
                client_area,
            };
            let (points, rect, hwnd, checked) = match target.resolve(&[(x, y)], 1, false) {
                Ok(t) => t,
                Err(e) => return action_error(e),
            };
            let moved = match app_of(hwnd) {
                Some(app) => {
                    let at = resolve_screen_xy(points[0].0, points[0].1, rect);
                    app.move_to(at.0, at.1).map(|()| at)
                }
                None => send_mouse_move(points[0].0, points[0].1, rect),
            };
            match moved {
                Ok((sx, sy)) => AgentResponse::ok(ReplyData::MouseMoveOrClick {
                    screen_x: sx,
                    screen_y: sy,
                    frame: checked.as_ref().map(action_frame),
                }),
                Err(e) => action_error(e),
            }
        }
        AgentRequest::Click {
            x,
            y,
            button,
            double,
            relative_to_process,
            relative_to_hwnd,
            run_id,
            client_area,
            hold_ms,
            frame_id,
        } => {
            if let Err(e) = ensure_safe_for_input(allow_console_input) {
                return AgentResponse::err(format!("{e:#}"));
            }
            let target = PointerTarget {
                frame_id: frame_id.as_deref(),
                relative_to_hwnd,
                relative_to_process: relative_to_process.as_deref(),
                run_id: run_id.as_deref(),
                client_area,
            };
            let (points, rect, target_hwnd, checked) = match target.resolve(&[(x, y)], 1, true) {
                Ok(t) => t,
                Err(e) => return action_error(e),
            };
            let clicked = match app_of(target_hwnd) {
                Some(app) => {
                    let at = resolve_screen_xy(points[0].0, points[0].1, rect);
                    app.click(at, button, double, hold_ms).map(|()| at)
                }
                None => send_mouse_click(points[0].0, points[0].1, button, double, rect, hold_ms),
            };
            match clicked {
                Ok((sx, sy)) => {
                    if let Some(h) = target_hwnd.or(relative_to_hwnd) {
                        crate::perf::note_input_for_hwnd(h);
                    } else if let Some(p) = relative_to_process.as_deref() {
                        crate::perf::note_input_for_process(p);
                    }
                    AgentResponse::ok(ReplyData::MouseMoveOrClick {
                        screen_x: sx,
                        screen_y: sy,
                        frame: checked.as_ref().map(action_frame),
                    })
                }
                Err(e) => action_error(e),
            }
        }
        AgentRequest::Drag {
            x1,
            y1,
            x2,
            y2,
            button,
            steps,
            duration_ms,
            relative_to_process,
            relative_to_hwnd,
            run_id,
            client_area,
            frame_id,
        } => {
            if let Err(e) = ensure_safe_for_input(allow_console_input) {
                return AgentResponse::err(format!("{e:#}"));
            }
            let target = PointerTarget {
                frame_id: frame_id.as_deref(),
                relative_to_hwnd,
                relative_to_process: relative_to_process.as_deref(),
                run_id: run_id.as_deref(),
                client_area,
            };
            // Only the start must be on the window: a drag may end elsewhere.
            let resolved = target.resolve(&[(x1, y1), (x2, y2)], 1, true);
            let (points, rect, hwnd, checked) = match resolved {
                Ok(t) => t,
                Err(e) => return action_error(e),
            };
            let dragged = match app_of(hwnd) {
                Some(app) => {
                    let [from, to] =
                        [0, 1].map(|i| resolve_screen_xy(points[i].0, points[i].1, rect));
                    app.drag(from, to, button, steps, duration_ms)
                        .map(|()| (from, to))
                }
                None => send_mouse_drag(points[0], points[1], button, steps, duration_ms, rect),
            };
            match dragged {
                Ok(((sx1, sy1), (sx2, sy2))) => AgentResponse::ok(ReplyData::Drag {
                    from: [sx1, sy1],
                    to: [sx2, sy2],
                    frame: checked.as_ref().map(action_frame),
                }),
                Err(e) => action_error(e),
            }
        }
        AgentRequest::Scroll {
            delta,
            horizontal,
            x,
            y,
            relative_to_process,
            relative_to_hwnd,
            run_id,
            client_area,
            frame_id,
        } => {
            if let Err(e) = ensure_safe_for_input(allow_console_input) {
                return AgentResponse::err(format!("{e:#}"));
            }
            let target = PointerTarget {
                frame_id: frame_id.as_deref(),
                relative_to_hwnd,
                relative_to_process: relative_to_process.as_deref(),
                run_id: run_id.as_deref(),
                client_area,
            };
            let at: Vec<(i32, i32)> = x.zip(y).into_iter().collect();
            let (points, rect, hwnd, checked) = match target.resolve(&at, at.len(), false) {
                Ok(t) => t,
                Err(e) => return action_error(e),
            };
            let at = points.first().copied();
            let scrolled = match app_of(hwnd) {
                Some(app) => {
                    let at = at.map(|(x, y)| resolve_screen_xy(x, y, rect));
                    at.map_or(Ok(()), |(x, y)| app.move_to(x, y))
                        .and_then(|()| app.scroll(delta, horizontal))
                        .map(|()| at)
                }
                None => send_mouse_scroll(delta, horizontal, at, rect),
            };
            match scrolled {
                Ok(moved) => AgentResponse::ok(ReplyData::Scroll {
                    delta,
                    horizontal,
                    at: moved,
                    frame: checked.as_ref().map(action_frame),
                }),
                Err(e) => action_error(e),
            }
        }
        AgentRequest::Kill {
            run_id: Some(run_id),
            ..
        } => match crate::runs::kill(&run_id) {
            Ok(res) => AgentResponse::ok(ReplyData::KillRun(&res)),
            Err(e) => AgentResponse::err(format!("{e:#}")),
        },
        AgentRequest::Kill {
            pid, process_name, ..
        } => match kill_process(pid, process_name.as_deref()) {
            Ok(killed) => AgentResponse::ok(ReplyData::Kill {
                killed_pids: &killed,
            }),
            Err(e) => AgentResponse::err(format!("{e:#}")),
        },
        AgentRequest::Stop {
            run_id,
            label,
            grace_ms,
        } => {
            let grace = Duration::from_millis(grace_ms);
            let ids = match (run_id, label) {
                (Some(id), _) => vec![id],
                (None, Some(label)) => crate::runs::running_with_label(&label),
                (None, None) => return AgentResponse::err("stop needs a run_id or a label"),
            };
            let results: Result<Vec<_>> =
                ids.iter().map(|id| crate::runs::stop(id, grace)).collect();
            match results {
                Ok(stopped) => AgentResponse::ok(ReplyData::Stop { stopped: &stopped }),
                Err(e) => AgentResponse::err(format!("{e:#}")),
            }
        }
        AgentRequest::Runs { run_id, label } => match run_id {
            Some(id) => match crate::runs::info(&id) {
                Ok(info) => AgentResponse::ok(ReplyData::RunsOne(&info)),
                Err(e) => AgentResponse::err(format!("{e:#}")),
            },
            None => AgentResponse::ok(ReplyData::Runs {
                runs: &crate::runs::list(label.as_deref()),
            }),
        },
        AgentRequest::RunsForget {
            run_ids,
            older_than_days,
            all,
        } => match crate::history::Selector::new(run_ids, older_than_days, all)
            .and_then(|what| crate::history::forget_here(&what))
        {
            Ok(done) => AgentResponse::ok(ReplyData::RunsForget(&done)),
            Err(e) => AgentResponse::err(format!("{e:#}")),
        },
        AgentRequest::RunOutput { run_id, tail_lines } => {
            match crate::runs::output(&run_id, tail_lines) {
                Ok(out) => AgentResponse::ok(ReplyData::RunOutput(&out)),
                Err(e) => AgentResponse::err(format!("{e:#}")),
            }
        }
        AgentRequest::UiTree {
            hwnd,
            process_name,
            title_contains,
            run_id,
            name,
            control_type,
            max_depth,
            max_nodes,
        } => {
            let win = match find_window(
                hwnd,
                process_name.as_deref(),
                title_contains.as_deref(),
                run_id.as_deref(),
            ) {
                Ok(Some(w)) => w,
                Ok(None) => return AgentResponse::err("No matching window found for ui_tree"),
                Err(e) => return AgentResponse::err(format!("{e:#}")),
            };
            let query = crate::uia::UiQuery {
                name,
                control_type,
                exact: false,
            };
            match crate::uia::tree(win.hwnd, &query, max_depth, max_nodes) {
                Ok(v) => AgentResponse::ok(ReplyData::UiTree(&v)),
                Err(e) => AgentResponse::err(format!("{e:#}")),
            }
        }
        AgentRequest::UiAct {
            hwnd,
            process_name,
            title_contains,
            run_id,
            name,
            control_type,
            exact,
            action,
            value,
        } => {
            if let Err(e) = ensure_safe_for_input(allow_console_input) {
                return AgentResponse::err(format!("{e:#}"));
            }
            let win = match find_window(
                hwnd,
                process_name.as_deref(),
                title_contains.as_deref(),
                run_id.as_deref(),
            ) {
                Ok(Some(w)) => w,
                Ok(None) => return AgentResponse::err("No matching window found for ui_act"),
                Err(e) => return AgentResponse::err(format!("{e:#}")),
            };
            if let Err(refusal) = turns::aim_at_window(win.hwnd) {
                return action_error(refusal.into());
            }
            let query = crate::uia::UiQuery {
                name,
                control_type,
                exact,
            };
            match crate::uia::act(win.hwnd, &query, action, value.as_deref()) {
                Ok(v) => AgentResponse::ok(ReplyData::UiAct(&v)),
                Err(e) => action_error(e),
            }
        }
        AgentRequest::Shutdown => AgentResponse::ok(ReplyData::Shutdown {
            shutting_down: true,
        }),
        AgentRequest::Subscribe(_) | AgentRequest::Unsubscribe { .. } => {
            AgentResponse::err("subscriptions are served by their connection")
        }
        AgentRequest::KeyDown {
            keys,
            lease_ms,
            focus_process,
            run_id,
            frame_id,
            release_on_disconnect,
        } => {
            if let Err(e) = ensure_safe_for_input(allow_console_input) {
                return AgentResponse::err(format!("{e:#}"));
            }
            let app = match focus_for_keys(
                frame_id.as_deref(),
                focus_process.as_deref(),
                run_id.as_deref(),
            ) {
                Ok(hwnd) => app_of(hwnd),
                Err(e) => return action_error(e),
            };
            let owner = release_on_disconnect.then_some(conn_id);
            match crate::keys::key_down(app.as_ref(), &keys, lease_ms, owner) {
                Ok((clamped_ms, held_count)) => AgentResponse::ok(ReplyData::KeyDown {
                    held: &keys,
                    lease_ms: clamped_ms,
                    held_count,
                }),
                Err(e) => action_error(e),
            }
        }
        AgentRequest::KeyUp {
            keys,
            focus_process,
            run_id,
        } => {
            if let Err(e) = ensure_safe_for_input(allow_console_input) {
                return AgentResponse::err(format!("{e:#}"));
            }
            // The target only says which app's own keyboard; a key held in the
            // session's is released even if the window is gone.
            let window = if focus_process.is_some() || run_id.is_some() {
                find_window(None, focus_process.as_deref(), None, run_id.as_deref())
                    .ok()
                    .flatten()
                    .map(|w| w.hwnd)
            } else {
                None
            };
            if let Some(Err(refusal)) = window.map(turns::aim_at_window) {
                return action_error(refusal.into());
            }
            let app = app_of(window);
            match crate::keys::key_up(app.as_ref(), &keys) {
                Ok((released_count, remaining_held)) => AgentResponse::ok(ReplyData::KeyUp {
                    released: &keys,
                    released_count,
                    remaining_held,
                }),
                Err(e) => action_error(e),
            }
        }
        AgentRequest::MouseMoveRelative {
            dx,
            dy,
            steps,
            duration_ms,
            focus_process,
            run_id,
            frame_id,
        } => {
            if let Err(e) = ensure_safe_for_input(allow_console_input) {
                return AgentResponse::err(format!("{e:#}"));
            }
            let app = match focus_for_keys(
                frame_id.as_deref(),
                focus_process.as_deref(),
                run_id.as_deref(),
            ) {
                Ok(hwnd) => app_of(hwnd),
                Err(e) => return action_error(e),
            };
            let moved = match app {
                Some(app) => app.move_by(dx, dy, steps, duration_ms),
                None => send_mouse_move_relative(dx, dy, steps, duration_ms),
            };
            match moved {
                Ok(()) => AgentResponse::ok(ReplyData::MouseMoveRelative {
                    dx,
                    dy,
                    steps: steps.max(1),
                }),
                Err(e) => action_error(e),
            }
        }
        AgentRequest::Gamepad {
            pid,
            process_name,
            title_contains,
            hwnd,
            run_id,
            slot,
            steps,
            hold,
            lease_ms,
            reset,
            disconnect,
            release_on_disconnect,
        } => {
            if let Err(e) = ensure_safe_for_input(allow_console_input) {
                return AgentResponse::err(format!("{e:#}"));
            }
            let owner = release_on_disconnect.then_some(conn_id);
            match crate::gamepad::execute(crate::gamepad::GamepadParams {
                pid,
                hwnd,
                process_name: process_name.as_deref(),
                title_contains: title_contains.as_deref(),
                run_id: run_id.as_deref(),
                slot,
                steps: &steps,
                hold,
                lease_ms,
                reset,
                disconnect,
                disconnect_owner: owner,
            }) {
                Ok(data) => AgentResponse::ok(data),
                Err(e) => action_error(e),
            }
        }
        AgentRequest::RunPerf {
            run_id,
            label,
            window_ms,
            reset,
        } => {
            let resolved_id = match run_id {
                Some(id) => id,
                None => match crate::runs::newest_run_id(label.as_deref()) {
                    Some(id) => id,
                    None => {
                        return AgentResponse::err(match label {
                            Some(l) => format!("No run with label '{l}' is known to this agent"),
                            None => "No runs are known to this agent".into(),
                        });
                    }
                },
            };
            let info = match crate::runs::info(&resolved_id) {
                Ok(i) => i,
                Err(e) => return AgentResponse::err(format!("{e:#}")),
            };
            let pids = crate::runs::pids_of(&resolved_id);
            if reset {
                crate::perf::reset_for_pids(&pids);
            }
            let window = window_ms.map(Duration::from_millis);
            let perf =
                crate::perf::snapshot_for_run(&resolved_id, &pids, info.running, info.hung, window);
            AgentResponse::ok(ReplyData::RunPerf {
                run_id: &resolved_id,
                label: info.label.as_deref(),
                running: info.running,
                hung: info.hung,
                crashed: info.crash.is_some(),
                perf: &perf,
            })
        }
        AgentRequest::LiveInput {
            hwnd,
            run_id,
            area,
            events,
            lease_ms,
            control_lease_ms: _,
        } => {
            if let Err(e) = ensure_safe_for_input(allow_console_input) {
                return AgentResponse::err(format!("{e:#}"));
            }
            let sent = match find_window(Some(hwnd), None, None, run_id.as_deref()) {
                Ok(Some(win)) => {
                    let place = turns::place_of_pid(win.pid);
                    let (controller, yours) = turns::controller_of(&place, conn_id);
                    let events = match turns::aim_at(place) {
                        Ok(()) => &events[..],
                        // The cursor of someone who only watches, and keys that
                        // went up when the other person took control.
                        Err(_) if !events.iter().any(crate::live_input::takes_control) => &[],
                        Err(refusal) => return action_error(refusal.into()),
                    };
                    crate::live_input::run(win.hwnd, area, events, lease_ms, conn_id).map(|reply| {
                        crate::live_input::LiveInputReply {
                            controller: Some(controller),
                            has_control: yours,
                            ..reply
                        }
                    })
                }
                Ok(None) => {
                    crate::live_input::let_go(&events, conn_id);
                    return AgentResponse::err("The window is no longer open");
                }
                Err(e) => Err(e),
            };
            match sent {
                Ok(reply) => AgentResponse::ok(ReplyData::LiveInput(&reply)),
                Err(e) => action_error(e),
            }
        }
        AgentRequest::Control {
            action,
            run_id,
            pid,
            process_name,
            title_contains,
            hwnd,
            wait_ms,
        } => {
            let place = match control_target(
                run_id.as_deref(),
                pid,
                process_name.as_deref(),
                title_contains.as_deref(),
                hwnd,
            ) {
                Ok(place) => place,
                Err(e) => return AgentResponse::err(format!("{e:#}")),
            };
            let report = match action {
                ControlAction::Status => {
                    turns::status(place.as_ref(), Duration::from_millis(wait_ms))
                }
                ControlAction::Release => turns::release(place.as_ref(), conn_id),
            };
            AgentResponse::ok(ReplyData::Control(&report))
        }
        AgentRequest::GpuMemory => {
            AgentResponse::ok(ReplyData::GpuMemory(&crate::perf::query_gpu_memory()))
        }
        AgentRequest::NamedObjects { run_id, held_only } => {
            let pids = match run_id.as_deref().map(crate::runs::run_pids).transpose() {
                Ok(pids) => pids,
                Err(e) => return AgentResponse::err(format!("{e:#}")),
            };
            let report = crate::named_objects::report(pids, held_only);
            AgentResponse::ok(ReplyData::NamedObjects(&report))
        }
    }
}

/// Serves `clients` connections at once on a test pipe, with input allowed. In
/// tests it only reaches apps with their own (see `input.rs`).
#[cfg(test)]
pub(crate) fn serve_with_input(tag: &str, clients: usize) -> (String, std::thread::JoinHandle<()>) {
    let name = format!(r"\\.\pipe\vink-test-agent-{tag}-{}", std::process::id());
    let mut listener = PipeListener::bind(&name, PipeAccess::CurrentUser).unwrap();
    let state = Arc::new(AgentState {
        config: AgentConfig::resolve(1, true, false, ExecFlags::default(), false, false),
        dispatcher: crate::dispatch::Dispatcher::default(),
    });
    let server = std::thread::spawn(move || {
        std::thread::scope(|s| {
            for _ in 0..clients {
                let pipe = listener.accept().unwrap();
                s.spawn(|| handle_connection(pipe, Arc::clone(&state)).unwrap());
            }
        });
    });
    (name, server)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// Serves `clients` connections on a test pipe, as the agent does.
    fn serve(tag: &str, clients: usize) -> (String, std::thread::JoinHandle<()>) {
        let name = format!(r"\\.\pipe\vink-test-agent-{tag}-{}", std::process::id());
        let mut listener = PipeListener::bind(&name, PipeAccess::CurrentUser).unwrap();
        let state = Arc::new(AgentState {
            config: AgentConfig::resolve(1, false, false, ExecFlags::default(), false, false),
            dispatcher: crate::dispatch::Dispatcher::default(),
        });
        let server = std::thread::spawn(move || {
            for _ in 0..clients {
                let pipe = listener.accept().unwrap();
                handle_connection(pipe, Arc::clone(&state)).unwrap();
            }
        });
        (name, server)
    }

    #[test]
    fn answers_requests_on_one_connection_as_they_finish() {
        let (name, server) = serve("order", 1);
        let conn = crate::client::Connection::open(&name, Duration::from_secs(5)).unwrap();
        assert!(conn.has("attachments"));
        assert!(conn.has("run_target"));
        let slow = {
            let conn = Arc::clone(&conn);
            std::thread::spawn(move || {
                let started = Instant::now();
                let _ = conn.send(
                    &AgentRequest::WaitWindow {
                        process_name: Some("vink-no-such-process.exe".into()),
                        title_contains: None,
                        run_id: None,
                        gone: false,
                        timeout_ms: 800,
                    },
                    Duration::from_secs(10),
                );
                started.elapsed()
            })
        };
        std::thread::sleep(Duration::from_millis(100));
        // The ping overtakes the wait still running on the same connection.
        let started = Instant::now();
        let reply = conn
            .send(&AgentRequest::Ping, Duration::from_secs(5))
            .unwrap();
        assert!(
            matches!(reply.resp, AgentResponse::Ok { data } if data == serde_json::json!({"pong": true}))
        );
        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(slow.join().unwrap() >= Duration::from_millis(700));
        conn.close();
        drop(conn);
        server.join().unwrap();
    }

    #[test]
    fn clients_of_an_older_vink_get_a_readable_error() {
        let (name, server) = serve("old", 1);
        let pipe = Pipe::connect(&name, Duration::from_secs(5)).unwrap();
        pipe.write_all(b"{\"v\":2,\"op\":\"ping\"}\n", Some(Duration::from_secs(5)))
            .unwrap();
        let mut line = Vec::new();
        let mut byte = [0u8; 1];
        while pipe
            .read_exact(&mut byte, Some(Duration::from_secs(5)))
            .is_ok()
            && byte[0] != b'\n'
        {
            line.push(byte[0]);
        }
        let resp: AgentResponse = serde_json::from_slice(&line).unwrap();
        match resp {
            AgentResponse::Error { message, .. } => {
                assert!(message.contains("Protocol mismatch"), "{message}")
            }
            other => panic!("expected an error, got {other:?}"),
        }
        server.join().unwrap();
    }

    #[test]
    fn another_protocol_is_refused_in_the_hello() {
        let (name, server) = serve("proto", 1);
        let pipe = Pipe::connect(&name, Duration::from_secs(5)).unwrap();
        let mut first = wire::MAGIC.to_vec();
        first.extend(
            wire::encode(
                &serde_json::json!({ "hello": { "protocol": 99, "vink_version": "9.9.9" } }),
                &[],
            )
            .unwrap(),
        );
        pipe.write_all(&first, Some(Duration::from_secs(5)))
            .unwrap();
        let reply = wire::read_hello_reply(&pipe, Duration::from_secs(5)).unwrap();
        let message = reply["error"]["message"].as_str().unwrap();
        assert!(message.contains("Protocol mismatch"), "{message}");
        server.join().unwrap();
    }
}

#[cfg(test)]
mod policy_tests {
    use super::*;

    fn resolve(exec: ExecFlags, admin_only: bool, elevated: bool) -> AgentConfig {
        AgentConfig::resolve(1, false, false, exec, admin_only, elevated)
    }

    #[test]
    fn standard_agent_keeps_exec_unless_disabled() {
        let c = resolve(ExecFlags::default(), false, false);
        assert!(c.allow_exec && !c.restrict_launch);
        let c = resolve(
            ExecFlags {
                disable_exec: true,
                allow_exec: false,
            },
            false,
            false,
        );
        assert!(!c.allow_exec);
    }

    #[test]
    fn elevated_agent_for_standard_clients_is_restricted() {
        let c = resolve(ExecFlags::default(), false, true);
        assert!(!c.allow_exec && c.restrict_launch);
        let c = resolve(
            ExecFlags {
                disable_exec: false,
                allow_exec: true,
            },
            false,
            true,
        );
        assert!(c.allow_exec && c.restrict_launch);
    }

    #[test]
    fn elevated_agent_for_admins_only_is_unrestricted() {
        let c = resolve(ExecFlags::default(), true, true);
        assert!(c.allow_exec && !c.restrict_launch);
    }

    #[test]
    fn restricted_agent_refuses_custom_launch_env() {
        let c = resolve(ExecFlags::default(), false, true);
        let resp = act(
            AgentRequest::Launch {
                exe: r"C:\Windows\System32\cmd.exe".into(),
                args: vec![],
                env: std::collections::BTreeMap::from([("FOO".into(), "bar".into())]),
                working_dir: None,
                wait_process: None,
                timeout_ms: 1000,
                run_as_invoker: false,
                elevated: false,
                hide_rdp: false,
                gamepad: false,
                input: Default::default(),
                steam: false,
                instance: None,
                capture_output: false,
                label: None,
                log_files: vec![],
                crash_monitor: false,
                handover_ms: None,
                linger_ms: None,
                context: None,
            },
            &c,
            0,
        );
        match resp {
            AgentResponse::Error { message, .. } => {
                assert!(message.contains("environment variables"), "{message}");
            }
            other => panic!("expected error, got {other:?}"),
        }
    }
}
