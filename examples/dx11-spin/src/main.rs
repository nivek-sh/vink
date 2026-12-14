//! dx11-spin: a small Direct3D 11 app for benchmarking and testing vink.
//!
//! It renders continuously (flip-model swap chain, vsync) and everything on
//! screen is a function of the frame number or of input, so tests can check it:
//!
//! - the background hue cycles and a white square bounces (frame-driven);
//! - a row of 24 cells at the bottom shows the frame number in binary
//!   (white = 1, least significant bit on the left);
//! - the arrow keys move a green square (game-style keyboard input);
//! - a left click draws a red marker centred on the click, in client pixels;
//! - the title ends with what the app reads by polling, as many games do:
//!   the arrow keys that `GetAsyncKeyState` has seen down and how many frames
//!   they lasted, the cursor, and whether the app believes it is in front;
//!   then how many mouse moves it got and how often it lost the focus;
//! - last come the presses of the right, middle, X1 and X2 buttons and the
//!   wheel notches turned, vertical and horizontal, which `inputs` leaves out;
//! - the title shows the frame number, FPS, green square, last click and the
//!   number of inputs received; it is refreshed every 30 frames and on the
//!   first frame after each key press or click.
//!
//! Escape closes it. `--width` and `--height` set the client size (default 1280x720).
//!
//! Oracle test switches (for verifying crash forensics, hang detection,
//! performance metrics and `OutputDebugString` capture):
//! - `--crash-after-ms <N>` / `--crash-after-frames <N>`: trigger an access
//!   violation inside `crash_mod.dll` (or `--crash-dll <PATH>`).
//! - `--hang-after-ms <N>` (`--hang-duration-ms <M>`): stop pumping messages
//!   on the UI thread so `IsHungAppWindow` triggers.
//! - `--debug-log <TEXT>` (`--debug-every-frames <N>`): emit `OutputDebugStringW`
//!   at startup and every N frames (default 60).
//! - `--frame-delay-ms <N>`: add per-frame delay (via `crash_mod.dll` when
//!   available) to simulate a slow mod for FPS delta benchmarks.
//! - `--stop-present-after-ms <N>`: stop calling `Present()` while keeping the
//!   window responsive (tests "app stopped presenting" vs capture failure).
//!
//! To compare two copies (`vink shadow`):
//! - `--still`: nothing moves by itself, so the picture depends on input only.
//! - `--respond-after-ms <N>`: show what an input did that much later.
//! - `--differ-from-input <N>`: draw a blue block from the N-th input on, as a
//!   build with a bug would.
//!
//! To fail only sometimes (`vink repeat`):
//! - `--fail-on-starts <LIST>` (`--starts-file <PATH>`): crash or hang only in
//!   these starts, such as `2,5`. The file counts them, so keep it where no
//!   instance has its own.
//!
//! For the demo of two builds (`examples/demo`):
//! - `--mod <FILE>`: load a mod (`demo-mod`), from the app's folder unless the
//!   path is absolute. The app tells it each move of the green square, draws
//!   the edge of its map and ends the title with the mod's build number.
//!
//! `--form` opens a window with controls and text instead (see `form.rs`).

#![windows_subsystem = "windows"]

mod form;

use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::c_void;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDeviceAndSwapChain,
    ID3D11Device, ID3D11DeviceContext, ID3D11DeviceContext1, ID3D11RenderTargetView,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_MODE_DESC, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_SWAP_CHAIN_DESC, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGISwapChain,
};
use windows::Win32::System::Diagnostics::Debug::OutputDebugStringW;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RIGHT, VK_UP,
};
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT,
    RIDEV_INPUTSINK, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRect, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW,
    DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos, GetForegroundWindow,
    GetSystemMetrics, IDC_ARROW, LoadCursorW, MSG, PM_REMOVE, PeekMessageW, PostQuitMessage,
    RegisterClassW, SM_REMOTESESSION, SetWindowTextW, TranslateMessage, WHEEL_DELTA,
    WINDOW_EX_STYLE, WM_ACTIVATEAPP, WM_DESTROY, WM_INPUT, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN,
    WM_MBUTTONDOWN, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONDOWN,
    WM_XBUTTONDOWN, WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::core::{HSTRING, Interface, Result, s, w};

