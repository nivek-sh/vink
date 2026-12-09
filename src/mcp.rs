use std::io::{self, BufRead, Write};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::agent::{send_request, send_request_with_timeout};
use crate::host::{PreviewAction, control_preview};
use crate::ops::{
    ensure_session_up, load_optional_profile, shutdown_session, stop_profile_processes,
};
use crate::profile::{list_profiles, load_profile, read_profile_logs, run_deploy};
use crate::protocol::{AgentRequest, AgentResponse, CaptureMethod, ExecShell, MouseButton};
use crate::setup::query_system_status;

const SUPPORTED_PROTOCOL_VERSION: &str = "2024-11-05";

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn tool_def(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
        }
    })
}

fn list_tools_payload() -> Value {
    json!({
        "tools": [
            tool_def(
                "vink_status",
                "Inspect Windows Child Session status, RDP GPU policies, DXGI GPU adapters, host preview state, and live vink-agent status.",
                json!({}),
                &[],
            ),
            tool_def(
                "vink_doctor",
                "Diagnose the vink installation: Windows edition, Child Session setup, GPU policy, autostart, credentials, profiles and the agent. Returns each check with a fix command.",
                json!({}),
                &[],
            ),
            tool_def(
                "vink_profiles",
                "List available application/game profiles (profiles/*.toml) such as fl27 and notepad.",
                json!({}),
                &[],
            ),
            tool_def(
                "vink_up",
                "Ensure the isolated Windows Child Session (in the system tray, invisible by default) and vink-agent are up and ready.",
                json!({
                    "profile": { "type": "string", "description": "Optional profile name (e.g. 'fl27') or path to .toml" },
                    "width": { "type": "integer", "description": "Virtual desktop width (default 1280)" },
                    "height": { "type": "integer", "description": "Virtual desktop height (default 720)" },
                    "visible": { "type": "boolean", "description": "Show preview window immediately instead of starting hidden in tray" },
                    "audio": { "type": "boolean", "description": "Redirect Child Session audio to host speakers" },
                    "clipboard": { "type": "boolean", "description": "Share clipboard between host and Child Session" },
                    "wait_ms": { "type": "integer", "description": "Max ms to wait for vink-agent (default 25000)" }
                }),
                &[],
            ),
            tool_def(
                "vink_run",
                "Launch an application or game defined by a vink profile (optionally bringing up the session, deploying mod files, or restarting first).",
                json!({
                    "profile": { "type": "string", "description": "Profile name (e.g. 'fl27') or path to .toml" },
                    "up": { "type": "boolean", "description": "Automatically run vink_up if vink-agent is not running yet (default true)" },
                    "deploy": { "type": "boolean", "description": "Run the profile [[deploy]] steps (file copies and host commands such as build/install scripts) before launching; a failing command aborts the launch" },
                    "force_deploy": { "type": "boolean", "description": "Like deploy, but copy files even if unchanged" },
                    "restart": { "type": "boolean", "description": "Stop existing profile processes before launching" },
                    "no_hide_rdp": { "type": "boolean", "description": "Disable vink_shim.dll SM_REMOTESESSION shim" }
                }),
                &["profile"],
            ),
            tool_def(
                "vink_stop",
                "Stop all processes defined in a profile (e.g. FL_2027.exe and sider.exe) inside the Child Session without closing the Child Session.",
                json!({
                    "profile": { "type": "string", "description": "Profile name (e.g. 'fl27') or path to .toml" }
                }),
                &["profile"],
            ),
            tool_def(
                "vink_deploy",
                "Run a profile's [[deploy]] steps in order on the host: copy changed files (from/to) and run commands (run), e.g. a build or install script. Stops at the first failing command and returns its output tail. Use vink_stop first if the app locks the files.",
                json!({
                    "profile": { "type": "string", "description": "Profile name or path to .toml" },
                    "force": { "type": "boolean", "description": "Overwrite unchanged files" },
                    "dry_run": { "type": "boolean", "description": "Preview what would be copied or run without changing anything" }
                }),
                &["profile"],
            ),
            tool_def(
                "vink_logs",
                "Read the trailing lines of log files configured in a profile's [logs] section (e.g. sider.log).",
                json!({
                    "profile": { "type": "string", "description": "Profile name (e.g. 'fl27') or path to .toml" },
                    "tail": { "type": "integer", "description": "Number of trailing lines per file (default 80)" },
                    "file": { "type": "string", "description": "Optional substring filter for log file paths" }
                }),
                &["profile"],
            ),
            tool_def(
                "vink_launch",
                "Launch any executable directly inside the isolated Child Session (with hide_rdp shim enabled by default).",
                json!({
                    "exe": { "type": "string", "description": "Absolute path to the executable" },
                    "args": { "type": "array", "items": { "type": "string" } },
                    "cwd": { "type": "string", "description": "Optional working directory" },
                    "wait_process": { "type": "string", "description": "Optional process name to wait for (e.g. FL_2027.exe)" },
                    "timeout_ms": { "type": "integer", "description": "Wait timeout in ms (default 30000)" },
                    "run_as_invoker": { "type": "boolean" },
                    "hide_rdp": { "type": "boolean", "description": "Inject vink_shim.dll to hide SM_REMOTESESSION (default true)" }
                }),
                &["exe"],
            ),
            tool_def(
                "vink_exec",
                "Run a hidden shell command (no console window) inside the Child Session and return stdout, stderr, and exit_code.",
                json!({
                    "command": { "type": "string", "description": "Command to execute" },
                    "shell": { "type": "string", "enum": ["auto", "pwsh", "powershell", "cmd"], "description": "Shell to use (default 'auto': pwsh v7+ or powershell v5)" },
                    "cwd": { "type": "string" },
                    "timeout_ms": { "type": "integer", "description": "Timeout in ms (default 30000)" }
                }),
                &["command"],
            ),
            tool_def(
                "vink_windows",
                "List active windows inside the Child Session with HWND, PID, process_name, title, outer rect, and client-area rect.",
                json!({
                    "all": { "type": "boolean", "description": "Include hidden/untitled windows (default false)" }
                }),
                &[],
            ),
            tool_def(
                "vink_focus",
                "Focus a window inside the Child Session without affecting the user's main desktop.",
                json!({
                    "profile": { "type": "string" },
                    "process": { "type": "string" },
                    "title": { "type": "string" },
                    "hwnd": { "type": "integer" }
                }),
                &[],
            ),
            tool_def(
                "vink_wait_window",
                "Wait for a window to appear (or disappear when gone=true) inside the Child Session.",
                json!({
                    "profile": { "type": "string" },
                    "process": { "type": "string" },
                    "title": { "type": "string" },
                    "gone": { "type": "boolean" },
                    "timeout_ms": { "type": "integer", "description": "Timeout in ms (default 15000)" }
                }),
                &[],
            ),
            tool_def(
                "vink_process_status",
                "Check if a process is still running inside the Child Session or retrieve its exit_code if it exited/crashed.",
                json!({
                    "profile": { "type": "string" },
                    "pid": { "type": "integer" },
                    "process": { "type": "string" }
                }),
                &[],
            ),
            tool_def(
                "vink_screenshot",
                "Capture a PNG screenshot of the Child Session desktop or a specific window/profile and return the image inline plus metadata.",
                json!({
                    "profile": { "type": "string", "description": "Optional profile name (applies target_process, client_area, max_width)" },
                    "process": { "type": "string", "description": "Process name to capture (e.g. FL_2027.exe)" },
                    "title": { "type": "string" },
                    "hwnd": { "type": "integer" },
                    "client_area": { "type": "boolean", "description": "Crop to window client area (excludes Windows titlebar)" },
                    "max_width": { "type": "integer", "description": "Downscale width in pixels (default 1024 if omitted and not set by profile)" },
                    "out_path": { "type": "string", "description": "Optional file path to save the PNG" },
                    "method": { "type": "string", "enum": ["auto", "dxgi", "print_window", "gdi"] }
                }),
                &[],
            ),
            tool_def(
                "vink_key",
                "Send hardware scancode key presses or combos (e.g. ['Down', 'Down', 'Return'] or ['Alt+Return']) to the Child Session. Game-compatible.",
                json!({
                    "keys": { "type": "array", "items": { "type": "string" }, "description": "Sequence of key names/combos (Return, Escape, Up, Down, Left, Right, Space, F1-F12, A-Z, 0-9, Alt+Return, 0x1C)" },
                    "profile": { "type": "string" },
                    "process": { "type": "string", "description": "Optional process to focus before sending keys" },
                    "hold_ms": { "type": "integer", "description": "Key hold duration in ms (default 80; games need ~60-100ms)" },
                    "delay_ms": { "type": "integer", "description": "Delay between keys in ms (default 80)" }
                }),
                &["keys"],
            ),
            tool_def(
                "vink_type",
                "Type Unicode text into the Child Session (for forms, search boxes, terminals).",
                json!({
                    "text": { "type": "string" },
                    "profile": { "type": "string" },
                    "process": { "type": "string" },
                    "hold_ms": { "type": "integer" },
                    "delay_ms": { "type": "integer" }
                }),
                &["text"],
            ),
            tool_def(
                "vink_mouse_move",
                "Move the mouse cursor inside the Child Session without clicking (useful for UI hovers).",
                json!({
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "profile": { "type": "string" },
                    "process": { "type": "string" },
                    "hwnd": { "type": "integer" },
                    "client_area": { "type": "boolean" }
                }),
                &["x", "y"],
            ),
            tool_def(
                "vink_click",
                "Click inside the Child Session (optionally relative to a window/profile client area).",
                json!({
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"] },
                    "double": { "type": "boolean" },
                    "profile": { "type": "string" },
                    "process": { "type": "string" },
                    "hwnd": { "type": "integer" },
                    "client_area": { "type": "boolean" },
                    "hold_ms": { "type": "integer" }
                }),
                &["x", "y"],
            ),
            tool_def(
                "vink_drag",
                "Smoothly drag the mouse from (x1, y1) to (x2, y2) inside the Child Session.",
                json!({
                    "x1": { "type": "integer" },
                    "y1": { "type": "integer" },
                    "x2": { "type": "integer" },
                    "y2": { "type": "integer" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"] },
                    "steps": { "type": "integer" },
                    "duration_ms": { "type": "integer" },
                    "profile": { "type": "string" },
                    "process": { "type": "string" },
                    "hwnd": { "type": "integer" },
                    "client_area": { "type": "boolean" }
                }),
                &["x1", "y1", "x2", "y2"],
            ),
            tool_def(
                "vink_scroll",
                "Scroll the mouse wheel inside the Child Session (positive = up/right, negative = down/left).",
                json!({
                    "delta": { "type": "integer" },
                    "horizontal": { "type": "boolean" },
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "profile": { "type": "string" },
                    "process": { "type": "string" },
                    "hwnd": { "type": "integer" },
                    "client_area": { "type": "boolean" }
                }),
                &["delta"],
            ),
            tool_def(
                "vink_kill",
                "Terminate a process inside the Child Session by pid or process name.",
                json!({
                    "pid": { "type": "integer" },
                    "process": { "type": "string" }
                }),
                &[],
            ),
            tool_def(
                "vink_preview",
                "Show, hide to system tray, toggle, or check status of the `vink host` preview window.",
                json!({
                    "action": { "type": "string", "enum": ["show", "hide", "toggle", "status"] }
                }),
                &["action"],
            ),
            tool_def(
                "vink_shutdown",
                "Stop vink-agent, close vink host, and log off the Child Session cleanly (frees RAM/VRAM/file locks).",
                json!({
                    "keep_session": { "type": "boolean", "description": "If true, only stop vink-agent without closing host or logging off" }
                }),
                &[],
            ),
        ]
    })
}

fn unwrap_agent(resp: AgentResponse) -> Result<Value> {
    match resp {
        AgentResponse::Ok { data } => Ok(data),
        AgentResponse::Error { message } => bail!("Agent error: {message}"),
    }
}

fn arg_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

fn arg_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

fn arg_i32(args: &Value, key: &str) -> Option<i32> {
    args.get(key).and_then(|v| v.as_i64()).map(|n| n as i32)
}

fn arg_u64(args: &Value, key: &str) -> Option<u64> {
    args.get(key).and_then(|v| v.as_u64())
}

fn arg_isize(args: &Value, key: &str) -> Option<isize> {
    args.get(key).and_then(|v| v.as_i64()).map(|n| n as isize)
}

fn parse_mouse_button(s: Option<&str>) -> MouseButton {
    match s.unwrap_or("left").to_lowercase().as_str() {
        "right" => MouseButton::Right,
        "middle" => MouseButton::Middle,
        _ => MouseButton::Left,
    }
}

fn parse_capture_method(s: Option<&str>) -> CaptureMethod {
    match s.unwrap_or("auto").to_lowercase().as_str() {
        "dxgi" => CaptureMethod::Dxgi,
        "print_window" => CaptureMethod::PrintWindow,
        "gdi" => CaptureMethod::Gdi,
        _ => CaptureMethod::Auto,
    }
}

fn parse_exec_shell(s: Option<&str>) -> ExecShell {
    match s.unwrap_or("auto").to_lowercase().as_str() {
        "pwsh" => ExecShell::Pwsh,
        "powershell" => ExecShell::Powershell,
        "cmd" => ExecShell::Cmd,
        _ => ExecShell::Auto,
    }
}

fn execute_tool(name: &str, args: &Value, default_port: u16) -> Result<Value> {
    let text_result = |data: Value| -> Value {
        json!({
            "content": [{
                "type": "text",
                "text": serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string()),
            }],
            "isError": false,
        })
    };

    match name {
        "vink_status" => {
            let sys = query_system_status();
            let preview = control_preview(PreviewAction::Status).ok();
            let agent = match send_request_with_timeout(
                default_port,
                &AgentRequest::Status,
                Duration::from_millis(500),
            ) {
                Ok(AgentResponse::Ok { data }) => Some(data),
                _ => None,
            };
            Ok(text_result(json!({
                "host": sys,
                "host_window": preview,
                "agent": agent,
            })))
        }
        "vink_doctor" => Ok(text_result(json!(crate::doctor::run_doctor(default_port)))),
        "vink_profiles" => Ok(text_result(json!(list_profiles()))),
        "vink_up" => {
            let prof = load_optional_profile(arg_str(args, "profile").as_deref())?;
            let port = prof
                .as_ref()
                .map(|p| p.effective_port(default_port))
                .unwrap_or(default_port);
            let width = arg_i32(args, "width")
                .or_else(|| prof.as_ref().map(|p| p.session.width))
                .unwrap_or(1280);
            let height = arg_i32(args, "height")
                .or_else(|| prof.as_ref().map(|p| p.session.height))
                .unwrap_or(720);
            let visible = arg_bool(args, "visible", false);
            let background = if visible {
                false
            } else {
                prof.as_ref().map(|p| p.session.background).unwrap_or(true)
            };
            let audio = arg_bool(args, "audio", false)
                || prof.as_ref().map(|p| p.session.audio).unwrap_or(false);
            let clipboard = arg_bool(args, "clipboard", false)
                || prof.as_ref().map(|p| p.session.clipboard).unwrap_or(false);
            let wait_ms = arg_u64(args, "wait_ms").unwrap_or(25_000);

            let res =
                ensure_session_up(port, width, height, background, audio, clipboard, wait_ms)?;
            Ok(text_result(res))
        }
        "vink_run" => {
            let prof_spec = arg_str(args, "profile").context("Missing required 'profile'")?;
            let (prof_path, prof) = load_profile(&prof_spec)?;
            let port = prof.effective_port(default_port);

            let auto_up = arg_bool(args, "up", true);
            let up_res = if auto_up {
                Some(ensure_session_up(
                    port,
                    prof.session.width,
                    prof.session.height,
                    prof.session.background,
                    prof.session.audio,
                    prof.session.clipboard,
                    25_000,
                )?)
            } else {
                None
            };

            let stopped = if arg_bool(args, "restart", false) {
                let s = stop_profile_processes(port, &prof);
                std::thread::sleep(Duration::from_millis(500));
                Some(s)
            } else {
                None
            };

            let force_deploy = arg_bool(args, "force_deploy", false);
            let deploy_report = if arg_bool(args, "deploy", false) || force_deploy {
                Some(run_deploy(&prof, force_deploy, false)?)
            } else {
                None
            };

            let no_hide_rdp = arg_bool(args, "no_hide_rdp", false);
            let launch_data = unwrap_agent(send_request(
                port,
                &AgentRequest::Launch {
                    exe: prof.app.launch_exe.clone(),
                    args: prof.app.args.clone(),
                    working_dir: prof.app.working_dir.clone(),
                    wait_process: prof.app.target_process.clone(),
                    timeout_ms: prof.app.wait_timeout_ms,
                    run_as_invoker: prof.app.run_as_invoker,
                    hide_rdp: if no_hide_rdp {
                        false
                    } else {
                        prof.app.hide_rdp
                    },
                },
            )?)?;

            Ok(text_result(json!({
                "profile": prof.app.name,
                "profile_path": prof_path.display().to_string(),
                "up": up_res,
                "stopped": stopped,
                "deploy": deploy_report,
                "launch": launch_data,
            })))
        }
        "vink_stop" => {
            let prof_spec = arg_str(args, "profile").context("Missing required 'profile'")?;
            let (_, prof) = load_profile(&prof_spec)?;
            let port = prof.effective_port(default_port);
            let stopped = stop_profile_processes(port, &prof);
            Ok(text_result(json!({
                "profile": prof.app.name,
                "results": stopped,
            })))
        }
        "vink_deploy" => {
            let prof_spec = arg_str(args, "profile").context("Missing required 'profile'")?;
            let (_, prof) = load_profile(&prof_spec)?;
            let report = run_deploy(
                &prof,
                arg_bool(args, "force", false),
                arg_bool(args, "dry_run", false),
            )?;
            Ok(text_result(serde_json::to_value(report)?))
        }
        "vink_logs" => {
            let prof_spec = arg_str(args, "profile").context("Missing required 'profile'")?;
            let (_, prof) = load_profile(&prof_spec)?;
            let tail = arg_u64(args, "tail").unwrap_or(80) as usize;
            let filter = arg_str(args, "file");
            let logs = read_profile_logs(&prof, tail, filter.as_deref());
            Ok(text_result(json!({
                "profile": prof.app.name,
                "files": logs,
            })))
        }
        "vink_launch" => {
            let exe = arg_str(args, "exe").context("Missing required 'exe'")?;
            let launch_args: Vec<String> = args
                .get("args")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let data = unwrap_agent(send_request(
                default_port,
                &AgentRequest::Launch {
                    exe,
                    args: launch_args,
                    working_dir: arg_str(args, "cwd"),
                    wait_process: arg_str(args, "wait_process"),
                    timeout_ms: arg_u64(args, "timeout_ms").unwrap_or(30_000),
                    run_as_invoker: arg_bool(args, "run_as_invoker", false),
                    hide_rdp: arg_bool(args, "hide_rdp", true),
                },
            )?)?;
            Ok(text_result(data))
        }
        "vink_exec" => {
            let command = arg_str(args, "command").context("Missing required 'command'")?;
            let shell = parse_exec_shell(arg_str(args, "shell").as_deref());
            let data = unwrap_agent(send_request(
                default_port,
                &AgentRequest::Exec {
                    command,
                    shell,
                    working_dir: arg_str(args, "cwd"),
                    timeout_ms: arg_u64(args, "timeout_ms").unwrap_or(30_000),
                },
            )?)?;
            Ok(text_result(data))
        }
        "vink_windows" => {
            let all = arg_bool(args, "all", false);
            let data = unwrap_agent(send_request(
                default_port,
                &AgentRequest::Windows { only_visible: !all },
            )?)?;
            Ok(text_result(data))
        }
        "vink_focus" => {
            let prof = load_optional_profile(arg_str(args, "profile").as_deref())?;
            let port = prof
                .as_ref()
                .map(|p| p.effective_port(default_port))
                .unwrap_or(default_port);
            let proc_name = arg_str(args, "process")
                .or_else(|| prof.as_ref().and_then(|p| p.app.target_process.clone()));
            let data = unwrap_agent(send_request(
                port,
                &AgentRequest::Focus {
                    hwnd: arg_isize(args, "hwnd"),
                    process_name: proc_name,
                    title_contains: arg_str(args, "title"),
                },
            )?)?;
            Ok(text_result(data))
        }
        "vink_wait_window" => {
            let prof = load_optional_profile(arg_str(args, "profile").as_deref())?;
            let port = prof
                .as_ref()
                .map(|p| p.effective_port(default_port))
                .unwrap_or(default_port);
            let proc_name = arg_str(args, "process")
                .or_else(|| prof.as_ref().and_then(|p| p.app.target_process.clone()));
            let data = unwrap_agent(send_request(
                port,
                &AgentRequest::WaitWindow {
                    process_name: proc_name,
                    title_contains: arg_str(args, "title"),
                    gone: arg_bool(args, "gone", false),
                    timeout_ms: arg_u64(args, "timeout_ms").unwrap_or(15_000),
                },
            )?)?;
            Ok(text_result(data))
        }
        "vink_process_status" => {
            let prof = load_optional_profile(arg_str(args, "profile").as_deref())?;
            let port = prof
                .as_ref()
                .map(|p| p.effective_port(default_port))
                .unwrap_or(default_port);
            let proc_name = arg_str(args, "process")
                .or_else(|| prof.as_ref().and_then(|p| p.app.target_process.clone()));
            let data = unwrap_agent(send_request(
                port,
                &AgentRequest::ProcessStatus {
                    pid: arg_u64(args, "pid").map(|n| n as u32),
                    process_name: proc_name,
                },
            )?)?;
            Ok(text_result(data))
        }
        "vink_screenshot" => {
            let prof = load_optional_profile(arg_str(args, "profile").as_deref())?;
            let port = prof
                .as_ref()
                .map(|p| p.effective_port(default_port))
                .unwrap_or(default_port);
            let proc_name = arg_str(args, "process")
                .or_else(|| prof.as_ref().and_then(|p| p.app.target_process.clone()));
            let client_area = args
                .get("client_area")
                .and_then(|v| v.as_bool())
                .unwrap_or_else(|| {
                    prof.as_ref()
                        .map(|p| p.capture.client_area)
                        .unwrap_or(false)
                });
            let max_width = arg_u64(args, "max_width")
                .map(|n| n as u32)
                .or_else(|| prof.as_ref().and_then(|p| p.capture.max_width))
                .or(Some(1024));
            let method = parse_capture_method(arg_str(args, "method").as_deref());

            let out_path = match arg_str(args, "out_path") {
                Some(p) => p,
                None => {
                    let dir = std::env::temp_dir().join("vink").join("mcp_frames");
                    let _ = std::fs::create_dir_all(&dir);
                    let ts = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_millis())
                        .unwrap_or(0);
                    dir.join(format!("frame_{ts}.png"))
                        .to_string_lossy()
                        .into_owned()
                }
            };

            let data = unwrap_agent(send_request(
                port,
                &AgentRequest::Screenshot {
                    out_path: out_path.clone(),
                    hwnd: arg_isize(args, "hwnd"),
                    process_name: proc_name,
                    title_contains: arg_str(args, "title"),
                    client_area,
                    max_width,
                    method,
                },
            )?)?;

            let png_bytes = std::fs::read(&out_path)
                .with_context(|| format!("Failed reading captured screenshot at {out_path}"))?;
            let b64 = base64_encode(&png_bytes);

            Ok(json!({
                "content": [
                    {
                        "type": "image",
                        "data": b64,
                        "mimeType": "image/png",
                    },
                    {
                        "type": "text",
                        "text": serde_json::to_string_pretty(&data).unwrap_or_default(),
                    }
                ],
                "isError": false,
            }))
        }
        "vink_key" => {
            let prof = load_optional_profile(arg_str(args, "profile").as_deref())?;
            let port = prof
                .as_ref()
                .map(|p| p.effective_port(default_port))
                .unwrap_or(default_port);
            let proc_name = arg_str(args, "process")
                .or_else(|| prof.as_ref().and_then(|p| p.app.target_process.clone()));
            let keys: Vec<String> = args
                .get("keys")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            if keys.is_empty() {
                bail!("'keys' array must contain at least one key name");
            }
            let data = unwrap_agent(send_request(
                port,
                &AgentRequest::Key {
                    keys,
                    hold_ms: arg_u64(args, "hold_ms").unwrap_or(80),
                    delay_ms: arg_u64(args, "delay_ms").unwrap_or(80),
                    focus_process: proc_name,
                },
            )?)?;
            Ok(text_result(data))
        }
        "vink_type" => {
            let text = arg_str(args, "text").context("Missing required 'text'")?;
            let prof = load_optional_profile(arg_str(args, "profile").as_deref())?;
            let port = prof
                .as_ref()
                .map(|p| p.effective_port(default_port))
                .unwrap_or(default_port);
            let proc_name = arg_str(args, "process")
                .or_else(|| prof.as_ref().and_then(|p| p.app.target_process.clone()));
            let data = unwrap_agent(send_request(
                port,
                &AgentRequest::TypeText {
                    text,
                    hold_ms: arg_u64(args, "hold_ms").unwrap_or(20),
                    delay_ms: arg_u64(args, "delay_ms").unwrap_or(25),
                    focus_process: proc_name,
                },
            )?)?;
            Ok(text_result(data))
        }
        "vink_mouse_move" => {
            let x = arg_i32(args, "x").context("Missing required 'x'")?;
            let y = arg_i32(args, "y").context("Missing required 'y'")?;
            let prof = load_optional_profile(arg_str(args, "profile").as_deref())?;
            let port = prof
                .as_ref()
                .map(|p| p.effective_port(default_port))
                .unwrap_or(default_port);
            let proc_name = arg_str(args, "process")
                .or_else(|| prof.as_ref().and_then(|p| p.app.target_process.clone()));
            let client_area = args
                .get("client_area")
                .and_then(|v| v.as_bool())
                .unwrap_or_else(|| {
                    prof.as_ref()
                        .map(|p| p.capture.client_area)
                        .unwrap_or(false)
                });
            let data = unwrap_agent(send_request(
                port,
                &AgentRequest::MouseMove {
                    x,
                    y,
                    relative_to_process: proc_name,
                    relative_to_hwnd: arg_isize(args, "hwnd"),
                    client_area,
                },
            )?)?;
            Ok(text_result(data))
        }
        "vink_click" => {
            let x = arg_i32(args, "x").context("Missing required 'x'")?;
            let y = arg_i32(args, "y").context("Missing required 'y'")?;
            let prof = load_optional_profile(arg_str(args, "profile").as_deref())?;
            let port = prof
                .as_ref()
                .map(|p| p.effective_port(default_port))
                .unwrap_or(default_port);
            let proc_name = arg_str(args, "process")
                .or_else(|| prof.as_ref().and_then(|p| p.app.target_process.clone()));
            let client_area = args
                .get("client_area")
                .and_then(|v| v.as_bool())
                .unwrap_or_else(|| {
                    prof.as_ref()
                        .map(|p| p.capture.client_area)
                        .unwrap_or(false)
                });
            let data = unwrap_agent(send_request(
                port,
                &AgentRequest::Click {
                    x,
                    y,
                    button: parse_mouse_button(arg_str(args, "button").as_deref()),
                    double: arg_bool(args, "double", false),
                    relative_to_process: proc_name,
                    relative_to_hwnd: arg_isize(args, "hwnd"),
                    client_area,
                    hold_ms: arg_u64(args, "hold_ms").unwrap_or(60),
                },
            )?)?;
            Ok(text_result(data))
        }
        "vink_drag" => {
            let x1 = arg_i32(args, "x1").context("Missing required 'x1'")?;
            let y1 = arg_i32(args, "y1").context("Missing required 'y1'")?;
            let x2 = arg_i32(args, "x2").context("Missing required 'x2'")?;
            let y2 = arg_i32(args, "y2").context("Missing required 'y2'")?;
            let prof = load_optional_profile(arg_str(args, "profile").as_deref())?;
            let port = prof
                .as_ref()
                .map(|p| p.effective_port(default_port))
                .unwrap_or(default_port);
            let proc_name = arg_str(args, "process")
                .or_else(|| prof.as_ref().and_then(|p| p.app.target_process.clone()));
            let client_area = args
                .get("client_area")
                .and_then(|v| v.as_bool())
                .unwrap_or_else(|| {
                    prof.as_ref()
                        .map(|p| p.capture.client_area)
                        .unwrap_or(false)
                });
            let data = unwrap_agent(send_request(
                port,
                &AgentRequest::Drag {
                    x1,
                    y1,
                    x2,
                    y2,
                    button: parse_mouse_button(arg_str(args, "button").as_deref()),
                    steps: arg_u64(args, "steps").unwrap_or(15) as u32,
                    duration_ms: arg_u64(args, "duration_ms").unwrap_or(250),
                    relative_to_process: proc_name,
                    relative_to_hwnd: arg_isize(args, "hwnd"),
                    client_area,
                },
            )?)?;
            Ok(text_result(data))
        }
        "vink_scroll" => {
            let delta = arg_i32(args, "delta").context("Missing required 'delta'")?;
            let prof = load_optional_profile(arg_str(args, "profile").as_deref())?;
            let port = prof
                .as_ref()
                .map(|p| p.effective_port(default_port))
                .unwrap_or(default_port);
            let proc_name = arg_str(args, "process")
                .or_else(|| prof.as_ref().and_then(|p| p.app.target_process.clone()));
            let client_area = args
                .get("client_area")
                .and_then(|v| v.as_bool())
                .unwrap_or_else(|| {
                    prof.as_ref()
                        .map(|p| p.capture.client_area)
                        .unwrap_or(false)
                });
            let data = unwrap_agent(send_request(
                port,
                &AgentRequest::Scroll {
                    delta,
                    horizontal: arg_bool(args, "horizontal", false),
                    x: arg_i32(args, "x"),
                    y: arg_i32(args, "y"),
                    relative_to_process: proc_name,
                    relative_to_hwnd: arg_isize(args, "hwnd"),
                    client_area,
                },
            )?)?;
            Ok(text_result(data))
        }
        "vink_kill" => {
            let data = unwrap_agent(send_request(
                default_port,
                &AgentRequest::Kill {
                    pid: arg_u64(args, "pid").map(|n| n as u32),
                    process_name: arg_str(args, "process"),
                },
            )?)?;
            Ok(text_result(data))
        }
        "vink_preview" => {
            let action = match arg_str(args, "action")
                .unwrap_or_else(|| "status".into())
                .to_lowercase()
                .as_str()
            {
                "show" => PreviewAction::Show,
                "hide" => PreviewAction::Hide,
                "toggle" => PreviewAction::Toggle,
                _ => PreviewAction::Status,
            };
            Ok(text_result(control_preview(action)?))
        }
        "vink_shutdown" => {
            let keep = arg_bool(args, "keep_session", false);
            Ok(text_result(shutdown_session(default_port, keep)))
        }
        other => bail!("Unknown MCP tool '{other}'"),
    }
}

