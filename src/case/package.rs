//! The file of a case: a ZIP with `case.json` and the files it lists.
//!
//! ```text
//! case.json                    what it is, what it needs, and its files
//! profile.json                 the profile, without folders of one computer
//! recording.jsonl              the steps
//! images\1.png                 what the checks of the steps compare with
//! state\app_dir\saves\1.sav    the state it started from, if included
//! generation\manifest.json     the build, if included
//! generation\files\app_dir\mods\a.dll
//! evidence\...                 what the run left
//! ```
//!
//! The id of a case is the SHA-256 of `case.json`, which has the SHA-256 of
//! everything else. That tells damage and a wrong file, not who made it:
//! anybody can make another case.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::crash::CrashReport;
use crate::history::{Environment, InitialState, RunResult, StartedFrom};
use crate::protocol::AgentRequest;
use crate::recorder::{self, Expect, Recorded, RunRef};
use crate::runs::RunInfo;
use crate::state::{SavedFile, hex};

pub const FORMAT: u32 = 1;
pub const CASE_FILE: &str = "case.json";
pub const PROFILE_FILE: &str = "profile.json";
pub const RECORDING_FILE: &str = "recording.jsonl";
pub const IMAGES: &str = "images/";
pub const EVIDENCE: &str = "evidence/";
pub const STATE: &str = "state/";
pub const GENERATION_FILE: &str = "generation/manifest.json";
pub const GENERATION: &str = "generation/files/";
pub const ID_PREFIX: &str = "c-";
const ID_DIGITS: usize = 16;
/// Most bytes a case may unpack to unless told otherwise.
pub const DEFAULT_MAX_MB: u64 = 8 * 1024;
/// More than this is not a description.
const MAX_TEXT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_FILES: usize = 200_000;

/// `case.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Case {
    pub format: u32,
    /// Name of the profile.
    pub app: String,
    /// Where the app was, to look for it in the same place.
    pub found_at: String,
    /// It ran as an instance, with files of its own.
    pub instance: bool,
    pub start: Start,
    /// Absent: the app's files did not come from a generation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<Build>,
    /// Original files that must be the same on the other computer.
    pub base: Vec<SavedFile>,
    /// How the run ended.
    pub outcome: Outcome,
    pub environment: Environment,
    pub vink_version: String,
    /// When the run started, in milliseconds since the Unix epoch.
    pub started_ms: u64,
    /// Variables of the profile whose values are not here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_left_out: Vec<String>,
    /// What else is not here, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_out: Vec<String>,
    /// What may keep it from happening again somewhere else.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limits: Vec<String>,
    /// Every other file, named with `/`.
    pub files: Vec<SavedFile>,
}

/// What the instance had **before** the app was started. What a crash left
/// is something else: `outcome.failed_state` names it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Start {
    #[serde(flatten)]
    pub state: InitialState,
    /// What the saved state holds. Absent when nobody knows anymore.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holds: Option<StateFiles>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateFiles {
    /// Its files are in the case.
    pub included: bool,
    pub files: Vec<SavedFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub empty_folders: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Build {
    pub id: String,
    /// Its files are in the case.
    pub included: bool,
}

/// How a run ended.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Outcome {
    /// Absent: it was still running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<RunResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hung: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crash: Option<CrashReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ran_ms: Option<u64>,
    /// Name of the saved state with what the crash left. It is not the one
    /// the run started from, and it is not in the case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_state: Option<String>,
}

impl Outcome {
    pub fn of(run: &RunInfo) -> Self {
        Self {
            result: run.result,
            note: run.result_note.clone(),
            exit_code: run.exit_code,
            hung: run.hung,
            crash: run.crash.clone().map(|crash| CrashReport {
                // Where they were on that computer.
                minidump_path: None,
                minidump_error: None,
                last_frame_path: None,
                ..crash
            }),
            ran_ms: run.ended_ms.map(|end| end.saturating_sub(run.started_ms)),
            failed_state: run.evidence.as_ref().and_then(|e| e.failed_state.clone()),
        }
    }

