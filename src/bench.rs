//! Benchmark runner (`vink bench` / `vink_bench`, E5.5).
//!
//! Runs a profile (or attaches to an existing run) for N seconds after a warmup
//! window, samples performance telemetry (FPS, 1% low, frametime percentiles,
//! stalls, VRAM, GPU utilization, RAM), optionally compares against a baseline
//! JSON to compute FPS/VRAM deltas, and exports the report as JSON.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::agent::send_request;
use crate::ops::{RunOptions, run_profile, stop_profile};
use crate::protocol::{AgentRequest, AgentResponse, VisualCondition};

#[derive(Debug, Clone)]
pub struct BenchOptions {
    pub profile: Option<String>,
    pub run_id: Option<String>,
    pub seconds: u64,
    pub warmup: u64,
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

fn agent_ok(port: u16, req: &AgentRequest) -> Result<Value> {
    match send_request(port, req)? {
        AgentResponse::Ok { data } => Ok(data),
        AgentResponse::Error { message, .. } => bail!("Agent error: {message}"),
    }
}

/// Runs a timed benchmark on a profile or existing run and returns the JSON report.
pub fn run(default_port: u16, opts: &BenchOptions) -> Result<Value> {
    if opts.profile.is_none() && opts.run_id.is_none() {
        bail!("bench needs --profile or --run");
    }
    let duration_s = opts.seconds.max(1);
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

    let (port, run_id, profile_name, launched_profile) = if let Some(spec) = &opts.profile {
        let (_, prof) = crate::profile::load_profile(spec)?;
        let port = prof.effective_port(default_port);
        crate::client::require(port, "oracles").ok(); // Checked again after `up` below.
        let run = run_profile(
            default_port,
            spec,
            &RunOptions {
                up: true,
                deploy: opts.deploy,
                force_deploy: opts.force_deploy,
                restart: true,
                no_hide_rdp: false,
                instance: None,
                fresh: false,
                state: None,
                clean_state: false,
                generation: None,
                vram: None,
                handover_ms: None,
            },
        )?;
        crate::client::require(port, "oracles")?;
        let run_id = run["launch"]["run_id"]
            .as_str()
            .context("Launch returned no run_id")?
            .to_string();
        // Wait briefly for the window to show real content before starting warmup.
        if let Some(target_proc) = &prof.app.target_process {
            let wait_run_id =
                crate::client::has_feature(port, "run_target").then(|| run_id.clone());
            let _ = send_request(
                port,
                &AgentRequest::WaitVisual {
                    hwnd: None,
                    process_name: Some(target_proc.clone()),
                    title_contains: None,
                    run_id: wait_run_id,
                    condition: VisualCondition::NonBlack,
                    quiet_ms: 500,
                    threshold: None,
                    timeout_ms: prof.app.wait_timeout_ms.min(20_000),
                },
            );
        }
        (port, run_id, Some(prof.app.name), true)
    } else {
        let id = opts.run_id.clone().unwrap();
        crate::client::require(default_port, "oracles")?;
        let info = agent_ok(
            default_port,
            &AgentRequest::Runs {
                run_id: Some(id.clone()),
                label: None,
            },
        )?;
        let label = info["label"].as_str().map(str::to_string);
        (default_port, id, label, false)
    };

    // Prime capture & wait warmup.
    let _ = agent_ok(
        port,
        &AgentRequest::RunPerf {
            run_id: Some(run_id.clone()),
            label: None,
            window_ms: None,
            reset: false,
        },
    )?;
    if opts.warmup > 0 {
        std::thread::sleep(Duration::from_secs(opts.warmup));
    }

    // Reset frame timing samples at the exact start of the measurement window.
    let _ = agent_ok(
        port,
        &AgentRequest::RunPerf {
            run_id: Some(run_id.clone()),
            label: None,
            window_ms: None,
            reset: true,
        },
    )?;

    let measure_start = Instant::now();
    let deadline = measure_start + Duration::from_secs(duration_s);
    let mut samples: Vec<UsageSample> = Vec::new();
    let mut ended_early = false;

    while Instant::now() < deadline {
        let sleep_for = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(500));
        if !sleep_for.is_zero() {
            std::thread::sleep(sleep_for);
        }
        if let Ok(snap) = agent_ok(
            port,
            &AgentRequest::RunPerf {
                run_id: Some(run_id.clone()),
                label: None,
                window_ms: Some(duration_s * 1_000 + 2_000),
                reset: false,
            },
        ) {
            let gpu = &snap["perf"]["gpu"];
            let mem_mb = agent_ok(
                port,
                &AgentRequest::Runs {
                    run_id: Some(run_id.clone()),
                    label: None,
                },
            )
            .ok()
            .and_then(|r| {
                let sum: f64 = r["processes"]
                    .as_array()?
                    .iter()
                    .filter(|p| p["running"] == true)
                    .filter_map(|p| p["memory_mb"].as_f64())
                    .sum();
                (sum > 0.0).then_some(sum)
            });
            samples.push(UsageSample {
                vram_dedicated_mb: gpu["vram_dedicated_mb"].as_f64(),
                vram_shared_mb: gpu["vram_shared_mb"].as_f64(),
                gpu_util_pct: gpu["gpu_util_pct"].as_f64(),
                memory_mb: mem_mb,
            });
            if snap["running"] == false {
                ended_early = true;
                break;
            }
        }
    }

    let elapsed_s = round2(measure_start.elapsed().as_secs_f64());
    let final_perf = agent_ok(
        port,
        &AgentRequest::RunPerf {
            run_id: Some(run_id.clone()),
            label: None,
            window_ms: Some((measure_start.elapsed().as_millis() as u64).saturating_add(500)),
            reset: false,
        },
    )?;
    let final_run = agent_ok(
        port,
        &AgentRequest::Runs {
            run_id: Some(run_id.clone()),
            label: None,
        },
    )?;

    if launched_profile
        && !opts.keep_running
        && let Some(spec) = &opts.profile
    {
        let _ = stop_profile(default_port, spec, None, Duration::from_secs(3));
    }

    let ded = summarize_series(samples.iter().filter_map(|s| s.vram_dedicated_mb));
    let shr = summarize_series(samples.iter().filter_map(|s| s.vram_shared_mb));
    let gpu = summarize_series(samples.iter().filter_map(|s| s.gpu_util_pct));
    let mem = summarize_series(samples.iter().filter_map(|s| s.memory_mb));

    let p = &final_perf["perf"];
    let mut report = json!({
        "profile": profile_name,
        "run_id": run_id,
        "duration_s": elapsed_s,
        "warmup_s": opts.warmup,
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
        "crashed": !final_run["crash"].is_null(),
        "hung": final_run["hung"] == true,
        "crash": final_run["crash"],
    });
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
