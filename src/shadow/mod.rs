//! `vink shadow`: do the same recorded steps in two running copies of an app,
//! and find the first one after which they are not the same. Experimental.
//!
//! The steps come from a recording (`vink record`) of one copy. It already
//! says which app each action was for, in points of its window, and what to
//! wait for. `replay` does the steps: each copy has a `Replayer` of its own,
//! tied to its run. `imagediff` and `compare` judge what they show.
//!
//! A step goes to both or to neither: first both must be ready for it
//! (`Replayer::ready`), then it is sent to one and right after to the other.
//! After it, a checkpoint waits until both look the same for a moment. So a
//! slower load is not a difference, and what is still different when the time
//! is over is one.
//!
//! - `guard`: what each copy can reach, and when everything stops.
//! - `look`: one comparison of state, windows and pictures.
//! - `pair`: the steps, the checkpoints and the verdict.
//! - `report`: the result, as JSON and as text.
//! - `evidence`: the folder that keeps the first difference.

mod evidence;
mod guard;
mod look;
mod pair;
mod report;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::core::BOOL;

use self::pair::Verdict;
pub use self::report::{exit_code, render_text};
use crate::dispatch::op_name;
use crate::imagediff::Rect;
use crate::profile::ShadowSection;
use crate::protocol::{AgentRequest, VisualCondition};
use crate::recorder::{DEFAULT_MAX_RATIO, DEFAULT_THRESHOLD, Recorded, RunRef, Target};
use crate::replay::{DEFAULT_SETTLE_MS, DEFAULT_SIZE_TOLERANCE, DEFAULT_TIMEOUT_MS, Live};
use crate::runs::RunInfo;
use crate::turns::Controller;
use crate::uia::UiAction;

/// The copies, as results name them.
pub const SIDES: [&str; 2] = ["a", "b"];

/// How long a whole comparison may take.
pub const DEFAULT_MAX_MS: u64 = 600_000;

/// The arguments of `vink shadow` and `vink_shadow`.
#[derive(Debug, Clone, Default, Deserialize, clap::Args)]
pub struct Options {
    /// Recording of one copy of the app, made with `vink record`
    #[serde(rename = "recording_path")]
    pub file: PathBuf,
    /// Profile of the app. With one --instance, a is the unnamed copy and b is that one; with two, they are a and b. With --run, only its [shadow] settings are used
    #[arg(short = 'P', long)]
    pub profile: Option<String>,
    /// With --profile: instance name(s) to compare (pass once or twice)
    #[arg(long = "instance", value_name = "NAME")]
    #[serde(default)]
    pub instances: Vec<String>,
    /// The run ids of the two copies, a and then b (from `vink launch` or `vink run`)
    #[arg(long = "run", value_name = "RUN_ID")]
    #[serde(default)]
    pub run_ids: Vec<String>,
    /// Longest wait for both copies to be ready for a step, and to be the same after it (default: [shadow] timeout_ms, else 15000)
    #[arg(long, value_name = "MS")]
    pub timeout_ms: Option<u64>,
    /// How long both must stay the same after a step before the next one (default: [shadow] settle_ms, else 500). Raise it if the app answers late
    #[arg(long, value_name = "MS")]
    pub settle_ms: Option<u64>,
    /// Longest time for the whole comparison; 0 sets no limit (default 600000)
    #[arg(long, value_name = "MS")]
    pub max_ms: Option<u64>,
    /// Do not compare between steps recorded less than this apart (default 0: compare after each step)
    #[arg(long, value_name = "MS")]
    pub burst_ms: Option<u64>,
    /// Largest per-channel difference (0-255) still counted as equal (default: [shadow] threshold, else 8)
    #[arg(long)]
    pub threshold: Option<u8>,
    /// Largest share of changed pixels (0.0-1.0) that still counts as the same picture (default: [shadow] max_ratio, else 0.01)
    #[arg(long)]
    pub max_ratio: Option<f64>,
    /// Region of the window to ignore, as x,y,width,height (repeatable; added to [shadow] ignore)
    #[arg(long = "mask", value_name = "X,Y,W,H")]
    #[serde(default)]
    pub masks: Vec<String>,
    /// Compare windows, and act on them, whatever their titles are (default: [shadow] any_title)
    #[arg(long)]
    #[serde(default)]
    pub any_title: bool,
    /// Pixels a side each window may differ from its recorded size (default 4)
    #[arg(long, value_name = "PX")]
    pub size_tolerance: Option<u32>,
    /// Compare the title bar and borders too
    #[arg(long)]
    #[serde(default)]
    pub window_frame: bool,
    /// Do not compare what the windows show
    #[arg(long)]
    #[serde(default)]
    pub no_image: bool,
    /// Error lines that only one copy writes to its output or logs count as a difference
    #[arg(long)]
    #[serde(default)]
    pub log_errors: bool,
    /// Keep the evidence of the first difference in a new folder inside this one (default: vink\shadow in the temporary folder)
    #[arg(short, long = "out", value_name = "DIR")]
    pub out_dir: Option<PathBuf>,
}

