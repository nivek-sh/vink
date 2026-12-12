use std::path::Path;

use serde_json::{Value, json};

use super::*;
use crate::input::parse_key_token;
use crate::protocol::MouseButton;
use crate::recorder::{Blocked, load};
use crate::replay::fake::{Fake, move_to, run as game, window, world};
use crate::replay::{ReplayOptions, run as replay};
use crate::view::tests::state_recording;

const PORT: u16 = 1;
const HWND: isize = 101;

/// What a person does, with the time they do it at.
struct Person {
    now: u64,
    typing: Typing,
    captured: bool,
    done: Vec<(LiveEvent, Mark)>,
}

impl Person {
    fn new(typing: Typing) -> Self {
        Self {
            now: 0,
            typing,
            captured: false,
            done: Vec::new(),
        }
    }

    fn add(&mut self, event: LiveEvent, typed: Option<&str>) -> &mut Self {
        // As `Recorder::mark` does.
        let shown = self.typing != Typing::Hide;
        let mark = Mark {
            at_ms: self.now,
            typing: self.typing,
            typed: typed.map(|t| if shown { t.into() } else { String::new() }),
            captured: self.captured,
            let_go: false,
            size: Some((800, 600)),
        };
        self.done.push((event, mark));
        self
    }

    fn wait(&mut self, ms: u64) -> &mut Self {
        self.now += ms;
        self
    }

    fn key(&mut self, name: &str, down: bool, typed: Option<&str>) -> &mut Self {
        let key = parse_key_token(name).unwrap();
        let event = LiveEvent::Key {
            scancode: key.code,
            extended: key.extended,
            down,
        };
        self.add(event, typed)
    }

    fn down(&mut self, name: &str) -> &mut Self {
        self.key(name, true, None)
    }

    fn up(&mut self, name: &str) -> &mut Self {
        self.key(name, false, None)
    }

    /// A key that the view lets go of.
    fn let_go(&mut self, name: &str) -> &mut Self {
        self.up(name);
        self.done.last_mut().unwrap().1.let_go = true;
        self
    }

    fn tap(&mut self, name: &str) -> &mut Self {
        self.down(name).wait(50).up(name).wait(50)
    }

    /// Types with fingers that overlap: a key goes up after the next is down.
    fn text(&mut self, text: &str) -> &mut Self {
        let mut last: Option<String> = None;
        for c in text.chars() {
            let name = match c {
                ' ' => "space".into(),
                c => c.to_lowercase().to_string(),
            };
            self.key(&name, true, Some(&c.to_string())).wait(40);
            if let Some(last) = last.replace(name) {
                self.up(&last);
            }
            self.wait(40);
        }
        self.up(&last.unwrap()).wait(40)
    }

    fn to(&mut self, x: i32, y: i32) -> &mut Self {
        self.add(LiveEvent::Move { x, y }, None)
    }

    fn button(&mut self, button: MouseButton, down: bool, double: bool) -> &mut Self {
        let event = LiveEvent::Button {
            button,
            down,
            double,
        };
        self.add(event, None)
    }

    fn left(&mut self, down: bool) -> &mut Self {
        self.button(MouseButton::Left, down, false)
    }

    fn click(&mut self, x: i32, y: i32) -> &mut Self {
        self.to(x, y).left(true).wait(80).left(false)
    }

    fn wheel(&mut self, units: i32) -> &mut Self {
        let horizontal = false;
        self.add(LiveEvent::Wheel { units, horizontal }, None)
    }

    fn turn(&mut self, dx: i32, dy: i32) -> &mut Self {
        self.captured = true;
        self.add(LiveEvent::MoveBy { dx, dy }, None)
    }

    fn steps(&mut self) -> Vec<Step> {
        let mut steps = Steps::default();
        let mut out = Vec::new();
        for (event, mark) in std::mem::take(&mut self.done) {
            let at = mark.at_ms;
            // The thread looks in between, as often as it can.
            steps.idle(at);
            out.extend(steps.take(at));
            steps.feed(Sent {
                event,
                mark,
                hwnd: HWND,
                place: 0,
            });
            out.extend(steps.take(at));
        }
        steps.finish(self.now);
        out.extend(steps.take(self.now));
        out
    }

