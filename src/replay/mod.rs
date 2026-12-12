//! `vink replay`: do a recording's steps again, in a session where every
//! pid, window handle and position may be different.
//!
//! Each step is tied to the run and window it was recorded on (`link`), and
//! waits for what it needs instead of for a time: its window, the control it
//! uses, the checks in the recording. Every wait has a timeout. The first
//! thing that does not turn out as recorded ends the replay, with the step,
//! what was expected and what was found.
//!
//! Lines from an older vink say nothing about runs and windows. Their
//! requests are sent as they are and when they were, unless two copies of the
//! app are open or the line names a window handle or a pid.

#[cfg(test)]
pub mod fake;
mod link;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};

use self::link::{Found, Links, covered_by, on_screen, size_miss, title_has};
pub use self::link::{Kind, Miss, is_usable, plain_title};
use crate::dispatch::op_name;
use crate::frames::Shot;
use crate::imagediff::{self, DiffOptions, Image};
use crate::ocr::OcrOutput;
use crate::process::process_name_matches;
use crate::protocol::{
    AgentRequest, AgentResponse, CaptureMethod, ImageFormat, VisualCondition, WindowInfo,
};
use crate::recorder::{
    Blocked, Check, Control, Ended, EndedBy, Expect, Note, Recorded, RunRef, Target, World,
    is_recordable, selector,
};
use crate::uia::UiAction;

/// How long a step waits for its window, control or checks.
pub const DEFAULT_TIMEOUT_MS: u64 = 15_000;
/// How long a window must not change before the next input.
pub const DEFAULT_SETTLE_MS: u64 = 500;
/// Pixels a side a window may differ from its recorded size.
pub const DEFAULT_SIZE_TOLERANCE: u32 = 4;

pub const POLL: Duration = Duration::from_millis(150);
/// Reading the screen costs more than listing windows.
pub const POLL_SCREEN: Duration = Duration::from_millis(400);
/// How long after its window closed a run may take to show that it ended.
pub const ENDING: Duration = Duration::from_secs(3);
/// A shorter pause than this was not for the app to catch up.
const MIN_SETTLE_MS: u64 = 50;

#[derive(Clone)]
pub struct ReplayOptions {
    /// With a number, also keep the recorded pauses (2.0: half as long).
    /// 0 sends every step as soon as its conditions hold.
    pub speed: Option<f64>,
    /// Send to this agent instance instead of the recorded one.
    pub port: Option<u16>,
    pub keep_going: bool,
    /// Replaces the timeouts of the recording.
    pub timeout_ms: Option<u64>,
    pub settle_ms: u64,
    pub size_tolerance: u32,
    /// Recorded run id or label, and the run id it is now.
    pub links: Vec<(String, String)>,
    pub any_title: bool,
    pub allow_unlinked: bool,
}

impl Default for ReplayOptions {
    fn default() -> Self {
        Self {
            speed: None,
            port: None,
            keep_going: false,
            timeout_ms: None,
            settle_ms: DEFAULT_SETTLE_MS,
            size_tolerance: DEFAULT_SIZE_TOLERANCE,
            links: Vec::new(),
            any_title: false,
            allow_unlinked: false,
        }
    }
}

/// Parses `--link RECORDED=RUN_ID`.
pub fn parse_link(s: &str) -> Result<(String, String), String> {
    match s.split_once('=') {
        Some((a, b)) if !a.trim().is_empty() && !b.trim().is_empty() => {
            Ok((a.trim().into(), b.trim().into()))
        }
        _ => Err(format!("expected RECORDED=RUN_ID, got '{s}'")),
    }
}

/// What a replay needs from the outside: the agent, the screen and time.
pub trait Session {
    fn send(&mut self, port: u16, req: &AgentRequest) -> Result<AgentResponse>;
    fn world(&mut self, port: u16) -> Result<World>;
    fn image(&mut self, port: u16, hwnd: isize, client_area: bool) -> Result<Image>;
    fn text(&mut self, port: u16, hwnd: isize, lang: Option<&str>) -> Result<OcrOutput>;
    fn now(&self) -> Duration;
    fn sleep(&mut self, time: Duration);
}

/// The running agent.
pub struct Live(Instant);

impl Live {
    pub fn new() -> Self {
        Self(Instant::now())
    }
}

fn shot(port: u16, hwnd: isize, client_area: bool) -> Shot {
    Shot {
        port,
        hwnd: Some(hwnd),
        run_id: None,
        process: None,
        title: None,
        client_area,
        max_width: None,
        method: CaptureMethod::Auto,
    }
}

/// The session of the running agent.
pub fn live() -> impl Session + Send {
    Live(Instant::now())
}

/// What a window shows, in full size.
fn window_image(port: u16, hwnd: isize, client_area: bool) -> Result<Image> {
    let frame = crate::frames::capture(&shot(port, hwnd, client_area), None)?;
    let _ = std::fs::remove_file(&frame.path);
    Ok(frame.image)
}

impl Session for Live {
    fn send(&mut self, port: u16, req: &AgentRequest) -> Result<AgentResponse> {
        crate::agent::send_request(port, req)
    }

    fn world(&mut self, port: u16) -> Result<World> {
        crate::recorder::look(port)
    }

    fn image(&mut self, port: u16, hwnd: isize, client_area: bool) -> Result<Image> {
        window_image(port, hwnd, client_area)
    }

    fn text(&mut self, port: u16, hwnd: isize, lang: Option<&str>) -> Result<OcrOutput> {
        crate::ocr::read(&shot(port, hwnd, true), lang)
    }

    fn now(&self) -> Duration {
        self.0.elapsed()
    }

    fn sleep(&mut self, time: Duration) {
        std::thread::sleep(time);
    }
}

/// A control in a `ui_tree` answer.
#[derive(Debug, Clone, Deserialize)]
struct Node {
    depth: u32,
    #[serde(flatten)]
    control: Control,
    center_x: i32,
    center_y: i32,
    enabled: bool,
}

/// The controls of a window that a name and type match, in the order in which
/// `ui_act` looks for them.
fn controls(
    s: &mut dyn Session,
    port: u16,
    hwnd: isize,
    name: Option<&str>,
    control_type: Option<&str>,
    exact: bool,
) -> Result<Vec<Node>, String> {
    let req = AgentRequest::UiTree {
        hwnd: Some(hwnd),
        process_name: None,
        title_contains: None,
        run_id: None,
        name: name.map(str::to_string),
        control_type: control_type.map(str::to_string),
        max_depth: 64,
        max_nodes: 200,
    };
    let data = match s.send(port, &req) {
        Ok(AgentResponse::Ok { data }) => data,
        Ok(AgentResponse::Error { message, .. }) => return Err(message),
        Err(e) => return Err(format!("{e:#}")),
    };
    let nodes: Vec<Node> = serde_json::from_value(data["nodes"].clone())
        .map_err(|e| format!("an answer vink cannot read: {e}"))?;
    Ok(nodes
        .into_iter()
        // The window itself is not one of its controls.
        .filter(|n| n.depth > 0)
        .filter(|n| !exact || name.is_none_or(|w| n.control.name.eq_ignore_ascii_case(w)))
        .collect())
}

