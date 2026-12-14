//! `--form`: a plain window instead of the animation, to test what finds
//! things in an app: a field and a button (UI Automation), a painted text
//! (OCR) and a drawing (neither). It shows what was typed into the field, as
//! many apps do. Nothing in it uses Direct3D: its picture would cover the
//! controls.

use std::cell::Cell;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, COLOR_WINDOW, CreateFontW,
    CreateSolidBrush, DEFAULT_CHARSET, DeleteObject, EndPaint, FW_NORMAL, HBRUSH, HFONT,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, Polygon, SelectObject, TextOutW,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRect, BN_CLICKED, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW,
    DefWindowProcW, DispatchMessageW, ES_AUTOHSCROLL, GetDlgItem, GetMessageW, GetWindowTextW,
    HMENU, IDC_ARROW, IsDialogMessageW, LoadCursorW, MSG, PostQuitMessage, RegisterClassW,
    SendMessageW, SetWindowTextW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND,
    WM_DESTROY, WM_LBUTTONDOWN, WM_PAINT, WM_SETFONT, WNDCLASSW, WS_BORDER, WS_CHILD,
    WS_EX_CONTROLPARENT, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::{HSTRING, PCWSTR, Result, w};

use crate::{arg, opt_str, rect};

const FIELD: i32 = 101;
const SAVE: i32 = 102;
const STATUS: i32 = 103;
const TEXT: &str = "Play level";

thread_local! {
    static FONT: Cell<HFONT> = const { Cell::new(HFONT(std::ptr::null_mut())) };
    static SAVED: Cell<u32> = const { Cell::new(0) };
}

/// How far everything is from its usual place.
fn offset() -> i32 {
    arg("--form-offset", 0)
}

fn text_area() -> RECT {
    rect(40 + offset(), 190 + offset(), 120, 30)
}

fn drawing() -> RECT {
    rect(300 + offset(), 180 + offset(), 48, 48)
}

fn has(r: RECT, (x, y): (i32, i32)) -> bool {
    (r.left..r.right).contains(&x) && (r.top..r.bottom).contains(&y)
}

unsafe fn say(hwnd: HWND, text: &str) {
    unsafe {
        if let Ok(status) = GetDlgItem(Some(hwnd), STATUS) {
            let _ = SetWindowTextW(status, &HSTRING::from(text));
        }
    }
}

unsafe fn paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        let old = SelectObject(dc, FONT.get().into());
        let r = text_area();
        let text: Vec<u16> = TEXT.encode_utf16().collect();
        let _ = TextOutW(dc, r.left, r.top, &text);
        SelectObject(dc, old);
        let brush = CreateSolidBrush(COLORREF(0x00_30_40_D0));
        let old = SelectObject(dc, brush.into());
        let r = drawing();
        let corners = [
            (r.left, r.top),
            (r.right, r.top + 16),
            (r.left + 12, r.bottom),
        ];
        let corners = corners.map(|(x, y)| windows::Win32::Foundation::POINT { x, y });
        let _ = Polygon(dc, &corners);
        SelectObject(dc, old);
        let _ = DeleteObject(brush.into());
        let _ = EndPaint(hwnd, &ps);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                paint(hwnd);
                LRESULT(0)
            }
            WM_COMMAND
                if wparam.0 as i32 & 0xffff == SAVE && wparam.0 >> 16 == BN_CLICKED as usize =>
            {
                let mut name = [0u16; 100];
                let n = GetDlgItem(Some(hwnd), FIELD).map_or(0, |f| GetWindowTextW(f, &mut name));
                let name = String::from_utf16_lossy(&name[..n as usize]);
                SAVED.set(SAVED.get() + 1);
                say(hwnd, &format!("Saved {} times. Hello {name}", SAVED.get()));
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let at = (lparam.0 as i16 as i32, (lparam.0 >> 16) as i16 as i32);
                if has(text_area(), at) {
                    say(hwnd, "Level started");
                } else if has(drawing(), at) {
                    say(hwnd, "Drawing selected");
                }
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

pub fn run() -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as usize as *mut _),
            lpszClassName: w!("dx11-spin-form"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let mut size = rect(0, 0, arg("--width", 640), arg("--height", 400));
        AdjustWindowRect(&mut size, WS_OVERLAPPEDWINDOW, false)?;
        let hwnd = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            class.lpszClassName,
            w!("dx11-spin form"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            arg("--left", CW_USEDEFAULT),
            arg("--top", CW_USEDEFAULT),
            size.right - size.left,
            size.bottom - size.top,
            None,
            None,
            Some(instance),
            None,
        )?;
        let font = CreateFontW(
            -18,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Segoe UI"),
        );
        FONT.set(font);
        let child = |class: PCWSTR, text: &str, style: WINDOW_STYLE, r: RECT, id: i32| {
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                &HSTRING::from(text),
                WS_CHILD | WS_VISIBLE | style,
                r.left + offset(),
                r.top + offset(),
                r.right - r.left,
                r.bottom - r.top,
                Some(hwnd),
                Some(HMENU(id as usize as *mut _)),
                Some(instance),
                None,
            )?;
            SendMessageW(
                hwnd,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
            Result::Ok(())
        };
        let none = WINDOW_STYLE(0);
        let field = WS_BORDER | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
        let save = opt_str("--form-button").unwrap_or_else(|| "Save".into());
        // The label in front of a field is its name for UI Automation.
        child(w!("STATIC"), "Name", none, rect(40, 40, 80, 28), 100)?;
        child(w!("EDIT"), "", field, rect(130, 38, 300, 30), FIELD)?;
        child(
            w!("BUTTON"),
            &save,
            WS_TABSTOP,
            rect(130, 90, 120, 36),
            SAVE,
        )?;
        child(w!("STATIC"), "Ready", none, rect(40, 300, 560, 28), STATUS)?;

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if !IsDialogMessageW(hwnd, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        Ok(())
    }
}
