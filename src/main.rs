mod agent;
mod auth;
mod autostart;
mod capture;
mod doctor;
mod host;
mod init;
mod input;
mod mcp;
mod ops;
mod policy;
mod process;
mod profile;
mod protocol;
mod scaffold;
mod setup;
mod transport;
mod update;

use std::time::Duration;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};

use crate::agent::{AgentConfig, ExecFlags, run_agent_server, send_request};
use crate::autostart::{AutostartAction, AutostartOptions, handle_autostart};
use crate::host::{
    HostOptions, PreviewAction, control_preview, run_child_session_host, stop_running_host,
};
use crate::mcp::run_mcp_stdio_server;
use crate::ops::{
    ensure_session_up, load_optional_profile, shutdown_session, stop_profile_processes,
};
use crate::profile::{list_profiles, load_profile, read_profile_logs, run_deploy};
use crate::protocol::{
    AgentRequest, AgentResponse, CaptureMethod, DEFAULT_PORT, ExecShell, MouseButton,
};
use crate::setup::{query_system_status, run_setup};

#[derive(Parser)]
#[command(
    name = "vink",
    version,
    about = "Run GPU-accelerated Windows apps & games in an isolated Child Session for AI agents"
)]
struct Cli {
    /// Agent instance number (default 47291); selects which agent named pipe to use
    #[arg(long, global = true, default_value_t = DEFAULT_PORT)]
    port: u16,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// One-time Administrator setup: enables WTSEnableChildSessions and hardware GPU for RDP
    Setup {
        /// Optional DWMFRAMEINTERVAL in ms (e.g. 15 for ~60 FPS; omit to keep Windows default ~30 FPS)
        #[arg(long)]
        frame_interval_ms: Option<u32>,
    },

    /// First-time setup in one step: enable Child Sessions (one UAC prompt), register autostart, save credentials, run doctor
    Init {
        /// Register the elevated agent (for apps that need administrator rights)
        #[arg(long)]
        elevated: bool,
        /// With --elevated: allow this profile's launch_exe (repeatable)
        #[arg(long, value_name = "PROFILE")]
        allow_profile: Vec<String>,
        /// With --elevated: allow this executable (repeatable)
        #[arg(long, value_name = "EXE")]
        allow_app: Vec<String>,
        /// Do not ask for credentials
        #[arg(long)]
        no_auth: bool,
        /// Internal: run the administrator half inside the elevated process
        #[arg(long, hide = true)]
        as_admin: bool,
    },

    /// Check Windows, setup, autostart, credentials, profiles and the agent, and say how to fix problems
    Doctor {
        /// Print the report as JSON
        #[arg(long)]
        json: bool,
    },

    /// Show Windows Child Session status, RDP GPU policies, DXGI adapters, host preview, and live agent status
    Status,

    /// List available application profiles (`profiles/*.toml`)
    Profiles,
    /// Create or manage profiles
    Profile {
        #[command(subcommand)]
        action: ProfileCommand,
    },

    /// Ensure the Child Session host (in system tray) and vink-agent are up and ready (single-command startup)
    Up {
        /// Optional profile name or path to load resolution/audio/clipboard/port defaults from
        #[arg(short = 'P', long)]
        profile: Option<String>,
        #[arg(long)]
        width: Option<i32>,
        #[arg(long)]
        height: Option<i32>,
        /// Show the preview window immediately instead of starting hidden in the system tray
        #[arg(long)]
        visible: bool,
        /// Redirect audio from the Child Session to host speakers
        #[arg(long)]
        audio: bool,
        /// Share clipboard between host and Child Session
        #[arg(long)]
        clipboard: bool,
        /// Max milliseconds to wait for vink-agent to come online
        #[arg(long, default_value_t = 25000)]
        wait_ms: u64,
    },

    /// Launch an application defined by a profile (optionally bringing up the session, deploying, or restarting first)
    Run {
        /// Profile name (e.g. fl27) or path to a .toml profile
        #[arg(short = 'P', long)]
        profile: String,
        /// Automatically start the Child Session host (`vink up`) if vink-agent is not running yet
        #[arg(long)]
        up: bool,
        /// Run the profile's `[[deploy]]` steps (copies and host commands) before launching
        #[arg(long)]
        deploy: bool,
        /// Like --deploy, but copy files even if unchanged
        #[arg(long)]
        force_deploy: bool,
        /// Stop existing profile processes before launching
        #[arg(long)]
        restart: bool,
        /// Override profile hide_rdp setting and disable vink_shim.dll
        #[arg(long)]
        no_hide_rdp: bool,
    },