    /// Each step in a few words.
    fn said(&mut self) -> Vec<String> {
        self.steps().iter().map(short).collect()
    }
}

fn short(s: &Step) -> String {
    if let Some(why) = s.blocked {
        return format!("{why:?}");
    }
    let v = serde_json::to_value(&s.req).unwrap();
    let n = |name: &str| v[name].to_string();
    match &s.req {
        AgentRequest::Click { double, button, .. } => format!(
            "{}{} {},{}",
            if *double { "double " } else { "" },
            match button {
                MouseButton::Left => "click",
                _ => "other click",
            },
            n("x"),
            n("y")
        ),
        AgentRequest::Drag { .. } => {
            format!("drag {},{} {},{}", n("x1"), n("y1"), n("x2"), n("y2"))
        }
        AgentRequest::Scroll { .. } => format!("scroll {} at {},{}", n("delta"), n("x"), n("y")),
        AgentRequest::Key { keys, .. } => format!("key {}", keys.join(" ")),
        AgentRequest::KeyDown { keys, .. } => format!("down {}", keys.join(" ")),
        AgentRequest::KeyUp { keys, .. } => format!("up {}", keys.join(" ")),
        AgentRequest::TypeText { text, .. } => format!("type {text}"),
        AgentRequest::MouseMoveRelative { .. } => format!("turn {},{}", n("dx"), n("dy")),
        other => format!("{other:?}"),
    }
}

#[test]
fn every_key_has_a_name_that_vink_reads_back() {
    for code in 1..=0x7Eu16 {
        for extended in [false, true] {
            let key = crate::input::ScancodeKey { code, extended };
            assert_eq!(parse_key_token(&steps::key_name(key)).unwrap(), key);
        }
    }
    for name in ["Pause", "Up", "Num7", "W", "Ctrl"] {
        assert_eq!(steps::key_name(parse_key_token(name).unwrap()), name);
    }
}

#[test]
fn clicks_drags_and_scrolls_are_one_step_each() {
    let mut p = Person::new(Typing::Hide);
    for x in 0..50 {
        p.to(x, x).wait(8);
    }
    // A hand shakes a little.
    p.to(60, 70).left(true).wait(30);
    p.to(62, 71).wait(30).left(false);
    // Another place soon after: no double click.
    p.wait(100).click(200, 70);
    p.wait(2000).to(10, 10).left(true);
    for x in 11..90 {
        p.wait(10).to(x, 10);
    }
    p.left(false).wait(300);
    p.wheel(120).wait(50).wheel(120).wait(50).wheel(40);
    p.wait(100).wheel(-120).wait(50).wheel(-10).wait(3000);
    p.wheel(30);
    let steps = p.steps();
    let said: Vec<_> = steps.iter().map(short).collect();
    assert_eq!(
        said,
        [
            "click 60,70",
            "click 200,70",
            "drag 10,10 89,10",
            "scroll 2 at 89,10",
            "scroll -1 at 89,10",
            "scroll 1 at 89,10",
        ]
    );
    assert_eq!((steps[0].t_ms, steps[0].took_ms), (400, Some(60)));
    let AgentRequest::Drag { duration_ms, .. } = steps[2].req else {
        panic!("{:?}", steps[2]);
    };
    assert_eq!(duration_ms, 790);
    assert!(steps.windows(2).all(|w| w[0].t_ms <= w[1].t_ms));
}

#[test]
fn two_fast_clicks_are_a_double_click() {
    let mut p = Person::new(Typing::Hide);
    p.click(5, 5).wait(150);
    p.button(MouseButton::Left, true, true).wait(70).left(false);
    // A third one is a click of its own.
    p.wait(100).click(5, 5);
    let steps = p.steps();
    assert_eq!(short(&steps[0]), "double click 5,5");
    assert_eq!(short(&steps[1]), "click 5,5");
    assert_eq!(steps.len(), 2);
    let AgentRequest::Click { hold_ms, .. } = steps[0].req else {
        panic!("{:?}", steps[0]);
    };
    assert_eq!(hold_ms, 70);
}