/// Whether `now` is the recorded control. An automation id settles it;
/// without one, the names must match.
fn same_control(was: &Control, now: &Control) -> bool {
    was.control_type == now.control_type
        && if was.automation_id.is_empty() {
            was.name == now.name
        } else {
            was.automation_id == now.automation_id
        }
}

fn control_text(c: &Control) -> String {
    format!("the {} {:?}", c.control_type, c.name)
}

/// Looks once whether `on` holds for a window; `Err` says what is there.
fn look_for(
    s: &mut dyn Session,
    port: u16,
    hwnd: isize,
    on: &Expect,
    folder: &Path,
) -> Result<(), String> {
    let text = |e: anyhow::Error| format!("{e:#}");
    match on {
        Expect::Ui {
            name,
            control_type,
            exact,
        } => {
            let found = controls(
                s,
                port,
                hwnd,
                name.as_deref(),
                control_type.as_deref(),
                *exact,
            )?;
            match found.first() {
                Some(_) => Ok(()),
                None => Err("no such control".into()),
            }
        }
        Expect::Text { text: want, lang } => {
            let out = s.text(port, hwnd, lang.as_deref()).map_err(text)?;
            crate::ocr::missing(&out, want).map_or(Ok(()), |seen| Err(format!("the text {seen:?}")))
        }
        Expect::Image {
            file,
            client_area,
            threshold,
            max_ratio,
            masks,
        } => {
            let expected = imagediff::load_png(&folder.join(file)).map_err(text)?;
            let now = s.image(port, hwnd, *client_area).map_err(text)?;
            let opts = DiffOptions {
                threshold: *threshold,
                masks: masks.clone(),
            };
            let d = imagediff::diff(&expected, &now, &opts).map_err(text)?;
            if d.changed_ratio <= *max_ratio {
                Ok(())
            } else {
                Err(format!("{:.2}% of it different", d.changed_ratio * 100.0))
            }
        }
        Expect::Health { .. } => Ok(()),
    }
}

/// Whether run `id` is in the state `on` asks for; `Err` says how it is.
fn check_health(on: &Expect, id: Option<&str>, world: &World) -> Result<(), String> {
    let Expect::Health { state } = on else {
        return Ok(());
    };
    let Some(run) = id.and_then(|id| world.run(id)) else {
        return Err("no run that vink started".into());
    };
    let now = crate::health::classify_state(run.running, run.hung, run.crash.is_some());
    if now == state.name() {
        Ok(())
    } else {
        Err(format!("it is {now}"))
    }
}

/// Whether a check holds right now for the app it is recorded on.
pub fn holds_now(
    s: &mut dyn Session,
    port: u16,
    world: &World,
    target: &Target,
    check: &Check,
    recording: &Path,
) -> Result<Result<(), String>> {
    if matches!(check.on, Expect::Health { .. }) {
        let id = target.run.as_ref().map(|r| r.id.as_str());
        return Ok(check_health(&check.on, id, world));
    }
    let window = target
        .window
        .as_ref()
        .context("The app has no window to check")?;
    let folder = recording.parent().unwrap_or(Path::new(""));
    Ok(look_for(s, port, window.hwnd, &check.on, folder))
}

/// The points a pointer request acts on, and whether they are relative to the
/// client area. `None` for other requests.
fn points(req: &AgentRequest) -> Option<(bool, Vec<(i32, i32)>)> {
    use AgentRequest as R;
    Some(match req {
        R::MouseMove {
            x, y, client_area, ..
        }
        | R::Click {
            x, y, client_area, ..
        } => (*client_area, vec![(*x, *y)]),
        R::Drag {
            x1,
            y1,
            x2,
            y2,
            client_area,
            ..
        } => (*client_area, vec![(*x1, *y1), (*x2, *y2)]),
        R::Scroll {
            x, y, client_area, ..
        } => (*client_area, x.zip(*y).into_iter().collect()),
        _ => return None,
    })
}

/// `req` for the window it is now, and for nothing else.
fn aimed(req: &AgentRequest, w: &WindowInfo, frame: Option<String>) -> AgentRequest {
    let mut req = req.clone();
    if let AgentRequest::Gamepad { pid, .. } = &mut req {
        *pid = None;
    }
    if let Some(sel) = selector(&mut req) {
        *sel.run_id = w.run_id.clone();
        match sel.hwnd {
            Some(hwnd) => {
                *hwnd = Some(w.hwnd);
                *sel.process = None;
            }
            None => *sel.process = Some(w.process_name.clone()),
        }
        if let Some(title) = sel.title {
            *title = None;
        }
        if let Some(f) = sel.frame_id {
            *f = frame;
        }
    }
    req
}

/// The window title a request asks for.
fn asked_title(req: &AgentRequest) -> Option<String> {
    let mut req = req.clone();
    selector(&mut req)?.title?.clone()
}

/// The run id a request names.
fn named_run(req: &mut AgentRequest) -> Option<&mut Option<String>> {
    match req {
        AgentRequest::Stop { run_id, .. } | AgentRequest::Kill { run_id, .. } => Some(run_id),
        _ => selector(req).map(|s| s.run_id),
    }
}

/// Why a line without run and window cannot be sent as it is: it names a
/// run, pid, window or frame of another session, or two copies of the app are
/// open. An id of another session says nothing here: this one may have given
/// the same id to another app.
fn old_line_miss(req: &AgentRequest, world: &World) -> Option<Miss> {
    use AgentRequest as R;
    let handle = |what: &str| {
        Some(Miss::new(
            Kind::Unlinked,
            "a step that says which app it is for",
            format!("only {what} of the recorded session"),
        ))
    };
    let copies = |process: Option<&str>, title: Option<&str>| {
        let fits: Vec<&WindowInfo> = world
            .windows
            .iter()
            .filter(|w| {
                is_usable(w)
                    && process.is_none_or(|p| process_name_matches(&w.process_name, p))
                    && title.is_none_or(|t| title_has(&w.title, t))
            })
            .collect();
        let pids: BTreeSet<u32> = fits.iter().map(|w| w.pid).collect();
        (pids.len() > 1).then(|| {
            let named = [process, title].into_iter().flatten().collect::<Vec<_>>();
            Miss::new(
                Kind::AmbiguousWindow,
                format!("one copy of {}", named.join(" / ")),
                format!("{} copies with windows: pids {pids:?}", pids.len()),
            )
        })
    };
    if named_run(&mut req.clone()).is_some_and(|r| r.is_some()) {
        return handle("a run id");
    }
    match req {
        R::Kill { pid: Some(_), .. } | R::Gamepad { pid: Some(_), .. } => handle("a pid"),
        R::Kill { process_name, .. } => copies(process_name.as_deref(), None),
        R::Stop {
            label: Some(label), ..
        } => {
            let n = world
                .runs
                .iter()
                .filter(|r| r.running && r.label.as_ref() == Some(label))
                .count();
            (n > 1).then(|| {
                Miss::new(
                    Kind::AmbiguousRun,
                    format!("one running copy of {label}"),
                    format!("{n} of them"),
                )
            })
        }
        R::KeyUp { .. } => None,
        _ => {
            let mut req = req.clone();
            let sel = selector(&mut req)?;
            if sel.hwnd.as_ref().is_some_and(|h| h.is_some()) {
                return handle("a window handle");
            }
            if sel.frame_id.is_some_and(|f| f.is_some()) {
                return handle("a screenshot");
            }
            let title = sel.title.and_then(|t| t.clone());
            if sel.process.is_none() && title.is_none() {
                return None;
            }
            copies(sel.process.as_deref(), title.as_deref())
        }
    }
}

