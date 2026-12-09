//! `vink init`: first-time setup with a single UAC prompt.
//!
//! The administrator steps (`vink setup` and, with `--elevated`, the elevated
//! autostart) run in one elevated child process. Everything else runs as the
//! user: the standard autostart launcher and the saved credentials.

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, w};

use crate::autostart::{AutostartAction, AutostartOptions, handle_autostart};
use crate::process::quote_win_arg;
use crate::setup::{
    dwm_frame_interval_ms, init_frame_interval, is_current_process_elevated, run_setup,
};

#[derive(Debug, Clone, Default)]
pub struct InitOptions {
    /// Register the elevated agent instead of the standard one.
    pub elevated: bool,
    pub allow_profiles: Vec<String>,
    pub allow_apps: Vec<String>,
    /// Skip saving credentials.
    pub no_auth: bool,
    /// DWMFRAMEINTERVAL to set; see `setup::init_frame_interval`.
    pub frame_interval_ms: Option<u32>,
}

/// Arguments for the elevated child (`vink init --as-admin ...`).
fn admin_args(port: u16, opts: &InitOptions) -> Vec<String> {
    let mut args = vec![
        "--port".to_string(),
        port.to_string(),
        "init".to_string(),
        "--as-admin".to_string(),
    ];
    if opts.elevated {
        args.push("--elevated".into());
    }
    for p in &opts.allow_profiles {
        args.push("--allow-profile".into());
        args.push(p.clone());
    }
    for a in &opts.allow_apps {
        args.push("--allow-app".into());
        args.push(a.clone());
    }
    if let Some(ms) = opts.frame_interval_ms {
        args.push("--frame-interval-ms".into());
        args.push(ms.to_string());
    }
    args
}

/// Starts this vink.exe elevated with `args` and waits for it.
fn run_elevated(args: &[String]) -> Result<u32> {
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
        lpFile: windows::core::PCWSTR(file.as_ptr()),
        lpParameters: windows::core::PCWSTR(params.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info)
            .context("The administrator step was cancelled or could not start")?;
    }
    let process: HANDLE = info.hProcess;
    if process.is_invalid() {
        bail!("Windows did not return the elevated process");
    }
    let mut code = 1u32;
    unsafe {
        WaitForSingleObject(process, INFINITE);
        let _ = GetExitCodeProcess(process, &mut code);
        let _ = CloseHandle(process);
    }
    Ok(code)
}

/// The administrator half of `vink init`, run inside the elevated child.
pub fn run_admin_phase(port: u16, opts: &InitOptions) -> Result<()> {
    if !is_current_process_elevated() {
        bail!("`vink init --as-admin` must run elevated");
    }
    let result = (|| -> Result<()> {
        println!("==> Enabling Child Sessions and the GPU policy (vink setup)");
        let interval = init_frame_interval(opts.frame_interval_ms, dwm_frame_interval_ms());
        if let Some(ms) = interval {
            println!("==> Setting the session frame interval to {ms} ms (DWMFRAMEINTERVAL)");
        }
        run_setup(interval)?;
        if opts.elevated {
            println!("==> Registering the elevated agent");
            handle_autostart(
                AutostartAction::Install,
                AutostartOptions {
                    elevated: true,
                    allow_apps: opts.allow_apps.clone(),
                    allow_profiles: opts.allow_profiles.clone(),
                    ..Default::default()
                },
                port,
            )?;
        }
        Ok(())
    })();
    if let Err(e) = &result {
        eprintln!("\nThe administrator step failed: {e:#}");
        eprintln!("Press Enter to close this window.");
        let mut s = String::new();
        let _ = std::io::stdin().read_line(&mut s);
    }
    result
}

pub fn run_init(port: u16, opts: &InitOptions) -> Result<()> {
    println!("Setting up vink. Windows will ask once for administrator approval.\n");

    if is_current_process_elevated() {
        run_admin_phase(port, opts)?;
    } else {
        println!("==> Running the administrator step");
        let code = run_elevated(&admin_args(port, opts))?;
        if code != 0 {
            bail!(
                "The administrator step failed (exit code {code}). Run `vink setup` from an administrator PowerShell to see why."
            );
        }
    }

    if !opts.elevated {
        println!("==> Registering the agent to start in the Child Session");
        handle_autostart(AutostartAction::Install, AutostartOptions::default(), port)?;
    }

    if !opts.no_auth && crate::auth::load_credentials().is_none() {
        println!("==> Saving your Windows credentials for unattended sessions");
        println!("    (Press Ctrl+C to skip; Windows then asks at each session start.)");
        let user = crate::auth::save_credentials_interactive(None)?;
        println!("    Saved credentials for {user}.");
    }

    println!();
    let report = crate::doctor::run_doctor(port);
    print!("{}", crate::doctor::render_text(&report));
    println!(
        "\nIf this was the first `vink setup` on this PC, restart Windows so Child Sessions use your GPU. Then try:\n    vink up --profile notepad"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elevated_child_gets_the_same_choices() {
        let opts = InitOptions {
            elevated: true,
            allow_profiles: vec!["fl27".into()],
            allow_apps: vec![r"C:\Games\My Game\start.exe".into()],
            no_auth: false,
            frame_interval_ms: Some(8),
        };
        assert_eq!(
            admin_args(5, &opts),
            vec![
                "--port",
                "5",
                "init",
                "--as-admin",
                "--elevated",
                "--allow-profile",
                "fl27",
                "--allow-app",
                r"C:\Games\My Game\start.exe",
                "--frame-interval-ms",
                "8"
            ]
        );
    }

    #[test]
    fn init_sets_60_fps_only_when_nothing_is_set() {
        assert_eq!(init_frame_interval(None, None), Some(15));
        assert_eq!(init_frame_interval(None, Some(8)), None);
        assert_eq!(init_frame_interval(Some(8), Some(15)), Some(8));
        assert_eq!(init_frame_interval(Some(0), None), None);
    }
}
