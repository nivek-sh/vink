//! Runs: every app the agent launches gets a run id and a Job Object.
//!
//! The job holds the launched process and everything it starts (children
//! join their parent's job), so the agent knows the process tree, keeps the
//! handles that give real exit codes, and can stop exactly what it started:
//! `stop` and `kill` on a run never touch a process outside it. A launcher
//! that hands off to a process outside the job (a broker, an elevation, a
//! service) is linked to the run by session and start time, and reported as
//! `inferred` because vink cannot prove it owns it.
//!
//! Inside the run's job there is a second one that lets processes leave it.
//! Apps that start others with `CREATE_BREAKAWAY_FROM_JOB` (Mod Organizer 2)
//! get access denied without it; with it they leave only the inner job and
//! the run still owns them.
//!
//! One completion port receives the events of every job (new process,
//! process exit, job empty). With `capture_output`, stdout and stderr go to
//! ring buffers.
//!
//! Only the last runs stay here, and only while the agent lives. What every
//! run was and how it ended is handed over to `history.rs`.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{
    CloseHandle, FILETIME, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, STILL_ACTIVE, WPARAM,
};
use windows::Win32::Storage::FileSystem::ReadFile;
use windows::Win32::System::IO::{CreateIoCompletionPort, GetQueuedCompletionStatus, OVERLAPPED};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOBOBJECT_ASSOCIATE_COMPLETION_PORT, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectAssociateCompletionPortInformation, JobObjectBasicProcessIdList,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    TerminateJobObject,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, INFINITE, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
};
use windows::core::BOOL;

use crate::history::{Evidence, Keep, LogSpan, Origin, RunResult};
use crate::protocol::LogsFrom;

// Job notifications (winnt.h).
const MSG_ACTIVE_PROCESS_ZERO: u32 = 4;
const MSG_NEW_PROCESS: u32 = 6;
const MSG_EXIT_PROCESS: u32 = 7;
const MSG_ABNORMAL_EXIT_PROCESS: u32 = 8;

/// Runs remembered; the oldest finished ones are forgotten first.
const KEEP_RUNS: usize = 64;
/// Processes remembered per run.
const KEEP_PROCESSES: usize = 256;
/// Bytes of output kept per stream.
const OUTPUT_CAP: usize = 256 * 1024;
/// Exit code given to processes `stop` and `kill` terminate.
const TERMINATED_EXIT_CODE: u32 = 1;
/// How long a run has to be without processes before the watcher says it
/// ended, so that the job, which knows more, says it first.
const QUIET: Duration = Duration::from_secs(2);
/// How long the windows of what a target process left behind have to close.
const LEFTOVER_GRACE: Duration = Duration::from_secs(3);
/// How long to wait for the last output of a run that ended.
const LAST_OUTPUT: Duration = Duration::from_secs(1);

/// An owned kernel handle.
struct Handle(HANDLE);

// SAFETY: kernel handles may be used from any thread.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// How a process came to belong to a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Ownership {
    /// In the run's job: the launched process or one of its descendants.
    Job,
    /// Outside the job, started in this session after the launch: probably
    /// handed off by a launcher, but not provably the run's.
    Inferred,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RunProcess {
    pub pid: u32,
    pub name: String,
    pub running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<u32>,
    pub ownership: Ownership,
    /// Memory it uses now (working set), while it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mb: Option<f64>,
    /// Processor time it used so far (user and kernel).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_ms: Option<u64>,
}

/// What `runs` reports about a run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RunInfo {
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Instance name when launched with `--instance`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    pub exe: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Extra environment variables requested for the launch.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Milliseconds since the Unix epoch.
    pub started_ms: u64,
    /// When the last process of the run exited (ms since Unix epoch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_ms: Option<u64>,
    /// Some process of the run is still running.
    pub running: bool,
    /// The process the launch was for (`[app] target_process`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_process: Option<String>,
    /// The target process ended and others of the run go on, such as a crash
    /// reporter or a launcher. Such a run is no longer a copy of the app.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub target_gone: bool,
    /// What is left ends this long after the target process
    /// (`[app] ends_with_target`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linger_ms: Option<u64>,
    /// Exit code of the launched process, once it exited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<u32>,
    pub processes: Vec<RunProcess>,
    pub output_captured: bool,
    /// Log files whose new lines `run_output` returns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub log_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Crash forensics when a process of the run terminated with an unhandled
    /// exception (minidump path, `<module>+0x<offset>`, last frame path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crash: Option<crate::crash::CrashReport>,
    /// True when any visible window of the run is currently unresponsive
    /// (`IsHungAppWindow`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hung: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hung_windows: Vec<crate::crash::HungWindow>,
    /// Windows of processes outside every run that are on top of the app.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub covered_by: Vec<crate::cover::CoveringWindow>,
    /// Processes with their own keyboard and mouse, and how they read them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub own_input: Vec<crate::app_input::OwnInput>,
    /// Who controls it while it runs: the agent, or a person at a live view.
    /// Absent in agents without the feature `control_turns`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controller: Option<crate::turns::Controller>,
    /// How it ended. Absent while it runs, and in agents without the feature
    /// `run_history`, like the fields below.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<RunResult>,
    /// Why the result is what it is, when it needs saying.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_note: Option<String>,
    /// What it was made of, to compare it with other runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<Evidence>,
    /// Read from the history, not from the agent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_history: bool,
}

/// What a run wrote, newest last: its captured output and the lines its log
/// files gained since it was launched.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RunOutput {
    pub run_id: String,
    /// stdout and stderr were kept (launched with `capture_output`).
    pub output_captured: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stdout: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stderr: Vec<String>,
    /// `OutputDebugString` lines emitted by processes of this run (DBWIN or
    /// debugger `OUTPUT_DEBUG_STRING_EVENT`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub debug_output: Vec<String>,
    /// Older output was dropped to keep the last 256 KB per stream.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// Lines the launch's log files gained since the launch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logs: Vec<crate::profile::LogSince>,
}

/// What `stop` and `kill` did.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct StopResult {
    pub run_id: String,
    /// Processes that exited after their windows were asked to close.
    pub closed: Vec<u32>,
    /// Processes that were terminated.
    pub terminated: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// The last bytes a stream wrote.
#[derive(Default)]
struct Ring {
    bytes: VecDeque<u8>,
    dropped: bool,
    /// Bytes it ever got, the dropped ones included.
    total: u64,
}

impl Ring {
    fn push(&mut self, data: &[u8]) {
        self.bytes.extend(data);
        self.total += data.len() as u64;
        let excess = self.bytes.len().saturating_sub(OUTPUT_CAP);
        if excess > 0 {
            self.bytes.drain(..excess);
            self.dropped = true;
        }
    }

    /// What came after the first `from` bytes, as far as it is kept.
    fn since(&self, from: u64) -> String {
        let first = self.total - self.bytes.len() as u64;
        let skip = usize::try_from(from.saturating_sub(first)).unwrap_or(usize::MAX);
        let bytes: Vec<u8> = self.bytes.iter().skip(skip).copied().collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn tail(&self, lines: usize) -> Vec<String> {
        let (a, b) = self.bytes.as_slices();
        let text = String::from_utf8_lossy(&[a, b].concat()).into_owned();
        let all: Vec<&str> = text.lines().collect();
        all[all.len().saturating_sub(lines)..]
            .iter()
            .map(|l| l.to_string())
            .collect()
    }
}

#[derive(Default)]
struct Output {
    stdout: Mutex<Ring>,
    stderr: Mutex<Ring>,
}

struct Proc {
    pid: u32,
    name: String,
    handle: Option<Handle>,
    ownership: Ownership,
    exit_code: Option<u32>,
}

impl Proc {
    fn open(pid: u32, ownership: Ownership) -> Self {
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE,
                false,
                pid,
            )
            .or_else(|_| OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid))
        }
        .ok()
        .map(Handle);
        Self {
            pid,
            name: crate::process::process_name_for_pid(pid),
            handle,
            ownership,
            exit_code: None,
        }
    }

    /// Reads the exit code once the process is gone.
    fn refresh(&mut self) {
        if self.exit_code.is_some() {
            return;
        }
        if let Some(h) = &self.handle {
            let mut code = 0u32;
            if unsafe { GetExitCodeProcess(h.0, &mut code) }.is_ok()
                && code != STILL_ACTIVE.0 as u32
            {
                self.exit_code = Some(code);
            }
        }
    }

    fn running(&self) -> bool {
        self.handle.is_some() && self.exit_code.is_none()
    }

    fn report(&self) -> RunProcess {
        let running = self.running();
        let usage = self.handle.as_ref().filter(|_| running).map(|h| usage(h.0));
        RunProcess {
            pid: self.pid,
            name: self.name.clone(),
            running,
            exit_code: self.exit_code,
            ownership: self.ownership,
            memory_mb: usage.and_then(|u| u.0),
            cpu_ms: usage.and_then(|u| u.1),
        }
    }
}

/// The process a launch was for.
struct Target {
    name: String,
    /// End the rest of the run this long after it.
    linger: Option<Duration>,
    /// It ran in this run.
    seen: bool,
    /// Since when no process with that name runs, once one did.
    gone_since: Option<Instant>,
    /// vink is already ending the rest.
    ending: bool,
}

impl Target {
    fn new(name: String, linger: Option<Duration>) -> Self {
        Self {
            name,
            linger,
            seen: false,
            gone_since: None,
            ending: false,
        }
    }

    /// Looks for it in `procs`. A launcher that has not started it yet, or an
    /// app that starts itself again, is not a target that is gone.
    fn refresh(&mut self, procs: &[Proc]) {
        let mut own = procs
            .iter()
            .filter(|p| crate::process::process_name_matches(&p.name, &self.name))
            .peekable();
        self.seen |= own.peek().is_some();
        if !self.seen || own.any(Proc::running) {
            (self.gone_since, self.ending) = (None, false);
        } else {
            self.gone_since.get_or_insert_with(Instant::now);
        }
    }

