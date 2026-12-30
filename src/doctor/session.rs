//! The checks about the session itself: whether it is connected, whether the
//! account can open it, which GPU it sees, and what Defender did to vink.

use std::collections::BTreeMap;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use super::{Check, CheckStatus, Fix, FixStep};
use crate::account::{AccountState, LockoutPolicy};
use crate::host::state::{Cause, HostState, Phase, minutes};

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// How long a refused connection, a failed logon or a detection stays news.
const RECENT_DAYS: u64 = 14;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Whether someone is connected to the session, from the host's own words.
/// `None` when there is nothing to tell.
pub fn session_check(
    state: Option<&HostState>,
    host_runs: bool,
    disconnected: Option<u32>,
) -> Option<Check> {
    let why = state.and_then(|s| {
        let last = s.last_disconnect.as_ref()?;
        Some(format!(": {}", last.failure()))
    });
    if let Some(sid) = disconnected {
        let killed = !host_runs && state.is_some_and(|s| s.phase != Phase::Closed) && why.is_none();
        let why = why.unwrap_or_else(|| {
            if killed {
                ": something ended `vink host`".into()
            } else {
                String::new()
            }
        });
        return Some(
            Check::new(
                "session",
                CheckStatus::Warn,
                format!("Session {sid} is disconnected, so its apps get no input{why}"),
            )
            .fix(
                Fix::run("vink up")
                    .note("Its apps keep running. `vink logs --host` has the details."),
            ),
        );
    }
    let state = state?;
    match state.phase {
        _ if !host_runs => None,
        Phase::Connected => Some(Check::new(
            "session",
            CheckStatus::Pass,
            "`vink host` keeps the session connected",
        )),
        Phase::Connecting | Phase::Reconnecting => Some(Check::new(
            "session",
            CheckStatus::Info,
            format!(
                "`vink host` is connecting the session{}",
                why.unwrap_or_default()
            ),
        )),
        Phase::Closed => None,
    }
}

/// Whether Windows locks the account, which keeps the session from opening.
/// `culprits` are the programs whose logons failed, for an administrator.
pub fn lockout_check(
    policy: Option<LockoutPolicy>,
    account: Option<AccountState>,
    last: Option<&HostState>,
    culprits: Option<&BTreeMap<String, usize>>,
    now_ms: u64,
) -> Option<Check> {
    let (policy, account) = (policy?, account?);
    let blame = culprits.filter(|c| !c.is_empty()).map(|c| {
        let mut programs: Vec<_> = c.iter().collect();
        programs.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        let programs: Vec<String> = programs
            .into_iter()
            .take(3)
            .map(|(name, n)| format!("{name} ({n})"))
            .collect();
        format!(". Recent failed logons came from {}", programs.join(", "))
    });
    let advice = || {
        let fix = if blame.is_some() {
            Fix::manual("Stop that program from trying to log on, or change the lockout policy.")
        } else {
            Fix::manual(
                "Run `vink doctor` in an administrator PowerShell: it names the programs whose logons failed.",
            )
        };
        fix.note("See \"Your Windows account is locked\" in docs/TROUBLESHOOTING.md.")
    };
    let blamed = blame.clone().unwrap_or_default();
    if account.locked {
        let wait = match policy.duration_s {
            Some(s) => format!("for up to {}", minutes(s)),
            None => "until an administrator unlocks it".into(),
        };
        return Some(
            Check::new(
                "account_lockout",
                CheckStatus::Fail,
                format!("Windows locked your account {wait}, so no session opens{blamed}"),
            )
            .fix(advice()),
        );
    }
    if policy.threshold == 0 {
        return Some(Check::new(
            "account_lockout",
            CheckStatus::Pass,
            "Windows does not lock the account after failed logons",
        ));
    }
    let refused = last.and_then(|s| s.last_disconnect.as_ref()).filter(|d| {
        d.cause == Cause::AccountLocked && now_ms.saturating_sub(d.at_ms) < RECENT_DAYS * DAY_MS
    });
    let counted = format!(
        "{} of the {} failed logons that lock it",
        account.failed_logons, policy.threshold
    );
    if let Some(refused) = refused {
        return Some(
            Check::new(
                "account_lockout",
                CheckStatus::Warn,
                format!(
                    "Your account is open now ({counted}), but it was locked when vink last tried, {}{blamed}",
                    crate::instances::format_timestamp_utc(refused.at_ms)
                ),
            )
            .fix(advice()),
        );
    }
    if blame.is_some() || account.failed_logons * 2 >= policy.threshold {
        return Some(
            Check::new(
                "account_lockout",
                CheckStatus::Warn,
                format!("Something fails to log on with your account: {counted}{blamed}"),
            )
            .fix(advice()),
        );
    }
    Some(Check::new(
        "account_lockout",
        CheckStatus::Pass,
        format!("The account is not locked ({counted})"),
    ))
}

