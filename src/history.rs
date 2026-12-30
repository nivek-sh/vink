//! History of runs (E6.4): what stays known of a run once its agent is gone.
//!
//! `runs.rs` keeps the live processes of this agent, with their handles.
//! This keeps one small file per run, which the agent writes when the run
//! starts, when something worth knowing happens and when it ends, so nothing
//! depends on a client that is still connected.
//!
//! ## Where it lives
//!
//! | Agent | Records | Dumps, frames and output |
//! |---|---|---|
//! | Standard | `%LOCALAPPDATA%\vink\history` | `%LOCALAPPDATA%\vink\dumps` |
//! | Elevated | `%ProgramFiles%\vink\history\<SID>\runs` | `...\<SID>\dumps` |
//!
//! An elevated agent never works inside folders the user controls, where a
//! link could make it write as an administrator. Its folder is one that only
//! administrators can change and the user can read, so a standard client
//! reads the records of both without asking anybody. Nothing a client sends
//! says where to write: the folder is fixed, and file names come from run ids
//! the agent makes.
//!
//! Records read back are checked, and only ever used to show them, to find
//! the processes of a run by id **and** start time, and to count what can be
//! deleted. The agent never follows a path written in one.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::instances::{is_reparse_point, now_ms};
use crate::protocol::AgentRequest;
use crate::runs::{RunInfo, RunOutput};

/// Offered by agents that keep a history and can delete from it.
pub const FEATURE: &str = "run_history";
const FORMAT: u32 = 1;
const RECORD_EXTENSION: &str = "json";
/// A record is a few KB. Anything much larger is not one.
const MAX_RECORD_BYTES: u64 = 4 * 1024 * 1024;
/// `off` keeps no record of runs.
const OFF_ENV: &str = "VINK_HISTORY";
const DAYS_ENV: &str = "VINK_HISTORY_DAYS";
const MB_ENV: &str = "VINK_HISTORY_MB";
const KEEP_ENV: &str = "VINK_HISTORY_KEEP";
const DEFAULT_DAYS: u64 = 30;
const DEFAULT_MB: u64 = 512;
/// Runs the history shows unless told otherwise.
pub const DEFAULT_SHOWN: usize = 50;
const MS_PER_DAY: u64 = 86_400_000;
/// How often the agent looks for runs that ended without a job to say so.
const WATCH_EVERY: Duration = Duration::from_secs(1);
/// How long the agent waits for each of the last records when it shuts down.
const LAST_WRITES: Duration = Duration::from_secs(3);
/// An antivirus or a reader may have a file open for a moment.
const WRITE_TRIES: u32 = 10;
const RETRY: Duration = Duration::from_millis(50);
/// Longest text taken from a client for a record.
const MAX_TEXT: usize = 256;

// ---------------------------------------------------------------------------
// What a run is known by
// ---------------------------------------------------------------------------

/// Files vink can keep of a run, besides its record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Keep {
    /// The minidump of a crash (with `crash_monitor`).
    Dump,
    /// The last image before a crash.
    Frame,
    /// The captured stdout and stderr, and the debug output.
    Output,
}

const DEFAULT_KEEP: [Keep; 2] = [Keep::Dump, Keep::Frame];

/// How a run ended, as far as the agent can prove.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RunResult {
    /// By itself: `exit_code` is the launched process's.
    Exited,
    /// A process of the run failed, also when vink stopped it afterwards.
    Crashed,
    /// A `stop` request ended it.
    Stopped,
    /// A `kill` request ended it.
    Killed,
    /// Nobody saw how it ended.
    Unknown,
}

/// What an instance's files were when a run started.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum StartedFrom {
    /// A saved state (`--state`).
    Saved,
    /// Nothing: its state was deleted first (`--clean-state`, `--fresh`).
    Empty,
    /// Whatever the instance had.
    Inherited,
    #[default]
    Unknown,
}

/// The state a run started from. Two runs started from the same one only
/// when both say `empty`, or both say `saved` with the same `id`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct InitialState {
    pub kind: StartedFrom,
    /// `s-` and the SHA-256 of the saved state's list of files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The name it was saved under, which may stand for another one later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl InitialState {
    pub fn of(kind: StartedFrom) -> Self {
        Self {
            kind,
            ..Default::default()
        }
    }

    /// The saved state `name`, with the id of what it holds.
    pub fn saved(name: &str, id: Option<String>) -> Self {
        Self {
            kind: StartedFrom::Saved,
            name: Some(name.into()),
            note: id.is_none().then(|| {
                "Saved before states had a list of files, so it has no identifier and cannot be compared".into()
            }),
            id,
        }
    }
}

/// What a client knows about a launch and the agent does not. The agent
/// keeps it as the client said it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct LaunchContext {
    /// Name of the profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// SHA-256 of the profile as it was applied, defaults and options included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_sha256: Option<String>,
    /// The generation the instance has. Absent: its files came from elsewhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
    /// Some files of that generation were changed since it was put there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub generation_changed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_state: Option<InitialState>,
    /// What to keep of the run, instead of the agent's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<Vec<Keep>>,
}

/// `text` when it is `prefix` and then hexadecimal digits, as hashes are.
fn hash(text: &Option<String>, prefix: &str) -> Option<String> {
    let text = text.as_ref()?;
    let digits = text.strip_prefix(prefix)?;
    let ok = (1..=64).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_hexdigit());
    ok.then(|| text.clone())
}

