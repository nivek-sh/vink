//! Recording what a person does to an app at a `vink view`, in the format of
//! `vink record`, so that `vink replay` can do it again.
//!
//! Only the person can start it, from the window's menu, and the window says
//! so while it lasts. `vink record` and the MCP server know nothing about it.
//!
//! The window marks each event of the chosen app when it happens
//! ([`Recorder::mark`]), which is the only way into a recording. The lane that
//! sends the events hands over the ones the app got. A thread turns them into
//! steps (`steps.rs`) and writes them down ([`Trace`]), so that looking at the
//! session never delays the input.

pub mod steps;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use self::steps::{Mark, Sent, Step, Steps, Typing};
use super::ViewState;
use super::control::Queued;
use super::layout::CellStatus;
use crate::protocol::{AgentRequest, AgentResponse, LiveEvent};
use crate::recorder::{
    self, Check, DEFAULT_MAX_RATIO, DEFAULT_THRESHOLD, EndedBy, Expect, Note, Recorded, RunState,
    Target, World, selector,
};
use crate::replay::Session;

const TICK: Duration = Duration::from_millis(250);
/// How old the list of runs and windows may get.
const LOOK_EVERY: Duration = Duration::from_secs(1);
/// How long the recording waits for input that is still on its way.
const DRAIN: Duration = Duration::from_secs(3);
/// How long after a failed request an app may take to show that it ended.
const ENDING: Duration = Duration::from_secs(3);
/// How long closing the view waits for the end of the file.
const CLOSING: Duration = Duration::from_secs(8);

/// Options of `vink view` about recording.
#[derive(Debug, Clone, Default)]
pub struct RecordOptions {
    /// Without it the menu cannot start a recording.
    pub file: Option<PathBuf>,
    pub force: bool,
    pub typing: Typing,
}

impl RecordOptions {
    /// Fails now rather than when the person is about to start.
    pub fn check(&mut self) -> Result<()> {
        if let Some(file) = &mut self.file {
            if file.exists() && !self.force {
                bail!("{} exists; pass --force to overwrite it", file.display());
            }
            *file = std::path::absolute(&*file)?;
        }
        Ok(())
    }
}

/// A recording that is over, for the summary of `vink view`.
#[derive(Debug, Clone, Serialize)]
pub struct RecordingReport {
    pub file: String,
    pub steps: usize,
    /// Steps that stand for a text that was left out.
    #[serde(skip_serializing_if = "is_zero")]
    pub hidden: usize,
    pub ended: EndedBy,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// What the person says must hold at this point of the recording.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Wanted {
    /// The window looks as it does now.
    Image,
    /// The app is running and answers.
    Running,
    /// The line of text at this pixel of the app.
    Text((i32, i32)),
    /// The control at this pixel.
    Control((i32, i32)),
}

/// The file of one recording.
pub struct Trace {
    path: PathBuf,
    port: u16,
    file: File,
    steps: Steps,
    world: World,
    looked: Option<Duration>,
    /// Every way a window was when something happened in it.
    places: Vec<Target>,
    by_window: HashMap<isize, usize>,
    pub written: usize,
    pub hidden: usize,
}

impl Trace {
    pub fn create(path: &Path, port: u16, force: bool) -> Result<Self> {
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
        let mut options = OpenOptions::new();
        options.write(true);
        if force {
            options.create(true).truncate(true);
        } else {
            options.create_new(true);
        }
        let file = options
            .open(path)
            .with_context(|| format!("Could not create {}", path.display()))?;
        let mut trace = Self {
            path: path.into(),
            port,
            file,
            steps: Steps::default(),
            world: World::default(),
            looked: None,
            places: Vec::new(),
            by_window: HashMap::new(),
            written: 0,
            hidden: 0,
        };
        trace.note(0, Note::Started)?;
        Ok(trace)
    }

