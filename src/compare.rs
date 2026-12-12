//! Compare two running copies side by side (`vink compare` / `vink_compare`).
//!
//! Resolves two running copies (unnamed vs named instance, two named instances,
//! or two run IDs), captures both windows one right after the other, diffs their
//! pixels when sizes match, composes a side-by-side image (optionally with a
//! highlighted diff panel), and summarizes each side's health, FPS/VRAM deltas,
//! state differences, and one-sided error log lines.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::agent::send_request;
use crate::bench::{AvgPeak, UsageSample, metric_delta, round1, round2, summarize_series};
use crate::capture::{RawImage, encode_raw_image, write_png_file};
use crate::crash::CrashReport;
use crate::health::RunHealthReport;
use crate::imagediff::{self, DiffOptions, Image, Rect};
use crate::ops::{
    ProfileRunChoice, fetch_runs, format_running_copies, is_label_of, load_optional_profile,
    looks_like_error, select_profile_run,
};
use crate::perf::PerfSnapshot;
use crate::protocol::{
    AgentRequest, AgentResponse, CaptureMethod, ImageFormat, check_instance_name,
};
use crate::runs::{RunInfo, RunOutput};

/// Width of the vertical separator drawn between panels in the side-by-side image.
pub const SEPARATOR_WIDTH: u32 = 4;
/// RGBA color of the vertical separator (visible on both light and dark apps).
pub const SEPARATOR_COLOR: [u8; 4] = [128, 128, 128, 255];
/// RGBA fill used below the shorter capture when window heights differ.
pub const LETTERBOX_COLOR: [u8; 4] = [24, 24, 24, 255];
/// Maximum error-like lines kept per side.
const MAX_ERROR_LINES: usize = 50;

/// Options for `vink compare` and `vink_compare`.
#[derive(Debug, Clone)]
pub struct CompareOptions {
    pub profile: Option<String>,
    pub instances: Vec<String>,
    pub runs: Vec<String>,
    /// Sampling window in seconds; `0` reports instantaneous health values.
    pub seconds: u64,
    /// Trailing lines per stream and log file inspected for error lines.
    pub tail: usize,
    /// Skip window capture, visual diff, and image generation (numbers only).
    pub no_image: bool,
    /// Add a third panel highlighting pixel differences in red (when sizes match).
    pub highlight: bool,
    /// Per-channel pixel tolerance (0-255) for `imagediff`.
    pub threshold: u8,
    /// Regions to ignore during pixel comparison.
    pub masks: Vec<Rect>,
    /// Share of pixels (0.0-1.0) that still counts as visually matching.
    pub max_ratio: f64,
    /// Capture only the window client area (`None` uses the profile default).
    pub client_area: Option<bool>,
    /// Optional maximum width for the encoded side-by-side image.
    pub max_width: Option<u32>,
    pub method: CaptureMethod,
    pub format: ImageFormat,
    pub quality: Option<u8>,
    /// Optional file path to save the side-by-side image.
    pub out_path: Option<String>,
    /// Whether the caller needs the encoded side-by-side image bytes (e.g. MCP).
    pub encode_image: bool,
}

impl Default for CompareOptions {
    fn default() -> Self {
        Self {
            profile: None,
            instances: Vec::new(),
            runs: Vec::new(),
            seconds: 0,
            tail: 20,
            no_image: false,
            highlight: false,
            threshold: 8,
            masks: Vec::new(),
            max_ratio: 0.0,
            client_area: None,
            max_width: None,
            method: CaptureMethod::Auto,
            format: ImageFormat::Png,
            quality: None,
            out_path: None,
            encode_image: false,
        }
    }
}

/// Complete outcome returned by [`run`].
#[derive(Debug, Clone)]
pub struct CompareOutcome {
    pub report: CompareReport,
    pub image_bytes: Option<Vec<u8>>,
    pub image_format: ImageFormat,
}

