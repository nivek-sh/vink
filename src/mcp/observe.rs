//! Change-focused screenshots for MCP clients.
//!
//! A full screenshot after every click costs an agent many image tokens.
//! The MCP server keeps the last frame of each target, so it can return only
//! the region that changed (`diff: true` on vink_screenshot), or capture
//! before and after an input action and return what the action changed
//! (`observe: true` on click, key, type, scroll, drag and mouse_move),
//! together with new lines in the profile's log files.
//!
//! Each remembered frame keeps the agent's frame id, so the next capture
//! asks for `since_frame`: when the target drew nothing since, the agent
//! answers without an image and nothing is captured, encoded or compared.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Result;
use serde_json::{Value, json};

use anyhow::Context;

use super::base64_encode;
use crate::failure::{Details, Failure};
pub use crate::frames::Shot;
use crate::frames::{self, Frame};
use crate::imagediff::{self, DiffOptions, Image};
use crate::protocol::ImageFormat;

use std::path::Path;

use crate::profile::{Profile, lines_since};

/// Pixels of context kept around a changed region.
const REGION_PADDING: u32 = 24;
/// Per-channel tolerance when looking for changes.
const CHANGE_THRESHOLD: u8 = 12;
/// At most this many new log lines per file are returned.
const MAX_NEW_LOG_LINES: usize = 50;

/// The last frame of a target: its pixels and the agent's id for it.
#[derive(Debug, Clone, PartialEq)]
struct Remembered {
    image: Image,
    frame_id: Option<String>,
}

static LAST_FRAMES: Mutex<Option<HashMap<String, Remembered>>> = Mutex::new(None);

fn frames_map() -> std::sync::MutexGuard<'static, Option<HashMap<String, Remembered>>> {
    LAST_FRAMES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Stores `image` as the target's latest frame and returns the previous one.
fn remember(shot: &Shot, image: &Image, frame_id: Option<String>) -> Option<Remembered> {
    frames_map().get_or_insert_with(HashMap::new).insert(
        shot.key(),
        Remembered {
            image: image.clone(),
            frame_id,
        },
    )
}

fn last(shot: &Shot) -> Option<Remembered> {
    frames_map().as_ref()?.get(&shot.key()).cloned()
}

fn forget(shot: &Shot) {
    if let Some(map) = frames_map().as_mut() {
        map.remove(&shot.key());
    }
}

/// A new frame of `shot`, or `None` when it still shows `since`.
fn capture_unless_unchanged(shot: &Shot, since: Option<&Remembered>) -> Result<Option<Frame>> {
    frames::capture_since(shot, since.and_then(|r| r.frame_id.as_deref()))
}

fn image_content(img: &Image) -> Result<Value> {
    Ok(encoded_content(
        &imagediff::encode_png(img)?,
        ImageFormat::Png,
    ))
}

pub fn encoded_content(bytes: &[u8], format: ImageFormat) -> Value {
    json!({
        "type": "image",
        "data": base64_encode(bytes),
        "mimeType": format.mime(),
    })
}

/// What a tool answers: everything it says in one text, and its images.
#[derive(Debug)]
pub struct Reply {
    pub data: Value,
    pub images: Vec<Value>,
    /// Without indentation: every token of it counts.
    pub compact: bool,
    /// The caller did not get what it asked for, though `data` says how far
    /// it came.
    pub is_error: bool,
    pub details: Option<Details>,
}

/// Where a result has the [`Details`] of its error.
const META_ERROR: &str = "vink/error";

/// The result of a tool that failed: why, for a person or a model to read,
/// and the details for a program.
pub fn error_result(e: &anyhow::Error) -> Value {
    let mut result = json!({
        "content": [{ "type": "text", "text": format!("{e:#}") }],
        "isError": true,
    });
    add_details(&mut result, Failure::details(e));
    result
}

fn add_details(result: &mut Value, details: Option<&Details>) {
    if let Some(details) = details {
        result["_meta"] = json!({ META_ERROR: details });
    }
}

