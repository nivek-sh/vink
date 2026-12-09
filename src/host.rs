use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RedrawWindow,
};
use windows::Win32::System::Com::{
    DISPATCH_METHOD, DISPATCH_PROPERTYGET, DISPATCH_PROPERTYPUT, DISPPARAMS, EXCEPINFO, IDispatch,
};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Ole::{DISPID_PROPERTYPUT, OleInitialize, OleUninitialize};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AdjustWindowRectEx, AllowSetForegroundWindow, AppendMenuW, BringWindowToTop,
    CS_HREDRAW, CS_VREDRAW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
    DestroyWindow, DispatchMessageW, FindWindowW, GWL_EXSTYLE, GWL_STYLE, GWLP_USERDATA,
    GetClientRect, GetCursorPos, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, HICON,
    HWND_BOTTOM, HWND_NOTOPMOST, HWND_TOPMOST, ICON_BIG, ICON_SMALL, IDC_ARROW, IDI_APPLICATION,
    IMAGE_ICON, LR_DEFAULTCOLOR, LWA_ALPHA, LoadCursorW, LoadIconW, LoadImageW, MF_SEPARATOR,
    MF_STRING, MSG, MoveWindow, PM_REMOVE, PeekMessageW, PostMessageW, PostQuitMessage,
    RegisterClassW, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON, SMTO_ABORTIFHUNG, SW_HIDE,
    SW_RESTORE, SW_SHOW, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW, SendMessageTimeoutW, SendMessageW, SetForegroundWindow,
    SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, ShowWindow, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WINDOW_STYLE, WM_APP,
    WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_LBUTTONDBLCLK, WM_NULL, WM_RBUTTONUP, WM_SETICON, WM_SIZE,
    WNDCLASSW, WS_CHILD, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
};
use windows::core::{BOOL, BSTR, GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, PCWSTR, s, w};

use crate::agent::send_request_with_timeout;
use crate::auth::load_credentials;
use crate::protocol::{AgentRequest, AgentResponse};
use crate::setup::{
    child_session_id, find_user_child_sessions, is_child_sessions_enabled,
    logoff_child_session_safe,
};

const HOST_WINDOW_CLASS: PCWSTR = w!("VinkChildSessionHostWindow");
const WM_VINK_PREVIEW_SHOW: u32 = WM_APP + 1;
const WM_VINK_PREVIEW_HIDE: u32 = WM_APP + 2;
const WM_VINK_PREVIEW_TOGGLE: u32 = WM_APP + 3;
const WM_VINK_PREVIEW_STATUS: u32 = WM_APP + 4;
const WM_VINK_FORCE_CLOSE: u32 = WM_APP + 5;
const WM_VINK_TRAY_CALLBACK: u32 = WM_APP + 10;

const TRAY_ICON_ID: u32 = 1;
const APP_ICON_RES_ID: usize = 1;
const IDM_TRAY_SHOW: usize = 1001;
const IDM_TRAY_HIDE: usize = 1002;
const IDM_TRAY_SHUTDOWN: usize = 1003;

/// COM interface `IMsTscNonScriptable` (`{C1E6743A-41C1-4A74-832A-0DD06C1C7A0E}`).
/// First vtable method after IUnknown is `put_ClearTextPassword(BSTR)`.
#[windows_core::interface("C1E6743A-41C1-4A74-832A-0DD06C1C7A0E")]
unsafe trait IMsTscNonScriptable: IUnknown {
    unsafe fn put_clear_text_password(&self, new_val: *const u16) -> HRESULT;
}

/// COM interface `IMsRdpExtendedSettings` (`{302D8188-0052-4807-806A-362B628F9AC5}`).
/// Inherits directly from `IUnknown`.
#[windows_core::interface("302D8188-0052-4807-806A-362B628F9AC5")]
unsafe trait IMsRdpExtendedSettings: IUnknown {
    unsafe fn put_property(
        &self,
        bstr_property_name: *const u16,
        p_value: *const VARIANT,
    ) -> HRESULT;
    unsafe fn get_property(&self, bstr_property_name: *const u16, p_value: *mut VARIANT)
    -> HRESULT;
}

