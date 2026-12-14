//! The mouse and keyboard of a person who watches a window (`live_input`).
//!
//! Other input requests are whole actions, such as a click. A live view sends
//! what a hand does as it happens: a button goes down now and up later. Keys
//! and buttons that are down therefore belong to the client's connection and
//! carry a lease (see `keys.rs`); each request renews it, also an empty one.
//!
//! The answer says what the app does with the cursor, so the view knows when
//! the app wants the mouse's movement instead of its position.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
    CURSORINFO, GA_ROOTOWNER, GetAncestor, GetClipCursor, GetCursorInfo, GetForegroundWindow,
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
};

use crate::app_input::AppInput;
use crate::input::{
    ScancodeKey, resolve_screen_xy, send_mouse_move, send_mouse_move_relative, send_mouse_wheel,
    send_unicode_text,
};
use crate::keys::Held;
use crate::protocol::LiveEvent;
use crate::provenance::{Area, area_rect};

/// Clients renew it well before it ends, so it only ends when they hang.
pub const DEFAULT_LEASE_MS: u64 = 3_000;

/// What a `live_input` request found.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct LiveInputReply {
    /// Events sent to the app.
    pub sent: usize,
    /// Keys and buttons this client holds down, in any app.
    pub held: usize,
    /// The app has its own keyboard and mouse.
    pub own_input: bool,
    /// The app hides the cursor.
    pub cursor_hidden: bool,
    /// The app keeps the cursor inside an area.
    pub cursor_confined: bool,
    /// Who controls the app (feature `control_turns`, see `turns.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controller: Option<crate::turns::Controller>,
    /// This client is the person who controls it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_control: bool,
}

/// Whether an event is a person acting on the app, who then takes control of it
/// from the agent. Passing over it with the mouse is not.
pub fn takes_control(event: &LiveEvent) -> bool {
    match event {
        LiveEvent::Button { down, .. } | LiveEvent::Key { down, .. } => *down,
        LiveEvent::Wheel { .. } | LiveEvent::Text { .. } | LiveEvent::MoveBy { .. } => true,
        LiveEvent::Move { .. } => false,
    }
}

/// Whether an event needs the window in front when it uses the session's
/// input. Moving the cursor over a window does not.
fn needs_focus(event: &LiveEvent) -> bool {
    match event {
        LiveEvent::Button { down, .. } | LiveEvent::Key { down, .. } => *down,
        LiveEvent::Wheel { .. } | LiveEvent::Text { .. } => true,
        LiveEvent::Move { .. } | LiveEvent::MoveBy { .. } => false,
    }
}

/// The window, or a dialog it owns, is in front.
fn in_front(window: isize) -> bool {
    let front = unsafe { GetForegroundWindow() };
    front.0 as isize == window
        || unsafe { GetAncestor(front, GA_ROOTOWNER) } == HWND(window as *mut _)
}

/// Only what goes up, for a window that is gone: a key may still be down in the
/// session.
pub fn let_go(events: &[LiveEvent], connection: u64) {
    let up = events.iter().filter(|e| {
        matches!(
            e,
            LiveEvent::Key { down: false, .. } | LiveEvent::Button { down: false, .. }
        )
    });
    for event in up {
        let _ = send(None, event, None, DEFAULT_LEASE_MS, connection);
    }
}