/// How long the recording paused before `rec`.
pub fn gap_ms(previous: Option<&Recorded>, rec: &Recorded) -> u64 {
    let end = previous.map_or(0, |p| p.t_ms + p.took_ms.unwrap_or(0));
    rec.t_ms.saturating_sub(end)
}

/// What a recording cannot guarantee, for the result.
fn limits(recorded: &[Recorded], allow_unlinked: bool) -> Vec<String> {
    let mut out = Vec::new();
    let old = recorded.iter().filter(|r| r.v.is_none()).count();
    if old > 0 {
        out.push(format!(
            "{old} of {} steps were recorded by an older vink, without the run and window they were for. They are sent at their recorded times to the process name, title or coordinates they name: a slower load, a moved window or another result goes unnoticed, and the step may reach the wrong window. Record it again to wait on conditions and to tell copies of an app apart.",
            recorded.len()
        ));
    }
    let hidden = recorded
        .iter()
        .filter(|r| r.blocked == Some(Blocked::HiddenText))
        .count();
    if hidden > 0 {
        out.push(format!(
            "{hidden} steps stand for text that the person left out of the recording. The replay stops at each one unless you pass --keep-going."
        ));
    }
    let notes = || recorded.iter().filter_map(|r| r.note.as_ref());
    for note in notes() {
        match note {
            Note::Paused { .. } => out.push(format!(
                "{}: what the person did then is not in it.",
                note.describe()
            )),
            Note::Ended { why, .. } if *why != EndedBy::Person => {
                out.push(format!("{}.", note.describe()));
            }
            _ => {}
        }
    }
    if notes().any(|n| *n == Note::Started) && !notes().any(|n| matches!(n, Note::Ended { .. })) {
        out.push(
            "The recording has no end: the view closed without writing it, or is still recording."
                .into(),
        );
    }
    let unlinked = recorded
        .iter()
        .filter(|r| r.unlinked.is_some() && r.blocked.is_none())
        .count();
    if unlinked > 0 {
        out.push(format!(
            "{unlinked} steps could not be tied to an app when they were recorded: {}",
            if allow_unlinked {
                "with --allow-unlinked they go to whatever is there."
            } else {
                "the replay stops at the first one (see --allow-unlinked)."
            }
        ));
    }
    out
}

/// What to try for a deviation.
pub fn hint(kind: Kind) -> Option<&'static str> {
    Some(match kind {
        Kind::AmbiguousRun => {
            "Say which run it is with --link RECORDED=RUN_ID (see `vink runs`), or give each copy its own --instance."
        }
        Kind::MissingRun => {
            "Start the app the way it was when the recording began, record its launch too, or name a run with --link RECORDED=RUN_ID."
        }
        Kind::MissingWindow => {
            "If it only takes longer, raise --timeout-ms. If its title changes every time, pass --any-title."
        }
        Kind::AmbiguousWindow => {
            "Leave only one copy open, or start the app with `vink run` or `vink launch` so that vink can tell copies apart."
        }
        Kind::OtherSize => {
            "Give the window its recorded size, or accept the difference with --size-tolerance."
        }
        Kind::Unlinked => {
            "Record the step with --profile, --run or --process, or send it as recorded with --allow-unlinked. If it names a run id, say which run that is now with --link RECORDED=RUN_ID."
        }
        Kind::Condition => "If it only takes longer, raise --timeout-ms.",
        Kind::HiddenText => {
            "Record it again with the text shown, or write it yourself in this line of the recording: fill in `text` and remove `blocked` and `unlinked`. --keep-going goes on without it."
        }
        Kind::Gesture => {
            "Replace this line with the requests that do the same, or record another way to do it. --keep-going goes on without it."
        }
        _ => return None,
    })
}

/// A step that went as recorded.
#[derive(Default)]
pub struct Done {
    pub sent: bool,
    pub result: Value,
    pub run_id: Option<String>,
    pub hwnd: Option<isize>,
    pub note: Option<String>,
}

impl Done {
    fn skipped(note: impl Into<String>) -> Self {
        Self {
            note: Some(note.into()),
            ..Self::default()
        }
    }
}

/// Where in its window a step uses the mouse.
struct At {
    client_area: bool,
    points: Vec<(i32, i32)>,
    /// The center of a control: it is found whatever the window's size, and
    /// clicked on the screen even in an app with its own input.
    control: bool,
}

/// Does the steps of a recording, one at a time. `vink replay` runs them in a
/// row; `vink shadow` has one of these for each of its two copies.
pub struct Replayer<'a> {
    s: &'a mut dyn Session,
    recorded: &'a [Recorded],
    opts: &'a ReplayOptions,
    /// Where the recording's images are.
    folder: PathBuf,
    /// By recorded agent instance.
    links: HashMap<u16, Links>,
    /// How to let go of what is held: keys by name, and a gamepad.
    held: BTreeMap<String, (u16, AgentRequest)>,
    /// The last point used in each window, for a scroll without one.
    last_point: HashMap<isize, (bool, (i32, i32))>,
    /// When its last step ended. Recorded pauses count from here, also when
    /// something else took place since.
    last_end: Duration,
    /// Waits look once and do not wait.
    looking: bool,
}

pub type Step<T> = Result<T, Miss>;

impl<'a> Replayer<'a> {
    /// `folder` has the images of the recording.
    pub fn new(
        s: &'a mut dyn Session,
        recorded: &'a [Recorded],
        folder: &Path,
        opts: &'a ReplayOptions,
    ) -> Self {
        let last_end = s.now();
        Self {
            s,
            recorded,
            opts,
            folder: folder.to_path_buf(),
            links: HashMap::new(),
            held: BTreeMap::new(),
            last_point: HashMap::new(),
            last_end,
            looking: false,
        }
    }

    /// Makes the recorded run stand for run `now`, whatever its name.
    pub fn bind(&mut self, port: u16, recorded: &RunRef, now: &str) {
        self.links(port).launched(recorded, now);
    }

    /// What it holds down now: keys by name, and gamepads.
    pub fn holds(&self) -> Vec<String> {
        self.held.keys().cloned().collect()
    }

    /// Does one step of a recording that says what it was for, `gap` ms after
    /// the one before it.
    pub fn step(&mut self, rec: &Recorded, gap: u64) -> Step<Done> {
        let outcome = self.linked(rec, gap);
        self.last_end = self.s.now();
        outcome
    }

