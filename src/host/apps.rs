//! Cached list of apps open in the Child Session for the tray context menu.
//!
//! Why a background thread with events + slow fallback poll:
//! - The host UI thread must open the tray menu immediately and never wait on
//!   the agent pipe.
//! - Subscribing to the agent's event stream (`window`, `foreground`, `process`)
//!   keeps the menu up to date right after apps open or close while costing
//!   nearly nothing when idle (the thread blocks on the stream channel).
//! - A slow fallback poll catches changes WinEvent hooks do not emit (window
//!   titles changing in place, windows hidden without destroying) and still
//!   works against an older agent that lacks the `events` feature.
//! - When the agent restarts, the stream closes and the watcher reconnects
//!   with backoff. The host never joins the watcher during shutdown, so a
//!   stalled pipe cannot keep the host alive.

use std::collections::{HashMap, HashSet};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::agent::send_request_with_timeout;
use crate::protocol::{
    AgentRequest, AgentResponse, DEFAULT_PORT, EventFilter, EventKind, WindowInfo,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

/// Minimum outer dimensions (pixels) for a window to count as a real app.
/// Filters out 1x1 helper windows, tooltips, taskbar strips (~40-48 px tall),
/// and minimized placeholder rects (~160x28).
const MIN_WINDOW_WIDTH: i32 = 80;
const MIN_WINDOW_HEIGHT: i32 = 60;

/// Maximum displayed characters for a tray menu entry before adding an ellipsis.
const MAX_LABEL_CHARS: usize = 60;

/// A stalled window query should stop showing stale handles before the pipe
/// client's general request timeout elapses.
const REFRESH_GRACE: Duration = Duration::from_secs(2);

/// Windows shell processes that never represent a user app.
const SHELL_PROCESSES: &[&str] = &[
    "startmenuexperiencehost.exe",
    "shellexperiencehost.exe",
    "searchhost.exe",
    "searchapp.exe",
    "textinputhost.exe",
    "lockapp.exe",
    "shellhost.exe",
    "widgets.exe",
];

/// Shell chrome titles owned by `explorer.exe` (desktop, taskbar, Start, task
/// switcher). Folder windows opened in File Explorer have other titles and stay
/// visible in the menu.
const EXPLORER_SHELL_TITLES: &[&str] = &[
    "program manager",
    "taskbar",
    "start",
    "task view",
    "task switching",
    "running applications",
    "notification overflow",
    "system tray overflow window.",
    "windows input experience",
    "desktopwindowxamlsource",
];

pub(crate) const LABEL_NO_APPS: &str = "No apps open";
pub(crate) const LABEL_AGENT_DISCONNECTED: &str = "Agent not responding";
pub(crate) const LABEL_SIDE_BY_SIDE: &str = "Show side by side";

/// One app window ready to show in the tray menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AppEntry {
    pub hwnd: isize,
    pub run_id: Option<String>,
    /// Final menu label (shortened and `&`-escaped for Win32 `AppendMenuW`).
    pub menu_label: String,
}

/// Cached state of the apps open in the Child Session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum AppCache {
    /// The agent has not answered yet, or the connection was lost.
    #[default]
    Disconnected,
    /// Last known list of app windows from the agent (may be empty).
    Connected(Vec<AppEntry>),
}

#[derive(Default)]
struct CacheState {
    apps: AppCache,
    refresh_started: Option<Instant>,
}

/// Action triggered when the user clicks an app-section entry in the tray menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MenuAction {
    ViewHwnd(isize),
    ViewSideBySide(Vec<String>),
}

/// One row in the dynamic app section of the tray context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MenuRow {
    Disabled(&'static str),
    Action { label: String, action: MenuAction },
}

/// Read-only handle used by the UI thread to snapshot the cache without I/O.
#[derive(Clone)]
pub(crate) struct AppCacheHandle {
    cache: Arc<Mutex<CacheState>>,
}

impl AppCacheHandle {
    pub(crate) fn snapshot(&self) -> AppCache {
        let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache
            .refresh_started
            .is_some_and(|started| started.elapsed() >= REFRESH_GRACE)
        {
            AppCache::Disconnected
        } else {
            cache.apps.clone()
        }
    }
}

