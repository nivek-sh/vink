//! Keeps the app believing that its window is in front, and the session's
//! keyboard and mouse away from it.
//!
//! Many engines pause or stop reading input when their window loses the
//! focus. Windows tells them with messages it sends straight to the window
//! procedure, so each top-level window gets one of ours in front of its own.
//! It drops the messages of a focus that goes to another app. A window that
//! never had the real focus is told, once visible, that it has it.
//!
//! The session's input comes through the message queue like the agent's does.
//! Windows knows where each message comes from, so the session's are blanked
//! as the app takes them.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::input_shm::{TAKEN_MESSAGES, TAKEN_RAW};

use super::{
    Bool, Handle, Msg, RawInputHeader, create_window_ex_a, create_window_ex_w, get_message_a,
    get_message_w, msg_wait_for_multiple_objects, msg_wait_for_multiple_objects_ex, peek_message_a,
    peek_message_w, raw_record, shm, track_mouse_event, user32,
};

const WS_CHILD: u32 = 0x4000_0000;
const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
const HWND_MESSAGE: Handle = -3isize as Handle;
const GWLP_WNDPROC: i32 = -4;
const GWL_EXSTYLE: i32 = -20;

const WM_NULL: u32 = 0x0000;
const WM_ACTIVATE: u32 = 0x0006;
const WM_SETFOCUS: u32 = 0x0007;
const WM_KILLFOCUS: u32 = 0x0008;
const WM_ACTIVATEAPP: u32 = 0x001C;
const WM_NCDESTROY: u32 = 0x0082;
const WM_INPUT: u32 = 0x00FF;
const WM_KEYFIRST: u32 = 0x0100;
const WM_KEYLAST: u32 = 0x0109;
const WM_MOUSEFIRST: u32 = 0x0200;
const WM_MOUSELAST: u32 = 0x020E;
const WA_ACTIVE: usize = 1;

const PM_REMOVE: u32 = 1;
const QS_KEY: u32 = 0x0001;
const QS_MOUSE: u32 = 0x0006;
const QS_POSTMESSAGE: u32 = 0x0008;
const QS_RAWINPUT: u32 = 0x0400;

/// Where `GetCurrentInputMessageSource` says that a message comes from: a
/// device, `SendInput`, or Windows itself, such as a move because a window
/// changed under the cursor. Posted messages have no source.
const IMO_HARDWARE: u32 = 1;
const IMO_SYSTEM: u32 = 4;

#[repr(C)]
#[derive(Default)]
pub struct InputMessageSource {
    device: u32,
    origin: u32,
}

/// The app's own procedure for a window, and what it knows about the focus.
#[derive(Clone, Copy)]
struct Window {
    procedure: isize,
    unicode: bool,
    /// Told that the app is active, by Windows or by the shim.
    active: bool,
    focused: bool,
}

static WINDOWS: RwLock<Option<HashMap<usize, Window>>> = RwLock::new(None);
/// The window that was last told to be in front, to skip the rest quickly.
static TOLD: AtomicUsize = AtomicUsize::new(0);

fn windows() -> RwLockReadGuard<'static, Option<HashMap<usize, Window>>> {
    WINDOWS.read().unwrap_or_else(|e| e.into_inner())
}

fn windows_mut() -> RwLockWriteGuard<'static, Option<HashMap<usize, Window>>> {
    WINDOWS.write().unwrap_or_else(|e| e.into_inner())
}

fn window(hwnd: Handle) -> Option<Window> {
    windows().as_ref()?.get(&(hwnd as usize)).copied()
}

/// Whether a window belongs to this app; nobody's does not.
fn is_own(hwnd: Handle) -> bool {
    let mut pid = 0;
    if hwnd.is_null() {
        return false;
    }
    unsafe { (user32().GetWindowThreadProcessId)(hwnd, &mut pid) };
    pid == unsafe { super::GetCurrentProcessId() }
}

