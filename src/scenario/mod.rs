//! `vink test`: run scenario files against a Child Session and report the
//! results as JSON and JUnit XML. No AI model takes part in it.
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
//! do = "click"
//! on = { name = "Add new tab", type = "button" }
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
//! This module has the format. `steps.rs` does the steps, with the waits and the
//! matching of `vink replay`. `compile.rs` writes a scenario from a recording:
//! `learn.rs` finds out what each of its clicks was on, and `cast.rs` how to
//! name its apps and windows.

mod cast;
pub mod compile;
#[cfg(test)]
mod compile_tests;
mod file;
mod learn;
mod report;
mod run;
mod steps;
#[cfg(test)]
mod tests;

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Deserializer};

pub use self::report::{TestOptions, junit};
pub use self::run::run_file;
use crate::limits::Limits;
use crate::ops::WindowTarget;
use crate::protocol::{ExecShell, GamepadStep, MouseButton, VisualCondition};
use crate::recorder::{Expect, RunState};
use crate::uia::UiAction;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub name: Option<String>,
    #[serde(default, deserialize_with = "target")]
    pub target: WindowTarget,
    #[serde(default)]
    pub options: ScenarioOptions,
    /// Do the steps several times and, after the last one, measure the app
    /// that they started.
    pub limits: Option<Limits>,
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
    /// Before each input, wait until the window has not changed for this long
    /// (0: do not wait).
    pub settle_ms: u64,
    /// The longest that wait may take: an animation never settles.
    pub settle_timeout_ms: u64,
}

