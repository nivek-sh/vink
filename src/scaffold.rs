//! `vink profile new`: writes a profile for an executable, optionally launching
//! it once in the session to find the process that owns its main window.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::agent::send_request;
use crate::profile::{Profile, user_profiles_dir};
use crate::protocol::{AgentRequest, AgentResponse, WindowInfo};

#[derive(Debug, Clone)]
pub struct NewProfileOptions {
    pub name: String,
    pub exe: PathBuf,
    pub description: Option<String>,
    /// Launch the app in the running session to find its main window's process.
    pub detect: bool,
    pub detect_timeout: Duration,
    pub force: bool,
    /// Write here instead of the user profile folder.
    pub out: Option<PathBuf>,
}

fn toml_str(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

fn toml_list(items: &[String]) -> String {
    format!(
        "[{}]",
        items
            .iter()
            .map(|s| toml_str(s))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// TOML for a new profile. `hide_rdp` stays off: enable the shim only for
/// apps that refuse to run in a remote session.
pub fn render_profile(
    name: &str,
    description: &str,
    exe: &Path,
    target_process: &str,
    stop_processes: &[String],
) -> String {
    let working_dir = exe
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    format!(
        r#"# Created by `vink profile new`. See the README for every option.
[app]
name = {name}
description = {description}
launch_exe = {exe}
args = []
working_dir = {working_dir}
target_process = {target}
wait_timeout_ms = 30000
# Set to true only if the app refuses to run in a remote session. It injects
# vink_shim.dll, which anti-cheat and antivirus software may flag.
hide_rdp = false
run_as_invoker = false
stop_processes = {stop}

[session]
width = 1280
height = 720
background = true
audio = false
clipboard = false

[capture]
client_area = true
max_width = 1280

[logs]
files = []

# Build and install your changes before each run with `vink run --deploy --restart`:
# [[deploy]]
# run = '& "C:\path\to\build.ps1"'
"#,
        name = toml_str(name),
        description = toml_str(description),
        exe = toml_str(&exe.display().to_string()),
        working_dir = toml_str(&working_dir),
        target = toml_str(target_process),
        stop = toml_list(stop_processes),
    )
}

fn list_windows(port: u16) -> Result<Vec<WindowInfo>> {
    match send_request(port, &AgentRequest::Windows { only_visible: true })? {
        AgentResponse::Ok { data } => Ok(serde_json::from_value(data)?),
        AgentResponse::Error { message, .. } => bail!("Agent error: {message}"),
    }
}

/// Processes that own windows but are never the app under test.
const IGNORED_PROCESSES: &[&str] = &[
    "explorer.exe",
    "vink.exe",
    "conhost.exe",
    "textinputhost.exe",
    "applicationframehost.exe",
    "shellexperiencehost.exe",
    "searchhost.exe",
    "startmenuexperiencehost.exe",
];

/// Picks the largest window that appeared after the launch.
fn pick_new_window<'a>(before: &[WindowInfo], after: &'a [WindowInfo]) -> Option<&'a WindowInfo> {
    after
        .iter()
        .filter(|w| !before.iter().any(|b| b.hwnd == w.hwnd))
        .filter(|w| {
            !IGNORED_PROCESSES
                .iter()
                .any(|p| p.eq_ignore_ascii_case(&w.process_name))
        })
        .filter(|w| w.width > 0 && w.height > 0)
        .max_by_key(|w| i64::from(w.width) * i64::from(w.height))
}

/// Launches the exe in the session and returns the process owning its main window.
fn detect_target_process(port: u16, exe: &Path, timeout: Duration) -> Result<String> {
    let before = list_windows(port)
        .context("--detect needs a running session. Start one with `vink up`, or omit --detect.")?;
    let launch = send_request(
        port,
        &AgentRequest::Launch {
            exe: exe.display().to_string(),
            args: Vec::new(),
            env: Default::default(),
            working_dir: exe.parent().map(|p| p.display().to_string()),
            wait_process: None,
            timeout_ms: 0,
            run_as_invoker: false,
            hide_rdp: false,
            gamepad: false,
            input: Default::default(),
            steam: false,
            instance: None,
            capture_output: false,
            label: None,
            log_files: Vec::new(),
            crash_monitor: false,
            handover_ms: None,
            context: None,
        },
    )?;
    if let AgentResponse::Error { message, .. } = launch {
        bail!("Could not launch {}: {message}", exe.display());
    }

    let deadline = Instant::now() + timeout;
    let mut best: Option<WindowInfo> = None;
    // Keep watching after the first window: launchers often open a splash
    // screen and then the real app window.
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(700));
        let after = list_windows(port)?;
        if let Some(w) = pick_new_window(&before, &after) {
            let bigger = best
                .as_ref()
                .is_none_or(|b| w.width * w.height > b.width * b.height);
            if bigger {
                best = Some(w.clone());
            }
        }
    }
    best.map(|w| w.process_name).with_context(|| {
        format!(
            "No new window appeared within {} s. Pass a longer --detect-timeout, or set target_process by hand.",
            timeout.as_secs()
        )
    })
}