    /// The rest of the run has stayed for longer than it may.
    fn overstayed(&self) -> bool {
        let gone = self.gone_since.map(|t| t.elapsed());
        !self.ending && self.linger.is_some_and(|l| gone.is_some_and(|g| g >= l))
    }
}

struct Run {
    id: String,
    key: usize,
    label: Option<String>,
    instance: Option<String>,
    exe: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    started_ms: u64,
    ended_ms: Option<u64>,
    /// When the launch began (FILETIME), to tell processes started after it.
    started_ft: u64,
    job: Option<Handle>,
    /// The launched process first.
    procs: Vec<Proc>,
    /// Known once the launch has finished waiting for it.
    target: Option<Target>,
    output: Option<Arc<Output>>,
    /// `OutputDebugString` lines captured for this run's processes.
    debug_output: Arc<Mutex<Ring>>,
    /// Crash forensics if a process of the run hit an unhandled exception.
    crash: Option<crate::crash::CrashReport>,
    /// Last WGC frame snapshotted before a crash.
    last_frame: Option<crate::crash::StoredFrame>,
    /// Where the launch's log files ended before it started.
    logs: Vec<crate::profile::LogMark>,
    /// The log files of a run taken back from an earlier agent.
    past_logs: Vec<LogSpan>,
    warnings: Vec<String>,
    origin: Origin,
    keep: Vec<Keep>,
    /// vink is ending it this way.
    ending: Option<RunResult>,
    result: Option<RunResult>,
    result_note: Option<String>,
    /// File its output goes to in the history.
    output_file: Option<String>,
    /// Processes that ran when its record was last written.
    recorded: Vec<u32>,
    /// Attach the crash monitor to every process that joins the run (set
    /// when the launch could not start under the debugger).
    debug_children: bool,
}

impl Run {
    fn refresh(&mut self) {
        for p in &mut self.procs {
            p.refresh();
        }
        if let Some(target) = &mut self.target {
            target.refresh(&self.procs);
        }
        if !self.running() && self.ended_ms.is_none() {
            self.ended_ms = Some(now_ms());
        }
    }

    fn running(&self) -> bool {
        self.procs.iter().any(Proc::running)
    }

    fn target_gone(&self) -> bool {
        self.running() && self.target.as_ref().is_some_and(|t| t.gone_since.is_some())
    }

    /// No process is left, not even one the job has and no event told yet.
    fn over(&self) -> bool {
        !self.running() && self.job_pids().is_empty()
    }

    /// Processes that run now, and when each one started.
    fn alive(&self) -> BTreeMap<u32, u64> {
        self.procs
            .iter()
            .filter(|p| p.running())
            .filter_map(|p| Some((p.pid, created(p.handle.as_ref()?)?)))
            .collect()
    }

    /// How it ended, from what is known now.
    fn outcome(&self) -> RunResult {
        let exited = self.procs.first().is_some_and(|p| p.exit_code.is_some());
        match self.ending {
            _ if self.crash.is_some() => RunResult::Crashed,
            Some(ending) => ending,
            None if exited => RunResult::Exited,
            None => RunResult::Unknown,
        }
    }

    /// Writes down how the run ended, once.
    fn settle(&mut self) {
        if self.result.is_some() {
            return;
        }
        self.refresh();
        self.close_logs();
        let result = self.outcome();
        self.result = Some(result);
        if result == RunResult::Unknown {
            self.result_note
                .get_or_insert("The launched process ended and nobody saw its exit code".into());
        }
        self.record();
    }

    /// Ends what the target process left behind, if the launch asked for it
    /// and its time is over.
    fn end_leftovers(&mut self) {
        let Some(target) = self.target.as_mut().filter(|t| t.overstayed()) else {
            return;
        };
        target.ending = true;
        let left: Vec<&str> = self
            .procs
            .iter()
            .filter(|p| p.running())
            .map(|p| p.name.as_str())
            .collect();
        let warning = format!(
            "{} ended, so vink ended what it left running ([app] ends_with_target): {}",
            target.name,
            left.join(", ")
        );
        self.warnings.push(warning);
        let id = self.id.clone();
        // It waits for their windows to close, and other runs go on.
        std::thread::spawn(move || {
            if let Err(e) = end(&id, LEFTOVER_GRACE, RunResult::Exited) {
                eprintln!("[vink-agent] Could not end what is left of run {id}: {e:#}");
            }
        });
    }

    /// Hands what is known of the run over to the history.
    fn record(&mut self) {
        let alive = self.alive();
        self.recorded = alive.keys().copied().collect();
        let captured = self.captured();
        crate::history::save(self.info(), alive, self.keep.clone(), captured);
    }

    /// Its output for the history, once it ended and if there is any.
    fn captured(&mut self) -> Option<crate::history::Captured> {
        if self.result.is_none() || self.output_file.is_some() || !self.keep.contains(&Keep::Output)
        {
            return None;
        }
        let (output, debug) = (self.output.clone(), self.debug_output.clone());
        let silent = debug
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .bytes
            .is_empty();
        if output.is_none() && silent {
            return None;
        }
        let dir = crate::history::evidence_dir().ok()?;
        let path = dir.join(format!("{}-output.json", self.id));
        self.output_file = Some(path.display().to_string());
        let id = self.id.clone();
        Some(Box::new(move || {
            // The threads that read the pipes may be a moment behind. Each
            // one holds the output while it reads.
            let deadline = Instant::now() + LAST_OUTPUT;
            while output.as_ref().is_some_and(|o| Arc::strong_count(o) > 2)
                && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            written(&id, output.as_deref(), &debug, &[], usize::MAX)
        }))
    }

    fn evidence(&self) -> Option<Evidence> {
        let logs = self.logs.iter().map(crate::profile::LogMark::span);
        let evidence = Evidence {
            output: self.output_file.clone(),
            logs: self.past_logs.iter().cloned().chain(logs).collect(),
            ..Default::default()
        };
        (evidence != Evidence::default()).then_some(evidence)
    }

    /// Marks where the log files ended, once no process of the run is left,
    /// so a later run's lines are not this run's.
    fn close_logs(&mut self) {
        if !self.running() {
            self.logs
                .iter_mut()
                .for_each(crate::profile::LogMark::close);
        }
    }

    fn proc_mut(&mut self, pid: u32) -> Option<&mut Proc> {
        // A pid can be reused; the newest entry is the live one.
        self.procs.iter_mut().rev().find(|p| p.pid == pid)
    }

    fn info(&mut self) -> RunInfo {
        self.refresh();
        RunInfo {
            run_id: self.id.clone(),
            label: self.label.clone(),
            instance: self.instance.clone(),
            exe: self.exe.clone(),
            args: self.args.clone(),
            env: self.env.clone(),
            started_ms: self.started_ms,
            ended_ms: self.ended_ms,
            running: self.running(),
            target_process: self.target.as_ref().map(|t| t.name.clone()),
            target_gone: self.target_gone(),
            linger_ms: self
                .target
                .as_ref()
                .and_then(|t| Some(t.linger?.as_millis() as u64)),
            exit_code: self.procs.first().and_then(|p| p.exit_code),
            processes: self.procs.iter().map(Proc::report).collect(),
            output_captured: self.output.is_some(),
            log_files: self.logs.iter().map(|m| m.path.clone()).collect(),
            warnings: self.warnings.clone(),
            crash: self.crash.clone(),
            hung: false,
            hung_windows: Vec::new(),
            covered_by: Vec::new(),
            own_input: Vec::new(),
            controller: None,
            result: self.result,
            result_note: self.result_note.clone(),
            origin: Some(self.origin.clone()),
            evidence: self.evidence(),
            from_history: false,
        }
    }

    /// Pids the job holds now (a process can join between two events).
    fn job_pids(&self) -> Vec<u32> {
        let Some(job) = &self.job else {
            return Vec::new();
        };
        let mut buf = vec![0usize; 2 + 1024];
        let ok = unsafe {
            QueryInformationJobObject(
                Some(job.0),
                JobObjectBasicProcessIdList,
                buf.as_mut_ptr().cast(),
                (buf.len() * std::mem::size_of::<usize>()) as u32,
                None,
            )
        };
        if ok.is_err() {
            return Vec::new();
        }
        // JOBOBJECT_BASIC_PROCESS_ID_LIST: two u32 counts, then the ids.
        let listed = (buf[0] >> 32) as usize;
        buf[1..1 + listed.min(1024)]
            .iter()
            .map(|&p| p as u32)
            .collect()
    }

    fn track(&mut self, pid: u32, ownership: Ownership) {
        // The job lists a process until Windows finishes closing it. Its pid
        // cannot go to another one while vink holds its handle.
        if self
            .procs
            .iter()
            .any(|p| p.pid == pid && p.handle.is_some())
        {
            return;
        }
        let proc = Proc::open(pid, ownership);
        if proc.handle.is_none() && self.procs.iter().any(|p| p.pid == pid) {
            return;
        }
        if self.procs.len() >= KEEP_PROCESSES {
            // Forget the oldest finished descendant, never the launched one.
            if let Some(i) = self.procs.iter().skip(1).position(|p| !p.running()) {
                self.procs.remove(i + 1);
            } else {
                return;
            }
        }
        if proc.running() {
            // A launcher may be gone before the app it started joins.
            (self.ended_ms, self.result, self.result_note) = (None, None, None);
            self.output_file = None;
        }
        self.procs.push(proc);
    }
}

struct Registry {
    /// Key of the next run in the completion port.
    next: usize,
    /// Runs this agent has launched.
    launched: usize,
    runs: Vec<Run>,
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    next: 1,
    launched: 0,
    runs: Vec::new(),
});

