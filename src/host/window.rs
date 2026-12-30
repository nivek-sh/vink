//! Preview window, system tray icon and the messages `vink preview` sends.

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU16, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RedrawWindow,
};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AdjustWindowRectEx, AllowSetForegroundWindow, AppendMenuW, BringWindowToTop,
    CS_HREDRAW, CS_VREDRAW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
    DestroyWindow, DispatchMessageW, FindWindowW, GWL_EXSTYLE, GWL_STYLE, GWLP_USERDATA,
    GetClientRect, GetCursorPos, GetMessageW, GetSystemMetrics, GetWindowLongPtrW,
    GetWindowThreadProcessId, HICON, HWND_BOTTOM, HWND_NOTOPMOST, HWND_TOPMOST, ICON_BIG,
    ICON_SMALL, IDC_ARROW, IDI_APPLICATION, IMAGE_ICON, KillTimer, LR_DEFAULTCOLOR, LWA_ALPHA,
    LoadCursorW, LoadIconW, LoadImageW, MF_DISABLED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG,
    MoveWindow, PM_REMOVE, PeekMessageW, PostMessageW, PostQuitMessage, RegisterClassW, SM_CXICON,
    SM_CXSMICON, SM_CYICON, SM_CYSMICON, SMTO_ABORTIFHUNG, SW_HIDE, SW_RESTORE, SW_SHOW,
    SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    SendMessageTimeoutW, SendMessageW, SetForegroundWindow, SetLayeredWindowAttributes, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WINDOW_STYLE, WM_APP,
    WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_LBUTTONDBLCLK, WM_NULL, WM_RBUTTONUP, WM_SETICON, WM_SIZE,
    WNDCLASSW, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
};
use windows::core::{BOOL, PCWSTR, w};

use super::apps;
use super::state::log;

const HOST_WINDOW_CLASS: PCWSTR = w!("VinkChildSessionHostWindow");
const WM_VINK_PREVIEW_SHOW: u32 = WM_APP + 1;
const WM_VINK_PREVIEW_HIDE: u32 = WM_APP + 2;
const WM_VINK_PREVIEW_TOGGLE: u32 = WM_APP + 3;
const WM_VINK_PREVIEW_STATUS: u32 = WM_APP + 4;
const WM_VINK_FORCE_CLOSE: u32 = WM_APP + 5;
const WM_VINK_TRAY_CALLBACK: u32 = WM_APP + 10;

const TRAY_ICON_ID: u32 = 1;
const TICK_TIMER_ID: usize = 1;
const TICK_MS: u32 = 250;
const APP_ICON_RES_ID: usize = 1;
const IDM_TRAY_SHOW: usize = 1001;
const IDM_TRAY_HIDE: usize = 1002;
const IDM_TRAY_SHUTDOWN: usize = 1003;
const IDM_TRAY_APP_BASE: usize = 2000;

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum PreviewAction {
    Show,
    Hide,
    Toggle,
    Status,
}

static ACTIVE_HOST_HWND: AtomicIsize = AtomicIsize::new(0);
static FULL_SHUTDOWN_FROM_TRAY: AtomicBool = AtomicBool::new(false);
static PREVIEW_VISIBLE: AtomicBool = AtomicBool::new(true);
static TARGET_WIDTH: AtomicI32 = AtomicI32::new(1280);
static TARGET_HEIGHT: AtomicI32 = AtomicI32::new(720);
static HOST_PORT: AtomicU16 = AtomicU16::new(crate::protocol::DEFAULT_PORT);
static APP_CACHE: Mutex<Option<apps::AppCacheHandle>> = Mutex::new(None);

pub(super) fn set_app_cache(cache: Option<apps::AppCacheHandle>) {
    *APP_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = cache;
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn console_ctrl_handler(_ctrl_type: u32) -> BOOL {
    let raw = ACTIVE_HOST_HWND.load(Ordering::SeqCst);
    if raw != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(raw as *mut c_void)),
                WM_VINK_FORCE_CLOSE,
                WPARAM(0),
                LPARAM(0),
            );
        }
        return BOOL(1);
    }
    BOOL(0)
}

