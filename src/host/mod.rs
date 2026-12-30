//! `vink host`: hosts the Remote Desktop ActiveX control that keeps the Child
//! Session connected, with a hidden preview window and a tray icon.
//!
//! - [`apps`]: cached app list for the tray menu and viewer launch helpers.
//! - [`window`]: the preview window, tray icon and `vink preview` messages.
//! - [`rdp`]: the MsTscAx client and its COM plumbing.
//! - [`startup`]: keeps the user's startup programs out of the session.
//! - [`state`]: what the host tells the other commands, and its log.

mod apps;
mod rdp;
mod startup;
pub mod state;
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

use rdp::RdpEvent;
use state::{Cause, Disconnect, Phase, Reporter, log};

pub(crate) use window::load_embedded_icon;
pub use window::{
    PreviewAction, control_preview, end_running_host, find_running_host_hwnd, running_host_pid,
    stop_running_host,
};

/// A connection that lasted this long was a good one: the count of tries
/// starts again.
const STEADY: Duration = Duration::from_secs(30);
const LONGEST_PAUSE: Duration = Duration::from_secs(30);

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
    /// How often to connect again by itself after losing the connection.
    pub reconnect_attempts: u32,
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

    let mut reporter = Reporter::start(opts.port);
    let run_res = run_host_inner(&opts, &mut reporter);
    match &run_res {
        Ok(()) => reporter.phase(Phase::Closed),
        Err(e) => {
            log(&format!("Host ended: {e:#}"));
            reporter.failed(e);
        }
    }

    unsafe {
        OleUninitialize();
    }
    run_res
}

/// Keeps the control connected: follows its events, and says when to
/// connect again and when there is no use.
struct Link {
    attempts: u32,
    attempt: u32,
    connected_at: Option<Instant>,
    /// When to connect again.
    retry_at: Option<Instant>,
}

#[derive(Debug, PartialEq, Eq)]
enum Next {
    Retry(Duration),
    GiveUp,
}

impl Link {
    fn new(attempts: u32) -> Self {
        Self {
            attempts,
            attempt: 0,
            connected_at: None,
            retry_at: None,
        }
    }

    fn connected(&mut self, now: Instant) {
        self.connected_at.get_or_insert(now);
        self.retry_at = None;
    }

    fn lost(&mut self, cause: Cause, now: Instant) -> Next {
        let lasted = self.connected_at.take().map(|at| now - at);
        if lasted.is_some_and(|l| l >= STEADY) {
            self.attempt = 0;
        }
        if !cause.is_passing() || self.attempt >= self.attempts {
            return Next::GiveUp;
        }
        let pause = Duration::from_secs(1 << self.attempt.min(5)).min(LONGEST_PAUSE);
        self.attempt += 1;
        self.retry_at = Some(now + pause);
        Next::Retry(pause)
    }

    /// Whether it is time to connect again. Says so once.
    fn is_due(&mut self, now: Instant) -> bool {
        self.retry_at.take_if(|at| now >= *at).is_some()
    }
}

/// Handles what the control said. Answers why the host has to end, if so.
fn follow(
    client: &rdp::RdpClient,
    settings: &rdp::RdpSettings,
    link: &mut Link,
    reporter: &mut Reporter,
) -> Option<Disconnect> {
    while let Ok(event) = client.events.try_recv() {
        match event {
            RdpEvent::Connecting => log("Connecting..."),
            RdpEvent::Connected | RdpEvent::AutoReconnected | RdpEvent::LoginComplete => {
                if event == RdpEvent::LoginComplete {
                    log("Logged on.");
                } else {
                    log("Connected.");
                }
                link.connected(Instant::now());
                reporter.phase(Phase::Connected);
            }
            RdpEvent::AutoReconnecting { reason } => {
                log(&format!("The control connects again (code {reason})."));
                reporter.retrying(link.attempt);
            }
            RdpEvent::WarningShown => {
                log("Windows shows a warning about the logon: see it with `vink preview show`.");
            }
            RdpEvent::LogonError { code } => log(&format!("Logon message from Windows: {code}.")),
            RdpEvent::FatalError { code } => {
                log(&format!("The RDP control failed (fatal error {code})."));
            }
            RdpEvent::Disconnected { reason } => {
                let (extended, text) = client.why_disconnected(reason);
                let why = Disconnect {
                    at_ms: state::now_ms(),
                    cause: Cause::of(reason, extended),
                    reason,
                    extended_reason: extended,
                    text,
                };
                log(&format!(
                    "Disconnected: {:?}, code {reason}, extended {extended}. {}",
                    why.cause, why.text
                ));
                reporter.disconnected(why.clone());
                match link.lost(why.cause, Instant::now()) {
                    Next::Retry(pause) => {
                        log(&format!(
                            "Connecting again in {} s (try {} of {}).",
                            pause.as_secs(),
                            link.attempt,
                            link.attempts
                        ));
                        reporter.retrying(link.attempt);
                    }
                    Next::GiveUp => return Some(why),
                }
            }
        }
    }
    if link.is_due(Instant::now())
        && let Err(e) = client.configure(settings).and_then(|()| client.connect())
    {
        log(&format!("Could not connect again: {e:#}"));
        if link.lost(Cause::Lost, Instant::now()) == Next::GiveUp {
            return Some(Disconnect {
                at_ms: state::now_ms(),
                cause: Cause::Lost,
                reason: 0,
                extended_reason: 0,
                text: format!("{e:#}"),
            });
        }
    }
    None
}

