use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use super::look::Kind;
use super::pair::{Difference, Reason, Trace, compare};
use super::*;
use crate::imagediff::{Image, load_png};
use crate::protocol::WindowInfo;
use crate::recorder::{Blocked, Note, World};
use crate::replay::fake::{Fake, PORT, Recording, move_to, run, window, world};

const A: u32 = 11;
const B: u32 = 12;
/// A third copy, which is nobody's business.
const C: u32 = 13;
const IDS: [&str; 2] = ["r5-1", "r5-2"];

/// Where the pictures of the app always move.
const ANIMATED: &str = "0,9,20,1";

/// What the app does: it shows how many inputs it got, and takes a while for
/// each.
#[derive(Default)]
struct App {
    count: HashMap<u32, u32>,
    /// How long it takes to show an input.
    load: HashMap<u32, u64>,
    /// This process paints another color after that many inputs.
    odd: Option<(u32, u32)>,
    /// Captures of this process fail.
    no_picture: Option<u32>,
    flat: bool,
    /// When each input arrived.
    log: Vec<(u64, u32, String)>,
}

type Shared = Rc<RefCell<App>>;

fn paint(app: &App, f: &Fake, hwnd: isize) -> Result<Image> {
    let pid = f.world.window(hwnd).map_or(0, |w| w.pid);
    if app.no_picture == Some(pid) {
        bail!("the window cannot be captured");
    }
    let count = *app.count.get(&pid).unwrap_or(&0);
    let odd = app.odd.is_some_and(|(p, from)| p == pid && count >= from);
    let mut rgba = Vec::new();
    for y in 0..10u32 {
        for x in 0..20u32 {
            let c = if app.flat {
                0
            } else if y == 9 {
                // Another frame in each copy and at each moment.
                (f.now.as_millis() as u32 / 7 + pid * 50 + x * 12) as u8
            } else if x < 10 {
                (count * 20) as u8
            } else if odd {
                30
            } else {
                200
            };
            rgba.extend([c, c, c, 255]);
        }
    }
    Ok(Image {
        width: 20,
        height: 10,
        rgba,
    })
}

/// A session with these copies of the app, which are side by side.
fn session(copies: &[(&str, &str, u32)]) -> (Fake, Shared) {
    let runs = copies.iter().map(|(id, label, pid)| {
        let mut r = run(id, Some(label), *pid);
        r.own_input =
            serde_json::from_value(json!([{ "pid": pid, "read_through": ["messages"] }])).unwrap();
        r
    });
    let windows = copies.iter().enumerate().map(|(i, (_, _, pid))| {
        let mut w = window(*pid as isize + 100, *pid, "Menu - 60 FPS");
        move_to(&mut w, i as i32 * 900, 0);
        w
    });
    let mut f = Fake::new(world(runs.collect(), windows.collect()));
    let app = Shared::default();
    let shown = app.clone();
    f.paint = Some(Rc::new(move |f, hwnd| paint(&shown.borrow(), f, hwnd)));
    let state = app.clone();
    f.react = Some(Rc::new(move |f, op, pid| {
        let mut app = state.borrow_mut();
        app.log.push((f.now.as_millis() as u64, pid, op.into()));
        let load = *app.load.get(&pid).unwrap_or(&20);
        let state = state.clone();
        retitle(f, pid, "Loading");
        f.after(load, move |f| {
            *state.borrow_mut().count.entry(pid).or_default() += 1;
            retitle(f, pid, "Level 1 - 58 FPS");
        });
    }));
    (f, app)
}

fn retitle(f: &mut Fake, pid: u32, title: &str) {
    let of_pid = |w: &&mut WindowInfo| w.pid == pid;
    if let Some(w) = f.world.windows.iter_mut().find(of_pid) {
        w.title = title.into();
    }
}

fn three() -> (Fake, Shared) {
    session(&[
        (IDS[0], "game", A),
        (IDS[1], "game@b", B),
        ("r5-3", "game@c", C),
    ])
}

/// Records these requests, with the pause before each, in a copy that is
/// alone.
fn record(steps: Vec<(u64, Value)>) -> Recording {
    let (mut f, _) = session(&[("r1-1", "game", 77)]);
    let mut rec = Recording::default();
    for (gap, mut step) in steps {
        step["run_id"] = "r1-1".into();
        rec.add(&mut f, gap, step);
    }
    rec
}

fn click(x: i32) -> Value {
    json!({ "op": "click", "x": x, "y": 50, "client_area": true })
}

fn key(op: &str) -> Value {
    match op {
        "key_up" => json!({ "op": op, "keys": ["W"] }),
        _ => json!({ "op": op, "keys": ["W"], "lease_ms": 60_000 }),
    }
}

/// Four clicks, far enough apart.
fn four_clicks() -> Recording {
    record((1..=4).map(|i| (500, click(i * 10))).collect())
}

fn options() -> Options {
    Options {
        masks: vec![ANIMATED.into()],
        ..Options::default()
    }
}

struct Outcome {
    trace: Trace,
    plan: Plan,
    rules: Rules,
}

