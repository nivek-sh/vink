//! Command-line definitions.

use clap::{Parser, Subcommand};

use crate::autostart::AutostartAction;
use crate::host::PreviewAction;
use crate::protocol::{CaptureMethod, DEFAULT_PORT, ExecShell, ImageFormat, MouseButton};

#[derive(Parser)]
#[command(
    name = "vink",
    version,
    about = "Run GPU-accelerated Windows apps & games in an isolated Child Session for AI agents"
)]
pub struct Cli {
    /// Agent instance number (default 47291); selects which agent named pipe to use
    #[arg(long, global = true, default_value_t = DEFAULT_PORT)]
    pub port: u16,

    /// Result format: text for people, json for scripts and agents; auto picks text at a terminal and json when piped
    #[arg(
        long,
        global = true,
        value_enum,
        env = "VINK_OUTPUT",
        default_value = "auto",
        value_name = "FORMAT"
    )]
    pub output: super::output::OutputArg,

    /// Internal: the elevated copy of a command sends its output to these pipes
    #[arg(
        long = "elevated-relay",
        global = true,
        hide = true,
        value_name = "PIPE"
    )]
    pub elevated_relay: Option<String>,

    /// Internal: the folder the elevated command was run from
    #[arg(long = "elevated-cwd", global = true, hide = true, value_name = "DIR")]
    pub elevated_cwd: Option<std::path::PathBuf>,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand)]
pub enum Commands {
    /// First-time setup in one step: enable Child Sessions (one UAC prompt), register autostart, save credentials, run doctor
    Init {
        /// Register the elevated agent (for apps that need administrator rights); then choose its apps with `vink allow add`
        #[arg(long)]
        elevated: bool,
        /// Do not ask for credentials
        #[arg(long)]
        no_auth: bool,
        /// DWMFRAMEINTERVAL in ms. Default: 15 (about 60 FPS) when none is set; 0 keeps Windows' ~30 FPS
        #[arg(long, value_name = "MS")]
        frame_interval_ms: Option<u32>,
        /// Internal: run the administrator half inside the elevated process
        #[arg(long, hide = true)]
        as_admin: bool,
    },

    /// One-time Administrator setup: enables WTSEnableChildSessions and hardware GPU for RDP
    Setup {
        /// Optional DWMFRAMEINTERVAL in ms (e.g. 15 for ~60 FPS; omit to keep Windows default ~30 FPS)
        #[arg(long)]
        frame_interval_ms: Option<u32>,
    },

    /// Check Windows, setup, autostart, credentials, profiles and the agent, and say how to fix problems
    Doctor {
        /// Print a Markdown report without user names or paths, to paste into a GitHub issue
        #[arg(long)]
        report: bool,
    },

    /// Show Windows Child Session status, RDP GPU policies, DXGI adapters, host preview, and live agent status
    Status,

    /// Install or remove automatic vink-agent startup for Child Sessions (no-op in main console session)
    Autostart {
        #[arg(value_enum)]
        action: AutostartAction,
        /// Register an elevated Windows Scheduled Task (run once as Admin) so vink-agent can launch UAC/Admin apps without UAC prompts
        #[arg(long)]
        elevated: bool,
        /// With --elevated: let standard clients run `exec` commands as administrator
        #[arg(long)]
        allow_exec: bool,
        /// With --elevated: only accept requests from elevated administrator clients
        #[arg(long)]
        admin_clients_only: bool,
    },

    /// Choose the apps the elevated agent may launch: profiles or executables, pinned by SHA-256
    Allow {
        #[command(subcommand)]
        action: AllowCommand,
    },