impl Reply {
    pub fn new(data: Value, images: Vec<Value>) -> Self {
        Self {
            data,
            images,
            compact: false,
            is_error: false,
            details: None,
        }
    }

    pub fn into_result(self) -> Value {
        let text = if self.compact {
            self.data.to_string()
        } else {
            serde_json::to_string_pretty(&self.data).unwrap_or_else(|_| self.data.to_string())
        };
        let mut content = vec![json!({ "type": "text", "text": text })];
        content.extend(self.images);
        let mut result = json!({ "content": content, "isError": self.is_error });
        add_details(&mut result, self.details.as_ref());
        result
    }

    /// Adds what `shot` shows now: its image, and under `screenshot` what is
    /// known of it or why there is none. The rest stays either way.
    pub fn add_screenshot(&mut self, shot: &Shot, format: ImageFormat) {
        self.data["screenshot"] = match screenshot(shot, None, false, format, None) {
            Ok(taken) => {
                self.images.extend(taken.images);
                taken.data
            }
            Err(e) => json!({ "error": format!("{e:#}") }),
        };
    }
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

/// How the image maps to the window, so an agent can click what it sees.
fn coordinates_hint(scale: &crate::frames::FrameScale) -> Value {
    let round = |v: f64| (v * 10_000.0).round() / 10_000.0;
    let mut v = json!({
        "image_size": [scale.image_width, scale.image_height],
        "window_size": [scale.window_width, scale.window_height],
        "scale": [round(scale.x()), round(scale.y())],
    });
    if scale.is_scaled() {
        v["hint"] = json!(
            "This image is downscaled. To click a point you see in it, pass coord_space: \"image\" with the same target, or multiply x and y by scale to get window coordinates."
        );
    }
    v
}

fn capture_info(meta: Value, path: Option<String>) -> Value {
    let mut info = json!({ "capture": meta });
    if let Some(path) = path {
        info["path"] = json!(path);
    }
    if let Some(scale) = crate::frames::FrameScale::from_meta(&info["capture"]) {
        info["coordinates"] = coordinates_hint(&scale);
    }
    info
}

/// vink_screenshot: the full frame, or with `diff` only what changed since
/// the last screenshot of the same target.
pub fn screenshot(
    shot: &Shot,
    out_path: Option<String>,
    diff: bool,
    format: ImageFormat,
    quality: Option<u8>,
) -> Result<Reply> {
    if diff {
        let previous = last(shot);
        let since = previous.as_ref().and_then(|r| r.frame_id.as_deref());
        let captured = frames::request(shot, out_path, ImageFormat::Png, None, since)?;
        let path = captured.bytes.is_some().then(|| captured.path.clone());
        let meta = captured.meta.clone();
        let mut info = capture_info(meta, path);
        let mut images = Vec::new();
        match Frame::decode(captured)? {
            // The agent saw no new frame: nothing to capture or compare.
            None => info["diff"] = json!({ "change": "none" }),
            Some(frame) => {
                remember(shot, &frame.image, frame.frame_id.clone());
                let before = previous.map(|r| r.image);
                let (image, change) = change_contents(before.as_ref(), &frame.image)?;
                images.extend(image);
                info["diff"] = change;
            }
        }
        return Ok(Reply::new(info, images));
    }

    let captured = frames::request(shot, out_path, format, quality, None)?;
    let bytes = captured.bytes.context("The agent sent no image")?;
    match format {
        ImageFormat::Png => {
            let image = imagediff::decode_png(&bytes)?;
            remember(shot, &image, frames::frame_id(&captured.meta));
        }
        // Diffs compare lossless frames; the next one starts over.
        ImageFormat::Jpeg => forget(shot),
    }
    Ok(Reply::new(
        capture_info(captured.meta, Some(captured.path)),
        vec![encoded_content(&bytes, format)],
    ))
}

/// Bytes of new log output read per file at most.
const MAX_NEW_LOG_BYTES: u64 = 1024 * 1024;

/// Current length in bytes of each log file (0 when missing).
fn log_lengths(profile: &Profile) -> Vec<(String, u64)> {
    profile
        .logs
        .files
        .iter()
        .map(|p| {
            (
                p.clone(),
                std::fs::metadata(p).map(|m| m.len()).unwrap_or(0),
            )
        })
        .collect()
}

/// Lines written to each log file since `before`; a file that shrank was
/// rotated or truncated, so all of it is new. Only the new bytes are read.
fn new_log_lines(profile: &Profile, before: &[(String, u64)]) -> Value {
    let mut out = serde_json::Map::new();
    for path in &profile.logs.files {
        let old = before
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, n)| *n)
            .unwrap_or(0);
        if let Ok((lines, _)) =
            lines_since(Path::new(path), old, MAX_NEW_LOG_LINES, MAX_NEW_LOG_BYTES)
            && !lines.is_empty()
        {
            out.insert(path.clone(), json!(lines));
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
) -> Result<Reply> {
    // The last remembered frame serves as "before" when the target has not
    // drawn anything since.
    let previous = last(shot);
    let before = match capture_unless_unchanged(shot, previous.as_ref())? {
        Some(frame) => Remembered {
            image: frame.image,
            frame_id: frame.frame_id,
        },
        None => previous.context("The agent reported no change but no frame is remembered")?,
    };
    let logs_before = profile.map(log_lengths);
    let result = action()?;
    std::thread::sleep(settle);
    let (image, change, frame_path) = match capture_unless_unchanged(shot, Some(&before))? {
        Some(after) => {
            remember(shot, &after.image, after.frame_id.clone());
            let (image, change) = change_contents(Some(&before.image), &after.image)?;
            (image, change, Some(after.path))
        }
        None => {
            remember(shot, &before.image, before.frame_id.clone());
            (None, json!({ "change": "none" }), None)
        }
    };
    let mut info = json!({
        "result": result,
        "observed": change,
    });
    if let Some(path) = frame_path {
        info["frame_path"] = json!(path);
    }
    if let (Some(p), Some(lb)) = (profile, logs_before.as_deref()) {
        info["new_log_lines"] = new_log_lines(p, lb);
    }
    Ok(Reply::new(info, image.into_iter().collect()))
}

/// When `vink_observe` attaches an image.
#[derive(serde::Deserialize, Default, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum ImagePolicy {
    /// Only when the structure does not describe the window well (a game,
    /// a canvas): the changed region, or the whole frame.
    #[default]
    Auto,
    Always,
    Never,
}

