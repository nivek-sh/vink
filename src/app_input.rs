//! Keyboard and mouse for one app, without taking the session's focus.
//!
//! `input.rs` uses the session's keyboard and cursor, which every app shares
//! and which only reach the foreground window. An app launched with
//! `input = "shim"` has its own instead: `vink_shim.dll` creates them in shared
//! memory when the app starts (see `crates/vink-shim/src/input_hooks.rs`), and
//! here the agent writes them and posts the matching window messages. The
//! window stays where it is, so several apps can be driven at once.

use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Memory::{
    FILE_MAP_ALL_ACCESS, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, MAPVK_VSC_TO_VK_EX, MapVirtualKeyExW, VK_CONTROL, VK_LBUTTON, VK_LCONTROL,
    VK_LMENU, VK_LSHIFT, VK_MBUTTON, VK_MENU, VK_RBUTTON, VK_RCONTROL, VK_RMENU, VK_RSHIFT,
    VK_SHIFT, VK_XBUTTON1, VK_XBUTTON2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CWP_SKIPDISABLED, CWP_SKIPINVISIBLE, CWP_SKIPTRANSPARENT, ChildWindowFromPointEx,
    GA_ROOT, GCL_STYLE, GUITHREADINFO, GetAncestor, GetClassLongPtrW, GetForegroundWindow,
    GetGUIThreadInfo, GetSystemMetrics, GetWindowThreadProcessId, IsIconic, IsWindow, PostMessageW,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SW_SHOWNOACTIVATE, ShowWindow, WM_CHAR, WM_INPUT, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN,
    WM_SYSKEYUP, WM_XBUTTONDBLCLK, WM_XBUTTONDOWN, WM_XBUTTONUP, WindowFromPoint, XBUTTON1,
    XBUTTON2,
};
use windows::core::PCWSTR;

use crate::input::{
    PAUSE, ScancodeKey, parse_key_combo, split_relative_deltas, to_absolute_coords,
};
use crate::input_shm::{
    MAGIC, RAW_KEYBOARD, RAW_MOUSE, RAW_REGISTERED, RawDevice, Shm, TAKEN_CURSOR, TAKEN_KEY_STATE,
    TAKEN_MESSAGES, TAKEN_RAW, VERSION, mapping_name,
};
use crate::protocol::MouseButton;
use crate::turns;

/// `RIDEV_NOLEGACY`: the app asked for raw input instead of window messages.
const NO_LEGACY: u32 = 0x30;

const RI_KEY_BREAK: i32 = 1;
const RI_KEY_E0: i32 = 2;
const MOUSE_MOVE_ABSOLUTE: i32 = 1;
const MOUSE_VIRTUAL_DESKTOP: i32 = 2;

const MIN_KEY_HOLD_MS: u64 = 15;
const MIN_CLICK_HOLD_MS: u64 = 20;
/// Between moving the cursor and pressing a button.
const SETTLE: Duration = Duration::from_millis(20);
const DOUBLE_CLICK_GAP: Duration = Duration::from_millis(50);

/// The input of one running app, and the window it goes to.
pub struct AppInput {
    shm: *const Shm,
    window: HWND,
    thread: u32,
}

// SAFETY: every field of `Shm` is atomic, and window handles may be used from
// any thread.
unsafe impl Send for AppInput {}
unsafe impl Sync for AppInput {}

impl Drop for AppInput {
    fn drop(&mut self) {
        // SAFETY: the view `open` mapped, unmapped once.
        unsafe {
            let _ = UnmapViewOfFile(windows::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.shm.cast_mut().cast(),
            });
        }
    }
}

fn open(pid: u32) -> Option<*const Shm> {
    let name = mapping_name(pid);
    unsafe {
        let mapping: HANDLE =
            OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, PCWSTR(name.as_ptr())).ok()?;
        let view = MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, size_of::<Shm>());
        let _ = CloseHandle(mapping);
        let shm = view.Value.cast::<Shm>().cast_const();
        let ready = shm.as_ref().is_some_and(|s| {
            s.magic.load(Ordering::Acquire) == MAGIC
                && s.version.load(Ordering::Acquire) == VERSION
                && s.hooks.load(Ordering::Acquire) != 0
        });
        if !ready {
            if !shm.is_null() {
                let _ = UnmapViewOfFile(view);
            }
            return None;
        }
        Some(shm)
    }
}