/// Whether the agent only sees a software adapter while the PC has a GPU.
pub fn session_gpu_check(agent: &Value, desktop_has_gpu: bool) -> Option<Check> {
    if !desktop_has_gpu {
        return None;
    }
    let adapters = agent["gpu_adapters"].as_array()?;
    Some(if crate::setup::only_software(adapters) {
        Check::new(
            "session_gpu",
            CheckStatus::Warn,
            "The session does not see the graphics card, so its apps render in software",
        )
        .fix(
            Fix::restart_session()
                .then("If it stays, run `vink setup` and restart Windows.")
                .note("Restarting the session closes the apps running in it."),
        )
    } else {
        Check::new(
            "session_gpu",
            CheckStatus::Pass,
            "The session renders with the graphics card",
        )
    })
}

/// A file that Defender detected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    /// As the event says it, in UTC.
    pub date: String,
    pub name: String,
    pub file: PathBuf,
}

/// What Defender did in vink's folders. `excluded` is unknown without
/// administrator rights.
pub fn defender_check(
    folders: &[PathBuf],
    found: &[Detection],
    excluded: Option<&[PathBuf]>,
    exists: impl Fn(&Path) -> bool,
    script: Option<&Path>,
) -> Check {
    let all_excluded = excluded.is_some_and(|excluded| {
        folders
            .iter()
            .all(|f| excluded.iter().any(|e| is_under(f, e)))
    });
    let mine: Vec<&Detection> = found
        .iter()
        .filter(|d| folders.iter().any(|f| is_under(&d.file, f)))
        .collect();
    let Some(newest) = mine.iter().max_by(|a, b| a.date.cmp(&b.date)) else {
        return Check::new(
            "defender",
            CheckStatus::Pass,
            if all_excluded {
                "Microsoft Defender does not scan vink's folders".into()
            } else {
                format!("Microsoft Defender blocked nothing of vink in the last {RECENT_DAYS} days")
            },
        );
    };
    let what = format!(
        "Microsoft Defender blocked {} as {} on {}",
        newest.file.display(),
        newest.name,
        newest.date
    );
    let gone = mine.iter().any(|d| !exists(&d.file));
    if all_excluded && !gone {
        return Check::new(
            "defender",
            CheckStatus::Pass,
            format!("{what}; its folder is excluded now"),
        );
    }
    let fix = match script {
        Some(script) => Fix::step(FixStep::RunAsAdmin(format!(
            "powershell -ExecutionPolicy Bypass -File \"{}\" -Restore",
            script.display()
        ))),
        None => Fix::manual("Follow \"Microsoft Defender blocks vink\" in the README."),
    };
    Check::new(
        "defender",
        if gone {
            CheckStatus::Warn
        } else {
            CheckStatus::Info
        },
        if gone {
            format!("{what}, and it is still gone")
        } else {
            format!("{what}; the file is there again")
        },
    )
    .fix(fix.note("Defender then scans nothing in vink's folders."))
}

fn is_under(path: &Path, folder: &Path) -> bool {
    let lower = |p: &Path| {
        PathBuf::from(
            p.to_string_lossy()
                .trim_end_matches('\\')
                .to_ascii_lowercase(),
        )
    };
    lower(path).starts_with(lower(folder))
}

/// The events of a log that `query` picks, newest first, as XML.
fn events(log: &str, query: &str, max: usize) -> Option<Vec<String>> {
    let root = std::env::var_os("SystemRoot")?;
    let out = Command::new(Path::new(&root).join(r"System32\wevtutil.exe"))
        .args(["qe", log, "/rd:true", "/f:xml", "/uni:true"])
        .arg(format!("/c:{max}"))
        .arg(format!("/q:{query}"))
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let wide: Vec<u16> = out
        .stdout
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| u16::from_le_bytes(*b))
        .collect();
    Some(
        String::from_utf16_lossy(&wide)
            .split_inclusive("</Event>")
            .filter(|e| e.contains("<Event"))
            .map(String::from)
            .collect(),
    )
}

