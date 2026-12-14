//! Frame provenance and the coordinate contract of actions.
//!
//! The agent registers every capture it takes: the window, its process and
//! that process's start time, the screen area the image shows and its
//! scale. An action that names a frame (`frame_id`) gives x/y in that
//! image's pixels. Before sending input the agent checks that the window is
//! still the captured one, in the same place and size, in the foreground
//! when the action focuses it, and not covered at the target point. If not,
//! it answers `stale_frame`, so the caller observes again instead of
//! clicking blind.

use std::collections::VecDeque;
use std::fmt;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::System::Performance::QueryPerformanceCounter;
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetForegroundWindow, GetSystemMetrics, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, IsWindow, SM_CXSCREEN, SM_CYSCREEN, WindowFromPoint,
};

use crate::protocol::{CaptureMethod, FrameInfo, ImageFormat};

/// Frames remembered per agent; older ids answer `stale_frame`.
const KEEP: usize = 256;

/// The screen rectangle an image shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Area {
    /// The window's client area.
    #[default]
    Client,
    /// The window as DWM draws it (no invisible resize borders), which is
    /// what Windows.Graphics.Capture returns.
    FrameBounds,
    /// `GetWindowRect`, invisible borders included.
    Window,
    /// The primary monitor.
    Screen,
}

/// The action no longer matches the frame it was planned on.
#[derive(Debug)]
pub struct StaleFrame(pub String);

impl fmt::Display for StaleFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "stale_frame: {}. Take a new screenshot and use its frame_id.",
            self.0
        )
    }
}

impl std::error::Error for StaleFrame {}

fn stale(reason: impl Into<String>) -> anyhow::Error {
    StaleFrame(reason.into()).into()
}

/// What a capture request asked for; a later request can only reuse a frame
/// taken with the same options.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub hwnd: Option<isize>,
    pub client_area: bool,
    pub max_width: Option<u32>,
    pub method: CaptureMethod,
    pub format: ImageFormat,
    pub quality: Option<u8>,
}

#[derive(Clone, Debug)]
pub struct Record {
    pub info: FrameInfo,
    pub request: Request,
    pub area: Area,
    /// The screen area the image showed.
    pub rect: RECT,
    pub image_size: (u32, u32),
    pub method_used: String,
    pub blank: bool,
    pub non_black_ratio: f32,
    /// Only looked at; the next frame of its chain takes its place.
    pub transient: bool,
    pub pixel_hash: Option<u64>,
}

pub struct TransientFrame<'a> {
    pub replaces: Option<&'a str>,
    pub pixel_hash: Option<u64>,
}

impl Record {
    pub fn source_size(&self) -> (u32, u32) {
        (
            (self.rect.right - self.rect.left).max(0) as u32,
            (self.rect.bottom - self.rect.top).max(0) as u32,
        )
    }
}

struct Registry {
    next: u64,
    records: VecDeque<Record>,
    transient: VecDeque<Record>,
}

impl Registry {
    fn push(&mut self, record: Record) {
        let records = if record.transient {
            &mut self.transient
        } else {
            &mut self.records
        };
        if records.len() >= KEEP {
            records.pop_front();
        }
        records.push_back(record);
    }

    fn get(&self, id: &str) -> Option<&Record> {
        self.records
            .iter()
            .rev()
            .chain(self.transient.iter().rev())
            .find(|r| r.info.id == id)
    }
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    next: 1,
    records: VecDeque::new(),
    transient: VecDeque::new(),
});

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn qpc() -> i64 {
    let mut now = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut now);
    }
    now
}

fn session_of(pid: u32) -> Option<u32> {
    let mut sid = 0u32;
    unsafe { ProcessIdToSessionId(pid, &mut sid) }
        .is_ok()
        .then_some(sid)
}

/// The process that owns `hwnd` and when that process started.
pub fn identity(hwnd: isize) -> Option<(u32, Option<u64>)> {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid)) };
    (pid != 0).then(|| (pid, process_start(pid)))
}

fn process_start(pid: u32) -> Option<u64> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut created, mut exited, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        let ok = GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user);
        let _ = CloseHandle(handle);
        ok.ok()?;
        Some(((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64)
    }
}

