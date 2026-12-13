//! Events the agent streams to subscribers (protocol feature `events`):
//!
//! - `window_shown`, `window_closed` and `foreground`, from WinEvent hooks
//!   on top-level windows with a title;
//! - `process_exited`, `process_crashed` and `run_ended`, from runs;
//! - `log_line`, for new lines in files a subscriber follows;
//! - `screen_stable` and `screen_changed`, when what a subscriber watches
//!   stops or starts changing.
//!
//! Every event has a `seq` that grows across all kinds, the time it
//! happened (`at_ms`, Unix milliseconds) and its `type`. The agent keeps the
//! last [`KEEP`] window, foreground and process events, so a subscriber can
//! ask for those after a `seq` it saw and miss nothing in between.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, DispatchMessageW, EVENT_OBJECT_DESTROY, EVENT_OBJECT_SHOW,
    EVENT_SYSTEM_FOREGROUND, GA_ROOT, GetAncestor, GetMessageW, MSG, OBJID_WINDOW,
    TranslateMessage, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
};

use crate::protocol::{EventFilter, EventKind};

#[derive(Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct EventFrame<'a> {
    pub sub: u64,
    pub event: &'a Value,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct EventStamp {
    seq: u64,
    at_ms: u64,
}

#[derive(Serialize)]
struct StampedEvent<'a> {
    #[serde(flatten)]
    stamp: EventStamp,
    #[serde(flatten)]
    body: EventBody<'a>,
}

/// The `type` of an event: one for each variant of [`EventBody`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
#[value(rename_all = "snake_case")]
pub enum EventType {
    WindowShown,
    WindowClosed,
    Foreground,
    ProcessExited,
    ProcessCrashed,
    RunEnded,
    LogLine,
    ScreenStable,
    ScreenChanged,
}

impl EventType {
    pub fn all() -> &'static [Self] {
        clap::ValueEnum::value_variants()
    }

    /// Of an event the agent sent. `None` for one of a later vink.
    pub fn of(ev: &Value) -> Option<Self> {
        Self::deserialize(&ev["type"]).ok()
    }

    pub fn kind(self) -> EventKind {
        match self {
            Self::WindowShown | Self::WindowClosed => EventKind::Window,
            Self::Foreground => EventKind::Foreground,
            Self::ProcessExited | Self::ProcessCrashed | Self::RunEnded => EventKind::Process,
            Self::LogLine => EventKind::Log,
            Self::ScreenStable | Self::ScreenChanged => EventKind::Screen,
        }
    }

    /// Makes `filter` ask for the kinds that `types` need, if it names none.
    /// Fails for a type that cannot come, which would be waited for in vain.
    pub fn ask_for(types: &[Self], filter: &mut EventFilter) -> Result<()> {
        if filter.kinds.is_empty() {
            for kind in types.iter().map(|t| t.kind()) {
                if !filter.kinds.contains(&kind) {
                    filter.kinds.push(kind);
                }
            }
        }
        let kinds = kinds(filter);
        for t in types {
            let name = serde_json::to_value(t)?;
            ensure!(
                kinds.contains(&t.kind()),
                "No {name} comes with the kinds asked for: leave the kinds out, or add its own"
            );
            ensure!(
                *t != Self::LogLine || !filter.log_paths.is_empty(),
                "{name} needs the log files to watch"
            );
        }
        Ok(())
    }
}

/// An event as vink tells it now: until alpha.16, those of a process named
/// the label of their run `label`.
pub fn modern(event: Value) -> Value {
    match event {
        Value::Object(fields) if !fields.contains_key("run_label") => fields
            .into_iter()
            .map(|(key, value)| match key.as_str() {
                "label" => ("run_label".to_string(), value),
                _ => (key, value),
            })
            .collect(),
        other => other,
    }
}

#[derive(Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventBody<'a> {
    WindowShown(WindowEvent),
    WindowClosed(WindowEvent),
    Foreground(WindowEvent),
    ProcessExited {
        run_id: String,
        run_label: Option<String>,
        pid: u32,
        process_name: String,
        exit_code: Option<u32>,
    },
    ProcessCrashed {
        run_id: &'a str,
        run_label: Option<String>,
        pid: u32,
        process_name: String,
        exception_code: String,
        exception_name: Option<String>,
        location: Option<String>,
        minidump_path: Option<String>,
        last_frame_path: Option<String>,
        summary: String,
    },
    RunEnded {
        run_id: String,
        run_label: Option<String>,
        process_name: Option<String>,
        exit_code: Option<u32>,
    },
    LogLine {
        path: &'a str,
        line: &'a str,
    },
    ScreenStable {
        hwnd: Option<isize>,
        quiet_ms: u64,
    },
    ScreenChanged {
        hwnd: Option<isize>,
        quiet_ms: u64,
    },
}

