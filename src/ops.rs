use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::agent::{send_request, send_request_with_timeout};
use crate::host::{find_running_host_hwnd, stop_running_host};
use crate::profile::{Profile, load_profile};
use crate::protocol::{AgentRequest, AgentResponse};
use crate::setup::{find_user_child_sessions, logoff_child_session_safe};

const DETACHED_PROCESS_FLAG: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP_FLAG: u32 = 0x0000_0200;

pub fn load_optional_profile(spec: Option<&str>) -> Result<Option<Profile>> {
    match spec {
        Some(s) => Ok(Some(load_profile(s)?.1)),
        None => Ok(None),
    }
}

pub fn ensure_session_up(
    port: u16,
    width: i32,
    height: i32,
    background: bool,
    audio: bool,
    clipboard: bool,
    wait_ms: u64,
) -> Result<serde_json::Value> {
    if let Ok(AgentResponse::Ok { data }) =
        send_request_with_timeout(port, &AgentRequest::Status, Duration::from_millis(400))
    {
        return Ok(serde_json::json!({
            "already_running": true,
            "host_spawned": false,
            "agent": data,
        }));
    }

    let mut host_spawned = false;
    let mut host_pid = None;
    if find_running_host_hwnd().is_none() {
        let exe = std::env::current_exe().context("Could not locate current vink.exe")?;
        let mut cmd = Command::new(&exe);
        cmd.args([
            "--port",
            &port.to_string(),
            "host",
            "--width",
            &width.to_string(),
            "--height",
            &height.to_string(),
        ]);
        if background {
            cmd.arg("--background");
        }
        if audio {
            cmd.arg("--audio");
        }
        if clipboard {
            cmd.arg("--clipboard");
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(DETACHED_PROCESS_FLAG | CREATE_NEW_PROCESS_GROUP_FLAG);

        let child = cmd
            .spawn()
            .context("Failed to spawn detached `vink host` process")?;
        host_pid = Some(child.id());
        host_spawned = true;
    }

    let deadline = Instant::now() + Duration::from_millis(wait_ms.max(2_000));
    while Instant::now() < deadline {
        if let Ok(AgentResponse::Ok { data }) =
            send_request_with_timeout(port, &AgentRequest::Status, Duration::from_millis(400))
        {
            return Ok(serde_json::json!({
                "already_running": false,
                "host_spawned": host_spawned,
                "host_pid": host_pid,
                "agent": data,
            }));
        }
        std::thread::sleep(Duration::from_millis(350));
    }

    bail!(
        "Timed out after {wait_ms}ms waiting for vink-agent on 127.0.0.1:{port}. Check `vink auth status` and `vink autostart status`, or inspect the session with `vink preview show`."
    );
}

pub fn stop_profile_processes(port: u16, prof: &Profile) -> Vec<serde_json::Value> {
    let mut results = Vec::new();
    for proc_name in prof.processes_to_stop() {
        let res = send_request(
            port,
            &AgentRequest::Kill {
                pid: None,
                process_name: Some(proc_name.clone()),
            },
        );
        match res {
            Ok(AgentResponse::Ok { data }) => {
                results.push(serde_json::json!({
                    "process": proc_name,
                    "stopped": true,
                    "detail": data,
                }));
            }
            _ => {
                results.push(serde_json::json!({
                    "process": proc_name,
                    "stopped": false,
                }));
            }
        }
    }
    results
}

pub fn shutdown_session(port: u16, keep_session: bool) -> serde_json::Value {
    let mut agent_sid: Option<u32> = None;
    let mut agent_stopped = false;

    if let Ok(AgentResponse::Ok { data }) =
        send_request_with_timeout(port, &AgentRequest::Status, Duration::from_millis(500))
    {
        agent_sid = data
            .get("session_id")
            .and_then(|v| v.as_u64())
            .map(|v| v as u32);
    }
    if send_request_with_timeout(port, &AgentRequest::Shutdown, Duration::from_millis(500)).is_ok()
    {
        agent_stopped = true;
    }

    if keep_session {
        return serde_json::json!({
            "agent_stopped": agent_stopped,
            "host_closed": false,
            "logged_off_sessions": Vec::<u32>::new(),
        });
    }

    let host_closed = stop_running_host().is_ok();
    if host_closed {
        std::thread::sleep(Duration::from_millis(350));
    }

    let mut target_sids = find_user_child_sessions();
    if let Some(sid) = agent_sid {
        if !target_sids.contains(&sid) {
            target_sids.push(sid);
        }
    }

    let mut logged_off = Vec::new();
    let mut logoff_errors = Vec::new();
    for sid in target_sids {
        match logoff_child_session_safe(sid) {
            Ok(()) => logged_off.push(sid),
            Err(e) => logoff_errors.push(format!("session {sid}: {e:#}")),
        }
    }

    serde_json::json!({
        "agent_stopped": agent_stopped,
        "host_closed": host_closed,
        "logged_off_sessions": logged_off,
        "logoff_errors": logoff_errors,
    })
}
