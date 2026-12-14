//! Crash forensics (E5.1) and hang detection (`IsHungAppWindow`).
//!
//! ## Design trade-off: in-agent mini-debugger vs WER `LocalDumps`
//!
//! Windows Error Reporting `LocalDumps` is configured under
//! `HKLM\SOFTWARE\Microsoft\Windows\Windows Error Reporting\LocalDumps`, which
//! requires Administrator rights to set up, writes dumps asynchronously after
//! the process is already dying, does not report `<module>+0x<offset>` without
//! post-hoc dump parsing, and cannot coordinate with capturing the last frame
//! before the window disappears.
//!
//! vink therefore uses a lightweight **in-agent mini-debugger** (`DEBUG_PROCESS`
//! or `DebugActiveProcess`) paired with `MiniDumpWriteDump` (`dbghelp.dll`):
//!
//! - Works for a **standard, non-elevated** agent (no HKLM writes, no UAC).
//! - Intercepts unhandled **second-chance** exceptions synchronously while the
//!   crashing process, its loaded modules and its window are still alive.
//! - Passes every first-chance exception (`DBG_EXCEPTION_NOT_HANDLED`) straight
//!   back to the app's own SEH/VEH/C++ handlers.
//! - Resolves `<module>+0x<offset>` directly from the live process, snapshots
//!   the last WGC GPU frame, writes a standard `.dmp` next to the history of
//!   runs (`history.rs`), and calls `DebugSetProcessKillOnExit(FALSE)`
//!   so an agent restart never kills target apps.
//! - Also captures `OUTPUT_DEBUG_STRING_EVENT` (Windows routes
//!   `OutputDebugString` to the debugger instead of `DBWIN_BUFFER` whenever a
//!   debugger is attached).
//!
//! **Opt-in** (`crash_monitor = true` / `--crash-monitor`): a debugger changes
//! how some apps behave. Anti-debug checks (`IsDebuggerPresent`) notice it,
//! and on x64 an exception that escapes a window procedure is silently
//! ignored without a debugger but fatal with one (`0xC000041D`): FL 2027
//! died that way in `sider.dll`. Without it, vink still detects crashes from
//! NTSTATUS exit codes and saves the last WGC frame.
//!
//! Windows takes some seconds to end an app that failed: it reports the
//! failure first, with the app still there. vink stopping it meanwhile would
//! hide the crash behind the exit code of the stop, so `being_reported` asks
//! whether Windows is doing that.

use std::collections::{HashMap, HashSet};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{
    CloseHandle, DBG_CONTINUE, DBG_EXCEPTION_NOT_HANDLED, HANDLE, HMODULE, HWND, NTSTATUS,
};
use windows::Win32::Storage::FileSystem::{FILE_NAME_NORMALIZED, GetFinalPathNameByHandleW};
use windows::Win32::System::Diagnostics::Debug::{
    CONTEXT, ContinueDebugEvent, DEBUG_EVENT, DebugActiveProcess, DebugSetProcessKillOnExit,
    EXCEPTION_DEBUG_EVENT, EXCEPTION_POINTERS, EXCEPTION_RECORD, EXIT_PROCESS_DEBUG_EVENT,
    EXIT_THREAD_DEBUG_EVENT, GetThreadContext, LOAD_DLL_DEBUG_EVENT,
    MINIDUMP_EXCEPTION_INFORMATION, MINIDUMP_TYPE, MiniDumpNormal, MiniDumpWithThreadInfo,
    MiniDumpWithUnloadedModules, MiniDumpWriteDump, OUTPUT_DEBUG_STRING_EVENT, ReadProcessMemory,
    UNLOAD_DLL_DEBUG_EVENT, WaitForDebugEventEx,
};
use windows::Win32::System::Diagnostics::Debug::{
    CREATE_PROCESS_DEBUG_EVENT, CREATE_THREAD_DEBUG_EVENT,
};
use windows::Win32::System::ProcessStatus::{
    EnumProcessModulesEx, GetModuleBaseNameW, GetModuleInformation, LIST_MODULES_ALL, MODULEINFO,
};
use windows::Win32::System::Threading::{
    INFINITE, OpenProcess, OpenThread, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
    THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION,
};
use windows::Win32::UI::Shell::FOLDERID_Windows;
use windows::Win32::UI::WindowsAndMessaging::IsHungAppWindow;

use crate::history::Keep;

