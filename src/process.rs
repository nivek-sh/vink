use std::collections::BTreeMap;
use std::ffi::c_void;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ELEVATION_REQUIRED, HANDLE, HANDLE_FLAG_INHERIT,
    HANDLE_FLAGS, HWND, LPARAM, POINT, RECT, STILL_ACTIVE, SetHandleInformation,
};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::System::Diagnostics::Debug::DebugSetProcessKillOnExit;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTS_CURRENT_SERVER_HANDLE, WTS_PROCESS_INFOW, WTSEnumerateProcessesW,
    WTSFreeMemory,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_SUSPENDED,
    CreateProcessAsUserW, CreateProcessW, DEBUG_PROCESS, DETACHED_PROCESS,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentThreadId,
    GetExitCodeProcess, InitializeProcThreadAttributeList, IsWow64Process,
    LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcess, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, QueryFullProcessImageNameW, ResumeThread,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW, TerminateProcess,
    UpdateProcThreadAttribute,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GetClientRect, GetForegroundWindow, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, SW_RESTORE, SetForegroundWindow, ShowWindow,
};
use windows::core::{BOOL, PCWSTR, PWSTR};

use crate::history::{LaunchContext, Origin};
use crate::protocol::{
    ExecResult, ExecShell, InputSource, LaunchResult, ProcessStatusResult, WindowInfo,
};

const CREATE_NO_WINDOW_FLAG: u32 = 0x0800_0000;

pub fn window_client_screen_rect(hwnd_val: isize) -> Result<RECT> {
    unsafe {
        let hwnd = HWND(hwnd_val as *mut _);
        let mut cr = RECT::default();
        GetClientRect(hwnd, &mut cr).context("GetClientRect failed")?;
        let mut tl = POINT {
            x: cr.left,
            y: cr.top,
        };
        let mut br = POINT {
            x: cr.right,
            y: cr.bottom,
        };
        if !ClientToScreen(hwnd, &mut tl).as_bool() || !ClientToScreen(hwnd, &mut br).as_bool() {
            bail!("ClientToScreen failed for HWND {hwnd_val}");
        }
        Ok(RECT {
            left: tl.x,
            top: tl.y,
            right: br.x,
            bottom: br.y,
        })
    }
}

/// Full image path of a process, or `None` if it cannot be opened (e.g. protected processes).
pub fn process_image_path_for_pid(pid: u32) -> Option<PathBuf> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        ok.then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }
}

pub fn process_name_for_pid(pid: u32) -> String {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let name = if QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok()
        {
            let full = String::from_utf16_lossy(&buf[..len as usize]);
            Path::new(&full)
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or(full)
        } else {
            String::new()
        };
        let _ = CloseHandle(handle);
        name
    }
}

/// What a window is: its process, title and place. `None` when it is gone.
pub fn window_info(hwnd: isize) -> Option<WindowInfo> {
    let h = HWND(hwnd as *mut _);
    unsafe {
        let mut rect = RECT::default();
        GetWindowRect(h, &mut rect).ok()?;
        let text_len = GetWindowTextLengthW(h);
        let title = if text_len > 0 {
            let mut buf = vec![0u16; (text_len + 1) as usize];
            let copied = GetWindowTextW(h, &mut buf);
            String::from_utf16_lossy(&buf[..copied as usize])
        } else {
            String::new()
        };
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let client_rect = window_client_screen_rect(hwnd).unwrap_or(rect);
        Some(WindowInfo {
            hwnd,
            pid,
            process_name: process_name_for_pid(pid),
            title,
            visible: IsWindowVisible(h).as_bool(),
            left: rect.left,
            top: rect.top,
            width: rect.right - rect.left,
            height: rect.bottom - rect.top,
            client_left: client_rect.left,
            client_top: client_rect.top,
            client_width: (client_rect.right - client_rect.left).max(0),
            client_height: (client_rect.bottom - client_rect.top).max(0),
            run_id: None,
            run_label: None,
            controller: None,
        })
    }
}

/// Annotates each window with the run (`run_id`, `run_label`) that owns its
/// process, when present in `pid_runs`.
pub(crate) fn attach_run_info(
    windows: &mut [WindowInfo],
    pid_runs: &std::collections::HashMap<u32, (String, Option<String>)>,
) {
    for w in windows {
        if let Some((run_id, run_label)) = pid_runs.get(&w.pid) {
            w.run_id = Some(run_id.clone());
            w.run_label = run_label.clone();
        }
    }
}

pub fn list_windows(only_visible: bool) -> Vec<WindowInfo> {
    struct Ctx {
        only_visible: bool,
        windows: Vec<WindowInfo>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
        if let Some(win) = window_info(hwnd.0 as isize)
            && (!ctx.only_visible
                || (win.visible && win.width > 0 && win.height > 0 && !win.title.trim().is_empty()))
        {
            ctx.windows.push(win);
        }
        BOOL(1)
    }

    let mut ctx = Ctx {
        only_visible,
        windows: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM((&mut ctx as *mut Ctx) as isize));
    }
    let pid_runs = crate::runs::pid_run_map();
    if !pid_runs.is_empty() {
        attach_run_info(&mut ctx.windows, &pid_runs);
    }
    crate::turns::mark_windows(&mut ctx.windows);
    ctx.windows
}

/// Visible windows of `process_name` big enough to be an app's main window,
/// largest first.
fn matching_windows(process_name: &str) -> Vec<WindowInfo> {
    let mut windows: Vec<WindowInfo> = list_windows(false)
        .into_iter()
        .filter(|w| {
            process_name_matches(&w.process_name, process_name)
                && w.visible
                && w.width > 100
                && w.height > 100
        })
        .collect();
    windows.sort_by_key(|w| -(w.width * w.height));
    windows
}

/// Picks the best matching window from `windows`.
///
/// When `run_pids` is `Some`, only windows whose `pid` belongs to that run are
/// considered. Then `hwnd` matches directly; otherwise `process_name` and
/// `title_contains` filter non-empty windows, preferring visible and largest.
pub(crate) fn select_window(
    windows: Vec<WindowInfo>,
    hwnd: Option<isize>,
    process_name: Option<&str>,
    title_contains: Option<&str>,
    run_pids: Option<&[u32]>,
) -> Option<WindowInfo> {
    let mut candidates: Vec<WindowInfo> = match run_pids {
        Some(pids) => windows
            .into_iter()
            .filter(|w| pids.contains(&w.pid))
            .collect(),
        None => windows,
    };
    if let Some(target_hwnd) = hwnd {
        return candidates.into_iter().find(|w| w.hwnd == target_hwnd);
    }

    let proc_lower = process_name.map(str::to_lowercase);
    let title_lower = title_contains.map(str::to_lowercase);

    // Prefer visible windows with non-zero area.
    candidates.retain(|w| {
        let proc_ok = match &proc_lower {
            Some(p) => process_name_matches(&w.process_name, p),
            None => true,
        };
        let title_ok = match &title_lower {
            Some(t) => w.title.to_lowercase().contains(t),
            None => true,
        };
        proc_ok && title_ok && w.width > 0 && w.height > 0
    });

    candidates.sort_by_key(|w| (!w.visible, -(w.width * w.height)));
    candidates.into_iter().next()
}

pub fn find_window(
    hwnd: Option<isize>,
    process_name: Option<&str>,
    title_contains: Option<&str>,
    run_id: Option<&str>,
) -> Result<Option<WindowInfo>> {
    let run_pids = match run_id {
        Some(id) => Some(crate::runs::run_pids(id)?),
        None => None,
    };
    Ok(select_window(
        list_windows(false),
        hwnd,
        process_name,
        title_contains,
        run_pids.as_deref(),
    ))
}

/// Whether a window's process name is the one asked for: the exact name,
/// case-insensitive, with or without `.exe` (`code` never matches `codec.exe`).
pub(crate) fn process_name_matches(window_process: &str, wanted: &str) -> bool {
    let have = window_process.to_lowercase();
    let want = wanted.to_lowercase();
    have == want || have.strip_suffix(".exe") == Some(want.as_str())
}

/// Brings a window to the foreground and checks that it got there: the
/// foreground window must belong to the same process (dialogs count).
pub fn focus_window(hwnd_val: isize) -> Result<()> {
    let hwnd = HWND(hwnd_val as *mut _);
    let mut target_pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut target_pid)) };
    if target_pid == 0 {
        bail!("Window {hwnd_val} no longer exists");
    }
    // Right after logon Windows keeps every window from the front for a
    // moment, so it goes on trying for a while.
    let deadline = std::time::Instant::now() + crate::input::input_wait();
    for attempt in 0u64.. {
        try_focus_window(hwnd);
        thread::sleep(Duration::from_millis(30 * (attempt.min(2) + 1)));
        let fg = unsafe { GetForegroundWindow() };
        let mut fg_pid = 0u32;
        if !fg.0.is_null() {
            unsafe { GetWindowThreadProcessId(fg, Some(&mut fg_pid)) };
        }
        if fg == hwnd || fg_pid == target_pid {
            return Ok(());
        }
        let gone = unsafe { !IsWindow(Some(hwnd)).as_bool() };
        let disconnected = crate::input::disconnected_session();
        if let Some(session) = disconnected.filter(|_| !gone) {
            return Err(crate::input::disconnected_error(
                session,
                &format!("window {hwnd_val} could not come to the front, so input was not sent"),
            ));
        }
        if gone || attempt >= 2 && std::time::Instant::now() >= deadline {
            break;
        }
    }
    bail!("Could not bring window {hwnd_val} to the foreground; input was not sent")
}