fn registry() -> MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

impl Registry {
    fn get(&mut self, id: &str) -> Result<&mut Run> {
        self.runs
            .iter_mut()
            .find(|r| r.id == id)
            .with_context(|| {
                format!(
                    "Run {id} is unknown to this agent (it was restarted, or the run is older than its last {KEEP_RUNS}). `vink runs --history` shows the ones it no longer has"
                )
            })
    }

    fn make_room(&mut self) {
        while self.runs.len() >= KEEP_RUNS {
            let finished = self.runs.iter_mut().position(|r| {
                r.refresh();
                !r.running()
            });
            match finished {
                Some(i) => self.runs.remove(i).settle(),
                None => {
                    let mut run = self.runs.remove(0);
                    run.result = Some(RunResult::Unknown);
                    run.result_note = Some(format!(
                        "It was still running when the agent stopped following it: it follows {KEEP_RUNS} at most"
                    ));
                    run.record();
                }
            }
        }
    }
}

/// What the ids of this agent's runs start with: when it made the first one,
/// so that two agents never share one. It is only a name; the dates are in
/// the run.
fn id_prefix() -> &'static str {
    static PREFIX: OnceLock<String> = OnceLock::new();
    PREFIX.get_or_init(|| free_prefix(now_ms(), crate::history::knows_prefix))
}

fn free_prefix(mut started_ms: u64, taken: impl Fn(&str) -> bool) -> String {
    loop {
        let prefix = format!("r{}-", base36(started_ms));
        // The clock may have been set back.
        if !taken(&prefix) {
            return prefix;
        }
        started_ms += 1;
    }
}

fn base36(mut n: u64) -> String {
    let mut digits = Vec::new();
    loop {
        digits.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(n % 36) as usize] as char);
        n /= 36;
        if n == 0 {
            return digits.iter().rev().collect();
        }
    }
}

/// The completion port every job reports to, and the thread reading it.
fn port() -> Option<HANDLE> {
    static PORT: OnceLock<Option<Handle>> = OnceLock::new();
    PORT.get_or_init(|| {
        let port = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, None, 0, 1) }.ok()?;
        let raw = port.0 as usize;
        std::thread::spawn(move || read_job_events(HANDLE(raw as *mut _)));
        Some(Handle(port))
    })
    .as_ref()
    .map(|h| h.0)
}

fn read_job_events(port: HANDLE) {
    loop {
        let mut msg = 0u32;
        let mut key = 0usize;
        let mut overlapped: *mut OVERLAPPED = std::ptr::null_mut();
        if unsafe { GetQueuedCompletionStatus(port, &mut msg, &mut key, &mut overlapped, INFINITE) }
            .is_err()
            && overlapped.is_null()
        {
            continue;
        }
        let pid = overlapped as usize as u32;
        let mut reg = registry();
        let Some(run) = reg.runs.iter_mut().find(|r| r.key == key) else {
            continue;
        };
        let (run_id, label) = (run.id.clone(), run.label.clone());
        let mut fallback_crash: Option<(String, u32, String, u32, Vec<u32>)> = None;
        let mut unpin: Option<String> = None;
        let event = match msg {
            MSG_NEW_PROCESS => {
                run.track(pid, Ownership::Job);
                if run.debug_children {
                    crate::crash::attach_debugger(run_id.clone(), pid);
                }
                None
            }
            MSG_EXIT_PROCESS | MSG_ABNORMAL_EXIT_PROCESS => {
                let has_crash = run.crash.as_ref().is_some_and(knows_exception);
                let all_pids: Vec<u32> = run.procs.iter().map(|p| p.pid).collect();
                run.proc_mut(pid).map(|p| {
                    p.refresh();
                    if !has_crash
                        && let Some(code) = p.exit_code
                        && crate::crash::is_crash_exit_code(code)
                    {
                        fallback_crash =
                            Some((run_id.clone(), pid, p.name.clone(), code, all_pids));
                    }
                    crate::events::EventBody::ProcessExited {
                        run_id,
                        run_label: label,
                        pid,
                        process_name: p.name.clone(),
                        exit_code: p.exit_code,
                    }
                })
            }
            MSG_ACTIVE_PROCESS_ZERO => {
                run.refresh();
                run.close_logs();
                unpin = Some(run_id.clone());
                let first = run.procs.first();
                Some(crate::events::EventBody::RunEnded {
                    run_id,
                    run_label: label,
                    process_name: first.map(|p| p.name.clone()),
                    exit_code: first.and_then(|p| p.exit_code),
                })
            }
            _ => None,
        };
        if msg == MSG_ACTIVE_PROCESS_ZERO && run.over() {
            run.settle();
        }
        drop(reg);
        if let Some((cid, cpid, cname, ccode, cpids)) = fallback_crash {
            // Snapshot any GPU-cached WGC frame before unpinning.
            let frame_path = keep_last_frame(&cid, &cpids);
            let report = crate::crash::report_from_exit_code(cpid, cname, ccode, frame_path);
            record_crash(&cid, report);
        }
        if let Some(uid) = unpin {
            crate::wgc::unpin_run(&uid);
        }
        if let Some(body) = event {
            crate::events::publish(body);
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Now as a FILETIME (100 ns ticks since 1601).
fn filetime_now() -> u64 {
    filetime_of(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default(),
    )
}

fn filetime_of(since_unix: Duration) -> u64 {
    const UNIX_EPOCH_AS_FILETIME: u64 = 116_444_736_000_000_000;
    UNIX_EPOCH_AS_FILETIME + (since_unix.as_nanos() / 100) as u64
}

/// When a process started (FILETIME).
pub fn process_start(pid: u32) -> Option<u64> {
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    created(&Handle(h))
}

fn created(process: &Handle) -> Option<u64> {
    let mut t = [FILETIME::default(); 4];
    let [c, e, k, u] = &mut t;
    unsafe { GetProcessTimes(process.0, c, e, k, u) }.ok()?;
    Some(((t[0].dwHighDateTime as u64) << 32) | t[0].dwLowDateTime as u64)
}

/// The process `pid` if it still runs and is the one that started then. The
/// id alone says nothing: Windows uses it again.
fn same_process(pid: u32, started: u64, ownership: Ownership) -> Option<Proc> {
    let mut proc = Proc::open(pid, ownership);
    proc.refresh();
    let same = proc.running() && proc.handle.as_ref().and_then(created) == Some(started);
    same.then_some(proc)
}

pub fn still_runs(pid: u32, started: u64) -> bool {
    same_process(pid, started, Ownership::Inferred).is_some()
}

/// Reads a pipe into a ring until the writer closes it.
fn drain(pipe: Handle, output: Arc<Output>, stderr: bool) {
    std::thread::spawn(move || {
        let pipe = pipe;
        let mut buf = [0u8; 8192];
        loop {
            let mut read = 0u32;
            let ok = unsafe { ReadFile(pipe.0, Some(&mut buf), Some(&mut read), None) };
            if ok.is_err() || read == 0 {
                break;
            }
            let ring = if stderr {
                &output.stderr
            } else {
                &output.stdout
            };
            ring.lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(&buf[..read as usize]);
        }
    });
}

/// A process just created suspended, to register before it runs.
pub struct NewProcess<'a> {
    pub process: HANDLE,
    pub pid: u32,
    pub exe: &'a str,
    pub args: &'a [String],
    pub env: &'a BTreeMap<String, String>,
    pub label: Option<String>,
    pub instance: Option<String>,
    /// Read ends of the stdout and stderr pipes, when output is captured.
    pub output: Option<(HANDLE, HANDLE)>,
    /// When the launch began (FILETIME).
    pub started_ft: u64,
    pub origin: Origin,
    pub keep: Vec<Keep>,
}

pub fn launch_time() -> u64 {
    filetime_now()
}

/// Puts `process`, already in the run's job, in a nested job that allows
/// `CREATE_BREAKAWAY_FROM_JOB`. A process that breaks away leaves the jobs
/// that allow it, up to the first one that does not: the run's job. The
/// nested job lives as long as its processes, so no handle is kept.
fn nest_breakaway_job(process: HANDLE) -> windows::core::Result<()> {
    unsafe {
        let job = Handle(CreateJobObjectW(None, None)?);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )?;
        AssignProcessToJobObject(job.0, process)
    }
}

/// Puts a suspended process in a new job and remembers it as a run. Takes
/// ownership of `process` and the output pipes. Returns the run id; a job
/// that could not be set up is a warning on the run, not an error.
pub fn register(p: NewProcess) -> String {
    let mut warnings: Vec<String> = crate::history::problem().into_iter().collect();
    let mut reg = registry();
    reg.make_room();
    let key = reg.next;
    reg.next += 1;
    reg.launched += 1;
    let id = format!("{}{}", id_prefix(), reg.launched);

    let job = unsafe { CreateJobObjectW(None, None) }.ok().map(Handle);
    match &job {
        Some(job) => {
            if let Some(port) = port() {
                let assoc = JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
                    CompletionKey: key as *mut _,
                    CompletionPort: port,
                };
                let _ = unsafe {
                    SetInformationJobObject(
                        job.0,
                        JobObjectAssociateCompletionPortInformation,
                        (&assoc as *const JOBOBJECT_ASSOCIATE_COMPLETION_PORT).cast(),
                        std::mem::size_of::<JOBOBJECT_ASSOCIATE_COMPLETION_PORT>() as u32,
                    )
                };
            }
            if let Err(e) = unsafe { AssignProcessToJobObject(job.0, p.process) } {
                warnings.push(format!(
                    "Could not put the process in a job ({e}); only the launched process is tracked"
                ));
            } else if let Err(e) = nest_breakaway_job(p.process) {
                warnings.push(format!(
                    "Processes of this run cannot leave its job ({e}); apps that ask for that, such as Mod Organizer 2, will fail to start others"
                ));
            }
        }
        None => {
            warnings.push("Could not create a job; only the launched process is tracked".into())
        }
    }

    let output = p.output.map(|(out, err)| {
        let output = Arc::new(Output::default());
        drain(Handle(out), output.clone(), false);
        drain(Handle(err), output.clone(), true);
        output
    });
    let root = Proc {
        pid: p.pid,
        name: crate::process::process_name_for_pid(p.pid),
        handle: Some(Handle(p.process)),
        ownership: Ownership::Job,
        exit_code: None,
    };
    let mut run = Run {
        id: id.clone(),
        key,
        label: p.label,
        instance: p.instance,
        exe: p.exe.to_string(),
        args: p.args.to_vec(),
        env: p.env.clone(),
        started_ms: now_ms(),
        ended_ms: None,
        started_ft: p.started_ft,
        job,
        procs: vec![root],
        target: None,
        output,
        debug_output: Arc::new(Mutex::new(Ring::default())),
        crash: None,
        last_frame: None,
        logs: Vec::new(),
        past_logs: Vec::new(),
        warnings,
        origin: p.origin,
        keep: p.keep,
        ending: None,
        result: None,
        result_note: None,
        output_file: None,
        recorded: Vec::new(),
        debug_children: false,
    };
    run.record();
    reg.runs.push(run);
    id
}

