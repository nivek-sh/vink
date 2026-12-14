//! `vink case run`: do a case again here, and say whether it ended the same.
//!
//! The steps go through `vink replay`, with one difference: what the
//! recording launched is launched from the case's profile instead, as an
//! instance of its own, with the state and the build the run had.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::package::{Outcome, Package};
use super::{Kept, cases_root, check_base, find, local_profile, missing, own_name, places};
use crate::generation::{self, Generation};
use crate::history::{Environment, LaunchContext, RunResult, StartedFrom};
use crate::imagediff::Image;
use crate::ocr::OcrOutput;
use crate::ops;
use crate::profile::Profile;
use crate::protocol::{AgentRequest, AgentResponse};
use crate::recorder::{Recorded, World};
use crate::replay::{self, Kind, ReplayOptions, Session};
use crate::runs::RunInfo;

const POLL: Duration = Duration::from_millis(250);

/// How the limit begins that says that the app is not the one of the case.
pub const OTHER_FILES: &str = "It ran with other files";

#[derive(Clone, Default)]
pub struct RunOptions {
    /// Open the session first if there is none.
    pub up: bool,
    /// Values for the variables that the case came without.
    pub env: Vec<(String, String)>,
    /// Use this generation instead of the case's, to try a fix.
    pub generation: Option<String>,
    pub allow_other_base: bool,
    /// Leave the app open at the end.
    pub keep_open: bool,
    pub replay: ReplayOptions,
}

/// Whether the case ended here as it had.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Every step went as recorded, or it failed in the same way.
    Same,
    Different,
    /// It could not be done here in a way that says anything.
    Inconclusive,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RunReport {
    pub case: String,
    pub verdict: Verdict,
    pub why: String,
    pub expected: Outcome,
    pub found: Outcome,
    pub run_id: String,
    pub instance: Option<String>,
    /// Another generation than the case's was asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
    /// How this computer differs from the one of the case.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub differences: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limits: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    pub still_open: bool,
    pub replay: Value,
}

pub fn run(port: u16, spec: &str, opts: &RunOptions) -> Result<RunReport> {
    Ready::new(spec, opts)?.run(port, opts)
}

/// A case that can run here, as it was when that was checked.
pub(super) struct Ready {
    kept: Kept,
    prof: Profile,
    recorded: Vec<Recorded>,
    limits: Vec<String>,
    /// The original files that are not the ones of the case.
    other_files: Vec<String>,
    /// Takes the place of the case's. Nobody can delete it while it is here.
    generation: Option<Generation>,
}

impl Ready {
    pub(super) fn new(spec: &str, opts: &RunOptions) -> Result<Self> {
        Self::of(Kept::open(&find(&cases_root()?, spec)?)?, opts)
    }

