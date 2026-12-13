//! From a recording to a scenario that runs, with a simulated app.

use std::path::PathBuf;
use std::rc::Rc;

use serde_json::{Value, json};

use super::compile::{Options, convert};
use super::report::{StepReport, TestOptions};
use super::steps::{Context, run_steps};
use super::{Scenario, load};
use crate::imagediff::Image;
use crate::protocol::AgentRequest;
use crate::recorder::{Blocked, EndedBy, Note, Recorded};
use crate::replay::Session;
use crate::replay::fake::{Fake, PORT, Recording, move_to, run, window, world};

const EDITOR: isize = 101;

/// How the simulated app looks: where its window is, how far its contents are
/// from where they were, and what its button says.
#[derive(Clone, Copy)]
struct Look {
    at: (i32, i32),
    by: (i32, i32),
    save: &'static str,
    saved: &'static str,
    shape: bool,
}

const AS_RECORDED: Look = Look {
    at: (0, 0),
    by: (0, 0),
    save: "Save",
    saved: "Saved",
    shape: true,
};

fn control(name: &str, kind: &str, (x, y): (i32, i32), (width, height): (i32, i32)) -> Value {
    json!({
        "depth": 2, "name": name, "type": kind, "enabled": true,
        "x": x, "y": y, "width": width, "height": height,
        "center_x": x + width / 2, "center_y": y + height / 2,
    })
}

/// An app with a field, a button, a text to click, a drawing, and a line that
/// says what it did last.
fn app(look: Look) -> Fake {
    let mut f = Fake::new(world(
        vec![run("r1", Some("editor"), 11)],
        vec![window(EDITOR, 11, "Editor")],
    ));
    move_to(&mut f.world.windows[0], look.at.0, look.at.1);
    let (dx, dy) = look.by;
    let place = move |x: i32, y: i32| (x + dx, y + dy);
    f.controls.insert(
        EDITOR,
        vec![
            control("Main", "pane", (0, 0), (800, 600)),
            control("Name", "edit", place(100, 50), (200, 24)),
            control(look.save, "button", place(100, 100), (80, 24)),
            control("Open", "button", place(200, 100), (80, 24)),
            control("Open", "button", place(300, 100), (80, 24)),
        ],
    );
    let (x, y) = place(100, 300);
    f.lines.insert(
        EDITOR,
        vec![("Play level   Options", x, y), ("Ready", x, y + 100)],
    );
    f.paint = Some(Rc::new(move |_, _| {
        let mut img = Image {
            width: 800,
            height: 600,
            rgba: [30, 30, 30, 255].repeat(800 * 600),
        };
        let (left, top) = place(500, 400);
        for (a, b) in (0..20).flat_map(|a| (0..20).map(move |b| (a, b))) {
            if look.shape && a >= b {
                let i = ((top + b) * 800 + left + a) as usize * 4;
                img.rgba[i..i + 4].copy_from_slice(&[220, 40, 40, 255]);
            }
        }
        Ok(img)
    }));
    let save = place(100, 100);
    f.react = Some(Rc::new(move |f, op, _| {
        let at = f.got.last().and_then(|g| g.2).unwrap_or_default();
        let inside = (save.0..save.0 + 80).contains(&at.0) && (save.1..save.1 + 24).contains(&at.1);
        if op == "click" && inside {
            f.lines.get_mut(&EDITOR).unwrap()[1].0 = look.saved;
        }
    }));
    f
}