/// Collapses control characters (including `\t`, which Win32 menus treat as an
/// accelerator separator) and extra whitespace into single spaces.
fn clean_text(s: &str) -> String {
    s.split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Strips a trailing `.exe` suffix (any case) so menu labels stay concise.
fn display_process_name(name: &str) -> String {
    let cleaned = clean_text(name);
    // `get` and not a slice: a name may have a multi-byte character there.
    let stem = cleaned.len().saturating_sub(4);
    match cleaned.get(stem..) {
        Some(ext) if stem > 0 && ext.eq_ignore_ascii_case(".exe") => cleaned[..stem].to_string(),
        _ => cleaned,
    }
}

/// Whether `w` is a real app window worth showing in the tray menu.
pub(crate) fn is_app_window(w: &WindowInfo) -> bool {
    if w.hwnd == 0 || !w.visible || w.width < MIN_WINDOW_WIDTH || w.height < MIN_WINDOW_HEIGHT {
        return false;
    }
    let title = clean_text(&w.title);
    if title.is_empty() {
        return false;
    }
    let proc = w.process_name.trim();
    if SHELL_PROCESSES
        .iter()
        .any(|shell| proc.eq_ignore_ascii_case(shell))
    {
        return false;
    }
    if proc.eq_ignore_ascii_case("explorer.exe")
        && EXPLORER_SHELL_TITLES
            .iter()
            .any(|shell_title| title.eq_ignore_ascii_case(shell_title))
    {
        return false;
    }
    true
}

/// Shortens `text` to at most `max_chars` Unicode scalar values, appending an
/// ellipsis when truncated.
pub(crate) fn shorten_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    if max_chars <= 1 {
        return "…".to_string();
    }
    let prefix: String = text.chars().take(max_chars - 1).collect();
    let trimmed = prefix.trim_end();
    if trimmed.is_empty() {
        "…".to_string()
    } else {
        format!("{trimmed}…")
    }
}

/// Escapes `&` as `&&` so Win32 `AppendMenuW` renders literal ampersands
/// instead of underlining the next character as a mnemonic.
pub(crate) fn escape_win32_menu_text(text: &str) -> String {
    text.replace('&', "&&")
}

fn name_with_title(name: &str, title: &str) -> String {
    const SEPARATOR: &str = " — ";
    let available = MAX_LABEL_CHARS - SEPARATOR.chars().count();
    // Leave room for the title even when the run label fills the menu width.
    let title_room = title.chars().count().min(available / 2);
    let name = shorten_text(name, available - title_room);
    let title = shorten_text(title, available - name.chars().count());
    format!("{name}{SEPARATOR}{title}")
}

/// Filters, sorts, labels, shortens, and escapes `windows` into tray menu
/// entries.
pub(crate) fn build_app_entries(windows: &[WindowInfo]) -> Vec<AppEntry> {
    struct Candidate<'a> {
        win: &'a WindowInfo,
        run_label: Option<String>,
        proc_name: String,
        title: String,
    }

    let mut candidates: Vec<Candidate<'_>> = windows
        .iter()
        .filter(|w| is_app_window(w))
        .map(|w| Candidate {
            win: w,
            run_label: w
                .run_label
                .as_deref()
                .map(clean_text)
                .filter(|s| !s.is_empty()),
            proc_name: display_process_name(&w.process_name),
            title: clean_text(&w.title),
        })
        .collect();

    // Sort deterministically so focus changes (Z-order) do not reshuffle the
    // menu: labeled vink runs first, then unlabeled runs, then other windows.
    candidates.sort_by_cached_key(|c| {
        let primary = c
            .run_label
            .as_deref()
            .unwrap_or(&c.proc_name)
            .to_lowercase();
        (
            c.win.run_id.is_none(),
            c.run_label.is_none(),
            primary,
            c.title.to_lowercase(),
            c.win.hwnd,
        )
    });

    let mut label_counts: HashMap<String, usize> = HashMap::new();
    for c in &candidates {
        if let Some(label) = &c.run_label {
            *label_counts.entry(label.to_lowercase()).or_default() += 1;
        }
    }

    candidates
        .into_iter()
        .map(|c| {
            let raw = if let Some(label) = &c.run_label {
                let count = label_counts
                    .get(&label.to_lowercase())
                    .copied()
                    .unwrap_or(1);
                if count > 1 {
                    name_with_title(label, &c.title)
                } else {
                    label.clone()
                }
            } else if c.proc_name.is_empty() || c.proc_name.eq_ignore_ascii_case(&c.title) {
                c.title
            } else {
                name_with_title(&c.proc_name, &c.title)
            };
            // Shorten before escaping `&` so truncation can never split a `&&` pair.
            let menu_label = escape_win32_menu_text(&shorten_text(&raw, MAX_LABEL_CHARS));
            AppEntry {
                hwnd: c.win.hwnd,
                run_id: c
                    .win
                    .run_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                menu_label,
            }
        })
        .collect()
}

