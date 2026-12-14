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
//! `failed-<run>`. The agent tells about that run, or the history of runs
//! (`history.rs`) when the agent was restarted since. Each crash is kept
//! once: `.failures.json` remembers them after their states are deleted.
//!
//! A saved state is complete or it is not saved: a file that cannot be read
//! fails the save. `files.json` lists its files with their SHA-256, and a
//! state that no longer matches is not restored. `swap.rs` puts the parts in
//! place all at once, so a restore that fails or is interrupted leaves the
//! instance as it was.
//!
//! All of this runs in the client, with the user's own rights. The elevated
//! agent never copies inside folders the user controls, where a link could
//! make it read or write as an administrator. Copies never follow links.

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::instances::{self, Files, InstanceVars, TemplateVars};
use crate::profile::Profile;
use crate::swap;

/// Description of a saved state, at its root.
pub const STATE_FILE: &str = "state.json";
/// The files of a saved state and their SHA-256, next to `STATE_FILE`.
const FILES_FILE: &str = "files.json";
/// A state being written, and one being replaced: not states yet, or anymore.
const PARTIAL: &str = ".partial-";
const REPLACED: &str = ".replaced-";
/// Differences named when a state does not match its list of files.
const SHOWN_DIFFERENCES: usize = 5;
/// Names of the states kept after a crash start with this.
pub const FAILED_PREFIX: &str = "failed-";
/// States left by crashes kept per app when `[state] keep_failures` is unset.
pub const DEFAULT_KEEP_FAILURES: usize = 5;
/// The crashes whose state was kept, next to the states of an app.
const FAILURES_FILE: &str = ".failures.json";
/// Crashes remembered there per app.
const KNOWN_FAILURES: usize = 256;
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
    /// When the run started (ms since the Unix epoch): agents without a
    /// history of runs use the same ids again after they restart.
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
    /// The generation that instance had, which is not deleted while the
    /// state is there (E6.2c).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
    /// Milliseconds since the Unix epoch.
    pub created_ms: u64,
    /// The parts of the store it holds, relative to the store
    /// (`C\Users\me\Documents\My Game`, `data`).
    pub parts: Vec<String>,
    /// The same parts, as the app sees them.
    pub paths: Vec<String>,
    pub files: u64,
    pub bytes: u64,
    /// Links in the instance, which are not part of the state.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
    /// SHA-256 of `files.json`. States saved before it existed have none,
    /// and are checked by their number of files and bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_sha256: Option<String>,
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
pub(crate) fn inside(path: &Path, base: &Path) -> Option<PathBuf> {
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
    /// Its parts, relative to the store.
    pub fn rels(&self) -> Vec<PathBuf> {
        self.parts.iter().map(|p| p.rel.clone()).collect()
    }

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
    /// Links, which are never followed or copied.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
}

/// Copies `src` to `dst`, never following links or junctions, and fails if
/// a file cannot be copied. A missing `src` copies nothing: that part is as
/// the originals are.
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
    out.bytes +=
        std::fs::copy(src, dst).with_context(|| format!("Could not copy {}", src.display()))?;
    out.files += 1;
    Ok(())
}

/// One file of a saved state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedFile {
    /// Relative to the state, like `C\Users\me\Documents\My Game\slot1.sav`.
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

