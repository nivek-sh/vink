//! `vink doctor`: checks everything vink needs and says how to fix what is missing.

use std::fs;
use std::path::Path;
use std::time::Duration;

use serde::Serialize;

use crate::agent::send_request_with_timeout;
use crate::autostart::{
    elevated_exe_path, elevated_source_exe, elevated_task_is_legacy, is_elevated_task_installed,
};
use crate::profile::{Profile, profile_search_dirs};
use crate::protocol::{AgentRequest, AgentResponse, PROTOCOL_VERSION};
use crate::setup::{
    enumerate_gpu_adapters, is_child_sessions_enabled, rdp_gpu_policies, reboot_pending,
    windows_version,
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
    pub fix: Option<String>,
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

    fn fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = Some(fix.into());
        self
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub vink_version: &'static str,
    pub ok: bool,
    pub checks: Vec<Check>,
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
        .fix("Use Windows 11 Pro, Enterprise, or Education.");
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
        .fix("vink setup   # from an administrator PowerShell"),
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
        .fix("vink setup   # from an administrator PowerShell, then restart Windows"),
    }
}

fn check_reboot() -> Check {
    if reboot_pending() {
        Check::new(
            "reboot",
            CheckStatus::Warn,
            "Windows has a restart pending; policy changes may not apply yet",
        )
        .fix("Restart Windows.")
    } else {
        Check::new("reboot", CheckStatus::Pass, "No restart pending")
    }
}

fn check_gpu() -> Check {
    let adapters = enumerate_gpu_adapters();
    let hardware: Vec<&String> = adapters
        .iter()
        .filter(|a| !a.contains("software"))
        .collect();
    if hardware.is_empty() {
        Check::new(
            "gpu",
            CheckStatus::Warn,
            "No hardware GPU found; apps will render in software",
        )
        .fix("Install the WDDM driver for your graphics card.")
    } else {
        Check::new(
            "gpu",
            CheckStatus::Pass,
            hardware
                .iter()
                .map(|s| s.as_str())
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
        .fix("vink auth save   # for unattended sessions"),
    }
}

fn startup_launcher_target() -> Option<String> {
    let path = std::env::var_os("APPDATA").map(|d| {
        Path::new(&d)
            .join(r"Microsoft\Windows\Start Menu\Programs\Startup")
            .join("vink-child-agent.vbs")
    })?;
    let vbs = fs::read_to_string(path).ok()?;
    let start = vbs.find("\"\"\"")? + 3;
    let end = vbs[start..].find("\"\"")? + start;
    Some(vbs[start..end].to_string())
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
    let startup = startup_launcher_target();

    if elevated_task && elevated_task_is_legacy() {
        checks.push(
            Check::new(
                "autostart",
                CheckStatus::Fail,
                "The elevated autostart task runs a launcher any process can rewrite (vink 0.1.0-alpha.3 layout)",
            )
            .fix("vink autostart install --elevated   # from an administrator PowerShell"),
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
    } else if let Some(target) = &startup {
        let current = exe
            .as_deref()
            .is_some_and(|e| same_file(Path::new(target), e));
        checks.push(if current {
            Check::new(
                "autostart",
                CheckStatus::Pass,
                "Standard autostart is installed",
            )
        } else {
            Check::new(
                "autostart",
                CheckStatus::Warn,
                format!("Autostart starts another vink.exe: {target}"),
            )
            .fix("vink autostart install")
        });
    } else {
        checks.push(
            Check::new(
                "autostart",
                CheckStatus::Fail,
                "vink-agent does not start automatically in the Child Session",
            )
            .fix("vink autostart install"),
        );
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
            checks.push(
                Check::new(
                    "elevated_copy",
                    CheckStatus::Warn,
                    format!(
                        "The elevated copy runs {} but this is {mine}",
                        elevated_version.unwrap_or_else(|| "an unknown version".into())
                    ),
                )
                .fix("vink autostart install --elevated   # from an administrator PowerShell"),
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
        .fix("Reinstall vink with install.ps1 or rebuild the workspace.")
    }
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
                .and_then(|s| toml::from_str::<Profile>(&s).map_err(|e| e.message().to_string()))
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
        .fix("Fix the TOML, or compare with the bundled notepad.toml.")
    }
}

fn check_agent(port: u16) -> Check {
    match send_request_with_timeout(port, &AgentRequest::Status, Duration::from_millis(800)) {
        Ok(AgentResponse::Ok { data }) => {
            let version = data
                .get("vink_version")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let isolated = data
                .get("is_isolated_session")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let check = Check::new(
                "agent",
                if isolated {
                    CheckStatus::Pass
                } else {
                    CheckStatus::Warn
                },
                format!(
                    "vink-agent {version} is running{}",
                    if isolated {
                        " in the Child Session"
                    } else {
                        " in your desktop session, not a Child Session"
                    }
                ),
            );
            if isolated {
                check
            } else {
                check.fix("vink shutdown; vink up")
            }
        }
        Ok(AgentResponse::Error { message }) if message.contains("Protocol mismatch") => Check::new(
            "agent",
            CheckStatus::Fail,
            format!("The running agent speaks another protocol than this vink (protocol {PROTOCOL_VERSION})"),
        )
        .fix("vink shutdown; vink up"),
        Ok(AgentResponse::Error { message }) => {
            Check::new("agent", CheckStatus::Warn, format!("vink-agent answered with an error: {message}"))
        }
        Err(_) => Check::new("agent", CheckStatus::Info, "No session is running")
            .fix("vink up   # when you want to start one"),
    }
}

pub fn run_doctor(port: u16) -> Report {
    let mut checks = vec![
        check_windows(),
        check_child_sessions(),
        check_gpu_policy(),
        check_reboot(),
        check_gpu(),
        check_credentials(),
    ];
    checks.extend(check_autostart());
    checks.push(check_install_files());
    checks.push(check_profiles());
    checks.push(check_agent(port));
    Report {
        vink_version: env!("CARGO_PKG_VERSION"),
        ok: !checks.iter().any(|c| c.status == CheckStatus::Fail),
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
            out.push_str(&format!("       {:<15} fix: {fix}\n", ""));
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

#[cfg(test)]
mod tests {
    use super::*;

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
            checks: vec![
                Check::new("a", CheckStatus::Warn, "w").fix("do it"),
                Check::new("b", CheckStatus::Pass, "p"),
            ],
        };
        let text = render_text(&r);
        assert!(text.contains("[warn] a"));
        assert!(text.contains("fix: do it"));
        assert!(text.contains("No blocking problems"));
    }

    #[test]
    fn doctor_runs_on_this_machine() {
        let report = run_doctor(47_998);
        assert!(report.checks.iter().any(|c| c.id == "windows_edition"));
        assert!(report.checks.iter().any(|c| c.id == "agent"));
    }
}
