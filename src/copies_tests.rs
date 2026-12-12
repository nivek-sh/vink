use clap::Parser;

use super::*;
use crate::fake_agent::{Answer, FakeAgent, alpha_16};
use crate::protocol::{DEFAULT_PORT, ImageFormat};

/// A profile `x` in a file of its own, whose agent is at `port`.
struct Spec(std::path::PathBuf);

impl Spec {
    fn new(port: u16) -> Self {
        let path =
            std::env::temp_dir().join(format!("vink-copies-{}-{port}.toml", std::process::id()));
        let text = format!(
            "[app]\nname = \"x\"\nlaunch_exe = 'C:\\x\\x.exe'\ntarget_process = \"x.exe\"\n[session]\nport = {port}\n"
        );
        std::fs::write(&path, text).unwrap();
        Self(path)
    }

    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

impl Drop for Spec {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The port of no agent.
const NO_AGENT: u16 = 9;

/// A run as alpha.16 tells it: `(run_id, label, running, has log files)`.
type Run = (&'static str, &'static str, bool, bool);

fn run((run_id, label, running, logs): Run) -> Value {
    let mut run = alpha_16()["replies"]["runs_one"][1]["data"].clone();
    run["run_id"] = run_id.into();
    run["label"] = label.into();
    run["running"] = running.into();
    if logs {
        run["log_files"] = json!(["x.log"]);
    }
    run
}

/// An agent with these runs, the oldest first.
fn agent(runs: &'static [Run]) -> FakeAgent {
    FakeAgent::new(move |req| {
        let one = |id: &Value| runs.iter().find(|r| r.0 == id.as_str().unwrap_or_default());
        let labelled = || runs.iter().rev().find(|r| req["label"] == r.1);
        match req["op"].as_str().unwrap() {
            "runs" if req["run_id"].is_string() => match one(&req["run_id"]) {
                Some(r) => Answer::ok(run(*r)),
                None => Answer::error("No run", None),
            },
            "runs" => {
                Answer::ok(json!({ "runs": runs.iter().map(|r| run(*r)).collect::<Vec<_>>() }))
            }
            "run_output" => {
                Answer::ok(json!({ "run_id": req["run_id"], "output_captured": false, "logs": [] }))
            }
            "run_health" => match one(&req["run_id"]).or_else(labelled) {
                Some(r) => Answer::ok(json!({ "run_id": r.0, "label": r.1 })),
                None => Answer::error("No run", None),
            },
            "kill" if req["run_id"].is_string() => {
                Answer::ok(json!({ "run_id": req["run_id"], "closed": [4], "terminated": [5, 6] }))
            }
            "kill" => Answer::ok(json!({ "killed_pids": [7] })),
            "stop" => Answer::ok(json!({ "stopped": [
                { "run_id": req["run_id"], "closed": [4], "terminated": [] },
            ] })),
            "process_status" => Answer::ok(json!({ "running": false })),
            other => panic!("unexpected {other}"),
        }
    })
}

fn health_of(spec: &Spec, instance: Option<&str>) -> Result<Value> {
    let query = HealthQuery {
        profile: Some(spec.path()),
        instance,
        run_id: None,
        tail_lines: 1,
        include_frame: false,
        max_width: None,
        format: ImageFormat::Png,
    };
    Ok(health(DEFAULT_PORT, &query)?.0)
}

fn logs_query<'a>(spec: &'a Spec, instance: Option<&'a str>) -> LogsQuery<'a> {
    LogsQuery {
        profile: Some(spec.path()),
        instance,
        run_id: None,
        tail: 1,
        file: None,
        history: false,
    }
}

fn kill_of(spec: &Spec, instance: Option<&str>) -> Result<Value> {
    let target = KillTarget {
        profile: Some(spec.path().into()),
        instance: instance.map(str::to_string),
        ..Default::default()
    };
    kill(DEFAULT_PORT, target)
}

/// What each command picks: the run, or a part of why it picks none.
#[test]
fn every_command_picks_the_copy_it_says() {
    let crashed_one: &[Run] = &[("r1", "x", false, true), ("r2", "x@b", true, true)];
    let named: &[Run] = &[("r1", "x@a", true, true), ("r2", "x@b", true, true)];
    let only_b: &[Run] = &[("r1", "x@b", false, true), ("r2", "x@b", true, true)];
    let all: &[Run] = &[
        ("r1", "x", true, true),
        ("r2", "x@a", true, true),
        ("r3", "x@b", true, true),
        ("r4", "xy", true, true),
    ];
    // runs, instance, the one to ask about, the one to act on
    for (runs, instance, asks, acts) in [
        (all, None, "r1", "r1"),
        (all, Some("a"), "r2", "r2"),
        (all, Some("b"), "r3", "r3"),
        (all, Some("c"), "x@a (r2)", "x@a (r2)"),
        // It is about the crash, and only b can be closed.
        (crashed_one, None, "r1", "r2"),
        (named, None, "several copies", "Multiple copies"),
        (only_b, None, "r2", "r2"),
        (&[], Some("b"), "no run of x@b", "No running copy"),
    ] {
        let fake = agent(runs);
        let spec = Spec::new(fake.port);
        let check = |what: &str, got: Result<Value>, expected: &str| match got {
            Ok(v) => assert_eq!(v["run_id"], expected, "{what} {runs:?} {instance:?}"),
            Err(e) => assert!(
                format!("{e:#}").contains(expected),
                "{what} {runs:?} {instance:?}: {e:#}"
            ),
        };
        check("health", health_of(&spec, instance), asks);
        check(
            "logs",
            logs(DEFAULT_PORT, &logs_query(&spec, instance)),
            asks,
        );
        check("kill", kill_of(&spec, instance), acts);
    }
}

#[test]
fn answers_say_which_run_they_are_about() {
    let fake = agent(&[("r1", "x", false, false), ("r2", "x@b", true, false)]);
    let spec = Spec::new(fake.port);
    assert_eq!(health_of(&spec, Some("b")).unwrap()["label"], "x@b");
    let data = logs(DEFAULT_PORT, &logs_query(&spec, Some("b"))).unwrap();
    assert_eq!(
        (&data["run_id"], &data["label"]),
        (&json!("r2"), &json!("x@b"))
    );
    let query = LogsQuery {
        run_id: Some("r2"),
        ..logs_query(&spec, None)
    };
    assert_eq!(logs(DEFAULT_PORT, &query).unwrap()["label"], "x@b");
    // Its unnamed copy followed no log file: not those of b, but its own.
    let data = logs(DEFAULT_PORT, &logs_query(&spec, None)).unwrap();
    assert!(
        data["files"].is_array() && data.get("run_id").is_none(),
        "{data}"
    );
}

#[test]
fn kill_always_says_what_it_ended() {
    let fake = agent(&[("r1", "x", true, false)]);
    let spec = Spec::new(fake.port);
    assert_eq!(
        kill_of(&spec, None).unwrap()["killed_pids"],
        json!([4, 5, 6])
    );
    let by_pid = KillTarget {
        pid: Some(7),
        ..Default::default()
    };
    assert_eq!(kill(fake.port, by_pid).unwrap()["killed_pids"], json!([7]));
    // Nothing known of the profile: what runs was started outside vink.
    let fake = agent(&[]);
    let spec = Spec::new(fake.port);
    kill_of(&spec, None).unwrap();
    assert_eq!(fake.requests().last().unwrap()["process_name"], "x.exe");
}

#[test]
fn stop_always_answers_with_stopped() {
    let second = Duration::from_secs(1);
    let fake = agent(&[("r1", "x", false, false)]);
    let spec = Spec::new(fake.port);
    let by_run = stop(DEFAULT_PORT, Some(spec.path()), None, Some("r1"), second).unwrap();
    assert_eq!(by_run["stopped"][0]["run_id"], "r1");
    let by_profile = stop(DEFAULT_PORT, Some(spec.path()), None, None, second).unwrap();
    assert_eq!(by_profile["stopped"].as_array().unwrap().len(), 1);
    assert!(by_profile.get("runs").is_none());

    let fake = agent(&[]);
    let spec = Spec::new(fake.port);
    let by_name = stop(DEFAULT_PORT, Some(spec.path()), None, None, second).unwrap();
    assert_eq!(by_name["stopped"][0]["terminated"], json!([7]));
    assert_eq!(by_name["stopped"][0]["process"], "x.exe");
    assert!(by_name.get("results").is_none() && by_name["note"].is_string());

    let spec = Spec::new(NO_AGENT);
    let no_agent = stop(DEFAULT_PORT, Some(spec.path()), None, None, second).unwrap();
    assert_eq!(no_agent["stopped"], json!([]));
}

#[test]
fn a_profile_next_to_a_run_gives_the_port() {
    let fake = agent(&[("r1", "other", true, true)]);
    let spec = Spec::new(fake.port);
    let call = |tool: &str| {
        let args = json!({ "profile": spec.path(), "run_id": "r1" });
        crate::mcp::tools::call(tool, args, DEFAULT_PORT)
            .unwrap_or_else(|e| panic!("{tool}: {e:#}"))
    };
    for tool in [
        "vink_stop",
        "vink_process_status",
        "vink_logs",
        "vink_health",
        "vink_kill",
    ] {
        call(tool);
        assert!(!fake.requests().is_empty(), "{tool}");
    }
}

/// The same mistakes fail in the same way, before anything is asked or done.
#[test]
fn contradictions_fail_in_mcp_and_on_the_command_line() {
    let cases: &[(&str, Value, &str, &[&str])] = &[
        (
            "vink_kill",
            json!({ "run_id": "r", "pid": 1 }),
            "kill",
            &["--run", "r", "--pid", "1"],
        ),
        (
            "vink_kill",
            json!({ "run_id": "r", "process": "a" }),
            "kill",
            &["--run", "r", "--process", "a"],
        ),
        (
            "vink_kill",
            json!({ "run_id": "r", "profile": "p", "instance": "b" }),
            "kill",
            &["--run", "r", "-P", "p", "--instance", "b"],
        ),
        (
            "vink_kill",
            json!({ "process": "a", "profile": "p", "instance": "b" }),
            "kill",
            &["--process", "a", "-P", "p", "--instance", "b"],
        ),
        (
            "vink_kill",
            json!({ "pid": 1, "process": "a" }),
            "kill",
            &["--pid", "1", "--process", "a"],
        ),
        (
            "vink_kill",
            json!({ "instance": "b" }),
            "kill",
            &["--instance", "b"],
        ),
        ("vink_kill", json!({}), "kill", &[]),
        (
            "vink_bench",
            json!({ "run_id": "r", "profile": "p" }),
            "bench",
            &["--run", "r", "-P", "p"],
        ),
        (
            "vink_bench",
            json!({ "run_id": "r", "instance": "b" }),
            "bench",
            &["--run", "r", "--instance", "b"],
        ),
        (
            "vink_stop",
            json!({ "run_id": "r", "profile": "p", "instance": "b" }),
            "stop",
            &["--run", "r", "-P", "p", "--instance", "b"],
        ),
        ("vink_stop", json!({}), "stop", &[]),
        (
            "vink_logs",
            json!({ "run_id": "r", "profile": "p", "instance": "b" }),
            "logs",
            &["--run", "r", "-P", "p", "--instance", "b"],
        ),
        (
            "vink_logs",
            json!({ "run_id": "r", "history": true }),
            "logs",
            &["--run", "r", "--history"],
        ),
        ("vink_logs", json!({}), "logs", &[]),
        (
            "vink_health",
            json!({ "instance": "b" }),
            "health",
            &["--instance", "b"],
        ),
        (
            "vink_process_status",
            json!({ "run_id": "r", "pid": 1 }),
            "process-status",
            &["--run", "r", "--pid", "1"],
        ),
        (
            "vink_process_status",
            json!({ "run_id": "r", "process": "a" }),
            "process-status",
            &["--run", "r", "--process", "a"],
        ),
    ];
    let fake = agent(&[]);
    for (tool, args, command, words) in cases {
        let why = crate::mcp::tools::call(tool, args.clone(), fake.port);
        assert!(why.is_err(), "{tool} {args}");
        assert!(fake.requests().is_empty(), "{tool} {args} asked the agent");
        let line = ["vink", *command].into_iter().chain(words.iter().copied());
        assert!(
            crate::cli::Cli::try_parse_from(line).is_err(),
            "{command} {words:?}"
        );
    }
    // These say which agent, and which run.
    for (command, words) in [
        ("kill", ["--run", "r", "-P", "p"]),
        ("stop", ["--run", "r", "-P", "p"]),
        ("logs", ["--run", "r", "-P", "p"]),
        ("health", ["--run", "r", "-P", "p"]),
        ("process-status", ["--run", "r", "-P", "p"]),
        ("kill", ["--pid", "1", "-P", "p"]),
    ] {
        let line = ["vink", command].into_iter().chain(words);
        if let Err(e) = crate::cli::Cli::try_parse_from(line) {
            panic!("{command} {words:?}: {e}");
        }
    }
}