/// Goes on with a run that an earlier agent launched, with the processes of
/// `alive` that are still the same ones. It has no job: only the processes
/// that agent knew are followed. A run of another session is left alone,
/// because this agent could do nothing with it.
pub fn take_back(was: &RunInfo, alive: &BTreeMap<u32, u64>, keep: Vec<Keep>) {
    let mut procs = Vec::new();
    for p in &was.processes {
        let same = alive
            .get(&p.pid)
            .filter(|_| p.running)
            .and_then(|&started| same_process(p.pid, started, p.ownership));
        if same.is_some()
            && crate::process::process_session_id(p.pid) != Some(crate::setup::current_session_id())
        {
            return;
        }
        procs.push(same.unwrap_or_else(|| Proc {
            pid: p.pid,
            name: p.name.clone(),
            handle: None,
            ownership: p.ownership,
            exit_code: p.exit_code,
        }));
    }
    let mut reg = registry();
    if reg.runs.iter().any(|r| r.id == was.run_id) {
        return;
    }
    reg.make_room();
    let key = reg.next;
    reg.next += 1;
    let mut run = Run {
        id: was.run_id.clone(),
        key,
        label: was.label.clone(),
        instance: was.instance.clone(),
        exe: was.exe.clone(),
        args: was.args.clone(),
        env: BTreeMap::new(),
        started_ms: was.started_ms,
        ended_ms: None,
        started_ft: filetime_of(Duration::from_millis(was.started_ms)),
        job: None,
        procs,
        target: was
            .target_process
            .clone()
            .map(|name| Target::new(name, was.linger_ms.map(Duration::from_millis))),
        output: None,
        debug_output: Arc::new(Mutex::new(Ring::default())),
        crash: was.crash.clone(),
        last_frame: None,
        logs: Vec::new(),
        past_logs: was.evidence.clone().unwrap_or_default().logs,
        warnings: was.warnings.clone(),
        origin: was.origin.clone().unwrap_or_default(),
        keep,
        ending: None,
        result: None,
        result_note: None,
        output_file: None,
        recorded: Vec::new(),
        debug_children: false,
    };
    let note = "The agent was restarted while it ran: only the processes it had then are followed, and its earlier output is gone";
    if !run.warnings.iter().any(|w| w == note) {
        run.warnings.push(note.into());
    }
    run.record();
    reg.runs.push(run);
}

/// Watches every later process of the run for crashes too. A launch that
/// attached the crash monitor after starting (because the shim had to be
/// injected first) would otherwise miss the processes its launcher starts,
/// such as a game started by its launcher.
pub fn debug_children(run_id: &str) -> Result<()> {
    registry().get(run_id)?.debug_children = true;
    Ok(())
}

/// Remembers where the run's log files ended before it was launched, so its
/// output holds only the lines this run wrote.
pub fn set_log_marks(run_id: &str, marks: Vec<crate::profile::LogMark>) -> Result<()> {
    let mut reg = registry();
    let run = reg.get(run_id)?;
    run.logs = marks;
    run.refresh();
    run.close_logs();
    run.record();
    Ok(())
}

/// Whether the run keeps files of that kind.
pub fn keeps(run_id: &str, what: Keep) -> bool {
    registry()
        .get(run_id)
        .is_ok_and(|run| run.keep.contains(&what))
}

/// Adds a warning to a run, if the agent still has it.
pub fn warn(run_id: &str, text: String) {
    if let Ok(run) = registry().get(run_id)
        && !run.warnings.contains(&text)
    {
        run.warnings.push(text);
    }
}

/// Forgets the runs deleted from the history.
pub fn forget(run_ids: &[String]) {
    registry()
        .runs
        .retain(|r| r.result.is_none() || !run_ids.contains(&r.id));
}

/// Writes down that the agent is told to end with these runs still going.
/// Whatever happens to them next, nobody will see it.
pub fn leaving() {
    for run in &mut registry().runs {
        run.refresh();
        if run.result.is_none() && run.running() {
            run.result_note = Some(
                "The agent was told to shut down while it ran, so nobody saw how it ended".into(),
            );
            run.record();
        }
    }
}

/// Finds the runs that ended without their job saying so: those with
/// processes outside it, and those taken back from an earlier agent. Also
/// writes down which processes run, so that a later agent can find them.
pub fn settle_ended() {
    let mut reg = registry();
    let mut ended = Vec::new();
    for run in reg.runs.iter_mut().filter(|r| r.result.is_none()) {
        run.refresh();
        if !run.over() {
            run.end_leftovers();
            let mut now: Vec<u32> = run.alive().into_keys().collect();
            now.sort_unstable();
            if now != run.recorded {
                run.record();
            }
            continue;
        }
        let quiet = now_ms().saturating_sub(run.ended_ms.unwrap_or(0));
        if quiet < QUIET.as_millis() as u64 {
            continue;
        }
        let crash = run
            .procs
            .iter()
            .filter(|_| !run.crash.as_ref().is_some_and(knows_exception))
            .find_map(|p| {
                let code = p
                    .exit_code
                    .filter(|&c| crate::crash::is_crash_exit_code(c))?;
                Some((p.pid, p.name.clone(), code))
            });
        if crash.is_none() {
            run.settle();
        }
        ended.push((run.id.clone(), crash));
    }
    drop(reg);
    for (run_id, crash) in ended {
        if let Some((pid, name, code)) = crash {
            let frame = keep_last_frame(&run_id, &pids_of(&run_id));
            let report = crate::crash::report_from_exit_code(pid, name, code, frame);
            record_crash(&run_id, report);
        }
        let mut reg = registry();
        let Ok(run) = reg.get(&run_id) else { continue };
        run.settle();
        // The job of the others told it when its processes ended.
        let event = run.job.is_none().then(|| {
            let first = run.procs.first();
            crate::events::EventBody::RunEnded {
                run_id,
                run_label: run.label.clone(),
                process_name: first.map(|p| p.name.clone()),
                exit_code: first.and_then(|p| p.exit_code),
            }
        });
        drop(reg);
        if let Some(event) = event {
            crate::events::publish(event);
        }
    }
}

/// Keeps the last image of a run that failed, and says where it is.
fn keep_last_frame(run_id: &str, pids: &[u32]) -> Option<String> {
    let frame = crate::crash::capture_last_frame(run_id, pids)?;
    let path = frame.saved_path.clone();
    record_last_frame(run_id, frame);
    path
}

fn knows_exception(crash: &crate::crash::CrashReport) -> bool {
    crash.source != crate::crash::SOURCE_REPORTING
}

/// Writes the crash down when Windows is still reporting a failure of one of
/// `pids`, before vink ends them and hides it.
fn note_failure(run_id: &str, pids: &[u32]) {
    let known = registry().get(run_id).is_ok_and(|r| r.crash.is_some());
    if known {
        return;
    }
    if let Some(pid) = crate::crash::being_reported(pids) {
        let frame = keep_last_frame(run_id, pids);
        let name = crate::process::process_name_for_pid(pid);
        record_crash(run_id, crate::crash::report_from_windows(pid, name, frame));
    }
}

/// Runs `kill`, which ends processes of `pids` and returns which ones, and
/// remembers that it ended the runs they belong to.
pub fn killing(pids: &[u32], kill: impl FnOnce() -> Vec<u32>) -> Vec<u32> {
    let mut runs = Vec::new();
    for run in &mut registry().runs {
        let live = live_pids(run);
        if !live.iter().any(|p| pids.contains(p)) {
            continue;
        }
        let launched = run.procs.first().is_some_and(|p| pids.contains(&p.pid));
        // Killing one of its helpers does not end a run.
        if launched || live.iter().all(|p| pids.contains(p)) {
            run.ending = Some(RunResult::Killed);
        }
        runs.push((run.id.clone(), live));
    }
    for (run_id, live) in &runs {
        note_failure(run_id, live);
    }
    let killed = kill();
    for (run_id, live) in &runs {
        if !live.iter().any(|p| killed.contains(p))
            && let Ok(run) = registry().get(run_id)
        {
            run.ending = None;
        }
    }
    killed
}

/// Says which process the run was launched for, once the launch is done
/// waiting for it: until then, a launcher may still be handing over to it.
pub fn set_target(run_id: &str, name: &str, linger: Option<Duration>) -> Result<()> {
    let mut reg = registry();
    let run = reg.get(run_id)?;
    run.target = Some(Target::new(name.to_string(), linger));
    run.record();
    Ok(())
}