    fn note(&mut self, t_ms: u64, note: Note) -> Result<()> {
        let line = Recorded {
            note: Some(note),
            ..Recorded::new(t_ms, self.port, AgentRequest::Ping)
        };
        recorder::write_lines(&mut self.file, &[line])
    }

    /// Keeps what is known when the agent does not answer.
    fn look(&mut self, s: &mut dyn Session) {
        if let Ok(world) = s.world(self.port) {
            self.world = world;
        }
        self.looked = Some(s.now());
    }

    /// How the window is, or was right before it closed.
    fn place(&mut self, s: &mut dyn Session, hwnd: isize, size: Option<(u32, u32)>) -> usize {
        if self.world.window(hwnd).is_none() && !self.by_window.contains_key(&hwnd) {
            self.look(s);
        }
        let last = self.by_window.get(&hwnd).copied();
        let mut target = match (self.world.window(hwnd), last) {
            (Some(w), _) => self.world.target(w),
            (None, Some(i)) => return i,
            (None, None) => Target::default(),
        };
        // The list may be older than what the person saw and clicked.
        if let (Some(w), Some((width, height))) = (&mut target.window, size) {
            let client = [width as i32, height as i32];
            for i in 0..2 {
                w.size[i] += client[i] - w.client[i];
            }
            w.client = client;
        }
        if let Some(i) = last.filter(|&i| self.places[i] == target) {
            return i;
        }
        self.places.push(target);
        self.by_window.insert(hwnd, self.places.len() - 1);
        self.places.len() - 1
    }

    /// Adds what the app in window `hwnd` got.
    pub fn sent(
        &mut self,
        s: &mut dyn Session,
        hwnd: isize,
        events: Vec<(LiveEvent, Mark)>,
    ) -> Result<()> {
        let mut now = 0;
        for (event, mark) in events {
            now = mark.at_ms;
            let place = self.place(s, hwnd, mark.size);
            self.steps.feed(Sent {
                event,
                mark,
                hwnd,
                place,
            });
        }
        self.write(s, now)
    }

    pub fn tick(&mut self, s: &mut dyn Session, now: u64) -> Result<()> {
        if self.looked.is_none_or(|t| s.now() >= t + LOOK_EVERY) {
            self.look(s);
        }
        self.steps.idle(now);
        self.write(s, now)
    }

    /// Ends whatever the person was in the middle of.
    pub fn rest(&mut self, s: &mut dyn Session, now: u64) -> Result<()> {
        self.steps.finish(now);
        self.write(s, now)
    }

    fn write(&mut self, s: &mut dyn Session, now: u64) -> Result<()> {
        let steps = self.steps.take(now);
        if steps.is_empty() {
            return Ok(());
        }
        // What they were held in may have closed.
        let up = |s: &Step| matches!(s.req, AgentRequest::KeyUp { .. });
        if steps.iter().any(up) {
            self.look(s);
        }
        let lines: Vec<Recorded> = steps.into_iter().map(|s| self.line(s)).collect();
        recorder::write_lines(&mut self.file, &lines)?;
        self.written += lines.len();
        self.hidden += lines
            .iter()
            .filter(|l| l.blocked == Some(recorder::Blocked::HiddenText))
            .count();
        Ok(())
    }

    fn line(&self, step: Step) -> Recorded {
        let mut l = Recorded::new(step.t_ms, self.port, step.req);
        l.took_ms = step.took_ms;
        let mut target = self.places[step.place].clone();
        match &target.window {
            Some(w) => {
                let gone = self.world.window(w.hwnd).is_none();
                let up = matches!(l.req, AgentRequest::KeyUp { .. });
                if let Some(sel) = selector(&mut l.req) {
                    *sel.process = (!(up && gone)).then(|| w.process.clone());
                    *sel.run_id = target.run.as_ref().map(|r| r.id.clone());
                }
                if up && gone {
                    target.window = None;
                }
                l.target = Some(target).filter(|t| *t != Target::default());
            }
            None => l.unlinked = Some("vink could not tell which window it was for".into()),
        }
        if let Some(why) = step.blocked {
            l.blocked = Some(why);
            l.unlinked = Some(why.describe().into());
        }
        l
    }

