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
//! - the title shows the frame number, FPS, green square, last click and the
//!   number of inputs received; it is refreshed every 30 frames and on the
//!   first frame after each key press or click.
//!
//! Escape closes it. `--width` and `--height` set the client size (default 1280x720).

#![windows_subsystem = "windows"]

use std::cell::RefCell;
use std::time::Instant;

use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM};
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
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RIGHT, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRect, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW,
    DestroyWindow, DispatchMessageW, GetClientRect, IDC_ARROW, LoadCursorW, MSG, PM_REMOVE,
    PeekMessageW, PostQuitMessage, RegisterClassW, SetWindowTextW, TranslateMessage,
    WINDOW_EX_STYLE, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONDOWN, WM_QUIT, WNDCLASSW,
    WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::core::{HSTRING, Interface, Result, w};

const SQUARE: i32 = 120;
const PLAYER: i32 = 60;
const STEP: i32 = 20;
const BITS: u32 = 24;
const CELL: i32 = 16;

#[derive(Default)]
struct Input {
    player: (i32, i32),
    click: Option<(i32, i32)>,
    /// Key presses and clicks received; the title is refreshed on the next frame after each.
    inputs: u32,
    dirty: bool,
}

thread_local! {
    static INPUT: RefCell<Input> = const { RefCell::new(Input { player: (200, 200), click: None, inputs: 0, dirty: false }) };
}

fn arg(name: &str, default: i32) -> i32 {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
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
                    i.inputs += 1;
                    i.dirty = true;
                });
                LRESULT(0)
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

fn main() -> Result<()> {
    let (w, h) = (arg("--width", 1280), arg("--height", 720));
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
        let start = Instant::now();
        let mut frame: u64 = 0;
        let mut fps_mark = (Instant::now(), 0u64, 0.0f64);
        let mut msg = MSG::default();

        loop {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    return Ok(());
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let mut client = RECT::default();
            GetClientRect(hwnd, &mut client)?;
            let (cw, ch) = (client.right.max(1), client.bottom.max(1));
            let rtv = gpu.target((cw as u32, ch as u32))?;

            gpu.ctx.ClearRenderTargetView(&rtv, &hue(frame));
            let square = rect(
                bounce(frame * 6, cw - SQUARE),
                bounce(frame * 4, ch - SQUARE - CELL * 2),
                SQUARE,
                SQUARE,
            );
            gpu.ctx
                .ClearView(&rtv, &[1.0, 1.0, 1.0, 1.0], Some(&[square]));

            let (player, click, inputs, dirty) = INPUT
                .with_borrow_mut(|i| (i.player, i.click, i.inputs, std::mem::take(&mut i.dirty)));
            gpu.ctx.ClearView(
                &rtv,
                &[0.1, 0.9, 0.2, 1.0],
                Some(&[rect(player.0, player.1, PLAYER, PLAYER)]),
            );
            if let Some((x, y)) = click {
                gpu.ctx.ClearView(
                    &rtv,
                    &[0.95, 0.1, 0.1, 1.0],
                    Some(&[rect(x - 10, y - 1, 21, 3), rect(x - 1, y - 10, 3, 21)]),
                );
            }

            let (mut ones, mut zeros) = (Vec::new(), Vec::new());
            for b in 0..BITS {
                let cell = rect(4 + b as i32 * (CELL + 2), ch - CELL - 4, CELL, CELL);
                if frame >> b & 1 == 1 {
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

            if dirty || frame.is_multiple_of(30) {
                let elapsed = fps_mark.0.elapsed().as_secs_f64();
                if elapsed >= 0.5 {
                    fps_mark = (Instant::now(), frame, (frame - fps_mark.1) as f64 / elapsed);
                }
                let click = click
                    .map(|(x, y)| format!("{x},{y}"))
                    .unwrap_or_else(|| "none".into());
                let title = format!(
                    "vink dx11-spin | frame {frame} | {:.0} fps | player {},{} | click {click} | input {inputs} | {}s",
                    fps_mark.2,
                    player.0,
                    player.1,
                    start.elapsed().as_secs()
                );
                let _ = SetWindowTextW(hwnd, &HSTRING::from(title));
            }
        }
    }
}
