//! `vink case export`: a run and its recording as one file.
//!
//! The file leaves this computer, so it is not written the first time.
//! Export says everything that would be in it and the id of exactly that,
//! and writes it once it is told that the id was reviewed. Saves, builds,
//! dumps, output, logs and the values of variables are only in it when they
//! were asked for.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::{Value, json};

use super::package::{
    self, Build, CASE_FILE, Case, Content, Contents, EVIDENCE, GENERATION, GENERATION_FILE, IMAGES,
    Outcome, PROFILE_FILE, RECORDING_FILE, STATE, Start, StateFiles, packed,
};
use super::places::{self, Places};
use super::view::View;
use crate::generation;
use crate::history::{InitialState, LaunchContext, StartedFrom};
use crate::instances;
use crate::profile::{Profile, load_profile};
use crate::protocol::AgentRequest;
use crate::recorder::{self, Ended, Expect, Recorded};
use crate::runs::RunInfo;
use crate::state;

/// Names of what the run left, in `evidence/`: the last image before the
/// crash, the crash dump, what the app printed, and the folder of its logs.
pub const FRAME: &str = "last-frame.png";
pub const DUMP: &str = "crash.dmp";
pub const OUTPUT: &str = "output.json";
pub const LOGS: &str = "logs/";

/// What is left out of a case unless it is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Extra {
    /// The files of the saved state the run started from: somebody's saves
    State,
    /// The files of the build
    Generation,
    /// The values of the profile's variables
    Env,
    /// The crash dump: a piece of the app's memory
    Dump,
    /// What the app printed
    Output,
    /// What the app's log files gained during the run
    Logs,
}

#[derive(Debug, Clone, Default)]
pub struct ExportOptions {
    pub recording: PathBuf,
    pub out: PathBuf,
    /// Instead of the profile that the run names.
    pub profile: Option<String>,
    /// Instead of the last run that the recording starts.
    pub run: Option<String>,
    pub include: Vec<Extra>,
    /// Leave out the last image before a crash.
    pub no_frame: bool,
    /// The id that was shown, once somebody looked at what it has.
    pub reviewed: Option<String>,
    pub force: bool,
}

#[derive(Debug, Serialize)]
pub struct ExportReport {
    /// False: nothing was written, and this is what there is to review.
    pub written: bool,
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    /// Places where the name of this user or computer is still written.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub names_you: Vec<String>,
    #[serde(flatten)]
    pub case: View,
}

pub fn export(port: u16, opts: &ExportOptions) -> Result<ExportReport> {
    ensure!(
        !recorder::is_active(&opts.recording),
        "{} is still being recorded: run `vink record stop` first",
        opts.recording.display()
    );
    let recorded = recorder::load(&opts.recording)?;
    let run_id = run_of(&recorded, opts.run.as_deref())?;
    let run = crate::history::show(port, &run_id).context(
        "The history does not have the run of this recording, and only it says what the run was made of and how it ended",
    )?;
    let run: RunInfo = serde_json::from_value(run)?;
    let named = run.origin.as_ref().and_then(|o| o.profile.as_deref());
    let spec = opts.profile.as_deref().or(named).context(
        "The run does not say which profile it had: pass --profile, or start the app with `vink run` while recording",
    )?;
    let (_, prof) = load_profile(spec).with_context(|| {
        format!("Say with --profile where the profile of the run is: the run only names it, {spec}")
    })?;
    let folder = opts.recording.parent().unwrap_or(Path::new(""));
    let made = make(&recorded, folder, &run, &prof, opts)?;

    let mut report = ExportReport {
        written: false,
        file: opts.out.display().to_string(),
        next: None,
        names_you: made.names(&this_user()),
        case: made.view(),
    };
    match &opts.reviewed {
        None => {
            report.next = Some(format!(
                "Nothing was written. Look at what it has, and then run the same command with --reviewed {}",
                made.id
            ));
        }
        Some(id) => {
            ensure!(
                *id == made.id,
                "What would be exported now is {}, and not {id}: something changed since it was reviewed. Run it without --reviewed to see it",
                made.id
            );
            made.write(&opts.out, opts.force)?;
            report.written = true;
        }
    }
    Ok(report)
}

