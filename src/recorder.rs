//! `vink record`: write down the requests sent to the agent, and what each
//! one was for, so that `vink replay` (see `replay/`) can do them again.
//!
//! While a recording is active, every request that changes the session
//! (launches, input, UI Automation actions, commands, kills, waits) is
//! appended to a JSONL file, whether it came from the CLI or an MCP client.
//! Read-only requests (status, window lists, screenshots) are left out.
//!
//! A pid, a window handle or a run id means nothing in the next session, so
//! each line also says which run and window the request acted on: the run's
//! label and instance, the window's process, title and size (`target`). The
//! recorder asks the agent for its runs and windows right before the request
//! and picks the window with the agent's own rule. Lines without `v` come
//! from an older vink and lack all of this.
//!
//! What a person does at a `vink view` is never part of this: the view has a
//! recording of its own, in the same format, that only they can start (see
//! `view/record.rs`).

use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::send_request;
use crate::imagediff::Rect;
use crate::process::select_window;
use crate::protocol::{AgentRequest, AgentResponse, WindowInfo};
use crate::replay::Session;
use crate::runs::RunInfo;

/// Version of a line. An older vink reads a newer line as a plain request,
/// so additions must leave `t_ms`, `port` and `req` as they are.
pub const FORMAT: u32 = 2;

#[derive(Debug, Serialize, Deserialize)]
struct ActiveRecording {
    path: PathBuf,
    started_ms: u64,
}

/// One recorded request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Recorded {
    /// Milliseconds since the recording started: when the request was sent
    /// (when it was answered, in lines without `v`).
    pub t_ms: u64,
    pub port: u16,
    pub req: AgentRequest,
    /// Absent in recordings made before lines said what they acted on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v: Option<u32>,
    /// How long the request took.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub took_ms: Option<u64>,
    /// The run and window it acted on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Target>,
    /// The run a launch started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<RunRef>,
    /// What a stop or kill ended.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ended: Vec<Ended>,
    /// What the agent answered that a replay can compare.
    #[serde(default, skip_serializing_if = "Seen::is_empty")]
    pub seen: Seen,
    /// What must hold before the request is sent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wait: Vec<Check>,
    /// Why the request could not be tied to a window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unlinked: Option<String>,
    /// The person did something here that the recording does not have.
    /// `unlinked` says it too, so an older vink also stops.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<Blocked>,
    /// The line is about the recording itself and does nothing in a replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<Note>,
}

impl Recorded {
    pub fn new(t_ms: u64, port: u16, req: AgentRequest) -> Self {
        Self {
            t_ms,
            port,
            req,
            v: Some(FORMAT),
            took_ms: None,
            target: None,
            started: None,
            ended: Vec::new(),
            seen: Seen::default(),
            wait: Vec::new(),
            unlinked: None,
            blocked: None,
            note: None,
        }
    }

    /// What the line is, for a report: a request, or what `ping` stands for.
    pub fn op(&self) -> String {
        match self.req {
            AgentRequest::Ping if self.note.is_some() => "note".into(),
            AgentRequest::Ping if self.blocked.is_some() => "gesture".into(),
            AgentRequest::Ping => "expect".into(),
            _ => crate::dispatch::op_name(&self.req),
        }
    }

    /// A step that waits for `check`. A vink that does not know checks only
    /// pings the agent.
    pub fn expecting(t_ms: u64, port: u16, target: Target, check: Check) -> Self {
        Self {
            target: Some(target),
            wait: vec![check],
            ..Self::new(t_ms, port, AgentRequest::Ping)
        }
    }
}

/// Why a step of a person at a view cannot be done again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Blocked {
    /// They typed something that was left out on purpose.
    HiddenText,
    /// They moved a captured mouse, pressed keys or turned the wheel while a
    /// mouse button was down. No request does that.
    Gesture,
}

impl Blocked {
    pub fn describe(self) -> &'static str {
        match self {
            Self::HiddenText => "what was typed here was left out of the recording",
            Self::Gesture => {
                "a mouse button was held while something else happened, which vink cannot do again"
            }
        }
    }
}

/// What happened to a recording made at a view (`view/record.rs`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Note {
    Started,
    /// Nothing was written down for this long.
    Paused {
        ms: u64,
    },
    /// The last line. Without it, the view did not get to end the recording.
    Ended {
        why: EndedBy,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndedBy {
    /// The person stopped it.
    Person,
    ViewClosed,
    AppEnded,
    ConnectionLost,
    InputFailed,
    WriteFailed,
}

impl EndedBy {
    pub fn describe(self) -> &'static str {
        match self {
            Self::Person => "it was stopped",
            Self::ViewClosed => "the view was closed",
            Self::AppEnded => "the app ended",
            Self::ConnectionLost => "the connection to the session was lost",
            Self::InputFailed => "the app did not get the input",
            Self::WriteFailed => "the file could not be written",
        }
    }
}

impl Note {
    pub fn describe(&self) -> String {
        match self {
            Self::Started => "A person started recording at a view".into(),
            Self::Paused { ms } => {
                format!("The recording was paused for {:.1} s", *ms as f64 / 1000.0)
            }
            Self::Ended { why, detail } => {
                let detail = detail.as_ref().map(|d| format!(" ({d})"));
                format!(
                    "The recording ended because {}{}",
                    why.describe(),
                    detail.unwrap_or_default()
                )
            }
        }
    }
}

/// A run, described by what stays the same when it is launched again. `id`
/// only tells the runs of one recording apart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunRef {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    /// File name of the executable, without its folder.
    pub exe: String,
}

impl RunRef {
    fn new(id: &str, label: Option<&str>, instance: Option<&str>, exe: &str) -> Self {
        Self {
            id: id.into(),
            label: label.map(str::to_string),
            instance: instance.map(str::to_string),
            exe: file_name(exe),
        }
    }