/// Links `pid` (the window a launch waited for) to the run. Returns how it
/// belongs to the run, or `None` with a warning when it was running before
/// the launch.
pub fn adopt(run_id: &str, pid: u32) -> Option<Ownership> {
    // Taking a process of another run would make stopping this one close it.
    if let Some((owner, label)) = other_owner(run_id, pid) {
        let mut reg = registry();
        let run = reg.get(run_id).ok()?;
        run.warnings.push(format!(
            "pid {pid} belongs to {}; it is not part of this run",
            describe(&owner, label.as_deref())
        ));
        return None;
    }
    let mut reg = registry();
    let run = reg.get(run_id).ok()?;
    let in_job = run.job.as_ref().is_some_and(|job| unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let h = Handle(h);
        let mut result = BOOL(0);
        IsProcessInJob(h.0, Some(job.0), &mut result).is_ok() && result.as_bool()
    });
    if in_job {
        run.track(pid, Ownership::Job);
        return Some(Ownership::Job);
    }
    let same_session = crate::process::process_session_id(pid)
        .is_some_and(|s| s == crate::setup::current_session_id());
    // FILETIME ticks are 100 ns; allow clock granularity.
    let started_after = process_start(pid).is_some_and(|t| t + 10_000_000 >= run.started_ft);
    if same_session && started_after {
        run.track(pid, Ownership::Inferred);
        run.warnings.push(format!(
            "pid {pid} started outside the run's job (a launcher handed it off); it is linked to the run by session and start time, so vink cannot prove it owns it"
        ));
        Some(Ownership::Inferred)
    } else {
        run.warnings.push(format!(
            "pid {pid} was already running before this launch; it is not part of the run"
        ));
        None
    }
}

/// Working set in MB and processor time in ms of a process.
fn usage(process: HANDLE) -> (Option<f64>, Option<u64>) {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    let mut mem = PROCESS_MEMORY_COUNTERS {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    let memory = unsafe { GetProcessMemoryInfo(process, &mut mem, mem.cb) }
        .ok()
        .map(|_| (mem.WorkingSetSize as f64 / 1_048_576.0 * 10.0).round() / 10.0);
    let (mut created, mut exited, mut kernel, mut user) = Default::default();
    let cpu =
        unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) }
            .ok()
            .map(|_| {
                let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
                (t(kernel) + t(user)) / 10_000
            });
    (memory, cpu)
}

fn populate_windows(info: &mut RunInfo) {
    info.controller = info.running.then(|| {
        let place = crate::turns::place_of_run(&info.run_id);
        crate::turns::controller_of(&place, 0).0
    });
    if !info.running || info.crash.is_some() {
        return;
    }
    let live: Vec<u32> = info
        .processes
        .iter()
        .filter(|p| p.running)
        .map(|p| p.pid)
        .collect();
    let hung = crate::crash::hung_windows_for_pids(&live);
    info.hung = !hung.is_empty();
    info.hung_windows = hung;
    info.covered_by = crate::cover::covering_windows(&live);
    info.own_input = live
        .iter()
        .filter_map(|&pid| crate::app_input::report(pid))
        .collect();
}

pub fn info(run_id: &str) -> Result<RunInfo> {
    let mut info = registry().get(run_id)?.info();
    populate_windows(&mut info);
    Ok(info)
}

/// Whether some process of the run is still running.
pub fn is_running(run_id: &str) -> bool {
    registry().get(run_id).is_ok_and(|run| {
        run.refresh();
        run.running() || !run.job_pids().is_empty()
    })
}

/// Every run, or those with `label`, newest last.
pub fn list(label: Option<&str>) -> Vec<RunInfo> {
    let mut infos: Vec<RunInfo> = registry()
        .runs
        .iter_mut()
        .filter(|r| label.is_none_or(|l| r.label.as_deref() == Some(l)))
        .map(Run::info)
        .collect();
    for info in &mut infos {
        populate_windows(info);
    }
    infos
}

/// Newest run id matching `label` (or newest overall when `label` is `None`).
pub fn newest_run_id(label: Option<&str>) -> Option<String> {
    registry()
        .runs
        .iter()
        .rev()
        .find(|r| label.is_none_or(|l| r.label.as_deref() == Some(l)))
        .map(|r| r.id.clone())
}

/// All PIDs ever associated with `run_id` (launched, job descendants, inferred).
pub fn pids_of(run_id: &str) -> Vec<u32> {
    let mut reg = registry();
    let Ok(run) = reg.get(run_id) else {
        return Vec::new();
    };
    for pid in run.job_pids() {
        run.track(pid, Ownership::Job);
    }
    run.procs.iter().map(|p| p.pid).collect()
}

/// Live PIDs belonging to `run_id` (its job's processes plus inferred ones).
/// Fails when `run_id` is unknown to this agent.
pub fn run_pids(run_id: &str) -> Result<Vec<u32>> {
    let mut reg = registry();
    let run = reg.get(run_id)?;
    let job_pids = run.job_pids();
    for &pid in &job_pids {
        run.track(pid, Ownership::Job);
    }
    run.refresh();
    let mut pids: Vec<u32> = run
        .procs
        .iter()
        .filter(|p| p.running() || job_pids.contains(&p.pid))
        .map(|p| p.pid)
        .collect();
    pids.sort_unstable();
    pids.dedup();
    Ok(pids)
}

/// `(run_id, label, live_pids)` for every run that still has live processes.
pub fn live_runs_pids() -> Vec<(String, Option<String>, Vec<u32>)> {
    let mut reg = registry();
    let mut out = Vec::new();
    for run in &mut reg.runs {
        let pids = live_pids(run);
        if !pids.is_empty() {
            out.push((run.id.clone(), run.label.clone(), pids));
        }
    }
    out
}

/// How long an ended run lived in milliseconds, using the kernel process
/// creation/exit timestamps when available and falling back to wall clock.
pub fn duration_ms(run_id: &str) -> Option<u64> {
    let mut reg = registry();
    let run = reg.get(run_id).ok()?;
    run.refresh();
    if run.running() {
        return None;
    }
    let ft = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    let mut min_created = u64::MAX;
    let mut max_exited = 0u64;
    for p in &run.procs {
        if let Some(h) = &p.handle {
            let (mut created, mut exited, mut kernel, mut user) = Default::default();
            if unsafe { GetProcessTimes(h.0, &mut created, &mut exited, &mut kernel, &mut user) }
                .is_ok()
            {
                let c = ft(created);
                let e = ft(exited);
                if c > 0 && e >= c {
                    min_created = min_created.min(c);
                    max_exited = max_exited.max(e);
                }
            }
        }
    }
    if min_created < u64::MAX && max_exited >= min_created {
        return Some((max_exited - min_created) / 10_000);
    }
    run.ended_ms.map(|e| e.saturating_sub(run.started_ms))
}

/// Run id owning `pid` (newest matching run).
pub fn run_id_for_pid(pid: u32) -> Option<String> {
    run_for_pid(pid).map(|(id, _)| id)
}

/// The live run other than `run_id` that owns `pid`, with its label.
pub fn other_owner(run_id: &str, pid: u32) -> Option<(String, Option<String>)> {
    let mut reg = registry();
    reg.runs
        .iter_mut()
        .filter(|r| r.id != run_id && r.running())
        .find(|r| {
            r.job_pids().contains(&pid) || r.procs.iter().any(|p| p.pid == pid && p.running())
        })
        .map(|r| (r.id.clone(), r.label.clone()))
}

/// A run as messages name it: its label, when it has one, and its id.
pub fn describe(run_id: &str, label: Option<&str>) -> String {
    match label {
        Some(label) => format!("{label} ({run_id})"),
        None => format!("run {run_id}"),
    }
}

/// `(run_id, label)` of the newest live run owning `pid` (falling back to any
/// tracked run that recorded `pid` if none is still live).
pub fn run_for_pid(pid: u32) -> Option<(String, Option<String>)> {
    let mut reg = registry();
    // Refresh running runs' jobs so a brand-new child window is attributed
    // before its MSG_NEW_PROCESS event arrives.
    for r in reg.runs.iter_mut().rev() {
        if r.running() {
            let job_pids = r.job_pids();
            if job_pids.contains(&pid) {
                r.track(pid, Ownership::Job);
                return Some((r.id.clone(), r.label.clone()));
            }
            if r.procs.iter().any(|p| p.pid == pid && p.running()) {
                return Some((r.id.clone(), r.label.clone()));
            }
        }
    }
    reg.runs
        .iter()
        .rev()
        .find(|r| r.procs.iter().any(|p| p.pid == pid))
        .map(|r| (r.id.clone(), r.label.clone()))
}

/// Map from live PID to `(run_id, label)` across all running runs. Newest run
/// wins when Windows reuses a PID.
pub fn pid_run_map() -> HashMap<u32, (String, Option<String>)> {
    let mut reg = registry();
    let mut map = HashMap::new();
    for r in &mut reg.runs {
        let job_pids = r.job_pids();
        for &pid in &job_pids {
            r.track(pid, Ownership::Job);
        }
        r.refresh();
        if !r.running() && job_pids.is_empty() {
            continue;
        }
        for p in &r.procs {
            if p.running() || job_pids.contains(&p.pid) {
                map.insert(p.pid, (r.id.clone(), r.label.clone()));
            }
        }
    }
    map
}

