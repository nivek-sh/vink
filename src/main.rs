mod agent;
mod auth;
mod capture;
mod host;
mod input;
mod mcp;
mod ops;
mod process;
mod profile;
mod protocol;
mod setup;
mod update;

use std::time::Duration;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};

use crate::agent::{run_agent_server, send_request};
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
    /// TCP port used by vink-agent on 127.0.0.1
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

    /// Show Windows Child Session status, RDP GPU policies, DXGI adapters, host preview, and live agent status
    Status,

    /// List available application profiles (`profiles/*.toml`)
    Profiles,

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
    },

    /// Install or remove automatic vink-agent startup for Child Sessions (no-op in main console session)
    Autostart {
        #[arg(value_enum)]
        action: AutostartAction,
        /// Register an elevated Windows Scheduled Task (run once as Admin) so vink-agent can launch UAC/Admin apps without UAC prompts
        #[arg(long)]
        elevated: bool,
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

#[derive(Clone, Copy, clap::ValueEnum)]
enum AutostartAction {
    Install,
    Remove,
    Status,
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

const ELEVATED_TASK_NAME: &str = "vink-child-agent";

fn startup_vbs_path() -> Result<std::path::PathBuf> {
    let appdata = std::env::var("APPDATA")
        .map_err(|_| anyhow::anyhow!("APPDATA environment variable not set"))?;
    Ok(std::path::PathBuf::from(appdata)
        .join(r"Microsoft\Windows\Start Menu\Programs\Startup")
        .join("vink-child-agent.vbs"))
}

fn elevated_vbs_path() -> Result<std::path::PathBuf> {
    let local_appdata = std::env::var("LOCALAPPDATA")
        .map_err(|_| anyhow::anyhow!("LOCALAPPDATA environment variable not set"))?;
    Ok(std::path::PathBuf::from(local_appdata)
        .join("vink")
        .join("vink-child-agent.vbs"))
}

fn current_windows_user_id() -> String {
    let user = std::env::var("USERNAME").unwrap_or_default();
    let domain = std::env::var("USERDOMAIN")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_default();
    if !domain.is_empty() && !user.is_empty() {
        format!("{domain}\\{user}")
    } else {
        user
    }
}

fn write_hidden_launcher_vbs(path: &std::path::Path, port: u16) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let exe = std::env::current_exe()?;
    let exe_str = exe.to_string_lossy().replace('"', "\"\"");
    let vbs = format!(
        "Set sh = CreateObject(\"WScript.Shell\")\r\nsh.Run \"\"\"{exe_str}\"\" agent --only-child-session --port {port}\", 0, False\r\n"
    );
    std::fs::write(path, vbs)?;
    Ok(())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn is_elevated_task_installed() -> bool {
    std::process::Command::new("schtasks.exe")
        .args(["/Query", "/TN", ELEVATED_TASK_NAME])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn install_elevated_task(port: u16) -> Result<()> {
    let vbs_path = elevated_vbs_path()?;
    write_hidden_launcher_vbs(&vbs_path, port)?;

    let user_id = current_windows_user_id();
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\n\
<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\r\n\
  <RegistrationInfo>\r\n\
    <Description>Starts vink-agent elevated inside Windows Child Sessions (exits immediately in main console session).</Description>\r\n\
  </RegistrationInfo>\r\n\
  <Triggers>\r\n\
    <LogonTrigger>\r\n\
      <Enabled>true</Enabled>\r\n\
      <UserId>{user}</UserId>\r\n\
    </LogonTrigger>\r\n\
  </Triggers>\r\n\
  <Principals>\r\n\
    <Principal id=\"Author\">\r\n\
      <UserId>{user}</UserId>\r\n\
      <LogonType>InteractiveToken</LogonType>\r\n\
      <RunLevel>HighestAvailable</RunLevel>\r\n\
    </Principal>\r\n\
  </Principals>\r\n\
  <Settings>\r\n\
    <MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>\r\n\
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\r\n\
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\r\n\
    <AllowHardTerminate>true</AllowHardTerminate>\r\n\
    <StartWhenAvailable>false</StartWhenAvailable>\r\n\
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>\r\n\
    <AllowStartOnDemand>true</AllowStartOnDemand>\r\n\
    <Enabled>true</Enabled>\r\n\
    <Hidden>true</Hidden>\r\n\
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\r\n\
    <Priority>7</Priority>\r\n\
  </Settings>\r\n\
  <Actions Context=\"Author\">\r\n\
    <Exec>\r\n\
      <Command>wscript.exe</Command>\r\n\
      <Arguments>//B &quot;{vbs}&quot;</Arguments>\r\n\
    </Exec>\r\n\
  </Actions>\r\n\
</Task>\r\n",
        user = xml_escape(&user_id),
        vbs = xml_escape(&vbs_path.display().to_string()),
    );

    let xml_path = vbs_path.with_extension("xml");
    let mut utf16_bytes = vec![0xFFu8, 0xFEu8];
    for u in xml.encode_utf16() {
        utf16_bytes.extend_from_slice(&u.to_le_bytes());
    }
    std::fs::write(&xml_path, &utf16_bytes)?;

    let out = std::process::Command::new("schtasks.exe")
        .args([
            "/Create",
            "/TN",
            ELEVATED_TASK_NAME,
            "/XML",
            &xml_path.display().to_string(),
            "/F",
        ])
        .output()?;
    let _ = std::fs::remove_file(&xml_path);

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        bail!(
            "Failed to register elevated Scheduled Task '{ELEVATED_TASK_NAME}'. Run this command once in an Administrator PowerShell.\nstdout: {stdout}\nstderr: {stderr}"
        );
    }

    if let Ok(non_elev_vbs) = startup_vbs_path() {
        if non_elev_vbs.exists() {
            let _ = std::fs::remove_file(non_elev_vbs);
        }
    }

    Ok(())
}

fn handle_autostart(action: AutostartAction, elevated: bool, port: u16) -> Result<()> {
    let vbs_path = startup_vbs_path()?;
    match action {
        AutostartAction::Install => {
            if elevated {
                install_elevated_task(port)?;
                println!(
                    "Installed ELEVATED Child Session autostart task ('{ELEVATED_TASK_NAME}') for user '{}'.\n(Exits immediately in your main console session; starts vink-agent elevated without UAC whenever a Child Session opens.)",
                    current_windows_user_id()
                );
            } else {
                write_hidden_launcher_vbs(&vbs_path, port)?;
                println!(
                    "Installed standard (non-elevated) Child Session autostart launcher:\n  {}\n(Tip: for UAC/Admin apps like FL 2027, run `vink autostart install --elevated` once as Administrator.)",
                    vbs_path.display()
                );
            }
        }
        AutostartAction::Remove => {
            let mut removed = false;
            if vbs_path.exists() {
                std::fs::remove_file(&vbs_path)?;
                println!("Removed Startup launcher: {}", vbs_path.display());
                removed = true;
            }
            if is_elevated_task_installed() {
                let _ = std::process::Command::new("schtasks.exe")
                    .args(["/Delete", "/TN", ELEVATED_TASK_NAME, "/F"])
                    .output();
                println!("Removed elevated Scheduled Task: {ELEVATED_TASK_NAME}");
                removed = true;
            }
            if let Ok(evbs) = elevated_vbs_path() {
                if evbs.exists() {
                    let _ = std::fs::remove_file(evbs);
                }
            }
            if !removed {
                println!("No autostart launcher or Scheduled Task was installed.");
            }
        }
        AutostartAction::Status => {
            println!(
                "{}",
                serde_json::json!({
                    "elevated_task_installed": is_elevated_task_installed(),
                    "elevated_task_name": ELEVATED_TASK_NAME,
                    "startup_vbs_installed": vbs_path.exists(),
                    "startup_vbs_path": vbs_path.display().to_string(),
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
        } => run_agent_server(
            cli.port,
            allow_console_input,
            only_child_session,
            !disable_exec,
        ),
        Commands::Autostart { action, elevated } => handle_autostart(action, elevated, cli.port),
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