fn shadow_while(
    on: &mut Fake,
    rec: &Recording,
    opts: &Options,
    interrupted: &dyn Fn() -> bool,
) -> Outcome {
    let rules = Rules::new(opts, &ShadowSection::default()).unwrap();
    let plan = plan(rec.0.clone()).unwrap();
    let ids = IDS.map(str::to_string);
    let trace = compare(on, PORT, ids, &plan, Path::new(""), &rules, interrupted);
    Outcome { trace, plan, rules }
}

fn shadow(on: &mut Fake, rec: &Recording, opts: &Options) -> Outcome {
    shadow_while(on, rec, opts, &|| false)
}

impl Outcome {
    fn difference(&self) -> &Difference {
        match &self.trace.verdict {
            Verdict::Different(d) => d,
            other => panic!("{other:?}"),
        }
    }

    fn reason(&self) -> (Reason, usize) {
        match &self.trace.verdict {
            Verdict::NotComparable { reason, step, .. } => (*reason, *step),
            other => panic!("{other:?}"),
        }
    }

    fn equal(&self) {
        let v = &self.trace.verdict;
        assert!(matches!(v, Verdict::Equal), "{v:?}");
    }

    fn report(&self, on: &Fake) -> Value {
        let copy = |id: &str| on.world.run(id).unwrap().clone();
        let file = Path::new("steps.jsonl");
        report::report(file, &IDS.map(copy), &self.plan, &self.rules, &self.trace)
    }
}

/// What a process got: the operations and where the mouse was.
fn got(on: &Fake, pid: u32) -> Vec<(String, Option<(i32, i32)>)> {
    let of_pid = on.got.iter().filter(|g| g.1 == pid);
    of_pid.map(|(op, _, at)| (op.clone(), *at)).collect()
}

fn ops(on: &Fake, pid: u32) -> Vec<String> {
    got(on, pid).into_iter().map(|g| g.0).collect()
}

#[test]
fn copies_with_animation_and_uneven_loads_are_equal() {
    let rec = four_clicks();
    for (a, b) in [(0, 9000), (9000, 0), (20, 20), (3000, 450)] {
        let (mut on, app) = three();
        app.borrow_mut().load = [(A, a), (B, b)].into();
        let out = shadow(&mut on, &rec, &options());
        out.equal();
        // Every step reached each copy once, at its own place, and only them.
        let wanted: Vec<_> = (1..=4)
            .map(|i| ("click".to_string(), Some((i * 10, 50))))
            .collect();
        assert_eq!(got(&on, A), wanted);
        assert_eq!(got(&on, B), wanted);
        assert!(got(&on, C).is_empty());
        let report = out.report(&on);
        assert_eq!(report["outcome"], "equal");
        // The start, and after each of the four steps.
        assert_eq!(report["equal_checkpoints"], 5);
        let left_out = report["not_compared"].to_string();
        assert!(left_out.contains(ANIMATED), "{left_out}");
        assert_eq!(exit_code(&report), 0);
        assert!(render_text(&report).starts_with("Equal: 4 steps"));
    }
    // Without the ignored region, the animation is a difference.
    let (mut on, _) = three();
    let out = shadow(&mut on, &rec, &Options::default());
    let d = out.difference();
    assert_eq!((d.kind, d.step), (Kind::Image, 0));
    assert!(on.got.is_empty());
}

#[test]
fn a_change_in_one_copy_is_found_at_its_step() {
    let rec = four_clicks();
    for (pid, at) in [(B, 1), (B, 2), (B, 4), (A, 3)] {
        let (mut on, app) = three();
        app.borrow_mut().odd = Some((pid, at));
        app.borrow_mut().load = [(A, 20), (B, 2000)].into();
        let out = shadow(&mut on, &rec, &options());
        let d = out.difference();
        let step = at as usize;
        assert_eq!((d.kind, d.step), (Kind::Image, step));
        assert_eq!(d.last_equal_step, Some(step - 1));
        // Half of what counts is another color.
        let ratio = d.image.as_ref().unwrap().changed_ratio;
        assert!((0.4..0.6).contains(&ratio), "{ratio}");
        // Nothing more was sent.
        assert_eq!(got(&on, A).len(), step);
        assert_eq!(got(&on, B).len(), step);
        let report = out.report(&on);
        assert_eq!(exit_code(&report), 1);
        assert_eq!(report["difference"]["action"]["op"], "click");
    }
}

/// The folder in `root` of two copies that differ after the third click.
pub fn keep_a_difference(root: &Path) -> PathBuf {
    let (mut on, app) = three();
    app.borrow_mut().odd = Some((B, 3));
    let out = shadow(&mut on, &four_clicks(), &options());
    let mut report = out.report(&on);
    evidence::keep(root, &mut report, &out.plan, &out.rules, &out.trace);
    PathBuf::from(report["evidence"]["folder"].as_str().expect("a folder"))
}