fn short(text: &Option<String>) -> Option<String> {
    let text = text.as_ref()?;
    (text.len() <= MAX_TEXT && !text.chars().any(char::is_control)).then(|| text.clone())
}

impl LaunchContext {
    /// Without what is not what it says to be: this goes to a file that an
    /// elevated agent writes and other programs read.
    fn checked(&self) -> Self {
        Self {
            profile: short(&self.profile),
            profile_sha256: hash(&self.profile_sha256, ""),
            generation: hash(&self.generation, "g-"),
            generation_changed: self.generation_changed,
            initial_state: self.initial_state.as_ref().map(|s| InitialState {
                kind: s.kind,
                id: hash(&s.id, "s-"),
                name: short(&s.name),
                note: short(&s.note),
            }),
            keep: self.keep.clone(),
        }
    }
}

/// A short description of where a run took place.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Environment {
    /// Edition and build of Windows.
    pub windows: String,
    pub gpu: Vec<String>,
    /// Size of the session's screen, like `1280x720`.
    pub screen: String,
    /// The agent had administrator rights.
    pub elevated: bool,
}

impl Environment {
    fn now() -> Self {
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
        static MACHINE: OnceLock<(String, Vec<String>)> = OnceLock::new();
        let (windows, gpu) = MACHINE.get_or_init(|| {
            let version = crate::setup::windows_version();
            let build = version.build.map(|b| format!("build {b}"));
            let parts: Vec<String> = version.edition_id.into_iter().chain(build).collect();
            (parts.join(", "), crate::setup::enumerate_gpu_adapters())
        });
        let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        Self {
            windows: windows.clone(),
            gpu: gpu.clone(),
            screen: format!("{w}x{h}"),
            elevated: crate::setup::is_current_process_elevated(),
        }
    }
}

/// What a run was made of. Two runs can be compared by these identifiers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Origin {
    /// The vink of the agent that launched it.
    pub vink_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// SHA-256 of the profile as it was applied, defaults and options included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_sha256: Option<String>,
    /// `null` when the files of the app did not come from a generation, so
    /// nothing says which ones they were.
    #[serde(default)]
    pub generation: Option<String>,
    /// Some files of that generation were changed since it was put there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub generation_changed: bool,
    pub initial_state: InitialState,
    pub environment: Environment,
    /// Environment variables set for the launch. The history keeps only
    /// their names: the values may be secrets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_names: Vec<String>,
}

impl Origin {
    pub fn of(context: &LaunchContext, env: &BTreeMap<String, String>) -> Self {
        let context = context.checked();
        Self {
            vink_version: env!("CARGO_PKG_VERSION").into(),
            profile: context.profile,
            profile_sha256: context.profile_sha256,
            generation: context.generation,
            generation_changed: context.generation_changed,
            initial_state: context.initial_state.unwrap_or_default(),
            environment: Environment::now(),
            env_names: env.keys().cloned().collect(),
        }
    }
}

/// The part of a log file a run wrote. The file stays where the app has it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct LogSpan {
    pub path: String,
    /// First byte the run wrote.
    pub from: u64,
    /// Where the file ended when the run did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<u64>,
}

/// Where to find what a run left, besides what `crash` names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Evidence {
    /// File with its captured output, when `output` is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logs: Vec<LogSpan>,
    /// The state its crash left, kept as `failed-<run>` (see `vink state`).
    /// The client adds it: the agent does not know.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_state: Option<String>,
    /// Files named here or in `crash` that are gone. The client adds it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
}

// ---------------------------------------------------------------------------
// Records on disk
// ---------------------------------------------------------------------------

/// The agent that looks after a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Agent {
    pid: u32,
    /// When it started (FILETIME): Windows uses a pid again.
    started: u64,
    port: u16,
}

/// `<run_id>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    format: u32,
    agent: Agent,
    /// Processes of the run that were running, and when each one started.
    #[serde(default)]
    alive: BTreeMap<u32, u64>,
    #[serde(default)]
    keep: Vec<Keep>,
    run: RunInfo,
}

/// Tells whether the process with that id that started then still runs.
type StillRuns<'a> = &'a dyn Fn(u32, u64) -> bool;

impl Record {
    /// The run as it is now, for an agent or a client that only reads.
    fn view(mut self, still_runs: StillRuns) -> RunInfo {
        if self.run.result.is_none() && !still_runs(self.agent.pid, self.agent.started) {
            if self.survives(still_runs) {
                self.run.running = true;
                self.run.result_note =
                    Some("It still runs, but the agent that launched it is gone".into());
            } else {
                lose(&mut self.run);
            }
        }
        self.run.from_history = true;
        self.run
    }

    fn survives(&self, still_runs: StillRuns) -> bool {
        self.alive
            .iter()
            .any(|(&pid, &started)| still_runs(pid, started))
    }

    /// The date that counts for limits by age.
    fn when(&self) -> u64 {
        self.run.ended_ms.unwrap_or(self.run.started_ms)
    }
}

/// Closes a run whose agent ended before it did. Only what was seen before
/// counts: a missing exit code is not a sign of anything.
fn lose(run: &mut RunInfo) {
    run.running = false;
    for process in &mut run.processes {
        process.running = false;
    }
    run.result = Some(if run.crash.is_some() {
        RunResult::Crashed
    } else {
        run.result_note
            .get_or_insert("The agent ended before it did, so nobody saw how it ended".into());
        RunResult::Unknown
    });
}

