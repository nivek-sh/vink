//! `vink doctor`: checks everything vink needs and says how to fix what is missing.

mod session;

use std::fs;
use std::path::Path;
use std::time::Duration;

use serde::Serialize;

use crate::agent::send_request_with_timeout;
use crate::autostart::{
    StandardTask, elevated_exe_path, elevated_source_exe, elevated_task_is_legacy,
    is_elevated_task_installed, standard_task,
};
use crate::profile::{Profile, parse_profile, profile_search_dirs};
use crate::protocol::{AgentRequest, AgentResponse, PROTOCOL_VERSION};
use crate::runs::RunInfo;
use crate::setup::{
    GpuAdapter, dwm_frame_interval_ms, gpu_adapters, is_child_sessions_enabled, rdp_gpu_policies,
    reboot_pending, windows_version,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    Info,
    Warn,
    Fail,
}

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub id: &'static str,
    pub status: CheckStatus,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<Fix>,
}

/// How to fix a check: steps in order, and an optional remark about them.
#[derive(Debug, Clone, Serialize)]
pub struct Fix {
    pub steps: Vec<FixStep>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// One step of a [`Fix`]. Commands are kept apart from prose so they can be
/// shown (and copied) on their own lines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FixStep {
    /// A command for a normal PowerShell.
    Run(String),
    /// A command that needs administrator rights; vink asks Windows for approval.
    RunAsAdmin(String),
    /// Something to do by hand.
    Manual(String),
}

impl Fix {
    fn step(step: FixStep) -> Self {
        Self {
            steps: vec![step],
            note: None,
        }
    }

    fn run(command: impl Into<String>) -> Self {
        Self::step(FixStep::Run(command.into()))
    }

    fn admin(command: impl Into<String>) -> Self {
        Self::step(FixStep::RunAsAdmin(command.into()))
    }

    fn manual(text: impl Into<String>) -> Self {
        Self::step(FixStep::Manual(text.into()))
    }

    /// `vink shutdown` then `vink up`.
    fn restart_session() -> Self {
        Self::run("vink shutdown").then_run("vink up")
    }

    fn then_run(mut self, command: impl Into<String>) -> Self {
        self.steps.push(FixStep::Run(command.into()));
        self
    }

    fn then(mut self, text: impl Into<String>) -> Self {
        self.steps.push(FixStep::Manual(text.into()));
        self
    }

    fn note(mut self, text: impl Into<String>) -> Self {
        self.note = Some(text.into());
        self
    }

    /// Lines for the text report: each run of commands under a heading that
    /// says where to run them, commands indented on their own lines.
    fn render(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let mut prev: Option<&FixStep> = None;
        for step in &self.steps {
            let lead = if prev.is_none() { "To fix" } else { "Then" };
            let same_group = prev.map(std::mem::discriminant) == Some(std::mem::discriminant(step));
            match step {
                FixStep::Run(cmd) | FixStep::RunAsAdmin(cmd) => {
                    if !same_group {
                        lines.push(match step {
                            FixStep::RunAsAdmin(_) => {
                                format!("{lead}, run (Windows asks for administrator approval):")
                            }
                            _ => format!("{lead}, run:"),
                        });
                    }
                    lines.push(format!("    {cmd}"));
                }
                FixStep::Manual(text) => lines.push(format!("{lead}: {text}")),
            }
            prev = Some(step);
        }
        if let Some(note) = &self.note {
            lines.push(note.clone());
        }
        lines
    }
}

impl Check {
    fn new(id: &'static str, status: CheckStatus, summary: impl Into<String>) -> Self {
        Self {
            id,
            status,
            summary: summary.into(),
            fix: None,
        }
    }

    fn fix(mut self, fix: Fix) -> Self {
        self.fix = Some(fix);
        self
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub vink_version: &'static str,
    pub ok: bool,
    pub agent_mode: AgentMode,
    pub checks: Vec<Check>,
}

/// Which agent runs the apps: results can differ between the two, so a
/// compatibility report says which one was used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct AgentMode {
    /// The agent runs with administrator rights (`vink init --elevated`).
    pub elevated: bool,
    /// Taken from the running agent. Otherwise from the installed autostart,
    /// which is what the next `vink up` starts.
    pub running: bool,
}

impl AgentMode {
    /// The running agent's own answer wins over the installed autostart.
    fn new(running_elevated: Option<bool>, elevated_autostart: bool) -> Self {
        match running_elevated {
            Some(elevated) => Self {
                elevated,
                running: true,
            },
            None => Self {
                elevated: elevated_autostart,
                running: false,
            },
        }
    }