/// `STATUS_BREAKPOINT` — initial loader breakpoint on process attach.
const STATUS_BREAKPOINT: u32 = 0x8000_0003;
/// `STATUS_WX86_BREAKPOINT` — initial loader breakpoint for WoW64 (32-bit) processes.
const STATUS_WX86_BREAKPOINT: u32 = 0x4000_001F;
/// `EXCEPTION_ACCESS_VIOLATION`.
const STATUS_ACCESS_VIOLATION: u32 = 0xC000_0005;
/// `source` of a crash that Windows was still reporting when vink stopped the
/// app, whose exception is not known.
pub const SOURCE_REPORTING: &str = "error_reporting";

/// `dbghelp.dll` (`MiniDumpWriteDump`) is not thread-safe across concurrent calls.
static DBGHELP_LOCK: Mutex<()> = Mutex::new(());

/// Structured crash forensics captured for a run.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct CrashReport {
    pub pid: u32,
    pub process_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<u32>,
    /// Hex exception code, e.g. `"0xC0000005"`. `"unknown"` when the app was
    /// stopped while Windows reported its failure.
    pub exception_code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exception_name: Option<String>,
    /// Hex instruction address where the exception occurred.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exception_address: Option<String>,
    /// Module file name containing `exception_address`, e.g. `"crash_mod.dll"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub faulting_module: Option<String>,
    /// Hex RVA inside `faulting_module`, e.g. `"0x1234"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub faulting_offset: Option<String>,
    /// Combined `"module.dll+0xoffset"` string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// Extra detail for access violations, e.g. `"write to 0x0000000000000000"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_violation: Option<String>,
    /// Path to the written minidump (`.dmp`), if captured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minidump_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minidump_size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minidump_error: Option<String>,
    /// Path to the saved PNG of the last frame captured before the crash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_frame_path: Option<String>,
    /// Human-readable one-line summary, e.g. `"exception 0xC0000005 (EXCEPTION_ACCESS_VIOLATION) in crash_mod.dll+0x1040"`.
    pub summary: String,
    /// How the crash was captured: `"debugger"`, `"exit_code"` or
    /// `"error_reporting"` (Windows was reporting it when vink stopped the app).
    pub source: String,
    /// Unix timestamp in milliseconds when the crash was recorded.
    pub at_ms: u64,
}

/// A top-level window reported as unresponsive by `IsHungAppWindow`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct HungWindow {
    pub hwnd: isize,
    pub pid: u32,
    pub process_name: String,
    pub title: String,
}

/// Last captured frame retained for a run (kept in memory and saved as PNG on disk).
#[derive(Debug, Clone)]
pub struct StoredFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub png: Vec<u8>,
    pub saved_path: Option<String>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Well-known Windows exception / NTSTATUS crash names.
pub fn exception_name(code: u32) -> Option<&'static str> {
    Some(match code {
        0xC000_0005 => "EXCEPTION_ACCESS_VIOLATION",
        0xC000_0006 => "EXCEPTION_IN_PAGE_ERROR",
        0xC000_001D => "EXCEPTION_ILLEGAL_INSTRUCTION",
        0xC000_0025 => "EXCEPTION_NONCONTINUABLE_EXCEPTION",
        0xC000_0026 => "EXCEPTION_INVALID_DISPOSITION",
        0xC000_008C => "EXCEPTION_ARRAY_BOUNDS_EXCEEDED",
        0xC000_008D => "EXCEPTION_FLT_DENORMAL_OPERAND",
        0xC000_008E => "EXCEPTION_FLT_DIVIDE_BY_ZERO",
        0xC000_0090 => "EXCEPTION_FLT_INVALID_OPERATION",
        0xC000_0094 => "EXCEPTION_INT_DIVIDE_BY_ZERO",
        0xC000_0095 => "EXCEPTION_INT_OVERFLOW",
        0xC000_0096 => "EXCEPTION_PRIV_INSTRUCTION",
        0xC000_00FD => "EXCEPTION_STACK_OVERFLOW",
        0xC000_0135 => "STATUS_DLL_NOT_FOUND",
        0xC000_0138 => "STATUS_ORDINAL_NOT_FOUND",
        0xC000_0139 => "STATUS_ENTRYPOINT_NOT_FOUND",
        0xC000_0142 => "STATUS_DLL_INIT_FAILED",
        0xC000_0374 => "STATUS_HEAP_CORRUPTION",
        0xC000_0409 => "STATUS_STACK_BUFFER_OVERRUN",
        0xC000_0417 => "STATUS_INVALID_CRUNTIME_PARAMETER",
        0x8000_0003 => "EXCEPTION_BREAKPOINT",
        0x8000_0004 => "EXCEPTION_SINGLE_STEP",
        0xE06D_7363 => "MSVC_CPP_EXCEPTION",
        0xE043_4352 => "CLR_EXCEPTION",
        _ => return None,
    })
}