/// Run ids become file names.
pub fn check_run_id(id: &str) -> Result<()> {
    let ok = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    };
    let valid = id.len() <= 64
        && id
            .strip_prefix('r')
            .and_then(|rest| rest.split_once('-'))
            .is_some_and(|(agent, n)| ok(agent) && ok(n));
    ensure!(valid, "{id:?} is not a run id");
    Ok(())
}

/// Which runs to delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selector {
    Runs(Vec<String>),
    OlderThanDays(u64),
    All,
}

impl Selector {
    pub fn new(run_ids: Vec<String>, older_than_days: Option<u64>, all: bool) -> Result<Self> {
        match (run_ids.is_empty(), older_than_days, all) {
            (false, None, false) => {
                run_ids.iter().try_for_each(|id| check_run_id(id))?;
                Ok(Self::Runs(run_ids))
            }
            (true, Some(days), false) => Ok(Self::OlderThanDays(days)),
            (true, None, true) => Ok(Self::All),
            _ => bail!("Say which runs to delete: their ids, an age in days, or all of them"),
        }
    }

    /// Whether it covers the run `id`, or a file that is no run, of `when`.
    fn covers(&self, id: Option<&str>, when: u64, now: u64) -> bool {
        match self {
            Self::Runs(ids) => id.is_some_and(|id| ids.iter().any(|i| i == id)),
            Self::OlderThanDays(days) => older_than(when, *days, now),
            Self::All => true,
        }
    }
}

fn older_than(when: u64, days: u64, now: u64) -> bool {
    now.saturating_sub(when) >= days.saturating_mul(MS_PER_DAY)
}

/// A run that was not deleted, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Kept {
    pub run_id: String,
    pub reason: String,
}

/// What deleting history did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Forgotten {
    pub removed: Vec<String>,
    /// Bytes of the records, dumps, frames and output that went away.
    pub freed_bytes: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<Kept>,
}

/// 0 is no limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Limits {
    days: u64,
    bytes: u64,
}

/// A folder of records and the one with the files they refer to.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Store {
    runs: PathBuf,
    evidence: PathBuf,
    /// Folder that only administrators may change, in an elevated agent's.
    protected: Option<PathBuf>,
}

/// A file with the size and date that limits look at.
struct Item {
    path: PathBuf,
    name: String,
    bytes: u64,
    when: u64,
}

impl Item {
    /// Deletes it. One that is already gone is fine.
    fn remove(&self) -> Result<()> {
        match std::fs::remove_file(&self.path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("Could not delete {}", self.path.display()))
            }
            _ => Ok(()),
        }
    }
}

