//! What an elevated vink-agent may do for standard (non-elevated) clients.
//!
//! An elevated agent that accepts requests from standard processes would let
//! any of them run code as administrator. Unless it was started with
//! `--admin-clients-only`, such an agent therefore:
//!
//! - refuses `exec` unless an administrator registered it with `--allow-exec`;
//! - launches only executables an administrator allowed, only while their
//!   SHA-256 still matches the one recorded when they were allowed, only with
//!   the arguments recorded then (none for an executable, the profile's for
//!   a profile), and only from the executable's folder or the
//!   profile's working folder;
//! - keeps the executable open, so nobody can change or replace it, from the
//!   hash check until the process is created;
//! - like every agent, returns screenshots in the answer and never writes
//!   files for clients (see `wire.rs`).
//!
//! The allow list lives in the protected elevated folder (`%ProgramFiles%\vink`);
//! `vink allow` (`allow.rs`) changes it.

use std::fs::{self, File};
use std::io::Read;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::autostart::elevated_install_dir;

const ALLOWLIST_FILE: &str = "allowed-apps.json";
const FILE_SHARE_READ: u32 = 0x1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AllowedApp {
    pub path: String,
    pub sha256: String,
    /// Arguments the app may be launched with. Missing means none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    /// Working folder allowed besides the executable's own folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    /// The named copy these arguments belong to. An executable has one entry
    /// per allowed copy besides its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct AllowedApps {
    #[serde(default)]
    pub apps: Vec<AllowedApp>,
}

/// How an app may be launched, as recorded when an administrator allowed it.
#[derive(Debug, Default, Clone)]
pub struct LaunchSpec {
    pub args: Vec<String>,
    pub working_dir: Option<String>,
    pub instance: Option<String>,
}

/// Why the elevated agent refused a launch. `Display` adds how to fix it
/// for a direct launch; `vink run` uses `reason` and names the profile.
#[derive(Debug)]
pub enum Denied {
    NotListed {
        exe: String,
    },
    Arguments {
        exe: String,
        /// The arguments of each allowed copy.
        allowed: Vec<Vec<String>>,
        given: Vec<String>,
    },
    Folder {
        exe: String,
        dir: String,
    },
    Changed {
        exe: String,
        actual: String,
        expected: String,
    },
}

impl Denied {
    pub fn reason(&self) -> String {
        match self {
            Denied::NotListed { exe } => format!(
                "This elevated vink-agent only launches apps an administrator allowed, and {exe} is not one of them."
            ),
            Denied::Arguments {
                exe,
                allowed,
                given,
            } => {
                let allowed: Vec<String> = allowed.iter().map(|a| format!("{a:?}")).collect();
                format!(
                    "{exe} may only be launched with the arguments an administrator allowed ({}), not {given:?}.",
                    allowed.join(" or ")
                )
            }
            Denied::Folder { exe, dir } => format!(
                "{exe} may only start in its own folder or the working folder an administrator allowed, not {dir}."
            ),
            Denied::Changed {
                exe,
                actual,
                expected,
            } => format!(
                "{exe} changed since an administrator allowed it (SHA-256 {actual}, expected {expected})."
            ),
        }
    }

    fn fix(&self) -> String {
        match self {
            Denied::NotListed { exe } | Denied::Changed { exe, .. } => format!(
                "Allow it with `vink allow add \"{exe}\"`, or `vink allow add <profile>` for the profile that launches it (Windows asks for administrator approval)."
            ),
            Denied::Arguments { .. } | Denied::Folder { .. } => "Put the arguments and working_dir in a profile and allow it with `vink allow add <profile>` (Windows asks for administrator approval).".into(),
        }
    }
}

impl std::fmt::Display for Denied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.reason(), self.fix())
    }
}

impl std::error::Error for Denied {}

/// An allowed executable held open (no writers, no renames or deletes) from
/// the hash check until it is launched. Launch `path`, not the client's string.
#[derive(Debug)]
pub struct LaunchGuard {
    pub path: String,
    _file: File,
}