    /// Save, inspect, or remove unattended Child Session credentials in Windows Credential Manager
    Auth {
        #[arg(value_enum)]
        action: AuthAction,
        /// Username to store (defaults to COMPUTERNAME\USERNAME; e.g. MicrosoftAccount\email@domain.com)
        #[arg(long)]
        user: Option<String>,
    },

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
        /// Also start your startup programs (Task Manager > Startup apps) in the session; skipped by default. One that is already open on your desktop may show its window there
        #[arg(long)]
        startup_apps: bool,
        /// Max milliseconds to wait for vink-agent to come online
        #[arg(long, default_value_t = 25000)]
        timeout_ms: u64,
        /// If Windows locked your account after failed logons, wait up to this long until it unlocks instead of failing at once (default: the profile's [session] wait_unlock_ms, else 0)
        #[arg(long, value_name = "MS")]
        wait_unlock_ms: Option<u64>,
        /// If a session is open but its agent is gone or from another vink version, log it off and start a new one (closes apps running in it)
        #[arg(long)]
        repair: bool,
    },

    /// Gracefully stop vink-agent, close vink host, and log off the Child Session (frees RAM/VRAM/locks)
    Shutdown {
        /// Only stop vink-agent without closing `vink host` or logging off the Child Session
        #[arg(long, conflicts_with = "host_only")]
        keep_session: bool,
        /// Only close the `vink host` window, which disconnects the Child Session, without stopping the agent or logging off
        #[arg(long)]
        host_only: bool,
    },

    /// Show, hide, toggle, or inspect the running `vink host` preview window
    Preview {
        #[arg(value_enum)]
        action: PreviewAction,
    },

    /// Check a change in one command: stop the profile's app, deploy, launch it, wait
    /// for its window to settle, then report its screenshot, the log lines this run
    /// wrote, whether it still runs, its memory and CPU, and how long each phase took.
    /// Exits with an error when something looks wrong
    Verify {
        #[arg(short = 'P', long)]
        profile: String,
        /// Verify this instance of the profile (e.g. b); stops, deploys and checks only this copy
        #[arg(long, value_name = "NAME")]
        instance: Option<String>,
        /// Skip the deploy steps
        #[arg(long)]
        no_deploy: bool,
        /// Copy every deploy file even when unchanged
        #[arg(long)]
        force_deploy: bool,
        /// Do not wait for the window to show something and settle
        #[arg(long)]
        no_wait: bool,
        /// How long the window must not change to count as settled
        #[arg(long, default_value_t = 1000)]
        quiet_ms: u64,
        /// How long to wait for the window to show something and settle
        #[arg(long, default_value_t = 30000)]
        timeout_ms: u64,
        /// New lines kept per log file and stream
        #[arg(long, default_value_t = 40)]
        tail: usize,
        /// Save the screenshot here (default: none)
        #[arg(long, value_name = "PNG")]
        out: Option<String>,
    },

    /// Run a plan of input and waits on one window as one request, e.g.
    /// '[{"do":"click","x":40,"y":60},{"do":"wait","until":"changed"},{"do":"paste","text":"hi"}]'.
    /// Exits with an error when a step fails
    Act {
        /// The steps as JSON, or @file.json to read them from a file
        steps: String,
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: act on the running copy launched as this instance (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Act only on windows belonging to this run (from `vink launch` or `vink run`)
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
        #[arg(long)]
        process: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        hwnd: Option<isize>,
        /// Run the remaining steps after one fails
        #[arg(long)]
        continue_on_error: bool,
    },

    /// Read or replace the Child Session's clipboard: paste long text or an image
    /// instead of typing it
    Clipboard {
        #[command(subcommand)]
        action: ClipboardCommand,
    },

    /// Create or manage profiles
    Profile {
        #[command(subcommand)]
        action: ProfileCommand,
    },

    /// Launch an application defined by a profile (optionally bringing up the session, deploying, or restarting first)
    Run {
        /// Profile name (e.g. fl27) or path to a .toml profile
        #[arg(short = 'P', long)]
        profile: String,
        /// Do not open or connect the session (`vink up`) first; fail if it is not ready
        #[arg(long)]
        no_up: bool,
        /// Run the profile's `[[deploy]]` steps (copies and host commands) before launching
        #[arg(long)]
        deploy: bool,
        /// Like --deploy, but copy files even if unchanged
        #[arg(long)]
        force_deploy: bool,
        /// Stop existing profile processes before launching
        #[arg(long)]
        restart: bool,
        /// Do not inject vink_shim.dll even if the profile sets hide_rdp = true
        #[arg(long)]
        no_hide_rdp: bool,
        /// Start another copy of the app as this instance (e.g. b), next to the ones already running. Applies [instances] args, env, objects and folders; --restart then stops only this instance, and --deploy only changes its own folders
        #[arg(long, value_name = "NAME")]
        instance: Option<String>,
        /// With --instance: stop it and delete its own files ([instances] folders and {instance_dir}), so it starts clean
        #[arg(long, requires = "instance")]
        fresh: bool,
        /// With --instance: stop it and put this saved state back first (see `vink state`). Runs after --fresh and before --deploy
        #[arg(long, value_name = "NAME", requires = "instance")]
        state: Option<String>,
        /// With --instance: stop it and delete only its [state] paths (saves, settings, caches), keeping what was deployed
        #[arg(long, requires = "instance")]
        clean_state: bool,
        /// With --instance: stop it and give it the files of this generation first: an id or its start, an alias, or latest (see `vink generation`). Runs after --clean-state and before --state
        #[arg(
            long,
            value_name = "ID",
            requires = "instance",
            conflicts_with_all = ["deploy", "force_deploy"]
        )]
        generation: Option<String>,
        /// Override [instances] vram for this launch: warn, refuse, or off
        #[arg(long, value_enum)]
        vram: Option<crate::profile::VramPolicy>,
        /// Override [instances] handover_ms: warn if another copy exits with code 0 within this many ms without showing a window (0 disables)
        #[arg(long, value_name = "MS")]
        handover_ms: Option<u64>,
    },

    /// Stop a run, or every copy a profile launched, without closing the session
    ///
    /// Windows get WM_CLOSE first; whatever is still running after the grace
    /// period is terminated. Only processes that belong to the run are touched.
    #[command(group(clap::ArgGroup::new("stop_what").required(true).multiple(true).args(["profile", "run"])))]
    Stop {
        /// Profile name (e.g. fl27) or path to a .toml profile
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// Run id returned by launch (e.g. rmlq2z8f1-1)
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
        /// Stop only this instance of the profile (e.g. b). Without it, every copy of the profile is stopped
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Milliseconds to wait after asking windows to close before terminating
        #[arg(long, default_value_t = 3000)]
        grace_ms: u64,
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
        /// Deploy to this instance's own folders (see [instances] in the profile)
        #[arg(long, value_name = "NAME")]
        instance: Option<String>,
    },

    /// Tail log files configured in a profile's `[logs]` section, or the stdout/stderr of a run launched with --capture-output
    ///
    /// With --profile, reads the newest run of its unnamed copy, or of the only named one.
    #[command(group(clap::ArgGroup::new("logs_of").required(true).multiple(true).args(["profile", "run", "host"])))]
    Logs {
        /// Profile name (e.g. fl27) or path to a .toml profile
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: read the newest run of this named copy (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Run id returned by launch (e.g. rmlq2z8f1-1)
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
        /// Number of trailing lines to read per log file or stream
        #[arg(long, default_value_t = 80)]
        tail: usize,
        /// Filter to log files whose path contains this substring
        #[arg(long)]
        file: Option<String>,
        /// With --profile: the end of each log file, not only what the newest run wrote
        #[arg(long, conflicts_with_all = ["run", "instance"])]
        history: bool,
        /// Read the log of `vink host` instead: when the session connected, and why it disconnected
        #[arg(long, conflicts_with_all = ["profile", "run", "instance", "file", "history"])]
        host: bool,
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
        /// Keep administrator rights: the elevated agent otherwise starts the app with your standard rights
        #[arg(long)]
        elevated: bool,
        /// Inject vink_shim.dll so the app does not detect the remote session (SM_REMOTESESSION). Use only for apps that refuse to run otherwise
        #[arg(long)]
        hide_rdp: bool,
        /// Inject vink_shim.dll with virtual XInput gamepad hooks enabled at launch
        #[arg(long)]
        gamepad: bool,
        /// Where its keyboard and mouse come from. `shim` injects vink_shim.dll and gives the app its own, so it needs no focus and several apps can be driven at once
        #[arg(long, value_enum, default_value_t)]
        input: crate::protocol::InputSource,
        /// Let a Steam game use the Steam client open on your desktop. Steam stays there
        #[arg(long)]
        steam: bool,
        /// Start another copy of an app that allows only one, as this instance (e.g. b). Injects vink_shim.dll
        #[arg(long, value_name = "NAME")]
        instance: Option<String>,
        /// With --instance: a mutex or other named object the app uses to find its other copies; * matches any text (repeatable)
        #[arg(long = "instance-object", value_name = "OBJECT", requires = "instance")]
        instance_objects: Vec<String>,
        /// With --instance: a folder it gets its own version of, such as {app_dir} or "{documents}/My Game". It reads the originals, and what it changes is kept apart (repeatable)
        #[arg(long = "instance-folder", value_name = "FOLDER", requires = "instance")]
        instance_folders: Vec<String>,
        /// Keep the process's stdout and stderr (read them with `vink logs --run`). The process gets no console window
        #[arg(long)]
        capture_output: bool,
        /// Label for the run, to find it later with `vink runs --label`
        #[arg(long)]
        label: Option<String>,
        /// A log file the app writes (repeatable): `vink logs --run` then shows only the lines this launch added
        #[arg(long = "log-file", value_name = "PATH")]
        log_files: Vec<String>,
        /// Run under vink's crash-forensics mini-debugger (minidump, module+offset). Off by default: a debugger changes how some apps behave
        #[arg(long)]
        crash_monitor: bool,
    },

    /// List the runs the agent launched, or show one: state, result, exit code and process tree. With --history, also the ones of earlier agents
    #[command(args_conflicts_with_subcommands = true)]
    Runs {
        #[command(subcommand)]
        action: Option<RunsCommand>,
        /// Show only this run, from the agent or from the history
        #[arg(long = "run", value_name = "RUN_ID", conflicts_with_all = ["label", "history"])]
        run: Option<String>,
        /// Show only runs with this label
        #[arg(long)]
        label: Option<String>,
        /// Add the runs the agent no longer has, newest last. It works without an agent
        #[arg(long)]
        history: bool,
        /// With --history: show only this many, the newest ones
        #[arg(long, value_name = "N", requires = "history", default_value_t = crate::history::DEFAULT_SHOWN)]
        limit: usize,
    },

    /// Terminate a process, or every process of a run, inside the Child Session
    #[command(group(clap::ArgGroup::new("kill_what").required(true).multiple(true).args(["pid", "process", "run", "profile"])))]
    Kill {
        #[arg(long, conflicts_with = "process")]
        pid: Option<u32>,
        /// Every process with this name, of any copy
        #[arg(long)]
        process: Option<String>,
        /// Terminate every process of this run (and nothing else)
        #[arg(long = "run", value_name = "RUN_ID", conflicts_with_all = ["pid", "process"])]
        run: Option<String>,
        /// Profile whose copy to terminate: the only one that runs, or the unnamed one. With --pid, --process or --run, only gives the port of its agent
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: terminate this named copy (e.g. b)
        #[arg(long, value_name = "NAME", requires = "profile", conflicts_with_all = ["run", "pid", "process"])]
        instance: Option<String>,
        /// With --profile: terminate every copy of it, named or not
        #[arg(long, requires = "profile", conflicts_with_all = ["run", "pid", "process", "instance"])]
        all: bool,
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

    /// Check if a process is still running (or get its exit code if it exited/crashed). For runs, use `vink runs`
    ProcessStatus {
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: inspect the running copy launched as this instance (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Show status of this run (from `vink launch` or `vink run`)
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
        #[arg(long, conflicts_with_all = ["run", "instance"])]
        pid: Option<u32>,
        #[arg(long, conflicts_with_all = ["run", "instance"])]
        process: Option<String>,
    },

    /// List windows inside the Child Session (with run_id and run_label when owned by a known run)
    Windows {
        #[arg(long)]
        all: bool,
    },

    /// Wait for a window to appear (or disappear with --gone) inside the Child Session
    WaitWindow {
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: wait on the running copy launched as this instance (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Only consider windows belonging to this run (from `vink launch` or `vink run`)
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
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

    /// Wait until a window (or the screen) settles, changes or shows something.
    /// Exits with an error when the timeout passes first
    WaitVisual {
        /// stable: nothing changes for --quiet-ms; changed: it differs from the start;
        /// non-black: it shows something, not just one flat color (black or an unpainted white)
        condition: crate::protocol::VisualCondition,
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: wait on the running copy launched as this instance (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Only consider windows belonging to this run (from `vink launch` or `vink run`)
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
        #[arg(long)]
        process: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        hwnd: Option<isize>,
        /// For stable: how long nothing may change
        #[arg(long, default_value_t = 500)]
        quiet_ms: u64,
        /// Share of pixels (0-1) that must differ to count as a change
        /// (default 0.005 for stable, 0.0002 for changed)
        #[arg(long)]
        threshold: Option<f64>,
        #[arg(long, default_value_t = 15000)]
        timeout_ms: u64,
    },

    /// Stream events from the Child Session as JSON lines: windows shown, closed and
    /// focused, run processes exiting, new log lines, the screen settling
    Events {
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: filter to the running copy launched as this instance (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Only windows and processes of this process (and the window --quiet-ms watches)
        #[arg(long)]
        process: Option<String>,
        /// Only windows whose title contains this
        #[arg(long)]
        title: Option<String>,
        /// Only window, foreground, process and screen events of this run
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
        /// Kinds to stream; default window, foreground and process, plus log and screen
        /// when --log or --quiet-ms is given
        #[arg(long = "kind", value_enum)]
        kinds: Vec<crate::protocol::EventKind>,
        /// Only events of this type, such as window_shown or screen_stable (repeatable)
        #[arg(long = "type", value_enum)]
        types: Vec<crate::events::EventType>,
        /// Stream new lines of this file (repeatable)
        #[arg(long = "log")]
        logs: Vec<String>,
        /// Only log lines containing this
        #[arg(long)]
        contains: Option<String>,
        /// Report the screen (or the --process/--title window) stable after this long unchanged
        #[arg(long)]
        quiet_ms: Option<u64>,
        /// First replay the kept window and process events after this event seq
        #[arg(long)]
        after: Option<u64>,
        /// Stop after this many events
        #[arg(long)]
        count: Option<usize>,
        /// Stop after this long; with --count, fail when fewer events came
        #[arg(long)]
        timeout_ms: Option<u64>,
    },

    /// Say who controls an app, the agent or a person at a live view, or give it back to the agent
    ///
    /// The first click or key of a person in `vink view --control` takes control of that app: input from commands and MCP tools is refused, and what was queued or half done is cancelled, until the person gives it back. Without a target, `status` lists the apps that a person controls.
    Control {
        #[arg(value_enum, default_value_t = crate::protocol::ControlAction::Status)]
        action: crate::protocol::ControlAction,
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: the running copy launched as this instance (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// The app of this run (from `vink launch` or `vink run`)
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
        #[arg(long)]
        pid: Option<u32>,
        #[arg(long)]
        hwnd: Option<isize>,
        #[arg(long)]
        process: Option<String>,
        #[arg(long)]
        title: Option<String>,
        /// With `status`: wait up to this long for the person to give control back, and fail if they do not
        #[arg(long, value_name = "MS", default_value_t = 0)]
        wait: u64,
    },

    /// Focus a window inside the Child Session
    Focus {
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: act on the running copy launched as this instance (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Only consider windows belonging to this run (from `vink launch` or `vink run`)
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
        #[arg(long)]
        hwnd: Option<isize>,
        #[arg(long)]
        process: Option<String>,
        #[arg(long)]
        title: Option<String>,
    },

    /// Capture a screenshot from inside the Child Session (Windows.Graphics.Capture, with PrintWindow / GDI / DXGI fallbacks)
    Screenshot {
        /// Output path; a .jpg or .jpeg extension selects JPEG
        #[arg(short, long, default_value = "frame.png")]
        out: String,
        /// Optional profile name/path (uses target_process, client_area, and max_width defaults)
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: capture the running copy launched as this instance (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Only consider windows belonging to this run (from `vink launch` or `vink run`)
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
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
        /// Image format (default: from the --out extension, else png)
        #[arg(long, value_enum)]
        format: Option<ImageFormat>,
        /// JPEG quality, 1-100
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=100))]
        quality: Option<u8>,
        /// An earlier frame id of the same target: if nothing was drawn since,
        /// report `unchanged` and write no file
        #[arg(long, value_name = "ID")]
        since_frame: Option<String>,
    },

    /// Send hardware scancode key presses to the Child Session (game-compatible)
    Key {
        /// Keys or combos to press in sequence (e.g. Return Down Down Return Alt+Return)
        #[arg(required = true)]
        keys: Vec<String>,
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: act on the running copy launched as this instance (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Focus a window belonging to this run before sending keys
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
        /// How long to hold each key down in ms (games need ~60-100ms)
        #[arg(long, default_value_t = 80)]
        hold_ms: u64,
        /// Delay between consecutive keys in ms
        #[arg(long, default_value_t = 80)]
        delay_ms: u64,
        /// Optional process name to focus before sending keys
        #[arg(long)]
        process: Option<String>,
        /// A frame id from `vink screenshot`: its window gets the input, which is
        /// refused (stale_frame) if that window changed or something is in front
        #[arg(long = "frame", value_name = "ID")]
        frame: Option<String>,
    },

    /// Type Unicode text into the Child Session (for search boxes, forms, terminals)
    Type {
        /// Text string to type
        text: String,
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: act on the running copy launched as this instance (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Focus a window belonging to this run before typing
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
        #[arg(long, default_value_t = 20)]
        hold_ms: u64,
        #[arg(long, default_value_t = 25)]
        delay_ms: u64,
        /// Optional process name to focus before typing
        #[arg(long)]
        process: Option<String>,
        /// A frame id from `vink screenshot`: its window gets the input, which is
        /// refused (stale_frame) if that window changed or something is in front
        #[arg(long = "frame", value_name = "ID")]
        frame: Option<String>,
    },

    /// Move the mouse cursor inside the Child Session without clicking (useful for UI hovers)
    MouseMove {
        x: i32,
        y: i32,
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: act on the running copy launched as this instance (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Only consider windows belonging to this run (from `vink launch` or `vink run`)
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
        #[arg(long)]
        process: Option<String>,
        #[arg(long)]
        hwnd: Option<isize>,
        /// Interpret x,y relative to the window's client area (matches `screenshot --client-area`)
        #[arg(long)]
        client_area: bool,
        /// A frame id from `vink screenshot`: x/y are pixels of that image, and
        /// the input is refused (stale_frame) if the window changed since
        #[arg(long = "frame", value_name = "ID")]
        frame: Option<String>,
    },

    /// Send a mouse click inside the Child Session
    Click {
        x: i32,
        y: i32,
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: act on the running copy launched as this instance (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Only consider windows belonging to this run (from `vink launch` or `vink run`)
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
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
        /// A frame id from `vink screenshot`: x/y are pixels of that image, and
        /// the input is refused (stale_frame) if the window changed since
        #[arg(long = "frame", value_name = "ID")]
        frame: Option<String>,
    },

    /// Drag the mouse from (x1, y1) to (x2, y2) smoothly inside the Child Session
    Drag {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: act on the running copy launched as this instance (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Only consider windows belonging to this run (from `vink launch` or `vink run`)
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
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
        /// A frame id from `vink screenshot`: x/y are pixels of that image, and
        /// the input is refused (stale_frame) if the window changed since
        #[arg(long = "frame", value_name = "ID")]
        frame: Option<String>,
    },

    /// Scroll the mouse wheel inside the Child Session (positive = up/right, negative = down/left)
    Scroll {
        /// Number of wheel detents (e.g. -3 to scroll down, 3 to scroll up)
        #[arg(allow_hyphen_values = true)]
        delta: i32,
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: act on the running copy launched as this instance (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Only consider windows belonging to this run (from `vink launch` or `vink run`)
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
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
        /// A frame id from `vink screenshot`: x/y are pixels of that image, and
        /// the input is refused (stale_frame) if the window changed since
        #[arg(long = "frame", value_name = "ID")]
        frame: Option<String>,
    },

    /// List a window's controls (UI Automation): names, types and click points
    UiTree {
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: act on the running copy launched as this instance (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Only consider windows belonging to this run (from `vink launch` or `vink run`)
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
        #[arg(long)]
        process: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        hwnd: Option<isize>,
        /// Only controls whose name contains this text
        #[arg(long)]
        name: Option<String>,
        /// Only controls of this type (button, edit, menu_item, check_box, ...)
        #[arg(long = "type")]
        control_type: Option<String>,
        #[arg(long, default_value_t = 12)]
        depth: u32,
        #[arg(long, default_value_t = 300)]
        max: usize,
    },

    /// Act on a control by name (UI Automation): invoke a button, toggle a check box, set a text box
    UiAct {
        /// Control name (contains, case-insensitive; see --exact)
        #[arg(long)]
        name: Option<String>,
        /// Control type (button, edit, menu_item, check_box, ...)
        #[arg(long = "type")]
        control_type: Option<String>,
        /// Name must match exactly (still case-insensitive)
        #[arg(long)]
        exact: bool,
        #[arg(long, value_enum, default_value_t = crate::uia::UiAction::Invoke)]
        action: crate::uia::UiAction,
        /// Text for --action set-value
        #[arg(long)]
        value: Option<String>,
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: act on the running copy launched as this instance (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Only consider windows belonging to this run (from `vink launch` or `vink run`)
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
        #[arg(long)]
        process: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        hwnd: Option<isize>,
    },

    /// Read the text in a window or screenshot with Windows OCR; with --find, print where a text is so you can click it
    Ocr {
        /// Read this PNG instead of capturing the session
        #[arg(long)]
        image: Option<std::path::PathBuf>,
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: capture the running copy launched as this instance (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Only consider windows belonging to this run (from `vink launch` or `vink run`)
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
        #[arg(long)]
        process: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        hwnd: Option<isize>,
        /// Capture only the client area (coordinates then match `vink click --client-area`)
        #[arg(long)]
        client_area: bool,
        /// OCR language tag such as en-US (default: your Windows display languages)
        #[arg(long)]
        lang: Option<String>,
        /// Text to look for (case-insensitive, whole words)
        #[arg(long)]
        find: Option<String>,
    },

    /// Run scenario files (TOML) against the Child Session; exits with 1 if any fails, and with 2 if the [limits] of one could not be checked
    Test {
        /// Scenario files or folders of *.toml scenarios
        #[arg(required = true)]
        paths: Vec<std::path::PathBuf>,
        /// Write a JUnit XML report here
        #[arg(long)]
        junit: Option<std::path::PathBuf>,
        /// Folder for failure frames, screenshots and diff images
        #[arg(long, default_value = "vink-artifacts")]
        artifacts: std::path::PathBuf,
        /// Replace baselines with the current screen instead of comparing
        #[arg(long)]
        update_baselines: bool,
    },

    /// Record the requests sent to the agent (from the CLI or MCP clients) to a JSONL file
    Record {
        #[command(subcommand)]
        action: RecordCommand,
    },

    /// Do a recording's steps again on the new runs and windows of the same apps, stopping at the first difference
    ///
    /// Each step waits for its window, control and checks instead of for its recorded time.
    /// Recordings made before vink noted runs and windows are sent at their recorded times.
    Replay {
        file: std::path::PathBuf,
        /// Also keep the recorded pauses; 2 plays them twice as fast, 0 sends each step as soon as its conditions hold
        #[arg(long, value_name = "FACTOR")]
        speed: Option<f64>,
        /// Skip a step that fails or cannot be tied to its app, and go on with the next
        #[arg(long)]
        keep_going: bool,
        /// Send to this agent instance instead of the recorded one
        #[arg(long = "to-port")]
        to_port: Option<u16>,
        /// Longest wait for each window, control and check (default: the recording's, else 15000)
        #[arg(long, value_name = "MS")]
        timeout_ms: Option<u64>,
        /// How long a window must stay unchanged before the next input, waiting at most the recorded pause; 0 turns it off
        #[arg(long, value_name = "MS", default_value_t = crate::replay::DEFAULT_SETTLE_MS)]
        settle_ms: u64,
        /// Pixels a side a window may differ from its recorded size before a click in it counts as a difference
        #[arg(long, value_name = "PX", default_value_t = crate::replay::DEFAULT_SIZE_TOLERANCE)]
        size_tolerance: u32,
        /// Use this running run for a recorded one, named by its recorded id or label (repeatable)
        #[arg(long = "link", value_name = "RECORDED=RUN_ID", value_parser = crate::replay::parse_link)]
        links: Vec<(String, String)>,
        /// Accept an app's only window even if its title is not the recorded one
        #[arg(long)]
        any_title: bool,
        /// Also send steps that name no app, or only an id or handle of the recorded session, exactly as recorded
        #[arg(long)]
        allow_unlinked: bool,
    },

    /// Compare two PNG screenshots pixel by pixel; exits with code 1 when more than --max-ratio of the pixels changed
    Diff {
        /// Expected (baseline) image
        expected: std::path::PathBuf,
        /// Actual image
        actual: std::path::PathBuf,
        /// Largest per-channel difference (0-255) still counted as equal
        #[arg(long, default_value_t = 8)]
        threshold: u8,
        /// Region to ignore, as x,y,width,height (repeatable)
        #[arg(long, value_name = "X,Y,W,H")]
        mask: Vec<crate::imagediff::Rect>,
        /// Largest share of changed pixels (0.0-1.0) that still counts as a match
        #[arg(long, default_value_t = 0.0)]
        max_ratio: f64,
        /// Write an image with the changed pixels in red
        #[arg(long)]
        out: Option<std::path::PathBuf>,
    },

    /// Start the Model Context Protocol (MCP) server over stdio for AI agents (T3 Code, Claude, Codex, etc.)
    Mcp,

    /// Opt-in local usage metrics: command names, results and durations, kept in %LOCALAPPDATA%\vink and never sent anywhere
    Metrics {
        #[arg(value_enum, default_value_t = MetricsAction::Show)]
        action: MetricsAction,
    },

    /// Open and keep alive the Windows Child Session using MsTscAx (foreground host process)
    #[command(hide = true)]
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
        /// Let Windows start the user's startup programs in the session
        #[arg(long)]
        startup_apps: bool,
        /// Do NOT set StartProgram to auto-launch vink agent (boots full desktop instead)
        #[arg(long)]
        no_start_agent: bool,
        /// Custom StartProgram command to launch inside the Child Session
        #[arg(long)]
        shell: Option<String>,
        /// How often to connect again by itself after losing the session
        #[arg(long, default_value_t = crate::profile::default_reconnect_attempts())]
        reconnect_attempts: u32,
        /// Start the host as a process of its own, print its PID and exit
        #[arg(long)]
        detach: bool,
    },

    /// Run the automation daemon INSIDE the Child Session
    #[command(hide = true)]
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
        /// Run the agent as a child process and restart it if it crashes
        #[arg(long)]
        supervise: bool,
    },

    /// Press and hold hardware scancode keys with an automatic release lease (game movement/sprint/aim)
    KeyDown {
        /// Keys or combos to hold down (e.g. W Shift)
        #[arg(required = true)]
        keys: Vec<String>,
        /// Auto-release lease in ms if `vink key-up` is not called (100..=60000)
        #[arg(long, default_value_t = 5000)]
        lease_ms: u64,
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: act on the running copy launched as this instance (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Focus a window belonging to this run before holding keys
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
        #[arg(long)]
        process: Option<String>,
        #[arg(long = "frame", value_name = "ID")]
        frame: Option<String>,
    },

    /// Release held keys (omit keys to release every currently held key)
    KeyUp {
        /// Keys to release; leave empty to release all held keys
        keys: Vec<String>,
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: select the running copy launched as this instance (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Run id (from `vink launch` or `vink run`)
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
    },

    /// Move the mouse by a relative delta (MOUSEEVENTF_MOVE without ABSOLUTE), for 3D game cameras
    MouseMoveRelative {
        /// Horizontal delta in counts (negative = left, positive = right)
        #[arg(allow_hyphen_values = true)]
        dx: i32,
        /// Vertical delta in counts (negative = up, positive = down)
        #[arg(allow_hyphen_values = true)]
        dy: i32,
        /// Split the movement into this many steps (default 1)
        #[arg(long, default_value_t = 1)]
        steps: u32,
        /// Spread multi-step movement over this many milliseconds
        #[arg(long, default_value_t = 0)]
        duration_ms: u64,
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: act on the running copy launched as this instance (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Focus a window belonging to this run before moving
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
        #[arg(long)]
        process: Option<String>,
        #[arg(long = "frame", value_name = "ID")]
        frame: Option<String>,
    },

    /// Drive a virtual XInput gamepad for a target app inside the Child Session (buttons, sticks, triggers, sequences)
    Gamepad {
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: drive the running copy launched as this instance (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Only consider processes/windows belonging to this run (from `vink launch` or `vink run`)
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
        #[arg(long)]
        process: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        hwnd: Option<isize>,
        #[arg(long)]
        pid: Option<u32>,
        /// Controller slot 0..=3 (default 0)
        #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u8).range(0..=3))]
        slot: u8,
        /// Buttons to press (comma-separated or repeatable: a, b, x, y, lb, rb, ls, rs, start, back, guide, dpad_up/down/left/right)
        #[arg(long, value_delimiter = ',')]
        buttons: Vec<String>,
        /// Left stick X axis (-1.0..=1.0)
        #[arg(long, allow_hyphen_values = true)]
        lx: Option<f32>,
        /// Left stick Y axis (-1.0..=1.0)
        #[arg(long, allow_hyphen_values = true)]
        ly: Option<f32>,
        /// Right stick X axis (-1.0..=1.0)
        #[arg(long, allow_hyphen_values = true)]
        rx: Option<f32>,
        /// Right stick Y axis (-1.0..=1.0)
        #[arg(long, allow_hyphen_values = true)]
        ry: Option<f32>,
        /// Left trigger (0.0..=1.0)
        #[arg(long)]
        lt: Option<f32>,
        /// Right trigger (0.0..=1.0)
        #[arg(long)]
        rt: Option<f32>,
        /// How long to hold the input in ms (default 100)
        #[arg(long, default_value_t = 100)]
        hold_ms: u64,
        /// Neutral pause in ms between steps in a sequence (default 60)
        #[arg(long, default_value_t = 60)]
        delay_ms: u64,
        /// JSON array of gamepad steps (or @file.json), e.g. '[{"buttons":["dpad_down"]},{"buttons":["a"],"hold_ms":120}]'
        #[arg(long, value_name = "JSON")]
        sequence: Option<String>,
        /// Keep the final state held until --lease-ms expires (or until --reset / --disconnect)
        #[arg(long)]
        hold: bool,
        /// Auto-reset lease in ms when --hold is used (100..=60000, default 5000)
        #[arg(long, default_value_t = 5000)]
        lease_ms: u64,
        /// Reset the virtual slot to neutral (connected, zeroed buttons and axes)
        #[arg(long, conflicts_with = "disconnect")]
        reset: bool,
        /// Disconnect the virtual controller in this slot
        #[arg(long)]
        disconnect: bool,
    },

    /// Summarize a run's health: alive, hung, crashed (minidump + module+offset), FPS, VRAM, last lines and last frame
    Health {
        /// Run id returned by launch or run (defaults to newest run, or newest run of --profile)
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
        /// Profile name or path: the newest run of its unnamed copy, or of the only named one
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: the newest run of this named copy (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Trailing lines per output stream and log file
        #[arg(long, default_value_t = 20)]
        tail: usize,
        /// Save the last frame (pre-crash frame if crashed, else live frame) to this image file
        #[arg(long, value_name = "PATH")]
        out: Option<String>,
        /// Optional max width when saving --out
        #[arg(long)]
        max_width: Option<u32>,
    },

    /// Measure a profile (or an open run) and export FPS, 1% low, frame times and VRAM as JSON. Checks the [limits] of the profile
    ///
    /// Exit code: 0 within the limits (or no limits), 1 over a limit, 2 if it cannot tell or could not measure.
    #[command(group(clap::ArgGroup::new("bench_what").required(true).args(["profile", "run"])))]
    Bench {
        /// Profile name or path to launch and benchmark
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: start and measure this named copy; the others stay open (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Existing run id to benchmark without launching or stopping it
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
        /// How many times to start the app and measure it, one after the other. Default: what the profile's [limits] say (5), or 1 without limits
        #[arg(short = 'n', long, value_parser = clap::value_parser!(u32).range(1..=crate::limits::MOST_TIMES as i64), conflicts_with = "run")]
        times: Option<u32>,
        /// How long each measurement takes, in seconds [default: the profile's [limits], or 10]
        #[arg(short = 'd', long)]
        seconds: Option<u64>,
        /// Seconds to wait before each measurement [default: the profile's [limits], or 2]
        #[arg(long)]
        warmup: Option<u64>,
        /// Run the profile's [[deploy]] steps before launching
        #[arg(long)]
        deploy: bool,
        /// Like --deploy, but copy files even if unchanged
        #[arg(long)]
        force_deploy: bool,
        /// Leave the launched profile running after the benchmark finishes
        #[arg(long)]
        keep_running: bool,
        /// Write the benchmark JSON report to this file
        #[arg(short, long, value_name = "JSON")]
        out: Option<std::path::PathBuf>,
        /// Compare against a previous benchmark JSON file to compute FPS and VRAM deltas
        #[arg(long, value_name = "BASELINE_JSON")]
        compare: Option<std::path::PathBuf>,
    },

    /// Save, restore, list or remove the saved states of an instance: its saves, settings and caches ([state] paths)
    State {
        #[command(subcommand)]
        action: StateCommand,
    },

    /// Keep complete, checked copies of what a profile deploys, and choose which one an instance uses
    Generation {
        #[command(subcommand)]
        action: GenerationCommand,
    },

    /// Share a recorded run as one file that somebody else can do again, and do theirs here
    Case {
        #[command(subcommand)]
        action: CaseCommand,
    },

    /// Write a page that anybody can open, offline and without vink: what failed in a case, at which step, and whether other builds still fail
    Report {
        /// The file of the case, or the id of one that was imported
        case: String,
        /// Also put in this result: the output of `vink case run --output json` saved to a file, the summary.json that `vink repeat` keeps, the report.json of `vink shadow`, or a file of `vink bench --out`. The report calls it by the name of its file, or of the folder of a summary.json or report.json (repeatable)
        #[arg(long, value_name = "FILE")]
        with: Vec<std::path::PathBuf>,
        /// Page to write (HTML)
        #[arg(long, value_name = "FILE")]
        out: std::path::PathBuf,
        /// Also write the same content as JSON
        #[arg(long, value_name = "FILE")]
        json: Option<std::path::PathBuf>,
        /// Leave out every picture
        #[arg(long)]
        no_pictures: bool,
        /// Replace the files if they exist
        #[arg(long)]
        force: bool,
        /// Most the case may unpack to
        #[arg(long, value_name = "MB", default_value_t = crate::case::DEFAULT_MAX_MB)]
        max_mb: u64,
    },

    /// List or remove per-instance file stores (%LOCALAPPDATA%\vink\instances)
    Instances {
        /// Warn when total store size exceeds this limit in MiB (0 disables)
        #[arg(long, env = "VINK_INSTANCES_WARN_MB", value_name = "MB")]
        warn_mb: Option<u64>,
        #[command(subcommand)]
        action: Option<InstancesCommand>,
    },

    /// Compare two running copies side by side: screenshots, pixel diff, health, FPS/VRAM deltas, and one-sided log errors
    Compare {
        /// Profile name or path (with one --instance: unnamed vs named; with two --instance: a vs b; optional with --run for capture defaults)
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: instance name(s) to compare (pass once for unnamed vs named, or twice for a vs b)
        #[arg(long = "instance", value_name = "NAME")]
        instances: Vec<String>,
        /// Two run ids to compare (from `vink launch` or `vink run`), with or without --profile
        #[arg(long = "run", value_name = "RUN_ID")]
        runs: Vec<String>,
        /// Sample FPS and VRAM over this many seconds before reporting (0 = instantaneous health snapshot)
        #[arg(short = 'd', long, default_value_t = 0)]
        seconds: u64,
        /// Trailing lines per output stream and log file inspected for error lines
        #[arg(long, default_value_t = 20)]
        tail: usize,
        /// Numbers only: skip window capture, pixel comparison, and side-by-side image
        #[arg(long, conflicts_with_all = ["out", "highlight"])]
        no_image: bool,
        /// Write the side-by-side image here (a .jpg/.jpeg extension selects JPEG)
        #[arg(short, long, value_name = "PATH")]
        out: Option<String>,
        /// Include a third panel highlighting changed pixels in red when window sizes match
        #[arg(long)]
        highlight: bool,
        /// Largest per-channel difference (0-255) still counted as equal
        #[arg(long, default_value_t = 8)]
        threshold: u8,
        /// Region to ignore during pixel comparison, as x,y,width,height (repeatable)
        #[arg(long, value_name = "X,Y,W,H")]
        mask: Vec<crate::imagediff::Rect>,
        /// Largest share of changed pixels (0.0-1.0) that still counts as a visual match
        #[arg(long, default_value_t = 0.0)]
        max_ratio: f64,
        /// Capture only each window's client area (excludes Windows titlebar/borders)
        #[arg(long)]
        client_area: bool,
        /// Downscale the saved side-by-side image proportionally to at most this width in pixels
        #[arg(long)]
        max_width: Option<u32>,
        #[arg(long, value_enum, default_value_t = CaptureMethod::Auto)]
        method: CaptureMethod,
        /// Image format for --out (default: from the --out extension, else png)
        #[arg(long, value_enum)]
        format: Option<ImageFormat>,
        /// JPEG quality, 1-100
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=100))]
        quality: Option<u8>,
    },

    /// Do a case several times, each from the same start, and count how each one went: to know how often a failure comes, or whether a fix holds
    ///
    /// Each attempt is a `vink case run`. One that could not be done here, for example because there is no session, is reported apart and is in no rate. Exits with 0 when every attempt did what --expect says, 1 when some did not, and 2 when some could not be done or the command itself failed.
    Repeat(Box<RepeatArgs>),

    /// Find the first generation of an app that fails: it does a case with one after another, and halves what is left each time
    ///
    /// Each attempt is a `vink case run` with another generation. One that fails makes a generation bad; a good one has to go well as many times as it takes for the failure to show. Both ends are tried first, and the last good one and the first bad one are tried again at the end. Exits with 0 when it was found, 1 when the attempts do not say which one it is, and 2 when they could not be done or the command itself failed.
    Bisect(Box<BisectArgs>),

    /// Experimental: do the steps of a recording in two running copies at once, and find the first one after which they differ
    ///
    /// Both copies need a keyboard and mouse of their own (`--input shim`). Exits with 0 when they are the same, 1 when they differ and 2 when that cannot be told. Ctrl+C lets go of everything both hold.
    Shadow(Box<crate::shadow::Options>),

    /// Watch app windows of the Child Session live, in a window on your desktop. With --control, your mouse and keyboard drive them
    ///
    /// One target fills the window; several share it in a grid. It ends when you close the window or when every app closed.
    View {
        /// Profile to watch (repeatable)
        #[arg(short = 'P', long = "profile", value_name = "PROFILE")]
        profiles: Vec<String>,
        /// With one --profile: the copies to watch (repeatable)
        #[arg(long = "instance", value_name = "NAME", requires = "profiles")]
        instances: Vec<String>,
        /// Run to watch, from `vink run`, `vink launch` or `vink runs` (repeatable)
        #[arg(long = "run", value_name = "RUN_ID")]
        runs: Vec<String>,
        /// Window to watch, from `vink windows` (repeatable)
        #[arg(long = "hwnd", value_name = "HWND")]
        hwnds: Vec<isize>,
        /// Most frames per second to ask for; a window that does not change sends none
        #[arg(long, default_value_t = crate::view::layout::DEFAULT_FPS, value_parser = clap::value_parser!(u32).range(1..=60))]
        fps: u32,
        /// Downscale each app's image to at most this width in pixels, to send less
        #[arg(long)]
        max_width: Option<u32>,
        /// Also show each app's own title bar and borders
        #[arg(long)]
        window_frame: bool,
        /// How images travel from the session: JPEG is lighter, PNG is exact
        #[arg(long, value_enum, default_value_t = ImageFormat::Jpeg)]
        format: ImageFormat,
        /// JPEG quality, 1-100
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=100))]
        quality: Option<u8>,
        /// Capture the window with WGC or PrintWindow. Auto tries WGC first
        #[arg(long, value_enum, default_value_t = crate::view::ViewCaptureMethod::Auto)]
        method: crate::view::ViewCaptureMethod,
        /// Send your mouse and keyboard to the app while the view is in front; with several, to the one you click. The menu of the view's title bar turns it on and off too
        #[arg(long)]
        control: bool,
        /// When to keep the mouse and send its movement instead of its position, for games with a camera
        #[arg(long, value_enum, default_value_t = crate::view::control::PointerMode::Auto)]
        pointer: crate::view::control::PointerMode,
        /// Keys that give you the mouse back, or capture it
        #[arg(long, value_name = "KEYS", default_value = crate::view::control::DEFAULT_RELEASE_KEY)]
        release_key: crate::view::control::Shortcut,
        /// Start with the details panel shown over each app: its window title, run, who has control and the view's keys
        #[arg(long)]
        details: bool,
        /// Keys that show or hide the details panel
        #[arg(long, value_name = "KEYS", default_value = crate::view::control::DEFAULT_DETAILS_KEY)]
        details_key: crate::view::control::Shortcut,
        /// Your first click or key takes control of the app from the agent, until you give it back in the menu of the view's title bar or close the view. If the view hangs, the agent gets it back after this many ms (1000..=600000). 0 shares the app with the agent
        #[arg(long, value_name = "MS", default_value_t = crate::turns::DEFAULT_LEASE_MS, value_parser = parse_control_lease)]
        control_lease: u64,
        #[command(flatten)]
        record: ViewRecordArgs,
    },
}

/// Recording what a person does at a view (`view/record.rs`).
#[derive(clap::Args)]
pub struct ViewRecordArgs {
    /// Let you record what you do in the app to FILE, for `vink replay`. It only starts when you choose Record > Start recording in the menu of the view's title bar
    #[arg(
        long,
        value_name = "FILE",
        requires = "control",
        conflicts_with = "window_frame"
    )]
    record: Option<std::path::PathBuf>,
    /// With --record: overwrite FILE if it exists
    #[arg(long, requires = "record")]
    force: bool,
    /// What to do with the keys that make text. The Record menu changes it too
    #[arg(long, value_enum, requires = "record", default_value_t = crate::view::record::steps::Typing::Hide)]
    record_typing: crate::view::record::steps::Typing,
}

impl From<ViewRecordArgs> for crate::view::record::RecordOptions {
    fn from(a: ViewRecordArgs) -> Self {
        Self {
            file: a.record,
            force: a.force,
            typing: a.record_typing,
        }
    }
}

fn parse_control_lease(text: &str) -> Result<u64, String> {
    use crate::turns::{MAX_LEASE_MS, MIN_LEASE_MS};
    match text.parse() {
        Ok(ms) if ms == 0 || (MIN_LEASE_MS..=MAX_LEASE_MS).contains(&ms) => Ok(ms),
        _ => Err(format!("use 0, or {MIN_LEASE_MS} to {MAX_LEASE_MS}")),
    }
}

#[derive(Subcommand)]
pub enum ClipboardCommand {
    /// Print the clipboard's text (and image size)
    Get {
        /// Also save its image to this PNG file
        #[arg(long, value_name = "PNG")]
        image: Option<String>,
    },
    /// Replace the clipboard's contents
    Set {
        /// Text to copy
        text: Option<String>,
        /// Copy the text of this file instead
        #[arg(long, value_name = "PATH", conflicts_with = "text")]
        file: Option<String>,
        /// Copy this PNG image (with text, both)
        #[arg(long, value_name = "PNG")]
        image: Option<String>,
        /// Then press Ctrl+V in the target window
        #[arg(long)]
        paste: bool,
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// With --profile: paste into the running copy launched as this instance (e.g. b)
        #[arg(
            long,
            value_name = "NAME",
            requires = "profile",
            conflicts_with = "run"
        )]
        instance: Option<String>,
        /// Paste into a window belonging to this run (from `vink launch` or `vink run`)
        #[arg(long = "run", value_name = "RUN_ID")]
        run: Option<String>,
        /// Window to paste into (focused first)
        #[arg(long)]
        process: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum ProfileCommand {
    /// List the profiles vink finds, in the order it looks for them
    List,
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

#[derive(Subcommand)]
pub enum AllowCommand {
    /// Allow profiles (their launch_exe, args and working_dir) or executables (no arguments). Run it again after the app updates
    Add {
        /// Profile names, .toml paths or .exe paths
        #[arg(required = true, value_name = "PROFILE_OR_EXE")]
        targets: Vec<String>,
        /// Also allow this named copy, with the profile's [instances] args (repeat it for more copies)
        #[arg(long, value_name = "NAME")]
        instance: Vec<String>,
    },
    /// Show the allowed apps and which ones changed since they were allowed
    List,
    /// Stop allowing profiles or executables
    Remove {
        /// Profile names, .toml paths or .exe paths
        #[arg(required = true, value_name = "PROFILE_OR_EXE")]
        targets: Vec<String>,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum AuthAction {
    Save,
    Clear,
    Status,
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum MetricsAction {
    /// Start recording command names, results and durations locally
    Enable,
    /// Stop recording (keeps the log)
    Disable,
    /// Summarize the log per command
    Show,
    /// Delete the log
    Clear,
}

#[derive(clap::Args)]
#[command(group(clap::ArgGroup::new("check").required(true).args(["text", "ui", "ui_type", "image", "state"]).multiple(true)))]
pub struct ExpectArgs {
    #[arg(short = 'P', long)]
    pub profile: Option<String>,
    /// With --profile: the running copy launched as this instance (e.g. b)
    #[arg(
        long,
        value_name = "NAME",
        requires = "profile",
        conflicts_with = "run"
    )]
    pub instance: Option<String>,
    /// Only consider windows belonging to this run
    #[arg(long = "run", value_name = "RUN_ID")]
    pub run: Option<String>,
    #[arg(long)]
    pub process: Option<String>,
    #[arg(long)]
    pub title: Option<String>,
    #[arg(long)]
    pub hwnd: Option<isize>,
    /// Text that OCR finds in the window
    #[arg(long, conflicts_with_all = ["ui", "ui_type", "image", "state"])]
    pub text: Option<String>,
    /// OCR language tag, such as en-US (default: your Windows languages)
    #[arg(long, requires = "text")]
    pub lang: Option<String>,
    /// Name (or part of it) of a UI Automation control
    #[arg(long, value_name = "NAME", conflicts_with_all = ["image", "state"])]
    pub ui: Option<String>,
    /// Type of the control, such as button or edit
    #[arg(long, value_name = "TYPE", conflicts_with_all = ["image", "state"])]
    pub ui_type: Option<String>,
    /// What the window shows now, saved as a PNG next to the recording
    #[arg(long, conflicts_with = "state")]
    pub image: bool,
    /// With --image: compare only the window's client area
    #[arg(long, requires = "image")]
    pub client_area: bool,
    /// With --image: largest per-channel difference (0-255) still counted as equal
    #[arg(long, requires = "image", default_value_t = crate::recorder::DEFAULT_THRESHOLD)]
    pub threshold: u8,
    /// With --image: largest share of changed pixels (0.0-1.0) that still counts as a match
    #[arg(long, requires = "image", default_value_t = crate::recorder::DEFAULT_MAX_RATIO)]
    pub max_ratio: f64,
    /// With --image: region to ignore, as x,y,width,height (repeatable)
    #[arg(long, value_name = "X,Y,W,H", requires = "image")]
    pub mask: Vec<crate::imagediff::Rect>,
    /// Health of the app's run
    #[arg(long, value_enum)]
    pub state: Option<crate::recorder::RunState>,
    /// Longest wait for it in a replay (default 15000)
    #[arg(long, value_name = "MS")]
    pub timeout_ms: Option<u64>,
}

#[derive(Subcommand)]
pub enum RecordCommand {
    /// Start recording to FILE
    Start {
        file: std::path::PathBuf,
        /// Overwrite FILE if it exists
        #[arg(long)]
        force: bool,
    },
    /// Add a check to the active recording: the replay waits until it holds before going on
    Expect(Box<ExpectArgs>),
    /// Stop the active recording
    Stop,
    /// Show whether a recording is active
    Status,
    /// Write a test for `vink test` from a recording, to read, change and keep
    ///
    /// The file is TOML, with the pictures it compares with next to it. Clicks are written by
    /// position unless --learn looks for what is under them. What the recording does not have,
    /// such as hidden text, becomes a step that fails until you write it.
    ToScenario {
        /// A recording made with `vink record` or `vink view`
        recording: std::path::PathBuf,
        /// Where to write the scenario (default: the recording's name with .toml)
        #[arg(long, short)]
        out: Option<std::path::PathBuf>,
        /// Do the steps again in the running session, as `vink replay` does, to find each click by its control, text or picture
        #[arg(long)]
        learn: bool,
        /// Profile of the recorded app, so that the test can start it
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// Also write texts, pictures and window titles that may show hidden text
        #[arg(long)]
        include_private: bool,
        /// Overwrite the scenario and its pictures if they exist
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
pub enum RunsCommand {
    /// Delete runs from the history, with the dumps, images and output kept of them. Runs that have not ended stay
    #[command(group(clap::ArgGroup::new("runs_rm_what").required(true).args(["runs", "older_than", "all"])))]
    Rm {
        /// The runs to delete
        #[arg(value_name = "RUN_ID")]
        runs: Vec<String>,
        /// Delete the runs that ended at least this many days ago
        #[arg(long, value_name = "DAYS")]
        older_than: Option<u64>,
        /// Delete every run
        #[arg(long)]
        all: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum InstancesCommand {
    /// List all per-instance file stores (default when no subcommand is given)
    List,
    /// Remove instance file stores (refuses to remove running instances)
    #[command(group(clap::ArgGroup::new("rm_what").required(true).args(["target", "all", "older_than"])))]
    Rm {
        /// Profile name, executable path, or app store key (e.g. fl27 or game-1a2b3c4d)
        #[arg(value_name = "PROFILE_OR_APP", conflicts_with_all = ["all", "older_than"])]
        target: Option<String>,
        /// Instance name to remove (e.g. b)
        #[arg(value_name = "INSTANCE", requires = "target", conflicts_with_all = ["all", "older_than"])]
        instance: Option<String>,
        /// Remove every stopped instance store
        #[arg(long, conflicts_with = "older_than")]
        all: bool,
        /// Remove stopped stores not used for at least this many days
        #[arg(long, value_name = "DAYS")]
        older_than: Option<u64>,
        /// Print what would be removed and how much space it would free without deleting anything
        #[arg(long)]
        dry_run: bool,
    },
    /// Launch a profile's app once, watch the files it writes, the named objects it creates and the registry keys it changes, and propose its [instances] block
    ///
    /// No copy of the app may be running. The app is stopped at the end, so
    /// what it writes when it closes counts too.
    Discover {
        /// Profile name (e.g. vlc) or path to a .toml profile
        #[arg(value_name = "PROFILE")]
        profile: String,
        /// How long to let the app run, counted from when its launch returned
        #[arg(long, value_name = "SECONDS", default_value_t = crate::discover::DEFAULT_SECONDS)]
        seconds: u64,
        /// Start the Child Session first if vink-agent is not running yet
        #[arg(long)]
        up: bool,
        /// Leave the app running at the end (what it writes when it closes is then not seen)
        #[arg(long)]
        keep_running: bool,
        /// How long the app gets to close by itself before it is ended
        #[arg(long, value_name = "MS", default_value_t = crate::discover::DEFAULT_GRACE_MS)]
        grace_ms: u64,
        /// Another folder to watch, proposed as a whole if the app writes in it: a full path or one starting with {app_dir}, {documents}, {appdata}, {localappdata}, {locallow}, {saved_games} or {user} (repeatable)
        #[arg(long = "root", value_name = "FOLDER")]
        roots: Vec<String>,
        /// Folder names to leave out wherever they are, such as a cache (e.g. "MyApp/Cache"; repeatable). vink's own folders, Temp and GPU shader caches are always left out
        #[arg(long = "skip", value_name = "FOLDER")]
        skips: Vec<String>,
        /// A named object never to propose; * matches any text (repeatable)
        #[arg(long = "ignore-object", value_name = "NAME")]
        ignore_objects: Vec<String>,
        /// Do not compare HKCU\Software before and after
        #[arg(long)]
        no_registry: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum StateCommand {
    /// Save what an instance has in its [state] paths under a name (%LOCALAPPDATA%\vink\states)
    Save {
        /// Name of the state (letters, digits, -, _ and .)
        name: String,
        /// Profile name (e.g. fl27) or path to a .toml profile
        #[arg(short = 'P', long)]
        profile: String,
        /// Instance to save it from (e.g. b)
        #[arg(long, value_name = "NAME")]
        instance: String,
        /// Replace a saved state with the same name
        #[arg(long)]
        force: bool,
    },
    /// Put a saved state back into a stopped instance. A state saved from one instance can go into another of the same app
    Restore {
        /// Name of the saved state
        name: String,
        /// Profile name (e.g. fl27) or path to a .toml profile
        #[arg(short = 'P', long)]
        profile: String,
        /// Instance to put it into (e.g. b)
        #[arg(long, value_name = "NAME")]
        instance: String,
    },
    /// List saved states, newest first, including those kept after a crash (failed-<run>)
    List {
        /// Only the states of this profile's app
        #[arg(short = 'P', long)]
        profile: Option<String>,
    },
    /// Remove a saved state
    Rm {
        /// Name of the saved state
        name: String,
        /// Profile name (e.g. fl27) or path to a .toml profile
        #[arg(short = 'P', long)]
        profile: String,
    },
}

/// Parses `NAME=VALUE`.
fn parse_env(s: &str) -> Result<(String, String), String> {
    match s.split_once('=') {
        Some((name, value)) if !name.trim().is_empty() => Ok((name.into(), value.into())),
        _ => Err(format!("expected NAME=VALUE, got '{s}'")),
    }
}

#[derive(clap::Args)]
pub struct RepeatArgs {
    /// Id of an imported case, or its start
    pub case: String,
    /// How many times
    #[arg(short = 'n', long, value_name = "N", default_value_t = crate::case::DEFAULT_TIMES, value_parser = clap::value_parser!(u32).range(1..))]
    pub times: u32,
    /// What each attempt should do: `same` as the case, or go well (`passed`), to check a fix
    #[arg(long, value_enum, default_value_t)]
    pub expect: crate::case::Expect,
    /// Stop at the first attempt that does not go well
    #[arg(long)]
    pub until_failure: bool,
    /// Give up after this many attempts in a row that could not be done here; 0 never gives up
    #[arg(long, value_name = "N", default_value_t = crate::case::DEFAULT_SETUP_FAILURES)]
    pub max_setup_failures: u32,
    /// Start no more attempts after this long; 0 sets no limit
    #[arg(long, value_name = "MS", default_value_t = 0)]
    pub max_ms: u64,
    /// Folder for the results (default: vink\repeat in the temporary folder). Each time gets a new one in it
    #[arg(long, value_name = "DIR")]
    pub out: Option<std::path::PathBuf>,
    /// Use this generation instead of the case's, to try a fix: an id or its start, an alias, or latest
    #[arg(long, value_name = "GENERATION")]
    pub generation: Option<String>,
    #[command(flatten)]
    pub how: CaseHow,
}

#[derive(clap::Args)]
pub struct BisectArgs {
    /// Id of an imported case, or its start
    pub case: String,
    /// A generation that does not fail: an id or its start, an alias, or latest
    #[arg(long, value_name = "GENERATION")]
    pub good: String,
    /// A later one that does (default: the one of the case)
    #[arg(long, value_name = "GENERATION")]
    pub bad: Option<String>,
    /// The ones between them, the oldest first (repeatable, or with commas; default: all that were made after the good one and before the bad one)
    #[arg(long, value_name = "GENERATION", value_delimiter = ',')]
    pub among: Vec<String>,
    /// How many times a generation has to go well, at least, to be good. It is more when the failure does not always come
    #[arg(short = 'n', long, value_name = "N", default_value_t = crate::case::DEFAULT_BISECT_TIMES, value_parser = clap::value_parser!(u32).range(1..))]
    pub times: u32,
    /// Give up when that would be more than this, or when the bad one did not fail in this many
    #[arg(long, value_name = "N", default_value_t = crate::case::DEFAULT_MAX_TIMES, value_parser = clap::value_parser!(u32).range(1..))]
    pub max_times: u32,
    /// Any failure makes a generation bad, not only the one of the case
    #[arg(long)]
    pub any_failure: bool,
    /// Try every generation, to see if the failure came more than once
    #[arg(long)]
    pub all: bool,
    /// Leave a generation after this many attempts in a row that could not be done here
    #[arg(long, value_name = "N", default_value_t = crate::case::DEFAULT_SETUP_FAILURES, value_parser = clap::value_parser!(u32).range(1..))]
    pub max_setup_failures: u32,
    /// Start no more attempts after this long; 0 sets no limit
    #[arg(long, value_name = "MS", default_value_t = 0)]
    pub max_ms: u64,
    /// Folder for the results (default: vink\bisect in the temporary folder). Each time gets a new one in it
    #[arg(long, value_name = "DIR")]
    pub out: Option<std::path::PathBuf>,
    #[command(flatten)]
    pub how: CaseHow,
}

/// How a case is done.
#[derive(clap::Args)]
pub struct CaseHow {
    /// Open the session first if there is none
    #[arg(long)]
    pub up: bool,
    /// Value for a variable that the case came without (repeatable)
    #[arg(long = "env", value_name = "NAME=VALUE", value_parser = parse_env)]
    pub env: Vec<(String, String)>,
    /// Run it even if the app here is another version
    #[arg(long)]
    pub allow_other_base: bool,
    /// Longest wait for each window, control and check, and for the end (default: the recording's, else 15000)
    #[arg(long, value_name = "MS")]
    pub timeout_ms: Option<u64>,
    /// Also keep the recorded pauses; 2 plays them twice as fast
    #[arg(long, value_name = "FACTOR")]
    pub speed: Option<f64>,
    /// How long a window must stay unchanged before the next input; 0 turns it off
    #[arg(long, value_name = "MS", default_value_t = crate::replay::DEFAULT_SETTLE_MS)]
    pub settle_ms: u64,
    /// Pixels a side a window may differ from its recorded size
    #[arg(long, value_name = "PX", default_value_t = crate::replay::DEFAULT_SIZE_TOLERANCE)]
    pub size_tolerance: u32,
    /// Accept the app's only window even if its title is not the recorded one
    #[arg(long)]
    pub any_title: bool,
    /// Also send steps that name no app, exactly as recorded
    #[arg(long)]
    pub allow_unlinked: bool,
}

#[derive(Subcommand)]
pub enum CaseCommand {
    /// Show everything a case would have, and write it once that is reviewed
    Export {
        /// The recording, made with `vink record start` before `vink run`
        recording: std::path::PathBuf,
        /// File to write (a ZIP)
        #[arg(long, value_name = "FILE")]
        out: std::path::PathBuf,
        /// Profile of the app (default: the one the run had)
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// Run to export (default: the last one that the recording starts)
        #[arg(long, value_name = "RUN_ID")]
        run: Option<String>,
        /// Also put in what may be private or large (repeatable)
        #[arg(long, value_name = "WHAT", value_delimiter = ',')]
        include: Vec<crate::case::Extra>,
        /// Leave out the last image before the crash
        #[arg(long)]
        no_frame: bool,
        /// Write it: the id that the same command showed, once you looked at what it has
        #[arg(long, value_name = "CASE_ID")]
        reviewed: Option<String>,
        /// Replace the file if it exists
        #[arg(long)]
        force: bool,
    },
    /// Show what a case has, without running anything
    Show {
        /// The file, or the id of a case that was imported
        case: String,
        /// Most the case may unpack to
        #[arg(long, value_name = "MB", default_value_t = crate::case::DEFAULT_MAX_MB)]
        max_mb: u64,
    },
    /// Check a case and the app installed here, and keep it (%LOCALAPPDATA%\vink\cases). Nothing in it runs
    Import {
        file: std::path::PathBuf,
        /// The app here, when it is not where the case had it
        #[arg(long, value_name = "PATH")]
        exe: Option<std::path::PathBuf>,
        /// Keep it even if the app here is another version
        #[arg(long)]
        allow_other_base: bool,
        /// Most the case may unpack to
        #[arg(long, value_name = "MB", default_value_t = crate::case::DEFAULT_MAX_MB)]
        max_mb: u64,
    },
    /// Say that you looked at a case and that its steps may be done on this computer
    Trust {
        /// Id of the case, or its start
        case: String,
        /// Take it back
        #[arg(long)]
        revoke: bool,
    },
    /// Do a case again, in an instance of its own, and say whether it ended the same; exits with 1 when it did not
    Run {
        /// Id of the case, or its start
        case: String,
        /// Leave the app open at the end
        #[arg(long)]
        keep_open: bool,
        /// Use this generation instead of the case's, to try a fix: an id or its start, an alias, or latest
        #[arg(long, value_name = "GENERATION")]
        generation: Option<String>,
        #[command(flatten)]
        how: CaseHow,
    },
    /// List the cases kept here
    List,
    /// Remove a case, and the saved state that came with it
    Rm {
        /// Id of the case, or its start
        case: String,
    },
}

#[derive(Subcommand)]
pub enum GenerationCommand {
    /// Run the profile's [[deploy]] steps into a new generation (%LOCALAPPDATA%\vink\generations), without touching any instance
    Create {
        /// Profile name (e.g. fl27) or path to a .toml profile
        #[arg(short = 'P', long)]
        profile: String,
        /// Also make this alias name it (e.g. stable)
        #[arg(long, value_name = "NAME")]
        alias: Option<String>,
    },
    /// Give a stopped instance the files of a generation. Its [state] paths stay as they are
    Use {
        /// Id or its start, alias, or latest
        generation: String,
        /// Profile name (e.g. fl27) or path to a .toml profile
        #[arg(short = 'P', long)]
        profile: String,
        /// Instance that gets it (e.g. b)
        #[arg(long, value_name = "NAME")]
        instance: String,
    },
    /// Give a stopped instance the generation it had before. Run it again to go further back
    Rollback {
        /// Profile name (e.g. fl27) or path to a .toml profile
        #[arg(short = 'P', long)]
        profile: String,
        /// Instance to take back (e.g. b)
        #[arg(long, value_name = "NAME")]
        instance: String,
    },
    /// List generations, the last one built first
    List {
        /// Only the generations of this profile's app
        #[arg(short = 'P', long)]
        profile: Option<String>,
    },
    /// Make an alias name a generation, such as stable
    Alias {
        /// The alias (letters, digits, -, _ and .)
        alias: String,
        /// Id or its start, another alias, or latest
        generation: String,
        /// Profile name (e.g. fl27) or path to a .toml profile
        #[arg(short = 'P', long)]
        profile: String,
    },
    /// Delete the generations that no instance, alias or saved state needs. The last one built stays
    Clean {
        /// Only the generations of this profile's app
        #[arg(short = 'P', long)]
        profile: Option<String>,
        /// Only the ones last built at least this many days ago
        #[arg(long, value_name = "DAYS")]
        older_than: Option<u64>,
        /// How many of the last ones built to keep for each app [default: 1]
        #[arg(long, value_name = "N")]
        keep: Option<usize>,
        /// Print what would be deleted, what would stay and why, without deleting anything
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove a generation that no instance, alias or saved state uses, or only an alias
    Rm {
        /// Id or its start, or latest
        #[arg(required_unless_present = "alias")]
        generation: Option<String>,
        /// Remove only this alias. The generation stays
        #[arg(long, value_name = "NAME", conflicts_with = "generation")]
        alias: Option<String>,
        /// Profile name (e.g. fl27) or path to a .toml profile
        #[arg(short = 'P', long)]
        profile: String,
    },
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory, Parser};

    use super::Cli;

    #[test]
    fn runs_shows_or_deletes_but_not_both() {
        let parse = |args: &[&str]| {
            let all = ["vink", "runs"].iter().chain(args);
            Cli::try_parse_from(all).is_ok()
        };
        for good in [
            &[][..],
            &["--label", "game"],
            &["--run", "r1-1"],
            &["--history"],
            &["--history", "--limit", "5", "--label", "game@b"],
            &["rm", "r1-1", "r1-2"],
            &["rm", "--older-than", "0"],
            &["rm", "--all"],
        ] {
            assert!(parse(good), "{good:?}");
        }
        for bad in [
            &["--limit", "5"][..],
            &["--run", "r1-1", "--history"],
            &["rm"],
            &["rm", "r1-1", "--all"],
            &["--history", "rm", "--all"],
        ] {
            assert!(!parse(bad), "{bad:?}");
        }
    }

    #[test]
    fn the_cli_definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn only_an_app_that_bench_starts_is_measured_several_times() {
        let parse = |args: &str| Cli::try_parse_from(args.split(' ')).is_ok();
        assert!(parse("vink bench -P game --times 5 --seconds 3 --warmup 0"));
        assert!(parse("vink bench --run r1-1 --seconds 3"));
        assert!(!parse("vink bench --run r1-1 --times 5"));
        assert!(!parse("vink bench -P game --times 0"));
    }

    #[test]
    fn view_takes_several_targets_and_bounds_its_numbers() {
        let parse = |args: &[&str]| Cli::try_parse_from(args).is_ok();
        assert!(parse(&[
            "vink",
            "view",
            "-P",
            "fl27",
            "--instance",
            "a",
            "--instance",
            "b"
        ]));
        assert!(parse(&[
            "vink", "view", "--run", "r1-1", "--run", "r1-2", "--fps", "60"
        ]));
        assert!(parse(&[
            "vink", "view", "--hwnd", "1234", "--format", "png"
        ]));
        assert!(!parse(&[
            "vink",
            "view",
            "--run",
            "r1-1",
            "--instance",
            "b"
        ]));
        assert!(!parse(&["vink", "view", "--hwnd", "1", "--fps", "0"]));
        assert!(!parse(&["vink", "view", "--hwnd", "1", "--fps", "61"]));
        assert!(!parse(&["vink", "view", "--hwnd", "1", "--quality", "0"]));
        assert!(parse(&["vink", "view", "--hwnd", "1", "--window-frame"]));
        assert!(parse(&[
            "vink",
            "view",
            "--hwnd",
            "1",
            "--method",
            "print-window"
        ]));
        assert!(!parse(&["vink", "view", "--hwnd", "1", "--method", "gdi"]));
        assert!(!parse(&["vink", "view", "--hwnd", "1", "--method", "dxgi"]));
    }

    #[test]
    fn up_waits_for_timeout_ms_like_the_other_commands() {
        let up = Cli::try_parse_from(["vink", "up", "--timeout-ms", "5"]).unwrap();
        assert!(matches!(
            up.command,
            crate::cli::Commands::Up { timeout_ms: 5, .. }
        ));
        assert!(Cli::try_parse_from(["vink", "up", "--wait-ms", "5"]).is_err());
    }

    #[test]
    fn stop_and_logs_take_a_profile_or_a_run() {
        let parse = |args: &[&str]| Cli::try_parse_from(args).is_ok();
        assert!(parse(&["vink", "stop", "-P", "fl27"]));
        assert!(parse(&["vink", "stop", "--run", "r1-1"]));
        assert!(!parse(&["vink", "stop"]));
        assert!(parse(&["vink", "logs", "--run", "r1-1", "--tail", "5"]));
        assert!(!parse(&["vink", "logs"]));
        assert!(!parse(&["vink", "kill", "--run", "r1-1", "--pid", "3"]));
        assert!(parse(&[
            "vink",
            "key-down",
            "W",
            "Shift",
            "--lease-ms",
            "2000"
        ]));
        assert!(parse(&["vink", "key-up"]));
        assert!(parse(&["vink", "click", "10", "20", "--button", "x1"]));
        assert!(parse(&[
            "vink", "click", "10", "20", "--button", "x2", "--double"
        ]));
        assert!(parse(&[
            "vink", "drag", "1", "2", "3", "4", "--button", "x1"
        ]));
        assert!(parse(&[
            "vink", "drag", "1", "2", "3", "4", "--button", "x2"
        ]));
        assert!(!parse(&["vink", "click", "10", "20", "--button", "x3"]));
        assert!(parse(&[
            "vink",
            "mouse-move-relative",
            "-120",
            "45",
            "--steps",
            "4"
        ]));
        assert!(parse(&[
            "vink",
            "gamepad",
            "--process",
            "game.exe",
            "--buttons",
            "a,rb",
            "--lx",
            "-0.75",
            "--rt",
            "1.0",
            "--hold-ms",
            "150"
        ]));
        assert!(parse(&[
            "vink",
            "gamepad",
            "--process",
            "game.exe",
            "--reset"
        ]));
        // --run and --instance flags on window-targeting commands.
        assert!(parse(&[
            "vink",
            "key",
            "--profile",
            "fl27",
            "--instance",
            "b",
            "Return"
        ]));
        assert!(parse(&[
            "vink",
            "screenshot",
            "--profile",
            "fl27",
            "--instance",
            "b"
        ]));
        assert!(parse(&["vink", "screenshot", "--run", "r1-2"]));
        assert!(parse(&[
            "vink",
            "verify",
            "--profile",
            "fl27",
            "--instance",
            "b"
        ]));
        assert!(parse(&[
            "vink",
            "gamepad",
            "--run",
            "r1-2",
            "--buttons",
            "a"
        ]));
        assert!(parse(&[
            "vink",
            "clipboard",
            "set",
            "hi",
            "--paste",
            "--profile",
            "fl27",
            "--instance",
            "b"
        ]));
        assert!(parse(&["vink", "stop", "-P", "fl27", "--instance", "b"]));
        assert!(!parse(&[
            "vink",
            "stop",
            "--run",
            "r1-2",
            "--instance",
            "b"
        ]));
        // --instance requires --profile and conflicts with --run.
        assert!(!parse(&["vink", "key", "--instance", "b", "Return"]));
        assert!(!parse(&[
            "vink",
            "key",
            "--profile",
            "fl27",
            "--instance",
            "b",
            "--run",
            "r1-2",
            "Return"
        ]));
        assert!(parse(&["vink", "instances"]));
        assert!(parse(&["vink", "instances", "--warn-mb", "1024"]));
        assert!(parse(&["vink", "instances", "list"]));
        assert!(parse(&["vink", "instances", "rm", "fl27", "b"]));
        assert!(parse(&[
            "vink",
            "instances",
            "rm",
            "fl27",
            "b",
            "--dry-run"
        ]));
        assert!(parse(&["vink", "instances", "rm", "--all", "--dry-run"]));
        assert!(parse(&["vink", "instances", "rm", "--older-than", "7"]));
        assert!(!parse(&["vink", "instances", "rm"]));
        assert!(!parse(&[
            "vink",
            "instances",
            "rm",
            "--all",
            "--older-than",
            "7"
        ]));
        assert!(!parse(&["vink", "instances", "rm", "fl27", "b", "--all"]));
        // vink compare syntax variants and conflicts.
        assert!(parse(&[
            "vink",
            "compare",
            "--profile",
            "fl27",
            "--instance",
            "b"
        ]));
        assert!(parse(&[
            "vink",
            "compare",
            "-P",
            "fl27",
            "--instance",
            "a",
            "--instance",
            "b",
            "--seconds",
            "5",
            "--out",
            "side.png",
            "--highlight",
            "--threshold",
            "12",
            "--mask",
            "0,0,100,40",
            "--max-ratio",
            "0.01"
        ]));
        assert!(parse(&[
            "vink",
            "compare",
            "--run",
            "r1-1",
            "--run",
            "r1-2",
            "--no-image"
        ]));
        assert!(!parse(&[
            "vink",
            "compare",
            "-P",
            "fl27",
            "--instance",
            "b",
            "--no-image",
            "--out",
            "side.png"
        ]));
        assert!(!parse(&[
            "vink",
            "compare",
            "-P",
            "fl27",
            "--instance",
            "b",
            "--no-image",
            "--highlight"
        ]));
    }
}