#[derive(Debug, Clone, Serialize)]
pub struct CompareReport {
    pub sampling: SamplingInfo,
    pub left: SideReport,
    pub right: SideReport,
    pub differences: Differences,
    pub visual: VisualReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<CompositeImageInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SamplingInfo {
    /// `"instantaneous"` or `"sampled"`.
    pub mode: String,
    pub seconds: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SideReport {
    pub run_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub window_size: Option<[u32; 2]>,
    pub health: SideHealth,
}

impl SideReport {
    pub fn display_name(&self) -> String {
        match &self.label {
            Some(l) => format!("{l} ({})", self.run_id),
            None => self.run_id.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SideHealth {
    /// `"running"`, `"hung"`, `"crashed"`, or `"exited"`.
    pub state: String,
    pub alive: bool,
    pub hung: bool,
    pub crashed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crash: Option<CrashReport>,
    /// `"etw_dxgi"`, `"wgc_frame_timing"`, or `"unknown"`.
    pub timing_source: String,
    pub fps_avg: Option<f64>,
    pub fps_1pct_low: Option<f64>,
    pub vram_dedicated_mb: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vram_dedicated_peak_mb: Option<f64>,
    pub vram_shared_mb: Option<f64>,
    pub gpu_util_pct: Option<f64>,
    pub present_vs_capture: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unknown_metrics: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    pub error_lines: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct StateDiff {
    pub left_state: String,
    pub right_state: String,
    pub left_hung: bool,
    pub right_hung: bool,
    pub left_crashed: bool,
    pub right_crashed: bool,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct LogErrorDiff {
    pub left_only: Vec<String>,
    pub right_only: Vec<String>,
    pub common: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Differences {
    /// Deltas are computed as `right - left` (same convention as `bench --compare`).
    pub delta_direction: &'static str,
    pub fps_avg_delta: Option<f64>,
    pub fps_avg_delta_pct: Option<f64>,
    pub fps_1pct_low_delta: Option<f64>,
    pub fps_1pct_low_delta_pct: Option<f64>,
    pub vram_dedicated_delta_mb: Option<f64>,
    pub vram_dedicated_delta_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vram_dedicated_peak_delta_mb: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vram_dedicated_peak_delta_pct: Option<f64>,
    pub gpu_util_delta_pct: Option<f64>,
    pub state_diff: Option<StateDiff>,
    pub log_errors: LogErrorDiff,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum VisualReport {
    Compared {
        width: u32,
        height: u32,
        matches: bool,
        max_ratio: f64,
        threshold: u8,
        changed_pixels: u64,
        compared_pixels: u64,
        changed_ratio: f64,
        changed_region: Option<Rect>,
    },
    SizeMismatch {
        left_size: [u32; 2],
        right_size: [u32; 2],
        reason: String,
    },
    Skipped {
        reason: String,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct CompositeImageInfo {
    pub width: u32,
    pub height: u32,
    pub orig_width: u32,
    pub orig_height: u32,
    pub panels: Vec<String>,
    pub separator_width: u32,
    pub format: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub highlight_skipped: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exported_path: Option<String>,
}

/// Performance metrics collected over a timed `--seconds` window for one run.
#[derive(Debug, Clone, Default)]
pub(crate) struct SampledPerf {
    pub final_perf: Option<PerfSnapshot>,
    pub vram_dedicated: Option<AvgPeak>,
    pub vram_shared: Option<AvgPeak>,
    pub gpu_util: Option<AvgPeak>,
}

// ---------------------------------------------------------------------------
// Target selection (pure)
// ---------------------------------------------------------------------------

/// Validates the selector arguments before contacting the agent.
pub fn validate_selector(
    profile: Option<&str>,
    instances: &[String],
    run_ids: &[String],
) -> Result<()> {
    if !instances.is_empty() && !run_ids.is_empty() {
        bail!("Pass either --profile with --instance, or two --run ids, not both.");
    }
    if !instances.is_empty() && profile.is_none() {
        bail!("--instance requires --profile.");
    }
    if !run_ids.is_empty() {
        if run_ids.len() != 2 {
            bail!(
                "compare takes exactly two runs (`--run <id1> --run <id2>`), got {}.",
                run_ids.len()
            );
        }
        if run_ids[0] == run_ids[1] {
            bail!("Cannot compare run '{}' with itself.", run_ids[0]);
        }
        return Ok(());
    }
    if !instances.is_empty() {
        if instances.len() > 2 {
            bail!(
                "compare takes one or two --instance names, got {}. Pass `--profile <name> --instance <b>` (unnamed vs b) or `--profile <name> --instance <a> --instance <b>`.",
                instances.len()
            );
        }
        for inst in instances {
            check_instance_name(inst)?;
        }
        if instances.len() == 2 && instances[0].eq_ignore_ascii_case(&instances[1]) {
            bail!("Cannot compare instance '{}' with itself.", instances[0]);
        }
        return Ok(());
    }
    bail!(
        "Specify two copies to compare: `--profile <name> --instance <b>`, `--profile <name> --instance <a> --instance <b>`, or `--run <id1> --run <id2>`."
    );
}

fn find_run_by_id<'a>(runs: &'a [RunInfo], id: &str) -> Option<&'a RunInfo> {
    runs.iter().rev().find(|r| r.run_id == id)
}

fn format_active_runs_hint(runs: &[RunInfo]) -> String {
    let active: Vec<&RunInfo> = runs.iter().filter(|r| r.running).collect();
    if active.is_empty() {
        "No runs are currently running.".into()
    } else {
        format!("Running copies: {}.", format_running_copies(&active))
    }
}

/// Resolves the two running copies to compare from the agent's run list.
///
/// Reuses `select_profile_run` for profile/instance targeting and fails with
/// the list of copies that *are* running whenever either requested copy is not.
pub(crate) fn select_pair(
    runs: &[RunInfo],
    profile_name: Option<&str>,
    instances: &[String],
    run_ids: &[String],
) -> Result<(RunInfo, RunInfo)> {
    validate_selector(profile_name, instances, run_ids)?;

    if !run_ids.is_empty() {
        let pick = |id: &str| -> Result<RunInfo> {
            match find_run_by_id(runs, id) {
                Some(r) if r.running => Ok(r.clone()),
                Some(r) => {
                    let state = crate::health::classify_state(false, r.hung, r.crash.is_some());
                    bail!(
                        "Run '{}' is not running ({state}). {}",
                        r.run_id,
                        format_active_runs_hint(runs)
                    );
                }
                None => {
                    bail!(
                        "Run '{id}' is not running (not known to this agent). {}",
                        format_active_runs_hint(runs)
                    );
                }
            }
        };
        let left = pick(&run_ids[0])?;
        let right = pick(&run_ids[1])?;
        return Ok((left, right));
    }

    let prof = profile_name.expect("validate_selector requires profile when instances is set");
    let active_for_profile: Vec<&RunInfo> = runs
        .iter()
        .filter(|r| r.running && r.label.as_deref().is_some_and(|l| is_label_of(prof, l)))
        .collect();

    let (left_id, right_id) = match instances {
        [inst_b] => {
            // Left is the unnamed copy of `prof`. `select_profile_run(..., None)`
            // falls back to a lone named instance when it is the only running
            // copy, so check that the resolved run really is the unnamed copy.
            let left_id = match select_profile_run(runs, prof, None)? {
                ProfileRunChoice::Run(id) => {
                    let info = find_run_by_id(runs, &id);
                    if info.and_then(|r| r.label.as_deref()) != Some(prof) {
                        bail!(
                            "No running unnamed copy of profile '{prof}'. Running copies: {}. Start it with `vink run --profile {prof}` or pass two --instance names.",
                            format_running_copies(&active_for_profile)
                        );
                    }
                    id
                }
                ProfileRunChoice::NoRuns => {
                    bail!(
                        "No running copies of profile '{prof}'. Start them with `vink run --profile {prof}` and `vink run --profile {prof} --instance {inst_b}`."
                    );
                }
            };
            let right_id = match select_profile_run(runs, prof, Some(inst_b))? {
                ProfileRunChoice::Run(id) => id,
                ProfileRunChoice::NoRuns => unreachable!("instance selection returns Run or Err"),
            };
            (left_id, right_id)
        }
        [inst_a, inst_b] => {
            let left_id = match select_profile_run(runs, prof, Some(inst_a))? {
                ProfileRunChoice::Run(id) => id,
                ProfileRunChoice::NoRuns => unreachable!("instance selection returns Run or Err"),
            };
            let right_id = match select_profile_run(runs, prof, Some(inst_b))? {
                ProfileRunChoice::Run(id) => id,
                ProfileRunChoice::NoRuns => unreachable!("instance selection returns Run or Err"),
            };
            (left_id, right_id)
        }
        _ => unreachable!("validate_selector limits instances to 1 or 2"),
    };

    if left_id == right_id {
        bail!("Both sides resolved to the same run ({left_id}).");
    }
    let left = find_run_by_id(runs, &left_id)
        .context("Resolved left run disappeared")?
        .clone();
    let right = find_run_by_id(runs, &right_id)
        .context("Resolved right run disappeared")?
        .clone();
    Ok((left, right))
}

// ---------------------------------------------------------------------------
// Health, deltas, and one-sided log errors (pure)
// ---------------------------------------------------------------------------

/// Extracts deduplicated error-like lines from a run's stderr, debug output,
/// and log files in order of appearance.
pub(crate) fn extract_error_lines(output: &RunOutput) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    let all = output
        .stderr
        .iter()
        .chain(output.debug_output.iter())
        .chain(output.logs.iter().flat_map(|l| l.lines.iter()));
    for line in all {
        let trimmed = line.trim();
        if trimmed.is_empty() || !looks_like_error(trimmed) {
            continue;
        }
        if seen.insert(trimmed.to_string()) {
            found.push(trimmed.to_string());
            if found.len() >= MAX_ERROR_LINES {
                break;
            }
        }
    }
    found
}

/// Splits error-like lines into lines present only on the left, only on the
/// right, or on both sides.
pub(crate) fn diff_error_lines(left: &[String], right: &[String]) -> LogErrorDiff {
    let left_set: HashSet<&str> = left.iter().map(|s| s.trim()).collect();
    let right_set: HashSet<&str> = right.iter().map(|s| s.trim()).collect();

    let mut left_only = Vec::new();
    let mut common = Vec::new();
    let mut seen_left = HashSet::new();
    for line in left {
        let key = line.trim();
        if key.is_empty() || !seen_left.insert(key) {
            continue;
        }
        if right_set.contains(key) {
            common.push(key.to_string());
        } else {
            left_only.push(key.to_string());
        }
    }

    let mut right_only = Vec::new();
    let mut seen_right = HashSet::new();
    for line in right {
        let key = line.trim();
        if key.is_empty() || !seen_right.insert(key) {
            continue;
        }
        if !left_set.contains(key) {
            right_only.push(key.to_string());
        }
    }

    LogErrorDiff {
        left_only,
        right_only,
        common,
    }
}

/// Builds a [`SideHealth`] summary from an existing [`RunHealthReport`] and
/// optional timed performance samples. Never invents measurements; unavailable
/// values stay `None` and are listed in `unknown_metrics`.
pub(crate) fn summarize_health(
    report: &RunHealthReport,
    sampled: Option<&SampledPerf>,
) -> SideHealth {
    let perf = sampled
        .and_then(|s| s.final_perf.as_ref())
        .unwrap_or(&report.performance);

    let timing_source = if perf.timing_source.is_empty() || perf.timing_source == "none" {
        "unknown".to_string()
    } else {
        perf.timing_source.clone()
    };

    let fps_avg = perf.fps_avg.filter(|v| v.is_finite());
    let fps_1pct_low = perf.fps_1pct_low.filter(|v| v.is_finite());

    let vram_dedicated_mb = sampled
        .and_then(|s| s.vram_dedicated.as_ref().map(|v| v.avg))
        .or(perf.gpu.vram_dedicated_mb)
        .filter(|v| v.is_finite());
    let vram_dedicated_peak_mb = sampled
        .and_then(|s| s.vram_dedicated.as_ref().map(|v| v.peak))
        .filter(|v| v.is_finite());
    let vram_shared_mb = sampled
        .and_then(|s| s.vram_shared.as_ref().map(|v| v.avg))
        .or(perf.gpu.vram_shared_mb)
        .filter(|v| v.is_finite());
    let gpu_util_pct = sampled
        .and_then(|s| s.gpu_util.as_ref().map(|v| v.avg))
        .or(perf.gpu.gpu_util_pct)
        .filter(|v| v.is_finite());

    let present_vs_capture = if perf.present_vs_capture.diagnosis.is_empty() {
        "unknown".to_string()
    } else {
        perf.present_vs_capture.diagnosis.clone()
    };

    let mut unknown_metrics = Vec::new();
    if fps_avg.is_none() {
        unknown_metrics.push("fps_avg".into());
    }
    if fps_1pct_low.is_none() {
        unknown_metrics.push("fps_1pct_low".into());
    }
    if vram_dedicated_mb.is_none() {
        unknown_metrics.push("vram_dedicated_mb".into());
    }
    if gpu_util_pct.is_none() {
        unknown_metrics.push("gpu_util_pct".into());
    }

    let mut notes = Vec::new();
    if let Some(note) = &perf.etw_note {
        notes.push(note.clone());
    }
    if let Some(note) = &perf.gpu.pdh_note {
        notes.push(note.clone());
    }

    SideHealth {
        state: report.state.clone(),
        alive: report.alive,
        hung: report.hung,
        crashed: report.crashed,
        exit_code: report.exit_code,
        crash: report.crash.clone(),
        timing_source,
        fps_avg,
        fps_1pct_low,
        vram_dedicated_mb,
        vram_dedicated_peak_mb,
        vram_shared_mb,
        gpu_util_pct,
        present_vs_capture,
        unknown_metrics,
        notes,
        error_lines: extract_error_lines(&report.last_lines),
    }
}

/// Computes FPS, VRAM, GPU, state, and log-error differences between two sides.
///
/// Reuses `bench::metric_delta` (`right - left`). Any metric unknown on either
/// side yields `None` for its delta.
pub(crate) fn compute_differences(left: &SideHealth, right: &SideHealth) -> Differences {
    let (fps_avg_delta, fps_avg_delta_pct) = metric_delta(right.fps_avg, left.fps_avg);
    let (fps_1pct_low_delta, fps_1pct_low_delta_pct) =
        metric_delta(right.fps_1pct_low, left.fps_1pct_low);
    let (vram_dedicated_delta_mb, vram_dedicated_delta_pct) =
        metric_delta(right.vram_dedicated_mb, left.vram_dedicated_mb);
    let (vram_dedicated_peak_delta_mb, vram_dedicated_peak_delta_pct) =
        metric_delta(right.vram_dedicated_peak_mb, left.vram_dedicated_peak_mb);
    let (gpu_util_delta_pct, _) = metric_delta(right.gpu_util_pct, left.gpu_util_pct);

    let state_diff =
        (left.state != right.state || left.hung != right.hung || left.crashed != right.crashed)
            .then(|| StateDiff {
                left_state: left.state.clone(),
                right_state: right.state.clone(),
                left_hung: left.hung,
                right_hung: right.hung,
                left_crashed: left.crashed,
                right_crashed: right.crashed,
            });

    let log_errors = diff_error_lines(&left.error_lines, &right.error_lines);

    Differences {
        delta_direction: "right_minus_left",
        fps_avg_delta,
        fps_avg_delta_pct,
        fps_1pct_low_delta,
        fps_1pct_low_delta_pct,
        vram_dedicated_delta_mb,
        vram_dedicated_delta_pct,
        vram_dedicated_peak_delta_mb,
        vram_dedicated_peak_delta_pct,
        gpu_util_delta_pct,
        state_diff,
        log_errors,
    }
}

// ---------------------------------------------------------------------------
// Visual comparison and side-by-side image composition (pure)
// ---------------------------------------------------------------------------

/// Compares two decoded screenshots with `imagediff` when their sizes match.
/// When sizes differ, reports both sizes and skips pixel comparison without
/// scaling either image.
pub fn compare_images(
    left: &Image,
    right: &Image,
    opts: &DiffOptions,
    max_ratio: f64,
) -> Result<VisualReport> {
    if (left.width, left.height) != (right.width, right.height) {
        return Ok(VisualReport::SizeMismatch {
            left_size: [left.width, left.height],
            right_size: [right.width, right.height],
            reason: format!(
                "Window sizes differ ({}x{} vs {}x{}); skipped pixel comparison without scaling.",
                left.width, left.height, right.width, right.height
            ),
        });
    }
    let diff = imagediff::diff(left, right, opts)?;
    Ok(VisualReport::Compared {
        width: diff.width,
        height: diff.height,
        matches: diff.changed_ratio <= max_ratio,
        max_ratio,
        threshold: opts.threshold,
        changed_pixels: diff.changed_pixels,
        compared_pixels: diff.compared_pixels,
        changed_ratio: diff.changed_ratio,
        changed_region: diff.changed_region,
    })
}

/// Composes `left` and `right` side by side with a vertical separator, plus an
/// optional third `highlight` panel on the right.
///
/// Images of different heights are top-aligned and the extra rows below the
/// shorter image are filled with [`LETTERBOX_COLOR`]; neither image is scaled.
pub fn compose_side_by_side(left: &Image, right: &Image, highlight: Option<&Image>) -> Image {
    let mut panels: Vec<&Image> = vec![left, right];
    if let Some(diff_img) = highlight {
        panels.push(diff_img);
    }

    let sep_count = panels.len().saturating_sub(1) as u32;
    let total_width: u32 =
        panels.iter().map(|p| p.width).sum::<u32>() + sep_count.saturating_mul(SEPARATOR_WIDTH);
    let total_height: u32 = panels.iter().map(|p| p.height).max().unwrap_or(0);

    let pixel_count = (total_width as usize) * (total_height as usize);
    let mut rgba = Vec::with_capacity(pixel_count * 4);
    for _ in 0..pixel_count {
        rgba.extend_from_slice(&LETTERBOX_COLOR);
    }

    let mut cursor_x = 0u32;
    for (idx, panel) in panels.iter().enumerate() {
        if idx > 0 {
            for y in 0..total_height {
                for sx in 0..SEPARATOR_WIDTH {
                    let dst = ((y * total_width + cursor_x + sx) * 4) as usize;
                    rgba[dst..dst + 4].copy_from_slice(&SEPARATOR_COLOR);
                }
            }
            cursor_x += SEPARATOR_WIDTH;
        }
        let row_bytes = (panel.width as usize) * 4;
        for y in 0..panel.height {
            let src_start = (y as usize) * row_bytes;
            let dst_start = ((y * total_width + cursor_x) * 4) as usize;
            rgba[dst_start..dst_start + row_bytes]
                .copy_from_slice(&panel.rgba[src_start..src_start + row_bytes]);
        }
        cursor_x += panel.width;
    }

    Image {
        width: total_width,
        height: total_height,
        rgba,
    }
}

// ---------------------------------------------------------------------------
// Agent calls and orchestration
// ---------------------------------------------------------------------------

fn agent_ok(port: u16, req: &AgentRequest) -> Result<serde_json::Value> {
    match send_request(port, req)? {
        AgentResponse::Ok { data } => Ok(data),
        AgentResponse::Error { message, .. } => bail!("Agent error: {message}"),
    }
}

fn fetch_health(port: u16, run_id: &str, tail: usize) -> Result<RunHealthReport> {
    let req = AgentRequest::RunHealth {
        run_id: Some(run_id.to_string()),
        label: None,
        tail_lines: tail,
        include_frame: false,
        max_width: None,
        format: ImageFormat::Png,
    };
    let reply = crate::client::request(port, &req, Duration::from_secs(5))?;
    let data = match reply.resp {
        AgentResponse::Ok { data } => data,
        AgentResponse::Error { message, .. } => bail!("Agent error: {message}"),
    };
    serde_json::from_value(data)
        .with_context(|| format!("Invalid health response from agent for run '{run_id}'"))
}

fn capture_run_window(
    port: u16,
    run: &RunInfo,
    process_name: Option<String>,
    client_area: bool,
    method: CaptureMethod,
) -> Result<Image> {
    let req = AgentRequest::Screenshot {
        hwnd: None,
        process_name,
        title_contains: None,
        run_id: Some(run.run_id.clone()),
        client_area,
        max_width: None,
        method,
        format: ImageFormat::Png,
        quality: None,
        since_frame: None,
        transient: false,
    };
    let reply = crate::client::request(port, &req, Duration::from_secs(5))?;
    let label = run.label.as_deref().unwrap_or(&run.run_id);
    match reply.resp {
        AgentResponse::Ok { .. } => {}
        AgentResponse::Error { message, .. } => {
            bail!(
                "Could not capture window of '{label}' ({}): {message}. Pass --no-image to compare health and performance without screenshots.",
                run.run_id
            );
        }
    }
    if reply.attachment.is_empty() {
        bail!(
            "Agent returned no image for '{label}' ({}). Pass --no-image to compare health and performance without screenshots.",
            run.run_id
        );
    }
    imagediff::decode_png(&reply.attachment).with_context(|| {
        format!(
            "Could not decode captured PNG for '{label}' ({})",
            run.run_id
        )
    })
}

fn sample_pair(
    port: u16,
    left_id: &str,
    right_id: &str,
    seconds: u64,
) -> Result<(SampledPerf, SampledPerf, f64)> {
    // Reset frame timing samples on both runs at the start of the window.
    for id in [left_id, right_id] {
        let _ = agent_ok(
            port,
            &AgentRequest::RunPerf {
                run_id: Some(id.to_string()),
                label: None,
                window_ms: None,
                reset: true,
            },
        )?;
    }

    let start = Instant::now();
    let deadline = start + Duration::from_secs(seconds);
    let mut left_samples: Vec<UsageSample> = Vec::new();
    let mut right_samples: Vec<UsageSample> = Vec::new();
    let window_ms = Some(seconds.saturating_mul(1_000).saturating_add(2_000));

    while Instant::now() < deadline {
        let sleep_for = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(500));
        if !sleep_for.is_zero() {
            std::thread::sleep(sleep_for);
        }
        let mut both_stopped = true;
        for (id, bucket) in [(left_id, &mut left_samples), (right_id, &mut right_samples)] {
            if let Ok(snap) = agent_ok(
                port,
                &AgentRequest::RunPerf {
                    run_id: Some(id.to_string()),
                    label: None,
                    window_ms,
                    reset: false,
                },
            ) {
                let gpu = &snap["perf"]["gpu"];
                bucket.push(UsageSample {
                    vram_dedicated_mb: gpu["vram_dedicated_mb"].as_f64(),
                    vram_shared_mb: gpu["vram_shared_mb"].as_f64(),
                    gpu_util_pct: gpu["gpu_util_pct"].as_f64(),
                    memory_mb: None,
                });
                if snap["running"] != false {
                    both_stopped = false;
                }
            }
        }
        if both_stopped {
            break;
        }
    }

    let elapsed = start.elapsed();
    let elapsed_s = round2(elapsed.as_secs_f64());
    let final_window_ms = Some((elapsed.as_millis() as u64).saturating_add(500));

    let finish = |id: &str, samples: &[UsageSample]| -> Result<SampledPerf> {
        let snap = agent_ok(
            port,
            &AgentRequest::RunPerf {
                run_id: Some(id.to_string()),
                label: None,
                window_ms: final_window_ms,
                reset: false,
            },
        )?;
        let final_perf: Option<PerfSnapshot> = serde_json::from_value(snap["perf"].clone()).ok();
        Ok(SampledPerf {
            final_perf,
            vram_dedicated: summarize_series(samples.iter().filter_map(|s| s.vram_dedicated_mb)),
            vram_shared: summarize_series(samples.iter().filter_map(|s| s.vram_shared_mb)),
            gpu_util: summarize_series(samples.iter().filter_map(|s| s.gpu_util_pct)),
        })
    };

    Ok((
        finish(left_id, &left_samples)?,
        finish(right_id, &right_samples)?,
        elapsed_s,
    ))
}

/// Runs a full side-by-side comparison of two running copies.
pub fn run(default_port: u16, opts: &CompareOptions) -> Result<CompareOutcome> {
    if opts.no_image && opts.out_path.is_some() {
        bail!("Cannot combine --no-image with --out.");
    }
    if opts.no_image && opts.highlight {
        bail!("Cannot combine --no-image with --highlight.");
    }
    validate_selector(opts.profile.as_deref(), &opts.instances, &opts.runs)?;

    let profile = load_optional_profile(opts.profile.as_deref())?;
    let port = profile
        .as_ref()
        .map(|p| p.effective_port(default_port))
        .unwrap_or(default_port);
    let client_area = opts.client_area.unwrap_or_else(|| {
        profile
            .as_ref()
            .map(|p| p.capture.client_area)
            .unwrap_or(false)
    });

    crate::client::require(port, "oracles")?;
    if !opts.no_image {
        crate::client::require(port, "run_target")?;
        crate::client::require(port, "attachments")?;
    }

    let runs = fetch_runs(port)?;
    let prof_name = profile.as_ref().map(|p| p.app.name.as_str());
    let (left_run, right_run) = select_pair(&runs, prof_name, &opts.instances, &opts.runs)?;

    // Optional performance sampling window before capturing final frames + health.
    let (sampled_left, sampled_right, sampling) = if opts.seconds > 0 {
        let (sl, sr, elapsed_s) =
            sample_pair(port, &left_run.run_id, &right_run.run_id, opts.seconds)?;
        (
            Some(sl),
            Some(sr),
            SamplingInfo {
                mode: "sampled".into(),
                seconds: elapsed_s,
                note: None,
            },
        )
    } else {
        (
            None,
            None,
            SamplingInfo {
                mode: "instantaneous".into(),
                seconds: 0.0,
                note: Some(
                    "Instantaneous health snapshot; pass --seconds <n> to sample FPS and VRAM over a window."
                        .into(),
                ),
            },
        )
    };

    // Only apply the profile's target_process filter to runs that belong to that profile.
    let target_proc_for = |run: &RunInfo| -> Option<String> {
        let prof = profile.as_ref()?;
        let label = run.label.as_deref()?;
        if is_label_of(&prof.app.name, label) {
            prof.app.target_process.clone()
        } else {
            None
        }
    };

    let diff_opts = DiffOptions {
        threshold: opts.threshold,
        masks: opts.masks.clone(),
    };

    // Capture the two windows one right after the other when images are enabled.
    let captures = if opts.no_image {
        None
    } else {
        let left_img = capture_run_window(
            port,
            &left_run,
            target_proc_for(&left_run),
            client_area,
            opts.method,
        )?;
        let right_img = capture_run_window(
            port,
            &right_run,
            target_proc_for(&right_run),
            client_area,
            opts.method,
        )?;
        Some((left_img, right_img))
    };

    let left_health_raw = fetch_health(port, &left_run.run_id, opts.tail)?;
    let right_health_raw = fetch_health(port, &right_run.run_id, opts.tail)?;

    let left_health = summarize_health(&left_health_raw, sampled_left.as_ref());
    let right_health = summarize_health(&right_health_raw, sampled_right.as_ref());
    let differences = compute_differences(&left_health, &right_health);

    let (visual, left_win_size, right_win_size, image_info, image_bytes) =
        if let Some((left_img, right_img)) = captures {
            let l_size = [left_img.width, left_img.height];
            let r_size = [right_img.width, right_img.height];
            let visual = compare_images(&left_img, &right_img, &diff_opts, opts.max_ratio)?;

            let need_composite = opts.encode_image || opts.out_path.is_some();
            if need_composite {
                let sizes_match = l_size == r_size;
                let (hl_img, highlight_skipped, panels) = if opts.highlight && sizes_match {
                    (
                        Some(imagediff::highlight(&left_img, &right_img, &diff_opts)),
                        None,
                        vec!["left".into(), "right".into(), "diff".into()],
                    )
                } else if opts.highlight {
                    (
                        None,
                        Some(format!(
                            "Window sizes differ ({}x{} vs {}x{}); omitted diff highlight panel.",
                            l_size[0], l_size[1], r_size[0], r_size[1]
                        )),
                        vec!["left".into(), "right".into()],
                    )
                } else {
                    (None, None, vec!["left".into(), "right".into()])
                };

                let composite = compose_side_by_side(&left_img, &right_img, hl_img.as_ref());
                let (orig_w, orig_h) = (composite.width, composite.height);
                let raw = RawImage {
                    width: composite.width,
                    height: composite.height,
                    rgba: composite.rgba,
                    ..Default::default()
                };
                let (enc_w, enc_h, bytes) =
                    encode_raw_image(&raw, opts.max_width, opts.format, opts.quality)?;

                let exported_path = if let Some(out_path) = &opts.out_path {
                    write_png_file(out_path, &bytes)?;
                    Some(out_path.clone())
                } else {
                    None
                };

                let format_name = match opts.format {
                    ImageFormat::Png => "png",
                    ImageFormat::Jpeg => "jpeg",
                };
                let info = CompositeImageInfo {
                    width: enc_w,
                    height: enc_h,
                    orig_width: orig_w,
                    orig_height: orig_h,
                    panels,
                    separator_width: SEPARATOR_WIDTH,
                    format: format_name.into(),
                    highlight_skipped,
                    exported_path,
                };
                (visual, Some(l_size), Some(r_size), Some(info), Some(bytes))
            } else {
                (visual, Some(l_size), Some(r_size), None, None)
            }
        } else {
            (
                VisualReport::Skipped {
                    reason: "disabled by --no-image".into(),
                },
                None,
                None,
                None,
                None,
            )
        };

    let left_report = SideReport {
        run_id: left_health_raw.run_id,
        label: left_health_raw.label,
        window_size: left_win_size,
        health: left_health,
    };
    let right_report = SideReport {
        run_id: right_health_raw.run_id,
        label: right_health_raw.label,
        window_size: right_win_size,
        health: right_health,
    };

    Ok(CompareOutcome {
        report: CompareReport {
            sampling,
            left: left_report,
            right: right_report,
            differences,
            visual,
            image: image_info,
        },
        image_bytes,
        image_format: opts.format,
    })
}

// ---------------------------------------------------------------------------
// Human-readable text rendering for CLI
// ---------------------------------------------------------------------------

fn fmt_signed(v: f64) -> String {
    if v > 0.0 {
        format!("+{v}")
    } else {
        format!("{v}")
    }
}

fn fmt_delta(delta: Option<f64>, pct: Option<f64>, unit: &str) -> String {
    let Some(d) = delta else {
        return "unknown".into();
    };
    let val = if unit.is_empty() {
        fmt_signed(d)
    } else {
        format!("{} {unit}", fmt_signed(d))
    };
    match pct {
        Some(p) => format!("{val} ({}%)", fmt_signed(p)),
        None => val,
    }
}

fn render_side(out: &mut String, heading: &str, side: &SideReport) {
    out.push_str(&format!("{heading}: {}\n", side.display_name()));
    let h = &side.health;
    let mut state_line = h.state.clone();
    if let Some(code) = h.exit_code {
        state_line.push_str(&format!(" (exit code {code})"));
    }
    if let Some(crash) = &h.crash {
        state_line.push_str(&format!(" — {}", crash.summary));
    }
    out.push_str(&format!("  State:       {state_line}\n"));

    let size_text = match side.window_size {
        Some([w, h]) => format!("{w}x{h}"),
        None => "unknown".into(),
    };
    out.push_str(&format!("  Window size: {size_text}\n"));

    let fps_text = match (h.fps_avg, h.fps_1pct_low) {
        (Some(avg), Some(low)) => {
            format!(
                "{} avg, {} 1% low ({})",
                round1(avg),
                round1(low),
                h.timing_source
            )
        }
        (Some(avg), None) => format!("{} avg, unknown 1% low ({})", round1(avg), h.timing_source),
        (None, Some(low)) => format!("unknown avg, {} 1% low ({})", round1(low), h.timing_source),
        (None, None) => "unknown".into(),
    };
    out.push_str(&format!("  FPS:         {fps_text}\n"));

    let vram_text = match (
        h.vram_dedicated_mb,
        h.vram_dedicated_peak_mb,
        h.vram_shared_mb,
    ) {
        (Some(ded), Some(peak), Some(shr)) => format!(
            "{} MB dedicated (peak {} MB), {} MB shared",
            round1(ded),
            round1(peak),
            round1(shr)
        ),
        (Some(ded), Some(peak), None) => {
            format!("{} MB dedicated (peak {} MB)", round1(ded), round1(peak))
        }
        (Some(ded), None, Some(shr)) => {
            format!("{} MB dedicated, {} MB shared", round1(ded), round1(shr))
        }
        (Some(ded), None, None) => format!("{} MB dedicated", round1(ded)),
        (None, _, _) => "unknown".into(),
    };
    out.push_str(&format!("  VRAM:        {vram_text}\n"));

    let gpu_text = match h.gpu_util_pct {
        Some(pct) => format!("{}%", round1(pct)),
        None => "unknown".into(),
    };
    out.push_str(&format!("  GPU util:    {gpu_text}\n"));
    out.push_str(&format!("  Log errors:  {}\n", h.error_lines.len()));
}

/// Renders a [`CompareReport`] as readable text for a terminal.
pub fn render_text(report: &CompareReport) -> String {
    let mut out = String::new();
    let mode_tag = if report.sampling.mode == "sampled" {
        format!("sampled {:.1}s", report.sampling.seconds)
    } else {
        "instantaneous".into()
    };
    out.push_str(&format!(
        "Comparing {} vs {} [{mode_tag}]\n\n",
        report.left.display_name(),
        report.right.display_name(),
    ));

    render_side(&mut out, "Left ", &report.left);
    out.push('\n');
    render_side(&mut out, "Right", &report.right);
    out.push('\n');

    out.push_str("Differences (right - left):\n");
    let d = &report.differences;
    match &d.state_diff {
        Some(sd) => out.push_str(&format!(
            "  State:       {} -> {}\n",
            sd.left_state, sd.right_state
        )),
        None => out.push_str(&format!(
            "  State:       same ({})\n",
            report.left.health.state
        )),
    }
    out.push_str(&format!(
        "  FPS avg:     {}\n",
        fmt_delta(d.fps_avg_delta, d.fps_avg_delta_pct, "")
    ));
    out.push_str(&format!(
        "  FPS 1% low:  {}\n",
        fmt_delta(d.fps_1pct_low_delta, d.fps_1pct_low_delta_pct, "")
    ));
    out.push_str(&format!(
        "  VRAM:        {}\n",
        fmt_delta(d.vram_dedicated_delta_mb, d.vram_dedicated_delta_pct, "MB")
    ));
    if d.vram_dedicated_peak_delta_mb.is_some() {
        out.push_str(&format!(
            "  VRAM peak:   {}\n",
            fmt_delta(
                d.vram_dedicated_peak_delta_mb,
                d.vram_dedicated_peak_delta_pct,
                "MB"
            )
        ));
    }
    out.push_str(&format!(
        "  GPU util:    {}\n",
        match d.gpu_util_delta_pct {
            Some(delta) => format!("{} pp", fmt_signed(delta)),
            None => "unknown".into(),
        }
    ));

    if !d.log_errors.left_only.is_empty() {
        out.push_str(&format!(
            "  Errors only on left ({}):\n",
            d.log_errors.left_only.len()
        ));
        for line in &d.log_errors.left_only {
            out.push_str(&format!("    - {line}\n"));
        }
    }
    if !d.log_errors.right_only.is_empty() {
        out.push_str(&format!(
            "  Errors only on right ({}):\n",
            d.log_errors.right_only.len()
        ));
        for line in &d.log_errors.right_only {
            out.push_str(&format!("    - {line}\n"));
        }
    }
    if d.log_errors.left_only.is_empty() && d.log_errors.right_only.is_empty() {
        if d.log_errors.common.is_empty() {
            out.push_str("  Log errors:  none\n");
        } else {
            out.push_str(&format!(
                "  Log errors:  {} shared, none one-sided\n",
                d.log_errors.common.len()
            ));
        }
    }

    out.push_str("\nVisual:\n");
    match &report.visual {
        VisualReport::Compared {
            changed_pixels,
            compared_pixels,
            changed_ratio,
            changed_region,
            threshold,
            ..
        } => {
            out.push_str(&format!(
                "  Diff:        {:.2}% of pixels differ ({changed_pixels} / {compared_pixels}, threshold {threshold})\n",
                changed_ratio * 100.0
            ));
            if let Some(r) = changed_region {
                out.push_str(&format!(
                    "  Region:      x={}, y={}, {}x{}\n",
                    r.x, r.y, r.width, r.height
                ));
            }
        }
        VisualReport::SizeMismatch {
            left_size,
            right_size,
            ..
        } => {
            out.push_str(&format!(
                "  Sizes differ: {}x{} vs {}x{} (pixel comparison skipped)\n",
                left_size[0], left_size[1], right_size[0], right_size[1]
            ));
        }
        VisualReport::Skipped { reason } => {
            out.push_str(&format!("  Skipped ({reason})\n"));
        }
    }

    if let Some(img) = &report.image {
        let layout = img.panels.join(" | ");
        match &img.exported_path {
            Some(path) => out.push_str(&format!(
                "  Image:       {path} ({}x{}, {layout})\n",
                img.width, img.height
            )),
            None => out.push_str(&format!(
                "  Image:       {}x{} ({layout})\n",
                img.width, img.height
            )),
        }
        if let Some(skip) = &img.highlight_skipped {
            out.push_str(&format!("  Note:        {skip}\n"));
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health::HealthFrame;
    use crate::perf::{GpuUsage, PresentVsCapture};
    use crate::profile::LogSince;

    fn run_info(id: &str, label: Option<&str>, running: bool) -> RunInfo {
        RunInfo {
            run_id: id.into(),
            label: label.map(str::to_string),
            instance: label
                .and_then(|l| l.rsplit_once('@'))
                .map(|(_, i)| i.to_string()),
            exe: "game.exe".into(),
            args: Vec::new(),
            env: Default::default(),
            started_ms: 0,
            ended_ms: None,
            running,
            exit_code: (!running).then_some(0),
            processes: Vec::new(),
            output_captured: false,
            log_files: Vec::new(),
            warnings: Vec::new(),
            crash: None,
            hung: false,
            hung_windows: Vec::new(),
            covered_by: Vec::new(),
            own_input: Vec::new(),
            controller: None,
        }
    }

    struct HealthFixture<'a> {
        id: &'a str,
        label: Option<&'a str>,
        state: &'a str,
        fps: Option<f64>,
        low: Option<f64>,
        vram: Option<f64>,
        gpu_util: Option<f64>,
        stderr: Vec<&'a str>,
        log_lines: Vec<&'a str>,
    }

    fn health_fixture(f: HealthFixture<'_>) -> RunHealthReport {
        let crashed = f.state == "crashed";
        let hung = f.state == "hung";
        let alive = f.state == "running" || hung;
        RunHealthReport {
            run_id: f.id.into(),
            label: f.label.map(str::to_string),
            exe: "game.exe".into(),
            started_ms: 1000,
            uptime_ms: 5000,
            state: f.state.into(),
            alive,
            hung,
            crashed,
            exit_code: (!alive).then_some(1),
            crash: crashed.then(|| CrashReport {
                pid: 42,
                process_name: "game.exe".into(),
                thread_id: Some(7),
                exception_code: "0xC0000005".into(),
                exception_name: Some("EXCEPTION_ACCESS_VIOLATION".into()),
                exception_address: Some("0x00007FF000001234".into()),
                faulting_module: Some("mod_b.dll".into()),
                faulting_offset: Some("0x1234".into()),
                location: Some("mod_b.dll+0x1234".into()),
                access_violation: None,
                minidump_path: None,
                minidump_size_bytes: None,
                minidump_error: None,
                last_frame_path: None,
                summary: "EXCEPTION_ACCESS_VIOLATION at mod_b.dll+0x1234".into(),
                source: "debugger".into(),
                at_ms: 5000,
            }),
            hung_windows: Vec::new(),
            covered_by: Vec::new(),
            own_input: Vec::new(),
            controller: None,
            performance: PerfSnapshot {
                timing_source: if f.fps.is_some() {
                    "wgc_frame_timing".into()
                } else {
                    "none".into()
                },
                etw_note: None,
                sample_frames: if f.fps.is_some() { 120 } else { 0 },
                fps_avg: f.fps,
                fps_1pct_low: f.low,
                frametime_ms: None,
                stalls: None,
                gpu: GpuUsage {
                    vram_dedicated_mb: f.vram,
                    vram_shared_mb: f.vram.map(|v| v * 0.1),
                    gpu_util_pct: f.gpu_util,
                    pdh_note: f.vram.is_none().then(|| "PDH unavailable".into()),
                    adapter_vram_total_mb: Some(8192.0),
                    adapter_vram_free_mb: Some(4096.0),
                },
                present_vs_capture: PresentVsCapture {
                    diagnosis: "presenting".into(),
                    capture_active: true,
                    capture_hwnd: Some(100),
                    capture_error: None,
                    last_present_ago_ms: Some(16),
                    last_capture_frame_ago_ms: Some(16),
                    last_capture_read_ago_ms: Some(16),
                    last_input_ago_ms: None,
                    dwm_refresh_hz: Some(60.0),
                },
            },
            processes: Vec::new(),
            crash_monitor_pids: Vec::new(),
            last_lines: RunOutput {
                run_id: f.id.into(),
                output_captured: true,
                stdout: Vec::new(),
                stderr: f.stderr.into_iter().map(str::to_string).collect(),
                debug_output: Vec::new(),
                truncated: false,
                logs: if f.log_lines.is_empty() {
                    Vec::new()
                } else {
                    vec![LogSince {
                        path: "game.log".into(),
                        exists: true,
                        lines: f.log_lines.into_iter().map(str::to_string).collect(),
                        ..Default::default()
                    }]
                },
            },
            frame: HealthFrame {
                available: false,
                source: None,
                width: None,
                height: None,
                mime_type: None,
                saved_path: None,
            },
        }
    }

    fn solid(w: u32, h: u32, px: [u8; 4]) -> Image {
        Image {
            width: w,
            height: h,
            rgba: px.repeat((w * h) as usize),
        }
    }

    fn pixel_at(img: &Image, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * img.width + x) * 4) as usize;
        [
            img.rgba[i],
            img.rgba[i + 1],
            img.rgba[i + 2],
            img.rgba[i + 3],
        ]
    }

    fn set_pixel(img: &mut Image, x: u32, y: u32, px: [u8; 4]) {
        let i = ((y * img.width + x) * 4) as usize;
        img.rgba[i..i + 4].copy_from_slice(&px);
    }

    // --- Target selection tests ---

    #[test]
    fn selects_unnamed_against_named_instance() {
        let runs = vec![
            run_info("r1-1", Some("mygame"), true),
            run_info("r1-2", Some("mygame@b"), true),
        ];
        let (left, right) = select_pair(&runs, Some("mygame"), &["b".into()], &[]).unwrap();
        assert_eq!(left.run_id, "r1-1");
        assert_eq!(right.run_id, "r1-2");
    }

    #[test]
    fn selects_two_named_instances() {
        let runs = vec![
            run_info("r1-1", Some("mygame"), true),
            run_info("r1-2", Some("mygame@a"), true),
            run_info("r1-3", Some("mygame@b"), true),
        ];
        let (left, right) =
            select_pair(&runs, Some("mygame"), &["a".into(), "b".into()], &[]).unwrap();
        assert_eq!(left.run_id, "r1-2");
        assert_eq!(right.run_id, "r1-3");
    }

    #[test]
    fn selects_two_run_ids_with_or_without_profile() {
        let runs = vec![
            run_info("r1-1", Some("appA"), true),
            run_info("r1-2", None, true),
        ];
        let (left, right) = select_pair(&runs, None, &[], &["r1-1".into(), "r1-2".into()]).unwrap();
        assert_eq!(left.run_id, "r1-1");
        assert_eq!(right.run_id, "r1-2");
    }

    #[test]
    fn rejects_not_running_copy_and_lists_running_ones() {
        // Named instance `b` is not running; `mygame` and `mygame@a` are.
        let runs = vec![
            run_info("r1-1", Some("mygame"), true),
            run_info("r1-2", Some("mygame@a"), true),
            run_info("r1-3", Some("mygame@b"), false),
        ];
        let err = select_pair(&runs, Some("mygame"), &["b".into()], &[])
            .unwrap_err()
            .to_string();
        assert!(err.contains("instance 'b'"), "{err}");
        assert!(err.contains("mygame (r1-1)"), "{err}");
        assert!(err.contains("mygame@a (r1-2)"), "{err}");

        // Unnamed copy is not running when only `mygame@b` is running.
        let only_b = vec![
            run_info("r1-1", Some("mygame"), false),
            run_info("r1-2", Some("mygame@b"), true),
        ];
        let err = select_pair(&only_b, Some("mygame"), &["b".into()], &[])
            .unwrap_err()
            .to_string();
        assert!(err.contains("unnamed"), "{err}");
        assert!(err.contains("mygame@b (r1-2)"), "{err}");

        // One of two `--run` IDs is exited; lists the running one.
        let err = select_pair(&only_b, None, &[], &["r1-1".into(), "r1-2".into()])
            .unwrap_err()
            .to_string();
        assert!(err.contains("r1-1") && err.contains("not running"), "{err}");
        assert!(err.contains("mygame@b (r1-2)"), "{err}");

        // Unknown `--run` ID lists the running one.
        let err = select_pair(&only_b, None, &[], &["r9-9".into(), "r1-2".into()])
            .unwrap_err()
            .to_string();
        assert!(err.contains("r9-9") && err.contains("not running"), "{err}");
        assert!(err.contains("mygame@b (r1-2)"), "{err}");
    }

    #[test]
    fn rejects_three_copies_and_invalid_combinations() {
        let runs = vec![
            run_info("r1-1", Some("mygame@a"), true),
            run_info("r1-2", Some("mygame@b"), true),
            run_info("r1-3", Some("mygame@c"), true),
        ];
        let err = select_pair(
            &runs,
            Some("mygame"),
            &["a".into(), "b".into(), "c".into()],
            &[],
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("got 3"), "{err}");

        let err = select_pair(
            &runs,
            None,
            &[],
            &["r1-1".into(), "r1-2".into(), "r1-3".into()],
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("exactly two"), "{err}");

        // Only 1 run ID.
        assert!(select_pair(&runs, None, &[], &["r1-1".into()]).is_err());
        // Neither instances nor runs.
        assert!(select_pair(&runs, Some("mygame"), &[], &[]).is_err());
        // Instance without profile.
        assert!(select_pair(&runs, None, &["b".into()], &[]).is_err());
        // Both instances and runs.
        assert!(
            select_pair(
                &runs,
                Some("mygame"),
                &["a".into()],
                &["r1-1".into(), "r1-2".into()]
            )
            .is_err()
        );
        // Comparing a copy with itself.
        assert!(select_pair(&runs, Some("mygame"), &["a".into(), "a".into()], &[]).is_err());
        assert!(select_pair(&runs, None, &[], &["r1-1".into(), "r1-1".into()]).is_err());
    }

    // --- Side-by-side image composition tests ---

    #[test]
    fn composes_side_by_side_with_separator_for_matching_sizes() {
        let left = solid(6, 4, [10, 20, 30, 255]);
        let right = solid(6, 4, [200, 150, 100, 255]);
        let out = compose_side_by_side(&left, &right, None);
        assert_eq!(out.width, 6 + SEPARATOR_WIDTH + 6);
        assert_eq!(out.height, 4);
        assert_eq!(pixel_at(&out, 0, 0), [10, 20, 30, 255]);
        assert_eq!(pixel_at(&out, 5, 3), [10, 20, 30, 255]);
        for sx in 6..6 + SEPARATOR_WIDTH {
            assert_eq!(pixel_at(&out, sx, 0), SEPARATOR_COLOR);
            assert_eq!(pixel_at(&out, sx, 3), SEPARATOR_COLOR);
        }
        assert_eq!(pixel_at(&out, 6 + SEPARATOR_WIDTH, 0), [200, 150, 100, 255]);
        assert_eq!(
            pixel_at(&out, out.width - 1, out.height - 1),
            [200, 150, 100, 255]
        );
    }

    #[test]
    fn composes_side_by_side_with_different_heights_and_widths() {
        let left = solid(5, 3, [11, 22, 33, 255]);
        let right = solid(7, 6, [44, 55, 66, 255]);
        let out = compose_side_by_side(&left, &right, None);
        assert_eq!(out.width, 5 + SEPARATOR_WIDTH + 7);
        assert_eq!(out.height, 6);
        // Left image sits at y = 0..3; rows y = 3..6 below it are letterboxed.
        assert_eq!(pixel_at(&out, 2, 2), [11, 22, 33, 255]);
        assert_eq!(pixel_at(&out, 2, 3), LETTERBOX_COLOR);
        assert_eq!(pixel_at(&out, 4, 5), LETTERBOX_COLOR);
        // Separator spans the full height.
        for y in 0..6 {
            assert_eq!(pixel_at(&out, 5, y), SEPARATOR_COLOR);
            assert_eq!(pixel_at(&out, 5 + SEPARATOR_WIDTH - 1, y), SEPARATOR_COLOR);
        }
        // Right image fills its full 7x6 area.
        assert_eq!(pixel_at(&out, 5 + SEPARATOR_WIDTH, 0), [44, 55, 66, 255]);
        assert_eq!(pixel_at(&out, out.width - 1, 5), [44, 55, 66, 255]);
    }

    #[test]
    fn composes_three_panels_with_highlight_and_downscales_for_mcp() {
        let left = solid(8, 6, [50, 50, 50, 255]);
        let mut right = left.clone();
        set_pixel(&mut right, 3, 2, [250, 250, 250, 255]);
        let hl = imagediff::highlight(&left, &right, &DiffOptions::default());

        let out = compose_side_by_side(&left, &right, Some(&hl));
        assert_eq!(out.width, 8 + SEPARATOR_WIDTH + 8 + SEPARATOR_WIDTH + 8);
        assert_eq!(out.height, 6);
        // Both separators are present.
        assert_eq!(pixel_at(&out, 8, 1), SEPARATOR_COLOR);
        assert_eq!(pixel_at(&out, 8 + SEPARATOR_WIDTH + 8, 1), SEPARATOR_COLOR);
        // Changed pixel is red in the 3rd panel.
        let panel3_x = 8 + SEPARATOR_WIDTH + 8 + SEPARATOR_WIDTH;
        assert_eq!(pixel_at(&out, panel3_x + 3, 2), [255, 0, 0, 255]);

        // Downscaling reuses `encode_raw_image` to respect MCP max_width.
        let raw = RawImage {
            width: out.width,
            height: out.height,
            rgba: out.rgba,
            ..Default::default()
        };
        let (w, h, png) = encode_raw_image(&raw, Some(16), ImageFormat::Png, None).unwrap();
        assert_eq!(w, 16);
        assert!(h > 0 && h <= 6);
        let decoded = imagediff::decode_png(&png).unwrap();
        assert_eq!((decoded.width, decoded.height), (w, h));
    }

    // --- Visual comparison & size-mismatch tests ---

    #[test]
    fn compare_images_reports_diff_and_skips_on_size_mismatch() {
        let a = solid(10, 10, [100, 100, 100, 255]);
        let mut b = a.clone();
        set_pixel(&mut b, 2, 3, [200, 100, 100, 255]);
        set_pixel(&mut b, 4, 5, [105, 100, 100, 255]); // within threshold 8

        let opts = DiffOptions {
            threshold: 8,
            masks: Vec::new(),
        };
        match compare_images(&a, &b, &opts, 0.0).unwrap() {
            VisualReport::Compared {
                width,
                height,
                matches,
                changed_pixels,
                compared_pixels,
                changed_region,
                ..
            } => {
                assert_eq!((width, height), (10, 10));
                assert!(!matches);
                assert_eq!(changed_pixels, 1);
                assert_eq!(compared_pixels, 100);
                assert_eq!(
                    changed_region,
                    Some(Rect {
                        x: 2,
                        y: 3,
                        width: 1,
                        height: 1
                    })
                );
            }
            other => panic!("expected Compared, got {other:?}"),
        }

        // Different sizes skip pixel diff and report both sizes without scaling.
        let bigger = solid(20, 15, [100, 100, 100, 255]);
        match compare_images(&a, &bigger, &opts, 0.0).unwrap() {
            VisualReport::SizeMismatch {
                left_size,
                right_size,
                reason,
            } => {
                assert_eq!(left_size, [10, 10]);
                assert_eq!(right_size, [20, 15]);
                assert!(
                    reason.contains("10x10") && reason.contains("20x15"),
                    "{reason}"
                );
            }
            other => panic!("expected SizeMismatch, got {other:?}"),
        }
    }

    // --- Deltas with injected health values (including unknown values) ---

    #[test]
    fn computes_deltas_with_injected_health_and_handles_unknown_values() {
        let left_raw = health_fixture(HealthFixture {
            id: "r1-1",
            label: Some("mygame"),
            state: "running",
            fps: Some(60.0),
            low: Some(50.0),
            vram: Some(1000.0),
            gpu_util: Some(40.0),
            stderr: vec![],
            log_lines: vec![],
        });
        let right_raw = health_fixture(HealthFixture {
            id: "r1-2",
            label: Some("mygame@b"),
            state: "running",
            fps: Some(45.0),
            low: Some(40.0),
            vram: Some(1250.0),
            gpu_util: Some(55.0),
            stderr: vec![],
            log_lines: vec![],
        });
        let left = summarize_health(&left_raw, None);
        let right = summarize_health(&right_raw, None);
        assert!(left.unknown_metrics.is_empty());
        assert!(right.unknown_metrics.is_empty());

        let diff = compute_differences(&left, &right);
        assert_eq!(diff.fps_avg_delta, Some(-15.0));
        assert_eq!(diff.fps_avg_delta_pct, Some(-25.0));
        assert_eq!(diff.fps_1pct_low_delta, Some(-10.0));
        assert_eq!(diff.fps_1pct_low_delta_pct, Some(-20.0));
        assert_eq!(diff.vram_dedicated_delta_mb, Some(250.0));
        assert_eq!(diff.vram_dedicated_delta_pct, Some(25.0));
        assert_eq!(diff.gpu_util_delta_pct, Some(15.0));
        assert_eq!(diff.state_diff, None);

        // Unknown FPS/VRAM on one side yields None deltas and records unknown_metrics.
        let right_unknown_raw = health_fixture(HealthFixture {
            id: "r1-3",
            label: Some("mygame@c"),
            state: "crashed",
            fps: None,
            low: None,
            vram: None,
            gpu_util: None,
            stderr: vec![],
            log_lines: vec![],
        });
        let right_unknown = summarize_health(&right_unknown_raw, None);
        assert_eq!(right_unknown.timing_source, "unknown");
        assert!(
            right_unknown
                .unknown_metrics
                .contains(&"fps_avg".to_string())
        );
        assert!(
            right_unknown
                .unknown_metrics
                .contains(&"vram_dedicated_mb".to_string())
        );

        let diff_unknown = compute_differences(&left, &right_unknown);
        assert_eq!(diff_unknown.fps_avg_delta, None);
        assert_eq!(diff_unknown.fps_avg_delta_pct, None);
        assert_eq!(diff_unknown.fps_1pct_low_delta, None);
        assert_eq!(diff_unknown.vram_dedicated_delta_mb, None);
        assert_eq!(diff_unknown.gpu_util_delta_pct, None);
        let sd = diff_unknown.state_diff.expect("expected state diff");
        assert_eq!(sd.left_state, "running");
        assert_eq!(sd.right_state, "crashed");
        assert!(sd.right_crashed);
    }

    // --- One-sided error log lines tests ---

    #[test]
    fn finds_error_lines_on_one_side_only() {
        let mut left_raw = health_fixture(HealthFixture {
            id: "r1-1",
            label: Some("mygame"),
            state: "running",
            fps: Some(60.0),
            low: Some(55.0),
            vram: Some(500.0),
            gpu_util: Some(30.0),
            stderr: vec!["  ERROR: shared failure  ", "FATAL: left only crash"],
            log_lines: vec![
                "info: ok",
                "Assertion failed: left_check",
                "FATAL: left only crash",
            ],
        });
        left_raw.last_lines.debug_output = vec!["Debug: normal".into(), "Panic: debug left".into()];

        let right_raw = health_fixture(HealthFixture {
            id: "r1-2",
            label: Some("mygame@b"),
            state: "running",
            fps: Some(60.0),
            low: Some(55.0),
            vram: Some(500.0),
            gpu_util: Some(30.0),
            stderr: vec!["ERROR: shared failure"],
            log_lines: vec!["Unhandled Exception in mod_b", "info: done"],
        });

        let left = summarize_health(&left_raw, None);
        let right = summarize_health(&right_raw, None);
        let diff = compute_differences(&left, &right);

        assert_eq!(
            diff.log_errors.left_only,
            vec![
                "FATAL: left only crash",
                "Panic: debug left",
                "Assertion failed: left_check",
            ]
        );
        assert_eq!(
            diff.log_errors.right_only,
            vec!["Unhandled Exception in mod_b"]
        );
        assert_eq!(diff.log_errors.common, vec!["ERROR: shared failure"]);
    }

    // --- Text rendering test ---

    #[test]
    fn renders_readable_text_with_unknowns_and_size_mismatch() {
        let left_raw = health_fixture(HealthFixture {
            id: "r1-1",
            label: Some("mygame"),
            state: "running",
            fps: Some(60.0),
            low: Some(55.0),
            vram: Some(1024.0),
            gpu_util: Some(40.0),
            stderr: vec![],
            log_lines: vec![],
        });
        let right_raw = health_fixture(HealthFixture {
            id: "r1-2",
            label: Some("mygame@b"),
            state: "hung",
            fps: None,
            low: None,
            vram: None,
            gpu_util: None,
            stderr: vec!["ERROR: hung thread"],
            log_lines: vec![],
        });
        let left_h = summarize_health(&left_raw, None);
        let right_h = summarize_health(&right_raw, None);
        let report = CompareReport {
            sampling: SamplingInfo {
                mode: "instantaneous".into(),
                seconds: 0.0,
                note: None,
            },
            differences: compute_differences(&left_h, &right_h),
            left: SideReport {
                run_id: "r1-1".into(),
                label: Some("mygame".into()),
                window_size: Some([1280, 720]),
                health: left_h,
            },
            right: SideReport {
                run_id: "r1-2".into(),
                label: Some("mygame@b".into()),
                window_size: Some([1920, 1080]),
                health: right_h,
            },
            visual: VisualReport::SizeMismatch {
                left_size: [1280, 720],
                right_size: [1920, 1080],
                reason: "Window sizes differ".into(),
            },
            image: None,
        };
        let text = render_text(&report);
        assert!(text.contains("mygame (r1-1) vs mygame@b (r1-2)"), "{text}");
        assert!(text.contains("FPS:         unknown"), "{text}");
        assert!(text.contains("VRAM:        unknown"), "{text}");
        assert!(text.contains("FPS avg:     unknown"), "{text}");
        assert!(text.contains("running -> hung"), "{text}");
        assert!(text.contains("Errors only on right (1):"), "{text}");
        assert!(text.contains("ERROR: hung thread"), "{text}");
        assert!(text.contains("1280x720 vs 1920x1080"), "{text}");
    }
}