type FnAtlAxWinInit = unsafe extern "system" fn() -> BOOL;
type FnAtlAxGetControl = unsafe extern "system" fn(hwnd: HWND, pp_unk: *mut *mut c_void) -> HRESULT;

pub struct HostOptions {
    pub width: i32,
    pub height: i32,
    pub port: u16,
    pub background: bool,
    pub audio: bool,
    pub clipboard: bool,
    pub start_agent: bool,
    pub custom_shell: Option<String>,
}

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

unsafe fn load_embedded_icon(small: bool) -> HICON {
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
    let tip: Vec<u16> = "vink Child Session (right-click: Show / Hide / Shutdown)"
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
    unsafe {
        let Ok(hmenu) = CreatePopupMenu() else {
            return;
        };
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
        let _ = TrackPopupMenu(
            hmenu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(hmenu);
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
                eprintln!(
                    "[vink-host] Window hidden to system tray. Right-click tray icon or run `vink preview show` to restore, or `vink shutdown` to terminate everything."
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

fn format_excep_info(ex: &EXCEPINFO) -> String {
    let source = ex.bstrSource.to_string();
    let desc = ex.bstrDescription.to_string();
    format!(
        "scode=0x{:08X}, wCode={}, source='{}', description='{}'",
        ex.scode as u32, ex.wCode, source, desc
    )
}

fn dispatch_id(disp: &IDispatch, name: &str) -> Result<i32> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let ptr = PCWSTR(wide.as_ptr());
    let mut dispid = 0i32;
    unsafe {
        disp.GetIDsOfNames(&GUID::zeroed(), &ptr, 1, 0, &mut dispid)
            .with_context(|| format!("IDispatch::GetIDsOfNames failed for '{name}'"))?;
    }
    Ok(dispid)
}

/// Overwrites a BSTR's characters in place, so a secret does not linger in
/// freed memory.
fn wipe_bstr(b: &BSTR) {
    if !b.is_empty() {
        unsafe { std::ptr::write_bytes(b.as_ptr() as *mut u16, 0, b.len()) };
    }
}

fn dispatch_put(disp: &IDispatch, name: &str, mut value: VARIANT) -> Result<()> {
    dispatch_put_ref(disp, name, &mut value)
}

/// Like `dispatch_put`, but leaves `value` with the caller so it can wipe it.
fn dispatch_put_ref(disp: &IDispatch, name: &str, value: &mut VARIANT) -> Result<()> {
    let dispid = dispatch_id(disp, name)?;
    let mut named_arg = DISPID_PROPERTYPUT;
    let params = DISPPARAMS {
        rgvarg: value,
        rgdispidNamedArgs: &mut named_arg,
        cArgs: 1,
        cNamedArgs: 1,
    };
    let mut excep = EXCEPINFO::default();
    let mut arg_err = 0u32;
    let res = unsafe {
        disp.Invoke(
            dispid,
            &GUID::zeroed(),
            0,
            DISPATCH_PROPERTYPUT,
            &params,
            None,
            Some(&mut excep),
            Some(&mut arg_err),
        )
    };
    if let Err(e) = res {
        bail!(
            "IDispatch::Invoke(PROPERTYPUT) failed for '{name}': {e} [arg_err={arg_err}, {}]",
            format_excep_info(&excep)
        );
    }
    Ok(())
}

fn dispatch_get_object(disp: &IDispatch, name: &str) -> Result<IDispatch> {
    let dispid = dispatch_id(disp, name)?;
    let params = DISPPARAMS::default();
    let mut result = VARIANT::default();
    let mut excep = EXCEPINFO::default();
    let res = unsafe {
        disp.Invoke(
            dispid,
            &GUID::zeroed(),
            0,
            DISPATCH_PROPERTYGET,
            &params,
            Some(&mut result),
            Some(&mut excep),
            None,
        )
    };
    if let Err(e) = res {
        bail!(
            "IDispatch::Invoke(PROPERTYGET) failed for '{name}': {e} [{}]",
            format_excep_info(&excep)
        );
    }
    let out = IDispatch::try_from(&result)
        .with_context(|| format!("Property '{name}' did not return an IDispatch object"))?;
    Ok(out)
}

fn dispatch_call_void(disp: &IDispatch, name: &str) -> Result<()> {
    let dispid = dispatch_id(disp, name)?;
    let params = DISPPARAMS::default();
    let mut excep = EXCEPINFO::default();
    let mut arg_err = 0u32;
    let res = unsafe {
        disp.Invoke(
            dispid,
            &GUID::zeroed(),
            0,
            DISPATCH_METHOD,
            &params,
            None,
            Some(&mut excep),
            Some(&mut arg_err),
        )
    };
    if let Err(e) = res {
        bail!(
            "IDispatch::Invoke(METHOD) failed for '{name}': {e} [arg_err={arg_err}, {}]",
            format_excep_info(&excep)
        );
    }
    Ok(())
}

fn set_extended_bool(ext: &IMsRdpExtendedSettings, name: &str, val: bool) -> Result<()> {
    let bstr = BSTR::from(name);
    let var = VARIANT::from(val);
    let hr = unsafe { ext.put_property(bstr.as_ptr(), &var) };
    drop(bstr);
    hr.ok()
        .with_context(|| format!("IMsRdpExtendedSettings::put_Property('{name}') failed"))?;
    Ok(())
}

fn pump_messages_briefly(duration: Duration) {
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

pub fn run_child_session_host(opts: HostOptions) -> Result<()> {
    if is_child_sessions_enabled() != Some(true) {
        bail!(
            "Windows Child Sessions are NOT enabled yet. Run `vink setup` once in an Administrator PowerShell first."
        );
    }

    if let Some(existing) = find_running_host_hwnd() {
        bail!(
            "A `vink host` instance is already running (HWND={}). Use `vink preview show` to view it or `vink host-stop` to close it.",
            existing.0 as isize
        );
    }

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        OleInitialize(None).context("OleInitialize(STA) failed")?;
    }

    let run_res = run_host_inner(&opts);

    unsafe {
        OleUninitialize();
    }
    run_res
}

fn run_host_inner(opts: &HostOptions) -> Result<()> {
    TARGET_WIDTH.store(opts.width, Ordering::Relaxed);
    TARGET_HEIGHT.store(opts.height, Ordering::Relaxed);
    PREVIEW_VISIBLE.store(!opts.background, Ordering::SeqCst);

    let atl = unsafe { LoadLibraryW(w!("atl.dll")) }
        .context("Failed to load C:\\Windows\\System32\\atl.dll")?;
    let atl_init: FnAtlAxWinInit = unsafe {
        let p = GetProcAddress(atl, s!("AtlAxWinInit"))
            .context("AtlAxWinInit export not found in atl.dll")?;
        std::mem::transmute(p)
    };
    let atl_get_control: FnAtlAxGetControl = unsafe {
        let p = GetProcAddress(atl, s!("AtlAxGetControl"))
            .context("AtlAxGetControl export not found in atl.dll")?;
        std::mem::transmute(p)
    };

    if !unsafe { atl_init() }.as_bool() {
        bail!("AtlAxWinInit failed");
    }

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

    let title_str = format!(
        "vink Child Session ({}x{}) [port {}]",
        opts.width, opts.height, opts.port
    );
    let title_wide: Vec<u16> = title_str.encode_utf16().chain(std::iter::once(0)).collect();

    let (ex_style, style, show_cmd) = if opts.background {
        (
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            WS_POPUP,
            SW_SHOWNOACTIVATE,
        )
    } else {
        (Default::default(), WS_OVERLAPPEDWINDOW, SW_SHOW)
    };

    let mut win_rect = RECT {
        left: 0,
        top: 0,
        right: opts.width,
        bottom: opts.height,
    };
    unsafe {
        let _ = AdjustWindowRectEx(&mut win_rect, style, false, ex_style);
    }
    let outer_w = win_rect.right - win_rect.left;
    let outer_h = win_rect.bottom - win_rect.top;
    let init_pos = if opts.background { 0 } else { 40 };

    let parent_hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            HOST_WINDOW_CLASS,
            PCWSTR(title_wide.as_ptr()),
            style,
            init_pos,
            init_pos,
            outer_w,
            outer_h,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
    }
    .context("CreateWindowExW failed for Child Session host window")?;

    unsafe {
        let _ = SendMessageW(
            parent_hwnd,
            WM_SETICON,
            Some(WPARAM(ICON_BIG as usize)),
            Some(LPARAM(big_icon.0 as isize)),
        );
        let _ = SendMessageW(
            parent_hwnd,
            WM_SETICON,
            Some(WPARAM(ICON_SMALL as usize)),
            Some(LPARAM(small_icon.0 as isize)),
        );
    }

    if opts.background {
        unsafe {
            let _ = SetLayeredWindowAttributes(parent_hwnd, COLORREF(0), 1, LWA_ALPHA);
        }
    }

    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(parent_hwnd, &mut rc);
    }
    let client_w = (rc.right - rc.left).max(opts.width);
    let client_h = (rc.bottom - rc.top).max(opts.height);

    let candidates = [
        (
            "{A0C63C30-F08D-4AB4-907C-34905D770C7D}",
            "MsRdpClient10NotSafeForScripting",
        ),
        (
            "{8B918B82-7985-4C24-89DF-C33AD2BBFBCD}",
            "MsRdpClient9NotSafeForScripting",
        ),
        (
            "{A3BC03A0-041D-42E3-AD22-882B7865C9C5}",
            "MsTscAx.MsTscAx.9",
        ),
    ];

    let mut control_ptr: *mut c_void = std::ptr::null_mut();
    let mut chosen_label = "";

    for (clsid_str, label) in candidates {
        let clsid_wide: Vec<u16> = clsid_str.encode_utf16().chain(std::iter::once(0)).collect();
        let Ok(ax_hwnd) = (unsafe {
            CreateWindowExW(
                Default::default(),
                w!("AtlAxWin"),
                PCWSTR(clsid_wide.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                client_w,
                client_h,
                Some(parent_hwnd),
                None,
                Some(hinstance.into()),
                None,
            )
        }) else {
            continue;
        };

        let mut ptr: *mut c_void = std::ptr::null_mut();
        let hr = unsafe { atl_get_control(ax_hwnd, &mut ptr) };
        if hr.is_ok() && !ptr.is_null() {
            unsafe {
                SetWindowLongPtrW(parent_hwnd, GWLP_USERDATA, ax_hwnd.0 as isize);
            }
            control_ptr = ptr;
            chosen_label = label;
            break;
        }
    }

    if control_ptr.is_null() {
        bail!("Failed to create MsTscAx ActiveX child window via AtlAxWin");
    }
    eprintln!("[vink-host] Created RDP ActiveX control: {chosen_label}");

    let unk = unsafe { IUnknown::from_raw(control_ptr) };
    let disp: IDispatch = unk.cast().context("Failed to query IDispatch on MsTscAx")?;
    let ext: IMsRdpExtendedSettings = unk
        .cast()
        .context("Failed to query IMsRdpExtendedSettings on MsTscAx")?;

    unsafe {
        let _ = ShowWindow(parent_hwnd, show_cmd);
        if opts.background {
            let _ = SetWindowPos(
                parent_hwnd,
                Some(HWND_BOTTOM),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
    pump_messages_briefly(Duration::from_millis(120));

    dispatch_put(&disp, "Server", VARIANT::from(BSTR::from("localhost")))?;
    dispatch_put(&disp, "DesktopWidth", VARIANT::from(opts.width))?;
    dispatch_put(&disp, "DesktopHeight", VARIANT::from(opts.height))?;
    dispatch_put(&disp, "ColorDepth", VARIANT::from(32i32))?;

    let saved_creds = load_credentials();
    if let Some(creds) = &saved_creds {
        let (domain, user) = creds.split_domain_user();
        if let Some(dom) = domain {
            let _ = dispatch_put(&disp, "Domain", VARIANT::from(BSTR::from(dom)));
        }
        if let Err(e) = dispatch_put(&disp, "UserName", VARIANT::from(BSTR::from(user))) {
            eprintln!("[vink-host] Warning: could not set UserName: {e}");
        }
        eprintln!(
            "[vink-host] Loaded saved credentials for '{}' from Windows Credential Manager",
            creds.user
        );
    }

    if let Ok(adv) = dispatch_get_object(&disp, "AdvancedSettings9")
        .or_else(|_| dispatch_get_object(&disp, "AdvancedSettings7"))
        .or_else(|_| dispatch_get_object(&disp, "AdvancedSettings2"))
        .or_else(|_| dispatch_get_object(&disp, "AdvancedSettings"))
    {
        if let Err(e) = dispatch_put(&adv, "EnableCredSspSupport", VARIANT::from(true)) {
            eprintln!("[vink-host] Warning: EnableCredSspSupport failed: {e}");
        }
        if let Some(creds) = &saved_creds {
            let pass_bstr = BSTR::from(creds.password.as_str());
            let mut pass_variant = VARIANT::from(pass_bstr.clone());
            let adv_ok = dispatch_put_ref(&adv, "ClearTextPassword", &mut pass_variant).is_ok();
            // The control keeps its own copy; wipe ours before they are freed.
            wipe_bstr(unsafe { &pass_variant.Anonymous.Anonymous.Anonymous.bstrVal });
            if !adv_ok && let Ok(non_script) = unk.cast::<IMsTscNonScriptable>() {
                let hr = unsafe { non_script.put_clear_text_password(pass_bstr.as_ptr()) };
                if hr.is_err() {
                    eprintln!(
                        "[vink-host] Warning: IMsTscNonScriptable::ClearTextPassword failed: {hr:?}"
                    );
                }
            }
            wipe_bstr(&pass_bstr);
        }
        let _ = dispatch_put(&adv, "NetworkConnectionType", VARIANT::from(6i32));
        let _ = dispatch_put(&adv, "Compress", VARIANT::from(0i32));
        let _ = dispatch_put(&adv, "DisplayConnectionBar", VARIANT::from(false));
        let _ = dispatch_put(&adv, "SmartSizing", VARIANT::from(true));
        let _ = dispatch_put(&adv, "RedirectClipboard", VARIANT::from(opts.clipboard));
        let _ = dispatch_put(&adv, "RedirectPrinters", VARIANT::from(false));
    }

    set_extended_bool(&ext, "ConnectToChildSession", true)?;

    let start_program = if let Some(custom) = &opts.custom_shell {
        Some(custom.clone())
    } else if opts.start_agent {
        let exe = std::env::current_exe().context("Could not locate current vink.exe path")?;
        Some(format!("\"{}\" agent --port {}", exe.display(), opts.port))
    } else {
        None
    };

    if let Ok(sec) = dispatch_get_object(&disp, "SecuredSettings2")
        .or_else(|_| dispatch_get_object(&disp, "SecuredSettings"))
    {
        let audio_mode = if opts.audio { 0i32 } else { 2i32 };
        if let Err(e) = dispatch_put(&sec, "AudioRedirectionMode", VARIANT::from(audio_mode)) {
            eprintln!("[vink-host] Warning: AudioRedirectionMode failed: {e}");
        } else {
            eprintln!(
                "[vink-host] Audio redirection: {}",
                if opts.audio {
                    "enabled (host speakers)"
                } else {
                    "muted (use --audio to enable)"
                }
            );
        }

        if let Some(cmd) = &start_program {
            match dispatch_put(
                &sec,
                "StartProgram",
                VARIANT::from(BSTR::from(cmd.as_str())),
            ) {
                Ok(()) => eprintln!("[vink-host] Configured StartProgram: {cmd}"),
                Err(e) => eprintln!("[vink-host] Warning: could not set StartProgram: {e}"),
            }
            if let Ok(exe) = std::env::current_exe()
                && let Some(dir) = exe.parent()
            {
                let _ = dispatch_put(
                    &sec,
                    "WorkDir",
                    VARIANT::from(BSTR::from(dir.to_string_lossy().as_ref())),
                );
            }
        }
    }

    ACTIVE_HOST_HWND.store(parent_hwnd.0 as isize, Ordering::SeqCst);
    FULL_SHUTDOWN_FROM_TRAY.store(false, Ordering::SeqCst);
    unsafe {
        add_tray_icon(parent_hwnd);
        let _ = SetConsoleCtrlHandler(Some(console_ctrl_handler), true);
    }

    eprintln!(
        "[vink-host] Connecting to Windows Child Session ({}x{}, background={})...",
        opts.width, opts.height, opts.background
    );
    eprintln!(
        "[vink-host] System tray icon active (closing the window hides to tray; use `vink shutdown` or Tray -> Shutdown to terminate)."
    );
    dispatch_call_void(&disp, "Connect")?;

    let stop_monitor = Arc::new(AtomicBool::new(false));
    let stop_flag = stop_monitor.clone();
    let monitor_port = opts.port;
    let _monitor_handle = std::thread::spawn(move || {
        let started = Instant::now();
        let mut reported_sid: Option<u32> = None;
        let mut reported_agent = false;
        let mut warned_no_agent = false;

        while !stop_flag.load(Ordering::Relaxed) {
            if reported_sid.is_none()
                && let Some(sid) = child_session_id()
            {
                reported_sid = Some(sid);
                eprintln!("[vink-host] Child Session ACTIVE! Session ID = {sid}");
            }

            if !reported_agent {
                if let Ok(AgentResponse::Ok { data }) = send_request_with_timeout(
                    monitor_port,
                    &AgentRequest::Status,
                    Duration::from_millis(350),
                ) {
                    reported_agent = true;
                    eprintln!(
                        "[vink-host] vink-agent ONLINE inside Child Session (instance {monitor_port})!"
                    );
                    eprintln!(
                        "[vink-host] Agent status: {}",
                        serde_json::to_string_pretty(&data).unwrap_or_default()
                    );
                } else if !warned_no_agent && started.elapsed() >= Duration::from_secs(10) {
                    warned_no_agent = true;
                    eprintln!(
                        "[vink-host] Notice: Child Session is open, but vink-agent is not running yet."
                    );
                    eprintln!(
                        "[vink-host] Tip: Run `vink autostart install --elevated` once as Admin so vink-agent starts automatically."
                    );
                }
            }

            for _ in 0..10 {
                if stop_flag.load(Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    });

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    stop_monitor.store(true, Ordering::SeqCst);
    ACTIVE_HOST_HWND.store(0, Ordering::SeqCst);
    let do_full_shutdown = FULL_SHUTDOWN_FROM_TRAY.load(Ordering::SeqCst);
    let active_sid = child_session_id();

    if do_full_shutdown {
        let _ = send_request_with_timeout(
            opts.port,
            &AgentRequest::Shutdown,
            Duration::from_millis(500),
        );
    }

    eprintln!("[vink-host] Closing Child Session...");
    let _ = dispatch_call_void(&disp, "Disconnect");
    pump_messages_briefly(Duration::from_millis(200));

    drop(disp);
    drop(ext);
    drop(unk);

    unsafe {
        remove_tray_icon(parent_hwnd);
        let _ = DestroyWindow(parent_hwnd);
    }

    if do_full_shutdown {
        std::thread::sleep(Duration::from_millis(300));
        let mut sids = find_user_child_sessions();
        if let Some(sid) = active_sid
            && !sids.contains(&sid)
        {
            sids.push(sid);
        }
        for sid in sids {
            if let Err(e) = logoff_child_session_safe(sid) {
                eprintln!("[vink-host] Warning: logoff session {sid} failed: {e:#}");
            } else {
                eprintln!("[vink-host] Logged off Child Session {sid}.");
            }
        }
    }

    eprintln!("[vink-host] Host closed; Child Session disconnected.");
    Ok(())
}
