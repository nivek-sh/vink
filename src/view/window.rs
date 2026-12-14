//! Native Win32 mirror window for `vink view`.
//!
//! Draws live BGRA frames into a double-buffered offscreen bitmap with aspect
//! ratio letterboxing (single target) or a labeled grid (multiple targets).
//! `window/input.rs` gives the mouse and keyboard to the app, when asked to,
//! and `window/record.rs` shows and starts the recording of it.

mod input;
mod record;

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};

use anyhow::{Context, Result};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_OVER, AlphaBlend, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, BeginPaint,
    BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleBitmap, CreateCompatibleDC,
    CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CALCRECT,
    DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK,
    DeleteDC, DeleteObject, DrawTextW, EndPaint, FF_SWISS, FW_NORMAL, FW_SEMIBOLD, FillRect,
    FrameRect, GetMonitorInfoW, HALFTONE, HBITMAP, HBRUSH, HDC, HFONT, HGDIOBJ, InvalidateRect,
    MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromWindow, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
    SRCCOPY, SelectObject, SetBkMode, SetBrushOrgEx, SetPixel, SetStretchBltMode, SetTextColor,
    StretchDIBits, TRANSPARENT,
};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::Ime::ImmDisableIME;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CheckMenuItem, CreateWindowExW,
    DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetClientRect, GetMessageW,
    GetSystemMenu, GetWindowLongPtrW, ICON_BIG, ICON_SMALL, IDC_ARROW, IsIconic, LoadCursorW,
    MF_BYCOMMAND, MF_CHECKED, MF_STRING, MF_UNCHECKED, MINMAXINFO, MSG, PostMessageW,
    PostQuitMessage, RegisterClassW, SW_SHOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
    SendMessageW, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage,
    WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_ENTERSIZEMOVE, WM_ERASEBKGND,
    WM_GETMINMAXINFO, WM_MOVE, WM_PAINT, WM_SETICON, WM_SIZE, WM_SYSCOMMAND, WNDCLASSW,
    WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW,
};
use windows::core::{BOOL, PCWSTR, w};

use crate::host::load_embedded_icon;

use self::input::WindowInput;
use super::control::{ControlOptions, cell_label};
use super::layout::{
    BASE_GRID_GAP, BASE_HEADER_HEIGHT, CellStatus, GridLayout, Rect, compute_grid, fit_letterbox,
    format_window_title, initial_client_size, scale_for_dpi,
};
use super::{DetailsOptions, ViewExitReason, ViewState};

const VIEW_WINDOW_CLASS: PCWSTR = w!("VinkAppViewWindow");

pub(super) const WM_VINK_VIEW_UPDATE: u32 = WM_APP + 1;
pub(super) const WM_VINK_VIEW_ALL_CLOSED: u32 = WM_APP + 2;
const WM_VINK_VIEW_FORCE_CLOSE: u32 = WM_APP + 3;
const WM_VINK_VIEW_INPUT: u32 = WM_APP + 4;

const COLOR_BG: COLORREF = COLORREF(0x0018_1818); // RGB(24, 24, 24)
const COLOR_HEADER_BG: COLORREF = COLORREF(0x0026_2626); // RGB(38, 38, 38)
const COLOR_BORDER: COLORREF = COLORREF(0x003A_3A3A); // RGB(58, 58, 58)
const COLOR_TARGET: COLORREF = COLORREF(0x00FF_9A4D); // RGB(77, 154, 255)
const COLOR_RECORD: COLORREF = COLORREF(0x0020_20B4); // RGB(180, 32, 32)
const COLOR_PAUSED: COLORREF = COLORREF(0x0010_5A8C); // RGB(140, 90, 16)
const COLOR_LABEL_TEXT: COLORREF = COLORREF(0x00EB_EBEB); // RGB(235, 235, 235)
const COLOR_STATUS_TEXT: COLORREF = COLORREF(0x00B4_B4B4); // RGB(180, 180, 180)
const COLOR_CLOSED_TEXT: COLORREF = COLORREF(0x0078_78E0); // RGB(224, 120, 120)
const COLOR_NOTICE_BACK: COLORREF = COLORREF(0x0014_1478); // RGB(120, 20, 20)
const COLOR_NOTICE_TEXT: COLORREF = COLORREF(0x00FF_FFFF);
/// How much the notice hides of the picture under it, out of 255.
const NOTICE_OPACITY: u8 = 190;
const COLOR_PANEL_BACK: COLORREF = COLORREF(0x0000_0000);
const PANEL_OPACITY: u8 = 170;

