use super::fake::{Fake, Got, PORT, Recording, move_to, req, run as game, window, world};
use super::*;
use crate::imagediff;
use crate::recorder::{FORMAT, RunState};
use serde::Deserialize;

fn replay(on: &mut Fake, rec: &Recording, opts: &ReplayOptions) -> Value {
    run(on, &rec.0, Path::new(""), opts).unwrap()
}

fn ok(out: &Value) {
    assert_eq!(out["failed"], 0, "{out:#}");
    assert!(out.get("deviation").is_none());
}

/// The first deviation: its step (from 1) and kind.
fn deviation(out: &Value) -> (u64, &str) {
    let d = &out["deviation"];
    assert!(d.is_object(), "{out:#}");
    assert!(deviation_text(out).is_some());
    (d["step"].as_u64().unwrap(), d["kind"].as_str().unwrap())
}

fn button(name: &str) -> Value {
    json!({
        "depth": 1, "name": name, "type": "button",
        "center_x": 30, "center_y": 40, "enabled": true
    })
}

/// Two copies of one app, launched as `game` and `game@b`.
struct Copies {
    /// Pids, window handles and places of `game` and `game@b`.
    pids: [u32; 2],
    hwnds: [isize; 2],
    places: [(i32, i32); 2],
    /// How long each takes to show its window.
    load_ms: [u64; 2],
    ids: [&'static str; 2],
}

const LABELS: [&str; 2] = ["game", "game@b"];

impl Copies {
    fn window(&self, i: usize) -> WindowInfo {
        let mut w = window(self.hwnds[i], self.pids[i], "Game - 60 FPS");
        move_to(&mut w, self.places[i].0, self.places[i].1);
        w
    }

    /// Makes launch number `i` start copy `i`.
    fn launches(&self, on: &mut Fake) {
        for (i, label) in LABELS.into_iter().enumerate() {
            let (w, r) = (self.window(i), game(self.ids[i], Some(label), self.pids[i]));
            let load = self.load_ms[i];
            on.launches.push_back(Box::new(move |f: &mut Fake| {
                let id = r.run_id.clone();
                f.world.runs.push(r);
                f.after(load, move |f| {
                    f.controls.insert(w.hwnd, vec![button("Start")]);
                    f.open(w);
                });
                id
            }));
        }
    }

    fn got(&self, on: &Fake) -> Vec<Got<&'static str>> {
        on.got
            .iter()
            .map(|(op, pid, at)| {
                let i = self.pids.iter().position(|p| p == pid);
                (op.clone(), i.map_or("nobody", |i| LABELS[i]), *at)
            })
            .collect()
    }
}

fn launch(label: &str) -> Value {
    json!({ "op": "launch", "exe": r"C:\Games\game.exe", "label": label })
}

/// Drives both copies in turn, naming them by run as `--profile` does.
fn drive_both(on: &mut Fake, a: &str, b: &str) -> Recording {
    let mut rec = Recording::default();
    rec.add(on, 0, launch("game"));
    rec.add(on, 100, launch("game@b"));
    let click = |run: &str, x: i32| json!({ "op": "click", "x": x, "y": 50, "run_id": run, "client_area": true });
    rec.add(on, 3000, click(a, 10));
    rec.add(on, 200, click(b, 20));
    rec.add(
        on,
        200,
        json!({ "op": "type_text", "text": "a", "focus_process": "game.exe", "run_id": a }),
    );
    rec.add(
        on,
        200,
        json!({ "op": "key", "keys": ["Return"], "run_id": b }),
    );
    rec.add(
        on,
        200,
        json!({ "op": "ui_act", "name": "start", "run_id": a }),
    );
    rec.add(
        on,
        200,
        json!({ "op": "scroll", "delta": -1, "x": 5, "y": 6, "run_id": b }),
    );
    rec.add(on, 200, json!({ "op": "stop", "label": "game@b" }));
    rec
}

