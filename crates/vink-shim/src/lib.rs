#![allow(non_snake_case, non_camel_case_types, clippy::upper_case_acronyms)]

use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::Write;
use std::ptr::{copy_nonoverlapping, null_mut};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};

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
const PAGE_EXECUTE_READWRITE: DWORD = 0x40;
const PAGE_READWRITE: DWORD = 0x04;
const MEM_COMMIT: DWORD = 0x1000;
const MEM_RESERVE: DWORD = 0x2000;
const MEM_RELEASE: DWORD = 0x8000;
const CREATE_SUSPENDED: DWORD = 0x0000_0004;

const SM_REMOTESESSION: i32 = 0x1000;
const SM_REMOTECONTROL: i32 = 0x2001;
const WTS_CLIENT_PROTOCOL_TYPE: u32 = 16;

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
    fn GetCurrentProcess() -> HANDLE;
    fn GetCurrentProcessId() -> DWORD;
    fn VirtualProtect(
        lpAddress: LPVOID,
        dwSize: usize,
        flNewProtect: DWORD,
        lpflOldProtect: *mut DWORD,
    ) -> BOOL;
    fn VirtualAlloc(
        lpAddress: LPVOID,
        dwSize: usize,
        flAllocationType: DWORD,
        flProtect: DWORD,
    ) -> LPVOID;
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
    fn FlushInstructionCache(hProcess: HANDLE, lpBaseAddress: LPCVOID, dwSize: usize) -> BOOL;
    fn SetEnvironmentVariableW(lpName: LPCWSTR, lpValue: LPCWSTR) -> BOOL;
}

// Statically importing user32 & wtsapi32 ensures both DLLs are loaded by the
// Windows Loader BEFORE DllMain runs (even in CREATE_SUSPENDED processes).
#[link(name = "user32")]
unsafe extern "system" {
    fn GetSystemMetrics(nIndex: i32) -> i32;
}

#[link(name = "wtsapi32")]
unsafe extern "system" {
    fn WTSFreeMemory(pMemory: LPVOID);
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

fn shim_log(msg: &str) {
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
            shim_log(&format!(
                "Propagated vink_shim.dll to child pid={child_pid}"
            ));
        }
    }

    unsafe {
        VirtualFreeEx(h_process, remote_mem, 0, MEM_RELEASE);
    }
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
    let ok = unsafe {
        f(
            user_token,
            app,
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
            unsafe { inject_self_into_child(info.hProcess, info.dwProcessId) };
        }
        if !caller_suspended && !info.hThread.is_null() {
            unsafe { ResumeThread(info.hThread) };
        }
    }
    ok
}

/// Measure safe non-RIP-relative x64 prologue instruction lengths until >= 14 bytes.
unsafe fn measure_safe_prologue(code: *const u8) -> Option<usize> {
    let mut off = 0usize;
    while off < 14 {
        let b0 = unsafe { *code.add(off) };
        let b1 = unsafe { *code.add(off + 1) };
        let b2 = unsafe { *code.add(off + 2) };

        let insn_len = match b0 {
            // NOP / INT3 / 1-byte PUSH r64 (50..57)
            0x90 | 0xCC | 0x50..=0x57 => 1,
            // REX + PUSH r64 (40 50..57 / 41 50..57)
            0x40 | 0x41 if (0x50..=0x57).contains(&b1) => 2,
            // mov r32, imm32 (B8..BF imm32)
            0xB8..=0xBF => 5,
            // REX.W (48 / 4C)
            0x48 | 0x4C => match b1 {
                // sub/add rsp, imm8 (48 83 EC xx)
                0x83 if (b2 & 0xC0) == 0xC0 => 4,
                // mov r64, r64 (48 8B xx or 48 89 xx with mod=11)
                0x89 | 0x8B if (b2 & 0xC0) == 0xC0 => 3,
                // mov/lea [rsp+disp8], r64 (48 89/8B/8D xx 24 disp8)
                0x89 | 0x8B | 0x8D if (b2 & 0xC7) == 0x44 => 5,
                // mov [rsp], r64 (48 89 xx 24)
                0x89 | 0x8B if (b2 & 0xC7) == 0x04 => 4,
                // sub rsp, imm32 (48 81 EC xx xx xx xx)
                0x81 if (b2 & 0xC0) == 0xC0 => 7,
                _ => return None,
            },
            // 32-bit mov r32, r32 (8B / 89 mod=11)
            0x89 | 0x8B if (b1 & 0xC0) == 0xC0 => 2,
            // 32-bit cmp/add/sub r32, imm8 (83 mod=11 imm8)
            0x83 if (b1 & 0xC0) == 0xC0 => 3,
            // xor r32, r32 (31 / 33 mod=11)
            0x31 | 0x33 if (b1 & 0xC0) == 0xC0 => 2,
            _ => return None,
        };
        off += insn_len;
        if off > 28 {
            return None;
        }
    }
    Some(off)
}