#[test]
fn the_first_difference_is_kept_in_a_new_folder() {
    let root = std::env::temp_dir().join(format!("vink-shadow-test-{}", std::process::id()));
    let (mut on, app) = three();
    app.borrow_mut().odd = Some((B, 3));
    let out = shadow(&mut on, &four_clicks(), &options());
    let mut folders = Vec::new();
    for _ in 0..2 {
        let mut report = out.report(&on);
        evidence::keep(&root, &mut report, &out.plan, &out.rules, &out.trace);
        let folder = report["evidence"]["folder"].as_str().expect("a folder");
        let folder = PathBuf::from(folder);
        for name in ["a.png", "b.png", "diff.png"] {
            let img = load_png(&folder.join(name)).unwrap();
            assert_eq!((img.width, img.height), (20, 10));
        }
        assert!(folder.join("side-by-side.png").is_file());
        assert_eq!(report["evidence"]["files"]["b"]["after_step"], 3);
        let read = |name: &str| -> Value {
            serde_json::from_str(&std::fs::read_to_string(folder.join(name)).unwrap()).unwrap()
        };
        let actions = read("actions.json");
        assert_eq!(actions.as_array().unwrap().len(), 3);
        assert_eq!(actions[2]["step"], 3);
        assert_eq!(actions[2]["request"]["x"], 30);
        assert_eq!(actions[2]["sent_to"], json!(["a", "b"]));
        assert_eq!(read("report.json")["difference"]["step"], 3);
        assert!(render_text(&report).contains("Different after step 3, image"));
        folders.push(folder);
    }
    assert_ne!(folders[0], folders[1]);
    // A folder that cannot be made does not lose the verdict.
    let mut report = out.report(&on);
    let file = folders[0].join("a.png");
    evidence::keep(&file, &mut report, &out.plan, &out.rules, &out.trace);
    assert!(report["evidence"]["error"].is_string());
    assert_eq!(report["outcome"], "different");
    std::fs::remove_dir_all(&root).unwrap();
}

/// Makes `f` happen a moment after process `pid` got its input number `n`.
fn after_input(on: &mut Fake, pid: u32, n: usize, f: impl Fn(&mut Fake) + 'static) {
    let (then, f) = (on.react.take().unwrap(), Rc::new(f));
    on.react = Some(Rc::new(move |on, op, p| {
        then(on, op, p);
        if p == pid && got(on, p).len() == n {
            let f = f.clone();
            on.after(50, move |on| f(on));
        }
    }));
}

fn crash(on: &mut Fake, id: &str) {
    on.end_run(id);
    let run = on.world.runs.iter_mut().find(|r| r.run_id == id).unwrap();
    run.crash = Some(
        serde_json::from_value(json!({
            "pid": 0,
            "process_name": "game.exe",
            "exception_code": "0xC0000005",
            "summary": "EXCEPTION_ACCESS_VIOLATION",
            "source": "debugger",
            "at_ms": 0,
        }))
        .unwrap(),
    );
}

#[test]
fn windows_crashes_hangs_and_answers_are_differences_too() {
    let rec = four_clicks();

    // Another window.
    let (mut on, _) = three();
    after_input(&mut on, B, 2, |on| {
        let mut w = window(900, B, "Save failed");
        move_to(&mut w, 900, 700);
        on.open(w);
    });
    let out = shadow(&mut on, &rec, &options());
    let d = out.difference();
    assert_eq!((d.kind, d.step), (Kind::Window, 2));
    assert!(d.b.contains("Save failed") && !d.a.contains("Save failed"));

    // Another size.
    let (mut on, _) = three();
    after_input(&mut on, B, 2, |on| {
        let w = on.world.windows.iter_mut().find(|w| w.pid == B).unwrap();
        w.client_width += 1;
    });
    let out = shadow(&mut on, &rec, &options());
    let d = out.difference();
    assert_eq!((d.kind, d.step), (Kind::Window, 2));
    assert_eq!([&*d.a, &*d.b], ["800x600", "801x600"]);

    // A crash.
    let (mut on, _) = three();
    after_input(&mut on, B, 2, |on| crash(on, IDS[1]));
    let out = shadow(&mut on, &rec, &options());
    let d = out.difference();
    assert_eq!((d.kind, d.step), (Kind::Error, 2));
    assert!(d.b.contains("ACCESS_VIOLATION"), "{}", d.b);
    assert_eq!(got(&on, A).len(), 2);
    // The picture of a is of now, that of b the last one there was.
    let frames = &out.trace.frames;
    assert_eq!(frames[0].as_ref().unwrap().step, 2);
    assert!(frames[1].is_some());

    // A hang.
    let (mut on, _) = three();
    after_input(&mut on, A, 3, |on| on.world.runs[0].hung = true);
    let out = shadow(&mut on, &rec, &options());
    let d = out.difference();
    assert_eq!((d.kind, d.step), (Kind::Error, 3));
    assert_eq!([&*d.a, &*d.b], ["not responding", "running"]);
}

fn button(name: &str) -> Value {
    json!({
        "depth": 1, "name": name, "type": "button",
        "center_x": 30, "center_y": 40, "enabled": true
    })
}

