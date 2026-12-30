use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::process::exec_command;
use crate::protocol::{DEFAULT_PORT, ExecShell};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub app: AppSection,
    #[serde(default)]
    pub session: SessionSection,
    #[serde(default)]
    pub capture: CaptureSection,
    #[serde(default)]
    pub logs: LogsSection,
    #[serde(default, skip_serializing_if = "InstancesSection::is_empty")]
    pub instances: InstancesSection,
    #[serde(default, skip_serializing_if = "StateSection::is_empty")]
    pub state: StateSection,
    #[serde(default, skip_serializing_if = "GenerationsSection::is_empty")]
    pub generations: GenerationsSection,
    #[serde(default, skip_serializing_if = "HistorySection::is_empty")]
    pub history: HistorySection,
    #[serde(default, skip_serializing_if = "ShadowSection::is_empty")]
    pub shadow: ShadowSection,
    /// What `vink bench` checks (`[limits]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<crate::limits::Limits>,
    #[serde(default)]
    pub deploy: Vec<DeployEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppSection {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub launch_exe: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub target_process: Option<String>,
    /// End what is left of the run, such as a helper or a crash reporter,
    /// when `target_process` ends.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ends_with_target: bool,
    /// With `ends_with_target`: how long the rest may go on after it
    /// (default 5000). An app that starts itself again has this long.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linger_ms: Option<u64>,
    #[serde(default = "default_wait_timeout_ms")]
    pub wait_timeout_ms: u64,
    #[serde(default)]
    pub hide_rdp: bool,
    /// Inject `vink_shim.dll` with XInput virtual gamepad hooks at launch.
    #[serde(default)]
    pub gamepad: bool,
    /// `"shim"` gives the app a keyboard and mouse of its own, so it can be
    /// driven without the focus and at the same time as others.
    #[serde(
        default,
        skip_serializing_if = "crate::protocol::InputSource::is_session"
    )]
    pub input: crate::protocol::InputSource,
    /// Connect the game to the Steam client on the user's desktop.
    #[serde(default)]
    pub steam: bool,
    #[serde(default)]
    pub run_as_invoker: bool,
    /// The app needs administrator rights, so only the elevated agent can
    /// launch it. `vink run` and `vink doctor` check that it is set up.
    #[serde(default)]
    pub elevated: bool,
    #[serde(default)]
    pub stop_processes: Vec<String>,
    /// How long vink waits for a stopped copy to end, after the agent
    /// stopped it, before giving up without changing its files (default 10000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_timeout_ms: Option<u64>,
    /// Run the app under vink's in-agent mini-debugger for crash forensics
    /// (minidump, `<module>+0x<offset>`). Off by default: a debugger changes
    /// how some apps behave. On x64, an exception that escapes a window
    /// procedure is ignored without a debugger but fatal with one
    /// (0xC000041D), which killed FL 2027 under sider.dll.
    #[serde(default)]
    pub crash_monitor: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionSection {
    #[serde(default = "default_width")]
    pub width: i32,
    #[serde(default = "default_height")]
    pub height: i32,
    #[serde(default = "default_true")]
    pub background: bool,
    #[serde(default)]
    pub audio: bool,
    #[serde(default)]
    pub clipboard: bool,
    /// Let Windows start the user's startup programs in the session.
    #[serde(default)]
    pub startup_apps: bool,
    #[serde(default)]
    pub port: Option<u16>,
    /// How long opening the session waits while Windows has the account
    /// locked. 0 fails at once.
    #[serde(default)]
    pub wait_unlock_ms: u64,
    /// How often the host connects again by itself after losing the session.
    #[serde(default = "default_reconnect_attempts")]
    pub reconnect_attempts: u32,
}

pub fn default_reconnect_attempts() -> u32 {
    5
}

impl AppSection {
    fn check(&self) -> Result<()> {
        anyhow::ensure!(
            !self.ends_with_target || self.target_process.is_some(),
            "[app] ends_with_target needs target_process: the process whose end ends the run"
        );
        anyhow::ensure!(
            self.ends_with_target || self.linger_ms.is_none(),
            "[app] linger_ms does nothing without ends_with_target = true"
        );
        Ok(())
    }

    /// How long after its target process the rest of a run may go on, if vink
    /// ends it.
    pub fn linger(&self) -> Option<u64> {
        self.ends_with_target
            .then(|| self.linger_ms.unwrap_or(DEFAULT_LINGER_MS))
    }
}

impl Default for SessionSection {
    fn default() -> Self {
        Self {
            width: default_width(),
            height: default_height(),
            background: true,
            audio: false,
            clipboard: false,
            startup_apps: false,
            port: None,
            wait_unlock_ms: 0,
            reconnect_attempts: default_reconnect_attempts(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureSection {
    #[serde(default = "default_true")]
    pub client_area: bool,
    #[serde(default)]
    pub max_width: Option<u32>,
}

impl Default for CaptureSection {
    fn default() -> Self {
        Self {
            client_area: true,
            max_width: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogsSection {
    #[serde(default)]
    pub files: Vec<String>,
}

/// Default VRAM headroom (MB) kept free when checking whether another copy fits.
pub const DEFAULT_VRAM_MARGIN_MB: u64 = 512;
/// Default window (ms) for detecting that a second copy handed over to a
/// running copy and exited with code 0 without showing a window.
pub const DEFAULT_HANDOVER_MS: u64 = 5_000;
/// Default time (ms) what an app left running has after it ended
/// (`[app] linger_ms`).
pub const DEFAULT_LINGER_MS: u64 = 5_000;

/// What `vink run` does when another copy of the profile would not fit in free VRAM.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum VramPolicy {
    /// Launch anyway, with a warning naming free and needed VRAM.
    #[default]
    Warn,
    /// Refuse to launch before starting the copy.
    Refuse,
    /// Skip the GPU memory check.
    Off,
}

impl VramPolicy {
    fn is_default(&self) -> bool {
        matches!(self, Self::Warn)
    }
}

/// How to run several copies of the app at once (`vink run --instance`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstancesSection {
    /// Named objects the app uses to find its other copies. Each instance
    /// gets its own; `*` matches any text.
    #[serde(default)]
    pub objects: Vec<String>,
    /// Folders each instance has its own version of. Full paths, or starting
    /// with `{app_dir}`, `{documents}`, `{appdata}`, `{localappdata}`,
    /// `{locallow}`, `{saved_games}` or `{user}`.
    #[serde(default)]
    pub folders: Vec<String>,
    /// Extra arguments added after `[app].args` when launched as a named
    /// instance. Accepts `{instance}`, `{instance_dir}`, `{app_dir}` and the
    /// folder variables above.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Extra environment variables set when launched as a named instance.
    /// Accepts the same `{variable}` templates as `args`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Most copies of this profile allowed to run at once. Unset means no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<usize>,
    /// What to do when free VRAM looks too small for another copy (`warn`, `refuse`, `off`).
    #[serde(default, skip_serializing_if = "VramPolicy::is_default")]
    pub vram: VramPolicy,
    /// Dedicated VRAM (MB) one copy needs. Unset: largest use among running copies of this profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vram_mb: Option<u64>,
    /// Extra free VRAM headroom (MB) required alongside `vram_mb` (default 512).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vram_margin_mb: Option<u64>,
    /// Window (ms) for detecting that another copy handed over to a running copy
    /// and exited with code 0 without a window (default 5000; 0 disables).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handover_ms: Option<u64>,
}

/// What part of an instance is its state (`vink state`, `vink run --state`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateSection {
    /// Folders or files of the instance that hold its state: saves,
    /// settings, caches. Each must be inside `[instances] folders` or
    /// `{instance_dir}`. Empty: all of the instance's own files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// How many states left by crashes to keep per app (default 5; 0 keeps none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_failures: Option<usize>,
}

/// What the history keeps of the app's runs (`vink runs --history`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistorySection {
    /// Files to keep besides the record of each run: `dump`, `frame`,
    /// `output`. Empty keeps none. Unset: what the agent keeps by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<Vec<crate::history::Keep>>,
}

/// When two copies of the app count as the same (`vink shadow`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShadowSection {
    /// Regions of the window that may differ, such as clocks, counters and
    /// animations: `x,y,width,height` in its client area.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignore: Vec<String>,
    /// Largest difference per color channel (0-255) that still counts as the
    /// same (default 8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold: Option<u8>,
    /// Largest share of changed pixels (0-1) in the same picture (default
    /// 0.01).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ratio: Option<f64>,
    /// How long to wait until both copies are ready for a step, and the same
    /// after it (default 15000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// How long both must stay the same before the next step (default 500).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settle_ms: Option<u64>,
    /// The titles of the windows may differ.
    #[serde(default)]
    pub any_title: bool,
}

impl ShadowSection {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl HistorySection {
    pub fn is_empty(&self) -> bool {
        self.keep.is_none()
    }
}

impl StateSection {
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.keep_failures.is_none()
    }
}

impl InstancesSection {
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
            && self.folders.is_empty()
            && self.args.is_empty()
            && self.env.is_empty()
            && self.max.is_none()
            && self.vram.is_default()
            && self.vram_mb.is_none()
            && self.vram_margin_mb.is_none()
            && self.handover_ms.is_none()
    }

    pub fn effective_vram_margin_mb(&self) -> u64 {
        self.vram_margin_mb.unwrap_or(DEFAULT_VRAM_MARGIN_MB)
    }
}

/// What a generation of the app records besides its files (`vink generation`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GenerationsSection {
    /// Original files or folders the build needs as they are now, besides
    /// the app's executable. Full paths, or starting with `{app_dir}` or
    /// another folder variable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub base: Vec<String>,
    /// Git folder the build comes from: its commit is noted down.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Space that this app's generations may take, in MiB. One that does not
    /// fit is not created. Unset or 0: no limit but `VINK_GENERATIONS_MB`,
    /// which is for all apps together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_mb: Option<u64>,
}