    /// Stop all processes defined by a profile inside the Child Session without closing the session
    Stop {
        /// Profile name (e.g. fl27) or path to a .toml profile
        #[arg(short = 'P', long)]
        profile: String,
    },

    /// Run a profile's `[[deploy]]` steps in order: copy changed files (`from`/`to`) and run host commands (`run`)
    Deploy {
        /// Profile name (e.g. fl27) or path to a .toml profile
        #[arg(short = 'P', long)]
        profile: String,
        /// Overwrite destination files even if size and modified time match
        #[arg(long)]
        force: bool,
        /// Show what would be copied or run without changing anything
        #[arg(long)]
        dry_run: bool,
    },

    /// Tail log files configured in a profile's `[logs]` section
    Logs {
        /// Profile name (e.g. fl27) or path to a .toml profile
        #[arg(short = 'P', long)]
        profile: String,
        /// Number of trailing lines to read per log file
        #[arg(long, default_value_t = 80)]
        tail: usize,
        /// Filter to log files whose path contains this substring
        #[arg(long)]
        file: Option<String>,
    },

    /// Open and keep alive the Windows Child Session using MsTscAx (foreground host process)
    Host {
        #[arg(long, default_value_t = 1280)]
        width: i32,
        #[arg(long, default_value_t = 720)]
        height: i32,
        /// Start hidden in the system tray (ghost click-through mode, no focus steal)
        #[arg(long)]
        background: bool,
        /// Redirect audio from the Child Session to host speakers (muted by default)
        #[arg(long)]
        audio: bool,
        /// Share clipboard between host and Child Session (disabled by default for isolation)
        #[arg(long)]
        clipboard: bool,
        /// Do NOT set StartProgram to auto-launch vink agent (boots full desktop instead)
        #[arg(long)]
        no_start_agent: bool,
        /// Custom StartProgram command to launch inside the Child Session
        #[arg(long)]
        shell: Option<String>,
    },

    /// Show, hide, toggle, or inspect the running `vink host` preview window
    Preview {
        #[arg(value_enum)]
        action: PreviewAction,
    },

    /// Gracefully close the running `vink host` window and disconnect the Child Session
    HostStop,

    /// Run the automation daemon INSIDE the Child Session
    Agent {
        /// Allow input injection even if running in the active console session (debugging only)
        #[arg(long)]
        allow_console_input: bool,
        /// Exit silently if running in the main console session (used for automatic Child Session startup)
        #[arg(long)]
        only_child_session: bool,
        /// Disable remote shell command execution (`vink exec`) on this agent
        #[arg(long)]
        disable_exec: bool,
        /// Allow `exec` on an elevated agent that accepts standard clients (off by default)
        #[arg(long)]
        allow_exec: bool,
        /// Only accept requests from elevated administrators (the pipe rejects standard processes)
        #[arg(long)]
        admin_clients_only: bool,
    },

    /// Install or remove automatic vink-agent startup for Child Sessions (no-op in main console session)
    Autostart {
        #[arg(value_enum)]
        action: AutostartAction,
        /// Register an elevated Windows Scheduled Task (run once as Admin) so vink-agent can launch UAC/Admin apps without UAC prompts
        #[arg(long)]
        elevated: bool,
        /// With --elevated: allow the elevated agent to launch this executable (pins its SHA-256; repeatable)
        #[arg(long, value_name = "EXE")]
        allow_app: Vec<String>,
        /// With --elevated: allow the `launch_exe` of this profile (repeatable)
        #[arg(long, value_name = "PROFILE")]
        allow_profile: Vec<String>,
        /// With --elevated: let standard clients run `exec` commands as administrator
        #[arg(long)]
        allow_exec: bool,
        /// With --elevated: only accept requests from elevated administrator clients
        #[arg(long)]
        admin_clients_only: bool,
    },

    /// Save, inspect, or remove unattended Child Session credentials in Windows Credential Manager
    Auth {
        #[arg(value_enum)]
        action: AuthAction,
        /// Username to store (defaults to COMPUTERNAME\USERNAME; e.g. MicrosoftAccount\email@domain.com)
        #[arg(long)]
        user: Option<String>,
    },

    /// Check if vink-agent is reachable inside the Child Session
    Ping,

    /// List windows inside the Child Session
    Windows {
        #[arg(long)]
        all: bool,
    },