const RECORDED: Copies = Copies {
    pids: [11, 12],
    hwnds: [101, 102],
    places: [(0, 0), (900, 0)],
    load_ms: [1000, 1500],
    ids: ["r1-1", "r1-2"],
};

#[test]
fn no_action_ends_in_the_wrong_copy() {
    let mut on = Fake::default();
    RECORDED.launches(&mut on);
    let rec = drive_both(&mut on, "r1-1", "r1-2");
    let wanted = RECORDED.got(&on);
    assert_eq!(wanted.len(), 7);
    assert!(wanted.iter().all(|g| g.1 != "nobody"));

    // New pids and handles, even those of the other copy; windows that moved,
    // swapped or lie on top of each other; loads from instant to slow.
    let places = [
        [(0, 0), (900, 0)],
        [(900, 0), (0, 0)],
        [(300, 200), (300, 200)],
        [(40, 40), (0, 0)],
    ];
    let loads = [[0, 0], [9000, 200], [200, 9000], [12_000, 12_000]];
    let ids = [([511, 512], [701, 702]), ([12, 11], [102, 101])];
    for places in places {
        for load_ms in loads {
            for (pids, hwnds) in ids {
                let copies = Copies {
                    pids,
                    hwnds,
                    places,
                    load_ms,
                    ids: ["r9-4", "r9-5"],
                };
                let mut on = Fake::default();
                copies.launches(&mut on);
                let out = replay(&mut on, &rec, &ReplayOptions::default());
                ok(&out);
                assert_eq!(copies.got(&on), wanted, "{places:?} {load_ms:?} {pids:?}");
                assert_eq!(out["runs"], json!({ "r1-1": "r9-4", "r1-2": "r9-5" }));
            }
        }
    }
}

#[test]
fn copies_that_were_already_open_are_told_apart_or_refused() {
    let before = || {
        world(
            vec![
                game("r1-1", Some("game"), 11),
                game("r1-2", Some("game@b"), 12),
            ],
            vec![window(101, 11, "Game"), window(102, 12, "Game")],
        )
    };
    let mut rec = Recording::default();
    rec.add(
        &mut Fake::new(before()),
        0,
        json!({ "op": "key", "keys": ["A"], "run_id": "r1-2" }),
    );
    let opts = ReplayOptions::default();
    let mut on = Fake::new(world(
        vec![
            game("r9-1", Some("game@b"), 91),
            game("r9-2", Some("game"), 92),
        ],
        vec![window(902, 92, "Game"), window(901, 91, "Game")],
    ));
    ok(&replay(&mut on, &rec, &opts));
    assert_eq!(on.got, [("key".to_string(), 91, None)]);

    // Two runs with that name: nothing is sent, at once.
    on.world.runs[1].label = Some("game@b".into());
    on.got.clear();
    let started = on.now;
    let out = replay(&mut on, &rec, &opts);
    assert_eq!(deviation(&out), (1, "ambiguous_run"));
    assert!(
        out["deviation"]["hint"]
            .as_str()
            .unwrap()
            .contains("--link")
    );
    assert!(on.got.is_empty());
    assert_eq!(on.now, started);
    // Unless the user says which one.
    let chosen = ReplayOptions {
        links: vec![parse_link("game@b=r9-2").unwrap()],
        ..ReplayOptions::default()
    };
    ok(&replay(&mut on, &rec, &chosen));
    assert_eq!(on.got, [("key".to_string(), 92, None)]);
}

#[test]
fn a_copy_started_outside_vink_does_not_get_the_input() {
    // Recorded by process name, with one copy open.
    let mut rec = Recording::default();
    rec.add(
        &mut Fake::new(world(vec![], vec![window(101, 11, "Game")])),
        0,
        json!({ "op": "click", "x": 1, "y": 2, "relative_to_process": "game.exe" }),
    );
    assert!(rec.0[0].target.as_ref().unwrap().run.is_none());
    let mut on = Fake::new(world(
        vec![],
        vec![window(901, 91, "Game"), window(902, 92, "Game")],
    ));
    let out = replay(&mut on, &rec, &ReplayOptions::default());
    assert_eq!(deviation(&out), (1, "ambiguous_window"));
    assert!(on.got.is_empty());
}

