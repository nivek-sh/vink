#![allow(non_snake_case, non_camel_case_types, clippy::upper_case_acronyms)]

mod early;
mod files;
mod hook;
mod input_hooks;
// The agent uses the other half.
#[allow(dead_code)]
mod input_shm;
mod instance;
mod programs;
mod xinput;

use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::Write;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};

use hook::install_inline_hook;

type BOOL = i32;
type DWORD = u32;
type UINT = u32;
type HANDLE = *mut c_void;
type HMODULE = *mut c_void;
type LPVOID = *mut c_void;
type LPCVOID = *const c_void;
type LPCSTR = *const u8;
type LPCWSTR = *const u16;
type LPWSTR = *mut u16;

const DLL_PROCESS_ATTACH: DWORD = 1;
const PAGE_READWRITE: DWORD = 0x04;
const MEM_COMMIT: DWORD = 0x1000;
const MEM_RESERVE: DWORD = 0x2000;
const MEM_RELEASE: DWORD = 0x8000;
const CREATE_SUSPENDED: DWORD = 0x0000_0004;
const LIST_MODULES_64BIT: DWORD = 0x02;

const SM_REMOTESESSION: i32 = 0x1000;
const SM_REMOTECONTROL: i32 = 0x2001;
const WTS_CLIENT_PROTOCOL_TYPE: u32 = 16;

/// Feature bitmask passed as `lpParameter` to `VinkShimInit`.
/// Zero defaults to `SHIM_FLAG_HIDE_RDP` for direct callers.
pub const SHIM_FLAG_HIDE_RDP: usize = 1 << 0;
pub const SHIM_FLAG_XINPUT: usize = 1 << 1;
/// Apply the instance in `VINK_INSTANCE`, or hide the instances from a copy
/// without one (see `instance.rs`).
pub const SHIM_FLAG_INSTANCE: usize = 1 << 2;
/// Give the app its own keyboard and mouse (see `input_hooks.rs`).
pub const SHIM_FLAG_INPUT: usize = 1 << 3;
/// Start the instance's own versions of programs (see `programs.rs`).
pub const SHIM_FLAG_OWN_PROGRAMS: usize = 1 << 4;

#[repr(C)]
struct PROCESS_INFORMATION {
    hProcess: HANDLE,
    hThread: HANDLE,
    dwProcessId: DWORD,
    dwThreadId: DWORD,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn DisableThreadLibraryCalls(hLibModule: HMODULE) -> BOOL;
    fn GetModuleHandleA(lpModuleName: LPCSTR) -> HMODULE;
    fn GetProcAddress(hModule: HMODULE, lpProcName: LPCSTR) -> LPVOID;
    fn GetModuleFileNameW(hModule: HMODULE, lpFilename: LPWSTR, nSize: DWORD) -> DWORD;
    fn GetCurrentProcessId() -> DWORD;
    fn VirtualAllocEx(
        hProcess: HANDLE,
        lpAddress: LPVOID,
        dwSize: usize,
        flAllocationType: DWORD,
        flProtect: DWORD,
    ) -> LPVOID;
    fn VirtualFreeEx(hProcess: HANDLE, lpAddress: LPVOID, dwSize: usize, dwFreeType: DWORD)
    -> BOOL;
    fn WriteProcessMemory(
        hProcess: HANDLE,
        lpBaseAddress: LPVOID,
        lpBuffer: LPCVOID,
        nSize: usize,
        lpNumberOfBytesWritten: *mut usize,
    ) -> BOOL;
    fn CreateRemoteThread(
        hProcess: HANDLE,
        lpThreadAttributes: LPVOID,
        dwStackSize: usize,
        lpStartAddress: LPVOID,
        lpParameter: LPVOID,
        dwCreationFlags: DWORD,
        lpThreadId: *mut DWORD,
    ) -> HANDLE;
    fn WaitForSingleObject(hHandle: HANDLE, dwMilliseconds: DWORD) -> DWORD;
    fn ResumeThread(hThread: HANDLE) -> DWORD;
    fn CloseHandle(hObject: HANDLE) -> BOOL;
    fn IsWow64Process(hProcess: HANDLE, Wow64Process: *mut BOOL) -> BOOL;
    fn SetEnvironmentVariableW(lpName: LPCWSTR, lpValue: LPCWSTR) -> BOOL;
    fn LoadLibraryA(lpLibFileName: LPCSTR) -> HMODULE;
    fn K32EnumProcessModulesEx(
        hProcess: HANDLE,
        lphModule: *mut HMODULE,
        cb: DWORD,
        lpcbNeeded: *mut DWORD,
        dwFilterFlag: DWORD,
    ) -> BOOL;
    fn K32GetModuleBaseNameW(
        hProcess: HANDLE,
        hModule: HMODULE,
        lpBaseName: LPWSTR,
        nSize: DWORD,
    ) -> DWORD;
}