    pub(super) fn of(kept: Kept, opts: &RunOptions) -> Result<Self> {
        let package = &kept.package;
        let case = &package.case;
        ensure!(
            kept.local.trusted_ms.is_some(),
            "{0} was made somewhere else, and running it does its {1} steps on this computer. A person has to look at it with `vink case show {0}` and allow it with `vink case trust {0}`",
            package.id,
            package.recorded.len()
        );
        let exe = kept.exe();
        let mut prof = local_profile(package, exe)?;
        let mut unset: Vec<&String> = case.env_left_out.iter().collect();
        for (name, value) in &opts.env {
            unset.retain(|n| !n.eq_ignore_ascii_case(name));
            prof.instances.env.insert(name.clone(), value.clone());
        }
        ensure!(
            unset.is_empty(),
            "The case came without the value of some variables. Give them with --env NAME=VALUE: {}",
            unset
                .iter()
                .map(|n| n.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        let mut limits = case.limits.clone();
        let wrong = super::other_base(case, exe)?;
        if opts.generation.is_none() && !opts.allow_other_base {
            check_base(case, exe)?;
        }
        if !wrong.is_empty() {
            limits.push(format!("{OTHER_FILES}: {}", wrong.join("; ")));
        }
        let mut needed = missing(case, &prof)?;
        let mut other = None;
        if let Some(spec) = &opts.generation {
            // Found once: what an alias or `latest` names may change meanwhile.
            other = Some(generation::find_for(&prof, spec)?);
            needed.retain(|n| !n.starts_with("the generation"));
        }
        ensure!(
            needed.is_empty(),
            "The case cannot run yet. It needs {}",
            needed.join("; and ")
        );

        let mut value = serde_json::to_value(&package.recorded)?;
        places(package, exe)?.show_all(&mut value)?;
        let recorded: Vec<Recorded> = serde_json::from_value(value)?;
        Ok(Self {
            kept,
            prof,
            recorded,
            limits,
            other_files: wrong,
            generation: other,
        })
    }

    /// The case's profile, for the app here.
    pub(super) fn profile(&self) -> &Profile {
        &self.prof
    }

    pub(super) fn package(&self) -> &Package {
        &self.kept.package
    }

    pub(super) fn generation(&self) -> Option<&str> {
        let own = || {
            self.package()
                .case
                .generation
                .as_ref()
                .map(|b| b.id.as_str())
        };
        self.other_generation().or_else(own)
    }

    fn other_generation(&self) -> Option<&str> {
        self.generation.as_ref().map(|g| g.info.id.as_str())
    }

    pub(super) fn limits(&self) -> &[String] {
        &self.limits
    }

    /// Whether the app starts each time from what the case says, and not from
    /// what the last time left.
    pub(super) fn starts_anew(&self) -> Result<bool> {
        Ok(self.package().case.instance && has_files(&self.prof, &own_name(&self.package().id))?)
    }

    /// Fails if the app here is not the one it was when the case was checked.
    pub(super) fn check_same_app(&self) -> Result<()> {
        ensure!(
            super::other_base(&self.package().case, self.kept.exe())? == self.other_files,
            "The files of the app changed meanwhile"
        );
        Ok(())
    }

    pub(super) fn run(&self, port: u16, opts: &RunOptions) -> Result<RunReport> {
        let Self {
            kept,
            prof,
            recorded,
            ..
        } = self;
        let package = &kept.package;
        let case = &package.case;
        let mut starter = Starter {
            port,
            package,
            prof,
            generation: self.other_generation(),
            dir: &kept.dir,
            up: opts.up,
            warnings: Vec::new(),
        };
        let replay_opts = ReplayOptions {
            port: Some(port),
            ..opts.replay.clone()
        };
        let mut live = replay::Live::new();
        let mut start = |nth: usize, from: &LaunchContext| starter.launch(nth, from);
        let played = play(&mut live, &mut start, recorded, &kept.dir, &replay_opts);
        let warnings = starter.warnings;
        let Played { run_id, replay } = played?;
        let wait =
            Duration::from_millis(opts.replay.timeout_ms.unwrap_or(replay::DEFAULT_TIMEOUT_MS));
        let info = wait_for_end(port, &run_id, &case.outcome, &replay, wait)?;
        let found = Outcome::of(&info);
        let still_open = info.running && opts.keep_open;
        if info.running && !opts.keep_open {
            let stop = AgentRequest::Stop {
                run_id: Some(run_id.clone()),
                label: None,
                grace_ms: crate::protocol::default_grace_ms(),
            };
            let stopped = match crate::client::send_request(port, &stop) {
                Ok(AgentResponse::Ok { .. }) => Ok(()),
                Ok(AgentResponse::Error { message, .. }) => Err(anyhow::anyhow!(message)),
                Err(e) => Err(e),
            };
            stopped.context("The case ended, but its app could not be closed")?;
        }
        let (verdict, why) = judge(&case.outcome, &found, &replay);
        let here = info.origin.unwrap_or_default();
        Ok(RunReport {
            case: package.id.clone(),
            verdict,
            why,
            expected: case.outcome.clone(),
            found,
            run_id,
            instance: case.instance.then(|| own_name(&package.id)),
            generation: self.other_generation().map(str::to_string),
            differences: differences(
                (&case.environment, &case.vink_version),
                (&here.environment, &here.vink_version),
            ),
            limits: self.limits.clone(),
            warnings,
            still_open,
            replay,
        })
    }
}

/// Whether the copy `name` has files of its own, which can start anew.
fn has_files(prof: &Profile, name: &str) -> Result<bool> {
    Ok(!prof.instances.folders.is_empty()
        || prof.resolve_launch(Some(name))?.instance_dir.is_some())
}

/// Starts the app of a case from its profile.
struct Starter<'a> {
    port: u16,
    package: &'a Package,
    prof: &'a Profile,
    /// Instead of the case's.
    generation: Option<&'a str>,
    dir: &'a Path,
    up: bool,
    warnings: Vec<String>,
}

impl Starter<'_> {
    /// What the step that launches the app for the `nth` time asks for.
    fn options(&self, nth: usize, from: &LaunchContext) -> Result<ops::RunOptions> {
        let case = &self.package.case;
        let mut run = ops::RunOptions {
            up: self.up && nth == 0,
            ..Default::default()
        };
        if !case.instance {
            return Ok(run);
        }
        let name = own_name(&self.package.id);
        let has_files = has_files(self.prof, &name)?;
        run.instance = Some(name);
        let kind = from.initial_state.as_ref().map(|s| s.kind);
        // The first time nobody has used the instance, whatever the run had.
        // Later it goes on with what it has, unless the recording says so.
        let anew = nth == 0 || matches!(kind, Some(StartedFrom::Empty | StartedFrom::Saved));
        run.restart = anew;
        if anew && has_files {
            run.fresh = true;
            let own = || case.generation.as_ref().map(|b| b.id.clone());
            run.generation = self.generation.map(str::to_string).or_else(own);
            if kind == Some(StartedFrom::Saved) {
                run.state = super::state_for(case, self.prof)?;
            }
        }
        Ok(run)
    }