/// The plain files of `dir`. A missing folder has none.
fn files_in(dir: &Path) -> Result<Vec<Item>> {
    let failed = || format!("Could not read {}", dir.display());
    match std::fs::symlink_metadata(dir) {
        Ok(meta) => ensure!(
            meta.is_dir() && !is_reparse_point(&meta),
            "{} is not a folder of its own",
            dir.display()
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(failed),
    }
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(failed)? {
        let entry = entry.with_context(failed)?;
        // It may have just been deleted by another vink.
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() || is_reparse_point(&meta) {
            continue;
        }
        let modified = meta.modified().ok();
        let when = modified.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
        out.push(Item {
            path: entry.path(),
            name: entry.file_name().to_string_lossy().into_owned(),
            bytes: meta.len(),
            when: when.map_or(0, |d| d.as_millis() as u64),
        });
    }
    Ok(out)
}

/// What a store holds: the runs with the file of each one, and the files
/// that are not a record, with the reason.
#[derive(Default)]
struct Records {
    runs: Vec<(Record, Item)>,
    unreadable: Vec<(Item, String)>,
}

impl Store {
    fn standard() -> Result<Self> {
        let instances = crate::instances::stores_root()?;
        Ok(Self {
            runs: instances.with_file_name("history"),
            evidence: instances.with_file_name("dumps"),
            protected: None,
        })
    }

    /// In Program Files, where only administrators can create folders.
    fn elevated() -> Result<Self> {
        use windows::Win32::UI::Shell::FOLDERID_ProgramFilesX64;
        let sid = crate::transport::current_user_sid_string()?;
        let root = system_folder(&FOLDERID_ProgramFilesX64)?
            .join(r"vink\history")
            .join(sid);
        Ok(Self {
            runs: root.join("runs"),
            evidence: root.join("dumps"),
            protected: Some(root),
        })
    }

    fn create(&self) -> Result<()> {
        if let Some(root) = &self.protected {
            let sid = crate::transport::current_user_sid_string()?;
            create_protected(root, &format!("O:BA{}", protected_dacl(&sid)))?;
        }
        for dir in [&self.runs, &self.evidence] {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("Could not create {}", dir.display()))?;
            files_in(dir)?;
        }
        Ok(())
    }

    fn write(&self, record: &Record) -> Result<()> {
        check_run_id(&record.run.run_id)?;
        let path = self
            .runs
            .join(format!("{}.{RECORD_EXTENSION}", record.run.run_id));
        write_patiently(&path, &serde_json::to_string_pretty(record)?)
    }

    fn read(&self, item: &Item) -> Result<Record> {
        ensure!(item.bytes <= MAX_RECORD_BYTES, "It is too large");
        let record: Record = serde_json::from_slice(&std::fs::read(&item.path)?)?;
        ensure!(record.format <= FORMAT, "A newer vink wrote it");
        check_run_id(&record.run.run_id)?;
        ensure!(
            item.name == format!("{}.{RECORD_EXTENSION}", record.run.run_id),
            "It is the record of another run"
        );
        Ok(record)
    }

    fn records(&self) -> Result<Records> {
        let mut out = Records::default();
        for item in files_in(&self.runs)? {
            if !item.name.ends_with(&format!(".{RECORD_EXTENSION}")) {
                continue;
            }
            match self.read(&item) {
                Ok(record) => out.runs.push((record, item)),
                // Deleted since it was listed.
                Err(_) if !item.path.exists() => {}
                Err(e) => out.unreadable.push((item, format!("{e:#}"))),
            }
        }
        Ok(out)
    }

    /// Deletes what `what` covers, except runs that have not ended.
    fn forget(&self, what: &Selector, now: u64, still_runs: StillRuns) -> Result<Forgotten> {
        let files = files_in(&self.evidence)?;
        let records = self.records()?;
        let mut out = Forgotten::default();
        for (record, item) in records.runs {
            let run_id = record.run.run_id.clone();
            if !what.covers(Some(&run_id), record.when(), now) {
                continue;
            }
            let deleted = if record.view(still_runs).result.is_none() {
                Err(anyhow::anyhow!("It has not ended"))
            } else {
                remove_run(&run_id, &item, &files)
            };
            match deleted {
                Ok(bytes) => {
                    out.removed.push(run_id);
                    out.freed_bytes += bytes;
                }
                Err(e) => out.kept.push(Kept {
                    run_id,
                    reason: format!("{e:#}"),
                }),
            }
        }
        for (item, _) in records.unreadable {
            if what.covers(None, item.when, now) {
                item.remove()?;
                out.freed_bytes += item.bytes;
            }
        }
        Ok(out)
    }

    /// Deletes what is over the limits, the oldest first. Runs without a
    /// result stay: an agent may still be looking after them.
    fn prune(&self, limits: Limits, now: u64) -> Result<()> {
        if limits.days == 0 && limits.bytes == 0 {
            return Ok(());
        }
        enum What {
            Run(String, Item),
            File(Item),
        }
        let files = files_in(&self.evidence)?;
        let records = self.records()?;
        let mut open_bytes = 0;
        let mut owned = HashSet::new();
        let mut ended: Vec<(u64, u64, What)> = Vec::new();
        for (record, item) in records.runs {
            let run_id = record.run.run_id.clone();
            let mut bytes = item.bytes;
            for file in evidence_of(&files, &run_id) {
                bytes += file.bytes;
                owned.insert(file.name.clone());
            }
            if record.run.result.is_none() {
                open_bytes += bytes;
            } else {
                ended.push((record.when(), bytes, What::Run(run_id, item)));
            }
        }
        // What belongs to no run is from an older vink, or was written with
        // the history turned off.
        let loose = files_in(&self.evidence)?
            .into_iter()
            .filter(|f| !owned.contains(&f.name))
            .chain(records.unreadable.into_iter().map(|(item, _)| item));
        ended.extend(loose.map(|f| (f.when, f.bytes, What::File(f))));
        ended.sort_by_key(|(when, ..)| std::cmp::Reverse(*when));
        let mut total = open_bytes;
        for (i, (when, bytes, what)) in ended.iter().enumerate() {
            total += bytes;
            // The last one stays, or a large dump would delete itself.
            let over = limits.bytes > 0 && total > limits.bytes && i > 0;
            let old = limits.days > 0 && older_than(*when, limits.days, now);
            if over || old {
                match what {
                    What::Run(run_id, item) => remove_run(run_id, item, &files).map(|_| ())?,
                    What::File(item) => item.remove()?,
                }
            }
        }
        Ok(())
    }

    /// Removes what an agent that was killed while writing left half done.
    fn tidy(&self, now: u64) {
        for item in files_in(&self.runs).unwrap_or_default() {
            if item.name.ends_with(".tmp") && now.saturating_sub(item.when) > 60_000 {
                let _ = item.remove();
            }
        }
    }

    /// What a client without administrator rights leaves here.
    fn out_of_reach(&self, what: &Selector, now: u64) -> Result<Forgotten> {
        let mut out = Forgotten::default();
        for (record, _) in self.records()?.runs {
            if what.covers(Some(&record.run.run_id), record.when(), now) {
                out.kept.push(Kept {
                    run_id: record.run.run_id,
                    reason: "Only the elevated agent can delete it. Start it with `vink up` and try again".into(),
                });
            }
        }
        Ok(out)
    }
}

/// The files kept of a run. Their names start with its id, so nothing
/// depends on the paths written in its record.
fn evidence_of<'a>(files: &'a [Item], run_id: &str) -> impl Iterator<Item = &'a Item> {
    let prefix = format!("{run_id}-");
    files.iter().filter(move |f| f.name.starts_with(&prefix))
}

/// Deletes a run and what was kept of it, and returns its size. The record
/// goes last, so an interrupted deletion can be repeated.
fn remove_run(run_id: &str, record: &Item, files: &[Item]) -> Result<u64> {
    let mut bytes = 0;
    for item in evidence_of(files, run_id).chain([record]) {
        item.remove()?;
        bytes += item.bytes;
    }
    Ok(bytes)
}

fn write_patiently(path: &Path, text: &str) -> Result<()> {
    let mut tries = 1;
    loop {
        match crate::swap::write_whole(path, text) {
            Err(_) if tries < WRITE_TRIES => {
                tries += 1;
                std::thread::sleep(RETRY);
            }
            done => return done,
        }
    }
}