pub fn allowlist_path() -> PathBuf {
    elevated_install_dir().join(ALLOWLIST_FILE)
}

pub fn load_allowlist() -> AllowedApps {
    load_allowlist_from(&allowlist_path())
}

fn load_allowlist_from(path: &Path) -> AllowedApps {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Canonical, comparable form of a path.
fn canonical(p: &Path) -> Result<String> {
    let c = fs::canonicalize(p).with_context(|| format!("Not found: {}", p.display()))?;
    Ok(c.display().to_string())
}

fn sha256_of(file: &mut File) -> Result<String> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Opens `path` for reading while denying writes, renames and deletes.
fn open_locked(path: &str) -> Result<File> {
    fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .with_context(|| format!("Could not open {path} without letting others change it"))
}

/// Adds (or re-pins) an executable in the allow list at `list_path`.
///
/// Each copy (`spec.instance`) keeps its own entry. All the entries of the
/// executable get its current SHA-256: it is the same file, and it was just
/// approved. `keep` are entries that it must not replace: those of the same
/// `vink allow add`, which may name an executable and a profile that starts it
/// with arguments.
fn allow_app_in(
    list_path: &Path,
    exe: &Path,
    spec: &LaunchSpec,
    keep: &[AllowedApp],
) -> Result<AllowedApp> {
    let path = canonical(exe)?;
    let working_dir = match &spec.working_dir {
        Some(d) => Some(canonical(Path::new(d))?),
        None => None,
    };
    let entry = AllowedApp {
        sha256: sha256_of(&mut open_locked(&path)?)?,
        path,
        args: (!spec.args.is_empty()).then(|| spec.args.clone()),
        working_dir,
        instance: spec.instance.clone(),
    };
    let mut list = load_allowlist_from(list_path);
    list.apps.retain(|a| {
        !(a.path.eq_ignore_ascii_case(&entry.path) && same_instance(&a.instance, &entry.instance))
            || (keep.contains(a) && a.args != entry.args)
    });
    for app in &mut list.apps {
        if app.path.eq_ignore_ascii_case(&entry.path) {
            app.sha256 = entry.sha256.clone();
        }
    }
    list.apps.push(entry.clone());
    if let Some(parent) = list_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(list_path, serde_json::to_string_pretty(&list)?)?;
    Ok(entry)
}

fn same_instance(a: &Option<String>, b: &Option<String>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        (None, None) => true,
        _ => false,
    }
}

/// Allows `exe` with the arguments and working folder in `spec`.
pub fn allow_app(exe: &Path, spec: &LaunchSpec, keep: &[AllowedApp]) -> Result<AllowedApp> {
    allow_app_in(&allowlist_path(), exe, spec, keep)
}

/// Removes `exe`, with all its copies, from the allow list at `list_path`.
/// `exe` may be gone already. Returns the removed entry, if it was listed.
fn disallow_app_in(list_path: &Path, exe: &Path) -> Result<Option<AllowedApp>> {
    let mut list = load_allowlist_from(list_path);
    let Some(i) = position_in(&list, exe) else {
        return Ok(None);
    };
    let removed = list.apps.remove(i);
    list.apps
        .retain(|a| !a.path.eq_ignore_ascii_case(&removed.path));
    fs::write(list_path, serde_json::to_string_pretty(&list)?)?;
    Ok(Some(removed))
}

/// Where `exe` (which may be gone) is in `list`.
fn position_in(list: &AllowedApps, exe: &Path) -> Option<usize> {
    let wanted = canonical(exe).unwrap_or_else(|_| exe.display().to_string());
    let wanted = without_verbatim_prefix(&wanted).to_string();
    list.apps
        .iter()
        .position(|a| without_verbatim_prefix(&a.path).eq_ignore_ascii_case(&wanted))
}

/// Whether `exe` is in the allow list. Reading it needs no administrator rights.
pub fn is_listed(exe: &Path) -> bool {
    position_in(&load_allowlist(), exe).is_some()
}

