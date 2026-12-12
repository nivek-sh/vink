use super::report::{ScenarioReport, StepReport};
use super::*;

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