#[test]
fn another_control_is_a_difference_and_a_shared_mouse_is_refused() {
    let (mut f, _) = session(&[("r1-1", "game", 77)]);
    f.controls.insert(177, vec![button("Start")]);
    let mut rec = Recording::default();
    let start = json!({ "op": "ui_act", "name": "Start", "run_id": "r1-1" });
    rec.add(&mut f, 500, start);

    let (mut on, _) = three();
    on.controls.insert(111, vec![button("Start")]);
    on.controls.insert(112, vec![button("Start")]);
    shadow(&mut on, &rec, &options()).equal();

    // Only b has another one there: neither gets the step.
    let (mut on, _) = three();
    on.controls.insert(111, vec![button("Start")]);
    on.controls.insert(112, vec![button("Begin")]);
    let out = shadow(&mut on, &rec, &options());
    let d = out.difference();
    assert_eq!((d.kind, d.step), (Kind::Response, 1));
    assert_eq!(d.a, "as recorded");
    assert!(on.got.is_empty());

    // The agent clicked it with the session's mouse.
    let (mut on, _) = three();
    on.plain_controls = true;
    on.controls.insert(111, vec![button("Start")]);
    on.controls.insert(112, vec![button("Start")]);
    let out = shadow(&mut on, &rec, &options());
    assert_eq!(out.reason(), (Reason::SharedInput, 1));
    assert!(got(&on, B).is_empty());
}

#[test]
fn a_step_that_neither_can_do_is_no_difference() {
    let (mut f, _) = session(&[("r1-1", "game", 77)]);
    f.controls.insert(177, vec![button("Start")]);
    let mut rec = Recording::default();
    let mut first = click(10);
    first["run_id"] = "r1-1".into();
    rec.add(&mut f, 500, first);
    let start = json!({ "op": "ui_act", "name": "Start", "run_id": "r1-1" });
    rec.add(&mut f, 500, start);
    let (mut on, _) = three();
    on.controls.insert(111, vec![button("Begin")]);
    on.controls.insert(112, vec![button("Begin")]);
    let out = shadow(&mut on, &rec, &options());
    assert_eq!(out.reason(), (Reason::BothDeviate, 2));
    assert_eq!(ops(&on, A), ["click"]);
    assert_eq!(ops(&on, B), ["click"]);
    assert_eq!(exit_code(&out.report(&on)), 2);

    // Only b does: that is one, after the first step.
    let (mut on, app) = three();
    app.borrow_mut().load = [(B, 60_000)].into();
    let began = on.now;
    let out = shadow(&mut on, &four_clicks(), &options());
    let d = out.difference();
    assert_eq!((d.kind, d.step), (Kind::Window, 1));
    assert!(d.b.contains("Loading"), "{}", d.b);
    // It waited for the 15 seconds it had, and not much more.
    let waited = (on.now - began).as_millis();
    assert!((15_000..18_000).contains(&waited), "{waited}");

    // With a shorter deadline, sooner.
    let (mut on, app) = three();
    app.borrow_mut().load = [(B, 60_000)].into();
    let began = on.now;
    let opts = Options {
        timeout_ms: Some(2000),
        ..options()
    };
    let out = shadow(&mut on, &four_clicks(), &opts);
    assert_eq!(out.difference().step, 1);
    assert!((on.now - began).as_millis() < 5000);
}

/// A click, then W and a gamepad button down, and a click with both held.
fn holding() -> Recording {
    let pad = json!({
        "op": "gamepad", "hold": true, "lease_ms": 60_000,
        "steps": [{ "buttons": ["a"], "hold_ms": 50, "delay_ms": 0 }],
    });
    record(vec![
        (500, click(10)),
        (500, key("key_down")),
        (100, pad),
        (3000, click(20)),
        (500, key("key_up")),
        (500, click(30)),
    ])
}

/// The requests that let go of something, by run.
fn let_go(on: &Fake, id: &str) -> Vec<&'static str> {
    let of_run = |r: &AgentRequest| match r {
        AgentRequest::KeyUp { run_id, .. } if run_id.as_deref() == Some(id) => Some("key_up"),
        AgentRequest::Gamepad {
            run_id,
            reset: true,
            ..
        } if run_id.as_deref() == Some(id) => Some("pad"),
        _ => None,
    };
    on.sent.iter().filter_map(of_run).collect()
}

/// Every request that presses something names its copy, and goes up if vink
/// ends.
fn assert_held_safely(on: &Fake) {
    for req in &on.sent {
        match req {
            AgentRequest::KeyDown {
                run_id,
                release_on_disconnect,
                ..
            }
            | AgentRequest::Gamepad {
                run_id,
                release_on_disconnect,
                ..
            } => {
                assert!(run_id.is_some() && *release_on_disconnect, "{req:?}");
            }
            AgentRequest::KeyUp { run_id, .. } => assert!(run_id.is_some(), "{req:?}"),
            _ => {}
        }
    }
}