/// The text of `<Data Name='name'>` in an event.
fn field(event: &str, name: &str) -> Option<String> {
    let at = [format!("Name='{name}'>"), format!("Name=\"{name}\">")]
        .iter()
        .find_map(|tag| event.find(tag.as_str()).map(|at| at + tag.len()))?;
    let text = event[at..].split('<').next()?;
    Some(
        text.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

fn since_query(ids: &[u32]) -> String {
    let ids: Vec<String> = ids.iter().map(|id| format!("EventID={id}")).collect();
    format!(
        "*[System[({}) and TimeCreated[timediff(@SystemTime) <= {}]]]",
        ids.join(" or "),
        RECENT_DAYS * DAY_MS
    )
}

/// How many logons of this account failed lately, by program. Only an
/// administrator may read them.
pub fn failed_logons() -> Option<BTreeMap<String, usize>> {
    let me = std::env::var("USERNAME").ok()?;
    let mut programs = BTreeMap::new();
    for event in events("Security", &since_query(&[4625]), 500)? {
        if !field(&event, "TargetUserName").is_some_and(|u| u.eq_ignore_ascii_case(&me)) {
            continue;
        }
        let program = field(&event, "ProcessName")
            .filter(|p| p.len() > 1)
            .or_else(|| field(&event, "IpAddress").filter(|ip| ip.len() > 1))
            .unwrap_or_else(|| "an unknown program".into());
        *programs.entry(program).or_default() += 1;
    }
    Some(programs)
}

fn detections_in(event: &str) -> Vec<Detection> {
    let date = event
        .split("SystemTime=")
        .nth(1)
        .and_then(|t| t.get(1..11))
        .unwrap_or_default();
    let name = field(event, "Threat Name").unwrap_or_else(|| "a threat".into());
    field(event, "Path")
        .unwrap_or_default()
        .split(';')
        .filter_map(|part| part.trim().strip_prefix("file:_").map(PathBuf::from))
        .map(|file| Detection {
            date: date.into(),
            name: name.clone(),
            file,
        })
        .collect()
}

pub fn detections() -> Vec<Detection> {
    let log = "Microsoft-Windows-Windows Defender/Operational";
    events(log, &since_query(&[1116, 1117]), 200)
        .unwrap_or_default()
        .iter()
        .flat_map(|e| detections_in(e))
        .collect()
}

/// The folders that Defender does not scan. `None` without the rights to
/// know.
pub fn exclusions() -> Option<Vec<PathBuf>> {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegEnumValueW, RegOpenKeyExW,
    };
    use windows::core::{PWSTR, w};
    let mut key = HKEY::default();
    unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows Defender\Exclusions\Paths"),
            None,
            KEY_READ,
            &mut key,
        )
        .ok()
        .ok()?;
        let mut paths = Vec::new();
        for index in 0.. {
            let mut name = [0u16; 1024];
            let mut len = name.len() as u32;
            let status = RegEnumValueW(
                key,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            );
            if status.is_err() {
                break;
            }
            paths.push(PathBuf::from(String::from_utf16_lossy(
                &name[..len as usize],
            )));
        }
        let _ = RegCloseKey(key);
        Some(paths)
    }
}