pub(crate) fn hex(hash: impl AsRef<[u8]>) -> String {
    hash.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// The files of `parts` under `root`, sorted by path.
pub(crate) fn inventory(root: &Path, parts: &[PathBuf]) -> Result<Vec<SavedFile>> {
    fn add(root: &Path, path: &Path, out: &mut Vec<SavedFile>) -> Result<()> {
        let failed = || format!("Could not read {}", path.display());
        let meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e).with_context(failed),
        };
        ensure!(
            !instances::is_reparse_point(&meta),
            "{} is a link, and vink keeps only files",
            path.display()
        );
        if meta.is_dir() {
            for entry in std::fs::read_dir(path).with_context(failed)? {
                add(root, &entry.with_context(failed)?.path(), out)?;
            }
            return Ok(());
        }
        let mut file = std::fs::File::open(path).with_context(failed)?;
        let (mut hash, mut bytes) = (Sha256::new(), 0);
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let n = file.read(&mut buffer).with_context(failed)?;
            if n == 0 {
                break;
            }
            hash.update(&buffer[..n]);
            bytes += n as u64;
        }
        out.push(SavedFile {
            path: path.strip_prefix(root)?.display().to_string(),
            bytes,
            sha256: hex(hash.finalize()),
        });
        Ok(())
    }
    let mut out = Vec::new();
    for part in parts {
        add(root, &root.join(part), &mut out)?;
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// What a saved state must hold.
enum Expected {
    Files(Vec<SavedFile>),
    /// From before `files.json`.
    Totals {
        files: u64,
        bytes: u64,
    },
}

impl Expected {
    fn of(dir: &Path, info: &StateInfo) -> Result<Self> {
        let Some(wanted) = &info.files_sha256 else {
            return Ok(Self::Totals {
                files: info.files,
                bytes: info.bytes,
            });
        };
        let text = std::fs::read(dir.join(FILES_FILE))
            .with_context(|| format!("Could not read its {FILES_FILE}"))?;
        ensure!(
            hex(Sha256::digest(&text)) == *wanted,
            "its {FILES_FILE} was changed"
        );
        Ok(Self::Files(serde_json::from_slice(&text)?))
    }

    /// Fails unless `found` is exactly what was saved.
    fn check(&self, found: &[SavedFile]) -> Result<()> {
        let wanted = match self {
            Self::Files(wanted) => wanted,
            Self::Totals { files, bytes } => {
                let total: u64 = found.iter().map(|f| f.bytes).sum();
                ensure!(
                    (found.len() as u64, total) == (*files, *bytes),
                    "it has {} files and {total} bytes, and {files} files and {bytes} bytes were saved",
                    found.len()
                );
                return Ok(());
            }
        };
        check_files(wanted, found)
    }
}

/// Fails unless `found` is exactly `wanted`, naming what differs.
pub(crate) fn check_files(wanted: &[SavedFile], found: &[SavedFile]) -> Result<()> {
    let by_path = |list: &[SavedFile]| -> std::collections::BTreeMap<String, SavedFile> {
        list.iter().map(|f| (f.path.clone(), f.clone())).collect()
    };
    let (wanted, found) = (by_path(wanted), by_path(found));
    let mut wrong: Vec<String> = wanted
        .values()
        .filter_map(|f| match found.get(&f.path) {
            None => Some(format!("{} is missing", f.path)),
            Some(other) if other != f => Some(format!("{} was changed", f.path)),
            Some(_) => None,
        })
        .collect();
    wrong.extend(
        found
            .keys()
            .filter(|p| !wanted.contains_key(*p))
            .map(|p| format!("{p} was added")),
    );
    if wrong.is_empty() {
        return Ok(());
    }
    let more = wrong.len().saturating_sub(SHOWN_DIFFERENCES);
    wrong.truncate(SHOWN_DIFFERENCES);
    if more > 0 {
        wrong.push(format!("and {more} more"));
    }
    bail!("{}", wrong.join(", "))
}

/// A saved state, ready to be restored.
struct Saved {
    info: StateInfo,
    parts: Vec<PathBuf>,
    expected: Expected,
}

/// Reads the state in `dir`, without looking at its files yet.
fn open_saved(dir: &Path) -> Result<Saved> {
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    let info = read_info(dir).with_context(|| {
        format!("There is no saved state {name} for this app: `vink state list` shows them")
    })?;
    let parts = info
        .parts
        .iter()
        .map(|p| swap::part(p))
        .collect::<Result<Vec<_>>>()?;
    let expected =
        Expected::of(dir, &info).with_context(|| format!("Saved state {name} is damaged"))?;
    Ok(Saved {
        info,
        parts,
        expected,
    })
}

/// Puts right what an interrupted `vink state save` left in `app_dir`: a
/// state that was being replaced comes back if the new one never arrived.
/// The caller holds the folder's lock.
fn tidy_saved(app_dir: &Path) -> Result<()> {
    for entry in std::fs::read_dir(app_dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(PARTIAL) {
            instances::remove_store(&entry.path())?;
        } else if let Some(state) = name.strip_prefix(REPLACED) {
            let dir = app_dir.join(state);
            if read_info(&dir).is_some() {
                instances::remove_store(&entry.path())?;
            } else {
                swap::rename(&entry.path(), &dir)?;
            }
        }
    }
    Ok(())
}

fn read_info(dir: &Path) -> Option<StateInfo> {
    let path = dir.join(STATE_FILE);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if instances::is_reparse_point(&meta) || !meta.is_file() {
        return None;
    }
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// The name of every saved state in `app_dir` and the generation it was saved
/// with, also of one that an interrupted save is about to put back.
pub fn generations_of(app_dir: &Path) -> Result<Vec<(String, String)>> {
    let entries = match std::fs::read_dir(app_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("Could not list {}", app_dir.display())),
    };
    let mut out = Vec::new();
    for entry in entries {
        let name = entry?.file_name().to_string_lossy().into_owned();
        let path = app_dir.join(&name).join(STATE_FILE);
        let state = name.strip_prefix(REPLACED).unwrap_or(&name);
        if state.starts_with('.') {
            continue;
        }
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            // Deleted since, or not a state.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e).with_context(|| format!("Could not read {}", path.display())),
        };
        // One that says something else cannot be restored either.
        let info = serde_json::from_str::<StateInfo>(&text);
        if let Some(generation) = info.ok().and_then(|i| i.generation) {
            out.push((state.to_string(), generation));
        }
    }
    Ok(out)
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
    save_with(app_dir, scope, name, replace, failure, |temp| {
        let mut copied = Copied::default();
        for part in &scope.parts {
            copy_tree(
                &swap::below(&scope.store, &part.rel)?,
                &temp.join(&part.rel),
                &mut copied,
            )?;
        }
        Ok(copied)
    })
}

