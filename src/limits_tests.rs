//! Verdicts over measurements that are known beforehand.

use serde_json::{Value, json};

use super::*;

/// A good measurement at 60 FPS, with the fields in `change` replaced.
fn measured(change: Value) -> Result<Measurement> {
    let mut numbers = json!({
        "run_id": "r1-1", "duration_s": 10.0, "warmup_s": 2,
        "timing_source": "etw_dxgi", "frames": 600, "fps_avg": 60.0, "fps_1pct_low": 50.0,
        "frametime_ms": { "p99": 18.0 }, "vram_mb": { "dedicated_peak": 200.0 },
        "start_ms": 900,
        "present_vs_capture": { "diagnosis": "presenting", "dwm_refresh_hz": 60.0 },
    });
    for (key, value) in change.as_object().unwrap() {
        numbers[key] = value.clone();
    }
    let Value::Object(numbers) = numbers else {
        unreachable!()
    };
    Measurement::of(&Outcome::default(), true, numbers)
}

fn fps(values: &[f64]) -> Vec<Result<Measurement>> {
    let one = |fps: &f64| measured(json!({ "fps_avg": fps }));
    values.iter().map(one).collect()
}

fn ended(how: Value) -> Result<Measurement> {
    let outcome: Outcome = serde_json::from_value(how).unwrap();
    let running = outcome.result.is_none();
    Measurement::of(&outcome, running, Map::new())
}

fn crash() -> Result<Measurement> {
    ended(json!({
        "result": "crashed",
        "crash": {
            "pid": 1, "process_name": "game.exe", "exception_code": "0xC0000005",
            "summary": "exception 0xC0000005 in mod.dll+0x1040", "source": "debugger", "at_ms": 0
        }
    }))
}

fn not_done() -> Result<Measurement> {
    Err(anyhow::anyhow!("no agent"))
}

/// What `limits` say of these, asked for `asked` measurements.
fn judge(limits: &str, asked: u32, results: Vec<Result<Measurement>>) -> Judged {
    let limits: Limits = toml::from_str(limits).unwrap();
    limits.check().unwrap();
    let mut series = Series::new(asked);
    for result in results {
        assert!(series.next().is_some(), "nobody asked for that many");
        series.add(result);
    }
    limits.judge(&series)
}

fn verdict(limits: &str, results: Vec<Result<Measurement>>) -> Verdict {
    judge(limits, results.len() as u32, results).verdict
}

use Verdict::{Inconclusive, Over, Within};

#[test]
fn a_slowdown_is_detected_and_the_control_is_accepted() {
    let control = judge("min_fps = 55", 5, fps(&[60.0, 59.8, 60.1, 59.9, 60.0]));
    assert_eq!(control.verdict, Within);
    let slow = judge("min_fps = 55", 5, fps(&[31.0, 30.2, 30.9, 31.1, 30.0]));
    assert_eq!(slow.verdict, Over);
    let check = &slow.checks[0];
    assert_eq!(check.why, "5 of 5 measurements are under it");
    assert_eq!(check.median, Some(30.9));
    // Every one is there, in order.
    let all = [31.0, 30.2, 30.9, 31.1, 30.0].map(Some);
    assert_eq!(check.measured, all);
    assert!(
        slow.text()
            .contains("min_fps = 55: 31, 30.2, 30.9, 31.1, 30")
    );
}

#[test]
fn one_slow_run_decides_nothing() {
    let limit = "min_fps = 55";
    assert_eq!(verdict(limit, fps(&[60.0, 12.0, 60.0, 60.0, 60.0])), Within);
    assert_eq!(verdict(limit, fps(&[60.0, 12.0, 60.0, 12.0, 60.0])), Within);
    // Nor does a fast one.
    assert_eq!(verdict(limit, fps(&[30.0, 30.0, 60.0, 30.0, 60.0])), Over);
    // As many for as against.
    let tie = judge(limit, 4, fps(&[60.0, 30.0, 30.0, 60.0]));
    assert_eq!(tie.verdict, Inconclusive);
    assert_eq!(
        tie.checks[0].why,
        "It takes 3 of 4 measurements to tell: 2 are within it and 2 under it"
    );
}

#[test]
fn every_limit_is_the_right_way_round() {
    for (limit, good, bad) in [
        ("max_start_ms = 900", json!({}), json!({ "start_ms": 901 })),
        ("min_fps = 60", json!({}), json!({ "fps_avg": 59.9 })),
        (
            "min_fps_1pct_low = 50",
            json!({}),
            json!({ "fps_1pct_low": 49.9 }),
        ),
        (
            "max_frametime_p99_ms = 18",
            json!({}),
            json!({ "frametime_ms": { "p99": 18.1 } }),
        ),
        (
            "max_vram_mb = 200",
            json!({}),
            json!({ "vram_mb": { "dedicated_peak": 200.1 } }),
        ),
    ] {
        assert_eq!(verdict(limit, vec![measured(good)]), Within, "{limit}");
        assert_eq!(verdict(limit, vec![measured(bad)]), Over, "{limit}");
    }
}

