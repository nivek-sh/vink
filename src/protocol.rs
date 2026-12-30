use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

mod replies;
pub use replies::{ActionFrame, BatchStep, ErrorCode, GamepadShim, ReplyData};

/// Default agent instance number. It selects the agent's named pipe; the name
/// `port` is kept from the TCP transport used before protocol 2.
pub const DEFAULT_PORT: u16 = 47291;

/// Version of the wire format (see `wire.rs`). Bump it on any incompatible
/// change; compatible additions are features offered in the hello instead.
/// Protocol 1 was the unversioned TCP format of vink 0.1.0-alpha.3 and
/// earlier, protocol 2 one JSON line per connection.
pub const PROTOCOL_VERSION: u32 = 3;

/// A request as it travels in a frame: `{"seq": 7, "op": "...", ...}`. The
/// answer carries the same `seq`.
///
/// `id` asks the agent for a receipt: the same id again returns the first
/// result instead of acting twice (see `dispatch.rs`). `deadline_ms` bounds
/// how long the request may wait for its lane before it expires unrun.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RequestEnvelope {
    #[serde(default)]
    pub seq: Option<u64>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub deadline_ms: Option<u64>,
    #[serde(flatten)]
    pub req: AgentRequest,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RequestEnvelopeRef<'a> {
    pub seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
    #[serde(flatten)]
    pub req: &'a AgentRequest,
}

/// A response as it travels in a frame: the request's `seq`, the response,
/// and the receipt when the request had an id.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ResponseEnvelope<'a> {
    pub seq: Option<u64>,
    #[serde(flatten)]
    pub resp: &'a AgentResponse,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt: Option<&'a crate::dispatch::Receipt>,
}

/// Launches another copy of an app that normally allows only one, next to
/// the copies already running.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Instance {
    /// Letters, digits, `-` and `_`.
    pub name: String,
    /// Named objects (mutexes, events, semaphores, sections) that each
    /// instance gets its own of, without `Local\\`; `*` matches any text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub objects: Vec<String>,
    /// Folders it has its own version of; it shares the others. Full paths,
    /// or starting with a variable such as `{app_dir}` (see `instances.rs`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<String>,
}

/// Validates an instance name before it becomes part of object names,
/// folder paths, or run labels.
pub fn check_instance_name(name: &str) -> anyhow::Result<()> {
    let ok = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    anyhow::ensure!(
        (1..=32).contains(&name.len()) && name.chars().all(ok),
        "Instance name {name:?} is not valid: use 1 to 32 letters, digits, - or _"
    );
    Ok(())
}

impl Instance {
    /// The instance's name becomes part of object names and run labels.
    pub fn check(&self) -> anyhow::Result<()> {
        check_instance_name(&self.name)
    }
}