    fn launch(&mut self, nth: usize, from: &LaunchContext) -> Result<Value> {
        let options = self.options(nth, from)?;
        let mut out = ops::run_loaded(self.port, self.dir, self.prof, &options)?;
        let warnings = out["warnings"].as_array().into_iter().flatten();
        for warning in warnings.filter_map(Value::as_str) {
            if !self.warnings.iter().any(|w| w == warning) {
                self.warnings.push(warning.into());
            }
        }
        Ok(out["launch"].take())
    }
}

/// Starts the app: for the how-manieth time, and what the recorded launch
/// said. Answers what the agent did.
pub type Start<'a> = dyn FnMut(usize, &LaunchContext) -> Result<Value> + 'a;

/// A session where the launches of a recording go to `start`.
struct Stage<'a> {
    inner: &'a mut dyn Session,
    start: &'a mut Start<'a>,
    launched: Vec<String>,
    failed: Option<anyhow::Error>,
}

impl Session for Stage<'_> {
    fn send(&mut self, port: u16, req: &AgentRequest) -> Result<AgentResponse> {
        let AgentRequest::Launch { context, .. } = req else {
            return self.inner.send(port, req);
        };
        let from = context.as_deref().cloned().unwrap_or_default();
        match (self.start)(self.launched.len(), &from) {
            Ok(data) => {
                let id = data["run_id"].as_str();
                self.launched
                    .push(id.context("The agent did not name the run")?.into());
                Ok(AgentResponse::Ok { data })
            }
            Err(e) => {
                let text = format!("{e:#}");
                self.failed = Some(e);
                bail!(text)
            }
        }
    }

    fn world(&mut self, port: u16) -> Result<World> {
        self.inner.world(port)
    }

    fn image(&mut self, port: u16, hwnd: isize, client_area: bool) -> Result<Image> {
        self.inner.image(port, hwnd, client_area)
    }

    fn text(&mut self, port: u16, hwnd: isize, lang: Option<&str>) -> Result<OcrOutput> {
        self.inner.text(port, hwnd, lang)
    }

    fn now(&self) -> Duration {
        self.inner.now()
    }

    fn sleep(&mut self, time: Duration) {
        self.inner.sleep(time);
    }
}