    /// Looks once whether a step can go ahead: its checks hold, and its window
    /// and control are there. It sends no input, but may bring the window to
    /// the front, as the step itself does.
    pub fn ready(&mut self, rec: &Recorded) -> Step<()> {
        self.looking = true;
        let outcome = self.look_ahead(rec);
        self.looking = false;
        outcome
    }

    fn look_ahead(&mut self, rec: &Recorded) -> Step<()> {
        use AgentRequest as R;
        let Some(target) = &rec.target else {
            return Ok(());
        };
        let port = self.port(rec);
        for check in &rec.wait {
            self.check(port, target, check)?;
        }
        match &rec.req {
            R::Ping => Ok(()),
            R::WaitWindow { .. } => self.wait_window(port, rec).map(drop),
            _ if target.window.is_none() => self.run_of(port, target).map(drop),
            req => {
                let title = asked_title(req);
                let (w, _) = self.place(port, target, title.as_deref(), Duration::ZERO, None)?;
                if matches!(req, R::WaitVisual { .. }) {
                    return Ok(());
                }
                self.aim(port, rec, target, &w).map(drop)
            }
        }
    }

    /// The longest that anything `rec` needs may take.
    pub fn longest_wait(&self, rec: &Recorded) -> Duration {
        let own = match &rec.req {
            AgentRequest::WaitWindow { timeout_ms, .. } => Some(*timeout_ms),
            _ => None,
        };
        let checks = rec.wait.iter().map(|c| c.timeout_ms);
        checks
            .chain([own])
            .map(|ms| self.timeout(ms))
            .max()
            .unwrap_or_default()
    }

    fn links(&mut self, port: u16) -> &mut Links {
        let (recorded, opts) = (self.recorded, self.opts);
        self.links
            .entry(port)
            .or_insert_with(|| Links::new(recorded, &opts.links, opts.any_title))
    }

    fn port(&self, rec: &Recorded) -> u16 {
        self.opts.port.unwrap_or(rec.port)
    }

    /// `recorded`: the timeout in the recording, if it has one.
    fn timeout(&self, recorded: Option<u64>) -> Duration {
        if self.looking {
            return Duration::ZERO;
        }
        let ms = self.opts.timeout_ms.or(recorded);
        Duration::from_millis(ms.unwrap_or(DEFAULT_TIMEOUT_MS))
    }

    fn world(&mut self, port: u16) -> Step<World> {
        self.s
            .world(port)
            .map_err(|e| Miss::new(Kind::NoAgent, "the agent to answer", format!("{e:#}")))
    }

    fn send(&mut self, port: u16, req: &AgentRequest) -> Step<Value> {
        let failed = |kind, found| Miss::new(kind, format!("{} to work", op_name(req)), found);
        match self.s.send(port, req) {
            Ok(AgentResponse::Ok { data }) => Ok(data),
            Ok(AgentResponse::Error { message, code, .. }) => {
                let kind = match code.as_deref() {
                    Some("person_in_control" | "control_changed") => Kind::OtherControl,
                    _ => Kind::Failed,
                };
                Err(failed(kind, message))
            }
            Err(e) => Err(failed(Kind::Failed, format!("{e:#}"))),
        }
    }

    /// Probes until the answer is yes, waiting does not help, or the time is
    /// over.
    fn until<T>(
        &mut self,
        timeout: Duration,
        every: Duration,
        probe: &mut dyn FnMut(&mut Self) -> Found<T>,
    ) -> Step<T> {
        let end = self.s.now() + timeout;
        loop {
            let miss = match probe(self) {
                Found::Yes(v) => return Ok(v),
                Found::Stop(m) => return Err(m),
                Found::Wait(m) => m,
            };
            let left = end.saturating_sub(self.s.now());
            if left.is_zero() {
                return Err(miss);
            }
            self.s.sleep(every.min(left));
        }
    }

    /// The window a step is for now, waiting for it. With `at`, also until it
    /// has its recorded size and no other copy covers the points.
    fn place(
        &mut self,
        port: u16,
        target: &Target,
        title: Option<&str>,
        timeout: Duration,
        at: Option<&At>,
    ) -> Step<(WindowInfo, World)> {
        self.until(timeout, POLL, &mut |r| {
            let world = match r.world(port) {
                Ok(w) => w,
                Err(m) => return Found::Stop(m),
            };
            let w = match r.links(port).window(target, title, &world) {
                Found::Yes(w) => w,
                Found::Wait(m) => return Found::Wait(m),
                Found::Stop(m) => return Found::Stop(m),
            };
            let Some(at) = at else {
                return Found::Yes((w, world));
            };
            let Some(miss) = r.point_miss(target, &w, at, &world) else {
                return Found::Yes((w, world));
            };
            // It may be minimized, or behind the other copy.
            let front = AgentRequest::Focus {
                hwnd: Some(w.hwnd),
                process_name: None,
                title_contains: None,
                run_id: w.run_id.clone(),
            };
            if r.send(port, &front).is_err() {
                return Found::Wait(miss);
            }
            let world = match r.world(port) {
                Ok(w) => w,
                Err(m) => return Found::Stop(m),
            };
            let Some(w) = world.window(w.hwnd).cloned() else {
                return Found::Wait(miss);
            };
            match r.point_miss(target, &w, at, &world) {
                None => Found::Yes((w, world)),
                Some(m) => Found::Wait(m),
            }
        })
    }

    /// Why the points of a step would not land where they did.
    fn point_miss(&self, target: &Target, w: &WindowInfo, at: &At, world: &World) -> Option<Miss> {
        let recorded = target.window.as_ref()?;
        if !at.control {
            let miss = size_miss(recorded, w, at.client_area, self.opts.size_tolerance);
            if miss.is_some() {
                return miss;
            }
            let run = w.run_id.as_deref().and_then(|id| world.run(id));
            if run.is_some_and(|r| r.own_input.iter().any(|o| o.pid == w.pid)) {
                // Its input does not go through the screen.
                return None;
            }
        }
        at.points.iter().find_map(|&p| {
            let other = covered_by(w, on_screen(w, at.client_area, p), world)?;
            Some(Miss::new(
                Kind::Covered,
                format!("{} at ({}, {}) of the window", recorded.process, p.0, p.1),
                format!(
                    "'{}' ({}, pid {}) there",
                    other.title, other.process_name, other.pid
                ),
            ))
        })
    }