/// Saves as `name` what `fill` puts in the folder it gets, laid out as the
/// store of `scope`.
fn save_with(
    app_dir: &Path,
    scope: &Scope,
    name: &str,
    replace: bool,
    failure: Option<Failure>,
    fill: impl FnOnce(&Path) -> Result<Copied>,
) -> Result<SaveReport> {
    check_state_name(name)?;
    std::fs::create_dir_all(app_dir)
        .with_context(|| format!("Could not create {}", app_dir.display()))?;
    let _lock = swap::Lock::wait(app_dir)?;
    tidy_saved(app_dir)?;
    let dir = app_dir.join(name);
    ensure!(
        replace || std::fs::symlink_metadata(&dir).is_err(),
        "State {name} already exists: replace it with --force (force: true), or pick another name"
    );
    // Written aside first: a failed copy leaves no half state behind.
    let temp = app_dir.join(format!("{PARTIAL}{name}"));
    std::fs::create_dir_all(&temp)
        .with_context(|| format!("Could not create {}", temp.display()))?;
    let written = (|| -> Result<(StateInfo, Copied)> {
        let copied = fill(&temp)?;
        let files = serde_json::to_string_pretty(&inventory(&temp, &scope.rels())?)?;
        swap::write_whole(&temp.join(FILES_FILE), &files)?;
        let info = StateInfo {
            name: name.to_string(),
            exe: instances::plain(&scope.exe)?.display().to_string(),
            profile: scope.profile.clone(),
            instance: scope.instance.clone(),
            generation: crate::generation::of_store(&scope.store),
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
            skipped: copied.skipped.clone(),
            files_sha256: Some(hex(Sha256::digest(files.as_bytes()))),
            failure,
        };
        swap::write_whole(
            &temp.join(STATE_FILE),
            &serde_json::to_string_pretty(&info)?,
        )?;
        Ok((info, copied))
    })();
    let (info, copied) = match written {
        Ok(done) => done,
        Err(e) => {
            let _ = instances::remove_store(&temp);
            return Err(e.context(format!("State {name} was not saved")));
        }
    };
    // The one it replaces goes away last. Until then `tidy_saved` can tell
    // which of the two is the state.
    let replaced = app_dir.join(format!("{REPLACED}{name}"));
    let moved = if std::fs::symlink_metadata(&dir).is_ok() {
        swap::rename(&dir, &replaced)
    } else {
        Ok(())
    }
    .and_then(|()| swap::rename(&temp, &dir));
    let tidied = tidy_saved(app_dir);
    moved.with_context(|| format!("State {name} was not saved"))?;
    // The new state is in place: an old copy that stays is only space.
    let _ = tidied;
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
    /// What it holds: the same id means the same files. States saved before
    /// they had a list of files have none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub paths: Vec<String>,
    #[serde(flatten)]
    pub copied: Copied,
}

/// Puts the state saved in `dir` back into the instance kept in `store`.
///
/// What goes in is checked after it is copied, so it is what was saved. If
/// anything fails, the instance keeps what it had.
fn restore_in(dir: &Path, store: &Path, instance: &str) -> Result<RestoreReport> {
    let Saved {
        info,
        parts,
        expected,
    } = open_saved(dir)?;
    let mut copied = swap::replace(store, &parts, |new| {
        let mut copied = Copied::default();
        for part in &parts {
            copy_tree(&swap::below(dir, part)?, &new.join(part), &mut copied)?;
        }
        expected
            .check(&inventory(new, &parts)?)
            .with_context(|| format!("Saved state {} is damaged", info.name))?;
        Ok(copied)
    })
    .with_context(|| format!("State {} was not restored", info.name))?;
    // Links the instance had when it was saved, and that are not back.
    copied.skipped = info.skipped;
    Ok(RestoreReport {
        name: info.name,
        instance: instance.to_string(),
        saved_from: info.instance,
        id: info.files_sha256.map(|sha| format!("s-{sha}")),
        paths: info.paths,
        copied,
    })
}