/// Controls with a name: the ones worth listing.
const MAX_UI_NODES: usize = 120;
/// A changed region larger than this share of the frame is sent whole.
const MAX_REGION_SHARE: f64 = 0.4;

/// What to attach: "none", "region" or "full", and why.
fn image_choice(
    policy: ImagePolicy,
    ui_named: usize,
    ocr_lines: usize,
    change: &Value,
    frame_size: (u32, u32),
) -> (&'static str, &'static str) {
    match policy {
        ImagePolicy::Never => return ("none", "image: never"),
        ImagePolicy::Always => return ("full", "image: always"),
        ImagePolicy::Auto => {}
    }
    if ui_named < 5 && ocr_lines < 3 {
        return ("full", "few controls or text describe this window");
    }
    match change["change"].as_str() {
        Some("region") => {
            let r = &change["image_region"];
            let area = r["width"].as_f64().unwrap_or(0.0) * r["height"].as_f64().unwrap_or(0.0);
            let whole = frame_size.0 as f64 * frame_size.1 as f64;
            if area > whole.max(1.0) * MAX_REGION_SHARE {
                (
                    "none",
                    "most of the window changed; the structure describes it",
                )
            } else {
                ("region", "the part that changed since the last observe")
            }
        }
        _ => ("none", "the structure describes the window"),
    }
}