/// Whether a process exit code looks like an unhandled Windows exception/crash.
pub fn is_crash_exit_code(code: u32) -> bool {
    // 0xC000_013A is STATUS_CONTROL_C_EXIT (Ctrl+C / console close), not a crash.
    if code == 0xC000_013A {
        return false;
    }
    (0xC000_0000..=0xCFFF_FFFF).contains(&code)
        || matches!(code, 0x8000_0003 | 0xE06D_7363 | 0xE043_4352)
}

/// Formats a human-readable summary line for a crash.
pub fn format_crash_summary(
    code: u32,
    location: Option<&str>,
    access_violation: Option<&str>,
) -> String {
    let mut s = match exception_name(code) {
        Some(name) => format!("exception 0x{code:08X} ({name})"),
        None => format!("exception 0x{code:08X}"),
    };
    if let Some(loc) = location {
        s.push_str(&format!(" in {loc}"));
    }
    if let Some(av) = access_violation {
        s.push_str(&format!(" ({av})"));
    }
    s
}

/// Builds a fallback `CrashReport` when a process exits with a crash NTSTATUS
/// code without a debugger attached.
pub fn report_from_exit_code(
    pid: u32,
    process_name: String,
    exit_code: u32,
    last_frame_path: Option<String>,
) -> CrashReport {
    let summary = format_crash_summary(exit_code, None, None);
    CrashReport {
        pid,
        process_name,
        thread_id: None,
        exception_code: format!("0x{exit_code:08X}"),
        exception_name: exception_name(exit_code).map(str::to_string),
        exception_address: None,
        faulting_module: None,
        faulting_offset: None,
        location: None,
        access_violation: None,
        minidump_path: None,
        minidump_size_bytes: None,
        minidump_error: Some(
            "Process ran without crash monitor attached; only exit code was observed".into(),
        ),
        last_frame_path,
        summary,
        source: "exit_code".into(),
        at_ms: now_ms(),
    }
}

/// Builds the report of a crash that Windows is still reporting.
pub fn report_from_windows(
    pid: u32,
    process_name: String,
    last_frame_path: Option<String>,
) -> CrashReport {
    CrashReport {
        exception_code: "unknown".into(),
        exception_name: None,
        minidump_error: Some(
            "vink stopped the app before Windows finished reporting its failure".into(),
        ),
        summary: "it had failed: Windows was reporting it when vink stopped it".into(),
        source: SOURCE_REPORTING.into(),
        ..report_from_exit_code(pid, process_name, 0, last_frame_path)
    }
}

/// The process of `pids` that failed and Windows is reporting, if any.
/// Windows starts `WerFault.exe` as a child of the process that failed.
pub fn being_reported(pids: &[u32]) -> Option<u32> {
    reported(&crate::process::processes(), pids, |pid| {
        crate::process::process_image_path_for_pid(pid)
            .is_some_and(|path| is_windows_reporter(&path))
    })
}

fn reported(
    processes: &[crate::process::ProcessEntry],
    pids: &[u32],
    is_reporter: impl Fn(u32) -> bool,
) -> Option<u32> {
    processes
        .iter()
        .find(|p| {
            p.name.eq_ignore_ascii_case("WerFault.exe")
                && pids.contains(&p.parent)
                && is_reporter(p.pid)
        })
        .map(|p| p.parent)
}

/// Any program can have that name; the one of Windows is in its folders.
fn is_windows_reporter(path: &Path) -> bool {
    let Ok(windows) = crate::history::system_folder(&FOLDERID_Windows) else {
        return false;
    };
    let folder = path.parent().unwrap_or(path);
    ["System32", "SysWOW64"]
        .iter()
        .any(|name| folder.as_os_str().eq_ignore_ascii_case(windows.join(name)))
}

/// Returns every visible top-level window of `pids` that Windows reports as
/// hung (`IsHungAppWindow`).
pub fn hung_windows_for_pids(pids: &[u32]) -> Vec<HungWindow> {
    if pids.is_empty() {
        return Vec::new();
    }
    crate::process::list_windows(false)
        .into_iter()
        .filter(|w| w.visible && w.width > 0 && w.height > 0 && pids.contains(&w.pid))
        .filter(|w| unsafe { IsHungAppWindow(HWND(w.hwnd as *mut _)).as_bool() })
        .map(|w| HungWindow {
            hwnd: w.hwnd,
            pid: w.pid,
            process_name: w.process_name,
            title: w.title,
        })
        .collect()
}