/// vink's icon, as embedded in the executable.
pub(crate) unsafe fn load_embedded_icon(small: bool) -> HICON {
    unsafe {
        if let Ok(hmod) = GetModuleHandleW(None) {
            let (cx, cy) = if small {
                (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON))
            } else {
                (GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON))
            };
            if let Ok(handle) = LoadImageW(
                Some(hmod.into()),
                PCWSTR(APP_ICON_RES_ID as *const u16),
                IMAGE_ICON,
                cx,
                cy,
                LR_DEFAULTCOLOR,
            ) && !handle.0.is_null()
            {
                return HICON(handle.0);
            }
        }
        LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
    }
}

unsafe fn add_tray_icon(hwnd: HWND) {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_VINK_TRAY_CALLBACK,
        hIcon: unsafe { load_embedded_icon(true) },
        ..Default::default()
    };
    let tip: Vec<u16> = "vink Child Session (right-click: Apps / Show / Hide / Shutdown)"
        .encode_utf16()
        .collect();
    let max_len = nid.szTip.len() - 1;
    for (dst, &src) in nid.szTip.iter_mut().take(max_len).zip(tip.iter()) {
        *dst = src;
    }
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

unsafe fn remove_tray_icon(hwnd: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        ..Default::default()
    };
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

unsafe fn show_tray_context_menu(hwnd: HWND) {
    let cache = APP_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(apps::AppCacheHandle::snapshot)
        .unwrap_or_default();
    let rows = apps::build_menu_rows(&cache);
    let mut actions = Vec::new();

    unsafe {
        let Ok(hmenu) = CreatePopupMenu() else {
            return;
        };
        for row in rows {
            match row {
                apps::MenuRow::Disabled(text) => {
                    let wide = to_wide_null(text);
                    let _ = AppendMenuW(
                        hmenu,
                        MF_STRING | MF_GRAYED | MF_DISABLED,
                        0,
                        PCWSTR(wide.as_ptr()),
                    );
                }
                apps::MenuRow::Action { label, action } => {
                    let id = IDM_TRAY_APP_BASE + actions.len();
                    actions.push(action);
                    let wide = to_wide_null(&label);
                    let _ = AppendMenuW(hmenu, MF_STRING, id, PCWSTR(wide.as_ptr()));
                }
            }
        }
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());

        let is_vis = PREVIEW_VISIBLE.load(Ordering::SeqCst);
        if is_vis {
            let _ = AppendMenuW(hmenu, MF_STRING, IDM_TRAY_HIDE, w!("Hide to Tray"));
        } else {
            let _ = AppendMenuW(hmenu, MF_STRING, IDM_TRAY_SHOW, w!("Show Window"));
        }
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_TRAY_SHUTDOWN,
            w!("Shutdown && Logoff Child Session"),
        );

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Required by Win32 so clicking outside the popup menu dismisses it cleanly.
        let _ = SetForegroundWindow(hwnd);
        // TPM_RETURNCMD returns the picked ID right here while `actions` still
        // matches the snapshot shown in this menu, avoiding races with background
        // cache updates while the menu is open.
        let selected = TrackPopupMenu(
            hmenu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(hmenu);

        if selected.0 <= 0 {
            return;
        }
        let cmd_id = selected.0 as usize;
        match cmd_id {
            IDM_TRAY_SHOW => apply_preview_mode(hwnd, true),
            IDM_TRAY_HIDE => apply_preview_mode(hwnd, false),
            IDM_TRAY_SHUTDOWN => {
                FULL_SHUTDOWN_FROM_TRAY.store(true, Ordering::SeqCst);
                PostQuitMessage(0);
            }
            _ => {
                if let Some(index) = cmd_id.checked_sub(IDM_TRAY_APP_BASE)
                    && let Some(action) = actions.get(index)
                {
                    let port = HOST_PORT.load(Ordering::Relaxed);
                    if let Err(e) = apps::spawn_viewer(action, port) {
                        log(&format!("Could not open app view: {e:#}"));
                    }
                }
            }
        }
    }
}