/// The screen rectangle `area` of `hwnd` covers now.
pub fn area_rect(hwnd: Option<isize>, area: Area) -> Result<RECT> {
    let screen = || unsafe {
        RECT {
            left: 0,
            top: 0,
            right: GetSystemMetrics(SM_CXSCREEN),
            bottom: GetSystemMetrics(SM_CYSCREEN),
        }
    };
    let Some(h) = hwnd else {
        return Ok(screen());
    };
    let hwnd = HWND(h as *mut _);
    let mut r = RECT::default();
    match area {
        Area::Screen => r = screen(),
        Area::Client => r = crate::process::window_client_screen_rect(h)?,
        Area::Window => unsafe { GetWindowRect(hwnd, &mut r) }.context("GetWindowRect failed")?,
        Area::FrameBounds => unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&mut r as *mut RECT).cast(),
                std::mem::size_of::<RECT>() as u32,
            )
        }
        .context("DwmGetWindowAttribute(EXTENDED_FRAME_BOUNDS) failed")?,
    }
    Ok(r)
}

/// Remembers a capture and returns its provenance.
#[allow(clippy::too_many_arguments)]
pub fn register(
    request: Request,
    area: Area,
    rect: RECT,
    image_size: (u32, u32),
    method_used: &str,
    blank: bool,
    non_black_ratio: f32,
    content_seq: Option<u64>,
    transient: Option<TransientFrame<'_>>,
) -> FrameInfo {
    let identity = request.hwnd.and_then(identity);
    let source = (
        (rect.right - rect.left).max(1) as f64,
        (rect.bottom - rect.top).max(1) as f64,
    );
    let round = |v: f64| (v * 10_000.0).round() / 10_000.0;
    let mut reg = registry();
    let id = format!("{}-{}", std::process::id(), reg.next);
    reg.next += 1;
    let info = FrameInfo {
        id,
        hwnd: request.hwnd,
        pid: identity.map(|i| i.0),
        generation: identity.and_then(|i| i.1),
        session_id: crate::setup::current_session_id(),
        client_area: request.client_area,
        origin: [rect.left, rect.top],
        scale: [
            round(source.0 / image_size.0.max(1) as f64),
            round(source.1 / image_size.1.max(1) as f64),
        ],
        qpc: qpc(),
        content_seq,
    };
    if let Some(old) = transient.as_ref().and_then(|frame| frame.replaces) {
        reg.transient.retain(|r| r.info.id != old);
    }
    reg.push(Record {
        info: info.clone(),
        request,
        area,
        rect,
        image_size,
        method_used: method_used.to_string(),
        blank,
        non_black_ratio,
        transient: transient.is_some(),
        pixel_hash: transient.and_then(|frame| frame.pixel_hash),
    });
    info
}

pub fn lookup(id: &str) -> Option<Record> {
    registry().get(id).cloned()
}

pub fn find(id: &str) -> Result<Record> {
    lookup(id).ok_or_else(|| {
        stale(format!(
            "frame {id} is unknown to this agent (it was restarted, or the frame is older than its last {KEEP} captures)"
        ))
    })
}

fn rect_text(r: &RECT) -> String {
    format!(
        "{},{} {}x{}",
        r.left,
        r.top,
        r.right - r.left,
        r.bottom - r.top
    )
}

pub(crate) fn root(hwnd: HWND) -> HWND {
    let r = unsafe { GetAncestor(hwnd, GA_ROOT) };
    if r.0.is_null() { hwnd } else { r }
}

/// "'Title' (process.exe)" for messages.
fn describe(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) }.max(0) as usize;
    let title = String::from_utf16_lossy(&buf[..len]);
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let process = crate::process::process_name_for_pid(pid);
    match (title.is_empty(), process.is_empty()) {
        (false, false) => format!("'{title}' ({process})"),
        (true, false) => process,
        (false, true) => format!("'{title}'"),
        (true, true) => format!("window {}", hwnd.0 as isize),
    }
}