const SQUARE: i32 = 120;
const PLAYER: i32 = 60;
const STEP: i32 = 20;
const BITS: u32 = 24;
const CELL: i32 = 16;

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct XInputGamepad {
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    thumb_lx: i16,
    thumb_ly: i16,
    thumb_rx: i16,
    thumb_ry: i16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct XInputState {
    packet_number: u32,
    gamepad: XInputGamepad,
}

type FnXInputGetState = unsafe extern "system" fn(u32, *mut XInputState) -> u32;

fn load_xinput_get_state() -> Option<FnXInputGetState> {
    unsafe {
        let hmod = LoadLibraryW(w!("xinput1_4.dll"))
            .or_else(|_| LoadLibraryW(w!("xinput1_3.dll")))
            .or_else(|_| LoadLibraryW(w!("xinput9_1_0.dll")))
            .ok()?;
        let proc = GetProcAddress(hmod, s!("XInputGetState"))?;
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            FnXInputGetState,
        >(proc))
    }
}

#[derive(Default)]
struct Input {
    player: (i32, i32),
    click: Option<(i32, i32)>,
    /// Key presses and clicks received; the title is refreshed on the next frame after each.
    inputs: u32,
    held_keys: HashSet<u16>,
    last_vk: u16,
    raw_mouse: (i64, i64),
    /// `WM_MOUSEMOVE` received.
    moves: u32,
    /// Times the app was told that another one is in front.
    lost_focus: u32,
    /// Presses of the right, middle, X1 and X2 buttons.
    buttons: [u32; 4],
    /// Wheel turned, in Windows' units: vertical (away is positive) and
    /// horizontal (right is positive). A notch is `WHEEL_DELTA`.
    wheel: (i32, i32),
    dirty: bool,
}

thread_local! {
    static INPUT: RefCell<Input> = RefCell::new(Input {
        player: (200, 200),
        ..Default::default()
    });
}

fn arg(name: &str, default: i32) -> i32 {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn opt_u64(name: &str) -> Option<u64> {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .and_then(|v| {
            v.strip_prefix("0x")
                .or_else(|| v.strip_prefix("0X"))
                .map_or_else(|| v.parse().ok(), |hex| u64::from_str_radix(hex, 16).ok())
        })
}

fn opt_str(name: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn flag(name: &str) -> bool {
    std::env::args().any(|a| a == name)
}

fn debug_log(msg: &str) {
    let wide = HSTRING::from(msg);
    unsafe { OutputDebugStringW(&wide) };
}

struct ModDll {
    _module: HMODULE,
    crash_fn: Option<unsafe extern "C" fn(usize) -> u32>,
    work_fn: Option<extern "C" fn(u32)>,
}

impl ModDll {
    fn load(explicit_path: Option<&str>) -> Option<Self> {
        let path: PathBuf = match explicit_path {
            Some("self") => return None,
            Some(p) => PathBuf::from(p),
            None => std::env::current_exe()
                .ok()?
                .parent()?
                .join("crash_mod.dll"),
        };
        if !path.is_file() {
            return None;
        }
        let wide = HSTRING::from(path.as_os_str());
        let module = unsafe { LoadLibraryW(&wide) }.ok()?;
        let crash_fn = unsafe { GetProcAddress(module, s!("trigger_access_violation")) }
            .map(|p| unsafe { std::mem::transmute(p) });
        let work_fn = unsafe { GetProcAddress(module, s!("mod_frame_work")) }
            .map(|p| unsafe { std::mem::transmute(p) });
        Some(Self {
            _module: module,
            crash_fn,
            work_fn,
        })
    }

    fn crash(&self, addr: usize) -> ! {
        if let Some(f) = self.crash_fn {
            let _ = unsafe { f(addr) };
        }
        // Fallback: dereference in dx11-spin itself.
        unsafe {
            std::ptr::write_volatile(addr as *mut u32, 0xDEAD_BEEF);
        }
        std::process::abort()
    }

    fn frame_work(&self, delay_ms: u32) {
        if let Some(f) = self.work_fn {
            f(delay_ms);
        } else if delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(u64::from(delay_ms)));
        }
    }
}

/// A mod loaded with `--mod` (see `demo-mod`).
struct GameMod {
    _module: HMODULE,
    player_moved: extern "C" fn(i32, i32) -> u32,
    build: Option<u32>,
    map_width: Option<i32>,
}