/// Which lines count for a [`AgentRequest::WaitLog`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LogsFrom {
    /// Those written since the plan started, or since this request.
    #[default]
    Plan,
    /// Every line of the run, also the ones it wrote before.
    Run,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum AgentRequest {
    Ping,
    Status,
    Windows {
        #[serde(default)]
        only_visible: bool,
    },
    Launch {
        exe: String,
        #[serde(default)]
        args: Vec<String>,
        /// Extra environment variables for the launched process.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
        #[serde(default)]
        working_dir: Option<String>,
        #[serde(default)]
        wait_process: Option<String>,
        #[serde(default)]
        timeout_ms: u64,
        #[serde(default)]
        run_as_invoker: bool,
        /// Keep administrator rights. Only an elevated agent has them to
        /// give; without this, it starts the app with the user's standard
        /// rights.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        elevated: bool,
        #[serde(default)]
        hide_rdp: bool,
        /// Inject `vink_shim.dll` with XInput virtual gamepad hooks enabled at launch.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        gamepad: bool,
        /// Where the app's keyboard and mouse come from.
        #[serde(default, skip_serializing_if = "InputSource::is_session")]
        input: InputSource,
        /// Connect the game to the Steam client on the user's desktop.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        steam: bool,
        /// Run next to other copies of the app.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instance: Option<Instance>,
        /// Keep the app's stdout and stderr (last 256 KB each) for
        /// `run_output`; console apps then get no console window.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        capture_output: bool,
        /// A name for the run, such as the profile's, to find or stop it by.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        /// Log files the app writes: `run_output` returns the lines they
        /// gain from the launch on.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        log_files: Vec<String>,
        /// Run under vink's in-agent mini-debugger for crash forensics
        /// (minidump, `<module>+0x<offset>`, last frame). Off by default:
        /// a debugger changes how some apps behave.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        crash_monitor: bool,
        /// Window (ms) for detecting that a second copy handed over to a
        /// running copy and exited with code 0 without showing a window.
        /// `None` uses the default; `Some(0)` disables the check.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        handover_ms: Option<u64>,
        /// End what is left of the run this long after `wait_process` ended.
        /// `None` leaves it running (feature `ends_with_target`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        linger_ms: Option<u64>,
        /// What the client knows of the launch, for the history of runs. The
        /// agent only writes it down (feature `run_history`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<Box<crate::history::LaunchContext>>,
    },
    Exec {
        command: String,
        #[serde(default)]
        shell: ExecShell,
        #[serde(default)]
        working_dir: Option<String>,
        #[serde(default = "default_exec_timeout_ms")]
        timeout_ms: u64,
    },
    Focus {
        #[serde(default)]
        hwnd: Option<isize>,
        #[serde(default)]
        process_name: Option<String>,
        #[serde(default)]
        title_contains: Option<String>,
        /// Only consider windows belonging to this run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
    },
    WaitWindow {
        #[serde(default)]
        process_name: Option<String>,
        #[serde(default)]
        title_contains: Option<String>,
        /// Only consider windows belonging to this run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        #[serde(default)]
        gone: bool,
        #[serde(default = "default_timeout_ms")]
        timeout_ms: u64,
    },
    /// Wait until what a window (or the screen) shows settles, changes or
    /// shows something; the answer says whether it did before the timeout.
    WaitVisual {
        #[serde(default)]
        hwnd: Option<isize>,
        #[serde(default)]
        process_name: Option<String>,
        #[serde(default)]
        title_contains: Option<String>,
        /// Only consider windows belonging to this run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        condition: VisualCondition,
        /// For `stable`: how long nothing may change.
        #[serde(default = "default_quiet_ms")]
        quiet_ms: u64,
        /// Share of pixels that must differ to count as a change (0-1).
        /// Defaults: 0.005 for `stable`, 0.0002 for `changed`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        threshold: Option<f64>,
        #[serde(default = "default_timeout_ms")]
        timeout_ms: u64,
    },
    /// Wait until a run writes a line: in its log files, its captured output
    /// or `OutputDebugString`. The answer says whether it did before the
    /// timeout (feature `log_waits`).
    WaitLog {
        run_id: String,
        /// Text the line contains, in any case.
        contains: String,
        #[serde(default)]
        since: LogsFrom,
        #[serde(default = "default_timeout_ms")]
        timeout_ms: u64,
    },
    /// Do nothing for a while, as a step of a batch (feature `log_waits`).
    Pause {
        ms: u64,
    },
    ProcessStatus {
        #[serde(default)]
        pid: Option<u32>,
        #[serde(default)]
        process_name: Option<String>,
    },
    /// The image comes back as the answer's attachment; the client writes
    /// any file.
    Screenshot {
        #[serde(default)]
        hwnd: Option<isize>,
        #[serde(default)]
        process_name: Option<String>,
        #[serde(default)]
        title_contains: Option<String>,
        /// Only consider windows belonging to this run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        #[serde(default)]
        client_area: bool,
        #[serde(default)]
        max_width: Option<u32>,
        #[serde(default)]
        method: CaptureMethod,
        #[serde(default)]
        format: ImageFormat,
        /// JPEG quality, 1-100 (default 85).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quality: Option<u8>,
        /// A frame of the same target taken earlier: when the target has
        /// not presented anything new since, the agent answers `unchanged`
        /// without an image.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since_frame: Option<String>,
        /// The frame is only to be looked at: no action will name it. The
        /// agent then keeps one such frame per `since_frame` chain, so a
        /// live view does not push out the frames that actions rely on.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        transient: bool,
    },
    /// Steps run in order as one request, holding the input lane the whole
    /// time, so no other client's input lands between them. Steps are input
    /// requests, waits and `clipboard_set` with text.
    Batch {
        steps: Vec<AgentRequest>,
        /// Stop at the first step that fails (a wait that did not hold
        /// counts). Default true.
        #[serde(default = "default_true")]
        stop_on_error: bool,
    },
    /// What the clipboard holds: its text and, with `image`, its image as
    /// the answer's PNG attachment.
    ClipboardGet {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        image: bool,
    },
    /// Replaces what the clipboard holds. With `image`, the request's
    /// attachment is a PNG to copy.
    ClipboardSet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        image: bool,
    },
    Key {
        keys: Vec<String>,
        #[serde(default = "default_hold_ms")]
        hold_ms: u64,
        #[serde(default = "default_delay_ms")]
        delay_ms: u64,
        #[serde(default)]
        focus_process: Option<String>,
        /// Only focus windows belonging to this run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        /// A frame this agent captured: the target window must still be the
        /// one in it (else `stale_frame`), and it is focused before typing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame_id: Option<String>,
    },
    TypeText {
        text: String,
        #[serde(default = "default_type_hold_ms")]
        hold_ms: u64,
        #[serde(default = "default_type_delay_ms")]
        delay_ms: u64,
        #[serde(default)]
        focus_process: Option<String>,
        /// Only focus windows belonging to this run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        /// See `Key::frame_id`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame_id: Option<String>,
    },
    MouseMove {
        x: i32,
        y: i32,
        #[serde(default)]
        relative_to_process: Option<String>,
        #[serde(default)]
        relative_to_hwnd: Option<isize>,
        /// Only consider windows belonging to this run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        #[serde(default)]
        client_area: bool,
        /// A frame this agent captured: x/y are pixels of that image, and
        /// the window must still look as it did (else `stale_frame`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame_id: Option<String>,
    },
    Click {
        x: i32,
        y: i32,
        #[serde(default)]
        button: MouseButton,
        #[serde(default)]
        double: bool,
        #[serde(default)]
        relative_to_process: Option<String>,
        #[serde(default)]
        relative_to_hwnd: Option<isize>,
        /// Only consider windows belonging to this run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        #[serde(default)]
        client_area: bool,
        #[serde(default = "default_hold_ms")]
        hold_ms: u64,
        /// See `MouseMove::frame_id`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame_id: Option<String>,
    },
    Drag {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        #[serde(default)]
        button: MouseButton,
        #[serde(default = "default_drag_steps")]
        steps: u32,
        #[serde(default = "default_drag_duration_ms")]
        duration_ms: u64,
        #[serde(default)]
        relative_to_process: Option<String>,
        #[serde(default)]
        relative_to_hwnd: Option<isize>,
        /// Only consider windows belonging to this run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        #[serde(default)]
        client_area: bool,
        /// See `MouseMove::frame_id`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame_id: Option<String>,
    },
    Scroll {
        delta: i32,
        #[serde(default)]
        horizontal: bool,
        #[serde(default)]
        x: Option<i32>,
        #[serde(default)]
        y: Option<i32>,
        #[serde(default)]
        relative_to_process: Option<String>,
        #[serde(default)]
        relative_to_hwnd: Option<isize>,
        /// Only consider windows belonging to this run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        #[serde(default)]
        client_area: bool,
        /// See `MouseMove::frame_id`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame_id: Option<String>,
    },
    Kill {
        #[serde(default)]
        pid: Option<u32>,
        #[serde(default)]
        process_name: Option<String>,
        /// Terminate every process of this run (and nothing else).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
    },
    /// Stop a run, or every running run with a label: ask its windows to
    /// close, wait `grace_ms`, then terminate what is left of it.
    Stop {
        #[serde(default)]
        run_id: Option<String>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default = "default_grace_ms")]
        grace_ms: u64,
    },
    /// What the agent knows about one run, or all of them (with a label).
    Runs {
        #[serde(default)]
        run_id: Option<String>,
        #[serde(default)]
        label: Option<String>,
    },
    /// Deletes runs from the agent's history with what was kept of them:
    /// the ones named, the ones that ended so many days ago, or all. Runs
    /// that have not ended stay (feature `run_history`).
    RunsForget {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        run_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        older_than_days: Option<u64>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        all: bool,
    },
    /// What a run wrote: its stdout and stderr (with `capture_output`) and
    /// the lines its `log_files` gained since the launch.
    RunOutput {
        run_id: String,
        #[serde(default = "default_tail_lines")]
        tail_lines: usize,
    },
    /// List a window's UI Automation controls, or those matching a name/type.
    UiTree {
        #[serde(default)]
        hwnd: Option<isize>,
        #[serde(default)]
        process_name: Option<String>,
        #[serde(default)]
        title_contains: Option<String>,
        /// Only consider windows belonging to this run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        control_type: Option<String>,
        #[serde(default = "default_ui_depth")]
        max_depth: u32,
        #[serde(default = "default_ui_nodes")]
        max_nodes: usize,
    },
    /// Act on the first control matching a name/type.
    UiAct {
        #[serde(default)]
        hwnd: Option<isize>,
        #[serde(default)]
        process_name: Option<String>,
        #[serde(default)]
        title_contains: Option<String>,
        /// Only consider windows belonging to this run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        control_type: Option<String>,
        #[serde(default)]
        exact: bool,
        #[serde(default)]
        action: crate::uia::UiAction,
        #[serde(default)]
        value: Option<String>,
    },
    /// What happened to the request with this id; does not wait for it.
    Receipt {
        request_id: String,
    },
    Shutdown,
    /// Streams events on this connection (feature `events`, see
    /// `events.rs`). The answer comes first, `{"sub": <this request's seq>,
    /// "seq": <newest event so far>}`; then each event arrives as a frame
    /// `{"sub": ..., "event": {...}}` until `unsubscribe` or the connection
    /// closes.
    Subscribe(EventFilter),
    /// Ends the stream of the `subscribe` request with seq `sub`.
    Unsubscribe {
        sub: u64,
    },
    /// Press and hold keys with an automatic release lease.
    KeyDown {
        keys: Vec<String>,
        /// Auto-release lease in ms (clamped to 100..=60000; default 5000).
        #[serde(default = "default_key_lease_ms")]
        lease_ms: u64,
        #[serde(default)]
        focus_process: Option<String>,
        /// Only focus windows belonging to this run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame_id: Option<String>,
        /// Also release the keys immediately if this client's pipe disconnects
        /// (set by persistent clients like `vink mcp`).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        release_on_disconnect: bool,
    },
    /// Release held keys (or all held keys when `keys` is empty).
    KeyUp {
        #[serde(default)]
        keys: Vec<String>,
        /// The app they are held in, when it has a keyboard of its own.
        /// Without one, they are released everywhere.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        focus_process: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
    },
    /// Send relative mouse motion (`MOUSEEVENTF_MOVE` without `ABSOLUTE`),
    /// for 3D game cameras and raw mouse input.
    MouseMoveRelative {
        dx: i32,
        dy: i32,
        #[serde(default = "default_rel_steps")]
        steps: u32,
        #[serde(default)]
        duration_ms: u64,
        #[serde(default)]
        focus_process: Option<String>,
        /// Only focus windows belonging to this run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame_id: Option<String>,
    },
    /// Drive a virtual XInput controller (slot 0..=3) inside a target process
    /// in the Child Session via shared memory (`Local\vink-xinput-<pid>`).
    Gamepad {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pid: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        process_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title_contains: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hwnd: Option<isize>,
        /// Only consider processes/windows belonging to this run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        /// XInput user index 0..=3 (default 0).
        #[serde(default)]
        slot: u8,
        /// Sequence of gamepad states to play in order.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        steps: Vec<GamepadStep>,
        /// Keep the last step's state held up to `lease_ms` instead of releasing to neutral.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        hold: bool,
        /// Auto-reset lease in ms when `hold` is true (100..=60000, default 5000).
        #[serde(default = "default_key_lease_ms")]
        lease_ms: u64,
        /// Reset the virtual slot to neutral (connected, zeroed axes/buttons).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        reset: bool,
        /// Disconnect the virtual slot (delegates to real XInput).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        disconnect: bool,
        /// Also reset a held slot if this client's pipe disconnects.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        release_on_disconnect: bool,
    },
    /// Performance snapshot of a run: FPS, 1% low, frametime percentiles,
    /// stalls, GPU/VRAM (PDH), and present-vs-capture correlation.
    RunPerf {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        /// Only include frame samples from the last N ms (default: all kept).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_ms: Option<u64>,
        /// Clear collected frame timing samples before returning (used at the
        /// start of a benchmark measurement window).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        reset: bool,
    },
    /// Full health summary of a run: alive, hung, crashed (minidump +
    /// module+offset), FPS/VRAM, present-vs-capture correlation, recent output
    /// lines, and optionally the last frame as a binary attachment.
    RunHealth {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default = "default_health_tail_lines")]
        tail_lines: usize,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        include_frame: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_width: Option<u32>,
        #[serde(default)]
        format: ImageFormat,
    },
    /// Dedicated GPU memory of the adapter this session renders on: total,
    /// system-wide usage, free, and usage per live run (feature `gpu_memory`).
    GpuMemory,
    /// The mouse and keyboard of a person who watches a window, as they
    /// happen (feature `live_input`, see `live_input.rs`). What goes down
    /// stays down until it goes up, the lease ends or the connection closes.
    /// Every request renews the lease; one without events does only that, and
    /// says what the app does with the cursor.
    LiveInput {
        hwnd: isize,
        /// The window must belong to this run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        /// The part of the window that points are relative to.
        #[serde(default)]
        area: crate::provenance::Area,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        events: Vec<LiveEvent>,
        /// Clamped to 100..=60000 ms.
        #[serde(default = "default_live_lease_ms")]
        lease_ms: u64,
        /// The first press, wheel turn, text or relative movement takes
        /// control of the app from the agent (feature `control_turns`, see
        /// `turns.rs`) until it is given back, the connection closes or no
        /// request arrives for this long. Clamped to 1000..=600000 ms. Without
        /// it the app is shared.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        control_lease_ms: Option<u64>,
    },
    /// Who controls an app, the agent or a person at a live view, and giving
    /// it back to the agent (feature `control_turns`, see `turns.rs`).
    Control {
        #[serde(default)]
        action: ControlAction,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pid: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        process_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title_contains: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hwnd: Option<isize>,
        /// With `status`: wait up to this long until no person has control.
        #[serde(default, skip_serializing_if = "is_zero_ms")]
        wait_ms: u64,
    },
    /// Named mutexes, events, semaphores and sections in the agent's session
    /// and the global namespace and, with a run, the ones its processes hold
    /// (feature `named_objects`, see `named_objects.rs`).
    NamedObjects {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        /// Only what the run holds, without the namespace lists.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        held_only: bool,
    },
}

