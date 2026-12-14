//! Gives the app its own keyboard and mouse, so that several apps of one
//! Windows session can be driven at the same time.
//!
//! Windows has one keyboard, one cursor and one foreground window per session.
//! Here the app reads all three from shared memory (see `input_shm.rs`), which
//! vink's agent writes, and never the session's own. Window messages need no
//! hook: the agent posts them. `input_focus.rs` takes care of those that
//! Windows sends.
//!
//! DirectInput reads the keyboard and the mouse through these same functions.
//! Not covered: GameInput, Windows.Gaming.Input and low-level hooks.

#[path = "input_focus.rs"]
mod focus;

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicUsize, Ordering};

use crate::hook::install_inline_hook;
use crate::input_shm::{
    KEY_DOWN, KEY_TOGGLED, MAGIC, RAW_MOUSE, RAW_REGISTERED, RawDevice, Shm, TAKEN_CURSOR,
    TAKEN_KEY_STATE, TAKEN_RAW, VERSION, mapping_name,
};

type Bool = i32;
type Handle = *mut c_void;

const FILE_MAP_ALL_ACCESS: u32 = 0x000F_001F;
const PAGE_READWRITE: u32 = 0x04;
const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;

const WM_KEYDOWN: u32 = 0x0100;
const WM_SYSKEYDOWN: u32 = 0x0104;

const RID_INPUT: u32 = 0x1000_0003;
const RID_HEADER: u32 = 0x1000_0005;
const RIDEV_REMOVE: u32 = 0x0000_0001;
const USAGE_PAGE_GENERIC: u16 = 1;
const USAGE_MOUSE: u16 = 2;
const USAGE_KEYBOARD: u16 = 6;

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct CursorInfo {
    size: u32,
    flags: u32,
    cursor: Handle,
    position: Point,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RawInputDevice {
    usage_page: u16,
    usage: u16,
    flags: u32,
    hwnd: Handle,
}

#[repr(C)]
struct RawInputHeader {
    kind: u32,
    size: u32,
    device: Handle,
    wparam: usize,
}

#[repr(C)]
struct RawMouse {
    header: RawInputHeader,
    flags: u16,
    _pad: u16,
    button_flags: u16,
    button_data: u16,
    raw_buttons: u32,
    last_x: i32,
    last_y: i32,
    extra: u32,
}

#[repr(C)]
struct RawKeyboard {
    header: RawInputHeader,
    scan: u16,
    flags: u16,
    _reserved: u16,
    vk: u16,
    message: u32,
    extra: u32,
}

#[repr(C)]
struct Msg {
    hwnd: Handle,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    point: Point,
    _private: u32,
}

impl Default for Msg {
    fn default() -> Self {
        // SAFETY: every field is valid as zero.
        unsafe { std::mem::zeroed() }
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcessId() -> u32;
    fn GetCurrentThreadId() -> u32;
    fn GetModuleHandleA(name: *const u8) -> Handle;
    fn LoadLibraryA(name: *const u8) -> Handle;
    fn GetProcAddress(module: Handle, name: *const u8) -> Handle;
    fn CreateFileMappingW(
        file: Handle,
        attributes: Handle,
        protect: u32,
        size_high: u32,
        size_low: u32,
        name: *const u16,
    ) -> Handle;
    fn MapViewOfFile(
        mapping: Handle,
        access: u32,
        offset_high: u32,
        offset_low: u32,
        bytes: usize,
    ) -> Handle;
}

/// Functions of `user32.dll` the hooks call. The shim does not import them: it
/// can load before that DLL.
macro_rules! user32 {
    ($($name:ident: fn($($ty:ty),*) -> $ret:ty;)*) => {
        #[allow(non_snake_case)]
        struct User32 {
            $($name: unsafe extern "system" fn($($ty),*) -> $ret,)*
        }

        impl User32 {
            unsafe fn load(user32: Handle) -> Option<Self> {
                Some(Self {
                    $($name: {
                        let name = concat!(stringify!($name), "\0");
                        let at = unsafe { GetProcAddress(user32, name.as_ptr()) };
                        if at.is_null() {
                            return None;
                        }
                        unsafe {
                            std::mem::transmute::<
                                Handle,
                                unsafe extern "system" fn($($ty),*) -> $ret,
                            >(at)
                        }
                    },)*
                })
            }
        }
    };
}

user32! {
    GetWindowThreadProcessId: fn(Handle, *mut u32) -> u32;
    SetKeyboardState: fn(*const u8) -> Bool;
    IsWindowUnicode: fn(Handle) -> Bool;
    IsWindowVisible: fn(Handle) -> Bool;
    GetWindowLongPtrW: fn(Handle, i32) -> isize;
    GetWindowLongPtrA: fn(Handle, i32) -> isize;
    SetWindowLongPtrW: fn(Handle, i32, isize) -> isize;
    SetWindowLongPtrA: fn(Handle, i32, isize) -> isize;
    CallWindowProcW: fn(isize, Handle, u32, usize, isize) -> isize;
    CallWindowProcA: fn(isize, Handle, u32, usize, isize) -> isize;
    DefWindowProcW: fn(Handle, u32, usize, isize) -> isize;
    SendMessageW: fn(Handle, u32, usize, isize) -> isize;
    SetActiveWindow: fn(Handle) -> Handle;
    GetCurrentInputMessageSource: fn(*mut focus::InputMessageSource) -> Bool;
}

static USER32: OnceLock<User32> = OnceLock::new();

/// Only for hooks: [`install`] loads it before it places them.
fn user32() -> &'static User32 {
    USER32.get().expect("the hooks are installed after user32")
}

static SHM: AtomicPtr<Shm> = AtomicPtr::new(null_mut());

/// The process's input, once [`install`] has run.
fn shm() -> Option<&'static Shm> {
    // SAFETY: only `create_shm` stores here, a view that is never unmapped.
    unsafe { SHM.load(Ordering::Acquire).as_ref() }
}