impl ExportReport {
    pub fn text(&self) -> String {
        let mut out = self.case.text();
        if !self.names_you.is_empty() {
            out.push_str("\nYour name or your computer's is still in it:\n");
            for place in &self.names_you {
                out.push_str(&format!("  {place}\n"));
            }
        }
        out.push('\n');
        match &self.next {
            Some(next) => out.push_str(next),
            None => out.push_str(&format!("Written to {}", self.file)),
        }
        out.push('\n');
        out
    }
}

/// The run to export: `asked`, or the last one that the recording starts.
fn run_of(recorded: &[Recorded], asked: Option<&str>) -> Result<String> {
    let started: Vec<&str> = recorded
        .iter()
        .filter_map(|r| Some(r.started.as_ref()?.id.as_str()))
        .collect();
    let last = started.last().context(
        "The recording does not start the app. Start the recording first, and the app with `vink run` after it",
    )?;
    match asked {
        Some(id) => {
            ensure!(
                started.contains(&id),
                "The recording does not start run {id}. It starts: {}",
                started.join(", ")
            );
            Ok(id.into())
        }
        None => Ok((*last).into()),
    }
}

/// The names that say whose computer this is.
pub fn this_user() -> Vec<String> {
    let mut names: Vec<String> = ["USERNAME", "COMPUTERNAME", "USERDOMAIN"]
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .filter(|name| name.chars().count() > 2)
        .collect();
    names.dedup();
    names
}

/// A case that is ready to be written.
pub struct Made {
    pub id: String,
    pub case: Case,
    case_json: String,
    profile: Value,
    pub(super) recorded: Vec<Recorded>,
    contents: Contents,
}

impl Made {
    pub fn view(&self) -> View {
        View::of(&self.id, &self.case, &self.profile, &self.recorded)
    }

    pub fn write(&self, out: &Path, replace: bool) -> Result<()> {
        self.contents
            .write(&self.case, &self.case_json, out, replace)
    }

    /// Where `names` are still written.
    pub fn names(&self, names: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        let mut look = |place: String, text: &str| {
            let text = text.to_lowercase();
            let found = names.iter().find(|n| text.contains(&n.to_lowercase()));
            out.extend(found.map(|name| format!("{name:?} in {place}")));
        };
        for (i, rec) in self.recorded.iter().enumerate() {
            look(
                format!("step {}", i + 1),
                &serde_json::to_string(rec).unwrap_or_default(),
            );
        }
        look(PROFILE_FILE.into(), &self.profile.to_string());
        look(CASE_FILE.into(), &self.case_json);
        out
    }
}

/// What a recorded launch says about where its files came from.
pub fn context_of(rec: &Recorded) -> LaunchContext {
    match &rec.req {
        AgentRequest::Launch {
            context: Some(context),
            ..
        } => (**context).clone(),
        _ => LaunchContext::default(),
    }
}