fn try_focus_window(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }

        let fg = GetForegroundWindow();
        let cur_tid = GetCurrentThreadId();
        let fg_tid = if !fg.0.is_null() {
            GetWindowThreadProcessId(fg, None)
        } else {
            0
        };
        let target_tid = GetWindowThreadProcessId(hwnd, None);

        let attached_fg =
            fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
        let attached_target = target_tid != 0
            && target_tid != cur_tid
            && AttachThreadInput(cur_tid, target_tid, true).as_bool();

        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);

        if attached_target {
            let _ = AttachThreadInput(cur_tid, target_tid, false);
        }
        if attached_fg {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
    }
}

pub fn find_pids_by_name(name: &str) -> Vec<u32> {
    let target = name.to_lowercase();
    processes()
        .into_iter()
        .filter(|p| {
            let exe = p.name.to_lowercase();
            exe == target || exe.strip_suffix(".exe") == Some(target.as_str())
        })
        .map(|p| p.pid)
        .collect()
}

pub(crate) struct ProcessEntry {
    pub pid: u32,
    /// The process that started it, which may be gone.
    pub parent: u32,
    /// File name of its executable.
    pub name: String,
}

/// Every process of every session.
pub(crate) fn processes() -> Vec<ProcessEntry> {
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                out.push(ProcessEntry {
                    pid: entry.th32ProcessID,
                    parent: entry.th32ParentProcessID,
                    name: String::from_utf16_lossy(&entry.szExeFile[..len]),
                });
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    out
}

/// `(pid, session)` for every process. WTS reports the session without
/// opening the process, so it also covers processes this account cannot open.
fn process_sessions() -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    unsafe {
        let mut info: *mut WTS_PROCESS_INFOW = std::ptr::null_mut();
        let mut count = 0u32;
        if WTSEnumerateProcessesW(Some(WTS_CURRENT_SERVER_HANDLE), 0, 1, &mut info, &mut count)
            .is_ok()
            && !info.is_null()
        {
            for p in std::slice::from_raw_parts(info, count as usize) {
                out.push((p.ProcessId, p.SessionId));
            }
            WTSFreeMemory(info.cast());
        }
    }
    out
}

/// Session of a process, or `None` when no such process exists.
pub fn process_session_id(pid: u32) -> Option<u32> {
    let mut session = 0u32;
    if unsafe { ProcessIdToSessionId(pid, &mut session) }.is_ok() {
        return Some(session);
    }
    process_sessions()
        .into_iter()
        .find(|&(p, _)| p == pid)
        .map(|(_, s)| s)
}

/// PIDs named `name` in this process's own session. The agent runs in the
/// Child Session, so this never matches apps on the user's main desktop.
pub fn find_pids_in_current_session(name: &str) -> Vec<u32> {
    let me = crate::setup::current_session_id();
    let sessions = process_sessions();
    find_pids_by_name(name)
        .into_iter()
        .filter(|pid| sessions.iter().any(|&(p, s)| p == *pid && s == me))
        .collect()
}

/// Fails unless `pid` runs in this process's session.
pub(crate) fn ensure_in_current_session(pid: u32) -> Result<()> {
    let me = crate::setup::current_session_id();
    match process_session_id(pid) {
        Some(s) if s == me => Ok(()),
        Some(s) => bail!(
            "PID {pid} runs in session {s}, not in this session ({me}); vink only acts on processes in its own session"
        ),
        None => bail!("No process with PID {pid}"),
    }
}

pub(crate) fn resolve_shim_dll_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let candidate = exe.parent()?.join("vink_shim.dll");
    // Cargo keeps tests in a folder below the one `cargo build` writes to.
    #[cfg(test)]
    let candidate = exe
        .ancestors()
        .skip(1)
        .map(|dir| dir.join("vink_shim.dll"))
        .find(|dll| dll.exists())
        .unwrap_or(candidate);
    if !candidate.exists() {
        return None;
    }

    // An elevated agent injects into elevated apps: load the DLL only from its
    // own folder (Program Files for the elevated autostart), never from a
    // folder the user can write to.
    if crate::setup::is_current_process_elevated() {
        return Some(candidate);
    }

    // Stage a copy in %TEMP%\vink\ so target processes never lock
    // target\release\vink_shim.dll during rebuilds.
    match stage_verified_copy(&candidate, &std::env::temp_dir().join("vink")) {
        Ok(staged) => Some(staged),
        Err(_) => Some(candidate),
    }
}

/// Copies `src` into `dir` under a name derived from its SHA-256 and returns
/// the copy. An existing copy is reused only if its hash still matches, so a
/// file planted under the expected name is replaced instead of loaded.
fn stage_verified_copy(src: &Path, dir: &Path) -> Result<PathBuf> {
    let hash = crate::update::sha256_hex(src)?;
    std::fs::create_dir_all(dir)?;
    let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = src.extension().and_then(|s| s.to_str()).unwrap_or("bin");
    let staged = dir.join(format!("{stem}_{}.{ext}", &hash[..16]));
    if crate::update::sha256_hex(&staged).ok().as_deref() == Some(hash.as_str()) {
        return Ok(staged);
    }
    // A target process may still hold an older, tampered copy open; write a
    // fresh file next to it and move it into place.
    let tmp = dir.join(format!("{stem}_{}.{}.tmp", &hash[..16], std::process::id()));
    std::fs::copy(src, &tmp)?;
    std::fs::rename(&tmp, &staged).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    if crate::update::sha256_hex(&staged)? != hash {
        bail!("Staged copy {} does not match its source", staged.display());
    }
    Ok(staged)
}

pub(crate) fn quote_win_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| c == ' ' || c == '\t' || c == '"') {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                if backslashes > 0 {
                    out.push_str(&"\\".repeat(backslashes));
                    backslashes = 0;
                }
                out.push(ch);
            }
        }
    }
    if backslashes > 0 {
        out.push_str(&"\\".repeat(backslashes * 2));
    }
    out.push('"');
    out
}

const CREATE_UNICODE_ENVIRONMENT_FLAG: u32 = 0x0000_0400;

/// A UTF-16 environment block for `CreateProcessW`: `vars` with `overrides`
/// replacing variables of the same name (case-insensitive; later entries in
/// `overrides` win), sorted by name as Windows expects, each `NAME=value\0`,
/// ending with an extra `\0`.
fn environment_block(
    vars: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
    overrides: &[(&str, &str)],
) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let mut entries: Vec<(Vec<u16>, Vec<u16>)> = vars
        .into_iter()
        .map(|(k, v)| (k.encode_wide().collect(), v.encode_wide().collect()))
        .collect();
    for (k, v) in overrides {
        entries.retain(|(existing, _)| !String::from_utf16_lossy(existing).eq_ignore_ascii_case(k));
        entries.push((k.encode_utf16().collect(), v.encode_utf16().collect()));
    }
    entries.sort_by_key(|(k, _)| String::from_utf16_lossy(k).to_uppercase());
    let mut block = Vec::new();
    for (k, v) in entries {
        block.extend(k);
        block.push(u16::from(b'='));
        block.extend(v);
        block.push(0);
    }
    block.push(0);
    block
}

/// A launched process and the run that holds it.
struct Spawned {
    pid: u32,
    run_id: String,
    shim_injected: bool,
    shim_note: Option<String>,
}

/// A process that outlives the one that started it.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct Detached {
    pub pid: u32,
    /// The job we run in does not let processes leave it, so the new one ends
    /// when that job does.
    pub kept_in_job: bool,
}

/// Starts a process that outlives this one and gets none of our handles.
/// `std::process` always hands over the inheritable ones, which are not only
/// our output: a program that starts vink may leave a pipe of its own in it.
/// The new process would keep it open, and whoever reads it (`vink up | tee`,
/// CI, the SDKs) would wait until that process exits.
///
/// It leaves our job too: some programs end everything they started by ending
/// its job. If the job does not allow that, the desktop starts it instead, and
/// if that fails it stays in the job. It may still have us as its parent, so
/// `taskkill /T` on us ends it; see [`spawn_orphan`].
pub fn spawn_detached(exe: &Path, args: &[&str]) -> Result<Detached> {
    if let Some(started) = create_detached(exe, args, true)? {
        return Ok(started);
    }
    let outside = crate::host::state::dir()
        .context("LOCALAPPDATA is not set")
        .and_then(|dir| crate::leave_job::spawn(exe, args, &dir));
    match outside {
        Ok(started) => Ok(started),
        Err(e) => {
            crate::host::state::log(&format!("Could not leave the job: {e:#}"));
            spawn_detached_from_here(exe, args)
        }
    }
}

/// [`spawn_detached`] without the desktop's help.
pub fn spawn_detached_from_here(exe: &Path, args: &[&str]) -> Result<Detached> {
    if let Some(started) = create_detached(exe, args, true)? {
        return Ok(started);
    }
    create_detached(exe, args, false)?.context("CreateProcess answered nothing")
}

/// Nothing when it had to `leave` our job and that is not allowed.
fn create_detached(exe: &Path, args: &[&str], leave: bool) -> Result<Option<Detached>> {
    let exe = exe.to_string_lossy();
    let line = std::iter::once(exe.as_ref()).chain(args.iter().copied());
    let line = line.map(quote_win_arg).collect::<Vec<_>>().join(" ");
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let (exe, mut line) = (wide(&exe), wide(&line));
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        // With no output at all. Windows would otherwise copy ours.
        dwFlags: STARTF_USESTDHANDLES,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    let more = match leave {
        true => CREATE_BREAKAWAY_FROM_JOB,
        false => PROCESS_CREATION_FLAGS(0),
    };
    let created = unsafe {
        CreateProcessW(
            PCWSTR(exe.as_ptr()),
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            false,
            DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | more,
            None,
            PCWSTR::null(),
            &si,
            &mut pi,
        )
    };
    match created {
        Err(e) if leave && e.code() == ERROR_ACCESS_DENIED.to_hresult() => return Ok(None),
        created => created?,
    }
    unsafe {
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }
    Ok(Some(Detached {
        pid: pi.dwProcessId,
        kept_in_job: !leave,
    }))
}

