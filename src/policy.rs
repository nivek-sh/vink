//! What an elevated vink-agent may do for standard (non-elevated) clients.
//!
//! An elevated agent that accepts requests from standard processes would let
//! any of them run code as administrator. Unless it was started with
//! `--admin-clients-only`, such an agent therefore:
//!
//! - refuses `exec` unless an administrator registered it with `--allow-exec`;
//! - launches only executables an administrator allowed, and only while their
//!   SHA-256 still matches the one recorded when they were allowed.
//!
//! The allow list lives in the protected elevated folder (`%ProgramFiles%\vink`).

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::autostart::elevated_install_dir;
use crate::update::sha256_hex;

const ALLOWLIST_FILE: &str = "allowed-apps.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AllowedApp {
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct AllowedApps {
    #[serde(default)]
    pub apps: Vec<AllowedApp>,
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

/// Canonical, comparable form of an executable path.
fn canonical(exe: &Path) -> Result<String> {
    let p = fs::canonicalize(exe)
        .with_context(|| format!("Executable not found: {}", exe.display()))?;
    Ok(p.display().to_string())
}

/// Adds (or re-pins) an executable in the allow list at `list_path`.
fn allow_app_in(list_path: &Path, exe: &Path) -> Result<AllowedApp> {
    let path = canonical(exe)?;
    let entry = AllowedApp {
        sha256: sha256_hex(Path::new(&path))?,
        path,
    };
    let mut list = load_allowlist_from(list_path);
    list.apps
        .retain(|a| !a.path.eq_ignore_ascii_case(&entry.path));
    list.apps.push(entry.clone());
    if let Some(parent) = list_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(list_path, serde_json::to_string_pretty(&list)?)?;
    Ok(entry)
}

pub fn allow_app(exe: &Path) -> Result<AllowedApp> {
    allow_app_in(&allowlist_path(), exe)
}

fn check_launch_in(list: &AllowedApps, exe: &Path) -> Result<()> {
    let path = canonical(exe)?;
    let Some(entry) = list
        .apps
        .iter()
        .find(|a| a.path.eq_ignore_ascii_case(&path))
    else {
        bail!(
            "This elevated vink-agent only launches apps an administrator allowed, and {path} is not one of them. From an administrator PowerShell, run `vink autostart install --elevated --allow-app \"{}\"` (or `--allow-profile <name>`).",
            exe.display()
        );
    };
    let actual = sha256_hex(Path::new(&path))?;
    if !actual.eq_ignore_ascii_case(&entry.sha256) {
        bail!(
            "{path} changed since an administrator allowed it (SHA-256 {actual}, expected {}). If you updated the app, allow it again with `vink autostart install --elevated --allow-app \"{}\"` from an administrator PowerShell.",
            entry.sha256,
            exe.display()
        );
    }
    Ok(())
}

pub fn check_launch_allowed(exe: &Path) -> Result<()> {
    check_launch_in(&load_allowlist(), exe)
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

    #[test]
    fn allows_only_listed_apps_with_matching_hash() {
        let dir = temp_dir("hash");
        let app = dir.join("game.exe");
        let other = dir.join("cmd.exe");
        fs::write(&app, b"original").unwrap();
        fs::write(&other, b"other").unwrap();
        let list_path = dir.join(ALLOWLIST_FILE);

        allow_app_in(&list_path, &app).unwrap();
        let list = load_allowlist_from(&list_path);
        assert!(check_launch_in(&list, &app).is_ok());

        let err = check_launch_in(&list, &other).unwrap_err().to_string();
        assert!(err.contains("not one of them"), "{err}");

        fs::write(&app, b"tampered").unwrap();
        let err = check_launch_in(&list, &app).unwrap_err().to_string();
        assert!(err.contains("changed since"), "{err}");

        // Allowing it again pins the new hash and keeps a single entry.
        allow_app_in(&list_path, &app).unwrap();
        let list = load_allowlist_from(&list_path);
        assert_eq!(list.apps.len(), 1);
        assert!(check_launch_in(&list, &app).is_ok());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn empty_list_allows_nothing() {
        let dir = temp_dir("empty");
        let app = dir.join("game.exe");
        fs::write(&app, b"x").unwrap();
        assert!(check_launch_in(&AllowedApps::default(), &app).is_err());
        let _ = fs::remove_dir_all(dir);
    }
}