    fn describe(self) -> &'static str {
        match (self.elevated, self.running) {
            (true, true) => "elevated (running)",
            (false, true) => "standard (running)",
            (true, false) => "elevated (autostart; no session running)",
            (false, false) => "standard (autostart; no session running)",
        }
    }
}

/// Editions that can host Child Sessions. Home (`Core`) cannot.
fn edition_supported(edition: &str) -> bool {
    let e = edition.to_ascii_lowercase();
    !e.starts_with("core")
        && ["professional", "enterprise", "education", "server", "iot"]
            .iter()
            .any(|k| e.contains(k))
}

fn check_windows() -> Check {
    let v = windows_version();
    let build = v.build.unwrap_or(0);
    // Windows 11 still reports "Windows 10" in ProductName.
    let name = v
        .product_name
        .clone()
        .map(|n| {
            if build >= 22000 {
                n.replace("Windows 10", "Windows 11")
            } else {
                n
            }
        })
        .unwrap_or_else(|| "Windows".into());
    let edition = v.edition_id.clone().unwrap_or_default();
    let label = format!("{name} ({edition}, build {build})");
    if !edition.is_empty() && !edition_supported(&edition) {
        return Check::new(
            "windows_edition",
            CheckStatus::Fail,
            format!("{label} cannot host Child Sessions"),
        )
        .fix(Fix::manual("Use Windows 11 Pro, Enterprise, or Education."));
    }
    if build < 22000 {
        return Check::new(
            "windows_edition",
            CheckStatus::Warn,
            format!("{label} is not Windows 11; vink is only verified on Windows 11 Pro x64"),
        );
    }
    Check::new("windows_edition", CheckStatus::Pass, label)
}

fn check_child_sessions() -> Check {
    match is_child_sessions_enabled() {
        Some(true) => Check::new(
            "child_sessions",
            CheckStatus::Pass,
            "Child Sessions are enabled",
        ),
        Some(false) => Check::new(
            "child_sessions",
            CheckStatus::Fail,
            "Child Sessions are disabled",
        )
        .fix(Fix::admin("vink setup")),
        None => Check::new(
            "child_sessions",
            CheckStatus::Warn,
            "Could not query whether Child Sessions are enabled",
        ),
    }
}

fn check_gpu_policy() -> Check {
    match rdp_gpu_policies() {
        (Some(1), Some(1)) => Check::new(
            "gpu_policy",
            CheckStatus::Pass,
            "Remote sessions use the hardware GPU (WDDM)",
        ),
        _ => Check::new(
            "gpu_policy",
            CheckStatus::Warn,
            "The hardware GPU policy for remote sessions is not set; apps render in software",
        )
        .fix(Fix::admin("vink setup").then("Restart Windows.")),
    }
}

fn check_frame_rate() -> Check {
    frame_rate_check(dwm_frame_interval_ms())
}

fn frame_rate_check(interval_ms: Option<u32>) -> Check {
    match interval_ms {
        Some(ms) if ms > 0 => Check::new(
            "frame_rate",
            CheckStatus::Pass,
            format!("Sessions render up to about {} FPS", 1000 / ms),
        ),
        _ => Check::new(
            "frame_rate",
            CheckStatus::Warn,
            "Sessions are capped at about 30 FPS (DWMFRAMEINTERVAL is not set)",
        )
        .fix(
            Fix::admin("vink setup --frame-interval-ms 15")
                .note("Sessions started afterwards render up to about 60 FPS."),
        ),
    }
}

fn check_reboot() -> Check {
    if reboot_pending() {
        Check::new(
            "reboot",
            CheckStatus::Warn,
            "Windows has a restart pending; policy changes may not apply yet",
        )
        .fix(Fix::manual("Restart Windows."))
    } else {
        Check::new("reboot", CheckStatus::Pass, "No restart pending")
    }
}

fn check_gpu() -> Check {
    gpu_check(&gpu_adapters())
}

/// Hardware adapters with their driver versions, which a compatibility
/// report needs: results can change with the driver.
fn gpu_check(adapters: &[GpuAdapter]) -> Check {
    let hardware: Vec<&GpuAdapter> = adapters.iter().filter(|a| !a.is_software()).collect();
    if hardware.is_empty() {
        Check::new(
            "gpu",
            CheckStatus::Warn,
            "No hardware GPU found; apps will render in software",
        )
        .fix(Fix::manual(
            "Install the WDDM driver for your graphics card.",
        ))
    } else {
        Check::new(
            "gpu",
            CheckStatus::Pass,
            hardware
                .iter()
                .map(|a| a.label_with_driver())
                .collect::<Vec<_>>()
                .join("; "),
        )
    }
}