impl GameMod {
    /// `None` when the file is missing or is not such a mod.
    fn load(file: &str) -> Option<Self> {
        let mut path = PathBuf::from(file);
        if path.is_relative() {
            path = std::env::current_exe().ok()?.parent()?.join(path);
        }
        if !path.is_file() {
            return None;
        }
        let wide = HSTRING::from(path.as_os_str());
        let module = unsafe { LoadLibraryW(&wide) }.ok()?;
        let export = |name| unsafe { GetProcAddress(module, name) };
        let player_moved = export(s!("mod_player_moved"))?;
        let build = export(s!("mod_build"));
        let map_width = export(s!("mod_map_width"));
        // SAFETY: the signatures are those that `demo-mod` exports.
        unsafe {
            Some(Self {
                _module: module,
                player_moved: std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    extern "C" fn(i32, i32) -> u32,
                >(player_moved),
                build: build.map(|f| {
                    std::mem::transmute::<
                        unsafe extern "system" fn() -> isize,
                        extern "C" fn() -> u32,
                    >(f)()
                }),
                map_width: map_width.map(|f| {
                    std::mem::transmute::<
                        unsafe extern "system" fn() -> isize,
                        extern "C" fn() -> i32,
                    >(f)()
                }),
            })
        }
    }
}

#[inline(never)]
fn crash_self(addr: usize) -> ! {
    unsafe {
        std::ptr::write_volatile(addr as *mut u32, 0xDEAD_BEEF);
    }
    std::process::abort()
}

/// Position on a back-and-forth path of length `span`.
fn bounce(t: u64, span: i32) -> i32 {
    if span <= 0 {
        return 0;
    }
    let period = 2 * span as u64;
    let p = (t % period) as i32;
    if p < span { p } else { 2 * span - p }
}

fn hue(frame: u64) -> [f32; 4] {
    let h = (frame % 600) as f32 / 600.0 * 6.0;
    let x = 1.0 - ((h % 2.0) - 1.0).abs();
    let (r, g, b) = match h as u32 {
        0 => (1.0, x, 0.0),
        1 => (x, 1.0, 0.0),
        2 => (0.0, 1.0, x),
        3 => (0.0, x, 1.0),
        4 => (x, 0.0, 1.0),
        _ => (1.0, 0.0, x),
    };
    // Dim it so the white, green and red marks stand out.
    [r * 0.35, g * 0.35, b * 0.35, 1.0]
}

fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                if vk == VK_ESCAPE.0 {
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }
                INPUT.with_borrow_mut(|i| {
                    let (x, y) = &mut i.player;
                    match vk {
                        v if v == VK_LEFT.0 => *x -= STEP,
                        v if v == VK_RIGHT.0 => *x += STEP,
                        v if v == VK_UP.0 => *y -= STEP,
                        v if v == VK_DOWN.0 => *y += STEP,
                        _ => {}
                    }
                    i.held_keys.insert(vk);
                    i.last_vk = vk;
                    i.inputs += 1;
                    i.dirty = true;
                });
                LRESULT(0)
            }
            WM_KEYUP => {
                let vk = wparam.0 as u16;
                INPUT.with_borrow_mut(|i| {
                    i.held_keys.remove(&vk);
                    i.dirty = true;
                });
                LRESULT(0)
            }
            WM_INPUT => {
                let mut size = 0u32;
                let hdr_size = std::mem::size_of::<RAWINPUTHEADER>() as u32;
                let hraw = HRAWINPUT(lparam.0 as *mut c_void);
                let _ = GetRawInputData(hraw, RID_INPUT, None, &mut size, hdr_size);
                if size as usize >= std::mem::size_of::<RAWINPUTHEADER>() && size as usize <= 256 {
                    let mut buf = [0u8; 256];
                    let got = GetRawInputData(
                        hraw,
                        RID_INPUT,
                        Some(buf.as_mut_ptr().cast()),
                        &mut size,
                        hdr_size,
                    );
                    if got != u32::MAX {
                        let raw = &*(buf.as_ptr() as *const RAWINPUT);
                        if raw.header.dwType == RIM_TYPEMOUSE.0 {
                            let mouse = raw.data.mouse;
                            // MOUSE_MOVE_ABSOLUTE = 0x01; only accumulate genuine relative deltas.
                            if (mouse.usFlags.0 & 0x01) == 0
                                && (mouse.lLastX != 0 || mouse.lLastY != 0)
                            {
                                INPUT.with_borrow_mut(|i| {
                                    i.raw_mouse.0 += i64::from(mouse.lLastX);
                                    i.raw_mouse.1 += i64::from(mouse.lLastY);
                                    i.dirty = true;
                                });
                            }
                        }
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_LBUTTONDOWN => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                INPUT.with_borrow_mut(|i| {
                    i.click = Some((x, y));
                    i.inputs += 1;
                    i.dirty = true;
                });
                LRESULT(0)
            }
            WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
                let button = match msg {
                    WM_RBUTTONDOWN => 0,
                    WM_MBUTTONDOWN => 1,
                    _ if (wparam.0 >> 16) & 0xFFFF == 1 => 2,
                    _ => 3,
                };
                INPUT.with_borrow_mut(|i| {
                    i.buttons[button] += 1;
                    i.dirty = true;
                });
                // Windows wants TRUE back for the side buttons.
                LRESULT(isize::from(msg == WM_XBUTTONDOWN))
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
                INPUT.with_borrow_mut(|i| {
                    let turned = if msg == WM_MOUSEWHEEL {
                        &mut i.wheel.0
                    } else {
                        &mut i.wheel.1
                    };
                    *turned += delta;
                    i.dirty = true;
                });
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                INPUT.with_borrow_mut(|i| i.moves += 1);
                LRESULT(0)
            }
            WM_ACTIVATEAPP if wparam.0 == 0 => {
                INPUT.with_borrow_mut(|i| i.lost_focus += 1);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

struct Gpu {
    swap: IDXGISwapChain,
    device: ID3D11Device,
    ctx: ID3D11DeviceContext1,
    rtv: Option<ID3D11RenderTargetView>,
    size: (u32, u32),
}

impl Gpu {
    fn new(hwnd: HWND) -> Result<Self> {
        let desc = DXGI_SWAP_CHAIN_DESC {
            BufferDesc: DXGI_MODE_DESC {
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                ..Default::default()
            },
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            OutputWindow: hwnd,
            Windowed: true.into(),
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            Flags: 0,
        };
        let mut swap = None;
        let mut device = None;
        let mut ctx: Option<ID3D11DeviceContext> = None;
        unsafe {
            D3D11CreateDeviceAndSwapChain(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&desc),
                Some(&mut swap),
                Some(&mut device),
                None,
                Some(&mut ctx),
            )?;
        }
        Ok(Self {
            swap: swap.unwrap(),
            device: device.unwrap(),
            ctx: ctx.unwrap().cast()?,
            rtv: None,
            size: (0, 0),
        })
    }

    /// Recreates the render target when the client size changed.
    fn target(&mut self, size: (u32, u32)) -> Result<ID3D11RenderTargetView> {
        if self.size != size || self.rtv.is_none() {
            self.rtv = None;
            unsafe {
                self.ctx.ClearState();
                self.swap.ResizeBuffers(
                    0,
                    size.0,
                    size.1,
                    DXGI_FORMAT_UNKNOWN,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )?;
                let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
                let mut rtv = None;
                self.device
                    .CreateRenderTargetView(&back, None, Some(&mut rtv))?;
                self.rtv = rtv;
            }
            self.size = size;
        }
        Ok(self.rtv.clone().unwrap())
    }
}

/// Whether this start is one of `--fail-on-starts`. Without it, all are.
fn fails_this_time() -> bool {
    let Some(list) = opt_str("--fail-on-starts") else {
        return true;
    };
    let file = opt_str("--starts-file").unwrap_or_else(|| "dx11-spin-starts.txt".into());
    let before = std::fs::read_to_string(&file).unwrap_or_default();
    let start = before.trim().parse::<u32>().unwrap_or(0) + 1;
    let _ = std::fs::write(&file, start.to_string());
    list.split(',').any(|n| n.trim().parse() == Ok(start))
}

fn main() -> Result<()> {
    if flag("--form") {
        return form::run();
    }
    let (w, h) = (arg("--width", 1280), arg("--height", 720));
    let fails = fails_this_time();
    let crash_after_ms = opt_u64("--crash-after-ms").filter(|_| fails);
    let crash_after_frames = opt_u64("--crash-after-frames").filter(|_| fails);
    let crash_dll = opt_str("--crash-dll");
    let crash_addr = opt_u64("--crash-addr").unwrap_or(0) as usize;
    let hang_after_ms = opt_u64("--hang-after-ms").filter(|_| fails);
    let hang_duration_ms = opt_u64("--hang-duration-ms").unwrap_or(60_000);
    let debug_tag = opt_str("--debug-log");
    let debug_every_frames = opt_u64("--debug-every-frames").unwrap_or(60).max(1);
    let frame_delay_ms = opt_u64("--frame-delay-ms").unwrap_or(0) as u32;
    let stop_present_after_ms = opt_u64("--stop-present-after-ms");
    let still = flag("--still");
    let respond_after = Duration::from_millis(opt_u64("--respond-after-ms").unwrap_or(0));
    let differ_from_input = opt_u64("--differ-from-input");

    let mod_dll = if crash_after_ms.is_some()
        || crash_after_frames.is_some()
        || crash_dll.is_some()
        || frame_delay_ms > 0
    {
        ModDll::load(crash_dll.as_deref())
    } else {
        None
    };

    if let Some(tag) = &debug_tag {
        debug_log(&format!("dx11-spin: {tag} started"));
    }

    let mod_file = opt_str("--mod");
    let game_mod = mod_file.as_deref().and_then(GameMod::load);
    // Ends the title when there is `--mod`, so that the plain app's stays as it was.
    let mod_title = match (&mod_file, &game_mod) {
        (None, _) => String::new(),
        (Some(file), None) => {
            debug_log(&format!("dx11-spin: no mod in {file}"));
            " | mod missing".into()
        }
        (Some(file), Some(m)) => {
            let build = m.build.map_or("?".into(), |b| b.to_string());
            debug_log(&format!("dx11-spin: mod {file} build {build} loaded"));
            format!(" | mod build {build}")
        }
    };

    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = w!("VinkDx11Spin");
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let mut rc = rect(0, 0, w, h);
        AdjustWindowRect(&mut rc, WS_OVERLAPPEDWINDOW, false)?;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            w!("vink dx11-spin"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            rc.right - rc.left,
            rc.bottom - rc.top,
            None,
            None,
            Some(instance.into()),
            None,
        )?;

        let mut gpu = Gpu::new(hwnd)?;
        let rid = RAWINPUTDEVICE {
            usUsagePage: 0x01, // HID_USAGE_PAGE_GENERIC
            usUsage: 0x02,     // HID_USAGE_GENERIC_MOUSE
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        };
        let _ = RegisterRawInputDevices(&[rid], std::mem::size_of::<RAWINPUTDEVICE>() as u32);
        let xinput_get_state = load_xinput_get_state();
        let mut pad_connected = false;
        let mut pad_cur = XInputGamepad::default();
        let mut pad_last_active = XInputGamepad::default();
        let mut pad_hits = 0u32;
        let mut pad_last_pkt = 0u32;

        let start = Instant::now();
        let mut frame: u64 = 0;
        let mut fps_mark = (Instant::now(), 0u64, 0.0f64);
        let mut msg = MSG::default();
        let mut hung_once = false;
        // Frames each arrow key was seen down: left, right, up, down.
        let mut polled = [0u32; 4];
        // What input did, as it is drawn: player, click and inputs.
        let mut shown = INPUT.with_borrow(|i| (i.player, i.click, i.inputs));
        let mut changed_at: Option<Instant> = None;
        // Where the mod last saw the green square. It is told from this loop,
        // not from the window procedure, so that a crash in it is not lost.
        let mut mod_saw = INPUT.with_borrow(|i| i.player);

        loop {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    return Ok(());
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            for (count, vk) in polled.iter_mut().zip([VK_LEFT, VK_RIGHT, VK_UP, VK_DOWN]) {
                *count += u32::from(GetAsyncKeyState(vk.0.into()) < 0);
            }

            let mut pad_dirty = false;
            if let Some(get_state) = xinput_get_state {
                let mut st = XInputState::default();
                let rc = get_state(0, &mut st);
                let conn = rc == 0;
                if conn != pad_connected {
                    pad_connected = conn;
                    pad_dirty = true;
                }
                if conn {
                    if st.packet_number != pad_last_pkt || st.gamepad != pad_cur {
                        pad_last_pkt = st.packet_number;
                        pad_cur = st.gamepad;
                        pad_dirty = true;
                        let active = pad_cur.buttons != 0
                            || pad_cur.left_trigger != 0
                            || pad_cur.right_trigger != 0
                            || pad_cur.thumb_lx.abs() > 4000
                            || pad_cur.thumb_ly.abs() > 4000
                            || pad_cur.thumb_rx.abs() > 4000
                            || pad_cur.thumb_ry.abs() > 4000;
                        if active {
                            pad_last_active = pad_cur;
                            pad_hits += 1;
                            INPUT.with_borrow_mut(|i| {
                                i.inputs += 1;
                                if pad_cur.thumb_lx > 8000 || (pad_cur.buttons & 0x0008) != 0 {
                                    i.player.0 += STEP;
                                }
                                if pad_cur.thumb_lx < -8000 || (pad_cur.buttons & 0x0004) != 0 {
                                    i.player.0 -= STEP;
                                }
                                if pad_cur.thumb_ly > 8000 || (pad_cur.buttons & 0x0001) != 0 {
                                    i.player.1 -= STEP;
                                }
                                if pad_cur.thumb_ly < -8000 || (pad_cur.buttons & 0x0002) != 0 {
                                    i.player.1 += STEP;
                                }
                            });
                        }
                    }
                } else {
                    pad_cur = XInputGamepad::default();
                }
            }

            let elapsed_ms = start.elapsed().as_millis() as u64;
            if let Some(ms) = hang_after_ms
                && !hung_once
                && elapsed_ms >= ms
            {
                hung_once = true;
                if let Some(tag) = &debug_tag {
                    debug_log(&format!("dx11-spin: {tag} hanging UI thread"));
                }
                if hang_duration_ms == 0 {
                    loop {
                        std::thread::sleep(Duration::from_secs(60));
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(hang_duration_ms));
                }
            }

            let should_crash = crash_after_ms.is_some_and(|ms| elapsed_ms >= ms)
                || crash_after_frames.is_some_and(|f| frame >= f);
            if should_crash {
                if let Some(tag) = &debug_tag {
                    debug_log(&format!(
                        "dx11-spin: {tag} triggering crash at frame={frame}"
                    ));
                }
                if let Some(m) = &mod_dll {
                    m.crash(crash_addr);
                } else {
                    crash_self(crash_addr);
                }
            }

            if let Some(ms) = stop_present_after_ms
                && elapsed_ms >= ms
            {
                // Keep pumping messages so the window stays responsive, but stop presenting.
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }

            if frame_delay_ms > 0 {
                if let Some(m) = &mod_dll {
                    m.frame_work(frame_delay_ms);
                } else {
                    std::thread::sleep(Duration::from_millis(u64::from(frame_delay_ms)));
                }
            }

            let mut client = RECT::default();
            GetClientRect(hwnd, &mut client)?;
            let (cw, ch) = (client.right.max(1), client.bottom.max(1));
            let rtv = gpu.target((cw as u32, ch as u32))?;

            let drawn = if still { 0 } else { frame };
            gpu.ctx.ClearRenderTargetView(&rtv, &hue(drawn));
            let square = rect(
                bounce(drawn * 6, cw - SQUARE),
                bounce(drawn * 4, ch - SQUARE - CELL * 2),
                SQUARE,
                SQUARE,
            );
            gpu.ctx
                .ClearView(&rtv, &[1.0, 1.0, 1.0, 1.0], Some(&[square]));

            let (player, click, inputs, held_count, last_vk, raw_mouse, dirty) = INPUT
                .with_borrow_mut(|i| {
                    (
                        i.player,
                        i.click,
                        i.inputs,
                        i.held_keys.len(),
                        i.last_vk,
                        i.raw_mouse,
                        std::mem::take(&mut i.dirty),
                    )
                });
            if let Some(m) = &game_mod
                && player != mod_saw
            {
                mod_saw = player;
                (m.player_moved)(player.0, player.1);
            }
            if let Some(edge) = game_mod.as_ref().and_then(|m| m.map_width) {
                gpu.ctx.ClearView(
                    &rtv,
                    &[0.85, 0.85, 0.85, 1.0],
                    Some(&[rect(edge, 0, 2, (ch - CELL - 8).max(0))]),
                );
            }
            let now = (player, click, inputs);
            if shown == now {
                changed_at = None;
            } else if changed_at.get_or_insert_with(Instant::now).elapsed() >= respond_after {
                (shown, changed_at) = (now, None);
            }
            let (player_shown, click_shown, inputs_shown) = shown;
            gpu.ctx.ClearView(
                &rtv,
                &[0.1, 0.9, 0.2, 1.0],
                Some(&[rect(player_shown.0, player_shown.1, PLAYER, PLAYER)]),
            );
            if differ_from_input.is_some_and(|n| u64::from(inputs_shown) >= n) {
                gpu.ctx.ClearView(
                    &rtv,
                    &[0.1, 0.2, 0.95, 1.0],
                    Some(&[rect(cw / 2, 0, cw / 4, ch / 4)]),
                );
            }
            if pad_cur.buttons != 0 || pad_cur.right_trigger > 0 {
                gpu.ctx.ClearView(
                    &rtv,
                    &[0.95, 0.85, 0.1, 1.0],
                    Some(&[rect(16, 16, 160, 24)]),
                );
            }
            if let Some((x, y)) = click_shown {
                gpu.ctx.ClearView(
                    &rtv,
                    &[0.95, 0.1, 0.1, 1.0],
                    Some(&[rect(x - 10, y - 1, 21, 3), rect(x - 1, y - 10, 3, 21)]),
                );
            }

            let (mut ones, mut zeros) = (Vec::new(), Vec::new());
            for b in 0..BITS {
                let cell = rect(4 + b as i32 * (CELL + 2), ch - CELL - 4, CELL, CELL);
                if drawn >> b & 1 == 1 {
                    ones.push(cell)
                } else {
                    zeros.push(cell)
                }
            }
            // ClearView with no rects clears the whole view, so skip empty lists.
            if !ones.is_empty() {
                gpu.ctx.ClearView(&rtv, &[1.0, 1.0, 1.0, 1.0], Some(&ones));
            }
            if !zeros.is_empty() {
                gpu.ctx
                    .ClearView(&rtv, &[0.05, 0.05, 0.05, 1.0], Some(&zeros));
            }

            let _ = gpu.swap.Present(1, DXGI_PRESENT(0));
            frame += 1;

            if let Some(tag) = &debug_tag
                && frame.is_multiple_of(debug_every_frames)
            {
                debug_log(&format!("dx11-spin: {tag} frame={frame}"));
            }

            if dirty || pad_dirty || frame.is_multiple_of(30) {
                let elapsed = fps_mark.0.elapsed().as_secs_f64();
                if elapsed >= 0.5 {
                    fps_mark = (Instant::now(), frame, (frame - fps_mark.1) as f64 / elapsed);
                }
                let click = click
                    .map(|(x, y)| format!("{x},{y}"))
                    .unwrap_or_else(|| "none".into());
                let rdp = GetSystemMetrics(SM_REMOTESESSION);
                let (moves, lost_focus, buttons, wheel) =
                    INPUT.with_borrow(|i| (i.moves, i.lost_focus, i.buttons, i.wheel));
                let mut cursor = POINT::default();
                let _ = GetCursorPos(&mut cursor);
                let pad_flag = if pad_connected { "on" } else { "off" };
                let mut title = format!(
                    "vink dx11-spin | frame {frame} | {:.0} fps | player {},{} | click {click} | input {inputs} | {}s | rdp {rdp} | held {held_count} vk=0x{last_vk:02X} | raw {},{} | pad {pad_flag} cur=0x{:04X} last=0x{:04X} lx={} rt={} hits={pad_hits} | polled L{} R{} U{} D{} cursor {},{} front {} moves {moves} lost {lost_focus} | buttons R{} M{} X1 {} X2 {} | wheel {},{}",
                    fps_mark.2,
                    player.0,
                    player.1,
                    start.elapsed().as_secs(),
                    raw_mouse.0,
                    raw_mouse.1,
                    pad_cur.buttons,
                    pad_last_active.buttons,
                    pad_last_active.thumb_lx,
                    pad_last_active.right_trigger,
                    polled[0],
                    polled[1],
                    polled[2],
                    polled[3],
                    cursor.x,
                    cursor.y,
                    u8::from(GetForegroundWindow() == hwnd),
                    buttons[0],
                    buttons[1],
                    buttons[2],
                    buttons[3],
                    wheel.0 / WHEEL_DELTA as i32,
                    wheel.1 / WHEEL_DELTA as i32,
                );
                title.push_str(&mod_title);
                let _ = SetWindowTextW(hwnd, &HSTRING::from(title));
            }
        }
    }
}