    /// Waits until a recorded check holds.
    fn check(&mut self, port: u16, target: &Target, check: &Check) -> Step<()> {
        let timeout = self.timeout(check.timeout_ms);
        let folder = self.folder.clone();
        let miss = |found| Miss::new(Kind::Condition, check.on.describe(), found);
        let every = match check.on {
            Expect::Text { .. } | Expect::Image { .. } => POLL_SCREEN,
            _ => POLL,
        };
        self.until(timeout, every, &mut |r| {
            let world = match r.world(port) {
                Ok(w) => w,
                Err(m) => return Found::Stop(m),
            };
            if let (Expect::Health { .. }, Some(run)) = (&check.on, &target.run) {
                return match r.links(port).run(run, &world) {
                    Found::Yes(id) => match check_health(&check.on, Some(&id), &world) {
                        Ok(()) => Found::Yes(()),
                        Err(found) => Found::Wait(miss(found)),
                    },
                    Found::Wait(m) => Found::Wait(m),
                    Found::Stop(m) => Found::Stop(m),
                };
            }
            let w = match r.links(port).window(target, None, &world) {
                Found::Yes(w) => w,
                Found::Wait(m) => return Found::Wait(m),
                Found::Stop(m) => return Found::Stop(m),
            };
            let held = check_health(&check.on, None, &world)
                .and_then(|()| look_for(r.s, port, w.hwnd, &check.on, &folder));
            match held {
                Ok(()) => Found::Yes(()),
                Err(found) => Found::Wait(miss(found)),
            }
        })
    }

    /// Waits until the control a UI Automation action used is there, enabled,
    /// and the first that matches. Returns its center in the client area.
    fn control(
        &mut self,
        port: u16,
        target: &Target,
        req: &AgentRequest,
        was: Option<&Control>,
    ) -> Step<(i32, i32)> {
        let AgentRequest::UiAct {
            name,
            control_type,
            exact,
            ..
        } = req
        else {
            return Ok((0, 0));
        };
        let expected = match was {
            Some(c) => control_text(c),
            None => Expect::Ui {
                name: name.clone(),
                control_type: control_type.clone(),
                exact: *exact,
            }
            .describe(),
        };
        let miss = |found: String| Found::Wait(Miss::new(Kind::Condition, &expected, found));
        let title = asked_title(req);
        let timeout = self.timeout(None);
        self.until(timeout, POLL, &mut |r| {
            let w = match r.place(port, target, title.as_deref(), Duration::ZERO, None) {
                Ok((w, _)) => w,
                Err(m) => return waitable(m),
            };
            let found = controls(
                r.s,
                port,
                w.hwnd,
                name.as_deref(),
                control_type.as_deref(),
                *exact,
            );
            match found.as_deref() {
                Err(e) => miss(e.clone()),
                Ok([]) => miss("no such control".into()),
                Ok([first, ..]) if was.is_some_and(|c| !same_control(c, &first.control)) => {
                    miss(control_text(&first.control))
                }
                Ok([first, ..]) if !first.enabled => miss("it is disabled".into()),
                Ok([first, ..]) => Found::Yes((first.center_x, first.center_y)),
            }
        })
    }

    /// Whether recorded pauses count: when they are asked for, and while
    /// something is held down, as how long is then part of the input.
    fn keeps_pauses(&self) -> bool {
        self.opts.speed.is_some() || !self.held.is_empty()
    }

    /// Lets the app catch up before the next input: until the window stops
    /// changing, for at most as long as the recording paused.
    fn settle(&mut self, port: u16, w: &WindowInfo, gap: u64) {
        let longest = gap.min(ms(self.timeout(None)));
        if self.opts.settle_ms == 0 || longest < MIN_SETTLE_MS {
            return;
        }
        // An animation never settles: going on after the pause is as recorded.
        let _ = self.send(
            port,
            &AgentRequest::WaitVisual {
                hwnd: Some(w.hwnd),
                process_name: None,
                title_contains: None,
                run_id: w.run_id.clone(),
                condition: VisualCondition::Stable,
                quiet_ms: self.opts.settle_ms.min(longest),
                threshold: None,
                timeout_ms: longest,
            },
        );
    }

    /// Does one step of a recording that says what it was for.
    fn linked(&mut self, rec: &Recorded, gap: u64) -> Step<Done> {
        use AgentRequest as R;
        if let Some(note) = &rec.note {
            return Ok(Done::skipped(note.describe()));
        }
        let port = self.port(rec);
        let pauses = self.keeps_pauses();
        let speed = self.opts.speed.unwrap_or(1.0);
        if pauses && speed > 0.0 && gap > 0 {
            let pause = Duration::from_secs_f64(gap as f64 / 1000.0 / speed);
            let left = (self.last_end + pause).saturating_sub(self.s.now());
            if !left.is_zero() {
                self.s.sleep(left);
            }
        }
        if let Some(target) = &rec.target {
            for check in &rec.wait {
                self.check(port, target, check)?;
            }
        }
        if let Some(why) = rec.blocked {
            let (kind, expected) = match why {
                Blocked::HiddenText => (Kind::HiddenText, "the text to type"),
                Blocked::Gesture => (Kind::Gesture, "a step that vink can do"),
            };
            return Err(Miss::new(kind, expected, why.describe()));
        }
        if let Some(why) = &rec.unlinked {
            if !self.opts.allow_unlinked {
                return Err(Miss::new(
                    Kind::Unlinked,
                    "a step that says which app it is for",
                    why.as_str(),
                ));
            }
            return self.send(port, &rec.req).map(|result| Done {
                sent: true,
                result,
                note: Some(format!("Sent as recorded: {why}")),
                ..Done::default()
            });
        }
        match &rec.req {
            R::Ping => Ok(Done {
                result: json!({ "checks": rec.wait.len() }),
                ..Done::default()
            }),
            R::Launch { .. } => self.launch(port, rec),
            R::Stop { .. } | R::Kill { .. } => self.end(port, rec),
            R::Exec { .. } => {
                let data = self.send(port, &rec.req)?;
                compare(
                    "exit code",
                    rec.seen.exit_code,
                    data["exit_code"].as_i64(),
                    &data,
                )?;
                Ok(Done {
                    sent: true,
                    result: data,
                    ..Done::default()
                })
            }
            R::WaitWindow { .. } => self.wait_window(port, rec),
            _ => match &rec.target {
                Some(target) => self
                    .act(port, rec, target, if pauses { 0 } else { gap })
                    .map_err(|miss| self.cause(port, target, miss)),
                // For no window: the clipboard, the screen, letting go of keys.
                None => {
                    let mut req = rec.req.clone();
                    let names_one = selector(&mut req).is_some_and(|s| !s.is_empty());
                    if names_one {
                        return Err(Miss::new(
                            Kind::Unlinked,
                            "a step that says which app it is for",
                            "a line without `target`",
                        ));
                    }
                    let data = self.send(port, &req)?;
                    self.note_held(port, &req);
                    compare("met", rec.seen.met, data["met"].as_bool(), &data)?;
                    Ok(Done {
                        sent: true,
                        result: data,
                        ..Done::default()
                    })
                }
            },
        }
    }

    /// `miss`, or that the app ended, when a request failed because of that.
    fn cause(&mut self, port: u16, target: &Target, miss: Miss) -> Miss {
        if miss.kind != Kind::Failed {
            return miss;
        }
        let end = self.s.now() + ENDING;
        loop {
            let world = match self.world(port) {
                Ok(world) => world,
                // It is why the request failed.
                Err(gone) => return gone,
            };
            let links = self.links(port);
            if let Some(ended) = links.ended(target, &world) {
                return ended;
            }
            if links.is_open(target, &world) || self.s.now() >= end {
                return miss;
            }
            self.s.sleep(POLL);
        }
    }

