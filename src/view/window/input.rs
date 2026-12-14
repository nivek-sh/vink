//! What the view's window does with the mouse and keyboard: give them to the
//! app of one cell, and keep the mouse for apps that want its movement.
//!
//! The window sends only while it is in front. Alt+Tab, Alt+F4, the Windows
//! key and the media keys stay on the desktop.

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_ESCAPE, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, MOUSE_MOVE_ABSOLUTE, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RID_INPUT, RIDEV_REMOVE, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CheckMenuItem, ClipCursor, EnableMenuItem, GetClientRect, GetCursorPos,
    GetSystemMenu, GetSystemMetrics, HTCLIENT, IDC_ARROW, LoadCursorW, MF_BYCOMMAND, MF_CHECKED,
    MF_ENABLED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SetCursor, SetCursorPos, WM_CHAR, WM_INPUT, WM_KEYDOWN, WM_KEYUP,
    WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN,
    WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDBLCLK,
    WM_XBUTTONDOWN, WM_XBUTTONUP, XBUTTON1, XBUTTON2,
};
use windows::core::w;

use super::WindowContext;
use super::record::Pick;
use crate::protocol::{LiveEvent, MouseButton};
use crate::view::control::{
    ControlOptions, Hands, KeyPress, Modifiers, PointerMode, Pressed, Shortcut, Turn,
    absolute_delta, key_of, title_note, to_app,
};
use crate::view::layout::{CellStatus, Rect, fit_letterbox};
use crate::view::record::Seen;

/// The command of the window's menu that turns input on and off. Windows keeps
/// the numbers from 0xF000 and the low four bits.
pub(super) const CONTROL_COMMAND: usize = 0x0010;
/// The one that returns the apps the person controls to the agent.
pub(super) const GIVE_BACK_COMMAND: usize = 0x0020;

const OLD_AGENT: &str =
    "the agent is older than this vink; run `vink shutdown` and `vink up` to update it";

/// The mouse, while the view keeps it.
struct Captured {
    /// Where the cursor was, to put it back.
    from: POINT,
    /// Last position of a mouse that only reports where it is.
    last: Option<(i32, i32)>,
}

pub(super) struct WindowInput {
    options: ControlOptions,
    on: bool,
    /// The window has the focus.
    front: bool,
    hands: Hands,
    captured: Option<Captured>,
    /// The release key: captured or not whatever the mode says. A click goes
    /// back to what the mode says.
    asked: Option<bool>,
    /// The app got a click or key since the view came to the front.
    engaged: bool,
    last_move: Option<(i32, i32)>,
    /// The next `WM_CHAR` is text without a key, and its first half.
    character: bool,
    half: Option<u16>,
    problem: Option<&'static str>,
    /// The characters of the key message at hand (`record::typed_by`).
    pub(super) typed: Option<String>,
    /// The next click picks what a recording expects.
    pub(super) pick: Option<Pick>,
}

impl WindowInput {
    /// With a single target, it has the keyboard from the start.
    pub(super) fn new(options: ControlOptions, targets: usize) -> Self {
        let mut hands = Hands::default();
        hands.give_to((targets == 1).then_some(0));
        Self {
            on: options.on,
            options,
            front: false,
            hands,
            captured: None,
            asked: None,
            engaged: false,
            last_move: None,
            character: false,
            half: None,
            problem: None,
            typed: None,
            pick: None,
        }
    }

    pub(super) fn is_on(&self) -> bool {
        self.on
    }

    /// Keeps the mouse free until the next click on the app.
    pub(super) fn free_mouse(&mut self) {
        self.asked = Some(false);
    }

    /// The cell that has the mouse and keyboard, when the view sends them.
    pub(super) fn target(&self) -> Option<usize> {
        self.hands.target().filter(|_| self.on)
    }
}

/// Messages that [`WindowContext::on_input`] wants.
pub(super) fn is_input(msg: u32) -> bool {
    matches!(
        msg,
        WM_SETFOCUS
            | WM_KILLFOCUS
            | WM_SETCURSOR
            | WM_INPUT
            | WM_MOUSEMOVE
            | WM_MOUSEWHEEL
            | WM_MOUSEHWHEEL
            | WM_KEYDOWN
            | WM_KEYUP
            | WM_SYSKEYDOWN
            | WM_SYSKEYUP
            | WM_CHAR
            | WM_LBUTTONDOWN
            | WM_LBUTTONDBLCLK
            | WM_LBUTTONUP
            | WM_RBUTTONDOWN
            | WM_RBUTTONDBLCLK
            | WM_RBUTTONUP
            | WM_MBUTTONDOWN
            | WM_MBUTTONDBLCLK
            | WM_MBUTTONUP
            | WM_XBUTTONDOWN
            | WM_XBUTTONDBLCLK
            | WM_XBUTTONUP
    )
}