/// Starts this vink with `args`, which must make it print what
/// [`spawn_detached`] answered and exit (`vink host --detach`). The process
/// that stays then has no parent that runs, so ending our process tree, as
/// some MCP clients do after each turn, does not end it.
pub fn spawn_orphan(exe: &Path, args: &[&str]) -> Result<Detached> {
    let out = std::process::Command::new(exe)
        .args(args)
        .stdin(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW_FLAG)
        .output()
        .with_context(|| format!("Could not start {}", exe.display()))?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    serde_json::from_slice(&out.stdout).context("It did not say which process it started")
}

/// An inheritable pipe whose read end stays with the agent.
fn output_pipe() -> Result<(HANDLE, HANDLE)> {
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: true.into(),
    };
    let (mut read, mut write) = (HANDLE::default(), HANDLE::default());
    unsafe {
        CreatePipe(&mut read, &mut write, Some(&sa), 0).context("CreatePipe failed")?;
        SetHandleInformation(read, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))
            .context("SetHandleInformation failed")?;
    }
    Ok((read, write))
}

/// An inheritable read handle on NUL: a captured process gets EOF on stdin
/// instead of waiting for input nobody sends.
fn null_input() -> Result<HANDLE> {
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: true.into(),
    };
    unsafe {
        windows::Win32::Storage::FileSystem::CreateFileW(
            windows::core::w!("NUL"),
            windows::Win32::Storage::FileSystem::FILE_GENERIC_READ.0,
            windows::Win32::Storage::FileSystem::FILE_SHARE_READ
                | windows::Win32::Storage::FileSystem::FILE_SHARE_WRITE,
            Some(&sa),
            windows::Win32::Storage::FileSystem::OPEN_EXISTING,
            windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .context("Opening NUL for stdin failed")
}

/// Starts `exe_path` suspended, puts it in a new run (Job Object), injects
/// the shim when asked, optionally attaches the in-agent crash mini-debugger,
/// and lets it run. With `capture_output`, stdout and stderr go to the run's
/// buffers; only those two pipe ends are inherited.
///
/// `program` is the instance's own version of `exe_path`, which then runs as
/// if it were there. `own_programs` does the same for what the app starts.
#[allow(clippy::too_many_arguments)]
fn spawn_run(
    exe_path: &Path,
    args: &[String],
    cwd: Option<&Path>,
    hide_rdp: bool,
    gamepad: bool,
    input: InputSource,
    capture_output: bool,
    label: Option<String>,
    crash_monitor: bool,
    instance: Option<String>,
    files: Option<&crate::instances::Files>,
    own_programs: bool,
    program: Option<&Path>,
    extra_env: &[(String, String)],
    recorded_env: &BTreeMap<String, String>,
    context: &LaunchContext,
    standard_rights: bool,
) -> Result<Spawned> {
    let started_ft = crate::runs::launch_time();
    // Backslashes in the program's own name: cmd.exe reads switches anywhere
    // in its command line, so "C:/Windows/System32/cmd.exe" would turn on /S.
    let mut cmdline = quote_win_arg(&exe_path.to_string_lossy().replace('/', "\\"));
    for a in args {
        cmdline.push(' ');
        cmdline.push_str(&quote_win_arg(a));
    }
    let cmd_wide: Vec<u16> = cmdline.encode_utf16().chain(std::iter::once(0)).collect();
    let app_wide: Vec<u16> = program
        .unwrap_or(exe_path)
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let cwd_wide: Option<Vec<u16>> = cwd.map(|p| {
        p.to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect()
    });

    // These go into the child's environment block only. Setting it on
    // the agent's own environment would leak into launches running on other
    // request threads at the same time.
    let env: Vec<(&str, &str)> = extra_env
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let env_block = (!env.is_empty()).then(|| environment_block(std::env::vars_os(), &env));

    let pipes = if capture_output {
        let out = output_pipe()?;
        let close = |handles: &[HANDLE]| unsafe {
            for h in handles {
                let _ = CloseHandle(*h);
            }
        };
        let err = output_pipe().inspect_err(|_| close(&[out.0, out.1]))?;
        let input = null_input().inspect_err(|_| close(&[out.0, out.1, err.0, err.1]))?;
        Some((out, err, input))
    } else {
        None
    };

    // Convert raw handles to usize for sending to the debugger thread when
    // spawning with DEBUG_PROCESS (WaitForDebugEventEx must run on the thread
    // that called CreateProcessW).
    let child_pipes: Option<[usize; 3]> = pipes.map(|((_, out_w), (_, err_w), input)| {
        [input.0 as usize, out_w.0 as usize, err_w.0 as usize]
    });
    let close_read_pipes = || {
        if let Some(((r1, _), (r2, _), _)) = pipes {
            unsafe {
                let _ = CloseHandle(r1);
                let _ = CloseHandle(r2);
            }
        }
    };

    let exe_display = program.unwrap_or(exe_path).display().to_string();
    // Kept until the process exists. As a number, to reach the debugger thread.
    let standard_token = if standard_rights {
        match crate::rights::standard_token() {
            Ok(token) => Some(token),
            Err(e) => {
                close_read_pipes();
                return Err(e.context(format!(
                    "{exe_display} was not started: it would have run with administrator rights. Set elevated = true in its profile (or pass --elevated) if it needs them"
                )));
            }
        }
    } else {
        None
    };
    let token_raw = standard_token.as_ref().map(|t| t.handle().0 as usize);
    // The shim is injected while the process is suspended, which a debugger
    // created with it would block: attach the debugger after resuming instead.
    let use_debug_create =
        crash_monitor && !hide_rdp && !gamepad && input.is_session() && instance.is_none();

    let spawn_suspended = move |extra_flags: u32| -> Result<(usize, usize, u32)> {
        let mut cmd_wide = cmd_wide;
        let mut flags = CREATE_SUSPENDED.0 | extra_flags;
        if env_block.is_some() {
            flags |= CREATE_UNICODE_ENVIRONMENT_FLAG;
        }
        let mut si = STARTUPINFOEXW {
            StartupInfo: STARTUPINFOW {
                cb: std::mem::size_of::<STARTUPINFOEXW>() as u32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut attr_buf: Vec<u8> = Vec::new();
        let inherit: [HANDLE; 3] = match child_pipes {
            Some([i, o, e]) => [
                HANDLE(i as *mut _),
                HANDLE(o as *mut _),
                HANDLE(e as *mut _),
            ],
            None => [HANDLE::default(); 3],
        };
        let close_child_ends = || {
            if child_pipes.is_some() {
                unsafe {
                    for h in inherit {
                        let _ = CloseHandle(h);
                    }
                }
            }
        };
        if child_pipes.is_some() {
            si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            si.StartupInfo.hStdInput = inherit[0];
            si.StartupInfo.hStdOutput = inherit[1];
            si.StartupInfo.hStdError = inherit[2];
            let mut size = 0usize;
            unsafe {
                let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
            }
            attr_buf = vec![0u8; size];
            let list = LPPROC_THREAD_ATTRIBUTE_LIST(attr_buf.as_mut_ptr().cast());
            let ready = unsafe {
                InitializeProcThreadAttributeList(Some(list), 1, None, &mut size).and_then(|_| {
                    UpdateProcThreadAttribute(
                        list,
                        0,
                        PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                        Some(inherit.as_ptr().cast()),
                        std::mem::size_of_val(&inherit),
                        None,
                        None,
                    )
                })
            };
            if let Err(e) = ready {
                close_child_ends();
                return Err(e).context("Preparing the output pipes failed");
            }
            si.lpAttributeList = list;
            // Console apps get no console window: their output is captured.
            flags |= EXTENDED_STARTUPINFO_PRESENT.0 | CREATE_NO_WINDOW_FLAG;
        } else {
            si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        }

        let mut pi = PROCESS_INFORMATION::default();
        let environment = env_block.as_ref().map(|b| b.as_ptr() as *const c_void);
        let cwd = cwd_wide
            .as_ref()
            .map(|w| PCWSTR(w.as_ptr()))
            .unwrap_or(PCWSTR::null());
        let create_res = unsafe {
            match token_raw {
                // A restricted copy of the agent's own token: no privilege needed.
                Some(token) => CreateProcessAsUserW(
                    Some(HANDLE(token as *mut _)),
                    PCWSTR(app_wide.as_ptr()),
                    Some(PWSTR(cmd_wide.as_mut_ptr())),
                    None,
                    None,
                    child_pipes.is_some(),
                    PROCESS_CREATION_FLAGS(flags),
                    environment,
                    cwd,
                    &si.StartupInfo,
                    &mut pi,
                ),
                None => CreateProcessW(
                    PCWSTR(app_wide.as_ptr()),
                    Some(PWSTR(cmd_wide.as_mut_ptr())),
                    None,
                    None,
                    child_pipes.is_some(),
                    PROCESS_CREATION_FLAGS(flags),
                    environment,
                    cwd,
                    &si.StartupInfo,
                    &mut pi,
                ),
            }
        };
        if !si.lpAttributeList.0.is_null() {
            unsafe { DeleteProcThreadAttributeList(si.lpAttributeList) };
        }
        drop(attr_buf);
        // The child now has its own copies of the write/input ends (or failed).
        close_child_ends();
        if let Err(e) = create_res {
            if e.code() == ERROR_ELEVATION_REQUIRED.to_hresult() && token_raw.is_some() {
                bail!(
                    "{exe_display} asks to run as administrator. The elevated agent starts apps with your standard rights unless they need administrator rights. If it does not really need them, set run_as_invoker = true in its profile (or pass --run-as-invoker); if it does, set elevated = true (or pass --elevated)."
                );
            }
            if e.code() == ERROR_ELEVATION_REQUIRED.to_hresult() {
                bail!(
                    "{exe_display} asks to run as administrator, and this agent runs without administrator rights. If the app does not really need them, set run_as_invoker = true in its profile (or pass --run-as-invoker). Otherwise use the elevated agent: run `vink autostart install --elevated` and `vink allow add <profile or exe>`, set elevated = true in the profile, then restart the session with `vink shutdown` and `vink up`."
                );
            }
            return Err(e).with_context(|| format!("Failed to spawn process: {exe_display}"));
        }
        if extra_flags & DEBUG_PROCESS.0 != 0 {
            let _ = unsafe { DebugSetProcessKillOnExit(false) };
        }
        Ok((
            pi.hProcess.0 as usize,
            pi.hThread.0 as usize,
            pi.dwProcessId,
        ))
    };

    let (pi_proc, pi_thread, pid, dbg_start_tx) = if use_debug_create {
        let (tx_pi, rx_pi) = std::sync::mpsc::channel();
        let (tx_run, rx_run) = std::sync::mpsc::channel::<String>();
        std::thread::Builder::new()
            .name("vink-dbg".into())
            .spawn(move || {
                let created = spawn_suspended(DEBUG_PROCESS.0);
                let ok = created.is_ok();
                let _ = tx_pi.send(created);
                if ok && let Ok(run_id) = rx_run.recv() {
                    crate::crash::run_debug_loop(run_id);
                }
            })
            .context("Spawning crash monitor thread failed")?;
        let created = rx_pi
            .recv()
            .context("Crash monitor thread exited before CreateProcessW")?;
        match created {
            Ok((hp, ht, pid)) => (
                HANDLE(hp as *mut _),
                HANDLE(ht as *mut _),
                pid,
                Some(tx_run),
            ),
            Err(e) => {
                close_read_pipes();
                return Err(e);
            }
        }
    } else {
        match spawn_suspended(0) {
            Ok((hp, ht, pid)) => (HANDLE(hp as *mut _), HANDLE(ht as *mut _), pid, None),
            Err(e) => {
                close_read_pipes();
                return Err(e);
            }
        }
    };

    if program.is_some() {
        let original = exe_path.to_string_lossy().replace('/', "\\");
        // SAFETY: just created, and suspended.
        if let Err(e) = unsafe { crate::early::run_as(pi_proc.0, &original) } {
            unsafe {
                let _ = TerminateProcess(pi_proc, 1);
                let _ = CloseHandle(pi_thread);
                let _ = CloseHandle(pi_proc);
            }
            close_read_pipes();
            bail!("The instance's own version of {original} could not start: {e}");
        }
    }

    let mut shim_flags = 0usize;
    if own_programs && files.is_some() {
        shim_flags |= crate::shim::FLAG_OWN_PROGRAMS;
    }
    if hide_rdp {
        shim_flags |= crate::shim::FLAG_HIDE_RDP;
    }
    if gamepad {
        shim_flags |= crate::shim::FLAG_XINPUT;
    }
    if !input.is_session() {
        shim_flags |= crate::shim::FLAG_INPUT;
    }
    // Without an instance, it keeps this copy from finding those that have one.
    if instance.is_some() || shim_flags != 0 {
        shim_flags |= crate::shim::FLAG_INSTANCE;
    }
    let mut shim_injected = false;
    let shim_note;
    if shim_flags == 0 {
        shim_note = Some("shim not requested".into());
    } else {
        let mut is_wow64 = BOOL(0);
        let target_is_32bit =
            unsafe { IsWow64Process(pi_proc, &mut is_wow64).is_ok() } && is_wow64.as_bool();
        if target_is_32bit {
            shim_note = Some(
                "Target executable is 32-bit (WoW64); x64 vink_shim.dll skipped. If it spawns a 64-bit game exe, try launching the 64-bit game exe directly.".into(),
            );
        } else if let Some(dll) = resolve_shim_dll_path() {
            if gamepad {
                let _ = crate::gamepad::prepare_for_launch(pid, false);
            }
            let own_version = |name: &str| {
                let stored = files?.stored(&exe_path.parent()?.join(name))?;
                stored.is_file().then(|| stored.display().to_string())
            };
            let own_version = files.map(|_| &own_version as crate::shim::OwnVersion);
            match unsafe {
                crate::shim::inject_into_process(pi_proc, &dll, shim_flags, own_version)
            } {
                Ok(note) => {
                    shim_injected = true;
                    shim_note = note;
                    if gamepad {
                        let _ = crate::gamepad::prepare_for_launch(pid, true);
                    }
                }
                Err(e) => shim_note = Some(format!("Failed to inject vink_shim.dll: {e:#}")),
            }
        } else {
            shim_note =
                Some("vink_shim.dll not found next to vink.exe; launched without shim".into());
        }
    }

    // In the job before it runs, so every child it starts joins too.
    let run_id = crate::runs::register(crate::runs::NewProcess {
        process: pi_proc,
        pid,
        exe: &exe_path.to_string_lossy(),
        args,
        env: recorded_env,
        label,
        instance,
        output: pipes.map(|((out_r, _), (err_r, _), _)| (out_r, err_r)),
        started_ft,
        origin: Origin::of(context, recorded_env),
        keep: crate::history::keep(context.keep.as_ref()),
    });
    if let Some(tx) = dbg_start_tx {
        let _ = tx.send(run_id.clone());
    }
    if crash_monitor && !use_debug_create {
        // Before it runs, so the processes it starts are watched as well.
        let _ = crate::runs::debug_children(&run_id);
    }
    unsafe {
        let _ = ResumeThread(pi_thread);
        let _ = CloseHandle(pi_thread);
    }
    if crash_monitor && !use_debug_create {
        crate::crash::attach_debugger(run_id.clone(), pid);
    }
    Ok(Spawned {
        pid,
        run_id,
        shim_injected,
        shim_note,
    })
}

/// Inputs to [`detect_handover`], deciding whether a newly launched copy
/// probably passed its launch to an already-running copy and exited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HandoverInput<'a> {
    pub started_as_copy: bool,
    pub instance_name: Option<&'a str>,
    pub exe_name: &'a str,
    pub run_ended: bool,
    pub exit_code: Option<u32>,
    pub duration_ms: u64,
    pub window_ms: u64,
    pub window_shown: bool,
    pub other_copy_alive: bool,
}

/// Returns a clear warning when a launched copy ended quickly with exit code 0
/// without showing a window while another copy of the same executable is still
/// running. `window_ms == 0` disables detection.
pub(crate) fn detect_handover(i: &HandoverInput<'_>) -> Option<String> {
    if i.window_ms == 0
        || !i.started_as_copy
        || !i.run_ended
        || i.exit_code != Some(0)
        || i.window_shown
        || i.duration_ms > i.window_ms
        || !i.other_copy_alive
    {
        return None;
    }
    let subject = match i.instance_name {
        Some(name) => format!("Instance '{name}' ({})", i.exe_name),
        None => i.exe_name.to_string(),
    };
    let not_running = match i.instance_name {
        Some(name) => format!("instance '{name}' is not running"),
        None => "this copy is not running".to_string(),
    };
    Some(format!(
        "{subject} exited with code 0 after {} ms without showing a window while another copy is still running. The app probably passed the launch to the running copy, so {not_running}. Add the app's single-instance named objects to [instances] objects in the profile, or pass an app option that allows several copies.",
        i.duration_ms
    ))
}

/// The warning for an app that opened its window in a copy that was already
/// running, as Windows 11 Notepad does.
fn handed_to_run(instance_name: Option<&str>, exe_name: &str, owner: &str) -> String {
    let this = match instance_name {
        Some(name) => format!("instance '{name}'"),
        None => "this copy".to_string(),
    };
    format!(
        "{exe_name} opened its window in {owner}, which was already running, so {this} has no window of its own. Add the app's single-instance named objects to [instances] objects in the profile, or pass an app option that allows several copies."
    )
}

fn run_has_visible_window(run_id: &str) -> bool {
    let pids = crate::runs::pids_of(run_id);
    if pids.is_empty() {
        return false;
    }
    list_windows(false)
        .into_iter()
        .any(|w| w.visible && w.width > 0 && w.height > 0 && pids.contains(&w.pid))
}

fn other_copy_alive(run_id: &str, exe_name: &str, wait_process: Option<&str>) -> bool {
    let own = crate::runs::pids_of(run_id);
    if find_pids_in_current_session(exe_name)
        .into_iter()
        .any(|p| !own.contains(&p))
    {
        return true;
    }
    if let Some(target) = wait_process
        && !process_name_matches(exe_name, target)
        && find_pids_in_current_session(target)
            .into_iter()
            .any(|p| !own.contains(&p))
    {
        return true;
    }
    false
}

/// What to launch and how.
pub struct LaunchSpec<'a> {
    pub exe: &'a str,
    pub args: &'a [String],
    pub env: &'a BTreeMap<String, String>,
    pub working_dir: Option<&'a str>,
    pub wait_process: Option<&'a str>,
    pub timeout_ms: u64,
    pub run_as_invoker: bool,
    /// Keep administrator rights. An elevated agent otherwise starts the app
    /// with the user's standard rights (see [`crate::rights`]).
    pub elevated: bool,
    pub hide_rdp: bool,
    pub gamepad: bool,
    pub input: InputSource,
    pub steam: bool,
    pub instance: Option<&'a crate::protocol::Instance>,
    /// Run the instance's own versions of programs, where it has them. Not
    /// for an agent that only starts the files an administrator allowed.
    pub own_programs: bool,
    pub capture_output: bool,
    pub label: Option<String>,
    pub crash_monitor: bool,
    pub handover_ms: Option<u64>,
    /// What the client knows of the launch, for its history.
    pub context: LaunchContext,
}

pub fn launch_app(spec: LaunchSpec) -> Result<LaunchResult> {
    let LaunchSpec {
        exe,
        args,
        env: user_env,
        working_dir,
        wait_process,
        timeout_ms,
        run_as_invoker,
        elevated,
        hide_rdp,
        gamepad,
        input,
        steam,
        instance,
        own_programs,
        capture_output,
        label,
        crash_monitor,
        handover_ms,
        context,
    } = spec;
    let standard_rights = crate::rights::drops_rights(elevated);
    let exe_path = Path::new(exe);
    let files = match instance {
        Some(instance) => crate::instances::Files::of(exe_path, instance)?,
        None => None,
    };
    let own = files
        .as_ref()
        .and_then(|f| f.stored(exe_path))
        .filter(|p| p.is_file());
    let shared = own.as_deref().and_then(|own| {
        if !own_programs {
            Some("this agent only starts the files an administrator allowed")
        } else if !crate::early::is_64_bit(own) {
            Some("it is not a 64-bit program")
        } else {
            None
        }
    });
    let program = own.filter(|_| shared.is_none());
    if program.is_none() && !exe_path.exists() {
        bail!("Executable not found: {exe}");
    }
    let exe_name = exe_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| exe.to_string());
    let handover_window_ms = handover_ms.unwrap_or(crate::profile::DEFAULT_HANDOVER_MS);

    let cwd_owned: Option<PathBuf> = if let Some(dir) = working_dir {
        Some(PathBuf::from(dir))
    } else {
        exe_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
    };

    let crate::steam::Bridge {
        env: steam_env,
        mut warnings,
    } = if steam {
        crate::steam::connect(exe_path)?
    } else {
        Default::default()
    };
    if let Some(why) = shared {
        warnings.push(format!(
            "The instance has its own version of {exe_name}, but the original one was started: {why}"
        ));
    }
    // Order matters: later entries win for the same variable name.
    // Profile/instance env overrides steam and run_as_invoker; vink's own
    // shim variables come last so the shim always sees what it expects.
    let mut env: Vec<(String, String)> = steam_env
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    if run_as_invoker {
        env.push(("__COMPAT_LAYER".into(), "RunAsInvoker".into()));
    }
    for (k, v) in user_env {
        env.push((k.clone(), v.clone()));
    }
    if let Some(instance) = instance {
        instance.check()?;
        // Read by the shim; child processes inherit them.
        env.push(("VINK_INSTANCE".into(), instance.name.clone()));
        env.push(("VINK_INSTANCE_OBJECTS".into(), instance.objects.join("\n")));
    }
    if let Some(files) = &files {
        env.extend(
            files
                .prepare()?
                .into_iter()
                .map(|(k, v)| (k.to_string(), v)),
        );
        // Only `vink instances` reads it: not a reason to refuse the launch.
        let _ = files.record_metadata(exe_path, None);
    }

    // What already ran before the launch, so the wait prefers what it started.
    let exe_pids_before = find_pids_in_current_session(&exe_name);
    let before = wait_process.map(|name| {
        let windows: Vec<isize> = matching_windows(name).iter().map(|w| w.hwnd).collect();
        (find_pids_in_current_session(name), windows)
    });

    let launch_started = Instant::now();
    let spawned = spawn_run(
        exe_path,
        args,
        cwd_owned.as_deref(),
        hide_rdp,
        gamepad,
        input,
        capture_output,
        label,
        crash_monitor,
        instance.map(|i| i.name.clone()),
        files.as_ref(),
        own_programs,
        program.as_deref(),
        &env,
        user_env,
        &context,
        standard_rights,
    )?;
    if !input.is_session() && !crate::app_input::has_own_input(spawned.pid) {
        warnings.push(format!(
            "The app has no keyboard and mouse of its own, so it shares the session's: {}",
            spawned
                .shim_note
                .as_deref()
                .unwrap_or("vink_shim.dll could not set them up")
        ));
    }
    if instance.is_some() && !spawned.shim_injected {
        warnings.push(format!(
            "The instance is not separated from other copies of the app: {}",
            spawned
                .shim_note
                .as_deref()
                .unwrap_or("vink_shim.dll was not injected")
        ));
    } else if files.is_some() {
        warnings.extend(spawned.shim_note.clone());
    }
    let mut result = LaunchResult {
        launched_pid: spawned.pid,
        target_pid: None,
        target_hwnd: None,
        shim_injected: spawned.shim_injected,
        shim_note: spawned.shim_note,
        elevated: crate::setup::is_current_process_elevated() && !standard_rights,
        run_id: Some(spawned.run_id.clone()),
        target_ownership: None,
        args: args.to_vec(),
        env: user_env.clone(),
        instance_files: files.map(|f| f.store.display().to_string()),
        instance_program: program.map(|p| p.display().to_string()),
        warnings,
    };

    let Some(target_proc) = wait_process else {
        // Without a wait_process, only watch briefly when starting an explicit
        // instance next to another running copy of the same executable.
        if instance.is_some() && !exe_pids_before.is_empty() && handover_window_ms > 0 {
            let watch_until = launch_started + Duration::from_millis(handover_window_ms);
            while Instant::now() < watch_until {
                if run_has_visible_window(&spawned.run_id) {
                    break;
                }
                if let Ok(info) = crate::runs::info(&spawned.run_id)
                    && !info.running
                {
                    let duration_ms = crate::runs::duration_ms(&spawned.run_id)
                        .unwrap_or_else(|| launch_started.elapsed().as_millis() as u64);
                    if let Some(warning) = detect_handover(&HandoverInput {
                        started_as_copy: true,
                        instance_name: instance.map(|i| i.name.as_str()),
                        exe_name: &exe_name,
                        run_ended: true,
                        exit_code: info.exit_code,
                        duration_ms,
                        window_ms: handover_window_ms,
                        window_shown: false,
                        other_copy_alive: other_copy_alive(&spawned.run_id, &exe_name, None),
                    }) {
                        result.warnings.push(warning);
                    }
                    break;
                }
                thread::sleep(Duration::from_millis(150));
            }
        }
        return Ok(result);
    };

    let (pids_before, windows_before) = before.unwrap_or_default();
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1_000));
    let mut target_pid = None;
    let mut target_hwnd = None;
    // A window that was already open, used only if nothing new shows up.
    let mut old_window = None;
    let mut window_shown = false;
    let mut run_ended_at: Option<Instant> = None;
    // A new window that another run's process opened, and that run.
    let mut handed: Option<(u32, isize, String)> = None;

    while Instant::now() < deadline {
        let windows = matching_windows(target_proc);
        let mut own_window = None;
        for w in windows
            .iter()
            .filter(|w| !pids_before.contains(&w.pid) || !windows_before.contains(&w.hwnd))
        {
            match crate::runs::other_owner(&spawned.run_id, w.pid) {
                None => {
                    own_window = Some(w);
                    break;
                }
                Some((id, label)) if handed.is_none() => {
                    let owner = crate::runs::describe(&id, label.as_deref());
                    handed = Some((w.pid, w.hwnd, owner));
                }
                Some(_) => {}
            }
        }
        if let Some(win) = own_window {
            window_shown = true;
            target_pid = Some(win.pid);
            target_hwnd = Some(win.hwnd);
            break;
        }
        // The other copy may just have opened a dialog of its own, so this one
        // still gets some time to show a window.
        if handed.is_some()
            && (launch_started.elapsed() >= Duration::from_millis(handover_window_ms)
                || crate::runs::info(&spawned.run_id).is_ok_and(|i| !i.running))
        {
            break;
        }
        if !window_shown && run_has_visible_window(&spawned.run_id) {
            window_shown = true;
        }
        if old_window.is_none() {
            old_window = windows.first().map(|w| (w.pid, w.hwnd));
        }
        let new_target_pid = find_pids_in_current_session(target_proc)
            .into_iter()
            .find(|p| !pids_before.contains(p));
        if target_pid.is_none() {
            target_pid = new_target_pid;
        }
        if let Ok(info) = crate::runs::info(&spawned.run_id)
            && !info.running
        {
            let ended_at = *run_ended_at.get_or_insert_with(Instant::now);
            // If launch_exe is the target process itself and it already exited
            // without leaving a live replacement, stop waiting after a brief grace.
            if process_name_matches(&exe_name, target_proc)
                && new_target_pid.is_none()
                && ended_at.elapsed() >= Duration::from_millis(500)
            {
                break;
            }
        }
        thread::sleep(Duration::from_millis(250));
    }

    if target_hwnd.is_none()
        && !window_shown
        && let Some((pid, hwnd, owner)) = handed
    {
        result.warnings.push(handed_to_run(
            instance.map(|i| i.name.as_str()),
            &exe_name,
            &owner,
        ));
        // Whoever asked for a named copy must not be sent to another one.
        if instance.is_none() {
            result.target_pid = Some(pid);
            result.target_hwnd = Some(hwnd);
        }
        return Ok(result);
    }

    if target_hwnd.is_none() {
        let info = crate::runs::info(&spawned.run_id).ok();
        let run_ended = info.as_ref().is_some_and(|i| !i.running);
        let exit_code = info.as_ref().and_then(|i| i.exit_code);
        let duration_ms = crate::runs::duration_ms(&spawned.run_id).unwrap_or_else(|| {
            run_ended_at
                .unwrap_or_else(Instant::now)
                .saturating_duration_since(launch_started)
                .as_millis() as u64
        });
        let started_as_copy =
            instance.is_some() || !exe_pids_before.is_empty() || !pids_before.is_empty();
        if let Some(warning) = detect_handover(&HandoverInput {
            started_as_copy,
            instance_name: instance.map(|i| i.name.as_str()),
            exe_name: &exe_name,
            run_ended,
            exit_code,
            duration_ms,
            window_ms: handover_window_ms,
            window_shown,
            other_copy_alive: other_copy_alive(&spawned.run_id, &exe_name, Some(target_proc)),
        }) {
            result.warnings.push(warning);
            return Ok(result);
        }
    }

    // What was there before the launch belongs to another copy, so it is never
    // the answer for a named one.
    if instance.is_none() {
        if target_hwnd.is_none()
            && let Some((pid, hwnd)) = old_window
        {
            target_pid = Some(pid);
            target_hwnd = Some(hwnd);
        }
        if target_pid.is_none() {
            target_pid = pids_before.first().copied();
        }
    }

    result.target_pid = target_pid;
    result.target_hwnd = target_hwnd;
    if let Some(pid) = target_pid {
        if gamepad && pid != spawned.pid {
            let _ = crate::gamepad::prepare_for_launch(pid, spawned.shim_injected);
        }
        result.target_ownership = crate::runs::adopt(&spawned.run_id, pid);
        if let Ok(info) = crate::runs::info(&spawned.run_id) {
            result.warnings.extend(info.warnings);
            result
                .warnings
                .extend(info.covered_by.iter().map(crate::cover::describe));
        }
    }
    if let Some(hwnd) = target_hwnd {
        crate::wgc::arm_window(hwnd, Some(&spawned.run_id));
    }
    Ok(result)
}

