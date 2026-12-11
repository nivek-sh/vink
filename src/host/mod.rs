//! `vink host`: hosts the Remote Desktop ActiveX control that keeps the Child
//! Session connected, with a hidden preview window and a tray icon.
//!
//! - [`apps`]: cached app list for the tray menu and viewer launch helpers.
//! - [`window`]: the preview window, tray icon and `vink preview` messages.
//! - [`rdp`]: the MsTscAx client and its COM plumbing.
//! - [`startup`]: keeps the user's startup programs out of the session.

mod apps;
mod rdp;
mod startup;
mod window;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};

use crate::agent::send_request_with_timeout;
use crate::protocol::{AgentRequest, AgentResponse};
use crate::setup::{
    child_session_id, find_user_child_sessions, is_child_sessions_enabled,
    logoff_child_session_safe,
};

pub(crate) use window::load_embedded_icon;
pub use window::{PreviewAction, control_preview, find_running_host_hwnd, stop_running_host};

pub struct HostOptions {
    pub width: i32,
    pub height: i32,
    pub port: u16,
    pub background: bool,
    pub audio: bool,
    pub clipboard: bool,
    /// Let Windows start the user's startup programs in the session.
    pub startup_apps: bool,
    pub start_agent: bool,
    pub custom_shell: Option<String>,
}

pub fn run_child_session_host(opts: HostOptions) -> Result<()> {
    if is_child_sessions_enabled() != Some(true) {
        bail!(
            "Windows Child Sessions are NOT enabled yet. Run `vink setup` once first (Windows asks for administrator approval)."
        );
    }

    if let Some(existing) = find_running_host_hwnd() {
        bail!(
            "A `vink host` instance is already running (HWND={}). Use `vink preview show` to view it or `vink shutdown --host-only` to close it.",
            existing.0 as isize
        );
    }

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        OleInitialize(None).context("OleInitialize(STA) failed")?;
    }

    let run_res = run_host_inner(&opts);

    unsafe {
        OleUninitialize();
    }
    run_res
}

fn run_host_inner(opts: &HostOptions) -> Result<()> {
    let hwnd = window::create_host_window(opts.width, opts.height, opts.port, opts.background)?;
    let (client_w, client_h) = window::client_size(hwnd, opts.width, opts.height);
    let client = rdp::RdpClient::create(hwnd, client_w, client_h)?;

    window::show_host_window(hwnd, opts.background);
    window::pump_messages_briefly(Duration::from_millis(120));

    let start_program = if let Some(custom) = &opts.custom_shell {
        Some(custom.clone())
    } else if opts.start_agent {
        let exe = std::env::current_exe().context("Could not locate current vink.exe path")?;
        Some(format!(
            "\"{}\" agent --supervise --port {}",
            exe.display(),
            opts.port
        ))
    } else {
        None
    };
    client.configure(&rdp::RdpSettings {
        width: opts.width,
        height: opts.height,
        audio: opts.audio,
        clipboard: opts.clipboard,
        start_program: start_program.as_deref(),
    })?;

    window::activate(hwnd);
    eprintln!(
        "[vink-host] Connecting to Windows Child Session ({}x{}, background={})...",
        opts.width, opts.height, opts.background
    );
    eprintln!(
        "[vink-host] System tray icon active (closing the window hides to tray; use `vink shutdown` or Tray -> Shutdown to terminate)."
    );
    let stop_monitor = Arc::new(AtomicBool::new(false));
    // An autostart from an older version made the agent a startup program too.
    let agent_is_one = crate::autostart::starts_with_the_startup_programs(opts.port);
    if agent_is_one && !opts.startup_apps {
        eprintln!(
            "[vink-host] Your startup programs also open in the session, because an older vink registered its agent as one of them. Run `vink autostart install` once to change that."
        );
    }
    let startup = startup::watch(opts.startup_apps || agent_is_one, stop_monitor.clone());
    if let Err(e) = client.connect() {
        stop_monitor.store(true, Ordering::SeqCst);
        return Err(e);
    }

    let monitor = spawn_session_monitor(opts.port, stop_monitor.clone());
    let app_watcher = apps::AppWatcher::start(opts.port);
    window::set_app_cache(Some(app_watcher.cache()));

    let full_shutdown = window::run_message_loop();

    window::set_app_cache(None);
    app_watcher.stop();
    stop_monitor.store(true, Ordering::SeqCst);
    let _ = monitor.join();
    let _ = startup.join();
    let active_sid = child_session_id();

    if full_shutdown {
        let _ = send_request_with_timeout(
            opts.port,
            &AgentRequest::Shutdown,
            Duration::from_millis(500),
        );
    }

    eprintln!("[vink-host] Closing Child Session...");
    client.disconnect();
    window::pump_messages_briefly(Duration::from_millis(200));
    drop(client);
    window::destroy(hwnd);

    if full_shutdown {
        std::thread::sleep(Duration::from_millis(300));
        let mut sids = find_user_child_sessions();
        if let Some(sid) = active_sid
            && !sids.contains(&sid)
        {
            sids.push(sid);
        }
        for sid in sids {
            if let Err(e) = logoff_child_session_safe(sid) {
                eprintln!("[vink-host] Warning: logoff session {sid} failed: {e:#}");
            } else {
                eprintln!("[vink-host] Logged off Child Session {sid}.");
            }
        }
    }

    eprintln!("[vink-host] Host closed; Child Session disconnected.");
    Ok(())
}

/// Logs when the Child Session and its agent come up, and hints at autostart
/// when the agent does not appear.
fn spawn_session_monitor(port: u16, stop: Arc<AtomicBool>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let started = Instant::now();
        let mut reported_sid: Option<u32> = None;
        let mut reported_agent = false;
        let mut warned_no_agent = false;

        while !stop.load(Ordering::Relaxed) {
            if reported_sid.is_none()
                && let Some(sid) = child_session_id()
            {
                reported_sid = Some(sid);
                eprintln!("[vink-host] Child Session ACTIVE! Session ID = {sid}");
            }

            if !reported_agent {
                if let Ok(AgentResponse::Ok { data }) = send_request_with_timeout(
                    port,
                    &AgentRequest::Status,
                    Duration::from_millis(350),
                ) {
                    reported_agent = true;
                    eprintln!(
                        "[vink-host] vink-agent ONLINE inside Child Session (instance {port})!"
                    );
                    eprintln!(
                        "[vink-host] Agent status: {}",
                        serde_json::to_string_pretty(&data).unwrap_or_default()
                    );
                } else if !warned_no_agent && started.elapsed() >= Duration::from_secs(10) {
                    warned_no_agent = true;
                    eprintln!(
                        "[vink-host] Notice: Child Session is open, but vink-agent is not running yet."
                    );
                    eprintln!(
                        "[vink-host] Tip: Run `vink autostart install --elevated` once as Admin so vink-agent starts automatically."
                    );
                }
            }

            for _ in 0..10 {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    })
}
