//! Cases (E6.3b): a run that somebody else can do again.
//!
//! `vink case export` puts in one file what a run was made of, the state it
//! started from, what was done to it and how it ended. `vink case import`
//! keeps such a file here, and `vink case run` does it again and says
//! whether it ended the same way.
//!
//! `vink repeat` does it several times and counts how each one went, and
//! `vink bisect` does it with several builds, to find the first that fails.
//!
//! A case comes from somebody else, so nothing in it runs by itself:
//!
//! - `show` only reads the file.
//! - `import` checks every file, every name and the app installed here, and
//!   keeps the case. Nothing is started.
//! - `run` refuses until `vink case trust` says that a person wants its
//!   steps done on this computer. No MCP tool can say so.
//!
//! ```text
//! <cases>\c-0123456789abcdef\case.json ...   the case (see package.rs)
//! <cases>\c-0123456789abcdef\local.json      the app here, and whether it may run
//! ```
//!
//! Its build and its saved state go where the others are, next to those of
//! the app: `<generations>` and `<states>`.

mod bisect;
mod export;
mod package;
mod places;
mod repeat;
mod run;
#[cfg(test)]
pub mod tests;
mod view;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

pub use self::bisect::{
    BisectOptions, DEFAULT_MAX_TIMES, DEFAULT_TIMES as DEFAULT_BISECT_TIMES, bisect,
};
pub use self::export::{DUMP, ExportOptions, Extra, FRAME, LOGS, OUTPUT, export, this_user};
use self::package::{
    Case, Folder, GENERATION, ID_PREFIX, Package, STATE, Source, Zip, copy_checked, packed,
};
pub use self::package::{DEFAULT_MAX_MB, EVIDENCE, IMAGES, Outcome};
pub use self::places::Places;
pub use self::repeat::{
    Class, DEFAULT_SETUP_FAILURES, DEFAULT_TIMES, Expect, RepeatOptions, RepeatReport, repeat,
};
#[cfg(test)]
pub use self::run::judge;
pub use self::run::{OTHER_FILES, RunOptions, RunReport, Verdict, run};
pub use self::view::{Step, View, plain, request_text};
use crate::history::StartedFrom;
use crate::instances;
use crate::profile::{Profile, load_profile};
use crate::state::{self, SavedFile};
use crate::{generation, swap};

const LOCAL_FILE: &str = "local.json";
/// A case being unpacked: not one yet.
const PARTIAL: &str = ".partial-";
/// Fewest digits that can name a case.
const MIN_DIGITS: usize = 4;
/// Digits of the id in the name of its instance and its state.
const NAME_DIGITS: usize = 8;

/// `local.json`: what this computer adds to a case.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Local {
    /// The app here.
    exe: String,
    imported_ms: u64,
    /// When somebody said that it may run, with that app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    trusted_ms: Option<u64>,
    /// The saved state that came with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    state: Option<String>,
    /// The generation it is about, which is not deleted while it is here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    generation: Option<String>,
}

/// Where cases live: `%LOCALAPPDATA%\vink\cases`.
pub(crate) fn cases_root() -> Result<PathBuf> {
    Ok(instances::stores_root()?.with_file_name("cases"))
}

/// The name of the instance and the saved state of a case.
fn own_name(id: &str) -> String {
    let digits = id.strip_prefix(ID_PREFIX).unwrap_or(id);
    format!("case-{}", &digits[..NAME_DIGITS.min(digits.len())])
}

/// A case that is kept here.
struct Kept {
    dir: PathBuf,
    package: Package,
    local: Local,
}

impl Kept {
    fn exe(&self) -> &Path {
        Path::new(&self.local.exe)
    }

    /// Its files, except those that went to the app's generations and states.
    fn open(dir: &Path) -> Result<Self> {
        let name = dir.file_name().unwrap_or_default().to_string_lossy();
        let opened = || -> Result<Self> {
            let mut folder = Folder(dir.to_path_buf());
            let package = Package::read(&mut folder, u64::MAX)?;
            ensure!(package.id == *name, "its case.json was changed");
            for file in package.case.files.iter().filter(|f| stays(f)) {
                copy_checked(&mut folder, file, &mut std::io::sink())?;
            }
            let text = std::fs::read_to_string(dir.join(LOCAL_FILE))?;
            Ok(Self {
                dir: dir.to_path_buf(),
                package,
                local: serde_json::from_str(&text)?,
            })
        };
        opened().with_context(|| format!("The case {name} cannot be used: import it again"))
    }