#[derive(Debug)]
pub struct Played {
    /// The last run that the steps started.
    pub run_id: String,
    pub replay: Value,
}

/// Does the steps, starting the app with `start`. A step that does not go as
/// recorded is part of the result; the app not starting is an error.
pub fn play<'a>(
    session: &'a mut dyn Session,
    start: &'a mut Start<'a>,
    recorded: &[Recorded],
    folder: &Path,
    opts: &ReplayOptions,
) -> Result<Played> {
    let mut stage = Stage {
        inner: session,
        start,
        launched: Vec::new(),
        failed: None,
    };
    let replay = replay::run(&mut stage, recorded, folder, opts)?;
    if let Some(e) = stage.failed {
        return Err(e.context("The app of the case did not start"));
    }
    Ok(Played {
        run_id: stage
            .launched
            .pop()
            .context("The steps never got to start the app")?,
        replay,
    })
}

/// Whether there is more to wait for before `run` can be compared with
/// `expected`.
pub(super) fn goes_on(expected: &Outcome, run: &RunInfo) -> bool {
    if !run.running && run.result.is_some() {
        return false;
    }
    // A case exported right after the crash may have the crash but not yet
    // the result: the app was still ending.
    let ends = expected.crash.is_some()
        || matches!(
            expected.result,
            Some(RunResult::Crashed | RunResult::Exited)
        );
    ends || (expected.hung && !run.hung)
}

/// The run once it ended or hung, when it should, or as it is after `wait`.
fn wait_for_end(
    port: u16,
    run_id: &str,
    expected: &Outcome,
    replay: &Value,
    wait: Duration,
) -> Result<RunInfo> {
    let until = std::time::Instant::now() + wait;
    loop {
        let run: RunInfo = serde_json::from_value(crate::history::show(port, run_id)?)?;
        // After another difference there is nothing to wait for.
        let stopped_early = replay.get("deviation").is_some() && run.running;
        let late = std::time::Instant::now() >= until;
        if !goes_on(expected, &run) || stopped_early || late {
            return Ok(run);
        }
        std::thread::sleep(POLL);
    }
}

/// How `found` differs from the crash in `expected`, or `None` when it is the
/// same one.
fn other_crash(expected: &Outcome, found: &Outcome) -> Option<String> {
    let (Some(was), Some(now)) = (&expected.crash, &found.crash) else {
        return (expected.crash.is_some() != found.crash.is_some())
            .then(|| format!("it {}", found.text()));
    };
    let differs = |a: &Option<String>, b: &Option<String>| matches!((a, b), (Some(a), Some(b)) if !a.eq_ignore_ascii_case(b));
    if !was.exception_code.eq_ignore_ascii_case(&now.exception_code)
        || differs(&was.faulting_module, &now.faulting_module)
    {
        return Some(format!("it crashed in another way: {}", now.summary));
    }
    if differs(&was.faulting_offset, &now.faulting_offset) {
        return Some(format!(
            "it crashed with the same exception in the same module, but in another place of it: {}",
            now.summary
        ));
    }
    None
}

pub(super) fn deviation_kind(replay: &Value) -> Option<Kind> {
    serde_json::from_value(replay["deviation"]["kind"].clone()).unwrap_or_default()
}

/// Why what happened tells nothing of the app, when something else is to
/// blame for it: the steps could not be done, or somebody else closed the app.
pub(super) fn not_the_app(expected: &Outcome, found: &Outcome, replay: &Value) -> Option<String> {
    use RunResult::{Crashed, Exited, Killed, Stopped, Unknown};
    if found.result == Some(Crashed) {
        return None;
    }
    let deviation = replay::deviation_text(replay);
    if deviation_kind(replay).is_some_and(Kind::is_of_the_setup) {
        return deviation;
    }
    // After every step, it only matters if the app had to end or hang by itself.
    let closed = matches!(found.result, Some(Stopped | Killed | Unknown));
    let too_early =
        deviation.is_some() || expected.hung || matches!(expected.result, Some(Exited | Crashed));
    (closed && too_early).then(|| {
        let when = deviation.map_or_else(String::new, |d| format!(". {d}"));
        format!(
            "The app {}, and not by a step of the case{when}",
            found.text()
        )
    })
}

