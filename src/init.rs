//! `vink init`: first-time setup with a single UAC prompt.
//!
//! The administrator steps (`vink setup` and, with `--elevated`, the elevated
//! autostart) run in one elevated child process whose output appears in this
//! console (see `elevate`). Everything else runs as the user: the standard
//! autostart launcher and the saved credentials.

use anyhow::{Result, bail};

use crate::autostart::{AutostartAction, AutostartOptions, handle_autostart};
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

/// The administrator half of `vink init`, run inside the elevated child.
/// Its output and errors reach the user's console through the relay.
pub fn run_admin_phase(port: u16, opts: &InitOptions) -> Result<()> {
    if !is_current_process_elevated() {
        bail!("`vink init --as-admin` must run elevated");
    }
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
}

pub fn run_init(port: u16, opts: &InitOptions) -> Result<()> {
    println!("Setting up vink. Windows will ask once for administrator approval.\n");

    if is_current_process_elevated() {
        run_admin_phase(port, opts)?;
    } else {
        println!("==> Running the administrator step");
        let code = crate::elevate::run_elevated(&admin_args(port, opts))?;
        if code != 0 {
            bail!("The administrator step failed (exit code {code}); see the messages above.");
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