fn check_credentials() -> Check {
    match crate::auth::load_credentials() {
        Some(c) => Check::new(
            "credentials",
            CheckStatus::Pass,
            format!("Credentials saved for {}", c.user),
        ),
        None => Check::new(
            "credentials",
            CheckStatus::Warn,
            "No saved credentials; Windows asks for your password each time a session starts",
        )
        .fix(
            Fix::run("vink auth save")
                .note("Saved credentials let sessions start without asking for your password."),
        ),
    }
}

/// The standard agent's autostart. `older` says that a Run entry or a
/// Startup-folder script from an older version is still there.
fn standard_autostart_check(task: Option<&StandardTask>, older: bool, exe: Option<&Path>) -> Check {
    let (status, summary) = match task {
        Some(task) if !task.enabled => (
            CheckStatus::Fail,
            "The task that starts vink-agent is turned off in Task Scheduler".to_string(),
        ),
        Some(task) => {
            let target = task.target.as_deref();
            if target.zip(exe).is_some_and(|(t, e)| same_file(t, e)) {
                return Check::new(
                    "autostart",
                    CheckStatus::Pass,
                    "Standard autostart is installed",
                );
            }
            let target = target.map_or_else(|| "unknown".into(), |t| t.display().to_string());
            (
                CheckStatus::Warn,
                format!("Autostart starts another vink.exe: {target}"),
            )
        }
        None if older => (
            CheckStatus::Warn,
            "An older vink registered the agent as one of your startup programs, so all of them also open in the Child Session".to_string(),
        ),
        None => (
            CheckStatus::Fail,
            "vink-agent does not start automatically in the Child Session".to_string(),
        ),
    };
    Check::new("autostart", status, summary).fix(Fix::run("vink autostart install"))
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy()),
    }
}

fn check_autostart() -> Vec<Check> {
    let mut checks = Vec::new();
    let exe = std::env::current_exe().ok();
    let elevated_task = is_elevated_task_installed();

    if elevated_task && elevated_task_is_legacy() {
        checks.push(
            Check::new(
                "autostart",
                CheckStatus::Fail,
                "The elevated autostart task runs a launcher any process can rewrite (vink 0.1.0-alpha.3 layout)",
            )
            .fix(Fix::admin("vink autostart install --elevated")),
        );
    } else if elevated_task {
        checks.push(Check::new(
            "autostart",
            CheckStatus::Pass,
            format!(
                "Elevated autostart runs {}",
                elevated_exe_path().with_file_name("vinkw.exe").display()
            ),
        ));
    } else {
        let older = crate::autostart::startup_run_command().is_some()
            || crate::autostart::startup_vbs_path().is_ok_and(|p| p.exists());
        checks.push(standard_autostart_check(
            standard_task().as_ref(),
            older,
            exe.as_deref(),
        ));
    }

    if elevated_exe_path().is_file() {
        let elevated_version = std::process::Command::new(elevated_exe_path())
            .arg("--version")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
        let mine = format!("vink {}", env!("CARGO_PKG_VERSION"));
        let from_this_install = match (elevated_source_exe(), exe.as_deref()) {
            (Some(src), Some(e)) => same_file(&src, e),
            _ => true,
        };
        if from_this_install && elevated_version.as_deref() != Some(mine.as_str()) {
            let settings = crate::autostart::current_elevated_settings();
            let mut fix = Fix::admin(
                settings
                    .as_ref()
                    .map(|s| s.command())
                    .unwrap_or_else(|| "vink autostart install --elevated".into()),
            );
            if let Some(cmd) = settings.as_ref().and_then(|s| s.reallow_command()) {
                fix = fix.then_run(cmd);
            }
            checks.push(
                Check::new(
                    "elevated_copy",
                    CheckStatus::Warn,
                    format!(
                        "The elevated copy runs {} but this is {mine}",
                        elevated_version.unwrap_or_else(|| "an unknown version".into())
                    ),
                )
                .fix(fix.then_run("vink shutdown").then_run("vink up")),
            );
        } else {
            checks.push(Check::new(
                "elevated_copy",
                CheckStatus::Pass,
                format!("Elevated copy is {mine}"),
            ));
        }
    }
    checks
}

fn check_install_files() -> Check {
    let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
    else {
        return Check::new("install", CheckStatus::Warn, "Could not locate vink.exe");
    };
    let missing: Vec<&str> = ["vink_shim.dll", "vinkw.exe"]
        .into_iter()
        .filter(|f| !dir.join(f).is_file())
        .collect();
    if missing.is_empty() {
        Check::new(
            "install",
            CheckStatus::Pass,
            format!("Installed in {}", dir.display()),
        )
    } else {
        Check::new(
            "install",
            CheckStatus::Warn,
            format!("{} missing next to vink.exe", missing.join(" and ")),
        )
        .fix(Fix::manual(
            "Reinstall vink with install.ps1 or rebuild the workspace.",
        ))
    }
}