#[test]
fn typed_text_is_one_step_and_keys_are_others() {
    let mut p = Person::new(Typing::Text);
    p.down("Shift").wait(30);
    p.key("h", true, Some("H")).wait(30).up("Shift").up("h");
    p.text("ola que tal").tap("Return");
    p.down("Ctrl").wait(30).tap("s").up("Ctrl").wait(30);
    // An accent waits for its letter.
    p.key("quote", true, Some("")).wait(30).up("quote");
    p.key("e", true, Some("é")).wait(30).up("e");
    // Alt and a code on the number pad make a character when Alt goes up.
    p.down("Alt").tap("num6").tap("num5");
    p.key("Alt", false, Some("A"));
    p.tap("Tab").tap("Alt").tap("Backspace");
    p.add(LiveEvent::Text { text: "✓".into() }, None);
    assert_eq!(
        p.said(),
        [
            "type Hola que tal",
            "key Return",
            "key Ctrl+S",
            "type éA",
            "key Tab",
            "key Alt",
            "key Backspace",
            "type ✓",
        ]
    );
}

#[test]
fn keys_that_stay_down_repeat_or_are_held() {
    let repeat = |p: &mut Person| {
        p.down("Down").wait(500);
        for _ in 0..3 {
            p.down("Down").wait(30);
        }
        p.up("Down").wait(50);
    };
    let mut p = Person::new(Typing::Hide);
    repeat(&mut p);
    assert_eq!(p.said(), ["key Down Down Down Down"]);
    // A game sees one key that stays down.
    let mut p = Person::new(Typing::Keys);
    repeat(&mut p);
    let steps = p.steps();
    assert_eq!(short(&steps[0]), "key Down");
    let AgentRequest::Key { hold_ms, .. } = steps[0].req else {
        panic!("{:?}", steps[0]);
    };
    assert_eq!(hold_ms, 590);
    // Keys that overlap in a game.
    p.key("w", true, Some("w")).wait(400).down("Shift").wait(50);
    p.down("Space").wait(80).up("Space").wait(200);
    p.up("Shift").up("w").wait(50).tap("r");
    assert_eq!(
        p.said(),
        [
            "down W",
            "down Shift",
            "key Space",
            "up Shift",
            "up W",
            "key R"
        ]
    );
}

#[test]
fn modifiers_are_held_around_the_mouse() {
    let mut p = Person::new(Typing::Text);
    p.down("Ctrl").wait(100).click(1, 2).wait(50).click(90, 90);
    p.up("Ctrl").wait(50);
    // Released before the button.
    p.down("Shift").to(9, 9).left(true);
    p.up("Shift").wait(50).left(false);
    // Space drags the page and is no text.
    p.wait(100).key("Space", true, Some(" ")).wait(100);
    p.to(50, 50).left(true).wait(50);
    p.to(90, 50).wait(50).left(false).up("Space");
    assert_eq!(
        p.said(),
        [
            "down Ctrl",
            "click 1,2",
            "click 90,90",
            "up Ctrl",
            "down Shift",
            "click 9,9",
            "up Shift",
            "down Space",
            "drag 50,50 90,50",
            "up Space",
        ]
    );
}

#[test]
fn a_captured_mouse_turns_in_few_steps_and_clicks_in_the_middle() {
    let mut p = Person::new(Typing::Keys);
    p.key("w", true, Some("w"));
    for _ in 0..100 {
        p.turn(3, -1).wait(8);
    }
    p.left(true).wait(50).left(false).up("w").wait(50);
    // No request turns the camera with a button down.
    p.button(MouseButton::Right, true, false);
    p.turn(5, 5).wait(50);
    p.button(MouseButton::Right, false, false);
    let said = p.said();
    assert_eq!(said[0], "down W");
    assert_eq!(said[3..], ["click 400,300", "up W", "Gesture"]);
    // Cut in two, and none of it lost.
    let turned: i32 = said[1..3]
        .iter()
        .map(|s| {
            let dx = s.strip_prefix("turn ").unwrap().split(',').next();
            dx.unwrap().parse::<i32>().unwrap()
        })
        .sum();
    assert_eq!(turned, 300);
}

