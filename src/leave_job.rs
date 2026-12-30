//! Starting a process outside the job that holds us.
//!
//! Some programs run what they start in a job that nothing may leave, and may
//! end that job as a whole. What we start there ends with it. The desktop
//! (Explorer) is not in that job, and neither is what it starts, so it is
//! asked to start a second vink, which then starts the process.
//!
//! Explorer passes neither our environment nor an answer. Both go through a
//! file: [`spawn`] writes a [`Request`] and [`answer`], in the second vink,
//! writes what it started next to it.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize, IDispatch, IServiceProvider,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{
    IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellWindows, SID_STopLevelBrowser,
    SVGIO_BACKGROUND, SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId, SW_HIDE};
use windows::core::{BSTR, Interface};

use crate::process::{Detached, quote_win_arg, spawn_detached_from_here};

/// How long the desktop may take to start the second vink.
const PATIENCE: Duration = Duration::from_secs(10);
/// How long a second vink that has the request may take to answer.
const ANSWERING: Duration = Duration::from_secs(5);

/// What the second vink has to start.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Request {
    args: Vec<String>,
    /// Our `VINK_*` variables: the desktop has its own environment.
    env: BTreeMap<String, String>,
}

fn answer_path(request: &Path) -> PathBuf {
    request.with_extension("answer.json")
}

fn our_variables() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .filter(|(k, _)| k.to_ascii_uppercase().starts_with("VINK_"))
        .collect()
}

/// Starts this vink with `args`, as a child of a vink that the desktop
/// started. `dir` is where the two leave each other their files.
pub fn spawn(exe: &Path, args: &[&str], dir: &Path) -> Result<Detached> {
    let mut shell = 0;
    unsafe { GetWindowThreadProcessId(GetShellWindow(), Some(&mut shell)) };
    if shell == 0 {
        bail!("No desktop runs in this session");
    }
    if !crate::transport::is_our_user(shell)? {
        bail!("The desktop belongs to another user");
    }
    let request = dir.join(format!("start-{}.json", std::process::id()));
    let answer = answer_path(&request);
    let _ = fs::remove_file(&answer);
    crate::host::state::write_json(
        &request,
        &Request {
            args: args.iter().map(|a| a.to_string()).collect(),
            env: our_variables(),
        },
    )?;
    let started = ask_the_desktop(exe, &request)
        .and_then(|()| wait_for(&request, &answer, PATIENCE, ANSWERING));
    let _ = fs::remove_file(&request);
    let _ = fs::remove_file(&answer);
    started
}

/// Waits for the answer. Taking the request back tells whether somebody has
/// it: then nobody will start a second process after we gave up.
fn wait_for(
    request: &Path,
    answer: &Path,
    patience: Duration,
    answering: Duration,
) -> Result<Detached> {
    let mut deadline = Instant::now() + patience;
    let mut taken = false;
    loop {
        if let Ok(text) = fs::read_to_string(answer) {
            let said: Result<Detached, String> = serde_json::from_str(&text)?;
            return said.map_err(anyhow::Error::msg);
        }
        if Instant::now() >= deadline {
            if taken || fs::remove_file(request).is_ok() {
                bail!("The desktop did not start vink");
            }
            taken = true;
            deadline = Instant::now() + answering;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// The second vink: starts what `request` says and writes who it is.
pub fn answer(request: &Path) -> Result<()> {
    let text = fs::read(request).context("There is no request")?;
    // Whoever deletes it has it.
    fs::remove_file(request).context("The request was taken back")?;
    let wanted: Request = serde_json::from_slice(&text)?;
    for (name, value) in &wanted.env {
        // SAFETY: this process has only this thread: it does nothing else.
        unsafe { std::env::set_var(name, value) };
    }
    let args: Vec<&str> = wanted.args.iter().map(String::as_str).collect();
    let started = std::env::current_exe()
        .map_err(anyhow::Error::from)
        .and_then(|exe| spawn_detached_from_here(&exe, &args))
        .map_err(|e| format!("{e:#}"));
    crate::host::state::write_json(&answer_path(request), &started)
}

/// Has the desktop run `vink host --start <request>`, with no window.
fn ask_the_desktop(exe: &Path, request: &Path) -> Result<()> {
    // The one without a console, where it is installed.
    let windowless = exe.with_file_name("vinkw.exe");
    let is_vink = exe.file_name() == Some(OsStr::new("vink.exe"));
    let exe = if is_vink && windowless.is_file() {
        windowless
    } else {
        exe.to_path_buf()
    };
    let line = format!(
        "host --start {}",
        quote_win_arg(&request.display().to_string())
    );
    // On a thread of its own, because it needs its own kind of COM.
    std::thread::spawn(move || unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .context("CoInitializeEx failed")?;
        let ran = shell_execute(&exe.display().to_string(), &line);
        CoUninitialize();
        ran.context("The desktop could not start vink")
    })
    .join()
    .map_err(|_| anyhow::anyhow!("Asking the desktop panicked"))?
}

/// `ShellExecute` in the process that shows the desktop, not in ours.
unsafe fn shell_execute(exe: &str, line: &str) -> windows::core::Result<()> {
    unsafe {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        let mut hwnd = 0;
        let desktop = windows.FindWindowSW(
            &VARIANT::from(0i32),
            &VARIANT::default(),
            SWC_DESKTOP,
            &mut hwnd,
            SWFO_NEEDDISPATCH,
        )?;
        let browser: IShellBrowser = desktop
            .cast::<IServiceProvider>()?
            .QueryService(&SID_STopLevelBrowser)?;
        let background: IDispatch = browser
            .QueryActiveShellView()?
            .GetItemObject(SVGIO_BACKGROUND)?;
        let shell: IShellDispatch2 = background
            .cast::<IShellFolderViewDual>()?
            .Application()?
            .cast()?;
        shell.ShellExecute(
            &BSTR::from(exe),
            &VARIANT::from(BSTR::from(line)),
            &VARIANT::default(),
            &VARIANT::default(),
            &VARIANT::from(SW_HIDE.0),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(tag: &str) -> (PathBuf, PathBuf) {
        let name = format!("vink-start-{tag}-{}.json", std::process::id());
        let request = std::env::temp_dir().join(name);
        fs::write(&request, "{}").unwrap();
        let answer = answer_path(&request);
        let _ = fs::remove_file(&answer);
        (request, answer)
    }

    const SHORT: Duration = Duration::from_millis(60);

    #[test]
    fn an_answer_says_what_was_started_or_why_not() {
        let (request, answer) = files("answer");
        fs::write(&answer, r#"{"Ok":{"pid":7,"kept_in_job":false}}"#).unwrap();
        let started = wait_for(&request, &answer, SHORT, SHORT).unwrap();
        assert_eq!((started.pid, started.kept_in_job), (7, false));
        fs::write(&answer, r#"{"Err":"no such file"}"#).unwrap();
        let why = wait_for(&request, &answer, SHORT, SHORT).unwrap_err();
        assert_eq!(why.to_string(), "no such file");
        fs::remove_file(request).unwrap();
        fs::remove_file(answer).unwrap();
    }

    #[test]
    fn a_request_that_nobody_took_is_taken_back() {
        let (request, answer) = files("late");
        assert!(wait_for(&request, &answer, SHORT, Duration::from_secs(60)).is_err());
        assert!(!request.exists(), "nobody can start it later");
        // Taken but not answered: it waits a little more.
        let begun = Instant::now();
        assert!(wait_for(&request, &answer, SHORT, SHORT * 3).is_err());
        assert!(begun.elapsed() >= SHORT * 4);
    }
}
