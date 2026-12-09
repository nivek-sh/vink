use serde::{Deserialize, Serialize};

/// Default agent instance number. It selects the agent's named pipe; the name
/// `port` is kept from the TCP transport used before protocol 2.
pub const DEFAULT_PORT: u16 = 47291;

/// Version of the request/response format. Bump it on any incompatible change.
/// Protocol 1 was the unversioned TCP format of vink 0.1.0-alpha.3 and earlier.
pub const PROTOCOL_VERSION: u32 = 2;

/// A request as it travels on the wire: `{"v": 2, "op": "...", ...}`.
#[derive(Debug, Deserialize)]
pub struct RequestEnvelope {
    #[serde(default)]
    pub v: u32,
    #[serde(flatten)]
    pub req: AgentRequest,
}

#[derive(Debug, Serialize)]
pub struct RequestEnvelopeRef<'a> {
    pub v: u32,
    #[serde(flatten)]
    pub req: &'a AgentRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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
        #[serde(default)]
        working_dir: Option<String>,
        #[serde(default)]
        wait_process: Option<String>,
        #[serde(default)]
        timeout_ms: u64,
        #[serde(default)]
        run_as_invoker: bool,
        #[serde(default = "default_true")]
        hide_rdp: bool,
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
    },
    WaitWindow {
        #[serde(default)]
        process_name: Option<String>,
        #[serde(default)]
        title_contains: Option<String>,
        #[serde(default)]
        gone: bool,
        #[serde(default = "default_timeout_ms")]
        timeout_ms: u64,
    },
    ProcessStatus {
        #[serde(default)]
        pid: Option<u32>,
        #[serde(default)]
        process_name: Option<String>,
    },
    Screenshot {
        out_path: String,
        #[serde(default)]
        hwnd: Option<isize>,
        #[serde(default)]
        process_name: Option<String>,
        #[serde(default)]
        title_contains: Option<String>,
        #[serde(default)]
        client_area: bool,
        #[serde(default)]
        max_width: Option<u32>,
        #[serde(default)]
        method: CaptureMethod,
    },
    Key {
        keys: Vec<String>,
        #[serde(default = "default_hold_ms")]
        hold_ms: u64,
        #[serde(default = "default_delay_ms")]
        delay_ms: u64,
        #[serde(default)]
        focus_process: Option<String>,
    },
    TypeText {
        text: String,
        #[serde(default = "default_type_hold_ms")]
        hold_ms: u64,
        #[serde(default = "default_type_delay_ms")]
        delay_ms: u64,
        #[serde(default)]
        focus_process: Option<String>,
    },
    MouseMove {
        x: i32,
        y: i32,
        #[serde(default)]
        relative_to_process: Option<String>,
        #[serde(default)]
        relative_to_hwnd: Option<isize>,
        #[serde(default)]
        client_area: bool,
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
        #[serde(default)]
        client_area: bool,
        #[serde(default = "default_hold_ms")]
        hold_ms: u64,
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
        #[serde(default)]
        client_area: bool,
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
        #[serde(default)]
        client_area: bool,
    },
    Kill {
        #[serde(default)]
        pid: Option<u32>,
        #[serde(default)]
        process_name: Option<String>,
    },
    Shutdown,
}

fn default_true() -> bool {
    true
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

fn default_timeout_ms() -> u64 {
    15_000
}

fn default_exec_timeout_ms() -> u64 {
    30_000
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum ExecShell {
    /// Prefer PowerShell 7+ (pwsh) if installed, otherwise fall back to Windows PowerShell 5.1
    #[default]
    Auto,
    Pwsh,
    Powershell,
    Cmd,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum CaptureMethod {
    #[default]
    Auto,
    Dxgi,
    PrintWindow,
    Gdi,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_restricted: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureResult {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub orig_width: u32,
    pub orig_height: u32,
    pub method_used: String,
    pub non_black_ratio: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchResult {
    pub launched_pid: u32,
    pub target_pid: Option<u32>,
    pub target_hwnd: Option<isize>,
    pub shim_injected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shim_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessStatusResult {
    pub running: bool,
    pub pids: Vec<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecResult {
    pub shell_used: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AgentResponse {
    Ok {
        #[serde(default)]
        data: serde_json::Value,
    },
    Error {
        message: String,
    },
}

impl AgentResponse {
    pub fn ok<T: Serialize>(data: T) -> Self {
        match serde_json::to_value(data) {
            Ok(v) => Self::Ok { data: v },
            Err(e) => Self::Error {
                message: format!("Failed to serialize response: {e}"),
            },
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self::Error {
            message: msg.into(),
        }
    }
}
