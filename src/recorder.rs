//! `vink record` / `vink replay`: capture the requests sent to the agent and
//! play them back.
//!
//! While a recording is active, every request that changes the session
//! (launches, input, UI Automation actions, commands, kills, waits) is
//! appended to a JSONL file with its time offset, whether it came from the
//! CLI or an MCP client. Read-only requests (status, window lists,
//! screenshots) are left out. Replaying sends the same requests again with
//! the same pacing, so a manual session or an agent's run becomes a
//! repeatable script.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::agent::send_request;
use crate::protocol::{AgentRequest, AgentResponse};

#[derive(Debug, Serialize, Deserialize)]
struct ActiveRecording {
    path: PathBuf,
    started_ms: u64,
}

/// One recorded request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Recorded {
    /// Milliseconds since the recording started.
    pub t_ms: u64,
    pub port: u16,
    pub req: AgentRequest,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn state_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("vink").join("recording.json"))
}

fn active() -> Option<ActiveRecording> {
    let text = fs::read_to_string(state_path()?).ok()?;
    serde_json::from_str(&text).ok()
}

/// Requests worth replaying: the ones that change the session.
pub fn is_recordable(req: &AgentRequest) -> bool {
    !matches!(
        req,
        AgentRequest::Ping
            | AgentRequest::Status
            | AgentRequest::Windows { .. }
            | AgentRequest::ProcessStatus { .. }
            | AgentRequest::Screenshot { .. }
            | AgentRequest::Runs { .. }
            | AgentRequest::RunOutput { .. }
            | AgentRequest::UiTree { .. }
            | AgentRequest::ClipboardGet { .. }
            // The image travels as an attachment, which is not recorded.
            | AgentRequest::ClipboardSet { image: true, .. }
            // A person at a live view, not what this client did.
            | AgentRequest::LiveInput { .. }
            | AgentRequest::Receipt { .. }
            | AgentRequest::Subscribe(_)
            | AgentRequest::Unsubscribe { .. }
            | AgentRequest::Shutdown
    )
}

/// A point of an action's response, as `[x, y]`.
fn point(v: &serde_json::Value) -> Option<(i32, i32)> {
    let a = v.as_array()?;
    Some((a.first()?.as_i64()? as i32, a.get(1)?.as_i64()? as i32))
}

/// Where a recorded action on a frame points instead: window coordinates
/// when the request named a process (and the frame showed a window), screen
/// coordinates otherwise.
fn retarget(
    data: &serde_json::Value,
    screen: Vec<(i32, i32)>,
    process: &mut Option<String>,
    hwnd: &mut Option<isize>,
    run_id: &mut Option<String>,
    client_area: &mut bool,
) -> Vec<(i32, i32)> {
    let window: Vec<(i32, i32)> = data["window_points"]
        .as_array()
        .map(|a| a.iter().filter_map(point).collect())
        .unwrap_or_default();
    *hwnd = None;
    // A run id from the recorded session will not exist at replay time.
    *run_id = None;
    if process.is_some() && window.len() == screen.len() && !window.is_empty() {
        *client_area = data["client_area"].as_bool().unwrap_or(false);
        window
    } else {
        *process = None;
        *client_area = false;
        screen
    }
}

/// The request to record for one the agent answered with `data`. A frame id
/// does not exist when the recording is replayed, so actions on a frame are
/// stored with the coordinates the agent resolved.
fn replayable(req: &AgentRequest, data: &serde_json::Value) -> AgentRequest {
    use AgentRequest as R;
    let mut req = req.clone();
    let screen_xy = data["screen_x"]
        .as_i64()
        .zip(data["screen_y"].as_i64())
        .map(|(x, y)| (x as i32, y as i32));
    match &mut req {
        R::Key { frame_id, .. }
        | R::TypeText { frame_id, .. }
        | R::KeyDown { frame_id, .. }
        | R::MouseMoveRelative { frame_id, .. } => *frame_id = None,
        R::MouseMove {
            x,
            y,
            relative_to_process,
            relative_to_hwnd,
            run_id,
            client_area,
            frame_id,
        }
        | R::Click {
            x,
            y,
            relative_to_process,
            relative_to_hwnd,
            run_id,
            client_area,
            frame_id,
            ..
        } if frame_id.is_some() => {
            *frame_id = None;
            let screen = screen_xy.into_iter().collect();
            let p = retarget(
                data,
                screen,
                relative_to_process,
                relative_to_hwnd,
                run_id,
                client_area,
            );
            if let Some(&(px, py)) = p.first() {
                (*x, *y) = (px, py);
            }
        }
        R::Drag {
            x1,
            y1,
            x2,
            y2,
            relative_to_process,
            relative_to_hwnd,
            run_id,
            client_area,
            frame_id,
            ..
        } if frame_id.is_some() => {
            *frame_id = None;
            let screen = [&data["from"], &data["to"]]
                .into_iter()
                .filter_map(point)
                .collect();
            let p = retarget(
                data,
                screen,
                relative_to_process,
                relative_to_hwnd,
                run_id,
                client_area,
            );
            if let [(a, b), (c, d)] = p[..] {
                (*x1, *y1, *x2, *y2) = (a, b, c, d);
            }
        }
        R::Scroll {
            x,
            y,
            relative_to_process,
            relative_to_hwnd,
            run_id,
            client_area,
            frame_id,
            ..
        } if frame_id.is_some() => {
            *frame_id = None;
            let screen = point(&data["at"]).into_iter().collect();
            let p = retarget(
                data,
                screen,
                relative_to_process,
                relative_to_hwnd,
                run_id,
                client_area,
            );
            if let Some(&(px, py)) = p.first() {
                (*x, *y) = (Some(px), Some(py));
            }
        }
        _ => {}
    }
    req
}

