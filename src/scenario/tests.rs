use std::rc::Rc;

use super::report::{ScenarioReport, StepReport};
use super::steps::{Context, run_steps};
use super::*;
use crate::limits::{Check, Judged, Verdict};
use crate::replay::Session;
use crate::replay::fake::{Fake, PORT, run, window, world};

const SAMPLE: &str = r#"
name = "Notepad smoke"

[target]
profile = "notepad"
client_area = true

[options]
frames_on_failure = 3

[[steps]]
do = "run"
restart = true

[[steps]]
label = "say hello"
do = "type"
text = "hello"

[[steps]]
do = "key"
keys = ["Control+A"]

[[steps]]
do = "ui"
name = "Save"
type = "button"

[[steps]]
do = "expect_text"
text = "hello"
timeout_ms = 5000

[[steps]]
do = "expect_screenshot"
baseline = "baselines/notepad.png"
max_ratio = 0.01
masks = ["0,0,100,20"]

[[steps]]
do = "exec"
command = "echo hi"
expect_stdout = "hi"

[[steps]]
do = "expect_process"
running = false
"#;

#[test]
fn parses_a_scenario() {
    let s: Scenario = toml::from_str(SAMPLE).unwrap();
    assert_eq!(s.name.as_deref(), Some("Notepad smoke"));
    assert_eq!(s.target.profile.as_deref(), Some("notepad"));
    assert_eq!(s.options.frames_on_failure, 3);
    assert!(s.options.up);
    let kinds: Vec<_> = s.steps.iter().map(|d| d.step.kind()).collect();
    assert_eq!(
        kinds,
        [
            "run",
            "type",
            "key",
            "ui",
            "expect_text",
            "expect_screenshot",
            "exec",
            "expect_process"
        ]
    );
    assert_eq!(s.steps[1].label.as_deref(), Some("say hello"));
    match &s.steps[3].step {
        Step::Ui {
            name,
            control_type,
            action,
            ..
        } => {
            assert_eq!(name.as_deref(), Some("Save"));
            assert_eq!(control_type.as_deref(), Some("button"));
            assert_eq!(*action, UiAction::Invoke);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn example_scenarios_parse() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/scenarios");
    for file in collect(&[dir]).unwrap() {
        load(&file).unwrap_or_else(|e| panic!("{e:#}"));
    }
}
#[test]
fn rejects_unknown_steps_and_fields() {
    assert!(toml::from_str::<Scenario>("[[steps]]\ndo = \"dance\"").is_err());
    assert!(toml::from_str::<Scenario>("colour = 1\nsteps = []").is_err());
}

#[test]
fn junit_reports_failures_and_skips() {
    let reports = vec![ScenarioReport {
        name: "a <b>".into(),
        file: "a.toml".into(),
        passed: false,
        duration_ms: 1500,
        limits: None,
        measurements: vec![],
        skipped: 2,
        steps: vec![
            StepReport {
                index: 1,
                name: "run".into(),
                ok: true,
                duration_ms: 1000,
                message: None,
                artifacts: vec![],
            },
            StepReport {
                index: 2,
                name: "expect_text".into(),
                ok: false,
                duration_ms: 500,
                message: Some("Text \"x\" did not appear".into()),
                artifacts: vec!["f.png".into()],
            },
        ],
    }];
    let xml = junit(&reports);
    assert!(xml.contains("tests=\"4\" failures=\"1\""));
    assert!(xml.contains("name=\"a &lt;b&gt;\""));
    assert!(xml.contains("<failure message=\"Text &quot;x&quot; did not appear\">"));
    assert!(xml.contains("<system-out>f.png</system-out>"));
    assert!(xml.contains("skipped=\"2\""));
}

#[test]
fn collects_scenarios_from_folders() {
    let dir = std::env::temp_dir().join(format!("vink-scen-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("b.toml"), "steps = []").unwrap();
    fs::write(dir.join("a.toml"), "steps = []").unwrap();
    fs::write(dir.join("notes.md"), "").unwrap();
    let files = collect(std::slice::from_ref(&dir)).unwrap();
    assert_eq!(files.len(), 2);
    assert!(files[0].ends_with("a.toml"));
    assert!(collect(&[]).is_err());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn unknown_fields_are_refused_everywhere() {
    let step = |s: &str| parse(&format!("[[steps]]\n{s}"), "t.toml").map(drop);
    let error = |s: &str| format!("{:#}", step(s).unwrap_err());
    for good in [
        "do = \"stop\"",
        "do = \"click\"\nx = 1\ny = 2",
        "do = \"click\"\non = { name = \"Save\", type = \"button\", at = [1, 2] }",
        "do = \"click\"\non = { x = 1, y = 2, window = [800, 600] }\ntarget = { title = \"A\" }",
        "do = \"type\"\ntext_env = \"T\"",
        "do = \"gamepad\"\nsteps = [{ buttons = [\"a\"] }]",
    ] {
        step(good).unwrap_or_else(|e| panic!("{good}: {e:#}"));
    }
    for (bad, why) in [
        ("do = \"stop\"\ncolour = 1", "colour"),
        ("do = \"key\"\nkeys = []\ntimeout_ms = 1", "timeout_ms"),
        ("do = \"gamepad\"\nsteps = [{ button = \"a\" }]", "buttons"),
        ("do = \"stop\"\ntarget = { titel = \"A\" }", "titel"),
        (
            "do = \"click\"\non = { text = \"A\", nth = 2 }",
            "unknown field",
        ),
        (
            "do = \"click\"\non = { text = \"A\", x = 2, y = 1 }",
            "one of",
        ),
        ("do = \"click\"\non = { exact = true }", "one of"),
        ("do = \"click\"\non = { x = 1 }", "both x and y"),
        (
            "do = \"click\"\non = { text = \"A\" }\nx = 1\ny = 1",
            "either",
        ),
        ("do = \"click\"", "either"),
        ("do = \"type\"", "either"),
        ("do = \"type\"\ntext = \"a\"\ntext_env = \"B\"", "either"),
        ("do = \"expect_ui\"", "name"),
    ] {
        let said = error(bad);
        assert!(said.contains(why), "{bad}: {said}");
    }
    assert!(error("do = \"click\"").contains("t.toml: step 1 (click)"));
    let bad = parse("steps = []\n[target]\nproces = \"a.exe\"", "t.toml").unwrap_err();
    assert!(format!("{bad:#}").contains("proces"), "{bad:#}");
}

/// The steps of a scenario with limits, over a simulated app that draws at
/// each of `fps` in turn. With 0 it crashes as soon as it opens.
fn with_limits(text: &str, fps: &[f64]) -> (Option<Judged>, usize, Vec<StepReport>) {
    let scenario = parse(text, "demo").unwrap();
    let mut s = Fake::new(world(vec![], vec![]));
    for (i, &fps) in fps.iter().enumerate() {
        s.launches.push_back(Box::new(move |s| {
            let (id, pid) = (format!("r{i}"), 10 + i as u32);
            let mut app = run(&id, Some("game"), pid);
            app.started_ms = s.unix_ms();
            s.world.runs.push(app);
            s.open(window(1 + i as isize, pid, "Game"));
            s.perf = Some(Rc::new(move |_, _| crate::bench::tests::drawing(fps)));
            if fps == 0.0 {
                s.end_run(&id);
                let run = s.world.runs.last_mut().unwrap();
                run.result = Some(crate::history::RunResult::Crashed);
            }
            id
        }));
    }
    let opts = TestOptions {
        port: PORT,
        update_baselines: false,
        artifacts: PathBuf::new(),
    };
    let cx = Context {
        opts: &opts,
        port: PORT,
        folder: PathBuf::new(),
        artifacts: PathBuf::new(),
        env: &|_| None,
    };
    let limits = scenario.limits.as_ref().unwrap();
    let mut once = |s: &mut dyn Session| run_steps(s, &scenario, &cx);
    let (steps, judged, measured) = super::run::with_limits(&mut s, PORT, limits, &mut once);
    // Each one is closed before the next one starts.
    assert!(s.world.runs.iter().all(|r| !r.running) || judged.is_none());
    (judged, measured.len(), steps.0)
}

const LIMITED: &str = r#"
[target]
process = "game.exe"
[limits]
times = 3
min_fps = 55
max_crashes = 1
max_start_ms = 5000
[[steps]]
do = "launch"
exe = "game.exe"
[[steps]]
do = "key"
keys = ["Return"]
"#;

#[test]
fn a_scenario_is_measured_after_its_last_step() {
    let verdict = |fps: &[f64]| {
        let (judged, count, steps) = with_limits(LIMITED, fps);
        assert_eq!((count, steps.len()), (fps.len(), 2));
        judged.unwrap().verdict
    };
    assert_eq!(verdict(&[60.0, 20.0, 60.0]), Verdict::Within);
    assert_eq!(verdict(&[20.0, 20.0, 60.0]), Verdict::Over);
    // A step that fails because the app crashed is for the limit of crashes.
    assert_eq!(verdict(&[60.0, 0.0, 60.0]), Verdict::Within);
    assert_eq!(verdict(&[0.0, 0.0, 60.0]), Verdict::Over);

    // Another one fails the scenario, as without limits.
    let fails = format!("{LIMITED}[[steps]]\ndo = \"todo\"\nwhat = \"the rest\"\n");
    let (judged, count, steps) = with_limits(&fails, &[60.0, 60.0, 60.0]);
    assert_eq!((judged, count), (None, 0));
    assert!(!steps.last().unwrap().ok);
}

#[test]
fn limits_need_an_app_to_start() {
    let text = "steps = []\n[limits]\nmin_fps = 5";
    assert!(parse(text, "demo").is_err());
    let wrong = LIMITED.replace("min_fps = 55", "min_fps = -1");
    assert!(parse(&wrong, "demo").is_err());
}

#[test]
fn junit_has_a_case_for_each_limit() {
    let check = |verdict| Check {
        limit: "min_fps".into(),
        value: 55.0,
        verdict,
        why: "2 of 3 <are> under it".into(),
        median: None,
        measured: vec![],
    };
    let mut report = ScenarioReport {
        name: "a".into(),
        file: "a.toml".into(),
        passed: false,
        duration_ms: 1,
        steps: vec![],
        skipped: 0,
        limits: Some(Judged {
            verdict: Verdict::Over,
            checks: [Verdict::Within, Verdict::Over, Verdict::Inconclusive]
                .map(check)
                .into(),
        }),
        measurements: vec![],
    };
    assert_eq!(report.outcome(), "FAIL");
    let xml = junit(std::slice::from_ref(&report));
    assert!(
        xml.contains("tests=\"3\" failures=\"1\" errors=\"1\""),
        "{xml}"
    );
    assert!(xml.contains("name=\"limit min_fps 55\" />"), "{xml}");
    assert!(xml.contains("<failure message=\"2 of 3 &lt;are&gt; under it\">"));
    assert!(xml.contains("<error message="));
    report.limits.as_mut().unwrap().verdict = Verdict::Inconclusive;
    assert_eq!(report.outcome(), "INCONCLUSIVE");
}
