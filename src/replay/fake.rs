//! A session for tests: runs and windows in memory, a clock that moves only
//! when someone waits, and a note of which process got each input.

use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::Duration;

use anyhow::Result;
use serde_json::{Value, json};

use super::Session;
use super::link::{is_usable, on_screen};
use crate::imagediff::Image;
use crate::ocr::{Bounds, Line, OcrOutput, Word};
use crate::protocol::{AgentRequest, AgentResponse, ErrorCode, WindowInfo};
use crate::recorder::{Recorded, World, lines, selector};
use crate::runs::RunInfo;
use crate::turns::Controller;

/// A running run of `game.exe` with one process.
pub fn run(id: &str, label: Option<&str>, pid: u32) -> RunInfo {
    serde_json::from_value(json!({
        "run_id": id,
        "label": label,
        "exe": r"C:\Games\game.exe",
        "started_ms": 0,
        "running": true,
        "processes": [
            { "pid": pid, "name": "game.exe", "running": true, "ownership": "job" }
        ],
        "output_captured": false,
    }))
    .unwrap()
}

/// A window of `game.exe` at the screen's corner.
pub fn window(hwnd: isize, pid: u32, title: &str) -> WindowInfo {
    let mut w = WindowInfo {
        hwnd,
        pid,
        process_name: "game.exe".into(),
        title: title.into(),
        visible: true,
        left: 0,
        top: 0,
        width: 816,
        height: 639,
        client_left: 0,
        client_top: 0,
        client_width: 800,
        client_height: 600,
        run_id: None,
        run_label: None,
        controller: None,
    };
    move_to(&mut w, 0, 0);
    w
}

pub fn move_to(w: &mut WindowInfo, left: i32, top: i32) {
    (w.left, w.top) = (left, top);
    (w.client_left, w.client_top) = (left + 8, top + 31);
}

/// Windows know their run as the agent reports it.
pub fn world(runs: Vec<RunInfo>, windows: Vec<WindowInfo>) -> World {
    let mut w = World { windows, runs };
    own(&mut w);
    w
}

fn own(world: &mut World) {
    for w in &mut world.windows {
        let run = world
            .runs
            .iter()
            .find(|r| r.processes.iter().any(|p| p.pid == w.pid));
        if let Some(r) = run {
            w.run_id = Some(r.run_id.clone());
            w.run_label = r.label.clone();
        }
    }
}

pub const PORT: u16 = 1;

pub fn req(v: Value) -> AgentRequest {
    serde_json::from_value(v).unwrap()
}

/// A recording made on a fake session, written to JSON and read back as a
/// file would be.
#[derive(Default)]
pub struct Recording(pub Vec<Recorded>);

impl Recording {
    /// Sends `r` after a pause of `gap` ms, recording it.
    pub fn add(&mut self, on: &mut Fake, gap: u64, r: Value) -> &mut Recorded {
        let r = req(r);
        on.sleep(Duration::from_millis(gap));
        let before = on.world.clone();
        let t = on.now.as_millis() as u64;
        let AgentResponse::Ok { data } = on.send(PORT, &r).unwrap() else {
            panic!("{r:?} failed while recording");
        };
        let took = on.now.as_millis() as u64 - t;
        for l in lines(PORT, &r, &data, before, (t, took), &|_| None, &|| {
            World::default()
        }) {
            let text = serde_json::to_string(&l).unwrap();
            self.0.push(serde_json::from_str(&text).unwrap());
        }
        self.0.last_mut().unwrap()
    }
}

/// A line as OCR reads it: letters of 8 by 12 pixels, one space of 4 between
/// words and more with more spaces.
fn line(text: &str, x: i32, y: i32) -> Line {
    let mut words = Vec::new();
    let mut left = x;
    for part in text.split(' ') {
        let width = 8 * part.chars().count() as i32;
        if width > 0 {
            words.push(Word {
                text: part.into(),
                bounds: Bounds {
                    x: left,
                    y,
                    width,
                    height: 12,
                },
            });
        }
        left += width + 4;
    }
    Line {
        text: words.iter().map(|w| &*w.text).collect::<Vec<_>>().join(" "),
        bounds: Bounds {
            x,
            y,
            width: left - x,
            height: 12,
        },
        words,
    }
}