#[derive(Clone, Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct WindowEvent {
    hwnd: isize,
    pid: u32,
    process_name: String,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    run_label: Option<String>,
}

/// Recent window, foreground and process events kept for replay.
const KEEP: usize = 1024;

struct Subscriber {
    id: u64,
    filter: EventFilter,
    tx: Sender<Value>,
}

struct Hub {
    next_seq: u64,
    next_sub: u64,
    recent: VecDeque<Value>,
    subscribers: Vec<Subscriber>,
}

static HUB: Mutex<Hub> = Mutex::new(Hub {
    next_seq: 1,
    next_sub: 1,
    recent: VecDeque::new(),
    subscribers: Vec::new(),
});

fn hub() -> std::sync::MutexGuard<'static, Hub> {
    HUB.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn stamp(hub: &mut Hub, body: EventBody<'_>) -> Value {
    let stamp = EventStamp {
        seq: hub.next_seq,
        at_ms: now_ms(),
    };
    hub.next_seq += 1;
    serde_json::to_value(StampedEvent { stamp, body }).unwrap()
}

/// The newest event's seq (0 before the first).
pub fn last_seq() -> u64 {
    hub().next_seq - 1
}

/// Records an event and sends it to every subscriber that wants it.
pub fn publish(body: EventBody<'_>) {
    let mut hub = hub();
    let ev = stamp(&mut hub, body);
    hub.subscribers
        .retain(|s| !wants(&s.filter, &ev) || s.tx.send(ev.clone()).is_ok());
    if hub.recent.len() == KEEP {
        hub.recent.pop_front();
    }
    hub.recent.push_back(ev);
}

/// The kinds a filter asks for: those listed, or by default window,
/// foreground and process events plus log and screen events when it names
/// files to follow or a quiet time.
pub fn kinds(filter: &EventFilter) -> Vec<EventKind> {
    if !filter.kinds.is_empty() {
        return filter.kinds.clone();
    }
    let mut kinds = vec![EventKind::Window, EventKind::Foreground, EventKind::Process];
    if !filter.log_paths.is_empty() {
        kinds.push(EventKind::Log);
    }
    if filter.quiet_ms.is_some() {
        kinds.push(EventKind::Screen);
    }
    kinds
}

fn contains_ci(text: &str, part: &str) -> bool {
    text.to_lowercase().contains(&part.to_lowercase())
}

/// Whether a window, foreground or process event matches `filter`.
fn wants(filter: &EventFilter, ev: &Value) -> bool {
    let Some(kind) = EventType::of(ev).map(EventType::kind) else {
        return false;
    };
    if !kinds(filter).contains(&kind) || matches!(kind, EventKind::Log | EventKind::Screen) {
        return false;
    }
    if let Some(name) = &filter.process_name
        && !ev["process_name"]
            .as_str()
            .is_some_and(|p| crate::process::process_name_matches(p, name))
    {
        return false;
    }
    if let Some(part) = &filter.title_contains
        && kind != EventKind::Process
        && !ev["title"].as_str().is_some_and(|t| contains_ci(t, part))
    {
        return false;
    }
    if let Some(run) = &filter.run_id
        && ev["run_id"].as_str() != Some(run.as_str())
    {
        return false;
    }
    true
}

/// A live subscription: events arrive on `events` until it is dropped.
pub struct Subscription {
    id: u64,
    pub events: Receiver<Value>,
    /// The newest event's seq when it started.
    pub seq: u64,
    stop: Arc<AtomicBool>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        hub().subscribers.retain(|s| s.id != self.id);
    }
}