#[test]
fn the_views_own_combinations_leave_nothing() {
    // Ctrl+Alt+Shift+M: the view keeps M and lets go of the rest.
    let chord = |p: &mut Person, moves: bool| {
        for key in ["Ctrl", "Alt", "Shift"] {
            p.down(key).wait(60);
            if moves {
                p.turn(2, 2).wait(20);
            }
        }
        p.let_go("Shift").let_go("Alt").let_go("Ctrl").wait(50);
    };
    for typing in [Typing::Hide, Typing::Text, Typing::Keys] {
        let mut p = Person::new(typing);
        chord(&mut p, false);
        // Alt+Tab: the view gets Alt, and then loses the keyboard.
        p.down("Alt").wait(300).let_go("Alt").wait(50);
        assert!(p.said().is_empty(), "{typing:?}");
        // Also while the captured mouse moves, as it does.
        chord(&mut p, true);
        let said = p.said();
        assert!(
            said.iter().all(|s| s.starts_with("turn")),
            "{typing:?}: {said:?}"
        );
    }
    // A key that the app did get and use stays.
    let mut p = Person::new(Typing::Keys);
    p.down("Shift").wait(100).turn(5, 0).wait(3000).turn(5, 0);
    p.wait(50).let_go("Shift");
    assert_eq!(p.said(), ["down Shift", "turn 5,0", "turn 5,0", "up Shift"]);
}

#[test]
fn hidden_text_says_neither_what_nor_how_much() {
    let write = |text: &str| {
        let mut p = Person::new(Typing::Hide);
        p.click(5, 5).wait(300);
        // A pause in the middle says nothing either.
        p.text(text).wait(5000).down("Shift").text("X").up("Shift");
        p.tap("Return");
        p.add(LiveEvent::Text { text: "✓".into() }, None);
        p.steps()
    };
    let steps = write("hunter2");
    let said: Vec<_> = steps.iter().map(short).collect();
    assert_eq!(
        said,
        ["click 5,5", "HiddenText", "key Return", "HiddenText"]
    );
    assert_eq!(steps[1].took_ms, None);
    let text = |s: &Step| serde_json::to_string(&s.req).unwrap();
    assert_eq!(text(&steps[1]), text(&write("a")[1]));

    // A letter whose character the window did not get is left out too.
    let mut p = Person::new(Typing::Hide);
    p.tap("q").tap("7").tap("Space");
    assert_eq!(p.said(), ["HiddenText"]);
    // So is a character spelled with Alt on the number pad.
    p.down("Alt").tap("num6").tap("num5").up("Alt");
    assert_eq!(p.said(), ["HiddenText"]);
    // Shortcuts are no text.
    p.down("Ctrl").wait(50).tap("q").up("Ctrl");
    assert_eq!(p.said(), ["key Ctrl+Q"]);
}

#[test]
fn what_is_cut_short_leaves_no_half_steps() {
    let mut p = Person::new(Typing::Keys);
    p.down("w").wait(50).down("Shift").wait(50);
    p.to(5, 5).left(true).wait(50);
    // The connection is lost with the button down.
    assert_eq!(p.said(), ["down W", "down Shift", "up W", "up Shift"]);
}