/// Called for every request an agent carried out, with its response data.
/// Never fails the request.
pub fn record(port: u16, req: &AgentRequest, data: &serde_json::Value) {
    // A batch is recorded as the steps that succeeded.
    if let AgentRequest::Batch { steps, .. } = req {
        for (step, result) in steps
            .iter()
            .zip(data["steps"].as_array().into_iter().flatten())
        {
            if result["ok"].as_bool() == Some(true) {
                record(port, step, &result["data"]);
            }
        }
        return;
    }
    if !is_recordable(req) {
        return;
    }
    let Some(rec) = active() else {
        return;
    };
    let entry = Recorded {
        t_ms: now_ms().saturating_sub(rec.started_ms),
        port,
        req: replayable(req, data),
    };
    if let Ok(line) = serde_json::to_string(&entry)
        && let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&rec.path)
    {
        let _ = writeln!(f, "{line}");
    }
}

pub fn start(path: &Path, force: bool) -> Result<serde_json::Value> {
    let state = state_path().context("LOCALAPPDATA is not set")?;
    if let Some(current) = active() {
        bail!(
            "Already recording to {}. Run `vink record stop` first.",
            current.path.display()
        );
    }
    if path.exists() && !force {
        bail!("{} exists; pass --force to overwrite it", path.display());
    }
    let path = std::path::absolute(path)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&path, "")?;
    fs::create_dir_all(state.parent().unwrap())?;
    fs::write(
        &state,
        serde_json::to_string(&ActiveRecording {
            path: path.clone(),
            started_ms: now_ms(),
        })?,
    )?;
    Ok(serde_json::json!({ "recording": path.display().to_string() }))
}

pub fn stop() -> Result<serde_json::Value> {
    let Some(rec) = active() else {
        bail!("No recording is active");
    };
    if let Some(state) = state_path() {
        fs::remove_file(state)?;
    }
    let steps = load(&rec.path).map(|r| r.len()).unwrap_or(0);
    Ok(serde_json::json!({
        "recording": rec.path.display().to_string(),
        "requests": steps,
    }))
}

pub fn status() -> serde_json::Value {
    match active() {
        Some(rec) => serde_json::json!({
            "recording": true,
            "path": rec.path.display().to_string(),
            "elapsed_ms": now_ms().saturating_sub(rec.started_ms),
        }),
        None => serde_json::json!({ "recording": false }),
    }
}

pub fn load(path: &Path) -> Result<Vec<Recorded>> {
    let text =
        fs::read_to_string(path).with_context(|| format!("Could not read {}", path.display()))?;
    text.lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
        .map(|(i, l)| {
            serde_json::from_str(l).with_context(|| format!("{}:{}", path.display(), i + 1))
        })
        .collect()
}

pub struct ReplayOptions {
    /// 2.0 plays twice as fast; 0 sends requests back to back.
    pub speed: f64,
    /// Send to this agent instance instead of the recorded one.
    pub port: Option<u16>,
    pub keep_going: bool,
}

/// When each request should be sent, relative to the replay start.
pub fn schedule(recorded: &[Recorded], speed: f64) -> Vec<Duration> {
    recorded
        .iter()
        .map(|r| {
            if speed <= 0.0 {
                Duration::ZERO
            } else {
                Duration::from_secs_f64(r.t_ms as f64 / 1000.0 / speed)
            }
        })
        .collect()
}