/// Starts streaming the events `filter` asks for: first the kept ones after
/// `after_seq`, then new ones, plus log lines and screen changes from
/// workers that run until the subscription is dropped.
pub fn subscribe(filter: EventFilter) -> Subscription {
    let (tx, events) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let kinds = kinds(&filter);
    if kinds.contains(&EventKind::Log) {
        for path in &filter.log_paths {
            let (tx, stop) = (tx.clone(), Arc::clone(&stop));
            let (path, contains) = (PathBuf::from(path), filter.contains.clone());
            // Taken now, not when the thread starts, so lines written right
            // after subscribing are not skipped.
            let start = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            std::thread::spawn(move || follow_log(path, start, contains, tx, stop));
        }
    }
    if kinds.contains(&EventKind::Screen) {
        let (tx, stop) = (tx.clone(), Arc::clone(&stop));
        let quiet = Duration::from_millis(filter.quiet_ms.unwrap_or(1000));
        let target = (
            filter.process_name.clone(),
            filter.title_contains.clone(),
            filter.run_id.clone(),
        );
        std::thread::spawn(move || watch_screen(target, quiet, tx, stop));
    }
    let mut hub = hub();
    if let Some(after) = filter.after_seq {
        for ev in hub.recent.iter() {
            if ev["seq"].as_u64().is_some_and(|s| s > after) && wants(&filter, ev) {
                let _ = tx.send(ev.clone());
            }
        }
    }
    let id = hub.next_sub;
    hub.next_sub += 1;
    let seq = hub.next_seq - 1;
    hub.subscribers.push(Subscriber { id, filter, tx });
    Subscription {
        id,
        events,
        seq,
        stop,
    }
}

/// Sends a worker's event to its own subscriber. `false` once nobody
/// listens.
fn deliver(tx: &Sender<Value>, body: EventBody<'_>) -> bool {
    let ev = stamp(&mut hub(), body);
    tx.send(ev).is_ok()
}

/// How often workers look at their file or screen.
const POLL: Duration = Duration::from_millis(200);

/// Sends each new complete line of `path`, from its end when the
/// subscription started. Starts over when the file shrinks (rotated or
/// truncated).
fn follow_log(
    path: PathBuf,
    mut pos: u64,
    contains: Option<String>,
    tx: Sender<Value>,
    stop: Arc<AtomicBool>,
) {
    let shown = path.display().to_string();
    let mut partial = Vec::new();
    while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(POLL);
        let Ok(len) = std::fs::metadata(&path).map(|m| m.len()) else {
            continue;
        };
        if len < pos {
            pos = 0;
            partial.clear();
        }
        if len == pos {
            continue;
        }
        // Share everything, so the writer can keep writing and rotating.
        let Ok(mut file) = open_shared(&path) else {
            continue;
        };
        let mut chunk = Vec::new();
        if file.seek(SeekFrom::Start(pos)).is_err()
            || file.take(1 << 20).read_to_end(&mut chunk).is_err()
        {
            continue;
        }
        pos += chunk.len() as u64;
        partial.extend_from_slice(&chunk);
        while let Some(nl) = partial.iter().position(|&b| b == b'\n') {
            let raw: Vec<u8> = partial.drain(..=nl).collect();
            let line = String::from_utf8_lossy(&raw);
            let line = line.trim_end_matches(['\r', '\n']);
            if contains.as_deref().is_some_and(|c| !contains_ci(line, c)) {
                continue;
            }
            if !deliver(&tx, EventBody::LogLine { path: &shown, line }) {
                return;
            }
        }
    }
}

fn open_shared(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    // FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2 | 0x4)
        .open(path)
}

/// Sends `screen_stable` once what the target shows has not changed for
/// `quiet`, and `screen_changed` when it changes after that. The target is
/// the window that `process_name`/`title_contains`/`run_id` pick, or the screen.
fn watch_screen(
    target: (Option<String>, Option<String>, Option<String>),
    quiet: Duration,
    tx: Sender<Value>,
    stop: Arc<AtomicBool>,
) {
    let (process, title, run_id) = target;
    let mut last = None;
    let mut since = Instant::now();
    let mut stable = false;
    while !stop.load(Ordering::SeqCst) {
        let hwnd = if process.is_some() || title.is_some() || run_id.is_some() {
            match crate::process::find_window(
                None,
                process.as_deref(),
                title.as_deref(),
                run_id.as_deref(),
            ) {
                Ok(Some(w)) => Some(w.hwnd),
                _ => {
                    std::thread::sleep(POLL);
                    continue;
                }
            }
        } else {
            None
        };
        if let Ok(print) = crate::capture::fingerprint(hwnd) {
            let quiet_ms = quiet.as_millis() as u64;
            if last != Some(print) {
                if stable && !deliver(&tx, EventBody::ScreenChanged { hwnd, quiet_ms }) {
                    return;
                }
                last = Some(print);
                since = Instant::now();
                stable = false;
            } else if !stable && since.elapsed() >= quiet {
                if !deliver(&tx, EventBody::ScreenStable { hwnd, quiet_ms }) {
                    return;
                }
                stable = true;
            }
        }
        std::thread::sleep(POLL);
    }
}