/// Checks that the frame's window is the one captured and has not moved;
/// with `focus`, brings it to the front and checks that it is there, unless
/// its app has its own input and needs no focus.
fn check_window(rec: &Record, focus: bool) -> Result<()> {
    let id = &rec.info.id;
    let Some(h) = rec.info.hwnd else {
        let now = area_rect(None, Area::Screen)?;
        if now != rec.rect {
            bail!(stale(format!(
                "the screen changed size since frame {id} (was {}, now {})",
                rect_text(&rec.rect),
                rect_text(&now)
            )));
        }
        return Ok(());
    };
    let hwnd = HWND(h as *mut _);
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        bail!(stale(format!("the window of frame {id} was closed")));
    }
    match (identity(h), rec.info.pid) {
        (Some((pid, _)), Some(was)) if pid != was => bail!(stale(format!(
            "window {h} now belongs to another process (pid {pid}, was {was})"
        ))),
        (Some((_, Some(start))), _) if rec.info.generation.is_some_and(|g| g != start) => {
            bail!(stale(format!(
                "the process of frame {id} was restarted (same pid, new process)"
            )))
        }
        (None, _) => bail!(stale(format!("the window of frame {id} was closed"))),
        _ => {}
    }
    if let Some(pid) = rec.info.pid
        && session_of(pid).is_some_and(|s| s != rec.info.session_id)
    {
        bail!(stale(format!(
            "the window of frame {id} is no longer in session {}",
            rec.info.session_id
        )));
    }
    if focus && !crate::app_input::ready(h) {
        crate::process::focus_window(h).map_err(|e| stale(format!("{e:#}")))?;
        std::thread::sleep(Duration::from_millis(50));
        let fg = unsafe { GetForegroundWindow() };
        if fg.0.is_null() || root(fg) != root(hwnd) {
            bail!(stale(format!(
                "{} is in front of the window of frame {id}",
                describe(fg)
            )));
        }
    }
    let now = area_rect(Some(h), rec.area)?;
    if now != rec.rect {
        bail!(stale(format!(
            "the window moved or was resized since frame {id} (was {}, now {})",
            rect_text(&rec.rect),
            rect_text(&now)
        )));
    }
    Ok(())
}

/// The screen pixel an image pixel of `rec` shows (pixel centers map to
/// pixel centers).
pub fn to_screen(rec: &Record, x: i32, y: i32) -> Result<(i32, i32)> {
    let (w, h) = rec.image_size;
    if x < 0 || y < 0 || x as u32 >= w || y as u32 >= h {
        bail!(
            "({x}, {y}) is outside frame {} ({w}x{h} image)",
            rec.info.id
        );
    }
    let map = |v: i32, scale: f64| ((v as f64 + 0.5) * scale - 0.5).round() as i32;
    Ok((
        rec.info.origin[0] + map(x, rec.info.scale[0]),
        rec.info.origin[1] + map(y, rec.info.scale[1]),
    ))
}

/// Checks that nothing covers the frame's window at a screen point. With its
/// own input, the app gets the click whatever covers it.
fn check_point(rec: &Record, (x, y): (i32, i32)) -> Result<()> {
    let Some(h) = rec.info.hwnd else {
        return Ok(());
    };
    if crate::app_input::ready(h) {
        return Ok(());
    }
    let under = unsafe { WindowFromPoint(POINT { x, y }) };
    if under.0.is_null() || root(under) != root(HWND(h as *mut _)) {
        bail!(stale(format!(
            "{} covers the point ({x}, {y}) of frame {}",
            describe(under),
            rec.info.id
        )));
    }
    Ok(())
}

/// How an action uses its frame.
pub struct Plan<'a> {
    pub frame_id: &'a str,
    /// Image pixels to turn into screen pixels.
    pub points: &'a [(i32, i32)],
    /// How many of `points` must not be covered (a drag may end elsewhere).
    pub hit_test: usize,
    /// Bring the window to the front first (clicks, drags, keys).
    pub focus: bool,
}

/// A checked action: its frame and screen points.
pub struct Checked {
    pub record: Record,
    pub screen: Vec<(i32, i32)>,
}

impl Checked {
    /// The screen points relative to the window (its client area for a
    /// client-area frame), as legacy requests give them: recordings store
    /// these so a replay does not depend on a frame.
    pub fn window_points(&self) -> Vec<(i32, i32)> {
        let origin = self.record.info.hwnd.and_then(|h| {
            let area = if self.record.info.client_area {
                Area::Client
            } else {
                Area::Window
            };
            area_rect(Some(h), area).ok()
        });
        self.screen
            .iter()
            .map(|&(x, y)| match origin {
                Some(r) => (x - r.left, y - r.top),
                None => (x, y),
            })
            .collect()
    }
}

/// Resolves an action's frame and checks every precondition.
pub fn check(plan: Plan) -> Result<Checked> {
    let record = find(plan.frame_id)?;
    let screen = plan
        .points
        .iter()
        .map(|&(x, y)| to_screen(&record, x, y))
        .collect::<Result<Vec<_>>>()?;
    check_window(&record, plan.focus)?;
    for &p in screen.iter().take(plan.hit_test) {
        check_point(&record, p)?;
    }
    Ok(Checked { record, screen })
}