/// Removes `exe` from the allow list.
pub fn disallow_app(exe: &Path) -> Result<Option<AllowedApp>> {
    disallow_app_in(&allowlist_path(), exe)
}

fn check_launch_in(
    list: &AllowedApps,
    exe: &Path,
    args: &[String],
    working_dir: Option<&str>,
) -> Result<LaunchGuard> {
    let path = canonical(exe)?;
    let shown = without_verbatim_prefix(&path).to_string();
    let listed: Vec<&AllowedApp> = list
        .apps
        .iter()
        .filter(|a| a.path.eq_ignore_ascii_case(&path))
        .collect();
    if listed.is_empty() {
        return Err(Denied::NotListed { exe: shown }.into());
    }

    let args_of = |a: &AllowedApp| a.args.clone().unwrap_or_default();
    let matching: Vec<&AllowedApp> = listed
        .iter()
        .copied()
        .filter(|a| args_of(a) == args)
        .collect();
    let Some(entry) = matching.first() else {
        return Err(Denied::Arguments {
            exe: shown,
            allowed: listed.into_iter().map(args_of).collect(),
            given: args.to_vec(),
        }
        .into());
    };

    if let Some(dir) = working_dir {
        let dir = canonical(Path::new(dir))?;
        let exe_dir = Path::new(&path)
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let ok = dir.eq_ignore_ascii_case(&exe_dir)
            || matching
                .iter()
                .filter_map(|a| a.working_dir.as_deref())
                .any(|w| dir.eq_ignore_ascii_case(w));
        if !ok {
            return Err(Denied::Folder {
                exe: shown,
                dir: without_verbatim_prefix(&dir).to_string(),
            }
            .into());
        }
    }

    // Hash through a handle that keeps the file from changing until launch.
    let mut file = open_locked(&path)?;
    let actual = sha256_of(&mut file)?;
    if !actual.eq_ignore_ascii_case(&entry.sha256) {
        return Err(Denied::Changed {
            exe: shown,
            actual,
            expected: entry.sha256.clone(),
        }
        .into());
    }
    Ok(LaunchGuard {
        path: without_verbatim_prefix(&path).to_string(),
        _file: file,
    })
}

/// `C:\x` from `\\?\C:\x`: some apps derive their folders from the path they
/// were started with and break on the verbatim form.
fn without_verbatim_prefix(path: &str) -> &str {
    match path.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with(r"UNC\") => rest,
        _ => path,
    }
}