/// The app creates it and vink's agent opens it, so it exists exactly while
/// the app can read it.
unsafe fn create_shm() -> Option<&'static Shm> {
    if let Some(shm) = shm() {
        return Some(shm);
    }
    let name = mapping_name(unsafe { GetCurrentProcessId() });
    let size = size_of::<Shm>();
    let mapping = unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            null_mut(),
            PAGE_READWRITE,
            0,
            size as u32,
            name.as_ptr(),
        )
    };
    if mapping.is_null() {
        return None;
    }
    // The handle stays open: the name is gone when the last one closes.
    let view = unsafe { MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, size) }.cast::<Shm>();
    // SAFETY: new pages are zeroed, and every field is valid as zero.
    let shm = unsafe { view.as_ref() }?;
    shm.version.store(VERSION, Ordering::Release);
    shm.magic.store(MAGIC, Ordering::Release);
    SHM.store(view, Ordering::Release);
    Some(shm)
}

/// Declares the hooks: for each, the detour, a static with the original, and
/// an entry in `HOOKS`.
macro_rules! hooks {
    ($($api:literal $orig:ident: fn($($ty:ty),*) -> $ret:ty = $detour:expr;)*) => {
        $(
            #[allow(non_snake_case)]
            mod $orig {
                use super::*;
                pub static AT: AtomicUsize = AtomicUsize::new(0);
                pub type F = unsafe extern "system" fn($($ty),*) -> $ret;
                #[allow(dead_code)] // Not every hook needs it.
                /// The real function; `None` while the hook is not installed.
                pub fn get() -> Option<F> {
                    let at = AT.load(Ordering::Acquire);
                    // SAFETY: `install` stores only trampolines of this function.
                    (at != 0).then(|| unsafe { std::mem::transmute::<usize, F>(at) })
                }
            }
        )*

        unsafe fn install_hooks(user32: Handle) -> u32 {
            let mut installed = 0;
            $(
                let target = unsafe { GetProcAddress(user32, concat!($api, "\0").as_ptr()) };
                let detour: $orig::F = $detour;
                if let Some(original) = unsafe { install_inline_hook(target, detour as usize) } {
                    $orig::AT.store(original, Ordering::Release);
                    installed += 1;
                } else {
                    crate::shim_log(concat!($api, " could not be hooked"));
                }
            )*
            installed
        }

        /// How many functions `install` tries to hook.
        #[allow(dead_code)] // The agent's tests check it.
        #[cfg(test)]
        pub const HOOK_COUNT: usize = [$($api),*].len();
    };
}