/// Install an x64 14-byte absolute jump inline hook (`FF 25 00 00 00 00 <addr64>`)
/// with an executable trampoline returning to `target + stolen_len`.
unsafe fn install_inline_hook(target: LPVOID, detour: usize) -> Option<usize> {
    if target.is_null() {
        return None;
    }
    let stolen_len = unsafe { measure_safe_prologue(target as *const u8) }?;

    let tramp = unsafe {
        VirtualAlloc(
            null_mut(),
            stolen_len + 14,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_EXECUTE_READWRITE,
        )
    } as *mut u8;
    if tramp.is_null() {
        return None;
    }

    unsafe {
        copy_nonoverlapping(target as *const u8, tramp, stolen_len);
        let back_addr = (target as usize) + stolen_len;
        let jmp_back = tramp.add(stolen_len);
        *jmp_back = 0xFF;
        *jmp_back.add(1) = 0x25;
        *jmp_back.add(2) = 0x00;
        *jmp_back.add(3) = 0x00;
        *jmp_back.add(4) = 0x00;
        *jmp_back.add(5) = 0x00;
        copy_nonoverlapping(back_addr.to_le_bytes().as_ptr(), jmp_back.add(6), 8);

        let mut old_prot: DWORD = 0;
        if VirtualProtect(target, stolen_len, PAGE_EXECUTE_READWRITE, &mut old_prot) == 0 {
            return None;
        }

        let dst = target as *mut u8;
        *dst = 0xFF;
        *dst.add(1) = 0x25;
        *dst.add(2) = 0x00;
        *dst.add(3) = 0x00;
        *dst.add(4) = 0x00;
        *dst.add(5) = 0x00;
        copy_nonoverlapping(detour.to_le_bytes().as_ptr(), dst.add(6), 8);
        for i in 14..stolen_len {
            *dst.add(i) = 0x90;
        }

        let mut _tmp: DWORD = 0;
        VirtualProtect(target, stolen_len, old_prot, &mut _tmp);
        FlushInstructionCache(GetCurrentProcess(), target, stolen_len);
    }

    Some(tramp as usize)
}

unsafe fn install_hooks() {
    let key: Vec<u16> = "SESSIONNAME\0".encode_utf16().collect();
    let val: Vec<u16> = "Console\0".encode_utf16().collect();
    unsafe {
        let _ = SetEnvironmentVariableW(key.as_ptr(), val.as_ptr());
    }

    let mut gsm_ok = false;
    let mut cpi_ok = false;
    let mut wts_ok = false;

    // Force linker to keep static imports of user32.dll and wtsapi32.dll in release builds.
    let _keep_u32 = std::hint::black_box(GetSystemMetrics as *const () as usize);
    let _keep_wts = std::hint::black_box(WTSFreeMemory as *const () as usize);
    if _keep_u32 == 1 && _keep_wts == 1 {
        unsafe {
            let _ = GetSystemMetrics(0);
            WTSFreeMemory(null_mut());
        }
    }

    // 1) Inline hook user32!GetSystemMetrics (+ ForDpi).
    let u32_mod = unsafe { GetModuleHandleA(c"user32.dll".as_ptr().cast()) };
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

    // 2) Inline hook kernelbase!CreateProcessInternalW so ALL child process creation
    //    (CreateProcessW/A, ShellExecuteW/Ex, .NET Process.Start, sider.exe -> FL_2027.exe)
    //    automatically propagates vink_shim.dll before the child runs a single instruction.
    let kb_mod = unsafe { GetModuleHandleA(c"kernelbase.dll".as_ptr().cast()) };
    if !kb_mod.is_null() {
        let cpi = unsafe { GetProcAddress(kb_mod, c"CreateProcessInternalW".as_ptr().cast()) };
        if let Some(tramp) = unsafe {
            install_inline_hook(cpi, hooked_create_process_internal_w as *const () as usize)
        } {
            ORIG_CREATE_PROCESS_INTERNAL_W.store(tramp, Ordering::Release);
            cpi_ok = true;
        }
    }

    // 3) If wtsapi32.dll is already loaded, inline hook WTSQuerySessionInformationW/A too.
    let wts_mod = unsafe { GetModuleHandleA(c"wtsapi32.dll".as_ptr().cast()) };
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

    shim_log(&format!(
        "Loaded (gsm_inline={gsm_ok}, createproc_inline={cpi_ok}, wts_inline={wts_ok})"
    ));
}

/// DLL entry point called by the Windows loader.
///
/// # Safety
///
/// Only the Windows loader may call this function, with the arguments it documents
/// for `DllMain`.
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
            install_hooks();
        }
    }
    1
}