impl GenerationsSection {
    pub fn is_empty(&self) -> bool {
        self.base.is_empty() && self.source.is_none() && self.max_mb.is_none()
    }
}

/// One `[[deploy]]` step: copy `from` -> `to`, `run` a shell command on the
/// host (e.g. a build or install script), or `remove` an original from what
/// an instance sees. Steps run in order.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeployEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// Shell command to run on the host instead of copying files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// File the instance must not see, or folder whose files it must not
    /// see. The original stays, so it has to be in `[instances] folders`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remove: Option<String>,
    /// Shell for `run`: auto (pwsh, falling back to powershell), pwsh, powershell, or cmd.
    #[serde(default)]
    pub shell: ExecShell,
    /// Working directory for `run` (defaults to the current directory).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Timeout for `run`, in milliseconds.
    #[serde(default = "default_deploy_timeout_ms")]
    pub timeout_ms: u64,
}

fn default_deploy_timeout_ms() -> u64 {
    600_000
}

/// Result of a `run` deploy step. Output is trimmed to its last lines.
#[derive(Debug, Clone, Serialize)]
pub struct DeployCommandReport {
    pub run: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// False when skipped by `--dry-run`.
    pub executed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell_used: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub stdout_tail: String,
    pub stderr_tail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProfileSummary {
    pub name: String,
    pub description: Option<String>,
    pub path: String,
    pub launch_exe: String,
    pub target_process: Option<String>,
}

/// Resolved launch command for a profile (with `[instances]` `args` and `env`
/// expanded when running as a named instance).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ResolvedLaunch {
    pub exe: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Per-instance folder (`{instance_dir}`), set when templates reference it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_dir: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeployReport {
    pub dry_run: bool,
    pub commands: Vec<DeployCommandReport>,
    pub copied: Vec<String>,
    pub skipped: Vec<String>,
    /// Originals the instance no longer sees (`remove` steps).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
    pub bytes_copied: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Resolved launch command, included on `--dry-run`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<ResolvedLaunch>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LogFileTail {
    pub path: String,
    pub exists: bool,
    pub size_bytes: u64,
    /// Lines in the whole file; null when only its end was read.
    pub total_lines: Option<usize>,
    pub lines: Vec<String>,
}

/// Bytes read from the end of a log file at most, to find its last lines.
const LOG_TAIL_MAX_BYTES: u64 = 4 * 1024 * 1024;
const LOG_CHUNK: u64 = 64 * 1024;

fn lines_of(bytes: &[u8], drop_partial_first: bool) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    if drop_partial_first && !lines.is_empty() {
        lines.remove(0);
    }
    lines
}

/// The last `n` lines of `path`, reading backwards from its end and at most
/// `max_bytes`, and the number of lines in the file when all of it was read.
pub fn log_tail(
    path: &Path,
    n: usize,
    max_bytes: u64,
) -> std::io::Result<(Vec<String>, Option<usize>)> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let mut start = len;
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let trailing = usize::from(buf.last() == Some(&b'\n'));
        let newlines = buf.iter().filter(|&&b| b == b'\n').count();
        if newlines >= n + trailing || start == 0 || len - start >= max_bytes {
            break;
        }
        let step = LOG_CHUNK.min(start).min(max_bytes - (len - start));
        start -= step;
        f.seek(SeekFrom::Start(start))?;
        let mut chunk = vec![0u8; step as usize];
        f.read_exact(&mut chunk)?;
        chunk.extend_from_slice(&buf);
        buf = chunk;
    }
    let whole = start == 0;
    let lines = lines_of(&buf, !whole);
    let total = (whole && n > 0).then_some(lines.len());
    let keep = lines.len().saturating_sub(n);
    Ok((lines[keep..].to_vec(), total))
}

/// Lines appended to `path` after byte `offset` (all of it when the file
/// shrank, i.e. was rotated), at most the last `max_lines` and reading at most
/// the last `max_bytes`; also the file's new length.
pub fn lines_since(
    path: &Path,
    offset: u64,
    max_lines: usize,
    max_bytes: u64,
) -> std::io::Result<(Vec<String>, u64)> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let mut from = if len < offset { 0 } else { offset };
    let skipped = len - from > max_bytes;
    if skipped {
        from = len - max_bytes;
    }
    f.seek(SeekFrom::Start(from))?;
    let mut buf = Vec::with_capacity((len - from) as usize);
    f.take(len - from).read_to_end(&mut buf)?;
    let lines = lines_of(&buf, skipped);
    let keep = lines.len().saturating_sub(max_lines);
    Ok((lines[keep..].to_vec(), len))
}

/// Bytes kept from just before a mark, to tell an appended file from one
/// that was rewritten since.
const MARK_TAIL: u64 = 64;

/// A position in a log file and the bytes just before it.
#[derive(Debug, Clone, Default)]
struct Pos {
    offset: u64,
    tail: Vec<u8>,
}

impl Pos {
    /// The end of the open file.
    fn end_of(f: &mut File) -> Option<Self> {
        let len = f.metadata().ok()?.len();
        let from = len.saturating_sub(MARK_TAIL);
        let mut tail = Vec::new();
        f.seek(SeekFrom::Start(from)).ok()?;
        f.take(len - from).read_to_end(&mut tail).ok()?;
        Some(Pos {
            offset: from + tail.len() as u64,
            tail,
        })
    }

    /// The file still holds what it held up to this position: it was only
    /// appended to, not truncated or rewritten.
    fn holds(&self, f: &mut File, len: u64) -> bool {
        if len < self.offset {
            return false;
        }
        let from = self.offset - self.tail.len() as u64;
        let mut now = Vec::with_capacity(self.tail.len());
        f.seek(SeekFrom::Start(from)).is_ok()
            && f.take(self.tail.len() as u64).read_to_end(&mut now).is_ok()
            && now == self.tail
    }
}

/// The part of a log file written during a run: where the file ended when
/// the run started and, once it ended, where it ended then.
#[derive(Debug, Clone, Default)]
pub struct LogMark {
    pub path: String,
    start: Pos,
    end: Option<Pos>,
    /// The run rewrote the file (as apps do with their log on start), so
    /// all of it up to the end is the run's.
    rewritten: bool,
}