pub fn kill_process(pid: Option<u32>, process_name: Option<&str>) -> Result<Vec<u32>> {
    let mut targets = Vec::new();
    if let Some(p) = pid {
        ensure_in_current_session(p)?;
        targets.push(p);
    }
    if let Some(name) = process_name {
        targets.extend(find_pids_in_current_session(name));
    }
    targets.sort_unstable();
    targets.dedup();

    if targets.is_empty() {
        bail!("No matching processes found to terminate");
    }

    Ok(crate::runs::killing(&targets, || terminate(&targets)))
}

/// Ends each of `pids` and returns the ones it could end.
fn terminate(pids: &[u32]) -> Vec<u32> {
    let mut killed = Vec::new();
    for &p in pids {
        unsafe {
            if let Ok(handle) = OpenProcess(PROCESS_TERMINATE, false, p) {
                if TerminateProcess(handle, 1).is_ok() {
                    killed.push(p);
                }
                let _ = CloseHandle(handle);
            }
        }
    }
    killed
}

pub fn wait_for_window(
    process_name: Option<&str>,
    title_contains: Option<&str>,
    run_id: Option<&str>,
    gone: bool,
    timeout_ms: u64,
) -> Result<Option<WindowInfo>> {
    if process_name.is_none() && title_contains.is_none() && run_id.is_none() {
        bail!("wait-window requires --process, --title, or --run");
    }
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(250));
    loop {
        let found = find_window(None, process_name, title_contains, run_id)?
            .filter(|w| w.visible && w.width > 0 && w.height > 0);
        if gone {
            if found.is_none() {
                return Ok(None);
            }
        } else if let Some(w) = found {
            return Ok(Some(w));
        }

        if Instant::now() >= deadline {
            let what = if gone { "disappear" } else { "appear" };
            return Err(crate::failure::Failure::timeout(format!(
                "Timed out after {timeout_ms}ms waiting for window to {what}"
            ))
            .into());
        }
        // Inside a batch, ends when a person takes control.
        crate::turns::pause(Duration::from_millis(150))?;
    }
}