/// Builds the dynamic app rows for the tray context menu from `cache`.
pub(crate) fn build_menu_rows(cache: &AppCache) -> Vec<MenuRow> {
    let entries = match cache {
        AppCache::Disconnected => return vec![MenuRow::Disabled(LABEL_AGENT_DISCONNECTED)],
        AppCache::Connected(entries) if entries.is_empty() => {
            return vec![MenuRow::Disabled(LABEL_NO_APPS)];
        }
        AppCache::Connected(entries) => entries,
    };

    let mut rows: Vec<MenuRow> = entries
        .iter()
        .map(|e| MenuRow::Action {
            label: e.menu_label.clone(),
            action: MenuAction::ViewHwnd(e.hwnd),
        })
        .collect();

    let mut seen = HashSet::new();
    let run_ids: Vec<String> = entries
        .iter()
        .filter_map(|entry| entry.run_id.as_deref())
        .filter(|&id| seen.insert(id))
        .map(str::to_string)
        .collect();
    if run_ids.len() >= 2 {
        rows.push(MenuRow::Action {
            label: LABEL_SIDE_BY_SIDE.to_string(),
            action: MenuAction::ViewSideBySide(run_ids),
        });
    }

    rows
}

/// Builds the CLI arguments for `vink view`. Includes `--port <port>` only
/// when the host uses a port other than [`DEFAULT_PORT`].
pub(crate) fn view_args(action: &MenuAction, port: u16) -> Vec<String> {
    let mut args = vec!["view".to_string()];
    match action {
        MenuAction::ViewHwnd(hwnd) => {
            args.push("--hwnd".to_string());
            args.push(hwnd.to_string());
        }
        MenuAction::ViewSideBySide(run_ids) => {
            for id in run_ids {
                args.push("--run".to_string());
                args.push(id.clone());
            }
        }
    }
    if port != DEFAULT_PORT {
        args.push("--port".to_string());
        args.push(port.to_string());
    }
    args
}

/// Picks the windowless `vinkw.exe` next to `current_exe` when present,
/// falling back to `current_exe` itself.
pub(crate) fn resolve_viewer_exe(current_exe: &Path) -> PathBuf {
    let sibling = current_exe.with_file_name("vinkw.exe");
    if sibling.is_file() {
        sibling
    } else {
        current_exe.to_path_buf()
    }
}

/// Starts a separate viewer process for `action` without opening a console.
pub(crate) fn spawn_viewer(action: &MenuAction, port: u16) -> Result<()> {
    let current = std::env::current_exe().context("Could not locate current vink.exe")?;
    let exe = resolve_viewer_exe(&current);
    let args = view_args(action, port);
    Command::new(&exe)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .with_context(|| format!("Failed to start {}", exe.display()))?;
    Ok(())
}

// --- Background watcher -----------------------------------------------------

struct StopSignal {
    stopped: Mutex<bool>,
    wake: Condvar,
}

impl StopSignal {
    fn new() -> Self {
        Self {
            stopped: Mutex::new(false),
            wake: Condvar::new(),
        }
    }

    fn stop(&self) {
        let mut guard = self.stopped.lock().unwrap_or_else(|e| e.into_inner());
        *guard = true;
        self.wake.notify_all();
    }

    fn is_stopped(&self) -> bool {
        *self.stopped.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits up to `dur`; returns `true` as soon as `stop()` is called.
    fn wait(&self, dur: Duration) -> bool {
        let guard = self.stopped.lock().unwrap_or_else(|e| e.into_inner());
        if *guard {
            return true;
        }
        let (guard, _) = self
            .wake
            .wait_timeout_while(guard, dur, |stopped| !*stopped)
            .unwrap_or_else(|e| e.into_inner());
        *guard
    }
}

#[derive(Clone, Copy)]
struct WatcherConfig {
    debounce: Duration,
    fallback_poll: Duration,
    idle_tick: Duration,
    reconnect_min: Duration,
    reconnect_max: Duration,
}

impl Default for WatcherConfig {
    fn default() -> Self {
        Self {
            debounce: Duration::from_millis(200),
            fallback_poll: Duration::from_secs(15),
            idle_tick: Duration::from_secs(1),
            reconnect_min: Duration::from_secs(1),
            reconnect_max: Duration::from_secs(5),
        }
    }
}

trait EventSource {
    fn next_event(&mut self, timeout: Duration) -> Result<Option<serde_json::Value>>;
}

trait AgentSource: Send + 'static {
    type Stream: EventSource;
    fn fetch_windows(&mut self) -> Result<Vec<WindowInfo>>;
    fn subscribe(&mut self) -> Result<Self::Stream>;
}

struct LiveAgentSource {
    port: u16,
}

impl EventSource for crate::client::EventStream {
    fn next_event(&mut self, timeout: Duration) -> Result<Option<serde_json::Value>> {
        self.next(timeout)
    }
}

impl AgentSource for LiveAgentSource {
    type Stream = crate::client::EventStream;

    fn fetch_windows(&mut self) -> Result<Vec<WindowInfo>> {
        match send_request_with_timeout(
            self.port,
            &AgentRequest::Windows { only_visible: true },
            Duration::from_millis(500),
        )? {
            AgentResponse::Ok { data } => {
                serde_json::from_value(data).context("Invalid windows response from agent")
            }
            AgentResponse::Error { message, .. } => bail!("Agent error: {message}"),
        }
    }