impl Default for ScenarioOptions {
    fn default() -> Self {
        Self {
            up: true,
            frames_on_failure: 10,
            frame_interval_ms: 500,
            settle_ms: 0,
            settle_timeout_ms: 3_000,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct StepDef {
    /// Label shown in reports instead of the step kind.
    pub label: Option<String>,
    /// The window this step is for, when it is not the scenario's. A title
    /// alone names another window of the same app.
    #[serde(default, deserialize_with = "step_target")]
    pub target: Option<WindowTarget>,
    #[serde(flatten)]
    pub step: Step,
}

/// A target, refusing the keys that `WindowTarget` would ignore.
fn target<'de, D: Deserializer<'de>>(d: D) -> Result<WindowTarget, D::Error> {
    const KEYS: [&str; 7] = [
        "profile",
        "instance",
        "run_id",
        "process",
        "title",
        "hwnd",
        "client_area",
    ];
    let table = toml::Table::deserialize(d)?;
    if let Some(key) = table.keys().find(|k| !KEYS.contains(&k.as_str())) {
        return Err(serde::de::Error::custom(format!(
            "unknown field `{key}` in target, expected one of {}",
            KEYS.join(", ")
        )));
    }
    table.try_into().map_err(serde::de::Error::custom)
}

fn step_target<'de, D: Deserializer<'de>>(d: D) -> Result<Option<WindowTarget>, D::Error> {
    target(d).map(Some)
}

fn default_timeout() -> u64 {
    10_000
}

fn default_true() -> bool {
    true
}

fn default_threshold() -> u8 {
    8
}

/// How much a part of the window may differ from its image. More than for a
/// whole window: a button under the mouse or with the focus looks different.
const PLACE_THRESHOLD: u8 = 16;
const PLACE_MAX_RATIO: f64 = 0.05;

/// Where in the window a step uses the mouse: a control, a text that OCR
/// reads, a picture or, as the last resort, a position.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Place {
    /// Name and type of a UI Automation control.
    pub name: Option<String>,
    #[serde(rename = "type")]
    pub control_type: Option<String>,
    /// The name must be equal, not only contain this one.
    pub exact: bool,
    pub text: Option<String>,
    /// OCR language tag.
    pub lang: Option<String>,
    /// PNG of a part of the window, relative to the scenario.
    pub image: Option<PathBuf>,
    pub threshold: Option<u8>,
    pub max_ratio: Option<f64>,
    /// A point of the control, text or image, from its top left corner. Its
    /// center by default.
    pub at: Option<[i32; 2]>,
    pub x: Option<i32>,
    pub y: Option<i32>,
    /// Size of the window that x and y are for. The step fails in another one.
    pub window: Option<[i32; 2]>,
    /// What x, y and window count from, instead of the target's setting.
    pub client_area: Option<bool>,
}

impl Place {
    /// What to look for; `None` for a position.
    pub fn look(&self) -> Option<Expect> {
        if let Some(text) = &self.text {
            return Some(Expect::Text {
                text: text.clone(),
                lang: self.lang.clone(),
            });
        }
        if let Some(file) = &self.image {
            return Some(Expect::Image {
                file: file.clone(),
                client_area: true,
                threshold: self.threshold.unwrap_or(PLACE_THRESHOLD),
                max_ratio: self.max_ratio.unwrap_or(PLACE_MAX_RATIO),
                masks: Vec::new(),
            });
        }
        (self.name.is_some() || self.control_type.is_some()).then(|| Expect::Ui {
            name: self.name.clone(),
            control_type: self.control_type.clone(),
            exact: self.exact,
        })
    }

    pub fn point(&self) -> Option<(i32, i32)> {
        self.x.zip(self.y)
    }

    /// For messages.
    pub fn describe(&self) -> String {
        match (self.look(), &self.image) {
            (_, Some(file)) => format!("what {} shows", file.display()),
            (Some(on), None) => on.describe(),
            (None, None) => {
                let (x, y) = self.point().unwrap_or_default();
                format!("the position {x}, {y}")
            }
        }
    }

    fn check(&self) -> Result<()> {
        let control = self.name.is_some() || self.control_type.is_some();
        let point = self.x.is_some() || self.y.is_some();
        let ways = [control, self.text.is_some(), self.image.is_some(), point];
        if ways.iter().filter(|w| **w).count() != 1 {
            bail!("`on` needs one of: name and type, text, image, or x and y");
        }
        if point && self.point().is_none() {
            bail!("`on` needs both x and y");
        }
        if point && self.at.is_some() {
            bail!("`at` is for a control, a text or an image; with x and y, change those");
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case", deny_unknown_fields)]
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
        /// How long each one stays down (default 80).
        hold_ms: Option<u64>,
    },
    /// Keys that stay down until `key_up`, or until the scenario ends.
    KeyDown {
        keys: Vec<String>,
    },
    KeyUp {
        #[serde(default)]
        keys: Vec<String>,
    },
    Type {
        text: Option<String>,
        /// Environment variable that has the text, for what must not be in
        /// the file.
        text_env: Option<String>,
    },
    Click {
        x: Option<i32>,
        y: Option<i32>,
        /// Instead of x and y: waits for it, and clicks it wherever it is.
        on: Option<Place>,
        #[serde(default)]
        button: MouseButton,
        #[serde(default)]
        double: bool,
        hold_ms: Option<u64>,
        #[serde(default = "default_timeout")]
        timeout_ms: u64,
    },
    /// Press the mouse on a place and let go of it `by` pixels from there.
    Drag {
        on: Place,
        by: [i32; 2],
        #[serde(default)]
        button: MouseButton,
        duration_ms: Option<u64>,
        #[serde(default = "default_timeout")]
        timeout_ms: u64,
    },
    /// Turn the wheel: up when `delta` is positive.
    Scroll {
        delta: i32,
        #[serde(default)]
        horizontal: bool,
        /// The middle of the window by default.
        on: Option<Place>,
        #[serde(default = "default_timeout")]
        timeout_ms: u64,
    },
    /// Put the cursor somewhere without clicking.
    Move {
        on: Place,
        #[serde(default = "default_timeout")]
        timeout_ms: u64,
    },
    /// Move the mouse as a game sees it, such as to turn the camera.
    MouseMoveRelative {
        dx: i32,
        dy: i32,
        #[serde(default)]
        duration_ms: u64,
    },
    Gamepad {
        #[serde(default)]
        slot: u8,
        #[serde(default, deserialize_with = "crate::protocol::strict_gamepad_steps")]
        steps: Vec<GamepadStep>,
        #[serde(default)]
        hold: bool,
        #[serde(default)]
        reset: bool,
        #[serde(default)]
        disconnect: bool,
    },
    /// Copy a text, without pasting it.
    Clipboard {
        text: String,
    },
    /// UI Automation action on a named control, once it is there.
    Ui {
        name: Option<String>,
        #[serde(rename = "type")]
        control_type: Option<String>,
        #[serde(default)]
        exact: bool,
        #[serde(default)]
        action: UiAction,
        value: Option<String>,
        #[serde(default = "default_timeout")]
        timeout_ms: u64,
    },
    /// Wait until the window settles, changes or shows something.
    Wait {
        until: VisualCondition,
        #[serde(default = "default_quiet")]
        quiet_ms: u64,
        threshold: Option<f64>,
        #[serde(default = "default_timeout")]
        timeout_ms: u64,
    },
    /// Wait until OCR finds the text in the target.
    ExpectText {
        text: String,
        #[serde(default = "default_timeout")]
        timeout_ms: u64,
        lang: Option<String>,
    },
    /// Wait until the target has a control like this.
    ExpectUi {
        name: Option<String>,
        #[serde(rename = "type")]
        control_type: Option<String>,
        #[serde(default)]
        exact: bool,
        #[serde(default = "default_timeout")]
        timeout_ms: u64,
    },
    /// Wait until the target looks like a baseline image.
    ExpectScreenshot {
        baseline: PathBuf,
        #[serde(default)]
        max_ratio: f64,
        #[serde(default = "default_threshold")]
        threshold: u8,
        #[serde(default)]
        masks: Vec<String>,
        max_width: Option<u32>,
        #[serde(default = "default_timeout")]
        timeout_ms: u64,
    },
    /// Wait until the target's run is in this state (`vink health`).
    ExpectHealth {
        state: RunState,
        #[serde(default = "default_timeout")]
        timeout_ms: u64,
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
    /// Stop the target's run.
    Stop {},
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
    /// Always fails: somebody still has to write this step.
    Todo {
        what: String,
    },
}

fn default_quiet() -> u64 {
    500
}

impl Step {
    fn kind(&self) -> &'static str {
        match self {
            Step::Run { .. } => "run",
            Step::Launch { .. } => "launch",
            Step::WaitWindow { .. } => "wait_window",
            Step::Key { .. } => "key",
            Step::KeyDown { .. } => "key_down",
            Step::KeyUp { .. } => "key_up",
            Step::Type { .. } => "type",
            Step::Click { .. } => "click",
            Step::Drag { .. } => "drag",
            Step::Scroll { .. } => "scroll",
            Step::Move { .. } => "move",
            Step::MouseMoveRelative { .. } => "mouse_move_relative",
            Step::Gamepad { .. } => "gamepad",
            Step::Clipboard { .. } => "clipboard",
            Step::Ui { .. } => "ui",
            Step::Wait { .. } => "wait",
            Step::ExpectText { .. } => "expect_text",
            Step::ExpectUi { .. } => "expect_ui",
            Step::ExpectScreenshot { .. } => "expect_screenshot",
            Step::ExpectHealth { .. } => "expect_health",
            Step::Exec { .. } => "exec",
            Step::Sleep { .. } => "sleep",
            Step::Kill { .. } => "kill",
            Step::Stop {} => "stop",
            Step::Replay { .. } => "replay",
            Step::ExpectProcess { .. } => "expect_process",
            Step::Todo { .. } => "todo",
        }
    }

    /// What the format alone cannot say.
    fn check(&self) -> Result<()> {
        match self {
            Step::Click { x, y, on, .. } => match on {
                Some(place) if x.is_none() && y.is_none() => place.check(),
                None if x.is_some() && y.is_some() => Ok(()),
                _ => bail!("give either `on`, or x and y"),
            },
            Step::Drag { on, .. } | Step::Move { on, .. } | Step::Scroll { on: Some(on), .. } => {
                on.check()
            }
            Step::Type { text, text_env } if text.is_some() == text_env.is_some() => {
                bail!("give either `text` or `text_env`")
            }
            Step::Ui {
                name: None,
                control_type: None,
                ..
            }
            | Step::ExpectUi {
                name: None,
                control_type: None,
                ..
            } => bail!("give the control's name, its type, or both"),
            _ => Ok(()),
        }
    }
}

/// Reads a scenario; `name` is what errors call it.
fn parse(text: &str, name: &str) -> Result<Scenario> {
    let scenario: Scenario =
        toml::from_str(text).with_context(|| format!("{name} is not a valid scenario"))?;
    for (i, def) in scenario.steps.iter().enumerate() {
        let at = || format!("{name}: step {} ({})", i + 1, def.step.kind());
        def.step.check().with_context(at)?;
    }
    if let Some(limits) = &scenario.limits {
        limits.check().with_context(|| name.to_string())?;
        let starts = |d: &StepDef| matches!(d.step, Step::Run { .. } | Step::Launch { .. });
        if !scenario.steps.iter().any(starts) {
            bail!(
                "{name}: [limits] needs a `run` or `launch` step: each measurement starts the app again"
            );
        }
    }
    Ok(scenario)
}

pub fn load(path: &Path) -> Result<Scenario> {
    let text =
        fs::read_to_string(path).with_context(|| format!("Could not read {}", path.display()))?;
    parse(&text, &path.display().to_string())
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
