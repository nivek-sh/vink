//! `vink test`: run scenario files against a Child Session and report the
//! results as JSON and JUnit XML.
//!
//! A scenario is a TOML file with a default target and a list of steps:
//!
//! ```toml
//! name = "Notepad smoke test"
//!
//! [target]
//! profile = "notepad"
//! client_area = true
//!
//! [[steps]]
//! do = "run"
//! restart = true
//!
//! [[steps]]
//! do = "type"
//! text = "hello from vink"
//!
//! [[steps]]
//! do = "expect_text"
//! text = "hello from vink"
//! ```
//!
//! While a scenario runs, a background thread keeps the last few frames of
//! the target. When a step fails, those frames and a final screenshot are
//! written to the artifacts folder, so you can see what led to the failure.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::agent::send_request;
use crate::frames::{Shot, capture};
use crate::imagediff::{self, DiffOptions, Rect};
use crate::ops::{RunOptions, UpOptions, WindowTarget};
use crate::protocol::{AgentRequest, AgentResponse, CaptureMethod, ExecShell, MouseButton};
use crate::uia::UiAction;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub name: Option<String>,
    #[serde(default)]
    pub target: WindowTarget,
    #[serde(default)]
    pub options: ScenarioOptions,
    pub steps: Vec<StepDef>,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScenarioOptions {
    /// Bring the session up before the first step.
    pub up: bool,
    /// Frames kept for the failure report (0 disables the recorder).
    pub frames_on_failure: usize,
    pub frame_interval_ms: u64,
}