type FnGetSystemMetrics = unsafe extern "system" fn(i32) -> i32;
type FnGetSystemMetricsForDpi = unsafe extern "system" fn(i32, UINT) -> i32;
type FnCreateProcessInternalW = unsafe extern "system" fn(
    HANDLE,
    LPCWSTR,
    LPWSTR,
    LPVOID,
    LPVOID,
    BOOL,
    DWORD,
    LPVOID,
    LPCWSTR,
    LPVOID,
    *mut PROCESS_INFORMATION,
    *mut HANDLE,
) -> BOOL;
type FnWtsQuerySessionInfo =
    unsafe extern "system" fn(HANDLE, DWORD, u32, *mut *mut u8, *mut DWORD) -> BOOL;

static SELF_MODULE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static ENABLED_FLAGS: AtomicUsize = AtomicUsize::new(0);
static HOOKED_HIDE_RDP: AtomicBool = AtomicBool::new(false);
static HOOKED_CREATE_PROCESS: AtomicBool = AtomicBool::new(false);

static ORIG_GET_SYSTEM_METRICS: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_SYSTEM_METRICS_FOR_DPI: AtomicUsize = AtomicUsize::new(0);
static ORIG_CREATE_PROCESS_INTERNAL_W: AtomicUsize = AtomicUsize::new(0);
static ORIG_WTS_QUERY_W: AtomicUsize = AtomicUsize::new(0);
static ORIG_WTS_QUERY_A: AtomicUsize = AtomicUsize::new(0);
static LOGGED_GSM_HIT: AtomicBool = AtomicBool::new(false);

fn current_exe_name() -> String {
    let mut buf = [0u16; 512];
    let len = unsafe { GetModuleFileNameW(null_mut(), buf.as_mut_ptr(), buf.len() as u32) };
    if len == 0 {
        return "unknown".into();
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    full.rsplit('\\').next().unwrap_or(&full).to_string()
}

pub(crate) fn shim_log(msg: &str) {
    // Logging is opt-in (set VINK_SHIM_LOG=1) to avoid growing %TEMP%\vink_shim.log during normal runs.
    if std::env::var("VINK_SHIM_LOG").ok().as_deref() != Some("1") {
        return;
    }
    let Ok(temp) = std::env::var("TEMP") else {
        return;
    };
    let path = format!("{temp}\\vink_shim.log");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let pid = unsafe { GetCurrentProcessId() };
        let exe = current_exe_name();
        let _ = writeln!(f, "[pid={pid} exe={exe}] {msg}");
    }
}

unsafe extern "system" fn hooked_get_system_metrics(n_index: i32) -> i32 {
    if n_index == SM_REMOTESESSION || n_index == SM_REMOTECONTROL {
        if !LOGGED_GSM_HIT.swap(true, Ordering::Relaxed) {
            shim_log(&format!("GetSystemMetrics(0x{n_index:X}) -> 0"));
        }
        return 0;
    }
    let orig = ORIG_GET_SYSTEM_METRICS.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnGetSystemMetrics = unsafe { std::mem::transmute(orig) };
        return unsafe { f(n_index) };
    }
    0
}

unsafe extern "system" fn hooked_get_system_metrics_for_dpi(n_index: i32, dpi: UINT) -> i32 {
    if n_index == SM_REMOTESESSION || n_index == SM_REMOTECONTROL {
        return 0;
    }
    let orig = ORIG_GET_SYSTEM_METRICS_FOR_DPI.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnGetSystemMetricsForDpi = unsafe { std::mem::transmute(orig) };
        return unsafe { f(n_index, dpi) };
    }
    0
}