/// Never a pass, whatever the number says.
#[test]
fn what_cannot_be_measured_or_compared_is_inconclusive() {
    let wgc = |change: Value| {
        let mut all = json!({ "timing_source": "wgc_frame_timing" });
        all.as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        all
    };
    let state = |what: &str| json!({ "present_vs_capture": { "diagnosis": what } });
    for (limit, change, why) in [
        ("min_fps = 5", json!({ "fps_avg": null }), "not measured"),
        (
            "min_fps = 5",
            json!({ "timing_source": "none" }),
            "where its frame times come from",
        ),
        (
            "min_fps = 5\ntiming_source = \"etw_dxgi\"",
            wgc(json!({})),
            "come from wgc_frame_timing, and the limit is for etw_dxgi",
        ),
        (
            "max_vram_mb = 500",
            json!({ "vram_mb": { "dedicated_peak": 0.0 } }),
            "no VRAM",
        ),
        (
            "max_vram_mb = 500",
            json!({ "vram_mb": { "dedicated_peak": null } }),
            "not measured",
        ),
        (
            "max_start_ms = 5000",
            json!({ "start_ms": null }),
            "did not see when it started",
        ),
        (
            "max_start_ms = 30000",
            json!({ "start_ms": null, "no_picture_after_ms": 20000 }),
            "no picture after 20000 ms",
        ),
        (
            "max_frametime_p99_ms = 50",
            json!({ "frames": 99 }),
            "99 frames are too few",
        ),
        ("min_fps_1pct_low = 5", json!({ "frames": 99 }), "too few"),
        // The frames that did not come are in no average.
        (
            "min_fps = 5",
            state("app_stopped_presenting"),
            "stopped drawing",
        ),
        ("min_fps = 5", state("window_minimized"), "minimized"),
        // It can never see more than the screen shows.
        ("min_fps = 120", wgc(json!({})), "at most the 60 frames"),
        (
            "max_frametime_p99_ms = 10",
            wgc(json!({})),
            "at most the 60 frames",
        ),
    ] {
        let judged = judge(limit, 3, (0..3).map(|_| measured(change.clone())).collect());
        assert_eq!(judged.verdict, Inconclusive, "{limit} {change}");
        assert!(
            judged.checks[0].why.contains(why),
            "{}",
            judged.checks[0].why
        );
        assert_eq!(judged.checks[0].median, None);
        assert_eq!(judged.verdict.exit_code(), 2);
    }
    // The same source, with a limit that it can see.
    let slow = measured(wgc(json!({ "fps_avg": 30.0 })));
    assert_eq!(verdict("min_fps = 55", vec![slow]), Over);
    // It sees enough to tell that this one is nowhere near.
    let slow = || {
        measured(wgc(
            json!({ "fps_avg": 13.0, "frametime_ms": { "p99": 80.0 } }),
        ))
    };
    assert_eq!(verdict("min_fps = 120", vec![slow()]), Over);
    assert_eq!(verdict("max_frametime_p99_ms = 10", vec![slow()]), Over);
    // A limit that the app breaks says more than one that nobody can tell.
    let both = "min_fps = 70\nmax_vram_mb = 500";
    let one = measured(json!({ "vram_mb": { "dedicated_peak": 0.0 } }));
    assert_eq!(verdict(both, vec![one]), Over);
}

#[test]
fn two_sources_are_not_mixed() {
    let of = |source: &str| measured(json!({ "timing_source": source }));
    let mixed = || vec![of("etw_dxgi"), of("wgc_frame_timing"), of("etw_dxgi")];
    let judged = judge("min_fps = 30\nmax_vram_mb = 500", 3, mixed());
    assert_eq!(judged.checks[0].verdict, Inconclusive);
    assert!(
        judged.checks[0]
            .why
            .contains("etw_dxgi and wgc_frame_timing, which cannot be compared")
    );
    // The VRAM does not come from there.
    assert_eq!(judged.checks[1].verdict, Within);
    // With the source in the limits, the others are only missing.
    let limit = "min_fps = 30\ntiming_source = \"etw_dxgi\"";
    assert_eq!(verdict(limit, mixed()), Within);
}

#[test]
fn no_picture_in_time_is_over_the_limit() {
    let late = || measured(json!({ "start_ms": null, "no_picture_after_ms": 20100 }));
    let judged = judge("max_start_ms = 5000", 3, vec![late(), late(), late()]);
    assert_eq!(judged.verdict, Over);
    assert_eq!(judged.checks[0].measured[0], Some(20100.0));
}