    /// Launch an executable inside the Child Session (e.g., FL 2027 start.exe)
    Launch {
        /// Path to the executable to launch
        exe: String,
        /// Arguments passed to the executable
        #[arg(long)]
        args: Vec<String>,
        /// Working directory (defaults to the executable's directory)
        #[arg(long)]
        cwd: Option<String>,
        /// Wait for a specific process window (e.g. FL_2027.exe) after launching a launcher
        #[arg(long)]
        wait_process: Option<String>,
        /// Max milliseconds to wait for --wait-process
        #[arg(long, default_value_t = 30000)]
        timeout_ms: u64,
        /// Set __COMPAT_LAYER=RunAsInvoker to bypass unnecessary UAC manifests
        #[arg(long)]
        run_as_invoker: bool,
        /// Disable the default SM_REMOTESESSION shim (vink_shim.dll) if an app has compatibility issues
        #[arg(long)]
        no_hide_rdp: bool,
    },

    /// Execute a shell command inside the Child Session (hidden, no console window) and return stdout/stderr/exit_code
    Exec {
        /// Command string to run inside the shell
        command: String,
        /// Shell to use: auto (prefers pwsh v7+, falls back to powershell v5), pwsh, powershell, or cmd
        #[arg(long, value_enum, default_value_t = ExecShell::Auto)]
        shell: ExecShell,
        /// Optional working directory
        #[arg(long)]
        cwd: Option<String>,
        /// Command timeout in milliseconds
        #[arg(long, default_value_t = 30000)]
        timeout_ms: u64,
    },

    /// Wait for a window to appear (or disappear with --gone) inside the Child Session
    WaitWindow {
        #[arg(short = 'P', long)]
        profile: Option<String>,
        #[arg(long)]
        process: Option<String>,
        #[arg(long)]
        title: Option<String>,
        /// Wait until no matching window exists instead of waiting for it to appear
        #[arg(long)]
        gone: bool,
        #[arg(long, default_value_t = 15000)]
        timeout_ms: u64,
    },

    /// Check if a process is still running (or get its exit code if it exited/crashed)
    ProcessStatus {
        #[arg(short = 'P', long)]
        profile: Option<String>,
        #[arg(long)]
        pid: Option<u32>,
        #[arg(long)]
        process: Option<String>,
    },

    /// Focus a window inside the Child Session
    Focus {
        #[arg(short = 'P', long)]
        profile: Option<String>,
        #[arg(long)]
        hwnd: Option<isize>,
        #[arg(long)]
        process: Option<String>,
        #[arg(long)]
        title: Option<String>,
    },

    /// Capture a PNG screenshot from inside the Child Session (DXGI / PrintWindow / GDI)
    Screenshot {
        /// Output PNG path
        #[arg(short, long, default_value = "frame.png")]
        out: String,
        /// Optional profile name/path (uses target_process, client_area, and max_width defaults)
        #[arg(short = 'P', long)]
        profile: Option<String>,
        #[arg(long)]
        hwnd: Option<isize>,
        #[arg(long)]
        process: Option<String>,
        #[arg(long)]
        title: Option<String>,
        /// Capture only the window's client area (excludes Windows titlebar/borders)
        #[arg(long)]
        client_area: bool,
        /// Downscale image proportionally to at most this width in pixels (saves tokens for AI vision)
        #[arg(long)]
        max_width: Option<u32>,
        #[arg(long, value_enum, default_value_t = CaptureMethod::Auto)]
        method: CaptureMethod,
    },

    /// Send hardware scancode key presses to the Child Session (game-compatible)
    Key {
        /// Keys or combos to press in sequence (e.g. Return Down Down Return Alt+Return)
        #[arg(required = true)]
        keys: Vec<String>,
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// How long to hold each key down in ms (games need ~60-100ms)
        #[arg(long, default_value_t = 80)]
        hold_ms: u64,
        /// Delay between consecutive keys in ms
        #[arg(long, default_value_t = 80)]
        delay_ms: u64,
        /// Optional process name to focus before sending keys
        #[arg(long)]
        process: Option<String>,
    },

    /// Type Unicode text into the Child Session (for search boxes, forms, terminals)
    Type {
        /// Text string to type
        text: String,
        #[arg(short = 'P', long)]
        profile: Option<String>,
        #[arg(long, default_value_t = 20)]
        hold_ms: u64,
        #[arg(long, default_value_t = 25)]
        delay_ms: u64,
        /// Optional process name to focus before typing
        #[arg(long)]
        process: Option<String>,
    },

