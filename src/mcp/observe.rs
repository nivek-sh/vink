//! Change-focused screenshots for MCP clients.
//!
//! A full screenshot after every click costs an agent many image tokens.
//! The MCP server keeps the last frame of each target, so it can return only
//! the region that changed (`diff: true` on vink_screenshot), or capture
//! before and after an input action and return what the action changed
//! (`observe: true` on click, key, type, scroll, drag and mouse_move),
//! together with new lines in the profile's log files.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::base64_encode;
use crate::agent::send_request;
use crate::imagediff::{self, DiffOptions, Image};
use crate::ops::ResolvedTarget;
use crate::profile::{Profile, read_profile_logs};
use crate::protocol::{AgentRequest, AgentResponse, CaptureMethod};

/// Pixels of context kept around a changed region.
const REGION_PADDING: u32 = 24;
/// Per-channel tolerance when looking for changes.
const CHANGE_THRESHOLD: u8 = 12;
/// At most this many new log lines per file are returned.
const MAX_NEW_LOG_LINES: usize = 50;

static LAST_FRAMES: Mutex<Option<HashMap<String, Image>>> = Mutex::new(None);

/// Everything needed to capture one target again.
#[derive(Debug, Clone)]
pub struct Shot {
    pub port: u16,
    pub hwnd: Option<isize>,
    pub process: Option<String>,
    pub title: Option<String>,
    pub client_area: bool,
    pub max_width: Option<u32>,
    pub method: CaptureMethod,
}

impl Shot {
    pub fn new(t: &ResolvedTarget, max_width: Option<u32>, method: CaptureMethod) -> Self {
        Self {
            port: t.port,
            hwnd: t.hwnd,
            process: t.process.clone(),
            title: t.title.clone(),
            client_area: t.client_area,
            max_width: max_width
                .or_else(|| t.profile.as_ref().and_then(|p| p.capture.max_width))
                .or(Some(1024)),
            method,
        }
    }

    /// Frames of the same target are compared with each other.
    fn key(&self) -> String {
        format!(
            "{}|{:?}|{:?}|{:?}|{}|{:?}",
            self.port, self.hwnd, self.process, self.title, self.client_area, self.max_width
        )
    }
}

pub fn default_frame_path() -> String {
    let dir = std::env::temp_dir().join("vink").join("mcp_frames");
    let _ = std::fs::create_dir_all(&dir);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    dir.join(format!("frame_{ts}.png"))
        .to_string_lossy()
        .into_owned()
}

pub struct Frame {
    pub path: String,
    pub meta: Value,
    pub image: Image,
}

pub fn capture(shot: &Shot, out_path: Option<String>) -> Result<Frame> {
    let path = out_path.unwrap_or_else(default_frame_path);
    let meta = match send_request(
        shot.port,
        &AgentRequest::Screenshot {
            out_path: path.clone(),
            hwnd: shot.hwnd,
            process_name: shot.process.clone(),
            title_contains: shot.title.clone(),
            client_area: shot.client_area,
            max_width: shot.max_width,
            method: shot.method,
        },
    )? {
        AgentResponse::Ok { data } => data,
        AgentResponse::Error { message } => anyhow::bail!("Agent error: {message}"),
    };
    let image = imagediff::load_png(std::path::Path::new(&path))
        .with_context(|| format!("Failed reading captured screenshot at {path}"))?;
    Ok(Frame { path, meta, image })
}

/// Stores `frame` as the target's latest frame and returns the previous one.
fn remember(shot: &Shot, image: &Image) -> Option<Image> {
    let mut guard = LAST_FRAMES.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .get_or_insert_with(HashMap::new)
        .insert(shot.key(), image.clone())
}

fn image_content(img: &Image) -> Result<Value> {
    Ok(json!({
        "type": "image",
        "data": base64_encode(&imagediff::encode_png(img)?),
        "mimeType": "image/png",
    }))
}

fn text_content(v: &Value) -> Value {
    json!({
        "type": "text",
        "text": serde_json::to_string_pretty(v).unwrap_or_default(),
    })
}

/// What changed between two frames: the changed region as an image (or
/// nothing when the frames match) plus a description.
fn change_contents(before: Option<&Image>, after: &Image) -> Result<(Option<Value>, Value)> {
    let Some(before) = before.filter(|b| (b.width, b.height) == (after.width, after.height)) else {
        return Ok((
            Some(image_content(after)?),
            json!({ "change": "full_frame", "reason": "no earlier frame of this size to compare with" }),
        ));
    };
    let d = imagediff::diff(
        before,
        after,
        &DiffOptions {
            threshold: CHANGE_THRESHOLD,
            masks: Vec::new(),
        },
    )?;
    let Some(region) = d.changed_region else {
        return Ok((None, json!({ "change": "none" })));
    };
    let padded = imagediff::pad(region, REGION_PADDING, after.width, after.height);
    Ok((
        Some(image_content(&imagediff::crop(after, padded)?)?),
        json!({
            "change": "region",
            "changed_ratio": d.changed_ratio,
            "changed_region": region,
            "image_region": padded,
            "frame_size": [after.width, after.height],
        }),
    ))
}

