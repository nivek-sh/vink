//! Generations: complete, checked copies of what a profile deploys (E6.2a).
//!
//! `vink generation create` runs the profile's `[[deploy]]` steps against an
//! empty folder instead of an instance, hashes what they put there, and only
//! then gives the result its name. An interrupted deploy never becomes a
//! generation, and the ones that exist never change.
//!
//! ```text
//! <generations>\<app>\g-0123456789abcdef\manifest.json    what identifies it
//! <generations>\<app>\g-0123456789abcdef\generation.json  when, from what, with which profile
//! <generations>\<app>\g-0123456789abcdef\files\app_dir\mods\my_mod.dll
//! <generations>\<app>\aliases.json                        names like `stable`
//! ```
//!
//! The id is the SHA-256 of the manifest: the files, what the deploy removes
//! and the original files it needs. Paths start with a known folder
//! (`app_dir\...`) and not with a drive when they can, so the same build has
//! the same id in another folder or account.
//!
//! A file of an instance is from its generation or part of its state, never
//! both. Nothing can tell them apart later, so what would mix them is refused.
//!
//! An instance gets its own copy of the files, put in place all at once by
//! `swap.rs`, with a record of where they came from. Like the saved states,
//! all of this runs in the client with the user's own rights.
//!
//! `storage.rs` keeps the space in check: files that generations share, the
//! quota, what may not be deleted and why, and the cleanup.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::early;
use crate::instances::{self, DELETED_MARK, Files, TemplateVars};
use crate::profile::{DeployInstance, DeployReport, Profile, load_profile};
use crate::state::{self, SavedFile, Scope, hex, inside, inventory};
use crate::swap;

mod storage;

pub use storage::{Cleaning, clean, render_clean_text};
use storage::{Holder, Holders, Places, Quota};

/// In an instance's store: the generation its files came from.
pub const RECORD_FILE: &str = ".vink-generation.json";
const MANIFEST_FILE: &str = "manifest.json";
const INFO_FILE: &str = "generation.json";
/// The profile as it was understood, for reference.
const PROFILE_FILE: &str = "profile.json";
const FILES: &str = "files";
/// The deploy writes here, laid out as an instance's store.
const WORK: &str = "work";
const ALIASES_FILE: &str = "aliases.json";
/// A generation being prepared: not one yet.
const PARTIAL: &str = ".partial-";
const ID_PREFIX: &str = "g-";
/// Digits of the hash in an id, and the fewest that can name one.
const ID_DIGITS: usize = 16;
const MIN_DIGITS: usize = 4;
/// Stands for the one a deploy gave last.
const LATEST: &str = "latest";
const FORMAT: u32 = 1;
/// Generations an instance remembers having had, for `rollback`.
const KEEP_PREVIOUS: usize = 20;
/// Bigger files are not searched for the folder the deploy wrote in.
const SEARCHED_BYTES: u64 = 64 * 1024 * 1024;
/// Lets others open a file to read it, and not to delete it.
const FILE_SHARE_READ: u32 = 1;
/// Files named in a report that only counts the rest.
const SHOWN: usize = 5;
/// Folders that are not in the same place everywhere. The first one wins when
/// two lead to the same folder.
pub(crate) const ROOTS: [&str; 7] = [
    "app_dir",
    "saved_games",
    "documents",
    "locallow",
    "localappdata",
    "appdata",
    "user",
];

/// `manifest.json`: what makes a generation the one it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Manifest {
    format: u32,
    files: Vec<SavedFile>,
    /// Original files the app must not see.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    removed: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    empty_folders: Vec<String>,
    /// Original files it was made for, the app's executable among them.
    base: Vec<SavedFile>,
}

/// The revision a build came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    pub commit: String,
    /// There were changes that the commit does not have.
    pub dirty: bool,
}

/// Starts the warning of a generation that was made on another computer.
const FROM_ELSEWHERE: &str = "It was not built here";

/// `generation.json`: what is worth knowing about a generation but does not
/// identify it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Info {
    pub id: String,
    /// SHA-256 of `manifest.json`.
    pub sha256: String,
    /// The app (`C:\...\app.exe`).
    pub exe: String,
    pub profile: String,
    /// SHA-256 of `profile.json`.
    pub profile_sha256: String,
    pub vink_version: String,
    /// Milliseconds since the Unix epoch.
    pub created_ms: u64,
    /// The last time a deploy gave this same result.
    pub built_ms: u64,
    pub files: u64,
    pub bytes: u64,
    pub removed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl Info {
    /// If not, `created_ms` is when it came, and not when it was made.
    pub fn built_here(&self) -> bool {
        !self.warnings.iter().any(|w| w.starts_with(FROM_ELSEWHERE))
    }
}

/// A generation read from disk. Its files are not checked yet.
#[derive(Debug)]
pub struct Generation {
    dir: PathBuf,
    pub info: Info,
    manifest: Manifest,
    /// Its manifest, open. Windows does not move a folder with an open file,
    /// so nobody can delete the generation between the moment it is chosen
    /// and the one when an instance has it.
    _held: File,
}

/// One file of a generation in an instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Placed {
    /// Relative to the store.
    part: String,
    bytes: u64,
    modified_ms: u64,
}

/// `.vink-generation.json` in an instance's store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    id: String,
    sha256: String,
    since_ms: u64,
    files: Vec<Placed>,
    /// Marks for the original files it removes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    marks: Vec<String>,
    /// The ones it had before, the last one at the end.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    previous: Vec<String>,
}

/// The files a report talks about: how many, and the first ones.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Sample {
    pub count: usize,
    pub files: Vec<String>,
}

impl Sample {
    fn is_empty(&self) -> bool {
        self.count == 0
    }

    fn of(all: Vec<String>) -> Self {
        Self {
            count: all.len(),
            files: all.into_iter().take(SHOWN).collect(),
        }
    }

    fn text(&self) -> String {
        let more = self.count - self.files.len();
        let mut text = self.files.join(", ");
        if more > 0 {
            text.push_str(&format!(" and {more} more"));
        }
        text
    }
}

/// Where generations live: `%LOCALAPPDATA%\vink\generations`.
pub fn generations_root() -> Result<PathBuf> {
    Ok(instances::stores_root()?.with_file_name("generations"))
}

fn app_dir(exe: &Path) -> Result<PathBuf> {
    Ok(generations_root()?.join(instances::app_key(exe)?))
}

pub(crate) fn expand_root(root: &str, exe: &Path) -> Result<PathBuf> {
    let vars = TemplateVars {
        exe,
        instance: None,
    };
    let (folder, _) = instances::expand_template(&format!("{{{root}}}"), &vars)?;
    instances::plain(Path::new(&folder))
}

/// `path` as a manifest writes it: `app_dir\mods\a.dll`, or `D\Data\a.dll`
/// when it is in no known folder.
pub(crate) fn portable(path: &Path, exe: &Path) -> Result<PathBuf> {
    let path = instances::plain(path)?;
    let mut best: Option<(usize, PathBuf)> = None;
    for root in ROOTS {
        let Ok(folder) = expand_root(root, exe) else {
            continue;
        };
        let depth = folder.components().count();
        if best.as_ref().is_some_and(|(b, _)| *b >= depth) {
            continue;
        }
        if let Some(rest) = inside(&path, &folder) {
            let mut name = PathBuf::from(root);
            name.extend(rest.components());
            best = Some((depth, name));
        }
    }
    if let Some((_, name)) = best {
        return Ok(name);
    }
    let text = path.to_string_lossy();
    ensure!(
        text.as_bytes().get(1) == Some(&b':'),
        "{text} is not on a local drive"
    );
    let mut name = PathBuf::from(&text[..1]);
    name.push(text[2..].trim_start_matches('\\'));
    Ok(name)
}

/// The path that `portable` wrote as `name`.
pub(crate) fn located(name: &str, exe: &Path) -> Result<PathBuf> {
    let strange = || format!("{name:?} is not a path of a generation");
    let mut parts = Path::new(name).components();
    let Some(Component::Normal(first)) = parts.next() else {
        bail!(strange());
    };
    let rest = parts.as_path();
    ensure!(
        rest.components().all(|c| matches!(c, Component::Normal(_))),
        strange()
    );
    let first = first.to_string_lossy();
    let root = if first.len() == 1 {
        PathBuf::from(format!("{first}:\\"))
    } else {
        ensure!(ROOTS.contains(&first.as_ref()), strange());
        expand_root(&first, exe)?
    };
    Ok(root.join(rest))
}

