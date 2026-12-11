//! Two apps driven at the same time, each with its own keyboard and mouse.
//!
//! The apps are copies of this test program that run the shim's real hooks.
//! Their windows are never shown, so nothing appears on the desktop and the
//! session's keyboard and mouse are not used.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::Barrier;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::LRESULT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetFocus, GetKeyState, VK_LEFT, VK_RIGHT,
};
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT,
    RIDEV_INPUTSINK, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ClipCursor, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetCursorPos,
    GetForegroundWindow, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SetCursorPos,
    TranslateMessage, WINDOW_EX_STYLE, WM_CLOSE, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};
use windows::core::w;

use super::*;

const APP: &str = "VINK_TEST_INPUT_APP";
/// An app whose test died must not stay behind.
const APP_LIFETIME: Duration = Duration::from_secs(30);

/// What an app noticed, through every way of reading input.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Seen {
    key_messages: Vec<u16>,
    text: String,
    /// `GetKeyState` of Shift while a key press was handled.
    shifted_keys: Vec<u16>,
    clicks: Vec<(i32, i32)>,
    double_clicks: u32,
    wheel: i32,
    raw: (i32, i32),
    raw_buttons: Vec<u16>,
    /// When `GetAsyncKeyState` first and last said the key was down, in
    /// milliseconds since 1970.
    polled: BTreeMap<u16, (u64, u64)>,
    cursor: (i32, i32),
    foreground: bool,
    focus: bool,
    closed: bool,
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
            if got != u32::MAX && raw.header.dwType == RIM_TYPEMOUSE.0 {
                let mouse = unsafe { raw.data.mouse };
                if mouse.usFlags.0 & 1 == 0 {
                    seen.raw.0 += mouse.lLastX;
                    seen.raw.1 += mouse.lLastY;
                }
                let buttons = unsafe { mouse.Anonymous.Anonymous.usButtonFlags };
                if buttons != 0 {
                    seen.raw_buttons.push(buttons);
                }
            }
        }
        WM_CLOSE => seen.closed = true,
        _ => {}
    });
    if message == WM_CLOSE {
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

/// The app. Does nothing unless the test below started it.
#[test]
fn app_process() {
    if std::env::var_os(APP).is_none() {
        return;
    }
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
        let mouse = RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: 2,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        };
        RegisterRawInputDevices(&[mouse], size_of::<RAWINPUTDEVICE>() as u32).unwrap();
        println!("\nwindow {}", hwnd.0 as isize);

        let start = Instant::now();
        while !SEEN.with_borrow(|s| s.closed) && start.elapsed() < APP_LIFETIME {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            SEEN.with_borrow_mut(|seen| {
                for vk in [VK_LEFT.0, VK_RIGHT.0] {
                    if GetAsyncKeyState(vk.into()) < 0 {
                        let now = now_ms();
                        seen.polled.entry(vk).or_insert((now, now)).1 = now;
                    }
                }
                let mut p = POINT::default();
                GetCursorPos(&mut p).unwrap();
                seen.cursor = (p.x, p.y);
                seen.foreground = GetForegroundWindow() == hwnd;
                seen.focus = GetFocus() == hwnd;
            });
            thread::sleep(Duration::from_millis(2));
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
    window: isize,
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl App {
    fn start() -> Self {
        let mut process = Command::new(std::env::current_exe().unwrap())
            .args(["app_input::tests::app_process", "--exact", "--nocapture"])
            .env(APP, "1")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = BufReader::new(process.stdout.take().unwrap());
        // Closed by `drop` from here on.
        let mut app = Self {
            process,
            out,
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

    fn close(mut self) -> Seen {
        let window = HWND(self.window as *mut _);
        unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0)) }.unwrap();
        let mut rest = String::new();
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
    let (a, b) = (App::start(), App::start());
    assert!(has_own_input(a.process.id()));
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
    // Let them read the last message.
    thread::sleep(Duration::from_millis(100));
    let (a, b) = (a.close(), b.close());

    let check = |seen: &Seen, vk: u16, text: &str, at: (i32, i32), by: (i32, i32)| {
        assert_eq!(seen.key_messages, [vk, VK_SHIFT.0, 0x41], "{seen:#?}");
        assert_eq!(seen.shifted_keys, [VK_SHIFT.0, 0x41]);
        assert_eq!(seen.text, format!("{text}A"));
        assert_eq!(seen.polled.keys().copied().collect::<Vec<_>>(), [vk]);
        assert_eq!(seen.cursor, at);
        assert_eq!((seen.clicks.len(), seen.double_clicks), (1, 1));
        assert_eq!(seen.raw, by);
        assert_eq!(seen.raw_buttons.len(), 5, "two clicks and the wheel");
        assert_eq!(seen.wheel, by.0.signum() * 120);
        assert!(seen.foreground && seen.focus);
    };
    check(&a, VK_LEFT.0, "uno ñ", (300, 310), (70, -30));
    check(&b, VK_RIGHT.0, "dos €", (420, 350), (-15, 45));
    // Both windows are at the same place.
    assert_eq!(b.clicks[0].0 - a.clicks[0].0, 120);
    assert_eq!(b.clicks[0].1 - a.clicks[0].1, 40);

    // Both keys were down at once.
    let (left, right) = (a.polled[&VK_LEFT.0], b.polled[&VK_RIGHT.0]);
    let both = left.1.min(right.1).saturating_sub(left.0.max(right.0));
    assert!(both > 200, "{left:?} and {right:?} overlap {both} ms");
}