/// What counts as the same, and how long to wait for it.
#[derive(Debug, Clone)]
pub struct Rules {
    pub timeout_ms: Option<u64>,
    pub settle: Duration,
    pub limit: Option<Duration>,
    pub burst_ms: u64,
    pub threshold: u8,
    pub max_ratio: f64,
    pub ignore: Vec<Rect>,
    pub any_title: bool,
    pub size_tolerance: u32,
    pub client_area: bool,
    pub image: bool,
    pub log_errors: bool,
}

/// `x,y,width,height`, where the far corner fits too.
fn region(text: &str) -> Result<Rect> {
    let r: Rect = text.parse().map_err(anyhow::Error::msg)?;
    if r.x.checked_add(r.width).is_none() || r.y.checked_add(r.height).is_none() {
        bail!("The region '{text}' is too large");
    }
    Ok(r)
}

impl Rules {
    pub fn new(opts: &Options, profile: &ShadowSection) -> Result<Self> {
        let ignore = profile.ignore.iter().chain(&opts.masks);
        let ignore = ignore.map(|m| region(m)).collect::<Result<_>>()?;
        let max_ratio = opts.max_ratio.or(profile.max_ratio);
        let max_ratio = max_ratio.unwrap_or(DEFAULT_MAX_RATIO);
        if !(0.0..1.0).contains(&max_ratio) {
            bail!("max_ratio must be at least 0 and less than 1, got {max_ratio}");
        }
        let threshold = opts.threshold.or(profile.threshold);
        let settle = opts.settle_ms.or(profile.settle_ms);
        let max_ms = opts.max_ms.unwrap_or(DEFAULT_MAX_MS);
        Ok(Self {
            timeout_ms: opts.timeout_ms.or(profile.timeout_ms),
            settle: Duration::from_millis(settle.unwrap_or(DEFAULT_SETTLE_MS)),
            limit: (max_ms > 0).then(|| Duration::from_millis(max_ms)),
            burst_ms: opts.burst_ms.unwrap_or(0),
            threshold: threshold.unwrap_or(DEFAULT_THRESHOLD),
            max_ratio,
            ignore,
            any_title: opts.any_title || profile.any_title,
            size_tolerance: opts.size_tolerance.unwrap_or(DEFAULT_SIZE_TOLERANCE),
            client_area: !opts.window_frame,
            image: !opts.no_image,
            log_errors: opts.log_errors,
        })
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS))
    }
}

/// A step that both copies do.
#[derive(Debug)]
pub struct Action {
    /// Its place in the recording, from 1.
    pub step: usize,
    pub op: String,
    pub rec: Recorded,
}

/// A recording, ready to be done twice.
#[derive(Debug)]
pub struct Plan {
    /// The only run it is for.
    pub run: RunRef,
    pub recorded: Vec<Recorded>,
    pub actions: Vec<Action>,
    /// Steps that neither copy does, and why.
    pub skipped: Vec<Value>,
}