fn with_mark(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(DELETED_MARK);
    name.into()
}

fn lower(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// The names of what is in `dir`, or none when it is not there.
fn names_in(dir: &Path) -> Result<Vec<PathBuf>> {
    let failed = || format!("Could not list {}", dir.display());
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(failed),
    };
    entries
        .map(|e| Ok(PathBuf::from(e?.file_name())))
        .collect::<std::io::Result<_>>()
        .with_context(failed)
}

/// The folders below `dir` with nothing in them, relative to it.
pub(crate) fn empty_folders(dir: &Path) -> Result<Vec<String>> {
    fn look(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<()> {
        let names = names_in(dir)?;
        if names.is_empty() && dir != root {
            out.push(dir.strip_prefix(root)?.display().to_string());
        }
        for name in names {
            let path = dir.join(name);
            if path.is_dir() {
                look(root, &path, out)?;
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    look(dir, dir, &mut out)?;
    out.sort();
    Ok(out)
}

/// The parts of an instance of the profile that are its state, or none when
/// the profile does not name them.
fn state_parts(prof: &Profile, instance: &str) -> Result<Vec<PathBuf>> {
    if prof.state.paths.is_empty() {
        return Ok(Vec::new());
    }
    let scope = Scope::of_profile(prof, instance)?;
    Ok(scope.parts.into_iter().map(|p| p.rel).collect())
}

/// Fails when a deployed file is also state: nobody could tell which of the
/// two the instance should have.
fn check_not_state(parts: &Parts, state: &[PathBuf]) -> Result<()> {
    for part in parts.files.keys().chain(&parts.removed) {
        if let Some(both) = state.iter().find(|s| inside(part, s).is_some()) {
            bail!(
                "The deploy changes {}, which is in the profile's [state] paths ({}). A file belongs to the generation or to the state, not to both: leave it out of one of them",
                part.display(),
                both.display()
            );
        }
    }
    Ok(())
}

/// Fails when some of `state`, parts of an instance that are about to be
/// saved or replaced, came from its generation: putting back one of the two
/// later would undo the other.
pub fn check_state_apart(store: &Path, instance: &str, state: &[PathBuf]) -> Result<()> {
    let Some(record) = read_record(store)? else {
        return Ok(());
    };
    let deployed = record.files.iter().map(|f| &f.part).chain(&record.marks);
    for part in deployed {
        if state.iter().any(|s| inside(Path::new(part), s).is_some()) {
            bail!(
                "Instance {instance} has generation {}, and this state would include {part}, which the generation put there. Name the app's saves and settings in the profile's [state] paths, so that only they are the state. `vink run --fresh` starts the instance without the generation",
                record.id
            );
        }
    }
    Ok(())
}

/// What `vink generation create` did.
#[derive(Debug, Clone, Serialize)]
pub struct CreateReport {
    #[serde(flatten)]
    pub info: Info,
    pub dir: String,
    /// A deploy had given this same result before.
    pub existed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    /// The part of `bytes` that takes no more space, because a generation
    /// already had the same files.
    #[serde(skip_serializing_if = "is_zero")]
    pub shared_bytes: u64,
    /// Generations take more space than `VINK_GENERATIONS_WARN_MB`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage_warning: Option<String>,
    /// What may make it behave differently somewhere else, `warnings` too.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub limits: Vec<String>,
    pub deploy: DeployReport,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// `vink generation create`.
pub fn create(spec: &str, alias: Option<&str>) -> Result<CreateReport> {
    let (_, prof) = load_profile(spec)?;
    let app_dir = app_dir(Path::new(&prof.app.launch_exe))?;
    create_in(&app_dir, &prof, alias, &Quota::of(&prof)?)
}

fn create_in(
    app_dir: &Path,
    prof: &Profile,
    alias: Option<&str>,
    quota: &Quota,
) -> Result<CreateReport> {
    if let Some(alias) = alias {
        check_alias(alias)?;
    }
    ensure!(
        !prof.deploy.is_empty(),
        "Profile {} has no [[deploy]] steps, so there is nothing to keep as a generation",
        prof.app.name
    );
    let exe = Path::new(&prof.app.launch_exe);
    let (staging, held) = stage(app_dir)?;
    let built = build(&staging, exe, prof);
    let lock = swap::Lock::wait(app_dir);
    drop(held);
    let published = built.and_then(|(info, deploy, shared_bytes)| {
        let lock = lock?;
        let (info, existed) = publish(app_dir, &staging, info, quota)?;
        if let Some(alias) = alias {
            set_alias(app_dir, alias, &info.id)?;
        }
        drop(lock);
        Ok(CreateReport {
            shared_bytes: if existed { 0 } else { shared_bytes },
            storage_warning: quota.warning(app_dir),
            dir: app_dir.join(&info.id).display().to_string(),
            limits: limits(&info, prof),
            info,
            existed,
            alias: alias.map(str::to_string),
            deploy,
        })
    });
    if published.is_err() {
        let _ = instances::remove_store(&staging);
    }
    published.context("No generation was created")
}

/// A new folder to make a generation in. Its lock tells the others that
/// somebody is working in there.
fn stage(app_dir: &Path) -> Result<(PathBuf, swap::Lock)> {
    std::fs::create_dir_all(app_dir)
        .with_context(|| format!("Could not create {}", app_dir.display()))?;
    let _lock = swap::Lock::wait(app_dir)?;
    tidy(app_dir);
    let id = std::process::id();
    let staging = app_dir.join(format!("{PARTIAL}{id}-{}", instances::now_ms()));
    std::fs::create_dir(&staging)
        .with_context(|| format!("Could not create {}", staging.display()))?;
    let held = swap::Lock::wait(&staging)?;
    Ok((staging, held))
}

/// Runs the deploy in `staging` and describes the result there. Also returns
/// how many of its bytes other generations already had.
fn build(staging: &Path, exe: &Path, prof: &Profile) -> Result<(Info, DeployReport, u64)> {
    let work = staging.join(WORK);
    std::fs::create_dir(&work).with_context(|| format!("Could not create {}", work.display()))?;
    let files = Files::in_store(&work, exe, &prof.instances.folders)?.context(
        "A generation needs [instances] folders in the profile: they are the folders each copy has its own version of, and the deploy has to write in them",
    )?;
    let target = DeployInstance {
        name: String::new(),
        files: Some(files.clone()),
    };
    let mut warnings = crate::profile::check_deploy_stays_inside(prof, &target)?;
    // Before the deploy, which is made for the app as it is now.
    let base = base_files(prof, exe)?;
    let source = prof
        .generations
        .source
        .as_deref()
        .map(source_of)
        .transpose()?;
    let runs = prof.deploy.iter().any(|step| step.run.is_some());
    let originals = || runs.then(|| dates(&files.folders));
    let before = originals();
    let mut deploy = crate::profile::run_deploy(prof, true, false, Some(&target))?;
    // `warnings` says the same, and not about an instance.
    deploy.warnings.clear();
    let touched = differences(before.unwrap_or_default(), originals().unwrap_or_default());
    if !touched.is_empty() {
        warnings.push(format!(
            "While the deploy ran, files in the original folders changed. If it was the deploy, the generation does not have those changes, and every instance sees them: {}",
            Sample::of(touched).text()
        ));
    }

    let kept = staging.join(FILES);
    for folder in outermost(&files.folders) {
        let from = files.stored(&folder).context("Not a separated folder")?;
        if std::fs::symlink_metadata(&from).is_ok() {
            swap::rename(&from, &kept.join(portable(&folder, exe)?))?;
        }
    }
    let drives: Vec<PathBuf> = names_in(&work)?
        .into_iter()
        .filter(|n| n.as_os_str().len() == 1)
        .collect();
    if let Some(stray) = inventory(&work, &drives)?.first() {
        bail!(
            "The deploy wrote {}, outside the folders in [instances] folders",
            stray.path
        );
    }

    let aside = work.join(storage::ASIDE);
    storage::own_copies(&kept, &aside)?;
    let manifest = describe(&kept, base)?;
    let parts = parts_of(&manifest, &files, exe)?;
    check_not_state(&parts, &state_parts(prof, "any")?)?;
    let names = || manifest.files.iter().map(|f| f.path.clone());
    let shared: Vec<String> = names()
        .filter(|name| is_program(name) && !early::is_64_bit(&kept.join(name)))
        .collect();
    if !shared.is_empty() {
        warnings.push(format!(
            "An instance can only run its own version of a 64-bit (x64) program, so the original ones run instead of these: {}",
            Sample::of(shared).text()
        ));
    }
    let staged = staging.file_name().unwrap_or_default().to_string_lossy();
    let tied: Vec<String> = names()
        .filter(|name| mentions(&kept.join(name), &staged))
        .collect();
    if !tied.is_empty() {
        warnings.push(format!(
            "These files have the path of the temporary folder the deploy wrote in. It is not there anymore, and each deploy uses another, so it never gives the same generation twice: {}",
            Sample::of(tied).text()
        ));
    }

    let shared = storage::share(staging, &kept, &aside, &manifest.files)?;
    let text = serde_json::to_string_pretty(&manifest)?;
    let sha256 = hex(Sha256::digest(text.as_bytes()));
    swap::write_whole(&staging.join(MANIFEST_FILE), &text)?;
    let profile = serde_json::to_string_pretty(prof)?;
    swap::write_whole(&staging.join(PROFILE_FILE), &profile)?;
    let built_ms = instances::now_ms();
    let info = Info {
        id: format!("{ID_PREFIX}{}", &sha256[..ID_DIGITS]),
        sha256,
        exe: instances::plain(exe)?.display().to_string(),
        profile: prof.app.name.clone(),
        profile_sha256: hex(Sha256::digest(profile.as_bytes())),
        vink_version: env!("CARGO_PKG_VERSION").into(),
        created_ms: built_ms,
        built_ms,
        files: manifest.files.len() as u64,
        bytes: manifest.files.iter().map(|f| f.bytes).sum(),
        removed: manifest.removed.len() as u64,
        source,
        warnings,
    };
    swap::write_whole(
        &staging.join(INFO_FILE),
        &serde_json::to_string_pretty(&info)?,
    )?;
    instances::remove_store(&work)?;
    Ok((info, deploy, shared))
}

fn is_program(name: &str) -> bool {
    name.to_lowercase().ends_with(".exe")
}

/// Size and date of every file below `folders`, as far as they can be read.
fn dates(folders: &[PathBuf]) -> BTreeMap<PathBuf, (u64, Option<SystemTime>)> {
    let mut out = BTreeMap::new();
    let mut left = outermost(folders);
    while let Some(dir) = left.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            // Of the link itself, if it is one.
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if instances::is_reparse_point(&meta) {
                continue;
            }
            if meta.is_dir() {
                left.push(entry.path());
            } else {
                out.insert(entry.path(), (meta.len(), meta.modified().ok()));
            }
        }
    }
    out
}

/// The files that are not the same in both, or only in one.
fn differences<T: PartialEq>(
    before: BTreeMap<PathBuf, T>,
    after: BTreeMap<PathBuf, T>,
) -> Vec<String> {
    let there = before.keys().chain(after.keys());
    let changed: BTreeSet<&PathBuf> = there.filter(|p| before.get(*p) != after.get(*p)).collect();
    changed.iter().map(|p| p.display().to_string()).collect()
}

/// Whether the file at `path` has `text`, as UTF-8 or as UTF-16.
fn mentions(path: &Path, text: &str) -> bool {
    let small = std::fs::metadata(path).is_ok_and(|m| m.len() <= SEARCHED_BYTES);
    let Some(data) = small.then(|| std::fs::read(path).ok()).flatten() else {
        return false;
    };
    let wide: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let first = text.as_bytes()[0];
    data.iter()
        .enumerate()
        .filter(|(_, b)| **b == first)
        .any(|(at, _)| data[at..].starts_with(text.as_bytes()) || data[at..].starts_with(&wide))
}

/// What may make the same generation behave differently somewhere else.
fn limits(info: &Info, prof: &Profile) -> Vec<String> {
    let mut all = info.warnings.clone();
    if prof.generations.base.is_empty() {
        all.push(
            "The app's original files are not checked, other than the program that runs from there: list the ones it needs in [generations] base".into(),
        );
    }
    if prof.state.paths.is_empty() {
        all.push(
            "The profile does not say which files are the app's saves and settings, so they cannot be saved and put back apart: list them in [state] paths".into(),
        );
    }
    all
}

/// The manifest of what a deploy left in `kept`. Marks for removed originals
/// go to the manifest and leave the folder.
///
/// A program that the deploy replaces is not needed from the original
/// folder, unless it is one that keeps running from there.
fn describe(kept: &Path, base: Vec<SavedFile>) -> Result<Manifest> {
    let found = inventory(kept, &names_in(kept)?)?;
    let (marks, files): (Vec<_>, Vec<_>) = found
        .into_iter()
        .partition(|f| f.path.ends_with(DELETED_MARK));
    let written: BTreeSet<String> = files.iter().map(|f| f.path.to_lowercase()).collect();
    let mut removed = Vec::new();
    for mark in &marks {
        std::fs::remove_file(kept.join(&mark.path))
            .with_context(|| format!("Could not delete {}", mark.path))?;
        let path = mark.path.strip_suffix(DELETED_MARK).unwrap_or(&mark.path);
        // Or a step removed it and a later one wrote it again.
        if !written.contains(&path.to_lowercase()) {
            removed.push(path.to_string());
        }
    }
    ensure!(
        !files.is_empty() || !removed.is_empty(),
        "The deploy put nothing in the folders in [instances] folders"
    );
    let base = base
        .into_iter()
        .filter(|f| {
            !(is_program(&f.path)
                && written.contains(&f.path.to_lowercase())
                && early::is_64_bit(&kept.join(&f.path)))
        })
        .collect();
    Ok(Manifest {
        format: FORMAT,
        files,
        removed,
        empty_folders: empty_folders(kept)?,
        base,
    })
}

/// Gives the generation in `staging` its name, if the quota has room for it.
/// The caller holds the lock.
fn publish(app_dir: &Path, staging: &Path, mut info: Info, quota: &Quota) -> Result<(Info, bool)> {
    let dir = app_dir.join(&info.id);
    if let Ok(there) = open(&dir) {
        ensure!(
            there.info.sha256 == info.sha256,
            "Another generation has the id {}",
            info.id
        );
        if there.check_files().is_ok() {
            info.created_ms = there.info.created_ms;
            let profile = std::fs::read_to_string(staging.join(PROFILE_FILE))?;
            swap::write_whole(&dir.join(PROFILE_FILE), &profile)?;
            swap::write_whole(&dir.join(INFO_FILE), &serde_json::to_string_pretty(&info)?)?;
            instances::remove_store(staging)?;
            return Ok((info, true));
        }
    }
    let _room = quota.check(app_dir, staging, &info.id)?;
    if dir.exists() {
        // It is damaged, and this is what it should have been.
        let damaged = storage::set_aside(app_dir, &info.id)?;
        let _ = instances::remove_store(&damaged);
    }
    swap::rename(staging, &dir)?;
    Ok((info, false))
}

/// What interrupted deploys and deletions left, and nobody is using. The
/// caller holds the lock.
fn leftovers(app_dir: &Path) -> Vec<PathBuf> {
    names_in(app_dir)
        .unwrap_or_default()
        .iter()
        .filter(|name| name.to_string_lossy().starts_with(PARTIAL))
        .map(|name| app_dir.join(name))
        .filter(|path| matches!(swap::Lock::now(path), Ok(Some(_))))
        .collect()
}

/// Removes the leftovers. The caller holds the lock.
fn tidy(app_dir: &Path) {
    for path in leftovers(app_dir) {
        let _ = instances::remove_store(&path);
    }
}

/// `folders` without the ones inside another.
fn outermost(folders: &[PathBuf]) -> Vec<PathBuf> {
    let mut sorted = folders.to_vec();
    sorted.sort_by_key(|f| f.components().count());
    let mut out: Vec<PathBuf> = Vec::new();
    for folder in sorted {
        if !out.iter().any(|o| inside(&folder, o).is_some()) {
            out.push(folder);
        }
    }
    out
}

/// The original files a generation of this profile needs.
pub(crate) fn base_files(prof: &Profile, exe: &Path) -> Result<Vec<SavedFile>> {
    let vars = TemplateVars {
        exe,
        instance: None,
    };
    let mut paths = vec![exe.to_path_buf()];
    for path in &prof.generations.base {
        let (full, _) = instances::expand_template(path, &vars)
            .with_context(|| format!("[generations] base: {path:?}"))?;
        ensure!(
            Path::new(&full).is_absolute(),
            "[generations] base: {path:?} is not a full path: start it with a drive or a {{variable}}"
        );
        paths.push(full.into());
    }
    let mut out: BTreeMap<String, SavedFile> = BTreeMap::new();
    for path in paths {
        let path = instances::plain(&path)?;
        let (parent, name) = split(&path)?;
        let found = inventory(parent, &[name])?;
        ensure!(
            !found.is_empty(),
            "{} is not there, and the generation needs it",
            path.display()
        );
        let parent = portable(parent, exe)?;
        for file in found {
            let path = parent.join(&file.path).display().to_string();
            out.insert(path.to_lowercase(), SavedFile { path, ..file });
        }
    }
    Ok(out.into_values().collect())
}

fn split(path: &Path) -> Result<(&Path, PathBuf)> {
    path.parent()
        .zip(path.file_name())
        .map(|(parent, name)| (parent, name.into()))
        .with_context(|| format!("{} is not a file or a folder", path.display()))
}

/// The commit checked out in `folder`.
fn source_of(folder: &str) -> Result<Source> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let git = |args: &[&str]| -> Result<String> {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(folder)
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .context("Could not run git")?;
        ensure!(
            out.status.success(),
            "git said: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let read = || -> Result<Source> {
        Ok(Source {
            commit: git(&["rev-parse", "HEAD"])?,
            dirty: !git(&["status", "--porcelain"])?.is_empty(),
        })
    };
    read().with_context(|| format!("Could not read the revision of [generations] source {folder}"))
}

fn open(dir: &Path) -> Result<Generation> {
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    let read = |file: &str| {
        let path = dir.join(file);
        std::fs::read_to_string(&path).with_context(|| format!("Could not read {}", path.display()))
    };
    let opened = || -> Result<Generation> {
        let manifest = dir.join(MANIFEST_FILE);
        let held = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&manifest)
            .with_context(|| format!("Could not read {}", manifest.display()))?;
        let info: Info = serde_json::from_str(&read(INFO_FILE)?)?;
        let text = read(MANIFEST_FILE)?;
        ensure!(
            hex(Sha256::digest(text.as_bytes())) == info.sha256 && info.id == *name,
            "its {MANIFEST_FILE} was changed"
        );
        let manifest: Manifest = serde_json::from_str(&text)?;
        ensure!(
            manifest.format == FORMAT,
            "it was made by a newer vink: update this one"
        );
        Ok(Generation {
            dir: dir.to_path_buf(),
            info,
            manifest,
            _held: held,
        })
    };
    opened().with_context(|| format!("Generation {name} cannot be used"))
}

impl Generation {
    /// Fails unless its files are the ones it was created with.
    fn check_files(&self) -> Result<()> {
        let kept = self.dir.join(FILES);
        state::check_files(&self.manifest.files, &inventory(&kept, &names_in(&kept)?)?)
            .with_context(|| format!("Generation {} is damaged", self.info.id))
    }

    /// Fails unless the original files are the ones it was made for.
    fn check_base(&self, exe: &Path) -> Result<()> {
        for file in &self.manifest.base {
            let path = located(&file.path, exe)?;
            let (parent, name) = split(&path)?;
            let found = inventory(parent, &[name])?;
            ensure!(
                matches!(found.as_slice(), [f] if f.sha256 == file.sha256),
                "Generation {} was made for another version of {}, which changed or is not there. Create a generation again with what is installed now",
                self.info.id,
                path.display()
            );
        }
        Ok(())
    }

    /// Fails when one of its files is in the saved state `name`, whose
    /// `parts` may not be the ones the profile has now.
    pub fn check_apart_from(
        &self,
        prof: &Profile,
        instance: &str,
        parts: &[PathBuf],
    ) -> Result<()> {
        let files = own_files(prof, instance)?;
        let own = parts_of(&self.manifest, &files, Path::new(&prof.app.launch_exe))?;
        check_not_state(&own, parts)
            .context("The saved state has files that the generation also has")
    }

    /// Everything that can be checked before the instance is stopped.
    pub fn check(&self, prof: &Profile, instance: &str) -> Result<()> {
        let exe = Path::new(&prof.app.launch_exe);
        let files = own_files(prof, instance)?;
        let parts = parts_of(&self.manifest, &files, exe)?;
        check_not_state(&parts, &state_parts(prof, instance)?)?;
        self.check_base(exe)?;
        self.check_files()
    }
}

/// The generation `spec` names: an alias, `latest`, or an id or its start.
fn find(app_dir: &Path, spec: &str) -> Result<Generation> {
    let all = infos(app_dir);
    let id = if spec == LATEST {
        all.iter().max_by_key(|i| i.built_ms).map(|i| i.id.clone())
    } else if let Some(digits) = spec.strip_prefix(ID_PREFIX) {
        ensure!(
            digits.len() >= MIN_DIGITS,
            "{spec} is too short: use at least {MIN_DIGITS} digits of the id"
        );
        let digits = digits.to_lowercase();
        let mut found = all.iter().filter(|i| i.sha256.starts_with(&digits));
        let first = found.next();
        if let (Some(a), Some(b)) = (first, found.next()) {
            bail!("{spec} could be {} or {}: use more digits", a.id, b.id);
        }
        first.map(|i| i.id.clone())
    } else {
        read_aliases(app_dir)?.remove(spec)
    };
    let id = id.with_context(|| {
        format!("There is no generation {spec} for this app: `vink generation list` shows them")
    })?;
    open(&app_dir.join(id))
}

/// The generation `spec` of the profile's app.
pub fn find_for(prof: &Profile, spec: &str) -> Result<Generation> {
    find(&app_dir(Path::new(&prof.app.launch_exe))?, spec)
}

/// The generations of the profile's app, the one that was made first at the
/// start. Making one again does not move it.
pub fn by_age(prof: &Profile) -> Result<Vec<Info>> {
    let mut all = infos(&app_dir(Path::new(&prof.app.launch_exe))?);
    all.sort_by(|a, b| (a.created_ms, &a.id).cmp(&(b.created_ms, &b.id)));
    Ok(all)
}

/// What a generation has that is not as in another one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Changes {
    #[serde(skip_serializing_if = "Sample::is_empty")]
    pub added: Sample,
    #[serde(skip_serializing_if = "Sample::is_empty")]
    pub changed: Sample,
    #[serde(skip_serializing_if = "Sample::is_empty")]
    pub gone: Sample,
}

impl Changes {
    /// A line for each kind.
    pub fn lines(&self) -> Vec<String> {
        [
            ("Changed", &self.changed),
            ("New", &self.added),
            ("Gone", &self.gone),
        ]
        .into_iter()
        .filter(|(_, files)| !files.is_empty())
        .map(|(what, files)| format!("{what}: {}", files.text()))
        .collect()
    }
}

/// A generation as a case carries it.
pub(crate) struct Carried {
    /// `manifest.json`, whose SHA-256 is the generation's.
    pub manifest: String,
    /// Its files, named as the manifest does, and where each one is.
    pub files: Vec<(SavedFile, PathBuf)>,
}

impl Generation {
    /// What is in it, and which originals it hides.
    fn contents(&self) -> BTreeMap<&str, &str> {
        let files = self.manifest.files.iter();
        let files = files.map(|f| (f.path.as_str(), f.sha256.as_str()));
        let hidden = self.manifest.removed.iter().map(|p| (p.as_str(), ""));
        files.chain(hidden).collect()
    }

    /// What changed from this one to `newer`.
    pub fn changes_to(&self, newer: &Self) -> Changes {
        let (was, now) = (self.contents(), newer.contents());
        let only = |these: &BTreeMap<&str, &str>, not: &BTreeMap<&str, &str>| {
            let only = these.keys().filter(|p| !not.contains_key(*p));
            Sample::of(only.map(ToString::to_string).collect())
        };
        let changed = now
            .iter()
            .filter(|(p, v)| was.get(*p).is_some_and(|w| w != *v));
        Changes {
            added: only(&now, &was),
            changed: Sample::of(changed.map(|(p, _)| p.to_string()).collect()),
            gone: only(&was, &now),
        }
    }

    /// The original files it needs.
    pub(crate) fn base(&self) -> &[SavedFile] {
        &self.manifest.base
    }

    /// Everything that makes it, after checking that it is whole.
    pub(crate) fn carry(&self) -> Result<Carried> {
        self.check_files()?;
        let path = self.dir.join(MANIFEST_FILE);
        Ok(Carried {
            manifest: std::fs::read_to_string(&path)
                .with_context(|| format!("Could not read {}", path.display()))?,
            files: self
                .manifest
                .files
                .iter()
                .map(|f| (f.clone(), self.dir.join(FILES).join(&f.path)))
                .collect(),
        })
    }
}

/// The files and the needed originals in the text of a manifest.
pub(crate) fn read_manifest(text: &str) -> Result<(Vec<SavedFile>, Vec<SavedFile>)> {
    let manifest: Manifest = serde_json::from_str(text)?;
    ensure!(
        manifest.format == FORMAT,
        "The generation was made by a newer vink: update this one"
    );
    Ok((manifest.files, manifest.base))
}

/// Keeps a generation that came from somewhere else as one of the profile's
/// app. `write` puts the file that the manifest calls by that name where it
/// is told to. Nobody can delete it while the caller has what this returns.
pub(crate) fn adopt(
    prof: &Profile,
    manifest: &str,
    origin: &str,
    write: &mut dyn FnMut(&str, &Path) -> Result<()>,
) -> Result<Generation> {
    let app_dir = app_dir(Path::new(&prof.app.launch_exe))?;
    adopt_in(&app_dir, prof, manifest, origin, &Quota::of(prof)?, write)
}

fn adopt_in(
    app_dir: &Path,
    prof: &Profile,
    text: &str,
    origin: &str,
    quota: &Quota,
    write: &mut dyn FnMut(&str, &Path) -> Result<()>,
) -> Result<Generation> {
    let exe = Path::new(&prof.app.launch_exe);
    let (wanted, _) = read_manifest(text)?;
    let manifest: Manifest = serde_json::from_str(text)?;
    // Nothing is written before every name is known to be one.
    for name in wanted
        .iter()
        .map(|f| &f.path)
        .chain(&manifest.removed)
        .chain(&manifest.empty_folders)
    {
        located(name, exe)?;
    }
    let (staging, held) = stage(app_dir)?;
    let written = (|| -> Result<Info> {
        let kept = staging.join(FILES);
        std::fs::create_dir_all(&kept)
            .with_context(|| format!("Could not create {}", kept.display()))?;
        for folder in &manifest.empty_folders {
            std::fs::create_dir_all(kept.join(folder))?;
        }
        for file in &wanted {
            let to = kept.join(&file.path);
            std::fs::create_dir_all(to.parent().context("It has no folder")?)?;
            write(&file.path, &to)?;
        }
        state::check_files(&wanted, &inventory(&kept, &names_in(&kept)?)?)
            .context("The generation is damaged")?;
        let work = staging.join(WORK);
        storage::share(&staging, &kept, &work.join(storage::ASIDE), &wanted)?;
        let _ = instances::remove_store(&work);
        let sha256 = hex(Sha256::digest(text.as_bytes()));
        let profile = serde_json::to_string_pretty(prof)?;
        swap::write_whole(&staging.join(MANIFEST_FILE), text)?;
        swap::write_whole(&staging.join(PROFILE_FILE), &profile)?;
        let now = instances::now_ms();
        let info = Info {
            id: format!("{ID_PREFIX}{}", &sha256[..ID_DIGITS]),
            sha256,
            exe: instances::plain(exe)?.display().to_string(),
            profile: prof.app.name.clone(),
            profile_sha256: hex(Sha256::digest(profile.as_bytes())),
            vink_version: env!("CARGO_PKG_VERSION").into(),
            created_ms: now,
            built_ms: now,
            files: wanted.len() as u64,
            bytes: wanted.iter().map(|f| f.bytes).sum(),
            removed: manifest.removed.len() as u64,
            source: None,
            warnings: vec![format!("{FROM_ELSEWHERE}: it came with {origin}")],
        };
        swap::write_whole(
            &staging.join(INFO_FILE),
            &serde_json::to_string_pretty(&info)?,
        )?;
        Ok(info)
    })();
    let lock = swap::Lock::wait(app_dir);
    drop(held);
    let adopted = written.and_then(|info| {
        let _lock = lock?;
        // One that is here already was built here, and stays as it was.
        if let Ok(there) = open(&app_dir.join(&info.id))
            && there.info.sha256 == info.sha256
            && there.check_files().is_ok()
        {
            return Ok(there);
        }
        let (info, _) = publish(app_dir, &staging, info, quota)?;
        open(&app_dir.join(info.id))
    });
    let _ = instances::remove_store(&staging);
    adopted.context("The generation was not kept")
}

/// The generations in `app_dir` whose description can be read.
fn infos(app_dir: &Path) -> Vec<Info> {
    names_in(app_dir)
        .unwrap_or_default()
        .iter()
        .filter(|n| n.to_string_lossy().starts_with(ID_PREFIX))
        .filter_map(|n| {
            let text = std::fs::read_to_string(app_dir.join(n).join(INFO_FILE)).ok()?;
            let info: Info = serde_json::from_str(&text).ok()?;
            // Or a changed description would lead to another folder.
            (Path::new(&info.id) == n).then_some(info)
        })
        .collect()
}

fn check_alias(alias: &str) -> Result<()> {
    ensure!(
        state::check_state_name(alias).is_ok() && alias != LATEST && !alias.starts_with(ID_PREFIX),
        "Alias {alias:?} is not valid: use 1 to 64 letters, digits, -, _ or ., starting with a letter or digit. `{LATEST}` and names starting with `{ID_PREFIX}` already mean something"
    );
    Ok(())
}

fn read_aliases(app_dir: &Path) -> Result<BTreeMap<String, String>> {
    Ok(read_json(&app_dir.join(ALIASES_FILE))?.unwrap_or_default())
}

/// What a JSON file holds, or `None` when it is not there.
fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .with_context(|| format!("{} is damaged", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("Could not read {}", path.display())),
    }
}