/// A folder of its own for each test.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("vink-made-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn convert(
        &self,
        s: &mut Fake,
        rec: &Recording,
        opts: &Options,
    ) -> Result<(Value, String), String> {
        let env = |name: &str| (name == "DEMO_TEXT_1").then(|| SECRET.to_string());
        let file = self.0.join("demo.jsonl");
        let report = convert(s, &file, &rec.0, opts, &env).map_err(|e| format!("{e:#}"))?;
        Ok((report, self.text("demo.toml")))
    }

    fn text(&self, name: &str) -> String {
        std::fs::read_to_string(self.0.join(name)).unwrap()
    }

    /// Runs the scenario with `s`. `secret`: what the variable has.
    fn run(&self, s: &mut Fake, secret: Option<&str>) -> Vec<StepReport> {
        let scenario = load(&self.0.join("demo.toml")).unwrap();
        self.steps(s, &scenario, secret)
    }

    fn steps(&self, s: &mut Fake, scenario: &Scenario, secret: Option<&str>) -> Vec<StepReport> {
        let opts = TestOptions {
            port: PORT,
            update_baselines: false,
            artifacts: self.0.join("artifacts"),
        };
        let cx = Context {
            opts: &opts,
            port: PORT,
            folder: self.0.clone(),
            artifacts: self.0.join("artifacts"),
            env: &|_| secret.map(str::to_string),
        };
        let (steps, passed, _) = run_steps(s, scenario, &cx);
        assert_eq!(passed, steps.last().is_none_or(|s| s.ok));
        steps
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn learn() -> Options {
    Options {
        learn: true,
        ..Default::default()
    }
}

/// The step that failed, from 1, and what it said.
fn failure(steps: &[StepReport]) -> (usize, &str, &str) {
    let last = steps.last().unwrap();
    assert!(!last.ok, "it passed: {steps:#?}");
    (last.index, &last.name, last.message.as_deref().unwrap())
}

fn passes(steps: &[StepReport]) {
    let last = steps.last().unwrap();
    assert!(last.ok, "{last:#?}");
}

fn click(x: i32, y: i32) -> Value {
    json!({
        "op": "click", "x": x, "y": y, "client_area": true, "relative_to_process": "game.exe"
    })
}

fn typed(text: &str) -> Value {
    json!({ "op": "type_text", "text": text, "focus_process": "game.exe" })
}

/// The same line of the recording, as a step that waits for `checks`.
fn check(rec: &mut Recording, checks: Value) {
    let last = rec.0.last().unwrap().clone();
    let mut l = Recorded::new(last.t_ms + 10, PORT, AgentRequest::Ping);
    l.target = last.target;
    l.wait = serde_json::from_value(checks).unwrap();
    rec.0.push(l);
}

/// Fills in the field, plays with the rest and saves.
fn demo() -> Recording {
    let mut f = app(AS_RECORDED);
    let mut rec = Recording::default();
    rec.add(&mut f, 100, click(150, 60));
    rec.add(&mut f, 100, typed("hello"));
    rec.add(&mut f, 900, click(120, 305));
    rec.add(&mut f, 900, click(515, 405));
    rec.add(&mut f, 900, click(250, 110));
    rec.add(&mut f, 900, click(130, 110));
    check(
        &mut rec,
        json!([{ "on": "text", "text": "Saved", "timeout_ms": 2000 }]),
    );
    rec
}

const DEMO: &str = r#"# Made from demo.jsonl by `vink record to-scenario`. Change what you need.
# The app has to be open: the recording does not start it.
name = "demo"

[target]
process = "game.exe"
client_area = true

[options]
settle_ms = 500

[[steps]]
label = "click \"Name\""
do = "click"
on = { name = "Name", type = "edit", exact = true }

[[steps]]
label = "type \"hello\""
do = "type"
text = "hello"

[[steps]]
label = "click \"Play level\""
do = "click"
on = { text = "Play level" }

[[steps]]
label = "click what demo.step-04.png shows"
do = "click"
on = { image = "demo.step-04.png" }

[[steps]]
label = "click \"Save\""
do = "click"
on = { name = "Save", type = "button", exact = true }

[[steps]]
label = "expect the text \"Saved\""
do = "expect_text"
text = "Saved"
timeout_ms = 2000
"#;

/// The demo without the click on one of two equal buttons, which has no
/// anchor.
fn demo_with_anchors() -> Recording {
    let mut rec = demo();
    rec.0.remove(4);
    rec
}

#[test]
fn a_recording_becomes_a_scenario_that_finds_everything_where_it_is_now() {
    let dir = Folder::new("round");
    let rec = demo_with_anchors();
    let (report, text) = dir.convert(&mut app(AS_RECORDED), &rec, &learn()).unwrap();
    assert_eq!(text, DEMO);
    assert_eq!(
        report["found_by"],
        json!({ "control": 2, "image": 1, "text": 1 })
    );
    assert_eq!(report["to_fill_in"], json!([]));
    assert!(report.get("learned_until").is_none(), "{report:#}");

    passes(&dir.run(&mut app(AS_RECORDED), None));
    // Another place for the window, and for everything in it.
    let mut moved = app(Look {
        at: (640, 210),
        by: (37, 90),
        ..AS_RECORDED
    });
    passes(&dir.run(&mut moved, None));
    let clicks: Vec<_> = moved.got.iter().filter_map(|g| g.2).collect();
    assert_eq!(clicks[0], (200 + 37, 62 + 90));
    assert_eq!(clicks[3], (140 + 37, 112 + 90));
    // The picture is of what is around the point.
    assert_eq!(clicks[2], (515 + 37, 405 + 90));
}

#[test]
fn it_fails_at_the_step_that_the_app_changed() {
    let dir = Folder::new("changed");
    dir.convert(&mut app(AS_RECORDED), &demo_with_anchors(), &learn())
        .unwrap();
    let mut other = app(Look {
        save: "Store",
        ..AS_RECORDED
    });
    let steps = dir.run(&mut other, None);
    let (step, name, why) = failure(&steps);
    assert_eq!((step, name), (5, "click \"Save\""));
    assert_eq!(
        why,
        "Expected a button named \"Save\", found no such control"
    );

    let mut other = app(Look {
        shape: false,
        ..AS_RECORDED
    });
    let steps = dir.run(&mut other, None);
    let (step, _, why) = failure(&steps);
    assert_eq!(step, 4);
    assert!(why.contains("what demo.step-04.png shows"), "{why}");

    let mut other = app(Look {
        saved: "No space left",
        ..AS_RECORDED
    });
    let steps = dir.run(&mut other, None);
    let (step, name, why) = failure(&steps);
    assert_eq!((step, name), (6, "expect the text \"Saved\""));
    assert!(why.contains("No space left"), "{why}");
}

#[test]
fn without_learning_clicks_are_by_position() {
    let dir = Folder::new("position");
    let (report, text) = dir
        .convert(&mut Fake::default(), &demo(), &Options::default())
        .unwrap();
    assert_eq!(report["found_by"], json!({ "position": 5 }));
    assert!(text.contains("--learn"), "{text}");
    let step = "# By position.\n[[steps]]\nlabel = \"click 130, 110\"\ndo = \"click\"\non = { x = 130, y = 110, window = [800, 600] }\n";
    assert!(text.contains(step), "{text}");

    let mut moved = app(Look {
        at: (300, 200),
        ..AS_RECORDED
    });
    let scenario = load(&dir.0.join("demo.toml")).unwrap();
    passes(&dir.steps(&mut moved, &scenario, None));
    moved.world.windows[0].client_width = 900;
    let steps = dir.steps(&mut moved, &scenario, None);
    let (step, _, why) = failure(&steps);
    assert_eq!(step, 1);
    assert_eq!(why, "Expected a client area of 800x600, found 900x600");
}

#[test]
fn what_is_not_the_only_one_is_no_anchor() {
    let dir = Folder::new("twice");
    let (report, text) = dir
        .convert(&mut app(AS_RECORDED), &demo(), &learn())
        .unwrap();
    assert_eq!(report["found_by"]["position"], 1);
    assert!(
        text.contains("# By position: nothing there tells it from the rest of the window.\n"),
        "{text}"
    );
}

#[test]
fn the_same_recording_gives_the_same_file_and_overwrites_nothing() {
    let dir = Folder::new("same");
    let rec = demo();
    let (_, first) = dir.convert(&mut app(AS_RECORDED), &rec, &learn()).unwrap();
    let image = std::fs::read(dir.0.join("demo.step-04.png")).unwrap();
    let why = dir
        .convert(&mut app(AS_RECORDED), &rec, &learn())
        .unwrap_err();
    assert!(why.contains("--force"), "{why}");
    // A picture is a file of somebody too.
    std::fs::remove_file(dir.0.join("demo.toml")).unwrap();
    let why = dir
        .convert(&mut app(AS_RECORDED), &rec, &learn())
        .unwrap_err();
    assert!(
        why.contains("demo.step-04.png") && !dir.0.join("demo.toml").exists(),
        "{why}"
    );
    let force = Options {
        force: true,
        ..learn()
    };
    let (_, second) = dir.convert(&mut app(AS_RECORDED), &rec, &force).unwrap();
    assert_eq!(first, second);
    assert_eq!(
        image,
        std::fs::read(dir.0.join("demo.step-04.png")).unwrap()
    );
}

const SECRET: &str = "Marisol 77";

/// Shows what is typed into it everywhere: in its title, in a button, as text
/// and as a drawing next to the field.
fn telltale() -> Fake {
    let mut f = app(AS_RECORDED);
    let was = f.react.clone().unwrap();
    f.react = Some(Rc::new(move |f, op, pid| {
        was(f, op, pid);
        let sent = f.sent.last().cloned();
        if let Some(AgentRequest::TypeText { text, .. }) = sent
            && text == SECRET
        {
            f.world.windows[0].title = "Marisol - Editor".into();
            let c = f.controls.get_mut(&EDITOR).unwrap();
            c[3] = control("Marisol", "button", (200, 100), (80, 24));
            f.lines.get_mut(&EDITOR).unwrap()[0].0 = "Hello Marisol   Options";
        }
    }));
    f
}

/// Types a hidden text and then clicks on what shows it.
fn hidden(f: &mut Fake) -> Recording {
    let mut rec = Recording::default();
    rec.add(f, 100, click(120, 305));
    // On the drawing: nothing but a picture would do.
    rec.add(f, 100, click(515, 405));
    let l = rec.add(f, 100, typed(SECRET));
    if let AgentRequest::TypeText { text, .. } = &mut l.req {
        text.clear();
    }
    l.blocked = Some(Blocked::HiddenText);
    l.unlinked = Some(Blocked::HiddenText.describe().into());
    rec.add(f, 900, click(230, 110));
    rec.add(f, 900, click(160, 305));
    rec.add(f, 900, click(515, 405));
    rec.add(f, 900, click(140, 112));
    rec
}

#[test]
fn a_hidden_text_comes_back_through_nothing_that_was_near_it() {
    let dir = Folder::new("hidden");
    let rec = hidden(&mut telltale());
    let (report, text) = dir.convert(&mut telltale(), &rec, &learn()).unwrap();
    // The report names the file, whose folder has this process's id in it,
    // and an id can have "77" in it.
    let folder = json!(dir.0.to_string_lossy()).to_string();
    let shown = report
        .to_string()
        .replace(folder.trim_matches('"'), "")
        .to_lowercase();
    for part in ["marisol", "77", "hello"] {
        assert!(!text.to_lowercase().contains(part), "{part}: {text}");
        assert!(!shown.contains(part), "{part}: {shown}");
    }
    // No picture, also not of the click that most likely was on the field.
    assert_eq!(report["images"], json!([]));
    assert_eq!(
        report["found_by"],
        json!({ "control": 1, "position": 4, "text": 1 })
    );
    assert!(text.contains("# By position: what is near a hidden text is left out.\n"));
    let step = "# This text was hidden while recording.\n[[steps]]\nlabel = \"type the hidden text\"\ndo = \"type\"\ntext_env = \"DEMO_TEXT_1\"\n";
    assert!(text.contains(step), "{text}");
    assert_eq!(
        report["to_fill_in"],
        json!(["step 3: set the environment variable DEMO_TEXT_1 to the hidden text"])
    );

    let steps = dir.run(&mut telltale(), None);
    let (step, _, why) = failure(&steps);
    assert_eq!(step, 3);
    assert!(why.contains("DEMO_TEXT_1"), "{why}");
    let mut f = telltale();
    passes(&dir.run(&mut f, Some(SECRET)));
    assert!(f.lines[&EDITOR][1].0 == "Saved");
}

#[test]
fn learning_asks_for_the_hidden_text_first() {
    let dir = Folder::new("ask");
    let rec = hidden(&mut telltale());
    let file = dir.0.join("demo.jsonl");
    let mut f = telltale();
    let why = convert(&mut f, &file, &rec.0, &learn(), &|_| None).unwrap_err();
    assert!(why.to_string().contains("DEMO_TEXT_1"), "{why}");
    assert!(f.sent.is_empty() && !dir.0.join("demo.toml").exists());

    // An app that shows it from before: the picture of an earlier click.
    let mut f = telltale();
    f.lines.get_mut(&EDITOR).unwrap()[1].0 = "Hi Marisol";
    let (report, text) = dir.convert(&mut f, &rec, &learn()).unwrap();
    assert_eq!(report["images"], json!([]));
    assert!(!text.contains("Marisol"), "{text}");
}

#[test]
fn everything_is_written_when_the_person_wants_it() {
    let dir = Folder::new("include");
    let rec = hidden(&mut telltale());
    let opts = Options {
        include_private: true,
        ..learn()
    };
    let (report, text) = dir.convert(&mut telltale(), &rec, &opts).unwrap();
    assert!(text.contains("on = { name = \"Marisol\""), "{text}");
    assert_eq!(report["images"].as_array().unwrap().len(), 2);
    // What was typed is not in the recording, so it is not here either.
    assert!(!text.contains(SECRET) && text.contains("DEMO_TEXT_1"));
}

#[test]
fn a_report_does_not_say_what_came_from_a_variable() {
    let dir = Folder::new("redact");
    let rec = hidden(&mut telltale());
    dir.convert(&mut telltale(), &rec, &learn()).unwrap();
    let text = dir.text("demo.toml")
        + "\n[[steps]]\ndo = \"expect_text\"\ntext = \"Bye\"\ntimeout_ms = 1\n";
    let scenario = super::parse(&text, "t").unwrap();
    let mut f = telltale();
    f.lines.get_mut(&EDITOR).unwrap()[1].0 = "Bye-bye, MARISOL Marisol!";
    let was = f.react.take();
    let steps = dir.steps(&mut f, &scenario, Some(SECRET));
    f.react = was;
    let (_, _, why) = failure(&steps);
    assert!(why.contains("***") && !why.contains("Marisol"), "{why}");
    assert!(why.contains("the text \"Bye\""), "{why}");
}

#[test]
fn the_title_of_a_window_that_may_show_a_hidden_text_is_left_to_the_person() {
    let mut f = telltale();
    let mut rec = hidden(&mut f);
    // A window opens, and its title is what was typed.
    f.open(window(102, 11, "Letter to Marisol"));
    let key = json!({ "op": "ui_act", "hwnd": 102, "name": "OK" });
    f.controls
        .insert(102, vec![control("OK", "button", (10, 10), (40, 20))]);
    rec.add(&mut f, 500, key.clone());
    rec.add(&mut f, 500, key);
    let dir = Folder::new("title");
    let (report, text) = dir
        .convert(&mut Fake::default(), &rec, &Options::default())
        .unwrap();
    assert!(!text.contains("Marisol"), "{text}");
    assert_eq!(text.matches("title = \"FILL IN").count(), 2, "{text}");
    let fill = report["to_fill_in"].as_array().unwrap();
    assert_eq!(fill.len(), 2, "{fill:?}");
    assert_eq!(fill[1], "step 8: write a part of the title of window 2");
}

#[test]
fn what_a_recording_does_not_have_fails_where_it_happened() {
    let mut f = app(AS_RECORDED);
    let mut rec = Recording::default();
    let mut blank = |rec: &mut Recording, change: &dyn Fn(&mut Recorded)| {
        let l = rec.add(&mut f, 100, click(140, 112));
        l.req = AgentRequest::Ping;
        change(l);
    };
    blank(&mut rec, &|l| {
        l.target = None;
        l.note = Some(Note::Started);
    });
    blank(&mut rec, &|l| {
        l.note = Some(Note::Paused { ms: 3200 });
    });
    blank(&mut rec, &|l| l.blocked = Some(Blocked::Gesture));
    blank(&mut rec, &|l| {
        l.target = None;
        l.unlinked = Some("vink could not tell which window it acted on".into());
    });
    blank(&mut rec, &|l| {
        l.note = Some(Note::Ended {
            why: EndedBy::InputFailed,
            detail: Some("private detail".into()),
        });
    });
    let dir = Folder::new("gaps");
    let (report, text) = dir
        .convert(&mut Fake::default(), &rec, &Options::default())
        .unwrap();
    assert_eq!(report["to_fill_in"].as_array().unwrap().len(), 4);
    assert_eq!(text.matches("do = \"todo\"").count(), 4, "{text}");
    assert!(text.contains("paused for 3.2 s"), "{text}");
    assert!(!text.contains("private detail"));
    let steps = dir.run(&mut app(AS_RECORDED), None);
    let (step, _, why) = failure(&steps);
    assert_eq!(step, 1);
    assert!(why.starts_with("This step is still to be written"), "{why}");
}

#[test]
fn keys_stay_down_for_as_long_as_they_were_and_go_up_at_a_failure() {
    let mut f = app(AS_RECORDED);
    let mut rec = Recording::default();
    let key = |op: &str| json!({ "op": op, "keys": ["W"], "focus_process": "game.exe" });
    rec.add(&mut f, 0, key("key_down"));
    rec.add(&mut f, 1_500, click(140, 112));
    rec.add(&mut f, 700, key("key_up"));
    rec.add(&mut f, 5_000, click(140, 112));
    let dir = Folder::new("held");
    let (_, text) = dir
        .convert(&mut Fake::default(), &rec, &Options::default())
        .unwrap();
    assert_eq!(text.matches("do = \"sleep\"").count(), 2, "{text}");
    assert!(text.contains("ms = 1500") && text.contains("ms = 700"));

    let mut f = app(AS_RECORDED);
    passes(&dir.run(&mut f, None));
    assert!(f.now.as_millis() < 5_000, "{:?}", f.now);
    let mut f = app(AS_RECORDED);
    f.world.windows[0].client_width = 10;
    let steps = dir.run(&mut f, None);
    assert_eq!(failure(&steps).0, 3);
    assert!(matches!(f.sent.last(), Some(AgentRequest::KeyUp { .. })));
}

#[test]
fn a_profile_starts_the_app() {
    let launch = json!({
        "op": "launch", "exe": r"C:\Games\game.exe", "label": "editor",
        "context": { "profile": "editor" }
    });
    let stop = json!({ "op": "stop", "label": "editor" });
    let mut f = app(AS_RECORDED);
    f.launches.push_back(Box::new(|f: &mut Fake| {
        f.world.runs.push(run("r2", Some("editor"), 12));
        f.open(window(102, 12, "Editor"));
        "r2".into()
    }));
    let mut rec = Recording::default();
    rec.add(&mut f, 0, stop);
    rec.add(&mut f, 100, launch);
    rec.add(&mut f, 900, click(140, 112));
    let dir = Folder::new("profile");
    let (_, text) = dir
        .convert(&mut Fake::default(), &rec, &Options::default())
        .unwrap();
    let start = "[target]\nprofile = \"editor\"\nclient_area = true\n";
    assert!(text.contains(start), "{text}");
    assert!(!text.contains("do = \"stop\"") && !text.contains("has to be open"));
    assert!(text.contains("do = \"run\"\nrestart = true\n"), "{text}");
    assert!(!text.contains("began with"), "{text}");

    // What it started from is only told when vink knows.
    for (kind, said) in [
        ("unknown", None),
        ("saved", Some("a saved state")),
        ("empty", Some("without saved files")),
        ("inherited", Some("the files that the instance had")),
    ] {
        let mut rec = Recording(rec.0.clone());
        if let AgentRequest::Launch { context, .. } = &mut rec.0[1].req {
            let from = json!({ "profile": "editor", "initial_state": { "kind": kind } });
            *context = serde_json::from_value(from).unwrap();
        }
        let dir = Folder::new(kind);
        let opts = Options::default();
        let (_, text) = dir.convert(&mut Fake::default(), &rec, &opts).unwrap();
        match said {
            Some(said) => assert!(text.contains(said), "{text}"),
            None => assert!(!text.contains("The recording began"), "{text}"),
        }
    }

    // The recording found it open: the profile is the person's to name.
    let mut f = app(AS_RECORDED);
    let mut rec = Recording::default();
    rec.add(&mut f, 900, click(140, 112));
    let opts = Options {
        profile: Some("notes".into()),
        out: Some(dir.0.join("other.toml")),
        ..Default::default()
    };
    let file = dir.0.join("demo.jsonl");
    convert(&mut Fake::default(), &file, &rec.0, &opts, &|_| None).unwrap();
    let text = dir.text("other.toml");
    assert!(text.contains("profile = \"notes\""), "{text}");
    let first = text.find("do = \"run\"").unwrap();
    assert!(first < text.find("do = \"click\"").unwrap());
}

#[test]
fn two_copies_of_an_app_need_a_name_each() {
    let on = |hwnd: isize| json!({ "op": "click", "x": 140, "y": 112, "client_area": true, "relative_to_hwnd": hwnd });
    let copies = |labels: [&str; 2]| {
        let mut f = app(AS_RECORDED);
        f.world.runs = vec![
            run("r1", Some(labels[0]), 11),
            run("r2", Some(labels[1]), 12),
        ];
        f.open(window(102, 12, "Editor"));
        let mut rec = Recording::default();
        rec.add(&mut f, 0, on(EDITOR));
        rec.add(&mut f, 0, on(102));
        rec.add(&mut f, 0, on(EDITOR));
        rec
    };
    let dir = Folder::new("copies");
    let mut s = Fake::default();
    let none = Options::default();
    let why = dir.convert(&mut s, &copies(["a", "b"]), &none).unwrap_err();
    assert!(why.contains("--profile"), "{why}");
    let why = dir.convert(&mut s, &copies(["a", "a"]), &none).unwrap_err();
    assert!(why.contains("--instance"), "{why}");
    let mut rec = copies(["editor", "editor@b"]);
    for l in &mut rec.0 {
        let run = l.target.as_mut().unwrap().run.as_mut().unwrap();
        run.instance = (run.id == "r2").then(|| "b".into());
    }
    let opts = Options {
        profile: Some("editor".into()),
        ..Default::default()
    };
    let (_, text) = dir.convert(&mut s, &rec, &opts).unwrap();
    let b = "target = { profile = \"editor\", instance = \"b\" }";
    assert_eq!(text.matches(b).count(), 1, "{text}");
}

#[test]
fn a_dialog_is_told_from_the_window_by_its_title() {
    let mut f = app(AS_RECORDED);
    let dialog = || {
        let mut w = window(102, 11, "Options (2)");
        (w.width, w.height, w.client_width, w.client_height) = (316, 239, 300, 200);
        w
    };
    f.open(dialog());
    let key = |process: &str| json!({ "op": "ui_act", "process_name": process, "hwnd": 102, "name": "OK" });
    let ok = control("OK", "button", (10, 10), (40, 20));
    f.controls.insert(102, vec![ok.clone()]);
    let mut rec = Recording::default();
    rec.add(&mut f, 0, click(140, 112));
    rec.add(&mut f, 0, key("game.exe"));
    rec.add(&mut f, 0, click(140, 112));
    let dir = Folder::new("dialog");
    let (_, text) = dir
        .convert(&mut Fake::default(), &rec, &Options::default())
        .unwrap();
    let step = "[[steps]]\nlabel = \"invoke \\\"OK\\\"\"\ndo = \"ui\"\ntarget = { title = \"Options (2)\" }\nname = \"OK\"\ntype = \"button\"\nexact = true\n";
    assert!(text.contains(step), "{text}");
    assert_eq!(text.matches("title = ").count(), 1, "{text}");

    // It opens a moment after the click.
    let mut f = app(AS_RECORDED);
    f.controls.insert(102, vec![ok]);
    f.after(2_000, move |f| f.open(dialog()));
    passes(&dir.run(&mut f, None));
    let on: Vec<_> = f
        .sent
        .iter()
        .filter_map(|r| match r {
            AgentRequest::UiAct { hwnd, .. } => *hwnd,
            _ => None,
        })
        .collect();
    assert_eq!(on, [102]);
}

#[test]
fn checks_of_a_person_come_with_their_pictures() {
    let dir = Folder::new("checks");
    let mut f = app(AS_RECORDED);
    let mut rec = Recording::default();
    rec.add(&mut f, 0, click(140, 112));
    let image = f.image(PORT, EDITOR, true).unwrap();
    crate::imagediff::write_png(&dir.0.join("demo.1.png"), &image).unwrap();
    check(
        &mut rec,
        json!([
            { "on": "ui", "name": "Save", "control_type": "button" },
            { "on": "image", "file": "demo.1.png", "client_area": true, "max_ratio": 0.0001,
              "masks": [{ "x": 1, "y": 2, "width": 3, "height": 4 }] },
            { "on": "health", "state": "running" },
        ]),
    );
    let (_, text) = dir
        .convert(&mut Fake::default(), &rec, &Options::default())
        .unwrap();
    assert!(text.contains("masks = [\"1,2,3,4\"]"), "{text}");
    assert!(dir.0.join("demo.step-03.png").exists());
    passes(&dir.run(&mut app(AS_RECORDED), None));
    let mut other = app(Look {
        shape: false,
        ..AS_RECORDED
    });
    let steps = dir.run(&mut other, None);
    let (step, _, why) = failure(&steps);
    assert_eq!(step, 3);
    assert!(why.contains("highlight.png"), "{why}");
    assert!(dir.0.join("artifacts/diff/highlight.png").exists());
}

#[test]
fn learning_stops_at_the_first_step_that_does_not_work() {
    let dir = Folder::new("stops");
    let mut rec = demo();
    check(
        &mut rec,
        json!([{ "on": "text", "text": "Never", "timeout_ms": 10 }]),
    );
    let mut f = app(AS_RECORDED);
    rec.add(&mut f, 100, click(130, 110));
    let (report, text) = dir.convert(&mut app(AS_RECORDED), &rec, &learn()).unwrap();
    let until = report["learned_until"].as_str().unwrap();
    assert!(until.starts_with("Step 8"), "{until}");
    assert!(text.contains("vink could not do all the steps again"));
    let last = &text[text.rfind("# By position").unwrap()..];
    assert!(last.contains("x = 130, y = 110"), "{text}");
}

#[test]
fn recordings_that_do_not_say_enough_are_refused() {
    let dir = Folder::new("old");
    let mut rec = demo();
    rec.0[0].v = None;
    let none = Options::default();
    let why = dir.convert(&mut Fake::default(), &rec, &none).unwrap_err();
    assert!(why.contains("older vink"), "{why}");
    let empty = Recording::default();
    assert!(dir.convert(&mut Fake::default(), &empty, &none).is_err());
    assert!(std::fs::read_dir(&dir.0).unwrap().next().is_none());
}