// The file.

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let dir = format!("vink-view-rec-{name}-{}", std::process::id());
        let dir = std::env::temp_dir().join(dir);
        let _ = fs::remove_dir_all(&dir);
        Self(dir)
    }

    fn file(&self) -> PathBuf {
        self.0.join("demo.jsonl")
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `game` and its copy `game@b`, which is in front.
fn two_copies() -> Fake {
    Fake::new(world(
        vec![
            game("r1-2", Some("game@b"), 12),
            game("r1-1", Some("game"), 11),
        ],
        vec![window(102, 12, "Game"), window(HWND, 11, "Game")],
    ))
}

/// The same two copies in another session, elsewhere on the screen.
fn later() -> Fake {
    let mut a = window(901, 91, "Game");
    move_to(&mut a, 900, 40);
    Fake::new(world(
        vec![
            game("r9-1", Some("game"), 91),
            game("r9-2", Some("game@b"), 92),
        ],
        vec![window(902, 92, "Game"), a],
    ))
}

fn play(on: &mut Fake, file: &Path, opts: &ReplayOptions) -> Value {
    let recorded = load(file).unwrap();
    replay(on, &recorded, file.parent().unwrap(), opts).unwrap()
}

#[test]
fn a_recorded_walkthrough_plays_on_the_same_copy_in_another_session() {
    let folder = Folder::new("round");
    let mut s = two_copies();
    let mut trace = Trace::create(&folder.file(), PORT, false).unwrap();
    let mut p = Person::new(Typing::Text);
    p.click(30, 40).wait(2000).text("hello").tap("Return");
    p.down("Ctrl").wait(50).click(70, 80).wait(50).up("Ctrl");
    p.wait(100).to(10, 10).left(true);
    p.wait(200).to(300, 10).left(false);
    p.wait(100).wheel(-240);
    for event in std::mem::take(&mut p.done) {
        trace.tick(&mut s, event.1.at_ms).unwrap();
        trace.sent(&mut s, HWND, vec![event]).unwrap();
    }
    trace.end(&mut s, p.now, EndedBy::Person, None).unwrap();

    let lines = load(&folder.file()).unwrap();
    assert!(lines.iter().all(|l| l.unlinked.is_none()));
    let click = lines[1].target.clone().unwrap();
    assert_eq!(click.run.unwrap().label.as_deref(), Some("game"));
    assert_eq!(click.window.unwrap().client, [800, 600]);

    let mut on = later();
    let out = play(&mut on, &folder.file(), &ReplayOptions::default());
    assert_eq!(out["failed"], 0, "{out:#}");
    assert!(out.get("limits").is_none(), "{out:#}");
    let got: Vec<_> = on.got.iter().map(|g| (g.0.as_str(), g.1, g.2)).collect();
    assert_eq!(
        got,
        [
            ("click", 91, Some((30, 40))),
            ("type_text", 91, None),
            ("key", 91, None),
            ("key_down", 91, None),
            ("click", 91, Some((70, 80))),
            ("key_up", 91, None),
            ("drag", 91, Some((10, 10))),
            ("scroll", 91, Some((300, 10))),
        ]
    );
}

#[test]
fn hidden_text_is_in_no_byte_and_stops_the_replay() {
    let folder = Folder::new("hidden");
    let mut s = two_copies();
    let mut trace = Trace::create(&folder.file(), PORT, false).unwrap();
    let mut p = Person::new(Typing::Hide);
    p.click(30, 40).wait(50).text("zq7jk").tap("Return");
    for event in std::mem::take(&mut p.done) {
        trace.sent(&mut s, HWND, vec![event]).unwrap();
        // Not even for a moment.
        let bytes = fs::read_to_string(folder.file()).unwrap().to_lowercase();
        for key in ["zq7jk", "\"z\"", "\"q\"", "\"7\"", "\"j\"", "\"k\""] {
            assert!(!bytes.contains(key), "{key} in {bytes}");
        }
    }
    trace.end(&mut s, p.now, EndedBy::Person, None).unwrap();
    assert_eq!((trace.written, trace.hidden), (3, 1));
    let lines = load(&folder.file()).unwrap();
    assert_eq!(lines[2].blocked, Some(Blocked::HiddenText));
    // An older vink does not know `blocked`, and stops because of this.
    assert!(lines[2].unlinked.as_ref().unwrap().contains("left out"));

    let opts = ReplayOptions {
        allow_unlinked: true,
        ..Default::default()
    };
    let mut on = later();
    let out = play(&mut on, &folder.file(), &opts);
    assert_eq!(out["deviation"]["kind"], "hidden_text", "{out:#}");
    assert_eq!(out["deviation"]["step"], 3);
    assert!(out["limits"][0].as_str().unwrap().contains("left out"));
    assert_eq!(on.got.len(), 1, "nothing after the click: {:?}", on.got);

    // Filled in by hand, as the hint says.
    let text = fs::read_to_string(folder.file()).unwrap();
    let filled: Vec<String> = text
        .lines()
        .map(|l| {
            let mut v: Value = serde_json::from_str(l).unwrap();
            if v.get("blocked").is_some() {
                v["req"]["text"] = "guest".into();
                v.as_object_mut().unwrap().remove("blocked");
                v.as_object_mut().unwrap().remove("unlinked");
            }
            v.to_string()
        })
        .collect();
    fs::write(folder.file(), filled.join("\n")).unwrap();
    let out = play(&mut later(), &folder.file(), &ReplayOptions::default());
    assert_eq!(out["failed"], 0, "{out:#}");
}

#[test]
fn checks_are_added_only_when_they_hold() {
    let folder = Folder::new("checks");
    let mut s = two_copies();
    s.texts.insert(HWND, "Ready".into());
    let control = |name: &str, size: i32| {
        json!({
            "depth": 1, "name": name, "type": "button", "enabled": true,
            "x": 0, "y": 0, "width": size, "height": size, "center_x": 1, "center_y": 1
        })
    };
    s.controls.insert(
        HWND,
        vec![control("Panel", 500), control("Save", 20), control("", 5)],
    );
    let mut trace = Trace::create(&folder.file(), PORT, false).unwrap();
    let mut p = Person::new(Typing::Hide);
    p.click(30, 40);
    trace
        .sent(&mut s, HWND, std::mem::take(&mut p.done))
        .unwrap();
    let mut expect = |s: &mut Fake, wanted| trace.expect(s, HWND, wanted, 900);
    assert_eq!(
        expect(&mut s, Wanted::Text((5, 5))).unwrap(),
        "the text \"Ready\""
    );
    assert_eq!(
        expect(&mut s, Wanted::Control((3, 3))).unwrap(),
        "a button named \"Save\""
    );
    expect(&mut s, Wanted::Image).unwrap();
    expect(&mut s, Wanted::Running).unwrap();
    let error = expect(&mut s, Wanted::Text((90, 90))).unwrap_err();
    assert!(error.to_string().contains("no text there"), "{error}");
    assert!(expect(&mut s, Wanted::Control((600, 600))).is_err());
    s.world.runs[1].hung = true;
    let error = expect(&mut s, Wanted::Running).unwrap_err();
    assert!(error.to_string().contains("hung"), "{error}");
    drop(trace);

    // The click comes before what is expected of it.
    let lines = load(&folder.file()).unwrap();
    assert!(matches!(lines[1].req, AgentRequest::Click { .. }));
    assert_eq!(lines.len(), 6);
    assert!(lines[2..].iter().all(|l| l.wait.len() == 1));
    assert!(folder.0.join("demo.1.png").is_file());

    let same = |text: &str| {
        let mut on = later();
        on.texts.insert(901, text.into());
        on.controls.insert(901, vec![control("Save", 20)]);
        play(&mut on, &folder.file(), &ReplayOptions::default())
    };
    let out = same("Ready");
    assert_eq!(out["failed"], 0, "{out:#}");
    // It never ended, and the replay says so.
    assert!(out["limits"][0].as_str().unwrap().contains("no end"));
    let out = same("Loading");
    assert_eq!(out["deviation"]["kind"], "condition", "{out:#}");
    assert_eq!(out["deviation"]["step"], 3);
}

#[test]
fn an_app_that_closes_keeps_the_window_it_had() {
    let folder = Folder::new("closes");
    let mut s = two_copies();
    let mut trace = Trace::create(&folder.file(), PORT, false).unwrap();
    let mut p = Person::new(Typing::Keys);
    p.down("Ctrl").wait(50).click(30, 40);
    trace
        .sent(&mut s, HWND, std::mem::take(&mut p.done))
        .unwrap();
    s.world.windows.retain(|w| w.hwnd != HWND);
    s.world.runs[1].running = false;
    p.up("Ctrl");
    trace.tick(&mut s, 5000).unwrap();
    trace
        .sent(&mut s, HWND, std::mem::take(&mut p.done))
        .unwrap();
    assert_eq!(trace.how_it_ended(&mut s).as_deref(), Some("it exited"));
    trace
        .end(&mut s, 6000, EndedBy::AppEnded, Some("it exited".into()))
        .unwrap();
    let lines = load(&folder.file()).unwrap();
    let window = |i: usize| lines[i].target.as_ref().unwrap().window.is_some();
    assert!(window(1) && window(2) && !window(3), "{lines:#?}");
    assert!(lines[3].target.as_ref().unwrap().run.is_some());
    assert_eq!(
        lines[4].note.as_ref().unwrap().describe(),
        "The recording ended because the app ended (it exited)"
    );
}

#[test]
fn clicks_keep_the_size_the_person_saw() {
    let folder = Folder::new("size");
    let mut s = two_copies();
    let mut trace = Trace::create(&folder.file(), PORT, false).unwrap();
    let mut p = Person::new(Typing::Hide);
    p.click(5, 5);
    for (_, mark) in &mut p.done {
        mark.size = Some((1280, 720));
    }
    trace
        .sent(&mut s, HWND, std::mem::take(&mut p.done))
        .unwrap();
    trace.rest(&mut s, 100).unwrap();
    let lines = load(&folder.file()).unwrap();
    let w = lines[1].target.clone().unwrap().window.unwrap();
    assert_eq!((w.client, w.size), ([1280, 720], [1296, 759]));
}

// The recorder: consent, pauses and the end.

fn recording(folder: &Folder, cells: usize) -> Arc<ViewState> {
    let sizes = vec![Some((800, 600)); cells];
    state_recording(
        &sizes,
        RecordOptions {
            file: Some(folder.file()),
            force: false,
            typing: Typing::Text,
        },
    )
}

/// What the window and the lane of a cell do with a click.
fn click(state: &ViewState, cell: usize) {
    for down in [true, false] {
        let event = LiveEvent::Button {
            button: MouseButton::Left,
            down,
            double: false,
        };
        let mark = state.recorder.mark(cell, Seen::default());
        state.recorder.sent(HWND, vec![Queued { event, mark }]);
    }
}

#[test]
fn only_the_chosen_app_and_only_between_start_and_stop() {
    let folder = Folder::new("consent");
    let state = recording(&folder, 2);
    let r = &state.recorder;
    // A view that is open records nothing.
    assert!(r.mark(0, Seen::default()).is_none());
    assert!(!folder.file().exists());
    assert_eq!(r.status().bar("game"), None);

    let (trace, messages) = r.open(PORT, 0).unwrap();
    assert!(r.mark(1, Seen::default()).is_none(), "another app");
    assert!(r.open(PORT, 1).is_err(), "one at a time");
    let bar = r.status().bar("game").unwrap();
    let wanted = "RECORDING game - what you type is written down - 0 steps in demo.jsonl";
    assert_eq!(bar, wanted);
    r.say("Not added");
    let bar = r.status().bar("game").unwrap();
    assert!(
        bar.starts_with("RECORDING game - Not added - what you"),
        "{bar}"
    );
    click(&state, 0);
    click(&state, 1);
    r.pause(true);
    assert!(r.status().bar("game").unwrap().contains("PAUSED"));
    click(&state, 0);
    std::thread::sleep(Duration::from_millis(300));
    r.pause(false);
    click(&state, 0);
    r.end(EndedBy::Person);
    click(&state, 0);
    run(&state, 0, trace, &messages, &mut two_copies());

    let lines = load(&folder.file()).unwrap();
    let is_click = |l: &&Recorded| matches!(l.req, AgentRequest::Click { .. });
    assert_eq!(lines.iter().filter(is_click).count(), 2, "{lines:#?}");
    let notes: Vec<_> = lines.iter().filter_map(|l| l.note.clone()).collect();
    assert!(
        matches!(
            notes[..],
            [
                Note::Started,
                Note::Paused { ms: 300.. },
                Note::Ended {
                    why: EndedBy::Person,
                    ..
                }
            ]
        ),
        "{notes:?}"
    );
    // The pause takes no time in the recording.
    let last = lines.iter().map(|l| l.t_ms).max().unwrap();
    assert!(last < 300, "{lines:#?}");

    let out = play(&mut later(), &folder.file(), &ReplayOptions::default());
    assert_eq!(out["failed"], 0, "{out:#}");
    assert_eq!(out["steps"][0]["op"], "note");
    let limits = out["limits"][0].as_str().unwrap();
    assert!(limits.contains("paused for 0.3 s"), "{limits}");

    let said = r.status().bar("").unwrap();
    assert!(said.contains("Recorded 2 steps to"), "{said}");
    let reports = r.reports();
    assert_eq!((reports.len(), reports[0].steps), (1, 2));
    // Another one gets its own file.
    let (trace, _messages) = r.open(PORT, 1).unwrap();
    assert_eq!(trace.path, folder.0.join("demo.2.jsonl"));
}

#[test]
fn a_recording_ends_with_the_reason() {
    let end = |name: &str, happens: &dyn Fn(&ViewState)| {
        let folder = Folder::new(name);
        let state = recording(&folder, 1);
        let (trace, messages) = state.recorder.open(PORT, 0).unwrap();
        click(&state, 0);
        happens(&state);
        run(&state, 0, trace, &messages, &mut two_copies());
        assert!(state.recorder.mark(0, Seen::default()).is_none());
        let lines = load(&folder.file()).unwrap();
        assert!(matches!(lines[1].req, AgentRequest::Click { .. }));
        match lines.last().unwrap().note.clone() {
            Some(Note::Ended { why, detail }) => (lines.len(), why, detail),
            other => panic!("{other:?}"),
        }
    };
    let fail = |state: &ViewState| {
        let event = LiveEvent::Wheel {
            units: 120,
            horizontal: false,
        };
        let mark = state.recorder.mark(0, Seen::default());
        let queued = [Queued { event, mark }];
        state.recorder.failed(&queued, "the pipe broke");
    };
    let detail = Some("the pipe broke".to_string());
    assert_eq!(
        end("failed", &|s| {
            fail(s);
            // Never after a step that may be missing.
            click(s, 0);
        }),
        (3, EndedBy::InputFailed, detail.clone())
    );
    assert_eq!(
        end("lost", &|s| {
            fail(s);
            s.cells[0].lock().status = CellStatus::Disconnected;
        }),
        (3, EndedBy::ConnectionLost, detail)
    );
    assert_eq!(
        end("closed", &|s| s.recorder.end(EndedBy::ViewClosed)),
        (3, EndedBy::ViewClosed, None)
    );
}

#[test]
fn an_app_that_died_still_gets_the_input_before_it() {
    let folder = Folder::new("dead");
    let state = recording(&folder, 1);
    let (trace, messages) = state.recorder.open(PORT, 0).unwrap();
    click(&state, 0);
    {
        let mut cell = state.cells[0].lock();
        (cell.status, cell.disconnected) = (CellStatus::Closed, true);
    }
    run(&state, 0, trace, &messages, &mut two_copies());
    let lines = load(&folder.file()).unwrap();
    assert!(
        matches!(lines[1].req, AgentRequest::Click { .. }),
        "{lines:#?}"
    );
    assert_eq!(state.recorder.reports()[0].ended, EndedBy::ConnectionLost);
}

#[test]
fn an_existing_file_is_kept_without_force() {
    let folder = Folder::new("exists");
    fs::create_dir_all(&folder.0).unwrap();
    fs::write(folder.file(), "mine").unwrap();
    let mut options = RecordOptions {
        file: Some(folder.file()),
        ..Default::default()
    };
    assert!(options.check().unwrap_err().to_string().contains("--force"));
    assert!(Trace::create(&folder.file(), PORT, false).is_err());
    assert_eq!(fs::read_to_string(folder.file()).unwrap(), "mine");
    options.force = true;
    options.check().unwrap();
    Trace::create(&folder.file(), PORT, true).unwrap();
    assert_eq!(load(&folder.file()).unwrap().len(), 1);
}