#[test]
fn a_launch_that_hands_over_to_an_open_copy_stops_the_replay() {
    let mut on = Fake::default();
    RECORDED.launches(&mut on);
    let rec = drive_both(&mut on, "r1-1", "r1-2");
    // A copy is open, and the launched process leaves the work to it.
    let mut on = Fake::new(world(vec![], vec![window(501, 51, "Game - 60 FPS")]));
    for (id, label) in [("r9-1", "game"), ("r9-2", "game@b")] {
        on.launches.push_back(Box::new(move |f: &mut Fake| {
            let mut r = game(id, Some(label), 61);
            (r.running, r.exit_code) = (false, Some(0));
            f.world.runs.push(r);
            id.into()
        }));
    }
    let out = replay(&mut on, &rec, &ReplayOptions::default());
    assert_eq!(deviation(&out), (3, "run_ended"));
    assert!(
        out["deviation"]["found"]
            .as_str()
            .unwrap()
            .contains("code 0")
    );
    assert!(on.got.is_empty());
    assert_eq!(out["not_reached"], 6);
}

/// One copy open as a run, in both sessions.
fn one(id: &str, pid: u32, hwnd: isize) -> Fake {
    let mut on = Fake::new(world(
        vec![game(id, Some("game"), pid)],
        vec![window(hwnd, pid, "Game")],
    ));
    on.controls.insert(hwnd, vec![button("Start")]);
    on
}

#[test]
fn checks_are_waited_for_with_a_timeout() {
    let mut on = one("r1-1", 11, 101);
    let mut rec = Recording::default();
    let click = json!({ "op": "click", "x": 1, "y": 2, "run_id": "r1-1", "client_area": true });
    let target = rec.add(&mut on, 100, click.clone()).target.clone();
    let check = |on: Expect, timeout_ms| Recorded {
        req: AgentRequest::Ping,
        target: target.clone(),
        wait: vec![Check { on, timeout_ms }],
        ..rec.0[0].clone()
    };
    let text = |t: &str| Expect::Text {
        text: t.into(),
        lang: None,
    };
    let health = Expect::Health {
        state: RunState::Running,
    };
    let control = Expect::Ui {
        name: Some("Start".into()),
        control_type: None,
        exact: true,
    };
    let steps = vec![
        check(text("ready"), None),
        check(health, None),
        check(control, None),
        rec.0[0].clone(),
    ];
    let rec = Recording(steps);
    let mut slow = one("r9-1", 91, 901);
    slow.texts.insert(901, "Loading".into());
    slow.after(9000, |f| {
        f.texts.insert(901, "Ready to play".into());
    });
    let out = replay(&mut slow, &rec, &ReplayOptions::default());
    ok(&out);
    assert_eq!(out["sent"], 1);
    assert!(out["steps"][0]["took_ms"].as_u64().unwrap() >= 9000);
    assert_eq!(out["steps"][0]["recorded_ms"], 100);

    // The text never comes: nothing is clicked.
    for (timeout_ms, recorded, waited) in [
        (None, None, DEFAULT_TIMEOUT_MS),
        (None, Some(700), 700),
        (Some(2000), Some(700), 2000),
    ] {
        let rec = Recording(vec![check(text("ready"), recorded), rec.0[3].clone()]);
        let mut stuck = one("r9-1", 91, 901);
        stuck.texts.insert(901, "Loading".into());
        let opts = ReplayOptions {
            timeout_ms,
            ..ReplayOptions::default()
        };
        let out = replay(&mut stuck, &rec, &opts);
        assert_eq!(deviation(&out), (1, "condition"));
        assert_eq!(out["deviation"]["expected"], "the text \"ready\"");
        assert_eq!(out["deviation"]["found"], "the text \"Loading\"");
        assert!(stuck.got.is_empty());
        assert_eq!(ms(stuck.now), waited);
    }
}