type Change = Box<dyn FnOnce(&mut Fake)>;
/// What a window shows.
type Paint = Rc<dyn Fn(&Fake, isize) -> Result<Image>>;
type Perf = Rc<dyn Fn(&Fake, &str) -> Value>;
/// What an app does with an input: the operation and its process.
type React = Rc<dyn Fn(&mut Fake, &str, u32)>;
type Launch = Box<dyn FnOnce(&mut Fake) -> String>;
/// An operation, who got it, and where.
pub type Got<T> = (String, T, Option<(i32, i32)>);

#[derive(Default)]
pub struct Fake {
    pub world: World,
    pub now: Duration,
    /// What happens by itself, and when.
    later: Vec<(Duration, Change)>,
    /// What each launch does: the run id it answers.
    pub launches: VecDeque<Launch>,
    /// The input that arrived: operation, process, and where in its client
    /// area for the mouse.
    pub got: Vec<Got<u32>>,
    /// Every request, in order.
    pub sent: Vec<AgentRequest>,
    /// What OCR reads and which controls there are, by window.
    pub texts: HashMap<isize, String>,
    /// Lines of text with their place in the client area, instead of `texts`.
    pub lines: HashMap<isize, Vec<(&'static str, i32, i32)>>,
    pub controls: HashMap<isize, Vec<Value>>,
    pub exit_code: i64,
    /// The next click finds the windows of this run gone, and the run ends
    /// this many milliseconds later (never, without a number).
    pub dies_on_click: Option<(String, Option<u64>)>,
    /// Instead of one color per text.
    pub paint: Option<Paint>,
    pub react: Option<React>,
    /// What each run wrote to its error output.
    pub stderr: HashMap<String, Vec<String>>,
    /// Controls have no action of their own: `ui_act` clicks them.
    pub plain_controls: bool,
    /// What the agent says of the performance of a run.
    pub perf: Option<Perf>,
    /// The first picture of every window, in ms of the clock.
    pub drawn_at_ms: u64,
}

impl Fake {
    pub fn new(world: World) -> Self {
        Self {
            world,
            ..Self::default()
        }
    }

    pub fn after(&mut self, ms: u64, change: impl FnOnce(&mut Fake) + 'static) {
        self.later
            .push((self.now + Duration::from_millis(ms), Box::new(change)));
    }

    /// Opens a window in front of the others.
    pub fn open(&mut self, w: WindowInfo) {
        self.world.windows.insert(0, w);
        own(&mut self.world);
    }

    fn front(&mut self, hwnd: isize) {
        if let Some(i) = self.world.windows.iter().position(|w| w.hwnd == hwnd) {
            let w = self.world.windows.remove(i);
            self.world.windows.insert(0, w);
        }
    }

    pub fn end_run(&mut self, id: &str) {
        self.world
            .windows
            .retain(|w| w.run_id.as_deref() != Some(id));
        for r in &mut self.world.runs {
            if r.run_id == id {
                r.running = false;
                r.processes.iter_mut().for_each(|p| p.running = false);
            }
        }
    }

    fn pointer(
        &mut self,
        op: &str,
        target: Option<WindowInfo>,
        client_area: bool,
        at: (i32, i32),
    ) -> Result<Value, String> {
        let at = match target {
            Some(w) => {
                self.front(w.hwnd);
                on_screen(&w, client_area, at)
            }
            None => at,
        };
        let under = self.world.windows.iter().find(|w| {
            is_usable(w)
                && (w.left..w.left + w.width).contains(&at.0)
                && (w.top..w.top + w.height).contains(&at.1)
        });
        let under = under.ok_or("nothing there")?;
        let inside = (at.0 - under.client_left, at.1 - under.client_top);
        self.got.push((op.into(), under.pid, Some(inside)));
        Ok(json!({ "screen_x": at.0, "screen_y": at.1 }))
    }