    fn launch(&mut self, port: u16, rec: &Recorded) -> Step<Done> {
        let mut req = rec.req.clone();
        if let AgentRequest::Launch {
            timeout_ms,
            wait_process: Some(_),
            ..
        } = &mut req
        {
            // It may take longer to load than it did.
            *timeout_ms = (*timeout_ms).max(ms(self.timeout(None)));
        }
        let data = self.send(port, &req)?;
        let run_id = data["run_id"].as_str().map(str::to_string);
        if let (Some(was), Some(now)) = (&rec.started, &run_id) {
            self.links(port).launched(was, now);
        }
        Ok(Done {
            sent: true,
            result: data,
            run_id,
            ..Done::default()
        })
    }

    /// Stops or kills what the recorded request ended, and nothing else.
    fn end(&mut self, port: u16, rec: &Recorded) -> Step<Done> {
        use AgentRequest as R;
        if rec.ended.is_empty() {
            return Ok(Done::skipped(
                "Not sent: there was nothing to stop when it was recorded",
            ));
        }
        let world = self.world(port)?;
        let mut requests = Vec::new();
        let mut absent = Vec::new();
        let mut done: Vec<&Ended> = Vec::new();
        for e in &rec.ended {
            if done.contains(&e) {
                continue;
            }
            done.push(e);
            let run = match &e.run {
                None => None,
                Some(was) => match self.links(port).run(was, &world) {
                    Found::Yes(id) => Some(id),
                    Found::Stop(m) => return Err(m),
                    Found::Wait(_) => {
                        absent.push(was.name().to_string());
                        continue;
                    }
                },
            };
            let Some(process) = &e.process else {
                let Some(id) = run else { continue };
                if !world.run(&id).is_some_and(|r| r.running) {
                    absent.push(id);
                    continue;
                }
                requests.push(match &rec.req {
                    R::Stop { grace_ms, .. } => R::Stop {
                        run_id: Some(id),
                        label: None,
                        grace_ms: *grace_ms,
                    },
                    _ => R::Kill {
                        pid: None,
                        process_name: None,
                        run_id: Some(id),
                    },
                });
                continue;
            };
            let pids = self.pids(port, run.as_deref(), process, &world)?;
            let count = rec.ended.iter().filter(|o| *o == e).count();
            let by_name = matches!(
                rec.req,
                R::Kill {
                    process_name: Some(_),
                    ..
                }
            );
            // By name, all of them in the run; elsewhere, only as many as then.
            if pids.len() > count && !(by_name && run.is_some()) {
                return Err(Miss::new(
                    Kind::AmbiguousRun,
                    format!("{count} process(es) named {process}"),
                    format!("{}: pids {pids:?}", pids.len()),
                ));
            }
            if pids.is_empty() {
                absent.push(process.clone());
            }
            requests.extend(pids.into_iter().map(|pid| R::Kill {
                pid: Some(pid),
                process_name: None,
                run_id: None,
            }));
        }
        let mut results = Vec::new();
        for req in &requests {
            results.push(self.send(port, req)?);
        }
        Ok(Done {
            sent: !requests.is_empty(),
            result: json!(results),
            note: (!absent.is_empty())
                .then(|| format!("Nothing to stop for {}: not running", absent.join(", "))),
            ..Done::default()
        })
    }

    /// The running processes named `process`: of `run`, or of no run.
    fn pids(
        &mut self,
        port: u16,
        run: Option<&str>,
        process: &str,
        world: &World,
    ) -> Step<Vec<u32>> {
        let of_runs = |id: Option<&str>| -> Vec<u32> {
            let runs = world.runs.iter();
            runs.filter(|r| id.is_none_or(|id| r.run_id == id))
                .flat_map(|r| &r.processes)
                .filter(|p| p.running && process_name_matches(&p.name, process))
                .map(|p| p.pid)
                .collect()
        };
        if run.is_some() {
            return Ok(of_runs(run));
        }
        let data = self.send(
            port,
            &AgentRequest::ProcessStatus {
                pid: None,
                process_name: Some(process.into()),
            },
        )?;
        let owned = of_runs(None);
        let pids = data["pids"].as_array().into_iter().flatten();
        Ok(pids
            .filter_map(Value::as_u64)
            .map(|p| p as u32)
            .filter(|p| !owned.contains(p))
            .collect())
    }

    fn wait_window(&mut self, port: u16, rec: &Recorded) -> Step<Done> {
        let AgentRequest::WaitWindow {
            process_name,
            title_contains,
            gone,
            timeout_ms,
            ..
        } = &rec.req
        else {
            return Ok(Done::default());
        };
        let timeout = self.timeout(Some(*timeout_ms));
        let title = title_contains.as_deref();
        let target = rec.target.clone().unwrap_or_default();
        if !gone {
            let (w, _) = self.place(port, &target, title, timeout, None)?;
            return Ok(Done {
                run_id: w.run_id.clone(),
                hwnd: Some(w.hwnd),
                result: json!({ "found": true, "window": w }),
                ..Done::default()
            });
        }
        let process = process_name.as_deref();
        self.until(timeout, POLL, &mut |r| {
            let world = match r.world(port) {
                Ok(w) => w,
                Err(m) => return Found::Stop(m),
            };
            let run = match &target.run {
                None => None,
                Some(was) => match r.links(port).run(was, &world) {
                    Found::Yes(id) => Some(id),
                    Found::Stop(m) => return Found::Stop(m),
                    // The app is not running at all.
                    Found::Wait(_) => return Found::Yes(()),
                },
            };
            let links = r.links(port);
            if links.still_open(&target, process, title, run.as_deref(), &world) {
                Found::Wait(Miss::new(
                    Kind::Condition,
                    "the window to be gone",
                    "it is still open",
                ))
            } else {
                Found::Yes(())
            }
        })?;
        Ok(Done {
            result: json!({ "gone": true }),
            ..Done::default()
        })
    }