/// What a `control` request does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ControlAction {
    /// Says who controls the app, or which apps a person controls when the
    /// request names none.
    #[default]
    Status,
    /// Gives the app back to the agent, or everything this connection
    /// controls when the request names none.
    Release,
}

fn is_zero_ms(ms: &u64) -> bool {
    *ms == 0
}

/// One thing a hand did with the mouse or the keyboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LiveEvent {
    /// The cursor is at this pixel of the area.
    Move { x: i32, y: i32 },
    /// The mouse moved by this many counts.
    MoveBy { dx: i32, dy: i32 },
    Button {
        button: MouseButton,
        down: bool,
        /// The second press of a double click.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        double: bool,
    },
    /// One notch of the wheel is 120 units.
    Wheel {
        units: i32,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        horizontal: bool,
    },
    Key {
        scancode: u16,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        extended: bool,
        down: bool,
    },
    /// Characters that no key made, such as those of an emoji panel.
    Text { text: String },
}

/// One step of a virtual XInput gamepad input sequence.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct GamepadStep {
    /// Buttons to press during this step (e.g. `["a"]`, `["rb", "dpad_right"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buttons: Vec<String>,
    /// Left stick X axis in `-1.0..=1.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lx: Option<f32>,
    /// Left stick Y axis in `-1.0..=1.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ly: Option<f32>,
    /// Right stick X axis in `-1.0..=1.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rx: Option<f32>,
    /// Right stick Y axis in `-1.0..=1.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ry: Option<f32>,
    /// Left trigger in `0.0..=1.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lt: Option<f32>,
    /// Right trigger in `0.0..=1.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rt: Option<f32>,
    /// How long to hold this state in ms (default 100).
    #[serde(default = "default_gamepad_hold_ms")]
    pub hold_ms: u64,
    /// Neutral pause in ms before the next step (default 60).
    #[serde(default = "default_gamepad_delay_ms")]
    pub delay_ms: u64,
}