/// Puts the case together. `folder` is where the recording is.
pub fn make(
    recorded: &[Recorded],
    folder: &Path,
    run: &RunInfo,
    prof: &Profile,
    opts: &ExportOptions,
) -> Result<Made> {
    let wants = |extra: Extra| opts.include.contains(&extra);
    let exe = Path::new(&prof.app.launch_exe);
    let key = |path: &Path| instances::plain(path).map(|p| p.to_string_lossy().to_lowercase());
    ensure!(
        key(exe)? == key(Path::new(&run.exe))?,
        "The run was of {}, and the profile {} starts {}",
        run.exe,
        prof.app.name,
        prof.app.launch_exe
    );
    let launches: Vec<(usize, LaunchContext)> = recorded
        .iter()
        .enumerate()
        .filter(|(_, r)| r.started.is_some())
        .map(|(i, r)| (i + 1, context_of(r)))
        .collect();
    let (_, first) = launches
        .first()
        .context("The recording does not start the app")?;
    let mut limits = Vec::new();
    let mut left_out = Vec::new();
    let mut contents = Contents::default();

    let instance_dir = run
        .instance
        .as_deref()
        .map(|name| instances::instance_dir(exe, name))
        .transpose()?;
    let here = Places::of(exe, instance_dir.as_deref());

    let start = start_state(prof, first, wants(Extra::State), &mut contents, &mut limits)?;
    for (step, later) in &launches[1..] {
        let from = later.initial_state.clone().unwrap_or_default();
        ensure!(
            from.kind != StartedFrom::Saved || from.id == start.state.id,
            "Step {step} puts another saved state in the instance: a case starts from one"
        );
        ensure!(
            later.generation == first.generation,
            "Step {step} starts another generation: a case is about one"
        );
    }
    if run.instance.is_none() {
        limits.push("The app ran in its original folders, not as an instance. A case changes nothing there before it starts, so it begins with whatever the other computer has".into());
    } else if matches!(
        start.state.kind,
        StartedFrom::Inherited | StartedFrom::Unknown
    ) {
        limits.push("Nobody knows what the instance had when the run started. Somewhere else it starts empty. Record it again with `vink run --state NAME` or `--clean-state` to be sure".into());
    }

    let (build, base) = build_of(
        prof,
        first,
        run,
        wants(Extra::Generation),
        &mut contents,
        &mut limits,
    )?;
    let applied = crate::ops::applied_profile_sha256(prof, &crate::ops::RunOptions::default())?;
    if first.profile_sha256.as_ref().is_some_and(|s| *s != applied) {
        limits.push("The profile is not the one the run had: it changed since, or the run had other options. The case has the one there is now".into());
    }

    let outcome = Outcome::of(run);
    if outcome.crash.is_some() && !outcome.knows_the_place() {
        limits.push("Nobody knows where in the app the crash was, so any other crash with the same exception counts as the same. Set `crash_monitor = true` in [app] of the profile and record it again to know".into());
    }

    let (steps, images) = portable_steps(recorded, folder, &here, exe)?;
    if steps.len() < recorded.len() {
        left_out.push("the steps that stopped something the recording did not start".into());
    }
    for (name, from) in images {
        contents.add(name, Content::File(from));
    }
    step_limits(&steps, &mut limits);
    let mut text = String::new();
    for step in &steps {
        text.push_str(&serde_json::to_string(step)?);
        text.push('\n');
    }
    contents.add(RECORDING_FILE, Content::Text(text));

    let (profile, env_left_out) = portable_profile(prof, &here, wants(Extra::Env), &mut left_out)?;
    let text = serde_json::to_string_pretty(&profile)?;
    contents.add(PROFILE_FILE, Content::Text(text));
    evidence(run, opts, &mut contents, &mut left_out)?;
    if start.holds.as_ref().is_some_and(|h| !h.included) {
        left_out.push("the files of the saved state (--include state)".into());
    }
    if build.as_ref().is_some_and(|b| !b.included) {
        left_out.push("the files of the generation (--include generation)".into());
    }

    let mut outcome = serde_json::to_value(Outcome::of(run))?;
    here.hide_all(&mut outcome);
    let origin = run.origin.clone().unwrap_or_default();
    let case = Case {
        format: package::FORMAT,
        app: prof.app.name.clone(),
        found_at: Places::of(exe, None)
            .without_app()
            .hide(&instances::plain(exe)?.display().to_string()),
        instance: run.instance.is_some(),
        start,
        generation: build,
        base,
        outcome: serde_json::from_value(outcome)?,
        environment: origin.environment,
        vink_version: origin.vink_version,
        started_ms: run.started_ms,
        env_left_out,
        left_out,
        limits,
        files: contents.list()?,
    };
    package::check_steps(&steps, &case.files)?;
    let case_json = serde_json::to_string_pretty(&case)?;
    Ok(Made {
        id: package::id_of(&case_json),
        case,
        case_json,
        profile,
        recorded: steps,
        contents,
    })
}