    /// Input, focus and visual waits for the linked window.
    fn act(&mut self, port: u16, rec: &Recorded, target: &Target, gap: u64) -> Step<Done> {
        use AgentRequest as R;
        if target.window.is_none() {
            return self.act_on_run(port, rec, target);
        }
        let title = asked_title(&rec.req);
        let title = title.as_deref();
        let timeout = self.timeout(None);
        let (w, _) = self.place(port, target, title, timeout, None)?;

        let mut req = rec.req.clone();
        if let R::WaitVisual { timeout_ms, .. } = &mut req {
            *timeout_ms = ms(self.timeout(Some(*timeout_ms)));
            let data = self.send(port, &aimed(&req, &w, None))?;
            compare("met", rec.seen.met, data["met"].as_bool(), &data)?;
            return Ok(Done {
                sent: true,
                result: data,
                run_id: w.run_id,
                hwnd: Some(w.hwnd),
                note: None,
            });
        }
        if !matches!(req, R::KeyUp { .. } | R::Focus { .. }) {
            self.settle(port, &w, gap);
        }
        let (req, w, world) = self.aim(port, rec, target, &w)?;

        // Keys go to the largest window of the run. When that is another one,
        // a frame says which.
        let mut probe = req.clone();
        let takes_frame =
            selector(&mut probe).is_some_and(|s| s.hwnd.is_none() && s.frame_id.is_some());
        let largest = world.select(None, Some(&w.process_name), None, w.run_id.as_deref());
        let frame = if takes_frame && largest.is_none_or(|l| l.hwnd != w.hwnd) {
            Some(self.frame_of(port, &w)?)
        } else {
            None
        };
        let sent = aimed(&req, &w, frame);
        let data = self.send(port, &sent)?;
        self.note_held(port, &sent);
        if let Some((client, p)) = points(&req)
            && let Some(&last) = p.last()
        {
            self.last_point.insert(w.hwnd, (client, last));
        }
        Ok(Done {
            sent: true,
            result: data,
            run_id: w.run_id,
            hwnd: Some(w.hwnd),
            note: None,
        })
    }

    /// Waits until the points and the control of a step are within reach in
    /// its window, `w`. Returns the request with its points filled in.
    fn aim(
        &mut self,
        port: u16,
        rec: &Recorded,
        target: &Target,
        w: &WindowInfo,
    ) -> Step<(AgentRequest, WindowInfo, World)> {
        use AgentRequest as R;
        let mut req = rec.req.clone();
        let title = asked_title(&req);
        let timeout = self.timeout(None);
        if let R::Scroll {
            x, y, client_area, ..
        } = &mut req
            && x.zip(*y).is_none()
        {
            // It scrolled what was under the cursor, wherever that was.
            let middle = (true, (w.client_width / 2, w.client_height / 2));
            let (client, at) = *self.last_point.get(&w.hwnd).unwrap_or(&middle);
            (*x, *y, *client_area) = (Some(at.0), Some(at.1), client);
        }
        let at = match &req {
            R::UiAct { action, .. } => {
                let center = self.control(port, target, &req, rec.seen.control.as_ref())?;
                // These may click the control with the mouse.
                matches!(action, UiAction::Click | UiAction::Invoke).then(|| At {
                    client_area: true,
                    points: vec![center],
                    control: true,
                })
            }
            _ => points(&req).map(|(client_area, points)| At {
                client_area,
                points,
                control: false,
            }),
        };
        let (w, world) = self.place(port, target, title.as_deref(), timeout, at.as_ref())?;
        Ok((req, w, world))
    }

    /// The run a step without a window is for now, waiting for it.
    fn run_of(&mut self, port: u16, target: &Target) -> Step<String> {
        let Some(run) = &target.run else {
            return Err(Miss::new(
                Kind::Unlinked,
                "a window",
                "the recording has none for this step",
            ));
        };
        let timeout = self.timeout(None);
        self.until(timeout, POLL, &mut |r| match r.world(port) {
            Ok(world) => r.links(port).run(run, &world),
            Err(m) => Found::Stop(m),
        })
    }

    /// A step for an app that had no window: a gamepad, or letting go of keys.
    fn act_on_run(&mut self, port: u16, rec: &Recorded, target: &Target) -> Step<Done> {
        use AgentRequest as R;
        if !matches!(rec.req, R::Gamepad { .. } | R::KeyUp { .. }) {
            return Err(Miss::new(
                Kind::Unlinked,
                "a window",
                "the recording has none for this step",
            ));
        }
        let id = self.run_of(port, target)?;
        let mut req = rec.req.clone();
        if let R::Gamepad { pid, hwnd, .. } = &mut req {
            (*pid, *hwnd) = (None, None);
        }
        if let Some(sel) = selector(&mut req) {
            *sel.run_id = Some(id.clone());
        }
        let data = self.send(port, &req)?;
        self.note_held(port, &req);
        Ok(Done {
            sent: true,
            result: data,
            run_id: Some(id),
            ..Done::default()
        })
    }

    /// A frame of `w`, for requests that can only name a window that way.
    fn frame_of(&mut self, port: u16, w: &WindowInfo) -> Step<String> {
        let data = self.send(
            port,
            &AgentRequest::Screenshot {
                hwnd: Some(w.hwnd),
                process_name: None,
                title_contains: None,
                run_id: w.run_id.clone(),
                client_area: true,
                // Only the id is used.
                max_width: Some(64),
                method: CaptureMethod::Auto,
                format: ImageFormat::Png,
                quality: None,
                since_frame: None,
                transient: false,
            },
        )?;
        crate::frames::frame_id(&data).ok_or_else(|| {
            Miss::new(
                Kind::Failed,
                "a frame of the window",
                "an answer without one",
            )
        })
    }

    /// Remembers how to let go of what `req` holds down.
    fn note_held(&mut self, port: u16, req: &AgentRequest) {
        use AgentRequest as R;
        match req {
            R::KeyDown {
                keys,
                focus_process,
                run_id,
                ..
            } => {
                for key in keys {
                    let release = R::KeyUp {
                        keys: vec![key.clone()],
                        focus_process: focus_process.clone(),
                        run_id: run_id.clone(),
                    };
                    self.held.insert(key.to_lowercase(), (port, release));
                }
            }
            R::KeyUp { keys, .. } if keys.is_empty() => {
                self.held.retain(|_, (_, r)| !matches!(r, R::KeyUp { .. }));
            }
            R::KeyUp { keys, .. } => {
                for key in keys {
                    self.held.remove(&key.to_lowercase());
                }
            }
            R::Gamepad { slot, hold, .. } => {
                let name = format!("gamepad {slot}");
                if *hold {
                    let mut release = req.clone();
                    if let R::Gamepad {
                        steps, hold, reset, ..
                    } = &mut release
                    {
                        steps.clear();
                        (*hold, *reset) = (false, true);
                    }
                    self.held.insert(name, (port, release));
                } else {
                    self.held.remove(&name);
                }
            }
            _ => {}
        }
    }

    /// Lets go of everything it holds down. Returns what went up, and why the
    /// rest could not be let go.
    pub fn let_go(&mut self) -> (Vec<String>, Vec<String>) {
        let (mut released, mut failed) = (Vec::new(), Vec::new());
        for (name, (port, release)) in std::mem::take(&mut self.held) {
            match self.send(port, &release) {
                Ok(_) => released.push(name),
                Err(miss) => failed.push(format!("{name}: {}", miss.found)),
            }
        }
        (released, failed)
    }

    /// What was held went with the app that it was held in.
    pub fn forget_held(&mut self) {
        self.held.clear();
    }