    fn answer(&mut self, req: &AgentRequest) -> Result<Value, String> {
        use AgentRequest as R;
        let op = crate::dispatch::op_name(req);
        let none = "no such window";
        Ok(match req {
            R::Launch { .. } => {
                let launch = self.launches.pop_front().ok_or("nothing to launch")?;
                let id = launch(self);
                json!({ "run_id": id })
            }
            R::Click {
                x,
                y,
                relative_to_process,
                relative_to_hwnd,
                run_id,
                client_area,
                ..
            } => {
                if let Some((id, after)) = self.dies_on_click.take() {
                    let of_run = |w: &WindowInfo| w.run_id.as_deref() == Some(&*id);
                    self.world.windows.retain(|w| !of_run(w));
                    if let Some(ms) = after {
                        self.after(ms, move |f| f.end_run(&id));
                    }
                    return Err("Invalid window handle".into());
                }
                let named =
                    relative_to_process.is_some() || relative_to_hwnd.is_some() || run_id.is_some();
                let w = self.world.select(
                    *relative_to_hwnd,
                    relative_to_process.as_deref(),
                    None,
                    run_id.as_deref(),
                );
                if named && w.is_none() {
                    return Err(none.into());
                }
                self.pointer(&op, w.filter(|_| named), *client_area, (*x, *y))?
            }
            R::Scroll {
                x,
                y,
                relative_to_hwnd,
                run_id,
                client_area,
                ..
            } => {
                let w = self
                    .world
                    .select(*relative_to_hwnd, None, None, run_id.as_deref());
                let at = x.zip(*y).ok_or("wherever the cursor is")?;
                self.pointer(&op, w, *client_area, at)?
            }
            R::Drag {
                x1,
                y1,
                relative_to_hwnd,
                run_id,
                client_area,
                ..
            } => {
                let w = self
                    .world
                    .select(*relative_to_hwnd, None, None, run_id.as_deref());
                self.pointer(&op, w, *client_area, (*x1, *y1))?
            }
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
            } => {
                let hwnd = match frame_id {
                    Some(f) => f.strip_prefix('f').and_then(|h| h.parse().ok()),
                    None => self
                        .world
                        .select(None, focus_process.as_deref(), None, run_id.as_deref())
                        .map(|w| w.hwnd),
                }
                .ok_or(none)?;
                self.front(hwnd);
                let pid = self.world.window(hwnd).ok_or(none)?.pid;
                self.got.push((op, pid, None));
                json!({})
            }
            R::KeyUp {
                focus_process,
                run_id,
                ..
            } => {
                let w = self
                    .world
                    .select(None, focus_process.as_deref(), None, run_id.as_deref());
                self.got.push((op, w.map_or(0, |w| w.pid), None));
                json!({})
            }
            R::UiAct {
                hwnd,
                run_id,
                process_name,
                ..
            } => {
                let w = self
                    .world
                    .select(*hwnd, process_name.as_deref(), None, run_id.as_deref())
                    .ok_or(none)?;
                self.got.push((op, w.pid, None));
                let control = self.controls.get(&w.hwnd).and_then(|c| c.first());
                let action = if self.plain_controls {
                    "click"
                } else {
                    "invoke"
                };
                json!({ "action": action, "control": control })
            }
            R::Gamepad { run_id, .. } => {
                let w = self.world.select(None, None, None, run_id.as_deref());
                self.got.push((op, w.ok_or(none)?.pid, None));
                json!({})
            }
            R::RunOutput { run_id, .. } => json!({
                "run_id": run_id,
                "output_captured": true,
                "stderr": self.stderr.get(run_id).cloned().unwrap_or_default(),
            }),
            R::UiTree {
                hwnd,
                name,
                control_type,
                ..
            } => {
                let nodes = self.controls.get(&hwnd.unwrap_or(0));
                let mut nodes = nodes.cloned().unwrap_or_default();
                nodes.retain(|n| {
                    let has = n["name"].as_str().unwrap_or_default().to_lowercase();
                    name.as_ref()
                        .is_none_or(|w| has.contains(&w.to_lowercase()))
                        && control_type.as_ref().is_none_or(|t| n["type"] == **t)
                });
                json!({ "nodes": nodes })
            }
            R::Focus {
                hwnd,
                run_id,
                process_name,
                ..
            } => {
                let w = self
                    .world
                    .select(*hwnd, process_name.as_deref(), None, run_id.as_deref())
                    .ok_or(none)?;
                self.front(w.hwnd);
                json!(w)
            }
            R::WaitVisual {
                hwnd, timeout_ms, ..
            } => {
                let drawn = Duration::from_millis(self.drawn_at_ms);
                let left = drawn.saturating_sub(self.now);
                let wait = Duration::from_millis(*timeout_ms).min(left);
                self.sleep(wait.max(Duration::from_millis(50)));
                let met = self.now >= drawn;
                json!({ "met": met, "hwnd": hwnd, "content": f64::from(u8::from(met)) })
            }
            R::Runs { run_id, .. } => match run_id {
                Some(id) => json!(self.world.run(id).ok_or("no such run")?),
                None => json!({ "runs": self.world.runs }),
            },
            R::RunPerf { run_id, .. } => {
                let perf = self.perf.clone().ok_or("not faked: perf")?;
                let id = run_id.as_deref().unwrap_or_default();
                let running = self.world.run(id).ok_or("no such run")?.running;
                json!({ "run_id": id, "running": running, "perf": perf(self, id) })
            }
            R::Screenshot { hwnd, .. } => {
                json!({ "frame": { "id": format!("f{}", hwnd.unwrap_or(0)) } })
            }
            R::Exec { .. } => json!({ "exit_code": self.exit_code, "stderr": "boom" }),
            R::Stop { run_id, label, .. } => {
                let runs = self.world.runs.iter();
                let ids: Vec<String> = runs
                    .filter(|r| r.running)
                    .filter(|r| run_id.as_ref().is_none_or(|id| r.run_id == *id))
                    .filter(|r| label.is_none() || r.label == *label)
                    .map(|r| r.run_id.clone())
                    .collect();
                for id in &ids {
                    let pid = self.world.run(id).map_or(0, |r| r.processes[0].pid);
                    self.got.push((op.clone(), pid, None));
                    self.end_run(id);
                }
                json!({ "stopped": ids.iter().map(|i| json!({ "run_id": i })).collect::<Vec<_>>() })
            }
            R::Kill { pid: Some(pid), .. } => {
                self.got.push((op, *pid, None));
                json!({ "killed_pids": [pid] })
            }
            other => return Err(format!("not faked: {other:?}")),
        })
    }
}

