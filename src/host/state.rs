//! What `vink host` says about itself while nobody looks: its connection's
//! state in a file that the other commands read, and a log.
//!
//! Both live in `%LOCALAPPDATA%\vink\host`, or in `VINK_HOST_DIR`. There is
//! one host per user, because Windows has one Child Session.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::failure::Failure;
use crate::protocol::ErrorCode;

/// The folder for both files.
pub const DIR_ENV: &str = "VINK_HOST_DIR";
/// How large the log gets before it moves to `host.old.log`.
pub const LOG_KB_ENV: &str = "VINK_HOST_LOG_KB";
const DEFAULT_LOG_KB: u64 = 512;

/// Where the connection to the Child Session is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Connecting,
    Connected,
    /// It was lost, and the host tries again by itself.
    Reconnecting,
    /// The host ended. `last_disconnect` or `error` says why.
    Closed,
}

/// Why a connection ended, in the terms of what to do about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    /// Too many failed logons, of any program.
    AccountLocked,
    /// Windows did not take the user name or the password.
    LogonRejected,
    PasswordExpired,
    /// The account is disabled, expired or may not log on now.
    AccountRefused,
    /// Logged off, or Windows shuts down.
    SessionEnded,
    /// Another client connected to the session.
    Replaced,
    /// Someone disconnected it: this host, or a person with Windows' tools.
    Requested,
    /// Anything else: trying again can help.
    Lost,
}

impl Cause {
    /// From the control's `OnDisconnected` reason and its extended reason.
    pub fn of(reason: i32, extended: i32) -> Self {
        match reason {
            3335 => return Self::AccountLocked,
            2055 | 2567 => return Self::LogonRejected,
            3847 | 4615 => return Self::PasswordExpired,
            2823 | 3079 | 3591 => return Self::AccountRefused,
            _ => {}
        }
        match extended {
            2 | 12 | 25 | 26 => Self::SessionEnded,
            5 => Self::Replaced,
            1 | 11 => Self::Requested,
            768 => Self::LogonRejected,
            _ if reason == 1 => Self::Requested,
            _ => Self::Lost,
        }
    }

    /// Whether connecting again by itself makes sense. A refused logon does
    /// not: each try counts towards locking the account.
    pub fn is_passing(self) -> bool {
        self == Self::Lost
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Disconnect {
    /// Unix time in milliseconds.
    pub at_ms: u64,
    pub cause: Cause,
    /// The control's codes, as Windows documents them.
    pub reason: i32,
    pub extended_reason: i32,
    /// Windows' own words for them.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
}

impl Disconnect {
    fn codes(&self) -> String {
        let text = self.text.trim();
        let codes = match self.extended_reason {
            0 => format!("code {}", self.reason),
            extended => format!("code {}, extended {extended}", self.reason),
        };
        if text.is_empty() {
            codes
        } else {
            format!("{codes}: {text}")
        }
    }

    /// The error for a command that needed the connection.
    pub fn failure(&self) -> Failure {
        let codes = self.codes();
        match self.cause {
            Cause::AccountLocked => locked_failure(&format!(" ({codes})")),
            Cause::LogonRejected => Failure::of_kind(
                ErrorCode::LogonRejected,
                format!(
                    "Windows rejected the user name or password for the session ({codes}). Save them again with `vink auth save`. vink does not try again by itself, because failed logons lock the account."
                ),
            ),
            Cause::PasswordExpired => Failure::of_kind(
                ErrorCode::LogonRejected,
                format!(
                    "The password of your Windows account expired ({codes}). Change it in Windows, then save the new one with `vink auth save`."
                ),
            ),
            Cause::AccountRefused => Failure::of_kind(
                ErrorCode::LogonRejected,
                format!("Windows does not let this account log on ({codes})."),
            ),
            Cause::SessionEnded | Cause::Replaced | Cause::Requested | Cause::Lost => {
                Failure::of_kind(
                    ErrorCode::SessionDisconnected,
                    format!(
                        "The connection to the Child Session ended ({codes}). `vink logs --host` shows what `vink host` did."
                    ),
                )
            }
        }
    }
}

/// The account is locked: how long to wait, and that vink is not the cause.
pub fn locked_failure(detail: &str) -> Failure {
    let wait = crate::account::lockout_policy().and_then(|p| p.duration_s);
    let how_long = match wait {
        Some(s) => format!("Windows unlocks it by itself in at most {}", minutes(s)),
        None => "An administrator has to unlock it".to_string(),
    };
    Failure::of_kind(
        ErrorCode::AccountLocked,
        format!(
            "Your Windows account is locked after too many failed logons{detail}. {how_long}. `vink up --wait-unlock-ms <MS>` waits for it, and `vink doctor` helps to find the program that causes it."
        ),
    )
    .retry_after(wait)
}

pub fn minutes(seconds: u64) -> String {
    match seconds {
        0..=119 => format!("{seconds} seconds"),
        s => format!("{} minutes", s.div_ceil(60)),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostState {
    pub pid: u32,
    pub port: u16,
    pub phase: Phase,
    /// Unix time in milliseconds.
    pub since_ms: u64,
    /// Tries to connect again since the connection was last steady.
    #[serde(default)]
    pub attempt: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_disconnect: Option<Disconnect>,
    /// Why the host ended, when it was not the connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl HostState {
    /// Why this host will not connect, if it gave up.
    pub fn given_up(&self) -> Option<Failure> {
        if self.phase != Phase::Closed {
            return None;
        }
        match (&self.last_disconnect, &self.error) {
            (_, Some(error)) => Some(Failure::of_kind(
                ErrorCode::SessionDisconnected,
                format!("`vink host` could not run: {error}"),
            )),
            (Some(why), None) => Some(why.failure()),
            (None, None) => Some(Failure::of_kind(
                ErrorCode::SessionDisconnected,
                "`vink host` was closed.".into(),
            )),
        }
    }
}

pub fn dir() -> Option<PathBuf> {
    std::env::var_os(DIR_ENV)
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("vink").join("host"))
        })
}

fn state_path() -> Option<PathBuf> {
    dir().map(|d| d.join("state.json"))
}

pub fn log_path() -> Option<PathBuf> {
    dir().map(|d| d.join("host.log"))
}

/// What the newest host said last. It may have been ended since: compare its
/// `pid` with the host that has a window.
pub fn read() -> Option<HostState> {
    let text = fs::read_to_string(state_path()?).ok()?;
    serde_json::from_str(&text).ok()
}

fn write(state: &HostState) -> Result<()> {
    write_json(&state_path().context("LOCALAPPDATA is not set")?, state)
}

pub fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    fs::create_dir_all(path.parent().context("It has no folder")?)?;
    // Readers see the old file or the new one, never half of it.
    let new = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&new, serde_json::to_vec_pretty(value)?)?;
    fs::rename(&new, path)?;
    Ok(())
}