    fn save_local(&self) -> Result<()> {
        write_local(&self.dir, &self.local)
    }
}

fn write_local(dir: &Path, local: &Local) -> Result<()> {
    let text = serde_json::to_string_pretty(local)?;
    swap::write_whole(&dir.join(LOCAL_FILE), &text)
}

/// Whether a file of a case is kept in its folder.
fn stays(file: &SavedFile) -> bool {
    !file.path.starts_with(STATE) && !file.path.starts_with(GENERATION)
}

fn ids(root: &Path) -> Vec<String> {
    let mut ids: Vec<String> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(ID_PREFIX))
        .collect();
    ids.sort();
    ids
}

/// The folder of the case that `spec` names: its id, or the start of it.
fn find(root: &Path, spec: &str) -> Result<PathBuf> {
    let digits = spec.strip_prefix(ID_PREFIX).unwrap_or(spec);
    ensure!(
        digits.len() >= MIN_DIGITS && digits.bytes().all(|b| b.is_ascii_hexdigit()),
        "{spec:?} is not the id of a case: use {ID_PREFIX} and at least {MIN_DIGITS} digits of it"
    );
    let start = format!("{ID_PREFIX}{}", digits.to_lowercase());
    let found: Vec<String> = ids(root)
        .into_iter()
        .filter(|id| id.starts_with(&start))
        .collect();
    match found.as_slice() {
        [id] => Ok(root.join(id)),
        [] => bail!("There is no case {spec} here: `vink case list` shows them"),
        more => bail!("{spec} could be {}: use more digits", more.join(" or ")),
    }
}

/// The case's profile with the folders of this computer.
fn local_profile(package: &Package, exe: &Path) -> Result<Profile> {
    let mut value = package.profile.clone();
    places(package, exe)?.show_all(&mut value)?;
    let mut prof: Profile = serde_json::from_value(value)
        .map_err(|e| anyhow::anyhow!(crate::known::propose_field(&e.to_string())))
        .context("The profile in the case is not valid")?;
    prof.app.launch_exe = instances::plain(exe)?.display().to_string();
    // A case that was not made by `export` could have them.
    prof.deploy.clear();
    prof.session.startup_apps = false;
    prof.session.port = None;
    Ok(prof)
}

/// The folders that a case names, on this computer.
fn places(package: &Package, exe: &Path) -> Result<Places> {
    let dir = instances::instance_dir(exe, &own_name(&package.id))?;
    Ok(Places::of(exe, Some(&dir)))
}

/// The original files that are not the ones the case needs.
fn other_base(case: &Case, exe: &Path) -> Result<Vec<String>> {
    let mut wrong = Vec::new();
    for file in &case.base {
        let path = generation::located(&file.path, exe)?;
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            bail!("{:?} is not a file", file.path);
        };
        let found = state::inventory(folder, &[name.into()])?;
        match found.as_slice() {
            [f] if f.sha256 == file.sha256 => {}
            [] => wrong.push(format!("{} is not there", path.display())),
            _ => wrong.push(format!("{} is another version", path.display())),
        }
    }
    Ok(wrong)
}

fn check_base(case: &Case, exe: &Path) -> Result<()> {
    let wrong = other_base(case, exe)?;
    ensure!(
        wrong.is_empty(),
        "The case was made with other files than the ones here, so what happens here may be something else: {}. Install the version it needs, or pass --allow-other-base",
        wrong.join("; ")
    );
    Ok(())
}