/// Stores a crash report on `run_id` (keeping a debugger report over a fallback
/// exit-code report) and publishes a `process_crashed` event.
pub fn record_crash(run_id: &str, mut report: crate::crash::CrashReport) {
    let (label, should_publish) = {
        let mut reg = registry();
        let Ok(run) = reg.get(run_id) else {
            return;
        };
        let known = run.crash.as_ref();
        let publish = known.is_none_or(|c| c.source != "debugger" && report.source == "debugger");
        // The exception of a crash that was known without it.
        let complete = known.is_some_and(|c| !knows_exception(c)) && knows_exception(&report);
        if publish || complete {
            let frame = known.and_then(|c| c.last_frame_path.clone());
            report.last_frame_path = report.last_frame_path.or(frame);
            run.crash = Some(report.clone());
            if run.result.is_some() {
                (run.result, run.result_note) = (Some(RunResult::Crashed), None);
            }
            run.record();
        }
        (run.label.clone(), publish)
    };
    if should_publish {
        crate::events::publish(crate::events::EventBody::ProcessCrashed {
            run_id,
            run_label: label,
            pid: report.pid,
            process_name: report.process_name,
            exception_code: report.exception_code,
            exception_name: report.exception_name,
            location: report.location,
            minidump_path: report.minidump_path,
            last_frame_path: report.last_frame_path,
            summary: report.summary,
        });
    }
}

/// Stores the last captured frame before a crash for `run_id`.
pub fn record_last_frame(run_id: &str, frame: crate::crash::StoredFrame) {
    let mut reg = registry();
    if let Ok(run) = reg.get(run_id)
        && run.last_frame.is_none()
    {
        run.last_frame = Some(frame);
    }
}

/// Returns the stored pre-crash frame for `run_id`, if any.
pub fn last_frame(run_id: &str) -> Option<crate::crash::StoredFrame> {
    registry().get(run_id).ok()?.last_frame.clone()
}

/// Appends an `OutputDebugString` message emitted by `pid` to the owning run's
/// `debug_output` ring buffer.
pub fn push_debug_output(pid: u32, text: &str) {
    let trimmed = text.trim_end_matches(['\r', '\n', '\0']);
    if trimmed.is_empty() {
        return;
    }
    let ring = {
        let mut reg = registry();
        // Refresh job pids of running runs in case a new child emitted debug
        // output before MSG_NEW_PROCESS was processed.
        for r in reg.runs.iter_mut().rev() {
            if r.procs.iter().any(|p| p.pid == pid) {
                return push_line(&r.debug_output, trimmed);
            }
        }
        let mut found = None;
        for r in reg.runs.iter_mut().rev() {
            if r.running() && r.job_pids().contains(&pid) {
                r.track(pid, Ownership::Job);
                found = Some(r.debug_output.clone());
                break;
            }
        }
        found
    };
    if let Some(ring) = ring {
        push_line(&ring, trimmed);
    }
}

fn push_line(ring: &Mutex<Ring>, line: &str) {
    let mut guard = ring.lock().unwrap_or_else(|e| e.into_inner());
    guard.push(line.as_bytes());
    guard.push(b"\n");
}

/// Ids of the running runs with `label`.
pub fn running_with_label(label: &str) -> Vec<String> {
    registry()
        .runs
        .iter_mut()
        .filter(|r| r.label.as_deref() == Some(label))
        .filter_map(|r| {
            r.refresh();
            r.running().then(|| r.id.clone())
        })
        .collect()
}

pub fn output(run_id: &str, tail_lines: usize) -> Result<RunOutput> {
    let out = output_best_effort(run_id, tail_lines)?;
    if !out.output_captured && out.logs.is_empty() && out.debug_output.is_empty() {
        bail!(
            "Run {run_id} was launched without capture_output and without log files, and emitted no OutputDebugString output"
        );
    }
    Ok(out)
}

/// Non-failing version of `output` used by `health` when a run has no captured
/// streams or log files yet.
pub fn output_best_effort(run_id: &str, tail_lines: usize) -> Result<RunOutput> {
    let mut reg = registry();
    let run = reg.get(run_id)?;
    run.refresh();
    run.close_logs();
    let (output, debug_output, marks) = (
        run.output.clone(),
        run.debug_output.clone(),
        run.logs.clone(),
    );
    drop(reg);
    Ok(written(
        run_id,
        output.as_deref(),
        &debug_output,
        &marks,
        tail_lines,
    ))
}

/// What a wait for a log line found.
#[derive(Debug, Clone, Default, Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct WaitLogResult {
    /// The line came before the timeout.
    pub met: bool,
    pub elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    /// The log file it is in, or `stdout`, `stderr` or `debug_output`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// What a run writes from some moment on.
pub struct LogWatch {
    run_id: String,
    files: Vec<crate::profile::LogMark>,
    /// Each stream, its name and how much it had then.
    streams: Vec<(&'static str, Stream, u64)>,
    captured: bool,
}

enum Stream {
    Stdout(Arc<Output>),
    Stderr(Arc<Output>),
    Debug(Arc<Mutex<Ring>>),
}

impl Stream {
    fn ring(&self) -> MutexGuard<'_, Ring> {
        let ring = match self {
            Self::Stdout(output) => &output.stdout,
            Self::Stderr(output) => &output.stderr,
            Self::Debug(ring) => ring,
        };
        ring.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl LogWatch {
    pub fn new(run_id: &str, since: LogsFrom) -> Result<Self> {
        let mut reg = registry();
        let run = reg.get(run_id)?;
        let mut streams = vec![("debug_output", Stream::Debug(run.debug_output.clone()))];
        if let Some(output) = &run.output {
            streams.push(("stdout", Stream::Stdout(output.clone())));
            streams.push(("stderr", Stream::Stderr(output.clone())));
        }
        let marks = run.logs.clone();
        let captured = run.output.is_some();
        drop(reg);
        let whole = since == LogsFrom::Run;
        Ok(Self {
            run_id: run_id.into(),
            files: match whole {
                true => marks,
                false => marks
                    .iter()
                    .map(|m| crate::profile::LogMark::now(&m.path))
                    .collect(),
            },
            streams: streams
                .into_iter()
                .map(|(name, stream)| {
                    let had = stream.ring().total;
                    (name, stream, if whole { 0 } else { had })
                })
                .collect(),
            captured,
        })
    }

    /// The first line with `text` in it, in any case, and where it is.
    fn find(&self, text: &str) -> Option<(String, String)> {
        let text = text.to_lowercase();
        let has = |line: &str| line.to_lowercase().contains(&text);
        let in_files = self.files.iter().find_map(|mark| {
            let lines = crate::profile::lines_since_mark(mark, usize::MAX).lines;
            Some((lines.into_iter().find(|l| has(l))?, mark.path.clone()))
        });
        in_files.or_else(|| {
            self.streams.iter().find_map(|(name, stream, from)| {
                let new = stream.ring().since(*from);
                Some((new.lines().find(|l| has(l))?.to_string(), name.to_string()))
            })
        })
    }

    pub fn wait(&self, text: &str, timeout: Duration) -> Result<WaitLogResult> {
        const POLL: Duration = Duration::from_millis(100);
        let started = Instant::now();
        let elapsed = || started.elapsed().as_millis() as u64;
        loop {
            // Asked before looking, so that its last lines are not missed.
            let running = registry().get(&self.run_id).is_ok_and(|run| {
                run.refresh();
                run.running()
            });
            if let Some((line, source)) = self.find(text) {
                return Ok(WaitLogResult {
                    met: true,
                    elapsed_ms: elapsed(),
                    line: Some(line),
                    source: Some(source),
                    note: None,
                });
            }
            let left = timeout.saturating_sub(started.elapsed());
            if !running || left.is_zero() {
                return Ok(WaitLogResult {
                    elapsed_ms: elapsed(),
                    note: Some(self.why_not(text, running, timeout)),
                    ..Default::default()
                });
            }
            crate::turns::pause(left.min(POLL))?;
        }
    }

    fn why_not(&self, text: &str, running: bool, timeout: Duration) -> String {
        let mut note = match running {
            true => format!(
                "No line with '{text}' came within {} ms",
                timeout.as_millis()
            ),
            false => format!("Run {} ended without a line with '{text}'", self.run_id),
        };
        let whole = Self::new(&self.run_id, LogsFrom::Run).ok();
        let silent = whole.as_ref().is_none_or(|w| w.find("").is_none());
        if self.files.is_empty() && !self.captured && silent {
            note.push_str(". The run has no log files and its output was not captured: name them in [logs] of the profile, or launch it with --log-file or --capture-output");
        } else if let Some(whole) = whole
            && let Some((_, source)) = whole.find(text)
        {
            note.push_str(&format!(
                ". There is one in {source} from before: pass since = run to accept it"
            ));
        }
        note
    }
}

/// The last `tail_lines` of everything a run wrote.
fn written(
    run_id: &str,
    output: Option<&Output>,
    debug_output: &Mutex<Ring>,
    marks: &[crate::profile::LogMark],
    tail_lines: usize,
) -> RunOutput {
    let (dbg_lines, dbg_dropped) = {
        let dbg = debug_output.lock().unwrap_or_else(|e| e.into_inner());
        (dbg.tail(tail_lines), dbg.dropped)
    };
    let mut res = RunOutput {
        run_id: run_id.to_string(),
        output_captured: output.is_some(),
        debug_output: dbg_lines,
        truncated: dbg_dropped,
        logs: marks
            .iter()
            .map(|m| crate::profile::lines_since_mark(m, tail_lines))
            .collect(),
        ..Default::default()
    };
    if let Some(out) = output {
        let stdout = out.stdout.lock().unwrap_or_else(|e| e.into_inner());
        let stderr = out.stderr.lock().unwrap_or_else(|e| e.into_inner());
        res.stdout = stdout.tail(tail_lines);
        res.stderr = stderr.tail(tail_lines);
        res.truncated = res.truncated || stdout.dropped || stderr.dropped;
    }
    res
}

/// Exit code of `pid` when a run launched it: known even after the process
/// is gone. `None` when no run knows the pid.
pub fn exit_code_of(pid: u32) -> Option<Option<u32>> {
    let mut reg = registry();
    let p = reg.runs.iter_mut().rev().find_map(|r| r.proc_mut(pid))?;
    p.refresh();
    Some(p.exit_code)
}

/// Live pids of the run: its job's processes and the inferred ones.
fn live_pids(run: &mut Run) -> Vec<u32> {
    for pid in run.job_pids() {
        run.track(pid, Ownership::Job);
    }
    run.refresh();
    run.procs
        .iter()
        .filter(|p| p.running())
        .map(|p| p.pid)
        .collect()
}

fn close_windows_of(pids: &[u32]) -> usize {
    struct Ctx<'a> {
        pids: &'a [u32],
        posted: usize,
    }
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if ctx.pids.contains(&pid)
            && unsafe { IsWindowVisible(hwnd) }.as_bool()
            && unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_ok()
        {
            ctx.posted += 1;
        }
        BOOL(1)
    }
    let mut ctx = Ctx { pids, posted: 0 };
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.posted
}