/// Profiles with `elevated = true`: the elevated agent is installed and
/// allows them as they are now. `None` when no profile needs it.
fn check_elevated_profiles() -> Option<Check> {
    let profiles: Vec<Profile> = crate::profile::list_profiles()
        .into_iter()
        .filter_map(|p| crate::profile::load_profile(&p.path).ok())
        .map(|(_, prof)| prof)
        .filter(|p| p.app.elevated)
        .collect();
    if profiles.is_empty() {
        return None;
    }
    let names = |ps: &[&Profile]| {
        ps.iter()
            .map(|p| p.app.name.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let all: Vec<&Profile> = profiles.iter().collect();
    let Some(settings) = crate::autostart::current_elevated_settings() else {
        return Some(
            Check::new(
                "elevated_profiles",
                CheckStatus::Warn,
                format!(
                    "Profiles {} need the elevated agent, which is not installed",
                    names(&all)
                ),
            )
            .fix(
                Fix::admin("vink autostart install --elevated")
                    .then_run(format!("vink allow add {}", names(&all)))
                    .then_run("vink shutdown")
                    .then_run("vink up"),
            ),
        );
    };
    // With --admin-clients-only the allow list does not apply.
    let refused: Vec<&Profile> = if settings.admin_clients_only {
        Vec::new()
    } else {
        all.iter()
            .copied()
            .filter(|p| {
                crate::policy::check_launch_allowed(
                    Path::new(&p.app.launch_exe),
                    &p.app.args,
                    p.app.working_dir.as_deref(),
                )
                .is_err()
            })
            .collect()
    };
    Some(if refused.is_empty() {
        Check::new(
            "elevated_profiles",
            CheckStatus::Pass,
            format!("The elevated agent allows {}", names(&all)),
        )
    } else {
        Check::new(
            "elevated_profiles",
            CheckStatus::Warn,
            format!(
                "The elevated agent refuses {}: not allowed, or changed since they were allowed",
                names(&refused)
            ),
        )
        .fix(Fix::admin(format!("vink allow add {}", names(&refused))))
    })
}

fn check_profiles() -> Check {
    let mut ok = 0usize;
    let mut broken = Vec::new();
    for dir in profile_search_dirs() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("toml") {
                continue;
            }
            match fs::read_to_string(&path)
                .map_err(|e| e.to_string())
                .and_then(|s| parse_profile(&s).map_err(|e| e.to_string()))
            {
                Ok(_) => ok += 1,
                Err(e) => broken.push(format!("{}: {e}", path.display())),
            }
        }
    }
    if broken.is_empty() {
        Check::new(
            "profiles",
            CheckStatus::Pass,
            format!("{ok} profile file(s) parse"),
        )
    } else {
        Check::new(
            "profiles",
            CheckStatus::Warn,
            format!(
                "{} profile(s) do not parse: {}",
                broken.len(),
                broken.join("; ")
            ),
        )
        .fix(Fix::manual(
            "Fix the TOML, or compare with the bundled notepad.toml.",
        ))
    }
}

/// The agent check, and whether the running agent is elevated.
fn check_agent(port: u16) -> (Check, Option<bool>) {
    let check = match send_request_with_timeout(port, &AgentRequest::Status, Duration::from_millis(800)) {
        Ok(AgentResponse::Ok { data }) => {
            let elevated = data.get("elevated").and_then(|v| v.as_bool());
            let version = data
                .get("vink_version")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let isolated = data
                .get("is_isolated_session")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            return (
                running_agent_check(version, isolated, env!("CARGO_PKG_VERSION")),
                elevated,
            );
        }
        Err(e) if format!("{e:#}").contains("Protocol mismatch") => Check::new(
            "agent",
            CheckStatus::Fail,
            format!("The running agent speaks another protocol than this vink (protocol {PROTOCOL_VERSION})"),
        )
        .fix(Fix::restart_session()),
        Ok(AgentResponse::Error { message, .. }) => {
            Check::new("agent", CheckStatus::Warn, format!("vink-agent answered with an error: {message}"))
        }
        Err(_) => Check::new(
            "agent",
            CheckStatus::Info,
            "No session is running; `vink up` starts one",
        ),
    };
    (check, None)
}