/// The state the run started from, and its files in `contents` if `include`.
fn start_state(
    prof: &Profile,
    first: &LaunchContext,
    include: bool,
    contents: &mut Contents,
    limits: &mut Vec<String>,
) -> Result<Start> {
    let state = first.initial_state.clone().unwrap_or_default();
    if state.kind != StartedFrom::Saved {
        ensure!(
            !include,
            "The run did not start from a saved state, so there is none to include"
        );
        return Ok(Start { state, holds: None });
    }
    let exe = Path::new(&prof.app.launch_exe);
    // By what it holds: the name may stand for another one by now.
    let found = state::with_files(prof)?.into_iter().find(|(entry, _)| {
        let id = entry.info.files_sha256.as_ref().map(|s| format!("s-{s}"));
        id.is_some() && id == state.id
    });
    let Some((entry, files)) = found else {
        let name = state.name.as_deref().unwrap_or("?");
        ensure!(
            !include,
            "The saved state {name} that the run started from is not here anymore, or it was replaced"
        );
        limits.push(format!(
            "The saved state {name} that the run started from is not here anymore, so the case does not say what it held"
        ));
        return Ok(Start { state, holds: None });
    };
    let dir = PathBuf::from(&entry.dir);
    if include {
        // It must be whole: the recipient has no other.
        state::check_saved(prof, &entry.info.name)?;
    }
    let mut holds = StateFiles {
        included: include,
        ..Default::default()
    };
    for file in files {
        let path = places::portable_part(&file.path, exe)?;
        if include {
            contents.add(packed(STATE, &path), Content::File(dir.join(&file.path)));
        }
        holds.files.push(state::SavedFile { path, ..file });
    }
    for part in &entry.info.parts {
        for folder in generation::empty_folders(&dir.join(part))? {
            let part = Path::new(part).join(folder).display().to_string();
            holds.empty_folders.push(places::portable_part(&part, exe)?);
        }
    }
    Ok(Start {
        state,
        holds: Some(holds),
    })
}

/// The build of the run and the original files it needs.
fn build_of(
    prof: &Profile,
    first: &LaunchContext,
    run: &RunInfo,
    include: bool,
    contents: &mut Contents,
    limits: &mut Vec<String>,
) -> Result<(Option<Build>, Vec<state::SavedFile>)> {
    let exe = Path::new(&prof.app.launch_exe);
    let mut build = None;
    if let Some(id) = &first.generation {
        if first.generation_changed {
            limits.push(format!(
                "Some files of the generation {id} had been changed in the instance when the run started, and the case does not have those changes"
            ));
        }
        build = Some(Build {
            id: id.clone(),
            included: include,
        });
        match generation::find_for(prof, id) {
            Ok(found) => {
                if include {
                    let carried = found.carry()?;
                    contents.add(GENERATION_FILE, Content::Text(carried.manifest));
                    for (file, from) in carried.files {
                        contents.add(packed(GENERATION, &file.path), Content::File(from));
                    }
                }
                return Ok((build, found.base().to_vec()));
            }
            Err(e) if include => return Err(e),
            Err(_) => limits.push(format!(
                "The generation {id} is not here anymore, so the case does not say which original files it needs"
            )),
        }
    } else {
        ensure!(
            !include,
            "The run had no generation to include: its files came from a deploy or from the app's own folder"
        );
        limits.push("The run had no generation, so only the files listed as needed are compared on the other computer. Run it with `vink run --generation` to know the whole build".into());
    }
    let base = generation::base_files(prof, exe)?;
    if changed_since(&base, exe, run.started_ms) {
        limits.push("The app's files changed after the run started. The case needs them as they are now, and the run may have had others".into());
    }
    Ok((build, base))
}

