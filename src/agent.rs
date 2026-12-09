use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, GetWindowRect, SM_CXSCREEN, SM_CYSCREEN,
};

use crate::capture::capture_to_png;
use crate::input::{
    send_key_sequence, send_mouse_click, send_mouse_drag, send_mouse_move, send_mouse_scroll,
    send_unicode_text,
};
use crate::process::{
    exec_command, find_window, focus_window, kill_process, launch_app, list_windows,
    query_process_status, wait_for_window, window_client_screen_rect,
};
use crate::protocol::{
    AgentRequest, AgentResponse, AgentStatus, PROTOCOL_VERSION, RequestEnvelope, RequestEnvelopeRef,
};
use crate::setup::{
    active_console_session_id, child_session_id, current_session_id, enumerate_gpu_adapters,
    is_current_process_elevated,
};
use crate::transport::{PipeAccess, PipeClient, PipeConnection, PipeListener, pipe_name};

/// Settings an agent applies to every request.
#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub port: u16,
    pub allow_console_input: bool,
    pub only_child_session: bool,
    pub allow_exec: bool,
    pub admin_clients_only: bool,
    /// Launch only administrator-allowed apps (elevated agent, standard clients).
    pub restrict_launch: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ExecFlags {
    pub disable_exec: bool,
    pub allow_exec: bool,
}

impl AgentConfig {
    /// Applies the elevated-agent policy (see `policy.rs`) to the CLI flags.
    pub fn resolve(
        port: u16,
        allow_console_input: bool,
        only_child_session: bool,
        exec: ExecFlags,
        admin_clients_only: bool,
        elevated: bool,
    ) -> Self {
        let serves_standard_clients_elevated = elevated && !admin_clients_only;
        let allow_exec = if serves_standard_clients_elevated {
            exec.allow_exec && !exec.disable_exec
        } else {
            !exec.disable_exec
        };
        Self {
            port,
            allow_console_input,
            only_child_session,
            allow_exec,
            admin_clients_only,
            restrict_launch: serves_standard_clients_elevated,
        }
    }
}

fn build_agent_status() -> AgentStatus {
    let session_id = current_session_id();
    let console_session_id = active_console_session_id();
    let child_sid = child_session_id();
    let is_isolated_session = session_id != console_session_id && session_id != u32::MAX;
    let elevated = is_current_process_elevated();
    let (screen_width, screen_height) =
        unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    AgentStatus {
        pid: unsafe { GetCurrentProcessId() },
        session_id,
        console_session_id,
        child_session_id: child_sid,
        is_isolated_session,
        elevated,
        gpu_adapters: enumerate_gpu_adapters(),
        screen_width,
        screen_height,
        vink_version: env!("CARGO_PKG_VERSION").to_string(),
        protocol_version: PROTOCOL_VERSION,
        exec_enabled: None,
        launch_restricted: None,
    }
}

fn ensure_safe_for_input(allow_console_input: bool) -> Result<()> {
    let sid = current_session_id();
    let console_sid = active_console_session_id();
    if sid == console_sid && !allow_console_input {
        bail!(
            "Safety guard blocked input: vink agent is running in the active console session ({sid}), not an isolated Child Session. Launch agent inside the Child Session (or pass --allow-console-input for local debugging)."
        );
    }
    Ok(())
}

/// Focuses the main window of `process` before keyboard input. Fails, so no
/// keys are sent, when that window does not exist or cannot be focused.
fn focus_process_window(process: &str) -> Result<()> {
    let Some(win) = find_window(None, Some(process), None) else {
        bail!("No window of process {process} found; keys were not sent");
    };
    focus_window(win.hwnd)?;
    std::thread::sleep(Duration::from_millis(30));
    Ok(())
}