/// Active view HWND in this process so Ctrl+C closes the window cleanly.
static ACTIVE_VIEW_HWND: AtomicIsize = AtomicIsize::new(0);

unsafe extern "system" fn console_ctrl_handler(_ctrl_type: u32) -> BOOL {
    let raw = ACTIVE_VIEW_HWND.load(Ordering::SeqCst);
    if raw != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(raw as *mut c_void)),
                WM_VINK_VIEW_FORCE_CLOSE,
                WPARAM(0),
                LPARAM(0),
            );
        }
        return BOOL(1);
    }
    BOOL(0)
}

/// Reusable off-screen DC and bitmap so `WM_PAINT` presents atomically without
/// flicker.
#[derive(Default)]
struct BackBuffer {
    dc: HDC,
    bitmap: HBITMAP,
    old_bitmap: HGDIOBJ,
    width: i32,
    height: i32,
}

impl BackBuffer {
    fn ensure(&mut self, screen_dc: HDC, width: i32, height: i32) -> Option<HDC> {
        if width <= 0 || height <= 0 {
            return None;
        }
        if !self.dc.0.is_null() && self.width == width && self.height == height {
            return Some(self.dc);
        }
        self.destroy();
        unsafe {
            let dc = CreateCompatibleDC(Some(screen_dc));
            if dc.0.is_null() {
                return None;
            }
            let bitmap = CreateCompatibleBitmap(screen_dc, width, height);
            if bitmap.0.is_null() {
                let _ = DeleteDC(dc);
                return None;
            }
            let old_bitmap = SelectObject(dc, HGDIOBJ(bitmap.0));
            self.dc = dc;
            self.bitmap = bitmap;
            self.old_bitmap = old_bitmap;
            self.width = width;
            self.height = height;
            Some(self.dc)
        }
    }

    fn destroy(&mut self) {
        unsafe {
            if !self.dc.0.is_null() {
                if !self.old_bitmap.0.is_null() {
                    let _ = SelectObject(self.dc, self.old_bitmap);
                }
                if !self.bitmap.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
                }
                let _ = DeleteDC(self.dc);
            }
        }
        self.dc = HDC::default();
        self.bitmap = HBITMAP::default();
        self.old_bitmap = HGDIOBJ::default();
        self.width = 0;
        self.height = 0;
    }
}

impl Drop for BackBuffer {
    fn drop(&mut self) {
        self.destroy();
    }
}

struct PaintResources {
    bg_brush: HBRUSH,
    header_brush: HBRUSH,
    border_brush: HBRUSH,
    target_brush: HBRUSH,
    record_brush: HBRUSH,
    paused_brush: HBRUSH,
    label_font: HFONT,
    status_font: HFONT,
}

impl PaintResources {
    fn new(dpi: u32) -> Self {
        unsafe {
            Self {
                bg_brush: CreateSolidBrush(COLOR_BG),
                header_brush: CreateSolidBrush(COLOR_HEADER_BG),
                border_brush: CreateSolidBrush(COLOR_BORDER),
                target_brush: CreateSolidBrush(COLOR_TARGET),
                record_brush: CreateSolidBrush(COLOR_RECORD),
                paused_brush: CreateSolidBrush(COLOR_PAUSED),
                label_font: create_ui_font(13, FW_SEMIBOLD.0 as i32, dpi),
                status_font: create_ui_font(15, FW_NORMAL.0 as i32, dpi),
            }
        }
    }

    fn rebuild_fonts(&mut self, dpi: u32) {
        unsafe {
            if !self.label_font.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.label_font.0));
            }
            if !self.status_font.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.status_font.0));
            }
            self.label_font = create_ui_font(13, FW_SEMIBOLD.0 as i32, dpi);
            self.status_font = create_ui_font(15, FW_NORMAL.0 as i32, dpi);
        }
    }
}