/// Whether a window can take input where it is, because its app has its own.
/// A minimized one is restored without giving it the focus: it has no size.
pub fn ready(window: isize) -> bool {
    let hwnd = HWND(window as *mut _);
    if !has_own_input(pid_of(hwnd)) {
        return false;
    }
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }
    true
}

/// The window in front, if its app has its own input: it would not notice the
/// session's.
pub fn in_front() -> Option<isize> {
    let front = unsafe { GetForegroundWindow() };
    ready(front.0 as isize).then_some(front.0 as isize)
}

/// The same for the window at a point of the screen.
pub fn under((x, y): (i32, i32)) -> Option<isize> {
    let there = unsafe { WindowFromPoint(POINT { x, y }) };
    let top = unsafe { GetAncestor(there, GA_ROOT) };
    ready(top.0 as isize).then_some(top.0 as isize)
}

/// The process of a window, when it has its own keyboard and mouse.
pub fn pid_with_own_input(window: isize) -> Option<u32> {
    let pid = pid_of(HWND(window as *mut _));
    has_own_input(pid).then_some(pid)
}

/// Whether the process has its own keyboard and mouse.
pub fn has_own_input(pid: u32) -> bool {
    let Some(shm) = open(pid) else {
        return false;
    };
    drop(AppInput {
        shm,
        window: HWND::default(),
        thread: 0,
    });
    true
}

/// How a running app with its own keyboard and mouse reads them.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct OwnInput {
    pub pid: u32,
    /// How it got the input vink sent so far: `messages`, `key_state`,
    /// `cursor` or `raw_input` (DirectInput reads through that one).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_through: Vec<String>,
    /// Why vink's input may not reach it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

const WAYS: [(u32, &str); 4] = [
    (TAKEN_MESSAGES, "messages"),
    (TAKEN_KEY_STATE, "key_state"),
    (TAKEN_CURSOR, "cursor"),
    (TAKEN_RAW, "raw_input"),
];

/// GameInput does not read through the functions of user32 the shim hooks.
const GAME_INPUT: [&str; 2] = ["gameinput.dll", "gameinputredist.dll"];

fn warning(sent: bool, taken: u32, modules: &[String]) -> Option<&'static str> {
    if !sent {
        return None;
    }
    if taken == 0 {
        return Some("The app has not read any of the input vink sent it");
    }
    // Every app takes its messages, also when it plays with something else.
    let plays = taken & (TAKEN_RAW | TAKEN_KEY_STATE) != 0;
    let game_input = modules
        .iter()
        .any(|m| GAME_INPUT.iter().any(|g| m.eq_ignore_ascii_case(g)));
    (game_input && !plays).then_some(
        "The app loads GameInput, which vink's own input does not reach, and reads the keyboard and the mouse in no other way than window messages: it may ignore them",
    )
}

/// What a process with its own input did with it; `None` without one.
pub fn report(pid: u32) -> Option<OwnInput> {
    let input = AppInput {
        shm: open(pid)?,
        window: HWND::default(),
        thread: 0,
    };
    // SAFETY: `input` keeps the view mapped.
    let shm = unsafe { &*input.shm };
    let taken = shm.taken.load(Ordering::Acquire);
    Some(OwnInput {
        pid,
        read_through: WAYS
            .iter()
            .filter(|(bit, _)| taken & bit != 0)
            .map(|(_, name)| (*name).into())
            .collect(),
        warning: warning(
            shm.was_sent_input(),
            taken,
            &crate::shim::modules_of(pid),
        )
        .map(|text| format!("{text}. Launch it with the session's input instead (`input = \"session\"` in its profile, or `--input session`).")),
    })
}

