//! `vink bench` over a simulated app.

use super::*;
use crate::limits::Went;

#[test]
fn summarizes_usage_series_avg_and_peak() {
    let s = summarize_series([10.0, 20.0, 30.0].into_iter()).unwrap();
    assert_eq!(
        s,
        AvgPeak {
            avg: 20.0,
            peak: 30.0
        }
    );
    assert!(summarize_series(std::iter::empty()).is_none());
}

#[test]
fn computes_fps_and_vram_delta_against_baseline() {
    let before = json!({
        "fps_avg": 30.0,
        "fps_1pct_low": 25.0,
        "vram_mb": { "dedicated_peak": 120.0 }
    });
    let after = json!({
        "fps_avg": 60.0,
        "fps_1pct_low": 55.0,
        "vram_mb": { "dedicated_peak": 100.0 }
    });
    let delta = compute_delta(&after, &before);
    assert_eq!(delta["fps_avg_delta"], 30.0);
    assert_eq!(delta["fps_avg_delta_pct"], 100.0);
    assert_eq!(delta["fps_1pct_low_delta"], 30.0);
    assert_eq!(delta["vram_dedicated_peak_delta_mb"], -20.0);
}

use std::rc::Rc;

use crate::replay::fake::{Fake, PORT, run, window, world};

/// An app at `fps`, and what else the agent says of it.
pub(crate) fn drawing(fps: f64) -> Value {
    json!({
        "timing_source": "etw_dxgi", "sample_frames": 600,
        "fps_avg": fps, "fps_1pct_low": fps / 2.0,
        "frametime_ms": { "p50": 1000.0 / fps, "p99": 2000.0 / fps },
        "gpu": { "vram_dedicated_mb": 100.0, "gpu_util_pct": 20.0 },
        "present_vs_capture": { "diagnosis": "presenting", "dwm_refresh_hz": 60.0 },
    })
}

fn app(perf: Value) -> (Fake, Started) {
    let runs = vec![run("r1", Some("game"), 10)];
    let mut s = Fake::new(world(runs, vec![window(1, 10, "Game")]));
    s.perf = Some(Rc::new(move |_, _| perf.clone()));
    let start = Map::new();
    let run_id = "r1".into();
    (s, Started { run_id, start })
}

const PLAN: Plan = Plan {
    times: 1,
    seconds: 10,
    warmup: 2,
};

#[test]
fn measures_an_app_and_closes_only_that_one() {
    let (mut s, started) = app(drawing(60.0));
    s.world.runs.push(run("r2", Some("game@b"), 20));
    let m = measure(&mut s, PORT, &started, PLAN, true).unwrap();
    assert_eq!(m.went, Went::Measured);
    assert_eq!(m.numbers["fps_avg"], 60.0);
    assert_eq!(m.numbers["duration_s"], 10.0);
    assert_eq!(m.numbers["vram_mb"]["dedicated_peak"], 100.0);
    assert_eq!(m.numbers["also_running"], json!(["game@b"]));
    // The warmup, and then the measurement.
    assert_eq!(s.now, Duration::from_secs(12));
    let open = |s: &Fake, id: &str| s.world.run(id).unwrap().running;
    assert!(!open(&s, "r1") && open(&s, "r2"));

    let (mut s, started) = app(drawing(60.0));
    measure(&mut s, PORT, &started, PLAN, false).unwrap();
    assert!(open(&s, "r1"));
}

fn end(s: &mut Fake, after_ms: u64, how: Value) {
    s.after(after_ms, move |s| {
        s.end_run("r1");
        let run = &mut s.world.runs[0];
        run.result = serde_json::from_value(how["result"].clone()).unwrap();
        run.crash = serde_json::from_value(how["crash"].clone()).unwrap();
        run.exit_code = Some(0);
    });
}

fn crash() -> Value {
    json!({
        "result": "crashed",
        "crash": {
            "pid": 10, "process_name": "game.exe", "exception_code": "0xC0000005",
            "summary": "exception 0xC0000005", "source": "debugger", "at_ms": 0
        }
    })
}