    fn subscribe(&mut self) -> Result<Self::Stream> {
        crate::client::subscribe(
            self.port,
            EventFilter {
                kinds: vec![EventKind::Window, EventKind::Foreground, EventKind::Process],
                ..Default::default()
            },
        )
    }
}

fn set_cache(cache: &Mutex<CacheState>, apps: AppCache) {
    *cache.lock().unwrap_or_else(|e| e.into_inner()) = CacheState {
        apps,
        refresh_started: None,
    };
}

fn refresh_cache(source: &mut impl AgentSource, cache: &Mutex<CacheState>) -> bool {
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .refresh_started = Some(Instant::now());
    match source.fetch_windows() {
        Ok(windows) => {
            set_cache(cache, AppCache::Connected(build_app_entries(&windows)));
            true
        }
        Err(_) => {
            set_cache(cache, AppCache::Disconnected);
            false
        }
    }
}

fn run_watcher_loop<S: AgentSource>(
    mut source: S,
    cache: Arc<Mutex<CacheState>>,
    stop: Arc<StopSignal>,
    cfg: WatcherConfig,
) {
    let mut backoff = cfg.reconnect_min;

    while !stop.is_stopped() {
        // The initial fetch populates the tray and uses a shorter connect
        // timeout than the event subscription when the agent is absent.
        if !refresh_cache(&mut source, &cache) {
            if stop.wait(backoff) {
                return;
            }
            backoff = (backoff * 2).min(cfg.reconnect_max);
            continue;
        }
        backoff = cfg.reconnect_min;

        if stop.is_stopped() {
            return;
        }

        match source.subscribe() {
            Ok(mut stream) => {
                let mut last_refresh = Instant::now();
                let mut pending_since: Option<Instant> = None;

                while !stop.is_stopped() {
                    let wait = if let Some(since) = pending_since {
                        cfg.debounce.saturating_sub(since.elapsed())
                    } else {
                        cfg.fallback_poll
                            .saturating_sub(last_refresh.elapsed())
                            .min(cfg.idle_tick)
                    };

                    match stream.next_event(wait) {
                        Ok(Some(_)) => {
                            pending_since.get_or_insert_with(Instant::now);
                        }
                        Ok(None) => {}
                        Err(_) => {
                            // Connection closed (agent restarting or shutting down).
                            set_cache(&cache, AppCache::Disconnected);
                            break;
                        }
                    }

                    if stop.is_stopped() {
                        return;
                    }

                    let due_debounce =
                        pending_since.is_some_and(|since| since.elapsed() >= cfg.debounce);
                    let due_poll = last_refresh.elapsed() >= cfg.fallback_poll;

                    if due_debounce || due_poll {
                        pending_since = None;
                        if !refresh_cache(&mut source, &cache) {
                            break;
                        }
                        last_refresh = Instant::now();
                    }
                }
            }
            Err(_) => {
                // Older agent without `events` (or transient subscribe failure):
                // keep the cache fresh with the slow fallback poll.
                if stop.wait(cfg.fallback_poll) {
                    return;
                }
                continue;
            }
        }

        if stop.wait(backoff) {
            return;
        }
        backoff = (backoff * 2).min(cfg.reconnect_max);
    }
}

/// Background watcher that refreshes the tray menu's cached window list.
pub(crate) struct AppWatcher {
    cache: Arc<Mutex<CacheState>>,
    stop: Arc<StopSignal>,
    #[cfg(test)]
    handle: Option<std::thread::JoinHandle<()>>,
}

impl AppWatcher {
    /// Starts the watcher thread for `port`. Does not block on shutdown:
    /// `stop()` signals the thread without joining so a hung pipe can never
    /// keep `vink host` alive when the user shuts down.
    pub(crate) fn start(port: u16) -> Self {
        Self::start_with(LiveAgentSource { port }, WatcherConfig::default())
    }

    fn start_with<S: AgentSource>(source: S, cfg: WatcherConfig) -> Self {
        let cache = Arc::new(Mutex::new(CacheState::default()));
        let stop = Arc::new(StopSignal::new());
        let cache_bg = Arc::clone(&cache);
        let stop_bg = Arc::clone(&stop);
        let handle = std::thread::Builder::new()
            .name("vink-tray-apps".into())
            .spawn(move || run_watcher_loop(source, cache_bg, stop_bg, cfg))
            .ok();
        #[cfg(not(test))]
        let _ = handle;
        Self {
            cache,
            stop,
            #[cfg(test)]
            handle,
        }
    }

    pub(crate) fn cache(&self) -> AppCacheHandle {
        AppCacheHandle {
            cache: Arc::clone(&self.cache),
        }
    }