/// The folders vink runs from.
pub fn vink_folders() -> Vec<PathBuf> {
    let mut folders = Vec::new();
    let mine = std::env::current_exe().ok();
    let elevated = crate::autostart::elevated_exe_path();
    for exe in mine
        .into_iter()
        .chain(elevated.is_file().then_some(elevated))
    {
        if let Some(dir) = exe.parent()
            && !folders.iter().any(|f| f == dir)
        {
            folders.push(dir.to_path_buf());
        }
    }
    folders
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::state::Disconnect;

    fn host(phase: Phase, cause: Option<Cause>) -> HostState {
        HostState {
            pid: 1,
            port: 1,
            phase,
            since_ms: 0,
            attempt: 0,
            last_disconnect: cause.map(|cause| Disconnect {
                at_ms: 1_000,
                cause,
                reason: 3335,
                extended_reason: 0,
                text: String::new(),
            }),
            error: None,
        }
    }

    #[test]
    fn a_disconnected_session_says_why() {
        let killed = session_check(Some(&host(Phase::Connected, None)), false, Some(4)).unwrap();
        assert_eq!(killed.status, CheckStatus::Warn);
        assert!(
            killed.summary.contains("something ended"),
            "{}",
            killed.summary
        );
        let closed = host(Phase::Closed, None);
        let closed = session_check(Some(&closed), false, Some(4)).unwrap();
        assert!(
            closed.summary.ends_with("get no input"),
            "{}",
            closed.summary
        );
        let fine = session_check(Some(&host(Phase::Connected, None)), true, None).unwrap();
        assert_eq!(fine.status, CheckStatus::Pass);
        assert!(session_check(None, false, None).is_none());
        assert!(session_check(Some(&host(Phase::Closed, None)), false, None).is_none());
    }

    #[test]
    fn a_locked_account_is_a_failure_and_a_past_one_a_warning() {
        let policy = LockoutPolicy {
            threshold: 10,
            duration_s: Some(600),
            window_s: 600,
        };
        let account = |locked, failed_logons| AccountState {
            locked,
            disabled: false,
            failed_logons,
        };
        let check = |account, last: Option<&HostState>, culprits| {
            lockout_check(Some(policy), Some(account), last, culprits, 2_000).unwrap()
        };
        let locked = check(account(true, 10), None, None);
        assert_eq!(locked.status, CheckStatus::Fail);
        assert!(
            locked.summary.contains("up to 10 minutes"),
            "{}",
            locked.summary
        );
        assert_eq!(
            check(account(false, 1), None, None).status,
            CheckStatus::Pass
        );
        assert_eq!(
            check(account(false, 5), None, None).status,
            CheckStatus::Warn
        );
        let was = host(Phase::Closed, Some(Cause::AccountLocked));
        assert_eq!(
            check(account(false, 0), Some(&was), None).status,
            CheckStatus::Warn
        );
        let culprits = BTreeMap::from([("a.exe".into(), 2), ("b.exe".into(), 9)]);
        let blamed = check(account(false, 0), None, Some(&culprits));
        assert!(
            blamed.summary.ends_with("b.exe (9), a.exe (2)"),
            "{}",
            blamed.summary
        );
        assert!(lockout_check(Some(policy), None, None, None, 0).is_none());
    }

    #[test]
    fn a_session_without_the_graphics_card_is_noticed() {
        let agent = |adapters: Value| serde_json::json!({ "gpu_adapters": adapters });
        let software = "Microsoft Basic Render Driver (0 MB VRAM, software)";
        let card = "Card (8000 MB VRAM, display+render)";
        let status = |a: Value, has| session_gpu_check(&agent(a), has).map(|c| c.status);
        assert_eq!(status([software].into(), true), Some(CheckStatus::Warn));
        assert_eq!(
            status([card, software].into(), true),
            Some(CheckStatus::Pass)
        );
        assert_eq!(status([software].into(), false), None);
    }

    #[test]
    fn detections_are_read_from_the_event() {
        let event = r#"<Event xmlns='x'><System><TimeCreated SystemTime='2026-12-11T11:52:01.1Z'/></System><EventData><Data Name='Threat Name'>Behavior:Win32/X!ml</Data><Data Name='Path'>file:_C:\V &amp; K\vink.exe; process:_pid:1,ProcessStart:2</Data></EventData></Event>"#;
        assert_eq!(
            detections_in(event),
            [Detection {
                date: "2026-12-11".into(),
                name: "Behavior:Win32/X!ml".into(),
                file: r"C:\V & K\vink.exe".into(),
            }]
        );
    }

    #[test]
    fn only_a_file_that_is_gone_is_a_warning() {
        let folders = [PathBuf::from(r"C:\Apps\vink")];
        let found = [
            Detection {
                date: "2026-12-11".into(),
                name: "X".into(),
                file: r"c:\apps\VINK\vink.exe".into(),
            },
            Detection {
                date: "2026-12-12".into(),
                name: "Y".into(),
                file: r"C:\Apps\vink-other\a.dll".into(),
            },
        ];
        let check = |excluded: Option<&[PathBuf]>, exists: bool| {
            defender_check(&folders, &found, excluded, |_| exists, None).status
        };
        assert_eq!(check(None, false), CheckStatus::Warn);
        assert_eq!(check(None, true), CheckStatus::Info);
        assert_eq!(check(Some(&folders), true), CheckStatus::Pass);
        assert_eq!(check(Some(&folders), false), CheckStatus::Warn);
        let none = defender_check(&folders, &found[1..], None, |_| false, None);
        assert_eq!(none.status, CheckStatus::Pass);
    }
}