/// Whether the case ended here as it had, and how one can tell.
pub fn judge(expected: &Outcome, found: &Outcome, replay: &Value) -> (Verdict, String) {
    let crashed = expected.crash.is_some() || expected.result == Some(RunResult::Crashed);
    if crashed {
        let other = other_crash(expected, found);
        if found.result == Some(RunResult::Crashed) && other.is_none() {
            let mut why = match replay.get("deviation") {
                Some(d) if d["step"].is_number() => {
                    format!("The same crash, at step {}: {}", d["step"], found.text())
                }
                _ => format!("The same crash: {}", found.text()),
            };
            if !(expected.knows_the_place() && found.knows_the_place()) {
                why.push_str(
                    ". Only the exception was compared: without `crash_monitor = true` in the profile, vink does not know where in the app it was",
                );
            }
            return (Verdict::Same, why);
        }
        if found.result == Some(RunResult::Crashed) {
            return (
                Verdict::Different,
                format!("It {}, and {}", expected.text(), other.unwrap_or_default()),
            );
        }
    } else if found.result == Some(RunResult::Crashed) {
        return (
            Verdict::Different,
            format!("It {}, and here it {}", expected.text(), found.text()),
        );
    }
    if let Some(why) = not_the_app(expected, found, replay) {
        return (Verdict::Inconclusive, why);
    }
    if let Some(text) = replay::deviation_text(replay) {
        return (Verdict::Different, text);
    }
    let ended = |o: &Outcome| o.result == Some(RunResult::Exited);
    let same = if crashed {
        false
    } else if ended(expected) || ended(found) {
        ended(expected) == ended(found) && expected.exit_code == found.exit_code
    } else {
        expected.hung == found.hung
    };
    if same {
        (
            Verdict::Same,
            "Every step went as recorded, and the app ended as it had".into(),
        )
    } else {
        (
            Verdict::Different,
            format!(
                "Every step went as recorded, but the app did not end as in the case. There it {}. Here it {}",
                expected.text(),
                found.text()
            ),
        )
    }
}

/// How two computers differ in what may matter.
fn differences(there: (&Environment, &str), here: (&Environment, &str)) -> Vec<String> {
    let (was, now) = (there.0, here.0);
    let rights = |elevated: bool| {
        if elevated {
            "administrator"
        } else {
            "standard"
        }
    };
    [
        ("Windows", was.windows.clone(), now.windows.clone()),
        ("GPU", was.gpu.join(" + "), now.gpu.join(" + ")),
        ("Screen", was.screen.clone(), now.screen.clone()),
        (
            "Rights",
            rights(was.elevated).into(),
            rights(now.elevated).into(),
        ),
        ("vink", there.1.into(), here.1.into()),
    ]
    .into_iter()
    .filter(|(_, was, now)| !was.is_empty() && was != now)
    .map(|(what, was, now)| format!("{what}: it was {was}, and here it is {now}"))
    .collect()
}

impl RunReport {
    pub fn text(&self) -> String {
        let verdict = match self.verdict {
            Verdict::Same => "SAME",
            Verdict::Different => "DIFFERENT",
            Verdict::Inconclusive => "INCONCLUSIVE",
        };
        let mut out = format!(
            "{verdict}  {}\n  {}\n  Run {}\n",
            self.case, self.why, self.run_id
        );
        for (title, lines) in [
            ("This computer is not the same:", &self.differences),
            ("Limits:", &self.limits),
            ("Warnings:", &self.warnings),
        ] {
            if !lines.is_empty() {
                out.push_str(&format!("{title}\n"));
                for line in lines {
                    out.push_str(&format!("  {line}\n"));
                }
            }
        }
        if self.still_open {
            out.push_str("The app is still open.\n");
        }
        out
    }
}