unsafe extern "system" fn hooked_wts_query_w(
    h_server: HANDLE,
    session_id: DWORD,
    info_class: u32,
    pp_buffer: *mut *mut u8,
    p_bytes: *mut DWORD,
) -> BOOL {
    let orig = ORIG_WTS_QUERY_W.load(Ordering::Acquire);
    if orig == 0 {
        return 0;
    }
    let f: FnWtsQuerySessionInfo = unsafe { std::mem::transmute(orig) };
    let ok = unsafe { f(h_server, session_id, info_class, pp_buffer, p_bytes) };
    if ok != 0
        && info_class == WTS_CLIENT_PROTOCOL_TYPE
        && !pp_buffer.is_null()
        && !p_bytes.is_null()
    {
        let buf = unsafe { *pp_buffer };
        let bytes = unsafe { *p_bytes };
        if !buf.is_null() && bytes >= 2 {
            unsafe {
                *(buf as *mut u16) = 0; // WTS_PROTOCOL_TYPE_CONSOLE
            }
            shim_log("WTSQuerySessionInformationW(WTSClientProtocolType) -> 0");
        }
    }
    ok
}

unsafe extern "system" fn hooked_wts_query_a(
    h_server: HANDLE,
    session_id: DWORD,
    info_class: u32,
    pp_buffer: *mut *mut u8,
    p_bytes: *mut DWORD,
) -> BOOL {
    let orig = ORIG_WTS_QUERY_A.load(Ordering::Acquire);
    if orig == 0 {
        return 0;
    }
    let f: FnWtsQuerySessionInfo = unsafe { std::mem::transmute(orig) };
    let ok = unsafe { f(h_server, session_id, info_class, pp_buffer, p_bytes) };
    if ok != 0
        && info_class == WTS_CLIENT_PROTOCOL_TYPE
        && !pp_buffer.is_null()
        && !p_bytes.is_null()
    {
        let buf = unsafe { *pp_buffer };
        let bytes = unsafe { *p_bytes };
        if !buf.is_null() && bytes >= 2 {
            unsafe {
                *(buf as *mut u16) = 0; // WTS_PROTOCOL_TYPE_CONSOLE
            }
            shim_log("WTSQuerySessionInformationA(WTSClientProtocolType) -> 0");
        }
    }
    ok
}

/// Find the 64-bit base address of `target_file_name` inside `h_process`.
unsafe fn find_remote_module_base(h_process: HANDLE, target_file_name: &str) -> Option<usize> {
    let mut modules = vec![null_mut(); 256];
    let mut needed: DWORD = 0;
    let ok = unsafe {
        K32EnumProcessModulesEx(
            h_process,
            modules.as_mut_ptr(),
            (modules.len() * std::mem::size_of::<HMODULE>()) as DWORD,
            &mut needed,
            LIST_MODULES_64BIT,
        )
    };
    if ok == 0 {
        return None;
    }
    let count = (needed as usize / std::mem::size_of::<HMODULE>()).min(modules.len());
    let mut name_buf = [0u16; 260];
    for &hmod in &modules[..count] {
        if hmod.is_null() {
            continue;
        }
        let len = unsafe {
            K32GetModuleBaseNameW(
                h_process,
                hmod,
                name_buf.as_mut_ptr(),
                name_buf.len() as u32,
            )
        };
        if len > 0 {
            let name = String::from_utf16_lossy(&name_buf[..len as usize]);
            if name.eq_ignore_ascii_case(target_file_name) {
                return Some(hmod as usize);
            }
        }
    }
    None
}