impl LogMark {
    /// Marks the current end of `path` as the start; a missing file is
    /// marked at 0.
    pub fn now(path: &str) -> Self {
        LogMark {
            path: path.to_string(),
            start: File::open(path)
                .ok()
                .and_then(|mut f| Pos::end_of(&mut f))
                .unwrap_or_default(),
            ..Default::default()
        }
    }

    /// Marks the current end of the file as the end of the run.
    pub fn close(&mut self) {
        if self.end.is_some() {
            return;
        }
        let Ok(mut f) = File::open(&self.path) else {
            self.end = Some(Pos::default());
            return;
        };
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        if !self.start.holds(&mut f, len) {
            self.rewritten = self.start.offset > 0;
            self.start = Pos::default();
        }
        self.end = Some(Pos::end_of(&mut f).unwrap_or_default());
    }

    /// Where the run's part is, for its history.
    pub fn span(&self) -> crate::history::LogSpan {
        crate::history::LogSpan {
            path: self.path.clone(),
            from: self.start.offset,
            to: self.end.as_ref().map(|end| end.offset),
        }
    }
}

/// What a log file gained during a run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct LogSince {
    pub path: String,
    pub exists: bool,
    /// The run rewrote the file, so all of it is the run's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rewritten: bool,
    /// The file was rewritten after the run ended: its lines are gone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub overwritten: bool,
    /// Older lines were left out to keep the last `max_lines`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    pub lines: Vec<String>,
}

/// The lines written to the marked file during its run (since the start
/// while it runs), at most the last `max_lines`.
pub fn lines_since_mark(mark: &LogMark, max_lines: usize) -> LogSince {
    let mut out = LogSince {
        path: mark.path.clone(),
        rewritten: mark.rewritten,
        ..Default::default()
    };
    let Ok(mut f) = File::open(&mark.path) else {
        return out;
    };
    out.exists = true;
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let (from, upto) = match &mark.end {
        Some(end) if !end.holds(&mut f, len) => {
            out.overwritten = true;
            return out;
        }
        Some(end) => (mark.start.offset, end.offset),
        None if mark.start.holds(&mut f, len) => (mark.start.offset, len),
        None => {
            out.rewritten = mark.start.offset > 0;
            (0, len)
        }
    };
    let upto = upto.max(from);
    let skipped = upto - from > LOG_TAIL_MAX_BYTES;
    let start = if skipped {
        upto - LOG_TAIL_MAX_BYTES
    } else {
        from
    };
    let mut buf = Vec::new();
    if f.seek(SeekFrom::Start(start)).is_err()
        || f.take(upto - start).read_to_end(&mut buf).is_err()
    {
        return out;
    }
    let lines = lines_of(&buf, skipped);
    out.truncated = skipped || lines.len() > max_lines;
    let keep = lines.len().saturating_sub(max_lines);
    out.lines = lines[keep..].to_vec();
    out
}

fn default_true() -> bool {
    true
}

fn default_wait_timeout_ms() -> u64 {
    30_000
}

fn default_width() -> i32 {
    1280
}

fn default_height() -> i32 {
    720
}

impl Profile {
    pub fn effective_port(&self, cli_port: u16) -> u16 {
        if cli_port != DEFAULT_PORT {
            cli_port
        } else {
            self.session.port.unwrap_or(cli_port)
        }
    }

    pub fn processes_to_stop(&self) -> Vec<String> {
        if !self.app.stop_processes.is_empty() {
            return self.app.stop_processes.clone();
        }
        let mut procs = Vec::new();
        if let Some(tp) = &self.app.target_process {
            procs.push(tp.clone());
        }
        if let Some(fname) = Path::new(&self.app.launch_exe)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            && !procs.iter().any(|p| p.eq_ignore_ascii_case(&fname))
        {
            procs.push(fname);
        }
        procs
    }
}

/// `%APPDATA%\vink\profiles`, where users keep their own editable profiles.
pub fn user_profiles_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|appdata| PathBuf::from(appdata).join("vink").join("profiles"))
}

pub fn profile_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("profiles"));
    }

    // User profiles take precedence over the examples bundled with the install,
    // so `vink update` can refresh the bundled copies without hiding user edits.
    if let Some(dir) = user_profiles_dir() {
        dirs.push(dir);
    }

    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        dirs.push(exe_dir.join("profiles"));
        // Support running directly from target/release/vink.exe inside the repo.
        if let Some(repo_root) = exe_dir.parent().and_then(Path::parent) {
            dirs.push(repo_root.join("profiles"));
        }
    }

    let mut deduped = Vec::new();
    for d in dirs {
        if !deduped.contains(&d) {
            deduped.push(d);
        }
    }
    deduped
}

pub fn resolve_profile_path(spec: &str) -> Result<PathBuf> {
    let direct = PathBuf::from(spec);
    if direct.is_file() {
        return Ok(direct);
    }

    let file_name = if spec.to_lowercase().ends_with(".toml") {
        spec.to_string()
    } else {
        format!("{spec}.toml")
    };

    let dirs = profile_search_dirs();
    for dir in &dirs {
        let candidate = dir.join(&file_name);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }

    let searched: Vec<String> = dirs.iter().map(|d| d.display().to_string()).collect();
    bail!(
        "Profile '{spec}' not found. Searched: {}",
        searched.join(", ")
    );
}

pub fn load_profile(spec: &str) -> Result<(PathBuf, Profile)> {
    let path = resolve_profile_path(spec)?;
    let content = fs::read_to_string(&path)
        .with_context(|| format!("Failed reading profile {}", path.display()))?;
    let profile = parse_profile(&content)
        .with_context(|| format!("Failed parsing TOML profile {}", path.display()))?;
    profile
        .app
        .check()
        .with_context(|| format!("Profile {}", path.display()))?;
    Ok((path, profile))
}

/// Reads the text of a profile. A key that no section has is an error, so
/// that a misspelt one is not ignored: the message gives its line and the
/// name that was probably meant.
pub fn parse_profile(text: &str) -> Result<Profile> {
    toml::from_str(text).map_err(|e| {
        let line = e
            .span()
            .map(|span| format!("line {}: ", text[..span.start].matches('\n').count() + 1))
            .unwrap_or_default();
        anyhow::anyhow!(
            "{line}{}",
            crate::known::propose_field(e.message().trim_end())
        )
    })
}

pub fn list_profiles() -> Vec<ProfileSummary> {
    let mut results = Vec::new();
    let mut seen_names = Vec::new();

    for dir in profile_search_dirs() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("toml") {
                continue;
            }
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(prof) = parse_profile(&content) else {
                continue;
            };
            let key = prof.app.name.to_lowercase();
            if seen_names.contains(&key) {
                continue;
            }
            seen_names.push(key);
            results.push(ProfileSummary {
                name: prof.app.name,
                description: prof.app.description,
                path: path.display().to_string(),
                launch_exe: prof.app.launch_exe,
                target_process: prof.app.target_process,
            });
        }
    }

    results.sort_by(|a, b| a.name.cmp(&b.name));
    results
}

fn file_needs_copy(src: &Path, dst: &Path, force: bool) -> Result<bool> {
    if force || !dst.exists() {
        return Ok(true);
    }
    let src_meta = fs::metadata(src)?;
    let dst_meta = fs::metadata(dst)?;
    if src_meta.len() != dst_meta.len() {
        return Ok(true);
    }
    match (src_meta.modified(), dst_meta.modified()) {
        (Ok(sm), Ok(dm)) => Ok(sm > dm),
        _ => Ok(true),
    }
}