hooks! {
    "GetAsyncKeyState" get_async_key_state: fn(i32) -> i16 = on_get_async_key_state;
    "GetKeyState" get_key_state: fn(i32) -> i16 = on_get_key_state;
    "GetKeyboardState" get_keyboard_state: fn(*mut u8) -> Bool = on_get_keyboard_state;
    "TranslateMessage" translate_message: fn(*const Msg) -> Bool = on_translate_message;
    "GetCursorPos" get_cursor_pos: fn(*mut Point) -> Bool = on_get_cursor_pos;
    "GetPhysicalCursorPos" get_physical_cursor_pos: fn(*mut Point) -> Bool = on_get_physical_cursor_pos;
    "GetCursorInfo" get_cursor_info: fn(*mut CursorInfo) -> Bool = on_get_cursor_info;
    "SetCursorPos" set_cursor_pos: fn(i32, i32) -> Bool = on_set_cursor_pos;
    "ClipCursor" clip_cursor: fn(*const Rect) -> Bool = on_clip_cursor;
    "GetClipCursor" get_clip_cursor: fn(*mut Rect) -> Bool = on_get_clip_cursor;
    "SetCursor" set_cursor: fn(Handle) -> Handle = on_set_cursor;
    "ShowCursor" show_cursor: fn(Bool) -> i32 = on_show_cursor;
    "GetForegroundWindow" get_foreground_window: fn() -> Handle = on_get_foreground_window;
    "GetActiveWindow" get_active_window: fn() -> Handle = on_get_active_window;
    "GetFocus" get_focus: fn() -> Handle = on_get_focus;
    "RegisterRawInputDevices" register_raw_input_devices: fn(*const RawInputDevice, u32, u32) -> Bool = on_register_raw_input_devices;
    "GetRawInputBuffer" get_raw_input_buffer: fn(*mut c_void, *mut u32, u32) -> u32 = on_get_raw_input_buffer;
    "CreateWindowExW" create_window_ex_w: fn(u32, *const u16, *const u16, u32, i32, i32, i32, i32, Handle, Handle, Handle, *mut c_void) -> Handle = focus::on_create_window_ex_w;
    "CreateWindowExA" create_window_ex_a: fn(u32, *const u8, *const u8, u32, i32, i32, i32, i32, Handle, Handle, Handle, *mut c_void) -> Handle = focus::on_create_window_ex_a;
    "PeekMessageW" peek_message_w: fn(*mut Msg, Handle, u32, u32, u32) -> Bool = focus::on_peek_message_w;
    "PeekMessageA" peek_message_a: fn(*mut Msg, Handle, u32, u32, u32) -> Bool = focus::on_peek_message_a;
    "GetMessageW" get_message_w: fn(*mut Msg, Handle, u32, u32) -> Bool = focus::on_get_message_w;
    "GetMessageA" get_message_a: fn(*mut Msg, Handle, u32, u32) -> Bool = focus::on_get_message_a;
    "MsgWaitForMultipleObjects" msg_wait_for_multiple_objects: fn(u32, *const Handle, Bool, u32, u32) -> u32 = focus::on_msg_wait;
    "MsgWaitForMultipleObjectsEx" msg_wait_for_multiple_objects_ex: fn(u32, *const Handle, u32, u32, u32) -> u32 = focus::on_msg_wait_ex;
    "TrackMouseEvent" track_mouse_event: fn(*mut focus::TrackMouse) -> Bool = focus::on_track_mouse_event;
    "GetRawInputData" get_raw_input_data: fn(Handle, u32, *mut c_void, *mut u32, u32) -> u32 = on_get_raw_input_data;
}

/// Creates the process's input and hooks what reads it. Returns the number of
/// hooks in place, 0 when the app keeps the session's keyboard and mouse.
pub unsafe fn install() -> u32 {
    let installed = shm().map_or(0, |shm| shm.hooks.load(Ordering::Acquire));
    if installed != 0 {
        return installed;
    }
    let mut user32 = unsafe { GetModuleHandleA(c"user32.dll".as_ptr().cast()) };
    if user32.is_null() {
        user32 = unsafe { LoadLibraryA(c"user32.dll".as_ptr().cast()) };
    }
    if user32.is_null() {
        return 0;
    }
    if USER32.get().is_none() {
        let Some(api) = (unsafe { User32::load(user32) }) else {
            return 0;
        };
        let _ = USER32.set(api);
    }
    let Some(shm) = (unsafe { create_shm() }) else {
        return 0;
    };
    let count = unsafe { install_hooks(user32) };
    shm.hooks.store(count, Ordering::Release);
    count
}