#[test]
fn says_why_a_measurement_does_not_count() {
    let (mut s, started) = app(drawing(60.0));
    end(&mut s, 5_000, crash());
    let m = measure(&mut s, PORT, &started, PLAN, true).unwrap();
    assert_eq!(m.went, Went::AppFailed);
    assert_eq!(m.numbers["ended_early"], true);
    assert!(s.now < Duration::from_secs(6));

    let (mut s, started) = app(drawing(60.0));
    end(&mut s, 5_000, json!({ "result": "exited" }));
    let m = measure(&mut s, PORT, &started, PLAN, true).unwrap();
    assert_eq!(m.went, Went::EndedEarly);

    // Not the app's fault.
    let (mut s, started) = app(drawing(60.0));
    end(&mut s, 5_000, json!({ "result": "killed" }));
    let e = measure(&mut s, PORT, &started, PLAN, true).unwrap_err();
    assert!(e.to_string().contains("was killed"), "{e}");

    let (mut s, started) = app(drawing(60.0));
    s.after(3_000, |s| {
        s.world.runs[0].controller = Some(Controller::Person)
    });
    s.after(4_000, |s| s.world.runs[0].controller = None);
    let e = measure(&mut s, PORT, &started, PLAN, true).unwrap_err();
    assert!(e.to_string().contains("person had control"), "{e}");
    assert!(s.world.runs[0].running, "a person was using it");
}

/// Windows takes a while to end an app that crashed, and the agent says
/// so when it closes it.
#[test]
fn an_app_that_was_crashing_at_the_end_is_a_crash() {
    let mut still = drawing(60.0);
    still["present_vs_capture"]["diagnosis"] = "app_stopped_presenting".into();
    let (mut s, started) = app(still.clone());
    s.react = Some(Rc::new(|s, op, _| {
        if op == "stop" {
            s.world.runs[0].result = Some(crate::history::RunResult::Crashed);
            let found = crash()["crash"].clone();
            s.world.runs[0].crash = serde_json::from_value(found).unwrap();
        }
    }));
    let m = measure(&mut s, PORT, &started, PLAN, true).unwrap();
    assert_eq!(m.went, Went::AppFailed);
    assert_eq!(m.numbers["crashed"], true);

    // One that only stopped drawing did not fail.
    let (mut s, started) = app(still);
    let m = measure(&mut s, PORT, &started, PLAN, true).unwrap();
    assert_eq!(m.went, Went::Measured);
}

#[test]
fn an_app_that_failed_in_the_last_moment_is_noticed() {
    // It draws until `last_ms`, and from `back_ms` on.
    let stopping = |last_ms: u64, back_ms: u64| {
        let (mut s, started) = app(drawing(60.0));
        s.perf = Some(Rc::new(move |s: &Fake, _| {
            let now = s.now.as_millis() as u64;
            let ago = if now >= back_ms {
                0
            } else {
                now - last_ms.min(now)
            };
            let mut perf = drawing(60.0);
            let seen = &mut perf["present_vs_capture"];
            seen["last_present_ago_ms"] = ago.into();
            if ago > 1_500 {
                seen["diagnosis"] = "app_stopped_presenting".into();
            }
            perf
        }));
        (s, started)
    };
    // Windows ends it three seconds later.
    let (mut s, started) = stopping(11_500, u64::MAX);
    end(&mut s, 14_500, crash());
    let m = measure(&mut s, PORT, &started, PLAN, true).unwrap();
    assert_eq!(m.went, Went::AppFailed);
    assert_eq!(m.numbers["ended_early"], false);

    let (mut s, started) = stopping(9_000, u64::MAX);
    s.after(14_000, |s| s.world.runs[0].hung = true);
    let m = measure(&mut s, PORT, &started, PLAN, true).unwrap();
    assert_eq!(m.went, Went::AppFailed);
    assert_eq!(m.numbers["hung"], true);

    // One that only waits for something is no failure, and draws again.
    let (mut s, started) = stopping(11_500, 13_000);
    let m = measure(&mut s, PORT, &started, PLAN, true).unwrap();
    assert_eq!(m.went, Went::Measured);
    assert_eq!(m.numbers["present_vs_capture"]["diagnosis"], "presenting");
    let (mut s, started) = stopping(11_500, u64::MAX);
    let m = measure(&mut s, PORT, &started, PLAN, true).unwrap();
    assert_eq!(m.went, Went::Measured);
    let seen = &m.numbers["present_vs_capture"]["diagnosis"];
    assert_eq!(seen, "app_stopped_presenting");
}

