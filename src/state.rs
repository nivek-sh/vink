//! Saved states of an instance (E6.1).
//!
//! An instance keeps what it changes in its store (`instances.rs`). Its
//! state is the part of that store named by the profile's `[state] paths`,
//! or all of it. A saved state is a copy of that part: the files the
//! instance changed or created and its marks for deleted originals, never
//! the game itself. Restoring puts that part of the store back as it was,
//! so a run starts from a known state.
//!
//! A crash leaves its state in the instance, and nothing changes it until
//! the instance is touched again. So before `vink run` or `vink state
//! restore` touch it, the state of a crashed run is kept as
//! `failed-<run>`.
//!
//! All of this runs in the client, with the user's own rights. The elevated
//! agent never copies inside folders the user controls, where a link could
//! make it read or write as an administrator. Copies never follow links.

use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::instances::{self, Files, InstanceVars, TemplateVars};
use crate::profile::Profile;

/// Description of a saved state, at its root.
pub const STATE_FILE: &str = "state.json";
/// Names of the states kept after a crash start with this.
pub const FAILED_PREFIX: &str = "failed-";
/// States left by crashes kept per app when `[state] keep_failures` is unset.
pub const DEFAULT_KEEP_FAILURES: usize = 5;
/// Subfolder of a store used for `{instance_dir}` (see `instances.rs`).
const DATA: &str = "data";

/// Where saved states live: `%LOCALAPPDATA%\vink\states`.
pub fn states_root() -> Result<PathBuf> {
    Ok(instances::stores_root()?.with_file_name("states"))
}

/// Where the saved states of `exe` live.
fn app_states(exe: &Path) -> Result<PathBuf> {
    Ok(states_root()?.join(instances::app_key(exe)?))
}

/// A state name becomes a folder name.
pub fn check_state_name(name: &str) -> Result<()> {
    let ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    ensure!(
        (1..=64).contains(&name.len())
            && name.chars().all(ok)
            && name.starts_with(|c: char| c.is_ascii_alphanumeric()),
        "State name {name:?} is not valid: use 1 to 64 letters, digits, -, _ or ., starting with a letter or digit"
    );
    Ok(())
}

/// The run whose crash left a state.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Failure {
    pub run_id: String,
    /// When the run started (ms since the Unix epoch): run ids repeat after
    /// the agent restarts.
    pub started_ms: u64,
    /// What the crash was, as the agent summed it up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// `state.json`: what a saved state holds.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StateInfo {
    pub name: String,
    /// The app (`C:\...\app.exe`).
    pub exe: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The instance it was saved from.
    pub instance: String,
    /// Milliseconds since the Unix epoch.
    pub created_ms: u64,
    /// The parts of the store it holds, relative to the store
    /// (`C\Users\me\Documents\My Game`, `data`).
    pub parts: Vec<String>,
    /// The same parts, as the app sees them.
    pub paths: Vec<String>,
    pub files: u64,
    pub bytes: u64,
    /// Set when it was kept because a run crashed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<Failure>,
}

/// One part of an instance's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    /// Relative to the store.
    pub rel: PathBuf,
    /// As the app sees it.
    pub shown: PathBuf,
}

/// The part of an instance that is its state.
#[derive(Debug, Clone)]
pub struct Scope {
    pub exe: PathBuf,
    pub profile: Option<String>,
    pub instance: String,
    pub store: PathBuf,
    pub parts: Vec<Part>,
}

/// `path` relative to `base`, comparing names as Windows does, or `None`
/// when it is not inside it.
fn inside(path: &Path, base: &Path) -> Option<PathBuf> {
    let mut rest = path.components();
    for wanted in base.components() {
        let got = rest.next()?;
        if !got
            .as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&wanted.as_os_str().to_string_lossy())
        {
            return None;
        }
    }
    Some(rest.as_path().to_path_buf())
}

impl Scope {
    /// The state of `instance` of a profile's app.
    pub fn of_profile(prof: &Profile, instance: &str) -> Result<Self> {
        let exe = Path::new(&prof.app.launch_exe);
        let files = Files::of(exe, &prof.instance(instance))?;
        let uses_dir = prof.resolve_launch(Some(instance))?.instance_dir.is_some();
        Self::new(
            exe,
            Some(&prof.app.name),
            instance,
            instances::store_dir(exe, instance)?,
            files.as_ref(),
            uses_dir,
            &prof.state.paths,
        )
    }