unsafe fn inject_self_into_child(h_process: HANDLE, child_pid: DWORD) {
    let mut is_wow64: BOOL = 0;
    if unsafe { IsWow64Process(h_process, &mut is_wow64) } != 0 && is_wow64 != 0 {
        shim_log(&format!("Skip propagate to 32-bit child pid={child_pid}"));
        return;
    }

    let self_mod = SELF_MODULE.load(Ordering::Acquire);
    if self_mod.is_null() {
        return;
    }

    let mut path_buf = [0u16; 1024];
    let len = unsafe { GetModuleFileNameW(self_mod, path_buf.as_mut_ptr(), path_buf.len() as u32) };
    if len == 0 || (len as usize) >= path_buf.len() {
        return;
    }
    let full_path = String::from_utf16_lossy(&path_buf[..len as usize]);
    let file_name = full_path.rsplit('\\').next().unwrap_or(&full_path);

    let first = if files::active() {
        // What it imports comes from the instance as well.
        let folder = instance::exe_path(child_pid)
            .and_then(|exe| exe.rsplit_once('\\').map(|(folder, _)| folder.to_string()));
        let own = |dll: &str| files::own_version(&format!("{}\\{dll}", folder.as_ref()?));
        // SAFETY: the child was just created, suspended.
        unsafe { early::load_first(h_process, &full_path, "VinkShimInit", own) }
            .inspect_err(|e| shim_log(&format!("child pid={child_pid} loads its DLLs first: {e}")))
            .ok()
    } else {
        None
    };

    let bytes_len = ((len as usize) + 1) * std::mem::size_of::<u16>();
    let remote_mem = unsafe {
        VirtualAllocEx(
            h_process,
            null_mut(),
            bytes_len,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        )
    };
    if remote_mem.is_null() {
        shim_log(&format!("VirtualAllocEx failed for child pid={child_pid}"));
        return;
    }

    let mut written = 0usize;
    let ok = unsafe {
        WriteProcessMemory(
            h_process,
            remote_mem,
            path_buf.as_ptr().cast(),
            bytes_len,
            &mut written,
        )
    };
    if ok == 0 {
        unsafe {
            VirtualFreeEx(h_process, remote_mem, 0, MEM_RELEASE);
        }
        return;
    }

    let k32 = unsafe { GetModuleHandleA(c"kernel32.dll".as_ptr().cast()) };
    let load_lib = unsafe { GetProcAddress(k32, c"LoadLibraryW".as_ptr().cast()) };
    let mut loaded = false;
    if !load_lib.is_null() {
        let h_thread = unsafe {
            CreateRemoteThread(
                h_process,
                null_mut(),
                0,
                load_lib,
                remote_mem,
                0,
                null_mut(),
            )
        };
        if !h_thread.is_null() {
            unsafe {
                WaitForSingleObject(h_thread, 5_000);
                CloseHandle(h_thread);
            }
            loaded = true;
        }
    }

    unsafe {
        VirtualFreeEx(h_process, remote_mem, 0, MEM_RELEASE);
    }
    if let Some(first) = first {
        first.restore();
    }

    if !loaded {
        return;
    }

    // Run VinkShimInit in the child outside loader lock, before ResumeThread.
    let init_rva = (VinkShimInit as *const () as usize).saturating_sub(self_mod as usize);
    if let Some(remote_base) = unsafe { find_remote_module_base(h_process, file_name) } {
        let remote_init = (remote_base + init_rva) as LPVOID;
        let flags = ENABLED_FLAGS.load(Ordering::Acquire);
        let h_init = unsafe {
            CreateRemoteThread(
                h_process,
                null_mut(),
                0,
                remote_init,
                flags as LPVOID,
                0,
                null_mut(),
            )
        };
        if !h_init.is_null() {
            unsafe {
                WaitForSingleObject(h_init, 5_000);
                CloseHandle(h_init);
            }
            shim_log(&format!(
                "Propagated and initialized vink_shim.dll in child pid={child_pid} (flags=0x{flags:x})"
            ));
        }
    } else {
        shim_log(&format!(
            "Loaded vink_shim.dll in child pid={child_pid} but could not locate remote base for VinkShimInit"
        ));
    }
}

/// The text at `at`, if any.
///
/// # Safety
///
/// `at` is null or a text that ends in a zero.
unsafe fn text_at(at: LPCWSTR) -> Option<String> {
    if at.is_null() {
        return None;
    }
    // SAFETY: as above.
    let text = unsafe {
        let len = (0..).take_while(|&i| *at.add(i) != 0).count();
        std::slice::from_raw_parts(at, len)
    };
    Some(String::from_utf16_lossy(text))
}

unsafe extern "system" fn hooked_create_process_internal_w(
    user_token: HANDLE,
    app: LPCWSTR,
    cmd: LPWSTR,
    proc_attr: LPVOID,
    thread_attr: LPVOID,
    inherit: BOOL,
    flags: DWORD,
    env: LPVOID,
    cwd: LPCWSTR,
    si: LPVOID,
    pi: *mut PROCESS_INFORMATION,
    new_token: *mut HANDLE,
) -> BOOL {
    let orig = ORIG_CREATE_PROCESS_INTERNAL_W.load(Ordering::Acquire);
    if orig == 0 {
        return 0;
    }
    let f: FnCreateProcessInternalW = unsafe { std::mem::transmute(orig) };
    let caller_suspended = (flags & CREATE_SUSPENDED) != 0;
    let own = (ENABLED_FLAGS.load(Ordering::Acquire) & SHIM_FLAG_OWN_PROGRAMS != 0)
        .then(|| unsafe { programs::find(text_at(app).as_deref(), text_at(cmd).as_deref()) })
        .flatten();
    let stored: Option<Vec<u16>> = own
        .as_ref()
        .map(|own| own.stored.encode_utf16().chain([0]).collect());
    let ok = unsafe {
        f(
            user_token,
            stored.as_ref().map_or(app, |path| path.as_ptr()),
            cmd,
            proc_attr,
            thread_attr,
            inherit,
            flags | CREATE_SUSPENDED,
            env,
            cwd,
            si,
            pi,
            new_token,
        )
    };
    if ok != 0 && !pi.is_null() {
        let info = unsafe { &*pi };
        if !info.hProcess.is_null() {
            if let Some(own) = &own
                // SAFETY: just created, and suspended.
                && let Err(e) = unsafe { early::run_as(info.hProcess, &own.original) }
            {
                shim_log(&format!(
                    "child pid={} runs from {}: {e}",
                    info.dwProcessId, own.stored
                ));
            }
            unsafe { inject_self_into_child(info.hProcess, info.dwProcessId) };
        }
        if !caller_suspended && !info.hThread.is_null() {
            unsafe { ResumeThread(info.hThread) };
        }
    }
    ok
}