fn run_host_inner(opts: &HostOptions, reporter: &mut Reporter) -> Result<()> {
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
    let settings = rdp::RdpSettings {
        width: opts.width,
        height: opts.height,
        audio: opts.audio,
        clipboard: opts.clipboard,
        start_program: start_program.as_deref(),
    };
    client.configure(&settings)?;

    window::activate(hwnd);
    log(&format!(
        "Connecting to Windows Child Session ({}x{}, background={})...",
        opts.width, opts.height, opts.background
    ));
    log(
        "System tray icon active (closing the window hides to tray; use `vink shutdown` or Tray -> Shutdown to terminate).",
    );
    let stop_monitor = Arc::new(AtomicBool::new(false));
    // An autostart from an older version made the agent a startup program too.
    let agent_is_one = crate::autostart::starts_with_the_startup_programs(opts.port);
    if agent_is_one && !opts.startup_apps {
        log(
            "Your startup programs also open in the session, because an older vink registered its agent as one of them. Run `vink autostart install` once to change that.",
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

    if !client.is_listening() {
        // Nothing will say when it is.
        reporter.phase(Phase::Connected);
    }
    let mut link = Link::new(opts.reconnect_attempts);
    let mut ended = None;
    let full_shutdown = window::run_message_loop(hwnd, || {
        ended = follow(&client, &settings, &mut link, reporter);
        ended.is_none()
    });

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

    if ended.is_none() {
        log("Closing Child Session...");
        client.disconnect();
    }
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
                log(&format!("Warning: logoff session {sid} failed: {e:#}"));
            } else {
                log(&format!("Logged off Child Session {sid}."));
            }
        }
    }

    match ended {
        Some(why) if why.cause != Cause::SessionEnded => Err(why.failure().into()),
        _ => {
            log("Host closed; Child Session disconnected.");
            Ok(())
        }
    }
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
                log(&format!("Child Session ACTIVE! Session ID = {sid}"));
            }

            if !reported_agent {
                if let Ok(AgentResponse::Ok { data }) = send_request_with_timeout(
                    port,
                    &AgentRequest::Status,
                    Duration::from_millis(350),
                ) {
                    reported_agent = true;
                    log(&format!(
                        "vink-agent ONLINE inside Child Session (instance {port})!"
                    ));
                    log(&format!("Agent status: {data}"));
                } else if !warned_no_agent && started.elapsed() >= Duration::from_secs(10) {
                    warned_no_agent = true;
                    log("Notice: Child Session is open, but vink-agent is not running yet.");
                    log(
                        "Tip: Run `vink autostart install --elevated` once as Admin so vink-agent starts automatically.",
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lost_connection_is_tried_again_with_longer_pauses() {
        let mut link = Link::new(3);
        let start = Instant::now();
        let secs = Duration::from_secs;
        assert_eq!(link.lost(Cause::Lost, start), Next::Retry(secs(1)));
        assert!(!link.is_due(start));
        assert!(link.is_due(start + secs(1)));
        assert!(!link.is_due(start + secs(1)), "once");
        // It came back, but only for a moment.
        link.connected(start + secs(2));
        assert_eq!(
            link.lost(Cause::Lost, start + secs(3)),
            Next::Retry(secs(2))
        );
        assert_eq!(
            link.lost(Cause::Lost, start + secs(5)),
            Next::Retry(secs(4))
        );
        assert_eq!(link.lost(Cause::Lost, start + secs(9)), Next::GiveUp);
    }

    #[test]
    fn a_steady_connection_starts_the_count_again() {
        let mut link = Link::new(1);
        let start = Instant::now();
        assert_ne!(link.lost(Cause::Lost, start), Next::GiveUp);
        link.connected(start);
        // The logon ends a bit after the connection: it still counts from it.
        link.connected(start + STEADY);
        assert_ne!(link.lost(Cause::Lost, start + STEADY), Next::GiveUp);
        assert_eq!(link.lost(Cause::Lost, start + STEADY), Next::GiveUp);
    }

    #[test]
    fn a_refused_logon_ends_the_host() {
        let mut link = Link::new(5);
        assert_eq!(
            link.lost(Cause::AccountLocked, Instant::now()),
            Next::GiveUp
        );
        assert!(!link.is_due(Instant::now() + LONGEST_PAUSE));
    }
}