    pub fn of(run: &RunInfo) -> Self {
        Self::new(
            &run.run_id,
            run.label.as_deref(),
            run.instance.as_deref(),
            &run.exe,
        )
    }

    /// Whether `run` is a launch of the same app under the same name.
    pub fn same_app(&self, run: &RunInfo) -> bool {
        self.label == run.label
            && self.instance == run.instance
            && self.exe.eq_ignore_ascii_case(&file_name(&run.exe))
    }

    pub fn name(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.exe)
    }
}

fn file_name(exe: &str) -> String {
    exe.rsplit(['\\', '/']).next().unwrap_or(exe).to_string()
}

/// What a request acted on. Without a run, the app was started outside vink.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Target {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowRef>,
}

/// A window as it was recorded. `hwnd` and `pid` only tell the windows of one
/// recording apart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowRef {
    pub hwnd: isize,
    pub pid: u32,
    pub process: String,
    pub title: String,
    /// Width and height, borders included.
    pub size: [i32; 2],
    /// Width and height of the client area.
    pub client: [i32; 2],
}

impl WindowRef {
    pub fn of(w: &WindowInfo) -> Self {
        Self {
            hwnd: w.hwnd,
            pid: w.pid,
            process: w.process_name.clone(),
            title: w.title.clone(),
            size: [w.width, w.height],
            client: [w.client_width, w.client_height],
        }
    }
}

/// A run or process that a stop or kill ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ended {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunRef>,
    /// Only this process, not the whole run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Seen {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    /// A visual wait held before its timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub met: Option<bool>,
    /// The control a UI Automation action used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<Control>,
}

impl Seen {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// A control, as `ui_tree` and `ui_act` report it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Control {
    #[serde(default)]
    pub name: String,
    #[serde(rename = "type")]
    pub control_type: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub automation_id: String,
}

/// Something that must hold before a step goes on, added with
/// `vink record expect` or by hand.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Check {
    #[serde(flatten)]
    pub on: Expect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "on", rename_all = "snake_case")]
pub enum Expect {
    /// The window has a UI Automation control like this.
    Ui {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        control_type: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        exact: bool,
    },
    /// OCR finds this text in the window.
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lang: Option<String>,
    },
    /// The window looks like this PNG (a path relative to the recording).
    Image {
        file: PathBuf,
        #[serde(default)]
        client_area: bool,
        /// Largest difference per channel (0-255) still counted as equal.
        #[serde(default = "default_threshold")]
        threshold: u8,
        /// Largest share of changed pixels (0-1) that still matches.
        #[serde(default = "default_max_ratio")]
        max_ratio: f64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        masks: Vec<Rect>,
    },
    /// The run is in this state.
    Health { state: RunState },
}

/// The states `vink health` reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Running,
    Hung,
    Crashed,
    Exited,
}

impl RunState {
    pub fn name(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Hung => "hung",
            Self::Crashed => "crashed",
            Self::Exited => "exited",
        }
    }
}

pub const DEFAULT_THRESHOLD: u8 = 8;
pub const DEFAULT_MAX_RATIO: f64 = 0.01;

fn default_threshold() -> u8 {
    DEFAULT_THRESHOLD
}

fn default_max_ratio() -> f64 {
    DEFAULT_MAX_RATIO
}

impl Expect {
    /// For messages: what was expected.
    pub fn describe(&self) -> String {
        match self {
            Self::Ui {
                name, control_type, ..
            } => {
                let what = control_type.as_deref().unwrap_or("control");
                match name {
                    Some(n) => format!("a {what} named {n:?}"),
                    None => format!("a {what}"),
                }
            }
            Self::Text { text, .. } => format!("the text {text:?}"),
            Self::Image {
                file, max_ratio, ..
            } => format!(
                "a window like {} (at most {:.2}% different)",
                file.display(),
                max_ratio * 100.0
            ),
            Self::Health { state } => format!("the run to be {}", state.name()),
        }
    }
}

/// The runs and windows of a session at one moment; windows front to back.
#[derive(Debug, Clone, Default)]
pub struct World {
    pub windows: Vec<WindowInfo>,
    pub runs: Vec<RunInfo>,
}

impl World {
    pub fn run(&self, id: &str) -> Option<&RunInfo> {
        self.runs.iter().find(|r| r.run_id == id)
    }

    pub fn window(&self, hwnd: isize) -> Option<&WindowInfo> {
        self.windows.iter().find(|w| w.hwnd == hwnd)
    }

    /// The window the agent picks for these selectors.
    pub fn select(
        &self,
        hwnd: Option<isize>,
        process: Option<&str>,
        title: Option<&str>,
        run_id: Option<&str>,
    ) -> Option<WindowInfo> {
        let pids: Option<Vec<u32>> = run_id.map(|id| {
            self.windows
                .iter()
                .filter(|w| w.run_id.as_deref() == Some(id))
                .map(|w| w.pid)
                .collect()
        });
        select_window(self.windows.clone(), hwnd, process, title, pids.as_deref())
    }

    /// The run a process belongs to.
    fn owner(&self, pid: u32) -> Option<RunRef> {
        let has = |r: &&RunInfo| r.processes.iter().any(|p| p.pid == pid && p.running);
        self.runs
            .iter()
            .find(has)
            .or_else(|| {
                let w = self.windows.iter().find(|w| w.pid == pid)?;
                self.run(w.run_id.as_deref()?)
            })
            .map(RunRef::of)
    }

    /// `w` and its run, as a recording names them.
    pub fn target(&self, w: &WindowInfo) -> Target {
        let run = w.run_id.as_deref().map(|id| match self.run(id) {
            Some(r) => RunRef::of(r),
            None => RunRef::new(id, w.run_label.as_deref(), None, &w.process_name),
        });
        Target {
            run,
            window: Some(WindowRef::of(w)),
        }
    }
}