    /// Move the mouse cursor inside the Child Session without clicking (useful for UI hovers)
    MouseMove {
        x: i32,
        y: i32,
        #[arg(short = 'P', long)]
        profile: Option<String>,
        #[arg(long)]
        process: Option<String>,
        #[arg(long)]
        hwnd: Option<isize>,
        /// Interpret x,y relative to the window's client area (matches `screenshot --client-area`)
        #[arg(long)]
        client_area: bool,
    },

    /// Send a mouse click inside the Child Session
    Click {
        x: i32,
        y: i32,
        #[arg(short = 'P', long)]
        profile: Option<String>,
        #[arg(long, value_enum, default_value_t = MouseButton::Left)]
        button: MouseButton,
        #[arg(long)]
        double: bool,
        /// Interpret x,y relative to a window
        #[arg(long)]
        process: Option<String>,
        #[arg(long)]
        hwnd: Option<isize>,
        /// Interpret x,y relative to the window's client area (matches `screenshot --client-area`)
        #[arg(long)]
        client_area: bool,
        #[arg(long, default_value_t = 60)]
        hold_ms: u64,
    },

    /// Drag the mouse from (x1, y1) to (x2, y2) smoothly inside the Child Session
    Drag {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        #[arg(short = 'P', long)]
        profile: Option<String>,
        #[arg(long, value_enum, default_value_t = MouseButton::Left)]
        button: MouseButton,
        #[arg(long, default_value_t = 15)]
        steps: u32,
        #[arg(long, default_value_t = 250)]
        duration_ms: u64,
        #[arg(long)]
        process: Option<String>,
        #[arg(long)]
        hwnd: Option<isize>,
        #[arg(long)]
        client_area: bool,
    },

    /// Scroll the mouse wheel inside the Child Session (positive = up/right, negative = down/left)
    Scroll {
        /// Number of wheel detents (e.g. -3 to scroll down, 3 to scroll up)
        #[arg(allow_hyphen_values = true)]
        delta: i32,
        #[arg(short = 'P', long)]
        profile: Option<String>,
        #[arg(long)]
        horizontal: bool,
        /// Optional x coordinate to move cursor to before scrolling
        #[arg(long)]
        x: Option<i32>,
        /// Optional y coordinate to move cursor to before scrolling
        #[arg(long)]
        y: Option<i32>,
        #[arg(long)]
        process: Option<String>,
        #[arg(long)]
        hwnd: Option<isize>,
        #[arg(long)]
        client_area: bool,
    },

    /// Terminate a process inside the Child Session
    Kill {
        #[arg(long)]
        pid: Option<u32>,
        #[arg(long)]
        process: Option<String>,
    },

    /// Gracefully stop vink-agent, close vink host, and log off the Child Session (frees RAM/VRAM/locks)
    Shutdown {
        /// Only stop vink-agent without closing `vink host` or logging off the Child Session
        #[arg(long)]
        keep_session: bool,
    },

    /// Start the Model Context Protocol (MCP) server over stdio for AI agents (T3 Code, Claude, Codex, etc.)
    Mcp,

    /// Update vink to the latest GitHub release (follows prereleases while running an alpha/beta)
    Update {
        /// Only report whether a newer release exists
        #[arg(long)]
        check: bool,
        /// Install a specific release tag (e.g. v0.1.0-alpha.2), including older ones
        #[arg(long)]
        version: Option<String>,
        /// Include prereleases even when running a stable version
        #[arg(long)]
        prerelease: bool,
        /// Reinstall even if the selected release is already installed
        #[arg(long)]
        force: bool,
        /// Stop a running vink session before updating and start it again afterwards
        #[arg(long)]
        restart: bool,
    },
}

