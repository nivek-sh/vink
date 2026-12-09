//! Commands that need administrator rights, run from a standard console.
//!
//! vink starts itself again elevated (one UAC prompt, hidden console) and
//! the elevated copy sends its stdout and stderr back through two named
//! pipes, so the output appears in the console that ran the command and the
//! exit code is the elevated copy's.
//!
//! The pipes are created by this process with a random name, as the only
//! instance (`FILE_FLAG_FIRST_PIPE_INSTANCE`). The elevated copy connects
//! with identification-level impersonation only, and checks that the pipe
//! server is the process that started it.

use std::hash::{BuildHasher, Hasher};
use std::io::Write;
use std::thread::JoinHandle;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_GENERIC_WRITE, FILE_SHARE_NONE, OPEN_EXISTING,
    PIPE_ACCESS_INBOUND, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::Console::{
    STD_ERROR_HANDLE, STD_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeServerProcessId, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{HSTRING, PCWSTR, w};

use crate::autostart::AutostartAction;
use crate::cli::Commands;
use crate::process::quote_win_arg;

/// Hidden global arguments that tell the elevated copy where to send its
/// output and which folder the command was run from.
pub const RELAY_ARG: &str = "--elevated-relay";
pub const CWD_ARG: &str = "--elevated-cwd";

const PIPE_PREFIX: &str = r"\\.\pipe\vink-elevate-";

/// What `cmd` does that needs administrator rights, or `None`.
pub fn admin_reason(cmd: &Commands) -> Option<&'static str> {
    match cmd {
        Commands::Setup { .. } => Some("`vink setup`"),
        Commands::Autostart {
            action: AutostartAction::Install,
            elevated: true,
            ..
        } => Some("Installing the elevated agent"),
        Commands::Autostart {
            action: AutostartAction::Remove,
            ..
        } if crate::autostart::elevated_parts_installed() => Some("Removing the elevated agent"),
        Commands::Allow {
            action: crate::cli::AllowCommand::Add { .. } | crate::cli::AllowCommand::Remove { .. },
        } => Some("Changing the elevated agent's allow list"),
        _ => None,
    }
}

struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

// The handle is only used by one thread at a time.
unsafe impl Send for Owned {}

fn random_u64() -> u64 {
    std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish()
}

fn relay_name() -> String {
    format!(
        "{PIPE_PREFIX}{}-{:016x}{:016x}",
        std::process::id(),
        random_u64(),
        random_u64()
    )
}

/// The process id a relay name was created by.
fn relay_owner_pid(name: &str) -> Option<u32> {
    name.strip_prefix(PIPE_PREFIX)?
        .split('-')
        .next()?
        .parse()
        .ok()
}

fn create_pipe(name: &str) -> Result<Owned> {
    let h = unsafe {
        CreateNamedPipeW(
            &HSTRING::from(name),
            PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            0,
            64 * 1024,
            0,
            None,
        )
    };
    if h.is_invalid() {
        bail!(
            "Could not create {name}: {}",
            windows::core::Error::from_thread()
        );
    }
    Ok(Owned(h))
}

/// Waits for the client, then copies everything it writes into `sink`.
fn spawn_copy(pipe: Owned, mut sink: impl Write + Send + 'static) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let pipe = pipe;
        // Fails when the client connected and left first; reading then
        // returns what it wrote or ends right away.
        let _ = unsafe { ConnectNamedPipe(pipe.0, None) };
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            let mut read = 0u32;
            let ok = unsafe { ReadFile(pipe.0, Some(&mut buf), Some(&mut read), None) };
            if ok.is_err() || read == 0 {
                break;
            }
            let _ = sink.write_all(&buf[..read as usize]);
            let _ = sink.flush();
        }
    })
}

/// Connects to a relay pipe as a client, checking who serves it.
fn open_relay(name: &str, expected_server: Option<u32>) -> Result<Owned> {
    let h = unsafe {
        CreateFileW(
            &HSTRING::from(name),
            FILE_GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            None,
        )
    }
    .with_context(|| format!("Could not open {name}"))?;
    let h = Owned(h);
    if let Some(expected) = expected_server {
        let mut server = 0u32;
        unsafe { GetNamedPipeServerProcessId(h.0, &mut server) }
            .context("Could not identify the output pipe's server")?;
        if server != expected {
            bail!("{name} is served by process {server}, not by the vink that started this one");
        }
    }
    Ok(h)
}

/// In the elevated copy: send stdout and stderr to the relay pipes of the
/// vink that started it. Must run before anything is printed.
pub fn attach_relay(base: &str) -> Result<()> {
    let owner = relay_owner_pid(base).context("Malformed --elevated-relay name")?;
    for (suffix, std_handle) in [("-out", STD_OUTPUT_HANDLE), ("-err", STD_ERROR_HANDLE)] {
        let pipe = open_relay(&format!("{base}{suffix}"), Some(owner))?;
        set_std_handle(std_handle, pipe)?;
    }
    Ok(())
}