/// Whether one of the original files was written after `when`.
fn changed_since(base: &[state::SavedFile], exe: &Path, when: u64) -> bool {
    let modified = |name: &str| {
        let path = generation::located(name, exe).ok()?;
        let time = std::fs::metadata(path).and_then(|m| m.modified()).ok()?;
        let since = time.duration_since(std::time::UNIX_EPOCH).ok()?;
        Some(since.as_millis() as u64)
    };
    base.iter()
        .any(|f| modified(&f.path).is_some_and(|t| t > when))
}

fn step_limits(steps: &[Recorded], limits: &mut Vec<String>) {
    let numbers = |of: &dyn Fn(&Recorded) -> bool| -> String {
        let found = steps.iter().enumerate().filter(|(_, r)| of(r));
        let all: Vec<String> = found.map(|(i, _)| (i + 1).to_string()).collect();
        all.join(", ")
    };
    let blocked = numbers(&|r| r.blocked.is_some());
    if !blocked.is_empty() {
        limits.push(format!(
            "The replay stops at these steps, because the recording does not have what the person typed or did: {blocked}"
        ));
    }
    let unlinked = numbers(&|r| r.unlinked.is_some() && r.blocked.is_none());
    if !unlinked.is_empty() {
        limits.push(format!(
            "These steps name no app, so the replay stops at them unless it is told to send them anyway (--allow-unlinked): {unlinked}"
        ));
    }
    let foreign = numbers(&|r| {
        let Some(target) = r.target.as_ref().filter(|_| r.unlinked.is_none()) else {
            return false;
        };
        match &target.run {
            Some(run) => !package::starts(steps, run),
            None => target.window.is_some(),
        }
    });
    if !foreign.is_empty() {
        limits.push(format!(
            "These steps are for an app that the case does not start, or for a copy that was already open: {foreign}"
        ));
    }
}

/// The name of each image in a case, and where it is.
type Images = Vec<(String, PathBuf)>;

/// The steps without folders of this computer, and the images they need: the
/// name each one gets and where it is.
///
/// A launch keeps only what tells one from another. The profile says how to
/// start the app, and its arguments and variables may be private. A stop keeps
/// only what the recording had started: `vink run` first stops the copy there
/// was, and the other person may have one of their own with that name.
fn portable_steps(
    recorded: &[Recorded],
    folder: &Path,
    here: &Places,
    exe: &Path,
) -> Result<(Vec<Recorded>, Images)> {
    let exe = exe.file_name().unwrap_or_default().to_string_lossy();
    let mut images = Images::new();
    let mut steps = Vec::new();
    for rec in recorded {
        let mut step = rec.clone();
        if matches!(
            step.req,
            AgentRequest::Stop { .. } | AgentRequest::Kill { .. }
        ) {
            let own = |e: &Ended| e.run.as_ref().is_some_and(|r| package::starts(recorded, r));
            step.ended.retain(own);
            if step.ended.is_empty() {
                continue;
            }
        }
        if matches!(step.req, AgentRequest::Launch { .. }) {
            let context = context_of(rec);
            let context = LaunchContext {
                initial_state: context
                    .initial_state
                    .map(|s| InitialState { note: None, ..s }),
                generation: context.generation,
                ..Default::default()
            };
            step.req = serde_json::from_value(json!({
                "op": "launch", "exe": exe, "context": context,
            }))?;
        }
        for check in &mut step.wait {
            if let Expect::Image { file, .. } = &mut check.on {
                let from = folder.join(&*file);
                ensure!(from.is_file(), "{} is missing", from.display());
                let name = match images.iter().find(|(_, path)| *path == from) {
                    Some((name, _)) => name.clone(),
                    None => {
                        let name = format!("{IMAGES}{}.png", images.len() + 1);
                        images.push((name.clone(), from));
                        name
                    }
                };
                *file = name.into();
            }
        }
        let mut value = serde_json::to_value(&step)?;
        here.hide_all(&mut value);
        steps.push(serde_json::from_value(value)?);
    }
    Ok((steps, images))
}