fn copy_path_recursive(
    src: &Path,
    dst: &Path,
    force: bool,
    dry_run: bool,
    report: &mut DeployReport,
) -> Result<()> {
    if !src.exists() {
        bail!("Deploy source path does not exist: {}", src.display());
    }

    if src.is_dir() {
        if !dry_run {
            fs::create_dir_all(dst)
                .with_context(|| format!("Creating deploy destination dir {}", dst.display()))?;
        }
        for entry in fs::read_dir(src)
            .with_context(|| format!("Reading deploy source dir {}", src.display()))?
        {
            let entry = entry?;
            let child_src = entry.path();
            let child_dst = dst.join(entry.file_name());
            copy_path_recursive(&child_src, &child_dst, force, dry_run, report)?;
        }
        return Ok(());
    }

    let final_dst = if dst.is_dir() {
        let fname = src
            .file_name()
            .context("Deploy source file has no filename")?;
        dst.join(fname)
    } else {
        dst.to_path_buf()
    };

    if file_needs_copy(src, &final_dst, force)? {
        let len = fs::metadata(src)?.len();
        if !dry_run {
            if let Some(parent) = final_dst.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            fs::copy(src, &final_dst).with_context(|| {
                format!(
                    "Failed copying {} -> {}",
                    src.display(),
                    final_dst.display()
                )
            })?;
        }
        report
            .copied
            .push(format!("{} -> {}", src.display(), final_dst.display()));
        report.bytes_copied += len;
    } else {
        report.skipped.push(final_dst.display().to_string());
    }
    Ok(())
}

const OUTPUT_TAIL_LINES: usize = 60;

fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// Runs a deploy command on the host and fails the deploy if it does not exit with 0.
fn run_deploy_command(
    entry: &DeployEntry,
    cmd: &str,
    dry_run: bool,
) -> Result<DeployCommandReport> {
    let mut report = DeployCommandReport {
        run: cmd.to_string(),
        cwd: entry.cwd.clone(),
        executed: false,
        shell_used: None,
        exit_code: None,
        duration_ms: 0,
        stdout_tail: String::new(),
        stderr_tail: String::new(),
    };
    if dry_run {
        return Ok(report);
    }
    if let Some(cwd) = &entry.cwd
        && !Path::new(cwd).is_dir()
    {
        bail!("Deploy command working directory does not exist: {cwd}");
    }

    let started = std::time::Instant::now();
    let res = exec_command(cmd, entry.shell, entry.cwd.as_deref(), entry.timeout_ms)
        .with_context(|| format!("Failed to start deploy command: {cmd}"))?;
    report.executed = true;
    report.duration_ms = started.elapsed().as_millis() as u64;
    report.shell_used = Some(res.shell_used);
    report.exit_code = res.exit_code;
    report.stdout_tail = tail_lines(&res.stdout, OUTPUT_TAIL_LINES);
    report.stderr_tail = tail_lines(&res.stderr, OUTPUT_TAIL_LINES);

    let failure = if res.timed_out {
        Some(format!("timed out after {} ms", entry.timeout_ms))
    } else if res.exit_code != Some(0) {
        Some(format!(
            "failed with exit code {}",
            res.exit_code
                .map_or("unknown".to_string(), |c| c.to_string())
        ))
    } else {
        None
    };
    if let Some(reason) = failure {
        bail!(
            "Deploy command {reason}: {cmd}\n--- stdout (tail) ---\n{}\n--- stderr (tail) ---\n{}",
            report.stdout_tail,
            report.stderr_tail
        );
    }
    Ok(report)
}

/// The instance a deploy is for.
#[derive(Debug)]
pub struct DeployInstance {
    pub name: String,
    /// Its own folders, or `None` if it shares them all.
    pub files: Option<crate::instances::Files>,
}

impl Profile {
    /// How the profile runs as the instance `name`.
    pub fn instance(&self, name: &str) -> crate::protocol::Instance {
        crate::protocol::Instance {
            name: name.to_string(),
            objects: self.instances.objects.clone(),
            folders: self.instances.folders.clone(),
        }
    }

    pub fn deploy_instance(&self, name: &str) -> Result<DeployInstance> {
        let exe = Path::new(&self.app.launch_exe);
        Ok(DeployInstance {
            name: name.to_string(),
            files: crate::instances::Files::of(exe, &self.instance(name))?,
        })
    }

    /// Resolves the final launch arguments and environment for this profile.
    ///
    /// Without an instance name, `[instances]` `args` and `env` are ignored.
    /// With one, `[instances].args` are expanded and added after `[app].args`,
    /// and `[instances].env` values are expanded.
    pub fn resolve_launch(&self, instance_name: Option<&str>) -> Result<ResolvedLaunch> {
        let dir = match instance_name {
            Some(name) => Some(crate::instances::instance_dir(
                Path::new(&self.app.launch_exe),
                name,
            )?),
            None => None,
        };
        self.resolve_launch_with_dir(instance_name, dir.as_deref())
    }

    pub(crate) fn resolve_launch_with_dir(
        &self,
        instance_name: Option<&str>,
        instance_dir: Option<&Path>,
    ) -> Result<ResolvedLaunch> {
        let mut args = self.app.args.clone();
        let mut env = BTreeMap::new();
        let mut used_dir = false;

        if let Some(name) = instance_name {
            crate::protocol::check_instance_name(name)?;
            let dir = instance_dir.context("Missing instance_dir for named instance")?;
            let vars = crate::instances::TemplateVars {
                exe: Path::new(&self.app.launch_exe),
                instance: Some(crate::instances::InstanceVars { name, dir }),
            };
            for raw in &self.instances.args {
                let (expanded, used) = crate::instances::expand_template(raw, &vars)?;
                used_dir |= used;
                args.push(expanded);
            }
            for (key, raw) in &self.instances.env {
                ensure!(
                    !key.is_empty() && !key.contains(['=', '\0']),
                    "Environment variable name {key:?} in [instances] env is not valid"
                );
                let (expanded, used) = crate::instances::expand_template(raw, &vars)?;
                ensure!(
                    !expanded.contains('\0'),
                    "Environment variable {key:?} in [instances] env cannot contain a NUL character"
                );
                used_dir |= used;
                env.insert(key.clone(), expanded);
            }
            return Ok(ResolvedLaunch {
                exe: self.app.launch_exe.clone(),
                args,
                env,
                instance_dir: used_dir.then(|| dir.display().to_string()),
            });
        }

        Ok(ResolvedLaunch {
            exe: self.app.launch_exe.clone(),
            args,
            env,
            instance_dir: None,
        })
    }
}

/// A deploy step's text with `{instance}` and `{app_dir}` resolved. The app's
/// folder is the instance's own one, if it has it.
fn resolve_step(
    text: &str,
    profile: &Profile,
    instance: Option<&DeployInstance>,
) -> Result<String> {
    let mut text = text.to_string();
    if text.contains("{instance}") {
        let instance = instance.with_context(|| {
            format!("A [[deploy]] step uses {{instance}}, so it needs one (--instance): {text}")
        })?;
        text = text.replace("{instance}", &instance.name);
    }
    if text.contains("{app_dir}") {
        let folder = Path::new(&profile.app.launch_exe)
            .parent()
            .context("launch_exe has no folder")?;
        let own = instance
            .and_then(|i| i.files.as_ref())
            .and_then(|f| f.stored(folder));
        let folder = own.as_deref().unwrap_or(folder);
        text = text.replace("{app_dir}", &folder.display().to_string());
    }
    Ok(text)
}

/// Creates the instance's own app folder: installers often check that the
/// folder they install to exists.
fn own_app_dir(profile: &Profile, instance: &DeployInstance) -> Result<()> {
    let folder = Path::new(&profile.app.launch_exe).parent();
    let files = instance.files.as_ref();
    match folder.zip(files).and_then(|(dir, f)| f.stored(dir)) {
        Some(own) => {
            fs::create_dir_all(&own).with_context(|| format!("Failed to create {}", own.display()))
        }
        None => Ok(()),
    }
}

/// Where a copied file or folder goes: to the instance's own version of `to`,
/// if it has one.
fn deploy_destination(from: &Path, to: &Path, instance: Option<&DeployInstance>) -> PathBuf {
    let files = instance.and_then(|i| i.files.as_ref());
    let Some(own) = files.and_then(|f| f.stored(to)) else {
        return to.to_path_buf();
    };
    // The instance may not have this folder yet, and then a file would take
    // its name.
    match from.file_name() {
        Some(name) if from.is_file() && to.is_dir() => own.join(name),
        _ => own,
    }
}