/// The earlier frame `since` when the target still shows exactly it: same
/// request, same window and process, same place, and no new frame presented.
pub fn unchanged_since(since: &str, request: &Request, content_seq: Option<u64>) -> Option<Record> {
    let rec = lookup(since)?;
    if rec.request != *request
        || rec.info.content_seq.is_none()
        || rec.info.content_seq != content_seq
    {
        return None;
    }
    if let Some(h) = rec.info.hwnd {
        let (pid, start) = identity(h)?;
        if Some(pid) != rec.info.pid || start != rec.info.generation {
            return None;
        }
    }
    (area_rect(rec.info.hwnd, rec.area).ok()? == rec.rect).then_some(rec)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Request {
        Request {
            hwnd: None,
            client_area: false,
            max_width: Some(1024),
            method: CaptureMethod::Auto,
            format: ImageFormat::Png,
            quality: None,
        }
    }

    fn rect(w: i32, h: i32) -> RECT {
        RECT {
            left: 100,
            top: 50,
            right: 100 + w,
            bottom: 50 + h,
        }
    }

    #[test]
    fn image_pixels_map_to_screen_pixels() {
        let info = register(
            request(),
            Area::Screen,
            rect(2048, 1000),
            (1024, 500),
            "test",
            false,
            1.0,
            None,
            None,
        );
        assert_eq!(info.scale, [2.0, 2.0]);
        let rec = lookup(&info.id).unwrap();
        assert_eq!(rec.source_size(), (2048, 1000));
        // Corners land on the area's corners, the center on its center.
        assert_eq!(to_screen(&rec, 0, 0).unwrap(), (101, 51));
        assert_eq!(to_screen(&rec, 1023, 499).unwrap(), (2147, 1049));
        assert!(to_screen(&rec, 1024, 0).is_err());
        assert!(to_screen(&rec, -1, 0).is_err());
    }

    #[test]
    fn unknown_frames_are_stale() {
        let err = check(Plan {
            frame_id: "0-0",
            points: &[(1, 1)],
            hit_test: 1,
            focus: false,
        })
        .err()
        .unwrap();
        assert!(err.downcast_ref::<StaleFrame>().is_some(), "{err:#}");
        assert!(format!("{err:#}").starts_with("stale_frame: frame 0-0 is unknown"));
    }

    #[test]
    fn frames_without_a_content_counter_are_never_reused() {
        let info = register(
            request(),
            Area::Screen,
            area_rect(None, Area::Screen).unwrap(),
            (10, 10),
            "gdi",
            false,
            1.0,
            None,
            None,
        );
        assert!(unchanged_since(&info.id, &request(), None).is_none());
        let info = register(
            request(),
            Area::Screen,
            area_rect(None, Area::Screen).unwrap(),
            (10, 10),
            "wgc",
            false,
            1.0,
            Some(7),
            None,
        );
        assert!(unchanged_since(&info.id, &request(), Some(7)).is_some());
        assert!(unchanged_since(&info.id, &request(), Some(8)).is_none());
        let other = Request {
            max_width: None,
            ..request()
        };
        assert!(unchanged_since(&info.id, &other, Some(7)).is_none());
    }

    #[test]
    fn a_live_view_keeps_one_frame_and_spares_the_others() {
        fn take(transient: Option<TransientFrame<'_>>) -> String {
            let size = (10, 10);
            register(
                request(),
                Area::Screen,
                rect(10, 10),
                size,
                "t",
                false,
                1.0,
                None,
                transient,
            )
            .id
        }
        let for_actions = take(None);
        let mut shown = take(Some(TransientFrame {
            replaces: Some(&for_actions),
            pixel_hash: None,
        }));
        for _ in 0..KEEP {
            let next = take(Some(TransientFrame {
                replaces: Some(&shown),
                pixel_hash: None,
            }));
            assert!(lookup(&shown).is_none());
            shown = next;
        }
        assert!(lookup(&shown).unwrap().transient);
        assert!(lookup(&for_actions).is_some());
    }

    #[test]
    fn registry_forgets_the_oldest_frames() {
        let info = register(
            request(),
            Area::Screen,
            rect(10, 10),
            (10, 10),
            "t",
            false,
            1.0,
            None,
            None,
        );
        let record = lookup(&info.id).unwrap();
        let mut reg = Registry {
            next: 1,
            records: VecDeque::new(),
            transient: VecDeque::new(),
        };
        for i in 0..=KEEP {
            let mut r = record.clone();
            r.info.id = format!("x-{i}");
            reg.push(r);
        }
        assert_eq!(reg.records.len(), KEEP);
        assert!(reg.get("x-0").is_none());
        assert!(reg.get(&format!("x-{KEEP}")).is_some());
    }
}