pub fn query_process_status(
    pid: Option<u32>,
    process_name: Option<&str>,
) -> Result<ProcessStatusResult> {
    if pid.is_none() && process_name.is_none() {
        bail!("process-status requires --pid and/or --process");
    }

    if let Some(p) = pid {
        // A run keeps its processes' handles, so their exit codes survive.
        if let Some(exit_code) = crate::runs::exit_code_of(p) {
            return Ok(ProcessStatusResult {
                running: exit_code.is_none(),
                pids: if exit_code.is_none() { vec![p] } else { vec![] },
                exit_code,
            });
        }
        if process_session_id(p).is_some_and(|s| s != crate::setup::current_session_id()) {
            bail!(
                "PID {p} does not run in this session; vink only reports on processes in its own session"
            );
        }
        unsafe {
            if let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, p) {
                let mut code = 0u32;
                let ok = GetExitCodeProcess(handle, &mut code).is_ok();
                let _ = CloseHandle(handle);
                if ok {
                    let running = code == STILL_ACTIVE.0 as u32;
                    return Ok(ProcessStatusResult {
                        running,
                        pids: if running { vec![p] } else { vec![] },
                        exit_code: if running { None } else { Some(code) },
                    });
                }
            }
        }
        return Ok(ProcessStatusResult {
            running: false,
            pids: vec![],
            exit_code: None,
        });
    }

    let pids = process_name
        .map(find_pids_in_current_session)
        .unwrap_or_default();
    Ok(ProcessStatusResult {
        running: !pids.is_empty(),
        pids,
        exit_code: None,
    })
}