/// The saved state here that holds what the case started from.
fn state_for(case: &Case, prof: &Profile) -> Result<Option<String>> {
    let Some(holds) = &case.start.holds else {
        return Ok(None);
    };
    let key = |f: &SavedFile| (f.path.to_lowercase(), f.sha256.clone());
    let wanted: BTreeSet<_> = holds.files.iter().map(key).collect();
    let exe = Path::new(&prof.app.launch_exe);
    for (entry, files) in state::with_files(prof)? {
        let found: Result<BTreeSet<_>> = files
            .into_iter()
            .map(|f| {
                let path = places::portable_part(&f.path, exe)?;
                Ok(key(&SavedFile { path, ..f }))
            })
            .collect();
        if found.is_ok_and(|found| found == wanted) {
            return Ok(Some(entry.info.name));
        }
    }
    Ok(None)
}

/// What the case needs and is not here.
fn missing(case: &Case, prof: &Profile) -> Result<Vec<String>> {
    let mut out = Vec::new();
    if let Some(build) = &case.generation
        && generation::find_for(prof, &build.id).is_err()
    {
        out.push(format!(
            "the generation {}: ask for a case exported with --include generation, or make it with `vink generation create`",
            build.id
        ));
    }
    if case.start.state.kind == StartedFrom::Saved && state_for(case, prof)?.is_none() {
        let name = case.start.state.name.as_deref().unwrap_or("?");
        out.push(format!(
            "a saved state with what {name:?} held: ask for a case exported with --include state"
        ));
    }
    Ok(out)
}

/// A case that is only read: a file, or one that is kept here.
pub struct Opened {
    pub package: Package,
    from: Box<dyn Source>,
    /// The app here, when the case is kept here.
    exe: Option<PathBuf>,
}

pub fn open(spec: &str, max_mb: u64) -> Result<Opened> {
    let root = cases_root()?;
    if !Path::new(spec).is_file() {
        let named = Path::new(spec);
        ensure!(
            named.extension().is_none() && named.components().count() < 2,
            "There is no file {spec}"
        );
        let kept = Kept::open(&find(&root, spec)?)?;
        return Ok(Opened {
            from: Box::new(Folder(kept.dir)),
            exe: Some(kept.local.exe.into()),
            package: kept.package,
        });
    }
    let (zip, package) = read_whole(Path::new(spec), max_mb)?;
    let kept = Kept::open(&root.join(&package.id)).ok();
    Ok(Opened {
        from: Box::new(zip),
        exe: kept.map(|k| k.local.exe.into()),
        package,
    })
}

impl Opened {
    pub fn view(&self) -> View {
        let p = &self.package;
        View::of(&p.id, &p.case, &p.profile, &p.recorded)
    }

    /// Hands one of its files on to `to`. Fails unless it is the packed one.
    pub fn copy(&mut self, file: &SavedFile, to: &mut dyn std::io::Write) -> Result<()> {
        copy_checked(self.from.as_mut(), file, to)
    }

    /// The folders of this computer that what happened here may name.
    pub fn places(&self) -> Result<Places> {
        match &self.exe {
            Some(exe) => places(&self.package, exe),
            None => Ok(Places::without_any_app()),
        }
    }
}

/// `vink case show`: a file, or a case that is kept here.
pub fn show(spec: &str, max_mb: u64) -> Result<View> {
    Ok(open(spec, max_mb)?.view())
}

/// Reads a case and all its files.
fn read_whole(path: &Path, max_mb: u64) -> Result<(Zip, Package)> {
    let read = || -> Result<(Zip, Package)> {
        let mut zip = Zip::open(path)?;
        let package = Package::read(&mut zip, max_mb)?;
        zip.check_names(&package.case.files)?;
        for file in &package.case.files {
            copy_checked(&mut zip, file, &mut std::io::sink())?;
        }
        Ok((zip, package))
    };
    read().with_context(|| format!("{} cannot be used as a case", path.display()))
}