    /// Sends a line of an older vink at its recorded time.
    fn unlinked_line(&mut self, rec: &Recorded, started: Duration) -> Step<Done> {
        if !is_recordable(&rec.req) {
            return Ok(Done::skipped("Not sent: it changes nothing"));
        }
        let speed = self.opts.speed.unwrap_or(1.0);
        if speed > 0.0 {
            let at = started + Duration::from_secs_f64(rec.t_ms as f64 / 1000.0 / speed);
            let wait = at.saturating_sub(self.s.now());
            if !wait.is_zero() {
                self.s.sleep(wait);
            }
        }
        let port = self.port(rec);
        let mut req = rec.req.clone();
        let given = named_run(&mut req).and_then(|named| {
            let was = named.as_deref()?;
            let (_, now) = self.opts.links.iter().find(|(id, _)| id == was)?;
            // The rest of the line is still to be checked.
            *named = None;
            Some(now.clone())
        });
        if given.is_some() || !self.opts.allow_unlinked {
            let world = self.world(port)?;
            if let Some(id) = &given
                && !world.run(id).is_some_and(|r| r.running)
            {
                return Err(Miss::new(
                    Kind::MissingRun,
                    format!("run {id}, given with --link, to be running"),
                    "no such running run",
                ));
            }
            // Within a given run, other copies do not matter.
            let miss = old_line_miss(&req, &world).filter(|m| {
                !self.opts.allow_unlinked && (given.is_none() || m.kind == Kind::Unlinked)
            });
            if let Some(miss) = miss {
                return Err(miss);
            }
        }
        if let Some(named) = named_run(&mut req)
            && given.is_some()
        {
            named.clone_from(&given);
        }
        let data = self.send(port, &req)?;
        self.note_held(port, &req);
        Ok(Done {
            sent: true,
            result: data,
            run_id: given,
            ..Done::default()
        })
    }
}

/// A miss of an inner look that a longer wait may settle.
fn waitable<T>(m: Miss) -> Found<T> {
    match m.kind {
        Kind::MissingRun
        | Kind::MissingWindow
        | Kind::AmbiguousWindow
        | Kind::NotResponding
        | Kind::OtherSize
        | Kind::Covered => Found::Wait(m),
        _ => Found::Stop(m),
    }
}

/// Fails when the recording has a value and this one is different.
fn compare<T: PartialEq + std::fmt::Debug>(
    what: &str,
    was: Option<T>,
    now: Option<T>,
    data: &Value,
) -> Step<()> {
    match was {
        Some(was) if now.as_ref() != Some(&was) => {
            let mut found = match now {
                Some(now) => format!("{what} {now:?}"),
                None => format!("no {what}"),
            };
            for detail in ["note", "stderr"] {
                if let Some(text) = data[detail].as_str().filter(|t| !t.trim().is_empty()) {
                    let text: String = text.trim().chars().take(300).collect();
                    found.push_str(&format!(" ({text})"));
                }
            }
            Err(Miss::new(
                Kind::OtherResult,
                format!("{what} {was:?}"),
                found,
            ))
        }
        _ => Ok(()),
    }
}

fn ms(d: Duration) -> u64 {
    d.as_millis() as u64
}

/// Does the steps of `recorded`, found in `folder`, with `s`.
pub fn run(
    s: &mut dyn Session,
    recorded: &[Recorded],
    folder: &Path,
    opts: &ReplayOptions,
) -> Result<Value> {
    let mut r = Replayer::new(s, recorded, folder, opts);
    let started = r.s.now();
    let mut steps = Vec::new();
    let mut first: Option<Value> = None;
    let (mut failed, mut sent) = (0, 0);
    for (i, rec) in recorded.iter().enumerate() {
        let began = r.s.now();
        let previous = i.checked_sub(1).map(|p| &recorded[p]);
        let outcome = if rec.v.is_some() {
            r.step(rec, gap_ms(previous, rec))
        } else {
            r.unlinked_line(rec, started)
        };
        r.last_end = r.s.now();
        let mut step = json!({
            "step": i + 1,
            "op": rec.op(),
            "ok": outcome.is_ok(),
            "recorded_ms": rec.t_ms,
            "at_ms": ms(began - started),
            "took_ms": ms(r.s.now() - began),
        });
        match outcome {
            Ok(done) => {
                sent += usize::from(done.sent);
                step["sent"] = done.sent.into();
                step["result"] = done.result;
                if let Some(id) = done.run_id {
                    step["run_id"] = id.into();
                }
                if let Some(hwnd) = done.hwnd {
                    step["hwnd"] = hwnd.into();
                }
                if let Some(note) = done.note {
                    step["note"] = note.into();
                }
                steps.push(step);
            }
            Err(miss) => {
                failed += 1;
                step["result"] = format!("expected {}, found {}", miss.expected, miss.found).into();
                steps.push(step);
                if first.is_none() {
                    let mut d = serde_json::to_value(&miss)?;
                    d["step"] = (i + 1).into();
                    d["op"] = rec.op().into();
                    d["recorded_ms"] = rec.t_ms.into();
                    if let Some(hint) = hint(miss.kind) {
                        d["hint"] = hint.into();
                    }
                    first = Some(d);
                }
                if !opts.keep_going {
                    break;
                }
            }
        }
    }
    if failed > 0 {
        let _ = r.let_go();
    }
    let links: BTreeMap<String, String> = r.links.values().flat_map(Links::report).collect();
    let mut out = json!({
        "requests": recorded.len(),
        "sent": sent,
        "failed": failed,
        "not_reached": recorded.len() - steps.len(),
        "elapsed_ms": ms(r.s.now() - started),
        "runs": links,
        "steps": steps,
    });
    if let Some(d) = first {
        out["deviation"] = d;
    }
    let limits = limits(recorded, opts.allow_unlinked);
    if !limits.is_empty() {
        out["limits"] = json!(limits);
    }
    Ok(out)
}

/// Fails when an image that the recording compares with is missing.
pub fn check_images(recorded: &[Recorded], folder: &Path) -> Result<()> {
    for (i, rec) in recorded.iter().enumerate() {
        for check in &rec.wait {
            if let Expect::Image { file, .. } = &check.on {
                let file = folder.join(file);
                if !file.is_file() {
                    bail!(
                        "Step {} compares with {}, which is missing",
                        i + 1,
                        file.display()
                    );
                }
            }
        }
    }
    Ok(())
}

pub fn replay(path: &Path, opts: &ReplayOptions) -> Result<Value> {
    let recorded = crate::recorder::load(path)?;
    let folder = path.parent().unwrap_or(Path::new(""));
    check_images(&recorded, folder)?;
    let ports: BTreeSet<u16> = recorded
        .iter()
        .filter(|r| r.v.is_some())
        .map(|r| opts.port.unwrap_or(r.port))
        .collect();
    for port in ports {
        // An older agent cannot tell which run a window belongs to.
        crate::client::require(port, "run_target")?;
    }
    let mut out = run(&mut Live::new(), &recorded, folder, opts)?;
    out["file"] = path.display().to_string().into();
    Ok(out)
}

/// One line for `vink test`: the first deviation, if any.
pub fn deviation_text(out: &Value) -> Option<String> {
    let d = out.get("deviation")?;
    Some(format!(
        "Step {} ({}): expected {}, found {}",
        d["step"],
        d["op"].as_str().unwrap_or_default(),
        d["expected"].as_str().unwrap_or_default(),
        d["found"].as_str().unwrap_or_default()
    ))
}
