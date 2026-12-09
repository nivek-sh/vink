//! Setup, diagnostics, credentials and agent commands.

use std::time::Duration;

use anyhow::Result;

use super::print_json;
use super::{AuthAction, ProfileCommand};
use crate::agent::{AgentConfig, ExecFlags, run_agent_server};
use crate::{auth, doctor, init, scaffold, setup};

pub fn setup(frame_interval_ms: Option<u32>) -> Result<()> {
    print_json(&setup::run_setup(frame_interval_ms)?)?;
    eprintln!(
        "\nSetup complete! Note: If `rdp_hw_graphics_policy` was just enabled for the first time, restart Remote Desktop Services (`Restart-Service TermService -Force`) or reboot Windows so new Child Sessions use your physical GPU."
    );
    Ok(())
}

pub fn init(
    port: u16,
    elevated: bool,
    allow_profiles: Vec<String>,
    allow_apps: Vec<String>,
    no_auth: bool,
    as_admin: bool,
) -> Result<()> {
    let opts = init::InitOptions {
        elevated,
        allow_profiles,
        allow_apps,
        no_auth,
    };
    if as_admin {
        init::run_admin_phase(port, &opts)
    } else {
        init::run_init(port, &opts)
    }
}

pub fn doctor(port: u16, json: bool, markdown_report: bool) -> Result<()> {
    let report = doctor::run_doctor(port);
    if markdown_report {
        // A report is for sharing a failing setup too; do not fail the command.
        print!("{}", doctor::render_report(&report));
        return Ok(());
    }
    if json || super::output::format() == super::output::Format::Json {
        print_json(&report)?;
    } else {
        print!("{}", doctor::render_text(&report));
    }
    if !report.ok {
        std::process::exit(1);
    }
    Ok(())
}

pub fn profile(port: u16, action: ProfileCommand) -> Result<()> {
    match action {
        ProfileCommand::New {
            name,
            exe,
            description,
            detect,
            detect_timeout,
            force,
            out,
        } => print_json(&scaffold::new_profile(
            port,
            &scaffold::NewProfileOptions {
                name,
                exe,
                description,
                detect,
                detect_timeout: Duration::from_secs(detect_timeout),
                force,
                out,
            },
        )?),
    }
}

pub fn auth(action: AuthAction, user: Option<String>) -> Result<()> {
    match action {
        AuthAction::Save => {
            let saved_user = auth::save_credentials_interactive(user)?;
            println!(
                "Saved credentials for '{saved_user}' in Windows Credential Manager (target: vink/child-session)."
            );
        }
        AuthAction::Clear => {
            if auth::delete_credentials()? {
                println!(
                    "Removed saved vink/child-session credentials from Windows Credential Manager."
                );
            } else {
                println!("No saved vink/child-session credentials found.");
            }
        }
        AuthAction::Status => {
            let loaded = auth::load_credentials();
            println!(
                "{}",
                serde_json::json!({
                    "saved": loaded.is_some(),
                    "user": loaded.map(|c| c.user),
                    "target": "vink/child-session",
                })
            );
        }
    }
    Ok(())
}

pub fn agent(
    port: u16,
    allow_console_input: bool,
    only_child_session: bool,
    disable_exec: bool,
    allow_exec: bool,
    admin_clients_only: bool,
) -> Result<()> {
    run_agent_server(AgentConfig::resolve(
        port,
        allow_console_input,
        only_child_session,
        ExecFlags {
            disable_exec,
            allow_exec,
        },
        admin_clients_only,
        setup::is_current_process_elevated(),
    ))
}