    /// Whether the crash says in which module it was, and where in it.
    pub fn knows_the_place(&self) -> bool {
        let crash = self.crash.as_ref();
        crash.is_some_and(|c| c.faulting_module.is_some() && c.faulting_offset.is_some())
    }

    /// The same text for the same failure, or `None` if the app did not fail:
    /// it did not crash, hang or end with an error code. Two crashes are the same one as `case run` sees it.
    pub fn failure(&self) -> Option<String> {
        if let Some(crash) = &self.crash {
            let place = match (&crash.faulting_module, &crash.faulting_offset) {
                (Some(module), Some(offset)) => {
                    format!(" {}+{}", module.to_lowercase(), offset.to_lowercase())
                }
                (Some(module), None) => format!(" {}", module.to_lowercase()),
                _ => String::new(),
            };
            return Some(format!("crash {}{place}", crash.exception_code));
        }
        let code = self.exit_code.filter(|c| *c != 0);
        match self.result {
            Some(RunResult::Crashed) => Some("crash".into()),
            Some(RunResult::Exited) => code.map(|c| format!("exit code {c}")),
            _ => self.hung.then(|| "hung".into()),
        }
    }

    pub fn text(&self) -> String {
        if let Some(crash) = &self.crash {
            return format!("crashed: {}", crash.summary);
        }
        let how = match self.result {
            None if self.hung => "was hung",
            None => "was still running",
            Some(RunResult::Exited) => "ended by itself",
            Some(RunResult::Crashed) => "crashed",
            Some(RunResult::Stopped) => "was stopped",
            Some(RunResult::Killed) => "was killed",
            Some(RunResult::Unknown) => "ended, and nobody saw how",
        };
        match self
            .exit_code
            .filter(|_| self.result == Some(RunResult::Exited))
        {
            Some(code) => format!("{how} with code {code}"),
            None => how.into(),
        }
    }
}

/// A case that was read and is what it says to be.
#[derive(Debug, Clone)]
pub struct Package {
    pub id: String,
    pub case: Case,
    /// The profile, with `<vink:...>` folders.
    pub profile: Value,
    pub recorded: Vec<Recorded>,
    /// `generation/manifest.json`, when it is here.
    pub manifest: Option<String>,
}

/// Where the files of a case are read from.
pub trait Source {
    fn open(&mut self, name: &str) -> Result<Box<dyn Read + '_>>;
}

pub struct Zip(zip::ZipArchive<File>);

impl Zip {
    pub fn open(path: &Path) -> Result<Self> {
        let file =
            File::open(path).with_context(|| format!("Could not open {}", path.display()))?;
        let zip = zip::ZipArchive::new(file)
            .with_context(|| format!("{} is not a case: it is not a ZIP", path.display()))?;
        Ok(Self(zip))
    }

    /// The text of its `case.json`.
    pub fn case_text(&mut self) -> Result<String> {
        let mut text = String::new();
        Source::open(self, CASE_FILE)?
            .take(MAX_TEXT_BYTES)
            .read_to_string(&mut text)?;
        Ok(text)
    }

    /// Fails when there is something that `case.json` does not name.
    pub fn check_names(&self, files: &[SavedFile]) -> Result<()> {
        let known: BTreeSet<&str> = files
            .iter()
            .map(|f| f.path.as_str())
            .chain([CASE_FILE])
            .collect();
        for name in self.0.file_names() {
            let name = name.context("It has a name that cannot be read")?;
            ensure!(
                known.contains(&*name),
                "It also has {name:?}, which its {CASE_FILE} does not name"
            );
        }
        Ok(())
    }
}

impl Source for Zip {
    fn open(&mut self, name: &str) -> Result<Box<dyn Read + '_>> {
        let file = self.0.by_name(name);
        Ok(Box::new(
            file.with_context(|| format!("{name} is missing from it"))?,
        ))
    }
}