#[test]
fn a_failure_breaks_its_limit_and_gives_no_numbers() {
    let mut results = fps(&[60.0, 60.0, 60.0, 60.0]);
    results.insert(1, crash());
    let judged = judge("min_fps = 55", 5, results);
    assert_eq!(judged.verdict, Over);
    let [frames, crashes] = &judged.checks[..] else {
        panic!("{judged:?}");
    };
    assert_eq!(frames.verdict, Within);
    assert_eq!(frames.measured[1], None);
    assert_eq!(crashes.limit, "max_crashes");
    assert_eq!(crashes.measured, [0.0, 1.0, 0.0, 0.0, 0.0].map(Some));
    assert!(crashes.why.contains("1 of 5"), "{}", crashes.why);
    assert!(crashes.why.contains("mod.dll+0x1040"), "{}", crashes.why);

    let some = |limit: &str| {
        let mut results = fps(&[60.0, 60.0]);
        results.push(crash());
        verdict(limit, results)
    };
    assert_eq!(some("max_crashes = 1\nmin_fps = 55"), Within);
    assert_eq!(some("max_crashes = 0"), Over);

    for (how, text) in [
        (json!({ "hung": true }), "hung"),
        (json!({ "result": "exited", "exit_code": 3 }), "exit code 3"),
    ] {
        let judged = judge("", 1, vec![ended(how)]);
        assert_eq!(judged.verdict, Over);
        assert!(judged.checks[0].why.contains(text), "{:?}", judged.checks);
    }
}

#[test]
fn an_app_that_ends_by_itself_did_not_crash_and_was_not_measured() {
    let closed = || ended(json!({ "result": "exited", "exit_code": 0 }));
    let judged = judge("min_fps = 5", 1, vec![closed()]);
    assert_eq!(judged.checks[0].verdict, Inconclusive);
    assert_eq!(judged.checks[1].verdict, Within);
    // Somebody else closed it: that is no measurement at all.
    for by in ["stopped", "killed", "unknown"] {
        assert!(ended(json!({ "result": by })).is_err(), "{by}");
    }
}

#[test]
fn what_could_not_be_done_is_tried_again_and_blamed_on_nobody() {
    let mut results = fps(&[60.0, 60.0, 60.0]);
    results.insert(1, not_done());
    results.insert(2, not_done());
    let judged = judge("min_fps = 55", 3, results);
    assert_eq!(judged.verdict, Within);
    assert_eq!(
        judged.checks[0].measured,
        [Some(60.0), None, None, Some(60.0), Some(60.0)]
    );

    // It gives up, and says what is known: the one that is missing could
    // have crashed, but could not change the rest.
    let mut series = Series::new(5);
    for result in fps(&[60.0, 60.0, 60.0, 60.0]) {
        series.add(result);
    }
    for _ in 0..GIVE_UP {
        assert!(series.next().is_some());
        series.add(not_done());
    }
    assert_eq!(series.next(), None);
    let limits: Limits = toml::from_str("min_fps = 55").unwrap();
    let judged = limits.judge(&series);
    assert_eq!(judged.checks[0].verdict, Within);
    assert_eq!(judged.checks[1].verdict, Inconclusive);
    assert!(
        judged.checks[1]
            .why
            .contains("measurements. 3 could not be done: no agent")
    );
    assert_eq!(judged.verdict, Inconclusive);

    let nothing = judge("min_fps = 55", 5, (0..3).map(|_| not_done()).collect());
    assert_eq!(nothing.verdict, Inconclusive);
}

#[test]
fn the_app_is_not_started_again_under_a_person() {
    let mut series = Series::new(5);
    series.add(Err(anyhow::Error::from(PersonHasIt)));
    assert_eq!(series.next(), None);
    let limits: Limits = toml::from_str("min_fps = 55").unwrap();
    assert_eq!(limits.judge(&series).verdict, Inconclusive);
}

#[test]
fn limits_are_read_strictly() {
    let read = |text: &str| toml::from_str::<Limits>(text);
    assert!(read("min_fps = 55\nmax_start_ms = 5000").is_ok());
    for wrong in ["fps = 60", "min_fps = \"60\"", "timing_source = \"guess\""] {
        assert!(read(wrong).is_err(), "{wrong}");
    }
    for wrong in ["times = 0", "times = 101", "seconds = 0", "min_fps = 0"] {
        assert!(read(wrong).unwrap().check().is_err(), "{wrong}");
    }
}

#[test]
fn what_is_asked_for_goes_before_the_limits() {
    let limits: Limits = toml::from_str("seconds = 20").unwrap();
    let plan = |times, seconds, warmup| Plan {
        times,
        seconds,
        warmup,
    };
    assert_eq!(Limits::plan(None, None, None, None), plan(1, 10, 2));
    assert_eq!(
        Limits::plan(Some(&limits), None, None, None),
        plan(5, 20, 2)
    );
    let asked = Limits::plan(Some(&limits), Some(1), Some(3), Some(0));
    assert_eq!(asked, plan(1, 3, 0));
}