/// Judges a running agent from what it reports about itself. An agent keeps
/// running the binary it started with, so after `vink update` (or after
/// reinstalling the elevated autostart) the session still runs the old agent
/// until it is restarted.
fn running_agent_check(version: &str, isolated: bool, mine: &str) -> Check {
    if !isolated {
        return Check::new(
            "agent",
            CheckStatus::Warn,
            format!("vink-agent {version} is running in your desktop session, not a Child Session"),
        )
        .fix(Fix::restart_session());
    }
    if version != mine {
        return Check::new(
            "agent",
            CheckStatus::Warn,
            format!(
                "vink-agent {version} is running in the Child Session, but this vink is {mine}"
            ),
        )
        .fix(Fix::restart_session().note(
            "The session keeps the old agent until it restarts. Restarting closes the apps running in it.",
        ));
    }
    Check::new(
        "agent",
        CheckStatus::Pass,
        format!("vink-agent {version} is running in the Child Session"),
    )
}

/// How the running apps with their own keyboard and mouse read them.
fn check_own_input(port: u16) -> Option<Check> {
    let request = AgentRequest::Runs {
        run_id: None,
        label: None,
    };
    let Ok(AgentResponse::Ok { data }) =
        send_request_with_timeout(port, &request, Duration::from_millis(1500))
    else {
        return None;
    };
    own_input_check(&serde_json::from_value::<Vec<RunInfo>>(data["runs"].clone()).ok()?)
}

fn own_input_check(runs: &[RunInfo]) -> Option<Check> {
    let mut read = Vec::new();
    let mut unused = Vec::new();
    let mut warnings = Vec::new();
    for run in runs.iter().filter(|r| r.running) {
        let app = run.label.as_deref().unwrap_or(&run.run_id);
        for input in &run.own_input {
            if let Some(warning) = &input.warning {
                warnings.push(format!("{app} (pid {}): {warning}", input.pid));
            }
        }
        // A launcher or a crash handler has its own too, and gets nothing.
        let mut ways: Vec<&str> = Vec::new();
        for way in run.own_input.iter().flat_map(|i| &i.read_through) {
            if !ways.contains(&way.as_str()) {
                ways.push(way);
            }
        }
        if !ways.is_empty() {
            read.push(format!("{app}: {}", ways.join(", ")));
        } else if !run.own_input.is_empty() {
            unused.push(app);
        }
    }
    if !warnings.is_empty() {
        return Some(Check::new(
            "own_input",
            CheckStatus::Warn,
            warnings.join("; "),
        ));
    }
    if !read.is_empty() {
        return Some(Check::new(
            "own_input",
            CheckStatus::Pass,
            format!(
                "Apps with their own keyboard and mouse read vink's input ({})",
                read.join("; ")
            ),
        ));
    }
    (!unused.is_empty()).then(|| {
        Check::new(
            "own_input",
            CheckStatus::Info,
            format!(
                "Send a key or a click to {} to see whether it reads vink's input",
                unused.join(", ")
            ),
        )
    })
}

/// The session, the account that opens it and the GPU it sees.
fn check_session(port: u16) -> Vec<Check> {
    let host = crate::host::state::read();
    let agent =
        match send_request_with_timeout(port, &AgentRequest::Status, Duration::from_millis(800)) {
            Ok(AgentResponse::Ok { data }) => Some(data),
            _ => None,
        };
    let host_runs = host
        .as_ref()
        .is_some_and(|h| crate::host::running_host_pid() == Some(h.pid));
    let disconnected = agent.as_ref().and_then(crate::ops::disconnected_session);
    let culprits = crate::setup::is_current_process_elevated()
        .then(session::failed_logons)
        .flatten();
    let mut checks = Vec::new();
    checks.extend(session::session_check(
        host.as_ref(),
        host_runs,
        disconnected,
    ));
    checks.extend(session::lockout_check(
        crate::account::lockout_policy(),
        crate::account::state(),
        host.as_ref(),
        culprits.as_ref(),
        crate::host::state::now_ms(),
    ));
    if let Some(agent) = &agent {
        let has_gpu = gpu_adapters().iter().any(|a| !a.is_software());
        checks.extend(session::session_gpu_check(agent, has_gpu));
    }
    checks
}

fn check_defender() -> Check {
    let script = std::env::current_exe()
        .ok()
        .and_then(|e| Some(e.parent()?.join(r"scripts\defender-exclusions.ps1")))
        .filter(|s| s.is_file());
    session::defender_check(
        &session::vink_folders(),
        &session::detections(),
        session::exclusions().as_deref(),
        Path::exists,
        script.as_deref(),
    )
}