#[derive(Debug, Clone, Default)]
pub struct ImportOptions {
    pub file: PathBuf,
    /// The app here, when it is not where the case says.
    pub exe: Option<PathBuf>,
    pub allow_other_base: bool,
    pub max_mb: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportReport {
    pub id: String,
    pub app: String,
    /// The app here.
    pub exe: String,
    pub dir: String,
    /// The generation and the saved state that came with it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Original files that are not the ones the case was made with.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub other_base: Vec<String>,
    /// What it still needs to run.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
    /// Variables to give a value with `vink case run --env`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    pub trusted: bool,
}

/// `vink case import`: keeps a case here. Nothing in it runs.
pub fn import(opts: &ImportOptions) -> Result<ImportReport> {
    import_in(&cases_root()?, opts)
}

fn import_in(root: &Path, opts: &ImportOptions) -> Result<ImportReport> {
    let (mut zip, package) = read_whole(&opts.file, opts.max_mb)?;
    let case = &package.case;
    let exe = find_app(case, opts.exe.as_deref())?;
    let other = other_base(case, &exe)?;
    if !opts.allow_other_base {
        check_base(case, &exe)?;
    }
    let prof = local_profile(&package, &exe)?;
    // Every name must be one here before anything is written.
    places(&package, &exe)?.show_all(&mut serde_json::to_value(&package.recorded)?)?;

    std::fs::create_dir_all(root)
        .with_context(|| format!("Could not create {}", root.display()))?;
    let _lock = swap::Lock::wait(root)?;
    tidy(root);

    let mut report = ImportReport {
        id: package.id.clone(),
        app: case.app.clone(),
        exe: prof.app.launch_exe.clone(),
        dir: root.join(&package.id).display().to_string(),
        generation: None,
        state: None,
        other_base: other,
        missing: Vec::new(),
        env: case.env_left_out.clone(),
        trusted: false,
    };
    let origin = format!("case {}", package.id);
    // Nobody deletes it before the case that needs it is here.
    let mut held = None;
    if let Some(manifest) = &package.manifest {
        let mut write = |name: &str, to: &Path| write_file(&mut zip, case, GENERATION, name, to);
        let kept = generation::adopt(&prof, manifest, &origin, &mut write)?;
        report.generation = Some(kept.info.id.clone());
        held = Some(kept);
    }
    if let Some(holds) = case.start.holds.as_ref().filter(|h| h.included) {
        let files = instances::Files::of(&exe, &prof.instance(&own_name(&package.id)))?;
        let part = |name: &str| places::local_part(name, &exe, files.as_ref());
        let mut wanted = Vec::new();
        for file in &holds.files {
            let path = part(&file.path)?.display().to_string();
            wanted.push(SavedFile {
                path,
                ..file.clone()
            });
        }
        let name = own_name(&package.id);
        state::adopt(&prof, &name, &wanted, |to| {
            for folder in &holds.empty_folders {
                std::fs::create_dir_all(to.join(part(folder)?))?;
            }
            for (file, local) in holds.files.iter().zip(&wanted) {
                write_file(&mut zip, case, STATE, &file.path, &to.join(&local.path))?;
            }
            Ok(())
        })?;
        report.state = Some(name);
    }

    let dir = root.join(&package.id);
    let before = Kept::open(&dir).ok();
    let same_app = |k: &Kept| k.local.exe.eq_ignore_ascii_case(&prof.app.launch_exe);
    let local = Local {
        exe: prof.app.launch_exe.clone(),
        imported_ms: instances::now_ms(),
        // It was said of these same files, for this same app.
        trusted_ms: before
            .as_ref()
            .filter(|k| same_app(k))
            .and_then(|k| k.local.trusted_ms),
        state: report.state.clone(),
        generation: case.generation.as_ref().map(|b| b.id.clone()),
    };
    report.trusted = local.trusted_ms.is_some();
    if before.is_some() {
        write_local(&dir, &local)?;
    } else {
        let staging = root.join(format!("{PARTIAL}{}", package.id));
        let unpacked = unpack(&mut zip, &opts.file, case, &staging)
            .and_then(|()| write_local(&staging, &local))
            .and_then(|()| instances::remove_store(&dir))
            .and_then(|()| swap::rename(&staging, &dir));
        if unpacked.is_err() {
            let _ = instances::remove_store(&staging);
        }
        unpacked.context("The case was not imported")?;
    }
    drop(held);
    report.missing = missing(case, &prof)?;
    Ok(report)
}

/// Removes what an interrupted import left. The caller holds the lock.
fn tidy(root: &Path) {
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with(PARTIAL) {
            let _ = instances::remove_store(&entry.path());
        }
    }
}