#[test]
fn the_start_lasts_until_the_first_picture() {
    let start = |s: &mut Fake, limit_ms| {
        let started = started(s, PORT, "r1".into(), None, 60_000, limit_ms).unwrap();
        Value::Object(started.start)
    };
    let (mut s, _) = app(drawing(60.0));
    s.world.runs[0].started_ms = 200;
    s.drawn_at_ms = 2_700;
    assert_eq!(start(&mut s, None), json!({ "start_ms": 2_500 }));

    // It waits for at least as long as the limit.
    let (mut s, _) = app(drawing(60.0));
    s.drawn_at_ms = 25_000;
    let late = start(&mut s, None);
    assert!(late["no_picture_after_ms"].as_u64().unwrap() >= PATIENCE_MS);
    let (mut s, _) = app(drawing(60.0));
    s.drawn_at_ms = 25_000;
    assert_eq!(start(&mut s, Some(30_000)), json!({ "start_ms": 25_000 }));

    // It does not wait for an app that is gone.
    let (mut s, _) = app(drawing(60.0));
    s.drawn_at_ms = 25_000;
    end(&mut s, 3_000, crash());
    assert_eq!(start(&mut s, None), json!({}));
    assert!(s.now < Duration::from_secs(5));
}

fn series(asked: u32, fps: &[f64]) -> Series {
    let mut series = Series::new(asked);
    for fps in fps {
        let (mut s, started) = app(drawing(*fps));
        series.add(measure(&mut s, PORT, &started, PLAN, true));
    }
    series
}

#[test]
fn one_measurement_is_reported_as_always() {
    let one = report(Some("game"), None, &series(1, &[60.0])).unwrap();
    assert_eq!(
        (&one["run_id"], &one["fps_avg"]),
        (&json!("r1"), &json!(60.0))
    );
    for key in ["measurements", "limits", "times"] {
        assert!(one.get(key).is_none(), "{key}");
    }
    assert_eq!(exit_code(&one), 0);
    assert_eq!(text(&one), None);
}

#[test]
fn several_are_reported_by_their_middle_next_to_each_one() {
    let limits: Limits = toml::from_str("min_fps = 55\nmax_vram_mb = 500").unwrap();
    let mut all = series(5, &[60.0, 20.0, 59.0]);
    let (mut s, started) = app(drawing(60.0));
    end(&mut s, 5_000, crash());
    all.add(measure(&mut s, PORT, &started, PLAN, true));
    all.add(Err(anyhow::anyhow!("no agent")));
    let out = report(Some("game"), Some(&limits), &all).unwrap();
    assert_eq!(out["fps_avg"], 59.0);
    assert_eq!(out["frametime_ms"]["p99"], round2(2000.0 / 59.0));
    assert_eq!(out["timing_source"], "etw_dxgi");
    assert_eq!((&out["times"], &out["counted"]), (&json!(5), &json!(3)));
    assert!(out.get("run_id").is_none());
    assert_eq!(out["crashed"], true);
    let each = out["measurements"].as_array().unwrap();
    let fps: Vec<_> = each.iter().map(|m| &m["fps_avg"]).collect();
    assert_eq!(fps[..3], [&json!(60.0), &json!(20.0), &json!(59.0)]);
    let went: Vec<_> = each.iter().map(|m| &m["went"]).collect();
    assert_eq!(went[3..], ["app_failed", "not_done"]);
    assert_eq!(out["limits"]["verdict"], "over");
    assert_eq!(exit_code(&out), 1);
    let text = text(&out).unwrap();
    assert!(text.starts_with("game: over a limit\n"), "{text}");
    assert!(text.contains("Measured 3 of 5 times for 10.0 s"), "{text}");

    // With none that counts there are no numbers, and it is still a report.
    let mut none = Series::new(5);
    for _ in 0..3 {
        none.add(Err(anyhow::anyhow!("no agent")));
    }
    let out = report(Some("game"), Some(&limits), &none).unwrap();
    assert_eq!((&out["fps_avg"], exit_code(&out)), (&Value::Null, 2));
}