/// A case that was unpacked.
pub struct Folder(pub PathBuf);

impl Source for Folder {
    fn open(&mut self, name: &str) -> Result<Box<dyn Read + '_>> {
        let path = self.0.join(name);
        let file =
            File::open(&path).with_context(|| format!("Could not read {}", path.display()))?;
        Ok(Box::new(file))
    }
}

/// Reads `file`, giving up as soon as it is longer than it should be, and
/// hands it on to `to`. Fails unless it is the one that was packed.
pub fn copy_checked(from: &mut dyn Source, file: &SavedFile, to: &mut dyn Write) -> Result<()> {
    let mut left = from.open(&file.path)?.take(file.bytes + 1);
    let (mut hash, mut bytes) = (Sha256::new(), 0);
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let n = left
            .read(&mut buffer)
            .with_context(|| format!("{} is damaged", file.path))?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        bytes += n as u64;
        to.write_all(&buffer[..n])
            .with_context(|| format!("Could not write {}", file.path))?;
    }
    ensure!(
        bytes == file.bytes && hex(hash.finalize()) == file.sha256,
        "{} is damaged: it is not the file that was packed",
        file.path
    );
    Ok(())
}

pub fn id_of(case_json: &str) -> String {
    let hash = hex(Sha256::digest(case_json.as_bytes()));
    format!("{ID_PREFIX}{}", &hash[..ID_DIGITS])
}

/// The name in a case of the file that a state or a generation calls `name`.
pub fn packed(prefix: &str, name: &str) -> String {
    format!("{prefix}{}", name.replace('\\', "/"))
}