/// A folder of Windows, asked to Windows: the user can set variables.
pub(crate) fn system_folder(id: &windows::core::GUID) -> Result<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    // SAFETY: the text is copied before it is freed.
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)
            .context("Windows did not say where its folder is")?;
        let text = path.to_string();
        CoTaskMemFree(Some(path.as_ptr().cast()));
        Ok(PathBuf::from(text?))
    }
}

/// Administrators and the system change it, the user reads it, and nobody
/// else does: command lines may say more than other accounts should know.
/// The owner gets no more than the user, because an owner may otherwise
/// change who has access.
fn protected_dacl(user_sid: &str) -> String {
    format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FRFX;;;{user_sid})(A;OICI;FRFX;;;OW)")
}

/// Creates `dir` with the access in `sddl` from its first moment.
fn create_protected(dir: &Path, sddl: &str) -> Result<()> {
    use windows::Win32::Foundation::ERROR_ALREADY_EXISTS;
    use windows::Win32::Storage::FileSystem::CreateDirectoryW;
    use windows::core::HSTRING;
    let parent = dir.parent().context("It has no parent folder")?;
    std::fs::create_dir_all(parent)
        .with_context(|| format!("Could not create {}", parent.display()))?;
    let security = crate::transport::SecurityDescriptor::from_sddl(sddl)?;
    let created = unsafe { CreateDirectoryW(&HSTRING::from(dir), Some(&security.attributes())) };
    match created {
        Err(e) if e.code() != ERROR_ALREADY_EXISTS.to_hresult() => {
            Err(e).with_context(|| format!("Could not create {}", dir.display()))
        }
        _ => files_in(dir).map(|_| ()),
    }
}

// ---------------------------------------------------------------------------
// The agent's side
// ---------------------------------------------------------------------------

/// Reads a run's output when it is time to write it.
pub type Captured = Box<dyn FnOnce() -> RunOutput + Send>;

enum Job {
    Write(Box<Record>, Option<Captured>),
    Prune,
    /// Hears of every record written until the ones before it are.
    Flush(Sender<()>),
}

struct Active {
    store: Store,
    agent: Agent,
    keep: Vec<Keep>,
    /// Records are kept (`VINK_HISTORY`).
    recording: bool,
    writer: Mutex<Sender<Job>>,
}

impl Active {
    fn send(&self, job: Job) {
        let writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let _ = writer.send(job);
    }
}

/// This agent's history, or why it has none. Unset outside an agent.
static ACTIVE: OnceLock<std::result::Result<Active, String>> = OnceLock::new();

fn active() -> Option<&'static Active> {
    ACTIVE.get()?.as_ref().ok()
}

/// How an agent keeps its history.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Settings {
    recording: bool,
    limits: Limits,
    keep: Vec<Keep>,
}

impl Settings {
    /// Reads them with `var`. What is not valid is said and left at its
    /// default: an agent has to start anyway.
    fn read(var: impl Fn(&str) -> Option<String>) -> Self {
        let number = |name: &str, default: u64| {
            let text = var(name).unwrap_or_default();
            match text.trim() {
                "" => default,
                text => text.parse().unwrap_or_else(|_| {
                    eprintln!("[vink-agent] {name}={text} is not a number: using {default}");
                    default
                }),
            }
        };
        let keep = var(KEEP_ENV).map(|text| parse_keep(&text));
        Self {
            recording: !var(OFF_ENV).is_some_and(|v| v.trim().eq_ignore_ascii_case("off")),
            limits: Limits {
                days: number(DAYS_ENV, DEFAULT_DAYS),
                bytes: number(MB_ENV, DEFAULT_MB).saturating_mul(1 << 20),
            },
            keep: keep.unwrap_or(Ok(DEFAULT_KEEP.into())).unwrap_or_else(|e| {
                eprintln!("[vink-agent] {KEEP_ENV}: {e:#}. Using the default");
                DEFAULT_KEEP.into()
            }),
        }
    }
}

/// `dump,frame,output`, or `none`.
fn parse_keep(text: &str) -> Result<Vec<Keep>> {
    text.split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty() && *name != "none")
        .map(|name| {
            serde_json::from_value(name.into())
                .with_context(|| format!("{name:?} is not dump, frame, output or none"))
        })
        .collect()
}

/// Starts keeping the runs of this agent, and takes care of the ones an
/// earlier agent left open. A history that cannot be kept is no reason not
/// to serve: every run says so instead.
pub fn start(port: u16) {
    let store = if crate::setup::is_current_process_elevated() {
        Store::elevated()
    } else {
        Store::standard()
    };
    start_in(store, port, Settings::read(|name| std::env::var(name).ok()));
}

fn start_in(store: Result<Store>, port: u16, settings: Settings) {
    let opened = store.and_then(|store| {
        store.create()?;
        store.tidy(now_ms());
        Ok(store)
    });
    let started = opened.map(|store| {
        let (tx, rx) = channel();
        let pid = std::process::id();
        let writer = store.clone();
        std::thread::spawn(move || {
            write_records(&writer, &rx, || {
                if let Err(e) = writer.prune(settings.limits, now_ms()) {
                    eprintln!("[vink-agent] Could not tidy the history of runs: {e:#}");
                }
            });
        });
        Active {
            store,
            agent: Agent {
                pid,
                started: crate::runs::process_start(pid).unwrap_or(0),
                port,
            },
            keep: settings.keep,
            recording: settings.recording,
            writer: Mutex::new(tx),
        }
    });
    let started = started.map_err(|e| {
        eprintln!("[vink-agent] The history of runs cannot be kept: {e:#}");
        format!("{e:#}")
    });
    if ACTIVE.set(started).is_err() {
        return;
    }
    if let Some(active) = active() {
        if let Err(e) = recover(active) {
            eprintln!("[vink-agent] Could not read the history of runs: {e:#}");
        }
        active.send(Job::Prune);
    }
    std::thread::spawn(|| {
        loop {
            std::thread::sleep(WATCH_EVERY);
            crate::runs::settle_ended();
        }
    });
}