    fn new(
        exe: &Path,
        profile: Option<&str>,
        instance: &str,
        store: PathBuf,
        files: Option<&Files>,
        uses_dir: bool,
        paths: &[String],
    ) -> Result<Self> {
        ensure!(
            files.is_some() || uses_dir,
            "Instance {instance} has no files of its own, so it has no state to keep: list its folders in [instances] folders, or use {{instance_dir}} in [instances] args or env"
        );
        let data = store.join(DATA);
        let part_of = |path: &Path| -> Result<Part> {
            if let Some(rest) = inside(path, &data) {
                return Ok(Part {
                    rel: Path::new(DATA).join(rest),
                    shown: path.to_path_buf(),
                });
            }
            let stored = files.and_then(|f| f.stored(path)).with_context(|| {
                format!(
                    "{} is not inside [instances] folders or {{instance_dir}}, so the instance does not keep its own version of it",
                    path.display()
                )
            })?;
            Ok(Part {
                rel: stored
                    .strip_prefix(&store)
                    .context("The instance keeps it outside its store")?
                    .to_path_buf(),
                shown: path.to_path_buf(),
            })
        };
        let mut parts = Vec::new();
        if paths.is_empty() {
            for folder in files.map(|f| f.folders.as_slice()).unwrap_or_default() {
                parts.push(part_of(folder)?);
            }
            if uses_dir {
                parts.push(Part {
                    rel: DATA.into(),
                    shown: data.clone(),
                });
            }
        } else {
            for path in paths {
                let (expanded, _) = instances::expand_template(
                    path,
                    &TemplateVars {
                        exe,
                        instance: Some(InstanceVars {
                            name: instance,
                            dir: &data,
                        }),
                    },
                )
                .with_context(|| format!("[state] paths: {path:?}"))?;
                let full = PathBuf::from(&expanded);
                ensure!(
                    full.is_absolute(),
                    "[state] paths: {path:?} is not a full path: start it with a drive or a {{variable}}"
                );
                let full = instances::plain(&full)?;
                parts.push(part_of(&full).with_context(|| format!("[state] paths: {path:?}"))?);
            }
        }
        // A part inside another one is already copied with it.
        let all = parts.clone();
        parts.retain(|p| {
            !all.iter()
                .any(|o| inside(&p.rel, &o.rel).is_some_and(|rest| !rest.as_os_str().is_empty()))
        });
        let mut seen = std::collections::HashSet::new();
        parts.retain(|p| seen.insert(p.rel.to_string_lossy().to_lowercase()));
        Ok(Self {
            exe: exe.to_path_buf(),
            profile: profile.map(str::to_string),
            instance: instance.to_string(),
            store,
            parts,
        })
    }
}

/// What a copy did.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Copied {
    pub files: u64,
    pub bytes: u64,
    /// Files it could not copy (locked, or links), with why.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
}

/// Copies `src` to `dst`, never following links or junctions. A missing
/// `src` copies nothing: that part is as the originals are.
fn copy_tree(src: &Path, dst: &Path, out: &mut Copied) -> Result<()> {
    let meta = match std::fs::symlink_metadata(src) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("Could not read {}", src.display())),
    };
    if instances::is_reparse_point(&meta) {
        out.skipped
            .push(format!("{}: a link, not followed", src.display()));
        return Ok(());
    }
    if meta.is_dir() {
        std::fs::create_dir_all(dst)
            .with_context(|| format!("Could not create {}", dst.display()))?;
        let entries =
            std::fs::read_dir(src).with_context(|| format!("Could not list {}", src.display()))?;
        for entry in entries {
            let entry = entry.with_context(|| format!("Could not list {}", src.display()))?;
            copy_tree(&entry.path(), &dst.join(entry.file_name()), out)?;
        }
        return Ok(());
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Could not create {}", parent.display()))?;
    }
    match std::fs::copy(src, dst) {
        Ok(bytes) => {
            out.files += 1;
            out.bytes += bytes;
        }
        Err(e) => out.skipped.push(format!("{}: {e}", src.display())),
    }
    Ok(())
}

/// A part from `state.json`, checked to stay inside the folder it is joined to.
fn relative(part: &str) -> Result<PathBuf> {
    let path = PathBuf::from(part);
    ensure!(
        !part.is_empty() && path.components().all(|c| matches!(c, Component::Normal(_))),
        "{part:?} in {STATE_FILE} is not a part of an instance"
    );
    Ok(path)
}