#[test]
fn when_one_closes_nothing_more_is_sent_and_both_let_go() {
    let rec = holding();
    // It closes by itself while both hold the key and the button.
    for (closed, open, pid) in [(1, 0, A), (0, 1, B)] {
        let (mut on, _) = three();
        let of = if closed == 1 { B } else { A };
        after_input(&mut on, of, 3, move |on| {
            on.after(1000, move |on| on.end_run(IDS[closed]));
        });
        let out = shadow(&mut on, &rec, &options());
        let d = out.difference();
        assert_eq!((d.kind, d.step), (Kind::Error, 3), "{closed}");
        let report = out.report(&on);
        let last = report["steps"].as_array().unwrap().last().unwrap();
        assert_eq!(last["checkpoint"], "not reached");
        // Only what lets go came after the two presses.
        let mut got = ops(&on, pid);
        assert_eq!(got.split_off(3).len(), 2);
        assert_eq!(got, ["click", "key_down", "gamepad"]);
        let mut up = let_go(&on, IDS[open]);
        up.sort_unstable();
        assert_eq!(up, ["key_up", "pad"]);
        // What is gone holds nothing. Its release would reach other apps.
        assert!(let_go(&on, IDS[closed]).is_empty());
        assert!(got_nobody(&on));
        assert_held_safely(&on);
        assert!(got_by_c(&on).is_empty());
    }

    // The click closes it: the other one gets that click too, and no more.
    for (closed, open, pid) in [(1, 0, A), (0, 1, B)] {
        let (mut on, _) = three();
        let of = if closed == 1 { B } else { A };
        after_input(&mut on, of, 4, move |on| on.end_run(IDS[closed]));
        let out = shadow(&mut on, &rec, &options());
        let d = out.difference();
        assert_eq!((d.kind, d.step), (Kind::Error, 4), "{closed}");
        let clicks = ops(&on, pid).iter().filter(|o| *o == "click").count();
        assert_eq!(clicks, 2);
        assert_eq!(let_go(&on, IDS[open]).len(), 2);
        assert!(let_go(&on, IDS[closed]).is_empty());
        assert!(got_nobody(&on));
    }
}

fn got_by_c(on: &Fake) -> Vec<String> {
    ops(on, C)
}

/// No release went to every app, as one without a window does.
fn got_nobody(on: &Fake) -> bool {
    on.got.iter().all(|g| g.1 != 0)
}

#[test]
fn both_let_go_when_a_person_or_the_user_stops_it() {
    let rec = holding();

    // Ctrl+C in the three seconds before the click.
    let (mut on, _) = three();
    let stop = Rc::new(Cell::new(false));
    let set = stop.clone();
    let at = Rc::new(Cell::new(Duration::ZERO));
    let noted = at.clone();
    after_input(&mut on, B, 3, move |on| {
        let (set, noted) = (set.clone(), noted.clone());
        on.after(1000, move |on| {
            set.set(true);
            noted.set(on.now);
        });
    });
    let out = shadow_while(&mut on, &rec, &options(), &|| stop.get());
    assert_eq!(out.reason(), (Reason::Interrupted, 3));
    assert!(on.now - at.get() < Duration::from_millis(200));
    for (id, pid) in IDS.into_iter().zip([A, B]) {
        assert_eq!(let_go(&on, id).len(), 2, "{id}");
        assert!(ops(&on, pid).iter().filter(|o| *o == "click").count() == 1);
    }
    let report = out.report(&on);
    assert_eq!(report["outcome"], "not_comparable");
    assert_eq!(report["released"]["a"].as_array().unwrap().len(), 2);
    assert_eq!(report["released"]["b"].as_array().unwrap().len(), 2);
    assert!(report.get("not_released").is_none());

    // The time for all of it is over.
    let (mut on, _) = three();
    let opts = Options {
        max_ms: Some(4000),
        ..options()
    };
    let out = shadow(&mut on, &rec, &opts);
    assert_eq!(out.reason().0, Reason::TimeUp);
    assert!(on.now < Duration::from_millis(4300), "{:?}", on.now);
    assert!(IDS.iter().all(|id| let_go(&on, id).len() == 2));

    // A person takes b. The agent let go of what b held.
    let (mut on, _) = three();
    after_input(&mut on, B, 3, |on| {
        on.after(1000, |on| {
            let b = on.world.runs.iter_mut().find(|r| r.run_id == IDS[1]);
            b.unwrap().controller = Some(Controller::Person);
        });
    });
    let out = shadow(&mut on, &rec, &options());
    assert_eq!(out.reason(), (Reason::PersonInControl, 3));
    assert_eq!(let_go(&on, IDS[0]).len(), 2);
    assert_eq!(ops(&on, B), ["click", "key_down", "gamepad"]);
}