/// The button of a message, whether it goes down and whether it is the second
/// press of a double click.
fn button_of(msg: u32, wparam: WPARAM) -> Option<(MouseButton, bool, bool)> {
    use MouseButton as B;
    let x_button = || match ((wparam.0 >> 16) & 0xFFFF) as u16 {
        XBUTTON1 => Some(B::X1),
        XBUTTON2 => Some(B::X2),
        _ => None,
    };
    Some(match msg {
        WM_LBUTTONDOWN => (B::Left, true, false),
        WM_LBUTTONDBLCLK => (B::Left, true, true),
        WM_LBUTTONUP => (B::Left, false, false),
        WM_RBUTTONDOWN => (B::Right, true, false),
        WM_RBUTTONDBLCLK => (B::Right, true, true),
        WM_RBUTTONUP => (B::Right, false, false),
        WM_MBUTTONDOWN => (B::Middle, true, false),
        WM_MBUTTONDBLCLK => (B::Middle, true, true),
        WM_MBUTTONUP => (B::Middle, false, false),
        WM_XBUTTONDOWN => (x_button()?, true, false),
        WM_XBUTTONDBLCLK => (x_button()?, true, true),
        WM_XBUTTONUP => (x_button()?, false, false),
        _ => return None,
    })
}

fn point_of(lparam: LPARAM) -> (i32, i32) {
    let v = lparam.0 as u32;
    (
        i32::from((v & 0xFFFF) as i16),
        i32::from((v >> 16) as u16 as i16),
    )
}

fn modifiers() -> Modifiers {
    let down = |vk: u16| unsafe { GetKeyState(vk.into()) } < 0;
    Modifiers {
        ctrl: down(VK_CONTROL.0),
        alt: down(VK_MENU.0),
        shift: down(VK_SHIFT.0),
    }
}

/// Asks for the mouse's movement, or stops.
fn raw_mouse(hwnd: HWND, on: bool) -> bool {
    let device = RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: 2,
        dwFlags: if on { Default::default() } else { RIDEV_REMOVE },
        hwndTarget: if on { hwnd } else { HWND::default() },
    };
    unsafe { RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32) }.is_ok()
}

/// Adds the command to the window's menu.
pub(super) fn add_menu(hwnd: HWND, on: bool) {
    unsafe {
        let menu = GetSystemMenu(hwnd, false);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            CONTROL_COMMAND,
            w!("Control with mouse and keyboard"),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING | MF_GRAYED,
            GIVE_BACK_COMMAND,
            w!("Give control back to the agent"),
        );
    }
    check_menu(hwnd, on);
}

/// The menu only offers to give back what the person has.
fn enable_give_back(hwnd: HWND, enabled: bool) {
    let state = if enabled { MF_ENABLED } else { MF_GRAYED };
    unsafe {
        let menu = GetSystemMenu(hwnd, false);
        let _ = EnableMenuItem(menu, GIVE_BACK_COMMAND as u32, MF_BYCOMMAND | state);
    }
}

fn check_menu(hwnd: HWND, on: bool) {
    let state = if on { MF_CHECKED } else { MF_UNCHECKED };
    unsafe {
        let menu = GetSystemMenu(hwnd, false);
        CheckMenuItem(menu, CONTROL_COMMAND as u32, (MF_BYCOMMAND | state).0);
    }
}

impl WindowContext {
    /// What the title says about input.
    pub(super) fn input_note(&self) -> String {
        let input = &self.input;
        if let Some(problem) = input.problem {
            return format!(" ({problem})");
        }
        let answer = input.target().map(|i| self.state.lanes[i].answer());
        // In a grid, the header of each cell says it too.
        let only = (self.state.cells.len() == 1).then_some(0);
        let turn = input.target().or(only).map(|i| self.state.turn(i));
        title_note(
            input.on,
            input.captured.is_some(),
            input.options.lease_ms > 0,
            turn.unwrap_or(Turn::Unknown),
            answer.as_ref().and_then(|a| a.error.as_deref()),
            &input.options.release_key,
        )
    }

    /// Whether a message is the key that shows and hides the details panel.
    /// Its first press only, so that holding it does not blink the panel.
    pub(super) fn is_details_key(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
        if msg != WM_KEYDOWN && msg != WM_SYSKEYDOWN || lparam.0 >> 30 & 1 != 0 {
            return false;
        }
        let modifiers = modifiers();
        match key_of(wparam.0 as u16, lparam.0, modifiers.alt) {
            KeyPress::App(key) => self.details.key.is(key, modifiers),
            _ => false,
        }
    }