impl Default for ScenarioOptions {
    fn default() -> Self {
        Self {
            up: true,
            frames_on_failure: 10,
            frame_interval_ms: 500,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct StepDef {
    /// Label shown in reports instead of the step kind.
    pub label: Option<String>,
    #[serde(flatten)]
    pub step: Step,
}

fn default_timeout() -> u64 {
    10_000
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Step {
    /// Launch the target profile's app (`vink run`).
    Run {
        profile: Option<String>,
        #[serde(default)]
        restart: bool,
        #[serde(default)]
        deploy: bool,
    },
    Launch {
        exe: String,
        #[serde(default)]
        args: Vec<String>,
        wait_process: Option<String>,
        #[serde(default = "default_timeout")]
        timeout_ms: u64,
    },
    WaitWindow {
        #[serde(default)]
        gone: bool,
        #[serde(default = "default_timeout")]
        timeout_ms: u64,
    },
    Key {
        keys: Vec<String>,
    },
    Type {
        text: String,
    },
    Click {
        x: i32,
        y: i32,
        #[serde(default)]
        button: MouseButton,
        #[serde(default)]
        double: bool,
    },
    /// UI Automation action on a named control.
    Ui {
        name: Option<String>,
        #[serde(rename = "type")]
        control_type: Option<String>,
        #[serde(default)]
        action: UiAction,
        value: Option<String>,
    },
    /// Wait until OCR finds the text in the target.
    ExpectText {
        text: String,
        #[serde(default = "default_timeout")]
        timeout_ms: u64,
        lang: Option<String>,
    },
    /// Compare the target with a baseline image.
    ExpectScreenshot {
        baseline: PathBuf,
        #[serde(default)]
        max_ratio: f64,
        #[serde(default = "default_threshold")]
        threshold: u8,
        #[serde(default)]
        masks: Vec<String>,
        max_width: Option<u32>,
    },
    Exec {
        command: String,
        #[serde(default)]
        shell: ExecShell,
        #[serde(default)]
        expect_exit: i32,
        expect_stdout: Option<String>,
        #[serde(default = "default_timeout")]
        timeout_ms: u64,
    },
    Sleep {
        ms: u64,
    },
    Kill {
        process: String,
    },
    /// Play a recording back (`vink replay`). Fails at its first deviation.
    Replay {
        file: PathBuf,
        /// Also keep the recorded pauses (2 plays them twice as fast).
        speed: Option<f64>,
        /// Replaces the timeouts of the recording.
        timeout_ms: Option<u64>,
    },
    /// Whether the target process is running.
    ExpectProcess {
        #[serde(default = "default_true")]
        running: bool,
    },
}

fn default_threshold() -> u8 {
    8
}

impl Step {
    fn kind(&self) -> &'static str {
        match self {
            Step::Run { .. } => "run",
            Step::Launch { .. } => "launch",
            Step::WaitWindow { .. } => "wait_window",
            Step::Key { .. } => "key",
            Step::Type { .. } => "type",
            Step::Click { .. } => "click",
            Step::Ui { .. } => "ui",
            Step::ExpectText { .. } => "expect_text",
            Step::ExpectScreenshot { .. } => "expect_screenshot",
            Step::Exec { .. } => "exec",
            Step::Sleep { .. } => "sleep",
            Step::Kill { .. } => "kill",
            Step::Replay { .. } => "replay",
            Step::ExpectProcess { .. } => "expect_process",
        }
    }
}

pub struct TestOptions {
    pub port: u16,
    pub update_baselines: bool,
    pub artifacts: PathBuf,
}

#[derive(Debug, Serialize)]
pub struct StepReport {
    pub index: usize,
    pub name: String,
    pub ok: bool,
    pub duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct ScenarioReport {
    pub name: String,
    pub file: String,
    pub passed: bool,
    pub duration_ms: u64,
    pub steps: Vec<StepReport>,
    /// Steps not run because an earlier one failed.
    pub skipped: usize,
}

pub fn load(path: &Path) -> Result<Scenario> {
    let text =
        fs::read_to_string(path).with_context(|| format!("Could not read {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("{} is not a valid scenario", path.display()))
}

/// Scenario files given directly or found (non-recursively) in folders.
pub fn collect(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for p in paths {
        if p.is_dir() {
            let mut found: Vec<PathBuf> = fs::read_dir(p)?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|f| f.extension().is_some_and(|e| e == "toml"))
                .collect();
            found.sort();
            files.extend(found);
        } else {
            files.push(p.clone());
        }
    }
    if files.is_empty() {
        bail!("No scenario files found");
    }
    Ok(files)
}

fn agent_ok(port: u16, req: AgentRequest) -> Result<serde_json::Value> {
    match send_request(port, &req)? {
        AgentResponse::Ok { data } => Ok(data),
        AgentResponse::Error { message, .. } => bail!("{message}"),
    }
}

fn safe_name(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Keeps the most recent frames of the target while a scenario runs.
struct FrameRing {
    stop: Arc<AtomicBool>,
    frames: Arc<Mutex<VecDeque<PathBuf>>>,
    handle: Option<std::thread::JoinHandle<()>>,
    dir: PathBuf,
}

impl FrameRing {
    fn start(shot: Shot, keep: usize, interval: Duration) -> Option<Self> {
        if keep == 0 {
            return None;
        }
        let dir = std::env::temp_dir()
            .join("vink")
            .join(format!("ring-{}", std::process::id()));
        fs::create_dir_all(&dir).ok()?;
        let stop = Arc::new(AtomicBool::new(false));
        let frames = Arc::new(Mutex::new(VecDeque::new()));
        let (s, f, d) = (stop.clone(), frames.clone(), dir.clone());
        let handle = std::thread::spawn(move || {
            let mut n = 0u64;
            while !s.load(Ordering::Relaxed) {
                let path = d.join(format!("{n:06}.png"));
                if capture(&shot, Some(path.to_string_lossy().into_owned())).is_ok() {
                    let mut q = f.lock().unwrap_or_else(|e| e.into_inner());
                    q.push_back(path);
                    while q.len() > keep {
                        if let Some(old) = q.pop_front() {
                            let _ = fs::remove_file(old);
                        }
                    }
                }
                n += 1;
                std::thread::sleep(interval);
            }
        });
        Some(Self {
            stop,
            frames,
            handle: Some(handle),
            dir,
        })
    }

    /// Copies the kept frames to `dest` in order.
    fn save(&self, dest: &Path) -> Vec<String> {
        let q = self.frames.lock().unwrap_or_else(|e| e.into_inner());
        if fs::create_dir_all(dest).is_err() {
            return Vec::new();
        }
        q.iter()
            .enumerate()
            .filter_map(|(i, src)| {
                let to = dest.join(format!("frame_{i:02}.png"));
                fs::copy(src, &to).ok().map(|_| to.display().to_string())
            })
            .collect()
    }
}

impl Drop for FrameRing {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

struct Runner<'a> {
    opts: &'a TestOptions,
    base_dir: PathBuf,
    target: WindowTarget,
    port: u16,
    artifacts: PathBuf,
}

impl Runner<'_> {
    fn resolved(&self) -> Result<crate::ops::ResolvedTarget> {
        self.target.clone().resolve(self.opts.port)
    }

    fn shot(&self, max_width: Option<u32>) -> Result<Shot> {
        let t = self.resolved()?;
        let mut shot = Shot::new(&t, max_width, CaptureMethod::Auto);
        shot.max_width = max_width;
        Ok(shot)
    }

    fn path(&self, p: &Path) -> PathBuf {
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.base_dir.join(p)
        }
    }

    /// Runs one step. Returns a note for the report on success.
    fn step(&self, step: &Step) -> Result<Option<String>> {
        let t = self.resolved()?;
        let port = self.port;
        match step {
            Step::Run {
                profile,
                restart,
                deploy,
            } => {
                let spec = profile
                    .clone()
                    .or_else(|| self.target.profile.clone())
                    .context("run needs a profile (in the step or [target])")?;
                crate::ops::run_profile(
                    self.opts.port,
                    &spec,
                    &RunOptions {
                        up: true,
                        deploy: *deploy,
                        force_deploy: false,
                        restart: *restart,
                        no_hide_rdp: false,
                        instance: None,
                        fresh: false,
                        state: None,
                        clean_state: false,
                        generation: None,
                        vram: None,
                        handover_ms: None,
                    },
                )?;
            }
            Step::Launch {
                exe,
                args,
                wait_process,
                timeout_ms,
            } => {
                agent_ok(
                    port,
                    AgentRequest::Launch {
                        exe: exe.clone(),
                        args: args.clone(),
                        env: Default::default(),
                        working_dir: None,
                        wait_process: wait_process.clone(),
                        timeout_ms: *timeout_ms,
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
            }
            Step::WaitWindow { gone, timeout_ms } => {
                agent_ok(
                    port,
                    AgentRequest::WaitWindow {
                        process_name: t.process,
                        title_contains: t.title,
                        run_id: t.run_id,
                        gone: *gone,
                        timeout_ms: *timeout_ms,
                    },
                )?;
            }
            Step::Key { keys } => {
                agent_ok(
                    port,
                    AgentRequest::Key {
                        keys: keys.clone(),
                        hold_ms: 80,
                        delay_ms: 80,
                        focus_process: t.process,
                        run_id: t.run_id,
                        frame_id: None,
                    },
                )?;
            }
            Step::Type { text } => {
                agent_ok(
                    port,
                    AgentRequest::TypeText {
                        text: text.clone(),
                        hold_ms: 20,
                        delay_ms: 25,
                        focus_process: t.process,
                        run_id: t.run_id,
                        frame_id: None,
                    },
                )?;
            }
            Step::Click {
                x,
                y,
                button,
                double,
            } => {
                agent_ok(
                    port,
                    AgentRequest::Click {
                        x: *x,
                        y: *y,
                        button: *button,
                        double: *double,
                        relative_to_process: t.process,
                        relative_to_hwnd: t.hwnd,
                        run_id: t.run_id,
                        client_area: t.client_area,
                        hold_ms: 60,
                        frame_id: None,
                    },
                )?;
            }
            Step::Ui {
                name,
                control_type,
                action,
                value,
            } => {
                let out = agent_ok(
                    port,
                    AgentRequest::UiAct {
                        hwnd: t.hwnd,
                        process_name: t.process,
                        title_contains: t.title,
                        run_id: t.run_id,
                        name: name.clone(),
                        control_type: control_type.clone(),
                        exact: false,
                        action: *action,
                        value: value.clone(),
                    },
                )?;
                return Ok(out["action"].as_str().map(|a| format!("ui: {a}")));
            }
            Step::ExpectText {
                text,
                timeout_ms,
                lang,
            } => {
                let shot = self.shot(None)?;
                let deadline = Instant::now() + Duration::from_millis(*timeout_ms);
                let seen = loop {
                    let out = crate::ocr::read(&shot, lang.as_deref())?;
                    let Some(seen) = crate::ocr::missing(&out, text) else {
                        return Ok(None);
                    };
                    if Instant::now() >= deadline {
                        break seen;
                    }
                    std::thread::sleep(Duration::from_millis(400));
                };
                bail!("Text '{text}' did not appear within {timeout_ms}ms. OCR saw: {seen:?}");
            }
            Step::ExpectScreenshot {
                baseline,
                max_ratio,
                threshold,
                masks,
                max_width,
            } => {
                let baseline = self.path(baseline);
                let frame = capture(&self.shot(*max_width)?, None)?;
                if self.opts.update_baselines || !baseline.exists() {
                    if let Some(parent) = baseline.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::copy(&frame.path, &baseline)?;
                    return Ok(Some(format!("baseline written to {}", baseline.display())));
                }
                let opts = DiffOptions {
                    threshold: *threshold,
                    masks: masks
                        .iter()
                        .map(|m| m.parse::<Rect>().map_err(anyhow::Error::msg))
                        .collect::<Result<_>>()?,
                };
                let expected = imagediff::load_png(&baseline)?;
                let d = imagediff::diff(&expected, &frame.image, &opts)?;
                if d.changed_ratio > *max_ratio {
                    let dir = self.artifacts.join("diff");
                    fs::create_dir_all(&dir)?;
                    let actual = dir.join("actual.png");
                    let highlight = dir.join("highlight.png");
                    fs::copy(&frame.path, &actual)?;
                    imagediff::write_png(
                        &highlight,
                        &imagediff::highlight(&expected, &frame.image, &opts),
                    )?;
                    bail!(
                        "{:.3}% of the pixels differ from {} (allowed {:.3}%); see {}",
                        d.changed_ratio * 100.0,
                        baseline.display(),
                        max_ratio * 100.0,
                        highlight.display()
                    );
                }
                return Ok(Some(format!("{:.4}% changed", d.changed_ratio * 100.0)));
            }
            Step::Exec {
                command,
                shell,
                expect_exit,
                expect_stdout,
                timeout_ms,
            } => {
                let out = agent_ok(
                    port,
                    AgentRequest::Exec {
                        command: command.clone(),
                        shell: *shell,
                        working_dir: None,
                        timeout_ms: *timeout_ms,
                    },
                )?;
                let code = out["exit_code"].as_i64();
                if code != Some(*expect_exit as i64) {
                    let got = match code {
                        Some(c) => c.to_string(),
                        None => "none (timed out)".into(),
                    };
                    let stderr = out["stderr"].as_str().unwrap_or_default().trim();
                    bail!("Exit code {got}, expected {expect_exit}. stderr: {stderr:?}");
                }
                if let Some(want) = expect_stdout {
                    let stdout = out["stdout"].as_str().unwrap_or_default();
                    if !stdout.contains(want.as_str()) {
                        bail!("stdout does not contain {want:?}: {stdout:?}");
                    }
                }
            }
            Step::Sleep { ms } => std::thread::sleep(Duration::from_millis(*ms)),
            Step::Kill { process } => {
                agent_ok(
                    port,
                    AgentRequest::Kill {
                        pid: None,
                        process_name: Some(process.clone()),
                        run_id: None,
                    },
                )?;
            }
            Step::Replay {
                file,
                speed,
                timeout_ms,
            } => {
                let out = crate::replay::replay(
                    &self.path(file),
                    &crate::replay::ReplayOptions {
                        speed: *speed,
                        port: Some(port),
                        timeout_ms: *timeout_ms,
                        ..Default::default()
                    },
                )?;
                if let Some(deviation) = crate::replay::deviation_text(&out) {
                    bail!("Replay stopped. {deviation}");
                }
            }
            Step::ExpectProcess { running } => {
                let out = agent_ok(
                    port,
                    AgentRequest::ProcessStatus {
                        pid: None,
                        process_name: t.process.clone(),
                    },
                )?;
                if out["running"].as_bool() != Some(*running) {
                    bail!(
                        "{} is {}running",
                        t.process.as_deref().unwrap_or("the target"),
                        if *running { "not " } else { "" }
                    );
                }
            }
        }
        Ok(None)
    }
}

pub fn run_file(path: &Path, opts: &TestOptions) -> Result<ScenarioReport> {
    let scenario = load(path)?;
    let name = scenario.name.clone().unwrap_or_else(|| {
        path.file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    let started = Instant::now();
    let target = scenario.target.clone();
    let port = crate::ops::load_optional_profile(target.profile.as_deref())?
        .map(|p| p.effective_port(opts.port))
        .unwrap_or(opts.port);
    let runner = Runner {
        opts,
        base_dir: path.parent().map(Path::to_path_buf).unwrap_or_default(),
        target,
        port,
        artifacts: opts.artifacts.join(safe_name(&name)),
    };

    let mut steps = Vec::new();
    if scenario.options.up {
        let t0 = Instant::now();
        let res = crate::ops::up(
            opts.port,
            &UpOptions {
                profile: scenario.target.profile.clone(),
                wait_ms: 60_000,
                ..Default::default()
            },
        );
        if let Err(e) = res {
            steps.push(StepReport {
                index: 0,
                name: "up".into(),
                ok: false,
                duration_ms: t0.elapsed().as_millis() as u64,
                message: Some(format!("{e:#}")),
                artifacts: Vec::new(),
            });
            return Ok(ScenarioReport {
                name,
                file: path.display().to_string(),
                passed: false,
                duration_ms: started.elapsed().as_millis() as u64,
                skipped: scenario.steps.len(),
                steps,
            });
        }
    }

    let ring = runner.shot(Some(800)).ok().and_then(|shot| {
        FrameRing::start(
            shot,
            scenario.options.frames_on_failure,
            Duration::from_millis(scenario.options.frame_interval_ms.max(100)),
        )
    });

    let mut failed_at = None;
    for (i, def) in scenario.steps.iter().enumerate() {
        let t0 = Instant::now();
        let label = def
            .label
            .clone()
            .unwrap_or_else(|| def.step.kind().to_string());
        let outcome = runner.step(&def.step);
        let mut report = StepReport {
            index: i + 1,
            name: label,
            ok: outcome.is_ok(),
            duration_ms: t0.elapsed().as_millis() as u64,
            message: match &outcome {
                Ok(note) => note.clone(),
                Err(e) => Some(format!("{e:#}")),
            },
            artifacts: Vec::new(),
        };
        if outcome.is_err() {
            let dir = runner.artifacts.join(format!("step_{:02}", i + 1));
            if let Some(r) = &ring {
                report.artifacts = r.save(&dir.join("frames"));
            }
            if let Ok(shot) = runner.shot(None) {
                let final_path = dir.join("failure.png");
                if fs::create_dir_all(&dir).is_ok()
                    && capture(&shot, Some(final_path.to_string_lossy().into_owned())).is_ok()
                {
                    report.artifacts.push(final_path.display().to_string());
                }
            }
            steps.push(report);
            failed_at = Some(i);
            break;
        }
        steps.push(report);
    }
    drop(ring);

    Ok(ScenarioReport {
        name,
        file: path.display().to_string(),
        passed: failed_at.is_none(),
        duration_ms: started.elapsed().as_millis() as u64,
        skipped: failed_at.map(|i| scenario.steps.len() - i - 1).unwrap_or(0),
        steps,
    })
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// JUnit XML: one testsuite per scenario, one testcase per step.
pub fn junit(reports: &[ScenarioReport]) -> String {
    let total: usize = reports.iter().map(|r| r.steps.len() + r.skipped).sum();
    let failures = reports.iter().filter(|r| !r.passed).count();
    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites name=\"vink\" tests=\"{total}\" failures=\"{failures}\">\n"
    );
    for r in reports {
        out.push_str(&format!(
            "  <testsuite name=\"{}\" tests=\"{}\" failures=\"{}\" skipped=\"{}\" time=\"{:.3}\" file=\"{}\">\n",
            xml_escape(&r.name),
            r.steps.len() + r.skipped,
            r.steps.iter().filter(|s| !s.ok).count(),
            r.skipped,
            r.duration_ms as f64 / 1000.0,
            xml_escape(&r.file)
        ));
        for s in &r.steps {
            out.push_str(&format!(
                "    <testcase classname=\"{}\" name=\"{:02} {}\" time=\"{:.3}\"",
                xml_escape(&r.name),
                s.index,
                xml_escape(&s.name),
                s.duration_ms as f64 / 1000.0
            ));
            if s.ok {
                out.push_str(" />\n");
            } else {
                let msg = s.message.clone().unwrap_or_default();
                out.push_str(&format!(
                    ">\n      <failure message=\"{}\">{}</failure>\n",
                    xml_escape(msg.lines().next().unwrap_or_default()),
                    xml_escape(&msg)
                ));
                if !s.artifacts.is_empty() {
                    out.push_str(&format!(
                        "      <system-out>{}</system-out>\n",
                        xml_escape(&s.artifacts.join("\n"))
                    ));
                }
                out.push_str("    </testcase>\n");
            }
        }
        out.push_str("  </testsuite>\n");
    }
    out.push_str("</testsuites>\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
name = "Notepad smoke"

[target]
profile = "notepad"
client_area = true

[options]
frames_on_failure = 3

[[steps]]
do = "run"
restart = true

[[steps]]
label = "say hello"
do = "type"
text = "hello"

[[steps]]
do = "key"
keys = ["Control+A"]

[[steps]]
do = "ui"
name = "Save"
type = "button"

[[steps]]
do = "expect_text"
text = "hello"
timeout_ms = 5000

[[steps]]
do = "expect_screenshot"
baseline = "baselines/notepad.png"
max_ratio = 0.01
masks = ["0,0,100,20"]

[[steps]]
do = "exec"
command = "echo hi"
expect_stdout = "hi"

[[steps]]
do = "expect_process"
running = false
"#;

    #[test]
    fn parses_a_scenario() {
        let s: Scenario = toml::from_str(SAMPLE).unwrap();
        assert_eq!(s.name.as_deref(), Some("Notepad smoke"));
        assert_eq!(s.target.profile.as_deref(), Some("notepad"));
        assert_eq!(s.options.frames_on_failure, 3);
        assert!(s.options.up);
        let kinds: Vec<_> = s.steps.iter().map(|d| d.step.kind()).collect();
        assert_eq!(
            kinds,
            [
                "run",
                "type",
                "key",
                "ui",
                "expect_text",
                "expect_screenshot",
                "exec",
                "expect_process"
            ]
        );
        assert_eq!(s.steps[1].label.as_deref(), Some("say hello"));
        match &s.steps[3].step {
            Step::Ui {
                name,
                control_type,
                action,
                ..
            } => {
                assert_eq!(name.as_deref(), Some("Save"));
                assert_eq!(control_type.as_deref(), Some("button"));
                assert_eq!(*action, UiAction::Invoke);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn example_scenarios_parse() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/scenarios");
        for file in collect(&[dir]).unwrap() {
            load(&file).unwrap_or_else(|e| panic!("{e:#}"));
        }
    }
    #[test]
    fn rejects_unknown_steps_and_fields() {
        assert!(toml::from_str::<Scenario>("[[steps]]\ndo = \"dance\"").is_err());
        assert!(toml::from_str::<Scenario>("colour = 1\nsteps = []").is_err());
    }

    #[test]
    fn junit_reports_failures_and_skips() {
        let reports = vec![ScenarioReport {
            name: "a <b>".into(),
            file: "a.toml".into(),
            passed: false,
            duration_ms: 1500,
            skipped: 2,
            steps: vec![
                StepReport {
                    index: 1,
                    name: "run".into(),
                    ok: true,
                    duration_ms: 1000,
                    message: None,
                    artifacts: vec![],
                },
                StepReport {
                    index: 2,
                    name: "expect_text".into(),
                    ok: false,
                    duration_ms: 500,
                    message: Some("Text \"x\" did not appear".into()),
                    artifacts: vec!["f.png".into()],
                },
            ],
        }];
        let xml = junit(&reports);
        assert!(xml.contains("tests=\"4\" failures=\"1\""));
        assert!(xml.contains("name=\"a &lt;b&gt;\""));
        assert!(xml.contains("<failure message=\"Text &quot;x&quot; did not appear\">"));
        assert!(xml.contains("<system-out>f.png</system-out>"));
        assert!(xml.contains("skipped=\"2\""));
    }

    #[test]
    fn collects_scenarios_from_folders() {
        let dir = std::env::temp_dir().join(format!("vink-scen-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("b.toml"), "steps = []").unwrap();
        fs::write(dir.join("a.toml"), "steps = []").unwrap();
        fs::write(dir.join("notes.md"), "").unwrap();
        let files = collect(std::slice::from_ref(&dir)).unwrap();
        assert_eq!(files.len(), 2);
        assert!(files[0].ends_with("a.toml"));
        assert!(collect(&[]).is_err());
        let _ = fs::remove_dir_all(dir);
    }
}