fn write_aliases(app_dir: &Path, all: &BTreeMap<String, String>) -> Result<()> {
    swap::write_whole(
        &app_dir.join(ALIASES_FILE),
        &serde_json::to_string_pretty(all)?,
    )
}

/// Returns the id it named before. The caller holds the lock.
fn set_alias(app_dir: &Path, alias: &str, id: &str) -> Result<Option<String>> {
    let mut all = read_aliases(app_dir)?;
    let before = all.insert(alias.into(), id.into());
    write_aliases(app_dir, &all)?;
    Ok(before)
}

/// `vink generation rm --alias`.
#[derive(Debug, Serialize)]
pub struct UnnameReport {
    pub removed_alias: String,
    /// The generation it named, which stays.
    pub id: String,
}

/// Forgets an alias. The generation it names stays.
pub fn unname(spec: &str, alias: &str) -> Result<UnnameReport> {
    let (_, prof) = load_profile(spec)?;
    unname_in(&app_dir(Path::new(&prof.app.launch_exe))?, alias)
}

fn unname_in(app_dir: &Path, alias: &str) -> Result<UnnameReport> {
    // Nothing was built yet: taking the lock would create the folder.
    ensure!(app_dir.is_dir(), "No alias {alias}");
    let _lock = swap::Lock::wait(app_dir)?;
    let mut all = read_aliases(app_dir)?;
    let id = all
        .remove(alias)
        .with_context(|| format!("No alias {alias}"))?;
    write_aliases(app_dir, &all)?;
    Ok(UnnameReport {
        removed_alias: alias.into(),
        id,
    })
}