/// Checks a launch against the allow list. Keep the guard alive until the
/// process is created.
pub fn check_launch_allowed(
    exe: &Path,
    args: &[String],
    working_dir: Option<&str>,
) -> Result<LaunchGuard> {
    check_launch_in(&load_allowlist(), exe, args, working_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vink-policy-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn none() -> LaunchSpec {
        LaunchSpec::default()
    }

    #[test]
    fn allows_only_listed_apps_with_matching_hash() {
        let dir = temp_dir("hash");
        let app = dir.join("game.exe");
        let other = dir.join("cmd.exe");
        fs::write(&app, b"original").unwrap();
        fs::write(&other, b"other").unwrap();
        let list_path = dir.join(ALLOWLIST_FILE);

        allow_app_in(&list_path, &app, &none(), &[]).unwrap();
        let list = load_allowlist_from(&list_path);
        assert!(check_launch_in(&list, &app, &[], None).is_ok());

        let err = check_launch_in(&list, &other, &[], None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("not one of them"), "{err}");

        fs::write(&app, b"tampered").unwrap();
        let err = check_launch_in(&list, &app, &[], None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("changed since"), "{err}");

        // Allowing it again pins the new hash and keeps a single entry.
        allow_app_in(&list_path, &app, &none(), &[]).unwrap();
        let list = load_allowlist_from(&list_path);
        assert_eq!(list.apps.len(), 1);
        assert!(check_launch_in(&list, &app, &[], None).is_ok());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn empty_list_allows_nothing() {
        let dir = temp_dir("empty");
        let app = dir.join("game.exe");
        fs::write(&app, b"x").unwrap();
        assert!(check_launch_in(&AllowedApps::default(), &app, &[], None).is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn arguments_must_match_what_was_allowed() {
        let dir = temp_dir("args");
        let app = dir.join("game.exe");
        fs::write(&app, b"x").unwrap();
        let list_path = dir.join(ALLOWLIST_FILE);

        // An executable: no arguments.
        allow_app_in(&list_path, &app, &none(), &[]).unwrap();
        let list = load_allowlist_from(&list_path);
        let err = check_launch_in(&list, &app, &["/c".into(), "calc".into()], None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("arguments"), "{err}");

        // A profile: exactly the profile's arguments.
        let spec = LaunchSpec {
            args: vec!["-windowed".into()],
            ..none()
        };
        allow_app_in(&list_path, &app, &spec, &[]).unwrap();
        let list = load_allowlist_from(&list_path);
        assert!(check_launch_in(&list, &app, &["-windowed".into()], None).is_ok());
        assert!(check_launch_in(&list, &app, &[], None).is_err());
        assert!(check_launch_in(&list, &app, &["-windowed".into(), "-x".into()], None).is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn each_copy_keeps_its_own_arguments() {
        let dir = temp_dir("copies");
        let app = dir.join("game.exe");
        fs::write(&app, b"x").unwrap();
        let list_path = dir.join(ALLOWLIST_FILE);
        let copy = |name: &str, arg: &str| LaunchSpec {
            args: vec![arg.into()],
            instance: Some(name.into()),
            ..none()
        };
        let ok = |arg: &[&str]| {
            let args: Vec<String> = arg.iter().map(|a| a.to_string()).collect();
            check_launch_in(&load_allowlist_from(&list_path), &app, &args, None)
        };

        allow_app_in(&list_path, &app, &none(), &[]).unwrap();
        allow_app_in(&list_path, &app, &copy("b", "-save=b"), &[]).unwrap();
        assert!(ok(&[]).is_ok());
        assert!(ok(&["-save=b"]).is_ok());
        let err = ok(&["-save=c"]).unwrap_err().to_string();
        assert!(err.contains(r#"([] or ["-save=b"])"#), "{err}");

        // One `allow add` may name the app and a profile that starts it.
        let profile = LaunchSpec {
            args: vec!["-profile".into()],
            ..none()
        };
        let plain = allow_app_in(&list_path, &app, &none(), &[]).unwrap();
        allow_app_in(&list_path, &app, &profile, &[plain]).unwrap();
        assert!(ok(&[]).is_ok() && ok(&["-profile"]).is_ok());
        allow_app_in(&list_path, &app, &none(), &[]).unwrap();
        assert!(ok(&["-profile"]).is_err(), "it was not asked for this time");

        // Allowing a copy again replaces only its arguments.
        allow_app_in(&list_path, &app, &copy("B", "-save=new"), &[]).unwrap();
        assert!(ok(&["-save=b"]).is_err());
        assert!(ok(&["-save=new"]).is_ok());
        assert!(ok(&[]).is_ok());

        // After an update, allowing the app covers its copies too.
        fs::write(&app, b"updated").unwrap();
        assert!(ok(&["-save=new"]).is_err());
        allow_app_in(&list_path, &app, &none(), &[]).unwrap();
        assert!(ok(&["-save=new"]).is_ok());

        // Removing it removes every copy.
        disallow_app_in(&list_path, &app).unwrap().unwrap();
        assert!(load_allowlist_from(&list_path).apps.is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn working_dir_must_be_the_app_folder_or_the_allowed_one() {
        let dir = temp_dir("cwd");
        let app = dir.join("game.exe");
        fs::write(&app, b"x").unwrap();
        let data = dir.join("data");
        let elsewhere = dir.join("elsewhere");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&elsewhere).unwrap();
        let list_path = dir.join(ALLOWLIST_FILE);
        let s = |p: &Path| p.display().to_string();

        allow_app_in(&list_path, &app, &none(), &[]).unwrap();
        let list = load_allowlist_from(&list_path);
        assert!(check_launch_in(&list, &app, &[], Some(&s(&dir))).is_ok());
        assert!(check_launch_in(&list, &app, &[], Some(&s(&elsewhere))).is_err());

        let spec = LaunchSpec {
            working_dir: Some(s(&data)),
            ..none()
        };
        allow_app_in(&list_path, &app, &spec, &[]).unwrap();
        let list = load_allowlist_from(&list_path);
        assert!(check_launch_in(&list, &app, &[], Some(&s(&data))).is_ok());
        assert!(check_launch_in(&list, &app, &[], Some(&s(&elsewhere))).is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn allowed_exe_cannot_change_while_the_guard_is_held() {
        let dir = temp_dir("toctou");
        let app = dir.join("game.exe");
        fs::write(&app, b"original").unwrap();
        let list_path = dir.join(ALLOWLIST_FILE);
        allow_app_in(&list_path, &app, &none(), &[]).unwrap();
        let list = load_allowlist_from(&list_path);

        let guard = check_launch_in(&list, &app, &[], None).unwrap();
        assert!(fs::write(&app, b"swapped").is_err());
        assert!(fs::rename(&app, dir.join("moved.exe")).is_err());
        assert!(fs::remove_file(&app).is_err());
        // Reading (as CreateProcess does) still works.
        assert_eq!(fs::read(&guard.path).unwrap(), b"original");
        drop(guard);
        assert!(fs::write(&app, b"swapped").is_ok());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn launch_path_drops_the_verbatim_prefix() {
        assert_eq!(
            without_verbatim_prefix(r"\\?\C:\Games\a.exe"),
            r"C:\Games\a.exe"
        );
        assert_eq!(without_verbatim_prefix(r"C:\a.exe"), r"C:\a.exe");
        assert_eq!(
            without_verbatim_prefix(r"\\?\UNC\srv\share\a.exe"),
            r"\\?\UNC\srv\share\a.exe"
        );
    }

    #[test]
    fn removed_apps_are_no_longer_allowed() {
        let dir = temp_dir("disallow");
        let list_path = dir.join("allowed-apps.json");
        let app = dir.join("game.exe");
        let other = dir.join("tool.exe");
        fs::write(&app, b"game").unwrap();
        fs::write(&other, b"tool").unwrap();
        allow_app_in(&list_path, &app, &none(), &[]).unwrap();
        allow_app_in(&list_path, &other, &none(), &[]).unwrap();

        assert!(disallow_app_in(&list_path, &app).unwrap().is_some());
        assert!(disallow_app_in(&list_path, &app).unwrap().is_none());
        let list = load_allowlist_from(&list_path);
        assert!(check_launch_in(&list, &app, &[], None).is_err());
        assert!(check_launch_in(&list, &other, &[], None).is_ok());

        // An app that is gone can still be removed by its path.
        let other_path = list.apps[0].path.clone();
        drop(list);
        fs::remove_file(&other).unwrap();
        assert!(
            disallow_app_in(&list_path, Path::new(without_verbatim_prefix(&other_path)))
                .unwrap()
                .is_some()
        );
        assert!(load_allowlist_from(&list_path).apps.is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn refusals_say_how_to_allow_the_app() {
        let missing = Denied::NotListed {
            exe: r"C:Gamesa.exe".into(),
        };
        assert!(
            missing
                .to_string()
                .contains(r#"vink allow add "C:Gamesa.exe""#)
        );
        let args = Denied::Arguments {
            exe: "a.exe".into(),
            allowed: vec![vec![]],
            given: vec!["-x".into()],
        };
        assert!(args.to_string().contains("vink allow add <profile>"));
        assert!(!args.reason().contains("vink allow"));
    }

    #[test]
    fn old_allow_lists_without_args_still_load() {
        let list: AllowedApps =
            serde_json::from_str(r#"{"apps":[{"path":"C:\\a.exe","sha256":"00"}]}"#).unwrap();
        assert_eq!(list.apps[0].args, None);
        assert_eq!(list.apps[0].working_dir, None);
    }
}