fn find_in_path(exe_name: &str) -> Option<PathBuf> {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn resolve_pwsh_executable() -> Option<PathBuf> {
    // Prefer standard MSI/winget installation over WindowsApps Store execution aliases.
    let standard = PathBuf::from(r"C:\Program Files\PowerShell\7\pwsh.exe");
    if standard.is_file() {
        return Some(standard);
    }
    if let Some(p) = find_in_path("pwsh.exe") {
        return Some(p);
    }
    None
}

fn spawn_shell_process(
    exe_path: &Path,
    args: &[&str],
    working_dir: Option<&str>,
) -> std::io::Result<std::process::Child> {
    let mut cmd = Command::new(exe_path);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW_FLAG);

    if let Some(dir) = working_dir {
        cmd.current_dir(dir);
    }
    cmd.spawn()
}

/// Bytes kept of each of an `exec` command's stdout and stderr.
const EXEC_OUTPUT_CAP: usize = 1024 * 1024;

/// Reads a pipe to the end, keeping the first `cap` bytes. The rest is read
/// and dropped, so the command never blocks on a full pipe. Returns the text
/// and whether anything was dropped.
fn read_capped(pipe: Option<impl Read>, cap: usize) -> (String, bool) {
    let Some(mut pipe) = pipe else {
        return (String::new(), false);
    };
    let mut kept = Vec::new();
    let _ = pipe.by_ref().take(cap as u64).read_to_end(&mut kept);
    let dropped = std::io::copy(&mut pipe, &mut std::io::sink()).unwrap_or(0);
    (String::from_utf8_lossy(&kept).into_owned(), dropped > 0)
}