/// What the app last saw of `Shm::presses`, for `GetAsyncKeyState`.
static SEEN_PRESSES: [AtomicU32; 256] = [const { AtomicU32::new(0) }; 256];

unsafe extern "system" fn on_get_async_key_state(vk: i32) -> i16 {
    let Some(shm) = shm() else { return 0 };
    let Ok(vk) = u8::try_from(vk) else { return 0 };
    let presses = shm.presses[vk as usize].load(Ordering::Acquire);
    let pressed = SEEN_PRESSES[vk as usize].swap(presses, Ordering::AcqRel) != presses;
    let down = if shm.is_down(vk) { i16::MIN } else { 0 };
    if pressed || down != 0 {
        shm.take(TAKEN_KEY_STATE);
    }
    down | i16::from(pressed)
}

unsafe extern "system" fn on_get_key_state(vk: i32) -> i16 {
    let Some(shm) = shm() else { return 0 };
    let Ok(vk) = u8::try_from(vk) else { return 0 };
    let key = shm.keys[vk as usize].load(Ordering::Acquire);
    let down = if key & KEY_DOWN != 0 { i16::MIN } else { 0 };
    if down != 0 {
        shm.take(TAKEN_KEY_STATE);
    }
    down | i16::from(key & KEY_TOGGLED)
}

unsafe extern "system" fn on_get_keyboard_state(state: *mut u8) -> Bool {
    let Some(shm) = shm() else { return 0 };
    if state.is_null() {
        return 0;
    }
    for (i, key) in shm.keys.iter().enumerate() {
        let key = key.load(Ordering::Acquire);
        if key & KEY_DOWN != 0 {
            shm.take(TAKEN_KEY_STATE);
        }
        unsafe { *state.add(i) = key };
    }
    1
}

/// Windows picks the character of a key press with the session's Shift and
/// AltGr: give it the app's.
unsafe extern "system" fn on_translate_message(msg: *const Msg) -> Bool {
    let Some(original) = translate_message::get() else {
        return 0;
    };
    if let (Some(shm), Some(m)) = (shm(), unsafe { msg.as_ref() })
        && matches!(m.message, WM_KEYDOWN | WM_SYSKEYDOWN)
    {
        let state: [u8; 256] = std::array::from_fn(|i| shm.keys[i].load(Ordering::Acquire));
        unsafe { (user32().SetKeyboardState)(state.as_ptr()) };
    }
    unsafe { original(msg) }
}

unsafe fn write_cursor(out: *mut Point) -> Bool {
    let Some(shm) = shm() else { return 0 };
    if out.is_null() {
        return 0;
    }
    let (x, y) = shm.cursor();
    if (x, y) != (0, 0) {
        shm.take(TAKEN_CURSOR);
    }
    unsafe { *out = Point { x, y } };
    1
}

unsafe extern "system" fn on_get_cursor_pos(out: *mut Point) -> Bool {
    unsafe { write_cursor(out) }
}

unsafe extern "system" fn on_get_physical_cursor_pos(out: *mut Point) -> Bool {
    unsafe { write_cursor(out) }
}

unsafe extern "system" fn on_get_cursor_info(info: *mut CursorInfo) -> Bool {
    let Some(original) = get_cursor_info::get() else {
        return 0;
    };
    let ok = unsafe { original(info) };
    if ok != 0 {
        unsafe { write_cursor(&raw mut (*info).position) };
    }
    ok
}

unsafe extern "system" fn on_set_cursor_pos(x: i32, y: i32) -> Bool {
    let Some(shm) = shm() else { return 0 };
    let (x, y) = shm.confine(x, y);
    shm.set_cursor(x, y);
    1
}