enum Use {
    Do,
    Skip(&'static str),
    Refuse(String),
}

/// What to do with a recorded request.
fn use_of(rec: &Recorded) -> Use {
    use AgentRequest as R;
    let refuse = |why: &str| Use::Refuse(why.into());
    if rec.v.is_none() {
        return refuse("an older vink recorded it, without the app it was for");
    }
    match &rec.req {
        R::Launch { .. } => return Use::Skip("the two copies are already open"),
        R::Stop { .. } | R::Kill { .. } => {
            return Use::Skip("vink shadow leaves both copies open");
        }
        R::Exec { .. } => return refuse("a command is for the whole session, not for one copy"),
        R::ClipboardSet { .. } => {
            return refuse("both copies share the clipboard; record the text with `vink type`");
        }
        R::UiAct {
            action: UiAction::Click,
            ..
        } => {
            return refuse(
                "a UI Automation click uses the mouse that all apps share; record it with `vink click`",
            );
        }
        R::WaitVisual {
            condition: VisualCondition::Changed,
            ..
        } => {
            return Use::Skip(
                "the change could be over in one copy while the other is watched; the checkpoints wait for both",
            );
        }
        _ => {}
    }
    if let Some(why) = &rec.unlinked {
        return Use::Refuse(why.clone());
    }
    match (&rec.target, &rec.req) {
        (Some(t), _) if t.run.is_some() => Use::Do,
        (Some(_), _) => refuse(
            "its app was started outside vink; record one started with `vink run` or `vink launch`",
        ),
        (None, R::WaitVisual { .. } | R::WaitWindow { .. }) => {
            Use::Skip("it waits for something that is not the app's")
        }
        // It let go of the key everywhere: here, in each copy.
        (None, R::KeyUp { .. }) => Use::Do,
        (None, _) => refuse("it does not say which app it is for"),
    }
}

fn op_of(rec: &Recorded) -> String {
    match rec.req {
        // A line of checks only.
        AgentRequest::Ping => "expect".into(),
        _ => op_name(&rec.req),
    }
}

/// Checks that every step can be done in two copies, before anything is sent.
pub fn plan(mut recorded: Vec<Recorded>) -> Result<Plan> {
    let mut refused = Vec::new();
    let mut skipped = Vec::new();
    let mut wanted = Vec::new();
    let mut runs: Vec<RunRef> = Vec::new();
    for (i, rec) in recorded.iter().enumerate() {
        let (step, op) = (i + 1, op_of(rec));
        match use_of(rec) {
            Use::Do => wanted.push(i),
            Use::Skip(why) => {
                skipped.push(json!({ "step": step, "op": op, "why": why }));
                continue;
            }
            Use::Refuse(why) => {
                refused.push(format!("step {step} ({op}): {why}"));
                continue;
            }
        }
        let run = rec.target.as_ref().and_then(|t| t.run.as_ref());
        if let Some(run) = run
            && !runs.iter().any(|r| r.id == run.id)
        {
            runs.push(run.clone());
        }
    }
    if !refused.is_empty() {
        let more = refused.len().saturating_sub(5);
        refused.truncate(5);
        if more > 0 {
            refused.push(format!("and {more} more"));
        }
        bail!(
            "This recording cannot be done in two copies. Nothing was sent.\n  {}",
            refused.join("\n  ")
        );
    }
    let run = match &runs[..] {
        [only] => only.clone(),
        [] => bail!("The recording has no step for an app, so there is nothing to compare"),
        many => {
            let names = many.iter().map(|r| format!("{} ({})", r.name(), r.id));
            let names: Vec<_> = names.collect();
            bail!(
                "The recording has steps for {} runs, and vink cannot know which one the two copies stand for: {}. Record the steps of one copy only. Nothing was sent.",
                many.len(),
                names.join(", ")
            )
        }
    };
    for rec in &mut recorded {
        if rec.target.is_none() && matches!(rec.req, AgentRequest::KeyUp { .. }) {
            rec.target = Some(Target {
                run: Some(run.clone()),
                window: None,
            });
        }
    }
    let action = |i: usize| Action {
        step: i + 1,
        op: op_of(&recorded[i]),
        rec: recorded[i].clone(),
    };
    Ok(Plan {
        actions: wanted.into_iter().map(action).collect(),
        run,
        recorded,
        skipped,
    })
}

fn describe(run: &RunInfo) -> String {
    crate::runs::describe(&run.run_id, run.label.as_deref())
}

/// Chooses the two copies and checks that each can be driven by itself. Says
/// why not before anything is sent.
pub fn choose(
    runs: &[RunInfo],
    profile: Option<&str>,
    opts: &Options,
    recorded: &RunRef,
) -> Result<[RunInfo; 2]> {
    let (a, b) = crate::compare::select_pair(runs, profile, &opts.instances, &opts.run_ids)?;
    let pair = [a, b];
    for (run, name) in pair.iter().zip(SIDES) {
        let who = describe(run);
        let alike = runs.iter().filter(|r| r.running && r.label == run.label);
        let alike: Vec<_> = alike.map(describe).collect();
        if opts.run_ids.is_empty() && alike.len() > 1 {
            bail!(
                "{} running copies could be {name}: {}. Name both copies with --run (run_ids). Nothing was sent.",
                alike.len(),
                alike.join(", ")
            );
        }
        let exe = RunRef::of(run).exe;
        if !exe.eq_ignore_ascii_case(&recorded.exe) {
            bail!(
                "The recording is of {}, but {name} is {exe}, {who}. Nothing was sent.",
                recorded.exe
            );
        }
        if run.own_input.is_empty() {
            bail!(
                "{name}, {who}, has no keyboard and mouse of its own, so its input could reach another app. Start both copies with `--input shim`, or with `input = \"shim\"` in [app] of the profile. Nothing was sent."
            );
        }
        if run.controller == Some(Controller::Person) {
            bail!(
                "A person has control of {name}, {who}. Wait until they give it back. Nothing was sent."
            );
        }
    }
    Ok(pair)
}

/// Set by Ctrl+C.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn on_ctrl(event: u32) -> BOOL {
    // Ctrl+C or Ctrl+Break, once. The second time, and when the console
    // closes, Windows ends the process, and the agent lets go of what it held.
    let first = event <= 1 && !INTERRUPTED.swap(true, Ordering::SeqCst);
    if first {
        eprintln!("Stopping: letting go of both copies. Press Ctrl+C again to end now.");
    }
    BOOL(i32::from(first))
}