pub fn run_doctor(port: u16) -> Report {
    let mut checks = vec![
        check_windows(),
        check_child_sessions(),
        check_gpu_policy(),
        check_frame_rate(),
        check_reboot(),
        check_gpu(),
        check_credentials(),
    ];
    checks.extend(check_autostart());
    checks.push(check_install_files());
    checks.push(check_defender());
    checks.push(check_profiles());
    checks.extend(check_elevated_profiles());
    let (agent, running_elevated) = check_agent(port);
    checks.push(agent);
    checks.extend(check_session(port));
    checks.extend(check_own_input(port));
    Report {
        vink_version: env!("CARGO_PKG_VERSION"),
        ok: !checks.iter().any(|c| c.status == CheckStatus::Fail),
        agent_mode: AgentMode::new(running_elevated, is_elevated_task_installed()),
        checks,
    }
}

pub fn render_text(report: &Report) -> String {
    let mut out = format!("vink {} doctor\n\n", report.vink_version);
    for c in &report.checks {
        let mark = match c.status {
            CheckStatus::Pass => "[ok]  ",
            CheckStatus::Info => "[info]",
            CheckStatus::Warn => "[warn]",
            CheckStatus::Fail => "[FAIL]",
        };
        out.push_str(&format!("{mark} {:<15} {}\n", c.id, c.summary));
        if let Some(fix) = &c.fix {
            for line in fix.render() {
                out.push_str(&format!("{:23}{line}\n", ""));
            }
        }
    }
    out.push('\n');
    out.push_str(if report.ok {
        "No blocking problems found.\n"
    } else {
        "Fix the [FAIL] items above, then run `vink doctor` again.\n"
    });
    out
}

/// Checks whose summary is hardware or OS information only. The others can
/// name the user, the install folder or profile paths, so the report leaves
/// their summaries out.
const SHAREABLE_SUMMARIES: &[&str] = &["windows_edition", "child_sessions", "gpu_policy", "gpu"];

/// Markdown for a compatibility report or bug report: versions, hardware and
/// check results, without user names or paths.
pub fn render_report(report: &Report) -> String {
    let count = |s: CheckStatus| report.checks.iter().filter(|c| c.status == s).count();
    let detail = |id: &str| {
        report
            .checks
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.summary.clone())
            .unwrap_or_else(|| "unknown".into())
    };
    let status = |s: CheckStatus| match s {
        CheckStatus::Pass => "ok",
        CheckStatus::Info => "info",
        CheckStatus::Warn => "warn",
        CheckStatus::Fail => "FAIL",
    };

    let mut out = String::from("### Environment\n\n| | |\n|---|---|\n");
    out.push_str(&format!("| vink | {} |\n", report.vink_version));
    out.push_str(&format!("| Windows | {} |\n", detail("windows_edition")));
    out.push_str(&format!("| GPU and driver | {} |\n", detail("gpu")));
    out.push_str(&format!("| Agent | {} |\n", report.agent_mode.describe()));
    out.push_str(&format!(
        "| Doctor | {} ok, {} info, {} warn, {} fail |\n\n",
        count(CheckStatus::Pass),
        count(CheckStatus::Info),
        count(CheckStatus::Warn),
        count(CheckStatus::Fail)
    ));

    out.push_str(
        "<details><summary>Doctor checks</summary>\n\n| Check | Status | Detail |\n|---|---|---|\n",
    );
    for c in &report.checks {
        let detail = if SHAREABLE_SUMMARIES.contains(&c.id) {
            c.summary.replace('|', "/")
        } else {
            String::new()
        };
        out.push_str(&format!(
            "| {} | {} | {} |\n",
            c.id,
            status(c.status),
            detail
        ));
    }
    out.push_str("\n</details>\n\n");
    out.push_str(APP_SECTION);
    out
}