unsafe extern "system" fn on_clip_cursor(rect: *const Rect) -> Bool {
    let Some(shm) = shm() else { return 0 };
    let Some(r) = (unsafe { rect.as_ref() }) else {
        shm.clipped.store(0, Ordering::Release);
        return 1;
    };
    for (to, from) in shm.clip.iter().zip([r.left, r.top, r.right, r.bottom]) {
        to.store(from, Ordering::Release);
    }
    shm.clipped.store(1, Ordering::Release);
    let (x, y) = shm.cursor();
    let (x, y) = shm.confine(x, y);
    shm.set_cursor(x, y);
    1
}

unsafe extern "system" fn on_get_clip_cursor(out: *mut Rect) -> Bool {
    if let Some(shm) = shm()
        && shm.clipped.load(Ordering::Acquire) != 0
        && !out.is_null()
    {
        let [left, top, right, bottom] =
            std::array::from_fn(|i| shm.clip[i].load(Ordering::Acquire));
        unsafe {
            *out = Rect {
                left,
                top,
                right,
                bottom,
            }
        };
        return 1;
    }
    get_clip_cursor::get().map_or(0, |original| unsafe { original(out) })
}

/// What the app last did with `SetCursor` and `ShowCursor`: 1 hides it.
static NO_CURSOR: AtomicU32 = AtomicU32::new(0);
static CURSOR_OFF: AtomicU32 = AtomicU32::new(0);

/// Tells the agent whether the app shows a cursor. Windows only knows it of
/// the app under the session's.
fn note_cursor() {
    if let Some(shm) = shm() {
        let hidden = NO_CURSOR.load(Ordering::Acquire) | CURSOR_OFF.load(Ordering::Acquire);
        shm.raw_mouse.note.store(hidden, Ordering::Release);
    }
}

unsafe extern "system" fn on_set_cursor(cursor: Handle) -> Handle {
    NO_CURSOR.store(cursor.is_null().into(), Ordering::Release);
    note_cursor();
    set_cursor::get().map_or(null_mut(), |original| unsafe { original(cursor) })
}

unsafe extern "system" fn on_show_cursor(show: Bool) -> i32 {
    let Some(original) = show_cursor::get() else {
        return 0;
    };
    let count = unsafe { original(show) };
    CURSOR_OFF.store((count < 0).into(), Ordering::Release);
    note_cursor();
    count
}

/// The window that should look focused, if the agent has said which one.
fn focused_window() -> Option<Handle> {
    let window = shm()?.window.load(Ordering::Acquire) as usize as Handle;
    (!window.is_null()).then_some(window)
}

/// The same, for functions that only answer about the calling thread.
fn focused_window_of_this_thread() -> Option<Handle> {
    let window = focused_window()?;
    let thread = unsafe { (user32().GetWindowThreadProcessId)(window, null_mut()) };
    (thread == unsafe { GetCurrentThreadId() }).then_some(window)
}

unsafe extern "system" fn on_get_foreground_window() -> Handle {
    focused_window()
        .or_else(|| get_foreground_window::get().map(|original| unsafe { original() }))
        .unwrap_or(null_mut())
}

unsafe extern "system" fn on_get_active_window() -> Handle {
    let real = get_active_window::get().map_or(null_mut(), |original| unsafe { original() });
    if !real.is_null() {
        return real;
    }
    focused_window_of_this_thread().unwrap_or(null_mut())
}

unsafe extern "system" fn on_get_focus() -> Handle {
    let real = get_focus::get().map_or(null_mut(), |original| unsafe { original() });
    // A control of the window may have it.
    if !real.is_null() {
        return real;
    }
    focused_window_of_this_thread().unwrap_or(null_mut())
}