/// Stops a run: with `grace`, asks its windows to close and waits up to
/// that long, then terminates whatever is left (the job and the inferred
/// processes). Never touches a process outside the run.
pub fn stop(run_id: &str, grace: Duration) -> Result<StopResult> {
    end(run_id, grace, RunResult::Stopped)
}

/// `stop` without asking first, for a `kill` request.
pub fn kill(run_id: &str) -> Result<StopResult> {
    end(run_id, Duration::ZERO, RunResult::Killed)
}

fn end(run_id: &str, grace: Duration, how: RunResult) -> Result<StopResult> {
    let before = {
        let mut reg = registry();
        let run = reg.get(run_id)?;
        let before = live_pids(run);
        if !before.is_empty() {
            run.ending = Some(how);
        }
        before
    };
    let mut result = StopResult {
        run_id: run_id.to_string(),
        ..Default::default()
    };
    if before.is_empty() {
        return Ok(result);
    }
    note_failure(run_id, &before);
    if !grace.is_zero() && close_windows_of(&before) > 0 {
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
            let mut reg = registry();
            if live_pids(reg.get(run_id)?).is_empty() {
                break;
            }
        }
        // It may have failed while it closed.
        note_failure(run_id, &before);
    }
    let mut reg = registry();
    let run = reg.get(run_id)?;
    let left = live_pids(run);
    result.closed = before
        .iter()
        .copied()
        .filter(|p| !left.contains(p))
        .collect();
    if left.is_empty() {
        return Ok(result);
    }
    if let Some(job) = &run.job {
        let _ = unsafe { TerminateJobObject(job.0, TERMINATED_EXIT_CODE) };
    }
    // A run taken back from an earlier agent has no job to end.
    let without_job = run.job.is_none();
    for p in run.procs.iter().filter(|p| left.contains(&p.pid)) {
        if (p.ownership == Ownership::Inferred || without_job)
            && let Some(h) = &p.handle
        {
            let _ = unsafe { TerminateProcess(h.0, TERMINATED_EXIT_CODE) };
        }
    }
    // Termination is asynchronous; give the processes a moment to go.
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut still = left.clone();
    while !still.is_empty() && Instant::now() < deadline {
        drop(reg);
        std::thread::sleep(Duration::from_millis(50));
        reg = registry();
        still = live_pids(reg.get(run_id)?);
    }
    result.terminated = left
        .iter()
        .copied()
        .filter(|p| !still.contains(p))
        .collect();
    if !still.is_empty() {
        reg.get(run_id)?.ending = None;
        result.warnings.push(format!(
            "Processes {still:?} did not exit after being terminated"
        ));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rings_keep_the_newest_bytes_and_whole_lines() {
        let mut r = Ring::default();
        r.push(b"one\ntwo\nthree\n");
        assert_eq!(r.tail(2), ["two", "three"]);
        assert_eq!(r.tail(10), ["one", "two", "three"]);
        assert!(!r.dropped);
        r.push(&vec![b'x'; OUTPUT_CAP]);
        assert_eq!(r.bytes.len(), OUTPUT_CAP);
        assert!(r.dropped);
    }

    #[test]
    fn a_run_never_takes_a_process_of_another_run() {
        use std::os::windows::io::IntoRawHandle;
        let start = |label: &str| {
            let child = std::process::Command::new("ping")
                .args(["-n", "60", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let pid = child.id();
            let id = register(NewProcess {
                process: HANDLE(child.into_raw_handle()),
                pid,
                exe: "ping",
                args: &[],
                env: &BTreeMap::new(),
                label: Some(label.into()),
                instance: None,
                output: None,
                started_ft: launch_time(),
                origin: Default::default(),
                keep: Vec::new(),
            });
            (id, pid)
        };
        let (first, first_pid) = start("app");
        let (second, second_pid) = start("app@b");

        // The first copy opened a window for the second one, right after
        // starting: its start time alone does not tell them apart.
        let adopted = adopt(&second, first_pid);
        let pids = run_pids(&second).unwrap();
        let warnings = info(&second).unwrap().warnings;
        stop(&second, Duration::ZERO).unwrap();
        let first_alive = info(&first).unwrap().running;
        stop(&first, Duration::ZERO).unwrap();

        assert_eq!(adopted, None);
        assert_eq!(pids, [second_pid]);
        assert!(
            warnings
                .iter()
                .any(|w| w.contains(&format!("app ({first})"))),
            "{warnings:?}"
        );
        assert!(first_alive, "stopping one copy closed the other");
    }

    /// A program that runs until it is ended, as the first process of a run.
    fn start_run(program: &str, args: &[&str]) -> (String, u32) {
        use std::os::windows::io::IntoRawHandle;
        let child = std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let id = register(NewProcess {
            process: HANDLE(child.into_raw_handle()),
            pid,
            exe: program,
            args: &[],
            env: &BTreeMap::new(),
            label: None,
            instance: None,
            output: None,
            started_ft: launch_time(),
            origin: Default::default(),
            keep: Vec::new(),
        });
        (id, pid)
    }

    #[test]
    fn a_run_ends_with_its_target_when_asked_to() {
        const HELPER: [&str; 3] = ["/t", "60", "VinkTestNeverSent"];
        let end_leftovers = |id: &str| registry().get(id).unwrap().end_leftovers();
        let wait = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done() {
                assert!(Instant::now() < deadline, "{what}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let linger = Duration::from_millis(300);
        for ends in [false, true] {
            // `waitfor` is what the app leaves behind: a launcher at first.
            let (id, _) = start_run("waitfor", &HELPER);
            set_target(&id, "PING", ends.then_some(linger)).unwrap();
            std::thread::sleep(linger * 2);
            end_leftovers(&id);
            let before = info(&id).unwrap();

            let mut ping = std::process::Command::new("ping")
                .args(["-n", "60", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            adopt(&id, ping.id()).expect("it started after the run");
            let with_target = info(&id).unwrap();
            ping.kill().unwrap();
            ping.wait().unwrap();
            wait("the target is not gone", &|| info(&id).unwrap().target_gone);
            end_leftovers(&id);
            let just_after = info(&id).unwrap();
            std::thread::sleep(linger * 2);
            end_leftovers(&id);
            if ends {
                wait("the rest goes on", &|| !info(&id).unwrap().running);
            }
            let last = info(&id).unwrap();
            stop(&id, Duration::ZERO).unwrap();

            assert!(before.running && !before.target_gone, "not started yet");
            assert!(with_target.running && !with_target.target_gone);
            assert!(just_after.running && just_after.target_gone);
            assert_eq!(last.running, !ends);
            assert_eq!(last.target_gone, !ends);
            let said = last.warnings.iter().any(|w| w.contains("waitfor"));
            assert_eq!(said, ends, "{:?}", last.warnings);
        }
    }

    #[test]
    fn a_process_the_job_still_lists_after_its_end_is_not_added_again() {
        let (id, _) = start_run("waitfor", &["/t", "60", "VinkTestListedTwice"]);
        let mut app = std::process::Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = app.id();
        adopt(&id, pid).expect("it started after the run");
        app.kill().unwrap();
        app.wait().unwrap();
        // What each question about the run does while the job lists it.
        for _ in 0..3 {
            info(&id).unwrap();
            registry().get(&id).unwrap().track(pid, Ownership::Job);
        }
        let after = info(&id).unwrap();
        stop(&id, Duration::ZERO).unwrap();

        let entries: Vec<_> = after.processes.iter().filter(|p| p.pid == pid).collect();
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert!(!entries[0].name.is_empty() && !entries[0].running);
    }

    #[test]
    fn a_wait_for_a_log_line_starts_when_its_plan_does() {
        let log = std::env::temp_dir().join(format!("vink-wait-log-{}.txt", std::process::id()));
        let path = log.display().to_string();
        std::fs::write(&log, "before the run\n").unwrap();
        let write = |line: &str| {
            use std::io::Write;
            let mut file = std::fs::File::options().append(true).open(&log).unwrap();
            writeln!(file, "{line}").unwrap();
        };
        let (id, pid) = start_run("waitfor", &["/t", "60", "VinkTestNeverSentEither"]);
        set_log_marks(&id, vec![crate::profile::LogMark::now(&path)]).unwrap();
        write("Menu READY");
        let (short, long) = (Duration::from_millis(150), Duration::from_secs(5));
        let watch = |since| LogWatch::new(&id, since).unwrap();

        let old = watch(LogsFrom::Plan).wait("ready", short).unwrap();
        let whole = watch(LogsFrom::Run).wait("ready", long).unwrap();
        let earlier = watch(LogsFrom::Run).wait("before the run", short).unwrap();
        // It comes between the start of the plan and the step that waits.
        let started = watch(LogsFrom::Plan);
        write("level READY");
        let new = started.wait("ready", long).unwrap();
        let debug = watch(LogsFrom::Plan);
        push_debug_output(pid, "loaded");
        let debug = debug.wait("loaded", long).unwrap();
        set_log_marks(&id, Vec::new()).unwrap();
        let wrote = watch(LogsFrom::Plan).wait("ready", short).unwrap();
        let unwritten = watch(LogsFrom::Plan);
        stop(&id, Duration::ZERO).unwrap();
        let ended = unwritten.wait("ready", long).unwrap();
        std::fs::remove_file(&log).unwrap();

        assert!(!old.met);
        assert!(old.note.unwrap().contains("since = run"));
        assert_eq!(whole.line.as_deref(), Some("Menu READY"));
        assert_eq!(whole.source.as_deref(), Some(path.as_str()));
        assert!(!earlier.met, "that line is not of this run");
        assert_eq!(new.line.as_deref(), Some("level READY"));
        assert_eq!(debug.source.as_deref(), Some("debug_output"));
        let note = wrote.note.unwrap();
        assert!(
            !note.contains("not captured"),
            "it wrote debug output: {note}"
        );
        assert!(!ended.met && ended.elapsed_ms < 1_000);
        assert!(ended.note.unwrap().contains("ended"));
    }

    #[test]
    fn a_ring_gives_what_came_after_a_position() {
        let mut r = Ring::default();
        r.push(b"one\n");
        let from = r.total;
        assert_eq!(r.since(from), "");
        r.push(b"two\n");
        assert_eq!(r.since(from), "two\n");
        assert_eq!(r.since(0), "one\ntwo\n");
        r.push(&vec![b'x'; OUTPUT_CAP - 2]);
        assert!(r.since(from).starts_with("o\nx"), "the start was dropped");
    }

    /// Set for the copy of this test binary that plays the launched app.
    const BREAKAWAY_ROLE: &str = "VINK_TEST_BREAKAWAY";
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

    /// Not a test on its own: the app `breakaway_children_stay_in_the_run`
    /// launches. Starts a long-lived child outside its job.
    #[test]
    fn breakaway_parent() {
        use std::os::windows::process::CommandExt;
        if std::env::var_os(BREAKAWAY_ROLE).is_none() {
            return;
        }
        // The test closes stdin once this process is in the run's job.
        let _ = std::io::read_to_string(std::io::stdin());
        let child = std::process::Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .creation_flags(CREATE_BREAKAWAY_FROM_JOB)
            .spawn();
        std::process::exit(if child.is_ok() { 0 } else { 5 });
    }

    #[test]
    fn breakaway_children_stay_in_the_run() {
        use std::os::windows::io::IntoRawHandle;
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "runs::tests::breakaway_parent"])
            .env(BREAKAWAY_ROLE, "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let in_job = child.stdin.take();
        let id = register(NewProcess {
            process: HANDLE(child.into_raw_handle()),
            pid,
            exe: "breakaway_parent",
            args: &[],
            env: &BTreeMap::new(),
            label: None,
            instance: None,
            output: None,
            started_ft: launch_time(),
            origin: Default::default(),
            keep: Vec::new(),
        });
        drop(in_job);
        let deadline = Instant::now() + Duration::from_secs(20);
        let parent_exit = loop {
            if let Some(code) = info(&id).unwrap().exit_code {
                break code;
            }
            assert!(Instant::now() < deadline, "the parent never exited");
            std::thread::sleep(Duration::from_millis(50));
        };
        pids_of(&id); // reads the job's processes now, not at the next event
        let run = info(&id).unwrap();
        let stopped = stop(&id, Duration::ZERO).unwrap();

        assert_eq!(parent_exit, 0, "the child was refused: {:?}", run.warnings);
        let ping = run
            .processes
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case("ping.exe"))
            .unwrap_or_else(|| panic!("the run lost its child: {:?}", run.processes));
        assert!(ping.running);
        assert_eq!(ping.ownership, Ownership::Job);
        assert!(stopped.terminated.contains(&ping.pid));
    }

    #[test]
    fn run_ids_start_with_the_time_and_are_never_taken() {
        assert_eq!(base36(0), "0");
        assert_eq!(base36(35), "z");
        assert_eq!(base36(36 * 36 + 1), "101");
        assert_eq!(free_prefix(36, |_| false), "r10-");
        // The clock went back to when an earlier agent started.
        assert_eq!(free_prefix(36, |p| p == "r10-" || p == "r11-"), "r12-");
        for id in [id_prefix().to_string() + "1", "r10-1".into()] {
            crate::history::check_run_id(&id).unwrap();
            assert!(id.len() < 16, "{id}");
        }
    }

    /// Starts `exe args` as a run.
    fn started(exe: &str, args: &[&str]) -> (String, u32) {
        use std::os::windows::io::IntoRawHandle;
        let child = std::process::Command::new(exe)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let id = register(NewProcess {
            process: HANDLE(child.into_raw_handle()),
            pid,
            exe,
            args: &[],
            env: &BTreeMap::new(),
            label: None,
            instance: None,
            output: None,
            started_ft: launch_time(),
            origin: Default::default(),
            keep: Vec::new(),
        });
        (id, pid)
    }

    fn ended(id: &str) -> RunInfo {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let run = info(id).unwrap();
            if run.result.is_some() {
                return run;
            }
            assert!(Instant::now() < deadline, "no result: {run:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    const LASTING: &[&str] = &["-n", "60", "127.0.0.1"];

    #[test]
    fn every_run_says_how_it_ended() {
        let (running, _) = started("ping", LASTING);
        assert_eq!(info(&running).unwrap().result, None);
        stop(&running, Duration::from_millis(200)).unwrap();
        assert_eq!(ended(&running).result, Some(RunResult::Stopped));

        let (by_run, _) = started("ping", LASTING);
        kill(&by_run).unwrap();
        assert_eq!(ended(&by_run).result, Some(RunResult::Killed));

        let (by_pid, pid) = started("ping", LASTING);
        crate::process::kill_process(Some(pid), None).unwrap();
        assert_eq!(ended(&by_pid).result, Some(RunResult::Killed));

        // A kill that did nothing is not how it ended.
        let (spared, pid) = started("ping", LASTING);
        assert!(killing(&[pid], Vec::new).is_empty());
        stop(&spared, Duration::ZERO).unwrap();
        assert_eq!(ended(&spared).result, Some(RunResult::Stopped));

        // Stopping what already ended changes nothing.
        let (exited, _) = started("cmd", &["/c", "exit 3"]);
        let run = ended(&exited);
        stop(&exited, Duration::ZERO).unwrap();
        assert_eq!(
            (run.result, run.exit_code),
            (Some(RunResult::Exited), Some(3))
        );
        assert_eq!(info(&exited).unwrap().result, Some(RunResult::Exited));
        assert!(run.ended_ms.is_some());

        let (crashed, _) = started("cmd", &["/c", "exit -1073741819"]);
        let run = ended(&crashed);
        assert_eq!(run.result, Some(RunResult::Crashed));
        assert_eq!(run.crash.unwrap().exception_code, "0xC0000005");
    }

    #[test]
    fn a_run_that_had_failed_when_it_was_stopped_is_a_crash() {
        let (id, pid) = started("ping", LASTING);
        // What `note_failure` writes when Windows is reporting it.
        let report = crate::crash::report_from_windows(pid, "ping.exe".into(), None);
        record_crash(&id, report);
        stop(&id, Duration::ZERO).unwrap();
        let run = ended(&id);
        assert_eq!(run.result, Some(RunResult::Crashed));
        assert_eq!(run.crash.unwrap().exception_code, "unknown");
        // The exception completes it if it is known later, and stays.
        for code in [0xC000_0005, 0xC000_00FD] {
            let report = crate::crash::report_from_exit_code(pid, "ping.exe".into(), code, None);
            record_crash(&id, report);
            let crash = info(&id).unwrap().crash.unwrap();
            assert_eq!(crash.exception_code, "0xC0000005");
        }
    }

    /// Set for the copy of this test program that fails for real.
    const FAILING_ROLE: &str = "VINK_TEST_FAILING";

    /// Not a test on its own: the app of the next one.
    #[test]
    fn failing_app() {
        use windows::Win32::System::Diagnostics::Debug::{SetErrorMode, THREAD_ERROR_MODE};
        if std::env::var_os(FAILING_ROLE).is_some() {
            // Windows does not report the children of a test runner that
            // turned it off.
            unsafe {
                SetErrorMode(THREAD_ERROR_MODE(0));
                std::ptr::null_mut::<u8>().write_volatile(1);
            }
        }
    }

    /// Not run by default: Windows writes the failure in its event log, and
    /// has to be set to report failures.
    #[test]
    #[ignore = "fails for real, which Windows reports"]
    fn stopping_an_app_that_windows_is_reporting_is_a_crash() {
        use std::os::windows::io::IntoRawHandle;
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "runs::tests::failing_app"])
            .env(FAILING_ROLE, "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let id = register(NewProcess {
            process: HANDLE(child.into_raw_handle()),
            pid,
            exe: "failing_app",
            args: &[],
            env: &BTreeMap::new(),
            label: None,
            instance: None,
            output: None,
            started_ft: launch_time(),
            origin: Default::default(),
            keep: Vec::new(),
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        while crate::crash::being_reported(&[pid]).is_none() {
            assert!(Instant::now() < deadline, "Windows reports nothing");
            std::thread::sleep(Duration::from_millis(20));
        }
        stop(&id, Duration::ZERO).unwrap();
        let run = ended(&id);
        assert_eq!(run.result, Some(RunResult::Crashed), "{run:?}");
        assert_eq!(run.crash.unwrap().source, crate::crash::SOURCE_REPORTING);
        assert_eq!(run.exit_code, Some(TERMINATED_EXIT_CODE));
    }

    #[test]
    fn unknown_runs_are_an_error() {
        assert!(info("r0-0").is_err());
        assert!(stop("r0-0", Duration::ZERO).is_err());
        assert!(output("r0-0", 10).is_err());
        assert_eq!(exit_code_of(u32::MAX - 1), None);
    }
}