fn unpack(zip: &mut Zip, from: &Path, case: &Case, to: &Path) -> Result<()> {
    std::fs::create_dir(to).with_context(|| format!("Could not create {}", to.display()))?;
    for file in case.files.iter().filter(|f| stays(f)) {
        write_checked(zip, file, &to.join(&file.path))?;
    }
    // Its id is the hash of this exact text.
    let text = Zip::open(from)?.case_text()?;
    ensure!(
        package::id_of(&text) == package::id_of(&zip.case_text()?),
        "{} changed while it was being imported",
        from.display()
    );
    swap::write_whole(&to.join(package::CASE_FILE), &text)
}

fn write_file(zip: &mut Zip, case: &Case, prefix: &str, name: &str, to: &Path) -> Result<()> {
    let name = packed(prefix, name);
    let file = case.files.iter().find(|f| f.path == name);
    write_checked(zip, file.with_context(|| format!("It has no {name}"))?, to)
}

fn write_checked(zip: &mut Zip, file: &SavedFile, to: &Path) -> Result<()> {
    if let Some(folder) = to.parent() {
        std::fs::create_dir_all(folder)
            .with_context(|| format!("Could not create {}", folder.display()))?;
    }
    let mut out = std::fs::File::create_new(to)
        .with_context(|| format!("Could not create {}", to.display()))?;
    copy_checked(zip, file, &mut out)
}