/// The profiles that were told that the session has another size, while the
/// same agent runs in it.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct SizesTold {
    agent_pid: u64,
    session_id: u64,
    /// By profile.
    warnings: BTreeMap<String, String>,
}

impl SizesTold {
    /// These if they are of `agent`, or none.
    fn of(self, agent: &serde_json::Value) -> Self {
        let id = |key: &str| agent[key].as_u64().unwrap_or(0);
        let (agent_pid, session_id) = (id("pid"), id("session_id"));
        if (self.agent_pid, self.session_id) == (agent_pid, session_id) {
            return self;
        }
        Self {
            agent_pid,
            session_id,
            warnings: BTreeMap::new(),
        }
    }

    /// Whether `warning` is news for `profile`.
    fn tell(&mut self, profile: &str, warning: &str) -> bool {
        self.warnings.insert(profile.into(), warning.into()) != Some(warning.into())
    }
}

fn sizes_path() -> Option<PathBuf> {
    dir().map(|d| d.join("sizes-told.json"))
}

fn read_sizes(agent: &serde_json::Value) -> SizesTold {
    sizes_path()
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|text| serde_json::from_str::<SizesTold>(&text).ok())
        .unwrap_or_default()
        .of(agent)
}

/// Notes that `profile` is told that the session has another size. False when
/// it was told the same before. Told again when that cannot be written down.
pub fn tell_size(agent: &serde_json::Value, profile: &str, warning: &str) -> bool {
    let mut told = read_sizes(agent);
    let news = told.tell(profile, warning);
    if news && let Some(path) = sizes_path() {
        let _ = write_json(&path, &told);
    }
    news
}