/// Puts [`procedure`] in front of the window's. Runs in the window's thread,
/// right after its creation.
unsafe fn adopt(hwnd: Handle, style: u32, parent: Handle) {
    if hwnd.is_null() || style & WS_CHILD != 0 || parent == HWND_MESSAGE || shm().is_none() {
        return;
    }
    let api = user32();
    let unicode = unsafe { (api.IsWindowUnicode)(hwnd) } != 0;
    let set = if unicode {
        api.SetWindowLongPtrW
    } else {
        api.SetWindowLongPtrA
    };
    // Known before the first message reaches our procedure.
    let mut windows = windows_mut();
    let windows = windows.get_or_insert_default();
    let original = unsafe { (api.GetWindowLongPtrW)(hwnd, GWLP_WNDPROC) };
    if original == 0 || windows.contains_key(&(hwnd as usize)) {
        return;
    }
    // For an ANSI window, only the A function gives its procedure's address.
    let original = if unicode {
        original
    } else {
        unsafe { (api.GetWindowLongPtrA)(hwnd, GWLP_WNDPROC) }
    };
    windows.insert(
        hwnd as usize,
        Window {
            procedure: original,
            unicode,
            active: false,
            focused: false,
        },
    );
    unsafe { set(hwnd, GWLP_WNDPROC, procedure as *const () as isize) };
}

unsafe extern "system" fn procedure(
    hwnd: Handle,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    let Some(w) = window(hwnd) else {
        return unsafe { (user32().DefWindowProcW)(hwnd, message, wparam, lparam) };
    };
    let keep = match message {
        WM_ACTIVATEAPP => wparam != 0,
        // The other window is in lParam, when it is of the same app.
        WM_ACTIVATE => wparam & 0xFFFF != 0 || is_own(lparam as Handle),
        WM_KILLFOCUS => is_own(wparam as Handle),
        _ => true,
    };
    if !keep {
        return 0;
    }
    match message {
        WM_ACTIVATEAPP => note(hwnd, |w| w.active = true),
        WM_SETFOCUS => note(hwnd, |w| w.focused = true),
        WM_NCDESTROY => forget(hwnd),
        _ => {}
    }
    let api = user32();
    let call = if w.unicode {
        api.CallWindowProcW
    } else {
        api.CallWindowProcA
    };
    unsafe { call(w.procedure, hwnd, message, wparam, lparam) }
}

fn note(hwnd: Handle, change: impl Fn(&mut Window)) {
    if let Some(w) = windows_mut()
        .as_mut()
        .and_then(|all| all.get_mut(&(hwnd as usize)))
    {
        change(w);
    }
}

fn forget(hwnd: Handle) {
    if let Some(all) = windows_mut().as_mut() {
        all.remove(&(hwnd as usize));
    }
    let _ = TOLD.compare_exchange(hwnd as usize, 0, Ordering::AcqRel, Ordering::Acquire);
    if let Some(shm) = shm() {
        // Another window takes its place once the app looks for messages.
        let gone = hwnd as usize as u64;
        let _ = shm
            .window
            .compare_exchange(gone, 0, Ordering::AcqRel, Ordering::Acquire);
    }
}

/// A visible window of this thread that can be in front.
fn candidate() -> Option<usize> {
    let api = user32();
    let thread = unsafe { super::GetCurrentThreadId() };
    let known: Vec<usize> = windows().as_ref()?.keys().copied().collect();
    known.into_iter().find(|&h| unsafe {
        let hwnd = h as Handle;
        let style = (api.GetWindowLongPtrW)(hwnd, GWL_EXSTYLE) as u32;
        (api.GetWindowThreadProcessId)(hwnd, null_mut()) == thread
            && (api.IsWindowVisible)(hwnd) != 0
            && style & (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW) == 0
    })
}