/// `vink generation alias`.
#[derive(Debug, Clone, Serialize)]
pub struct AliasReport {
    pub alias: String,
    pub id: String,
    /// The one it named before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
}

/// Makes `alias` name `generation`, and no other.
pub fn name(spec: &str, alias: &str, generation: &str) -> Result<AliasReport> {
    check_alias(alias)?;
    let (_, prof) = load_profile(spec)?;
    let app_dir = app_dir(Path::new(&prof.app.launch_exe))?;
    let id = find(&app_dir, generation)?.info.id;
    let _lock = swap::Lock::wait(&app_dir)?;
    let previous = set_alias(&app_dir, alias, &id)?.filter(|p| *p != id);
    Ok(AliasReport {
        alias: alias.into(),
        id,
        previous,
    })
}

/// Where a generation's files go in an instance, relative to its store.
struct Parts<'a> {
    files: BTreeMap<PathBuf, &'a SavedFile>,
    removed: Vec<PathBuf>,
    empty_folders: Vec<PathBuf>,
}

fn parts_of<'a>(manifest: &'a Manifest, files: &Files, exe: &Path) -> Result<Parts<'a>> {
    let part = |name: &String| -> Result<PathBuf> {
        let path = located(name, exe)?;
        let stored = files.stored(&path).with_context(|| {
            format!(
                "The generation has {}, which is not inside the profile's [instances] folders",
                path.display()
            )
        })?;
        Ok(stored.strip_prefix(&files.store)?.to_path_buf())
    };
    Ok(Parts {
        files: manifest
            .files
            .iter()
            .map(|f| Ok((part(&f.path)?, f)))
            .collect::<Result<_>>()?,
        removed: manifest.removed.iter().map(part).collect::<Result<_>>()?,
        empty_folders: manifest
            .empty_folders
            .iter()
            .map(part)
            .collect::<Result<_>>()?,
    })
}