impl Drop for PaintResources {
    fn drop(&mut self) {
        unsafe {
            for obj in [
                HGDIOBJ(self.bg_brush.0),
                HGDIOBJ(self.header_brush.0),
                HGDIOBJ(self.border_brush.0),
                HGDIOBJ(self.target_brush.0),
                HGDIOBJ(self.record_brush.0),
                HGDIOBJ(self.paused_brush.0),
                HGDIOBJ(self.label_font.0),
                HGDIOBJ(self.status_font.0),
            ] {
                if !obj.0.is_null() {
                    let _ = DeleteObject(obj);
                }
            }
        }
    }
}

unsafe fn create_ui_font(px_at_96: i32, weight: i32, dpi: u32) -> HFONT {
    let height = -scale_for_dpi(px_at_96, dpi);
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            w!("Segoe UI"),
        )
    }
}

struct WindowContext {
    state: Arc<ViewState>,
    dpi: u32,
    back_buffer: BackBuffer,
    res: PaintResources,
    last_title: String,
    /// Prevents auto-sizing from overriding a manual user resize.
    user_resized: bool,
    /// True once a single-target window has matched the app's size.
    single_sized: bool,
    input: WindowInput,
    /// The details panel: whether it is shown, and its key.
    details: DetailsOptions,
}

impl WindowContext {
    /// Where the app's picture is in its cell, without the bars beside it.
    fn picture(&self, index: usize, content: Rect) -> Rect {
        self.state.cells[index]
            .lock()
            .frame
            .as_ref()
            .filter(|f| f.width > 0 && f.height > 0)
            .map(|f| fit_letterbox(content, f.width, f.height))
            .filter(|r| !r.is_empty())
            .unwrap_or(content)
    }

    /// Shows or hides the details panel, from the menu or its key.
    fn toggle_details(&mut self, hwnd: HWND) {
        self.details.shown = !self.details.shown;
        check_details(hwnd, self.details.shown);
        notify_repaint(&self.state);
    }

    fn current_title(&self) -> String {
        let labels: Vec<String> = self
            .state
            .cells
            .iter()
            .map(|slot| slot.lock().label.clone())
            .collect();
        format!(
            "{}{}{} - {}: details and keys",
            self.title_mark(),
            format_window_title(&labels),
            self.input_note(),
            self.details.key,
        )
    }

    /// Where each target goes in a client area of this size.
    fn grid(&self, width: i32, height: i32) -> GridLayout {
        let count = self.state.cells.len();
        let (header, gap) = if count > 1 {
            (
                scale_for_dpi(BASE_HEADER_HEIGHT, self.dpi),
                scale_for_dpi(BASE_GRID_GAP, self.dpi),
            )
        } else {
            (0, 0)
        };
        let bar = self.bar_height();
        let hint = self.aspect_hint();
        compute_grid(count, width, height - bar, header, gap, hint).moved_down(bar)
    }

    fn aspect_hint(&self) -> (u32, u32) {
        for slot in &self.state.cells {
            let guard = slot.lock();
            if let Some(frame) = &guard.frame
                && frame.width > 0
                && frame.height > 0
            {
                return (frame.width, frame.height);
            }
            if let Some((w, h)) = guard.known_size
                && w > 0
                && h > 0
            {
                return (w, h);
            }
        }
        (16, 9)
    }

