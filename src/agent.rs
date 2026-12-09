use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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
use crate::protocol::{AgentRequest, AgentResponse, AgentStatus};
use crate::setup::{
    active_console_session_id, child_session_id, current_session_id, enumerate_gpu_adapters,
    is_current_process_elevated,
};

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

pub fn run_agent_server(
    port: u16,
    allow_console_input: bool,
    only_child_session: bool,
    allow_exec: bool,
) -> Result<()> {
    let sid = current_session_id();
    let console_sid = active_console_session_id();
    if only_child_session && sid == console_sid {
        return Ok(());
    }

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let addr = format!("127.0.0.1:{port}");
    let listener =
        TcpListener::bind(&addr).with_context(|| format!("Failed to bind vink agent on {addr}"))?;

    let status = build_agent_status();
    eprintln!(
        "[vink-agent] Listening on {addr} | PID={} | Session={} | ConsoleSession={} | Isolated={} | Elevated={} | Screen={}x{}",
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

    let running = Arc::new(AtomicBool::new(true));
    for stream in listener.incoming() {
        if !running.load(Ordering::SeqCst) {
            break;
        }
        match stream {
            Ok(mut stream) => {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
                if let Err(e) =
                    handle_connection(&mut stream, allow_console_input, allow_exec, &running)
                {
                    eprintln!("[vink-agent] Connection error: {e:#}");
                }
                if !running.load(Ordering::SeqCst) {
                    break;
                }
            }
            Err(e) => {
                eprintln!("[vink-agent] Accept error: {e}");
            }
        }
    }

    eprintln!("[vink-agent] Shutting down.");
    Ok(())
}

fn handle_connection(
    stream: &mut TcpStream,
    allow_console_input: bool,
    allow_exec: bool,
    running: &Arc<AtomicBool>,
) -> Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        return Ok(());
    }

    let response = match serde_json::from_str::<AgentRequest>(line.trim()) {
        Ok(req) => handle_request(req, allow_console_input, allow_exec, running),
        Err(e) => AgentResponse::err(format!("Invalid JSON request: {e}")),
    };

    let mut json = serde_json::to_string(&response)?;
    json.push('\n');
    stream.write_all(json.as_bytes())?;
    stream.flush()?;
    Ok(())
}

fn handle_request(
    req: AgentRequest,
    allow_console_input: bool,
    allow_exec: bool,
    running: &Arc<AtomicBool>,
) -> AgentResponse {
    match req {
        AgentRequest::Ping => AgentResponse::ok(serde_json::json!({ "pong": true })),
        AgentRequest::Status => AgentResponse::ok(build_agent_status()),
        AgentRequest::Windows { only_visible } => AgentResponse::ok(list_windows(only_visible)),
        AgentRequest::Launch {
            exe,
            args,
            working_dir,
            wait_process,
            timeout_ms,
            run_as_invoker,
            hide_rdp,
        } => match launch_app(
            &exe,
            &args,
            working_dir.as_deref(),
            wait_process.as_deref(),
            timeout_ms,
            run_as_invoker,
            hide_rdp,
        ) {
            Ok(res) => AgentResponse::ok(res),
            Err(e) => AgentResponse::err(format!("{e:#}")),
        },
        AgentRequest::Exec {
            command,
            shell,
            working_dir,
            timeout_ms,
        } => {
            if !allow_exec {
                return AgentResponse::err(
                    "Remote `exec` is disabled on this vink-agent (--disable-exec).",
                );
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

            match capture_to_png(&out_path, resolved_hwnd, client_area, max_width, method) {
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
                && let Some(win) = find_window(None, Some(proc_name), None)
            {
                let _ = focus_window(win.hwnd);
                std::thread::sleep(Duration::from_millis(60));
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
                && let Some(win) = find_window(None, Some(proc_name), None)
            {
                let _ = focus_window(win.hwnd);
                std::thread::sleep(Duration::from_millis(60));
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
        AgentRequest::Shutdown => {
            running.store(false, Ordering::SeqCst);
            AgentResponse::ok(serde_json::json!({ "shutting_down": true }))
        }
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
    let addr = format!("127.0.0.1:{port}");
    let mut stream = TcpStream::connect_timeout(&addr.parse()?, connect_timeout).with_context(
        || {
            format!(
                "Could not connect to vink agent on {addr}. Is the Child Session host running (`vink host`)?"
            )
        },
    )?;
    let read_timeout = match req {
        AgentRequest::Exec { timeout_ms, .. }
        | AgentRequest::Launch { timeout_ms, .. }
        | AgentRequest::WaitWindow { timeout_ms, .. } => {
            Duration::from_millis(timeout_ms.saturating_add(15_000)).max(Duration::from_secs(60))
        }
        _ => Duration::from_secs(60),
    };
    let _ = stream.set_read_timeout(Some(read_timeout));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

    let mut payload = serde_json::to_string(req)?;
    payload.push('\n');
    stream.write_all(payload.as_bytes())?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .context("Failed reading response from vink agent")?;

    let resp: AgentResponse = serde_json::from_str(line.trim())
        .with_context(|| format!("Invalid JSON response from agent: {line}"))?;
    Ok(resp)
}
