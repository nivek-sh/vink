//! Benchmark runner (`vink bench` / `vink_bench`, E5.5).
//!
//! Runs a profile (or attaches to an existing run) for N seconds after a warmup
//! window, samples performance telemetry (FPS, 1% low, frametime percentiles,
//! stalls, VRAM, GPU utilization, RAM), optionally compares against a baseline
//! JSON to compute FPS/VRAM deltas, and exports the report as JSON.
//!
//! With `[limits]` in the profile it does so several times and says whether
//! the app keeps them (`limits.rs`). `vink test` measures with the same
//! functions.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};

use crate::case::Outcome;
use crate::limits::{Judged, Limits, Measurement, PersonHasIt, Plan, Series, median};
use crate::ops::{RunOptions, run_loaded};
use crate::protocol::{AgentRequest, AgentResponse, VisualCondition};
use crate::replay::Session;
use crate::runs::RunInfo;
use crate::turns::Controller;

/// The longest to wait for the first picture, unless its limit is longer.
pub(crate) const PATIENCE_MS: u64 = 20_000;
/// How long the agent may take to say how a run ended.
const SETTLES: Duration = Duration::from_secs(3);
/// How long to look at an app that no longer draws. Windows says that a window
/// hangs after five seconds.
const HANGS: Duration = Duration::from_secs(7);
/// Nobody calls this a pause between two frames.
const PAUSE_MS: f64 = 200.0;