fn read_info(dir: &Path) -> Option<StateInfo> {
    let path = dir.join(STATE_FILE);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if instances::is_reparse_point(&meta) || !meta.is_file() {
        return None;
    }
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// `vink state save`.
#[derive(Debug, Clone, Serialize)]
pub struct SaveReport {
    pub name: String,
    pub instance: String,
    pub dir: String,
    pub paths: Vec<String>,
    #[serde(flatten)]
    pub copied: Copied,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<Failure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Saves the state of `scope` as `name` in `app_dir`.
fn save_in(
    app_dir: &Path,
    scope: &Scope,
    name: &str,
    replace: bool,
    failure: Option<Failure>,
) -> Result<SaveReport> {
    check_state_name(name)?;
    let dir = app_dir.join(name);
    ensure!(
        replace || std::fs::symlink_metadata(&dir).is_err(),
        "State {name} already exists: replace it with --force (force: true), or pick another name"
    );
    // Written aside first: a failed copy leaves no half state behind.
    let temp = app_dir.join(format!(".partial-{name}-{}", instances::now_ms()));
    std::fs::create_dir_all(&temp)
        .with_context(|| format!("Could not create {}", temp.display()))?;
    let written = (|| -> Result<(StateInfo, Copied)> {
        let mut copied = Copied::default();
        for part in &scope.parts {
            copy_tree(
                &scope.store.join(&part.rel),
                &temp.join(&part.rel),
                &mut copied,
            )?;
        }
        let info = StateInfo {
            name: name.to_string(),
            exe: instances::plain(&scope.exe)?.display().to_string(),
            profile: scope.profile.clone(),
            instance: scope.instance.clone(),
            created_ms: instances::now_ms(),
            parts: scope
                .parts
                .iter()
                .map(|p| p.rel.display().to_string())
                .collect(),
            paths: scope
                .parts
                .iter()
                .map(|p| p.shown.display().to_string())
                .collect(),
            files: copied.files,
            bytes: copied.bytes,
            failure,
        };
        std::fs::write(temp.join(STATE_FILE), serde_json::to_string_pretty(&info)?)
            .context("Could not write the state's description")?;
        Ok((info, copied))
    })();
    let (info, copied) = match written {
        Ok(done) => done,
        Err(e) => {
            let _ = instances::remove_store(&temp);
            return Err(e);
        }
    };
    if replace {
        instances::remove_store(&dir)?;
    }
    if let Err(e) = std::fs::rename(&temp, &dir) {
        let _ = instances::remove_store(&temp);
        return Err(e).with_context(|| format!("Could not move the state to {}", dir.display()));
    }
    Ok(SaveReport {
        name: info.name,
        instance: info.instance,
        dir: dir.display().to_string(),
        paths: info.paths,
        copied,
        failure: info.failure,
        warning: None,
    })
}

/// `vink state restore` and `vink run --state`.
#[derive(Debug, Clone, Serialize)]
pub struct RestoreReport {
    pub name: String,
    pub instance: String,
    /// The instance it was saved from.
    pub saved_from: String,
    pub paths: Vec<String>,
    #[serde(flatten)]
    pub copied: Copied,
}

/// Puts the state saved in `dir` back into the instance kept in `store`.
fn restore_in(dir: &Path, store: &Path, instance: &str) -> Result<RestoreReport> {
    let name = dir
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let info = read_info(dir).with_context(|| {
        format!("There is no saved state {name} for this app: `vink state list` shows them")
    })?;
    let parts = info
        .parts
        .iter()
        .map(|p| relative(p))
        .collect::<Result<Vec<_>>>()?;
    let mut copied = Copied::default();
    for part in &parts {
        let target = store.join(part);
        instances::remove_store(&target)?;
        copy_tree(&dir.join(part), &target, &mut copied)?;
    }
    Ok(RestoreReport {
        name,
        instance: instance.to_string(),
        saved_from: info.instance,
        paths: info.paths,
        copied,
    })
}

/// Deletes the state of `scope`: those parts start from the originals again.
fn clean_scope(scope: &Scope) -> Result<Vec<String>> {
    for part in &scope.parts {
        instances::remove_store(&scope.store.join(&part.rel))?;
    }
    Ok(scope
        .parts
        .iter()
        .map(|p| p.shown.display().to_string())
        .collect())
}

/// One saved state, as `vink state list` shows it.
#[derive(Debug, Clone, Serialize)]
pub struct StateEntry {
    pub app_key: String,
    pub dir: String,
    #[serde(flatten)]
    pub info: StateInfo,
}

/// The saved states under `root`, newest first; only those of `app_key`
/// when given.
fn list_in(root: &Path, app_key: Option<&str>) -> Vec<StateEntry> {
    let mut found = Vec::new();
    let apps = std::fs::read_dir(root).into_iter().flatten().flatten();
    for app in apps {
        let key = app.file_name().to_string_lossy().into_owned();
        if app_key.is_some_and(|k| !k.eq_ignore_ascii_case(&key)) {
            continue;
        }
        let states = std::fs::read_dir(app.path())
            .into_iter()
            .flatten()
            .flatten();
        for state in states {
            let name = state.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            if let Some(info) = read_info(&state.path()) {
                found.push(StateEntry {
                    app_key: key.clone(),
                    dir: state.path().display().to_string(),
                    info,
                });
            }
        }
    }
    found.sort_by_key(|s| std::cmp::Reverse(s.info.created_ms));
    found
}

/// Removes the oldest states left by crashes in `app_dir`, keeping `keep`.
fn prune_failures_in(app_dir: &Path, keep: usize) -> Vec<String> {
    let (Some(root), Some(key)) = (app_dir.parent(), app_dir.file_name()) else {
        return Vec::new();
    };
    let key = key.to_string_lossy();
    list_in(root, Some(&key))
        .into_iter()
        .filter(|s| s.info.failure.is_some())
        .skip(keep)
        .filter(|s| instances::remove_store(Path::new(&s.dir)).is_ok())
        .map(|s| s.info.name)
        .collect()
}

/// The name for the state a crashed run left, unless it is already kept.
fn failure_name(app_dir: &Path, failure: &Failure) -> Option<String> {
    let root = app_dir.parent()?;
    let key = app_dir.file_name()?.to_string_lossy().into_owned();
    let kept = list_in(root, Some(&key));
    if kept.iter().any(|s| {
        s.info
            .failure
            .as_ref()
            .is_some_and(|f| f.run_id == failure.run_id && f.started_ms == failure.started_ms)
    }) {
        return None;
    }
    let plain = format!("{FAILED_PREFIX}{}", failure.run_id);
    let name = if kept.iter().any(|s| s.info.name == plain) {
        format!("{plain}-{}", failure.started_ms)
    } else {
        plain
    };
    check_state_name(&name).ok().map(|_| name)
}

/// The last run of `instance` of the profile, if it ended in a crash.
fn last_failure(port: u16, prof: &Profile, instance: &str) -> Option<Failure> {
    let label = format!("{}@{instance}", prof.app.name);
    let request = crate::protocol::AgentRequest::Runs {
        run_id: None,
        label: None,
    };
    let reply =
        crate::agent::send_request_with_timeout(port, &request, std::time::Duration::from_secs(3))
            .ok()?;
    let crate::protocol::AgentResponse::Ok { data } = reply else {
        return None;
    };
    let runs: Vec<crate::runs::RunInfo> = serde_json::from_value(data["runs"].clone()).ok()?;
    crashed_last(runs, &label)
}

/// The failure of the newest run labelled `label`, if it ended in a crash.
fn crashed_last(runs: Vec<crate::runs::RunInfo>, label: &str) -> Option<Failure> {
    let last = runs
        .into_iter()
        .filter(|r| {
            r.label
                .as_deref()
                .is_some_and(|l| l.eq_ignore_ascii_case(label))
        })
        .max_by_key(|r| r.started_ms)?;
    if last.running {
        return None;
    }
    let crash = last.crash?;
    Some(Failure {
        run_id: last.run_id,
        started_ms: last.started_ms,
        summary: Some(crash.summary),
    })
}

/// Keeps the state the last run of `instance` left if it crashed, before
/// anything changes it. `None` when there is nothing to keep.
pub fn keep_failure(port: u16, prof: &Profile, instance: &str) -> Result<Option<SaveReport>> {
    let keep = prof.state.keep_failures.unwrap_or(DEFAULT_KEEP_FAILURES);
    if keep == 0 {
        return Ok(None);
    }
    let Some(failure) = last_failure(port, prof, instance) else {
        return Ok(None);
    };
    let scope = Scope::of_profile(prof, instance)?;
    let app_dir = app_states(&scope.exe)?;
    let Some(name) = failure_name(&app_dir, &failure) else {
        return Ok(None);
    };
    let report = save_in(&app_dir, &scope, &name, false, Some(failure))?;
    prune_failures_in(&app_dir, keep);
    Ok(Some(report))
}

/// Whether `instance` of the profile runs now. Fails when the agent is
/// there but did not answer, since then nobody knows.
fn is_running(port: u16, prof: &Profile, instance: &str) -> Result<bool> {
    let state = instances::RunningState::query_agent(port);
    if let Some(reason) = &state.unknown {
        bail!(
            "Could not tell whether instance {instance} is running: the agent did not answer ({reason})"
        );
    }
    let key = instances::app_key(Path::new(&prof.app.launch_exe))?;
    Ok(state.is_running(Some(&prof.app.name), &key, instance))
}

fn ensure_stopped(port: u16, prof: &Profile, spec: &str, instance: &str) -> Result<()> {
    ensure!(
        !is_running(port, prof, instance)?,
        "Instance {instance} of {} is running: stop it first with `vink stop --profile {spec} --instance {instance}`",
        prof.app.name
    );
    Ok(())
}

/// `vink state save`: saves the state of `instance` of a profile.
pub fn save(
    port: u16,
    spec: &str,
    instance: &str,
    name: &str,
    replace: bool,
) -> Result<SaveReport> {
    let (_, prof) = crate::profile::load_profile(spec)?;
    let scope = Scope::of_profile(&prof, instance)?;
    let running = is_running(port, &prof, instance).unwrap_or(false);
    let mut report = save_in(&app_states(&scope.exe)?, &scope, name, replace, None)?;
    if running {
        report.warning = Some(
            "The instance was running: files it was writing may be cut short, and locked ones are listed as skipped".into(),
        );
    }
    Ok(report)
}

/// `vink state restore`, with the state a crash left kept first.
#[derive(Debug, Clone, Serialize)]
pub struct RestoreOutcome {
    #[serde(flatten)]
    pub restored: RestoreReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_state: Option<SaveReport>,
}

/// Puts the saved state `name` back into a stopped instance.
pub fn restore(port: u16, spec: &str, instance: &str, name: &str) -> Result<RestoreOutcome> {
    let (_, prof) = crate::profile::load_profile(spec)?;
    ensure_stopped(port, &prof, spec, instance)?;
    let failure_state = keep_failure(port, &prof, instance)?;
    let restored = restore_profile(&prof, instance, name)?;
    Ok(RestoreOutcome {
        restored,
        failure_state,
    })
}

/// Restores without checks; the caller made sure the instance is stopped.
pub fn restore_profile(prof: &Profile, instance: &str, name: &str) -> Result<RestoreReport> {
    check_state_name(name)?;
    // Only an instance with files of its own has somewhere to put it.
    let scope = Scope::of_profile(prof, instance)?;
    restore_in(&app_states(&scope.exe)?.join(name), &scope.store, instance)
}

/// Fails unless the profile's app has a saved state `name`.
pub fn check_saved(prof: &Profile, name: &str) -> Result<()> {
    check_state_name(name)?;
    let dir = app_states(Path::new(&prof.app.launch_exe))?.join(name);
    ensure!(
        read_info(&dir).is_some(),
        "There is no saved state {name} for {}: `vink state list` shows them",
        prof.app.name
    );
    Ok(())
}

/// `vink run --clean-state`: the instance's state starts from the originals.
pub fn clean_profile(prof: &Profile, instance: &str) -> Result<Vec<String>> {
    clean_scope(&Scope::of_profile(prof, instance)?)
}

/// `vink state list`.
#[derive(Debug, Clone, Serialize)]
pub struct ListReport {
    pub states_dir: String,
    pub states: Vec<StateEntry>,
}

/// Lists saved states, only a profile's app's when given.
pub fn list(spec: Option<&str>) -> Result<ListReport> {
    let root = states_root()?;
    let key = match spec {
        Some(spec) => {
            let (_, prof) = crate::profile::load_profile(spec)?;
            Some(instances::app_key(Path::new(&prof.app.launch_exe))?)
        }
        None => None,
    };
    Ok(ListReport {
        states_dir: root.display().to_string(),
        states: list_in(&root, key.as_deref()),
    })
}

/// `vink state rm`.
#[derive(Debug, Clone, Serialize)]
pub struct RemoveReport {
    pub removed: String,
    pub dir: String,
}

/// Removes the saved state `name` of a profile's app.
pub fn remove(spec: &str, name: &str) -> Result<RemoveReport> {
    let (_, prof) = crate::profile::load_profile(spec)?;
    check_saved(&prof, name)?;
    let dir = app_states(Path::new(&prof.app.launch_exe))?.join(name);
    instances::remove_store(&dir)?;
    Ok(RemoveReport {
        removed: name.to_string(),
        dir: dir.display().to_string(),
    })
}

fn count_files(n: u64) -> String {
    if n == 1 {
        "1 file".into()
    } else {
        format!("{n} files")
    }
}

fn skipped_lines(out: &mut String, copied: &Copied) {
    if !copied.skipped.is_empty() {
        out.push_str(&format!("Skipped {}:\n", copied.skipped.len()));
        for line in &copied.skipped {
            out.push_str(&format!("  {line}\n"));
        }
    }
}

pub fn render_save_text(report: &SaveReport) -> String {
    let mut out = format!(
        "Saved state {} from instance {}: {}, {}.\n",
        report.name,
        report.instance,
        count_files(report.copied.files),
        instances::format_bytes(report.copied.bytes)
    );
    if let Some(failure) = &report.failure {
        out.push_str(&format!(
            "Kept because run {} crashed{}.\n",
            failure.run_id,
            failure
                .summary
                .as_deref()
                .map(|s| format!(": {s}"))
                .unwrap_or_default()
        ));
    }
    skipped_lines(&mut out, &report.copied);
    if let Some(warning) = &report.warning {
        out.push_str(&format!("Warning: {warning}.\n"));
    }
    out
}

pub fn render_restore_text(outcome: &RestoreOutcome) -> String {
    let mut out = String::new();
    if let Some(kept) = &outcome.failure_state {
        out.push_str(&render_save_text(kept));
    }
    let r = &outcome.restored;
    out.push_str(&format!(
        "Restored state {} (saved from instance {}) into instance {}: {}, {}.\n",
        r.name,
        r.saved_from,
        r.instance,
        count_files(r.copied.files),
        instances::format_bytes(r.copied.bytes)
    ));
    skipped_lines(&mut out, &r.copied);
    out
}

pub fn render_list_text(report: &ListReport) -> String {
    if report.states.is_empty() {
        return format!("No saved states in {}.\n", report.states_dir);
    }
    let headers = ["NAME", "APP", "INSTANCE", "SAVED", "FILES", "SIZE", "CRASH"];
    let rows: Vec<[String; 7]> = report
        .states
        .iter()
        .map(|s| {
            [
                s.info.name.clone(),
                s.info.profile.clone().unwrap_or_else(|| s.info.exe.clone()),
                s.info.instance.clone(),
                instances::format_timestamp_utc(s.info.created_ms),
                s.info.files.to_string(),
                instances::format_bytes(s.info.bytes),
                s.info
                    .failure
                    .as_ref()
                    .map(|f| f.summary.clone().unwrap_or_else(|| f.run_id.clone()))
                    .unwrap_or_else(|| "-".into()),
            ]
        })
        .collect();
    let mut widths = headers.map(str::len);
    for row in &rows {
        for (w, col) in widths.iter_mut().zip(row) {
            *w = (*w).max(col.chars().count());
        }
    }
    let mut out = String::new();
    let header = headers.map(str::to_string);
    for row in std::iter::once(&header).chain(&rows) {
        let cols: Vec<String> = row
            .iter()
            .zip(widths)
            .enumerate()
            .map(|(i, (col, w))| {
                if i == row.len() - 1 {
                    col.clone()
                } else {
                    format!("{col:<w$}")
                }
            })
            .collect();
        out.push_str(cols.join("  ").trim_end());
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);

    impl Temp {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "vink-state-{tag}-{}-{}",
                std::process::id(),
                instances::now_ms()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = instances::remove_store(&self.0);
        }
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn read(path: &Path) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    /// An instance of `C:\Game\game.exe` that keeps its own `C:\Game` and
    /// `C:\Saves`, stored in `store`.
    fn scope(store: &Path, paths: &[&str], uses_dir: bool) -> Result<Scope> {
        let files = Files {
            store: store.to_path_buf(),
            folders: vec![PathBuf::from(r"C:\Game"), PathBuf::from(r"C:\Saves")],
        };
        Scope::new(
            Path::new(r"C:\Game\game.exe"),
            Some("game"),
            "b",
            store.to_path_buf(),
            Some(&files),
            uses_dir,
            &paths.iter().map(|p| p.to_string()).collect::<Vec<_>>(),
        )
    }

    fn rels(scope: &Scope) -> Vec<String> {
        scope
            .parts
            .iter()
            .map(|p| p.rel.display().to_string())
            .collect()
    }

    #[test]
    fn the_state_is_the_named_paths_or_every_own_folder() {
        let store = Path::new(r"C:\store");
        assert_eq!(
            rels(&scope(store, &[], true).unwrap()),
            [r"C\Game", r"C\Saves", "data"]
        );
        assert_eq!(
            rels(&scope(store, &[], false).unwrap()),
            [r"C\Game", r"C\Saves"]
        );
        assert_eq!(
            rels(
                &scope(
                    store,
                    &[
                        r"C:\saves\slot1",
                        r"C:\Game\settings.ini",
                        "{instance_dir}/cache"
                    ],
                    true
                )
                .unwrap()
            ),
            [r"C\saves\slot1", r"C\Game\settings.ini", r"data\cache"]
        );
        // A part inside another one is not listed twice.
        assert_eq!(
            rels(&scope(store, &[r"C:\Saves", r"C:\Saves\slot1"], false).unwrap()),
            [r"C\Saves"]
        );
        let outside = scope(store, &[r"C:\Elsewhere\file.txt"], false).unwrap_err();
        assert!(format!("{outside:#}").contains("not inside"), "{outside:#}");
        let none = Scope::new(
            Path::new(r"C:\Game\game.exe"),
            None,
            "b",
            store.to_path_buf(),
            None,
            false,
            &[],
        )
        .unwrap_err();
        assert!(none.to_string().contains("no files of its own"), "{none}");
    }

    #[test]
    fn a_saved_state_comes_back_and_leaves_the_rest_of_the_instance_alone() {
        let temp = Temp::new("roundtrip");
        let store = temp.0.join("store");
        let app = temp.0.join("states").join("game-1234");
        let saves = store.join(r"C\Saves");
        let deployed = store.join(r"C\Game\mods\my_mod.dll");
        write(&saves.join("slot1.sav"), "level 3");
        write(&saves.join("gone.sav.vink-deleted"), "");
        write(&deployed, "build 1");
        let scope = scope(&store, &[r"C:\Saves"], false).unwrap();

        let saved = save_in(&app, &scope, "level3", false, None).unwrap();
        assert_eq!((saved.copied.files, saved.copied.bytes), (2, 7));
        assert!(save_in(&app, &scope, "level3", false, None).is_err());

        // Play on: the save changes, a new one appears, a new build is deployed.
        write(&saves.join("slot1.sav"), "level 9");
        write(&saves.join("slot2.sav"), "new");
        std::fs::remove_file(saves.join("gone.sav.vink-deleted")).unwrap();
        write(&deployed, "build 2");

        let restored = restore_in(&app.join("level3"), &store, "b").unwrap();
        assert_eq!(restored.saved_from, "b");
        assert_eq!(read(&saves.join("slot1.sav")).as_deref(), Some("level 3"));
        assert!(saves.join("gone.sav.vink-deleted").exists());
        assert!(!saves.join("slot2.sav").exists());
        assert_eq!(read(&deployed).as_deref(), Some("build 2"));

        // Cleaning drops the saves only.
        assert_eq!(clean_scope(&scope).unwrap(), [r"C:\Saves"]);
        assert!(!saves.exists());
        assert_eq!(read(&deployed).as_deref(), Some("build 2"));

        let listed = list_in(app.parent().unwrap(), Some("game-1234"));
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].info.parts, [r"C\Saves"]);
        assert!(list_in(app.parent().unwrap(), Some("other-1")).is_empty());
    }

    #[test]
    fn a_state_with_nothing_saved_brings_the_originals_back() {
        let temp = Temp::new("empty");
        let store = temp.0.join("store");
        let app = temp.0.join("states").join("game-1234");
        let scope = scope(&store, &[r"C:\Saves"], false).unwrap();
        save_in(&app, &scope, "clean", false, None).unwrap();
        write(&store.join(r"C\Saves\slot1.sav"), "played");
        restore_in(&app.join("clean"), &store, "b").unwrap();
        assert!(!store.join(r"C\Saves").exists());
    }

    #[test]
    fn crashes_keep_their_state_once_and_only_the_newest_few() {
        let temp = Temp::new("failures");
        let store = temp.0.join("store");
        let app = temp.0.join("states").join("game-1234");
        write(&store.join(r"C\Saves\slot1.sav"), "broken");
        let scope = scope(&store, &[], false).unwrap();
        let failure = |run: &str, started_ms| Failure {
            run_id: run.into(),
            started_ms,
            summary: Some("exception 0xC0000005".into()),
        };

        let first = failure("r1-1", 10);
        let name = failure_name(&app, &first).unwrap();
        assert_eq!(name, "failed-r1-1");
        save_in(&app, &scope, &name, false, Some(first.clone())).unwrap();
        assert_eq!(failure_name(&app, &first), None);
        // The same run id from an agent that restarted is another run.
        assert_eq!(
            failure_name(&app, &failure("r1-1", 99)).as_deref(),
            Some("failed-r1-1-99")
        );

        save_in(&app, &scope, "mine", false, None).unwrap();
        for (i, run) in ["r1-2", "r1-3"].iter().enumerate() {
            std::thread::sleep(std::time::Duration::from_millis(5));
            let f = failure(run, 20 + i as u64);
            save_in(
                &app,
                &scope,
                &failure_name(&app, &f).unwrap(),
                false,
                Some(f),
            )
            .unwrap();
        }
        let removed = prune_failures_in(&app, 2);
        assert_eq!(removed, ["failed-r1-1"]);
        let names: Vec<String> = list_in(app.parent().unwrap(), None)
            .into_iter()
            .map(|s| s.info.name)
            .collect();
        assert_eq!(names, ["failed-r1-3", "failed-r1-2", "mine"]);
    }

    #[test]
    fn only_a_crash_in_the_last_run_of_the_instance_leaves_a_state_to_keep() {
        let run = |id: &str, label: &str, started_ms: u64, running: bool, crash: bool| {
            let mut run = serde_json::json!({
                "run_id": id,
                "label": label,
                "exe": r"C:\Game\game.exe",
                "started_ms": started_ms,
                "running": running,
                "processes": [],
                "output_captured": false,
            });
            if crash {
                run["crash"] = serde_json::json!({
                    "pid": 7,
                    "process_name": "game.exe",
                    "exception_code": "0xC0000005",
                    "summary": "exception 0xC0000005 in my_mod.dll+0x1060",
                    "source": "exit_code",
                    "at_ms": started_ms + 1,
                });
            }
            run
        };
        let runs = |list: Vec<serde_json::Value>| -> Vec<crate::runs::RunInfo> {
            serde_json::from_value(serde_json::Value::Array(list)).unwrap()
        };
        let crashed = runs(vec![
            run("r1-1", "game@b", 10, false, false),
            run("r1-2", "game@b", 20, false, true),
            run("r1-3", "game@a", 30, false, false),
        ]);
        assert_eq!(
            crashed_last(crashed, "Game@B"),
            Some(Failure {
                run_id: "r1-2".into(),
                started_ms: 20,
                summary: Some("exception 0xC0000005 in my_mod.dll+0x1060".into()),
            })
        );
        // A later run that went well, one still running, or another instance's crash.
        let later = runs(vec![
            run("r1-2", "game@b", 20, false, true),
            run("r1-4", "game@b", 40, false, false),
        ]);
        assert_eq!(crashed_last(later, "game@b"), None);
        let live = runs(vec![run("r1-5", "game@b", 50, true, true)]);
        assert_eq!(crashed_last(live, "game@b"), None);
        let other = runs(vec![run("r1-6", "game@a", 60, false, true)]);
        assert_eq!(crashed_last(other, "game@b"), None);
    }

    #[test]
    fn copies_never_follow_links_and_parts_stay_inside() {
        let temp = Temp::new("links");
        let outside = temp.0.join("outside");
        write(&outside.join("secret.txt"), "not yours");
        let store = temp.0.join("store");
        write(&store.join(r"C\Saves\slot1.sav"), "ok");
        // A junction needs no special rights, unlike a symbolic link.
        let link = store.join(r"C\Saves\escape");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let mut copied = Copied::default();
        copy_tree(&store.join("C"), &temp.0.join("copy"), &mut copied).unwrap();
        assert_eq!(copied.files, 1);
        assert_eq!(copied.skipped.len(), 1, "{:?}", copied.skipped);
        assert!(!temp.0.join(r"copy\Saves\escape").exists());

        for bad in ["", r"..\x", r"C:\x", r"\x", r"a\..\..\x"] {
            assert!(relative(bad).is_err(), "{bad:?}");
        }
        assert!(relative(r"C\Saves").is_ok());
        assert!(check_state_name("failed-r1-2").is_ok());
        for bad in ["", ".hidden", "a/b", r"a\b", "..", &"x".repeat(65)] {
            assert!(check_state_name(bad).is_err(), "{bad:?}");
        }
    }
}