/// The app of a case on this computer: `given`, the one of the profile with
/// the same name, or the one in the same place.
fn find_app(case: &Case, given: Option<&Path>) -> Result<PathBuf> {
    let there = Places::without_any_app()
        .show(&case.found_at)
        .ok()
        .map(PathBuf::from);
    let name = Path::new(&case.found_at)
        .file_name()
        .context("The case does not say which app it is about")?;
    let is_it = |path: &Path| {
        path.file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case(name))
    };
    if let Some(path) = given {
        let path = instances::plain(path)?;
        ensure!(path.is_file(), "{} is not there", path.display());
        ensure!(
            is_it(&path),
            "The case is about {}, and {} has another name",
            name.display(),
            path.display()
        );
        return Ok(path);
    }
    let of_profile = load_profile(&case.app)
        .ok()
        .map(|(_, prof)| PathBuf::from(prof.app.launch_exe));
    let found: Vec<PathBuf> = [of_profile, there]
        .into_iter()
        .flatten()
        .filter(|path| is_it(path) && path.is_file())
        .collect();
    let right = found
        .iter()
        .find(|path| other_base(case, path).is_ok_and(|wrong| wrong.is_empty()));
    right.or(found.first()).cloned().with_context(|| {
        format!(
            "{} is not where the case had it ({}): say where it is with --exe",
            name.display(),
            case.found_at
        )
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct TrustReport {
    pub id: String,
    pub trusted: bool,
    pub exe: String,
}

/// `vink case trust`: a person looked at the case and wants it to run here.
pub fn trust(spec: &str, revoke: bool) -> Result<TrustReport> {
    trust_in(&cases_root()?, spec, revoke)
}

fn trust_in(root: &Path, spec: &str, revoke: bool) -> Result<TrustReport> {
    let mut kept = Kept::open(&find(root, spec)?)?;
    kept.local.trusted_ms = (!revoke).then(instances::now_ms);
    kept.save_local()?;
    Ok(TrustReport {
        id: kept.package.id,
        trusted: !revoke,
        exe: kept.local.exe,
    })
}

/// One case, as `vink case list` shows it.
#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exe: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended: Option<String>,
    pub trusted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imported_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ListReport {
    pub cases_dir: String,
    pub cases: Vec<Entry>,
}

pub fn list() -> Result<ListReport> {
    let root = cases_root()?;
    let cases = ids(&root)
        .into_iter()
        .map(|id| match Kept::open(&root.join(&id)) {
            Ok(kept) => Entry {
                id,
                app: Some(kept.package.case.app),
                exe: Some(kept.local.exe),
                ended: Some(kept.package.case.outcome.text()),
                trusted: kept.local.trusted_ms.is_some(),
                imported_ms: Some(kept.local.imported_ms),
                problem: None,
            },
            Err(e) => Entry {
                id,
                app: None,
                exe: None,
                ended: None,
                trusted: false,
                imported_ms: None,
                problem: Some(format!("{e:#}")),
            },
        })
        .collect();
    Ok(ListReport {
        cases_dir: root.display().to_string(),
        cases,
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct RemoveReport {
    pub removed: String,
    /// The saved state that had come with it, removed too.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// The generation it is about stays: something else may use it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation_kept: Option<String>,
}

/// `vink case rm`: the case, and the saved state that came with it.
pub fn remove(spec: &str) -> Result<RemoveReport> {
    remove_in(&cases_root()?, spec)
}

fn remove_in(root: &Path, spec: &str) -> Result<RemoveReport> {
    let dir = find(root, spec)?;
    let _lock = swap::Lock::wait(root)?;
    let mut report = RemoveReport {
        removed: dir
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        state: None,
        generation_kept: None,
    };
    // A damaged one can be removed too.
    if let Ok(kept) = Kept::open(&dir) {
        if let Some(name) = &kept.local.state {
            state::remove_of(kept.exe(), name)?;
            report.state = Some(name.clone());
        }
        report.generation_kept = kept.package.case.generation.map(|b| b.id);
    }
    instances::remove_store(&dir)?;
    Ok(report)
}

/// The generations that the cases in `root` are about, as `(case,
/// generation)`. Fails when one of them cannot say it.
pub(crate) fn generations_of(root: &Path) -> Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    for id in ids(root) {
        let path = root.join(&id).join(LOCAL_FILE);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            // Removed since, or never finished.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e).with_context(|| format!("Could not read {}", path.display())),
        };
        let local: Local = serde_json::from_str(&text)
            .with_context(|| format!("{} is damaged", path.display()))?;
        if let Some(generation) = local.generation {
            out.push((id, generation));
        }
    }
    Ok(out)
}

pub fn render_import_text(report: &ImportReport) -> String {
    let mut out = format!("Imported {} ({}).\n", report.id, report.app);
    out.push_str(&format!("  App here: {}\n", report.exe));
    for (what, name) in [("Generation", &report.generation), ("State", &report.state)] {
        if let Some(name) = name {
            out.push_str(&format!("  {what}: {name}\n"));
        }
    }
    let mut section = |title: &str, lines: &[String]| {
        if !lines.is_empty() {
            out.push_str(&format!("{title}\n"));
            for line in lines {
                out.push_str(&format!("  {line}\n"));
            }
        }
    };
    section(
        "Not the files it was made with, so it may end in another way:",
        &report.other_base,
    );
    section("Before it can run, it needs:", &report.missing);
    section(
        "Give these variables a value with --env NAME=VALUE:",
        &report.env,
    );
    if !report.trusted {
        out.push_str(&format!(
            "Nothing of it ran. Look at it with `vink case show {0}`. If you want its steps done on this computer, run `vink case trust {0}`, and then `vink case run {0}`.\n",
            report.id
        ));
    }
    out
}

pub fn render_list_text(report: &ListReport) -> String {
    if report.cases.is_empty() {
        return "No cases.\n".into();
    }
    let dash = || "-".to_string();
    let rows = report
        .cases
        .iter()
        .map(|c| {
            let ended = c.problem.clone().or(c.ended.clone());
            [
                c.id.clone(),
                c.app.clone().unwrap_or_else(dash),
                if c.trusted { "yes" } else { "no" }.into(),
                ended.unwrap_or_else(dash),
            ]
        })
        .collect();
    state::table(["CASE", "APP", "MAY RUN", "ENDED"], rows)
}

pub fn render_remove_text(report: &RemoveReport) -> String {
    let mut out = format!("Removed case {}.\n", report.removed);
    if let Some(state) = &report.state {
        out.push_str(&format!(
            "Removed the saved state {state} that came with it.\n"
        ));
    }
    if let Some(id) = &report.generation_kept {
        out.push_str(&format!(
            "The generation {id} stays: `vink generation rm` removes it.\n"
        ));
    }
    out
}
