//! Per-run health oracle (`vink health` / `vink_health`, E5.4).
//!
//! Combines liveness, hang detection (`IsHungAppWindow`), crash forensics
//! (minidump, `<module>+0x<offset>`), performance telemetry (FPS, 1% low,
//! frametime percentiles, GPU/VRAM, present-vs-capture correlation), recent
//! output lines (stdout/stderr/`OutputDebugString`/log files), and the last
//! frame (pre-crash frame if crashed, otherwise live window frame) in one call.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capture::{CaptureRequest, RawImage, capture_frame, encode_raw_image};
use crate::protocol::{AgentRequest, AgentResponse, CaptureMethod, ImageFormat};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct HealthFrame {
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RunHealthReport {
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub exe: String,
    pub started_ms: u64,
    pub uptime_ms: u64,
    /// `"running"`, `"hung"`, `"crashed"`, or `"exited"`.
    pub state: String,
    pub alive: bool,
    pub hung: bool,
    pub crashed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crash: Option<crate::crash::CrashReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hung_windows: Vec<crate::crash::HungWindow>,
    /// Windows of processes outside every run that are on top of the app.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub covered_by: Vec<crate::cover::CoveringWindow>,
    /// Processes with their own keyboard and mouse, and how they read them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub own_input: Vec<crate::app_input::OwnInput>,
    /// Who controls it while it runs: the agent, or a person at a live view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controller: Option<crate::turns::Controller>,
    pub performance: crate::perf::PerfSnapshot,
    pub processes: Vec<crate::runs::RunProcess>,
    /// Processes of the run the crash monitor is debugging (empty when it is
    /// off, or the process could not be debugged).
    pub crash_monitor_pids: Vec<u32>,
    pub last_lines: crate::runs::RunOutput,
    pub frame: HealthFrame,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub(crate) fn classify_state(alive: bool, hung: bool, crashed: bool) -> &'static str {
    if crashed {
        "crashed"
    } else if hung {
        "hung"
    } else if alive {
        "running"
    } else {
        "exited"
    }
}

/// Agent-side handler for `AgentRequest::RunHealth`.
pub fn build(
    run_id: Option<&str>,
    label: Option<&str>,
    tail_lines: usize,
    include_frame: bool,
    max_width: Option<u32>,
    format: ImageFormat,
) -> Result<(RunHealthReport, Vec<u8>)> {
    let resolved_id = match run_id {
        Some(id) => id.to_string(),
        None => match crate::runs::newest_run_id(label) {
            Some(id) => id,
            None => match label {
                Some(l) => bail!("No run with label '{l}' is known to this agent"),
                None => bail!("No runs are known to this agent"),
            },
        },
    };
    let info = crate::runs::info(&resolved_id)?;
    let pids = crate::runs::pids_of(&resolved_id);
    let performance = crate::perf::snapshot_for_run(
        &resolved_id,
        &pids,
        info.running,
        info.hung,
        Some(Duration::from_secs(10)),
    );
    let last_lines = crate::runs::output_best_effort(&resolved_id, tail_lines)?;
    let crashed = info.crash.is_some();
    let state = classify_state(info.running, info.hung, crashed).to_string();
    let uptime_ms = now_ms().saturating_sub(info.started_ms);

    let (frame, attachment) = resolve_frame(
        &resolved_id,
        &pids,
        info.running,
        info.crash.as_ref().and_then(|c| c.last_frame_path.clone()),
        include_frame,
        max_width,
        format,
    );

    let report = RunHealthReport {
        run_id: info.run_id,
        label: info.label,
        exe: info.exe,
        started_ms: info.started_ms,
        uptime_ms,
        state,
        alive: info.running,
        hung: info.hung,
        crashed,
        exit_code: info.exit_code,
        crash: info.crash,
        hung_windows: info.hung_windows,
        covered_by: info.covered_by,
        own_input: info.own_input,
        controller: info.controller,
        performance,
        processes: info.processes,
        crash_monitor_pids: crate::crash::watched_of(&pids),
        last_lines,
        frame,
    };
    Ok((report, attachment))
}

fn resolve_frame(
    run_id: &str,
    pids: &[u32],
    alive: bool,
    crash_frame_path: Option<String>,
    include_frame: bool,
    max_width: Option<u32>,
    format: ImageFormat,
) -> (HealthFrame, Vec<u8>) {
    // 1. Pre-crash frame retained in memory.
    if let Some(stored) = crate::runs::last_frame(run_id) {
        if !include_frame {
            return (
                HealthFrame {
                    available: true,
                    source: Some("last_frame_before_crash".into()),
                    width: Some(stored.width),
                    height: Some(stored.height),
                    mime_type: Some("image/png".into()),
                    saved_path: stored.saved_path.or(crash_frame_path),
                },
                Vec::new(),
            );
        }
        let needs_reencode =
            format != ImageFormat::Png || max_width.is_some_and(|mw| mw > 0 && stored.width > mw);
        let (w, h, bytes) = if needs_reencode {
            let raw = RawImage {
                width: stored.width,
                height: stored.height,
                rgba: stored.rgba,
                ..Default::default()
            };
            match encode_raw_image(&raw, max_width, format, None) {
                Ok(v) => v,
                Err(_) => (stored.width, stored.height, stored.png),
            }
        } else {
            (stored.width, stored.height, stored.png)
        };
        return (
            HealthFrame {
                available: true,
                source: Some("last_frame_before_crash".into()),
                width: Some(w),
                height: Some(h),
                mime_type: Some(format.mime().into()),
                saved_path: stored.saved_path.or(crash_frame_path),
            },
            bytes,
        );
    }

    // 2. Live window frame (prefer cached WGC frame, fall back to full capture).
    if alive {
        if let Some(raw) = crate::wgc::snapshot_last_frame_for_pids(pids) {
            if !include_frame {
                return (
                    HealthFrame {
                        available: true,
                        source: Some("live".into()),
                        width: Some(raw.width),
                        height: Some(raw.height),
                        mime_type: Some(format.mime().into()),
                        saved_path: None,
                    },
                    Vec::new(),
                );
            }
            if let Ok((w, h, bytes)) = encode_raw_image(&raw, max_width, format, None) {
                return (
                    HealthFrame {
                        available: true,
                        source: Some("live".into()),
                        width: Some(w),
                        height: Some(h),
                        mime_type: Some(format.mime().into()),
                        saved_path: None,
                    },
                    bytes,
                );
            }
        }
        if include_frame
            && let Some(win) = crate::process::list_windows(false)
                .into_iter()
                .filter(|w| w.visible && w.width > 0 && w.height > 0 && pids.contains(&w.pid))
                .max_by_key(|w| w.width * w.height)
            && let Ok((res, bytes)) = capture_frame(&CaptureRequest {
                hwnd: Some(win.hwnd),
                client_area: false,
                max_width,
                method: CaptureMethod::Auto,
                format,
                quality: None,
                since_frame: None,
                transient: false,
            })
        {
            return (
                HealthFrame {
                    available: true,
                    source: Some("live".into()),
                    width: Some(res.width),
                    height: Some(res.height),
                    mime_type: Some(format.mime().into()),
                    saved_path: None,
                },
                bytes,
            );
        }
    }

    (
        HealthFrame {
            available: crash_frame_path.is_some(),
            source: crash_frame_path
                .as_ref()
                .map(|_| "last_frame_before_crash".into()),
            width: None,
            height: None,
            mime_type: None,
            saved_path: crash_frame_path,
        },
        Vec::new(),
    )
}

/// Client-side helper shared by `vink health` (CLI) and `vink_health` (MCP).
pub fn query(
    default_port: u16,
    profile: Option<&str>,
    run_id: Option<&str>,
    tail_lines: usize,
    include_frame: bool,
    max_width: Option<u32>,
    format: ImageFormat,
) -> Result<(Value, Vec<u8>)> {
    let (port, label) = match profile {
        Some(spec) => {
            let (_, prof) = crate::profile::load_profile(spec)?;
            (prof.effective_port(default_port), Some(prof.app.name))
        }
        None => (default_port, None),
    };
    crate::client::require(port, "oracles")?;
    let req = AgentRequest::RunHealth {
        run_id: run_id.map(str::to_string),
        label,
        tail_lines,
        include_frame,
        max_width,
        format,
    };
    let reply = crate::client::request(port, &req, Duration::from_secs(3))?;
    match reply.resp {
        AgentResponse::Ok { data } => Ok((data, reply.attachment)),
        AgentResponse::Error { message, .. } => bail!("Agent error: {message}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_run_health_states_in_priority_order() {
        assert_eq!(classify_state(false, false, true), "crashed");
        assert_eq!(classify_state(true, true, true), "crashed");
        assert_eq!(classify_state(true, true, false), "hung");
        assert_eq!(classify_state(true, false, false), "running");
        assert_eq!(classify_state(false, false, false), "exited");
    }
}