pub fn new_profile(port: u16, opts: &NewProfileOptions) -> Result<serde_json::Value> {
    if !valid_name(&opts.name) {
        bail!("Profile names may only contain letters, digits, '-' and '_'.");
    }
    let exe = fs::canonicalize(&opts.exe)
        .with_context(|| format!("Executable not found: {}", opts.exe.display()))?;
    // canonicalize returns a \\?\ path; keep the familiar form in the profile.
    let exe = PathBuf::from(
        exe.display()
            .to_string()
            .trim_start_matches(r"\\?\")
            .to_string(),
    );
    let exe_name = exe
        .file_name()
        .and_then(|n| n.to_str())
        .context("Executable path has no file name")?
        .to_string();

    let dest = match &opts.out {
        Some(p) => p.clone(),
        None => user_profiles_dir()
            .context("Could not find %APPDATA%")?
            .join(format!("{}.toml", opts.name)),
    };
    if dest.exists() && !opts.force {
        bail!(
            "{} already exists. Pass --force to overwrite it.",
            dest.display()
        );
    }

    let target = if opts.detect {
        let t = detect_target_process(port, &exe, opts.detect_timeout)?;
        let mut stop = vec![t.clone()];
        if !t.eq_ignore_ascii_case(&exe_name) {
            stop.push(exe_name.clone());
        }
        for name in &stop {
            let _ = send_request(
                port,
                &AgentRequest::Kill {
                    pid: None,
                    process_name: Some(name.clone()),
                    run_id: None,
                },
            );
        }
        t
    } else {
        exe_name.clone()
    };
    let mut stop_processes = vec![target.clone()];
    if !target.eq_ignore_ascii_case(&exe_name) {
        stop_processes.push(exe_name.clone());
    }

    let description = opts
        .description
        .clone()
        .unwrap_or_else(|| format!("{exe_name} (created by vink profile new)"));
    let toml_text = render_profile(&opts.name, &description, &exe, &target, &stop_processes);
    // Never write a profile vink cannot read back.
    toml::from_str::<Profile>(&toml_text).context("Generated profile does not parse")?;

    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&dest, toml_text)?;
    Ok(serde_json::json!({
        "profile": opts.name,
        "path": dest.display().to_string(),
        "launch_exe": exe.display().to_string(),
        "target_process": target,
        "detected": opts.detect,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(hwnd: isize, process: &str, w: i32, h: i32) -> WindowInfo {
        WindowInfo {
            hwnd,
            pid: 1,
            process_name: process.into(),
            title: String::new(),
            visible: true,
            left: 0,
            top: 0,
            width: w,
            height: h,
            client_left: 0,
            client_top: 0,
            client_width: w,
            client_height: h,
            run_id: None,
            run_label: None,
            controller: None,
        }
    }

    #[test]
    fn rendered_profile_parses_and_keeps_paths() {
        let text = render_profile(
            "my-game",
            "A \"quoted\" game",
            Path::new(r"C:\Games\My Game\start.exe"),
            "Game.exe",
            &["Game.exe".into(), "start.exe".into()],
        );
        let p: Profile = toml::from_str(&text).unwrap();
        assert_eq!(p.app.name, "my-game");
        assert_eq!(p.app.launch_exe, r"C:\Games\My Game\start.exe");
        assert_eq!(p.app.working_dir.as_deref(), Some(r"C:\Games\My Game"));
        assert_eq!(p.app.target_process.as_deref(), Some("Game.exe"));
        assert!(!p.app.hide_rdp);
        assert_eq!(p.app.stop_processes.len(), 2);
    }

    #[test]
    fn picks_the_largest_new_app_window() {
        let before = vec![win(1, "explorer.exe", 800, 600)];
        let after = vec![
            win(1, "explorer.exe", 800, 600),
            win(2, "Splash.exe", 300, 200),
            win(3, "Game.exe", 1280, 720),
            win(4, "conhost.exe", 2000, 2000),
        ];
        assert_eq!(
            pick_new_window(&before, &after).unwrap().process_name,
            "Game.exe"
        );
    }

    #[test]
    fn validates_names_and_refuses_to_overwrite() {
        assert!(valid_name("fl27") && valid_name("my_app-2"));
        assert!(!valid_name("../evil") && !valid_name(""));

        let dir = std::env::temp_dir().join(format!("vink-scaffold-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("app.exe");
        fs::write(&exe, b"x").unwrap();
        let out = dir.join("app.toml");
        let opts = NewProfileOptions {
            name: "app".into(),
            exe: exe.clone(),
            description: None,
            detect: false,
            detect_timeout: Duration::from_secs(1),
            force: false,
            out: Some(out.clone()),
        };
        new_profile(1, &opts).unwrap();
        let p: Profile = toml::from_str(&fs::read_to_string(&out).unwrap()).unwrap();
        assert_eq!(p.app.target_process.as_deref(), Some("app.exe"));
        assert!(
            new_profile(1, &opts).is_err(),
            "must not overwrite without --force"
        );
        let _ = fs::remove_dir_all(dir);
    }
}