/// Reads steps that a person or an agent wrote, refusing what they ignore.
/// The agent does ignore it: a newer vink may send more.
pub fn strict_gamepad_steps<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<GamepadStep>, D::Error> {
    use serde::de::Error;
    const TAKES: &[&str] = &[
        "buttons", "lx", "ly", "rx", "ry", "lt", "rt", "hold_ms", "delay_ms",
    ];
    let steps = Vec::<serde_json::Map<String, serde_json::Value>>::deserialize(d)?;
    for step in &steps {
        crate::known::check("A gamepad step", step, TAKES).map_err(D::Error::custom)?;
    }
    serde_json::from_value(steps.into()).map_err(D::Error::custom)
}

/// What `wait_visual` waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum VisualCondition {
    /// Nothing changed for `quiet_ms`.
    Stable,
    /// It differs from when the wait began by more than the threshold.
    Changed,
    /// It shows something, not just one flat color: black, or the white
    /// of a window that has not painted its first frame.
    NonBlack,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// Windows shown and closed.
    Window,
    /// The window in front changed.
    Foreground,
    /// Processes of runs exited, and runs ended.
    Process,
    /// New lines in followed log files.
    Log,
    /// The screen or a window settled or changed.
    Screen,
}

/// What a subscription streams.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct EventFilter {
    /// Kinds to stream. Empty: window, foreground and process events, plus
    /// log and screen events when `log_paths` or `quiet_ms` is given.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<EventKind>,
    /// Only windows and processes of this process; for screen events, the
    /// window to watch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_name: Option<String>,
    /// Only windows whose title contains this (any case).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_contains: Option<String>,
    /// Only events (window, foreground, process, and screen) of this run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Files whose new lines to stream, from their end when subscribing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub log_paths: Vec<String>,
    /// Only log lines containing this (any case).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contains: Option<String>,
    /// How long the screen (or window) must stay unchanged to be stable.
    /// Default 1000 ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_ms: Option<u64>,
    /// First replay the kept window, foreground and process events newer
    /// than this event seq.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_seq: Option<u64>,
}

fn default_ui_depth() -> u32 {
    12
}

fn default_ui_nodes() -> usize {
    300
}

fn default_hold_ms() -> u64 {
    80
}

fn default_delay_ms() -> u64 {
    60
}

fn default_type_hold_ms() -> u64 {
    20
}

fn default_type_delay_ms() -> u64 {
    25
}

fn default_drag_steps() -> u32 {
    15
}

fn default_drag_duration_ms() -> u64 {
    250
}

fn default_true() -> bool {
    true
}

fn default_quiet_ms() -> u64 {
    500
}

fn default_timeout_ms() -> u64 {
    15_000
}

fn default_exec_timeout_ms() -> u64 {
    30_000
}

pub(crate) fn default_grace_ms() -> u64 {
    3_000
}

fn default_tail_lines() -> usize {
    200
}

fn default_live_lease_ms() -> u64 {
    crate::live_input::DEFAULT_LEASE_MS
}

fn default_key_lease_ms() -> u64 {
    5_000
}

fn default_rel_steps() -> u32 {
    1
}

fn default_gamepad_hold_ms() -> u64 {
    100
}

fn default_gamepad_delay_ms() -> u64 {
    60
}

fn default_health_tail_lines() -> usize {
    20
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ExecShell {
    /// Prefer PowerShell 7+ (pwsh) if installed, otherwise fall back to Windows PowerShell 5.1
    #[default]
    Auto,
    Pwsh,
    Powershell,
    Cmd,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CaptureMethod {
    #[default]
    Auto,
    Dxgi,
    PrintWindow,
    Gdi,
    /// Windows.Graphics.Capture (DWM composition; sees flip-model windows).
    Wgc,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ImageFormat {
    /// Lossless; what diffs compare.
    #[default]
    Png,
    /// Smaller and faster to encode for large or photographic frames.
    Jpeg,
}

impl ImageFormat {
    pub fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
        }
    }
}

/// Where a launched app's keyboard and mouse come from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum InputSource {
    /// The session's, which every app shares and only the foreground window gets.
    #[default]
    Session,
    /// Its own, through `vink_shim.dll`: several apps can be driven at once.
    Shim,
}

impl InputSource {
    pub fn is_session(&self) -> bool {
        *self == Self::Session
    }
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, clap::ValueEnum,
)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
    X1,
    X2,
}

