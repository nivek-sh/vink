//! `OutputDebugString` capture via the session-local DBWIN shared-memory
//! protocol (E5.3).
//!
//! Windows delivers `OutputDebugStringA/W` in two ways:
//!
//! 1. **Process has a debugger attached** (vink's crash mini-debugger, default):
//!    Windows sends `OUTPUT_DEBUG_STRING_EVENT` directly to the debugger instead
//!    of writing to `DBWIN_BUFFER`. `src/crash.rs` handles that path.
//! 2. **Process has no debugger attached** (the default without `--crash-monitor`, or an inferred
//!    child process outside the debugger): Windows writes `(u32 pid, char text[])`
//!    into the session's `DBWIN_BUFFER` shared memory, synchronized by
//!    `DBWIN_BUFFER_READY` and `DBWIN_DATA_READY`.
//!
//! Running this listener in the agent's Child Session covers path (2) with zero
//! Administrator privileges (`DBWIN_*` objects live in the session's own
//! `BaseNamedObjects` namespace). Every message is routed by PID to its run's
//! `debug_output` ring buffer (`src/runs.rs`), next to stdout and stderr.

use std::sync::Once;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE,
    UnmapViewOfFile,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForSingleObject};
use windows::core::w;

const DBWIN_BUFFER_SIZE: usize = 4096;

/// Parses a 4096-byte `DBWIN_BUFFER` payload into `(pid, message)`.
pub(crate) fn parse_dbwin_buffer(buf: &[u8]) -> Option<(u32, String)> {
    if buf.len() < 4 {
        return None;
    }
    let pid = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let rest = &buf[4..];
    let nul = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
    let text = String::from_utf8_lossy(&rest[..nul])
        .trim_end_matches(['\r', '\n'])
        .to_string();
    Some((pid, text))
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct MappedView(MEMORY_MAPPED_VIEW_ADDRESS);
impl Drop for MappedView {
    fn drop(&mut self) {
        if !self.0.Value.is_null() {
            unsafe {
                let _ = UnmapViewOfFile(self.0);
            }
        }
    }
}

/// Starts the session-local DBWIN listener thread once per agent.
pub fn start() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("vink-dbwin".into())
            .spawn(listen_loop);
    });
}

fn listen_loop() {
    // Apps write to these, and may run with fewer rights than an elevated agent.
    let security = match crate::rights::shared_object_security() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[vink-agent] DBWIN listener unavailable: {e:#}");
            return;
        }
    };
    let attributes = security.attributes();
    let mapping = match unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            Some(&attributes),
            PAGE_READWRITE,
            0,
            DBWIN_BUFFER_SIZE as u32,
            w!("DBWIN_BUFFER"),
        )
    } {
        Ok(h) => OwnedHandle(h),
        Err(e) => {
            eprintln!("[vink-agent] DBWIN listener unavailable (CreateFileMappingW): {e}");
            return;
        }
    };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        eprintln!(
            "[vink-agent] DBWIN listener skipped: another tool already owns DBWIN_BUFFER in this session"
        );
        return;
    }

    let buffer_ready =
        match unsafe { CreateEventW(Some(&attributes), false, false, w!("DBWIN_BUFFER_READY")) } {
            Ok(h) => OwnedHandle(h),
            Err(e) => {
                eprintln!("[vink-agent] DBWIN listener unavailable (DBWIN_BUFFER_READY): {e}");
                return;
            }
        };
    let data_ready =
        match unsafe { CreateEventW(Some(&attributes), false, false, w!("DBWIN_DATA_READY")) } {
            Ok(h) => OwnedHandle(h),
            Err(e) => {
                eprintln!("[vink-agent] DBWIN listener unavailable (DBWIN_DATA_READY): {e}");
                return;
            }
        };

    let view =
        MappedView(unsafe { MapViewOfFile(mapping.0, FILE_MAP_READ, 0, 0, DBWIN_BUFFER_SIZE) });
    if view.0.Value.is_null() {
        eprintln!("[vink-agent] DBWIN listener unavailable (MapViewOfFile failed)");
        return;
    }

    loop {
        if unsafe { SetEvent(buffer_ready.0) }.is_err() {
            break;
        }
        let wait = unsafe { WaitForSingleObject(data_ready.0, INFINITE) };
        if wait != WAIT_OBJECT_0 {
            break;
        }
        let slice =
            unsafe { std::slice::from_raw_parts(view.0.Value as *const u8, DBWIN_BUFFER_SIZE) };
        if let Some((pid, msg)) = parse_dbwin_buffer(slice)
            && !msg.is_empty()
        {
            crate::runs::push_debug_output(pid, &msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dbwin_pid_and_nul_terminated_message() {
        let mut buf = vec![0u8; DBWIN_BUFFER_SIZE];
        buf[0..4].copy_from_slice(&4242u32.to_le_bytes());
        let msg = b"dx11-spin: hello debug\r\n\0trailing garbage";
        buf[4..4 + msg.len()].copy_from_slice(msg);
        assert_eq!(
            parse_dbwin_buffer(&buf),
            Some((4242, "dx11-spin: hello debug".to_string()))
        );
        assert_eq!(parse_dbwin_buffer(&[1, 2]), None);
    }

    #[test]
    fn debug_output_attaches_to_run_output() {
        let res = crate::process::launch_app(crate::process::LaunchSpec {
            exe: r"C:\Windows\System32\cmd.exe",
            args: &["/c".into(), "exit 0".into()],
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
            capture_output: false,
            label: Some("dbwin-test".into()),
            crash_monitor: false,
            handover_ms: None,
            context: Default::default(),
        })
        .unwrap();
        let run_id = res.run_id.unwrap();
        crate::runs::push_debug_output(res.launched_pid, "first debug line\r\n");
        crate::runs::push_debug_output(res.launched_pid, "second debug line");
        let out = crate::runs::output(&run_id, 10).unwrap();
        assert_eq!(out.debug_output, ["first debug line", "second debug line"]);
    }
}