    /// Resizes a single-target window once when its first frame arrives if the
    /// target had no known size at startup and the user has not resized yet.
    fn maybe_size_single_on_first_frame(&mut self, hwnd: HWND) {
        if self.single_sized || self.user_resized || self.state.cells.len() != 1 {
            return;
        }
        let frame_size = self.state.cells[0].lock().known_size;
        let Some((fw, fh)) = frame_size else {
            return;
        };
        self.single_sized = true;
        let work = available_client_work_area(hwnd, self.dpi);
        let (cw, ch) = initial_client_size(1, &[(fw, fh)], 0, 0, work);
        let (win_w, win_h) = outer_size_for_client(cw, ch, self.dpi);
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                win_w,
                win_h,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn paint(&mut self, hwnd: HWND) {
        let mut ps = PAINTSTRUCT::default();
        let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
        if hdc.0.is_null() {
            return;
        }
        let mut client = RECT::default();
        let _ = unsafe { GetClientRect(hwnd, &mut client) };
        let cw = client.right - client.left;
        let ch = client.bottom - client.top;

        if let Some(mem_dc) = self.back_buffer.ensure(hdc, cw, ch) {
            unsafe {
                let full_rect = RECT {
                    left: 0,
                    top: 0,
                    right: cw,
                    bottom: ch,
                };
                let _ = FillRect(mem_dc, &full_rect, self.res.bg_brush);
                let _ = SetBkMode(mem_dc, TRANSPARENT);
            }

            self.draw_bar(mem_dc, cw);
            let grid = self.grid(cw, ch);
            let recorded = self.state.recorder.status().cell;

            for cell_layout in &grid.cells {
                let Some(slot) = self.state.cells.get(cell_layout.index) else {
                    continue;
                };
                let turn = self.state.turn(cell_layout.index);
                let guard = slot.lock();

                if let Some(hdr) = cell_layout.header {
                    unsafe {
                        let hdr_rc = to_win_rect(hdr);
                        let _ = FillRect(mem_dc, &hdr_rc, self.res.header_brush);
                        let pad = scale_for_dpi(8, self.dpi);
                        let mut text_rc = RECT {
                            left: hdr_rc.left + pad,
                            top: hdr_rc.top,
                            right: (hdr_rc.right - pad).max(hdr_rc.left + pad),
                            bottom: hdr_rc.bottom,
                        };
                        let old_font = SelectObject(mem_dc, HGDIOBJ(self.res.label_font.0));
                        SetTextColor(mem_dc, COLOR_LABEL_TEXT);
                        let mut label = cell_label(&guard.label, turn);
                        if recorded == Some(cell_layout.index) {
                            label.insert_str(0, self.title_mark());
                        }
                        let mut wide: Vec<u16> = label.encode_utf16().collect();
                        DrawTextW(
                            mem_dc,
                            &mut wide,
                            &mut text_rc,
                            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                        );
                        let _ = SelectObject(mem_dc, old_font);
                    }
                }

                if guard.status == CellStatus::Live
                    && let Some(frame) = &guard.frame
                    && frame.width > 0
                    && frame.height > 0
                {
                    let dst = fit_letterbox(cell_layout.content, frame.width, frame.height);
                    if !dst.is_empty() {
                        draw_bgra_frame(mem_dc, dst, frame.width, frame.height, &frame.bgra);
                    }
                } else {
                    let msg = guard.status.overlay_text();
                    let color = if guard.status == CellStatus::Closed {
                        COLOR_CLOSED_TEXT
                    } else {
                        COLOR_STATUS_TEXT
                    };
                    draw_centered_status(
                        mem_dc,
                        cell_layout.content,
                        self.res.status_font,
                        color,
                        msg,
                    );
                }

                if cell_layout.header.is_some() {
                    let outer_rc = to_win_rect(cell_layout.outer);
                    let brush = if recorded == Some(cell_layout.index) {
                        self.res.record_brush
                    } else if self.input.target() == Some(cell_layout.index) {
                        self.res.target_brush
                    } else {
                        self.res.border_brush
                    };
                    unsafe {
                        let _ = FrameRect(mem_dc, &outer_rc, brush);
                    }
                }
            }

            let pad = scale_for_dpi(10, self.dpi);
            if self.details.shown {
                let keys_in = self.input.target().unwrap_or(0);
                for cell in &grid.cells {
                    let mut text = self.details(cell.index);
                    if cell.index == keys_in {
                        text = format!("{text}\n\n{}", self.keys(&self.details.key));
                    }
                    draw_panel(
                        mem_dc,
                        self.picture(cell.index, cell.content),
                        self.res.status_font,
                        &text,
                        pad,
                    );
                }
            }
            if let Some((failing, error)) = self.input_failure()
                && let Some(cell) = grid.cells.iter().find(|c| c.index == failing)
            {
                draw_notice(
                    mem_dc,
                    self.picture(failing, cell.content),
                    self.res.label_font,
                    &format!("Your input did not reach the app: {error}"),
                    pad,
                );
            }

            unsafe {
                let _ = BitBlt(hdc, 0, 0, cw, ch, Some(mem_dc), 0, 0, SRCCOPY);
            }
        }

        unsafe {
            let _ = EndPaint(hwnd, &ps);
        }
    }
}

fn to_win_rect(r: Rect) -> RECT {
    RECT {
        left: r.x,
        top: r.y,
        right: r.right(),
        bottom: r.bottom(),
    }
}

fn draw_bgra_frame(dc: HDC, dst: Rect, src_w: u32, src_h: u32, bgra: &[u8]) {
    let expected = (src_w as usize)
        .saturating_mul(src_h as usize)
        .saturating_mul(4);
    if bgra.len() < expected {
        return;
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: src_w as i32,
            // Negative height tells GDI the BGRA rows are top-down.
            biHeight: -(src_h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        SetStretchBltMode(dc, HALFTONE);
        let _ = SetBrushOrgEx(dc, 0, 0, None::<*mut POINT>);
        let _ = StretchDIBits(
            dc,
            dst.x,
            dst.y,
            dst.width,
            dst.height,
            0,
            0,
            src_w as i32,
            src_h as i32,
            Some(bgra.as_ptr().cast()),
            &bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
}

fn draw_centered_status(dc: HDC, area: Rect, font: HFONT, color: COLORREF, text: &str) {
    if area.is_empty() || text.is_empty() {
        return;
    }
    let mut rc = to_win_rect(area);
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let old_font = SelectObject(dc, HGDIOBJ(font.0));
        SetTextColor(dc, color);
        DrawTextW(
            dc,
            &mut wide,
            &mut rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        let _ = SelectObject(dc, old_font);
    }
}

/// The command of the window's menu that shows the details panel.
const DETAILS_COMMAND: usize = 0x00D0;

fn add_details_menu(hwnd: HWND, on: bool) {
    unsafe {
        let menu = GetSystemMenu(hwnd, false);
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            DETAILS_COMMAND,
            w!("Show details and keys"),
        );
    }
    check_details(hwnd, on);
}

fn check_details(hwnd: HWND, on: bool) {
    let state = if on { MF_CHECKED } else { MF_UNCHECKED };
    unsafe {
        let menu = GetSystemMenu(hwnd, false);
        CheckMenuItem(menu, DETAILS_COMMAND as u32, (MF_BYCOMMAND | state).0);
    }
}

/// The details of an app in the bottom left corner of `area`, on a
/// see-through dark background.
fn draw_panel(dc: HDC, area: Rect, font: HFONT, text: &str, pad: i32) {
    if area.is_empty() || text.is_empty() {
        return;
    }
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let flags = DT_LEFT | DT_WORDBREAK | DT_NOPREFIX;
    let widest = (area.width * 3 / 4 - 4 * pad).max(pad);
    unsafe {
        let old_font = SelectObject(dc, HGDIOBJ(font.0));
        let mut text_rc = RECT {
            left: 0,
            top: 0,
            right: widest,
            bottom: 0,
        };
        DrawTextW(dc, &mut wide, &mut text_rc, flags | DT_CALCRECT);
        let width = (text_rc.right + 2 * pad).min(area.width - 2 * pad);
        let height = (text_rc.bottom + 2 * pad).min(area.height - 2 * pad);
        if width > 0 && height > 0 {
            let left = area.x + pad;
            let top = area.y + area.height - pad - height;
            shade(
                dc,
                Rect::new(left, top, width, height),
                COLOR_PANEL_BACK,
                PANEL_OPACITY,
            );
            let mut inside = RECT {
                left: left + pad,
                top: top + pad,
                right: left + width - pad,
                bottom: top + height - pad,
            };
            SetTextColor(dc, COLOR_NOTICE_TEXT);
            DrawTextW(dc, &mut wide, &mut inside, flags);
        }
        let _ = SelectObject(dc, old_font);
    }
}

/// Covers `area` with `color`, letting `opacity` out of 255 of it show.
fn shade(dc: HDC, area: Rect, color: COLORREF, opacity: u8) {
    unsafe {
        // One pixel of the colour, stretched over the area.
        let src = CreateCompatibleDC(Some(dc));
        let pixel = CreateCompatibleBitmap(dc, 1, 1);
        let old_pixel = SelectObject(src, HGDIOBJ(pixel.0));
        SetPixel(src, 0, 0, color);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: opacity,
            AlphaFormat: 0,
        };
        let (x, y, w, h) = (area.x, area.y, area.width, area.height);
        let _ = AlphaBlend(dc, x, y, w, h, src, 0, 0, 1, 1, blend);
        let _ = SelectObject(src, old_pixel);
        let _ = DeleteObject(HGDIOBJ(pixel.0));
        let _ = DeleteDC(src);
    }
}

/// A notice over the top of `area`, on a see-through dark background, so the
/// picture stays where it is.
fn draw_notice(dc: HDC, area: Rect, font: HFONT, text: &str, pad: i32) {
    if area.is_empty() || text.is_empty() {
        return;
    }
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let flags = DT_CENTER | DT_WORDBREAK | DT_NOPREFIX;
    unsafe {
        let old_font = SelectObject(dc, HGDIOBJ(font.0));
        let mut text_rc = RECT {
            left: area.x + pad,
            top: area.y + pad,
            right: (area.right() - pad).max(area.x + pad),
            bottom: area.y + pad,
        };
        DrawTextW(dc, &mut wide, &mut text_rc, flags | DT_CALCRECT);
        text_rc.right = (area.right() - pad).max(area.x + pad);
        let height = (text_rc.bottom - area.y + pad).min(area.height);
        shade(
            dc,
            Rect::new(area.x, area.y, area.width, height),
            COLOR_NOTICE_BACK,
            NOTICE_OPACITY,
        );
        SetTextColor(dc, COLOR_NOTICE_TEXT);
        DrawTextW(dc, &mut wide, &mut text_rc, flags);
        let _ = SelectObject(dc, old_font);
    }
}

fn outer_size_for_client(client_w: i32, client_h: i32, dpi: u32) -> (i32, i32) {
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: client_w,
        bottom: client_h,
    };
    let style = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut rc, style, false, WINDOW_EX_STYLE(0), dpi);
    }
    (rc.right - rc.left, rc.bottom - rc.top)
}