fn own_files(prof: &Profile, instance: &str) -> Result<Files> {
    Files::of(Path::new(&prof.app.launch_exe), &prof.instance(instance))?.with_context(|| {
        format!(
            "Instance {instance} has no files of its own: list its folders in [instances] folders"
        )
    })
}

fn read_record(store: &Path) -> Result<Option<Record>> {
    read_json(&store.join(RECORD_FILE))
}

fn placed(root: &Path, part: &Path) -> Result<Placed> {
    let path = root.join(part);
    let meta = std::fs::symlink_metadata(&path)
        .with_context(|| format!("Could not read {}", path.display()))?;
    let modified = meta.modified()?.duration_since(std::time::UNIX_EPOCH);
    Ok(Placed {
        part: part.display().to_string(),
        bytes: meta.len(),
        modified_ms: modified.map_or(0, |d| d.as_millis() as u64),
    })
}

/// The generation that the instance kept in `store` has, as far as it can be
/// read.
pub fn of_store(store: &Path) -> Option<String> {
    Some(read_record(store).ok()??.id)
}

/// The files of `record` that are no longer as they were put there, going by
/// their size and date.
fn changed(store: &Path, record: &Record) -> Vec<String> {
    record
        .files
        .iter()
        .filter(|f| !placed(store, Path::new(&f.part)).is_ok_and(|now| now == **f))
        .map(|f| f.part.clone())
        .collect()
}