    pub(crate) fn stop(&self) {
        self.stop.stop();
    }

    #[cfg(test)]
    fn stop_and_join(mut self) {
        self.stop.stop();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for AppWatcher {
    fn drop(&mut self) {
        self.stop.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    fn win(hwnd: isize, process: &str, title: &str) -> WindowInfo {
        WindowInfo {
            hwnd,
            pid: hwnd as u32,
            process_name: process.to_string(),
            title: title.to_string(),
            visible: true,
            left: 0,
            top: 0,
            width: 1280,
            height: 720,
            client_left: 0,
            client_top: 0,
            client_width: 1280,
            client_height: 720,
            run_id: None,
            run_label: None,
            controller: None,
        }
    }

    fn run_win(hwnd: isize, process: &str, title: &str, run_id: &str, label: &str) -> WindowInfo {
        let mut w = win(hwnd, process, title);
        w.run_id = Some(run_id.to_string());
        w.run_label = Some(label.to_string());
        w
    }

    #[test]
    fn filters_out_invisible_untitled_tiny_and_shell_windows() {
        let mut hidden = win(1, "app.exe", "Hidden");
        hidden.visible = false;
        assert!(!is_app_window(&hidden));

        assert!(!is_app_window(&win(2, "app.exe", "   \t\r\n")));

        let mut tiny = win(3, "app.exe", "Tiny");
        tiny.width = 40;
        tiny.height = 40;
        assert!(!is_app_window(&tiny));

        // Taskbar-sized strip or minimized placeholder height.
        let mut strip = win(4, "app.exe", "Minimized");
        strip.width = 160;
        strip.height = 28;
        assert!(!is_app_window(&strip));

        // Zero HWND is ignored.
        assert!(!is_app_window(&win(0, "app.exe", "Zero")));

        // Shell windows (desktop, Start, taskbar, input overlay, search).
        assert!(!is_app_window(&win(10, "explorer.exe", "Program Manager")));
        assert!(!is_app_window(&win(11, "EXPLORER.EXE", "Taskbar")));
        assert!(!is_app_window(&win(
            12,
            "StartMenuExperienceHost.exe",
            "Start"
        )));
        assert!(!is_app_window(&win(
            13,
            "ShellExperienceHost.exe",
            "Windows Shell Experience Host"
        )));
        assert!(!is_app_window(&win(14, "SearchHost.exe", "Search")));
        assert!(!is_app_window(&win(
            15,
            "TextInputHost.exe",
            "Windows Input Experience"
        )));

        // Real apps and regular File Explorer folder windows stay.
        assert!(is_app_window(&win(20, "notepad.exe", "Untitled - Notepad")));
        assert!(is_app_window(&win(
            21,
            "explorer.exe",
            "Documents - File Explorer"
        )));
        assert!(is_app_window(&win(
            22,
            "ApplicationFrameHost.exe",
            "Calculator"
        )));
    }

    #[test]
    fn names_runs_by_label_and_other_windows_by_process_and_title() {
        let windows = vec![
            win(30, "notepad.exe", "notes.txt - Notepad"),
            run_win(20, "game.exe", "Game Title", "r2", "fl27@b"),
            run_win(10, "game.exe", "Game Title", "r1", "fl27"),
            win(40, "Calculator.exe", "Calculator"),
            win(50, "", "Mystery Window"),
        ];
        let entries = build_app_entries(&windows);
        let labels: Vec<&str> = entries.iter().map(|e| e.menu_label.as_str()).collect();
        assert_eq!(
            labels,
            vec![
                "fl27",
                "fl27@b",
                "Mystery Window",
                "Calculator",
                "notepad — notes.txt - Notepad",
            ]
        );
    }

    #[test]
    fn process_names_lose_exe_and_accept_any_character() {
        assert_eq!(display_process_name("Game.EXE"), "Game");
        assert_eq!(display_process_name(".exe"), ".exe");
        assert_eq!(display_process_name("日本語"), "日本語");
    }

    #[test]
    fn duplicate_run_labels_include_window_title() {
        let windows = vec![
            run_win(10, "game.exe", "Settings", "r1", "fl27"),
            run_win(11, "game.exe", "Main Window", "r1", "fl27"),
            run_win(12, "game.exe", "Main Window", "r2", "fl27@b"),
        ];
        let entries = build_app_entries(&windows);
        let labels: Vec<&str> = entries.iter().map(|e| e.menu_label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["fl27 — Main Window", "fl27 — Settings", "fl27@b"]
        );
    }

    #[test]
    fn a_long_duplicate_run_label_leaves_room_for_each_title() {
        let label = "界".repeat(80);
        let windows = [
            run_win(1, "app.exe", "Main & tools", "r1", &label),
            run_win(2, "app.exe", "Settings", "r1", &label),
        ];
        let entries = build_app_entries(&windows);
        assert!(entries[0].menu_label.ends_with("… — Main && tools"));
        assert!(entries[1].menu_label.ends_with("… — Settings"));
        assert_eq!(
            entries[0].menu_label.replace("&&", "&").chars().count(),
            MAX_LABEL_CHARS
        );
    }

    #[test]
    fn shortens_long_labels_and_escapes_ampersands_after_truncation() {
        let long_title = format!("{} & more", "A".repeat(80));
        let shortened = shorten_text(&long_title, 20);
        assert_eq!(shortened.chars().count(), 20);
        assert!(shortened.ends_with('…'));

        // Truncating right on an ampersand must still escape cleanly.
        let at_amp = "12345&6789";
        let truncated_then_escaped = escape_win32_menu_text(&shorten_text(at_amp, 7));
        assert_eq!(truncated_then_escaped, "12345&&…");

        // Control chars / tabs are flattened and `&` is doubled for Win32 menus.
        let windows = vec![win(1, "app.exe", "R&D\t&\nQA")];
        let entries = build_app_entries(&windows);
        assert_eq!(entries[0].menu_label, "app — R&&D && QA");

        // Multi-byte Unicode titles truncate on character boundaries without panicking.
        let unicode = format!("日本語タイトル {}", "é".repeat(80));
        let entries = build_app_entries(&[win(2, "app.exe", &unicode)]);
        assert_eq!(entries[0].menu_label.chars().count(), MAX_LABEL_CHARS);
        assert!(entries[0].menu_label.ends_with('…'));
    }

    #[test]
    fn unlabeled_runs_still_enable_side_by_side_and_sort_ahead_of_other_windows() {
        let mut r1 = win(1, "tool.exe", "Copy A");
        r1.run_id = Some("r1".into());
        let mut r2 = win(2, "tool.exe", "Copy B");
        r2.run_id = Some("r2".into());
        let other = win(3, "aaa.exe", "Other");
        let entries = build_app_entries(&[other, r2, r1]);
        assert_eq!(entries[0].hwnd, 1);
        assert_eq!(entries[1].hwnd, 2);
        assert_eq!(entries[2].hwnd, 3);
        let rows = build_menu_rows(&AppCache::Connected(entries));
        assert_eq!(
            rows.last(),
            Some(&MenuRow::Action {
                label: LABEL_SIDE_BY_SIDE.into(),
                action: MenuAction::ViewSideBySide(vec!["r1".into(), "r2".into()]),
            })
        );
    }

    #[test]
    fn lists_every_app_in_a_large_session() {
        let windows: Vec<WindowInfo> = (1..=100)
            .map(|i| win(i, "app.exe", &format!("Window {i:03}")))
            .collect();
        let rows = build_menu_rows(&AppCache::Connected(build_app_entries(&windows)));
        assert_eq!(rows.len(), windows.len());
        assert!(matches!(
            rows.last(),
            Some(MenuRow::Action {
                action: MenuAction::ViewHwnd(100),
                ..
            })
        ));
    }

    #[test]
    fn builds_menu_rows_for_disconnected_empty_single_and_side_by_side() {
        assert_eq!(
            build_menu_rows(&AppCache::Disconnected),
            vec![MenuRow::Disabled(LABEL_AGENT_DISCONNECTED)]
        );
        assert_eq!(
            build_menu_rows(&AppCache::Connected(Vec::new())),
            vec![MenuRow::Disabled(LABEL_NO_APPS)]
        );

        // Two windows of the SAME run should not add "Show side by side".
        let same_run = build_app_entries(&[
            run_win(1, "app.exe", "One", "r1", "app"),
            run_win(2, "app.exe", "Two", "r1", "app"),
        ]);
        let rows = build_menu_rows(&AppCache::Connected(same_run));
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| !matches!(
            r,
            MenuRow::Action {
                action: MenuAction::ViewSideBySide(_),
                ..
            }
        )));

        // Two distinct runs add "Show side by side" with each run once.
        let two_runs = build_app_entries(&[
            run_win(10, "game.exe", "Main", "r1", "fl27"),
            run_win(11, "game.exe", "Aux", "r1", "fl27"),
            run_win(20, "game.exe", "Main", "r2", "fl27@b"),
            win(30, "notepad.exe", "Notes"),
        ]);
        let rows = build_menu_rows(&AppCache::Connected(two_runs));
        assert_eq!(
            rows,
            vec![
                MenuRow::Action {
                    label: "fl27 — Aux".into(),
                    action: MenuAction::ViewHwnd(11),
                },
                MenuRow::Action {
                    label: "fl27 — Main".into(),
                    action: MenuAction::ViewHwnd(10),
                },
                MenuRow::Action {
                    label: "fl27@b".into(),
                    action: MenuAction::ViewHwnd(20),
                },
                MenuRow::Action {
                    label: "notepad — Notes".into(),
                    action: MenuAction::ViewHwnd(30),
                },
                MenuRow::Action {
                    label: LABEL_SIDE_BY_SIDE.into(),
                    action: MenuAction::ViewSideBySide(vec!["r1".into(), "r2".into()]),
                },
            ]
        );
    }

    #[test]
    fn builds_view_args_with_optional_non_default_port() {
        assert_eq!(
            view_args(&MenuAction::ViewHwnd(42), DEFAULT_PORT),
            vec!["view", "--hwnd", "42"]
        );
        assert_eq!(
            view_args(&MenuAction::ViewHwnd(42), 51000),
            vec!["view", "--hwnd", "42", "--port", "51000"]
        );
        assert_eq!(
            view_args(
                &MenuAction::ViewSideBySide(vec!["r1".into(), "r2".into()]),
                DEFAULT_PORT,
            ),
            vec!["view", "--run", "r1", "--run", "r2"]
        );
        assert_eq!(
            view_args(
                &MenuAction::ViewSideBySide(vec!["r1".into(), "r2".into()]),
                51000,
            ),
            vec!["view", "--run", "r1", "--run", "r2", "--port", "51000"]
        );
    }

    #[test]
    fn prefers_sibling_vinkw_when_present() {
        let dir = std::env::temp_dir().join(format!(
            "vink-tray-exe-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let vink = dir.join("vink.exe");
        std::fs::write(&vink, b"").unwrap();
        assert_eq!(resolve_viewer_exe(&vink), vink);

        let vinkw = dir.join("vinkw.exe");
        std::fs::write(&vinkw, b"").unwrap();
        assert_eq!(resolve_viewer_exe(&vink), vinkw);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stalled_window_query_hides_stale_apps_until_the_agent_answers() {
        let before = AppCache::Connected(build_app_entries(&[win(1, "app.exe", "Before")]));
        let cache = AppCacheHandle {
            cache: Arc::new(Mutex::new(CacheState {
                apps: before.clone(),
                refresh_started: Some(Instant::now()),
            })),
        };
        assert_eq!(cache.snapshot(), before);

        cache.cache.lock().unwrap().refresh_started = Some(Instant::now() - REFRESH_GRACE);
        assert_eq!(
            build_menu_rows(&cache.snapshot()),
            vec![MenuRow::Disabled(LABEL_AGENT_DISCONNECTED)]
        );

        let after = AppCache::Connected(build_app_entries(&[win(2, "app.exe", "After")]));
        set_cache(&cache.cache, after.clone());
        assert_eq!(cache.snapshot(), after);
    }

    // --- Watcher state-machine tests (no GUI, no pipes) ---------------------

    struct FakeStream {
        rx: mpsc::Receiver<serde_json::Value>,
    }

    impl EventSource for FakeStream {
        fn next_event(&mut self, timeout: Duration) -> Result<Option<serde_json::Value>> {
            match self.rx.recv_timeout(timeout) {
                Ok(ev) => Ok(Some(ev)),
                Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
                Err(mpsc::RecvTimeoutError::Disconnected) => bail!("disconnected"),
            }
        }
    }

    struct FakeState {
        online: bool,
        supports_events: bool,
        windows: Vec<WindowInfo>,
        stream_tx: Option<mpsc::Sender<serde_json::Value>>,
    }

    struct FakeSource {
        state: Arc<Mutex<FakeState>>,
        fetches: Arc<AtomicUsize>,
    }

    impl AgentSource for FakeSource {
        type Stream = FakeStream;

        fn fetch_windows(&mut self) -> Result<Vec<WindowInfo>> {
            self.fetches.fetch_add(1, Ordering::SeqCst);
            let s = self.state.lock().unwrap();
            if s.online {
                Ok(s.windows.clone())
            } else {
                bail!("agent offline")
            }
        }

        fn subscribe(&mut self) -> Result<Self::Stream> {
            let mut s = self.state.lock().unwrap();
            if !s.online || !s.supports_events {
                bail!("no events");
            }
            let (tx, rx) = mpsc::channel();
            s.stream_tx = Some(tx);
            Ok(FakeStream { rx })
        }
    }

    fn wait_until(timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if cond() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        cond()
    }

    fn fast_cfg() -> WatcherConfig {
        WatcherConfig {
            debounce: Duration::from_millis(30),
            fallback_poll: Duration::from_millis(250),
            idle_tick: Duration::from_millis(25),
            reconnect_min: Duration::from_millis(25),
            reconnect_max: Duration::from_millis(60),
        }
    }

    #[test]
    fn watcher_updates_on_events_debounces_and_reconnects() {
        let state = Arc::new(Mutex::new(FakeState {
            online: false,
            supports_events: true,
            windows: vec![],
            stream_tx: None,
        }));
        let fetches = Arc::new(AtomicUsize::new(0));
        let watcher = AppWatcher::start_with(
            FakeSource {
                state: Arc::clone(&state),
                fetches: Arc::clone(&fetches),
            },
            fast_cfg(),
        );
        let cache = watcher.cache();
        assert_eq!(cache.snapshot(), AppCache::Disconnected);

        // Agent comes online with one window.
        {
            let mut s = state.lock().unwrap();
            s.online = true;
            s.windows = vec![win(1, "notepad.exe", "First")];
        }
        assert!(wait_until(Duration::from_secs(2), || {
            matches!(cache.snapshot(), AppCache::Connected(ref v) if v.len() == 1)
                && state.lock().unwrap().stream_tx.is_some()
        }));

        // Burst of 3 events triggers a single debounced refresh.
        let before = fetches.load(Ordering::SeqCst);
        {
            let mut s = state.lock().unwrap();
            s.windows.push(run_win(2, "game.exe", "Game", "r1", "fl27"));
            let tx = s.stream_tx.as_ref().unwrap();
            let _ = tx.send(serde_json::json!({ "type": "window_shown" }));
            let _ = tx.send(serde_json::json!({ "type": "window_shown" }));
            let _ = tx.send(serde_json::json!({ "type": "foreground" }));
        }
        assert!(wait_until(Duration::from_secs(2), || {
            matches!(cache.snapshot(), AppCache::Connected(ref v) if v.len() == 2)
        }));
        assert_eq!(fetches.load(Ordering::SeqCst) - before, 1);

        // Agent restarts: dropping the stream marks cache Disconnected, then reconnects.
        {
            let mut s = state.lock().unwrap();
            s.online = false;
            s.stream_tx = None;
        }
        assert!(wait_until(Duration::from_secs(2), || {
            cache.snapshot() == AppCache::Disconnected
        }));

        {
            let mut s = state.lock().unwrap();
            s.online = true;
            s.windows = vec![win(9, "calc.exe", "Calculator")];
        }
        assert!(wait_until(Duration::from_secs(2), || {
            matches!(
                cache.snapshot(),
                AppCache::Connected(ref v) if v.len() == 1 && v[0].hwnd == 9
            )
        }));

        watcher.stop_and_join();
    }

    #[test]
    fn watcher_falls_back_to_poll_when_events_unavailable() {
        let state = Arc::new(Mutex::new(FakeState {
            online: true,
            supports_events: false,
            windows: vec![win(1, "notepad.exe", "Before")],
            stream_tx: None,
        }));
        let fetches = Arc::new(AtomicUsize::new(0));
        let watcher = AppWatcher::start_with(
            FakeSource {
                state: Arc::clone(&state),
                fetches: Arc::clone(&fetches),
            },
            fast_cfg(),
        );
        let cache = watcher.cache();

        assert!(wait_until(Duration::from_secs(2), || {
            matches!(
                cache.snapshot(),
                AppCache::Connected(ref v) if v.len() == 1 && v[0].menu_label == "notepad — Before"
            )
        }));

        state.lock().unwrap().windows = vec![win(1, "notepad.exe", "After")];
        assert!(wait_until(Duration::from_secs(2), || {
            matches!(
                cache.snapshot(),
                AppCache::Connected(ref v) if v.len() == 1 && v[0].menu_label == "notepad — After"
            )
        }));

        watcher.stop_and_join();
    }

    #[test]
    fn watcher_fallback_poll_refreshes_title_changes_without_events() {
        let state = Arc::new(Mutex::new(FakeState {
            online: true,
            supports_events: true,
            windows: vec![win(1, "notepad.exe", "Old Title")],
            stream_tx: None,
        }));
        let fetches = Arc::new(AtomicUsize::new(0));
        let watcher = AppWatcher::start_with(
            FakeSource {
                state: Arc::clone(&state),
                fetches: Arc::clone(&fetches),
            },
            fast_cfg(),
        );
        let cache = watcher.cache();

        assert!(wait_until(Duration::from_secs(2), || {
            matches!(
                cache.snapshot(),
                AppCache::Connected(ref v) if v.len() == 1 && v[0].menu_label == "notepad — Old Title"
            ) && state.lock().unwrap().stream_tx.is_some()
        }));

        // Title changes in place without emitting any WinEvent: fallback poll picks it up.
        state.lock().unwrap().windows = vec![win(1, "notepad.exe", "New Title")];
        assert!(wait_until(Duration::from_secs(2), || {
            matches!(
                cache.snapshot(),
                AppCache::Connected(ref v) if v.len() == 1 && v[0].menu_label == "notepad — New Title"
            )
        }));

        watcher.stop_and_join();
    }
}