/// Snapshots the last WGC GPU frame for `pids` (falling back to a direct
/// window capture if WGC has not delivered a frame yet while the faulting
/// window is still alive), encodes it to PNG, and saves it as
/// `<run_id>-last-frame.png` when the run keeps frames.
pub fn capture_last_frame(run_id: &str, pids: &[u32]) -> Option<StoredFrame> {
    if let Some(raw) = crate::wgc::snapshot_last_frame_for_pids(pids)
        && let Ok(png) = crate::capture::encode_png(raw.width, raw.height, &raw.rgba)
    {
        let saved_path = save_last_frame_png(run_id, &png);
        return Some(StoredFrame {
            width: raw.width,
            height: raw.height,
            rgba: raw.rgba,
            png,
            saved_path,
        });
    }
    let win = crate::process::list_windows(false)
        .into_iter()
        .filter(|w| w.visible && w.width > 0 && w.height > 0 && pids.contains(&w.pid))
        .max_by_key(|w| w.width * w.height)?;
    let (res, png) = crate::capture::capture_frame(&crate::capture::CaptureRequest {
        hwnd: Some(win.hwnd),
        client_area: false,
        max_width: None,
        method: crate::protocol::CaptureMethod::Auto,
        format: crate::protocol::ImageFormat::Png,
        quality: None,
        since_frame: None,
        transient: false,
    })
    .ok()?;
    let decoded = crate::imagediff::decode_png(&png).ok();
    let saved_path = save_last_frame_png(run_id, &png);
    Some(StoredFrame {
        width: res.width,
        height: res.height,
        rgba: decoded.map(|i| i.rgba).unwrap_or_default(),
        png,
        saved_path,
    })
}

fn save_last_frame_png(run_id: &str, png: &[u8]) -> Option<String> {
    if !crate::runs::keeps(run_id, Keep::Frame) {
        return None;
    }
    let dir = crate::history::evidence_dir().ok()?;
    let path = dir.join(format!("{run_id}-last-frame.png"));
    std::fs::write(&path, png).ok()?;
    Some(path.to_string_lossy().into_owned())
}

/// Module base address -> file name table tracked from debug events.
#[derive(Default)]
struct ModuleMap {
    /// `(base, name)` sorted or scanned for fallback resolution.
    entries: HashMap<usize, String>,
}

impl ModuleMap {
    fn insert(&mut self, base: usize, name: String) {
        if base != 0 && !name.is_empty() {
            self.entries.insert(base, name);
        }
    }

    fn remove(&mut self, base: usize) {
        self.entries.remove(&base);
    }

    /// Fallback lookup when `EnumProcessModulesEx` is unavailable: picks the
    /// module with the highest base address `<= addr`.
    fn lookup_fallback(&self, addr: usize) -> Option<(String, usize)> {
        self.entries
            .iter()
            .filter(|&(&base, _)| base <= addr)
            .max_by_key(|&(&base, _)| base)
            .map(|(&base, name)| (name.clone(), addr - base))
    }
}

/// Resolves `(module_name, rva_offset)` for `addr` in `h_process`.
/// Tries `EnumProcessModulesEx` + `GetModuleInformation` first (exact size
/// bounds), then falls back to the `LOAD_DLL_DEBUG_EVENT` table.
fn resolve_fault_module(
    h_process: HANDLE,
    addr: usize,
    tracked: &ModuleMap,
) -> Option<(String, usize)> {
    if let Some(found) = resolve_via_psapi(h_process, addr) {
        return Some(found);
    }
    tracked.lookup_fallback(addr)
}

fn resolve_via_psapi(h_process: HANDLE, addr: usize) -> Option<(String, usize)> {
    let mut modules = vec![HMODULE::default(); 512];
    let mut needed = 0u32;
    let ok = unsafe {
        EnumProcessModulesEx(
            h_process,
            modules.as_mut_ptr(),
            (modules.len() * std::mem::size_of::<HMODULE>()) as u32,
            &mut needed,
            LIST_MODULES_ALL,
        )
    };
    if ok.is_err() {
        return None;
    }
    let count = (needed as usize / std::mem::size_of::<HMODULE>()).min(modules.len());
    for &hmod in &modules[..count] {
        let mut info = MODULEINFO::default();
        if unsafe {
            GetModuleInformation(
                h_process,
                hmod,
                &mut info,
                std::mem::size_of::<MODULEINFO>() as u32,
            )
        }
        .is_err()
        {
            continue;
        }
        let base = info.lpBaseOfDll as usize;
        let end = base.saturating_add(info.SizeOfImage as usize);
        if addr >= base && addr < end {
            let mut name_buf = [0u16; 260];
            let len = unsafe { GetModuleBaseNameW(h_process, Some(hmod), &mut name_buf) } as usize;
            if len > 0 {
                let name = String::from_utf16_lossy(&name_buf[..len]);
                return Some((name, addr - base));
            }
        }
    }
    None
}