#[derive(Subcommand)]
enum ProfileCommand {
    /// Write a profile for an executable to your user profile folder (APPDATA/vink/profiles)
    New {
        /// Profile name (letters, digits, - and _)
        name: String,
        /// Executable the profile launches
        #[arg(long)]
        exe: std::path::PathBuf,
        #[arg(long)]
        description: Option<String>,
        /// Launch the app once in the running session to find the process that owns its main window
        #[arg(long)]
        detect: bool,
        /// Seconds to watch for windows with --detect
        #[arg(long, default_value_t = 20)]
        detect_timeout: u64,
        /// Overwrite an existing profile
        #[arg(long)]
        force: bool,
        /// Write the profile to this path instead
        #[arg(long)]
        out: Option<std::path::PathBuf>,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum AuthAction {
    Save,
    Clear,
    Status,
}

fn handle_auth(action: AuthAction, user: Option<String>) -> Result<()> {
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

fn print_agent_response(resp: AgentResponse) -> Result<()> {
    match resp {
        AgentResponse::Ok { data } => {
            println!("{}", serde_json::to_string_pretty(&data)?);
            Ok(())
        }
        AgentResponse::Error { message } => bail!("Agent error: {message}"),
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    update::cleanup_stale_update_files();

    match cli.command {
        Commands::Setup { frame_interval_ms } => {
            let status = run_setup(frame_interval_ms)?;
            println!("{}", serde_json::to_string_pretty(&status)?);
            eprintln!(
                "\nSetup complete! Note: If `rdp_hw_graphics_policy` was just enabled for the first time, restart Remote Desktop Services (`Restart-Service TermService -Force`) or reboot Windows so new Child Sessions use your physical GPU."
            );
            Ok(())
        }
        Commands::Status => {
            let sys = query_system_status();
            let preview = control_preview(PreviewAction::Status).ok();
            let agent_status = match send_request(cli.port, &AgentRequest::Status) {
                Ok(AgentResponse::Ok { data }) => Some(data),
                _ => None,
            };
            let out = serde_json::json!({
                "host": sys,
                "host_window": preview,
                "agent": agent_status,
            });
            println!("{}", serde_json::to_string_pretty(&out)?);
            Ok(())
        }
        Commands::Init {
            elevated,
            allow_profile,
            allow_app,
            no_auth,
            as_admin,
        } => {
            let opts = init::InitOptions {
                elevated,
                allow_profiles: allow_profile,
                allow_apps: allow_app,
                no_auth,
            };
            if as_admin {
                init::run_admin_phase(cli.port, &opts)
            } else {
                init::run_init(cli.port, &opts)
            }
        }
        Commands::Doctor { json } => {
            let report = doctor::run_doctor(cli.port);
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", doctor::render_text(&report));
            }
            if !report.ok {
                std::process::exit(1);
            }
            Ok(())
        }
        Commands::Profile {
            action:
                ProfileCommand::New {
                    name,
                    exe,
                    description,
                    detect,
                    detect_timeout,
                    force,
                    out,
                },
        } => {
            let res = scaffold::new_profile(
                cli.port,
                &scaffold::NewProfileOptions {
                    name,
                    exe,
                    description,
                    detect,
                    detect_timeout: Duration::from_secs(detect_timeout),
                    force,
                    out,
                },
            )?;
            println!("{}", serde_json::to_string_pretty(&res)?);
            Ok(())
        }
        Commands::Profiles => {
            let list = list_profiles();
            println!("{}", serde_json::to_string_pretty(&list)?);
            Ok(())
        }
        Commands::Up {
            profile: profile_spec,
            width,
            height,
            visible,
            audio,
            clipboard,
            wait_ms,
        } => {
            let prof = load_optional_profile(profile_spec.as_deref())?;
            let port = prof
                .as_ref()
                .map(|p| p.effective_port(cli.port))
                .unwrap_or(cli.port);
            let w = width
                .or_else(|| prof.as_ref().map(|p| p.session.width))
                .unwrap_or(1280);
            let h = height
                .or_else(|| prof.as_ref().map(|p| p.session.height))
                .unwrap_or(720);
            let bg = if visible {
                false
            } else {
                prof.as_ref().map(|p| p.session.background).unwrap_or(true)
            };
            let aud = audio || prof.as_ref().map(|p| p.session.audio).unwrap_or(false);
            let clip = clipboard || prof.as_ref().map(|p| p.session.clipboard).unwrap_or(false);

            let res = ensure_session_up(port, w, h, bg, aud, clip, wait_ms)?;
            println!("{}", serde_json::to_string_pretty(&res)?);
            Ok(())
        }
        Commands::Run {
            profile: profile_spec,
            up,
            deploy,
            force_deploy,
            restart,
            no_hide_rdp,
        } => {
            let (prof_path, prof) = load_profile(&profile_spec)?;
            let port = prof.effective_port(cli.port);

            let up_result = if up {
                Some(ensure_session_up(
                    port,
                    prof.session.width,
                    prof.session.height,
                    prof.session.background,
                    prof.session.audio,
                    prof.session.clipboard,
                    25_000,
                )?)
            } else {
                None
            };

            let stopped = if restart {
                let s = stop_profile_processes(port, &prof);
                std::thread::sleep(Duration::from_millis(500));
                Some(s)
            } else {
                None
            };

            let deploy_report = if deploy || force_deploy {
                Some(run_deploy(&prof, force_deploy, false)?)
            } else {
                None
            };

            let launch_resp = send_request(
                port,
                &AgentRequest::Launch {
                    exe: prof.app.launch_exe.clone(),
                    args: prof.app.args.clone(),
                    working_dir: prof.app.working_dir.clone(),
                    wait_process: prof.app.target_process.clone(),
                    timeout_ms: prof.app.wait_timeout_ms,
                    run_as_invoker: prof.app.run_as_invoker,
                    hide_rdp: if no_hide_rdp {
                        false
                    } else {
                        prof.app.hide_rdp
                    },
                },
            )?;

            let launch_data = match launch_resp {
                AgentResponse::Ok { data } => data,
                AgentResponse::Error { message } => bail!("Agent error: {message}"),
            };

            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "profile": prof.app.name,
                    "profile_path": prof_path.display().to_string(),
                    "up": up_result,
                    "stopped": stopped,
                    "deploy": deploy_report,
                    "launch": launch_data,
                }))?
            );
            Ok(())
        }
        Commands::Stop {
            profile: profile_spec,
        } => {
            let (_, prof) = load_profile(&profile_spec)?;
            let port = prof.effective_port(cli.port);
            let stopped = stop_profile_processes(port, &prof);
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "profile": prof.app.name,
                    "results": stopped,
                }))?
            );
            Ok(())
        }
        Commands::Deploy {
            profile: profile_spec,
            force,
            dry_run,
        } => {
            let (_, prof) = load_profile(&profile_spec)?;
            let report = run_deploy(&prof, force, dry_run)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(())
        }
        Commands::Logs {
            profile: profile_spec,
            tail,
            file,
        } => {
            let (_, prof) = load_profile(&profile_spec)?;
            let logs = read_profile_logs(&prof, tail, file.as_deref());
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "profile": prof.app.name,
                    "files": logs,
                }))?
            );
            Ok(())
        }
        Commands::Host {
            width,
            height,
            background,
            audio,
            clipboard,
            no_start_agent,
            shell,
        } => run_child_session_host(HostOptions {
            width,
            height,
            port: cli.port,
            background,
            audio,
            clipboard,
            start_agent: !no_start_agent,
            custom_shell: shell,
        }),
        Commands::Preview { action } => {
            let res = control_preview(action)?;
            println!("{}", serde_json::to_string_pretty(&res)?);
            Ok(())
        }
        Commands::HostStop => {
            let res = stop_running_host()?;
            println!("{}", serde_json::to_string_pretty(&res)?);
            Ok(())
        }
        Commands::Agent {
            allow_console_input,
            only_child_session,
            disable_exec,
            allow_exec,
            admin_clients_only,
        } => run_agent_server(AgentConfig::resolve(
            cli.port,
            allow_console_input,
            only_child_session,
            ExecFlags {
                disable_exec,
                allow_exec,
            },
            admin_clients_only,
            setup::is_current_process_elevated(),
        )),
        Commands::Autostart {
            action,
            elevated,
            allow_app,
            allow_profile,
            allow_exec,
            admin_clients_only,
        } => handle_autostart(
            action,
            AutostartOptions {
                elevated,
                allow_apps: allow_app,
                allow_profiles: allow_profile,
                allow_exec,
                admin_clients_only,
            },
            cli.port,
        ),
        Commands::Auth { action, user } => handle_auth(action, user),
        Commands::Ping => print_agent_response(send_request(cli.port, &AgentRequest::Ping)?),
        Commands::Windows { all } => print_agent_response(send_request(
            cli.port,
            &AgentRequest::Windows { only_visible: !all },
        )?),
        Commands::Launch {
            exe,
            args,
            cwd,
            wait_process,
            timeout_ms,
            run_as_invoker,
            no_hide_rdp,
        } => print_agent_response(send_request(
            cli.port,
            &AgentRequest::Launch {
                exe,
                args,
                working_dir: cwd,
                wait_process,
                timeout_ms,
                run_as_invoker,
                hide_rdp: !no_hide_rdp,
            },
        )?),
        Commands::Exec {
            command,
            shell,
            cwd,
            timeout_ms,
        } => print_agent_response(send_request(
            cli.port,
            &AgentRequest::Exec {
                command,
                shell,
                working_dir: cwd,
                timeout_ms,
            },
        )?),
        Commands::WaitWindow {
            profile: profile_spec,
            process,
            title,
            gone,
            timeout_ms,
        } => {
            let prof = load_optional_profile(profile_spec.as_deref())?;
            let port = prof
                .as_ref()
                .map(|p| p.effective_port(cli.port))
                .unwrap_or(cli.port);
            let proc_name =
                process.or_else(|| prof.as_ref().and_then(|p| p.app.target_process.clone()));
            print_agent_response(send_request(
                port,
                &AgentRequest::WaitWindow {
                    process_name: proc_name,
                    title_contains: title,
                    gone,
                    timeout_ms,
                },
            )?)
        }
        Commands::ProcessStatus {
            profile: profile_spec,
            pid,
            process,
        } => {
            let prof = load_optional_profile(profile_spec.as_deref())?;
            let port = prof
                .as_ref()
                .map(|p| p.effective_port(cli.port))
                .unwrap_or(cli.port);
            let proc_name =
                process.or_else(|| prof.as_ref().and_then(|p| p.app.target_process.clone()));
            print_agent_response(send_request(
                port,
                &AgentRequest::ProcessStatus {
                    pid,
                    process_name: proc_name,
                },
            )?)
        }
        Commands::Focus {
            profile: profile_spec,
            hwnd,
            process,
            title,
        } => {
            let prof = load_optional_profile(profile_spec.as_deref())?;
            let port = prof
                .as_ref()
                .map(|p| p.effective_port(cli.port))
                .unwrap_or(cli.port);
            let proc_name =
                process.or_else(|| prof.as_ref().and_then(|p| p.app.target_process.clone()));
            print_agent_response(send_request(
                port,
                &AgentRequest::Focus {
                    hwnd,
                    process_name: proc_name,
                    title_contains: title,
                },
            )?)
        }
        Commands::Screenshot {
            out,
            profile: profile_spec,
            hwnd,
            process,
            title,
            client_area,
            max_width,
            method,
        } => {
            let prof = load_optional_profile(profile_spec.as_deref())?;
            let port = prof
                .as_ref()
                .map(|p| p.effective_port(cli.port))
                .unwrap_or(cli.port);
            let proc_name =
                process.or_else(|| prof.as_ref().and_then(|p| p.app.target_process.clone()));
            let effective_client_area = client_area
                || prof
                    .as_ref()
                    .map(|p| p.capture.client_area)
                    .unwrap_or(false);
            let effective_max_width =
                max_width.or_else(|| prof.as_ref().and_then(|p| p.capture.max_width));
            let abs_out = if std::path::Path::new(&out).is_absolute() {
                out
            } else {
                std::env::current_dir()?
                    .join(&out)
                    .to_string_lossy()
                    .into_owned()
            };
            print_agent_response(send_request(
                port,
                &AgentRequest::Screenshot {
                    out_path: abs_out,
                    hwnd,
                    process_name: proc_name,
                    title_contains: title,
                    client_area: effective_client_area,
                    max_width: effective_max_width,
                    method,
                },
            )?)
        }
        Commands::Key {
            keys,
            profile: profile_spec,
            hold_ms,
            delay_ms,
            process,
        } => {
            let prof = load_optional_profile(profile_spec.as_deref())?;
            let port = prof
                .as_ref()
                .map(|p| p.effective_port(cli.port))
                .unwrap_or(cli.port);
            let proc_name =
                process.or_else(|| prof.as_ref().and_then(|p| p.app.target_process.clone()));
            print_agent_response(send_request(
                port,
                &AgentRequest::Key {
                    keys,
                    hold_ms,
                    delay_ms,
                    focus_process: proc_name,
                },
            )?)
        }
        Commands::Type {
            text,
            profile: profile_spec,
            hold_ms,
            delay_ms,
            process,
        } => {
            let prof = load_optional_profile(profile_spec.as_deref())?;
            let port = prof
                .as_ref()
                .map(|p| p.effective_port(cli.port))
                .unwrap_or(cli.port);
            let proc_name =
                process.or_else(|| prof.as_ref().and_then(|p| p.app.target_process.clone()));
            print_agent_response(send_request(
                port,
                &AgentRequest::TypeText {
                    text,
                    hold_ms,
                    delay_ms,
                    focus_process: proc_name,
                },
            )?)
        }
        Commands::MouseMove {
            x,
            y,
            profile: profile_spec,
            process,
            hwnd,
            client_area,
        } => {
            let prof = load_optional_profile(profile_spec.as_deref())?;
            let port = prof
                .as_ref()
                .map(|p| p.effective_port(cli.port))
                .unwrap_or(cli.port);
            let proc_name =
                process.or_else(|| prof.as_ref().and_then(|p| p.app.target_process.clone()));
            let effective_client_area = client_area
                || prof
                    .as_ref()
                    .map(|p| p.capture.client_area)
                    .unwrap_or(false);
            print_agent_response(send_request(
                port,
                &AgentRequest::MouseMove {
                    x,
                    y,
                    relative_to_process: proc_name,
                    relative_to_hwnd: hwnd,
                    client_area: effective_client_area,
                },
            )?)
        }
        Commands::Click {
            x,
            y,
            profile: profile_spec,
            button,
            double,
            process,
            hwnd,
            client_area,
            hold_ms,
        } => {
            let prof = load_optional_profile(profile_spec.as_deref())?;
            let port = prof
                .as_ref()
                .map(|p| p.effective_port(cli.port))
                .unwrap_or(cli.port);
            let proc_name =
                process.or_else(|| prof.as_ref().and_then(|p| p.app.target_process.clone()));
            let effective_client_area = client_area
                || prof
                    .as_ref()
                    .map(|p| p.capture.client_area)
                    .unwrap_or(false);
            print_agent_response(send_request(
                port,
                &AgentRequest::Click {
                    x,
                    y,
                    button,
                    double,
                    relative_to_process: proc_name,
                    relative_to_hwnd: hwnd,
                    client_area: effective_client_area,
                    hold_ms,
                },
            )?)
        }
        Commands::Drag {
            x1,
            y1,
            x2,
            y2,
            profile: profile_spec,
            button,
            steps,
            duration_ms,
            process,
            hwnd,
            client_area,
        } => {
            let prof = load_optional_profile(profile_spec.as_deref())?;
            let port = prof
                .as_ref()
                .map(|p| p.effective_port(cli.port))
                .unwrap_or(cli.port);
            let proc_name =
                process.or_else(|| prof.as_ref().and_then(|p| p.app.target_process.clone()));
            let effective_client_area = client_area
                || prof
                    .as_ref()
                    .map(|p| p.capture.client_area)
                    .unwrap_or(false);
            print_agent_response(send_request(
                port,
                &AgentRequest::Drag {
                    x1,
                    y1,
                    x2,
                    y2,
                    button,
                    steps,
                    duration_ms,
                    relative_to_process: proc_name,
                    relative_to_hwnd: hwnd,
                    client_area: effective_client_area,
                },
            )?)
        }
        Commands::Scroll {
            delta,
            profile: profile_spec,
            horizontal,
            x,
            y,
            process,
            hwnd,
            client_area,
        } => {
            let prof = load_optional_profile(profile_spec.as_deref())?;
            let port = prof
                .as_ref()
                .map(|p| p.effective_port(cli.port))
                .unwrap_or(cli.port);
            let proc_name =
                process.or_else(|| prof.as_ref().and_then(|p| p.app.target_process.clone()));
            let effective_client_area = client_area
                || prof
                    .as_ref()
                    .map(|p| p.capture.client_area)
                    .unwrap_or(false);
            print_agent_response(send_request(
                port,
                &AgentRequest::Scroll {
                    delta,
                    horizontal,
                    x,
                    y,
                    relative_to_process: proc_name,
                    relative_to_hwnd: hwnd,
                    client_area: effective_client_area,
                },
            )?)
        }
        Commands::Kill { pid, process } => print_agent_response(send_request(
            cli.port,
            &AgentRequest::Kill {
                pid,
                process_name: process,
            },
        )?),
        Commands::Shutdown { keep_session } => {
            let out = shutdown_session(cli.port, keep_session);
            println!("{}", serde_json::to_string_pretty(&out)?);
            Ok(())
        }
        Commands::Mcp => run_mcp_stdio_server(cli.port),
        Commands::Update {
            check,
            version,
            prerelease,
            force,
            restart,
        } => {
            let out = update::run_update(update::UpdateOptions {
                check_only: check,
                version,
                prerelease,
                force,
                restart,
                port: cli.port,
            })?;
            println!("{}", serde_json::to_string_pretty(&out)?);
            Ok(())
        }
    }
}