/// The app's mouse and keyboard registrations are only noted down: with a real
/// one it would also get what is meant for the other apps.
unsafe extern "system" fn on_register_raw_input_devices(
    devices: *const RawInputDevice,
    count: u32,
    size: u32,
) -> Bool {
    let Some(original) = register_raw_input_devices::get() else {
        return 0;
    };
    let Some(shm) = shm() else {
        return unsafe { original(devices, count, size) };
    };
    if devices.is_null() || size as usize != size_of::<RawInputDevice>() {
        return unsafe { original(devices, count, size) };
    }
    let mut others = Vec::new();
    for device in unsafe { std::slice::from_raw_parts(devices, count as usize) } {
        let slot: &RawDevice = match (device.usage_page, device.usage) {
            (USAGE_PAGE_GENERIC, USAGE_MOUSE) => &shm.raw_mouse,
            (USAGE_PAGE_GENERIC, USAGE_KEYBOARD) => &shm.raw_keyboard,
            _ => {
                others.push(*device);
                continue;
            }
        };
        if device.flags & RIDEV_REMOVE != 0 {
            slot.flags.store(0, Ordering::Release);
        } else {
            slot.hwnd.store(device.hwnd as u64, Ordering::Release);
            slot.flags
                .store(device.flags | RAW_REGISTERED, Ordering::Release);
        }
    }
    if others.is_empty() {
        return 1;
    }
    unsafe { original(others.as_ptr(), others.len() as u32, size) }
}

unsafe extern "system" fn on_get_raw_input_data(
    input: Handle,
    command: u32,
    data: *mut c_void,
    size: *mut u32,
    header_size: u32,
) -> u32 {
    let Some(event) = shm().and_then(|shm| shm.raw_event(input as isize)) else {
        return get_raw_input_data::get().map_or(u32::MAX, |original| unsafe {
            original(input, command, data, size, header_size)
        });
    };
    let Some(event) = event else {
        return u32::MAX;
    };
    if size.is_null() || header_size as usize != size_of::<RawInputHeader>() {
        return u32::MAX;
    }
    let record = raw_record(event);
    let needed = match command {
        RID_INPUT => record.len(),
        RID_HEADER => size_of::<RawInputHeader>(),
        _ => return u32::MAX,
    };
    let room = unsafe { *size } as usize;
    // As Windows does: without a buffer, the size.
    if data.is_null() {
        unsafe { *size = needed as u32 };
        return 0;
    }
    if room < needed {
        unsafe { *size = needed as u32 };
        return u32::MAX;
    }
    unsafe { std::ptr::copy_nonoverlapping(record.as_ptr(), data.cast::<u8>(), needed) };
    if let Some(shm) = shm() {
        shm.take(TAKEN_RAW);
    }
    needed as u32
}

unsafe extern "system" fn on_get_raw_input_buffer(
    data: *mut c_void,
    size: *mut u32,
    header_size: u32,
) -> u32 {
    if size.is_null() || header_size as usize != size_of::<RawInputHeader>() {
        return u32::MAX;
    }
    let room = unsafe { *size };
    // Devices the app registered for real, such as a joystick, go first.
    let real = get_raw_input_buffer::get()
        .map_or(0, |original| unsafe { original(data, size, header_size) });
    let waiting = data.is_null() && unsafe { *size } != 0;
    if real != 0 || waiting {
        return real;
    }
    unsafe { *size = room };
    match unsafe { focus::raw_buffer(data, size) } {
        Some(result) => result,
        None => {
            if data.is_null() {
                unsafe { *size = 0 };
            }
            0
        }
    }
}

/// The bytes of a `RAWINPUT`, as long as its kind needs.
fn raw_record((kind, d): (u32, [i32; 5])) -> Vec<u8> {
    let header = |total: usize| RawInputHeader {
        kind,
        size: total as u32,
        device: null_mut(),
        wparam: 0,
    };
    fn bytes<T>(value: T) -> Vec<u8> {
        // SAFETY: both records are plain numbers, with every gap a field.
        unsafe { std::slice::from_raw_parts((&raw const value).cast::<u8>(), size_of::<T>()) }
            .to_vec()
    }
    if kind == RAW_MOUSE {
        bytes(RawMouse {
            header: header(size_of::<RawMouse>()),
            flags: d[0] as u16,
            _pad: 0,
            button_flags: d[1] as u16,
            button_data: d[2] as u16,
            raw_buttons: 0,
            last_x: d[3],
            last_y: d[4],
            extra: 0,
        })
    } else {
        bytes(RawKeyboard {
            header: header(size_of::<RawKeyboard>()),
            scan: d[0] as u16,
            flags: d[1] as u16,
            _reserved: 0,
            vk: d[2] as u16,
            message: d[3] as u32,
            extra: 0,
        })
    }
}