/// Fails unless `name` is a file that can be unpacked below a folder, and
/// only there.
fn check_name(name: &str) -> Result<()> {
    let reserved = |part: &str| {
        let stem = part.split('.').next().unwrap_or_default().trim_end();
        let stem = stem.to_ascii_uppercase();
        let port = |p: &str| {
            stem.strip_prefix(p)
                .is_some_and(|n| n.chars().count() == 1 && !n.starts_with(char::is_alphabetic))
        };
        matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || port("COM")
            || port("LPT")
    };
    let ok = |part: &str| {
        !part.is_empty()
            && part.len() <= 255
            && !part.ends_with(['.', ' '])
            && !part
                .chars()
                .any(|c| c.is_control() || r#"<>:"|?*\"#.contains(c))
            && !reserved(part)
    };
    ensure!(
        name.split('/').all(ok),
        "{name:?} is not a name a file of a case can have"
    );
    Ok(())
}

impl Package {
    /// Reads the descriptions in `from` and checks that they fit together.
    /// The other files are not read yet.
    pub fn read(from: &mut dyn Source, max_mb: u64) -> Result<Self> {
        let mut text = String::new();
        from.open(CASE_FILE)
            .context("It is not a case")?
            .take(MAX_TEXT_BYTES + 1)
            .read_to_string(&mut text)
            .with_context(|| format!("Could not read its {CASE_FILE}"))?;
        ensure!(
            text.len() as u64 <= MAX_TEXT_BYTES,
            "Its {CASE_FILE} is too long"
        );
        #[derive(Deserialize)]
        struct Version {
            format: u32,
        }
        let damaged = || format!("Its {CASE_FILE} is damaged");
        let version: Version = serde_json::from_str(&text).with_context(damaged)?;
        ensure!(
            version.format <= FORMAT,
            "It was made by a newer vink: update this one"
        );
        let case: Case = serde_json::from_str(&text).with_context(damaged)?;
        check_files(&case, max_mb)?;

        let mut read = |name: &str| -> Result<String> {
            let file = case.files.iter().find(|f| f.path == name);
            let file = file.with_context(|| format!("It has no {name}"))?;
            ensure!(file.bytes <= MAX_TEXT_BYTES, "Its {name} is too long");
            let mut bytes = Vec::new();
            copy_checked(from, file, &mut bytes)?;
            String::from_utf8(bytes).with_context(|| format!("Its {name} is not text"))
        };
        let profile = serde_json::from_str(&read(PROFILE_FILE)?)
            .with_context(|| format!("Its {PROFILE_FILE} is damaged"))?;
        let recorded = recorder::parse(&read(RECORDING_FILE)?, RECORDING_FILE)?;
        let manifest = match &case.generation {
            Some(build) if build.included => Some(read(GENERATION_FILE)?),
            _ => None,
        };
        let package = Self {
            id: id_of(&text),
            case,
            profile,
            recorded,
            manifest,
        };
        package.check()?;
        Ok(package)
    }

    fn check(&self) -> Result<()> {
        let packed_in = |prefix: &str| -> BTreeMap<String, &SavedFile> {
            let files = self.case.files.iter();
            files
                .filter_map(|f| Some((f.path.strip_prefix(prefix)?.to_string(), f)))
                .collect()
        };
        let same = |prefix: &str, wanted: &[SavedFile]| -> Result<()> {
            let found = packed_in(prefix);
            ensure!(
                found.len() == wanted.len()
                    && wanted.iter().all(|w| {
                        found
                            .get(&w.path.replace('\\', "/"))
                            .is_some_and(|f| f.sha256 == w.sha256 && f.bytes == w.bytes)
                    }),
                "The files in its {prefix} are not the ones it says"
            );
            Ok(())
        };
        let build = match (&self.case.generation, &self.manifest) {
            (Some(build), Some(text)) => {
                let sha256 = hex(Sha256::digest(text.as_bytes()));
                ensure!(
                    build.id.len() > 10 && format!("g-{sha256}").starts_with(&build.id),
                    "Its generation is not {}",
                    build.id
                );
                crate::generation::read_manifest(text)?.0
            }
            _ => Vec::new(),
        };
        same(GENERATION, &build)?;
        let state = self.case.start.holds.as_ref().filter(|s| s.included);
        same(STATE, state.map_or(&[][..], |s| &s.files))?;
        for file in &self.case.files {
            let name = file.path.as_str();
            let known = [IMAGES, EVIDENCE, STATE, GENERATION]
                .iter()
                .any(|p| name.starts_with(p))
                || [PROFILE_FILE, RECORDING_FILE].contains(&name)
                || (name == GENERATION_FILE && self.manifest.is_some());
            ensure!(known, "This vink does not know what its {name} is");
        }
        check_steps(&self.recorded, &self.case.files)
    }
}

fn check_files(case: &Case, max_mb: u64) -> Result<()> {
    ensure!(
        case.files.len() <= MAX_FILES,
        "It has too many files: {}",
        case.files.len()
    );
    let mut seen = BTreeSet::new();
    let mut total = 0u64;
    for file in &case.files {
        check_name(&file.path)?;
        ensure!(
            seen.insert(file.path.to_lowercase()),
            "It names {} twice",
            file.path
        );
        total = total.saturating_add(file.bytes);
    }
    // `a` cannot be a file and the folder of `a/b`.
    for name in &seen {
        for (at, _) in name.match_indices('/') {
            ensure!(
                !seen.contains(&name[..at]),
                "It names {} as a file and as a folder",
                &name[..at]
            );
        }
    }
    ensure!(
        total <= max_mb.saturating_mul(1024 * 1024),
        "It has {}, more than the {max_mb} MB it may have: pass --max-mb to accept it",
        crate::instances::format_bytes(total)
    );
    Ok(())
}

/// The run that the first step with a launch starts.
pub fn first_launch(recorded: &[Recorded]) -> Option<&RunRef> {
    recorded.iter().find_map(|r| r.started.as_ref())
}

/// Whether `run` is one that these steps start.
pub fn starts(recorded: &[Recorded], run: &RunRef) -> bool {
    let mut started = recorded.iter().filter_map(|r| r.started.as_ref());
    started.any(|s| s.id == run.id)
}

/// Fails unless every step is one that a recording can have, for the app the
/// case is about.
pub fn check_steps(recorded: &[Recorded], files: &[SavedFile]) -> Result<()> {
    let app = first_launch(recorded).context(
        "The recording does not start the app, so nobody would know what to start. Start the recording first, and the app with `vink run` after it",
    )?;
    for (i, rec) in recorded.iter().enumerate() {
        let at = i + 1;
        ensure!(
            rec.v.is_some(),
            "Step {at} was recorded by an older vink, which did not note which run it was for. Record it again"
        );
        match &rec.req {
            AgentRequest::Launch { .. } => {
                let started = rec
                    .started
                    .as_ref()
                    .with_context(|| format!("Step {at} started nothing"))?;
                ensure!(
                    (&started.label, &started.instance, &started.exe)
                        == (&app.label, &app.instance, &app.exe),
                    "Step {at} starts {} as well: a case is about one copy of one app",
                    started.name()
                );
            }
            AgentRequest::Ping => {}
            AgentRequest::Batch { .. } => bail!("Step {at} is several requests in one"),
            other => ensure!(
                recorder::is_recordable(other),
                "Step {at} ({}) is not something a recording has",
                crate::dispatch::op_name(other)
            ),
        }
        // The other person may have a copy of the app open, under that name.
        ensure!(
            rec.ended
                .iter()
                .all(|e| e.run.as_ref().is_some_and(|run| starts(recorded, run))),
            "Step {at} stops something that the case does not start"
        );
        for check in &rec.wait {
            if let Expect::Image { file, .. } = &check.on {
                let name = file.to_string_lossy();
                ensure!(
                    name.starts_with(IMAGES) && files.iter().any(|f| f.path == name),
                    "Step {at} compares with {name}, which is not in the case"
                );
            }
        }
    }
    Ok(())
}

/// What goes in a file of a case.
pub enum Content {
    Text(String),
    File(PathBuf),
    /// Only these bytes of it.
    Span(PathBuf, u64, u64),
}

impl Content {
    fn open(&self) -> Result<Box<dyn Read + '_>> {
        use std::io::{Seek, SeekFrom};
        let open = |path: &Path| {
            File::open(path).with_context(|| format!("Could not read {}", path.display()))
        };
        Ok(match self {
            Self::Text(text) => Box::new(text.as_bytes()),
            Self::File(path) => Box::new(open(path)?),
            Self::Span(path, from, to) => {
                let mut file = open(path)?;
                file.seek(SeekFrom::Start(*from))?;
                Box::new(file.take(to.saturating_sub(*from)))
            }
        })
    }
}

