use serde::Serialize;

use super::{
    AgentResponse, AgentStatus, CaptureResult, ExecResult, LaunchResult, ProcessStatusResult,
    WindowInfo,
};
use crate::dispatch::{LaneStatus, Receipt};

/// What is known of the gamepad inside the app.
#[derive(Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct GamepadShim {
    /// This request put vink_shim.dll in the app. False when it was there
    /// already, which says nothing bad: see `shim_attached`.
    pub injected_now: bool,
    /// The app has vink_shim.dll, and with it the virtual gamepad, whoever
    /// put it there and when.
    pub shim_attached: bool,
    /// How long ago the app last read this slot. Null when it never did: the
    /// game may read gamepads in another way, or have none enabled.
    pub polled_ms_ago: Option<u64>,
}

/// Success payloads are untagged on the wire. Give each shape a name in the
/// generated schema so the contract can track it even when two ops share it.
#[derive(Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema), schemars(!untagged))]
#[serde(untagged, rename_all = "snake_case")]
pub enum ReplyData<'a> {
    Ping {
        pong: bool,
    },
    Status {
        #[serde(flatten)]
        agent: &'a AgentStatus,
        exec_enabled: bool,
        launch_restricted: bool,
        lanes: LaneStatus,
        event_seq: u64,
    },
    Windows(&'a [WindowInfo]),
    Launch(&'a LaunchResult),
    Exec(&'a ExecResult),
    Focus(&'a WindowInfo),
    WaitWindowFound {
        found: bool,
        window: &'a WindowInfo,
    },
    WaitWindowGone {
        gone: bool,
    },
    WaitVisual(&'a crate::visual::WaitVisualResult),
    WaitLog(&'a crate::runs::WaitLogResult),
    Pause {
        paused_ms: u64,
    },
    ProcessStatus(&'a ProcessStatusResult),
    Screenshot(&'a CaptureResult),
    ClipboardGet(&'a crate::clipboard::Contents),
    ClipboardSet {
        text_chars: Option<usize>,
        image: Option<[u32; 2]>,
        sequence: u32,
    },
    Key {
        sent: &'a [String],
    },
    TypeText {
        typed_chars: usize,
    },
    MouseMoveOrClick {
        screen_x: i32,
        screen_y: i32,
        #[serde(flatten)]
        frame: Option<ActionFrame<'a>>,
    },
    Drag {
        from: [i32; 2],
        to: [i32; 2],
        #[serde(flatten)]
        frame: Option<ActionFrame<'a>>,
    },
    Scroll {
        delta: i32,
        horizontal: bool,
        at: Option<(i32, i32)>,
        #[serde(flatten)]
        frame: Option<ActionFrame<'a>>,
    },
    Kill {
        killed_pids: &'a [u32],
    },
    KillRun(&'a crate::runs::StopResult),
    Stop {
        stopped: &'a [crate::runs::StopResult],
    },
    Runs {
        runs: &'a [crate::runs::RunInfo],
    },
    RunsOne(&'a crate::runs::RunInfo),
    RunsForget(&'a crate::history::Forgotten),
    RunOutput(&'a crate::runs::RunOutput),
    UiTree(&'a crate::uia::TreeResult),
    UiAct(&'a crate::uia::ActResult),
    Shutdown {
        shutting_down: bool,
    },
    Subscribe {
        sub: u64,
        seq: u64,
    },
    Unsubscribe {
        unsubscribed: u64,
    },
    KeyDown {
        held: &'a [String],
        lease_ms: u64,
        held_count: usize,
    },
    KeyUp {
        released: &'a [String],
        released_count: usize,
        remaining_held: usize,
    },
    MouseMoveRelative {
        dx: i32,
        dy: i32,
        steps: u32,
    },
    GamepadDisconnected {
        pid: u32,
        slot: u8,
        connected: bool,
        #[serde(flatten)]
        shim: GamepadShim,
    },
    GamepadReset {
        pid: u32,
        slot: u8,
        connected: bool,
        reset: bool,
        #[serde(flatten)]
        shim: GamepadShim,
    },
    GamepadSteps {
        pid: u32,
        slot: u8,
        connected: bool,
        steps_executed: usize,
        holding: bool,
        lease_ms: Option<u64>,
        #[serde(flatten)]
        shim: GamepadShim,
    },
    RunPerf {
        run_id: &'a str,
        label: Option<&'a str>,
        running: bool,
        hung: bool,
        crashed: bool,
        perf: &'a crate::perf::PerfSnapshot,
    },
    RunHealth(&'a crate::health::RunHealthReport),
    GpuMemory(&'a crate::perf::GpuMemoryReport),
    NamedObjects(&'a crate::named_objects::NamedObjectsReport),
    LiveInput(&'a crate::live_input::LiveInputReply),
    Control(&'a crate::turns::ControlReport),
    Receipt {
        receipt: &'a Receipt,
        response: Option<&'a AgentResponse>,
    },
    Batch {
        completed: usize,
        failed_step: Option<usize>,
        elapsed_ms: u64,
        steps: &'a [BatchStep],
    },
}

/// Coordinates needed to replay a recorded action without its frame.
#[derive(Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ActionFrame<'a> {
    pub frame_id: &'a str,
    pub client_area: bool,
    pub window_points: Vec<[i32; 2]>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema), schemars(!untagged))]
#[serde(untagged, rename_all = "snake_case")]
pub enum BatchStep {
    Done {
        op: String,
        ok: bool,
        ms: u64,
        data: serde_json::Value,
    },
    WaitTimedOut {
        op: String,
        ok: bool,
        ms: u64,
        data: serde_json::Value,
        error: String,
    },
    Failed {
        op: String,
        ok: bool,
        ms: u64,
        error: String,
        code: Option<String>,
    },
}

/// Codes this agent emits, and those vink adds on the caller's side. The
/// response reader accepts unfamiliar strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Windows locked the account after failed logons, so no session opens.
    AccountLocked,
    Busy,
    /// A person took control after the request arrived, and gave it back.
    ControlChanged,
    Expired,
    IdReused,
    Indeterminate,
    /// Windows refused the account's name, password or logon.
    LogonRejected,
    /// A person controls the app; see `control`.
    PersonInControl,
    /// Nobody is connected to the session: its apps run, but get no input.
    SessionDisconnected,
    StaleFrame,
    /// What a `wait_window` waited for did not come in time.
    Timeout,
    UnknownId,
    UnknownSub,
}

impl ErrorCode {
    /// As it travels.
    pub fn name(self) -> String {
        serde_json::to_value(self).unwrap().as_str().unwrap().into()
    }
}