/// UI Automation controls with a name inside the client area (not the
/// window itself or its title bar), compactly: `[type, name, x, y]` with
/// x/y their center.
fn named_controls(tree: &Value) -> (Vec<Value>, bool) {
    let mut out = Vec::new();
    let mut truncated = tree["truncated"].as_bool().unwrap_or(false);
    for n in tree["nodes"].as_array().into_iter().flatten() {
        let name = n["name"].as_str().unwrap_or("").trim();
        let inside =
            n["center_x"].as_i64().unwrap_or(-1) >= 0 && n["center_y"].as_i64().unwrap_or(-1) >= 0;
        if name.is_empty() || n["width"].as_i64() == Some(0) || !inside || n["type"] == "window" {
            continue;
        }
        if out.len() >= MAX_UI_NODES {
            truncated = true;
            break;
        }
        out.push(json!([n["type"], name, n["center_x"], n["center_y"]]));
    }
    (out, truncated)
}

/// `vink_observe`: what a window shows as structure (its UI Automation
/// controls and the text OCR reads, with positions), what changed since the
/// last observe, and an image only when the structure is not enough.
pub fn observe(
    t: &crate::ops::ResolvedTarget,
    ui: bool,
    ocr: bool,
    language: Option<&str>,
    policy: ImagePolicy,
    max_width: Option<u32>,
) -> Result<Reply> {
    // Client-area pixels at full size: OCR boxes then match UI Automation
    // coordinates and click points.
    let mut shot = Shot::new(t, None, crate::protocol::CaptureMethod::Auto);
    shot.max_width = None;
    shot.client_area =
        t.hwnd.is_some() || t.process.is_some() || t.title.is_some() || t.run_id.is_some();
    let previous = last(&shot);
    let (image, change, frame_id) = match capture_unless_unchanged(&shot, previous.as_ref())? {
        Some(frame) => {
            let (_, change) = change_contents(previous.as_ref().map(|p| &p.image), &frame.image)?;
            (frame.image, change, frame.frame_id)
        }
        None => {
            let p = previous.context("The agent reported no change but no frame is remembered")?;
            (p.image, json!({ "change": "none" }), p.frame_id)
        }
    };
    remember(&shot, &image, frame_id.clone());

    let mut info = json!({
        "frame_id": frame_id,
        "size": [image.width, image.height],
        "coordinates": if shot.client_area {
            "x/y are client-area pixels: click them with client_area: true (vink_click, vink_act) or frame_id"
        } else {
            "x/y are screen pixels"
        },
        "change": change,
    });
    let mut ui_named = 0;
    if ui && shot.client_area {
        let req = crate::protocol::AgentRequest::UiTree {
            hwnd: t.hwnd,
            process_name: t.process.clone(),
            title_contains: t.title.clone(),
            run_id: t.run_id.clone(),
            name: None,
            control_type: None,
            max_depth: 12,
            max_nodes: 400,
        };
        info["ui"] = match crate::agent::send_request(t.port, &req) {
            Ok(crate::protocol::AgentResponse::Ok { data }) => {
                let (controls, truncated) = named_controls(&data);
                ui_named = controls.len();
                json!({ "controls": controls, "format": "[type, name, center_x, center_y]", "truncated": truncated })
            }
            Ok(crate::protocol::AgentResponse::Error { message, .. }) => {
                json!({ "error": message })
            }
            Err(e) => json!({ "error": format!("{e:#}") }),
        };
    }
    let mut ocr_lines = 0;
    if ocr {
        // Text a control already names is said once.
        let named: std::collections::HashSet<String> = info["ui"]["controls"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c[1].as_str().map(|s| s.trim().to_lowercase()))
            .collect();
        info["text"] = match crate::ocr::recognize(&image, language) {
            Ok(out) => {
                ocr_lines = out.lines.len();
                let lines: Vec<Value> = out
                    .lines
                    .iter()
                    .filter(|l| !named.contains(&l.text.trim().to_lowercase()))
                    .map(|l| {
                        json!([
                            l.text,
                            l.bounds.x,
                            l.bounds.y,
                            l.bounds.width,
                            l.bounds.height
                        ])
                    })
                    .collect();
                json!({ "lines": lines, "format": "[text, x, y, width, height]" })
            }
            Err(e) => json!({ "error": format!("{e:#}") }),
        };
    }

    let (attach, reason) = image_choice(
        policy,
        ui_named,
        ocr_lines,
        &info["change"],
        (image.width, image.height),
    );
    let mut images = Vec::new();
    match attach {
        "region" => {
            let r: imagediff::Rect =
                serde_json::from_value(info["change"]["image_region"].clone())?;
            images.push(image_content(&imagediff::crop(&image, r)?)?);
        }
        "full" => {
            // Downscaled for the model; frame_id still maps clicks.
            let small = Shot::new(t, max_width, crate::protocol::CaptureMethod::Auto);
            images = screenshot(&small, None, false, ImageFormat::Jpeg, Some(80))?.images;
        }
        _ => {}
    }
    info["image"] = json!({ "attached": attach, "reason": reason });
    // This text replaces an image.
    Ok(Reply {
        compact: true,
        ..Reply::new(info, images)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::CaptureMethod;

    fn img(w: u32, h: u32, v: u8) -> Image {
        Image {
            width: w,
            height: h,
            rgba: [v, v, v, 255].repeat((w * h) as usize),
        }
    }

    #[test]
    fn images_are_attached_only_when_structure_is_not_enough() {
        let none = json!({ "change": "none" });
        assert_eq!(
            image_choice(ImagePolicy::Auto, 0, 1, &none, (100, 100)).0,
            "full"
        );
        assert_eq!(
            image_choice(ImagePolicy::Auto, 10, 0, &none, (100, 100)).0,
            "none"
        );
        let small = json!({ "change": "region", "image_region": { "width": 20, "height": 20 } });
        assert_eq!(
            image_choice(ImagePolicy::Auto, 0, 5, &small, (100, 100)).0,
            "region"
        );
        let big = json!({ "change": "region", "image_region": { "width": 90, "height": 90 } });
        assert_eq!(
            image_choice(ImagePolicy::Auto, 0, 5, &big, (100, 100)).0,
            "none"
        );
        assert_eq!(
            image_choice(ImagePolicy::Never, 0, 0, &none, (1, 1)).0,
            "none"
        );
        assert_eq!(
            image_choice(ImagePolicy::Always, 9, 9, &none, (1, 1)).0,
            "full"
        );
    }

    #[test]
    fn controls_are_listed_by_name_and_center() {
        let tree = json!({ "truncated": false, "nodes": [
            { "type": "Button", "name": "OK", "width": 40, "center_x": 10, "center_y": 20 },
            { "type": "Pane", "name": "", "width": 400, "center_x": 0, "center_y": 0 },
            { "type": "Text", "name": "hidden", "width": 0, "center_x": 0, "center_y": 0 },
            { "type": "button", "name": "Close", "width": 40, "center_x": 900, "center_y": -15 },
            { "type": "window", "name": "App", "width": 900, "center_x": 450, "center_y": 300 },
        ] });
        let (controls, truncated) = named_controls(&tree);
        assert_eq!(controls, vec![json!(["Button", "OK", 10, 20])]);
        assert!(!truncated);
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
            run_id: Some("r1-1".into()),
            process: Some("observe-test.exe".into()),
            title: None,
            client_area: false,
            max_width: Some(10),
            method: CaptureMethod::Auto,
        };
        assert!(remember(&shot, &img(2, 2, 1), None).is_none());
        let previous = remember(&shot, &img(2, 2, 2), Some("1-1".into())).unwrap();
        assert_eq!(previous.image, img(2, 2, 1));
        assert_eq!(last(&shot).unwrap().frame_id.as_deref(), Some("1-1"));
        let other = Shot {
            process: Some("other.exe".into()),
            ..shot.clone()
        };
        assert!(remember(&other, &img(2, 2, 3), None).is_none());
        // Same process in a different run has its own remembered frame.
        let other_run = Shot {
            run_id: Some("r1-2".into()),
            ..shot.clone()
        };
        assert!(remember(&other_run, &img(2, 2, 4), Some("1-2".into())).is_none());
        assert_eq!(last(&shot).unwrap().frame_id.as_deref(), Some("1-1"));
        assert_eq!(last(&other_run).unwrap().frame_id.as_deref(), Some("1-2"));
        forget(&shot);
        forget(&other_run);
        assert!(last(&shot).is_none());
    }
}