#[derive(Debug, Clone)]
pub struct BenchOptions {
    pub profile: Option<String>,
    /// The copy of the profile to start and measure.
    pub instance: Option<String>,
    pub run_id: Option<String>,
    /// These three: what the profile's limits say, or a default.
    pub times: Option<u32>,
    pub seconds: Option<u64>,
    pub warmup: Option<u64>,
    pub deploy: bool,
    pub force_deploy: bool,
    pub keep_running: bool,
    pub out: Option<PathBuf>,
    pub compare: Option<PathBuf>,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct UsageSample {
    pub vram_dedicated_mb: Option<f64>,
    pub vram_shared_mb: Option<f64>,
    pub gpu_util_pct: Option<f64>,
    pub memory_mb: Option<f64>,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct AvgPeak {
    pub avg: f64,
    pub peak: f64,
}

pub(crate) fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

pub(crate) fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

pub(crate) fn summarize_series(values: impl Iterator<Item = f64>) -> Option<AvgPeak> {
    let mut sum = 0.0f64;
    let mut peak = f64::NEG_INFINITY;
    let mut count = 0usize;
    for v in values {
        if v.is_finite() {
            sum += v;
            if v > peak {
                peak = v;
            }
            count += 1;
        }
    }
    if count == 0 {
        return None;
    }
    Some(AvgPeak {
        avg: round1(sum / count as f64),
        peak: round1(peak),
    })
}

/// Computes `(delta, delta_pct)` for `current` relative to `baseline`,
/// returning `(None, None)` when either side is unknown (`None`), and
/// `delta_pct = None` when `baseline` is zero.
pub(crate) fn metric_delta(
    current: Option<f64>,
    baseline: Option<f64>,
) -> (Option<f64>, Option<f64>) {
    match (current, baseline) {
        (Some(c), Some(b)) if c.is_finite() && b.is_finite() => {
            let d = round2(c - b);
            let pct = (b.abs() > 1e-6).then(|| round1((c - b) / b * 100.0));
            (Some(d), pct)
        }
        _ => (None, None),
    }
}

/// Computes FPS and VRAM deltas between `current` and a previous `baseline`
/// bench JSON.
pub(crate) fn compute_delta(current: &Value, baseline: &Value) -> Value {
    let (fps_delta, fps_pct) =
        metric_delta(current["fps_avg"].as_f64(), baseline["fps_avg"].as_f64());
    let (low_delta, low_pct) = metric_delta(
        current["fps_1pct_low"].as_f64(),
        baseline["fps_1pct_low"].as_f64(),
    );
    let (vram_delta, vram_pct) = metric_delta(
        current["vram_mb"]["dedicated_peak"].as_f64(),
        baseline["vram_mb"]["dedicated_peak"].as_f64(),
    );
    json!({
        "baseline_fps_avg": baseline["fps_avg"],
        "fps_avg_delta": fps_delta,
        "fps_avg_delta_pct": fps_pct,
        "baseline_fps_1pct_low": baseline["fps_1pct_low"],
        "fps_1pct_low_delta": low_delta,
        "fps_1pct_low_delta_pct": low_pct,
        "vram_dedicated_peak_delta_mb": vram_delta,
        "vram_dedicated_peak_delta_pct": vram_pct,
    })
}

fn agent_ok(s: &mut dyn Session, port: u16, req: &AgentRequest) -> Result<Value> {
    match s.send(port, req)? {
        AgentResponse::Ok { data } => Ok(data),
        AgentResponse::Error { message, .. } => bail!("Agent error: {message}"),
    }
}

fn run_info(s: &mut dyn Session, port: u16, run_id: &str) -> Result<RunInfo> {
    let req = AgentRequest::Runs {
        run_id: Some(run_id.into()),
        label: None,
    };
    Ok(serde_json::from_value(agent_ok(s, port, &req)?)?)
}

/// The run, once the agent has said how it ended if it did.
fn settled(s: &mut dyn Session, port: u16, run_id: &str) -> Result<RunInfo> {
    let until = s.now() + SETTLES;
    loop {
        let run = run_info(s, port, run_id)?;
        if run.running || run.result.is_some() || s.now() >= until {
            return Ok(run);
        }
        s.sleep(Duration::from_millis(100));
    }
}

fn stop(s: &mut dyn Session, port: u16, run_id: &str) -> Result<()> {
    let req = AgentRequest::Stop {
        run_id: Some(run_id.into()),
        label: None,
        grace_ms: crate::protocol::default_grace_ms(),
    };
    agent_ok(s, port, &req).context("The app could not be closed after it was measured")?;
    Ok(())
}

/// An app that was started to be measured.
pub(crate) struct Started {
    pub run_id: String,
    /// What is known of when it first showed a picture: `start_ms`,
    /// `no_picture_after_ms`, or nothing.
    pub start: Map<String, Value>,
}

/// Waits until a run that was just launched shows a picture: something that
/// is not all of one color. `limit_ms` is the limit for that, if it has one.
pub(crate) fn started(
    s: &mut dyn Session,
    port: u16,
    run_id: String,
    process: Option<String>,
    patience_ms: u64,
    limit_ms: Option<u64>,
) -> Result<Started> {
    let mut start = Map::new();
    let launched_ms = run_info(s, port, &run_id)?.started_ms;
    let patience = patience_ms.min(PATIENCE_MS).max(limit_ms.unwrap_or(0));
    loop {
        let wait = AgentRequest::WaitVisual {
            hwnd: None,
            process_name: process.clone(),
            title_contains: None,
            run_id: Some(run_id.clone()),
            condition: VisualCondition::NonBlack,
            quiet_ms: 500,
            threshold: None,
            // Short, to notice an app that is gone.
            timeout_ms: 1_000,
        };
        let seen = agent_ok(s, port, &wait).unwrap_or_default();
        let took = s.unix_ms().saturating_sub(launched_ms);
        if seen["met"] == true {
            start.insert("start_ms".into(), took.into());
            break;
        }
        if !run_info(s, port, &run_id)?.running {
            break;
        }
        if took >= patience {
            // Without a picture of its window nobody knows what it shows.
            if seen["content"].is_number() || (seen.is_object() && seen["hwnd"].is_null()) {
                start.insert("no_picture_after_ms".into(), took.into());
            }
            break;
        }
        s.sleep(Duration::from_millis(50));
    }
    Ok(Started { run_id, start })
}

/// Measures a run that is open, and closes it if it is asked to. An error: it
/// could not be done here, and that says nothing of the app.
pub(crate) fn measure(
    s: &mut dyn Session,
    port: u16,
    app: &Started,
    plan: Plan,
    close: bool,
) -> Result<Measurement> {
    let run_id = &app.run_id;
    let perf = |s: &mut dyn Session, window_ms, reset| {
        let req = AgentRequest::RunPerf {
            run_id: Some(run_id.clone()),
            label: None,
            window_ms,
            reset,
        };
        agent_ok(s, port, &req)
    };
    // Prime capture & wait warmup.
    perf(s, None, false)?;
    s.sleep(Duration::from_secs(plan.warmup));
    // Reset frame timing samples at the exact start of the measurement window.
    perf(s, None, true)?;

    let began = s.now();
    let length = Duration::from_secs(plan.seconds);
    let mut samples: Vec<UsageSample> = Vec::new();
    let (mut ended_early, mut person) = (false, false);
    while s.now() - began < length && !ended_early {
        s.sleep((length - (s.now() - began)).min(Duration::from_millis(500)));
        let Ok(snap) = perf(s, Some(plan.seconds * 1_000 + 2_000), false) else {
            continue;
        };
        let run = run_info(s, port, run_id).ok();
        let memory = run.as_ref().map(|r| {
            let live = r.processes.iter().filter(|p| p.running);
            live.filter_map(|p| p.memory_mb).sum::<f64>()
        });
        person |= run.is_some_and(|r| r.controller == Some(Controller::Person));
        let gpu = &snap["perf"]["gpu"];
        samples.push(UsageSample {
            vram_dedicated_mb: gpu["vram_dedicated_mb"].as_f64(),
            vram_shared_mb: gpu["vram_shared_mb"].as_f64(),
            gpu_util_pct: gpu["gpu_util_pct"].as_f64(),
            memory_mb: memory.filter(|sum| *sum > 0.0),
        });
        ended_early = snap["running"] == false;
    }
    let took = s.now() - began;
    let window_ms = Some(took.as_millis() as u64 + 500);
    let mut final_perf = perf(s, window_ms, false)?;
    let p = &mut final_perf["perf"];
    let mut run = settled(s, port, run_id)?;
    // If it crashed or hung a moment ago, nobody has noticed yet. It only
    // looks as if it had stopped drawing.
    let usual_ms = p["frametime_ms"]["p99"].as_f64().unwrap_or(0.0);
    let still = last_frame_ago(p).is_some_and(|ago| ago > PAUSE_MS.max(3.0 * usual_ms));
    let since = s.now();
    while still && run.running && !run.hung && s.now() - since < HANGS {
        s.sleep(Duration::from_millis(250));
        let later = &perf(s, window_ms, false)?["perf"];
        let waited = (s.now() - since).as_millis() as f64;
        if last_frame_ago(later).is_none_or(|ago| ago < waited) {
            break;
        }
        p["present_vs_capture"] = later["present_vs_capture"].clone();
        run = settled(s, port, run_id)?;
    }
    let p = &final_perf["perf"];
    if person {
        return Err(PersonHasIt.into());
    }
    let others = also_running(s, port, run_id);
    let running = run.running;
    if close && running {
        stop(s, port, run_id)?;
        // Windows may take longer than that to close an app that crashed.
        let drawing = p["present_vs_capture"]["diagnosis"].as_str();
        if drawing.is_some_and(|d| d.starts_with("app_stopped_presenting")) {
            let closed = settled(s, port, run_id)?;
            if closed.crash.is_some() {
                run = closed;
            }
        }
    }

    let ded = summarize_series(samples.iter().filter_map(|s| s.vram_dedicated_mb));
    let shr = summarize_series(samples.iter().filter_map(|s| s.vram_shared_mb));
    let gpu = summarize_series(samples.iter().filter_map(|s| s.gpu_util_pct));
    let mem = summarize_series(samples.iter().filter_map(|s| s.memory_mb));
    let origin = run.origin.as_ref();
    let mut report = object(json!({
        "run_id": run_id,
        "duration_s": round2(took.as_secs_f64()),
        "warmup_s": plan.warmup,
        "ended_early": ended_early,
        "timing_source": p["timing_source"],
        "etw_note": p["etw_note"],
        "frames": p["sample_frames"],
        "fps_avg": p["fps_avg"],
        "fps_1pct_low": p["fps_1pct_low"],
        "frametime_ms": p["frametime_ms"],
        "stalls": p["stalls"],
        "vram_mb": {
            "dedicated_avg": ded.as_ref().map(|v| v.avg),
            "dedicated_peak": ded.as_ref().map(|v| v.peak),
            "shared_avg": shr.as_ref().map(|v| v.avg),
            "shared_peak": shr.as_ref().map(|v| v.peak),
        },
        "gpu_util_pct": gpu.as_ref().map(|v| json!({ "avg": v.avg, "peak": v.peak })),
        "memory_mb": mem.as_ref().map(|v| json!({ "avg": v.avg, "peak": v.peak })),
        "present_vs_capture": p["present_vs_capture"],
        "crashed": run.crash.is_some(),
        "hung": run.hung,
        "crash": run.crash,
        "vink_version": origin.map(|o| &o.vink_version),
        "environment": origin.map(|o| &o.environment),
        // They share the GPU with it.
        "also_running": others,
    }));
    report.extend(app.start.clone());
    Measurement::of(&Outcome::of(&run), run.running, report)
}

/// How long ago the app drew for the last time, in ms.
fn last_frame_ago(perf: &Value) -> Option<f64> {
    let seen = &perf["present_vs_capture"];
    ["last_present_ago_ms", "last_capture_frame_ago_ms"]
        .iter()
        .filter_map(|at| seen[at].as_f64())
        .reduce(f64::min)
}

/// How a run failed before it could be measured, or `None` if it did not.
/// Closes it if it did.
pub(crate) fn failed(s: &mut dyn Session, port: u16, app: &Started) -> Result<Option<Measurement>> {
    let run = settled(s, port, &app.run_id)?;
    let outcome = Outcome::of(&run);
    if outcome.failure().is_none() {
        return Ok(None);
    }
    if run.running {
        stop(s, port, &app.run_id)?;
    }
    let mut numbers = object(json!({ "run_id": app.run_id, "crash": run.crash }));
    numbers.extend(app.start.clone());
    Measurement::of(&outcome, run.running, numbers).map(Some)
}

/// The other apps that vink has open in the session.
fn also_running(s: &mut dyn Session, port: u16, run_id: &str) -> Vec<String> {
    let all = AgentRequest::Runs {
        run_id: None,
        label: None,
    };
    let all = agent_ok(s, port, &all).unwrap_or_default();
    let runs: Vec<RunInfo> = serde_json::from_value(all["runs"].clone()).unwrap_or_default();
    runs.into_iter()
        .filter(|r| r.running && r.run_id != run_id)
        .map(|r| r.label.unwrap_or(r.run_id))
        .collect()
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// The middle value of each number, and what else is the same in all.
fn middle(values: &[&Value]) -> Value {
    if values.iter().all(|v| *v == values[0]) {
        return values.first().map_or(Value::Null, |v| (*v).clone());
    }
    let maps: Vec<_> = values.iter().filter_map(|v| v.as_object()).collect();
    if let Some(first) = maps.first() {
        let of = |key: &String| {
            let each: Vec<&Value> = maps.iter().filter_map(|m| m.get(key)).collect();
            (key.clone(), middle(&each))
        };
        return Value::Object(first.keys().map(of).collect());
    }
    let numbers = values.iter().filter_map(|v| v.as_f64()).collect();
    median(numbers).map_or(Value::Null, |n| round2(n).into())
}

/// What several measurements say together, with the fields of one.
fn summary(series: &Series) -> Map<String, Value> {
    if let [only] = &series.measurements[..] {
        return only.numbers.clone();
    }
    let counted: Vec<Value> = series
        .counted()
        .map(|m| Value::Object(m.numbers.clone()))
        .collect();
    let mut out = object(middle(&counted.iter().collect::<Vec<_>>()));
    // They are about one run, and this is about none in particular.
    for key in ["run_id", "present_vs_capture", "also_running"] {
        out.remove(key);
    }
    let all = || series.measurements.iter().map(|m| &m.numbers);
    let crash = all().filter_map(|n| n.get("crash")).find(|c| !c.is_null());
    let hung = all().any(|n| n.get("hung") == Some(&Value::Bool(true)));
    out.insert("crashed".into(), crash.is_some().into());
    out.insert("crash".into(), crash.cloned().unwrap_or_default());
    out.insert("hung".into(), hung.into());
    for key in ["fps_avg", "timing_source"] {
        out.entry(key).or_insert(Value::Null);
    }
    out
}

/// The report of `vink bench`.
fn report(profile: Option<&str>, limits: Option<&Limits>, series: &Series) -> Result<Value> {
    let mut out = summary(series);
    out.insert("profile".into(), json!(profile));
    if series.asked > 1 || limits.is_some() {
        out.insert("times".into(), series.asked.into());
        out.insert("counted".into(), series.counted().count().into());
        let all = serde_json::to_value(&series.measurements)?;
        out.insert("measurements".into(), all);
    }
    if let Some(limits) = limits {
        out.insert("limits".into(), serde_json::to_value(limits.judge(series))?);
    }
    Ok(Value::Object(out))
}

/// Measures a profile, as many times as asked, or a run that is open, and
/// returns the JSON report. `progress` gets each measurement.
pub fn run(
    default_port: u16,
    opts: &BenchOptions,
    progress: &mut dyn FnMut(&Measurement),
) -> Result<Value> {
    ensure!(
        opts.profile.is_none() || opts.run_id.is_none(),
        "--profile starts the app to measure it and --run measures one that is open: pass only one"
    );
    crate::copies::check_choice(
        opts.profile.as_deref(),
        opts.instance.as_deref(),
        opts.run_id.as_deref(),
    )?;
    let baseline = match &opts.compare {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("Could not read baseline {}", path.display()))?;
            let v: Value = serde_json::from_str(&text)
                .with_context(|| format!("Baseline {} is not valid JSON", path.display()))?;
            Some(v)
        }
        None => None,
    };
    let mut live = crate::replay::live();
    let mut report = match (&opts.profile, &opts.run_id) {
        (Some(spec), _) => run_of_profile(&mut live, default_port, spec, opts, progress)?,
        (None, Some(run_id)) => {
            ensure!(
                opts.times.is_none_or(|n| n == 1),
                "A run that is open is measured once: use --profile to start the app each time"
            );
            let plan = Limits::plan(None, None, opts.seconds, opts.warmup);
            crate::client::require(default_port, "oracles")?;
            let label = run_info(&mut live, default_port, run_id)?.label;
            let app = Started {
                run_id: run_id.clone(),
                start: Map::new(),
            };
            let mut series = Series::new(1);
            series.add(Ok(measure(&mut live, default_port, &app, plan, false)?));
            self::report(label.as_deref(), None, &series)?
        }
        (None, None) => bail!("bench needs --profile or --run"),
    };
    if let Some(base) = &baseline {
        report["delta"] = compute_delta(&report, base);
    }
    if let Some(out) = &opts.out {
        if let Some(parent) = out.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(out, serde_json::to_string_pretty(&report)?)
            .with_context(|| format!("Writing benchmark JSON to {}", out.display()))?;
        report["exported_path"] = out.display().to_string().into();
    }
    Ok(report)
}

/// Starts the app of a profile and measures it, one time after the other:
/// two at once would share the GPU.
fn run_of_profile(
    s: &mut dyn Session,
    default_port: u16,
    spec: &str,
    opts: &BenchOptions,
    progress: &mut dyn FnMut(&Measurement),
) -> Result<Value> {
    let (path, prof) = crate::profile::load_profile(spec)?;
    let limits = prof.limits.as_ref();
    if let Some(limits) = limits {
        limits
            .check()
            .with_context(|| format!("{} has limits that make no sense", path.display()))?;
    }
    let port = prof.effective_port(default_port);
    let plan = Limits::plan(limits, opts.times, opts.seconds, opts.warmup);
    let mut series = Series::new(plan.times);
    let mut deployed = false;
    while series.next().is_some() {
        let mut once = || {
            let run = run_loaded(
                port,
                &path,
                &prof,
                &RunOptions {
                    up: true,
                    deploy: opts.deploy && !deployed,
                    force_deploy: opts.force_deploy && !deployed,
                    restart: true,
                    instance: opts.instance.clone(),
                    ..Default::default()
                },
            )?;
            deployed = true;
            crate::client::require(port, "oracles")?;
            let run_id = run["launch"]["run_id"]
                .as_str()
                .context("Launch returned no run_id")?;
            let app = started(
                s,
                port,
                run_id.to_string(),
                prof.app.target_process.clone(),
                prof.app.wait_timeout_ms,
                limits.and_then(|l| l.max_start_ms),
            )?;
            measure(s, port, &app, plan, !opts.keep_running)
        };
        let result = once();
        if plan.times == 1 && limits.is_none() {
            series.add(Ok(result?));
        } else {
            progress(series.add(result));
        }
    }
    report(Some(&prof.app.name), limits, &series)
}

/// The exit code for what `run` returned: the one of the verdict, if there
/// are limits.
pub fn exit_code(report: &Value) -> i32 {
    judged(report).map_or(0, |j| j.verdict.exit_code())
}

fn judged(report: &Value) -> Option<Judged> {
    serde_json::from_value(report.get("limits")?.clone()).ok()
}

/// The verdict and what it comes from. `None` without limits.
pub fn text(report: &Value) -> Option<String> {
    let judged = judged(report)?;
    let says = |v: &Value| match v {
        Value::String(s) => s.clone(),
        Value::Null => "not known".into(),
        other => other.to_string(),
    };
    let mut out = format!(
        "{}: {}\n{}",
        says(&report["profile"]),
        judged.headline(),
        judged.text()
    );
    let on = &report["environment"];
    out.push_str(&format!(
        "Measured {} of {} times for {} s, after {} s of warmup. Frame times from {}.\n",
        report["counted"],
        report["times"],
        says(&report["duration_s"]),
        says(&report["warmup_s"]),
        says(&report["timing_source"]),
    ));
    if let Some(gpus) = on["gpu"].as_array() {
        let gpus: Vec<String> = gpus.iter().map(says).collect();
        let (windows, screen) = (says(&on["windows"]), says(&on["screen"]));
        out.push_str(&format!("On {windows}, {}, {screen}\n", gpus.join(" + ")));
    }
    let measurements = report["measurements"].as_array().into_iter().flatten();
    let mut others: Vec<String> = measurements
        .flat_map(|m| m["also_running"].as_array().into_iter().flatten())
        .map(says)
        .collect();
    others.sort();
    others.dedup();
    if !others.is_empty() {
        out.push_str(&format!(
            "Other apps were open in the session and shared the GPU: {}\n",
            others.join(", ")
        ));
    }
    if let Some(file) = report["exported_path"].as_str() {
        out.push_str(&format!("Kept in {file}\n"));
    }
    Some(out)
}

#[cfg(test)]
#[path = "bench_tests.rs"]
pub(crate) mod tests;