    /// The view's keys, for the details panel.
    pub(super) fn keys(&self, details: &Shortcut) -> String {
        let mut lines = vec![
            "Keys".to_string(),
            format!("{details}: show or hide this panel"),
        ];
        if self.input.on {
            let release = &self.input.options.release_key;
            lines.push(format!("{release}: release the mouse, or capture it"));
        }
        if self.state.recorder.is_offered() {
            lines.push("Escape: stop picking an area to check".into());
        }
        lines.push("Right-click the title bar: control, recording and this panel".into());
        if self.input.on {
            lines.push(
                "Alt+Tab, Alt+F4, the Windows key and media keys stay on your desktop".into(),
            );
        }
        lines.join("\n")
    }

    /// What the details panel says about one app.
    pub(super) fn details(&self, index: usize) -> String {
        let mut lines = Vec::new();
        {
            let cell = self.state.cells[index].lock();
            lines.push(cell.title.clone().unwrap_or_else(|| cell.label.clone()));
            if let Some(run) = &cell.run_id {
                lines.push(format!("run {run}"));
            }
            lines.push(format!("{} frames", cell.frames_received));
        }
        let turn = self.state.turn(index).text();
        lines.push(turn.unwrap_or("this agent does not take turns").to_string());
        let input = &self.input;
        lines.push(match () {
            _ if !input.on => "mouse and keyboard stay here".to_string(),
            _ if input.target() != Some(index) && self.state.cells.len() > 1 => {
                "click it to send it your mouse and keyboard".to_string()
            }
            _ if input.captured.is_some() => {
                format!("mouse captured: {} releases it", input.options.release_key)
            }
            _ if self.holds_hover_back() => {
                "mouse free: moving over the picture does not reach the app until you click it"
                    .to_string()
            }
            _ => "mouse and keyboard go to the app".to_string(),
        });
        let app = self.state.lanes[index].answer();
        lines.push(
            match (app.cursor_hidden, app.cursor_confined) {
                (true, true) => "the app hides its cursor and keeps it in place",
                (true, false) => "the app hides its cursor",
                (false, true) => "the app keeps its cursor inside an area",
                (false, false) => "the app shows its cursor",
            }
            .to_string(),
        );
        lines.join("\n")
    }

    /// The app that the person's last input did not reach, and why, while
    /// it still does not.
    pub(super) fn input_failure(&self) -> Option<(usize, String)> {
        if !self.input.on {
            return None;
        }
        let only = (self.state.cells.len() == 1).then_some(0);
        let lane = self.input.target().or(only)?;
        Some((lane, self.state.lanes[lane].answer().error?))
    }

    /// The menu's command.
    pub(super) fn toggle_control(&mut self, hwnd: HWND) {
        let on = !self.input.on;
        self.input.problem = None;
        if on && !self.state.agents_take_input() {
            self.input.problem = Some(OLD_AGENT);
        } else {
            if !on {
                self.give_back(hwnd);
            }
            self.input.on = on;
            self.input.asked = None;
            check_menu(hwnd, on);
        }
        self.update_input(hwnd);
        super::notify_repaint(&self.state);
    }

    /// Returns every app the person controls to the agent. The next click or
    /// key takes control again.
    pub(super) fn give_back(&mut self, hwnd: HWND) {
        self.let_go();
        self.input.engaged = false;
        self.input.asked = None;
        for lane in &self.state.lanes {
            if lane.answer().has_control {
                lane.give_back();
            }
        }
        self.update_input(hwnd);
    }

    fn push(&mut self, event: LiveEvent) {
        let seen = Seen {
            typed: self.input.typed.take(),
            ..Default::default()
        };
        if let Some(i) = self.input.hands.target() {
            self.push_to(i, event, seen);
        }
    }

    /// The only way for an event to an app, and into a recording of it.
    fn push_to(&self, index: usize, event: LiveEvent, seen: Seen) {
        let size = || self.state.cells.get(index)?.lock().known_size;
        let seen = Seen {
            captured: self.input.captured.is_some(),
            size: size(),
            ..seen
        };
        let mark = self.state.recorder.mark(index, seen);
        self.state.lanes[index].push_marked(event, mark);
    }

    /// What the view lets go of, the person may still hold.
    fn push_let_go(&self, index: usize, up: Vec<LiveEvent>) {
        for event in up {
            let seen = Seen {
                let_go: true,
                ..Default::default()
            };
            self.push_to(index, event, seen);
        }
    }

    fn let_go(&mut self) {
        let up = self.input.hands.let_go();
        if let Some(i) = self.input.hands.target() {
            self.push_let_go(i, up);
        }
    }