/// The files of a case that is being made, by name.
#[derive(Default)]
pub struct Contents(BTreeMap<String, Content>);

impl Contents {
    pub fn add(&mut self, name: impl Into<String>, content: Content) {
        self.0.insert(name.into(), content);
    }

    /// Reads all of them, to say what they are.
    pub fn list(&self) -> Result<Vec<SavedFile>> {
        self.0
            .iter()
            .map(|(name, content)| {
                let mut hash = Hashed::default();
                std::io::copy(&mut content.open()?, &mut hash)
                    .with_context(|| format!("Could not read {name}"))?;
                Ok(SavedFile {
                    path: name.clone(),
                    bytes: hash.bytes,
                    sha256: hex(hash.hash.finalize()),
                })
            })
            .collect()
    }

    /// Writes the case to `out`, or nothing when a file is not anymore the
    /// one in `case`.
    pub fn write(&self, case: &Case, case_json: &str, out: &Path, replace: bool) -> Result<()> {
        let exists = || std::fs::symlink_metadata(out).is_ok();
        let taken = || format!("{} exists: pass --force to replace it", out.display());
        ensure!(replace || !exists(), taken());
        let folder = out.parent().filter(|p| !p.as_os_str().is_empty());
        if let Some(folder) = folder {
            std::fs::create_dir_all(folder)
                .with_context(|| format!("Could not create {}", folder.display()))?;
        }
        let mut aside = out.as_os_str().to_os_string();
        aside.push(format!(".{}.partial", std::process::id()));
        let aside = PathBuf::from(aside);
        let written = self.write_to(case, case_json, &aside).and_then(|()| {
            ensure!(replace || !exists(), taken());
            std::fs::rename(&aside, out)
                .with_context(|| format!("Could not write {}", out.display()))
        });
        if written.is_err() {
            let _ = std::fs::remove_file(&aside);
        }
        written
    }