/// Starts watching windows, once per agent.
pub fn start() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        std::thread::Builder::new()
            .name("vink-window-events".into())
            .spawn(watch_windows)
            .ok();
    });
}

thread_local! {
    /// Windows announced as shown, to announce when they close (a closed
    /// window can no longer say what it was).
    static SHOWN: std::cell::RefCell<HashMap<isize, WindowEvent>> = Default::default();
}

fn window_fields(hwnd: isize) -> Option<WindowEvent> {
    let win = crate::process::window_info(hwnd)?;
    let (run_id, run_label) =
        crate::runs::run_for_pid(win.pid).map_or((None, None), |(id, label)| (Some(id), label));
    Some(WindowEvent {
        hwnd: win.hwnd,
        pid: win.pid,
        process_name: win.process_name,
        title: win.title,
        run_id,
        run_label,
    })
}

unsafe extern "system" fn on_window_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if hwnd.is_invalid() || id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 {
        return;
    }
    let raw = hwnd.0 as isize;
    match event {
        EVENT_OBJECT_SHOW => {
            if unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd
                || SHOWN.with(|s| s.borrow().contains_key(&raw))
            {
                return;
            }
            let Some(fields) = window_fields(raw) else {
                return;
            };
            if fields.title.trim().is_empty() {
                return;
            }
            SHOWN.with(|s| s.borrow_mut().insert(raw, fields.clone()));
            if let Some(run_id) = crate::runs::run_id_for_pid(fields.pid) {
                // Arm WGC capture off the WinEvent callback thread after a brief
                // pause so D3D/DXGI apps finish creating their swap chain first.
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(300));
                    crate::wgc::arm_window(raw, Some(&run_id));
                });
            }
            publish(EventBody::WindowShown(fields));
        }
        EVENT_OBJECT_DESTROY => {
            if let Some(fields) = SHOWN.with(|s| s.borrow_mut().remove(&raw)) {
                publish(EventBody::WindowClosed(fields));
            }
        }
        EVENT_SYSTEM_FOREGROUND => {
            if let Some(fields) = window_fields(raw) {
                publish(EventBody::Foreground(fields));
            }
        }
        _ => {}
    }
}