    /// Where a live target is drawn, in the window's client area, and the size
    /// of what it shows.
    pub(super) fn image(&self, hwnd: HWND, index: usize) -> Option<(Rect, (u32, u32))> {
        let cell = self.cells(hwnd).into_iter().find(|c| c.index == index)?;
        let data = self.state.cells.get(index)?.lock();
        if data.status != CellStatus::Live {
            return None;
        }
        let frame = data.frame.as_ref()?;
        let image = fit_letterbox(cell.content, frame.width, frame.height);
        (!image.is_empty()).then_some((image, data.known_size?))
    }

    /// Tells the targets who has the mouse, and captures or releases it. Also
    /// after the window moved, or an app did something with its cursor.
    pub(super) fn update_input(&mut self, hwnd: HWND) {
        let target = self.input.target().filter(|_| self.input.front);
        for (i, lane) in self.state.lanes.iter().enumerate() {
            lane.set_active(target == Some(i));
        }
        let mut lanes = self.state.lanes.iter();
        enable_give_back(hwnd, lanes.any(|lane| lane.answer().has_control));
        let place = target.and_then(|i| Some((i, self.image(hwnd, i)?.0)));
        let wanted = place.filter(|(i, _)| {
            self.input
                .asked
                .unwrap_or_else(|| match self.input.options.pointer {
                    PointerMode::Free => false,
                    PointerMode::Capture => self.input.engaged,
                    PointerMode::Auto => {
                        self.input.engaged && self.state.lanes[*i].wants_movement()
                    }
                })
        });
        match wanted {
            Some((_, image)) => self.capture(hwnd, image),
            None => self.release(hwnd),
        }
    }

    /// Keeps the cursor, hidden, in the middle of the image.
    fn capture(&mut self, hwnd: HWND, image: Rect) {
        let mut middle = POINT {
            x: image.x + image.width / 2,
            y: image.y + image.height / 2,
        };
        let mut from = POINT::default();
        unsafe {
            let _ = ClientToScreen(hwnd, &mut middle);
            let _ = GetCursorPos(&mut from);
        }
        if self.input.captured.is_none() {
            if !raw_mouse(hwnd, true) {
                return;
            }
            self.input.captured = Some(Captured { from, last: None });
            unsafe { SetCursor(None) };
            super::notify_repaint(&self.state);
        }
        let pixel = RECT {
            left: middle.x,
            top: middle.y,
            right: middle.x + 1,
            bottom: middle.y + 1,
        };
        let _ = unsafe { ClipCursor(Some(&pixel)) };
    }

    fn release(&mut self, hwnd: HWND) {
        let Some(captured) = self.input.captured.take() else {
            return;
        };
        raw_mouse(hwnd, false);
        unsafe {
            let _ = ClipCursor(None);
            let _ = SetCursorPos(captured.from.x, captured.from.y);
            SetCursor(LoadCursorW(None, IDC_ARROW).ok());
        }
        super::notify_repaint(&self.state);
    }

