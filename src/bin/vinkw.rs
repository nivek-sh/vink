//! Windowless launcher for `vink.exe`.
//!
//! Scheduled tasks and autostart entries run this instead of `vink.exe` so no
//! console window opens. It starts the `vink.exe` next to it with the same
//! arguments and exits with its exit code.
#![windows_subsystem = "windows"]

use std::os::windows::process::CommandExt;
use std::process::{Command, ExitCode};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn main() -> ExitCode {
    let Some(vink) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("vink.exe")))
    else {
        return ExitCode::FAILURE;
    };
    match Command::new(vink)
        .args(std::env::args_os().skip(1))
        .creation_flags(CREATE_NO_WINDOW)
        .status()
    {
        Ok(status) => ExitCode::from(status.code().unwrap_or(1).clamp(0, 255) as u8),
        Err(_) => ExitCode::FAILURE,
    }
}
