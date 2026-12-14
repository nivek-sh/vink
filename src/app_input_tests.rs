//! Two apps driven at the same time, each with its own keyboard and mouse.
//!
//! The apps are copies of this test program that run the shim's real hooks.
//! Their windows are never shown, so nothing appears on the desktop and the
//! session's keyboard and mouse are not used.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::Barrier;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows::Win32::Devices::HumanInterfaceDevice::{
    DIDATAFORMAT, DIDEVICEOBJECTDATA, DIDF_RELAXIS, DIDFT_ANYINSTANCE, DIDFT_AXIS, DIDFT_BUTTON,
    DIOBJECTDATAFORMAT, DIPH_DEVICE, DIPROP_BUFFERSIZE, DIPROPDWORD, DIPROPHEADER,
    DIRECTINPUT_VERSION, DISCL_FOREGROUND, DISCL_NONEXCLUSIVE, DirectInput8Create, GUID_Key,
    GUID_SysKeyboard, GUID_SysMouse, GUID_XAxis, GUID_YAxis, IDirectInput8W, IDirectInputDevice8W,
};
use windows::Win32::Foundation::LRESULT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetFocus, GetKeyState, GetKeyboardState, VK_ESCAPE, VK_LEFT, VK_RIGHT,
    VK_XBUTTON1, VK_XBUTTON2,
};
use windows::Win32::UI::Input::{
    GetRawInputBuffer, GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RID_INPUT, RIDEV_INPUTSINK, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ClipCursor, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
    HWND_MESSAGE, IsWindow, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_RAWINPUT,
    RegisterClassW, SendMessageW, SetCursorPos, ShowCursor, TranslateMessage, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_ACTIVATE, WM_ACTIVATEAPP, WM_APP, WM_CLOSE, WM_KILLFOCUS, WM_SETFOCUS,
    WNDCLASSW, WS_OVERLAPPEDWINDOW,
};
use windows::core::{Interface, w};

use super::*;

/// Not in the `windows` crate.
const DIDFT_OPTIONAL: u32 = 0x8000_0000;

const APP: &str = "VINK_TEST_INPUT_APP";
/// An app whose test died must not stay behind.
const APP_LIFETIME: Duration = Duration::from_secs(30);
/// How long a test waits for an app to get ready or to read what was sent.
/// Only a failing test waits this long.
const APP_WAIT: Duration = Duration::from_secs(10);

/// How an app reads raw input.
const BY_MESSAGE: &str = "message";
/// A thread of its own waits for it and reads it in blocks, as SDL3 does.
const BY_THREAD: &str = "thread";
const BY_DIRECT_INPUT: &str = "directinput";
/// By message, with the cursor hidden and kept in place, as first-person games
/// do.
const BY_CAMERA: &str = "camera";

/// What an app noticed, through every way of reading input.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Seen {
    key_messages: Vec<u16>,
    text: String,
    /// `GetKeyState` of Shift while a key press was handled.
    shifted_keys: Vec<u16>,
    clicks: Vec<(i32, i32)>,
    double_clicks: u32,
    /// `(message, low_wparam (MK_*), high_wparam (XBUTTON1/2))` for `WM_XBUTTON*`.
    x_messages: Vec<(u32, u16, u16)>,
    /// `MK_*` flags seen on `WM_MOUSEMOVE` when either X button is down.
    x_move_flags: Vec<u16>,
    both_x_key_state: bool,
    both_x_keyboard_state: bool,
    wheel: i32,
    raw: (i32, i32),
    raw_buttons: Vec<u16>,
    /// Virtual keys that went down.
    raw_keys: Vec<u16>,
    /// `WM_ACTIVATEAPP` and `WM_SETFOCUS`, and how many said the app lost it.
    focus_messages: Vec<(u32, usize)>,
    /// Scan codes that DirectInput saw down, and how far its mouse went.
    direct_keys: BTreeSet<usize>,
    direct_mouse: (i32, i32),
    /// Each change of DirectInput's mouse, with the time.
    direct_moves: Vec<(u64, i32, i32)>,
    /// Errors of DirectInput's devices, and how many times each came.
    direct_errors: BTreeMap<String, u32>,
    /// When `GetAsyncKeyState` first and last said the key was down, in
    /// milliseconds since 1970.
    polled: BTreeMap<u16, (u64, u64)>,
    cursor: (i32, i32),
    foreground: bool,
    focus: bool,
    closed: bool,
    /// The longest time between two turns of the app's loop, in milliseconds.
    /// Its readings of the state of keys and cursor miss what comes and goes
    /// in between.
    longest_turn: u64,
}

impl Seen {
    fn raw_event(&mut self, raw: &RAWINPUT) {
        if raw.header.dwType == RIM_TYPEMOUSE.0 {
            let mouse = unsafe { raw.data.mouse };
            if mouse.usFlags.0 & 1 == 0 {
                self.raw.0 += mouse.lLastX;
                self.raw.1 += mouse.lLastY;
            }
            let buttons = unsafe { mouse.Anonymous.Anonymous.usButtonFlags };
            if buttons != 0 {
                self.raw_buttons.push(buttons);
            }
        } else {
            let key = unsafe { raw.data.keyboard };
            if key.Message == WM_KEYDOWN || key.Message == WM_SYSKEYDOWN {
                self.raw_keys.push(key.VKey);
            }
        }
    }
}