/// Work area of `hwnd`'s monitor minus the window chrome, so the full frame
/// fits on screen.
fn available_client_work_area(hwnd: HWND, dpi: u32) -> Option<(i32, i32)> {
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY);
        if monitor.0.is_null() {
            return None;
        }
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut mi).as_bool() {
            return None;
        }
        let (chrome_w, chrome_h) = outer_size_for_client(0, 0, dpi);
        let avail_w = (mi.rcWork.right - mi.rcWork.left) - chrome_w;
        let avail_h = (mi.rcWork.bottom - mi.rcWork.top) - chrome_h;
        (avail_w > 0 && avail_h > 0).then_some((avail_w, avail_h))
    }
}

unsafe fn get_ctx<'a>(hwnd: HWND) -> Option<&'a mut WindowContext> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WindowContext;
    unsafe { ptr.as_mut() }
}

unsafe extern "system" fn view_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                if let Some(ctx) = get_ctx(hwnd) {
                    ctx.paint(hwnd);
                }
                LRESULT(0)
            }
            WM_SIZE | WM_MOVE => {
                let _ = InvalidateRect(Some(hwnd), None, false);
                // Not now: another message, which holds the context, may have
                // resized the window.
                let _ = PostMessageW(Some(hwnd), WM_VINK_VIEW_INPUT, WPARAM(0), LPARAM(0));
                LRESULT(0)
            }
            WM_VINK_VIEW_INPUT => {
                if let Some(ctx) = get_ctx(hwnd) {
                    ctx.update_input(hwnd);
                }
                LRESULT(0)
            }
            WM_SYSCOMMAND if wparam.0 & 0xFFF0 == input::CONTROL_COMMAND => {
                if let Some(ctx) = get_ctx(hwnd) {
                    ctx.toggle_control(hwnd);
                }
                LRESULT(0)
            }
            WM_SYSCOMMAND if wparam.0 & 0xFFF0 == input::GIVE_BACK_COMMAND => {
                if let Some(ctx) = get_ctx(hwnd) {
                    ctx.give_back(hwnd);
                }
                LRESULT(0)
            }
            WM_SYSCOMMAND if wparam.0 & 0xFFF0 == DETAILS_COMMAND => {
                if let Some(ctx) = get_ctx(hwnd) {
                    ctx.toggle_details(hwnd);
                }
                LRESULT(0)
            }
            WM_SYSCOMMAND if record::is_command(wparam) => {
                if let Some(ctx) = get_ctx(hwnd) {
                    ctx.on_record_command(hwnd, wparam.0 & 0xFFF0);
                }
                LRESULT(0)
            }
            _ if input::is_input(msg)
                && get_ctx(hwnd).is_some_and(|ctx| ctx.is_details_key(msg, wparam, lparam)) =>
            {
                if let Some(ctx) = get_ctx(hwnd) {
                    ctx.toggle_details(hwnd);
                }
                LRESULT(0)
            }
            _ if input::is_input(msg) => {
                let typed = record::typed_by(hwnd, msg, wparam);
                get_ctx(hwnd)
                    .and_then(|ctx| {
                        ctx.input.typed = typed;
                        ctx.on_input(hwnd, msg, wparam, lparam)
                    })
                    .unwrap_or_else(|| DefWindowProcW(hwnd, msg, wparam, lparam))
            }
            WM_ENTERSIZEMOVE => {
                if let Some(ctx) = get_ctx(hwnd) {
                    ctx.user_resized = true;
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_GETMINMAXINFO => {
                // Not from the context: this arrives while another message,
                // which holds it, resizes the window.
                let dpi = GetDpiForWindow(hwnd).max(96);
                if let Some(mmi) = (lparam.0 as *mut MINMAXINFO).as_mut() {
                    mmi.ptMinTrackSize.x = scale_for_dpi(260, dpi);
                    mmi.ptMinTrackSize.y = scale_for_dpi(180, dpi);
                }
                LRESULT(0)
            }
            WM_DPICHANGED => {
                if let Some(ctx) = get_ctx(hwnd) {
                    let new_dpi = (wparam.0 & 0xFFFF) as u32;
                    if new_dpi > 0 {
                        ctx.dpi = new_dpi;
                        ctx.res.rebuild_fonts(new_dpi);
                    }
                    if let Some(suggested) = (lparam.0 as *const RECT).as_ref() {
                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            suggested.left,
                            suggested.top,
                            suggested.right - suggested.left,
                            suggested.bottom - suggested.top,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_VINK_VIEW_UPDATE => {
                if let Some(ctx) = get_ctx(hwnd) {
                    ctx.state.repaint_pending.store(false, Ordering::Release);
                    let title = ctx.current_title();
                    if title != ctx.last_title {
                        let wide: Vec<u16> =
                            title.encode_utf16().chain(std::iter::once(0)).collect();
                        let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
                        ctx.last_title = title;
                    }
                    ctx.maybe_size_single_on_first_frame(hwnd);
                    ctx.update_input(hwnd);
                    ctx.sync_record_menu(hwnd);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_VINK_VIEW_ALL_CLOSED => {
                if let Some(ctx) = get_ctx(hwnd) {
                    ctx.state
                        .record_exit_reason(ViewExitReason::AllTargetsClosed);
                    ctx.state.request_stop();
                }
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_VINK_VIEW_FORCE_CLOSE => {
                if let Some(ctx) = get_ctx(hwnd) {
                    ctx.state.record_exit_reason(ViewExitReason::Interrupted);
                    ctx.state.request_stop();
                }
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_CLOSE => {
                if let Some(ctx) = get_ctx(hwnd) {
                    ctx.state.record_exit_reason(ViewExitReason::WindowClosed);
                    ctx.state.request_stop();
                }
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut WindowContext;
                if !ptr.is_null() {
                    drop(Box::from_raw(ptr));
                }
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// Whether the user minimized the view.
pub(super) fn is_minimized(state: &ViewState) -> bool {
    let raw = state.hwnd.load(Ordering::Acquire);
    raw != 0 && unsafe { IsIconic(HWND(raw as *mut c_void)) }.as_bool()
}

/// Posts a coalesced repaint notification from any worker thread.
pub(super) fn notify_repaint(state: &ViewState) {
    let raw = state.hwnd.load(Ordering::Acquire);
    if raw == 0 {
        return;
    }
    if state
        .repaint_pending
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(raw as *mut c_void)),
                WM_VINK_VIEW_UPDATE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

/// Tells the UI thread that an app did something with its cursor, or that its
/// input failed.
pub(super) fn notify_input(state: &ViewState) {
    let raw = state.hwnd.load(Ordering::Acquire);
    if raw != 0 {
        let hwnd = HWND(raw as *mut c_void);
        let _ = unsafe { PostMessageW(Some(hwnd), WM_VINK_VIEW_INPUT, WPARAM(0), LPARAM(0)) };
    }
    notify_repaint(state);
}

/// Asks the UI thread to close the window once every target has closed.
pub(super) fn notify_all_closed(state: &ViewState) {
    let raw = state.hwnd.load(Ordering::Acquire);
    if raw == 0 {
        return;
    }
    unsafe {
        let _ = PostMessageW(
            Some(HWND(raw as *mut c_void)),
            WM_VINK_VIEW_ALL_CLOSED,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

/// Creates the native viewer window without showing it.
fn create_window(
    state: &Arc<ViewState>,
    control: ControlOptions,
    details: DetailsOptions,
) -> Result<HWND> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // Keys go to the app as they are; its own input method composes them.
        let _ = ImmDisableIME(0);
    }

    let hinstance = unsafe { GetModuleHandleW(None) }.context("GetModuleHandleW failed")?;
    let big_icon = unsafe { load_embedded_icon(false) };
    let small_icon = unsafe { load_embedded_icon(true) };

    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
        lpfnWndProc: Some(view_wnd_proc),
        hInstance: hinstance.into(),
        hIcon: big_icon,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
        lpszClassName: VIEW_WINDOW_CLASS,
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wc);
    }

    let labels: Vec<String> = state
        .cells
        .iter()
        .map(|slot| slot.lock().label.clone())
        .collect();
    let title = format_window_title(&labels);
    let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();

    let style = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            VIEW_WINDOW_CLASS,
            PCWSTR(title_wide.as_ptr()),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            640,
            480,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
    }
    .context("CreateWindowExW failed for vink view window")?;

    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let dpi = if dpi == 0 { 96 } else { dpi };

    let known_sizes: Vec<(u32, u32)> = state
        .cells
        .iter()
        .filter_map(|slot| slot.lock().known_size)
        .collect();
    let single_sized = state.cells.len() == 1 && !known_sizes.is_empty();
    let header_h = if state.cells.len() > 1 {
        scale_for_dpi(BASE_HEADER_HEIGHT, dpi)
    } else {
        0
    };
    let gap = if state.cells.len() > 1 {
        scale_for_dpi(BASE_GRID_GAP, dpi)
    } else {
        0
    };
    let work_area = available_client_work_area(hwnd, dpi);
    let (client_w, client_h) =
        initial_client_size(state.cells.len(), &known_sizes, header_h, gap, work_area);
    let (win_w, win_h) = outer_size_for_client(client_w, client_h, dpi);

    input::add_menu(hwnd, control.on);
    record::add_menu(hwnd, state.recorder.is_offered());
    add_details_menu(hwnd, details.shown);
    let ctx = Box::new(WindowContext {
        details,
        input: WindowInput::new(control, state.cells.len()),
        state: Arc::clone(state),
        dpi,
        back_buffer: BackBuffer::default(),
        res: PaintResources::new(dpi),
        last_title: title,
        user_resized: false,
        single_sized,
    });
    let ctx_ptr = Box::into_raw(ctx);

    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx_ptr as isize);
        (*ctx_ptr).sync_record_menu(hwnd);
        let _ = SendMessageW(
            hwnd,
            WM_SETICON,
            Some(WPARAM(ICON_BIG as usize)),
            Some(LPARAM(big_icon.0 as isize)),
        );
        let _ = SendMessageW(
            hwnd,
            WM_SETICON,
            Some(WPARAM(ICON_SMALL as usize)),
            Some(LPARAM(small_icon.0 as isize)),
        );
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            win_w,
            win_h,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }

    Ok(hwnd)
}

/// Opens the viewer window, runs its message loop until closed (or all targets
/// end), and returns why it exited.
pub(super) fn run_window(
    state: Arc<ViewState>,
    control: ControlOptions,
    details: DetailsOptions,
) -> Result<ViewExitReason> {
    let hwnd = create_window(&state, control, details)?;
    state.hwnd.store(hwnd.0 as isize, Ordering::Release);
    ACTIVE_VIEW_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(console_ctrl_handler), true);
        // Normal window opening only; never steals focus again afterwards.
        let _ = ShowWindow(hwnd, SW_SHOW);
    }

    // If every target already closed before the window finished initializing,
    // exit cleanly right away.
    if state.all_closed() {
        notify_all_closed(&state);
    }

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    state.hwnd.store(0, Ordering::Release);
    ACTIVE_VIEW_HWND.store(0, Ordering::SeqCst);
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(console_ctrl_handler), false);
    }
    state.request_stop();

    Ok(state.exit_reason())
}