/// vink_screenshot: the full frame, or with `diff` only what changed since
/// the last screenshot of the same target.
pub fn screenshot(shot: &Shot, out_path: Option<String>, diff: bool) -> Result<Value> {
    let frame = capture(shot, out_path)?;
    let previous = remember(shot, &frame.image);
    let mut content = Vec::new();
    let mut info = json!({ "capture": frame.meta, "path": frame.path });
    if diff {
        let (image, change) = change_contents(previous.as_ref(), &frame.image)?;
        content.extend(image);
        info["diff"] = change;
    } else {
        content.push(image_content(&frame.image)?);
    }
    content.push(text_content(&info));
    Ok(json!({ "content": content, "isError": false }))
}

fn log_lengths(profile: &Profile) -> Vec<(String, usize)> {
    read_profile_logs(profile, 0, None)
        .into_iter()
        .map(|l| (l.path, l.total_lines))
        .collect()
}

fn new_log_lines(profile: &Profile, before: &[(String, usize)]) -> Value {
    let mut out = serde_json::Map::new();
    for log in read_profile_logs(profile, MAX_NEW_LOG_LINES, None) {
        let old = before
            .iter()
            .find(|(p, _)| *p == log.path)
            .map(|(_, n)| *n)
            .unwrap_or(0);
        // A shorter file was rotated or truncated: all of its lines are new.
        let added = if log.total_lines >= old {
            log.total_lines - old
        } else {
            log.total_lines
        };
        if added > 0 {
            let keep = added.min(log.lines.len());
            out.insert(log.path, json!(log.lines[log.lines.len() - keep..]));
        }
    }
    Value::Object(out)
}

/// Runs an input action between two captures of its target and returns the
/// action result, what changed on screen and new log lines.
pub fn observed(
    shot: &Shot,
    profile: Option<&Profile>,
    settle: Duration,
    action: impl FnOnce() -> Result<Value>,
) -> Result<Value> {
    let before = capture(shot, None)?;
    let logs_before = profile.map(log_lengths);
    let result = action()?;
    std::thread::sleep(settle);
    let after = capture(shot, None)?;
    remember(shot, &after.image);

    let (image, change) = change_contents(Some(&before.image), &after.image)?;
    let mut info = json!({
        "result": result,
        "observed": change,
        "frame_path": after.path,
    });
    if let (Some(p), Some(lb)) = (profile, logs_before.as_deref()) {
        info["new_log_lines"] = new_log_lines(p, lb);
    }
    let mut content: Vec<Value> = image.into_iter().collect();
    content.push(text_content(&info));
    Ok(json!({ "content": content, "isError": false }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn img(w: u32, h: u32, v: u8) -> Image {
        Image {
            width: w,
            height: h,
            rgba: [v, v, v, 255].repeat((w * h) as usize),
        }
    }

    #[test]
    fn unchanged_frames_return_no_image() {
        let a = img(64, 48, 10);
        let (image, info) = change_contents(Some(&a), &a.clone()).unwrap();
        assert!(image.is_none());
        assert_eq!(info["change"], "none");
    }

    #[test]
    fn changed_frames_return_the_padded_region() {
        let a = img(200, 100, 10);
        let mut b = a.clone();
        let i = ((50 * 200 + 100) * 4) as usize;
        b.rgba[i..i + 4].copy_from_slice(&[250, 250, 250, 255]);
        let (image, info) = change_contents(Some(&a), &b).unwrap();
        assert!(image.is_some());
        assert_eq!(info["change"], "region");
        assert_eq!(info["changed_region"]["x"], 100);
        assert_eq!(info["image_region"]["width"], 49);
    }

    #[test]
    fn first_or_resized_frame_is_returned_whole() {
        let (image, info) = change_contents(None, &img(8, 8, 0)).unwrap();
        assert!(image.is_some());
        assert_eq!(info["change"], "full_frame");
        let (_, info) = change_contents(Some(&img(4, 4, 0)), &img(8, 8, 0)).unwrap();
        assert_eq!(info["change"], "full_frame");
    }

    #[test]
    fn frames_are_kept_per_target() {
        let shot = Shot {
            port: 1,
            hwnd: None,
            process: Some("observe-test.exe".into()),
            title: None,
            client_area: false,
            max_width: Some(10),
            method: CaptureMethod::Auto,
        };
        assert!(remember(&shot, &img(2, 2, 1)).is_none());
        assert_eq!(remember(&shot, &img(2, 2, 2)), Some(img(2, 2, 1)));
        let other = Shot {
            process: Some("other.exe".into()),
            ..shot.clone()
        };
        assert!(remember(&other, &img(2, 2, 3)).is_none());
    }
}