unsafe fn install_create_process_hook() -> bool {
    if HOOKED_CREATE_PROCESS.swap(true, Ordering::AcqRel) {
        return ORIG_CREATE_PROCESS_INTERNAL_W.load(Ordering::Acquire) != 0;
    }
    let kb_mod = unsafe { GetModuleHandleA(c"kernelbase.dll".as_ptr().cast()) };
    if !kb_mod.is_null() {
        let cpi = unsafe { GetProcAddress(kb_mod, c"CreateProcessInternalW".as_ptr().cast()) };
        if let Some(tramp) = unsafe {
            install_inline_hook(cpi, hooked_create_process_internal_w as *const () as usize)
        } {
            ORIG_CREATE_PROCESS_INTERNAL_W.store(tramp, Ordering::Release);
            return true;
        }
    }
    false
}

unsafe fn install_hide_rdp_hooks() -> (bool, bool) {
    if HOOKED_HIDE_RDP.swap(true, Ordering::AcqRel) {
        return (
            ORIG_GET_SYSTEM_METRICS.load(Ordering::Acquire) != 0,
            ORIG_WTS_QUERY_W.load(Ordering::Acquire) != 0,
        );
    }

    let key: Vec<u16> = "SESSIONNAME\0".encode_utf16().collect();
    let val: Vec<u16> = "Console\0".encode_utf16().collect();
    unsafe {
        let _ = SetEnvironmentVariableW(key.as_ptr(), val.as_ptr());
    }

    let mut gsm_ok = false;
    let mut wts_ok = false;

    // Outside DllMain we can safely load user32.dll and wtsapi32.dll if they
    // are not yet mapped in the target process.
    let mut u32_mod = unsafe { GetModuleHandleA(c"user32.dll".as_ptr().cast()) };
    if u32_mod.is_null() {
        u32_mod = unsafe { LoadLibraryA(c"user32.dll".as_ptr().cast()) };
    }
    if !u32_mod.is_null() {
        let gsm = unsafe { GetProcAddress(u32_mod, c"GetSystemMetrics".as_ptr().cast()) };
        if let Some(tramp) =
            unsafe { install_inline_hook(gsm, hooked_get_system_metrics as *const () as usize) }
        {
            ORIG_GET_SYSTEM_METRICS.store(tramp, Ordering::Release);
            gsm_ok = true;
        }

        let gsm_dpi = unsafe { GetProcAddress(u32_mod, c"GetSystemMetricsForDpi".as_ptr().cast()) };
        if let Some(tramp) = unsafe {
            install_inline_hook(
                gsm_dpi,
                hooked_get_system_metrics_for_dpi as *const () as usize,
            )
        } {
            ORIG_GET_SYSTEM_METRICS_FOR_DPI.store(tramp, Ordering::Release);
        }
    }

    let mut wts_mod = unsafe { GetModuleHandleA(c"wtsapi32.dll".as_ptr().cast()) };
    if wts_mod.is_null() {
        wts_mod = unsafe { LoadLibraryA(c"wtsapi32.dll".as_ptr().cast()) };
    }
    if !wts_mod.is_null() {
        let qw = unsafe { GetProcAddress(wts_mod, c"WTSQuerySessionInformationW".as_ptr().cast()) };
        if let Some(tramp) =
            unsafe { install_inline_hook(qw, hooked_wts_query_w as *const () as usize) }
        {
            ORIG_WTS_QUERY_W.store(tramp, Ordering::Release);
            wts_ok = true;
        }
        let qa = unsafe { GetProcAddress(wts_mod, c"WTSQuerySessionInformationA".as_ptr().cast()) };
        if let Some(tramp) =
            unsafe { install_inline_hook(qa, hooked_wts_query_a as *const () as usize) }
        {
            ORIG_WTS_QUERY_A.store(tramp, Ordering::Release);
            wts_ok = true;
        }
    }

    (gsm_ok, wts_ok)
}