impl Session for Fake {
    fn send(&mut self, _port: u16, req: &AgentRequest) -> Result<AgentResponse> {
        self.sent.push(req.clone());
        let input = crate::dispatch::lane_of(req) == crate::dispatch::Lane::Input;
        let run = selector(&mut req.clone()).and_then(|s| s.run_id.clone());
        let run = run.and_then(|id| self.world.run(&id).cloned());
        if input && run.is_some_and(|r| r.controller == Some(Controller::Person)) {
            let code = ErrorCode::PersonInControl;
            return Ok(AgentResponse::err_code(code, "a person has control"));
        }
        let before = self.got.len();
        let answer = self.answer(req);
        if let Some(react) = self.react.clone() {
            let new = self.got[before..].to_vec();
            for (op, pid, _) in new {
                react(self, &op, pid);
            }
        }
        Ok(match answer {
            Ok(data) => AgentResponse::Ok { data },
            Err(message) => AgentResponse::err(message),
        })
    }

    fn world(&mut self, _port: u16) -> Result<World> {
        Ok(self.world.clone())
    }

    fn image(&mut self, _port: u16, hwnd: isize, _client_area: bool) -> Result<Image> {
        if let Some(paint) = self.paint.clone() {
            return paint(self, hwnd);
        }
        // One color per text, so that windows can look different.
        let shade = self.texts.get(&hwnd).map_or(0, |t| t.len() as u8 * 20);
        Ok(Image {
            width: 4,
            height: 4,
            rgba: vec![shade; 64],
        })
    }

    fn text(&mut self, _port: u16, hwnd: isize, _lang: Option<&str>) -> Result<OcrOutput> {
        let whole = self.texts.get(&hwnd).cloned().unwrap_or_default();
        let placed = match self.lines.get(&hwnd) {
            Some(lines) => lines.clone(),
            None => vec![(&*whole, 0, 0)],
        };
        let lines: Vec<Line> = placed.iter().map(|&(t, x, y)| line(t, x, y)).collect();
        let text = lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>();
        Ok(OcrOutput {
            language: "en".into(),
            width: 4,
            height: 4,
            text: text.join(" "),
            lines,
        })
    }

    fn now(&self) -> Duration {
        self.now
    }

    fn unix_ms(&self) -> u64 {
        self.now.as_millis() as u64
    }

    fn sleep(&mut self, time: Duration) {
        self.now += time;
        let mut due: Vec<(Duration, Change)> = Vec::new();
        let mut i = 0;
        while i < self.later.len() {
            if self.later[i].0 <= self.now {
                due.push(self.later.remove(i));
            } else {
                i += 1;
            }
        }
        due.sort_by_key(|d| d.0);
        for (_, change) in due {
            change(self);
        }
    }
}