    fn write_to(&self, case: &Case, case_json: &str, to: &Path) -> Result<()> {
        let file =
            File::create(to).with_context(|| format!("Could not create {}", to.display()))?;
        let mut zip = zip::ZipWriter::new(file);
        // No dates: the same case is the same file.
        let options = zip::write::SimpleFileOptions::default()
            .last_modified_time(zip::DateTime::default())
            .large_file(true);
        zip.start_file(CASE_FILE, options)?;
        zip.write_all(case_json.as_bytes())?;
        for file in &case.files {
            let content = self.0.get(&file.path).context("A file is missing")?;
            zip.start_file(file.path.as_str(), options)?;
            let mut hash = Hashed::default();
            let mut from = content.open()?;
            let mut both = Both(&mut zip, &mut hash);
            std::io::copy(&mut from, &mut both)
                .with_context(|| format!("Could not pack {}", file.path))?;
            ensure!(
                hash.bytes == file.bytes && hex(hash.hash.finalize()) == file.sha256,
                "{} changed while it was being packed",
                file.path
            );
        }
        zip.finish()?.sync_all()?;
        Ok(())
    }
}

#[derive(Default)]
struct Hashed {
    hash: Sha256,
    bytes: u64,
}

impl Write for Hashed {
    fn write(&mut self, part: &[u8]) -> std::io::Result<usize> {
        self.hash.update(part);
        self.bytes += part.len() as u64;
        Ok(part.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Both<'a, A: Write, B: Write>(&'a mut A, &'a mut B);

impl<A: Write, B: Write> Write for Both<'_, A, B> {
    fn write(&mut self, part: &[u8]) -> std::io::Result<usize> {
        self.0.write_all(part)?;
        self.1.write_all(part)?;
        Ok(part.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

impl Case {
    /// What has to be on the other computer, in words.
    pub fn needs(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .base
            .iter()
            .map(|f| format!("{}, {} bytes, SHA-256 {}", f.path, f.bytes, f.sha256))
            .collect();
        if let Some(build) = self.generation.as_ref().filter(|b| !b.included) {
            out.push(format!("the generation {}", build.id));
        }
        if self.start.state.kind == StartedFrom::Saved {
            let name = self.start.state.name.as_deref().unwrap_or("?");
            match &self.start.holds {
                Some(holds) if holds.included => {}
                Some(holds) => out.push(format!(
                    "a saved state with the same {} files as {name}",
                    holds.files.len()
                )),
                None => out.push(format!(
                    "the saved state {name}, and nobody knows what it held"
                )),
            }
        }
        out.extend(
            self.env_left_out
                .iter()
                .map(|name| format!("a value for the variable {name}")),
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_would_leave_the_folder_are_refused() {
        for good in [
            "case.json",
            "images/1.png",
            "state/app_dir/a b/ñ.sav",
            "a/.b",
        ] {
            check_name(good).unwrap();
        }
        for bad in [
            "", "/a", "a//b", "../a", "a/../b", "a/./b", r"a\b", "C:/a", "a:b", "a.", "a ",
            "a/NUL", "nul.txt", "com1", "LPT9.log", "a\0b", "a/",
        ] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
    }
}