/// What an instance got from a generation.
#[derive(Debug, Clone, Serialize)]
pub struct UseReport {
    pub id: String,
    pub instance: String,
    /// The one it had before, if it was another.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
    /// It had these files already.
    pub unchanged: bool,
    pub files: u64,
    pub bytes: u64,
    /// Files of the generation it had that were changed or deleted since: the
    /// instance does not have those changes anymore.
    #[serde(skip_serializing_if = "Sample::is_empty")]
    pub replaced_changes: Sample,
    /// Files the instance has that are neither from the generation nor in
    /// the profile's `[state] paths`: what the app wrote, or an earlier
    /// deploy left.
    #[serde(skip_serializing_if = "Sample::is_empty")]
    pub other_files: Sample,
    /// What may make it behave differently somewhere else.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub limits: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_state: Option<state::SaveReport>,
}

/// Puts `generation` in a stopped instance of the profile. The caller ran
/// `Generation::check`. `previous` is what the instance will remember having
/// had, when it goes back.
pub fn place(
    prof: &Profile,
    instance: &str,
    generation: &Generation,
    previous: Option<Vec<String>>,
) -> Result<UseReport> {
    let exe = Path::new(&prof.app.launch_exe);
    let files = own_files(prof, instance)?;
    let state = state_parts(prof, instance)?;
    let mut report = place_in(&files, exe, &state, generation, previous)?;
    report.instance = instance.into();
    report.limits = limits(&generation.info, prof);
    files.record_metadata(exe, Some(&prof.app.name))?;
    Ok(report)
}

fn place_in(
    files: &Files,
    exe: &Path,
    state: &[PathBuf],
    generation: &Generation,
    previous: Option<Vec<String>>,
) -> Result<UseReport> {
    let store = &files.store;
    let info = &generation.info;
    let parts = parts_of(&generation.manifest, files, exe)?;
    let names: Vec<PathBuf> = parts.files.keys().cloned().collect();
    let marks: Vec<PathBuf> = parts.removed.iter().map(|p| with_mark(p)).collect();
    let wanted: Vec<SavedFile> = parts
        .files
        .iter()
        .map(|(part, f)| SavedFile {
            path: part.display().to_string(),
            ..(*f).clone()
        })
        .collect();
    let before = read_record(store)?;
    let replaced_changes = before
        .as_ref()
        .map(|b| changed(store, b))
        .unwrap_or_default();

    let change = what_changes(store, &parts, &marks, before.as_ref())?;
    let unchanged = before.as_ref().is_some_and(|b| b.sha256 == info.sha256)
        // Nothing to take away, and all there.
        && change.len() == names.len() + marks.len()
        && marks.iter().all(|m| store.join(m).exists())
        && state::check_files(&wanted, &inventory(store, &names)?).is_ok();
    if !unchanged {
        let mut previous = previous.unwrap_or_else(|| {
            let mut all = before
                .as_ref()
                .map(|b| b.previous.clone())
                .unwrap_or_default();
            all.extend(
                before
                    .iter()
                    .map(|b| b.id.clone())
                    .filter(|id| *id != info.id),
            );
            all
        });
        previous.drain(..previous.len().saturating_sub(KEEP_PREVIOUS));
        let mut change = change;
        change.push(RECORD_FILE.into());
        let parent_of = |path: &Path| -> Result<()> {
            let parent = path.parent().context("It has no parent folder")?;
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Could not create {}", parent.display()))
        };
        swap::replace(store, &change, |new| {
            for (part, file) in &parts.files {
                let from = generation.dir.join(FILES).join(&file.path);
                let to = new.join(part);
                parent_of(&to)?;
                std::fs::copy(&from, &to)
                    .with_context(|| format!("Could not copy {}", from.display()))?;
            }
            state::check_files(&wanted, &inventory(new, &names)?)
                .with_context(|| format!("Generation {} is damaged", info.id))?;
            for mark in &marks {
                let path = new.join(mark);
                parent_of(&path)?;
                std::fs::write(&path, [])
                    .with_context(|| format!("Could not write {}", path.display()))?;
            }
            let record = Record {
                id: info.id.clone(),
                sha256: info.sha256.clone(),
                since_ms: instances::now_ms(),
                files: names
                    .iter()
                    .map(|p| placed(new, p))
                    .collect::<Result<_>>()?,
                marks: marks.iter().map(|m| m.display().to_string()).collect(),
                previous,
            };
            swap::write_whole(
                &new.join(RECORD_FILE),
                &serde_json::to_string_pretty(&record)?,
            )
        })
        .with_context(|| format!("Generation {} was not put in the instance", info.id))?;
    }
    for folder in &parts.empty_folders {
        let path = swap::below(store, folder)?;
        std::fs::create_dir_all(&path)
            .with_context(|| format!("Could not create {}", path.display()))?;
    }

    let ours = names.iter().chain(&marks).map(|p| lower(p)).collect();
    let other_files = others(store, &ours, state)?;
    Ok(UseReport {
        id: info.id.clone(),
        instance: String::new(),
        previous: before.map(|b| b.id).filter(|id| *id != info.id),
        unchanged,
        files: info.files,
        bytes: info.bytes,
        replaced_changes: Sample::of(replaced_changes),
        other_files: Sample::of(other_files),
        limits: Vec::new(),
        failure_state: None,
    })
}