    /// Adds a check that holds now, as `vink record expect` does. Returns what
    /// is expected.
    pub fn expect(
        &mut self,
        s: &mut dyn Session,
        hwnd: isize,
        wanted: Wanted,
        now: u64,
    ) -> Result<String> {
        self.rest(s, now)?;
        self.look(s);
        let window = self.world.window(hwnd).filter(|w| w.visible);
        let target = self
            .world
            .target(window.context("Not added: the window is gone")?);
        let on = match wanted {
            Wanted::Image => Expect::Image {
                file: recorder::save_reference(s, &self.path, self.port, hwnd, true)?,
                client_area: true,
                threshold: DEFAULT_THRESHOLD,
                max_ratio: DEFAULT_MAX_RATIO,
                masks: Vec::new(),
            },
            Wanted::Running => Expect::Health {
                state: RunState::Running,
            },
            Wanted::Text(at) => Expect::Text {
                text: text_at(s, self.port, hwnd, at)?,
                lang: None,
            },
            Wanted::Control(at) => control_at(s, self.port, hwnd, at)?,
        };
        let check = Check {
            on,
            timeout_ms: None,
        };
        // The other two were just found.
        if matches!(wanted, Wanted::Image | Wanted::Running) {
            recorder::confirm(s, self.port, &self.world, &target, &check, &self.path)?;
        }
        let what = check.on.describe();
        let line = Recorded::expecting(now, self.port, target, check);
        recorder::write_lines(&mut self.file, &[line])?;
        self.written += 1;
        Ok(what)
    }

    pub fn paused(&mut self, now: u64, time: Duration) -> Result<()> {
        let ms = time.as_millis() as u64;
        self.note(now, Note::Paused { ms })
    }

    pub fn end(
        &mut self,
        s: &mut dyn Session,
        now: u64,
        why: EndedBy,
        detail: Option<String>,
    ) -> Result<()> {
        self.rest(s, now)?;
        self.note(now, Note::Ended { why, detail })
    }

    /// How the run that the recording is about ended, waiting a little until
    /// Windows says so.
    fn how_it_ended(&mut self, s: &mut dyn Session) -> Option<String> {
        let id = self
            .places
            .iter()
            .rev()
            .find_map(|t| Some(t.run.as_ref()?.id.clone()))?;
        let end = s.now() + ENDING;
        loop {
            self.look(s);
            let run = self.world.run(&id)?;
            if run.crash.is_some() {
                return Some("it crashed".into());
            }
            if !run.running {
                return Some("it exited".into());
            }
            if s.now() >= end {
                return None;
            }
            s.sleep(TICK);
        }
    }
}

fn text_at(s: &mut dyn Session, port: u16, hwnd: isize, at: (i32, i32)) -> Result<String> {
    /// Letters are hard to hit.
    const AROUND: i32 = 4;
    let out = s.text(port, hwnd, None)?;
    let line = out.lines.iter().find(|l| {
        let b = &l.bounds;
        (b.x - AROUND..b.x + b.width + AROUND).contains(&at.0)
            && (b.y - AROUND..b.y + b.height + AROUND).contains(&at.1)
    });
    let line = line.context("Not added: vink reads no text there")?;
    if crate::ocr::missing(&out, &line.text).is_some() {
        bail!("Not added: {:?} has no letters to look for", line.text);
    }
    Ok(line.text.clone())
}