/// Looks at the runs without a result. One whose processes still run goes on
/// as a run of this agent, with the same id. One that is gone ended nobody
/// knows how, unless its crash was already written down.
fn recover(active: &Active) -> Result<()> {
    let still_runs = &crate::runs::still_runs;
    let records = active.store.records()?;
    for (item, why) in records.unreadable {
        eprintln!(
            "[vink-agent] {} is not the record of a run: {why}",
            item.path.display()
        );
    }
    for (mut record, _) in records.runs {
        if record.run.result.is_some() || still_runs(record.agent.pid, record.agent.started) {
            continue;
        }
        if record.survives(still_runs) {
            // Each port's agent takes back its own.
            if record.agent.port == active.agent.port {
                crate::runs::take_back(&record.run, &record.alive, record.keep);
            }
            continue;
        }
        lose(&mut record.run);
        active.send(Job::Write(Box::new(record), None));
    }
    Ok(())
}

/// What was handed over and is not written yet. Of each run only its newest
/// record counts, so a slow disk does not write what nobody will read.
#[derive(Default)]
struct Waiting {
    records: VecDeque<(Box<Record>, Option<Captured>)>,
    /// Who waits for the first records of the line, and for how many.
    flushes: Vec<(usize, Sender<()>)>,
    /// The history may have grown over its limits.
    prune: bool,
}

impl Waiting {
    fn add(&mut self, job: Job) {
        match job {
            Job::Prune => self.prune = true,
            Job::Flush(done) => self.flushes.push((self.records.len(), done)),
            Job::Write(record, captured) => {
                self.prune |= record.run.result.is_some();
                let same = |r: &Record| r.run.run_id == record.run.run_id;
                match self.records.iter_mut().find(|(r, _)| same(r)) {
                    Some(old) => *old = (record, captured.or_else(|| old.1.take())),
                    None => self.records.push_back((record, captured)),
                }
            }
        }
    }

    /// One record less to wait for. Letting go of a sender says it is done.
    fn written(&mut self) {
        for (left, done) in &mut self.flushes {
            *left = left.saturating_sub(1);
            let _ = done.send(());
        }
    }
}

/// Writes records in the order the runs were handed over, away from the
/// threads that look after them. `prune` reads the whole history, so it runs
/// once for all the runs that ended, when nothing waits to be written: an
/// agent that is closing has only a moment for its last records.
fn write_records(store: &Store, jobs: &Receiver<Job>, mut prune: impl FnMut()) {
    let mut waiting = Waiting::default();
    while let Ok(job) = jobs.recv() {
        waiting.add(job);
        loop {
            jobs.try_iter().for_each(|job| waiting.add(job));
            waiting.flushes.retain(|(left, _)| *left > 0);
            let Some((record, captured)) = waiting.records.pop_front() else {
                break;
            };
            if let Err(e) = write_record(store, &record, captured) {
                let text = format!("Its history could not be written: {e:#}");
                eprintln!("[vink-agent] Run {}: {text}", record.run.run_id);
                crate::runs::warn(&record.run.run_id, text);
            }
            waiting.written();
        }
        if std::mem::take(&mut waiting.prune) {
            prune();
        }
    }
}

fn write_record(store: &Store, record: &Record, captured: Option<Captured>) -> Result<()> {
    let output = match (captured, &record.run.evidence) {
        (
            Some(captured),
            Some(Evidence {
                output: Some(path), ..
            }),
        ) => write_patiently(Path::new(path), &serde_json::to_string_pretty(&captured())?),
        _ => Ok(()),
    };
    store.write(record)?;
    output
}

/// Hands a run over to be written. Called with the registry locked, so the
/// records of a run are written in order.
pub fn save(
    mut run: RunInfo,
    alive: BTreeMap<u32, u64>,
    keep: Vec<Keep>,
    captured: Option<Captured>,
) {
    let Some(active) = active() else { return };
    if !active.recording {
        if run.result.is_some() {
            active.send(Job::Prune);
        }
        return;
    }
    // Every record goes through here: values never reach the disk.
    run.env.clear();
    for process in &mut run.processes {
        (process.memory_mb, process.cpu_ms) = (None, None);
    }
    let record = Record {
        format: FORMAT,
        agent: active.agent.clone(),
        alive,
        keep,
        run,
    };
    active.send(Job::Write(Box::new(record), captured));
}

/// Waits until everything handed over so far is written, or nothing has been
/// for `LAST_WRITES`.
pub fn flush() {
    if let Some(active) = active() {
        let (tx, rx) = channel();
        active.send(Job::Flush(tx));
        while rx.recv_timeout(LAST_WRITES).is_ok() {}
    }
}

/// Why the runs of this agent are not in the history, when they should be.
pub fn problem() -> Option<String> {
    let why = ACTIVE.get()?.as_ref().err()?;
    Some(format!("This run is not kept in the history: {why}"))
}