/// The parts of the store that a generation puts or takes away.
fn what_changes(
    store: &Path,
    parts: &Parts,
    marks: &[PathBuf],
    before: Option<&Record>,
) -> Result<Vec<PathBuf>> {
    let there = |part: &Path| std::fs::symlink_metadata(store.join(part));
    let mut change: Vec<PathBuf> = marks.to_vec();
    for part in parts.files.keys() {
        ensure!(
            !there(part).is_ok_and(|m| m.is_dir()),
            "{} is a file in the generation and a folder in the instance: `vink run --fresh` starts without it",
            part.display()
        );
        change.push(part.clone());
        // The app may have deleted the original, or a folder it is in.
        for above in part.ancestors().filter(|a| a.components().count() > 1) {
            let mark = with_mark(above);
            if there(&mark).is_ok() {
                change.push(mark);
            }
        }
    }
    for part in &parts.removed {
        if there(part).is_ok() {
            change.push(part.clone());
        }
    }
    if let Some(before) = before {
        for part in before.files.iter().map(|f| &f.part).chain(&before.marks) {
            let part = swap::part(part)?;
            if there(&part).is_ok_and(|m| !m.is_dir()) {
                change.push(part);
            }
        }
    }
    Ok(topmost(change))
}

/// `parts` once each, without the ones inside another.
fn topmost(mut parts: Vec<PathBuf>) -> Vec<PathBuf> {
    parts.sort_by_cached_key(|p| PathBuf::from(lower(p)));
    let mut out: Vec<PathBuf> = Vec::new();
    for part in parts {
        if !out.last().is_some_and(|l| inside(&part, l).is_some()) {
            out.push(part);
        }
    }
    out
}

/// Files of an instance that are not in `ours` nor in `state`.
fn others(store: &Path, ours: &BTreeSet<String>, state: &[PathBuf]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for drive in names_in(store)? {
        if drive.as_os_str().len() == 1 {
            list_others(store, &drive, ours, state, &mut out)?;
        }
    }
    out.sort();
    Ok(out)
}

/// Files below `at` that are not in `ours` nor in `state`.
fn list_others(
    store: &Path,
    at: &Path,
    ours: &BTreeSet<String>,
    state: &[PathBuf],
    out: &mut Vec<String>,
) -> Result<()> {
    if state.iter().any(|s| inside(at, s).is_some()) {
        return Ok(());
    }
    let meta = std::fs::symlink_metadata(store.join(at))
        .with_context(|| format!("Could not read {}", at.display()))?;
    if meta.is_dir() && !instances::is_reparse_point(&meta) {
        for name in names_in(&store.join(at))? {
            list_others(store, &at.join(name), ours, state, out)?;
        }
    } else if !ours.contains(&lower(at)) {
        out.push(at.display().to_string());
    }
    Ok(())
}

/// `vink generation use`: puts a generation in a stopped instance.
pub fn use_one(port: u16, spec: &str, instance: &str, generation: &str) -> Result<UseReport> {
    let (_, prof) = load_profile(spec)?;
    let generation = find_for(&prof, generation)?;
    change_to(port, &prof, spec, instance, &generation, None)
}

/// `vink generation rollback`: the one the instance had before.
pub fn rollback(port: u16, spec: &str, instance: &str) -> Result<UseReport> {
    let (_, prof) = load_profile(spec)?;
    let exe = Path::new(&prof.app.launch_exe);
    let store = own_files(&prof, instance)?.store;
    let (generation, previous) = last_one(&app_dir(exe)?, &store, instance)?;
    change_to(port, &prof, spec, instance, &generation, Some(previous))
}

/// The generation the instance had before, and the ones before that.
fn last_one(app_dir: &Path, store: &Path, instance: &str) -> Result<(Generation, Vec<String>)> {
    swap::recover(store)?;
    let record = read_record(store)?.with_context(|| {
        format!("Instance {instance} has no generation: `vink generation use` gives it one")
    })?;
    let mut previous = record.previous;
    let id = previous
        .pop()
        .with_context(|| format!("Instance {instance} had no generation before {}", record.id))?;
    Ok((open(&app_dir.join(id))?, previous))
}

/// Changes an instance's generation with the care of `vink state restore`.
fn change_to(
    port: u16,
    prof: &Profile,
    spec: &str,
    instance: &str,
    generation: &Generation,
    previous: Option<Vec<String>>,
) -> Result<UseReport> {
    state::ensure_stopped(port, prof, spec, instance)?;
    generation.check(prof, instance)?;
    state::recover_instance(Path::new(&prof.app.launch_exe), instance)?;
    let failure_state = state::keep_failure(port, prof, instance)?;
    let mut report = place(prof, instance, generation, previous)?;
    report.failure_state = failure_state;
    Ok(report)
}

/// The generation an instance has, as `vink run` reports it.
#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub id: String,
    /// Files changed or deleted since, by the app or by a deploy.
    #[serde(skip_serializing_if = "Sample::is_empty")]
    pub changed: Sample,
    /// Files that are neither from the generation nor state (`UseReport`).
    #[serde(skip_serializing_if = "Sample::is_empty")]
    pub other_files: Sample,
    /// What may make it behave differently somewhere else.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub limits: Vec<String>,
}

/// The generation an instance has, or `None` when its files came from
/// elsewhere.
pub fn status(prof: &Profile, instance: &str) -> Result<Option<Status>> {
    let store = own_files(prof, instance)?.store;
    let state = state_parts(prof, instance)?;
    status_in(
        &app_dir(Path::new(&prof.app.launch_exe))?,
        &store,
        prof,
        &state,
    )
}

fn status_in(
    app_dir: &Path,
    store: &Path,
    prof: &Profile,
    state: &[PathBuf],
) -> Result<Option<Status>> {
    let Some(record) = read_record(store)? else {
        return Ok(None);
    };
    let limits = match open(&app_dir.join(&record.id)) {
        Ok(generation) => limits(&generation.info, prof),
        Err(e) => vec![format!("{e:#}")],
    };
    let files = record.files.iter().map(|f| &f.part);
    let ours = files.chain(&record.marks).map(|p| lower(Path::new(p)));
    let other_files = others(store, &ours.collect(), state)?;
    Ok(Some(Status {
        changed: Sample::of(changed(store, &record)),
        other_files: Sample::of(other_files),
        limits,
        id: record.id,
    }))
}

/// Why the agent would not start an instance's own programs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoPrograms {
    /// It only starts the files an administrator allowed.
    Restricted,
    /// It is older than them.
    Older,
}

/// Fails when the agent would start the original app instead of the version
/// that comes with the generation the instance has or is about to get: the
/// run would seem to test something else. Returns a warning when that
/// happens with other programs, which the app may never start.
pub fn check_programs(
    prof: &Profile,
    instance: &str,
    generation: Option<&Generation>,
    agent: NoPrograms,
) -> Result<Option<String>> {
    let files = own_files(prof, instance)?;
    check_programs_in(&files, Path::new(&prof.app.launch_exe), generation, agent)
}