/// Asks the agent on `port` for its windows and runs.
pub fn look(port: u16) -> Result<World> {
    let windows = match send_request(
        port,
        &AgentRequest::Windows {
            only_visible: false,
        },
    )? {
        AgentResponse::Ok { data } => data,
        AgentResponse::Error { message, .. } => bail!("Agent error: {message}"),
    };
    Ok(World {
        windows: serde_json::from_value(windows).context("Invalid windows from the agent")?,
        runs: crate::ops::fetch_runs(port)?,
    })
}

/// The fields of a request that say which window it is for.
pub struct Selector<'a> {
    pub hwnd: Option<&'a mut Option<isize>>,
    pub process: &'a mut Option<String>,
    pub title: Option<&'a mut Option<String>>,
    pub run_id: &'a mut Option<String>,
    pub frame_id: Option<&'a mut Option<String>>,
}

impl Selector<'_> {
    pub fn is_empty(&self) -> bool {
        self.hwnd.as_ref().is_none_or(|h| h.is_none())
            && self.process.is_none()
            && self.title.as_ref().is_none_or(|t| t.is_none())
            && self.run_id.is_none()
            && self.frame_id.as_ref().is_none_or(|f| f.is_none())
    }
}

/// `None` for requests that are not about a window.
pub fn selector(req: &mut AgentRequest) -> Option<Selector<'_>> {
    use AgentRequest as R;
    Some(match req {
        R::Key {
            focus_process,
            run_id,
            frame_id,
            ..
        }
        | R::TypeText {
            focus_process,
            run_id,
            frame_id,
            ..
        }
        | R::KeyDown {
            focus_process,
            run_id,
            frame_id,
            ..
        }
        | R::MouseMoveRelative {
            focus_process,
            run_id,
            frame_id,
            ..
        } => Selector {
            hwnd: None,
            process: focus_process,
            title: None,
            run_id,
            frame_id: Some(frame_id),
        },
        R::KeyUp {
            focus_process,
            run_id,
            ..
        } => Selector {
            hwnd: None,
            process: focus_process,
            title: None,
            run_id,
            frame_id: None,
        },
        R::MouseMove {
            relative_to_process,
            relative_to_hwnd,
            run_id,
            frame_id,
            ..
        }
        | R::Click {
            relative_to_process,
            relative_to_hwnd,
            run_id,
            frame_id,
            ..
        }
        | R::Drag {
            relative_to_process,
            relative_to_hwnd,
            run_id,
            frame_id,
            ..
        }
        | R::Scroll {
            relative_to_process,
            relative_to_hwnd,
            run_id,
            frame_id,
            ..
        } => Selector {
            hwnd: Some(relative_to_hwnd),
            process: relative_to_process,
            title: None,
            run_id,
            frame_id: Some(frame_id),
        },
        R::Focus {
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
        }
        | R::WaitVisual {
            hwnd,
            process_name,
            title_contains,
            run_id,
            ..
        }
        | R::Gamepad {
            hwnd,
            process_name,
            title_contains,
            run_id,
            ..
        } => Selector {
            hwnd: Some(hwnd),
            process: process_name,
            title: Some(title_contains),
            run_id,
            frame_id: None,
        },
        R::WaitWindow {
            process_name,
            title_contains,
            run_id,
            ..
        } => Selector {
            hwnd: None,
            process: process_name,
            title: Some(title_contains),
            run_id,
            frame_id: None,
        },
        _ => return None,
    })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn state_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("vink").join("recording.json"))
}

fn active() -> Option<ActiveRecording> {
    let text = fs::read_to_string(state_path()?).ok()?;
    serde_json::from_str(&text).ok()
}

/// Whether `path` is the recording that is being made now.
pub fn is_active(path: &Path) -> bool {
    let full = std::path::absolute(path).unwrap_or_else(|_| path.into());
    active().is_some_and(|rec| rec.path == full)
}

/// Requests worth replaying: the ones that change the session.
pub fn is_recordable(req: &AgentRequest) -> bool {
    !matches!(
        req,
        AgentRequest::Ping
            | AgentRequest::Status
            | AgentRequest::Windows { .. }
            | AgentRequest::ProcessStatus { .. }
            | AgentRequest::Screenshot { .. }
            | AgentRequest::Runs { .. }
            | AgentRequest::RunsForget { .. }
            | AgentRequest::RunOutput { .. }
            | AgentRequest::UiTree { .. }
            | AgentRequest::ClipboardGet { .. }
            // The image travels as an attachment, which is not recorded.
            | AgentRequest::ClipboardSet { image: true, .. }
            // A person at a live view, not what this client did.
            | AgentRequest::LiveInput { .. }
            | AgentRequest::RunPerf { .. }
            | AgentRequest::RunHealth { .. }
            | AgentRequest::GpuMemory
            | AgentRequest::Control { .. }
            | AgentRequest::Receipt { .. }
            | AgentRequest::Subscribe(_)
            | AgentRequest::Unsubscribe { .. }
            | AgentRequest::Shutdown
    )
}

/// A point of an action's response, as `[x, y]`.
fn point(v: &Value) -> Option<(i32, i32)> {
    let a = v.as_array()?;
    Some((a.first()?.as_i64()? as i32, a.get(1)?.as_i64()? as i32))
}