/// Deletes the state of `scope`: those parts start from the originals again.
/// All of them, or none when one cannot be deleted.
fn clean_scope(scope: &Scope) -> Result<Vec<String>> {
    let parts: Vec<PathBuf> = scope.parts.iter().map(|p| p.rel.clone()).collect();
    if scope.store.exists() {
        swap::replace(&scope.store, &parts, |_| Ok(()))
            .context("The instance's state was not cleaned")?;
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
        // Not while another vink is saving: it has its own way to finish.
        if let Ok(Some(_lock)) = swap::Lock::now(&app.path()) {
            let _ = tidy_saved(&app.path());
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

/// The name for the state `failure` left, or `None` when it is kept already.
fn failure_name(app_dir: &Path, failure: &Failure) -> Result<Option<String>> {
    let root = app_dir.parent().context("No states folder")?;
    let key = app_dir.file_name().unwrap_or_default().to_string_lossy();
    let kept = list_in(root, Some(&key));
    if kept
        .iter()
        .any(|s| s.info.failure.as_ref().is_some_and(|f| f.is(failure)))
    {
        return Ok(None);
    }
    let plain = format!("{FAILED_PREFIX}{}", failure.run_id);
    // Another agent's run with the same id, or one that cannot be read.
    let name = if std::fs::symlink_metadata(app_dir.join(&plain)).is_ok() {
        format!("{plain}-{}", failure.started_ms)
    } else if kept_before(app_dir).iter().any(|f| f.is(failure)) {
        // It was deleted since, and the instance may hold something else.
        return Ok(None);
    } else {
        plain
    };
    check_state_name(&name)?;
    Ok(Some(name))
}

impl Failure {
    fn is(&self, other: &Self) -> bool {
        (&self.run_id, self.started_ms) == (&other.run_id, other.started_ms)
    }
}

/// The crashes whose state was kept once, oldest first.
fn kept_before(app_dir: &Path) -> Vec<Failure> {
    std::fs::read_to_string(app_dir.join(FAILURES_FILE))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn remember_kept(app_dir: &Path, failure: &Failure) -> Result<()> {
    let _lock = swap::Lock::wait(app_dir)?;
    let mut known = kept_before(app_dir);
    known.push(Failure {
        summary: None,
        ..failure.clone()
    });
    let old = known.len().saturating_sub(KNOWN_FAILURES);
    swap::write_whole(
        &app_dir.join(FAILURES_FILE),
        &serde_json::to_string(&known[old..])?,
    )
}

/// Where the state that each crash left is kept, for the history of runs.
pub fn failed_states() -> crate::history::FailedStates {
    let states = states_root().map(|root| list_in(&root, None));
    states
        .unwrap_or_default()
        .into_iter()
        .filter_map(|s| {
            let failure = s.info.failure?;
            Some(((failure.run_id, failure.started_ms), s.info.name))
        })
        .collect()
}

/// What this needs to know of a run, so that an agent of another version can
/// still tell.
#[derive(Deserialize)]
struct PastRun {
    run_id: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    instance: Option<String>,
    #[serde(default)]
    exe: String,
    started_ms: u64,
    running: bool,
    #[serde(default)]
    crash: Option<PastCrash>,
}

#[derive(Deserialize)]
struct PastCrash {
    #[serde(default)]
    summary: Option<String>,
}

/// The crash that ended the last run of `instance`, or `None` when it did not
/// crash or nobody knows. Not being able to ask is an error.
fn last_failure(port: u16, prof: &Profile, instance: &str) -> Result<Option<Failure>> {
    let request = crate::protocol::AgentRequest::Runs {
        run_id: None,
        label: None,
    };
    let reply =
        crate::agent::send_request_with_timeout(port, &request, std::time::Duration::from_secs(3));
    let key = instances::app_key(Path::new(&prof.app.launch_exe))?;
    crate::history::past()
        .and_then(|past| failure_in(reply, past.runs, &prof.app.name, &key, instance))
        .context("Could not tell whether its last run crashed")
}

/// `past` are the runs of the history. What the agent says of one wins.
fn failure_in(
    reply: Result<crate::protocol::AgentResponse>,
    past: Vec<crate::runs::RunInfo>,
    profile: &str,
    app_key: &str,
    instance: &str,
) -> Result<Option<Failure>> {
    let data = match reply {
        Ok(crate::protocol::AgentResponse::Ok { data }) => data,
        Ok(crate::protocol::AgentResponse::Error { message, .. }) => {
            bail!("the agent said: {message}")
        }
        Err(e) if instances::no_agent(&e) => serde_json::json!({ "runs": [] }),
        Err(e) => return Err(e).context("the agent did not answer"),
    };
    let mut runs: Vec<PastRun> =
        serde_json::from_value(data["runs"].clone()).context("the agent's list is not valid")?;
    for run in past {
        if !runs.iter().any(|r| r.run_id == run.run_id) {
            runs.push(serde_json::from_value(serde_json::to_value(run)?)?);
        }
    }
    Ok(crashed_last(runs, profile, app_key, instance))
}

/// The crash of the newest run of `instance`, started by the profile or by
/// `vink launch`, when it ended with one.
fn crashed_last(
    runs: Vec<PastRun>,
    profile: &str,
    app_key: &str,
    instance: &str,
) -> Option<Failure> {
    let label = format!("{profile}@{instance}");
    let last = runs
        .into_iter()
        .filter(|r| {
            let same = |a: &Option<String>, b: &str| {
                a.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(b))
            };
            same(&r.label, &label)
                || same(&r.instance, instance)
                    && instances::app_key(Path::new(&r.exe)).is_ok_and(|k| k == app_key)
        })
        .max_by_key(|r| r.started_ms)?;
    if last.running {
        return None;
    }
    let crash = last.crash?;
    Some(Failure {
        run_id: last.run_id,
        started_ms: last.started_ms,
        summary: crash.summary,
    })
}

/// Keeps what the last run of `instance` left, if it crashed and that is not
/// kept already. Call it before anything changes the instance, and change
/// nothing if it fails: that would be the only copy.
pub fn keep_failure(port: u16, prof: &Profile, instance: &str) -> Result<Option<SaveReport>> {
    let keep = prof.state.keep_failures.unwrap_or(DEFAULT_KEEP_FAILURES);
    if keep == 0 {
        return Ok(None);
    }
    let kept = || {
        let Some(failure) = last_failure(port, prof, instance)? else {
            return Ok(None);
        };
        let scope = Scope::of_profile(prof, instance)?;
        if !scope.store.exists() {
            // Its files were deleted since, and with them what it left.
            return Ok(None);
        }
        keep_failure_in(&app_states(&scope.exe)?, &scope, failure, keep)
    };
    kept().with_context(|| {
        format!(
            "Instance {instance} of {} was left as it is, because what a crash may have left in it could not be kept. Run the same command again once the cause below is solved. To go on without keeping it, set `keep_failures = 0` under [state] in the profile",
            prof.app.name
        )
    })
}

fn keep_failure_in(
    app_dir: &Path,
    scope: &Scope,
    failure: Failure,
    keep: usize,
) -> Result<Option<SaveReport>> {
    let Some(name) = failure_name(app_dir, &failure)? else {
        return Ok(None);
    };
    let mut report = save_in(app_dir, scope, &name, false, Some(failure.clone()))?;
    if let Err(e) = remember_kept(app_dir, &failure) {
        report.warning = Some(format!("It may be kept again if it is deleted: {e:#}"));
    }
    prune_failures_in(app_dir, keep);
    Ok(Some(report))
}

/// The saved states of the profile's app that have a list of files, newest
/// first, with that list. Their files are not checked.
pub(crate) fn with_files(prof: &Profile) -> Result<Vec<(StateEntry, Vec<SavedFile>)>> {
    let key = instances::app_key(Path::new(&prof.app.launch_exe))?;
    Ok(list_in(&states_root()?, Some(&key))
        .into_iter()
        .filter_map(
            |entry| match Expected::of(Path::new(&entry.dir), &entry.info).ok()? {
                Expected::Files(files) => Some((entry, files)),
                Expected::Totals { .. } => None,
            },
        )
        .collect())
}

/// Keeps a state that came from somewhere else as `name`, for any instance
/// of the profile. `fill` writes its files and folders, and they must turn
/// out to be `wanted`, all inside what the profile says is the state.
pub(crate) fn adopt(
    prof: &Profile,
    name: &str,
    wanted: &[SavedFile],
    fill: impl FnOnce(&Path) -> Result<()>,
) -> Result<SaveReport> {
    let scope = Scope::of_profile(prof, "case")?;
    adopt_in(&app_states(&scope.exe)?, &scope, name, wanted, fill)
}

fn adopt_in(
    app_dir: &Path,
    scope: &Scope,
    name: &str,
    wanted: &[SavedFile],
    fill: impl FnOnce(&Path) -> Result<()>,
) -> Result<SaveReport> {
    for file in wanted {
        ensure!(
            scope
                .parts
                .iter()
                .any(|p| inside(Path::new(&file.path), &p.rel).is_some()),
            "{} is not part of what the profile says is the state",
            file.path
        );
    }
    save_with(app_dir, scope, name, true, None, |temp| {
        fill(temp)?;
        check_files(wanted, &inventory(temp, &scope.rels())?).context("The state is damaged")?;
        Ok(Copied {
            files: wanted.len() as u64,
            bytes: wanted.iter().map(|f| f.bytes).sum(),
            skipped: Vec::new(),
        })
    })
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

/// Fails when a run of `instance` is left after the profile's own were
/// stopped: `vink launch` starts copies without the profile's label.
pub fn ensure_no_other_run(port: u16, prof: &Profile, instance: &str) -> Result<()> {
    ensure!(
        !is_running(port, prof, instance)?,
        "Another run that this profile did not start uses instance {instance} of {}, so its files were not changed. `vink runs` shows it: stop it with `vink stop --run <run_id>`",
        prof.app.name
    );
    Ok(())
}

pub(crate) fn ensure_stopped(port: u16, prof: &Profile, spec: &str, instance: &str) -> Result<()> {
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
    swap::recover(&scope.store)?;
    crate::generation::check_state_apart(&scope.store, instance, &scope.rels())?;
    let mut report = save_in(&app_states(&scope.exe)?, &scope, name, replace, None)?;
    if running {
        report.warning =
            Some("The instance was running: files it was writing may be cut short".into());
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
    // Before the crash's state: keeping it may push out an old one.
    let parts = check_saved(&prof, name)?;
    let exe = Path::new(&prof.app.launch_exe);
    recover_instance(exe, instance)?;
    let store = instances::store_dir(exe, instance)?;
    crate::generation::check_state_apart(&store, instance, &parts)?;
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

/// Fails unless the profile's app has a saved state `name` with all its
/// files as they were saved, so nothing is given up for one that is damaged.
/// Returns the parts of an instance that it would replace.
pub fn check_saved(prof: &Profile, name: &str) -> Result<Vec<PathBuf>> {
    check_state_name(name)?;
    let app_dir = app_states(Path::new(&prof.app.launch_exe))?;
    if app_dir.is_dir() {
        let _lock = swap::Lock::wait(&app_dir)?;
        tidy_saved(&app_dir)?;
    }
    check_saved_in(&app_dir.join(name))
}

fn check_saved_in(dir: &Path) -> Result<Vec<PathBuf>> {
    let Saved {
        info,
        parts,
        expected,
    } = open_saved(dir)?;
    expected
        .check(&inventory(dir, &parts)?)
        .with_context(|| format!("Saved state {} is damaged", info.name))?;
    Ok(parts)
}

/// Undoes a restore of `instance` that was interrupted. True when there was
/// one. Everything that uses an instance's files calls it first.
pub fn recover_instance(exe: &Path, instance: &str) -> Result<bool> {
    swap::recover(&instances::store_dir(exe, instance)?)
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
    remove_in(&app_states(Path::new(&prof.app.launch_exe))?, name)?.with_context(|| {
        format!(
            "There is no saved state {name} for {}: `vink state list` shows them",
            prof.app.name
        )
    })
}

/// Removes the saved state `name` of the app `exe`, if it is still there.
pub(crate) fn remove_of(exe: &Path, name: &str) -> Result<Option<RemoveReport>> {
    remove_in(&app_states(exe)?, name)
}

fn remove_in(app_dir: &Path, name: &str) -> Result<Option<RemoveReport>> {
    check_state_name(name)?;
    let dir = app_dir.join(name);
    let _lock = if app_dir.is_dir() {
        let lock = swap::Lock::wait(app_dir)?;
        // Or a version that was being replaced would come back later.
        tidy_saved(app_dir)?;
        Some(lock)
    } else {
        None
    };
    // A damaged one can be removed too.
    if read_info(&dir).is_none() {
        return Ok(None);
    }
    instances::remove_store(&dir)?;
    Ok(Some(RemoveReport {
        removed: name.to_string(),
        dir: dir.display().to_string(),
    }))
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
    table(headers, rows)
}

/// `rows` under `headers`, in columns as wide as they need.
pub(crate) fn table<const N: usize>(headers: [&str; N], rows: Vec<[String; N]>) -> String {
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
    fn a_state_says_which_generation_it_was_made_with() {
        let temp = Temp::new("generation");
        let (store, app) = (temp.0.join("store"), temp.0.join("states"));
        let scope = scope(&store, &[r"C:\Saves"], false).unwrap();
        write(&store.join(r"C\Saves\a.sav"), "level 3");
        save_in(&app, &scope, "plain", false, None).unwrap();
        write(
            &store.join(crate::generation::RECORD_FILE),
            r#"{"id":"g-1","sha256":"1","since_ms":1,"files":[]}"#,
        );
        save_in(&app, &scope, "made", false, None).unwrap();
        let made = [("made".to_string(), "g-1".to_string())];
        assert_eq!(generations_of(&app).unwrap(), made);
        // A save that was cut puts this one back.
        std::fs::rename(app.join("made"), app.join(".replaced-made")).unwrap();
        assert_eq!(generations_of(&app).unwrap(), made);
        assert!(generations_of(&temp.0.join("none")).unwrap().is_empty());
        // A record that is damaged does not stop what a crash left from
        // being kept.
        write(&store.join(crate::generation::RECORD_FILE), "{ half");
        save_in(&app, &scope, "failed-r1-1", false, None).unwrap();
        assert!(
            read_info(&app.join("failed-r1-1"))
                .unwrap()
                .generation
                .is_none()
        );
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
        let name = failure_name(&app, &first).unwrap().unwrap();
        assert_eq!(name, "failed-r1-1");
        save_in(&app, &scope, &name, false, Some(first.clone())).unwrap();
        assert_eq!(failure_name(&app, &first).unwrap(), None);
        // The same run id from an agent that restarted is another run.
        assert_eq!(
            failure_name(&app, &failure("r1-1", 99)).unwrap().as_deref(),
            Some("failed-r1-1-99")
        );

        save_in(&app, &scope, "mine", false, None).unwrap();
        for (i, run) in ["r1-2", "r1-3"].iter().enumerate() {
            std::thread::sleep(std::time::Duration::from_millis(5));
            let f = failure(run, 20 + i as u64);
            save_in(
                &app,
                &scope,
                &failure_name(&app, &f).unwrap().unwrap(),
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
        let runs = |list: Vec<serde_json::Value>| -> Vec<PastRun> {
            serde_json::from_value(serde_json::Value::Array(list)).unwrap()
        };
        let crashed = runs(vec![
            run("r1-1", "game@b", 10, false, false),
            run("r1-2", "game@b", 20, false, true),
            run("r1-3", "game@a", 30, false, false),
        ]);
        assert_eq!(
            crashed_last(crashed, "Game", "other-1", "B"),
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
        assert_eq!(crashed_last(later, "game", "other-1", "b"), None);
        let live = runs(vec![run("r1-5", "game@b", 50, true, true)]);
        assert_eq!(crashed_last(live, "game", "other-1", "b"), None);
        let other = runs(vec![run("r1-6", "game@a", 60, false, true)]);
        assert_eq!(crashed_last(other, "game", "other-1", "b"), None);
    }

    /// A store with one save and one of its states, `good`.
    fn saved(temp: &Temp) -> (PathBuf, PathBuf, Scope) {
        let store = temp.0.join("store");
        let app = temp.0.join("states").join("game-1234");
        write(&store.join(r"C\Saves\slot1.sav"), "level 3");
        write(&store.join(r"C\Saves\deep\slot2.sav"), "level 4");
        let scope = scope(&store, &[r"C:\Saves"], false).unwrap();
        save_in(&app, &scope, "good", false, None).unwrap();
        (store, app, scope)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            // A scanner can keep it there for a moment after it is released.
            .filter(|name| name != ".vink-lock")
            .collect();
        names.sort();
        names
    }

    /// Opens a file the way a game that shares nothing does.
    fn hold(path: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(path)
            .unwrap()
    }

    #[test]
    fn a_file_that_cannot_be_read_fails_the_save_and_keeps_the_old_state() {
        let temp = Temp::new("locked");
        let (store, app, scope) = saved(&temp);
        write(&store.join(r"C\Saves\slot1.sav"), "level 9");
        let held = hold(&store.join(r"C\Saves\deep\slot2.sav"));
        let failed = save_in(&app, &scope, "good", true, None).unwrap_err();
        assert!(format!("{failed:#}").contains("slot2.sav"), "{failed:#}");
        assert!(save_in(&app, &scope, "other", false, None).is_err());
        assert_eq!(names(&app), ["good"]);
        assert_eq!(
            read(&app.join(r"good\C\Saves\slot1.sav")).as_deref(),
            Some("level 3")
        );
        check_saved_in(&app.join("good")).unwrap();
        drop(held);
        save_in(&app, &scope, "good", true, None).unwrap();
        assert_eq!(names(&app), ["good"]);
        assert_eq!(
            read(&app.join(r"good\C\Saves\slot1.sav")).as_deref(),
            Some("level 9")
        );
    }

    #[test]
    fn a_damaged_state_is_not_restored() {
        let temp = Temp::new("damaged");
        let (store, app, _) = saved(&temp);
        let (dir, slot) = (app.join("good"), app.join(r"good\C\Saves\slot1.sav"));
        write(&store.join(r"C\Saves\slot1.sav"), "played");
        let refused = |why: &str| {
            for failed in [
                check_saved_in(&dir).unwrap_err(),
                restore_in(&dir, &store, "b").map(|_| ()).unwrap_err(),
            ] {
                let failed = format!("{failed:#}");
                assert!(failed.contains("damaged"), "{failed}");
                assert!(failed.contains(why), "{failed}");
            }
            assert_eq!(
                read(&store.join(r"C\Saves\slot1.sav")).as_deref(),
                Some("played")
            );
            assert_eq!(names(&store), ["C"]);
        };

        // The same size, so only its hash tells.
        write(&slot, "level 8");
        refused("slot1.sav was changed");
        std::fs::remove_file(&slot).unwrap();
        refused("slot1.sav is missing");
        write(&slot, "level 3");
        write(&dir.join(r"C\Saves\extra.sav"), "");
        refused("extra.sav was added");
        std::fs::remove_file(dir.join(r"C\Saves\extra.sav")).unwrap();
        check_saved_in(&dir).unwrap();
        let list = read(&dir.join(FILES_FILE)).unwrap();
        write(&dir.join(FILES_FILE), &list.replace("slot1", "slot7"));
        refused("files.json was changed");
        write(&dir.join(FILES_FILE), &list);
        restore_in(&dir, &store, "b").unwrap();
        assert_eq!(
            read(&store.join(r"C\Saves\slot1.sav")).as_deref(),
            Some("level 3")
        );
    }

    #[test]
    fn a_state_from_before_the_list_of_files_is_checked_by_its_totals() {
        let temp = Temp::new("old");
        let (store, app, _) = saved(&temp);
        let dir = app.join("good");
        std::fs::remove_file(dir.join(FILES_FILE)).unwrap();
        let mut info: serde_json::Value =
            serde_json::from_str(&read(&dir.join(STATE_FILE)).unwrap()).unwrap();
        info.as_object_mut().unwrap().remove("files_sha256");
        write(&dir.join(STATE_FILE), &info.to_string());
        check_saved_in(&dir).unwrap();
        restore_in(&dir, &store, "b").unwrap();
        std::fs::remove_file(dir.join(r"C\Saves\slot1.sav")).unwrap();
        assert!(check_saved_in(&dir).is_err());
    }

    #[test]
    fn a_file_in_use_leaves_the_instance_as_it_was() {
        let temp = Temp::new("in-use");
        let (store, app, scope) = saved(&temp);
        write(&store.join(r"C\Saves\slot1.sav"), "played");
        let held = hold(&store.join(r"C\Saves\slot1.sav"));
        assert!(restore_in(&app.join("good"), &store, "b").is_err());
        assert!(clean_scope(&scope).is_err());
        drop(held);
        assert_eq!(
            read(&store.join(r"C\Saves\slot1.sav")).as_deref(),
            Some("played")
        );
        assert!(store.join(r"C\Saves\deep\slot2.sav").exists());
        assert_eq!(names(&store), ["C"]);
    }

    #[test]
    fn an_interrupted_save_leaves_the_old_state_or_the_new_one() {
        let temp = Temp::new("cut");
        let (_, app, _) = saved(&temp);
        let good = app.join("good");
        let (replaced, partial) = (app.join(".replaced-good"), app.join(".partial-good"));
        // Cut between the two renames: the old one comes back.
        std::fs::rename(&good, &replaced).unwrap();
        write(&partial.join(r"C\Saves\slot1.sav"), "half");
        let listed = list_in(app.parent().unwrap(), None);
        assert_eq!(listed.len(), 1);
        assert_eq!(names(&app), ["good"]);
        check_saved_in(&good).unwrap();
        // Cut after them: the new one stays.
        write(&replaced.join(STATE_FILE), "{}");
        tidy_saved(&app).unwrap();
        assert_eq!(names(&app), ["good"]);
        check_saved_in(&good).unwrap();
    }

    #[test]
    fn a_crash_that_could_not_be_kept_is_kept_once_on_the_next_try() {
        let temp = Temp::new("retry");
        let store = temp.0.join("store");
        let app = temp.0.join("states").join("game-1234");
        write(&store.join(r"C\Saves\slot1.sav"), "broken");
        write(&store.join(r"data\cache.bin"), "cache");
        let scope = scope(&store, &[], true).unwrap();
        let failure = |run: &str, started_ms| Failure {
            run_id: run.into(),
            started_ms,
            summary: None,
        };
        keep_failure_in(&app, &scope, failure("r1-1", 10), 1).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));

        // In the instance's folders and in {instance_dir}.
        for locked in [r"C\Saves\slot1.sav", r"data\cache.bin"] {
            let held = hold(&store.join(locked));
            let failed = keep_failure_in(&app, &scope, failure("r1-2", 20), 1).unwrap_err();
            assert!(format!("{failed:#}").contains(locked), "{failed:#}");
            // Nor does it push out the crash it already had.
            assert_eq!(names(&app), [FAILURES_FILE, "failed-r1-1"]);
            drop(held);
        }
        let kept = keep_failure_in(&app, &scope, failure("r1-2", 20), 1).unwrap();
        assert_eq!(kept.unwrap().copied.files, 2);
        let again = keep_failure_in(&app, &scope, failure("r1-2", 20), 1).unwrap();
        assert!(again.is_none());
        assert_eq!(names(&app), [FAILURES_FILE, "failed-r1-2"]);
        // Nor once it is deleted: the instance may hold something else.
        let gone = keep_failure_in(&app, &scope, failure("r1-1", 10), 1).unwrap();
        assert!(gone.is_none());
        let kept = app.join("failed-r1-2");
        check_saved_in(&kept).unwrap();
        assert_eq!(
            read(&kept.join(r"data\cache.bin")).as_deref(),
            Some("cache")
        );

        // One that cannot be read anymore does not stand in the way.
        write(&kept.join(STATE_FILE), "not json");
        let other = failure_name(&app, &failure("r1-2", 20)).unwrap();
        assert_eq!(other.as_deref(), Some("failed-r1-2-20"));
    }

    #[test]
    fn not_knowing_about_a_crash_is_not_the_same_as_no_crash() {
        use crate::protocol::AgentResponse;
        let exe = r"C:\Game\game.exe";
        let key = instances::app_key(Path::new(exe)).unwrap();
        let ask = |reply| failure_in(reply, Vec::new(), "game", &key, "b");
        let ok = |runs: serde_json::Value| {
            Ok(AgentResponse::Ok {
                data: serde_json::json!({ "runs": runs }),
            })
        };
        assert_eq!(ask(ok(serde_json::json!([]))).unwrap(), None);
        // Started by `vink launch`, so without the profile's label.
        let launched = serde_json::json!([{
            "run_id": "r1-1", "instance": "b", "exe": exe, "started_ms": 1,
            "running": false, "crash": { "summary": "exception" },
        }]);
        assert_eq!(ask(ok(launched)).unwrap().unwrap().run_id, "r1-1");

        assert!(ask(Err(anyhow::anyhow!("timed out"))).is_err());
        assert!(ask(ok(serde_json::json!("?"))).is_err());
        let refused = AgentResponse::Error {
            message: "busy".into(),
            code: None,
        };
        assert!(ask(Ok(refused)).is_err());
        let nobody = windows::core::Error::from_hresult(
            windows::Win32::Foundation::ERROR_FILE_NOT_FOUND.to_hresult(),
        );
        assert_eq!(ask(Err(nobody.clone().into())).unwrap(), None);

        // The history knows what a restarted agent does not.
        let past = |crashed: bool| {
            let crash =
                crate::crash::report_from_exit_code(7, "game.exe".into(), 0xC000_0005, None);
            crate::runs::RunInfo {
                run_id: "r1-2".into(),
                label: Some("game@b".into()),
                started_ms: 2,
                crash: crashed.then_some(crash),
                ..Default::default()
            }
        };
        let ask = |reply, crashed| failure_in(reply, vec![past(crashed)], "game", &key, "b");
        let crashed = ask(ok(serde_json::json!([])), true).unwrap().unwrap();
        assert_eq!((&*crashed.run_id, crashed.started_ms), ("r1-2", 2));
        assert!(ask(Err(nobody.into()), true).unwrap().is_some());
        // One that nobody saw end is not a crash.
        assert_eq!(ask(ok(serde_json::json!([])), false).unwrap(), None);
        // And the agent knows better than what was written down.
        let newer = serde_json::json!([
            { "run_id": "r1-2", "label": "game@b", "started_ms": 2, "running": true },
        ]);
        assert_eq!(ask(ok(newer), true).unwrap(), None);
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
            assert!(swap::part(bad).is_err(), "{bad:?}");
        }
        assert!(swap::part(r"C\Saves").is_ok());
        assert!(check_state_name("failed-r1-2").is_ok());
        for bad in ["", ".hidden", "a/b", r"a\b", "..", &"x".repeat(65)] {
            assert!(check_state_name(bad).is_err(), "{bad:?}");
        }
    }
}