#[test]
fn a_key_is_held_as_long_in_both() {
    let rec = record(vec![(500, key("key_down")), (800, key("key_up"))]);
    let (mut on, app) = three();
    // Each request takes a while.
    let then = on.react.take().unwrap();
    on.react = Some(Rc::new(move |on, op, pid| {
        then(on, op, pid);
        on.now += Duration::from_millis(70);
    }));
    shadow(&mut on, &rec, &options()).equal();
    let log = &app.borrow().log;
    let held = |pid: u32| {
        let of_pid: Vec<_> = log.iter().filter(|l| l.1 == pid).collect();
        assert_eq!(of_pid.len(), 2);
        assert_eq!([&*of_pid[0].2, &*of_pid[1].2], ["key_down", "key_up"]);
        of_pid[1].0 - of_pid[0].0
    };
    assert_eq!((held(A), held(B)), (870, 870));
}

#[test]
fn both_closing_at_the_end_is_equal_and_before_it_is_not_comparable() {
    let close_both = |on: &mut Fake, n: usize| {
        after_input(on, A, n, |on| on.end_run(IDS[0]));
        after_input(on, B, n, |on| on.after(900, |on| on.end_run(IDS[1])));
    };
    let (mut on, _) = three();
    close_both(&mut on, 4);
    let out = shadow(&mut on, &four_clicks(), &options());
    out.equal();
    assert!(out.report(&on)["limits"].to_string().contains("closed"));

    let (mut on, _) = three();
    close_both(&mut on, 2);
    let out = shadow(&mut on, &four_clicks(), &options());
    assert_eq!(out.reason(), (Reason::BothClosed, 2));

    // Not in the same way.
    let (mut on, _) = three();
    close_both(&mut on, 4);
    on.world.runs[1].exit_code = Some(3);
    let out = shadow(&mut on, &four_clicks(), &options());
    assert_eq!(out.difference().kind, Kind::Error);

    // Both crash: they are the same, and nothing to be happy about.
    let (mut on, _) = three();
    after_input(&mut on, A, 4, |on| crash(on, IDS[0]));
    after_input(&mut on, B, 4, |on| crash(on, IDS[1]));
    let out = shadow(&mut on, &four_clicks(), &options());
    assert_eq!(out.reason().0, Reason::BothCrashed);
}

#[test]
fn without_pictures_nothing_is_equal() {
    let rec = four_clicks();
    // One cannot be captured at all.
    let (mut on, app) = three();
    app.borrow_mut().no_picture = Some(B);
    let out = shadow(&mut on, &rec, &options());
    assert_eq!(out.reason(), (Reason::Incomplete, 0));
    assert!(on.got.is_empty());
    let root = std::env::temp_dir().join(format!("vink-shadow-none-{}", std::process::id()));
    let mut report = out.report(&on);
    evidence::keep(&root, &mut report, &out.plan, &out.rules, &out.trace);
    assert_eq!(report["outcome"], "not_comparable");
    assert!(report["evidence"]["files"]["a"].is_object());
    assert!(report["evidence"]["files"]["b"].is_null());
    std::fs::remove_dir_all(&root).unwrap();

    // It fails from the second step on.
    let (mut on, app) = three();
    let state = app.clone();
    after_input(&mut on, A, 2, move |_| {
        state.borrow_mut().no_picture = Some(A)
    });
    let out = shadow(&mut on, &rec, &options());
    assert_eq!(out.reason(), (Reason::Incomplete, 2));

    // It fails for a moment.
    let (mut on, app) = three();
    app.borrow_mut().no_picture = Some(B);
    let state = app.clone();
    on.after(3000, move |_| state.borrow_mut().no_picture = None);
    shadow(&mut on, &rec, &options()).equal();

    // Only one color, in all of them.
    let (mut on, app) = three();
    app.borrow_mut().flat = true;
    let opts = Options {
        masks: vec![],
        ..options()
    };
    let out = shadow(&mut on, &rec, &opts);
    assert_eq!(out.reason().0, Reason::FlatPictures);

    // All of it ignored.
    let (mut on, _) = three();
    let opts = Options {
        masks: vec!["0,0,20,10".into()],
        ..options()
    };
    let out = shadow(&mut on, &rec, &opts);
    assert_eq!(out.reason().0, Reason::Incomplete);

    // Not asked for: the rest is compared, and the result says so.
    let (mut on, app) = three();
    app.borrow_mut().no_picture = Some(B);
    let opts = Options {
        no_image: true,
        ..options()
    };
    let out = shadow(&mut on, &rec, &opts);
    out.equal();
    let report = out.report(&on);
    assert!(report["compared"]["image"].is_null());
    assert!(report["not_compared"].to_string().contains("no_image"));
}

#[test]
fn input_the_app_never_reads_is_not_equal() {
    let (mut on, _) = three();
    on.world.runs[1].own_input =
        serde_json::from_value(json!([{ "pid": B, "warning": "the app has read no input" }]))
            .unwrap();
    let out = shadow(&mut on, &four_clicks(), &options());
    assert_eq!(out.reason().0, Reason::InputNotRead);
}