/// Sends `events` to `window` in order. Points are pixels of its `area`.
pub fn run(
    window: isize,
    area: Area,
    events: &[LiveEvent],
    lease_ms: u64,
    connection: u64,
) -> Result<LiveInputReply> {
    // A view also asks while its app is minimized, which has to stay so.
    let app = (events.is_empty() || crate::app_input::ready(window))
        .then(|| AppInput::of_window(window))
        .flatten();
    // First: the events may take longer than what is left of the leases.
    crate::keys::renew(connection, lease_ms);
    if app.is_none() && events.iter().any(needs_focus) && !in_front(window) {
        crate::process::focus_window(window)?;
    }
    let rect = if events.iter().any(|e| matches!(e, LiveEvent::Move { .. })) {
        Some(area_rect(Some(window), area).context("Could not find where the window is")?)
    } else {
        None
    };
    for event in events {
        send(app.as_ref(), event, rect, lease_ms, connection)?;
    }
    if events.iter().any(needs_focus) {
        crate::perf::note_input_for_hwnd(window);
    }
    let (cursor_hidden, cursor_confined) = match &app {
        Some(app) => (app.hides_cursor(), app.confines_cursor()),
        None if in_front(window) => session_cursor(),
        None => (false, false),
    };
    Ok(LiveInputReply {
        sent: events.len(),
        held: crate::keys::held_by(connection),
        own_input: app.is_some(),
        cursor_hidden,
        cursor_confined,
        ..LiveInputReply::default()
    })
}

fn send(
    app: Option<&AppInput>,
    event: &LiveEvent,
    rect: Option<RECT>,
    lease_ms: u64,
    connection: u64,
) -> Result<()> {
    let hold = |item: Held, down: bool, double: bool| {
        if down {
            crate::keys::hold(app, item, double, lease_ms, connection)
        } else {
            crate::keys::let_go(app, item, connection)
        }
    };
    match event {
        &LiveEvent::Move { x, y } => match app {
            Some(app) => {
                let (x, y) = resolve_screen_xy(x, y, rect);
                app.move_to(x, y)
            }
            None => send_mouse_move(x, y, rect).map(drop),
        },
        &LiveEvent::MoveBy { dx, dy } => match app {
            Some(app) => app.move_by(dx, dy, 1, 0),
            None => send_mouse_move_relative(dx, dy, 1, 0),
        },
        &LiveEvent::Button {
            button,
            down,
            double,
        } => hold(Held::Button(button), down, double),
        &LiveEvent::Wheel { units, horizontal } => match app {
            Some(app) => app.wheel(units, horizontal),
            None => send_mouse_wheel(units, horizontal),
        },
        &LiveEvent::Key {
            scancode,
            extended,
            down,
        } => {
            let key = ScancodeKey {
                code: scancode,
                extended,
            };
            hold(Held::Key(key), down, false)
        }
        LiveEvent::Text { text } => match app {
            Some(app) => app.text(text, 0, 0).map(drop),
            None => send_unicode_text(text, 0, 0).map(drop),
        },
    }
}

/// Whether the session's cursor is hidden, and whether it is kept inside an
/// area smaller than the screen.
fn session_cursor() -> (bool, bool) {
    let mut info = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    let hidden = unsafe { GetCursorInfo(&mut info) }.is_ok() && info.flags.0 == 0;
    let mut clip = RECT::default();
    let clipped = unsafe { GetClipCursor(&mut clip) }.is_ok();
    let (width, height) = unsafe {
        (
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    let smaller = clip.right - clip.left < width || clip.bottom - clip.top < height;
    (hidden, clipped && smaller)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::MouseButton;

    #[test]
    fn only_pressing_and_typing_bring_the_window_to_the_front() {
        let button = |down| LiveEvent::Button {
            button: MouseButton::Left,
            down,
            double: false,
        };
        assert!(needs_focus(&button(true)));
        assert!(!needs_focus(&button(false)), "it may have lost it since");
        assert!(!needs_focus(&LiveEvent::Move { x: 1, y: 2 }));
        assert!(!needs_focus(&LiveEvent::MoveBy { dx: 1, dy: 2 }));
        assert!(needs_focus(&LiveEvent::Text { text: "a".into() }));
    }

    #[test]
    fn only_acting_on_an_app_takes_control_of_it() {
        let key = |down| LiveEvent::Key {
            scancode: 0x1E,
            extended: false,
            down,
        };
        assert!(takes_control(&key(true)));
        assert!(!takes_control(&key(false)), "it was pressed before");
        assert!(!takes_control(&LiveEvent::Move { x: 1, y: 2 }));
        // Captured, so the app's camera turns.
        assert!(takes_control(&LiveEvent::MoveBy { dx: 1, dy: 2 }));
    }
}