#[test]
fn an_image_check_compares_with_the_saved_picture() {
    let folder = std::env::temp_dir().join(format!("vink-replay-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let mut on = one("r1-1", 11, 101);
    on.texts.insert(101, "menu".into());
    let picture = on.image(PORT, 101, true).unwrap();
    imagediff::write_png(&folder.join("s.1.png"), &picture).unwrap();
    let image: Expect =
        serde_json::from_value(json!({ "on": "image", "file": "s.1.png" })).unwrap();
    assert!(matches!(image, Expect::Image { threshold: 8, .. }));
    assert_eq!(look_for(&mut on, PORT, 101, &image, &folder), Ok(()));
    on.texts.insert(101, "a level".into());
    let found = look_for(&mut on, PORT, 101, &image, &folder).unwrap_err();
    assert_eq!(found, "100.00% of it different");
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_control_must_be_the_recorded_one() {
    let mut on = one("r1-1", 11, 101);
    let mut rec = Recording::default();
    let act = json!({ "op": "ui_act", "control_type": "button", "run_id": "r1-1" });
    assert_eq!(
        rec.add(&mut on, 0, act).seen.control.as_ref().unwrap().name,
        "Start"
    );
    let mut late = one("r9-1", 91, 901);
    late.controls.insert(901, vec![button("Skip intro")]);
    late.after(4000, |f| {
        f.controls.insert(901, vec![button("Start")]);
    });
    ok(&replay(&mut late, &rec, &ReplayOptions::default()));
    assert_eq!(late.got.len(), 1);

    let mut other = one("r9-1", 91, 901);
    other.controls.insert(901, vec![button("Quit")]);
    let out = replay(&mut other, &rec, &ReplayOptions::default());
    assert_eq!(deviation(&out), (1, "condition"));
    assert_eq!(out["deviation"]["found"], "the button \"Quit\"");
    assert!(other.got.is_empty());
}

#[test]
fn a_crash_is_reported_without_waiting_for_the_timeout() {
    let mut rec = Recording::default();
    let key = json!({ "op": "key", "keys": ["A"], "run_id": "r1-1" });
    rec.add(&mut one("r1-1", 11, 101), 0, key);
    let mut on = one("r9-1", 91, 901);
    on.world.windows.clear();
    on.after(600, |f| f.world.runs[0].running = false);
    let out = replay(&mut on, &rec, &ReplayOptions::default());
    assert_eq!(deviation(&out), (1, "run_ended"));
    assert!(ms(on.now) < 1000);
}

#[test]
fn a_request_that_fails_because_the_app_ended_says_so() {
    let mut rec = Recording::default();
    let click = json!({ "op": "click", "x": 5, "y": 5, "button": "left", "double": false, "run_id": "r1-1" });
    rec.add(&mut one("r1-1", 11, 101), 0, click);
    for (after, kind) in [(Some(500), "run_ended"), (None, "failed")] {
        let mut on = one("r9-1", 91, 901);
        on.dies_on_click = Some(("r9-1".into(), after));
        let out = replay(&mut on, &rec, &ReplayOptions::default());
        assert_eq!(deviation(&out), (1, kind));
        assert!(ms(on.now) < 4000);
    }
}

#[test]
fn who_kept_a_step_from_being_done_is_told_apart_from_the_app() {
    /// No agent answers.
    struct Gone(Fake);
    impl Session for Gone {
        fn send(&mut self, _: u16, _: &AgentRequest) -> Result<AgentResponse> {
            bail!("no agent")
        }
        fn world(&mut self, _: u16) -> Result<World> {
            bail!("no agent")
        }
        fn image(&mut self, port: u16, hwnd: isize, area: bool) -> Result<Image> {
            self.0.image(port, hwnd, area)
        }
        fn text(&mut self, port: u16, hwnd: isize, lang: Option<&str>) -> Result<OcrOutput> {
            self.0.text(port, hwnd, lang)
        }
        fn now(&self) -> Duration {
            self.0.now()
        }
        fn sleep(&mut self, time: Duration) {
            self.0.sleep(time);
        }
    }

    let mut rec = Recording::default();
    let key = json!({ "op": "key", "keys": ["A"], "run_id": "r1-1" });
    rec.add(&mut one("r1-1", 11, 101), 0, key);
    let mut on = one("r9-1", 91, 901);
    on.world.runs[0].controller = Some(crate::turns::Controller::Person);
    let out = replay(&mut on, &rec, &ReplayOptions::default());
    assert_eq!(deviation(&out), (1, "other_control"));
    let mut gone = Gone(one("r9-1", 91, 901));
    let out = run(&mut gone, &rec.0, Path::new(""), &ReplayOptions::default()).unwrap();
    assert_eq!(deviation(&out), (1, "no_agent"));
}

#[test]
fn a_resized_window_is_a_deviation_for_points_only() {
    let mut on = one("r1-1", 11, 101);
    let mut rec = Recording::default();
    rec.add(
        &mut on,
        0,
        json!({ "op": "key", "keys": ["A"], "run_id": "r1-1" }),
    );
    rec.add(
        &mut on,
        0,
        json!({ "op": "click", "x": 1, "y": 2, "run_id": "r1-1", "client_area": true }),
    );
    let smaller = || {
        let mut on = one("r9-1", 91, 901);
        on.world.windows[0].client_width = 640;
        on
    };
    let out = replay(&mut smaller(), &rec, &ReplayOptions::default());
    assert_eq!(deviation(&out), (2, "other_size"));
    let opts = ReplayOptions {
        size_tolerance: 200,
        ..ReplayOptions::default()
    };
    ok(&replay(&mut smaller(), &rec, &opts));
}

#[test]
fn keys_reach_a_window_that_is_not_the_largest() {
    let key = json!({ "op": "key", "keys": ["A"], "run_id": "r1-1" });
    let mut rec = Recording::default();
    rec.add(&mut one("r1-1", 11, 101), 0, key);
    let mut on = one("r9-1", 91, 901);
    let mut console = window(950, 91, "Console");
    console.width = 2000;
    on.open(console);
    ok(&replay(&mut on, &rec, &ReplayOptions::default()));
    assert!(matches!(
        on.sent.last().unwrap(),
        AgentRequest::Key { frame_id: Some(f), .. } if f == "f901"
    ));
}

#[test]
fn recorded_pauses_are_kept_only_when_asked_or_while_holding() {
    let mut on = one("r1-1", 11, 101);
    let mut rec = Recording::default();
    let key = |op: &str| json!({ "op": op, "keys": ["W"], "run_id": "r1-1" });
    rec.add(&mut on, 5000, key("key"));
    rec.add(&mut on, 5000, key("key_down"));
    rec.add(&mut on, 2000, key("key_up"));
    rec.add(&mut on, 5000, key("key"));
    let time = |speed| {
        let mut on = one("r9-1", 91, 901);
        let opts = ReplayOptions {
            speed,
            ..ReplayOptions::default()
        };
        ok(&replay(&mut on, &rec, &opts));
        ms(on.now)
    };
    // The fake window settles in 50 ms.
    assert_eq!(time(None), 2000 + 3 * 50);
    assert_eq!(time(Some(1.0)), 17_000);
    assert_eq!(time(Some(2.0)), 8500);
    assert_eq!(time(Some(0.0)), 0);
}

#[test]
fn a_deviation_lets_go_of_held_keys() {
    let mut on = one("r1-1", 11, 101);
    let mut rec = Recording::default();
    rec.add(
        &mut on,
        0,
        json!({ "op": "key_down", "keys": ["W"], "run_id": "r1-1" }),
    );
    rec.add(&mut on, 0, json!({ "op": "exec", "command": "check" }));
    let mut on = one("r9-1", 91, 901);
    on.exit_code = 3;
    let out = replay(&mut on, &rec, &ReplayOptions::default());
    assert_eq!(deviation(&out), (2, "other_result"));
    assert_eq!(out["deviation"]["expected"], "exit code 0");
    assert_eq!(out["deviation"]["found"], "exit code 3 (boom)");
    let ops: Vec<&str> = on.got.iter().map(|g| g.0.as_str()).collect();
    assert_eq!(ops, ["key_down", "key_up"]);
}

#[test]
fn a_stop_ends_only_what_it_ended() {
    let both = |x: u32| {
        Fake::new(world(
            vec![
                game("n1", Some("game"), x + 1),
                game("n2", Some("game@b"), x + 2),
            ],
            vec![],
        ))
    };
    let stop = |label: &str| json!({ "op": "stop", "label": label });
    let mut rec = Recording::default();
    let mut on = both(10);
    rec.add(&mut on, 0, stop("game@b"));
    rec.add(&mut on, 0, stop("game@c"));
    let mut on = both(90);
    let out = replay(&mut on, &rec, &ReplayOptions::default());
    ok(&out);
    assert_eq!(on.got, [("stop".to_string(), 92, None)]);
    assert_eq!(out["steps"][1]["sent"], false);
}

#[test]
fn steps_for_no_app_need_consent() {
    let mut on = one("r1-1", 11, 101);
    let mut rec = Recording::default();
    let l = rec.add(&mut on, 0, json!({ "op": "click", "x": 60, "y": 70 }));
    assert!(l.unlinked.is_some() && l.target.is_none());
    let mut on = one("r9-1", 91, 901);
    let out = replay(&mut on, &rec, &ReplayOptions::default());
    assert_eq!(deviation(&out), (1, "unlinked"));
    assert!(on.got.is_empty());
    assert_eq!(out["limits"].as_array().unwrap().len(), 1);
    let opts = ReplayOptions {
        allow_unlinked: true,
        ..ReplayOptions::default()
    };
    ok(&replay(&mut on, &rec, &opts));
    assert_eq!(on.got.len(), 1);
}

#[test]
fn keep_going_skips_what_it_cannot_link() {
    let mut on = one("r1-1", 11, 101);
    let mut rec = Recording::default();
    rec.add(&mut on, 0, json!({ "op": "click", "x": 60, "y": 70 }));
    rec.add(
        &mut on,
        0,
        json!({ "op": "key", "keys": ["A"], "run_id": "r1-1" }),
    );
    let mut on = one("r9-1", 91, 901);
    let opts = ReplayOptions {
        keep_going: true,
        ..ReplayOptions::default()
    };
    let out = replay(&mut on, &rec, &opts);
    assert_eq!(deviation(&out), (1, "unlinked"));
    assert_eq!((&out["failed"], &out["sent"]), (&json!(1), &json!(1)));
    assert_eq!(on.got, [("key".to_string(), 91, None)]);
}

#[test]
fn a_failed_launch_does_not_hand_its_steps_to_an_open_copy() {
    let mut on = Fake::default();
    RECORDED.launches(&mut on);
    let rec = drive_both(&mut on, "r1-1", "r1-2");
    // The same app is open, and nothing can be launched.
    let mut on = one("r9-1", 91, 901);
    let opts = ReplayOptions {
        keep_going: true,
        ..ReplayOptions::default()
    };
    let out = replay(&mut on, &rec, &opts);
    assert_eq!(deviation(&out), (1, "failed"));
    assert_eq!(out["failed"], 9);
    assert!(on.got.is_empty());
}

#[test]
fn a_title_recorded_while_loading_does_not_have_to_come_back() {
    let mut on = one("r1-1", 11, 101);
    on.world.windows[0].title = "Loading".into();
    let mut rec = Recording::default();
    let key = json!({ "op": "key", "keys": ["A"], "run_id": "r1-1" });
    let wait = json!({ "op": "focus", "run_id": "r1-1" });
    rec.add(&mut on, 0, wait);
    on.world.windows[0].title = "Level 1".into();
    rec.add(&mut on, 0, key);
    let mut fast = one("r9-1", 91, 901);
    fast.world.windows[0].title = "Level 2".into();
    ok(&replay(&mut fast, &rec, &ReplayOptions::default()));
    assert_eq!(ms(fast.now), 0);
}

#[test]
fn a_control_is_clicked_only_where_its_own_copy_is() {
    let act = json!({ "op": "ui_act", "name": "Start", "run_id": "r1-1" });
    let mut rec = Recording::default();
    rec.add(&mut one("r1-1", 11, 101), 0, act);
    // Behind another copy, in an app with its own input: it is brought to
    // the front first, as the click is the screen's.
    let mut on = one("r9-1", 91, 901);
    on.world.runs[0].own_input = serde_json::from_value(json!([{ "pid": 91 }])).unwrap();
    on.world.runs.push(game("r9-2", Some("game@b"), 92));
    on.open(window(902, 92, "Game"));
    ok(&replay(&mut on, &rec, &ReplayOptions::default()));
    let n = on.sent.len();
    assert!(matches!(
        on.sent[n - 2..],
        [
            AgentRequest::Focus {
                hwnd: Some(901),
                ..
            },
            AgentRequest::UiAct {
                hwnd: Some(901),
                ..
            }
        ]
    ));
}

/// Lines as vink 0.1.0-alpha.16 wrote them.
const OLD: &str = r#"
{"t_ms":1000,"port":1,"req":{"op":"run_health","run_id":"r1-1","tail_lines":20,"format":"png"}}
{"t_ms":4000,"port":1,"req":{"op":"key","keys":["Return"],"hold_ms":80,"delay_ms":80,"focus_process":"game.exe"}}
{"t_ms":5000,"port":1,"req":{"op":"click","x":60,"y":70,"button":"left","double":false,"relative_to_process":null,"relative_to_hwnd":null,"client_area":false,"hold_ms":60}}
"#;

fn old(text: &str) -> Recording {
    let lines = text.lines().filter(|l| !l.is_empty());
    Recording(lines.map(|l| serde_json::from_str(l).unwrap()).collect())
}

#[test]
fn older_recordings_replay_at_their_times_and_say_their_limits() {
    let mut on = one("r9-1", 91, 901);
    let out = replay(&mut on, &old(OLD), &ReplayOptions::default());
    ok(&out);
    assert_eq!((ms(on.now), on.got.len()), (5000, 2));
    assert_eq!(out["steps"][0]["sent"], false);
    let limit = out["limits"][0].as_str().unwrap();
    assert!(limit.starts_with("3 of 3 steps were recorded by an older vink"));

    // Two copies open: which one it was for is not known.
    on.open(window(902, 92, "Game"));
    on.got.clear();
    let out = replay(&mut on, &old(OLD), &ReplayOptions::default());
    assert_eq!(deviation(&out), (2, "ambiguous_window"));
    assert!(on.got.is_empty());
}

#[test]
fn older_lines_with_handles_or_pids_are_not_sent() {
    let w = one("r9-1", 91, 901).world;
    let miss = |v: Value| old_line_miss(&req(v), &w).map(|m| m.kind);
    let unlinked = Some(Kind::Unlinked);
    assert_eq!(miss(json!({ "op": "kill", "pid": 4 })), unlinked);
    assert_eq!(miss(json!({ "op": "focus", "hwnd": 901 })), unlinked);
    assert_eq!(miss(json!({ "op": "focus", "process_name": "game" })), None);
    assert_eq!(miss(json!({ "op": "stop", "label": "game" })), None);
    let mut two = w.clone();
    two.runs.push(game("r9-2", Some("game"), 92));
    let stop = req(json!({ "op": "stop", "label": "game" }));
    assert_eq!(old_line_miss(&stop, &two).unwrap().kind, Kind::AmbiguousRun);
}

#[test]
fn a_run_id_of_an_older_recording_is_not_trusted() {
    // The new session gave the recorded id to another copy. Nothing is read
    // from the id itself.
    let recorded = "0f/Run id:7";
    let mut on = Fake::new(world(
        vec![
            game(recorded, Some("game@a"), 91),
            game("another=kind.of+id", Some("game@b"), 92),
        ],
        vec![window(901, 91, "Game"), window(902, 92, "Game")],
    ));
    let key = json!({ "op": "key", "keys": ["F5"], "run_id": recorded });
    let line = |req: &Value| old(&json!({ "t_ms": 0, "port": 1, "req": req }).to_string());
    let others = [
        json!({ "op": "stop", "run_id": recorded }),
        json!({ "op": "kill", "run_id": recorded }),
        json!({ "op": "key_up", "keys": ["W"], "run_id": recorded }),
        json!({ "op": "key", "keys": ["F5"], "frame_id": "1-2" }),
    ];
    for req in others.iter().chain([&key]) {
        let out = replay(&mut on, &line(req), &ReplayOptions::default());
        assert_eq!(deviation(&out), (1, "unlinked"), "{req}");
        let hint = out["deviation"]["hint"].as_str().unwrap();
        assert!(hint.contains("--link"));
    }
    assert!(on.sent.is_empty() && on.got.is_empty());

    let linked = |to: &str| ReplayOptions {
        links: vec![parse_link(&format!("{recorded}={to}")).unwrap()],
        ..ReplayOptions::default()
    };
    let out = replay(&mut on, &line(&key), &linked("gone"));
    assert_eq!(deviation(&out), (1, "missing_run"));
    assert!(on.sent.is_empty());
    let out = replay(&mut on, &line(&key), &linked("another=kind.of+id"));
    ok(&out);
    assert_eq!(out["steps"][0]["run_id"], "another=kind.of+id");
    assert_eq!(on.got, [("key".to_string(), 92, None)]);

    on.got.clear();
    let as_recorded = ReplayOptions {
        allow_unlinked: true,
        ..ReplayOptions::default()
    };
    ok(&replay(&mut on, &line(&key), &as_recorded));
    assert_eq!(on.got, [("key".to_string(), 91, None)]);
}

#[test]
fn an_older_vink_can_read_new_lines() {
    #[derive(Deserialize)]
    struct Old {
        t_ms: u64,
        port: u16,
        req: AgentRequest,
    }
    let mut on = one("r1-1", 11, 101);
    let mut rec = Recording::default();
    rec.add(
        &mut on,
        7,
        json!({ "op": "key", "keys": ["A"], "run_id": "r1-1" }),
    );
    assert_eq!(rec.0[0].v, Some(FORMAT));
    let line = serde_json::to_string(&rec.0[0]).unwrap();
    let old: Old = serde_json::from_str(&line).unwrap();
    assert_eq!((old.t_ms, old.port), (7, PORT));
    assert!(matches!(old.req, AgentRequest::Key { .. }));
}

#[test]
fn links_are_parsed() {
    assert_eq!(
        parse_link("game@b = r9-2"),
        Ok(("game@b".into(), "r9-2".into()))
    );
    for bad in ["game", "=r1", "game="] {
        assert!(parse_link(bad).is_err(), "{bad}");
    }
}