fn watch_windows() {
    let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
    unsafe {
        let objects = SetWinEventHook(
            EVENT_OBJECT_DESTROY,
            EVENT_OBJECT_SHOW,
            None,
            Some(on_window_event),
            0,
            0,
            flags,
        );
        let foreground = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(on_window_event),
            0,
            0,
            flags,
        );
        if objects.is_invalid() || foreground.is_invalid() {
            eprintln!("[vink-agent] Could not watch windows: SetWinEventHook failed");
            return;
        }
        // Out-of-context hooks call back through this thread's messages.
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn filter(v: Value) -> EventFilter {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn default_kinds_follow_what_the_filter_names() {
        assert_eq!(
            kinds(&filter(json!({}))),
            [EventKind::Window, EventKind::Foreground, EventKind::Process]
        );
        let k = kinds(&filter(json!({ "log_paths": ["a.log"], "quiet_ms": 500 })));
        assert!(k.contains(&EventKind::Log) && k.contains(&EventKind::Screen));
        assert_eq!(
            kinds(&filter(json!({ "kinds": ["log"] }))),
            [EventKind::Log]
        );
    }

    #[test]
    fn the_types_are_those_that_events_have() {
        let schema = serde_json::to_value(schemars::schema_for!(EventBody)).unwrap();
        let sent: Vec<&Value> = schema["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .map(|variant| &variant["properties"]["type"]["const"])
            .collect();
        assert_eq!(json!(sent), json!(EventType::all()));
        // The command line writes them the same.
        for t in EventType::all() {
            let cli = clap::ValueEnum::to_possible_value(t).unwrap();
            assert_eq!(json!(t), cli.get_name());
        }
    }

    #[test]
    fn a_type_asks_for_its_kind() {
        let ask = |types: Value, filter_: Value| {
            let types: Vec<EventType> = serde_json::from_value(types).unwrap();
            let mut filter = filter(filter_);
            EventType::ask_for(&types, &mut filter).map(|()| json!(filter.kinds))
        };
        let types = json!(["screen_stable", "screen_changed", "run_ended"]);
        assert_eq!(ask(types, json!({})).unwrap(), json!(["screen", "process"]));
        assert_eq!(ask(json!([]), json!({})).unwrap(), json!([]));
        let kinds = json!({ "kinds": ["window"] });
        assert_eq!(
            ask(json!(["window_shown"]), kinds.clone()).unwrap(),
            json!(["window"])
        );
        assert!(ask(json!(["run_ended"]), kinds).is_err());
        assert!(ask(json!(["log_line"]), json!({})).is_err());
        assert!(ask(json!(["log_line"]), json!({ "log_paths": ["a.log"] })).is_ok());
    }

    #[test]
    fn what_belongs_to_a_run_has_its_run_label() {
        let run_label = || Some("x@b".to_string());
        let (pid, process_name) = (1, "x.exe".to_string());
        let events = [
            EventBody::ProcessExited {
                run_id: "r1".into(),
                run_label: run_label(),
                pid,
                process_name: process_name.clone(),
                exit_code: None,
            },
            EventBody::RunEnded {
                run_id: "r1".into(),
                run_label: run_label(),
                process_name: Some(process_name),
                exit_code: None,
            },
        ];
        for body in events {
            let ev = serde_json::to_value(body).unwrap();
            assert_eq!(ev["run_label"], "x@b");
            assert!(ev.get("label").is_none());
            assert_eq!(modern(ev.clone()), ev);
        }
        let old = json!({ "type": "run_ended", "run_id": "r1", "label": null, "seq": 1 });
        let new = modern(old);
        assert!(new["run_label"].is_null() && new.get("label").is_none());
        assert_eq!(new.as_object().unwrap().keys().nth(2).unwrap(), "run_label");
    }

    #[test]
    fn filters_match_process_title_and_run() {
        let shown = json!({ "type": "window_shown", "process_name": "notepad.exe", "title": "Untitled - Notepad" });
        assert!(wants(&filter(json!({})), &shown));
        assert!(wants(&filter(json!({ "process_name": "notepad" })), &shown));
        assert!(!wants(
            &filter(json!({ "process_name": "calc.exe" })),
            &shown
        ));
        assert!(wants(
            &filter(json!({ "title_contains": "notepad" })),
            &shown
        ));
        assert!(!wants(&filter(json!({ "kinds": ["process"] })), &shown));
        // A run filter keeps only that run's events (window, foreground, process).
        assert!(!wants(&filter(json!({ "run_id": "r1" })), &shown));
        let shown_r1 = json!({ "type": "window_shown", "process_name": "notepad.exe", "title": "A", "run_id": "r1" });
        assert!(wants(&filter(json!({ "run_id": "r1" })), &shown_r1));
        assert!(!wants(&filter(json!({ "run_id": "r2" })), &shown_r1));
        let ended = json!({ "type": "run_ended", "run_id": "r1", "process_name": "a.exe" });
        assert!(wants(&filter(json!({ "run_id": "r1" })), &ended));
        assert!(!wants(&filter(json!({ "run_id": "r2" })), &ended));
    }

    #[test]
    fn subscribers_get_kept_events_after_their_seq_then_new_ones() {
        let tag = format!("vink-test-{}.exe", std::process::id());
        let window = |title: &str| WindowEvent {
            hwnd: 0,
            pid: 0,
            process_name: tag.clone(),
            title: title.into(),
            run_id: None,
            run_label: None,
        };
        publish(EventBody::WindowShown(window("one")));
        let first = last_seq();
        publish(EventBody::WindowShown(window("two")));
        let sub = subscribe(filter(json!({ "process_name": tag, "after_seq": first })));
        publish(EventBody::WindowClosed(window("two")));
        let got: Vec<Value> = sub.events.try_iter().collect();
        let titles: Vec<&str> = got.iter().map(|e| e["title"].as_str().unwrap()).collect();
        assert_eq!(titles, ["two", "two"]);
        assert_eq!(got[1]["type"], "window_closed");
        assert!(got[0].get("run_label").is_none());
        assert!(got[0]["seq"].as_u64().unwrap() > first);
    }

    #[test]
    fn follows_new_log_lines_only() {
        let path = std::env::temp_dir().join(format!("vink-events-{}.log", std::process::id()));
        std::fs::write(&path, "old line\n").unwrap();
        // Only log events: window events other tests publish go to the same hub.
        let sub = subscribe(filter(
            json!({ "kinds": ["log"], "log_paths": [path], "contains": "ready" }),
        ));
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        use std::io::Write;
        f.write_all(b"loading\r\nserver READY on 8080\r\nhalf")
            .unwrap();
        let ev = sub.events.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(ev["type"], "log_line");
        assert_eq!(ev["line"], "server READY on 8080");
        assert!(sub.events.recv_timeout(Duration::from_millis(500)).is_err());
        drop(sub);
        let _ = std::fs::remove_file(&path);
    }
}
