//! Capturing a target's frame through the agent, for screenshots with diff,
//! `observe` and OCR.

use std::time::{SystemTime, UNIX_EPOCH};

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
    pub fn key(&self) -> String {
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