#[test]
fn error_lines_count_when_asked() {
    let log = |log_errors: bool| {
        let (mut on, _) = three();
        // One from before, which does not count.
        on.stderr
            .insert(IDS[0].into(), vec!["error: no such driver".into()]);
        for (id, pid, ms) in [(IDS[0], A, 12), (IDS[1], B, 345)] {
            after_input(&mut on, pid, 2, move |on| {
                let line = format!("error: the frame took {ms} ms");
                on.stderr.entry(id.into()).or_default().push(line);
            });
        }
        after_input(&mut on, B, 3, |on| {
            let lines = on.stderr.get_mut(IDS[1]).unwrap();
            lines.push("error: texture not found".into());
        });
        let opts = Options {
            log_errors,
            ..options()
        };
        shadow(&mut on, &four_clicks(), &opts)
    };
    let out = log(true);
    let d = out.difference();
    assert_eq!((d.kind, d.step), (Kind::Error, 3));
    assert_eq!(d.a, "none");
    assert!(d.b.contains("texture not found"));
    let out = log(false);
    out.equal();
    let report = out.report(&three().0);
    assert!(report["not_compared"].to_string().contains("log_errors"));
}

#[test]
fn a_window_without_its_own_input_gets_nothing() {
    let (mut on, _) = three();
    // The run of b has a process that the shim is not in.
    on.world.runs[1].own_input[0].pid = 999;
    let out = shadow(&mut on, &four_clicks(), &options());
    assert_eq!(out.reason().0, Reason::SharedInput);
    assert!(got(&on, B).is_empty() && got_by_c(&on).is_empty());
    // The same in a: not even that one gets it.
    let (mut on, _) = three();
    on.world.runs[0].own_input[0].pid = 999;
    let out = shadow(&mut on, &four_clicks(), &options());
    assert_eq!(out.reason().0, Reason::SharedInput);
    assert!(on.got.is_empty());
}

#[test]
fn steps_in_a_burst_are_compared_at_its_end() {
    let rec = record(vec![
        (500, click(10)),
        (500, click(20)),
        (60, click(30)),
        (60, click(40)),
    ]);
    let opts = Options {
        burst_ms: Some(100),
        ..options()
    };
    let (mut on, app) = three();
    app.borrow_mut().odd = Some((B, 3));
    let out = shadow(&mut on, &rec, &opts);
    let d = out.difference();
    assert_eq!((d.step, d.last_equal_step), (4, Some(1)));
    let limits = out.report(&on)["limits"].to_string();
    assert!(limits.contains("steps [2, 3]"), "{limits}");
}

// Before anything is sent.

#[test]
fn copies_that_cannot_be_told_apart_or_driven_are_refused() {
    let recorded = RunRef {
        id: "r1-1".into(),
        label: Some("game".into()),
        instance: None,
        exe: "GAME.exe".into(),
    };
    let pick = |w: &World, instances: &[&str], run_ids: &[&str]| {
        let strings = |v: &[&str]| v.iter().map(|s| s.to_string()).collect();
        let opts = Options {
            instances: strings(instances),
            run_ids: strings(run_ids),
            ..options()
        };
        let profile = (!instances.is_empty()).then_some("game");
        choose(&w.runs, profile, &opts, &recorded)
            .map(|p| p.map(|r| r.run_id))
            .map_err(|e| format!("{e:#}"))
    };
    let (on, _) = three();
    let w = on.world;
    let ids = |v: [&str; 2]| Ok(v.map(str::to_string));
    assert_eq!(pick(&w, &["b"], &[]), ids(["r5-1", "r5-2"]));
    assert_eq!(pick(&w, &["c", "b"], &[]), ids(["r5-3", "r5-2"]));
    assert_eq!(pick(&w, &[], &["r5-2", "r5-3"]), ids(["r5-2", "r5-3"]));

    let refused = |w: &World, instances: &[&str], run_ids: &[&str], why: &str| {
        let e = pick(w, instances, run_ids).unwrap_err();
        assert!(e.contains(why), "{e}");
    };
    refused(&w, &[], &[], "");
    refused(&w, &[], &["r5-1"], "");
    refused(&w, &[], &["r5-1", "r5-1"], "");
    refused(&w, &[], &["r5-1", "r9-9"], "r9-9");
    refused(&w, &["x"], &[], "x");

    // Two that the name fits: the newest is not just taken.
    let mut two = w.clone();
    two.runs[2].label = Some("game@b".into());
    refused(&two, &["b"], &[], "--run");
    assert_eq!(pick(&two, &[], &["r5-1", "r5-3"]), ids(["r5-1", "r5-3"]));

    let mut shared = w.clone();
    shared.runs[1].own_input.clear();
    refused(&shared, &["b"], &[], "--input shim");

    let mut other = w.clone();
    other.runs[1].exe = r"C:\Games\editor.exe".into();
    refused(&other, &["b"], &[], "editor.exe");

    let mut person = w.clone();
    person.runs[0].controller = Some(Controller::Person);
    refused(&person, &["b"], &[], "A person has control of a");

    let mut closed = w.clone();
    closed.runs[1].running = false;
    refused(&closed, &[], &["r5-1", "r5-2"], "not running");
}