/// What to keep of a run that asks for `asked`.
pub fn keep(asked: Option<&Vec<Keep>>) -> Vec<Keep> {
    let active = active();
    let default = || active.map_or_else(|| DEFAULT_KEEP.into(), |a| a.keep.clone());
    let mut keep = asked.cloned().unwrap_or_else(default);
    // Without a record nothing would say where the output is.
    if !active.is_some_and(|a| a.recording) {
        keep.retain(|k| *k != Keep::Output);
    }
    keep
}

/// Where this agent writes dumps, frames and output.
pub fn evidence_dir() -> Result<PathBuf> {
    match ACTIVE.get() {
        Some(Ok(active)) => Ok(active.store.evidence.clone()),
        Some(Err(e)) => bail!("{e}"),
        None if cfg!(test) => {
            let dir = std::env::temp_dir().join("vink-test-dumps");
            std::fs::create_dir_all(&dir)?;
            Ok(dir)
        }
        None => bail!("Only an agent keeps evidence of runs"),
    }
}

/// Whether the history has something of a run whose id starts like this.
pub fn knows_prefix(prefix: &str) -> bool {
    active().is_some_and(|active| {
        [&active.store.runs, &active.store.evidence]
            .iter()
            .flat_map(|dir| files_in(dir).unwrap_or_default())
            .any(|f| f.name.starts_with(prefix))
    })
}

/// Deletes runs from this agent's history.
pub fn forget_here(what: &Selector) -> Result<Forgotten> {
    let Some(active) = active() else {
        return Ok(Forgotten::default());
    };
    flush();
    let out = active
        .store
        .forget(what, now_ms(), &crate::runs::still_runs)?;
    crate::runs::forget(&out.removed);
    Ok(out)
}

// ---------------------------------------------------------------------------
// The client's side
// ---------------------------------------------------------------------------

/// The histories of this user's agents. Tests never look at the real ones.
fn known_stores() -> Result<Vec<Store>> {
    if cfg!(test) {
        return Ok(Vec::new());
    }
    Ok(vec![Store::standard()?, Store::elevated()?])
}

/// What the histories hold, whether or not an agent runs.
#[derive(Debug, Default)]
pub struct Past {
    pub runs: Vec<RunInfo>,
    /// What could not be read, and why.
    pub unreadable: Vec<String>,
}

pub fn past() -> Result<Past> {
    Ok(past_in(&known_stores()?))
}

fn past_in(stores: &[Store]) -> Past {
    let mut past = Past::default();
    for store in stores {
        let records = match store.records() {
            Ok(records) => records,
            Err(e) => {
                past.unreadable.push(format!("{e:#}"));
                continue;
            }
        };
        let unreadable = records.unreadable.into_iter();
        past.unreadable
            .extend(unreadable.map(|(item, why)| format!("{}: {why}", item.path.display())));
        let runs = records.runs.into_iter();
        past.runs
            .extend(runs.map(|(record, _)| record.view(&crate::runs::still_runs)));
    }
    past
}

/// The states crashes left, by run id and start.
pub type FailedStates = BTreeMap<(String, u64), String>;

/// Adds what only the client can tell: which files are gone, and where the
/// state that a crash left was kept.
fn complete(run: &mut Value, failed_states: &FailedStates) {
    let files = [
        run["crash"]["minidump_path"].as_str(),
        run["crash"]["last_frame_path"].as_str(),
        run["evidence"]["output"].as_str(),
    ];
    let missing: Vec<String> = files
        .into_iter()
        .flatten()
        .filter(|path| !Path::new(path).exists())
        .map(str::to_string)
        .collect();
    let key = run["run_id"].as_str().zip(run["started_ms"].as_u64());
    let state = key.and_then(|(id, started)| failed_states.get(&(id.to_string(), started)));
    if let Some(state) = state {
        run["evidence"]["failed_state"] = state.clone().into();
    }
    if !missing.is_empty() {
        run["evidence"]["missing"] = missing.into();
    }
}

fn ask(port: u16, run_id: Option<&str>, label: Option<&str>) -> Result<Value> {
    let request = AgentRequest::Runs {
        run_id: run_id.map(str::to_string),
        label: label.map(str::to_string),
    };
    crate::client::send_request(port, &request)?.into_data()
}

/// One run: from the agent, or from the history when it does not know it.
pub fn show(port: u16, run_id: &str) -> Result<Value> {
    let mut run = match ask(port, Some(run_id), None) {
        Ok(run) => run,
        Err(e) => {
            let found = past()?.runs.into_iter().find(|r| r.run_id == run_id);
            let found =
                found.ok_or_else(|| e.context(format!("Run {run_id} is not in the history")))?;
            serde_json::to_value(found)?
        }
    };
    complete(&mut run, &crate::state::failed_states());
    Ok(run)
}

/// Which runs a list is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Whose {
    Everyone,
    Label(String),
    /// Every copy of this profile.
    Profile(String),
}

impl Whose {
    pub fn labelled(label: Option<String>) -> Self {
        label.map_or(Self::Everyone, Self::Label)
    }

    pub fn has(&self, label: Option<&str>) -> bool {
        match self {
            Self::Everyone => true,
            Self::Label(wanted) => label == Some(wanted),
            Self::Profile(name) => label.is_some_and(|l| crate::ops::is_label_of(name, l)),
        }
    }
}