fn resolve_relative_rect(
    hwnd: Option<isize>,
    process_name: Option<&str>,
    client_area: bool,
    focus: bool,
) -> Result<Option<RECT>> {
    if hwnd.is_none() && process_name.is_none() {
        return Ok(None);
    }
    let Some(win) = find_window(hwnd, process_name, None) else {
        bail!("Target window for relative mouse coordinates not found");
    };
    if focus {
        let _ = focus_window(win.hwnd);
        std::thread::sleep(Duration::from_millis(50));
    }
    let rect = if client_area {
        window_client_screen_rect(win.hwnd)?
    } else {
        unsafe {
            let mut r = RECT::default();
            GetWindowRect(HWND(win.hwnd as *mut _), &mut r).context("GetWindowRect failed")?;
            r
        }
    };
    Ok(Some(rect))
}

struct AgentState {
    config: AgentConfig,
    /// Serializes requests that drive the session (input, launch, capture).
    busy: Mutex<()>,
}

pub fn run_agent_server(config: AgentConfig) -> Result<()> {
    let sid = current_session_id();
    let console_sid = active_console_session_id();
    if config.only_child_session && sid == console_sid {
        return Ok(());
    }

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let name = pipe_name(config.port)?;
    let access = if config.admin_clients_only {
        PipeAccess::AdminsOnly
    } else {
        PipeAccess::CurrentUser
    };
    let mut listener = PipeListener::bind(&name, access)?;

    let status = build_agent_status();
    eprintln!(
        "[vink-agent] Listening on {name} | PID={} | Session={} | ConsoleSession={} | Isolated={} | Elevated={} | Screen={}x{}",
        status.pid,
        status.session_id,
        status.console_session_id,
        status.is_isolated_session,
        status.elevated,
        status.screen_width,
        status.screen_height,
    );
    for adapter in &status.gpu_adapters {
        eprintln!("[vink-agent] DXGI Adapter: {adapter}");
    }

    let state = Arc::new(AgentState {
        config,
        busy: Mutex::new(()),
    });
    loop {
        match listener.accept() {
            Ok(conn) => {
                let state = Arc::clone(&state);
                // One thread per client, so a client that never sends a request
                // cannot block the others.
                std::thread::spawn(move || {
                    if let Err(e) = handle_connection(conn, &state) {
                        eprintln!("[vink-agent] Connection error: {e:#}");
                    }
                });
            }
            Err(e) => {
                eprintln!("[vink-agent] Accept error: {e:#}");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// Parses one request line and checks that the client speaks this protocol.
pub fn decode_request(line: &str) -> Result<AgentRequest, AgentResponse> {
    let env = serde_json::from_str::<RequestEnvelope>(line.trim())
        .map_err(|e| AgentResponse::err(format!("Invalid JSON request: {e}")))?;
    if env.v != PROTOCOL_VERSION {
        return Err(AgentResponse::err(format!(
            "Protocol mismatch: this vink-agent ({}) speaks protocol {PROTOCOL_VERSION}, the client sent {}. Restart the session with `vink shutdown` and `vink up` so both run the same vink version.",
            env!("CARGO_PKG_VERSION"),
            env.v
        )));
    }
    Ok(env.req)
}

fn handle_connection(mut conn: PipeConnection, state: &AgentState) -> Result<()> {
    let line = conn.read_line()?;
    if line.is_empty() {
        return Ok(());
    }

    let mut shutdown = false;
    let response = match decode_request(&line) {
        Ok(req) => {
            shutdown = matches!(req, AgentRequest::Shutdown);
            if matches!(req, AgentRequest::Ping | AgentRequest::Status) {
                handle_request(req, &state.config)
            } else {
                let _guard = state.busy.lock().unwrap_or_else(|p| p.into_inner());
                handle_request(req, &state.config)
            }
        }
        Err(resp) => resp,
    };

    conn.write_line(&serde_json::to_string(&response)?)?;
    if shutdown {
        eprintln!("[vink-agent] Shutting down.");
        std::process::exit(0);
    }
    Ok(())
}

fn handle_request(req: AgentRequest, config: &AgentConfig) -> AgentResponse {
    let allow_console_input = config.allow_console_input;
    let allow_exec = config.allow_exec;
    match req {
        AgentRequest::Ping => AgentResponse::ok(serde_json::json!({ "pong": true })),
        AgentRequest::Status => {
            let mut status = build_agent_status();
            status.exec_enabled = Some(config.allow_exec);
            status.launch_restricted = Some(config.restrict_launch);
            AgentResponse::ok(status)
        }
        AgentRequest::Windows { only_visible } => AgentResponse::ok(list_windows(only_visible)),
        AgentRequest::Launch {
            exe,
            args,
            working_dir,
            wait_process,
            timeout_ms,
            run_as_invoker,
            hide_rdp,
        } => {
            // Held until the process exists, so the checked file is the one launched.
            let guard = if config.restrict_launch {
                match crate::policy::check_launch_allowed(
                    std::path::Path::new(&exe),
                    &args,
                    working_dir.as_deref(),
                ) {
                    Ok(g) => Some(g),
                    Err(e) => return AgentResponse::err(format!("{e:#}")),
                }
            } else {
                None
            };
            let exe = guard.as_ref().map_or(exe.as_str(), |g| g.path.as_str());
            match launch_app(
                exe,
                &args,
                working_dir.as_deref(),
                wait_process.as_deref(),
                timeout_ms,
                run_as_invoker,
                hide_rdp,
            ) {
                Ok(res) => AgentResponse::ok(res),
                Err(e) => AgentResponse::err(format!("{e:#}")),
            }
        }
        AgentRequest::Exec {
            command,
            shell,
            working_dir,
            timeout_ms,
        } => {
            if !allow_exec {
                return AgentResponse::err(if config.restrict_launch {
                    "`exec` is disabled on this elevated vink-agent because standard processes can reach it. Register it with `vink autostart install --elevated --allow-exec` (or `--admin-clients-only`) to enable it; Windows asks for administrator approval."
                } else {
                    "Remote `exec` is disabled on this vink-agent (--disable-exec)."
                });
            }
            match exec_command(&command, shell, working_dir.as_deref(), timeout_ms) {
                Ok(res) => AgentResponse::ok(res),
                Err(e) => AgentResponse::err(format!("{e:#}")),
            }
        }
        AgentRequest::Focus {
            hwnd,
            process_name,
            title_contains,
        } => {
            if let Err(e) = ensure_safe_for_input(allow_console_input) {
                return AgentResponse::err(format!("{e:#}"));
            }
            let Some(win) = find_window(hwnd, process_name.as_deref(), title_contains.as_deref())
            else {
                return AgentResponse::err("No matching window found");
            };
            match focus_window(win.hwnd) {
                Ok(()) => AgentResponse::ok(win),
                Err(e) => AgentResponse::err(format!("{e:#}")),
            }
        }
        AgentRequest::WaitWindow {
            process_name,
            title_contains,
            gone,
            timeout_ms,
        } => match wait_for_window(
            process_name.as_deref(),
            title_contains.as_deref(),
            gone,
            timeout_ms,
        ) {
            Ok(Some(win)) => AgentResponse::ok(serde_json::json!({ "found": true, "window": win })),
            Ok(None) => AgentResponse::ok(serde_json::json!({ "gone": true })),
            Err(e) => AgentResponse::err(format!("{e:#}")),
        },
        AgentRequest::ProcessStatus { pid, process_name } => {
            match query_process_status(pid, process_name.as_deref()) {
                Ok(res) => AgentResponse::ok(res),
                Err(e) => AgentResponse::err(format!("{e:#}")),
            }
        }
        AgentRequest::Screenshot {
            out_path,
            inline,
            hwnd,
            process_name,
            title_contains,
            client_area,
            max_width,
            method,
        } => {
            let resolved_hwnd = if hwnd.is_some()
                || process_name.is_some()
                || title_contains.is_some()
            {
                match find_window(hwnd, process_name.as_deref(), title_contains.as_deref()) {
                    Some(w) => Some(w.hwnd),
                    None => return AgentResponse::err("No matching window found for screenshot"),
                }
            } else {
                None
            };

            // A file written by an elevated agent at a path a standard client
            // chose could overwrite protected files (through a junction, for
            // example), so such an agent only returns the PNG.
            if !inline && config.restrict_launch {
                return AgentResponse::err(
                    "This elevated vink-agent does not write files for standard clients; it returns screenshots inline. Update vink on the client side (the CLI or MCP server) to the agent's version.",
                );
            }
            let out = (!inline).then_some(out_path.as_str());
            match capture_to_png(out, resolved_hwnd, client_area, max_width, method) {
                Ok(res) => AgentResponse::ok(res),
                Err(e) => AgentResponse::err(format!("{e:#}")),
            }
        }
        AgentRequest::Key {
            keys,
            hold_ms,
            delay_ms,
            focus_process,
        } => {
            if let Err(e) = ensure_safe_for_input(allow_console_input) {
                return AgentResponse::err(format!("{e:#}"));
            }
            if let Some(proc_name) = focus_process.as_deref()
                && let Err(e) = focus_process_window(proc_name)
            {
                return AgentResponse::err(format!("{e:#}"));
            }
            match send_key_sequence(&keys, hold_ms, delay_ms) {
                Ok(()) => AgentResponse::ok(serde_json::json!({ "sent": keys })),
                Err(e) => AgentResponse::err(format!("{e:#}")),
            }
        }
        AgentRequest::TypeText {
            text,
            hold_ms,
            delay_ms,
            focus_process,
        } => {
            if let Err(e) = ensure_safe_for_input(allow_console_input) {
                return AgentResponse::err(format!("{e:#}"));
            }
            if let Some(proc_name) = focus_process.as_deref()
                && let Err(e) = focus_process_window(proc_name)
            {
                return AgentResponse::err(format!("{e:#}"));
            }
            match send_unicode_text(&text, hold_ms, delay_ms) {
                Ok(chars) => AgentResponse::ok(serde_json::json!({ "typed_chars": chars })),
                Err(e) => AgentResponse::err(format!("{e:#}")),
            }
        }
        AgentRequest::MouseMove {
            x,
            y,
            relative_to_process,
            relative_to_hwnd,
            client_area,
        } => {
            if let Err(e) = ensure_safe_for_input(allow_console_input) {
                return AgentResponse::err(format!("{e:#}"));
            }
            let relative_rect = match resolve_relative_rect(
                relative_to_hwnd,
                relative_to_process.as_deref(),
                client_area,
                false,
            ) {
                Ok(r) => r,
                Err(e) => return AgentResponse::err(format!("{e:#}")),
            };
            match send_mouse_move(x, y, relative_rect) {
                Ok((sx, sy)) => {
                    AgentResponse::ok(serde_json::json!({ "screen_x": sx, "screen_y": sy }))
                }
                Err(e) => AgentResponse::err(format!("{e:#}")),
            }
        }
        AgentRequest::Click {
            x,
            y,
            button,
            double,
            relative_to_process,
            relative_to_hwnd,
            client_area,
            hold_ms,
        } => {
            if let Err(e) = ensure_safe_for_input(allow_console_input) {
                return AgentResponse::err(format!("{e:#}"));
            }
            let relative_rect = match resolve_relative_rect(
                relative_to_hwnd,
                relative_to_process.as_deref(),
                client_area,
                true,
            ) {
                Ok(r) => r,
                Err(e) => return AgentResponse::err(format!("{e:#}")),
            };
            match send_mouse_click(x, y, button, double, relative_rect, hold_ms) {
                Ok((sx, sy)) => {
                    AgentResponse::ok(serde_json::json!({ "screen_x": sx, "screen_y": sy }))
                }
                Err(e) => AgentResponse::err(format!("{e:#}")),
            }
        }
        AgentRequest::Drag {
            x1,
            y1,
            x2,
            y2,
            button,
            steps,
            duration_ms,
            relative_to_process,
            relative_to_hwnd,
            client_area,
        } => {
            if let Err(e) = ensure_safe_for_input(allow_console_input) {
                return AgentResponse::err(format!("{e:#}"));
            }
            let relative_rect = match resolve_relative_rect(
                relative_to_hwnd,
                relative_to_process.as_deref(),
                client_area,
                true,
            ) {
                Ok(r) => r,
                Err(e) => return AgentResponse::err(format!("{e:#}")),
            };
            match send_mouse_drag(
                (x1, y1),
                (x2, y2),
                button,
                steps,
                duration_ms,
                relative_rect,
            ) {
                Ok(((sx1, sy1), (sx2, sy2))) => AgentResponse::ok(serde_json::json!({
                    "from": [sx1, sy1],
                    "to": [sx2, sy2],
                })),
                Err(e) => AgentResponse::err(format!("{e:#}")),
            }
        }
        AgentRequest::Scroll {
            delta,
            horizontal,
            x,
            y,
            relative_to_process,
            relative_to_hwnd,
            client_area,
        } => {
            if let Err(e) = ensure_safe_for_input(allow_console_input) {
                return AgentResponse::err(format!("{e:#}"));
            }
            let relative_rect = match resolve_relative_rect(
                relative_to_hwnd,
                relative_to_process.as_deref(),
                client_area,
                false,
            ) {
                Ok(r) => r,
                Err(e) => return AgentResponse::err(format!("{e:#}")),
            };
            let pos = match (x, y) {
                (Some(px), Some(py)) => Some((px, py)),
                _ => None,
            };
            match send_mouse_scroll(delta, horizontal, pos, relative_rect) {
                Ok(moved) => AgentResponse::ok(serde_json::json!({
                    "delta": delta,
                    "horizontal": horizontal,
                    "at": moved,
                })),
                Err(e) => AgentResponse::err(format!("{e:#}")),
            }
        }
        AgentRequest::Kill { pid, process_name } => {
            match kill_process(pid, process_name.as_deref()) {
                Ok(killed) => AgentResponse::ok(serde_json::json!({ "killed_pids": killed })),
                Err(e) => AgentResponse::err(format!("{e:#}")),
            }
        }
        AgentRequest::UiTree {
            hwnd,
            process_name,
            title_contains,
            name,
            control_type,
            max_depth,
            max_nodes,
        } => {
            let Some(win) = find_window(hwnd, process_name.as_deref(), title_contains.as_deref())
            else {
                return AgentResponse::err("No matching window found for ui_tree");
            };
            let query = crate::uia::UiQuery {
                name,
                control_type,
                exact: false,
            };
            match crate::uia::tree(win.hwnd, &query, max_depth, max_nodes) {
                Ok(v) => AgentResponse::ok(v),
                Err(e) => AgentResponse::err(format!("{e:#}")),
            }
        }
        AgentRequest::UiAct {
            hwnd,
            process_name,
            title_contains,
            name,
            control_type,
            exact,
            action,
            value,
        } => {
            if let Err(e) = ensure_safe_for_input(allow_console_input) {
                return AgentResponse::err(format!("{e:#}"));
            }
            let Some(win) = find_window(hwnd, process_name.as_deref(), title_contains.as_deref())
            else {
                return AgentResponse::err("No matching window found for ui_act");
            };
            let query = crate::uia::UiQuery {
                name,
                control_type,
                exact,
            };
            match crate::uia::act(win.hwnd, &query, action, value.as_deref()) {
                Ok(v) => AgentResponse::ok(v),
                Err(e) => AgentResponse::err(format!("{e:#}")),
            }
        }
        AgentRequest::Shutdown => AgentResponse::ok(serde_json::json!({ "shutting_down": true })),
    }
}

pub fn send_request(port: u16, req: &AgentRequest) -> Result<AgentResponse> {
    send_request_with_timeout(port, req, Duration::from_secs(3))
}

pub fn send_request_with_timeout(
    port: u16,
    req: &AgentRequest,
    connect_timeout: Duration,
) -> Result<AgentResponse> {
    let name = pipe_name(port)?;
    let mut client = PipeClient::connect(&name, connect_timeout).with_context(|| {
        format!("Could not connect to vink agent on {name}. Is the session running (`vink up`)?")
    })?;
    let read_timeout = match req {
        AgentRequest::Exec { timeout_ms, .. }
        | AgentRequest::Launch { timeout_ms, .. }
        | AgentRequest::WaitWindow { timeout_ms, .. } => {
            Duration::from_millis(timeout_ms.saturating_add(15_000)).max(Duration::from_secs(60))
        }
        _ => Duration::from_secs(60),
    };
    let payload = serde_json::to_string(&RequestEnvelopeRef {
        v: PROTOCOL_VERSION,
        req,
    })?;
    client.write_line(&payload, Duration::from_secs(10))?;
    let line = client
        .read_line(read_timeout)
        .context("Failed reading response from vink agent")?;

    let resp: AgentResponse = serde_json::from_str(line.trim())
        .with_context(|| format!("Invalid JSON response from agent: {line}"))?;
    if matches!(resp, AgentResponse::Ok { .. }) {
        crate::recorder::record(port, req);
    }
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_versioned_requests() {
        let req = decode_request(r#"{"v":2,"op":"ping"}"#).unwrap();
        assert!(matches!(req, AgentRequest::Ping));
    }

    #[test]
    fn rejects_unversioned_or_mismatched_requests() {
        for line in [r#"{"op":"ping"}"#, r#"{"v":99,"op":"ping"}"#] {
            match decode_request(line) {
                Err(AgentResponse::Error { message }) => {
                    assert!(message.contains("Protocol mismatch"), "{message}")
                }
                other => panic!("expected a protocol error, got {other:?}"),
            }
        }
    }

    #[test]
    fn rejects_http_requests() {
        assert!(decode_request("POST / HTTP/1.1").is_err());
    }
}

#[cfg(test)]
mod policy_tests {
    use super::*;

    fn resolve(exec: ExecFlags, admin_only: bool, elevated: bool) -> AgentConfig {
        AgentConfig::resolve(1, false, false, exec, admin_only, elevated)
    }

    #[test]
    fn standard_agent_keeps_exec_unless_disabled() {
        let c = resolve(ExecFlags::default(), false, false);
        assert!(c.allow_exec && !c.restrict_launch);
        let c = resolve(
            ExecFlags {
                disable_exec: true,
                allow_exec: false,
            },
            false,
            false,
        );
        assert!(!c.allow_exec);
    }

    #[test]
    fn elevated_agent_for_standard_clients_is_restricted() {
        let c = resolve(ExecFlags::default(), false, true);
        assert!(!c.allow_exec && c.restrict_launch);
        let c = resolve(
            ExecFlags {
                disable_exec: false,
                allow_exec: true,
            },
            false,
            true,
        );
        assert!(c.allow_exec && c.restrict_launch);
    }

    #[test]
    fn restricted_agent_never_writes_screenshot_files() {
        let c = resolve(ExecFlags::default(), false, true);
        let dir = std::env::temp_dir().join(format!("vink_no_write_{}", std::process::id()));
        let out = dir.join("planted.png");
        let res = handle_request(
            AgentRequest::Screenshot {
                out_path: out.display().to_string(),
                inline: false,
                hwnd: None,
                process_name: None,
                title_contains: None,
                client_area: false,
                max_width: Some(64),
                method: crate::protocol::CaptureMethod::Gdi,
            },
            &c,
        );
        match res {
            AgentResponse::Error { message } => assert!(message.contains("inline"), "{message}"),
            AgentResponse::Ok { .. } => panic!("restricted agent wrote a screenshot file"),
        }
        assert!(!out.exists());
    }

    #[test]
    fn elevated_agent_for_admins_only_is_unrestricted() {
        let c = resolve(ExecFlags::default(), true, true);
        assert!(c.allow_exec && !c.restrict_launch);
    }
}