/// Where a recorded action on a frame points instead: window coordinates
/// when the request named a process (and the frame showed a window), screen
/// coordinates otherwise.
fn retarget(
    data: &Value,
    screen: Vec<(i32, i32)>,
    process: &mut Option<String>,
    hwnd: &mut Option<isize>,
    run_id: &mut Option<String>,
    client_area: &mut bool,
) -> Vec<(i32, i32)> {
    let window: Vec<(i32, i32)> = data["window_points"]
        .as_array()
        .map(|a| a.iter().filter_map(point).collect())
        .unwrap_or_default();
    *hwnd = None;
    // A run id from the recorded session will not exist at replay time.
    *run_id = None;
    if process.is_some() && window.len() == screen.len() && !window.is_empty() {
        *client_area = data["client_area"].as_bool().unwrap_or(false);
        window
    } else {
        *process = None;
        *client_area = false;
        screen
    }
}

/// The request to record for one the agent answered with `data`. A frame id
/// does not exist when the recording is replayed, so actions on a frame are
/// stored with the coordinates the agent resolved.
fn replayable(req: &AgentRequest, data: &Value) -> AgentRequest {
    use AgentRequest as R;
    let mut req = req.clone();
    let screen_xy = data["screen_x"]
        .as_i64()
        .zip(data["screen_y"].as_i64())
        .map(|(x, y)| (x as i32, y as i32));
    match &mut req {
        R::Key { frame_id, .. }
        | R::TypeText { frame_id, .. }
        | R::KeyDown { frame_id, .. }
        | R::MouseMoveRelative { frame_id, .. } => *frame_id = None,
        R::MouseMove {
            x,
            y,
            relative_to_process,
            relative_to_hwnd,
            run_id,
            client_area,
            frame_id,
        }
        | R::Click {
            x,
            y,
            relative_to_process,
            relative_to_hwnd,
            run_id,
            client_area,
            frame_id,
            ..
        } if frame_id.is_some() => {
            *frame_id = None;
            let screen = screen_xy.into_iter().collect();
            let p = retarget(
                data,
                screen,
                relative_to_process,
                relative_to_hwnd,
                run_id,
                client_area,
            );
            if let Some(&(px, py)) = p.first() {
                (*x, *y) = (px, py);
            }
        }
        R::Drag {
            x1,
            y1,
            x2,
            y2,
            relative_to_process,
            relative_to_hwnd,
            run_id,
            client_area,
            frame_id,
            ..
        } if frame_id.is_some() => {
            *frame_id = None;
            let screen = [&data["from"], &data["to"]]
                .into_iter()
                .filter_map(point)
                .collect();
            let p = retarget(
                data,
                screen,
                relative_to_process,
                relative_to_hwnd,
                run_id,
                client_area,
            );
            if let [(a, b), (c, d)] = p[..] {
                (*x1, *y1, *x2, *y2) = (a, b, c, d);
            }
        }
        R::Scroll {
            x,
            y,
            relative_to_process,
            relative_to_hwnd,
            run_id,
            client_area,
            frame_id,
            ..
        } if frame_id.is_some() => {
            *frame_id = None;
            let screen = point(&data["at"]).into_iter().collect();
            let p = retarget(
                data,
                screen,
                relative_to_process,
                relative_to_hwnd,
                run_id,
                client_area,
            );
            if let Some(&(px, py)) = p.first() {
                (*x, *y) = (Some(px), Some(py));
            }
        }
        _ => {}
    }
    req
}

/// Frames this process captured and the window each one shows. The answer to
/// an action on a frame does not say which window that is.
static FRAMES: Mutex<VecDeque<(String, isize)>> = Mutex::new(VecDeque::new());
/// As many as the agent remembers.
const KEEP_FRAMES: usize = 256;

fn remember_frame(req: &AgentRequest, data: &Value) {
    if let AgentRequest::Screenshot { .. } = req
        && let Some(id) = data["frame"]["id"].as_str()
        && let Some(hwnd) = data["frame"]["hwnd"].as_i64()
    {
        let mut frames = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
        if frames.len() >= KEEP_FRAMES {
            frames.pop_front();
        }
        frames.push_back((id.to_string(), hwnd as isize));
    }
}

fn window_of_frame(id: &str) -> Option<isize> {
    let frames = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
    frames.iter().rev().find(|f| f.0 == id).map(|f| f.1)
}

type FrameWindow<'a> = &'a dyn Fn(&str) -> Option<isize>;

/// The line for `req`, answered with `data`. `world` is the session right
/// before it.
fn line(
    port: u16,
    req: &AgentRequest,
    data: &Value,
    world: &World,
    frame_window: FrameWindow,
) -> Recorded {
    let mut l = Recorded::new(0, port, req.clone());
    if !note_run_changes(&mut l, data, world) {
        match req {
            AgentRequest::WaitVisual { .. } => l.seen.met = data["met"].as_bool(),
            AgentRequest::UiAct { .. } => {
                l.seen.control = serde_json::from_value(data["control"].clone()).ok();
            }
            _ => {}
        }
        match target_of(req, data, world, frame_window) {
            Ok(target) => l.target = target,
            Err(why) => l.unlinked = Some(why.into()),
        }
    }
    // A frame's points are kept relative to the window they are in.
    let on_frame = data["window_points"].as_array();
    if on_frame.is_some_and(|p| !p.is_empty())
        && let Some(w) = l.target.as_ref().and_then(|t| t.window.as_ref())
        && let Some(sel) = selector(&mut l.req)
    {
        *sel.process = Some(w.process.clone());
    }
    l.req = replayable(&l.req, data);
    l
}