/// Hides `path` from the instance, or every file in it when it is a folder.
/// The originals stay as they are.
fn remove_for_instance(
    path: &str,
    profile: &Profile,
    instance: Option<&DeployInstance>,
    dry_run: bool,
    report: &mut DeployReport,
) -> Result<()> {
    fn originals(path: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
        let Ok(meta) = fs::symlink_metadata(path) else {
            return Ok(());
        };
        if meta.is_dir() && !crate::instances::is_reparse_point(&meta) {
            for entry in
                fs::read_dir(path).with_context(|| format!("Could not list {}", path.display()))?
            {
                originals(&entry?.path(), out)?;
            }
        } else {
            out.push(path.to_path_buf());
        }
        Ok(())
    }
    let name = instance.map_or("", |i| i.name.as_str());
    // Where the original is, not the instance's version of it.
    let path = PathBuf::from(resolve_step(
        &path.replace("{instance}", name),
        profile,
        None,
    )?);
    let own = instance
        .and_then(|i| i.files.as_ref())
        .and_then(|f| Some((f, f.stored(&path)?)));
    let Some((files, stored)) = own else {
        bail!(
            "`remove` never deletes originals: {} has to be inside [instances] folders, and the deploy has to be for an instance (--instance) or a generation",
            path.display()
        );
    };
    let mut found = Vec::new();
    originals(&path, &mut found)?;
    ensure!(
        !found.is_empty() || stored.exists(),
        "There is no {} to remove",
        path.display()
    );
    if !dry_run {
        crate::instances::remove_store(&stored)?;
    }
    for original in found {
        if !dry_run {
            let stored = files.stored(&original).context("Not a separated folder")?;
            let mut mark = stored.into_os_string();
            mark.push(crate::instances::DELETED_MARK);
            let mark = PathBuf::from(mark);
            if let Some(parent) = mark.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&mark, []).with_context(|| format!("Could not write {}", mark.display()))?;
        }
        report.removed.push(original.display().to_string());
    }
    Ok(())
}

/// Fails when a step of a deploy made for no particular instance would
/// depend on one, or copy something outside `target`'s folders. Returns what
/// it cannot tell.
pub(crate) fn check_deploy_stays_inside(
    profile: &Profile,
    target: &DeployInstance,
) -> Result<Vec<String>> {
    let store = target.files.as_ref().map(|f| f.store.as_path());
    let mut warnings = Vec::new();
    for (i, entry) in profile.deploy.iter().enumerate() {
        let texts = [
            &entry.run,
            &entry.from,
            &entry.to,
            &entry.remove,
            &entry.cwd,
        ];
        ensure!(
            !texts
                .into_iter()
                .flatten()
                .any(|t| t.contains("{instance}")),
            "[[deploy]] step #{} uses {{instance}}, and a generation is the same for all of them",
            i + 1
        );
        if let (Some(from), Some(to)) = (&entry.from, &entry.to) {
            let to = resolve_step(to, profile, Some(target))?;
            let to = deploy_destination(Path::new(from), Path::new(&to), Some(target));
            ensure!(
                store.is_some_and(|s| to.starts_with(s)),
                "[[deploy]] step #{} copies to {}, which is not inside [instances] folders, so a generation cannot hold it",
                i + 1,
                to.display()
            );
        }
        if let Some(cmd) = &entry.run
            && !cmd.contains("{app_dir}")
        {
            warnings.push(format!(
                "[[deploy]] step #{} does not use {{app_dir}}. If it installs files, they went to the original folders and the generation does not have them: {cmd}",
                i + 1
            ));
        }
    }
    Ok(warnings)
}

pub fn run_deploy(
    profile: &Profile,
    force: bool,
    dry_run: bool,
    instance: Option<&DeployInstance>,
) -> Result<DeployReport> {
    let launch = if dry_run {
        Some(profile.resolve_launch(instance.map(|i| i.name.as_str()))?)
    } else {
        // Undoing it later would take what this copies with it.
        if let Some(files) = instance.and_then(|i| i.files.as_ref()) {
            crate::swap::recover(&files.store)?;
        }
        None
    };
    let mut report = DeployReport {
        dry_run,
        commands: Vec::new(),
        copied: Vec::new(),
        skipped: Vec::new(),
        removed: Vec::new(),
        bytes_copied: 0,
        warnings: Vec::new(),
        launch,
    };

    let resolve = |text: &str| resolve_step(text, profile, instance);
    for (i, entry) in profile.deploy.iter().enumerate() {
        match (&entry.run, &entry.from, &entry.to, &entry.remove) {
            (Some(cmd), None, None, None) => {
                if let Some(b) = instance.filter(|i| i.files.is_some()) {
                    if !cmd.contains("{app_dir}") {
                        report.warnings.push(format!(
                            "[[deploy]] step #{} does not use {{app_dir}}. If it installs files, they go to the original folders, not to instance '{}': {cmd}",
                            i + 1,
                            b.name
                        ));
                    } else if !dry_run {
                        own_app_dir(profile, b)?;
                    }
                }
                let mut entry = entry.clone();
                entry.cwd = entry.cwd.as_deref().map(resolve).transpose()?;
                let cmd_report = run_deploy_command(&entry, &resolve(cmd)?, dry_run)?;
                report.commands.push(cmd_report);
            }
            (None, Some(from), Some(to), None) => {
                let (from, to) = (resolve(from)?, resolve(to)?);
                let from = Path::new(&from);
                let to = deploy_destination(from, Path::new(&to), instance);
                copy_path_recursive(from, &to, force, dry_run, &mut report)?;
            }
            (None, None, None, Some(path)) => {
                remove_for_instance(path, profile, instance, dry_run, &mut report)
                    .with_context(|| format!("[[deploy]] step #{}", i + 1))?;
            }
            _ => bail!(
                "Invalid [[deploy]] entry #{}: set either `run`, both `from` and `to`, or `remove`.",
                i + 1
            ),
        }
    }

    if !dry_run
        && let Some(files) = instance.and_then(|i| i.files.as_ref())
        && files.store.is_dir()
    {
        files.record_metadata(Path::new(&profile.app.launch_exe), Some(&profile.app.name))?;
    }

    Ok(report)
}

