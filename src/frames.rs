//! Capturing a target's frame through the agent, for screenshots with diff,
//! `observe` and OCR.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde_json::Value;

use crate::agent::send_request;
use crate::imagediff::{self, Image};
use crate::ops::ResolvedTarget;
use crate::protocol::{AgentRequest, AgentResponse, CaptureMethod};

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
    /// The target, ignoring capture options (see [`target_key`]).
    pub fn target_key(&self) -> String {
        target_key(
            self.port,
            self.hwnd,
            self.process.as_deref(),
            self.title.as_deref(),
            self.client_area,
        )
    }

    pub fn key(&self) -> String {
        format!(
            "{}|{:?}|{:?}|{:?}|{}|{:?}",
            self.port, self.hwnd, self.process, self.title, self.client_area, self.max_width
        )
    }
}

/// Size of the last frame captured of a target, and of the window area it
/// showed before downscaling: what turns image coordinates into window ones.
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

    /// Window pixel for an image pixel (pixel centers map to pixel centers).
    pub fn to_window(self, x: i32, y: i32) -> (i32, i32) {
        let map = |v: i32, s: f64| ((v as f64 + 0.5) * s - 0.5).round() as i32;
        (map(x, self.x()), map(y, self.y()))
    }
}

/// Identity of a capture or input target, without capture options.
pub fn target_key(
    port: u16,
    hwnd: Option<isize>,
    process: Option<&str>,
    title: Option<&str>,
    client_area: bool,
) -> String {
    format!(
        "{port}|{hwnd:?}|{:?}|{:?}|{client_area}",
        process.map(str::to_lowercase),
        title
    )
}

static LAST_SCALES: Mutex<Option<HashMap<String, FrameScale>>> = Mutex::new(None);

fn remember_scale(key: String, scale: FrameScale) {
    let mut guard = LAST_SCALES.lock().unwrap_or_else(|e| e.into_inner());
    guard.get_or_insert_with(HashMap::new).insert(key, scale);
}

/// Scale of the last frame captured of this target in this process.
pub fn last_scale(key: &str) -> Option<FrameScale> {
    let guard = LAST_SCALES.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref()?.get(key).copied()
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
            name.starts_with("frame_") && name.ends_with(".png")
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

pub fn default_frame_path() -> String {
    let dir = std::env::temp_dir().join("vink").join("mcp_frames");
    let _ = std::fs::create_dir_all(&dir);
    prune_frames_now_and_then(&dir);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    dir.join(format!("frame_{ts}.png"))
        .to_string_lossy()
        .into_owned()
}

/// Writes the PNG of an inline screenshot response to `out_path` and drops
/// the base64 from `data`. Agents older than inline screenshots wrote the
/// file themselves and send no PNG, so then there is nothing to do.
pub fn save_inline_png(data: &mut Value, out_path: &str) -> Result<()> {
    let Some(obj) = data.as_object_mut() else {
        return Ok(());
    };
    let Some(Value::String(b64)) = obj.remove("png_base64") else {
        return Ok(());
    };
    let png = crate::base64::decode(&b64).context("Agent sent an invalid PNG")?;
    crate::capture::write_png_file(out_path, &png)?;
    obj.insert("path".into(), Value::String(out_path.to_string()));
    Ok(())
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
            inline: true,
            hwnd: shot.hwnd,
            process_name: shot.process.clone(),
            title_contains: shot.title.clone(),
            client_area: shot.client_area,
            max_width: shot.max_width,
            method: shot.method,
        },
    )? {
        AgentResponse::Ok { mut data } => {
            save_inline_png(&mut data, &path)?;
            if let Some(scale) = FrameScale::from_meta(&data) {
                remember_scale(shot.target_key(), scale);
            }
            data
        }
        AgentResponse::Error { message } => anyhow::bail!("Agent error: {message}"),
    };
    let image = imagediff::load_png(std::path::Path::new(&path))
        .with_context(|| format!("Failed reading captured screenshot at {path}"))?;
    Ok(Frame { path, meta, image })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn image_coordinates_map_to_window_pixels() {
        let meta = json!({ "width": 1024, "height": 480, "orig_width": 1268, "orig_height": 595 });
        let s = FrameScale::from_meta(&meta).unwrap();
        assert!(s.is_scaled());
        // The image's corners and center land on the window's.
        assert_eq!(s.to_window(0, 0), (0, 0));
        assert_eq!(s.to_window(1023, 479), (1267, 594));
        assert_eq!(s.to_window(512, 240), (634, 298));
        // A control at 75% of the width (the E0 baseline case) is not off by 183 px.
        let (x, _) = s.to_window(768, 10);
        assert!((950..=952).contains(&x), "{x}");

        let same = json!({ "width": 800, "height": 600, "orig_width": 800, "orig_height": 600 });
        let s = FrameScale::from_meta(&same).unwrap();
        assert!(!s.is_scaled());
        assert_eq!(s.to_window(123, 456), (123, 456));
        assert!(FrameScale::from_meta(&json!({ "width": 0, "height": 0 })).is_none());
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
    fn scales_are_remembered_per_target() {
        let key = target_key(1, None, Some("Notepad.EXE"), None, true);
        assert_eq!(key, target_key(1, None, Some("notepad.exe"), None, true));
        assert_ne!(key, target_key(1, None, Some("notepad.exe"), None, false));
        let s = FrameScale {
            image_width: 10,
            image_height: 10,
            window_width: 20,
            window_height: 20,
        };
        remember_scale(key.clone(), s);
        assert_eq!(last_scale(&key), Some(s));
        assert_eq!(
            last_scale(&target_key(2, None, Some("notepad.exe"), None, true)),
            None
        );
    }
}