/// Notes what a launch, stop, kill or command did. `false` for a request that
/// is none of these.
fn note_run_changes(l: &mut Recorded, data: &Value, world: &World) -> bool {
    use AgentRequest as R;
    let run_ended = |run: &Value| {
        let id = run["run_id"].as_str()?;
        Some(Ended {
            run: world.run(id).map(RunRef::of),
            process: None,
        })
    };
    match &l.req {
        R::Launch {
            exe,
            label,
            instance,
            ..
        } => {
            l.started = data["run_id"].as_str().map(|id| {
                let instance = instance.as_ref().map(|i| i.name.as_str());
                RunRef::new(id, label.as_deref(), instance, exe)
            });
        }
        R::Stop { .. } => {
            let stopped = data["stopped"].as_array().into_iter().flatten();
            l.ended = stopped.filter_map(run_ended).collect();
        }
        R::Kill {
            run_id: Some(_), ..
        } => l.ended = run_ended(data).into_iter().collect(),
        R::Kill { process_name, .. } => {
            let name_of = |pid: u32| {
                let in_runs = world.runs.iter().flat_map(|r| &r.processes);
                let in_windows = world.windows.iter().filter(|w| w.pid == pid);
                in_runs
                    .filter(|p| p.pid == pid && p.running)
                    .map(|p| &p.name)
                    .chain(in_windows.map(|w| &w.process_name))
                    .find(|n| !n.is_empty())
                    .or(process_name.as_ref())
                    .cloned()
            };
            let pids = data["killed_pids"].as_array().into_iter().flatten();
            l.ended = pids
                .filter_map(Value::as_u64)
                .map(|pid| Ended {
                    run: world.owner(pid as u32),
                    process: name_of(pid as u32),
                })
                .collect();
        }
        R::Exec { .. } => l.seen.exit_code = data["exit_code"].as_i64(),
        _ => return false,
    }
    if l.ended
        .iter()
        .any(|e| e.run.is_none() && e.process.is_none())
    {
        l.unlinked = Some("vink could not tell what it ended".into());
    }
    true
}

/// The run and window `req` acted on, `None` when it is not for one, or why
/// that is not known.
fn target_of(
    req: &AgentRequest,
    data: &Value,
    world: &World,
    frame_window: FrameWindow,
) -> Result<Option<Target>, &'static str> {
    use AgentRequest as R;
    let mut wanted = req.clone();
    let Some(sel) = selector(&mut wanted) else {
        return Ok(None);
    };
    let gamepad = matches!(req, R::Gamepad { .. });
    if sel.is_empty() && !gamepad {
        // Waiting for the screen, or letting go of keys, is for no window.
        return match req {
            R::WaitVisual { .. } | R::KeyUp { .. } => Ok(None),
            _ => Err("it names no app, so it went to whatever was there"),
        };
    }
    let pid = data["pid"].as_u64().filter(|_| gamepad).map(|p| p as u32);
    let answered = data["hwnd"]
        .as_i64()
        .or_else(|| data["window"]["hwnd"].as_i64());
    let window = if let Some(pid) = pid {
        let mut own = world.clone();
        own.windows.retain(|w| w.pid == pid);
        own.select(None, None, None, None)
    } else if let Some(hwnd) = answered {
        world.window(hwnd as isize).cloned()
    } else if let Some(frame) = sel.frame_id.and_then(|f| f.clone()) {
        frame_window(&frame).and_then(|h| world.window(h).cloned())
    } else {
        world.select(
            sel.hwnd.and_then(|h| *h),
            sel.process.as_deref(),
            sel.title.and_then(|t| t.clone()).as_deref(),
            sel.run_id.as_deref(),
        )
    };
    if let Some(w) = window.filter(|w| w.visible) {
        return Ok(Some(world.target(&w)));
    }
    let run = match (sel.run_id.as_deref(), pid) {
        (Some(id), _) => world.run(id).map(RunRef::of),
        (None, Some(pid)) => world.owner(pid),
        (None, None) => None,
    };
    match run {
        Some(run) => Ok(Some(Target {
            run: Some(run),
            window: None,
        })),
        // A window that was already gone leaves nothing to tie the wait to.
        None if matches!(req, R::WaitWindow { gone: true, .. }) => Ok(None),
        None => Err("vink could not tell which window it acted on"),
    }
}

/// The lines for a request and its answer: one, or one per step of a batch
/// that succeeded. `later` looks at the session again, for windows that
/// appeared while a batch ran.
pub(crate) fn lines(
    port: u16,
    req: &AgentRequest,
    data: &Value,
    mut world: World,
    (t_ms, took_ms): (u64, u64),
    frame_window: FrameWindow,
    later: &dyn Fn() -> World,
) -> Vec<Recorded> {
    let add = |world: &mut World, windows: Vec<WindowInfo>| {
        for w in windows {
            if world.window(w.hwnd).is_none() {
                world.windows.push(w);
            }
        }
    };
    // The window a wait ended with may not have been there before it.
    let waited_for = |data: &Value| -> Vec<WindowInfo> {
        serde_json::from_value(data["window"].clone())
            .into_iter()
            .collect()
    };
    let AgentRequest::Batch { steps, .. } = req else {
        add(&mut world, waited_for(data));
        let mut l = line(port, req, data, &world, frame_window);
        (l.t_ms, l.took_ms) = (t_ms, Some(took_ms));
        return vec![l];
    };
    let mut out = Vec::new();
    let mut at = t_ms;
    let mut looked_again = false;
    let results = data["steps"].as_array().into_iter().flatten();
    for (step, result) in steps.iter().zip(results) {
        let took = result["ms"].as_u64().unwrap_or(0);
        if result["ok"].as_bool() == Some(true) && is_recordable(step) {
            let data = &result["data"];
            add(&mut world, waited_for(data));
            let mut l = line(port, step, data, &world, frame_window);
            if l.unlinked.is_some() && !looked_again {
                looked_again = true;
                add(&mut world, later().windows);
                l = line(port, step, data, &world, frame_window);
            }
            (l.t_ms, l.took_ms) = (at, Some(took));
            out.push(l);
        }
        at += took;
    }
    out
}