pub fn read_profile_logs(
    profile: &Profile,
    tail_lines: usize,
    filter_substring: Option<&str>,
) -> Vec<LogFileTail> {
    let filter_lower = filter_substring.map(|s| s.to_lowercase());
    let mut out = Vec::new();

    for path_str in &profile.logs.files {
        if let Some(ref f) = filter_lower
            && !path_str.to_lowercase().contains(f)
        {
            continue;
        }
        let path = Path::new(path_str);
        if !path.is_file() {
            out.push(LogFileTail {
                path: path_str.clone(),
                exists: false,
                size_bytes: 0,
                total_lines: Some(0),
                lines: Vec::new(),
            });
            continue;
        }

        let size_bytes = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let (lines, total_lines) =
            log_tail(path, tail_lines, LOG_TAIL_MAX_BYTES).unwrap_or_default();

        out.push(LogFileTail {
            path: path_str.clone(),
            exists: true,
            size_bytes,
            total_lines,
            lines,
        });
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_profiles_parse() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("profiles");
        let mut count = 0;
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "toml") {
                let text = std::fs::read_to_string(&path).unwrap();
                let prof =
                    parse_profile(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
                assert!(!prof.app.name.is_empty(), "{}", path.display());
                assert_eq!(
                    path.file_stem().unwrap().to_string_lossy(),
                    prof.app.name,
                    "profile file name and [app].name differ"
                );
                count += 1;
            }
        }
        assert!(count >= 2);
    }

    /// The template of `examples/demo`, with the paths that its build.ps1 puts in.
    #[test]
    fn demo_profile_parses() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("examples")
            .join("demo")
            .join("dx11-spin-demo.toml");
        let text = std::fs::read_to_string(&path)
            .unwrap()
            .replace("@APP_EXE@", "C:/demo/app/dx11-spin.exe")
            .replace("@STAGING@", "C:/demo/staging");
        let prof = parse_profile(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert_eq!(prof.app.name, "dx11-spin-demo");
        assert_eq!(prof.app.input, crate::protocol::InputSource::Shim);
        assert!(prof.app.crash_monitor);
        assert!(prof.app.stop_processes.is_empty());
        assert_eq!(prof.instances.folders, ["{app_dir}"]);
        assert_eq!(prof.deploy.len(), 1);
    }

    #[test]
    fn a_key_that_no_section_has_is_refused() {
        let app = "[app]\nname = \"g\"\nlaunch_exe = \"g.exe\"\n";
        parse_profile(app).unwrap();
        for (extra, line, why) in [
            ("lauch_dir = \"x\"\n", 4, "`lauch_dir`"),
            (
                "crash_monitr = true\n",
                4,
                "`crash_monitr` (did you mean `crash_monitor`?)",
            ),
            (
                "[sesion]\nwidth = 800\n",
                4,
                "`sesion` (did you mean `session`?)",
            ),
            (
                "[session]\nwidht = 800\n",
                5,
                "`widht` (did you mean `width`?)",
            ),
            (
                "[capture]\nmax_widht = 800\n",
                5,
                "`max_widht` (did you mean `max_width`?)",
            ),
            ("[logs]\nfile = []\n", 5, "`file` (did you mean `files`?)"),
            (
                "[instances]\nfolder = []\n",
                5,
                "`folder` (did you mean `folders`?)",
            ),
            ("[state]\npath = []\n", 5, "`path` (did you mean `paths`?)"),
            (
                "[history]\nkeeps = []\n",
                5,
                "`keeps` (did you mean `keep`?)",
            ),
            (
                "[shadow]\nany_titles = true\n",
                5,
                "`any_titles` (did you mean `any_title`?)",
            ),
            (
                "[generations]\nsources = \"x\"\n",
                5,
                "`sources` (did you mean `source`?)",
            ),
            (
                "[limits]\nmin_fsp = 30\n",
                5,
                "`min_fsp` (did you mean `min_fps`?)",
            ),
            (
                "[[deploy]]\nform = \"a\"\nto = \"b\"\n",
                5,
                "`form` (did you mean `from`?)",
            ),
        ] {
            let err = parse_profile(&format!("{app}{extra}"))
                .unwrap_err()
                .to_string();
            assert!(
                err.starts_with(&format!("line {line}: unknown field ")),
                "{err}"
            );
            assert!(err.contains(why), "{extra}: {err}");
        }
    }

    #[test]
    fn parses_profile_toml_with_defaults() {
        let raw = r#"
[app]
name = "fl27"
launch_exe = "C:\\Games\\FL 2027 start.exe"
target_process = "FL_2027.exe"
stop_processes = ["FL_2027.exe", "sider.exe"]

[logs]
files = ["C:\\Games\\sider.log"]
"#;
        let prof: Profile = toml::from_str(raw).unwrap();
        assert_eq!(prof.app.name, "fl27");
        assert!(!prof.app.hide_rdp);
        assert_eq!(prof.session.width, 1280);
        assert_eq!(prof.session.height, 720);
        assert!(prof.session.background);
        assert!(prof.capture.client_area);
        assert_eq!(prof.processes_to_stop(), vec!["FL_2027.exe", "sider.exe"]);
    }

    #[test]
    fn deploy_copies_incrementally_and_skips_unchanged() {
        let tmp = std::env::temp_dir().join(format!("vink_deploy_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let src_dir = tmp.join("src");
        let dst_dir = tmp.join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(src_dir.join("mod.dll"), b"hello-mod").unwrap();

        let prof = Profile {
            app: AppSection {
                name: "test".into(),
                description: None,
                launch_exe: "app.exe".into(),
                args: vec![],
                working_dir: None,
                target_process: None,
                wait_timeout_ms: 5000,
                hide_rdp: true,
                gamepad: false,
                input: Default::default(),
                steam: false,
                run_as_invoker: false,
                elevated: false,
                stop_processes: vec![],
                stop_timeout_ms: None,
                ends_with_target: false,
                linger_ms: None,
                crash_monitor: false,
            },
            session: SessionSection::default(),
            capture: CaptureSection::default(),
            logs: LogsSection::default(),
            instances: Default::default(),
            state: Default::default(),
            history: Default::default(),
            shadow: Default::default(),
            limits: None,
            generations: Default::default(),
            deploy: vec![DeployEntry {
                from: Some(src_dir.display().to_string()),
                to: Some(dst_dir.display().to_string()),
                ..Default::default()
            }],
        };

        let r1 = run_deploy(&prof, false, false, None).unwrap();
        assert_eq!(r1.copied.len(), 1);
        assert_eq!(r1.skipped.len(), 0);
        assert_eq!(r1.bytes_copied, 9);

        let r2 = run_deploy(&prof, false, false, None).unwrap();
        assert_eq!(r2.copied.len(), 0);
        assert_eq!(r2.skipped.len(), 1);

        let r3 = run_deploy(&prof, true, false, None).unwrap();
        assert_eq!(r3.copied.len(), 1);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn an_instance_gets_its_own_build() {
        let root = std::env::temp_dir().join(format!("vink_deploy_own_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (file, text) in [
            (r"build-b\my_mod.dll", "build b"),
            (r"build-b\data\x.txt", "x"),
            (r"app\mods\my_mod.dll", "installed"),
        ] {
            let file = root.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        let path = |p: &str| root.join(p).display().to_string().replace('\\', "/");
        let mut prof = profile_with_deploy(&format!(
            "[[deploy]]\nfrom = \"{0}/my_mod.dll\"\nto = \"{1}\"\n[[deploy]]\nfrom = \"{0}/data\"\nto = \"{{app_dir}}/mods/data\"\n[instances]\nfolders = [\"{{app_dir}}\"]",
            path("build-{instance}"),
            path("app/mods"),
        ));
        prof.app.launch_exe = path("app/app.exe");

        let shared = format!("{:#}", run_deploy(&prof, false, false, None).unwrap_err());
        assert!(shared.contains("--instance"), "{shared}");

        let b = prof.deploy_instance("b").unwrap();
        let files = b.files.clone().unwrap();
        files.forget().unwrap();
        let report = run_deploy(&prof, false, false, Some(&b)).unwrap();
        assert_eq!(report.copied.len(), 2);
        let mods = root.join(r"app\mods");
        let own = files.stored(&mods).unwrap();
        assert_eq!(fs::read(own.join("my_mod.dll")).unwrap(), b"build b");
        assert_eq!(fs::read(own.join(r"data\x.txt")).unwrap(), b"x");
        // The other copies keep the installed build.
        assert_eq!(fs::read(mods.join("my_mod.dll")).unwrap(), b"installed");
        assert!(!mods.join("data").exists());

        // A command that names no folder of the instance is warned about.
        files.forget().unwrap();
        let copy = prof.deploy[0].clone();
        let step = |run: &str| DeployEntry {
            run: Some(run.into()),
            from: None,
            to: None,
            ..copy.clone()
        };
        prof.deploy = vec![step("if ($true) { exit 0 }")];
        let report = run_deploy(&prof, false, false, Some(&b)).unwrap();
        assert!(report.warnings[0].contains("instance 'b'"), "{report:?}");
        let report = run_deploy(&prof, false, false, None).unwrap();
        assert!(report.warnings.is_empty(), "{report:?}");
        prof.deploy = vec![step("if (-not (Test-Path '{app_dir}')) { exit 1 }")];
        let report = run_deploy(&prof, false, false, Some(&b)).unwrap();
        assert!(report.warnings.is_empty(), "{report:?}");

        files.forget().unwrap();
        assert!(!files.store.exists());
        let _ = fs::remove_dir(files.store.parent().unwrap());
        fs::remove_dir_all(&root).unwrap();
    }

    fn profile_with_deploy(deploy_toml: &str) -> Profile {
        let raw = format!("[app]\nname = \"t\"\nlaunch_exe = \"app.exe\"\n\n{deploy_toml}");
        toml::from_str(&raw).unwrap()
    }

    #[test]
    fn deploy_runs_commands_in_order_and_reports_output() {
        let prof = profile_with_deploy(
            "[[deploy]]\nrun = \"echo first_step\"\nshell = \"cmd\"\n\n[[deploy]]\nrun = \"echo second_step\"\nshell = \"cmd\"\n",
        );
        let dry = run_deploy(&prof, false, true, None).unwrap();
        assert_eq!(dry.commands.len(), 2);
        assert!(dry.commands.iter().all(|c| !c.executed));

        let r = run_deploy(&prof, false, false, None).unwrap();
        assert_eq!(r.commands.len(), 2);
        assert_eq!(r.commands[0].exit_code, Some(0));
        assert!(r.commands[0].stdout_tail.contains("first_step"));
        assert!(r.commands[1].stdout_tail.contains("second_step"));
    }

    #[test]
    fn deploy_stops_at_failing_command() {
        let prof = profile_with_deploy(
            "[[deploy]]\nrun = \"echo build_broke & exit /b 3\"\nshell = \"cmd\"\n\n[[deploy]]\nrun = \"echo must_not_run\"\nshell = \"cmd\"\n",
        );
        let err = format!("{:#}", run_deploy(&prof, false, false, None).unwrap_err());
        assert!(err.contains("exit code 3"), "{err}");
        assert!(err.contains("build_broke"), "{err}");
    }

    #[test]
    fn deploy_rejects_ambiguous_entries() {
        let prof = profile_with_deploy("[[deploy]]\nrun = \"echo x\"\nfrom = \"a\"\nto = \"b\"\n");
        assert!(run_deploy(&prof, false, true, None).is_err());
        let prof = profile_with_deploy("[[deploy]]\nfrom = \"a\"\n");
        assert!(run_deploy(&prof, false, true, None).is_err());
    }

    #[test]
    fn log_tail_reads_only_the_end_of_large_files() {
        let path = std::env::temp_dir().join(format!("vink_tail_{}.log", std::process::id()));
        let text: String = (0..20_000).map(|i| format!("line{i}\n")).collect();
        fs::write(&path, &text).unwrap();
        assert!(text.len() as u64 > LOG_CHUNK);

        let (lines, total) = log_tail(&path, 3, LOG_TAIL_MAX_BYTES).unwrap();
        assert_eq!(lines, ["line19997", "line19998", "line19999"]);
        assert_eq!(total, None, "only the last chunk should be read");

        // A byte cap smaller than the lines asked for: whole lines only.
        let (lines, _) = log_tail(&path, 100, 30).unwrap();
        assert!(!lines.is_empty() && lines.len() < 100);
        assert_eq!(lines.last().unwrap(), "line19999");
        assert!(lines.iter().all(|l| l.starts_with("line")));

        // Small files are read whole and report their line count.
        fs::write(&path, "a\nb\nc").unwrap();
        assert_eq!(
            log_tail(&path, 2, LOG_TAIL_MAX_BYTES).unwrap(),
            (vec!["b".into(), "c".into()], Some(3))
        );
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn lines_since_returns_only_appended_lines() {
        let path = std::env::temp_dir().join(format!("vink_since_{}.log", std::process::id()));
        fs::write(&path, "old1\nold2\n").unwrap();
        let offset = fs::metadata(&path).unwrap().len();
        let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
        std::io::Write::write_all(&mut f, b"new1\nnew2\n").unwrap();
        drop(f);
        let (lines, len) = lines_since(&path, offset, 50, 1 << 20).unwrap();
        assert_eq!(lines, ["new1", "new2"]);
        assert_eq!(len, fs::metadata(&path).unwrap().len());
        assert!(lines_since(&path, len, 50, 1 << 20).unwrap().0.is_empty());

        // Rotated (shorter than before): everything is new.
        fs::write(&path, "fresh\n").unwrap();
        assert_eq!(lines_since(&path, len, 50, 1 << 20).unwrap().0, ["fresh"]);
        let _ = fs::remove_file(&path);
    }

    fn temp_log(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("vink_mark_{name}_{}.log", std::process::id()))
    }

    #[test]
    fn mark_returns_only_lines_appended_after_it() {
        let path = temp_log("append");
        fs::write(&path, "old1\nold2\n").unwrap();
        let mark = LogMark::now(&path.display().to_string());
        assert_eq!(mark.start.offset, 10);
        let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
        std::io::Write::write_all(&mut f, b"new1\nnew2\nnew3\n").unwrap();
        drop(f);

        let since = lines_since_mark(&mark, 80);
        assert!(since.exists && !since.rewritten && !since.truncated);
        assert_eq!(since.lines, vec!["new1", "new2", "new3"]);

        let last = lines_since_mark(&mark, 2);
        assert!(last.truncated);
        assert_eq!(last.lines, vec!["new2", "new3"]);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn mark_sees_a_rewritten_log_as_all_new() {
        let path = temp_log("rewrite");
        fs::write(&path, "previous run line\n").unwrap();
        let mark = LogMark::now(&path.display().to_string());
        // Rewritten from the start and already longer than at the mark.
        fs::write(&path, "this run, line one\nthis run, line two\n").unwrap();

        let since = lines_since_mark(&mark, 80);
        assert!(since.rewritten);
        assert_eq!(
            since.lines,
            vec!["this run, line one", "this run, line two"]
        );

        // Truncated to shorter than the mark.
        let mark = LogMark::now(&path.display().to_string());
        fs::write(&path, "short\n").unwrap();
        let since = lines_since_mark(&mark, 80);
        assert!(since.rewritten);
        assert_eq!(since.lines, vec!["short"]);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn closed_mark_keeps_only_the_runs_lines() {
        let path = temp_log("closed");
        fs::write(&path, "before\n").unwrap();
        let mut mark = LogMark::now(&path.display().to_string());
        let append = |text: &str| {
            let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
            std::io::Write::write_all(&mut f, text.as_bytes()).unwrap();
        };
        append("during\n");
        mark.close();
        append("next run\n");
        assert_eq!(lines_since_mark(&mark, 80).lines, vec!["during"]);

        // A run that rewrote its log on start keeps all of it.
        let mut mark = LogMark::now(&path.display().to_string());
        fs::write(&path, "fresh log of this run\n").unwrap();
        mark.close();
        append("next run\n");
        let since = lines_since_mark(&mark, 80);
        assert!(since.rewritten);
        assert_eq!(since.lines, vec!["fresh log of this run"]);

        // The next run rewrote it: the finished run's lines are gone.
        fs::write(&path, "another fresh log, longer than before\n").unwrap();
        let since = lines_since_mark(&mark, 80);
        assert!(since.overwritten && since.lines.is_empty());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn mark_of_a_missing_log_counts_all_of_it() {
        let path = temp_log("missing");
        let _ = fs::remove_file(&path);
        let mark = LogMark::now(&path.display().to_string());
        assert_eq!(mark.start.offset, 0);
        assert!(!lines_since_mark(&mark, 80).exists);

        fs::write(&path, "created by the run\n").unwrap();
        let since = lines_since_mark(&mark, 80);
        assert!(since.exists && !since.rewritten);
        assert_eq!(since.lines, vec!["created by the run"]);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn reads_tail_of_profile_logs() {
        let tmp = std::env::temp_dir().join(format!("vink_log_test_{}.log", std::process::id()));
        fs::write(&tmp, "line1\nline2\nline3\nline4\n").unwrap();

        let prof = Profile {
            app: AppSection {
                name: "test".into(),
                description: None,
                launch_exe: "app.exe".into(),
                args: vec![],
                working_dir: None,
                target_process: None,
                wait_timeout_ms: 5000,
                hide_rdp: true,
                gamepad: false,
                input: Default::default(),
                steam: false,
                run_as_invoker: false,
                elevated: false,
                stop_processes: vec![],
                stop_timeout_ms: None,
                ends_with_target: false,
                linger_ms: None,
                crash_monitor: false,
            },
            session: SessionSection::default(),
            capture: CaptureSection::default(),
            instances: Default::default(),
            state: Default::default(),
            history: Default::default(),
            shadow: Default::default(),
            limits: None,
            generations: Default::default(),
            logs: LogsSection {
                files: vec![tmp.display().to_string(), r"C:\does\not\exist.log".into()],
            },
            deploy: vec![],
        };

        let tails = read_profile_logs(&prof, 2, None);
        assert_eq!(tails.len(), 2);
        assert!(tails[0].exists);
        assert_eq!(tails[0].total_lines, Some(4));
        assert_eq!(tails[0].lines, vec!["line3", "line4"]);
        assert!(!tails[1].exists);

        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn parses_instance_args_and_env_keys() {
        let raw = r#"
[app]
name = "mygame"
launch_exe = "D:\\Games\\MyGame\\game.exe"
args = ["-windowed"]

[instances]
args = ["-userpath", "{instance_dir}/user"]
env = { MYGAME_PROFILE = "{instance}" }
"#;
        let prof: Profile = toml::from_str(raw).unwrap();
        assert!(!prof.instances.is_empty());
        assert_eq!(prof.instances.args, ["-userpath", "{instance_dir}/user"]);
        assert_eq!(
            prof.instances.env.get("MYGAME_PROFILE").map(String::as_str),
            Some("{instance}")
        );
        assert!(prof.instances.objects.is_empty());
        assert!(prof.instances.folders.is_empty());
    }

    #[test]
    fn instance_launch_merges_args_and_env_only_when_named() {
        let raw = r#"
[app]
name = "mygame"
launch_exe = "D:\\Games\\MyGame\\game.exe"
args = ["--windowed", "--fps", "60"]

[instances]
args = ["-userpath", "{instance_dir}/user"]
env = { MYGAME_PROFILE = "{instance}", MYGAME_CFG = "{app_dir}/cfg" }
"#;
        let prof: Profile = toml::from_str(raw).unwrap();

        // Without --instance: no change at all.
        let plain = prof.resolve_launch_with_dir(None, None).unwrap();
        assert_eq!(plain.args, ["--windowed", "--fps", "60"]);
        assert!(plain.env.is_empty());
        assert_eq!(plain.instance_dir, None);

        // With --instance b: instance args appended after app args, env expanded.
        let dir = PathBuf::from(r"C:\Temp\vink-test\game-01234567\b\data");
        let named = prof.resolve_launch_with_dir(Some("b"), Some(&dir)).unwrap();
        assert_eq!(
            named.args,
            [
                "--windowed",
                "--fps",
                "60",
                "-userpath",
                r"C:\Temp\vink-test\game-01234567\b\data\user",
            ]
        );
        assert_eq!(named.env.get("MYGAME_PROFILE").unwrap(), "b");
        assert_eq!(named.env.get("MYGAME_CFG").unwrap(), r"D:\Games\MyGame\cfg");
        assert_eq!(named.instance_dir.as_deref(), Some(dir.to_str().unwrap()));
    }

    #[test]
    fn instance_with_only_args_works_without_objects_or_folders() {
        let raw = r#"
[app]
name = "tool"
launch_exe = "D:\\Tools\\tool.exe"

[instances]
args = ["--profile", "{instance}"]
"#;
        let prof: Profile = toml::from_str(raw).unwrap();
        assert!(!prof.instances.is_empty());
        let inst = prof.instance("b");
        assert_eq!(inst.name, "b");
        assert!(inst.objects.is_empty());
        assert!(inst.folders.is_empty());

        let dir = PathBuf::from(r"C:\Temp\vink-test\tool-01234567\b\data");
        let named = prof.resolve_launch_with_dir(Some("b"), Some(&dir)).unwrap();
        assert_eq!(named.args, ["--profile", "b"]);
        assert!(named.env.is_empty());
        // `{instance_dir}` was not referenced, so no directory is needed.
        assert_eq!(named.instance_dir, None);
    }

    #[test]
    fn instance_launch_rejects_unknown_variable_and_invalid_env_name() {
        let bad_var: Profile = toml::from_str(
            r#"
[app]
name = "mygame"
launch_exe = "D:\\Games\\MyGame\\game.exe"
[instances]
args = ["-userpath", "{nope}/user"]
"#,
        )
        .unwrap();
        let dir = PathBuf::from(r"C:\Temp\vink-test\b\data");
        let err = bad_var
            .resolve_launch_with_dir(Some("b"), Some(&dir))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("{nope}") && err.contains("{instance_dir}"),
            "{err}"
        );

        let bad_env: Profile = toml::from_str(
            r#"
[app]
name = "mygame"
launch_exe = "D:\\Games\\MyGame\\game.exe"
[instances]
env = { "BAD=NAME" = "1" }
"#,
        )
        .unwrap();
        assert!(
            bad_env
                .resolve_launch_with_dir(Some("b"), Some(&dir))
                .is_err()
        );
    }

    #[test]
    fn deploy_dry_run_shows_resolved_instance_args_and_only_profile_env() {
        let raw = r#"
[app]
name = "mygame"
launch_exe = "D:\\Games\\MyGame\\game.exe"
args = ["--base"]

[instances]
args = ["-userpath", "{instance_dir}/user"]
env = { MYGAME_PROFILE = "{instance}" }
"#;
        let prof: Profile = toml::from_str(raw).unwrap();
        let inst = DeployInstance {
            name: "b".into(),
            files: None,
        };
        let dry = run_deploy(&prof, false, true, Some(&inst)).unwrap();
        let launch = dry.launch.expect("dry run includes resolved launch");
        assert_eq!(launch.args.len(), 3);
        assert_eq!(launch.args[0], "--base");
        assert_eq!(launch.args[1], "-userpath");
        assert!(
            launch.args[2].ends_with(r"\b\data\user"),
            "unexpected arg: {}",
            launch.args[2]
        );
        assert_eq!(launch.env.len(), 1);
        assert_eq!(launch.env.get("MYGAME_PROFILE").unwrap(), "b");
        let dir = launch
            .instance_dir
            .expect("instance_dir should be reported");
        assert!(dir.ends_with(r"\b\data"), "{dir}");
        // Dry run must not create the folder on disk.
        assert!(!Path::new(&dir).exists());
    }

    #[test]
    fn parses_instance_warning_settings() {
        let minimal: Profile =
            toml::from_str("[app]\nname = \"g\"\nlaunch_exe = \"g.exe\"\n").unwrap();
        assert!(minimal.instances.is_empty());
        assert_eq!(minimal.instances.max, None);
        assert_eq!(minimal.instances.vram, VramPolicy::Warn);
        assert_eq!(minimal.instances.vram_mb, None);
        assert_eq!(minimal.instances.vram_margin_mb, None);
        assert_eq!(
            minimal.instances.effective_vram_margin_mb(),
            DEFAULT_VRAM_MARGIN_MB
        );
        assert_eq!(minimal.instances.handover_ms, None);

        let full: Profile = toml::from_str(
            r#"
[app]
name = "g"
launch_exe = "g.exe"

[instances]
max = 2
vram = "refuse"
vram_mb = 5000
vram_margin_mb = 768
handover_ms = 3000
"#,
        )
        .unwrap();
        assert!(!full.instances.is_empty());
        assert_eq!(full.instances.max, Some(2));
        assert_eq!(full.instances.vram, VramPolicy::Refuse);
        assert_eq!(full.instances.vram_mb, Some(5000));
        assert_eq!(full.instances.vram_margin_mb, Some(768));
        assert_eq!(full.instances.effective_vram_margin_mb(), 768);
        assert_eq!(full.instances.handover_ms, Some(3000));

        let off: Profile = toml::from_str(
            "[app]\nname = \"g\"\nlaunch_exe = \"g.exe\"\n[instances]\nvram = \"off\"\nhandover_ms = 0\n",
        )
        .unwrap();
        assert_eq!(off.instances.vram, VramPolicy::Off);
        assert_eq!(off.instances.handover_ms, Some(0));

        let bad = toml::from_str::<Profile>(
            "[app]\nname = \"g\"\nlaunch_exe = \"g.exe\"\n[instances]\nvram = \"explode\"\n",
        );
        assert!(bad.is_err());
    }
}