/// Apply either ghost-background mode (invisible alpha=1, click-through, hidden from taskbar/Alt+Tab,
/// NOT minimized so DWM + MsTscAx keep rendering DX11 at full speed) or normal interactive preview.
unsafe fn apply_preview_mode(hwnd: HWND, visible: bool) {
    let w = TARGET_WIDTH.load(Ordering::Relaxed).max(320);
    let h = TARGET_HEIGHT.load(Ordering::Relaxed).max(240);

    if visible {
        let style = WINDOW_STYLE(WS_OVERLAPPEDWINDOW.0 | WS_VISIBLE.0);
        let ex_style = WS_EX_APPWINDOW;

        let mut win_rect = RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        };
        unsafe {
            let _ = AdjustWindowRectEx(&mut win_rect, style, false, ex_style);
            // Reset DWM layered alpha to opaque before removing WS_EX_LAYERED, and toggle
            // SW_HIDE -> styles -> SW_SHOW so taskbar/Alt+Tab and DWM surface refresh cleanly.
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            let _ = ShowWindow(hwnd, SW_HIDE);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style.0 as isize);
            SetWindowLongPtrW(hwnd, GWL_STYLE, style.0 as isize);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                60,
                60,
                win_rect.right - win_rect.left,
                win_rect.bottom - win_rect.top,
                SWP_FRAMECHANGED | SWP_SHOWWINDOW,
            );
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            let _ = RedrawWindow(
                Some(hwnd),
                None,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN,
            );
        }
        PREVIEW_VISIBLE.store(true, Ordering::SeqCst);
    } else {
        let style = WINDOW_STYLE(WS_POPUP.0 | WS_VISIBLE.0);
        let ex_style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;

        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style.0 as isize);
            SetWindowLongPtrW(hwnd, GWL_STYLE, style.0 as isize);
            // Alpha = 1 (imperceptible) + WS_EX_TRANSPARENT (click-through) keeps DWM rendering
            // without minimizing or stealing focus/clicks from your main desktop.
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_BOTTOM),
                0,
                0,
                w,
                h,
                SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        PREVIEW_VISIBLE.store(false, Ordering::SeqCst);
    }
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_SIZE => {
                let child_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
                if child_ptr != 0 {
                    let ax_hwnd = HWND(child_ptr as *mut c_void);
                    let mut rc = RECT::default();
                    if GetClientRect(hwnd, &mut rc).is_ok() {
                        let _ =
                            MoveWindow(ax_hwnd, 0, 0, rc.right - rc.left, rc.bottom - rc.top, true);
                    }
                }
                LRESULT(0)
            }
            WM_VINK_PREVIEW_SHOW => {
                apply_preview_mode(hwnd, true);
                LRESULT(1)
            }
            WM_VINK_PREVIEW_HIDE => {
                apply_preview_mode(hwnd, false);
                LRESULT(0)
            }
            WM_VINK_PREVIEW_TOGGLE => {
                let next = !PREVIEW_VISIBLE.load(Ordering::SeqCst);
                apply_preview_mode(hwnd, next);
                LRESULT(if next { 1 } else { 0 })
            }
            WM_VINK_PREVIEW_STATUS => LRESULT(if PREVIEW_VISIBLE.load(Ordering::SeqCst) {
                1
            } else {
                0
            }),
            WM_VINK_TRAY_CALLBACK => {
                let mouse_msg = (lparam.0 & 0xFFFF) as u32;
                match mouse_msg {
                    WM_LBUTTONDBLCLK => {
                        let next = !PREVIEW_VISIBLE.load(Ordering::SeqCst);
                        apply_preview_mode(hwnd, next);
                    }
                    WM_RBUTTONUP => {
                        show_tray_context_menu(hwnd);
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                let cmd_id = wparam.0 & 0xFFFF;
                match cmd_id {
                    IDM_TRAY_SHOW => apply_preview_mode(hwnd, true),
                    IDM_TRAY_HIDE => apply_preview_mode(hwnd, false),
                    IDM_TRAY_SHUTDOWN => {
                        FULL_SHUTDOWN_FROM_TRAY.store(true, Ordering::SeqCst);
                        PostQuitMessage(0);
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                // Closing the window (X button) hides to the system tray instead of killing
                // the Child Session. Use `vink shutdown` (or Tray -> Shutdown) to terminate.
                apply_preview_mode(hwnd, false);
                log(
                    "Window hidden to system tray. Right-click tray icon or run `vink preview show` to restore, or `vink shutdown` to terminate everything.",
                );
                LRESULT(0)
            }
            WM_VINK_FORCE_CLOSE => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            WM_DESTROY => {
                remove_tray_icon(hwnd);
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

pub fn find_running_host_hwnd() -> Option<HWND> {
    unsafe {
        let hwnd = FindWindowW(HOST_WINDOW_CLASS, PCWSTR::null()).ok()?;
        if hwnd.0.is_null() { None } else { Some(hwnd) }
    }
}

/// The process of the running host.
pub fn running_host_pid() -> Option<u32> {
    let hwnd = find_running_host_hwnd()?;
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

/// Closes the running host and waits until it is gone. One that does not
/// answer is ended. The session and its apps stay.
pub fn end_running_host(wait: Duration) -> Result<()> {
    let Some(pid) = running_host_pid() else {
        return Ok(());
    };
    let gone = |wait: Duration| {
        let deadline = Instant::now() + wait;
        while Instant::now() < deadline {
            if running_host_pid() != Some(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    };
    let _ = stop_running_host();
    if gone(wait) {
        return Ok(());
    }
    crate::process::kill_process(Some(pid), None)
        .with_context(|| format!("`vink host` (PID {pid}) does not answer, and did not end"))?;
    if !gone(wait) {
        bail!("`vink host` (PID {pid}) does not end");
    }
    Ok(())
}

pub fn control_preview(action: PreviewAction) -> Result<serde_json::Value> {
    let Some(hwnd) = find_running_host_hwnd() else {
        bail!("No running `vink host` window found. Start it first with `vink host`.");
    };

    let msg = match action {
        PreviewAction::Show => WM_VINK_PREVIEW_SHOW,
        PreviewAction::Hide => WM_VINK_PREVIEW_HIDE,
        PreviewAction::Toggle => WM_VINK_PREVIEW_TOGGLE,
        PreviewAction::Status => WM_VINK_PREVIEW_STATUS,
    };

    if matches!(action, PreviewAction::Show | PreviewAction::Toggle) {
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
        }
    }

    let mut result_val: usize = 0;
    let ok = unsafe {
        SendMessageTimeoutW(
            hwnd,
            msg,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            3_000,
            Some(&mut result_val),
        )
    };
    if ok.0 == 0 {
        bail!("Timed out communicating with running `vink host` window.");
    }

    Ok(serde_json::json!({
        "host_hwnd": hwnd.0 as isize,
        "preview_visible": result_val != 0,
    }))
}

pub fn stop_running_host() -> Result<serde_json::Value> {
    let Some(hwnd) = find_running_host_hwnd() else {
        bail!("No running `vink host` window found.");
    };
    unsafe {
        PostMessageW(Some(hwnd), WM_VINK_FORCE_CLOSE, WPARAM(0), LPARAM(0))
            .context("Failed posting force-close message to vink host window")?;
    }
    Ok(serde_json::json!({
        "host_hwnd": hwnd.0 as isize,
        "closing": true,
    }))
}

pub(super) fn pump_messages_briefly(duration: Duration) {
    let end = Instant::now() + duration;
    let mut msg = MSG::default();
    while Instant::now() < end {
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Registers the host window class and creates the (initially hidden) host
/// window. In background mode it is a 1-alpha click-through popup so DWM keeps
/// rendering the session without it being visible.
pub(super) fn create_host_window(
    width: i32,
    height: i32,
    port: u16,
    background: bool,
) -> Result<HWND> {
    TARGET_WIDTH.store(width, Ordering::Relaxed);
    TARGET_HEIGHT.store(height, Ordering::Relaxed);
    HOST_PORT.store(port, Ordering::Relaxed);
    PREVIEW_VISIBLE.store(!background, Ordering::SeqCst);

    let hinstance = unsafe { GetModuleHandleW(None) }?;
    let big_icon = unsafe { load_embedded_icon(false) };
    let small_icon = unsafe { load_embedded_icon(true) };
    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(host_wnd_proc),
        hInstance: hinstance.into(),
        hIcon: big_icon,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
        lpszClassName: HOST_WINDOW_CLASS,
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wc);
    }

    let title_str = format!("vink Child Session ({width}x{height}) [port {port}]");
    let title_wide: Vec<u16> = title_str.encode_utf16().chain(std::iter::once(0)).collect();

    let (ex_style, style) = if background {
        (
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            WS_POPUP,
        )
    } else {
        (Default::default(), WS_OVERLAPPEDWINDOW)
    };

    let mut win_rect = RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    };
    unsafe {
        let _ = AdjustWindowRectEx(&mut win_rect, style, false, ex_style);
    }
    let init_pos = if background { 0 } else { 40 };

    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            HOST_WINDOW_CLASS,
            PCWSTR(title_wide.as_ptr()),
            style,
            init_pos,
            init_pos,
            win_rect.right - win_rect.left,
            win_rect.bottom - win_rect.top,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
    }
    .context("CreateWindowExW failed for Child Session host window")?;

    unsafe {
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
        if background {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA);
        }
    }
    Ok(hwnd)
}

/// Client-area size for the RDP control (never smaller than the session).
pub(super) fn client_size(hwnd: HWND, width: i32, height: i32) -> (i32, i32) {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    (
        (rc.right - rc.left).max(width),
        (rc.bottom - rc.top).max(height),
    )
}

pub(super) fn show_host_window(hwnd: HWND, background: bool) {
    unsafe {
        if background {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_BOTTOM),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
    }
}

/// Adds the tray icon and routes Ctrl+C to a clean close.
pub(super) fn activate(hwnd: HWND) {
    ACTIVE_HOST_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
    FULL_SHUTDOWN_FROM_TRAY.store(false, Ordering::SeqCst);
    unsafe {
        add_tray_icon(hwnd);
        let _ = SetConsoleCtrlHandler(Some(console_ctrl_handler), true);
    }
}

/// Runs the message loop until the window closes. Returns true when the user
/// chose Shutdown in the tray menu (stop the agent and log the session off).
///
/// `goes_on` runs after each message, and at least every [`TICK_MS`]; the
/// loop ends when it says no.
pub(super) fn run_message_loop(hwnd: HWND, mut goes_on: impl FnMut() -> bool) -> bool {
    let mut msg = MSG::default();
    unsafe { SetTimer(Some(hwnd), TICK_TIMER_ID, TICK_MS, None) };
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if !goes_on() {
            break;
        }
    }
    let _ = unsafe { KillTimer(Some(hwnd), TICK_TIMER_ID) };
    ACTIVE_HOST_HWND.store(0, Ordering::SeqCst);
    FULL_SHUTDOWN_FROM_TRAY.load(Ordering::SeqCst)
}

pub(super) fn destroy(hwnd: HWND) {
    unsafe {
        remove_tray_icon(hwnd);
        let _ = DestroyWindow(hwnd);
    }
}