fn set_std_handle(which: STD_HANDLE, pipe: Owned) -> Result<()> {
    unsafe { SetStdHandle(which, pipe.0) }.context("SetStdHandle failed")?;
    // Owned by the process from now on; closed when it exits.
    std::mem::forget(pipe);
    Ok(())
}

fn shell_execute_runas(args: &[String]) -> Result<Owned> {
    let exe = std::env::current_exe().context("Could not locate vink.exe")?;
    let file = HSTRING::from(exe.as_os_str());
    let params = HSTRING::from(
        args.iter()
            .map(|a| quote_win_arg(a))
            .collect::<Vec<_>>()
            .join(" "),
    );
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    if let Err(e) = unsafe { ShellExecuteExW(&mut info) } {
        if e.code() == ERROR_CANCELLED.to_hresult() {
            bail!(
                "Administrator approval was declined, so nothing changed. Run the command again and choose Yes, or run it from an administrator PowerShell."
            );
        }
        return Err(e).context("Could not start vink as administrator");
    }
    if info.hProcess.is_invalid() {
        bail!("Windows did not return the elevated process");
    }
    Ok(Owned(info.hProcess))
}

/// Runs this vink.exe as administrator with `args`, shows its output in this
/// console and returns its exit code.
pub fn run_elevated(args: &[String]) -> Result<u32> {
    let base = relay_name();
    let out_name = format!("{base}-out");
    let err_name = format!("{base}-err");
    let out = spawn_copy(create_pipe(&out_name)?, std::io::stdout());
    let err = spawn_copy(create_pipe(&err_name)?, std::io::stderr());

    let mut full = vec![RELAY_ARG.to_string(), base];
    if let Ok(cwd) = std::env::current_dir() {
        full.push(CWD_ARG.to_string());
        full.push(cwd.display().to_string());
    }
    full.extend(args.iter().cloned());

    let started = shell_execute_runas(&full);
    let mut code = 1u32;
    if let Ok(process) = &started {
        unsafe {
            WaitForSingleObject(process.0, INFINITE);
            let _ = GetExitCodeProcess(process.0, &mut code);
        }
    }
    // A copy that never connected (declined, or failed early) leaves the
    // copy threads waiting: connect once so they finish.
    for name in [&out_name, &err_name] {
        drop(open_relay(name, None));
    }
    let _ = out.join();
    let _ = err.join();
    started?;
    Ok(code)
}

/// The arguments this process was started with, for the elevated copy.
/// `output` is added unless given, since `auto` would see a pipe there.
pub fn forwarded_args(output: &str) -> Vec<String> {
    let mut args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    if !args
        .iter()
        .any(|a| a == "--output" || a.starts_with("--output="))
    {
        args.insert(0, format!("--output={output}"));
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn relay_copies_what_the_client_writes() {
        let name = format!("{}-out", relay_name());
        let sink = Sink::default();
        let copy = spawn_copy(create_pipe(&name).unwrap(), sink.clone());
        let client = open_relay(&name, Some(std::process::id())).unwrap();
        let mut file = std::fs::File::from(unsafe {
            <std::os::windows::io::OwnedHandle as std::os::windows::io::FromRawHandle>::from_raw_handle(
                client.0.0,
            )
        });
        std::mem::forget(client);
        file.write_all("hola, administrador\n".as_bytes()).unwrap();
        drop(file);
        copy.join().unwrap();
        assert_eq!(&*sink.0.lock().unwrap(), "hola, administrador\n".as_bytes());
    }

    #[test]
    fn relay_rejects_another_server_and_a_second_server() {
        let name = format!("{}-out", relay_name());
        let _pipe = create_pipe(&name).unwrap();
        // Someone else trying to serve the same name.
        assert!(create_pipe(&name).is_err());
        // The elevated copy refuses a server that is not its parent.
        let wrong = std::process::id() + 1;
        let err = open_relay(&name, Some(wrong)).err().unwrap();
        assert!(format!("{err:#}").contains("not by the vink"));
    }

    #[test]
    fn relay_names_carry_the_owner() {
        let name = relay_name();
        assert_eq!(relay_owner_pid(&name), Some(std::process::id()));
        assert_eq!(relay_owner_pid(r"\\.\pipe\other"), None);
        assert_ne!(relay_name(), name);
    }

    #[test]
    fn only_admin_commands_elevate() {
        use clap::Parser;
        let cmd = |args: &[&str]| crate::cli::Cli::parse_from(args).command;
        assert!(admin_reason(&cmd(&["vink", "setup"])).is_some());
        assert!(admin_reason(&cmd(&["vink", "autostart", "install", "--elevated"])).is_some());
        assert!(admin_reason(&cmd(&["vink", "autostart", "install"])).is_none());
        assert!(admin_reason(&cmd(&["vink", "autostart", "status"])).is_none());
        assert!(admin_reason(&cmd(&["vink", "status"])).is_none());
    }
}
