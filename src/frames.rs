//! Capturing a target's frame through the agent, for screenshots with diff,
//! `observe` and OCR.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde_json::Value;

use crate::imagediff::{self, Image};
use crate::ops::ResolvedTarget;
use crate::protocol::{AgentRequest, AgentResponse, CaptureMethod, ImageFormat};

/// Everything needed to capture one target again.
#[derive(Debug, Clone)]
pub struct Shot {
    pub port: u16,
    pub hwnd: Option<isize>,
    pub run_id: Option<String>,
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
            run_id: t.run_id.clone(),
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
    /// The target, ignoring capture options (see [`target_key`]).
    pub fn target_key(&self) -> String {
        target_key(
            self.port,
            self.hwnd,
            self.run_id.as_deref(),
            self.process.as_deref(),
            self.title.as_deref(),
            self.client_area,
        )
    }

    pub fn key(&self) -> String {
        format!(
            "{}|{:?}|{:?}|{:?}|{:?}|{}|{:?}",
            self.port,
            self.hwnd,
            self.run_id,
            self.process,
            self.title,
            self.client_area,
            self.max_width
        )
    }
}

/// Size of a captured frame and of the window area it showed before
/// downscaling.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameScale {
    pub image_width: u32,
    pub image_height: u32,
    pub window_width: u32,
    pub window_height: u32,
}

impl FrameScale {
    pub fn from_meta(meta: &Value) -> Option<Self> {
        let n = |k: &str| meta.get(k).and_then(Value::as_u64).map(|v| v as u32);
        let s = Self {
            image_width: n("width")?,
            image_height: n("height")?,
            window_width: n("orig_width")?,
            window_height: n("orig_height")?,
        };
        (s.image_width > 0 && s.image_height > 0).then_some(s)
    }

    pub fn x(&self) -> f64 {
        self.window_width as f64 / self.image_width as f64
    }

    pub fn y(&self) -> f64 {
        self.window_height as f64 / self.image_height as f64
    }

    pub fn is_scaled(&self) -> bool {
        (self.image_width, self.image_height) != (self.window_width, self.window_height)
    }
}

/// Identity of a capture or input target, without capture options.
pub fn target_key(
    port: u16,
    hwnd: Option<isize>,
    run_id: Option<&str>,
    process: Option<&str>,
    title: Option<&str>,
    client_area: bool,
) -> String {
    format!(
        "{port}|{hwnd:?}|{run_id:?}|{:?}|{:?}|{client_area}",
        process.map(str::to_lowercase),
        title
    )
}

/// Id of the last frame captured of each target in this process.
static LAST_FRAMES: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

fn remember_frame(key: String, frame_id: String) {
    let mut guard = LAST_FRAMES.lock().unwrap_or_else(|e| e.into_inner());
    guard.get_or_insert_with(HashMap::new).insert(key, frame_id);
}

/// Id of the last frame captured of this target in this process: what
/// `coord_space: "image"` coordinates refer to.
pub fn last_frame_id(key: &str) -> Option<String> {
    let guard = LAST_FRAMES.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref()?.get(key).cloned()
}

/// The `frame.id` of a screenshot response.
pub fn frame_id(meta: &Value) -> Option<String> {
    meta.get("frame")?.get("id")?.as_str().map(str::to_string)
}

/// JPEG for a .jpg/.jpeg path, PNG otherwise.
pub fn format_for_path(path: &str) -> ImageFormat {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        ImageFormat::Jpeg
    } else {
        ImageFormat::Png
    }
}

/// Frames older than this are deleted from the default frame folder.
const FRAME_MAX_AGE: Duration = Duration::from_secs(60 * 60);
/// At most this many frames are kept there.
const FRAME_MAX_COUNT: usize = 200;

/// Deletes `frame_*.png` files in `dir` older than `max_age`, then the oldest
/// ones beyond `max_count`. Returns how many it deleted.
fn prune_frames(dir: &Path, max_age: Duration, max_count: usize) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut frames: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.starts_with("frame_") && (name.ends_with(".png") || name.ends_with(".jpg"))
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    frames.sort_by_key(|f| std::cmp::Reverse(f.0));
    let mut deleted = 0;
    for (i, (modified, path)) in frames.iter().enumerate() {
        let too_old = now.duration_since(*modified).unwrap_or_default() > max_age;
        if (too_old || i >= max_count) && std::fs::remove_file(path).is_ok() {
            deleted += 1;
        }
    }
    deleted
}

/// Prunes the default frame folder at most every 30 s per process.
fn prune_frames_now_and_then(dir: &Path) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_some_and(|t| t.elapsed() < Duration::from_secs(30)) {
        return;
    }
    *last = Some(Instant::now());
    prune_frames(dir, FRAME_MAX_AGE, FRAME_MAX_COUNT);
}

pub fn default_frame_path(format: ImageFormat) -> String {
    let dir = std::env::temp_dir().join("vink").join("mcp_frames");
    let _ = std::fs::create_dir_all(&dir);
    prune_frames_now_and_then(&dir);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let ext = match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpg",
    };
    dir.join(format!("frame_{ts}.{ext}"))
        .to_string_lossy()
        .into_owned()
}