    /// `None` leaves the message to Windows.
    pub(super) fn on_input(
        &mut self,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        const DONE: Option<LRESULT> = Some(LRESULT(0));
        match msg {
            WM_SETFOCUS | WM_KILLFOCUS => {
                self.input.front = msg == WM_SETFOCUS;
                if !self.input.front {
                    self.let_go();
                    self.input.engaged = false;
                    self.input.asked = None;
                    self.input.last_move = None;
                }
                self.update_input(hwnd);
                return None;
            }
            WM_SETCURSOR => {
                let here = lparam.0 as u32 & 0xFFFF == HTCLIENT;
                if self.input.captured.is_none() || !here {
                    return None;
                }
                unsafe { SetCursor(None) };
                return Some(LRESULT(1));
            }
            _ if !self.input.on || !self.input.front => return None,
            _ => {}
        }
        if let Some((button, down, double)) = button_of(msg, wparam) {
            self.on_button(hwnd, button, down, double, point_of(lparam));
            // Windows asks for TRUE from a window that handles WM_XBUTTON*.
            return Some(LRESULT(isize::from(button.is_x())));
        }
        match msg {
            WM_MOUSEMOVE => {
                if self.input.captured.is_none() && !self.holds_hover_back() {
                    self.move_to(hwnd, point_of(lparam), false);
                }
                DONE
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let (x, y) = point_of(lparam);
                let mut at = POINT { x, y };
                let _ = unsafe { ScreenToClient(hwnd, &mut at) };
                if self.input.captured.is_some() || self.move_to(hwnd, (at.x, at.y), false) {
                    self.push(LiveEvent::Wheel {
                        units: i32::from((wparam.0 >> 16) as u16 as i16),
                        horizontal: msg == WM_MOUSEHWHEEL,
                    });
                }
                DONE
            }
            WM_INPUT => {
                if let Some((dx, dy)) = self.raw_movement(lparam) {
                    self.push(LiveEvent::MoveBy { dx, dy });
                }
                // Windows frees the event.
                None
            }
            WM_CHAR => {
                if std::mem::take(&mut self.input.character) {
                    self.on_character(wparam.0 as u16);
                }
                DONE
            }
            WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
                let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
                self.on_key(hwnd, wparam.0 as u16, lparam, down)
            }
            _ => None,
        }
    }

    /// Sends where the mouse is over the target. Returns whether it is.
    /// `always` also sends a place it is at already, or outside.
    /// Whether passing over the picture stays here: the mouse is free, and
    /// the app reads it as movement, so each position would turn a game's
    /// camera. A click sends the mouse again. `--pointer free` sends it all.
    fn holds_hover_back(&self) -> bool {
        self.input.options.pointer != PointerMode::Free
            && !self.input.hands.holds_button()
            && self
                .input
                .hands
                .target()
                .is_some_and(|i| self.state.lanes[i].wants_movement())
    }

    fn move_to(&mut self, hwnd: HWND, at: (i32, i32), always: bool) -> bool {
        let target = self.input.hands.target();
        let Some((image, size)) = target.and_then(|i| self.image(hwnd, i)) else {
            return false;
        };
        if !always && !image.contains(at) && !self.input.hands.holds_button() {
            return false;
        }
        let (x, y) = to_app(image, size, at);
        // Windows also says that the mouse moved when the window did.
        if always || self.input.last_move != Some((x, y)) {
            self.input.last_move = Some((x, y));
            self.push(LiveEvent::Move { x, y });
        }
        true
    }

    fn on_button(
        &mut self,
        hwnd: HWND,
        button: MouseButton,
        down: bool,
        double: bool,
        at: (i32, i32),
    ) {
        if let Some(pick) = self.input.pick.filter(|_| down) {
            self.on_pick(hwnd, pick, at);
            return;
        }
        let button = Pressed::Button(button);
        let captured = self.input.captured.is_some();
        if !down {
            if let Some(event) = self.input.hands.release(button) {
                if !captured {
                    self.move_to(hwnd, at, true);
                }
                self.push(event);
            }
            if !self.input.hands.holds_button() {
                let _ = unsafe { ReleaseCapture() };
            }
            return;
        }
        if !captured {
            let hit = self.cells(hwnd).into_iter().find(|c| c.outer.contains(at));
            let Some(hit) = hit else {
                return;
            };
            if let Some((old, up)) = self.input.hands.give_to(Some(hit.index)) {
                self.push_let_go(old, up);
            }
            let inside = self
                .image(hwnd, hit.index)
                .is_some_and(|(image, _)| image.contains(at));
            if inside {
                // The app must see a drag that leaves the view.
                unsafe { SetCapture(hwnd) };
                self.move_to(hwnd, at, true);
                self.input.engaged = true;
                self.input.asked = None;
            }
            self.update_input(hwnd);
            super::notify_repaint(&self.state);
            if !inside {
                return;
            }
        }
        if let Some(event) = self.input.hands.press(button, false, double) {
            self.push(event);
        }
    }

    fn on_key(&mut self, hwnd: HWND, vk: u16, lparam: LPARAM, down: bool) -> Option<LRESULT> {
        const DONE: Option<LRESULT> = Some(LRESULT(0));
        let modifiers = modifiers();
        let key = match key_of(vk, lparam.0, modifiers.alt) {
            KeyPress::Ours => return None,
            KeyPress::Character => {
                self.input.character = down;
                return DONE;
            }
            KeyPress::App(key) => key,
        };
        let pressed = Pressed::Key(key);
        if !down {
            if let Some(event) = self.input.hands.release(pressed) {
                self.push(event);
            }
            return DONE;
        }
        if self.input.pick.is_some() && vk == VK_ESCAPE.0 {
            self.cancel_pick();
            return DONE;
        }
        let repeat = lparam.0 >> 30 & 1 != 0;
        if self.input.options.release_key.is(key, modifiers) {
            if !repeat {
                self.let_go();
                self.input.asked = Some(self.input.captured.is_none());
                self.update_input(hwnd);
            }
            return DONE;
        }
        let target = self.input.hands.target();
        if target.and_then(|i| self.image(hwnd, i)).is_none() {
            return DONE;
        }
        if let Some(event) = self.input.hands.press(pressed, repeat, false) {
            self.push(event);
            if !self.input.engaged {
                self.input.engaged = true;
                self.update_input(hwnd);
            }
        }
        DONE
    }

    fn on_character(&mut self, unit: u16) {
        let units = match (self.input.half.take(), unit) {
            (_, 0xD800..=0xDBFF) => {
                self.input.half = Some(unit);
                self.input.character = true;
                return;
            }
            (Some(half), _) => vec![half, unit],
            (None, _) => vec![unit],
        };
        if let Ok(text) = String::from_utf16(&units) {
            self.push(LiveEvent::Text { text });
        }
    }

    /// How far a `WM_INPUT` moved the captured mouse.
    fn raw_movement(&mut self, lparam: LPARAM) -> Option<(i32, i32)> {
        let captured = self.input.captured.as_mut()?;
        let mut raw = RAWINPUT::default();
        let mut size = size_of::<RAWINPUT>() as u32;
        let read = unsafe {
            GetRawInputData(
                HRAWINPUT(lparam.0 as *mut _),
                RID_INPUT,
                Some((&raw mut raw).cast()),
                &mut size,
                size_of::<RAWINPUTHEADER>() as u32,
            )
        };
        if read == u32::MAX || raw.header.dwType != RIM_TYPEMOUSE.0 {
            return None;
        }
        // SAFETY: the header says it is the mouse's.
        let mouse = unsafe { raw.data.mouse };
        let at = (mouse.lLastX, mouse.lLastY);
        let by = if mouse.usFlags.0 & MOUSE_MOVE_ABSOLUTE.0 == 0 {
            at
        } else {
            let screen = unsafe {
                (
                    GetSystemMetrics(SM_CXVIRTUALSCREEN),
                    GetSystemMetrics(SM_CYVIRTUALSCREEN),
                )
            };
            absolute_delta(captured.last.replace(at)?, at, screen)
        };
        (by != (0, 0)).then_some(by)
    }

    /// Every cell of the window, as it is drawn.
    fn cells(&self, hwnd: HWND) -> Vec<crate::view::layout::CellLayout> {
        let mut client = RECT::default();
        let _ = unsafe { GetClientRect(hwnd, &mut client) };
        self.grid(client.right - client.left, client.bottom - client.top)
            .cells
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::window::{create_window, get_ctx};
    use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, SendMessageW, WM_SYSCOMMAND};

    #[test]
    fn the_window_says_who_has_control_and_gives_it_back() {
        use crate::live_input::LiveInputReply;
        use crate::turns::Controller;
        use std::sync::Arc;

        let state = crate::view::tests::state_showing(&[Some((400, 200))]);
        let control = ControlOptions {
            on: true,
            pointer: PointerMode::Free,
            ..Default::default()
        };
        let hwnd = create_window(&state, control, Default::default()).unwrap();
        let note = || unsafe { get_ctx(hwnd) }.unwrap().input_note();
        state.cells[0].lock().controller = Some(Controller::Agent);
        assert!(note().contains("the agent has control"), "{}", note());

        let (gave, given) = std::sync::mpsc::channel();
        let lane = std::thread::spawn({
            let lane = Arc::clone(&state.lanes[0]);
            move || {
                let taken = |_| {
                    Ok(LiveInputReply {
                        has_control: true,
                        ..Default::default()
                    })
                };
                lane.run(taken, || Ok(gave.send(())?), || {});
            }
        });
        state.lanes[0].push(LiveEvent::MoveBy { dx: 1, dy: 1 });
        let started = std::time::Instant::now();
        while !state.lanes[0].answer().has_control {
            assert!(started.elapsed().as_secs() < 5);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(note(), " (you have control)");
        let command = Some(WPARAM(GIVE_BACK_COMMAND));
        unsafe { SendMessageW(hwnd, WM_SYSCOMMAND, command, Some(LPARAM(0))) };
        given
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        state.lanes[0].stop();
        lane.join().unwrap();
        assert!(note().contains("the agent has control"), "{}", note());
        unsafe { DestroyWindow(hwnd) }.unwrap();
    }

    /// The window is never shown, and nothing captures the desktop's mouse.
    #[test]
    fn the_window_gives_input_to_the_app_that_was_clicked() {
        let state = crate::view::tests::state_showing(&[Some((400, 200)), Some((800, 400))]);
        let control = ControlOptions {
            on: true,
            pointer: PointerMode::Free,
            ..Default::default()
        };
        let hwnd = create_window(&state, control, Default::default()).unwrap();
        let send = |msg: u32, wparam: usize, lparam: isize| unsafe {
            SendMessageW(hwnd, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam)));
        };
        let image = |i| unsafe { get_ctx(hwnd) }.unwrap().image(hwnd, i).unwrap().0;
        let middle = |i| {
            let at: Rect = image(i);
            (at.x + at.width / 2, at.y + at.height / 2)
        };
        let mouse = |msg: u32, (x, y): (i32, i32)| {
            send(msg, 0, (y as isize) << 16 | (x as isize & 0xFFFF));
        };
        let taken = || [0, 1].map(|i| state.lanes[i].take());
        let button = |down| LiveEvent::Button {
            button: MouseButton::Left,
            down,
            double: false,
        };
        let w = |down| LiveEvent::Key {
            scancode: 0x11,
            extended: false,
            down,
        };
        let is_near = |event: &LiveEvent, (x, y): (i32, i32)| match *event {
            LiveEvent::Move { x: ex, y: ey } => (ex - x).abs() <= 3 && (ey - y).abs() <= 3,
            _ => false,
        };

        // Nothing while another window is in front.
        mouse(WM_LBUTTONDOWN, middle(1));
        assert_eq!(taken(), [vec![], vec![]]);

        send(WM_SETFOCUS, 0, 0);
        mouse(WM_MOUSEMOVE, middle(1));
        send(WM_KEYDOWN, 0x57, 0x11 << 16);
        assert_eq!(taken(), [vec![], vec![]], "no app was clicked yet");

        mouse(WM_LBUTTONDOWN, middle(1));
        send(WM_KEYDOWN, 0x57, 0x11 << 16);
        let [first, second] = taken();
        assert_eq!(first, []);
        assert!(is_near(&second[0], (400, 200)), "{second:?}");
        assert_eq!(second[1..], [button(true), w(true)]);

        // A drag may leave the app; over the other one it still belongs here.
        mouse(WM_MOUSEMOVE, middle(0));
        mouse(WM_LBUTTONUP, middle(0));
        let [first, second] = taken();
        assert_eq!(first, []);
        assert!(
            matches!(second[0], LiveEvent::Move { x, .. } if x < 0),
            "{second:?}"
        );
        assert_eq!(second.last(), Some(&button(false)));

        // W goes up where it was pressed.
        mouse(WM_LBUTTONDOWN, middle(0));
        mouse(WM_LBUTTONUP, middle(0));
        let [first, second] = taken();
        assert!(is_near(&first[0], (200, 100)), "{first:?}");
        assert_eq!(second, [w(false)]);

        send(WM_KEYDOWN, 0x57, 0x11 << 16);
        send(WM_KILLFOCUS, 0, 0);
        assert_eq!(taken()[0], [w(true), w(false)]);

        // Turned off from the window's menu.
        send(WM_SETFOCUS, 0, 0);
        assert!(
            unsafe { get_ctx(hwnd) }
                .unwrap()
                .input_note()
                .contains("controlling")
        );
        send(WM_SYSCOMMAND, CONTROL_COMMAND, 0);
        send(WM_KEYDOWN, 0x57, 0x11 << 16);
        mouse(WM_LBUTTONDOWN, middle(0));
        assert_eq!(taken(), [vec![], vec![]]);
        assert_eq!(unsafe { get_ctx(hwnd) }.unwrap().input_note(), "");
        unsafe { DestroyWindow(hwnd) }.unwrap();
    }

    /// A game that hides and centres its cursor reads each position as
    /// movement, so passing over the free picture would turn its camera.
    #[test]
    fn passing_over_a_game_that_wants_movement_stays_here() {
        use crate::view::control::Answer;

        let wants_movement = Answer {
            cursor_hidden: true,
            cursor_confined: true,
            ..Default::default()
        };
        for pointer in [PointerMode::Auto, PointerMode::Capture, PointerMode::Free] {
            let state = crate::view::tests::state_showing(&[Some((400, 200))]);
            let control = ControlOptions {
                on: true,
                pointer,
                ..Default::default()
            };
            let hwnd = create_window(&state, control, Default::default()).unwrap();
            let send = |msg: u32, lparam: isize| unsafe {
                SendMessageW(hwnd, msg, Some(WPARAM(0)), Some(LPARAM(lparam)));
            };
            let image = unsafe { get_ctx(hwnd) }.unwrap().image(hwnd, 0).unwrap().0;
            let over = |dx: i32| {
                let (x, y) = (image.x + image.width / 2 + dx, image.y + image.height / 2);
                send(WM_MOUSEMOVE, (y as isize) << 16 | (x as isize & 0xFFFF));
            };
            let details = || unsafe { get_ctx(hwnd) }.unwrap().details(0);
            send(WM_SETFOCUS, 0);

            state.lanes[0].set_answer(wants_movement.clone());
            over(0);
            let held = state.lanes[0].take();
            if pointer == PointerMode::Free {
                assert_eq!(held.len(), 1, "{pointer:?}: {held:?}");
            } else {
                assert_eq!(held, [], "{pointer:?}");
                assert!(details().contains("until you click it"), "{}", details());
            }
            assert!(
                details().contains("hides its cursor and keeps it in place"),
                "{}",
                details()
            );

            // In a menu the game shows its cursor, and the mouse goes again.
            state.lanes[0].set_answer(Answer::default());
            over(5);
            assert_eq!(state.lanes[0].take().len(), 1, "{pointer:?}");
            assert!(
                details().contains("the app shows its cursor"),
                "{}",
                details()
            );
            unsafe { DestroyWindow(hwnd) }.unwrap();
        }
    }

    #[test]
    fn x_buttons_answer_true_and_both_can_be_held_at_once() {
        let state = crate::view::tests::state_showing(&[Some((400, 200)), Some((800, 400))]);
        let control = ControlOptions {
            on: true,
            pointer: PointerMode::Free,
            ..Default::default()
        };
        let hwnd = create_window(&state, control, Default::default()).unwrap();
        let send = |msg: u32, wparam: usize, lparam: isize| unsafe {
            SendMessageW(hwnd, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam)))
        };
        let image = |i| unsafe { get_ctx(hwnd) }.unwrap().image(hwnd, i).unwrap().0;
        let center = |i| {
            let at: Rect = image(i);
            (at.x + at.width / 2, at.y + at.height / 2)
        };
        let pack_pt = |(x, y): (i32, i32)| (y as isize) << 16 | (x as isize & 0xFFFF);
        let xw = |xb: u16| usize::from(xb) << 16;
        let btn = |button, down, double| LiveEvent::Button {
            button,
            down,
            double,
        };

        send(WM_SETFOCUS, 0, 0);
        let pt = pack_pt(center(0));

        // Left returns 0; X1/X2 return TRUE (1).
        assert_eq!(send(WM_LBUTTONDOWN, 0, pt), LRESULT(0));
        assert_eq!(send(WM_LBUTTONUP, 0, pt), LRESULT(0));
        let _ = state.lanes[0].take();

        // Press X1, then X2 while X1 is still held.
        assert_eq!(send(WM_XBUTTONDOWN, xw(XBUTTON1), pt), LRESULT(1));
        assert_eq!(send(WM_XBUTTONDOWN, xw(XBUTTON2), pt), LRESULT(1));
        // Double click on X2 also answers TRUE.
        assert_eq!(send(WM_XBUTTONDBLCLK, xw(XBUTTON2), pt), LRESULT(1));
        // Release X1 while X2 stays held.
        assert_eq!(send(WM_XBUTTONUP, xw(XBUTTON1), pt), LRESULT(1));
        let events = state.lanes[0].take();
        let buttons: Vec<_> = events
            .into_iter()
            .filter(|e| matches!(e, LiveEvent::Button { .. }))
            .collect();
        assert_eq!(
            buttons,
            [
                btn(MouseButton::X1, true, false),
                btn(MouseButton::X2, true, false),
                btn(MouseButton::X2, true, true),
                btn(MouseButton::X1, false, false),
            ]
        );

        // Losing focus releases the remaining held X2 button.
        send(WM_KILLFOCUS, 0, 0);
        assert_eq!(state.lanes[0].take(), [btn(MouseButton::X2, false, false)]);

        // In front again: both are down, then each goes up on its own.
        send(WM_SETFOCUS, 0, 0);
        assert_eq!(send(WM_XBUTTONDOWN, xw(XBUTTON1), pt), LRESULT(1));
        assert_eq!(send(WM_XBUTTONDOWN, xw(XBUTTON2), pt), LRESULT(1));
        let _ = state.lanes[0].take();
        // Unknown high word is ignored and passes through DefWindowProc (0).
        assert_eq!(send(WM_XBUTTONDOWN, xw(0x00FF), pt), LRESULT(0));
        assert_eq!(state.lanes[0].take(), []);

        // Release both X2 and X1 explicitly.
        assert_eq!(send(WM_XBUTTONUP, xw(XBUTTON2), pt), LRESULT(1));
        assert_eq!(send(WM_XBUTTONUP, xw(XBUTTON1), pt), LRESULT(1));
        let buttons: Vec<_> = state.lanes[0]
            .take()
            .into_iter()
            .filter(|e| matches!(e, LiveEvent::Button { .. }))
            .collect();
        assert_eq!(
            buttons,
            [
                btn(MouseButton::X2, false, false),
                btn(MouseButton::X1, false, false),
            ]
        );

        unsafe { DestroyWindow(hwnd) }.unwrap();
    }
}