/// The session as it was when a request that will be recorded was sent.
pub struct Before {
    path: PathBuf,
    t_ms: u64,
    world: World,
}

/// Called before a request is sent: `None` unless it is being recorded.
pub fn before(port: u16, req: &AgentRequest) -> Option<Before> {
    if !is_recordable(req) {
        return None;
    }
    let rec = active()?;
    // Without an answer, the line says that its window is not known.
    let world = look(port).unwrap_or_default();
    Some(Before {
        path: rec.path,
        t_ms: now_ms().saturating_sub(rec.started_ms),
        world,
    })
}

fn append(path: &Path, lines: &[Recorded]) -> Result<()> {
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    write_lines(&mut f, lines)
}

/// Writes whole lines at once, so a recorder that is stopped halfway leaves a
/// file that can be read.
pub fn write_lines(f: &mut fs::File, lines: &[Recorded]) -> Result<()> {
    let mut text = String::new();
    for l in lines {
        text.push_str(&serde_json::to_string(l)?);
        text.push('\n');
    }
    Ok(f.write_all(text.as_bytes())?)
}

/// Called for every request an agent carried out, with its response data and
/// what `before` returned. Never fails the request.
pub fn record(port: u16, req: &AgentRequest, data: &Value, before: Option<Before>) {
    remember_frame(req, data);
    let Some(b) = before else {
        return;
    };
    let Some(rec) = active().filter(|r| r.path == b.path) else {
        return;
    };
    let took_ms = now_ms().saturating_sub(rec.started_ms + b.t_ms);
    let later = || look(port).unwrap_or_default();
    let times = (b.t_ms, took_ms);
    let out = lines(port, req, data, b.world, times, &window_of_frame, &later);
    let _ = append(&rec.path, &out);
}

/// `vink record expect`: checks that something holds now, and adds it to the
/// active recording as a step that waits for it.
pub fn expect(
    default_port: u16,
    target: crate::ops::WindowTarget,
    mut on: Expect,
    timeout_ms: Option<u64>,
) -> Result<Value> {
    let Some(rec) = active() else {
        bail!("No recording is active. Start one with `vink record start FILE`.");
    };
    let t_ms = now_ms().saturating_sub(rec.started_ms);
    let t = target.resolve(default_port)?;
    if t.hwnd.is_none() && t.process.is_none() && t.title.is_none() && t.run_id.is_none() {
        bail!("Say which app to check: --profile, --run, --process, --title or --hwnd");
    }
    let world = look(t.port)?;
    let window = world
        .select(
            t.hwnd,
            t.process.as_deref(),
            t.title.as_deref(),
            t.run_id.as_deref(),
        )
        .filter(|w| w.visible);
    let run = t.run_id.as_deref().and_then(|id| world.run(id));
    let target = match (&window, run) {
        (Some(w), _) => world.target(w),
        (None, Some(run)) => Target {
            run: Some(RunRef::of(run)),
            window: None,
        },
        (None, None) => bail!("No matching window found, so there is nothing to check"),
    };
    if let Expect::Image {
        file, client_area, ..
    } = &mut on
    {
        let window = window.as_ref().context("The app has no window to save")?;
        *client_area = t.client_area;
        let s = &mut crate::replay::live();
        *file = save_reference(s, &rec.path, t.port, window.hwnd, t.client_area)?;
    }
    let check = Check { on, timeout_ms };
    let s = &mut crate::replay::live();
    confirm(s, t.port, &world, &target, &check, &rec.path)?;
    let entry = Recorded::expecting(t_ms, t.port, target, check);
    append(&rec.path, std::slice::from_ref(&entry))?;
    Ok(serde_json::json!({
        "recording": rec.path.display().to_string(),
        "added": entry.wait,
        "target": entry.target,
    }))
}

/// Fails unless `check` holds now. Its image is then deleted.
pub fn confirm(
    s: &mut dyn Session,
    port: u16,
    world: &World,
    target: &Target,
    check: &Check,
    recording: &Path,
) -> Result<()> {
    let held = crate::replay::holds_now(s, port, world, target, check, recording);
    if !matches!(held, Ok(Ok(())))
        && let Expect::Image { file, .. } = &check.on
    {
        let _ = fs::remove_file(recording.with_file_name(file));
    }
    if let Err(found) = held? {
        bail!(
            "Not added: expected {}, found {found}. Add it once that is so.",
            check.on.describe()
        );
    }
    Ok(())
}

/// Saves what a window shows next to the recording. Returns the file's name.
pub fn save_reference(
    s: &mut dyn Session,
    recording: &Path,
    port: u16,
    hwnd: isize,
    client_area: bool,
) -> Result<PathBuf> {
    let stem = recording.file_stem().unwrap_or_default().to_string_lossy();
    let name = (1..)
        .map(|n| format!("{stem}.{n}.png"))
        .find(|n| !recording.with_file_name(n).exists())
        .context("No free file name")?;
    let image = s.image(port, hwnd, client_area)?;
    crate::imagediff::write_png(&recording.with_file_name(&name), &image)?;
    Ok(name.into())
}

pub fn start(path: &Path, force: bool) -> Result<Value> {
    let state = state_path().context("LOCALAPPDATA is not set")?;
    if let Some(current) = active() {
        bail!(
            "Already recording to {}. Run `vink record stop` first.",
            current.path.display()
        );
    }
    if path.exists() && !force {
        bail!("{} exists; pass --force to overwrite it", path.display());
    }
    let path = std::path::absolute(path)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&path, "")?;
    fs::create_dir_all(state.parent().unwrap())?;
    fs::write(
        &state,
        serde_json::to_string(&ActiveRecording {
            path: path.clone(),
            started_ms: now_ms(),
        })?,
    )?;
    Ok(serde_json::json!({ "recording": path.display().to_string() }))
}