pub fn exec_command(
    command: &str,
    shell: ExecShell,
    working_dir: Option<&str>,
    timeout_ms: u64,
) -> Result<ExecResult> {
    let ps_args = ["-NoProfile", "-NonInteractive", "-Command", command];
    let (mut child, shell_label): (std::process::Child, &'static str) = match shell {
        ExecShell::Auto => {
            if let Some(pwsh) = resolve_pwsh_executable() {
                match spawn_shell_process(&pwsh, &ps_args, working_dir) {
                    Ok(c) => (c, "pwsh"),
                    Err(_) => {
                        let c =
                            spawn_shell_process(Path::new("powershell.exe"), &ps_args, working_dir)
                                .context(
                                    "Failed to spawn fallback powershell.exe after pwsh failed",
                                )?;
                        (c, "powershell")
                    }
                }
            } else {
                let c = spawn_shell_process(Path::new("powershell.exe"), &ps_args, working_dir)
                    .context("Failed to spawn powershell.exe")?;
                (c, "powershell")
            }
        }
        ExecShell::Pwsh => {
            let pwsh = resolve_pwsh_executable().unwrap_or_else(|| PathBuf::from("pwsh.exe"));
            let c = spawn_shell_process(&pwsh, &ps_args, working_dir)
                .with_context(|| format!("Failed to spawn pwsh ('{}')", pwsh.display()))?;
            (c, "pwsh")
        }
        ExecShell::Powershell => {
            let c = spawn_shell_process(Path::new("powershell.exe"), &ps_args, working_dir)
                .context("Failed to spawn powershell.exe")?;
            (c, "powershell")
        }
        ExecShell::Cmd => {
            let cmd_args = ["/C", command];
            let c = spawn_shell_process(Path::new("cmd.exe"), &cmd_args, working_dir)
                .context("Failed to spawn cmd.exe")?;
            (c, "cmd")
        }
    };

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_thread = thread::spawn(move || read_capped(stdout_pipe, EXEC_OUTPUT_CAP));
    let stderr_thread = thread::spawn(move || read_capped(stderr_pipe, EXEC_OUTPUT_CAP));

    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(500));
    let mut exit_code: Option<i32> = None;
    let mut timed_out = false;

    loop {
        if let Some(status) = child.try_wait()? {
            exit_code = status.code();
            break;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }

    let (stdout, stdout_truncated) = stdout_thread.join().unwrap_or_default();
    let (stderr, stderr_truncated) = stderr_thread.join().unwrap_or_default();

    Ok(ExecResult {
        shell_used: shell_label.to_string(),
        exit_code,
        stdout,
        stderr,
        timed_out,
        stdout_truncated,
        stderr_truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staged_copy_replaces_a_planted_file() {
        let dir = std::env::temp_dir().join(format!("vink_stage_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("vink_shim.dll");
        std::fs::write(&src, b"real shim").unwrap();
        let out = dir.join("staged");

        let first = stage_verified_copy(&src, &out).unwrap();
        assert_eq!(std::fs::read(&first).unwrap(), b"real shim");

        // Someone replaces the staged copy under the same name.
        std::fs::write(&first, b"planted").unwrap();
        let second = stage_verified_copy(&src, &out).unwrap();
        assert_eq!(second, first);
        assert_eq!(std::fs::read(&second).unwrap(), b"real shim");

        // A new build gets a new name.
        std::fs::write(&src, b"rebuilt shim").unwrap();
        assert_ne!(stage_verified_copy(&src, &out).unwrap(), first);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn environment_block_overrides_and_sorts() {
        let vars = [("Path", r"C:\bin"), ("__compat_layer", "Old"), ("A", "1")]
            .map(|(k, v)| (k.into(), v.into()));
        let block = environment_block(vars, &[("__COMPAT_LAYER", "RunAsInvoker")]);
        let text = String::from_utf16(&block).unwrap();
        assert_eq!(text, "A=1\0Path=C:\\bin\0__COMPAT_LAYER=RunAsInvoker\0\0");
        // The agent's own environment is untouched.
        assert!(std::env::var_os("__COMPAT_LAYER").is_none());
    }

    #[test]
    fn environment_block_later_overrides_win_case_insensitively() {
        let vars = [
            ("Path", r"C:\bin"),
            ("MYGAME_PROFILE", "default"),
            ("__COMPAT_LAYER", "Old"),
        ]
        .map(|(k, v)| (k.into(), v.into()));
        // Later overrides replace earlier ones with the same name (any case).
        let block = environment_block(
            vars,
            &[
                ("__COMPAT_LAYER", "RunAsInvoker"),
                ("SteamAppId", "100"),
                ("mygame_profile", "b"),
                ("__compat_layer", "Custom"),
                ("VINK_INSTANCE", "b"),
            ],
        );
        let text = String::from_utf16(&block).unwrap();
        assert_eq!(
            text,
            "mygame_profile=b\0Path=C:\\bin\0SteamAppId=100\0VINK_INSTANCE=b\0__compat_layer=Custom\0\0"
        );
    }

    #[test]
    fn launch_passes_args_and_env_and_reports_only_requested_env() {
        let env = BTreeMap::from([("VINK_TEST_PROFILE".into(), "b".into())]);
        let args = vec!["/c".into(), "echo %VINK_TEST_PROFILE%".into()];
        let res = launch_app(LaunchSpec {
            exe: r"C:\Windows\System32\cmd.exe",
            args: &args,
            env: &env,
            working_dir: None,
            wait_process: None,
            timeout_ms: 5_000,
            run_as_invoker: false,
            elevated: false,
            hide_rdp: false,
            gamepad: false,
            input: InputSource::Session,
            steam: false,
            instance: None,
            own_programs: false,
            capture_output: true,
            label: Some("env-launch-test".into()),
            crash_monitor: false,
            handover_ms: None,
            context: Default::default(),
        })
        .unwrap();

        assert_eq!(res.args, args);
        assert_eq!(res.env, env);
        let run_id = res.run_id.unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let info = crate::runs::info(&run_id).unwrap();
            if !info.running {
                assert_eq!(info.args, args);
                assert_eq!(info.env, env);
                let out = crate::runs::output(&run_id, 10).unwrap();
                assert!(
                    out.stdout.iter().any(|l| l.trim() == "b"),
                    "stdout: {:?}",
                    out.stdout
                );
                break;
            }
            assert!(Instant::now() < deadline, "cmd.exe did not exit in time");
            thread::sleep(Duration::from_millis(20));
        }
    }

    const OWN_PROGRAM: &str = "VINK_TEST_OWN_PROGRAM";

    /// Not a test on its own: the app of the next one. Says which file it is
    /// and which one it believes to be, and starts the program next to it.
    #[test]
    fn app_that_starts_another() {
        let Ok(starts) = std::env::var(OWN_PROGRAM) else {
            return;
        };
        let me = std::env::current_exe().unwrap();
        let name = me.file_name().unwrap().to_string_lossy();
        let real = process_image_path_for_pid(std::process::id()).unwrap();
        println!("{name} is {} as {}", real.display(), me.display());
        let mut commands = vec![Command::new(me.with_file_name("inner.exe"))];
        if starts == "by name" {
            commands.push(Command::new("inner.exe"));
        }
        if starts != "nothing" {
            for mut command in commands {
                let out = command
                    .args(std::env::args().skip(1))
                    .env(OWN_PROGRAM, "nothing")
                    .output()
                    .unwrap();
                print!("{}", String::from_utf8_lossy(&out.stdout));
            }
        }
    }

    #[test]
    fn an_instance_runs_its_own_programs() {
        if resolve_shim_dll_path().is_none_or(|dll| !dll.exists()) {
            eprintln!("skipped: `cargo build -p vink-shim` makes the DLL it needs");
            return;
        }
        let root = std::env::temp_dir().join(format!("vink_own_{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let me = std::env::current_exe().unwrap();
        let outer = root.join("outer.exe");
        for name in ["outer.exe", "inner.exe"] {
            std::fs::copy(&me, root.join(name)).unwrap();
        }
        let instance = crate::protocol::Instance {
            name: "own".into(),
            objects: Vec::new(),
            folders: vec!["{app_dir}".into()],
        };
        let files = crate::instances::Files::of(&outer, &instance)
            .unwrap()
            .unwrap();
        let own = |name: &str| files.stored(&root.join(name)).unwrap();
        let args = [
            "--exact",
            "process::tests::app_that_starts_another",
            "--nocapture",
        ]
        .map(String::from);
        let run = |starts: &str, own_programs: bool| {
            let env = BTreeMap::from([(OWN_PROGRAM.to_string(), starts.to_string())]);
            let launch = launch_app(LaunchSpec {
                exe: &outer.display().to_string(),
                args: &args,
                env: &env,
                working_dir: None,
                wait_process: None,
                timeout_ms: 5_000,
                run_as_invoker: false,
                elevated: false,
                hide_rdp: false,
                gamepad: false,
                input: InputSource::Session,
                steam: false,
                instance: Some(&instance),
                own_programs,
                capture_output: true,
                label: None,
                crash_monitor: false,
                handover_ms: None,
                context: Default::default(),
            })
            .unwrap();
            let run_id = launch.run_id.clone().unwrap();
            let deadline = Instant::now() + Duration::from_secs(60);
            while crate::runs::info(&run_id).unwrap().running {
                assert!(Instant::now() < deadline, "it did not end");
                thread::sleep(Duration::from_millis(20));
            }
            let out = crate::runs::output(&run_id, 50).unwrap();
            let said: Vec<String> = out
                .stdout
                .into_iter()
                .filter(|line| line.contains(" as "))
                .collect();
            (launch, said)
        };
        let says = |name: &str, from: &Path| {
            let (from, to) = (from.join(name), root.join(name));
            format!("{name} is {} as {}", from.display(), to.display())
        };
        let store = own("inner.exe").parent().unwrap().to_path_buf();

        let mut seen = vec![run("by path", true)];
        std::fs::create_dir_all(&store).unwrap();
        std::fs::copy(&me, own("inner.exe")).unwrap();
        seen.push(run("by name", true));
        std::fs::copy(&me, own("outer.exe")).unwrap();
        seen.push(run("by name", true));
        seen.push(run("by path", false));
        // Windows may hold a program for a moment after it ended.
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while let Err(e) = std::fs::remove_file(&outer) {
            assert!(std::time::Instant::now() < until, "{e}");
            std::thread::sleep(Duration::from_millis(50));
        }
        seen.push(run("nothing", true));
        let _ = files.forget();
        let _ = std::fs::remove_dir(files.store.parent().unwrap());
        let _ = std::fs::remove_dir_all(&root);

        let said: Vec<_> = seen.iter().map(|(_, said)| said.clone()).collect();
        let (outer, inner) = (|at| says("outer.exe", at), |at| says("inner.exe", at));
        assert_eq!(said[0], [outer(&root), inner(&root)]);
        assert_eq!(said[1], [outer(&root), inner(&store), inner(&store)]);
        assert_eq!(said[2], [outer(&store), inner(&store), inner(&store)]);
        assert_eq!(said[3], [outer(&root), inner(&root)]);
        assert_eq!(said[4], [outer(&store)]);
        let programs: Vec<bool> = seen
            .iter()
            .map(|(launch, _)| launch.instance_program.is_some())
            .collect();
        assert_eq!(programs, [false, false, true, false, true]);
        let warnings = &seen[3].0.warnings;
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("the original one was started"))
        );
    }

    #[test]
    fn exec_output_is_capped_without_blocking_the_command() {
        let (text, cut) = read_capped(Some(&b"0123456789"[..]), 4);
        assert_eq!((text.as_str(), cut), ("0123", true));
        let (text, cut) = read_capped(Some(&b"0123"[..]), 4);
        assert_eq!((text.as_str(), cut), ("0123", false));
        assert_eq!(read_capped(None::<&[u8]>, 4), (String::new(), false));
    }

    #[test]
    fn process_names_match_exactly() {
        assert!(process_name_matches("Code.exe", "code"));
        assert!(process_name_matches("code.exe", "CODE.EXE"));
        assert!(!process_name_matches("codec.exe", "code"));
        assert!(!process_name_matches("vscode.exe", "code.exe"));
        assert!(!process_name_matches("code.exe.bak", "code"));
    }

    #[test]
    fn session_lookup_finds_own_process_and_skips_other_sessions() {
        let me = std::process::id();
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_string_lossy().into_owned();
        assert!(find_pids_in_current_session(&name).contains(&me));
        assert_eq!(
            process_session_id(me),
            Some(crate::setup::current_session_id())
        );
        // csrss.exe runs once per session, including session 0, so some
        // instances always belong to another session.
        let mine = crate::setup::current_session_id();
        let others: Vec<u32> = find_pids_by_name("csrss.exe")
            .into_iter()
            .filter(|&p| process_session_id(p).is_some_and(|s| s != mine))
            .collect();
        assert!(!others.is_empty(), "expected csrss.exe in session 0");
        let local = find_pids_in_current_session("csrss.exe");
        for pid in others {
            assert!(!local.contains(&pid));
            assert!(kill_process(Some(pid), None).is_err());
            assert!(query_process_status(Some(pid), None).is_err());
        }
    }

    #[test]
    fn a_detached_process_does_not_keep_the_pipes_of_others_open() {
        use std::io::Read;
        use std::os::windows::io::FromRawHandle;
        let (read, write) = output_pipe().unwrap();
        let ping = Path::new(r"C:\Windows\System32\PING.EXE");
        let pid = spawn_detached(ping, &["-n", "30", "127.0.0.1"])
            .unwrap()
            .pid;
        unsafe { CloseHandle(write) }.unwrap();
        // Nobody else has the other end, so this does not wait for it.
        let mut pipe = unsafe { std::fs::File::from_raw_handle(read.0) };
        let (done, ended) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(pipe.read_to_end(&mut Vec::new())));
        let ended = ended.recv_timeout(Duration::from_secs(10));
        let running = kill_process(Some(pid), None).is_ok();
        assert!(ended.is_ok_and(|e| e.is_ok()));
        assert!(running, "it has to run while the pipe is read");
    }

    #[test]
    fn quotes_windows_arguments_correctly() {
        assert_eq!(quote_win_arg("simple"), "simple");
        assert_eq!(
            quote_win_arg(r"C:\Games\SP Football Life 2027\FL 2027 start.exe"),
            r#""C:\Games\SP Football Life 2027\FL 2027 start.exe""#
        );
        assert_eq!(quote_win_arg(r#"a "b" c"#), r#""a \"b\" c""#);
    }

    #[test]
    fn exec_cmd_captures_stdout_and_exit_code() {
        let res = exec_command("echo vink_exec_ok", ExecShell::Cmd, None, 10_000).unwrap();
        assert_eq!(res.shell_used, "cmd");
        assert_eq!(res.exit_code, Some(0));
        assert!(!res.timed_out);
        assert!(res.stdout.contains("vink_exec_ok"));
    }

    #[test]
    fn exec_auto_shell_prefers_pwsh_or_powershell() {
        let res = exec_command("Write-Output 'ps_ok'", ExecShell::Auto, None, 15_000).unwrap();
        assert!(res.shell_used == "pwsh" || res.shell_used == "powershell");
        assert_eq!(res.exit_code, Some(0));
        assert!(!res.timed_out);
        assert!(res.stdout.contains("ps_ok"));
    }

    fn fake_window(
        hwnd: isize,
        pid: u32,
        process_name: &str,
        title: &str,
        visible: bool,
        w: i32,
        h: i32,
    ) -> WindowInfo {
        WindowInfo {
            hwnd,
            pid,
            process_name: process_name.into(),
            title: title.into(),
            visible,
            left: 0,
            top: 0,
            width: w,
            height: h,
            client_left: 0,
            client_top: 0,
            client_width: w,
            client_height: h,
            run_id: None,
            run_label: None,
            controller: None,
        }
    }

    #[test]
    fn select_window_separates_two_runs_with_same_process_name() {
        let windows = vec![
            fake_window(10, 100, "game.exe", "MyGame", true, 1280, 720),
            fake_window(20, 200, "game.exe", "MyGame", true, 800, 600),
            fake_window(30, 300, "game.exe", "MyGame", true, 1920, 1080),
        ];

        // Without run_pids: picks the largest visible window (existing behavior).
        let any = select_window(windows.clone(), None, Some("game.exe"), None, None).unwrap();
        assert_eq!(any.hwnd, 30);

        // With run 1's pids: picks hwnd 10.
        let r1 =
            select_window(windows.clone(), None, Some("game.exe"), None, Some(&[100])).unwrap();
        assert_eq!(r1.hwnd, 10);

        // With run 2's pids: picks hwnd 20 even though it is smaller.
        let r2 =
            select_window(windows.clone(), None, Some("game.exe"), None, Some(&[200])).unwrap();
        assert_eq!(r2.hwnd, 20);

        // Run alone without process_name still picks the run's window.
        let by_run = select_window(windows.clone(), None, None, None, Some(&[200])).unwrap();
        assert_eq!(by_run.hwnd, 20);

        // A window whose process is not in the run is never chosen.
        assert!(select_window(windows, None, Some("game.exe"), None, Some(&[999])).is_none());
    }

    #[test]
    fn select_window_combines_run_pids_with_process_title_and_hwnd() {
        let windows = vec![
            fake_window(11, 101, "launcher.exe", "Launcher", true, 640, 480),
            fake_window(12, 102, "game.exe", "Title Screen", true, 1280, 720),
            fake_window(13, 102, "game.exe", "Settings", true, 400, 300),
            fake_window(22, 202, "game.exe", "Settings", true, 800, 600),
        ];
        // Run 1 owns launcher (101) and inferred game (102).
        let r1_pids = [101, 102];
        assert_eq!(
            select_window(
                windows.clone(),
                None,
                Some("launcher.exe"),
                None,
                Some(&r1_pids)
            )
            .unwrap()
            .hwnd,
            11
        );
        assert_eq!(
            select_window(
                windows.clone(),
                None,
                Some("game.exe"),
                None,
                Some(&r1_pids)
            )
            .unwrap()
            .hwnd,
            12
        );
        assert_eq!(
            select_window(
                windows.clone(),
                None,
                Some("game.exe"),
                Some("settings"),
                Some(&r1_pids),
            )
            .unwrap()
            .hwnd,
            13
        );
        // An hwnd belonging to another run is rejected when run_pids is set.
        assert!(select_window(windows.clone(), Some(22), None, None, Some(&r1_pids)).is_none());
        assert_eq!(
            select_window(windows, Some(13), None, None, Some(&r1_pids))
                .unwrap()
                .hwnd,
            13
        );
    }

    #[test]
    fn attach_run_info_tags_known_runs_and_leaves_unmanaged_windows_empty() {
        let mut windows = vec![
            fake_window(10, 100, "game.exe", "Copy A", true, 800, 600),
            fake_window(20, 200, "game.exe", "Copy B", true, 800, 600),
            fake_window(30, 300, "game.exe", "Outside", true, 800, 600),
        ];
        let map = std::collections::HashMap::from([
            (100, ("r1-1".to_string(), Some("mygame".to_string()))),
            (200, ("r1-2".to_string(), Some("mygame@b".to_string()))),
        ]);
        attach_run_info(&mut windows, &map);
        assert_eq!(windows[0].run_id.as_deref(), Some("r1-1"));
        assert_eq!(windows[0].run_label.as_deref(), Some("mygame"));
        assert_eq!(windows[1].run_id.as_deref(), Some("r1-2"));
        assert_eq!(windows[1].run_label.as_deref(), Some("mygame@b"));
        assert_eq!(windows[2].run_id, None);
        assert_eq!(windows[2].run_label, None);
    }

    #[test]
    fn handover_decision_covers_exit_code_time_window_and_other_copy() {
        let base = HandoverInput {
            started_as_copy: true,
            instance_name: Some("b"),
            exe_name: "App.exe",
            run_ended: true,
            exit_code: Some(0),
            duration_ms: 350,
            window_ms: 5_000,
            window_shown: false,
            other_copy_alive: true,
        };
        let msg = detect_handover(&base).expect("expected handover warning");
        assert!(msg.contains("Instance 'b' (App.exe)"), "{msg}");
        assert!(msg.contains("not running"), "{msg}");
        assert!(msg.contains("passed the launch"), "{msg}");
        assert!(msg.contains("[instances] objects"), "{msg}");

        // Unnamed second copy also warns.
        let unnamed = detect_handover(&HandoverInput {
            instance_name: None,
            ..base.clone()
        })
        .expect("expected warning for unnamed copy");
        assert!(unnamed.contains("this copy is not running"), "{unnamed}");

        // Exact boundary of the configured time window still warns.
        assert!(
            detect_handover(&HandoverInput {
                duration_ms: 5_000,
                ..base.clone()
            })
            .is_some()
        );

        // Exceeding the time window does not warn.
        assert_eq!(
            detect_handover(&HandoverInput {
                duration_ms: 5_001,
                ..base.clone()
            }),
            None
        );

        // Non-zero or missing exit code is not a handover.
        assert_eq!(
            detect_handover(&HandoverInput {
                exit_code: Some(1),
                ..base.clone()
            }),
            None
        );
        assert_eq!(
            detect_handover(&HandoverInput {
                exit_code: None,
                ..base.clone()
            }),
            None
        );

        // Still running is not a handover.
        assert_eq!(
            detect_handover(&HandoverInput {
                run_ended: false,
                ..base.clone()
            }),
            None
        );

        // Showing a window means it did not hand over silently.
        assert_eq!(
            detect_handover(&HandoverInput {
                window_shown: true,
                ..base.clone()
            }),
            None
        );

        // No other copy of the same exe running -> not a handover.
        assert_eq!(
            detect_handover(&HandoverInput {
                other_copy_alive: false,
                ..base.clone()
            }),
            None
        );

        // Not started as another copy -> not a handover.
        assert_eq!(
            detect_handover(&HandoverInput {
                started_as_copy: false,
                ..base.clone()
            }),
            None
        );

        // Disabled via window_ms = 0 -> never warns.
        assert_eq!(
            detect_handover(&HandoverInput {
                window_ms: 0,
                ..base
            }),
            None
        );
    }
}