fn check_programs_in(
    files: &Files,
    exe: &Path,
    generation: Option<&Generation>,
    agent: NoPrograms,
) -> Result<Option<String>> {
    let (id, programs): (String, Vec<(PathBuf, PathBuf)>) = match generation {
        Some(g) => {
            let parts = parts_of(&g.manifest, files, exe)?;
            let kept = g.dir.join(FILES);
            let all = parts.files.into_iter();
            let all = all.map(|(part, f)| (part, kept.join(&f.path)));
            (g.info.id.clone(), all.collect())
        }
        None => {
            let Some(record) = read_record(&files.store)? else {
                return Ok(None);
            };
            let all = record.files.iter().map(|f| PathBuf::from(&f.part));
            let all = all.map(|part| (part.clone(), files.store.join(part)));
            (record.id.clone(), all.collect())
        }
    };
    let programs: Vec<PathBuf> = programs
        .into_iter()
        .filter(|(part, at)| is_program(&lower(part)) && early::is_64_bit(at))
        .map(|(part, _)| part)
        .collect();
    let (why, instead) = match agent {
        NoPrograms::Restricted => (
            "this elevated agent only starts the files an administrator allowed",
            "Use an agent without administrator rights, or register this one with `vink autostart install --elevated --admin-clients-only`",
        ),
        NoPrograms::Older => (
            "the running agent is older and only starts the original",
            "Update the agent, and restart the session with `vink shutdown` and `vink up`",
        ),
    };
    let app = files.stored(exe).map(|p| lower(&p));
    if let Some(part) = programs
        .iter()
        .find(|part| Some(lower(&files.store.join(part))) == app)
    {
        bail!(
            "Generation {id} has its own version of the app ({}), but {why}. {instead}",
            part.display()
        );
    }
    let names: Vec<String> = programs.iter().map(|p| p.display().to_string()).collect();
    Ok((!names.is_empty()).then(|| {
        format!(
            "Generation {id} has its own versions of these programs, but {why}. If the app starts them, the original ones run: {}",
            Sample::of(names).text()
        )
    }))
}

/// One generation, as `vink generation list` shows it.
#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub app_key: String,
    pub dir: String,
    #[serde(flatten)]
    pub info: Info,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// Instances that have it now.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub used_by: Vec<String>,
    /// Saved states of instances that had it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<String>,
    /// Cases kept here that are about it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cases: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ListReport {
    pub generations_dir: String,
    pub generations: Vec<Entry>,
    /// What could not be read, so the generation it uses is not shown.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

fn entries(places: &Places, holders: &Holders) -> Vec<Entry> {
    let app_dir = &places.generations;
    let app_key = app_dir.file_name().unwrap_or_default().to_string_lossy();
    infos(app_dir)
        .into_iter()
        .map(|info| Entry {
            app_key: app_key.clone().into_owned(),
            dir: app_dir.join(&info.id).display().to_string(),
            aliases: holders.aliases(&info.id),
            used_by: holders.instances(&info.id),
            states: holders.states(&info.id),
            cases: holders.cases(&info.id),
            info,
        })
        .collect()
}

/// `vink generation list`, only a profile's app's when given.
pub fn list(spec: Option<&str>) -> Result<ListReport> {
    let roots = Places::roots()?;
    let mut report = ListReport {
        generations_dir: roots.generations.display().to_string(),
        generations: Vec::new(),
        warnings: Vec::new(),
    };
    for app in roots.apps(storage::key_of(spec)?.as_deref())? {
        let holders = Holders::of(&app);
        report.generations.extend(entries(&app, &holders));
        report.warnings.extend(holders.unreadable);
    }
    report
        .generations
        .sort_by_key(|g| std::cmp::Reverse(g.info.built_ms));
    Ok(report)
}

/// `vink generation rm`.
#[derive(Debug, Clone, Serialize)]
pub struct RemoveReport {
    pub removed: String,
    pub dir: String,
}

pub fn remove(spec: &str, generation: &str) -> Result<RemoveReport> {
    let (_, prof) = load_profile(spec)?;
    let key = instances::app_key(Path::new(&prof.app.launch_exe))?;
    remove_in(&Places::roots()?.app(&key), generation)
}

fn remove_in(places: &Places, generation: &str) -> Result<RemoveReport> {
    let app_dir = &places.generations;
    let id = match find(app_dir, generation) {
        Ok(found) => found.info.id,
        // A damaged one can be removed too, by its whole id.
        Err(_)
            if names_in(app_dir)?.contains(&generation.into())
                && generation.starts_with(ID_PREFIX) =>
        {
            generation.to_string()
        }
        Err(e) => return Err(e),
    };
    let _lock = swap::Lock::wait(app_dir)?;
    // Whoever names one to delete may give up going back to it.
    storage::discard(places, &id, |h| !matches!(h, Holder::WayBack(_)))?;
    Ok(RemoveReport {
        dir: app_dir.join(&id).display().to_string(),
        removed: id,
    })
}

fn size(files: u64, bytes: u64) -> String {
    let s = if files == 1 { "" } else { "s" };
    format!("{files} file{s}, {}", instances::format_bytes(bytes))
}

pub fn render_create_text(report: &CreateReport) -> String {
    let info = &report.info;
    let alias = report.alias.as_ref().map(|a| format!(" ({a})"));
    let mut out = format!(
        "{} {}{}: {}.\n",
        if report.existed {
            "The deploy gave the same files as generation"
        } else {
            "Created generation"
        },
        info.id,
        alias.unwrap_or_default(),
        size(info.files, info.bytes)
    );
    if report.shared_bytes > 0 {
        out.push_str(&format!(
            "{} of them were already in other generations and take no more space.\n",
            instances::format_bytes(report.shared_bytes)
        ));
    }
    if let Some(source) = &info.source {
        let dirty = if source.dirty {
            ", with changes that are not in it"
        } else {
            ""
        };
        out.push_str(&format!("From commit {}{dirty}.\n", source.commit));
    }
    push_limits(&mut out, &report.limits);
    if let Some(warning) = &report.storage_warning {
        out.push_str(&format!("Warning: {warning}\n"));
    }
    out
}

fn push_limits(out: &mut String, limits: &[String]) {
    if !limits.is_empty() {
        out.push_str("It may not behave the same somewhere else:\n");
    }
    for limit in limits {
        out.push_str(&format!("- {limit}.\n"));
    }
}

pub fn render_use_text(report: &UseReport) -> String {
    let mut out = report
        .failure_state
        .as_ref()
        .map(state::render_save_text)
        .unwrap_or_default();
    let before = report.previous.as_ref().map(|p| format!(" instead of {p}"));
    out.push_str(&format!(
        "Instance {} {} generation {}{}: {}.\n",
        report.instance,
        if report.unchanged {
            "already had"
        } else {
            "now has"
        },
        report.id,
        before.unwrap_or_default(),
        size(report.files, report.bytes)
    ));
    if !report.replaced_changes.is_empty() {
        out.push_str(&format!(
            "The app or a deploy had changed these files of its generation, and those changes are gone: {}.\n",
            report.replaced_changes.text()
        ));
    }
    if !report.other_files.is_empty() {
        out.push_str(&format!(
            "It also has {} that are not from the generation: {}. `vink run --fresh --generation {}` starts without them.\n",
            if report.other_files.count == 1 { "1 file".into() } else { format!("{} files", report.other_files.count) },
            report.other_files.text(),
            report.id
        ));
    }
    push_limits(&mut out, &report.limits);
    out
}

pub fn render_list_text(report: &ListReport) -> String {
    let warnings = report.warnings.iter().map(|w| format!("Warning: {w}.\n"));
    let warnings: String = warnings.collect();
    if report.generations.is_empty() {
        let dir = &report.generations_dir;
        return format!("No generations in {dir}.\n{warnings}");
    }
    let dash = |text: String| if text.is_empty() { "-".into() } else { text };
    let rows = report.generations.iter().map(|g| {
        let states = g.states.iter().map(|s| format!("state {s}"));
        let users = g.used_by.iter().cloned().chain(states);
        let users: Vec<String> = users.chain(g.cases.iter().cloned()).collect();
        [
            g.info.id.clone(),
            dash(g.aliases.join(",")),
            g.info.profile.clone(),
            instances::format_timestamp_utc(g.info.built_ms),
            g.info.files.to_string(),
            instances::format_bytes(g.info.bytes),
            dash(users.join(",")),
        ]
    });
    state::table(
        [
            "ID", "ALIAS", "PROFILE", "BUILT", "FILES", "SIZE", "USED BY",
        ],
        rows.collect(),
    ) + &warnings
}

#[cfg(test)]
#[path = "generation_tests.rs"]
mod tests;