/// Asks the agent for a screenshot and writes its image to `out_path`,
/// adding `path` to the answer. An answer without an image (`unchanged`)
/// writes nothing.
pub fn screenshot(
    port: u16,
    req: &AgentRequest,
    out_path: &str,
) -> Result<(Value, Option<Vec<u8>>)> {
    crate::client::require(port, "attachments")?;
    let reply = crate::client::request(port, req, std::time::Duration::from_secs(3))?;
    let mut data = match reply.resp {
        AgentResponse::Ok { data } => data,
        AgentResponse::Error { message, .. } => anyhow::bail!("Agent error: {message}"),
    };
    if reply.attachment.is_empty() {
        return Ok((data, None));
    }
    crate::capture::write_png_file(out_path, &reply.attachment)?;
    data["path"] = Value::String(out_path.to_string());
    Ok((data, Some(reply.attachment)))
}

/// A screenshot as the agent answered it.
pub struct Captured {
    /// Where the image was written (nothing is written when unchanged).
    pub path: String,
    pub meta: Value,
    /// The encoded image; `None` when the target drew nothing new since
    /// the requested frame.
    pub bytes: Option<Vec<u8>>,
}

/// Captures `shot` in `format`. With `since`, a target that drew nothing
/// new since that frame comes back without an image.
pub fn request(
    shot: &Shot,
    out_path: Option<String>,
    format: ImageFormat,
    quality: Option<u8>,
    since: Option<&str>,
) -> Result<Captured> {
    let path = out_path.unwrap_or_else(|| default_frame_path(format));
    let (meta, bytes) = screenshot(
        shot.port,
        &AgentRequest::Screenshot {
            hwnd: shot.hwnd,
            process_name: shot.process.clone(),
            title_contains: shot.title.clone(),
            run_id: shot.run_id.clone(),
            client_area: shot.client_area,
            max_width: shot.max_width,
            method: shot.method,
            format,
            quality,
            since_frame: since.map(str::to_string),
            transient: false,
        },
        &path,
    )?;
    if let Some(id) = frame_id(&meta) {
        remember_frame(shot.target_key(), id);
    }
    Ok(Captured { path, meta, bytes })
}

pub struct Frame {
    pub path: String,
    pub image: Image,
    pub frame_id: Option<String>,
}

impl Frame {
    pub fn decode(captured: Captured) -> Result<Option<Self>> {
        let Some(bytes) = captured.bytes else {
            return Ok(None);
        };
        let image = imagediff::decode_png(&bytes)
            .with_context(|| format!("Failed decoding the screenshot at {}", captured.path))?;
        Ok(Some(Frame {
            frame_id: frame_id(&captured.meta),
            path: captured.path,

            image,
        }))
    }
}

/// Captures `shot` as a PNG and decodes it.
pub fn capture(shot: &Shot, out_path: Option<String>) -> Result<Frame> {
    Frame::decode(request(shot, out_path, ImageFormat::Png, None, None)?)?
        .context("The agent sent no image")
}

/// Like [`capture`], but `None` when the target drew nothing new since
/// frame `since`.
pub fn capture_since(shot: &Shot, since: Option<&str>) -> Result<Option<Frame>> {
    Frame::decode(request(shot, None, ImageFormat::Png, None, since)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn frame_scale_reads_the_capture_sizes() {
        let meta = json!({ "width": 1024, "height": 480, "orig_width": 1268, "orig_height": 595 });
        let s = FrameScale::from_meta(&meta).unwrap();
        assert!(s.is_scaled());
        assert!((s.x() - 1268.0 / 1024.0).abs() < 1e-9);
        let same = json!({ "width": 800, "height": 600, "orig_width": 800, "orig_height": 600 });
        assert!(!FrameScale::from_meta(&same).unwrap().is_scaled());
        assert!(FrameScale::from_meta(&json!({ "width": 0, "height": 0 })).is_none());
    }

    #[test]
    fn formats_follow_the_extension() {
        assert_eq!(format_for_path(r"C:ashot.JPG"), ImageFormat::Jpeg);
        assert_eq!(format_for_path("x.jpeg"), ImageFormat::Jpeg);
        assert_eq!(format_for_path("x.png"), ImageFormat::Png);
        assert_eq!(format_for_path("x"), ImageFormat::Png);
    }

    #[test]
    fn prune_deletes_old_and_excess_frames_only() {
        let dir = std::env::temp_dir().join(format!("vink_prune_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..5 {
            std::fs::write(dir.join(format!("frame_{i}.png")), b"x").unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::write(dir.join("keep.txt"), b"x").unwrap();
        let old = dir.join("frame_old.png");
        std::fs::write(&old, b"x").unwrap();
        let f = std::fs::File::options().write(true).open(&old).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(7200))
            .unwrap();
        drop(f);

        // The old one goes, then the oldest beyond 3 of the rest.
        assert_eq!(prune_frames(&dir, Duration::from_secs(3600), 3), 3);
        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            ["frame_2.png", "frame_3.png", "frame_4.png", "keep.txt"]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn frames_are_remembered_per_target() {
        let key = target_key(1, None, None, Some("Notepad.EXE"), None, true);
        assert_eq!(
            key,
            target_key(1, None, None, Some("notepad.exe"), None, true)
        );
        assert_ne!(
            key,
            target_key(1, None, None, Some("notepad.exe"), None, false)
        );
        // Two runs of the same process do not share a frame cache slot.
        let r1 = target_key(1, None, Some("r1-1"), Some("notepad.exe"), None, true);
        let r2 = target_key(1, None, Some("r1-2"), Some("notepad.exe"), None, true);
        assert_ne!(r1, r2);
        assert_ne!(r1, key);
        remember_frame(key.clone(), "1-2".into());
        assert_eq!(last_frame_id(&key).as_deref(), Some("1-2"));
        assert_eq!(
            last_frame_id(&target_key(2, None, None, Some("notepad.exe"), None, true)),
            None
        );
    }
}