impl MouseButton {
    /// Side buttons (back / forward); agents before `mouse_x_buttons` do not
    /// know them.
    pub fn is_x(self) -> bool {
        matches!(self, Self::X1 | Self::X2)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct WindowInfo {
    pub hwnd: isize,
    pub pid: u32,
    pub process_name: String,
    pub title: String,
    pub visible: bool,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub client_left: i32,
    pub client_top: i32,
    pub client_width: i32,
    pub client_height: i32,
    /// Run id whose process owns this window, when known to the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Label of that run (profile name or `<profile>@<instance>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_label: Option<String>,
    /// Set to `person` while a person controls the app from a live view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controller: Option<crate::turns::Controller>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct AgentStatus {
    pub pid: u32,
    pub session_id: u32,
    pub console_session_id: u32,
    pub child_session_id: Option<u32>,
    pub is_isolated_session: bool,
    pub elevated: bool,
    pub gpu_adapters: Vec<String>,
    pub screen_width: i32,
    pub screen_height: i32,
    #[serde(default)]
    pub vink_version: String,
    #[serde(default)]
    pub protocol_version: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct CaptureResult {
    pub width: u32,
    pub height: u32,
    pub orig_width: u32,
    pub orig_height: u32,
    pub method_used: String,
    /// Share of pixels that are not black. Kept for scripts that read it;
    /// `blank` is the better signal (a dark scene is not a failed capture).
    pub non_black_ratio: f32,
    /// Every pixel is the same near-black color: the capture shows nothing,
    /// which is what failed captures look like.
    #[serde(default)]
    pub blank: bool,
    /// Where the frame came from; pass `frame.id` to actions as `frame_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<FrameInfo>,
    /// The target presented nothing new since `since_frame`: no image is
    /// sent, and `frame` is that earlier frame.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unchanged: bool,
    /// With `since_frame`, the part of the image the target redrew since
    /// then, as the compositor reports it (image pixels). Absent when
    /// unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_region: Option<crate::imagediff::Rect>,
}

/// Provenance of a captured frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct FrameInfo {
    /// `<agent pid>-<n>`; actions given this id are checked against it.
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hwnd: Option<isize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Start time of the window's process (FILETIME): with `pid`, it tells
    /// a restarted process from the captured one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    pub session_id: u32,
    pub client_area: bool,
    /// Screen pixel at the image's top-left corner.
    pub origin: [i32; 2],
    /// Screen pixels per image pixel.
    pub scale: [f64; 2],
    /// `QueryPerformanceCounter` when the frame was read.
    pub qpc: i64,
    /// Frames the target presented since vink began capturing it
    /// (Windows.Graphics.Capture only): equal values mean equal content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_seq: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct LaunchResult {
    pub launched_pid: u32,
    pub target_pid: Option<u32>,
    pub target_hwnd: Option<isize>,
    pub shim_injected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shim_note: Option<String>,
    /// The app runs with administrator rights.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub elevated: bool,
    /// The run that holds the launched process and its descendants.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// How `target_pid` belongs to the run (`inferred` when a launcher
    /// handed it off outside the run's job).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_ownership: Option<crate::runs::Ownership>,
    /// Final arguments passed to the launched process.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Extra environment variables set for the launch (only those requested).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Where the instance keeps its version of the separated folders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_files: Option<String>,
    /// The instance's own version of the program, when that is the one that
    /// runs (feature `instance_programs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_program: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ProcessStatusResult {
    pub running: bool,
    pub pids: Vec<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ExecResult {
    pub shell_used: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    /// stdout was longer than the cap (1 MiB) and was cut.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stdout_truncated: bool,
    /// stderr was longer than the cap (1 MiB) and was cut.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stderr_truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AgentResponse {
    Ok {
        #[serde(default)]
        data: serde_json::Value,
    },
    Error {
        message: String,
        /// Machine-readable reason, such as `stale_frame`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
    },
}

impl AgentResponse {
    pub fn ok(data: ReplyData<'_>) -> Self {
        match serde_json::to_value(data) {
            Ok(v) => Self::Ok { data: v },
            Err(e) => Self::Error {
                message: format!("Failed to serialize response: {e}"),
                code: None,
            },
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self::Error {
            message: msg.into(),
            code: None,
        }
    }

    /// The machine-readable reason of an error.
    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Error { code, .. } => code.as_deref(),
            Self::Ok { .. } => None,
        }
    }

    pub fn err_code(code: ErrorCode, msg: impl Into<String>) -> Self {
        Self::Error {
            message: msg.into(),
            code: Some(code.name()),
        }
    }

    /// What it answered, or its error with the code.
    pub fn into_data(self) -> anyhow::Result<serde_json::Value> {
        match self {
            Self::Ok { data } => Ok(data),
            Self::Error { message, code } => {
                Err(crate::failure::Failure::of_agent(&message, code).into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// One request of every kind, with every optional field set.
    fn all_requests() -> Vec<AgentRequest> {
        vec![
            AgentRequest::Ping,
            AgentRequest::Status,
            AgentRequest::Windows { only_visible: true },
            AgentRequest::Launch {
                exe: r"C:\Windows\notepad.exe".into(),
                args: vec!["a b".into(), "c".into()],
                env: BTreeMap::from([("MYGAME_PROFILE".into(), "b".into())]),
                working_dir: Some(r"C:\Temp".into()),
                wait_process: Some("notepad.exe".into()),
                timeout_ms: 1_000,
                run_as_invoker: true,
                elevated: false,
                hide_rdp: false,
                gamepad: true,
                input: InputSource::Shim,
                steam: true,
                instance: Some(Instance {
                    name: "b".into(),
                    objects: vec!["Game Boot".into()],
                    folders: vec!["{app_dir}".into()],
                }),
                capture_output: true,
                label: Some("np".into()),
                log_files: vec![r"C:\Temp\np.log".into()],
                crash_monitor: false,
                handover_ms: Some(5_000),
                linger_ms: Some(5_000),
                context: Some(Default::default()),
            },
            AgentRequest::Exec {
                command: "echo hi".into(),
                shell: ExecShell::Cmd,
                working_dir: Some(r"C:\Temp".into()),
                timeout_ms: 2_000,
            },
            AgentRequest::Focus {
                hwnd: Some(42),
                process_name: Some("a.exe".into()),
                title_contains: Some("Title".into()),
                run_id: Some("r1-2".into()),
            },
            AgentRequest::WaitWindow {
                process_name: Some("a.exe".into()),
                title_contains: Some("T".into()),
                run_id: Some("r1-2".into()),
                gone: true,
                timeout_ms: 3_000,
            },
            AgentRequest::ProcessStatus {
                pid: Some(7),
                process_name: Some("a.exe".into()),
            },
            AgentRequest::Screenshot {
                hwnd: Some(1),
                process_name: Some("a.exe".into()),
                title_contains: Some("T".into()),
                run_id: Some("r1-2".into()),
                client_area: true,
                max_width: Some(640),
                method: CaptureMethod::PrintWindow,
                format: ImageFormat::Jpeg,
                quality: Some(70),
                since_frame: Some("1-2".into()),
                transient: true,
            },
            AgentRequest::WaitVisual {
                hwnd: Some(1),
                process_name: Some("a.exe".into()),
                title_contains: Some("T".into()),
                run_id: Some("r1-2".into()),
                condition: VisualCondition::NonBlack,
                quiet_ms: 300,
                threshold: Some(0.01),
                timeout_ms: 2_000,
            },
            AgentRequest::WaitLog {
                run_id: "r1-2".into(),
                contains: "ready".into(),
                since: LogsFrom::Run,
                timeout_ms: 2_000,
            },
            AgentRequest::Pause { ms: 5 },
            AgentRequest::Batch {
                steps: vec![
                    AgentRequest::Focus {
                        hwnd: None,
                        process_name: Some("a.exe".into()),
                        title_contains: None,
                        run_id: Some("r1-2".into()),
                    },
                    AgentRequest::Key {
                        keys: vec!["Return".into()],
                        hold_ms: 80,
                        delay_ms: 60,
                        focus_process: None,
                        run_id: Some("r1-2".into()),
                        frame_id: None,
                    },
                ],
                stop_on_error: false,
            },
            AgentRequest::ClipboardGet { image: true },
            AgentRequest::ClipboardSet {
                text: Some("hola".into()),
                image: true,
            },
            AgentRequest::Key {
                keys: vec!["Alt+Return".into(), "0x1C".into()],
                hold_ms: 1,
                delay_ms: 2,
                focus_process: Some("a.exe".into()),
                run_id: Some("r1-2".into()),
                frame_id: None,
            },
            AgentRequest::TypeText {
                text: "héllo ✓".into(),
                hold_ms: 1,
                delay_ms: 2,
                focus_process: None,
                run_id: Some("r1-2".into()),
                frame_id: Some("1-3".into()),
            },
            AgentRequest::MouseMove {
                x: -5,
                y: 10,
                relative_to_process: Some("a.exe".into()),
                relative_to_hwnd: Some(3),
                run_id: Some("r1-2".into()),
                client_area: true,
                frame_id: None,
            },
            AgentRequest::Click {
                x: 1,
                y: 2,
                button: MouseButton::Middle,
                double: true,
                relative_to_process: None,
                relative_to_hwnd: Some(3),
                run_id: Some("r1-2".into()),
                client_area: false,
                hold_ms: 9,
                frame_id: Some("1-4".into()),
            },
            AgentRequest::Drag {
                x1: 1,
                y1: 2,
                x2: 3,
                y2: 4,
                button: MouseButton::Right,
                steps: 5,
                duration_ms: 6,
                relative_to_process: Some("a.exe".into()),
                relative_to_hwnd: None,
                run_id: Some("r1-2".into()),
                client_area: true,
                frame_id: None,
            },
            AgentRequest::Scroll {
                delta: -120,
                horizontal: true,
                x: Some(1),
                y: Some(2),
                relative_to_process: None,
                relative_to_hwnd: None,
                run_id: Some("r1-2".into()),
                client_area: false,
                frame_id: Some("1-5".into()),
            },
            AgentRequest::Kill {
                pid: Some(1),
                process_name: Some("a.exe".into()),
                run_id: Some("r1-2".into()),
            },
            AgentRequest::Stop {
                run_id: Some("r1-2".into()),
                label: Some("fl27".into()),
                grace_ms: 10,
            },
            AgentRequest::Runs {
                run_id: None,
                label: Some("fl27".into()),
            },
            AgentRequest::RunOutput {
                run_id: "r1-2".into(),
                tail_lines: 5,
            },
            AgentRequest::UiTree {
                hwnd: Some(5),
                process_name: Some("a.exe".into()),
                title_contains: Some("T".into()),
                run_id: Some("r1-2".into()),
                name: Some("Save".into()),
                control_type: Some("button".into()),
                max_depth: 3,
                max_nodes: 10,
            },
            AgentRequest::UiAct {
                hwnd: None,
                process_name: Some("a.exe".into()),
                title_contains: None,
                run_id: Some("r1-2".into()),
                name: Some("Text".into()),
                control_type: Some("edit".into()),
                exact: true,
                action: crate::uia::UiAction::SetValue,
                value: Some("hi".into()),
            },
            AgentRequest::Receipt {
                request_id: "c1-2".into(),
            },
            AgentRequest::Shutdown,
            AgentRequest::Subscribe(EventFilter {
                kinds: vec![EventKind::Window, EventKind::Log],
                process_name: Some("a.exe".into()),
                log_paths: vec![r"C:\Temp\a.log".into()],
                after_seq: Some(3),
                ..Default::default()
            }),
            AgentRequest::Unsubscribe { sub: 9 },
            AgentRequest::KeyDown {
                keys: vec!["W".into(), "Shift".into()],
                lease_ms: 4_000,
                focus_process: Some("a.exe".into()),
                run_id: Some("r1-2".into()),
                frame_id: Some("1-6".into()),
                release_on_disconnect: true,
            },
            AgentRequest::KeyUp {
                keys: vec!["W".into()],
                focus_process: Some("a.exe".into()),
                run_id: Some("r1-2".into()),
            },
            AgentRequest::MouseMoveRelative {
                dx: -120,
                dy: 45,
                steps: 4,
                duration_ms: 80,
                focus_process: Some("a.exe".into()),
                run_id: Some("r1-2".into()),
                frame_id: Some("1-7".into()),
            },
            AgentRequest::Gamepad {
                pid: Some(42),
                process_name: Some("game.exe".into()),
                title_contains: Some("Game".into()),
                hwnd: Some(9),
                run_id: Some("r1-2".into()),
                slot: 1,
                steps: vec![GamepadStep {
                    buttons: vec!["a".into(), "rb".into()],
                    lx: Some(0.5),
                    ly: Some(-0.25),
                    rx: Some(0.0),
                    ry: Some(1.0),
                    lt: Some(0.25),
                    rt: Some(1.0),
                    hold_ms: 120,
                    delay_ms: 40,
                }],
                hold: true,
                lease_ms: 3_000,
                reset: false,
                disconnect: false,
                release_on_disconnect: true,
            },
            AgentRequest::RunPerf {
                run_id: Some("r1-2".into()),
                label: Some("dx11".into()),
                window_ms: Some(10_000),
                reset: true,
            },
            AgentRequest::RunHealth {
                run_id: Some("r1-2".into()),
                label: Some("dx11".into()),
                tail_lines: 25,
                include_frame: true,
                max_width: Some(1024),
                format: ImageFormat::Jpeg,
            },
            AgentRequest::GpuMemory,
            AgentRequest::LiveInput {
                hwnd: 9,
                run_id: Some("r1-2".into()),
                area: crate::provenance::Area::FrameBounds,
                events: vec![
                    LiveEvent::Move { x: 4, y: 5 },
                    LiveEvent::MoveBy { dx: -3, dy: 2 },
                    LiveEvent::Button {
                        button: MouseButton::Right,
                        down: true,
                        double: true,
                    },
                    LiveEvent::Button {
                        button: MouseButton::X1,
                        down: true,
                        double: false,
                    },
                    LiveEvent::Button {
                        button: MouseButton::X2,
                        down: false,
                        double: false,
                    },
                    LiveEvent::Wheel {
                        units: -30,
                        horizontal: true,
                    },
                    LiveEvent::Key {
                        scancode: 0x1D,
                        extended: true,
                        down: false,
                    },
                    LiveEvent::Text { text: "ñ".into() },
                ],
                lease_ms: 900,
                control_lease_ms: Some(5_000),
            },
            AgentRequest::Control {
                action: ControlAction::Release,
                run_id: Some("r1-2".into()),
                pid: Some(4),
                process_name: Some("a.exe".into()),
                title_contains: Some("A".into()),
                hwnd: Some(9),
                wait_ms: 250,
            },
            AgentRequest::NamedObjects {
                run_id: Some("r1-2".into()),
                held_only: true,
            },
        ]
    }

    fn wire(req: &AgentRequest) -> Value {
        serde_json::to_value(RequestEnvelopeRef {
            seq: 7,
            id: None,
            deadline_ms: None,
            req,
        })
        .unwrap()
    }

    #[test]
    fn ids_and_deadlines_ride_along_with_any_request() {
        let req = AgentRequest::Ping;
        let sent = serde_json::to_value(RequestEnvelopeRef {
            seq: 1,
            id: Some("c1-1"),
            deadline_ms: Some(500),
            req: &req,
        })
        .unwrap();
        assert_eq!(
            sent,
            json!({"seq": 1, "id": "c1-1", "deadline_ms": 500, "op": "ping"})
        );
        let env: RequestEnvelope = serde_json::from_value(sent).unwrap();
        assert_eq!(env.id.as_deref(), Some("c1-1"));
        assert_eq!(env.deadline_ms, Some(500));
        assert!(wire(&req).get("id").is_none());
    }

    #[test]
    fn responses_carry_the_receipt_next_to_the_status() {
        let resp = AgentResponse::Ok {
            data: json!({"x": 1}),
        };
        let receipt = crate::dispatch::Receipt {
            id: "c1-1".into(),
            op: "click".into(),
            lane: crate::dispatch::Lane::Input,
            state: crate::dispatch::State::Done,
            queued_ms: 0,
            run_ms: Some(3),
            replayed: false,
        };
        let line = serde_json::to_value(ResponseEnvelope {
            seq: Some(3),
            resp: &resp,
            receipt: Some(&receipt),
        })
        .unwrap();
        assert_eq!(line["seq"], 3);
        assert_eq!(line["status"], "ok");
        assert_eq!(line["receipt"]["state"], "done");
        // Clients that do not know receipts still read the response.
        let back: AgentResponse = serde_json::from_value(line).unwrap();
        assert!(matches!(back, AgentResponse::Ok { .. }));
    }

    #[test]
    fn every_request_round_trips_through_the_envelope() {
        let reqs = all_requests();
        assert_eq!(reqs.len(), 41, "add new request kinds to all_requests()");
        for req in reqs {
            let sent = wire(&req);
            assert_eq!(sent["seq"], 7);
            assert!(sent["op"].is_string(), "{sent}");
            let env: RequestEnvelope = serde_json::from_value(sent.clone()).unwrap();
            assert_eq!(env.seq, Some(7));
            assert_eq!(wire(&env.req), sent);
        }
    }

    #[test]
    fn op_names_are_stable() {
        let ops: Vec<String> = all_requests()
            .iter()
            .map(|r| wire(r)["op"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            ops,
            [
                "ping",
                "status",
                "windows",
                "launch",
                "exec",
                "focus",
                "wait_window",
                "process_status",
                "screenshot",
                "wait_visual",
                "wait_log",
                "pause",
                "batch",
                "clipboard_get",
                "clipboard_set",
                "key",
                "type_text",
                "mouse_move",
                "click",
                "drag",
                "scroll",
                "kill",
                "stop",
                "runs",
                "run_output",
                "ui_tree",
                "ui_act",
                "receipt",
                "shutdown",
                "subscribe",
                "unsubscribe",
                "key_down",
                "key_up",
                "mouse_move_relative",
                "gamepad",
                "run_perf",
                "run_health",
                "gpu_memory",
                "live_input",
                "control",
                "named_objects"
            ]
        );
    }

    #[test]
    fn minimal_requests_fill_defaults() {
        let env: RequestEnvelope =
            serde_json::from_value(json!({"op": "click", "x": 1, "y": 2})).unwrap();
        match env.req {
            AgentRequest::Click {
                button,
                double,
                client_area,
                hold_ms,
                ..
            } => {
                assert!(matches!(button, MouseButton::Left));
                assert!(!double);
                assert!(!client_area);
                assert!(hold_ms > 0);
            }
            other => panic!("unexpected {other:?}"),
        }

        // As an older view asks, which shares the app.
        let env: RequestEnvelope =
            serde_json::from_value(json!({"op": "live_input", "hwnd": 1})).unwrap();
        assert!(matches!(
            env.req,
            AgentRequest::LiveInput {
                control_lease_ms: None,
                ..
            }
        ));
        let env: RequestEnvelope = serde_json::from_value(json!({"op": "control"})).unwrap();
        assert!(matches!(
            env.req,
            AgentRequest::Control {
                action: ControlAction::Status,
                wait_ms: 0,
                ..
            }
        ));

        for (name, expected) in [("x1", MouseButton::X1), ("x2", MouseButton::X2)] {
            let env: RequestEnvelope =
                serde_json::from_value(json!({"op": "click", "x": 1, "y": 2, "button": name}))
                    .unwrap();
            assert!(matches!(
                env.req,
                AgentRequest::Click { button, .. } if button == expected
            ));
            let env: RequestEnvelope = serde_json::from_value(json!({
                "op": "drag",
                "x1": 1,
                "y1": 2,
                "x2": 3,
                "y2": 4,
                "button": name
            }))
            .unwrap();
            assert!(matches!(
                env.req,
                AgentRequest::Drag { button, .. } if button == expected
            ));
        }

        let env: RequestEnvelope =
            serde_json::from_value(json!({"op": "exec", "command": "dir"})).unwrap();
        match env.req {
            AgentRequest::Exec {
                shell, timeout_ms, ..
            } => {
                assert_eq!(shell, ExecShell::Auto);
                assert_eq!(timeout_ms, 30_000);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn launch_does_not_inject_the_shim_unless_asked() {
        let env: RequestEnvelope =
            serde_json::from_value(json!({"seq": 2, "op": "launch", "exe": "a.exe"})).unwrap();
        match env.req {
            AgentRequest::Launch { hide_rdp, .. } => assert!(!hide_rdp),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn seq_is_optional() {
        let env: RequestEnvelope = serde_json::from_value(json!({"op": "ping"})).unwrap();
        assert_eq!(env.seq, None);
    }

    #[test]
    fn unknown_op_is_rejected() {
        assert!(
            serde_json::from_value::<RequestEnvelope>(json!({"seq": 2, "op": "format_c"})).is_err()
        );
    }

    #[test]
    fn responses_use_a_status_tag() {
        let ok = serde_json::to_value(AgentResponse::Ok {
            data: json!({"a": 1}),
        })
        .unwrap();
        assert_eq!(ok, json!({"status": "ok", "data": {"a": 1}}));
        let err = serde_json::to_value(AgentResponse::err("nope")).unwrap();
        assert_eq!(err, json!({"status": "error", "message": "nope"}));
    }

    #[test]
    fn status_from_an_older_agent_still_parses() {
        let status: AgentStatus = serde_json::from_value(json!({
            "pid": 1, "session_id": 2, "console_session_id": 1,
            "child_session_id": 2, "is_isolated_session": true, "elevated": false,
            "gpu_adapters": [], "screen_width": 1280, "screen_height": 720
        }))
        .unwrap();
        assert_eq!(status.protocol_version, 0);
        assert!(status.vink_version.is_empty());
    }

    #[test]
    fn run_id_is_optional_for_older_clients_and_omitted_when_none() {
        for raw in [
            json!({"op": "focus", "process_name": "a.exe"}),
            json!({"op": "wait_window", "process_name": "a.exe"}),
            json!({"op": "wait_visual", "condition": "stable"}),
            json!({"op": "screenshot", "process_name": "a.exe"}),
            json!({"op": "key", "keys": ["Return"]}),
            json!({"op": "type_text", "text": "hi"}),
            json!({"op": "mouse_move", "x": 1, "y": 2}),
            json!({"op": "click", "x": 1, "y": 2}),
            json!({"op": "drag", "x1": 1, "y1": 2, "x2": 3, "y2": 4}),
            json!({"op": "scroll", "delta": -120}),
            json!({"op": "ui_tree", "process_name": "a.exe"}),
            json!({"op": "ui_act", "process_name": "a.exe"}),
            json!({"op": "key_down", "keys": ["W"]}),
            json!({"op": "mouse_move_relative", "dx": 10, "dy": -5}),
            json!({"op": "gamepad", "process_name": "game.exe", "reset": true}),
        ] {
            let env: RequestEnvelope = serde_json::from_value(raw).unwrap();
            let back = wire(&env.req);
            assert!(back.get("run_id").is_none(), "expected no run_id: {back}");
        }
    }

    #[test]
    fn window_info_run_fields_are_optional_and_omitted_when_none() {
        let bare: WindowInfo = serde_json::from_value(json!({
            "hwnd": 10, "pid": 42, "process_name": "game.exe", "title": "Game",
            "visible": true, "left": 0, "top": 0, "width": 800, "height": 600,
            "client_left": 0, "client_top": 0, "client_width": 800, "client_height": 600
        }))
        .unwrap();
        assert_eq!(bare.run_id, None);
        assert_eq!(bare.run_label, None);
        let v = serde_json::to_value(&bare).unwrap();
        assert!(v.get("run_id").is_none());
        assert!(v.get("run_label").is_none());

        let tagged = WindowInfo {
            run_id: Some("r1-2".into()),
            run_label: Some("game@b".into()),
            ..bare
        };
        let v = serde_json::to_value(&tagged).unwrap();
        assert_eq!(v["run_id"], "r1-2");
        assert_eq!(v["run_label"], "game@b");
        let back: WindowInfo = serde_json::from_value(v).unwrap();
        assert_eq!(back.run_id.as_deref(), Some("r1-2"));
        assert_eq!(back.run_label.as_deref(), Some("game@b"));
    }

    #[test]
    fn gpu_memory_request_and_report_round_trip() {
        let sent = wire(&AgentRequest::GpuMemory);
        assert_eq!(sent, json!({"seq": 7, "op": "gpu_memory"}));
        let env: RequestEnvelope = serde_json::from_value(sent).unwrap();
        assert!(matches!(env.req, AgentRequest::GpuMemory));

        let report = crate::perf::GpuMemoryReport {
            adapter: Some("RTX Test".into()),
            source: "dxgi+pdh".into(),
            total_mb: Some(8192.0),
            used_mb: Some(4500.0),
            free_mb: Some(3692.0),
            runs: vec![crate::perf::RunGpuMemory {
                run_id: "r1-1".into(),
                label: Some("mygame".into()),
                dedicated_mb: Some(4100.0),
            }],
            note: None,
        };
        let encoded = serde_json::to_value(&report).unwrap();
        assert!(encoded.get("note").is_none());
        let decoded: crate::perf::GpuMemoryReport = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, report);

        let unknown: crate::perf::GpuMemoryReport =
            serde_json::from_value(json!({"source": "unknown", "note": "no GPU"})).unwrap();
        assert_eq!(unknown.source, "unknown");
        assert!(unknown.total_mb.is_none());
        assert!(unknown.free_mb.is_none());
        assert!(unknown.runs.is_empty());
    }
}