/// Extracts the file name of an open kernel file handle (used for
/// `CREATE_PROCESS_DEBUG_EVENT` and `LOAD_DLL_DEBUG_EVENT` handles).
fn file_name_from_handle(h_file: HANDLE) -> Option<String> {
    if h_file.is_invalid() || h_file.0.is_null() {
        return None;
    }
    let mut buf = [0u16; 1024];
    let len = unsafe { GetFinalPathNameByHandleW(h_file, &mut buf, FILE_NAME_NORMALIZED) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    let full = String::from_utf16_lossy(&buf[..len]);
    Path::new(&full)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
}

fn describe_access_violation(record: &EXCEPTION_RECORD) -> Option<String> {
    if record.ExceptionCode.0 as u32 != STATUS_ACCESS_VIOLATION || record.NumberParameters < 2 {
        return None;
    }
    let op = match record.ExceptionInformation[0] {
        0 => "read from",
        1 => "write to",
        8 => "DEP execution at",
        other => {
            return Some(format!(
                "op {other} at 0x{:016X}",
                record.ExceptionInformation[1]
            ));
        }
    };
    Some(format!("{op} 0x{:016X}", record.ExceptionInformation[1]))
}

/// 16-byte aligned wrapper around `CONTEXT` required by `GetThreadContext` on x64.
#[repr(C, align(16))]
struct AlignedContext(CONTEXT);

/// Writes a Windows minidump for the faulting process/thread as
/// `<run_id>-pid<pid>.dmp`, next to the history of runs.
fn write_minidump(
    run_id: &str,
    pid: u32,
    h_process: HANDLE,
    thread_id: u32,
    record: &EXCEPTION_RECORD,
) -> Result<(String, u64)> {
    ensure!(
        crate::runs::keeps(run_id, Keep::Dump),
        "The run was told not to keep dumps"
    );
    let dir = crate::history::evidence_dir().context("There is nowhere to keep it")?;
    let path = dir.join(format!("{run_id}-pid{pid}.dmp"));
    let file = std::fs::File::create(&path)
        .with_context(|| format!("Creating minidump file {}", path.display()))?;
    let file_handle = HANDLE(file.as_raw_handle());

    let mut exc_record = *record;
    let mut ctx = AlignedContext(CONTEXT::default());
    // CONTEXT_AMD64 | CONTEXT_CONTROL | CONTEXT_INTEGER | CONTEXT_SEGMENTS | CONTEXT_FLOATING_POINT
    ctx.0.ContextFlags = windows::Win32::System::Diagnostics::Debug::CONTEXT_ALL_AMD64;

    let mut has_context = false;
    if let Ok(h_thread) = unsafe {
        OpenThread(
            THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
            false,
            thread_id,
        )
    } {
        if unsafe { GetThreadContext(h_thread, &mut ctx.0) }.is_ok() {
            has_context = true;
        }
        unsafe {
            let _ = CloseHandle(h_thread);
        }
    }

    let mut exc_ptrs = EXCEPTION_POINTERS {
        ExceptionRecord: &mut exc_record,
        ContextRecord: &mut ctx.0,
    };
    let exc_info = MINIDUMP_EXCEPTION_INFORMATION {
        ThreadId: thread_id,
        ExceptionPointers: &mut exc_ptrs,
        ClientPointers: false.into(),
    };
    let dump_type =
        MINIDUMP_TYPE(MiniDumpNormal.0 | MiniDumpWithThreadInfo.0 | MiniDumpWithUnloadedModules.0);

    let _guard = DBGHELP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let res = unsafe {
        MiniDumpWriteDump(
            h_process,
            pid,
            file_handle,
            dump_type,
            has_context.then_some(&exc_info as *const _),
            None,
            None,
        )
    };
    drop(_guard);
    drop(file);
    if let Err(e) = res {
        let _ = std::fs::remove_file(&path);
        return Err(e).context("MiniDumpWriteDump failed");
    }
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    Ok((path.to_string_lossy().into_owned(), size))
}

/// Reads an `OUTPUT_DEBUG_STRING_EVENT` string from the debugged process.
fn read_debug_string(
    h_process: HANDLE,
    ptr: *const std::ffi::c_void,
    len: u16,
    unicode: bool,
) -> Option<String> {
    if ptr.is_null() || len == 0 {
        return None;
    }
    let chars = (len as usize).min(4096);
    if unicode {
        let mut buf = vec![0u16; chars];
        let mut read = 0usize;
        let ok = unsafe {
            ReadProcessMemory(
                h_process,
                ptr,
                buf.as_mut_ptr().cast(),
                chars * 2,
                Some(&mut read),
            )
        };
        if ok.is_err() && read == 0 {
            return None;
        }
        let u16_len = (read / 2).min(buf.len());
        let nul = buf[..u16_len]
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(u16_len);
        Some(String::from_utf16_lossy(&buf[..nul]))
    } else {
        let mut buf = vec![0u8; chars];
        let mut read = 0usize;
        let ok = unsafe {
            ReadProcessMemory(
                h_process,
                ptr,
                buf.as_mut_ptr().cast(),
                chars,
                Some(&mut read),
            )
        };
        if ok.is_err() && read == 0 {
            return None;
        }
        let byte_len = read.min(buf.len());
        let nul = buf[..byte_len]
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(byte_len);
        Some(String::from_utf8_lossy(&buf[..nul]).into_owned())
    }
}

/// Processes the crash monitor is debugging right now, across runs.
fn watched() -> std::sync::MutexGuard<'static, HashSet<u32>> {
    static WATCHED: std::sync::LazyLock<Mutex<HashSet<u32>>> =
        std::sync::LazyLock::new(Default::default);
    WATCHED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Which of `pids` the crash monitor is watching.
pub fn watched_of(pids: &[u32]) -> Vec<u32> {
    let w = watched();
    pids.iter().copied().filter(|p| w.contains(p)).collect()
}

/// Attaches the mini-debugger to an already-running process (`pid`) belonging
/// to `run_id` (used when `hide_rdp` shim injection ran before debugging).
pub fn attach_debugger(run_id: String, pid: u32) {
    // A process can be named twice: by the launch and by the run's job.
    static ATTACHED: Mutex<Option<HashSet<u32>>> = Mutex::new(None);
    let attached = || ATTACHED.lock().unwrap_or_else(|e| e.into_inner());
    if !attached().get_or_insert_with(HashSet::new).insert(pid) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name(format!("vink-dbg-{pid}"))
        .spawn(move || {
            if unsafe { DebugActiveProcess(pid) }.is_ok() {
                let _ = unsafe { DebugSetProcessKillOnExit(false) };
                run_debug_loop(run_id);
            }
            // The process is gone (or could not be debugged): its id may be
            // reused by a later process.
            attached().get_or_insert_with(HashSet::new).remove(&pid);
        });
    if spawned.is_err() {
        attached().get_or_insert_with(HashSet::new).remove(&pid);
    }
}

/// Runs the Win32 debug event loop on the current thread (which must already be
/// the debugger of at least one process via `CreateProcessW(DEBUG_PROCESS)` or
/// `DebugActiveProcess`). Exits once all debugged processes have terminated.
pub fn run_debug_loop(run_id: String) {
    let mut live_pids: HashSet<u32> = HashSet::new();
    let mut seen_initial_bp: HashSet<u32> = HashSet::new();
    let mut proc_handles: HashMap<u32, HANDLE> = HashMap::new();
    let mut proc_names: HashMap<u32, String> = HashMap::new();
    let mut modules: HashMap<u32, ModuleMap> = HashMap::new();

    let mut ev = DEBUG_EVENT::default();
    while unsafe { WaitForDebugEventEx(&mut ev, INFINITE) }.is_ok() {
        let pid = ev.dwProcessId;
        let tid = ev.dwThreadId;
        let mut status: NTSTATUS = DBG_CONTINUE;

        match ev.dwDebugEventCode {
            CREATE_PROCESS_DEBUG_EVENT => {
                let info = unsafe { ev.u.CreateProcessInfo };
                live_pids.insert(pid);
                watched().insert(pid);
                if !info.hProcess.is_invalid() && !info.hProcess.0.is_null() {
                    proc_handles.insert(pid, info.hProcess);
                }
                let exe_name = file_name_from_handle(info.hFile)
                    .unwrap_or_else(|| crate::process::process_name_for_pid(pid));
                proc_names.insert(pid, exe_name.clone());
                modules
                    .entry(pid)
                    .or_default()
                    .insert(info.lpBaseOfImage as usize, exe_name);
                // Windows requires the debugger to close hFile; hProcess/hThread
                // are owned by the OS and closed on EXIT_PROCESS_DEBUG_EVENT.
                if !info.hFile.is_invalid() && !info.hFile.0.is_null() {
                    unsafe {
                        let _ = CloseHandle(info.hFile);
                    }
                }
            }
            LOAD_DLL_DEBUG_EVENT => {
                let info = unsafe { ev.u.LoadDll };
                if let Some(name) = file_name_from_handle(info.hFile) {
                    modules
                        .entry(pid)
                        .or_default()
                        .insert(info.lpBaseOfDll as usize, name);
                }
                if !info.hFile.is_invalid() && !info.hFile.0.is_null() {
                    unsafe {
                        let _ = CloseHandle(info.hFile);
                    }
                }
            }
            UNLOAD_DLL_DEBUG_EVENT => {
                let info = unsafe { ev.u.UnloadDll };
                if let Some(m) = modules.get_mut(&pid) {
                    m.remove(info.lpBaseOfDll as usize);
                }
            }
            CREATE_THREAD_DEBUG_EVENT | EXIT_THREAD_DEBUG_EVENT => {}
            OUTPUT_DEBUG_STRING_EVENT => {
                let info = unsafe { ev.u.DebugString };
                if let Some(&h_proc) = proc_handles.get(&pid)
                    && let Some(text) = read_debug_string(
                        h_proc,
                        info.lpDebugStringData.0.cast(),
                        info.nDebugStringLength,
                        info.fUnicode != 0,
                    )
                {
                    crate::runs::push_debug_output(pid, &text);
                }
            }
            EXCEPTION_DEBUG_EVENT => {
                let info = unsafe { ev.u.Exception };
                let code = info.ExceptionRecord.ExceptionCode.0 as u32;
                let first_chance = info.dwFirstChance != 0;
                if first_chance
                    && (code == STATUS_BREAKPOINT || code == STATUS_WX86_BREAKPOINT)
                    && seen_initial_bp.insert(pid)
                {
                    // Initial loader/attach breakpoint: resume normally.
                    status = DBG_CONTINUE;
                } else if first_chance {
                    // Let the application's own SEH/VEH/C++ handlers run.
                    status = DBG_EXCEPTION_NOT_HANDLED;
                } else {
                    // Second-chance (unhandled) exception: record full crash forensics
                    // while the faulting process and its window are still alive!
                    let h_proc = proc_handles.get(&pid).copied().or_else(|| {
                        unsafe {
                            OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid)
                        }
                        .ok()
                    });
                    let owned_handle = !proc_handles.contains_key(&pid);

                    let addr = info.ExceptionRecord.ExceptionAddress as usize;
                    let mod_map = modules.entry(pid).or_default();
                    let resolved = h_proc
                        .and_then(|h| resolve_fault_module(h, addr, mod_map))
                        .or_else(|| mod_map.lookup_fallback(addr));

                    let (faulting_module, faulting_offset, location) = match resolved {
                        Some((m, off)) => {
                            let off_s = format!("0x{off:x}");
                            let loc = format!("{m}+{off_s}");
                            (Some(m), Some(off_s), Some(loc))
                        }
                        None => (None, None, None),
                    };

                    // Snapshot the last WGC frame before letting the process die.
                    let run_pids = crate::runs::pids_of(&run_id);
                    let mut all_pids = run_pids;
                    if !all_pids.contains(&pid) {
                        all_pids.push(pid);
                    }
                    let frame = capture_last_frame(&run_id, &all_pids);
                    let last_frame_path = frame.as_ref().and_then(|f| f.saved_path.clone());
                    if let Some(frame) = frame {
                        crate::runs::record_last_frame(&run_id, frame);
                    }

                    // Write minidump while the faulting thread is frozen.
                    let (minidump_path, minidump_size_bytes, minidump_error) = match h_proc {
                        Some(h) => {
                            match write_minidump(&run_id, pid, h, tid, &info.ExceptionRecord) {
                                Ok((p, sz)) => (Some(p), Some(sz), None),
                                Err(e) => (None, None, Some(format!("{e:#}"))),
                            }
                        }
                        None => (
                            None,
                            None,
                            Some("Could not open process handle for minidump".into()),
                        ),
                    };

                    if owned_handle && let Some(h) = h_proc {
                        unsafe {
                            let _ = CloseHandle(h);
                        }
                    }

                    let access_violation = describe_access_violation(&info.ExceptionRecord);
                    let summary = format_crash_summary(
                        code,
                        location.as_deref(),
                        access_violation.as_deref(),
                    );
                    let proc_name = proc_names
                        .get(&pid)
                        .cloned()
                        .unwrap_or_else(|| crate::process::process_name_for_pid(pid));

                    let report = CrashReport {
                        pid,
                        process_name: proc_name,
                        thread_id: Some(tid),
                        exception_code: format!("0x{code:08X}"),
                        exception_name: exception_name(code).map(str::to_string),
                        exception_address: Some(format!("0x{addr:016X}")),
                        faulting_module,
                        faulting_offset,
                        location,
                        access_violation,
                        minidump_path,
                        minidump_size_bytes,
                        minidump_error,
                        last_frame_path,
                        summary,
                        source: "debugger".into(),
                        at_ms: now_ms(),
                    };
                    crate::runs::record_crash(&run_id, report);
                    // Let Windows terminate the process with the real exception exit code.
                    status = DBG_EXCEPTION_NOT_HANDLED;
                }
            }
            EXIT_PROCESS_DEBUG_EVENT => {
                live_pids.remove(&pid);
                watched().remove(&pid);
                seen_initial_bp.remove(&pid);
                proc_handles.remove(&pid);
                proc_names.remove(&pid);
                modules.remove(&pid);
            }
            _ => {}
        }

        let _ = unsafe { ContinueDebugEvent(pid, tid, status) };
        if live_pids.is_empty() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_crash_exit_codes_and_names() {
        assert!(is_crash_exit_code(0xC000_0005));
        assert_eq!(
            exception_name(0xC000_0005),
            Some("EXCEPTION_ACCESS_VIOLATION")
        );
        assert!(is_crash_exit_code(0xC000_0409));
        assert!(is_crash_exit_code(0xE06D_7363));
        assert!(!is_crash_exit_code(0));
        assert!(!is_crash_exit_code(1));
        assert!(!is_crash_exit_code(0xC000_013A)); // Ctrl+C
    }

    #[test]
    fn formats_crash_summary_with_module_offset_and_av() {
        let s = format_crash_summary(
            0xC000_0005,
            Some("crash_mod.dll+0x1040"),
            Some("write to 0x0000000000000000"),
        );
        assert_eq!(
            s,
            "exception 0xC0000005 (EXCEPTION_ACCESS_VIOLATION) in crash_mod.dll+0x1040 (write to 0x0000000000000000)"
        );
    }

    #[test]
    fn a_failure_that_windows_reports_is_the_parent_of_its_reporter() {
        let process = |pid, parent, name: &str| crate::process::ProcessEntry {
            pid,
            parent,
            name: name.into(),
        };
        let processes = [
            process(10, 1, "game.exe"),
            process(11, 10, "helper.exe"),
            process(20, 11, "WerFault.exe"),
            process(21, 99, "werfault.exe"),
        ];
        assert_eq!(reported(&processes, &[10, 11], |_| true), Some(11));
        assert_eq!(reported(&processes, &[10], |_| true), None);
        // Another program with that name says nothing.
        assert_eq!(reported(&processes, &[10, 11], |_| false), None);

        let windows = crate::history::system_folder(&FOLDERID_Windows).unwrap();
        assert!(is_windows_reporter(&windows.join(r"System32\WerFault.exe")));
        assert!(is_windows_reporter(&windows.join(r"SysWOW64\WerFault.exe")));
        // As Windows itself writes it.
        let shouted = windows.display().to_string().to_uppercase();
        assert!(is_windows_reporter(
            &Path::new(&shouted).join(r"system32\WerFault.exe")
        ));
        assert!(!is_windows_reporter(Path::new(
            r"C:\Game\System32\WerFault.exe"
        )));
        assert!(!is_windows_reporter(&windows.join("WerFault.exe")));
    }

    #[test]
    fn module_map_resolves_highest_base_below_address() {
        let mut map = ModuleMap::default();
        map.insert(0x7FF6_0000_0000, "dx11-spin.exe".into());
        map.insert(0x7FF8_1000_0000, "crash_mod.dll".into());
        map.insert(0x7FF8_2000_0000, "other.dll".into());
        assert_eq!(
            map.lookup_fallback(0x7FF8_1000_1234),
            Some(("crash_mod.dll".into(), 0x1234))
        );
        map.remove(0x7FF8_1000_0000);
        assert_eq!(
            map.lookup_fallback(0x7FF8_1000_1234),
            Some(("dx11-spin.exe".into(), 0x0002_1000_1234))
        );
    }

    #[test]
    fn monitored_process_exits_cleanly_without_false_crash() {
        let res = crate::process::launch_app(crate::process::LaunchSpec {
            exe: r"C:\Windows\System32\cmd.exe",
            args: &["/c".into(), "echo vink_dbg_ok & exit 7".into()],
            env: &Default::default(),
            working_dir: None,
            wait_process: None,
            timeout_ms: 5_000,
            run_as_invoker: false,
            elevated: false,
            hide_rdp: false,
            gamepad: false,
            input: Default::default(),
            steam: false,
            instance: None,
            own_programs: false,
            capture_output: true,
            label: Some("dbg-clean-test".into()),
            crash_monitor: true,
            handover_ms: None,
            context: Default::default(),
        })
        .unwrap();
        let run_id = res.run_id.unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let info = crate::runs::info(&run_id).unwrap();
            if !info.running {
                assert_eq!(info.exit_code, Some(7));
                assert!(info.crash.is_none(), "unexpected crash: {:?}", info.crash);
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "monitored cmd.exe did not exit in time"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let out = crate::runs::output(&run_id, 10).unwrap();
        assert!(
            out.stdout.iter().any(|l| l.contains("vink_dbg_ok")),
            "stdout: {:?}",
            out.stdout
        );
    }
}