pub fn handle_jsonrpc_message(msg: &Value, default_port: u16) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

    // Notifications (no `id`) do not receive a JSON-RPC response.
    let req_id = id?;

    let response = match method {
        "initialize" => {
            let client_ver = params
                .get("protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or(SUPPORTED_PROTOCOL_VERSION);
            json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": client_ver,
                    "capabilities": {
                        "tools": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": "vink",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "instructions": "Use vink_up or vink_run to start and automate Windows GPU apps/games inside an isolated Child Session without disturbing the user's primary desktop. Call vink_screenshot to inspect rendered frames inline."
                }
            })
        }
        "ping" => json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {}
        }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": list_tools_payload()
        }),
        "tools/call" => {
            let tool_name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let tool_args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match execute_tool(tool_name, &tool_args, default_port) {
                Ok(result) => json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": result,
                }),
                Err(e) => json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{
                            "type": "text",
                            "text": format!("{e:#}"),
                        }],
                        "isError": true,
                    }
                }),
            }
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {
                "code": -32601,
                "message": format!("Method not found: {method}"),
            }
        }),
    };

    Some(response)
}

pub fn run_mcp_stdio_server(default_port: u16) -> Result<()> {
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();

    for line in stdin.lock().lines() {
        let line = line.context("Failed reading JSON-RPC line from stdin")?;
        let trimmed = line.trim().trim_start_matches('\u{FEFF}').trim();
        if trimmed.is_empty() {
            continue;
        }

        let resp = match serde_json::from_str::<Value>(trimmed) {
            Ok(val) => handle_jsonrpc_message(&val, default_port),
            Err(e) => Some(json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": {
                    "code": -32700,
                    "message": format!("Parse error: {e}"),
                }
            })),
        };

        if let Some(reply) = resp {
            let serialized = serde_json::to_string(&reply)?;
            writeln!(stdout, "{serialized}")?;
            stdout.flush()?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_encodes_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn mcp_initialize_and_tools_list_work() {
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        });
        let init_resp = handle_jsonrpc_message(&init_req, 47291).unwrap();
        assert_eq!(init_resp["id"], 1);
        assert_eq!(init_resp["result"]["serverInfo"]["name"], "vink");

        // Notifications must not emit a response.
        let notif = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        assert!(handle_jsonrpc_message(&notif, 47291).is_none());

        let list_req = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" });
        let list_resp = handle_jsonrpc_message(&list_req, 47291).unwrap();
        let tools = list_resp["result"]["tools"].as_array().unwrap();
        assert!(tools.len() >= 20);
        assert!(tools.iter().any(|t| t["name"] == "vink_screenshot"));
        assert!(tools.iter().any(|t| t["name"] == "vink_exec"));
        assert!(tools.iter().any(|t| t["name"] == "vink_run"));
    }

    #[test]
    fn mcp_calls_vink_profiles_successfully() {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "vink_profiles",
                "arguments": {}
            }
        });
        let resp = handle_jsonrpc_message(&req, 47291).unwrap();
        assert_eq!(resp["result"]["isError"], false);
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("fl27"));
    }
}