fn pid_of(hwnd: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// The button's down, up and double-click messages, high word of `wParam`
/// (`XBUTTON1`/`XBUTTON2`, 0 for the first three), virtual key, and raw down
/// and up flags.
struct Button {
    down: u32,
    up: u32,
    double: u32,
    high: u16,
    vk: u16,
    raw_down: i32,
    raw_up: i32,
}

fn button_of(button: MouseButton) -> Button {
    match button {
        MouseButton::Left => Button {
            down: WM_LBUTTONDOWN,
            up: WM_LBUTTONUP,
            double: WM_LBUTTONDBLCLK,
            high: 0,
            vk: VK_LBUTTON.0,
            raw_down: 0x01,
            raw_up: 0x02,
        },
        MouseButton::Right => Button {
            down: WM_RBUTTONDOWN,
            up: WM_RBUTTONUP,
            double: WM_RBUTTONDBLCLK,
            high: 0,
            vk: VK_RBUTTON.0,
            raw_down: 0x04,
            raw_up: 0x08,
        },
        MouseButton::Middle => Button {
            down: WM_MBUTTONDOWN,
            up: WM_MBUTTONUP,
            double: WM_MBUTTONDBLCLK,
            high: 0,
            vk: VK_MBUTTON.0,
            raw_down: 0x10,
            raw_up: 0x20,
        },
        MouseButton::X1 => Button {
            down: WM_XBUTTONDOWN,
            up: WM_XBUTTONUP,
            double: WM_XBUTTONDBLCLK,
            high: XBUTTON1,
            vk: VK_XBUTTON1.0,
            raw_down: 0x0040,
            raw_up: 0x0080,
        },
        MouseButton::X2 => Button {
            down: WM_XBUTTONDOWN,
            up: WM_XBUTTONUP,
            double: WM_XBUTTONDBLCLK,
            high: XBUTTON2,
            vk: VK_XBUTTON2.0,
            raw_down: 0x0100,
            raw_up: 0x0200,
        },
    }
}

/// Both halves of an `lParam` with a point, or of a `wParam`.
fn pack(low: i32, high: i32) -> u32 {
    (low as u32 & 0xFFFF) | ((high as u32 & 0xFFFF) << 16)
}

impl AppInput {
    /// The input of the app that owns `window`; `None` when it uses the
    /// session's.
    pub fn of_window(window: isize) -> Option<Self> {
        let window = HWND(window as *mut _);
        let root = unsafe { GetAncestor(window, GA_ROOT) };
        let window = if root.0.is_null() { window } else { root };
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
        if thread == 0 {
            return None;
        }
        let input = Self {
            shm: open(pid)?,
            window,
            thread,
        };
        // From now on the app believes this window has the focus.
        input
            .shm()
            .window
            .store(window.0 as usize as u64, Ordering::Release);
        Some(input)
    }

    pub fn window(&self) -> isize {
        self.window.0 as isize
    }

    /// Whether the app shows no cursor. Not known of one that only hides it
    /// when Windows asks which cursor to show (`WM_SETCURSOR`).
    pub fn hides_cursor(&self) -> bool {
        self.shm().raw_mouse.note.load(Ordering::Acquire) != 0
    }

    /// Whether the app keeps the cursor inside an area.
    pub fn confines_cursor(&self) -> bool {
        self.shm().clipped.load(Ordering::Acquire) != 0
    }

    fn shm(&self) -> &Shm {
        // SAFETY: mapped until `drop`, and every field is atomic.
        unsafe { &*self.shm }
    }

    fn post(&self, to: HWND, message: u32, wparam: usize, lparam: isize) -> Result<()> {
        unsafe { PostMessageW(Some(to), message, WPARAM(wparam), LPARAM(lparam)) }
            .context("The app's window did not take the input; it may have closed")
    }

    /// Sends a raw event, if the app asked for that device, and returns
    /// whether it still wants window messages.
    fn raw(&self, device: &RawDevice, kind: u32, data: [i32; 5]) -> Result<bool> {
        let flags = device.flags.load(Ordering::Acquire);
        if flags & RAW_REGISTERED == 0 {
            return Ok(true);
        }
        let asked = HWND(device.hwnd.load(Ordering::Acquire) as usize as *mut _);
        // The handle comes from the app: never post to another one.
        let to = if !asked.0.is_null() && pid_of(asked) == pid_of(self.window) {
            asked
        } else {
            self.window
        };
        let lparam = self.shm().push_raw(kind, data);
        self.post(to, WM_INPUT, 0, lparam)?;
        Ok(flags & NO_LEGACY != NO_LEGACY)
    }

    fn gui(&self) -> GUITHREADINFO {
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let _ = unsafe { GetGUIThreadInfo(self.thread, &mut info) };
        info
    }

    /// The control with the keyboard, or the window.
    fn key_window(&self) -> HWND {
        let focus = self.gui().hwndFocus;
        if !focus.0.is_null() && unsafe { GetAncestor(focus, GA_ROOT) } == self.window {
            focus
        } else {
            self.window
        }
    }

    /// The window that takes the mouse at a point of the screen.
    fn mouse_window(&self, x: i32, y: i32) -> HWND {
        let capture = self.gui().hwndCapture;
        if !capture.0.is_null() {
            return capture;
        }
        let mut at = self.window;
        loop {
            let mut p = POINT { x, y };
            let skip = CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT;
            let child = unsafe {
                let _ = ScreenToClient(at, &mut p);
                ChildWindowFromPointEx(at, p, skip)
            };
            if child.0.is_null() || child == at {
                return at;
            }
            at = child;
        }
    }

    /// Presses a key, unless the app is no longer this request's to control.
    /// Keys that go up always go.
    fn key(&self, key: ScancodeKey, down: bool) -> Result<()> {
        if down {
            turns::send(|| self.send_key(key, true))
        } else {
            self.unless_closed(self.send_key(key, false))
        }
    }

    /// What was sent on the way up. A key or button may close the window as
    /// soon as it goes down, and then nothing is left to let go of.
    fn unless_closed(&self, released: Result<()>) -> Result<()> {
        released.or_else(|e| match unsafe { IsWindow(Some(self.window)) }.as_bool() {
            true => Err(e),
            false => Ok(()),
        })
    }

    fn send_key(&self, key: ScancodeKey, down: bool) -> Result<()> {
        let layout = unsafe { GetKeyboardLayout(self.thread) };
        let scan = u32::from(key.code) | if key.extended { 0xE000 } else { 0 };
        let vk = unsafe { MapVirtualKeyExW(scan, MAPVK_VSC_TO_VK_EX, Some(layout)) } as u16;
        if vk == 0 || vk > 0xFF {
            bail!(
                "The app's keyboard layout has no key with scancode 0x{:02X}",
                key.code
            );
        }
        // Messages carry the key without its side; the state has both.
        let (vk, sides) = match vk {
            v if v == VK_LSHIFT.0 || v == VK_RSHIFT.0 => (VK_SHIFT.0, Some((VK_LSHIFT, VK_RSHIFT))),
            v if v == VK_LCONTROL.0 || v == VK_RCONTROL.0 => {
                (VK_CONTROL.0, Some((VK_LCONTROL, VK_RCONTROL)))
            }
            v if v == VK_LMENU.0 || v == VK_RMENU.0 => (VK_MENU.0, Some((VK_LMENU, VK_RMENU))),
            v => (v, None),
        };
        let shm = self.shm();
        let was_down = shm.is_down(vk as u8);
        let alt = shm.is_down(VK_MENU.0 as u8) && !shm.is_down(VK_CONTROL.0 as u8);
        if let Some((left, right)) = sides {
            let right_one = key.extended || key.code == 0x36;
            let (this, other) = if right_one {
                (right, left)
            } else {
                (left, right)
            };
            shm.set_key(this.0 as u8, down);
            shm.set_key(vk as u8, down || shm.is_down(other.0 as u8));
        } else {
            shm.set_key(vk as u8, down);
        }

        let system = alt || (vk == VK_MENU.0 && !shm.is_down(VK_CONTROL.0 as u8));
        let message = match (down, system) {
            (true, false) => WM_KEYDOWN,
            (false, false) => WM_KEYUP,
            (true, true) => WM_SYSKEYDOWN,
            (false, true) => WM_SYSKEYUP,
        };
        let code = if key.code == PAUSE { 0x45 } else { key.code };
        let raw_flags =
            if down { 0 } else { RI_KEY_BREAK } | if key.extended { RI_KEY_E0 } else { 0 };
        let data = [i32::from(code), raw_flags, i32::from(vk), message as i32, 0];
        if !self.raw(&shm.raw_keyboard, RAW_KEYBOARD, data)? {
            return Ok(());
        }
        let mut lparam = 1 | (u32::from(code) & 0xFF) << 16;
        lparam |= u32::from(key.extended) << 24;
        lparam |= u32::from(alt) << 29;
        lparam |= u32::from(was_down) << 30;
        lparam |= u32::from(!down) << 31;
        self.post(
            self.key_window(),
            message,
            vk.into(),
            lparam as i32 as isize,
        )
    }

    pub fn keys_down(&self, keys: &[ScancodeKey]) -> Result<()> {
        keys.iter().try_for_each(|&k| self.key(k, true))
    }

    pub fn keys_up(&self, keys: &[ScancodeKey]) -> Result<()> {
        keys.iter().rev().try_for_each(|&k| self.key(k, false))
    }

    pub fn key_sequence(&self, keys: &[String], hold_ms: u64, delay_ms: u64) -> Result<()> {
        if keys.is_empty() {
            bail!("No keys specified");
        }
        for (i, step) in keys.iter().enumerate() {
            let combo = parse_key_combo(step)?;
            let hold = Duration::from_millis(hold_ms.max(MIN_KEY_HOLD_MS));
            let pressed = self
                .keys_down(&combo)
                .and_then(|()| Ok(turns::pause(hold)?));
            // Also after an error, so no key stays down.
            let released = self.keys_up(&combo);
            pressed.and(released)?;
            if i + 1 < keys.len() {
                turns::pause(Duration::from_millis(delay_ms))?;
            }
        }
        Ok(())
    }

    /// Types characters, whatever the keyboard layout. Line breaks and tabs
    /// are key presses, as when typing with the session's keyboard.
    pub fn text(&self, text: &str, hold_ms: u64, delay_ms: u64) -> Result<usize> {
        let chars: Vec<char> = text.chars().filter(|c| *c != '\r').collect();
        for (i, ch) in chars.iter().enumerate() {
            match ch {
                '\n' => self.key_sequence(&["Return".into()], hold_ms, 0)?,
                '\t' => self.key_sequence(&["Tab".into()], hold_ms, 0)?,
                _ => {
                    let mut units = [0u16; 2];
                    let units = ch.encode_utf16(&mut units);
                    turns::send(|| {
                        units.iter().try_for_each(|&unit| {
                            self.post(self.key_window(), WM_CHAR, usize::from(unit), 1)
                        })
                    })?;
                }
            }
            if i + 1 < chars.len() {
                turns::pause(Duration::from_millis(delay_ms))?;
            }
        }
        Ok(chars.len())
    }

    /// The `MK_*` flags of a mouse message.
    fn held(&self) -> u32 {
        let shm = self.shm();
        [
            (VK_LBUTTON, 0x01),
            (VK_RBUTTON, 0x02),
            (VK_SHIFT, 0x04),
            (VK_CONTROL, 0x08),
            (VK_MBUTTON, 0x10),
            (VK_XBUTTON1, 0x20),
            (VK_XBUTTON2, 0x40),
        ]
        .into_iter()
        .filter(|(vk, _)| shm.is_down(vk.0 as u8))
        .fold(0, |all, (_, flag)| all | flag)
    }

    /// Posts a mouse message where the cursor is, in the window's own pixels.
    /// `high` goes in the high word of `wParam` (`XBUTTON1`/`XBUTTON2` on
    /// `WM_XBUTTON*`, 0 on the rest).
    fn post_mouse(&self, message: u32, high: u16) -> Result<()> {
        let (x, y) = self.shm().cursor();
        let to = self.mouse_window(x, y);
        let mut p = POINT { x, y };
        let _ = unsafe { ScreenToClient(to, &mut p) };
        self.post(
            to,
            message,
            pack(self.held() as i32, i32::from(high)) as usize,
            pack(p.x, p.y) as i32 as isize,
        )
    }

    /// Moves the app's cursor to a point of the screen.
    pub fn move_to(&self, x: i32, y: i32) -> Result<()> {
        turns::send(|| self.send_move(x, y))
    }

    fn send_move(&self, x: i32, y: i32) -> Result<()> {
        let shm = self.shm();
        let (x, y) = shm.confine(x, y);
        shm.set_cursor(x, y);
        let (ax, ay) = to_absolute_coords(x, y);
        let flags = MOUSE_MOVE_ABSOLUTE | MOUSE_VIRTUAL_DESKTOP;
        if self.raw(&shm.raw_mouse, RAW_MOUSE, [flags, 0, 0, ax, ay])? {
            self.post_mouse(WM_MOUSEMOVE, 0)?;
        }
        Ok(())
    }

    /// Presses a button, unless the app is no longer this request's to
    /// control. One that goes up always goes.
    fn button(&self, button: &Button, down: bool, double: bool) -> Result<()> {
        if down {
            turns::send(|| self.send_button(button, true, double))
        } else {
            self.unless_closed(self.send_button(button, false, double))
        }
    }

    fn send_button(&self, button: &Button, down: bool, double: bool) -> Result<()> {
        let shm = self.shm();
        shm.set_key(button.vk as u8, down);
        let raw = if down { button.raw_down } else { button.raw_up };
        if !self.raw(&shm.raw_mouse, RAW_MOUSE, [0, raw, 0, 0, 0])? {
            return Ok(());
        }
        let message = match (down, double) {
            (false, _) => button.up,
            (true, false) => button.down,
            (true, true) => {
                let (x, y) = shm.cursor();
                let class = unsafe { GetClassLongPtrW(self.mouse_window(x, y), GCL_STYLE) };
                if class as u32 & CS_DBLCLKS.0 != 0 {
                    button.double
                } else {
                    button.down
                }
            }
        };
        self.post_mouse(message, button.high)
    }

    /// Presses or releases a button where the app's cursor is.
    pub fn press(&self, button: MouseButton, down: bool, double: bool) -> Result<()> {
        self.button(&button_of(button), down, double)
    }

    pub fn click(
        &self,
        (x, y): (i32, i32),
        button: MouseButton,
        double: bool,
        hold_ms: u64,
    ) -> Result<()> {
        let button = button_of(button);
        self.move_to(x, y)?;
        turns::pause(SETTLE)?;
        for second in 0..=u32::from(double) {
            if second == 1 {
                turns::pause(DOUBLE_CLICK_GAP)?;
            }
            let hold = Duration::from_millis(hold_ms.max(MIN_CLICK_HOLD_MS));
            let pressed = self
                .button(&button, true, second == 1)
                .and_then(|()| Ok(turns::pause(hold)?));
            let released = self.button(&button, false, false);
            pressed.and(released)?;
        }
        Ok(())
    }

    pub fn drag(
        &self,
        (x1, y1): (i32, i32),
        (x2, y2): (i32, i32),
        button: MouseButton,
        steps: u32,
        duration_ms: u64,
    ) -> Result<()> {
        let button = button_of(button);
        self.move_to(x1, y1)?;
        turns::pause(SETTLE)?;
        let moved = self.button(&button, true, false).and_then(|()| {
            let steps = steps.max(1);
            let pause = Duration::from_millis((duration_ms / u64::from(steps)).max(5));
            let (mut x, mut y) = (x1, y1);
            for (dx, dy) in split_relative_deltas(x2 - x1, y2 - y1, steps) {
                (x, y) = (x + dx, y + dy);
                self.move_to(x, y)?;
                turns::pause(pause)?;
            }
            Ok(())
        });
        moved.and(self.button(&button, false, false))
    }

    /// Turns the wheel where the cursor is.
    pub fn scroll(&self, delta: i32, horizontal: bool) -> Result<()> {
        self.wheel(delta.saturating_mul(120), horizontal)
    }

    /// The same in units: one notch is 120.
    pub fn wheel(&self, units: i32, horizontal: bool) -> Result<()> {
        turns::send(|| self.send_wheel(units, horizontal))
    }

    fn send_wheel(&self, units: i32, horizontal: bool) -> Result<()> {
        let shm = self.shm();
        let raw = if horizontal { 0x0800 } else { 0x0400 };
        if !self.raw(&shm.raw_mouse, RAW_MOUSE, [0, raw, units, 0, 0])? {
            return Ok(());
        }
        let (x, y) = shm.cursor();
        let message = if horizontal {
            WM_MOUSEHWHEEL
        } else {
            WM_MOUSEWHEEL
        };
        self.post(
            self.mouse_window(x, y),
            message,
            pack(self.held() as i32, units) as usize,
            pack(x, y) as i32 as isize,
        )
    }

    /// Moves the mouse by some counts, as 3D games read it.
    pub fn move_by(&self, dx: i32, dy: i32, steps: u32, duration_ms: u64) -> Result<()> {
        let chunks = split_relative_deltas(dx, dy, steps);
        let pause = Duration::from_millis(duration_ms / chunks.len() as u64);
        let screen = virtual_screen();
        for (i, &(dx, dy)) in chunks.iter().enumerate() {
            turns::send(|| {
                let shm = self.shm();
                let (x, y) = shm.cursor();
                let x = x.saturating_add(dx).clamp(screen.left, screen.right - 1);
                let y = y.saturating_add(dy).clamp(screen.top, screen.bottom - 1);
                let (x, y) = shm.confine(x, y);
                shm.set_cursor(x, y);
                if self.raw(&shm.raw_mouse, RAW_MOUSE, [0, 0, 0, dx, dy])? {
                    self.post_mouse(WM_MOUSEMOVE, 0)?;
                }
                Ok(())
            })?;
            if i + 1 < chunks.len() {
                turns::pause(pause)?;
            }
        }
        Ok(())
    }
}

fn virtual_screen() -> RECT {
    unsafe {
        let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
        RECT {
            left,
            top,
            right: left + GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            bottom: top + GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        }
    }
}

#[cfg(test)]
#[path = "app_input_tests.rs"]
mod tests;
