//! Protocol 3 on the agent's pipe: one persistent connection, framed.
//!
//! A client opens with [`MAGIC`] and a hello frame; the agent answers with
//! its own hello, listing the features both ends support. After that, each
//! request is one frame carrying a `seq` the client picks, and the agent
//! answers each with a frame carrying the same `seq`, in whatever order the
//! requests finish. Several requests may be in flight at once.
//!
//! A frame is `[u32 json_len][u32 bin_len][json][bin]`, lengths little
//! endian. The binary part carries payloads such as screenshots, so the
//! client and agent need no shared disk.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::protocol::PROTOCOL_VERSION;
use crate::transport::{Pipe, PipeError};

/// What a protocol 3 client sends first. The newline makes an agent of an
/// older vink, which reads JSON lines, answer at once with an error line.
pub const MAGIC: [u8; 5] = *b"VNK3\n";

const MAX_JSON: usize = 16 << 20;
const MAX_BIN: usize = 256 << 20;

/// Optional parts of the protocol this vink implements. Each end offers
/// its own; a connection uses those both offer, so a newer client can still
/// talk to an older agent of the same protocol for what they share.
pub const FEATURES: &[&str] = &[
    "receipts",
    "lanes",
    "attachments",
    "events",
    "game_input",
    "oracles",
    "run_target",
    "launch_env",
    "gpu_memory",
    "app_input",
    "live_input",
    "mouse_x_buttons",
    "control_turns",
    "instance_programs",
    "ends_with_target",
    "log_waits",
    crate::history::FEATURE,
    crate::named_objects::FEATURE,
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Hello {
    pub protocol: u32,
    pub vink_version: String,
    #[serde(default)]
    pub features: Vec<String>,
}

impl Hello {
    /// This vink's hello, offering `features`.
    pub fn new(features: Vec<String>) -> Self {
        Self {
            protocol: PROTOCOL_VERSION,
            vink_version: env!("CARGO_PKG_VERSION").to_string(),
            features,
        }
    }

    pub fn ours() -> Self {
        Self::new(FEATURES.iter().map(|f| f.to_string()).collect())
    }

    /// The features both this vink and `self` support.
    pub fn shared_features(&self) -> Vec<String> {
        self.features
            .iter()
            .filter(|f| FEATURES.contains(&f.as_str()))
            .cloned()
            .collect()
    }
}

#[derive(Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct HelloFrame {
    pub hello: Hello,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct HelloError {
    pub error: HelloErrorMessage,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct HelloErrorMessage {
    pub message: String,
}

pub struct Frame {
    pub json: Value,
    pub bin: Vec<u8>,
}

pub fn encode(json: &Value, bin: &[u8]) -> Result<Vec<u8>> {
    let text = serde_json::to_vec(json)?;
    if text.len() > MAX_JSON || bin.len() > MAX_BIN {
        bail!(
            "Message too large for the agent pipe ({} + {} bytes)",
            text.len(),
            bin.len()
        );
    }
    let mut buf = Vec::with_capacity(8 + text.len() + bin.len());
    buf.extend_from_slice(&(text.len() as u32).to_le_bytes());
    buf.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    buf.extend_from_slice(&text);
    buf.extend_from_slice(bin);
    Ok(buf)
}

pub fn write_frame(pipe: &Pipe, json: &Value, bin: &[u8], timeout: Option<Duration>) -> Result<()> {
    pipe.write_all(&encode(json, bin)?, timeout)?;
    Ok(())
}

/// Reads the next frame; `None` when the other end closed between frames.
pub fn read_frame(pipe: &Pipe, timeout: Option<Duration>) -> Result<Option<Frame>> {
    let mut head = [0u8; 8];
    match pipe.read_exact(&mut head, timeout) {
        Ok(()) => {}
        Err(PipeError::Closed) => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    read_body(pipe, head, timeout).map(Some)
}

fn read_body(pipe: &Pipe, head: [u8; 8], timeout: Option<Duration>) -> Result<Frame> {
    let json_len = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
    let bin_len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
    if json_len > MAX_JSON || bin_len > MAX_BIN {
        bail!("Frame too large ({json_len} + {bin_len} bytes)");
    }
    let mut body = vec![0u8; json_len + bin_len];
    pipe.read_exact(&mut body, timeout)?;
    let bin = body.split_off(json_len);
    let json = serde_json::from_slice(&body).context("Invalid JSON in a frame")?;
    Ok(Frame { json, bin })
}

/// The agent's answer to a client's hello. An agent of an older vink
/// answers with a JSON line instead of a frame.
pub fn read_hello_reply(pipe: &Pipe, timeout: Duration) -> Result<Value> {
    let mut head = [0u8; 8];
    pipe.read_exact(&mut head, Some(timeout))
        .context("vink-agent did not answer the hello")?;
    if head[0] == b'{' {
        bail!(
            "Protocol mismatch: the running vink-agent is from an older vink (protocol 2), this vink speaks protocol {PROTOCOL_VERSION}. Restart the session with `vink shutdown` and `vink up` so both run the same vink version."
        );
    }
    Ok(read_body(pipe, head, Some(timeout))?.json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{PipeAccess, PipeListener};
    use serde_json::json;

    #[test]
    fn frames_round_trip_with_binary() {
        let name = format!(r"\\.\pipe\vink-test-wire-{}", std::process::id());
        let mut listener = PipeListener::bind(&name, PipeAccess::CurrentUser).unwrap();
        let server = std::thread::spawn(move || {
            let pipe = listener.accept().unwrap();
            let f = read_frame(&pipe, Some(Duration::from_secs(5)))
                .unwrap()
                .unwrap();
            write_frame(&pipe, &json!({"echo": f.json}), &f.bin, None).unwrap();
            // The client hangs up: the next read sees a clean end.
            assert!(
                read_frame(&pipe, Some(Duration::from_secs(5)))
                    .unwrap()
                    .is_none()
            );
        });
        let pipe = Pipe::connect(&name, Duration::from_secs(5)).unwrap();
        let big = vec![7u8; 1 << 20];
        write_frame(&pipe, &json!({"seq": 1}), &big, None).unwrap();
        let f = read_frame(&pipe, Some(Duration::from_secs(5)))
            .unwrap()
            .unwrap();
        assert_eq!(f.json, json!({"echo": {"seq": 1}}));
        assert_eq!(f.bin, big);
        drop(pipe);
        server.join().unwrap();
    }

    #[test]
    fn features_are_the_shared_ones() {
        let theirs = Hello {
            protocol: PROTOCOL_VERSION,
            vink_version: "9.9.9".into(),
            features: vec!["receipts".into(), "teleport".into()],
        };
        assert_eq!(theirs.shared_features(), vec!["receipts".to_string()]);
    }
}