/// Tells the window in front that it is, if Windows has not. The agent picks
/// it with the input it sends; until then it is the first visible one. Runs
/// when the app asks for messages, when it is ready for them.
unsafe fn tell_focus() {
    let Some(shm) = shm() else { return };
    let mut front = shm.window.load(Ordering::Acquire) as usize;
    if front != 0 && front == TOLD.load(Ordering::Acquire) {
        return;
    }
    if front == 0 {
        let Some(first) = candidate() else { return };
        front = shm
            .window
            .compare_exchange(0, first as u64, Ordering::AcqRel, Ordering::Acquire)
            .map_or_else(|agents| agents as usize, |_| first);
    }
    let api = user32();
    let hwnd = front as Handle;
    unsafe {
        // Its own thread tells it.
        if (api.GetWindowThreadProcessId)(hwnd, null_mut()) != super::GetCurrentThreadId() {
            return;
        }
        TOLD.store(front, Ordering::Release);
        if window(hwnd).is_none_or(|w| w.active && w.focused) {
            return;
        }
        // Only for this thread: an app in the background does not get in
        // front of the others. Windows sends the messages itself.
        (api.SetActiveWindow)(hwnd);
        if window(hwnd).is_some_and(|w| !w.active) {
            (api.SendMessageW)(hwnd, WM_ACTIVATEAPP, 1, 0);
            (api.SendMessageW)(hwnd, WM_ACTIVATE, WA_ACTIVE, 0);
        }
        if window(hwnd).is_some_and(|w| !w.focused) {
            (api.SendMessageW)(hwnd, WM_SETFOCUS, 0, 0);
        }
    }
}

/// Blanks a message of the session's keyboard or mouse. The app sees a
/// `WM_NULL`, which every message loop ignores.
unsafe fn keep_own(msg: *mut Msg) {
    let Some(m) = (unsafe { msg.as_mut() }) else {
        return;
    };
    if !matches!(m.message, WM_KEYFIRST..=WM_KEYLAST | WM_MOUSEFIRST..=WM_MOUSELAST) {
        return;
    }
    let mut source = InputMessageSource::default();
    let known = unsafe { (user32().GetCurrentInputMessageSource)(&mut source) } != 0;
    if known && (IMO_HARDWARE..=IMO_SYSTEM).contains(&source.origin) {
        m.message = WM_NULL;
        m.wparam = 0;
        m.lparam = 0;
    } else if let Some(shm) = shm() {
        shm.take(TAKEN_MESSAGES);
    }
}

macro_rules! message_hooks {
    ($($peek:ident $peek_original:ident, $get:ident $get_original:ident;)*) => {
        $(
            pub unsafe extern "system" fn $peek(
                msg: *mut Msg,
                hwnd: Handle,
                first: u32,
                last: u32,
                remove: u32,
            ) -> Bool {
                let Some(original) = $peek_original::get() else { return 0 };
                unsafe { tell_focus() };
                let found = unsafe { original(msg, hwnd, first, last, remove) };
                if found != 0 {
                    unsafe { keep_own(msg) };
                }
                found
            }

            pub unsafe extern "system" fn $get(
                msg: *mut Msg,
                hwnd: Handle,
                first: u32,
                last: u32,
            ) -> Bool {
                let Some(original) = $get_original::get() else { return -1 };
                unsafe { tell_focus() };
                let found = unsafe { original(msg, hwnd, first, last) };
                if found > 0 {
                    unsafe { keep_own(msg) };
                }
                found
            }
        )*
    };
}

message_hooks! {
    on_peek_message_w peek_message_w, on_get_message_w get_message_w;
    on_peek_message_a peek_message_a, on_get_message_a get_message_a;
}

macro_rules! create_hooks {
    ($($detour:ident $original:ident $text:ty;)*) => {
        $(
            #[allow(clippy::too_many_arguments)]
            pub unsafe extern "system" fn $detour(
                ex_style: u32,
                class: *const $text,
                title: *const $text,
                style: u32,
                x: i32,
                y: i32,
                width: i32,
                height: i32,
                parent: Handle,
                menu: Handle,
                instance: Handle,
                param: *mut c_void,
            ) -> Handle {
                let Some(original) = $original::get() else { return null_mut() };
                let hwnd = unsafe {
                    original(
                        ex_style, class, title, style, x, y, width, height, parent, menu,
                        instance, param,
                    )
                };
                unsafe { adopt(hwnd, style, parent) };
                hwnd
            }
        )*
    };
}