#[test]
fn steps_that_would_reach_both_are_refused() {
    let one = |step: Value| {
        let mut rec = record(vec![(500, click(10))]);
        let (mut f, _) = session(&[("r1-1", "game", 77)]);
        f.controls.insert(177, vec![button("Start")]);
        let req = serde_json::from_value(step).unwrap();
        let mut line = rec.0[0].clone();
        line.req = req;
        rec.0.push(line);
        plan(rec.0)
    };
    for (step, why) in [
        (json!({ "op": "exec", "command": "dir" }), "whole session"),
        (
            json!({ "op": "clipboard_set", "text": "a" }),
            "share the clipboard",
        ),
        (
            json!({ "op": "ui_act", "name": "Start", "action": "click", "run_id": "r1-1" }),
            "mouse that all apps share",
        ),
    ] {
        let e = format!("{:#}", one(step).unwrap_err());
        assert!(e.contains(why) && e.contains("step 2"), "{e}");
        assert!(e.contains("Nothing was sent"), "{e}");
    }
    for step in [
        json!({ "op": "stop", "run_id": "r1-1" }),
        json!({ "op": "kill", "pid": 77 }),
        json!({ "op": "wait_visual", "condition": "changed", "run_id": "r1-1" }),
    ] {
        let plan = one(step).unwrap();
        assert_eq!((plan.actions.len(), plan.skipped.len()), (1, 1));
        assert_eq!(plan.skipped[0]["step"], 2);
    }

    let lines = || four_clicks().0;
    let refused = |rec: Vec<Recorded>, why: &str| {
        let e = format!("{:#}", plan(rec).unwrap_err());
        assert!(e.contains(why), "{e}");
    };
    let mut old = lines();
    old[1].v = None;
    refused(old, "step 2 (click): an older vink");
    let mut unlinked = lines();
    unlinked[0].unlinked = Some("two copies were open".into());
    refused(unlinked, "two copies were open");
    let mut outside = lines();
    outside[3].target.as_mut().unwrap().run = None;
    refused(outside, "outside vink");
    let mut two = lines();
    two[2].target.as_mut().unwrap().run.as_mut().unwrap().id = "r1-2".into();
    refused(two, "steps for 2 runs");
    refused(vec![], "no step for an app");
    // What a person recorded at a view.
    let mut typed = lines();
    typed[1].blocked = Some(Blocked::HiddenText);
    refused(typed, "step 2 (click): what was typed here was left out");
    let mut marked = lines();
    let mut note = Recorded::new(0, 1, AgentRequest::Ping);
    note.note = Some(Note::Started);
    marked.insert(0, note);
    let marked = plan(marked).unwrap();
    assert_eq!(marked.actions.len(), 4);
    assert_eq!(
        (&marked.skipped[0]["step"], &marked.skipped[0]["op"]),
        (&json!(1), &json!("note"))
    );
    let mut all = lines();
    all.iter_mut().for_each(|r| r.v = None);
    all.extend(all.clone());
    refused(all, "and 3 more");

    // Letting go everywhere means in each copy here.
    let mut up = lines();
    up[3].req = serde_json::from_value(key("key_up")).unwrap();
    up[3].target = None;
    let up = plan(up).unwrap();
    let target = up.actions[3].rec.target.as_ref().unwrap();
    assert_eq!(target.run.as_ref(), Some(&up.run));
}

#[test]
fn flags_add_to_the_profile() {
    let raw = r#"
[app]
name = "game"
launch_exe = "game.exe"

[shadow]
ignore = ["0,0,100,20"]
threshold = 20
max_ratio = 0.05
timeout_ms = 30000
settle_ms = 900
"#;
    let profile: crate::profile::Profile = toml::from_str(raw).unwrap();
    let rules = Rules::new(&Options::default(), &profile.shadow).unwrap();
    assert_eq!(rules.threshold, 20);
    assert_eq!(rules.max_ratio, 0.05);
    assert_eq!(rules.timeout(), Duration::from_secs(30));
    assert_eq!(rules.settle, Duration::from_millis(900));
    assert_eq!(rules.ignore.len(), 1);
    assert_eq!(rules.limit, Some(Duration::from_millis(DEFAULT_MAX_MS)));

    let args = json!({
        "recording_path": "x.jsonl", "masks": ["1,2,3,4"], "threshold": 3,
        "any_title": true, "max_ms": 0,
    });
    let opts: Options = serde_json::from_value(args).unwrap();
    assert_eq!(opts.file, Path::new("x.jsonl"));
    let rules = Rules::new(&opts, &profile.shadow).unwrap();
    assert_eq!((rules.threshold, rules.ignore.len()), (3, 2));
    assert!(rules.any_title && rules.limit.is_none());

    for (mask, ratio) in [
        ("1,2,3", None),
        ("4294967295,0,2,2", None),
        ("1,2,3,4", Some(1.0)),
        ("1,2,3,4", Some(f64::NAN)),
    ] {
        let opts = Options {
            masks: vec![mask.into()],
            max_ratio: ratio,
            ..Options::default()
        };
        assert!(Rules::new(&opts, &ShadowSection::default()).is_err());
    }
}