/// Lets a comparison of this process end cleanly with Ctrl+C.
pub fn stop_on_ctrl_c() {
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(on_ctrl), true);
    }
}

/// Compares two running copies, and keeps the evidence if they differ. An
/// error means that nothing was sent.
pub fn run(default_port: u16, opts: &Options) -> Result<Value> {
    crate::compare::validate_selector(opts.profile.as_deref(), &opts.instances, &opts.run_ids)?;
    let profile = crate::ops::load_optional_profile(opts.profile.as_deref())?;
    let section = profile.as_ref().map(|p| p.shadow.clone());
    let rules = Rules::new(opts, &section.unwrap_or_default())?;
    let port = profile
        .as_ref()
        .map_or(default_port, |p| p.effective_port(default_port));
    let recorded = crate::recorder::load(&opts.file)?;
    let folder = opts.file.parent().unwrap_or(Path::new(""));
    crate::replay::check_images(&recorded, folder)?;
    let plan = plan(recorded)?;

    for feature in ["run_target", "app_input", "attachments"] {
        crate::client::require(port, feature)?;
    }
    let runs = crate::ops::fetch_runs(port)?;
    let name = profile.as_ref().map(|p| p.app.name.as_str());
    let copies = choose(&runs, name, opts, &plan.run)?;
    let ids = copies.each_ref().map(|r| r.run_id.clone());
    let mut trace = pair::compare(&mut Live::new(), port, ids, &plan, folder, &rules, &|| {
        INTERRUPTED.load(Ordering::SeqCst)
    });
    if !crate::client::has_feature(port, "control_turns") {
        trace.warnings.push(
            "This agent does not say when a person takes control of an app, so that was not watched."
                .into(),
        );
    }
    let mut out = report::report(&opts.file, &copies, &plan, &rules, &trace);
    if !matches!(trace.verdict, Verdict::Equal) {
        let root = match &opts.out_dir {
            Some(dir) => dir.clone(),
            None => std::env::temp_dir().join("vink").join("shadow"),
        };
        evidence::keep(&root, &mut out, &plan, &rules, &trace);
    }
    Ok(out)
}