pub fn stop() -> Result<Value> {
    let Some(rec) = active() else {
        bail!("No recording is active");
    };
    if let Some(state) = state_path() {
        fs::remove_file(state)?;
    }
    let steps = load(&rec.path).map(|r| r.len()).unwrap_or(0);
    Ok(serde_json::json!({
        "recording": rec.path.display().to_string(),
        "requests": steps,
    }))
}

pub fn status() -> Value {
    match active() {
        Some(rec) => serde_json::json!({
            "recording": true,
            "path": rec.path.display().to_string(),
            "elapsed_ms": now_ms().saturating_sub(rec.started_ms),
        }),
        None => serde_json::json!({ "recording": false }),
    }
}

pub fn load(path: &Path) -> Result<Vec<Recorded>> {
    let text =
        fs::read_to_string(path).with_context(|| format!("Could not read {}", path.display()))?;
    parse(&text, &path.display().to_string())
}

/// The lines of a recording; `name` is what errors call it.
pub fn parse(text: &str, name: &str) -> Result<Vec<Recorded>> {
    text.lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
        .map(|(i, l)| {
            let at = || format!("{name}:{}", i + 1);
            let rec: Recorded = serde_json::from_str(l).with_context(at)?;
            if rec.v.is_some_and(|v| v > FORMAT) {
                bail!("{}: recorded by a newer vink; update this one", at());
            }
            Ok(rec)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_session_changing_requests_are_recorded() {
        assert!(!is_recordable(&AgentRequest::Ping));
        assert!(!is_recordable(&AgentRequest::Windows {
            only_visible: true
        }));
        assert!(is_recordable(&AgentRequest::Kill {
            pid: Some(1),
            process_name: None,
            run_id: None
        }));
        assert!(is_recordable(&AgentRequest::TypeText {
            text: "x".into(),
            hold_ms: 1,
            delay_ms: 1,
            focus_process: None,
            run_id: None,
            frame_id: None,
        }));
    }

    #[test]
    fn actions_on_frames_are_recorded_with_resolved_coordinates() {
        let click = |process: Option<&str>| AgentRequest::Click {
            x: 10,
            y: 20,
            button: Default::default(),
            double: false,
            relative_to_process: process.map(str::to_string),
            relative_to_hwnd: Some(99),
            run_id: Some("r1-1".into()),
            client_area: false,
            hold_ms: 60,
            frame_id: Some("1-2".into()),
        };
        let data = serde_json::json!({
            "screen_x": 500, "screen_y": 400,
            "frame_id": "1-2", "client_area": true, "window_points": [[40, 30]]
        });
        match replayable(&click(Some("app.exe")), &data) {
            AgentRequest::Click {
                x,
                y,
                relative_to_process,
                relative_to_hwnd,
                client_area,
                frame_id,
                ..
            } => {
                assert_eq!((x, y), (40, 30));
                assert_eq!(relative_to_process.as_deref(), Some("app.exe"));
                assert_eq!(relative_to_hwnd, None);
                assert!(client_area);
                assert_eq!(frame_id, None);
            }
            other => panic!("{other:?}"),
        }
        // Without a process to be relative to, the screen point is kept.
        match replayable(&click(None), &data) {
            AgentRequest::Click {
                x, y, client_area, ..
            } => {
                assert_eq!((x, y), (500, 400));
                assert!(!client_area);
            }
            other => panic!("{other:?}"),
        }
        let drag = AgentRequest::Drag {
            x1: 0,
            y1: 0,
            x2: 1,
            y2: 1,
            button: Default::default(),
            steps: 2,
            duration_ms: 3,
            relative_to_process: None,
            relative_to_hwnd: None,
            run_id: None,
            client_area: false,
            frame_id: Some("1-2".into()),
        };
        let data = serde_json::json!({ "from": [5, 6], "to": [7, 8], "frame_id": "1-2" });
        match replayable(&drag, &data) {
            AgentRequest::Drag {
                x1,
                y1,
                x2,
                y2,
                frame_id,
                ..
            } => {
                assert_eq!((x1, y1, x2, y2), (5, 6, 7, 8));
                assert_eq!(frame_id, None);
            }
            other => panic!("{other:?}"),
        }
    }

    use crate::replay::fake::{run, window, world};
    use serde_json::json;

    fn req(v: Value) -> AgentRequest {
        serde_json::from_value(v).unwrap()
    }

    /// The only line of `r`, answered with `data`.
    fn one_line(r: Value, data: Value, world: &World) -> Recorded {
        let frames = |id: &str| (id == "f-1").then_some(102);
        let mut all = lines(1, &req(r), &data, world.clone(), (5, 2), &frames, &|| {
            World::default()
        });
        assert_eq!(all.len(), 1);
        all.remove(0)
    }

    fn two_copies() -> World {
        world(
            vec![
                run("r1-1", Some("game"), 11),
                run("r1-2", Some("game@b"), 12),
            ],
            vec![window(101, 11, "Game"), window(102, 12, "Game")],
        )
    }

    #[test]
    fn a_line_names_the_run_and_window_it_was_for() {
        let w = two_copies();
        let on = |l: &Recorded| {
            let t = l.target.clone().unwrap();
            (t.run.unwrap().label.unwrap(), t.window.unwrap().hwnd)
        };
        let b = ("game@b".to_string(), 102);
        let key = json!({ "op": "key", "keys": ["A"], "run_id": "r1-2" });
        let l = one_line(key, json!({}), &w);
        assert_eq!(on(&l), b);
        assert_eq!((l.v, l.t_ms, l.took_ms), (Some(FORMAT), 5, Some(2)));
        // By name, the agent takes the first of two equal windows.
        let click = json!({ "op": "click", "x": 1, "y": 2, "relative_to_process": "game.exe" });
        assert_eq!(on(&one_line(click, json!({}), &w)).1, 101);
        // The answer of some requests says which window it was.
        let focus = json!({ "op": "focus", "process_name": "game.exe" });
        assert_eq!(on(&one_line(focus, json!({ "hwnd": 102 }), &w)), b);
        let pad = json!({ "op": "gamepad", "process_name": "game.exe", "reset": true });
        assert_eq!(on(&one_line(pad, json!({ "pid": 12 }), &w)), b);
    }

    #[test]
    fn an_action_on_a_frame_keeps_its_window() {
        let click = |frame: &str| json!({ "op": "click", "x": 9, "y": 9, "frame_id": frame });
        let data = json!({
            "screen_x": 500, "screen_y": 400, "client_area": true, "window_points": [[40, 30]]
        });
        let l = one_line(click("f-1"), data.clone(), &two_copies());
        assert_eq!(l.target.unwrap().window.unwrap().hwnd, 102);
        assert!(matches!(
            l.req,
            AgentRequest::Click {
                x: 40,
                y: 30,
                client_area: true,
                frame_id: None,
                ..
            }
        ));
        // A frame another client took: the window is not known.
        let l = one_line(click("f-9"), data, &two_copies());
        assert!(l.target.is_none() && l.unlinked.is_some());
        assert!(matches!(l.req, AgentRequest::Click { x: 500, y: 400, .. }));
    }

    #[test]
    fn launches_stops_and_kills_note_their_runs() {
        let w = two_copies();
        let l = one_line(
            json!({ "op": "launch", "exe": r"C:\Games\Game.exe", "label": "game@c",
                    "instance": { "name": "c" } }),
            json!({ "run_id": "r1-3" }),
            &w,
        );
        let started = l.started.unwrap();
        assert_eq!(
            (started.id.as_str(), started.exe.as_str()),
            ("r1-3", "Game.exe")
        );
        assert_eq!(started.instance.as_deref(), Some("c"));
        let l = one_line(
            json!({ "op": "stop", "label": "game@b" }),
            json!({ "stopped": [{ "run_id": "r1-2" }] }),
            &w,
        );
        assert_eq!(l.ended[0].run.as_ref().unwrap().name(), "game@b");
        let l = one_line(
            json!({ "op": "kill", "pid": 12 }),
            json!({ "killed_pids": [12] }),
            &w,
        );
        assert_eq!(l.ended[0].run.as_ref().unwrap().name(), "game@b");
        assert_eq!(l.ended[0].process.as_deref(), Some("game.exe"));
        assert!(l.unlinked.is_none());
        let l = one_line(
            json!({ "op": "kill", "pid": 77 }),
            json!({ "killed_pids": [77] }),
            &w,
        );
        assert!(l.unlinked.is_some());
    }

    #[test]
    fn a_batch_becomes_one_line_per_step_that_worked() {
        let batch = req(json!({ "op": "batch", "steps": [
            { "op": "key", "keys": ["F5"], "run_id": "r1-2" },
            { "op": "wait_window", "title_contains": "dialog", "run_id": "r1-2" },
            { "op": "click", "x": 1, "y": 2, "relative_to_hwnd": 103 },
            { "op": "key", "keys": ["A"], "run_id": "r1-2" },
        ]}));
        let mut dialog = window(103, 12, "A dialog");
        dialog.run_id = Some("r1-2".into());
        let data = json!({ "steps": [
            { "op": "key", "ok": true, "ms": 100, "data": {} },
            { "op": "wait_window", "ok": true, "ms": 900, "data": { "window": dialog } },
            { "op": "click", "ok": true, "ms": 10, "data": {} },
            { "op": "key", "ok": false, "ms": 1, "error": "no" },
        ]});
        let out = lines(
            1,
            &batch,
            &data,
            two_copies(),
            (50, 1011),
            &|_| None,
            &|| World::default(),
        );
        let times: Vec<_> = out.iter().map(|l| (l.t_ms, l.took_ms.unwrap())).collect();
        assert_eq!(times, [(50, 100), (150, 900), (1050, 10)]);
        let hwnd = |i: usize| {
            out[i]
                .target
                .as_ref()
                .unwrap()
                .window
                .as_ref()
                .unwrap()
                .hwnd
        };
        assert_eq!((hwnd(0), hwnd(1), hwnd(2)), (102, 103, 103));
    }

    #[test]
    fn recordings_round_trip_as_jsonl() {
        let dir = std::env::temp_dir().join(format!("vink-rec-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.jsonl");
        let key = json!({ "op": "key", "keys": ["Return"], "run_id": "r1-2" });
        let mut l = one_line(key, json!({}), &two_copies());
        l.wait = vec![
            Check {
                on: Expect::Health {
                    state: RunState::Running,
                },
                timeout_ms: Some(9),
            },
            Check {
                on: Expect::Text {
                    text: "Ready".into(),
                    lang: None,
                },
                timeout_ms: None,
            },
        ];
        append(&path, &[l.clone(), l.clone()]).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].target, l.target);
        assert_eq!(loaded[0].wait, l.wait);
        assert!(matches!(loaded[0].req, AgentRequest::Key { .. }));

        // As an older vink wrote them, blank line included.
        let old = r#"{"t_ms":9,"port":47291,"req":{"op":"ping"}}"#;
        fs::write(&path, format!("{old}\n\n")).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!((loaded[0].t_ms, loaded[0].v), (9, None));

        l.v = Some(FORMAT + 1);
        append(&path, &[l]).unwrap();
        let err = load(&path).unwrap_err().to_string();
        assert!(err.contains("r.jsonl:3: recorded by a newer vink"), "{err}");
        let _ = fs::remove_dir_all(dir);
    }
}
