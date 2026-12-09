//! `vink` command line: argument definitions and dispatch to the handlers.

mod admin;
mod args;
mod control;

use anyhow::Result;
use clap::Parser;

pub use args::{AuthAction, Cli, Commands, ProfileCommand};

fn print_json(value: &impl serde::Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

pub fn run() -> Result<()> {
    let cli = Cli::parse();
    crate::update::cleanup_stale_update_files();
    let port = cli.port;

    use Commands as C;
    match cli.command {
        // Setup, diagnostics and configuration.
        C::Setup { frame_interval_ms } => admin::setup(frame_interval_ms),
        C::Init {
            elevated,
            allow_profile,
            allow_app,
            no_auth,
            as_admin,
        } => admin::init(port, elevated, allow_profile, allow_app, no_auth, as_admin),
        C::Doctor { json, report } => admin::doctor(port, json, report),
        C::Profile { action } => admin::profile(port, action),
        C::Profiles => print_json(&crate::profile::list_profiles()),
        C::Autostart {
            action,
            elevated,
            allow_app,
            allow_profile,
            allow_exec,
            admin_clients_only,
        } => crate::autostart::handle_autostart(
            action,
            crate::autostart::AutostartOptions {
                elevated,
                allow_apps: allow_app,
                allow_profiles: allow_profile,
                allow_exec,
                admin_clients_only,
            },
            port,
        ),
        C::Auth { action, user } => admin::auth(action, user),
        C::Agent {
            supervise: true, ..
        } => crate::supervise::run_supervised(
            port,
            crate::supervise::child_args(std::env::args_os().skip(1)),
        ),
        C::Agent {
            allow_console_input,
            only_child_session,
            disable_exec,
            allow_exec,
            admin_clients_only,
            supervise: false,
        } => admin::agent(
            port,
            allow_console_input,
            only_child_session,
            disable_exec,
            allow_exec,
            admin_clients_only,
        ),
        C::Update {
            check,
            version,
            prerelease,
            force,
            restart,
        } => print_json(&crate::update::run_update(crate::update::UpdateOptions {
            check_only: check,
            version,
            prerelease,
            force,
            restart,
            port,
        })?),
        C::Mcp => crate::mcp::run_mcp_stdio_server(port),

        // Session lifecycle and profiles.
        C::Status => print_json(&crate::ops::status_snapshot(port)),
        C::Up {
            profile,
            width,
            height,
            visible,
            audio,
            clipboard,
            wait_ms,
            repair,
        } => print_json(&crate::ops::up(
            port,
            &crate::ops::UpOptions {
                profile,
                width,
                height,
                visible,
                audio,
                clipboard,
                wait_ms,
                repair,
            },
        )?),
        C::Run {
            profile,
            up,
            deploy,
            force_deploy,
            restart,
            no_hide_rdp,
        } => print_json(&crate::ops::run_profile(
            port,
            &profile,
            &crate::ops::RunOptions {
                up,
                deploy,
                force_deploy,
                restart,
                no_hide_rdp,
            },
        )?),
        C::Stop { profile } => print_json(&crate::ops::stop_profile(port, &profile)?),
        C::Deploy {
            profile,
            force,
            dry_run,
        } => {
            let (_, prof) = crate::profile::load_profile(&profile)?;
            print_json(&crate::profile::run_deploy(&prof, force, dry_run)?)
        }
        C::Logs {
            profile,
            tail,
            file,
        } => print_json(&crate::ops::profile_logs(&profile, tail, file.as_deref())?),
        C::Host {
            width,
            height,
            background,
            audio,
            clipboard,
            no_start_agent,
            shell,
        } => crate::host::run_child_session_host(crate::host::HostOptions {
            width,
            height,
            port,
            background,
            audio,
            clipboard,
            start_agent: !no_start_agent,
            custom_shell: shell,
        }),
        C::Preview { action } => print_json(&crate::host::control_preview(action)?),
        C::HostStop => print_json(&crate::host::stop_running_host()?),
        C::Shutdown { keep_session } => {
            print_json(&crate::ops::shutdown_session(port, keep_session))
        }

        // Requests to the running agent.
        command => control::run(port, command),
    }
}