create_hooks! {
    on_create_window_ex_w create_window_ex_w u16;
    on_create_window_ex_a create_window_ex_a u8;
}

/// A thread that sleeps until there is input must also wake for the agent's,
/// which is posted.
fn wake_for_posted(mask: u32) -> u32 {
    if mask & (QS_KEY | QS_MOUSE | QS_RAWINPUT) != 0 {
        mask | QS_POSTMESSAGE
    } else {
        mask
    }
}

pub unsafe extern "system" fn on_msg_wait(
    count: u32,
    handles: *const Handle,
    all: Bool,
    timeout: u32,
    mask: u32,
) -> u32 {
    msg_wait_for_multiple_objects::get().map_or(u32::MAX, |original| unsafe {
        original(count, handles, all, timeout, wake_for_posted(mask))
    })
}

pub unsafe extern "system" fn on_msg_wait_ex(
    count: u32,
    handles: *const Handle,
    timeout: u32,
    mask: u32,
    flags: u32,
) -> u32 {
    msg_wait_for_multiple_objects_ex::get().map_or(u32::MAX, |original| unsafe {
        original(count, handles, timeout, wake_for_posted(mask), flags)
    })
}

/// The start of a `TRACKMOUSEEVENT`.
#[repr(C)]
pub struct TrackMouse {
    size: u32,
    flags: u32,
}

/// The session's cursor is somewhere else, so Windows would say at once that
/// the mouse left the window.
pub unsafe extern "system" fn on_track_mouse_event(event: *mut TrackMouse) -> Bool {
    if shm().is_some() && !event.is_null() {
        return 1;
    }
    track_mouse_event::get().map_or(0, |original| unsafe { original(event) })
}

/// Reads the agent's raw events, as `GetRawInputBuffer` does: without a
/// buffer, the size of the next one. `None` when there is none.
pub unsafe fn raw_buffer(data: *mut c_void, size: *mut u32) -> Option<u32> {
    let shm = shm()?;
    let peek = peek_message_w::get()?;
    let next = |remove: u32| {
        let mut msg = Msg::default();
        loop {
            if unsafe { peek(&mut msg, null_mut(), WM_INPUT, WM_INPUT, remove) } == 0 {
                return None;
            }
            match shm.raw_event(msg.lparam) {
                Some(Some(event)) => return Some(raw_record(event)),
                // Too old to read: drop it.
                Some(None) if remove == 0 => {
                    unsafe { peek(&mut msg, null_mut(), WM_INPUT, WM_INPUT, PM_REMOVE) };
                }
                Some(None) => {}
                // Of another device, which the app reads itself.
                None => return None,
            }
        }
    };
    let first = next(0)?;
    if data.is_null() {
        unsafe { *size = first.len() as u32 };
        return Some(0);
    }
    let room = unsafe { *size } as usize;
    if room < first.len() {
        return Some(u32::MAX);
    }
    let (mut at, mut count) = (0, 0);
    while let Some(record) = next(0) {
        if at + record.len() > room {
            break;
        }
        next(PM_REMOVE);
        // Both kinds of record are a multiple of 8 bytes long, so the next
        // one starts where `NEXTRAWINPUTBLOCK` looks for it.
        const { assert!(size_of::<RawInputHeader>().is_multiple_of(8)) };
        unsafe {
            std::ptr::copy_nonoverlapping(record.as_ptr(), data.cast::<u8>().add(at), record.len());
        }
        at += record.len();
        count += 1;
    }
    if count != 0 {
        shm.take(TAKEN_RAW);
    }
    Some(count)
}