pub fn replay(path: &Path, opts: &ReplayOptions) -> Result<serde_json::Value> {
    let recorded = load(path)?;
    let times = schedule(&recorded, opts.speed);
    let started = Instant::now();
    let mut results = Vec::new();
    let mut failed = 0;
    for (i, (rec, at)) in recorded.iter().zip(times).enumerate() {
        if let Some(wait) = at.checked_sub(started.elapsed()) {
            std::thread::sleep(wait);
        }
        let port = opts.port.unwrap_or(rec.port);
        let outcome = send_request(port, &rec.req);
        let (ok, detail) = match outcome {
            Ok(AgentResponse::Ok { data }) => (true, data),
            Ok(AgentResponse::Error { message, .. }) => (false, serde_json::json!(message)),
            Err(e) => (false, serde_json::json!(format!("{e:#}"))),
        };
        let op = serde_json::to_value(&rec.req)
            .ok()
            .and_then(|v| v["op"].as_str().map(String::from))
            .unwrap_or_default();
        results.push(serde_json::json!({ "step": i + 1, "op": op, "ok": ok, "result": detail }));
        if !ok {
            failed += 1;
            if !opts.keep_going {
                break;
            }
        }
    }
    Ok(serde_json::json!({
        "file": path.display().to_string(),
        "requests": recorded.len(),
        "sent": results.len(),
        "failed": failed,
        "steps": results,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(t_ms: u64) -> Recorded {
        Recorded {
            t_ms,
            port: 1,
            req: AgentRequest::Ping,
        }
    }

    #[test]
    fn only_session_changing_requests_are_recorded() {
        assert!(!is_recordable(&AgentRequest::Ping));
        assert!(!is_recordable(&AgentRequest::Windows {
            only_visible: true
        }));
        assert!(is_recordable(&AgentRequest::Kill {
            pid: Some(1),
            process_name: None,
            run_id: None
        }));
        assert!(is_recordable(&AgentRequest::TypeText {
            text: "x".into(),
            hold_ms: 1,
            delay_ms: 1,
            focus_process: None,
            run_id: None,
            frame_id: None,
        }));
    }

    #[test]
    fn actions_on_frames_are_recorded_with_resolved_coordinates() {
        let click = |process: Option<&str>| AgentRequest::Click {
            x: 10,
            y: 20,
            button: Default::default(),
            double: false,
            relative_to_process: process.map(str::to_string),
            relative_to_hwnd: Some(99),
            run_id: Some("r1-1".into()),
            client_area: false,
            hold_ms: 60,
            frame_id: Some("1-2".into()),
        };
        let data = serde_json::json!({
            "screen_x": 500, "screen_y": 400,
            "frame_id": "1-2", "client_area": true, "window_points": [[40, 30]]
        });
        match replayable(&click(Some("app.exe")), &data) {
            AgentRequest::Click {
                x,
                y,
                relative_to_process,
                relative_to_hwnd,
                client_area,
                frame_id,
                ..
            } => {
                assert_eq!((x, y), (40, 30));
                assert_eq!(relative_to_process.as_deref(), Some("app.exe"));
                assert_eq!(relative_to_hwnd, None);
                assert!(client_area);
                assert_eq!(frame_id, None);
            }
            other => panic!("{other:?}"),
        }
        // Without a process to be relative to, the screen point is kept.
        match replayable(&click(None), &data) {
            AgentRequest::Click {
                x, y, client_area, ..
            } => {
                assert_eq!((x, y), (500, 400));
                assert!(!client_area);
            }
            other => panic!("{other:?}"),
        }
        let drag = AgentRequest::Drag {
            x1: 0,
            y1: 0,
            x2: 1,
            y2: 1,
            button: Default::default(),
            steps: 2,
            duration_ms: 3,
            relative_to_process: None,
            relative_to_hwnd: None,
            run_id: None,
            client_area: false,
            frame_id: Some("1-2".into()),
        };
        let data = serde_json::json!({ "from": [5, 6], "to": [7, 8], "frame_id": "1-2" });
        match replayable(&drag, &data) {
            AgentRequest::Drag {
                x1,
                y1,
                x2,
                y2,
                frame_id,
                ..
            } => {
                assert_eq!((x1, y1, x2, y2), (5, 6, 7, 8));
                assert_eq!(frame_id, None);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn schedule_scales_with_speed() {
        let r = [rec(0), rec(1000), rec(3000)];
        assert_eq!(schedule(&r, 2.0), [0, 500, 1500].map(Duration::from_millis));
        assert_eq!(schedule(&r, 0.0), [Duration::ZERO; 3]);
    }

    #[test]
    fn recordings_round_trip_as_jsonl() {
        let dir = std::env::temp_dir().join(format!("vink-rec-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.jsonl");
        let entries = [
            Recorded {
                t_ms: 5,
                port: 47291,
                req: AgentRequest::Key {
                    keys: vec!["Return".into()],
                    hold_ms: 80,
                    delay_ms: 80,
                    focus_process: Some("a.exe".into()),
                    run_id: None,
                    frame_id: None,
                },
            },
            rec(9),
        ];
        let text: String = entries
            .iter()
            .map(|e| serde_json::to_string(e).unwrap() + "\n")
            .collect();
        fs::write(&path, text + "\n").unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].t_ms, 5);
        assert!(matches!(loaded[0].req, AgentRequest::Key { .. }));
        let _ = fs::remove_dir_all(dir);
    }
}