thread_local! {
    static SEEN: RefCell<Seen> = RefCell::default();
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn point_of(lparam: LPARAM) -> (i32, i32) {
    let v = lparam.0 as u32;
    (
        i32::from((v & 0xFFFF) as i16),
        i32::from((v >> 16) as u16 as i16),
    )
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    SEEN.with_borrow_mut(|seen| match message {
        WM_KEYDOWN => {
            seen.key_messages.push(wparam.0 as u16);
            if unsafe { GetKeyState(VK_SHIFT.0.into()) } < 0 {
                seen.shifted_keys.push(wparam.0 as u16);
            }
        }
        WM_CHAR => seen
            .text
            .push(char::from_u32(wparam.0 as u32).unwrap_or('?')),
        WM_LBUTTONDOWN => seen.clicks.push(point_of(lparam)),
        WM_LBUTTONDBLCLK => seen.double_clicks += 1,
        WM_MOUSEMOVE => {
            let mk = (wparam.0 & 0xFFFF) as u16;
            if mk & 0x0060 != 0 {
                seen.x_move_flags.push(mk);
            }
        }
        WM_XBUTTONDOWN | WM_XBUTTONUP | WM_XBUTTONDBLCLK => {
            let mk = (wparam.0 & 0xFFFF) as u16;
            let xb = ((wparam.0 >> 16) & 0xFFFF) as u16;
            seen.x_messages.push((message, mk, xb));
        }
        WM_MOUSEWHEEL => seen.wheel += point_of(LPARAM(wparam.0 as isize)).1,
        WM_INPUT => {
            let input = HRAWINPUT(lparam.0 as *mut _);
            let mut raw = RAWINPUT::default();
            let mut size = size_of::<RAWINPUT>() as u32;
            let header = size_of::<RAWINPUTHEADER>() as u32;
            let got = unsafe {
                GetRawInputData(
                    input,
                    RID_INPUT,
                    Some((&raw mut raw).cast()),
                    &mut size,
                    header,
                )
            };
            if got != u32::MAX {
                seen.raw_event(&raw);
            }
        }
        WM_ACTIVATEAPP | WM_ACTIVATE | WM_SETFOCUS | WM_KILLFOCUS => {
            seen.focus_messages.push((message, wparam.0));
        }
        WM_CLOSE => seen.closed = true,
        _ => {}
    });
    if message == WM_CLOSE {
        return LRESULT(0);
    }
    if message == WM_KEYDOWN && wparam.0 as u16 == VK_ESCAPE.0 {
        unsafe { DestroyWindow(hwnd) }.unwrap();
        return LRESULT(0);
    }
    if matches!(message, WM_XBUTTONDOWN | WM_XBUTTONUP | WM_XBUTTONDBLCLK) {
        return LRESULT(1);
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn register_raw(hwnd: HWND) {
    let devices = [2, 6].map(|usage| RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: usage,
        dwFlags: RIDEV_INPUTSINK,
        hwndTarget: hwnd,
    });
    unsafe { RegisterRawInputDevices(&devices, size_of::<RAWINPUTDEVICE>() as u32) }.unwrap();
}

struct Record(RAWINPUT);

// SAFETY: the device handle in it is only a number here.
unsafe impl Send for Record {}

/// Sleeps until there is raw input and sends what it reads. Sends `None` once
/// it has read everything that came before a [`READ_ALL`] to its window.
fn raw_thread(ready: Sender<isize>, events: Sender<Option<Record>>) {
    unsafe {
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("Message"),
            None,
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
        .unwrap();
        register_raw(hwnd);
        ready.send(hwnd.0 as isize).unwrap();
        let header = size_of::<RAWINPUTHEADER>() as u32;
        loop {
            MsgWaitForMultipleObjects(None, false, u32::MAX, QS_RAWINPUT);
            let mut size = 0;
            assert_eq!(GetRawInputBuffer(None, &mut size, header), 0);
            // Room for a few, so that some stay for the next turn.
            let mut buffer = [0u64; 3 * size_of::<RAWINPUT>() / 8];
            loop {
                let mut size = size_of_val(&buffer) as u32;
                let first = buffer.as_mut_ptr().cast::<RAWINPUT>();
                let count = GetRawInputBuffer(Some(first), &mut size, header);
                assert_ne!(count, u32::MAX);
                if count == 0 {
                    break;
                }
                let mut at = first.cast::<u8>();
                for _ in 0..count {
                    let len = (*at.cast::<RAWINPUTHEADER>()).dwSize as usize;
                    let mut raw = RAWINPUT::default();
                    std::ptr::copy_nonoverlapping(at, (&raw mut raw).cast(), len);
                    events.send(Some(Record(raw))).unwrap();
                    at = at.add(len.next_multiple_of(8));
                }
            }
            // Messages to a window come in the order they were posted.
            let mut msg = MSG::default();
            if PeekMessageW(&mut msg, Some(hwnd), READ_ALL, READ_ALL, PM_REMOVE).as_bool() {
                events.send(None).unwrap();
            }
        }
    }
}

/// Asks the raw input thread to say when it has read what came before.
const READ_ALL: u32 = WM_APP + 1;

/// The keyboard and mouse as older games read them, only while in front.
struct DirectInput {
    keyboard: IDirectInputDevice8W,
    mouse: IDirectInputDevice8W,
}

impl DirectInput {
    fn new(hwnd: HWND) -> Self {
        unsafe {
            let mut out = std::ptr::null_mut();
            let instance = GetModuleHandleW(None).unwrap();
            DirectInput8Create(
                instance.into(),
                DIRECTINPUT_VERSION,
                &IDirectInput8W::IID,
                &mut out,
                None,
            )
            .unwrap();
            let input = IDirectInput8W::from_raw(out);
            let device = |guid, objects: Vec<DIOBJECTDATAFORMAT>, axis, size| {
                let mut device = None;
                input.CreateDevice(guid, &mut device, None).unwrap();
                let device = device.unwrap();
                let mut objects = objects;
                let mut format = DIDATAFORMAT {
                    dwSize: size_of::<DIDATAFORMAT>() as u32,
                    dwObjSize: size_of::<DIOBJECTDATAFORMAT>() as u32,
                    dwFlags: axis,
                    dwDataSize: size,
                    dwNumObjs: objects.len() as u32,
                    rgodf: objects.as_mut_ptr(),
                };
                device.SetDataFormat(&mut format).unwrap();
                device
                    .SetCooperativeLevel(hwnd, DISCL_FOREGROUND | DISCL_NONEXCLUSIVE)
                    .unwrap();
                // Keeps the events between two reads, as games ask for.
                let mut buffer = DIPROPDWORD {
                    diph: DIPROPHEADER {
                        dwSize: size_of::<DIPROPDWORD>() as u32,
                        dwHeaderSize: size_of::<DIPROPHEADER>() as u32,
                        dwObj: 0,
                        dwHow: DIPH_DEVICE,
                    },
                    dwData: DIRECT_EVENTS as u32,
                };
                // The property's number is the pointer (`MAKEDIPROP`).
                let property = std::ptr::without_provenance(DIPROP_BUFFERSIZE.to_u128() as usize);
                device.SetProperty(property, &mut buffer.diph).unwrap();
                device
            };
            let object = |guid, offset: u32, kind: u32| DIOBJECTDATAFORMAT {
                pguid: guid,
                dwOfs: offset,
                dwType: kind,
                dwFlags: 0,
            };
            let keys = (0..256)
                .map(|k| object(&GUID_Key, k, DIDFT_OPTIONAL | DIDFT_BUTTON | (k << 8)))
                .collect();
            let axis = DIDFT_AXIS | DIDFT_ANYINSTANCE;
            let axes = vec![object(&GUID_XAxis, 0, axis), object(&GUID_YAxis, 4, axis)];
            Self {
                keyboard: device(&GUID_SysKeyboard, keys, DIDF_RELAXIS, 256),
                mouse: device(&GUID_SysMouse, axes, DIDF_RELAXIS, 8),
            }
        }
    }

    /// Reads the keys as events: a state read misses a press when the app
    /// does not look while the key is down. Reads the mouse as a state, which
    /// adds up everything since the last read.
    fn poll(&self, seen: &mut Seen) {
        let mut error = |what: &str, e: windows::core::Error| {
            let what = format!("{what}: {:#x}", e.code().0);
            *seen.direct_errors.entry(what).or_default() += 1;
        };
        unsafe {
            let mut events = [DIDEVICEOBJECTDATA::default(); DIRECT_EVENTS];
            let mut count = DIRECT_EVENTS as u32;
            let size = size_of::<DIDEVICEOBJECTDATA>() as u32;
            match (self.keyboard).GetDeviceData(size, events.as_mut_ptr(), &mut count, 0) {
                Ok(()) => {
                    let events = &events[..count as usize];
                    let down = events.iter().filter(|e| e.dwData & 0x80 != 0);
                    seen.direct_keys.extend(down.map(|e| e.dwOfs as usize));
                }
                Err(e) => {
                    error("keyboard", e);
                    if let Err(e) = self.keyboard.Acquire() {
                        error("keyboard acquire", e);
                    }
                }
            }
            let mut moved = [0i32; 2];
            let state = moved.as_mut_ptr().cast();
            if let Err(e) = self.mouse.GetDeviceState(8, state) {
                error("mouse", e);
                if let Err(e) = self.mouse.Acquire() {
                    error("mouse acquire", e);
                }
            }
            if moved != [0, 0] {
                seen.direct_moves.push((now_ms(), moved[0], moved[1]));
            }
            seen.direct_mouse.0 += moved[0];
            seen.direct_mouse.1 += moved[1];
        }
    }
}

/// Events DirectInput keeps for the app between two reads.
const DIRECT_EVENTS: usize = 64;

/// The app. Does nothing unless the test below started it.
#[test]
fn app_process() {
    let Ok(reads) = std::env::var(APP) else {
        return;
    };
    unsafe {
        assert_eq!(
            crate::input_hooks::install() as usize,
            crate::input_hooks::HOOK_COUNT,
            "some function could not be hooked"
        );
        let instance = GetModuleHandleW(None).unwrap();
        let class = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            lpszClassName: w!("VinkInputTest"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class.lpszClassName,
            w!("vink input test"),
            WS_OVERLAPPEDWINDOW,
            100,
            100,
            400,
            300,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .unwrap();
        let mut events = None;
        let mut raw_window = None;
        let mut direct = None;
        match reads.as_str() {
            BY_MESSAGE => register_raw(hwnd),
            BY_CAMERA => {
                register_raw(hwnd);
                ShowCursor(false);
                let clip = RECT {
                    left: 200,
                    top: 200,
                    right: 201,
                    bottom: 201,
                };
                ClipCursor(Some(&clip)).unwrap();
            }
            BY_THREAD => {
                let (ready, registered) = channel();
                let (send, receive) = channel();
                thread::spawn(|| raw_thread(ready, send));
                raw_window = Some(HWND(registered.recv().unwrap() as *mut _));
                events = Some(receive);
            }
            BY_DIRECT_INPUT => direct = Some(DirectInput::new(hwnd)),
            other => panic!("{other}"),
        }
        println!("\nwindow {}", hwnd.0 as isize);

        let start = Instant::now();
        let mut turn = Instant::now();
        while !SEEN.with_borrow(|s| s.closed) && start.elapsed() < APP_LIFETIME {
            let took = turn.elapsed().as_millis() as u64;
            turn = Instant::now();
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            SEEN.with_borrow_mut(|seen| {
                seen.longest_turn = seen.longest_turn.max(took);
                for raw in events.iter().flat_map(Receiver::try_iter).flatten() {
                    seen.raw_event(&raw.0);
                }
                if let Some(direct) = &direct {
                    let before = (seen.direct_keys.clone(), seen.direct_mouse);
                    direct.poll(seen);
                    let now = (&seen.direct_keys, seen.direct_mouse);
                    // DirectInput reads on a thread of its own, so the test
                    // waits for this.
                    if (&before.0, before.1) != now {
                        println!("\ndirect {}", serde_json::to_string(&now).unwrap());
                    }
                }
                for vk in [VK_LEFT.0, VK_RIGHT.0, VK_XBUTTON1.0, VK_XBUTTON2.0] {
                    if GetAsyncKeyState(vk.into()) < 0 {
                        let now = now_ms();
                        seen.polled.entry(vk).or_insert((now, now)).1 = now;
                    }
                }
                if GetKeyState(VK_XBUTTON1.0.into()) < 0 && GetKeyState(VK_XBUTTON2.0.into()) < 0 {
                    seen.both_x_key_state = true;
                }
                let mut kb = [0u8; 256];
                if GetKeyboardState(&mut kb).is_ok()
                    && kb[usize::from(VK_XBUTTON1.0)] & 0x80 != 0
                    && kb[usize::from(VK_XBUTTON2.0)] & 0x80 != 0
                {
                    seen.both_x_keyboard_state = true;
                }
                let mut p = POINT::default();
                GetCursorPos(&mut p).unwrap();
                seen.cursor = (p.x, p.y);
                seen.foreground = GetForegroundWindow() == hwnd;
                seen.focus = GetFocus() == hwnd;
            });
            thread::sleep(Duration::from_millis(2));
        }
        // The raw input thread may not have read all that came before the
        // close yet.
        if let (Some(events), Some(window)) = (&events, raw_window) {
            PostMessageW(Some(window), READ_ALL, WPARAM(0), LPARAM(0)).unwrap();
            let deadline = Instant::now() + APP_WAIT;
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                match events.recv_timeout(left) {
                    Ok(Some(raw)) => SEEN.with_borrow_mut(|seen| seen.raw_event(&raw.0)),
                    Ok(None) => break,
                    Err(RecvTimeoutError::Timeout) => panic!("the raw input thread hangs"),
                    Err(RecvTimeoutError::Disconnected) => unreachable!(),
                }
            }
        }

        // A camera that keeps the cursor in place, as first-person games do.
        let before = SEEN.with_borrow(|s| s.cursor);
        let clip = RECT {
            left: 10,
            top: 10,
            right: 20,
            bottom: 20,
        };
        ClipCursor(Some(&clip)).unwrap();
        SetCursorPos(500, 5).unwrap();
        let mut p = POINT::default();
        GetCursorPos(&mut p).unwrap();
        assert_eq!((p.x, p.y), (19, 10));
        ClipCursor(None).unwrap();
        SetCursorPos(before.0, before.1).unwrap();

        println!(
            "\nseen {}",
            SEEN.with_borrow(|s| serde_json::to_string(s).unwrap())
        );
    }
}

struct App {
    process: Child,
    out: BufReader<ChildStdout>,
    /// What [`App::wait_for`] read.
    read: String,
    window: isize,
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl App {
    fn start(reads: &str) -> Self {
        let mut process = Command::new(std::env::current_exe().unwrap())
            .args(["app_input::tests::app_process", "--exact", "--nocapture"])
            .env(APP, reads)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = BufReader::new(process.stdout.take().unwrap());
        // Closed by `drop` from here on.
        let mut app = Self {
            process,
            out,
            read: String::new(),
            window: 0,
        };
        let mut all = String::new();
        while app.window == 0 {
            let mut line = String::new();
            let read = app.out.read_line(&mut line).unwrap();
            assert_ne!(read, 0, "no window:\n{all}");
            if let Some(window) = line.trim().strip_prefix("window ") {
                app.window = window.parse().unwrap();
            }
            all.push_str(&line);
        }
        app
    }

    fn input(&self) -> AppInput {
        AppInput::of_window(self.window).expect("the app has no input of its own")
    }

    /// Reads what the app prints until `line`, or until the app ends.
    fn wait_for(&mut self, line: &str) {
        let mut next = String::new();
        while self.out.read_line(&mut next).unwrap() != 0 {
            self.read.push_str(&next);
            if next.trim() == line {
                return;
            }
            next.clear();
        }
    }

    fn close(mut self) -> Seen {
        let window = HWND(self.window as *mut _);
        // It ends by itself after a while.
        let _ = unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        let mut rest = std::mem::take(&mut self.read);
        self.out.read_to_string(&mut rest).unwrap();
        let seen = rest
            .lines()
            .find_map(|l| l.strip_prefix("seen "))
            .unwrap_or_else(|| panic!("the app failed:\n{rest}"));
        serde_json::from_str(seen).unwrap()
    }
}

#[test]
fn two_apps_get_different_input_at_the_same_time() {
    let (a, b) = (App::start(BY_MESSAGE), App::start(BY_THREAD));
    assert!(has_own_input(a.process.id()));
    assert!(report(std::process::id()).is_none());
    let unused = report(a.process.id()).unwrap();
    assert!(
        unused.read_through.is_empty() && unused.warning.is_none(),
        "{unused:?}"
    );
    assert!(!has_own_input(std::process::id()), "this one was not asked");

    let together = Barrier::new(2);
    let drive = |app: &App, key: &str, text: &str, at: (i32, i32), by: (i32, i32)| {
        let input = app.input();
        together.wait();
        input.key_sequence(&[key.into()], 400, 0).unwrap();
        input.text(text, 0, 0).unwrap();
        input.key_sequence(&["Shift+A".into()], 60, 0).unwrap();
        input.move_by(by.0, by.1, 5, 50).unwrap();
        input.click(at, MouseButton::Left, true, 30).unwrap();
        input.scroll(by.0.signum(), false).unwrap();
    };
    thread::scope(|s| {
        s.spawn(|| drive(&a, "Left", "uno ñ", (300, 310), (70, -30)));
        s.spawn(|| drive(&b, "Right", "dos €", (420, 350), (-15, 45)));
    });
    // Each app reads when its loop gets to it.
    let every_way = ["messages", "key_state", "cursor", "raw_input"];
    for app in [&a, &b] {
        let used = || report(app.process.id()).unwrap();
        wait_until(|| used().read_through == every_way);
        let used = used();
        assert_eq!(used.read_through, every_way);
        assert_eq!(used.warning, None);
    }
    let (a, b) = (a.close(), b.close());

    let check = |seen: &Seen, vk: u16, text: &str, at: (i32, i32), by: (i32, i32)| {
        assert_eq!(seen.key_messages, [vk, VK_SHIFT.0, 0x41], "{seen:#?}");
        assert_eq!(seen.shifted_keys, [VK_SHIFT.0, 0x41], "{seen:#?}");
        assert_eq!(seen.text, format!("{text}A"), "{seen:#?}");
        let polled: Vec<u16> = seen.polled.keys().copied().collect();
        assert_eq!(polled, [vk], "{seen:#?}");
        assert_eq!(seen.cursor, at, "{seen:#?}");
        assert_eq!((seen.clicks.len(), seen.double_clicks), (1, 1), "{seen:#?}");
        assert_eq!(seen.raw, by, "{seen:#?}");
        assert_eq!(
            seen.raw_buttons.len(),
            5,
            "two clicks and the wheel: {seen:#?}"
        );
        assert_eq!(seen.raw_keys, seen.key_messages, "{seen:#?}");
        assert_eq!(seen.wheel, by.0.signum() * 120, "{seen:#?}");
        assert!(seen.foreground && seen.focus, "{seen:#?}");
    };
    check(&a, VK_LEFT.0, "uno ñ", (300, 310), (70, -30));
    check(&b, VK_RIGHT.0, "dos €", (420, 350), (-15, 45));
    // Both windows are at the same place.
    assert_eq!(b.clicks[0].0 - a.clicks[0].0, 120);
    assert_eq!(b.clicks[0].1 - a.clicks[0].1, 40);

    // Both keys were down at once: each app saw its key down at some time
    // when the other one also did. Each was held 400 ms, but an app sees it
    // for less when its loop stops for a while, as under load.
    let (left, right) = (a.polled[&VK_LEFT.0], b.polled[&VK_RIGHT.0]);
    let both = left.1.min(right.1).saturating_sub(left.0.max(right.0));
    assert!(
        both > 0,
        "{left:?} and {right:?} overlap {both} ms; longest turns {} and {} ms",
        a.longest_turn,
        b.longest_turn
    );
}

/// Waits until `done`, at most [`APP_WAIT`].
fn wait_until(done: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + APP_WAIT;
    while !done() {
        if Instant::now() > deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(5));
    }
    true
}

#[test]
fn warns_when_the_input_may_not_reach_the_app() {
    let plain = ["game.exe".to_string(), "USER32.dll".into()];
    let game_input = ["game.exe".to_string(), "GameInput.dll".into()];
    assert_eq!(warning(false, 0, &game_input), None, "nothing sent yet");
    assert!(warning(true, 0, &plain).unwrap().contains("not read any"));
    assert_eq!(warning(true, TAKEN_MESSAGES, &plain), None);
    let only_messages = TAKEN_MESSAGES | TAKEN_CURSOR;
    assert!(
        warning(true, only_messages, &game_input)
            .unwrap()
            .contains("GameInput")
    );
    // It loads it for something else, such as gamepads.
    for plays in [TAKEN_RAW, TAKEN_KEY_STATE] {
        assert_eq!(warning(true, only_messages | plays, &game_input), None);
    }
}

#[test]
fn an_app_keeps_the_focus_it_believes_to_have() {
    let app = App::start(BY_MESSAGE);
    let input = app.input();
    input.key_sequence(&["A".into()], 0, 0).unwrap();
    // What Windows sends when another app comes to the front.
    let window = HWND(app.window as *mut _);
    for message in [WM_ACTIVATE, WM_ACTIVATEAPP, WM_KILLFOCUS] {
        unsafe { SendMessageW(window, message, Some(WPARAM(0)), Some(LPARAM(0))) };
    }
    input.key_sequence(&["B".into()], 0, 0).unwrap();
    thread::sleep(Duration::from_millis(50));
    let seen = app.close();
    assert_eq!(seen.key_messages, [0x41, 0x42]);
    let once = [(WM_ACTIVATEAPP, 1), (WM_ACTIVATE, 1), (WM_SETFOCUS, 0)];
    assert_eq!(
        seen.focus_messages, once,
        "told once that it is in front, never that it is not"
    );
    assert!(seen.foreground && seen.focus);
}

#[test]
fn a_key_that_closes_the_window_worked() {
    let app = App::start(BY_MESSAGE);
    let input = app.input();
    let escape = crate::input::parse_key_combo("Escape").unwrap();
    input.keys_down(&escape).unwrap();
    let deadline = Instant::now() + APP_LIFETIME;
    while unsafe { IsWindow(Some(HWND(app.window as *mut _))) }.as_bool() {
        assert!(Instant::now() < deadline, "the key did not close it");
        thread::sleep(Duration::from_millis(5));
    }
    input.keys_up(&escape).unwrap();
    let after = input.key_sequence(&["A".into()], 0, 0).unwrap_err();
    assert!(format!("{after:#}").contains("closed"), "{after:#}");
}

#[test]
fn direct_input_reads_the_apps_own_keyboard_and_mouse() {
    let (mut a, mut b) = (App::start(BY_DIRECT_INPUT), App::start(BY_DIRECT_INPUT));
    let sent = [(&a, "W", (40, -8)), (&b, "Left", (-9, 25))];
    let ready = thread::scope(|s| {
        sent.map(|(app, key, by)| {
            s.spawn(move || {
                let input = app.input();
                // It takes the devices once it believes it is in front. Until
                // then DirectInput ignores them, as it would the session's.
                let shm = input.shm();
                let taken = |d: &RawDevice| d.flags.load(Ordering::Acquire) & RAW_REGISTERED != 0;
                if !wait_until(|| taken(&shm.raw_keyboard) && taken(&shm.raw_mouse)) {
                    return false;
                }
                input.key_sequence(&[key.into()], 150, 0).unwrap();
                input.move_by(by.0, by.1, 4, 40).unwrap();
                true
            })
        })
        .map(|sending| sending.join().unwrap())
    });
    // DIK_W and DIK_LEFT.
    let (keys_a, keys_b) = (BTreeSet::from([0x11]), BTreeSet::from([0xCB]));
    let expected = |keys, by| format!("direct {}", serde_json::to_string(&(keys, by)).unwrap());
    if ready == [true, true] {
        a.wait_for(&expected(&keys_a, (40, -8)));
        b.wait_for(&expected(&keys_b, (-9, 25)));
    }
    let (a, b) = (a.close(), b.close());
    let why = |seen: &Seen| {
        format!(
            "ready {ready:?}, moves {:?}, errors {:?}, longest turn {} ms",
            seen.direct_moves, seen.direct_errors, seen.longest_turn
        )
    };
    assert_eq!(a.direct_keys, keys_a, "{}", why(&a));
    assert_eq!(b.direct_keys, keys_b, "{}", why(&b));
    assert_eq!(a.direct_mouse, (40, -8), "{}", why(&a));
    assert_eq!(b.direct_mouse, (-9, 25), "{}", why(&b));
}

#[test]
fn a_live_view_holds_keys_and_buttons_and_learns_about_the_cursor() {
    use crate::live_input::{let_go, run};
    use crate::protocol::LiveEvent as E;
    use crate::provenance::Area;

    const VIEW: u64 = 9_000_001;
    let (a, b) = (App::start(BY_MESSAGE), App::start(BY_CAMERA));
    let key = |down| E::Key {
        scancode: 0x4B,
        extended: true,
        down,
    };
    let button = |down, double| E::Button {
        button: MouseButton::Left,
        down,
        double,
    };
    let send = |app: &App, events: &[E]| run(app.window, Area::Client, events, 400, VIEW).unwrap();

    let press = [E::Move { x: 30, y: 40 }, button(true, false), key(true)];
    let reply = send(&a, &press);
    assert_eq!((reply.sent, reply.held), (3, 2));
    assert!(reply.own_input && !reply.cursor_hidden && !reply.cursor_confined);
    // Longer than the lease, which every request renews, also as seen by an
    // app that gets little time to look.
    for _ in 0..10 {
        thread::sleep(Duration::from_millis(100));
        assert_eq!(send(&a, &[]).held, 2);
    }
    let wheel = E::Wheel {
        units: 30,
        horizontal: false,
    };
    let up = [key(false), button(false, false), button(true, true), wheel];
    assert_eq!(send(&a, &up).held, 1);
    // The client hangs: the agent lets the button go.
    thread::sleep(Duration::from_millis(600));
    assert_eq!(send(&a, &[]).held, 0);

    let reply = send(&b, &[key(true), E::MoveBy { dx: 25, dy: -4 }]);
    assert!(reply.cursor_hidden && reply.cursor_confined, "{reply:?}");
    // As when the window closes while a key is down.
    let_go(&[key(false), E::MoveBy { dx: 1, dy: 1 }], VIEW);
    assert_eq!(crate::keys::held_by(VIEW), 0);
    thread::sleep(Duration::from_millis(50));

    let (a, b) = (a.close(), b.close());
    assert_eq!(a.clicks, [(30, 40)]);
    assert_eq!((a.double_clicks, a.wheel), (1, 30));
    let (from, to) = a.polled[&VK_LEFT.0];
    assert!(to - from >= 500, "held {} ms", to - from);
    // Down, up, double click, wheel and the release by the agent.
    assert_eq!(a.raw_buttons, [1, 2, 1, 0x400, 2]);
    assert_eq!((b.raw, b.raw_keys.len()), ((25, -4), 1));
    assert_eq!(b.clicks, []);
}

#[test]
fn x_buttons_work_for_clicks_double_clicks_both_held_and_releases() {
    use crate::live_input::run;
    use crate::protocol::LiveEvent as E;
    use crate::provenance::Area;

    const MK_X1: u16 = 0x0020;
    const MK_X2: u16 = 0x0040;
    const RI_X1_DOWN: u16 = 0x0040;
    const RI_X1_UP: u16 = 0x0080;
    const RI_X2_DOWN: u16 = 0x0100;
    const RI_X2_UP: u16 = 0x0200;

    // 1. Click, double click, and drag with X1 and X2 (message + raw buffer).
    let (a, b) = (App::start(BY_MESSAGE), App::start(BY_THREAD));
    let ia = a.input();
    let ib = b.input();
    ia.click((200, 200), MouseButton::X1, true, 30).unwrap();
    ia.drag((200, 200), (240, 220), MouseButton::X2, 3, 30)
        .unwrap();
    ib.click((210, 210), MouseButton::X2, true, 30).unwrap();
    thread::sleep(Duration::from_millis(80));

    let (seen_a, seen_b) = (a.close(), b.close());
    assert_eq!(
        seen_a.x_messages,
        [
            (WM_XBUTTONDOWN, MK_X1, XBUTTON1),
            (WM_XBUTTONUP, 0, XBUTTON1),
            (WM_XBUTTONDBLCLK, MK_X1, XBUTTON1),
            (WM_XBUTTONUP, 0, XBUTTON1),
            (WM_XBUTTONDOWN, MK_X2, XBUTTON2),
            (WM_XBUTTONUP, 0, XBUTTON2),
        ]
    );
    assert!(
        !seen_a.x_move_flags.is_empty() && seen_a.x_move_flags.iter().all(|&f| f == MK_X2),
        "{:?}",
        seen_a.x_move_flags
    );
    assert_eq!(
        seen_a.raw_buttons,
        [
            RI_X1_DOWN, RI_X1_UP, RI_X1_DOWN, RI_X1_UP, RI_X2_DOWN, RI_X2_UP
        ]
    );
    assert_eq!(
        seen_b.x_messages,
        [
            (WM_XBUTTONDOWN, MK_X2, XBUTTON2),
            (WM_XBUTTONUP, 0, XBUTTON2),
            (WM_XBUTTONDBLCLK, MK_X2, XBUTTON2),
            (WM_XBUTTONUP, 0, XBUTTON2),
        ]
    );
    assert_eq!(
        seen_b.raw_buttons,
        [RI_X2_DOWN, RI_X2_UP, RI_X2_DOWN, RI_X2_UP]
    );

    // 2. Both X1 and X2 held at once via live_input: key state, MK_XBUTTON1|2,
    //    and automatic release when the lease expires.
    const CONN_LEASE: u64 = 9_000_002;
    let lease_app = App::start(BY_MESSAGE);
    let btn = |button, down, double| E::Button {
        button,
        down,
        double,
    };
    let reply = run(
        lease_app.window,
        Area::Client,
        &[
            E::Move { x: 40, y: 40 },
            btn(MouseButton::X1, true, false),
            btn(MouseButton::X2, true, false),
            E::Move { x: 50, y: 50 },
        ],
        250,
        CONN_LEASE,
    )
    .unwrap();
    assert_eq!(reply.held, 2);
    // Long enough for the 2 ms polling loop to observe both down together.
    thread::sleep(Duration::from_millis(80));
    // Wait past the 250 ms lease so the watchdog releases both buttons.
    thread::sleep(Duration::from_millis(450));
    assert_eq!(crate::keys::held_by(CONN_LEASE), 0);
    thread::sleep(Duration::from_millis(50));

    let seen_lease = lease_app.close();
    assert!(seen_lease.both_x_key_state, "GetKeyState saw both X1 & X2");
    assert!(
        seen_lease.both_x_keyboard_state,
        "GetKeyboardState saw both X1 & X2"
    );
    assert!(seen_lease.polled.contains_key(&VK_XBUTTON1.0));
    assert!(seen_lease.polled.contains_key(&VK_XBUTTON2.0));
    assert!(
        seen_lease.x_move_flags.contains(&(MK_X1 | MK_X2)),
        "{:?}",
        seen_lease.x_move_flags
    );
    // First two messages are X1 down then X2 down with both MK bits set.
    assert_eq!(
        seen_lease.x_messages[..2],
        [
            (WM_XBUTTONDOWN, MK_X1, XBUTTON1),
            (WM_XBUTTONDOWN, MK_X1 | MK_X2, XBUTTON2),
        ]
    );
    // Watchdog released both (HashMap order is unspecified, so check as sets).
    let ups: BTreeSet<u16> = seen_lease.x_messages[2..]
        .iter()
        .map(|&(msg, _, xb)| {
            assert_eq!(msg, WM_XBUTTONUP);
            xb
        })
        .collect();
    assert_eq!(ups, BTreeSet::from([XBUTTON1, XBUTTON2]));
    assert_eq!(seen_lease.x_messages.last().unwrap().1, 0);
    assert_eq!(seen_lease.raw_buttons[..2], [RI_X1_DOWN, RI_X2_DOWN]);
    let raw_ups: BTreeSet<u16> = seen_lease.raw_buttons[2..].iter().copied().collect();
    assert_eq!(raw_ups, BTreeSet::from([RI_X1_UP, RI_X2_UP]));

    // 3. Both X1 and X2 held at once, released when the connection closes.
    const CONN_CLOSE: u64 = 9_000_003;
    let close_app = App::start(BY_MESSAGE);
    let reply = run(
        close_app.window,
        Area::Client,
        &[
            E::Move { x: 40, y: 40 },
            btn(MouseButton::X1, true, false),
            btn(MouseButton::X2, true, false),
        ],
        5_000,
        CONN_CLOSE,
    )
    .unwrap();
    assert_eq!(reply.held, 2);
    thread::sleep(Duration::from_millis(60));
    assert_eq!(crate::keys::release_for_connection(CONN_CLOSE), 2);
    assert_eq!(crate::keys::held_by(CONN_CLOSE), 0);
    thread::sleep(Duration::from_millis(60));

    let seen_close = close_app.close();
    let ups: BTreeSet<u16> = seen_close.x_messages[2..]
        .iter()
        .map(|&(msg, _, xb)| {
            assert_eq!(msg, WM_XBUTTONUP);
            xb
        })
        .collect();
    assert_eq!(ups, BTreeSet::from([XBUTTON1, XBUTTON2]));
    assert_eq!(seen_close.x_messages.last().unwrap().1, 0);
    let raw_ups: BTreeSet<u16> = seen_close.raw_buttons[2..].iter().copied().collect();
    assert_eq!(raw_ups, BTreeSet::from([RI_X1_UP, RI_X2_UP]));
}

/// The whole way through the agent: pipe, lanes, batch and live input.
#[test]
fn a_person_takes_an_app_from_the_agent_in_the_middle_of_a_batch() {
    use crate::client::Connection;
    use crate::protocol::{AgentRequest as R, AgentResponse, LiveEvent as E};
    use crate::provenance::Area;
    use std::sync::Arc;

    let _front = crate::turns::FRONT.lock();

    const WAIT: Duration = Duration::from_secs(20);
    let (a, b) = (App::start(BY_MESSAGE), App::start(BY_MESSAGE));
    let (name, server) = crate::agent::serve_with_input("turns", 4);
    let open = || Connection::open(&name, Duration::from_secs(5)).unwrap();
    let (agent, other_agent, person, old_view) = (open(), open(), open(), open());

    let click = |app: &App| R::Click {
        x: 200,
        y: 200,
        button: MouseButton::Left,
        double: false,
        relative_to_process: None,
        relative_to_hwnd: Some(app.window),
        run_id: None,
        client_area: true,
        hold_ms: 30,
        frame_id: None,
    };
    let drag_and_click = |app: &App, duration_ms| R::Batch {
        steps: vec![
            R::Drag {
                x1: 10,
                y1: 10,
                x2: 150,
                y2: 150,
                button: MouseButton::Left,
                steps: 50,
                duration_ms,
                relative_to_process: None,
                relative_to_hwnd: Some(app.window),
                run_id: None,
                client_area: true,
                frame_id: None,
            },
            click(app),
        ],
        // A person who takes control ends it anyway.
        stop_on_error: false,
    };
    let live = |events, control_lease_ms| R::LiveInput {
        hwnd: a.window,
        run_id: None,
        area: Area::Client,
        events,
        lease_ms: 3_000,
        control_lease_ms,
    };
    let press = || {
        vec![
            E::Move { x: 30, y: 40 },
            E::Button {
                button: MouseButton::Right,
                down: true,
                double: false,
            },
        ]
    };
    let send = |conn: &Arc<Connection>, req: &R| match conn.send(req, WAIT).unwrap().resp {
        AgentResponse::Ok { data } => Ok(data),
        AgentResponse::Error { code, .. } => Err(code.unwrap_or_default()),
    };
    let in_control = || Err("person_in_control".to_string());

    thread::scope(|s| {
        // Far longer than the test, unless it is cancelled.
        let batch = s.spawn(|| send(&agent, &drag_and_click(&a, 15_000)));
        let elsewhere = s.spawn(|| send(&other_agent, &drag_and_click(&b, 900)));
        thread::sleep(Duration::from_millis(400));

        let started = Instant::now();
        // The mouse passes over the app on its way to the click. It neither
        // waits for the drag nor disturbs it.
        let hover = live(vec![E::Move { x: 20, y: 20 }], Some(10_000));
        let reply = send(&person, &hover).unwrap();
        assert_eq!(
            (&reply["sent"], &reply["controller"]),
            (&0.into(), &"agent".into())
        );
        // Only now is the batch surely running: sent earlier, under load the
        // click could reach the agent first, and run before it.
        let behind_it = s.spawn(|| send(&agent, &click(&a)));
        thread::sleep(Duration::from_millis(150));
        let reply = send(&person, &live(press(), Some(10_000))).unwrap();
        assert!(started.elapsed() < Duration::from_secs(5), "it waited");
        assert_eq!((&reply["sent"], &reply["held"]), (&2.into(), &1.into()));
        assert_eq!(reply["has_control"], true);

        let batch = batch.join().unwrap().unwrap();
        assert_eq!(batch["completed"], 0, "{batch}");
        assert_eq!(batch["failed_step"], 0);
        assert_eq!(batch["steps"].as_array().unwrap().len(), 1, "{batch}");
        assert_eq!(batch["steps"][0]["code"], "person_in_control");
        assert_eq!(behind_it.join().unwrap(), in_control());
        // Another app's batch never noticed.
        assert_eq!(elsewhere.join().unwrap().unwrap()["completed"], 2);
    });

    // Orders are refused and reads are not.
    assert_eq!(send(&agent, &click(&a)), in_control());
    assert_eq!(send(&agent, &drag_and_click(&a, 100)), in_control());
    let windows = R::Windows {
        only_visible: false,
    };
    let windows = send(&agent, &windows).unwrap();
    let controller = |app: &App| {
        let all = windows.as_array().unwrap();
        let window = all.iter().find(|w| w["hwnd"] == app.window).unwrap();
        window["controller"].clone()
    };
    assert_eq!(controller(&a), "person");
    assert!(controller(&b).is_null());

    // A view of an older vink shares apps, but not with another person. Its
    // cursor over the app is not an error.
    assert_eq!(send(&old_view, &live(press(), None)), in_control());
    let hover = live(vec![E::Move { x: 1, y: 1 }], None);
    let reply = send(&old_view, &hover).unwrap();
    assert_eq!(
        (&reply["sent"], &reply["controller"]),
        (&0.into(), &"person".into())
    );

    // The view is gone, with a button down.
    person.close();
    drop(person);
    let status = |wait_ms| R::Control {
        action: Default::default(),
        run_id: None,
        pid: Some(a.process.id()),
        process_name: None,
        title_contains: None,
        hwnd: None,
        wait_ms,
    };
    let state = send(&agent, &status(10_000)).unwrap();
    assert_eq!(state["free"], true, "{state}");
    assert_eq!(state["apps"][0]["controller"], "agent");
    send(&agent, &click(&a)).unwrap();
    // And now the older view shares it, without taking it.
    let reply = send(&old_view, &live(press(), None)).unwrap();
    assert_eq!(
        (&reply["sent"], &reply["controller"]),
        (&2.into(), &"agent".into())
    );
    send(&agent, &click(&a)).unwrap();

    for conn in [agent, other_agent, old_view] {
        conn.close();
    }
    server.join().unwrap();
    thread::sleep(Duration::from_millis(50));
    let (a, b) = (a.close(), b.close());
    // The agent's drag ends when the person takes over, whose button goes up
    // with the connection. Then one click, and the older view's button around
    // another one.
    assert_eq!(a.raw_buttons, [1, 2, 4, 8, 1, 2, 4, 1, 2, 8], "{a:#?}");
    assert_eq!(a.clicks, [(10, 10), (200, 200), (200, 200)]);
    assert_eq!(b.raw_buttons, [1, 2, 1, 2]);
}