/// What the profiles were told about the size of the session of `agent`.
pub fn sizes_told(agent: &serde_json::Value) -> Vec<String> {
    let told = read_sizes(agent).warnings.into_iter();
    told.map(|(profile, warning)| format!("Profile {profile}: {warning}"))
        .collect()
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// The running host's side: keeps its state and writes each change.
pub struct Reporter {
    state: HostState,
}

impl Reporter {
    pub fn start(port: u16) -> Self {
        let state = HostState {
            pid: std::process::id(),
            port,
            phase: Phase::Connecting,
            since_ms: now_ms(),
            attempt: 0,
            last_disconnect: None,
            error: None,
        };
        let reporter = Self { state };
        reporter.save();
        reporter
    }

    pub fn phase(&mut self, phase: Phase) {
        self.state.phase = phase;
        self.state.since_ms = now_ms();
        self.save();
    }

    pub fn retrying(&mut self, attempt: u32) {
        self.state.attempt = attempt;
        self.phase(Phase::Reconnecting);
    }

    pub fn disconnected(&mut self, why: Disconnect) {
        self.state.last_disconnect = Some(why);
        self.save();
    }

    pub fn failed(&mut self, error: &anyhow::Error) {
        // A refused connection says it better than what followed from it.
        if self.state.last_disconnect.is_none() {
            self.state.error = Some(format!("{error:#}"));
        }
        self.phase(Phase::Closed);
    }

    fn save(&self) {
        if let Err(e) = write(&self.state) {
            log(&format!("Could not write the host's state: {e:#}"));
        }
    }
}

static LOG: Mutex<()> = Mutex::new(());

/// Tells a console, if there is one, and the log.
pub fn log(line: &str) {
    eprintln!("[vink-host] {line}");
    if cfg!(test) {
        return;
    }
    let _one = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let _ = append(line);
}

fn append(line: &str) -> Result<()> {
    let path = log_path().context("LOCALAPPDATA is not set")?;
    fs::create_dir_all(path.parent().unwrap())?;
    let max = std::env::var(LOG_KB_ENV)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(DEFAULT_LOG_KB)
        .saturating_mul(1024);
    if fs::metadata(&path).is_ok_and(|m| m.len() >= max) {
        fs::rename(&path, path.with_file_name("host.old.log"))?;
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    let now = now_ms();
    let time = crate::instances::format_timestamp_utc(now);
    let (minute, second) = (time.trim_end_matches('Z'), now / 1000 % 60);
    writeln!(
        file,
        "{minute}:{second:02}Z [{}] {line}",
        std::process::id()
    )?;
    Ok(())
}

/// The last lines of the log: `vink logs --host`.
pub fn tail(lines: usize) -> Result<serde_json::Value> {
    let path = log_path().context("LOCALAPPDATA is not set")?;
    let text = match fs::read(&path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("Could not read {}", path.display())),
    };
    let all: Vec<&str> = text.lines().collect();
    let from = all.len().saturating_sub(lines);
    Ok(serde_json::json!({
        "path": path,
        "state": read(),
        "lines": all[from..],
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_logon_is_not_tried_again() {
        for (reason, extended, cause) in [
            (3335, 0, Cause::AccountLocked),
            (2055, 0, Cause::LogonRejected),
            (2567, 0, Cause::LogonRejected),
            (3, 768, Cause::LogonRejected),
            (3847, 0, Cause::PasswordExpired),
            (2823, 0, Cause::AccountRefused),
            (2, 12, Cause::SessionEnded),
            (1, 0, Cause::Requested),
            (3, 5, Cause::Replaced),
        ] {
            assert_eq!(Cause::of(reason, extended), cause, "{reason}/{extended}");
            assert!(!cause.is_passing(), "{cause:?}");
        }
        for reason in [2308, 264, 516, 3] {
            assert!(Cause::of(reason, 0).is_passing(), "{reason}");
        }
    }

    #[test]
    fn a_profile_is_told_of_the_size_once_per_session() {
        let agent = |pid: u32| serde_json::json!({ "pid": pid, "session_id": 2 });
        let mut told = SizesTold::default().of(&agent(7));
        assert!(told.tell("a", "is 1280x720"));
        assert!(told.tell("b", "is 1280x720"));
        let mut told = told.of(&agent(7));
        assert!(!told.tell("a", "is 1280x720"));
        assert!(told.tell("a", "is 1920x1080"), "the profile changed");
        assert!(told.of(&agent(8)).tell("a", "is 1920x1080"), "a new agent");
    }

    #[test]
    fn a_host_that_gave_up_says_why() {
        let mut state = HostState {
            pid: 1,
            port: 1,
            phase: Phase::Closed,
            since_ms: 0,
            attempt: 0,
            last_disconnect: Some(Disconnect {
                at_ms: 0,
                cause: Cause::LogonRejected,
                reason: 2055,
                extended_reason: 0,
                text: "Nope.".into(),
            }),
            error: None,
        };
        let e = anyhow::Error::from(state.given_up().unwrap());
        assert_eq!(Failure::details(&e).unwrap().code, "logon_rejected");
        assert!(format!("{e:#}").contains("code 2055: Nope."), "{e:#}");
        state.phase = Phase::Reconnecting;
        assert!(state.given_up().is_none());
    }

    #[test]
    fn older_and_newer_states_are_read() {
        let state: HostState = serde_json::from_str(
            r#"{"pid":7,"port":1,"phase":"connected","since_ms":5,"later":true}"#,
        )
        .unwrap();
        assert_eq!((state.pid, state.phase), (7, Phase::Connected));
    }

    #[test]
    fn waits_are_told_in_the_unit_a_person_uses() {
        assert_eq!(minutes(60), "60 seconds");
        assert_eq!(minutes(600), "10 minutes");
    }
}