/// The profile for another computer, and the variables that lost their value.
fn portable_profile(
    prof: &Profile,
    here: &Places,
    with_env: bool,
    left_out: &mut Vec<String>,
) -> Result<(Value, Vec<String>)> {
    let mut prof = prof.clone();
    // The generation is what the deploy made, and its commands are for the
    // folders of whoever builds the app.
    if !prof.deploy.is_empty() {
        prof.deploy.clear();
        left_out.push("the profile's [[deploy]] steps".into());
    }
    if prof.session.startup_apps {
        prof.session.startup_apps = false;
        left_out.push("the profile's startup_apps, which would open the other person's".into());
    }
    prof.generations.source = None;
    prof.session.port = None;
    let mut env_left_out = Vec::new();
    if !with_env {
        prof.instances.env.retain(|name, value| {
            // `{instance_dir}\saves` is where the app has to look, for anyone.
            let is_place = value.starts_with('{');
            if !is_place {
                env_left_out.push(name.clone());
            }
            is_place
        });
    }
    if !env_left_out.is_empty() {
        left_out.push(format!(
            "the value of {} (--include env)",
            env_left_out.join(", ")
        ));
    }
    let mut value = serde_json::to_value(&prof)?;
    here.hide_all(&mut value);
    Ok((value, env_left_out))
}

/// The files the run left, when they were asked for.
fn evidence(
    run: &RunInfo,
    opts: &ExportOptions,
    contents: &mut Contents,
    left_out: &mut Vec<String>,
) -> Result<()> {
    let wants = |extra: Extra| opts.include.contains(&extra);
    let crash = run.crash.as_ref();
    let kept = run.evidence.as_ref();
    let files = [
        (
            FRAME,
            crash.and_then(|c| c.last_frame_path.as_ref()),
            !opts.no_frame,
            "the last image before the crash",
        ),
        (
            DUMP,
            crash.and_then(|c| c.minidump_path.as_ref()),
            wants(Extra::Dump),
            "the crash dump (--include dump)",
        ),
        (
            OUTPUT,
            kept.and_then(|e| e.output.as_ref()),
            wants(Extra::Output),
            "what the app printed (--include output)",
        ),
    ];
    for (name, from, wanted, what) in files {
        match from.filter(|p| Path::new(p).is_file()) {
            Some(path) if wanted => {
                contents.add(format!("{EVIDENCE}{name}"), Content::File(path.into()));
            }
            Some(_) => left_out.push(what.into()),
            None if wanted && name != FRAME => {
                let keep = if name == OUTPUT { "output" } else { "dump" };
                bail!(
                    "The run left no {name} to include, or it was deleted. vink only keeps it if [history] keep in the profile has {keep:?} when the run starts"
                )
            }
            None => {}
        }
    }
    let logs = kept.map(|e| e.logs.as_slice()).unwrap_or_default();
    let gained: Vec<(PathBuf, u64, u64)> = logs
        .iter()
        .filter_map(|log| Some((PathBuf::from(&log.path), log.from, log.to?)))
        .filter(|(path, from, to)| to > from && path.is_file())
        .collect();
    if !wants(Extra::Logs) {
        if !gained.is_empty() {
            left_out.push("what its log files gained (--include logs)".into());
        }
        return Ok(());
    }
    ensure!(
        !gained.is_empty(),
        "No log file gained anything during the run"
    );
    for (i, (path, from, to)) in gained.into_iter().enumerate() {
        let file = path.file_name().unwrap_or_default().to_string_lossy();
        let name = format!("{EVIDENCE}{LOGS}{}-{file}", i + 1);
        contents.add(name, Content::Span(path, from, to));
    }
    Ok(())
}