fn control_at(s: &mut dyn Session, port: u16, hwnd: isize, at: (i32, i32)) -> Result<Expect> {
    #[derive(Deserialize)]
    struct Node {
        depth: u32,
        name: String,
        #[serde(rename = "type")]
        control_type: String,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    }
    let request = AgentRequest::UiTree {
        hwnd: Some(hwnd),
        process_name: None,
        title_contains: None,
        run_id: None,
        name: None,
        control_type: None,
        max_depth: 64,
        max_nodes: 5_000,
    };
    let data = match s.send(port, &request)? {
        AgentResponse::Ok { data } => data,
        AgentResponse::Error { message, .. } => bail!("Not added: {message}"),
    };
    let nodes: Vec<Node> = serde_json::from_value(data["nodes"].clone())
        .context("Not added: vink cannot read the app's controls")?;
    let node = nodes
        .into_iter()
        .filter(|n| n.depth > 0 && !n.name.trim().is_empty())
        .filter(|n| (n.x..n.x + n.width).contains(&at.0) && (n.y..n.y + n.height).contains(&at.1))
        .min_by_key(|n| i64::from(n.width) * i64::from(n.height))
        .context("Not added: the app shows no control with a name there")?;
    Ok(Expect::Ui {
        name: Some(node.name),
        control_type: Some(node.control_type),
        exact: true,
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Off,
    On,
    Paused,
}

/// The time of a recording, without its pauses.
#[derive(Debug, Default)]
struct Clock {
    started: Option<Instant>,
    paused: Option<Instant>,
    pauses: Duration,
}

impl Clock {
    fn at(&self, now: Instant) -> u64 {
        let now = self.paused.unwrap_or(now);
        let time = self.started.map(|s| now.saturating_duration_since(s));
        time.unwrap_or_default()
            .saturating_sub(self.pauses)
            .as_millis() as u64
    }

    fn pause(&mut self, now: Instant) {
        self.paused.get_or_insert(now);
    }

    /// Returns how long the pause was.
    fn resume(&mut self, now: Instant) -> Duration {
        let time = self
            .paused
            .take()
            .map(|p| now.saturating_duration_since(p))
            .unwrap_or_default();
        self.pauses += time;
        time
    }
}

/// From the window and the lanes to the thread that writes.
pub enum Message {
    Sent(isize, Vec<(LiveEvent, Mark)>),
    Failed(String),
    Pause,
    Resume(Duration),
    Expect(isize, Wanted),
    End(EndedBy),
}

#[derive(Default)]
struct Shared {
    phase: Phase,
    /// The only cell that is recorded.
    cell: Option<usize>,
    typing: Typing,
    clock: Clock,
    file: PathBuf,
    steps: usize,
    /// What happened last, for the window.
    said: String,
    /// To the thread, until it ended.
    thread: Option<Sender<Message>>,
    reports: Vec<RecordingReport>,
}

/// What the window shows about the recording.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Status {
    pub phase: Phase,
    pub cell: Option<usize>,
    pub typing: Typing,
    pub file: String,
    pub steps: usize,
    pub said: String,
}

impl Status {
    /// The bar above the app; `None` before the first recording.
    pub fn bar(&self, app: &str) -> Option<String> {
        let typing = match self.typing {
            Typing::Hide => "what you type is left out",
            Typing::Text => "what you type is written down",
            Typing::Keys => "the keys you press are written down",
        };
        let state = match self.phase {
            Phase::Off => return Some(self.said.clone()).filter(|s| !s.is_empty()),
            Phase::On => "RECORDING",
            Phase::Paused => "RECORDING PAUSED",
        };
        let steps = match self.steps {
            1 => "1 step".into(),
            n => format!("{n} steps"),
        };
        // A small window cuts the end.
        let said = match &self.said[..] {
            "" => String::new(),
            said => format!("{said} - "),
        };
        Some(format!(
            "{state} {app} - {said}{typing} - {steps} in {}",
            self.file
        ))
    }
}

/// What the window knows about an event that only a recording wants.
#[derive(Debug, Clone, Default)]
pub struct Seen {
    pub typed: Option<String>,
    pub captured: bool,
    pub let_go: bool,
    pub size: Option<(u32, u32)>,
}

/// The recording of one view. Off until the person starts it.
#[derive(Default)]
pub struct Recorder {
    options: RecordOptions,
    shared: Mutex<Shared>,
    ended: Condvar,
}

impl Recorder {
    pub fn new(options: RecordOptions) -> Self {
        let shared = Shared {
            typing: options.typing,
            ..Default::default()
        };
        Self {
            options,
            shared: Mutex::new(shared),
            ended: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether `--record` named a file.
    pub fn is_offered(&self) -> bool {
        self.options.file.is_some()
    }

    pub fn status(&self) -> Status {
        let s = self.lock();
        let file = s.file.file_name().unwrap_or_default();
        Status {
            phase: s.phase,
            cell: s.cell.filter(|_| s.phase != Phase::Off),
            typing: s.typing,
            file: file.to_string_lossy().into_owned(),
            steps: s.steps,
            said: s.said.clone(),
        }
    }

    pub fn say(&self, text: impl Into<String>) {
        self.lock().said = text.into();
    }

    /// What an event needs to be recorded: `None` unless the person is
    /// recording the app of this cell right now. Text that is to be left out
    /// is dropped here.
    pub fn mark(&self, cell: usize, seen: Seen) -> Option<Mark> {
        let s = self.lock();
        if s.phase != Phase::On || s.cell != Some(cell) {
            return None;
        }
        let typed = match s.typing {
            Typing::Hide => seen.typed.map(|_| String::new()),
            _ => seen.typed,
        };
        Some(Mark {
            at_ms: s.clock.at(Instant::now()),
            typing: s.typing,
            typed,
            captured: seen.captured,
            let_go: seen.let_go,
            size: seen.size,
        })
    }

    fn tell(&self, message: Message) {
        if let Some(thread) = &self.lock().thread {
            let _ = thread.send(message);
        }
    }

    /// The app in window `hwnd` got `events`.
    pub fn sent(&self, hwnd: isize, events: Vec<Queued>) {
        let marked: Vec<_> = events
            .into_iter()
            .filter_map(|q| Some((q.event, q.mark?)))
            .collect();
        if !marked.is_empty() {
            self.tell(Message::Sent(hwnd, marked));
        }
    }

    /// The app may not have got `events`. The recording cannot go on: a step
    /// may be missing.
    pub fn failed(&self, events: &[Queued], error: &str) {
        let matters = |q: &Queued| q.mark.is_some() && !matches!(q.event, LiveEvent::Move { .. });
        if events.iter().any(matters) {
            self.tell(Message::Failed(error.into()));
        }
    }

    pub fn set_typing(&self, typing: Typing) {
        self.lock().typing = typing;
    }

    pub fn pause(&self, pause: bool) {
        let mut s = self.lock();
        let now = Instant::now();
        let message = match s.phase {
            Phase::On if pause => {
                s.phase = Phase::Paused;
                s.clock.pause(now);
                Message::Pause
            }
            Phase::Paused if !pause => {
                s.phase = Phase::On;
                Message::Resume(s.clock.resume(now))
            }
            _ => return,
        };
        s.said.clear();
        drop(s);
        self.tell(message);
    }

    pub fn expect(&self, hwnd: isize, wanted: Wanted) {
        self.say("checking...");
        self.tell(Message::Expect(hwnd, wanted));
    }

    /// Ends the recording, if there is one. The file is complete a moment
    /// later.
    pub fn end(&self, why: EndedBy) {
        let mut s = self.lock();
        if s.thread.is_none() {
            return;
        }
        s.phase = Phase::Off;
        s.said = "Writing the recording...".into();
        drop(s);
        self.tell(Message::End(why));
    }

    /// Ends the recording and waits until its file is complete.
    pub fn close(&self) {
        self.end(EndedBy::ViewClosed);
        let _ = self
            .ended
            .wait_timeout_while(self.lock(), CLOSING, |s| s.thread.is_some());
    }

    pub fn reports(&self) -> Vec<RecordingReport> {
        self.lock().reports.clone()
    }

    /// The file of the next recording: the one that was asked for, and
    /// `name.2.jsonl` and so on after it.
    fn next_file(&self, reports: usize) -> Result<PathBuf> {
        let first = self.options.file.as_ref();
        let first = first.context("Open the view with --record FILE to record")?;
        if reports == 0 {
            return Ok(first.clone());
        }
        let stem = first.file_stem().unwrap_or_default().to_string_lossy();
        let end = first
            .extension()
            .map_or(String::new(), |e| format!(".{}", e.to_string_lossy()));
        (reports + 1..)
            .map(|n| first.with_file_name(format!("{stem}.{n}{end}")))
            .find(|f| !f.exists())
            .context("No free file name")
    }

    /// The person starts recording the app of `cell`.
    pub fn start(&self, state: &Arc<ViewState>, cell: usize) -> Result<()> {
        let (trace, messages) = self.open(state.ports[cell], cell)?;
        let state = Arc::clone(state);
        std::thread::Builder::new()
            .name("vink-view-record".into())
            .spawn(move || {
                let mut s = crate::replay::live();
                run(&state, cell, trace, &messages, &mut s);
            })
            .context("Could not start the recording's thread")
            .inspect_err(|_| self.over())?;
        Ok(())
    }

    /// Creates the file. From here on, [`Recorder::mark`] marks events.
    pub fn open(&self, port: u16, cell: usize) -> Result<(Trace, Receiver<Message>)> {
        let mut s = self.lock();
        if s.thread.is_some() {
            bail!("The last recording is still being written");
        }
        let file = self.next_file(s.reports.len())?;
        let force = self.options.force && s.reports.is_empty();
        let trace = Trace::create(&file, port, force)?;
        let (tell, messages) = channel();
        *s = Shared {
            phase: Phase::On,
            cell: Some(cell),
            typing: s.typing,
            clock: Clock {
                started: Some(Instant::now()),
                ..Default::default()
            },
            file,
            thread: Some(tell),
            reports: std::mem::take(&mut s.reports),
            ..Default::default()
        };
        Ok((trace, messages))
    }

    fn over(&self) {
        let mut s = self.lock();
        s.phase = Phase::Off;
        s.thread = None;
        self.ended.notify_all();
    }

    fn now(&self) -> u64 {
        self.lock().clock.at(Instant::now())
    }
}

/// Reads what is left of the input that was on its way when a command came,
/// which goes before it.
fn drain(
    state: &ViewState,
    cell: usize,
    messages: &Receiver<Message>,
    later: &mut VecDeque<Message>,
) -> Vec<Message> {
    let end = Instant::now() + DRAIN;
    let mut input = Vec::new();
    loop {
        // Asked first: the lane hands over its events before it is quiet.
        let quiet = state.lanes[cell].is_quiet();
        for message in messages.try_iter() {
            match message {
                Message::Sent(..) | Message::Failed(_) => input.push(message),
                _ => later.push_back(message),
            }
        }
        if quiet || Instant::now() >= end {
            return input;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Writes down what the lanes hand over until the recording ends.
fn run(
    state: &ViewState,
    cell: usize,
    mut trace: Trace,
    messages: &Receiver<Message>,
    s: &mut dyn Session,
) {
    let recorder = &state.recorder;
    let mut later = VecDeque::new();
    // The first request that failed, and when.
    let mut failed: Option<(Instant, String)> = None;
    let mut step = || -> Result<Option<(EndedBy, Option<String>)>> {
        let message = match later.pop_front() {
            Some(m) => Some(m),
            None => match messages.recv_timeout(TICK) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => Some(Message::End(EndedBy::ViewClosed)),
            },
        };
        let mut todo = Vec::new();
        if let Some(message) = message {
            if !matches!(message, Message::Sent(..) | Message::Failed(_)) {
                todo = drain(state, cell, messages, &mut later);
            }
            todo.push(message);
        }
        let mut asked = None;
        for message in todo {
            match message {
                // What came after a failure would hide that something is missing.
                Message::Sent(..) if failed.is_some() => {}
                Message::Sent(hwnd, events) => trace.sent(s, hwnd, events)?,
                Message::Failed(error) => {
                    recorder.say("the app did not get the last input");
                    failed.get_or_insert((Instant::now(), error));
                }
                Message::Pause => trace.rest(s, recorder.now())?,
                Message::Resume(time) => trace.paused(recorder.now(), time)?,
                Message::Expect(hwnd, wanted) => {
                    let added = trace.expect(s, hwnd, wanted, recorder.now());
                    recorder.say(match added {
                        Ok(what) => format!("expects {what}"),
                        Err(e) => format!("{e:#}"),
                    });
                }
                Message::End(why) => asked = Some(why),
            }
        }
        let (status, disconnected) = {
            let cell = state.cells[cell].lock();
            (cell.status, cell.disconnected)
        };
        let lost = disconnected || status == CellStatus::Disconnected;
        let over = |since: &Instant| since.elapsed() >= ENDING;
        Ok(if status == CellStatus::Closed && disconnected {
            Some((EndedBy::ConnectionLost, None))
        } else if status == CellStatus::Closed {
            Some((EndedBy::AppEnded, trace.how_it_ended(s)))
        } else if let Some((_, error)) = failed.as_ref().filter(|f| over(&f.0) || asked.is_some()) {
            let why = if lost {
                EndedBy::ConnectionLost
            } else {
                EndedBy::InputFailed
            };
            Some((why, Some(error.clone())))
        } else if let Some(why) = asked {
            Some((why, None))
        } else {
            if recorder.status().phase == Phase::On {
                trace.tick(s, recorder.now())?;
            }
            recorder.lock().steps = trace.written;
            None
        })
    };
    let mut shown = recorder.status();
    let ended = loop {
        match step() {
            Ok(None) => {
                let now = recorder.status();
                if now != shown {
                    shown = now;
                    super::window::notify_repaint(state);
                }
            }
            Ok(Some(end)) => break Ok(end),
            Err(e) => break Err(e),
        }
    };
    let ended = ended.and_then(|end| {
        // What the app got before it closed.
        for message in drain(state, cell, messages, &mut later) {
            match message {
                Message::Sent(hwnd, events) if failed.is_none() => trace.sent(s, hwnd, events)?,
                _ => break,
            }
        }
        Ok(end)
    });
    let (now, pause) = {
        let mut shared = recorder.lock();
        let now = shared.clock.at(Instant::now());
        let pause = shared.clock.resume(Instant::now());
        (now, pause)
    };
    let written = ended.and_then(|(why, detail)| {
        if !pause.is_zero() {
            trace.paused(now, pause)?;
        }
        trace.end(s, now, why, detail.clone())?;
        Ok((why, detail))
    });
    let mut shared = recorder.lock();
    let steps = trace.written;
    let file = trace.path.display().to_string();
    let (why, detail) = match written {
        Ok((EndedBy::Person, _)) => {
            shared.said = format!("Recorded {steps} steps to {file}");
            (EndedBy::Person, None)
        }
        Ok((why, detail)) => {
            shared.said = format!(
                "The recording ended because {}: {steps} steps in {file}",
                why.describe()
            );
            (why, detail)
        }
        Err(e) => {
            shared.said = format!("The recording ended: {e:#}");
            (EndedBy::WriteFailed, Some(format!("{e:#}")))
        }
    };
    shared.reports.push(RecordingReport {
        file,
        steps,
        hidden: trace.hidden,
        ended: why,
        detail,
    });
    drop(shared);
    recorder.over();
    super::window::notify_repaint(state);
}