/// Explicit initialization entry point invoked via `CreateRemoteThread` AFTER
/// `LoadLibraryW` completes (outside the Windows loader lock) and BEFORE the
/// target process's main thread is resumed.
///
/// `param` is a `SHIM_FLAG_*` bitmask cast to `LPVOID` (`0` defaults to
/// `SHIM_FLAG_HIDE_RDP`). Returns `1` on success.
///
/// # Safety
///
/// Must be called as a thread entry point or directly after `vink_shim.dll` is
/// loaded in the current process.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn VinkShimInit(param: LPVOID) -> DWORD {
    let raw = param as usize;
    let flags = if raw == 0 { SHIM_FLAG_HIDE_RDP } else { raw };
    ENABLED_FLAGS.fetch_or(flags, Ordering::AcqRel);

    let cpi_ok = unsafe { install_create_process_hook() };
    let (gsm_ok, wts_ok) = if (flags & SHIM_FLAG_HIDE_RDP) != 0 {
        unsafe { install_hide_rdp_hooks() }
    } else {
        (false, false)
    };
    let (xinput_dlls, xinput_watcher) = if (flags & SHIM_FLAG_XINPUT) != 0 {
        unsafe { xinput::install_xinput_hooks() }
    } else {
        (0, false)
    };

    let instance_hooks = if (flags & SHIM_FLAG_INSTANCE) != 0 {
        unsafe { instance::install() }
    } else {
        None
    };

    let input_hooks = if (flags & SHIM_FLAG_INPUT) != 0 {
        unsafe { input_hooks::install() }
    } else {
        0
    };

    shim_log(&format!(
        "VinkShimInit(flags=0x{flags:x}): gsm={gsm_ok}, createproc={cpi_ok}, wts={wts_ok}, xinput_dlls={xinput_dlls}, xinput_watcher={xinput_watcher}, instance_hooks={instance_hooks:?}, input_hooks={input_hooks}"
    ));
    1
}

/// Minimal DLL entry point called by the Windows loader.
///
/// Hooks are installed in [`VinkShimInit`], outside the loader lock, except
/// those that separate an instance's folders: the DLLs the app imports start
/// right after this one and already use files (see `early.rs`). Those hooks
/// only touch `ntdll.dll`, which is always loaded.
///
/// # Safety
///
/// Only the Windows loader may call this function, with the arguments it
/// documents for `DllMain`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllMain(
    hinst_dll: HMODULE,
    fdw_reason: DWORD,
    _lpv_reserved: LPVOID,
) -> BOOL {
    if fdw_reason == DLL_PROCESS_ATTACH {
        SELF_MODULE.store(hinst_dll, Ordering::Release);
        unsafe {
            DisableThreadLibraryCalls(hinst_dll);
            files::install();
        }
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetSystemMetrics(nIndex: i32) -> i32;
    }

    #[test]
    fn shim_init_hooks_real_win32_apis_and_preserves_originals() {
        let rc = unsafe { VinkShimInit(SHIM_FLAG_HIDE_RDP as LPVOID) };
        assert_eq!(rc, 1);

        // Every core hook must have installed on this Windows x64 build.
        assert_ne!(
            ORIG_GET_SYSTEM_METRICS.load(Ordering::Acquire),
            0,
            "GetSystemMetrics hook failed"
        );
        assert_ne!(
            ORIG_CREATE_PROCESS_INTERNAL_W.load(Ordering::Acquire),
            0,
            "CreateProcessInternalW hook failed"
        );
        assert_ne!(
            ORIG_WTS_QUERY_W.load(Ordering::Acquire),
            0,
            "WTSQuerySessionInformationW hook failed"
        );

        // Hiding remote session returns 0; non-RDP metrics still pass through trampoline.
        assert_eq!(unsafe { GetSystemMetrics(SM_REMOTESESSION) }, 0);
        assert_eq!(unsafe { GetSystemMetrics(SM_REMOTECONTROL) }, 0);
        assert!(
            unsafe {
                GetSystemMetrics(0 /* SM_CXSCREEN */)
            } > 0
        );

        // Re-running VinkShimInit is idempotent.
        assert_eq!(unsafe { VinkShimInit(SHIM_FLAG_HIDE_RDP as LPVOID) }, 1);
    }
}