/// The per-app part of a report, filled in by hand. The checks and the four
/// results are the columns of COMPATIBILITY.md.
const APP_SECTION: &str = "### App\n\n\
     Results: works, partial, incompatible or untested. See \"How to test an app\" in COMPATIBILITY.md.\n\n\
     - Name and version:\n\
     - Profile (`hide_rdp`, `input`, `steam`, `[instances]`):\n\
     - Start:\n\
     - Two copies (`--instance`):\n\
     - Data isolation:\n\
     - Input:\n\
     - Replay:\n\
     - Capture method that worked (`wgc`, `dxgi`, `print_window`, `gdi`):\n\
     - Notes:\n";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_leaves_out_private_summaries() {
        let report = Report {
            vink_version: "9.9.9",
            ok: true,
            agent_mode: AgentMode::new(Some(true), false),
            checks: vec![
                Check::new(
                    "windows_edition",
                    CheckStatus::Pass,
                    "Windows 11 Pro (build 1)",
                ),
                Check::new("gpu", CheckStatus::Pass, "Some GPU"),
                Check::new(
                    "credentials",
                    CheckStatus::Pass,
                    "Credentials saved for PC\\alice",
                ),
                Check::new(
                    "install",
                    CheckStatus::Pass,
                    "Installed in C:\\Users\\alice\\vink",
                ),
            ],
        };
        let md = render_report(&report);
        assert!(md.contains("| vink | 9.9.9 |"));
        assert!(md.contains("Windows 11 Pro (build 1)"));
        assert!(md.contains("| GPU and driver | Some GPU |"));
        assert!(md.contains("| Agent | elevated (running) |"));
        assert!(md.contains("| credentials | ok |  |"));
        assert!(!md.contains("alice"), "{md}");
    }

    #[test]
    fn report_asks_for_each_compatibility_check() {
        let report = Report {
            vink_version: "9.9.9",
            ok: true,
            agent_mode: AgentMode::new(None, false),
            checks: Vec::new(),
        };
        let md = render_report(&report);
        assert!(md.contains("| GPU and driver | unknown |"));
        assert!(md.contains("| Agent | standard (autostart; no session running) |"));
        for field in [
            "- Start:",
            "- Two copies (`--instance`):",
            "- Data isolation:",
            "- Input:",
            "- Replay:",
        ] {
            assert!(md.contains(field), "{field} missing from\n{md}");
        }
        assert!(md.contains("works, partial, incompatible or untested"));
    }

    #[test]
    fn the_running_agent_decides_the_mode() {
        // A running standard agent, even with the elevated autostart installed.
        let mode = AgentMode::new(Some(false), true);
        assert_eq!((mode.elevated, mode.running), (false, true));
        assert_eq!(mode.describe(), "standard (running)");
        // Without one, the autostart that the next `vink up` uses.
        let mode = AgentMode::new(None, true);
        assert_eq!((mode.elevated, mode.running), (true, false));
        assert_eq!(mode.describe(), "elevated (autostart; no session running)");
        assert_eq!(
            serde_json::to_value(mode).unwrap(),
            serde_json::json!({ "elevated": true, "running": false })
        );
    }

    #[test]
    fn gpu_check_names_hardware_adapters_with_their_drivers() {
        let gpu = |name: &str, role, driver: Option<&str>| GpuAdapter {
            name: name.into(),
            vram_mb: 8000,
            role,
            driver: driver.map(Into::into),
        };
        let check = gpu_check(&[
            gpu("Real GPU", "display+render", Some("32.0.15.6614")),
            gpu("Other GPU", "render-only", None),
            gpu("Basic Render Driver", "software", Some("10.0.1.1")),
        ]);
        assert_eq!(check.status, CheckStatus::Pass);
        assert_eq!(
            check.summary,
            "Real GPU (8000 MB VRAM, display+render, driver 32.0.15.6614); Other GPU (8000 MB VRAM, render-only)"
        );
        let check = gpu_check(&[gpu("Basic Render Driver", "software", None)]);
        assert_eq!(check.status, CheckStatus::Warn);
    }

    #[test]
    fn standard_autostart_says_what_is_wrong() {
        let exe = Path::new(r"C:\vink\vink.exe");
        let task = |target: &str, enabled| StandardTask {
            target: Some(target.into()),
            port: Some(47291),
            enabled,
        };
        let check = |task: Option<StandardTask>, older| {
            standard_autostart_check(task.as_ref(), older, Some(exe))
        };

        let mine = check(Some(task(r"C:\vink\vink.exe", true)), false);
        assert_eq!(mine.status, CheckStatus::Pass);
        assert!(mine.fix.is_none());
        let off = check(Some(task(r"C:\vink\vink.exe", false)), false);
        assert_eq!(off.status, CheckStatus::Fail);
        let other = check(Some(task(r"D:\old\vink.exe", true)), false);
        assert_eq!(other.status, CheckStatus::Warn);
        assert!(other.summary.contains(r"D:\old\vink.exe"));
        // It still works, but brings the startup programs along.
        assert_eq!(check(None, true).status, CheckStatus::Warn);
        let none = check(None, false);
        assert_eq!(none.status, CheckStatus::Fail);
        assert!(none.fix.is_some());
    }

    #[test]
    fn unset_frame_interval_is_a_warning() {
        assert_eq!(frame_rate_check(None).status, CheckStatus::Warn);
        assert_eq!(frame_rate_check(Some(0)).status, CheckStatus::Warn);
        let ok = frame_rate_check(Some(15));
        assert_eq!(ok.status, CheckStatus::Pass);
        assert!(ok.summary.contains("66"));
    }

    #[test]
    fn recognizes_editions_that_host_child_sessions() {
        for e in [
            "Professional",
            "Enterprise",
            "Education",
            "ProfessionalWorkstation",
            "ServerStandard",
        ] {
            assert!(edition_supported(e), "{e}");
        }
        for e in ["Core", "CoreSingleLanguage", "CoreCountrySpecific"] {
            assert!(!edition_supported(e), "{e}");
        }
    }

    #[test]
    fn report_fails_only_on_fail_checks() {
        let r = Report {
            vink_version: "x",
            ok: true,
            agent_mode: AgentMode::new(None, false),
            checks: vec![
                Check::new("a", CheckStatus::Warn, "w").fix(Fix::manual("Do it.")),
                Check::new("b", CheckStatus::Pass, "p"),
            ],
        };
        let text = render_text(&r);
        assert!(text.contains("[warn] a"));
        assert!(text.contains("To fix: Do it."));
        assert!(text.contains("No blocking problems"));
    }

    #[test]
    fn fix_commands_sit_on_their_own_lines() {
        let fix = Fix::admin("vink allow add fl27")
            .then_run("vink shutdown")
            .then_run("vink up")
            .note("This closes the apps.");
        assert_eq!(
            fix.render(),
            [
                "To fix, run (Windows asks for administrator approval):",
                "    vink allow add fl27",
                "Then, run:",
                "    vink shutdown",
                "    vink up",
                "This closes the apps.",
            ]
        );
        assert_eq!(
            Fix::admin("vink setup").then("Restart Windows.").render(),
            [
                "To fix, run (Windows asks for administrator approval):",
                "    vink setup",
                "Then: Restart Windows.",
            ]
        );
    }

    #[test]
    fn fix_json_keeps_commands_apart_from_prose() {
        let json = serde_json::to_value(Fix::admin("vink setup").then("Restart Windows.")).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "steps": [{ "run_as_admin": "vink setup" }, { "manual": "Restart Windows." }]
            })
        );
    }

    #[test]
    fn an_agent_matching_this_vink_passes() {
        let check = running_agent_check("0.1.0", true, "0.1.0");
        assert_eq!(check.status, CheckStatus::Pass);
        assert!(check.fix.is_none());
    }

    #[test]
    fn an_older_agent_asks_for_a_session_restart() {
        let check = running_agent_check("0.1.0-alpha.6", true, "0.1.0-alpha.7");
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(check.summary.contains("0.1.0-alpha.6"));
        assert!(check.summary.contains("0.1.0-alpha.7"));
        assert_eq!(
            check.fix.unwrap().steps,
            [
                FixStep::Run("vink shutdown".into()),
                FixStep::Run("vink up".into())
            ]
        );
    }

    #[test]
    fn an_agent_outside_a_child_session_warns() {
        let check = running_agent_check("0.1.0", false, "0.1.0");
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(check.summary.contains("desktop session"));
    }

    #[test]
    fn reports_how_apps_read_their_own_input() {
        let run = |id: &str, running: bool, own_input: serde_json::Value| -> RunInfo {
            serde_json::from_value(serde_json::json!({
                "run_id": id, "exe": "game.exe", "started_ms": 0, "running": running,
                "processes": [], "output_captured": false, "own_input": own_input,
            }))
            .unwrap()
        };
        let input = |read: &[&str], warning: Option<&str>| serde_json::json!([{ "pid": 7, "read_through": read, "warning": warning }]);
        assert!(own_input_check(&[run("r1", true, serde_json::json!([]))]).is_none());
        // One that closed does not count.
        let old = run("r2", false, input(&[], Some("lost")));
        assert!(own_input_check(std::slice::from_ref(&old)).is_none());

        let helper = run("r5", true, input(&[], None));
        let check = own_input_check(std::slice::from_ref(&helper)).unwrap();
        assert_eq!(check.status, CheckStatus::Info);

        let mut fine = run("r3", true, input(&["messages", "raw_input"], None));
        fine.own_input.extend(helper.own_input);
        let check = own_input_check(&[old, fine.clone()]).unwrap();
        assert_eq!(check.status, CheckStatus::Pass);
        assert!(check.summary.ends_with("(r3: messages, raw_input)"));

        let check = own_input_check(&[fine, run("r4", true, input(&[], Some("lost")))]).unwrap();
        assert_eq!(check.status, CheckStatus::Warn);
        assert_eq!(check.summary, "r4 (pid 7): lost");
    }

    #[test]
    fn doctor_runs_on_this_machine() {
        let report = run_doctor(47_998);
        assert!(report.checks.iter().any(|c| c.id == "windows_edition"));
        assert!(report.checks.iter().any(|c| c.id == "agent"));
    }
}