/// The runs of the history and the ones the agent has, the newest `limit`.
pub fn list(port: u16, whose: &Whose, limit: usize) -> Result<Value> {
    let (live, note) = match ask(port, None, None) {
        Ok(data) => (data["runs"].as_array().cloned().unwrap_or_default(), None),
        Err(e) if crate::instances::no_agent(&e) => {
            (Vec::new(), Some("No agent is running".to_string()))
        }
        Err(e) => (Vec::new(), Some(format!("The agent did not answer: {e:#}"))),
    };
    let past = past()?;
    let mut out = merge(live, past.runs, whose, limit)?;
    let failed_states = crate::state::failed_states();
    for run in out["runs"].as_array_mut().into_iter().flatten() {
        complete(run, &failed_states);
    }
    if let Some(note) = note {
        out["note"] = note.into();
    }
    if !past.unreadable.is_empty() {
        out["unreadable"] = past.unreadable.into();
    }
    Ok(out)
}

/// The runs of both, newest last. What the agent says of a run wins: it has
/// its processes.
fn merge(mut runs: Vec<Value>, past: Vec<RunInfo>, whose: &Whose, limit: usize) -> Result<Value> {
    runs.retain(|r| whose.has(r["label"].as_str()));
    for run in past {
        if whose.has(run.label.as_deref())
            && !runs.iter().any(|r| r["run_id"] == run.run_id.as_str())
        {
            runs.push(serde_json::to_value(run)?);
        }
    }
    runs.sort_by_key(|r| r["started_ms"].as_u64());
    let older = runs.len().saturating_sub(limit);
    let mut out = json!({ "runs": runs.split_off(older) });
    if older > 0 {
        out["older"] = older.into();
    }
    Ok(out)
}

/// Deletes runs from the histories. The agent deletes its own, which is the
/// only way to reach an elevated one's.
pub fn forget(port: u16, what: &Selector) -> Result<Forgotten> {
    let mut out = Forgotten::default();
    if crate::client::has_feature(port, FEATURE) {
        let request = AgentRequest::RunsForget {
            run_ids: match what {
                Selector::Runs(ids) => ids.clone(),
                _ => Vec::new(),
            },
            older_than_days: match what {
                Selector::OlderThanDays(days) => Some(*days),
                _ => None,
            },
            all: *what == Selector::All,
        };
        let data = crate::client::send_request(port, &request)?.into_data()?;
        out = serde_json::from_value(data)?;
    }
    let elevated = crate::setup::is_current_process_elevated();
    for store in known_stores()? {
        let more = if store.protected.is_some() && !elevated {
            store.out_of_reach(what, now_ms())?
        } else {
            store.forget(what, now_ms(), &crate::runs::still_runs)?
        };
        out.removed.extend(more.removed);
        out.freed_bytes += more.freed_bytes;
        for kept in more.kept {
            if !out.kept.iter().any(|k| k.run_id == kept.run_id) {
                out.kept.push(kept);
            }
        }
    }
    if let Selector::Runs(ids) = what {
        let known = |id: &String| {
            out.removed.contains(id) || out.kept.iter().any(|kept| kept.run_id == *id)
        };
        for id in ids.iter().filter(|id| !known(id)).collect::<Vec<_>>() {
            out.kept.push(Kept {
                run_id: id.clone(),
                reason: "It is not in the history".into(),
            });
        }
    }
    Ok(out)
}

/// The table `vink runs --history` shows to a person.
pub fn render_list_text(list: &Value) -> Option<String> {
    let runs = list["runs"].as_array()?;
    let mut out = String::new();
    if runs.is_empty() {
        out.push_str("No runs.\n");
    } else {
        let headers = ["RUN", "NAME", "STARTED", "RESULT", "STATE", "DETAIL"];
        out.push_str(&crate::state::table(
            headers,
            runs.iter().map(text_row).collect(),
        ));
    }
    if let Some(older) = list["older"].as_u64() {
        out.push_str(&format!("{older} older not shown (--limit).\n"));
    }
    if let Some(note) = list["note"].as_str() {
        out.push_str(&format!("{note}.\n"));
    }
    for line in list["unreadable"].as_array().into_iter().flatten() {
        out.push_str(&format!("Not readable: {}\n", line.as_str().unwrap_or("")));
    }
    Some(out)
}

fn text_row(run: &Value) -> [String; 6] {
    let text = |v: &Value| v.as_str().map(str::to_string);
    let or_dash = |v: Option<String>| v.unwrap_or_else(|| "-".into());
    let exe = run["exe"].as_str().map(Path::new).and_then(Path::file_name);
    let state = &run["origin"]["initial_state"];
    let exit = run["exit_code"].as_u64();
    [
        or_dash(text(&run["run_id"])),
        or_dash(text(&run["label"]).or_else(|| Some(exe?.to_string_lossy().into_owned()))),
        or_dash(
            run["started_ms"]
                .as_u64()
                .map(crate::instances::format_timestamp_utc),
        ),
        if run["running"] == true {
            "running".into()
        } else {
            or_dash(text(&run["result"]))
        },
        or_dash(text(&state["name"]).or_else(|| text(&state["kind"]))),
        or_dash(
            text(&run["crash"]["summary"])
                .or_else(|| text(&run["result_note"]))
                .or_else(|| exit.map(|code| format!("exit code {code}"))),
        ),
    ]
}

pub fn render_forgotten_text(report: &Forgotten) -> String {
    let n = report.removed.len();
    let mut out = format!(
        "Deleted {n} {} from the history ({}).\n",
        if n == 1 { "run" } else { "runs" },
        crate::instances::format_bytes(report.freed_bytes)
    );
    for kept in &report.kept {
        out.push_str(&format!("Not deleted {}: {}.\n", kept.run_id, kept.reason));
    }
    out
}

#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;
