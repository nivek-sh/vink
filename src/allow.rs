//! `vink allow`: the apps the elevated agent may launch for standard clients.
//!
//! The list itself lives in the protected elevated folder (see `policy.rs`),
//! so adding or removing an app needs administrator approval. The elevated
//! agent reads it at every launch: changes apply without a restart.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::policy::{self, LaunchSpec};

/// What `vink allow add` or `remove` names: a profile or an executable.
struct Target {
    exe: PathBuf,
    spec: LaunchSpec,
    profile: Option<String>,
}

fn resolve(target: &str) -> Result<Target> {
    let path = Path::new(target);
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    {
        return Ok(Target {
            exe: path.to_path_buf(),
            spec: LaunchSpec::default(),
            profile: None,
        });
    }
    let (_, prof) = crate::profile::load_profile(target)
        .with_context(|| format!("{target} is neither an .exe nor a profile"))?;
    Ok(Target {
        exe: PathBuf::from(&prof.app.launch_exe),
        spec: LaunchSpec {
            args: prof.app.args.clone(),
            working_dir: prof.app.working_dir.clone(),
            instance: None,
        },
        profile: Some(prof.app.name),
    })
}

/// The target itself and, for each name in `instances`, its copy with the
/// profile's `[instances] args`.
fn resolve_with_copies(target: &str, instances: &[String]) -> Result<Vec<Target>> {
    let base = resolve(target)?;
    let mut out = Vec::new();
    if !instances.is_empty() {
        if base.profile.is_none() {
            bail!(
                "--instance needs a profile: {target} is an executable, so it has no [instances] args"
            );
        }
        let (_, prof) = crate::profile::load_profile(target)?;
        for name in instances {
            let launch = prof.resolve_launch(Some(name))?;
            out.push(Target {
                exe: base.exe.clone(),
                spec: LaunchSpec {
                    args: launch.args,
                    working_dir: base.spec.working_dir.clone(),
                    instance: Some(name.clone()),
                },
                profile: base.profile.clone(),
            });
        }
    }
    out.insert(0, base);
    Ok(out)
}

/// An allowed app as `vink allow list` shows it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    /// A profile that launches it, if there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The named copy of the profile these arguments are for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    pub sha256: String,
    /// The executable changed (or is gone) since it was allowed.
    pub changed: bool,
}

impl Entry {
    /// How `vink allow add` names it.
    pub fn target(&self) -> String {
        match &self.profile {
            Some(name) => name.clone(),
            None => format!("\"{}\"", self.path),
        }
    }
}

fn display_path(path: &str) -> String {
    path.strip_prefix(r"\\?\").unwrap_or(path).to_string()
}

/// The allow list, each app named by the profile that launches it.
pub fn entries() -> Vec<Entry> {
    let profiles: Vec<(String, String)> = crate::profile::list_profiles()
        .into_iter()
        .filter_map(|p| {
            let exe = std::fs::canonicalize(&p.launch_exe).ok()?;
            Some((p.name, exe.display().to_string()))
        })
        .collect();
    policy::load_allowlist()
        .apps
        .into_iter()
        .map(|app| {
            let profile = profiles
                .iter()
                .find(|(_, exe)| exe.eq_ignore_ascii_case(&app.path))
                .map(|(name, _)| name.clone());
            let changed = crate::update::sha256_hex(Path::new(&app.path))
                .map(|h| !h.eq_ignore_ascii_case(&app.sha256))
                .unwrap_or(true);
            Entry {
                path: display_path(&app.path),
                profile,
                instance: app.instance,
                args: app.args.unwrap_or_default(),
                working_dir: app.working_dir.map(|d| display_path(&d)),
                sha256: app.sha256,
                changed,
            }
        })
        .collect()
}

/// `vink allow add <names>` for the apps that changed since they were allowed.
pub fn reallow_command(entries: &[Entry]) -> Option<String> {
    // Allowing an app again covers its copies, so each one is named once.
    let mut changed: Vec<String> = Vec::new();
    for target in entries.iter().filter(|e| e.changed).map(Entry::target) {
        if !changed.contains(&target) {
            changed.push(target);
        }
    }
    (!changed.is_empty()).then(|| format!("vink allow add {}", changed.join(" ")))
}

fn note() -> &'static str {
    if crate::autostart::elevated_parts_installed() {
        "The elevated agent reads this list at every launch; no restart is needed."
    } else {
        "The elevated agent is not installed, so this list has no effect yet. Install it with `vink autostart install --elevated`."
    }
}

/// The exe a `remove` target names: a profile's launch_exe, else the path
/// as given (the app may be gone).
fn exe_to_remove(target: &str) -> Result<PathBuf> {
    match resolve(target) {
        Ok(t) => Ok(t.exe),
        Err(_) if target.to_ascii_lowercase().ends_with(".exe") => Ok(PathBuf::from(target)),
        Err(e) => Err(e),
    }
}

/// Checks what needs no administrator rights before asking for them, so a
/// typo does not cost an approval prompt.
pub fn precheck(action: &crate::cli::AllowCommand) -> Result<()> {
    use crate::cli::AllowCommand;
    match action {
        AllowCommand::Add { targets, instance } => {
            for target in targets {
                for t in resolve_with_copies(target, instance)? {
                    if !t.exe.is_file() {
                        bail!("{} does not exist", t.exe.display());
                    }
                }
            }
        }
        AllowCommand::Remove { targets } => {
            let mut listed = false;
            for target in targets {
                listed |= policy::is_listed(&exe_to_remove(target)?);
            }
            if !listed {
                bail!(
                    "{} {} not in the allow list. `vink allow list` shows it.",
                    targets.join(", "),
                    if targets.len() == 1 { "is" } else { "are" }
                );
            }
        }
        AllowCommand::List => {}
    }
    Ok(())
}

pub fn add(targets: &[String], instances: &[String]) -> Result<serde_json::Value> {
    // Resolve everything first, so a typo changes nothing.
    let resolved = targets
        .iter()
        .map(|t| resolve_with_copies(t, instances))
        .collect::<Result<Vec<_>>>()?;
    let (mut allowed, mut added) = (Vec::new(), Vec::new());
    for t in resolved.into_iter().flatten() {
        let entry = policy::allow_app(&t.exe, &t.spec, &added)?;
        added.push(entry.clone());
        allowed.push(serde_json::json!({
            "profile": t.profile,
            "instance": entry.instance,
            "path": display_path(&entry.path),
            "args": entry.args.unwrap_or_default(),
            "working_dir": entry.working_dir.map(|d| display_path(&d)),
            "sha256": entry.sha256,
        }));
    }
    Ok(serde_json::json!({ "allowed": allowed, "note": note() }))
}

pub fn list() -> serde_json::Value {
    let entries = entries();
    let mut out = serde_json::json!({
        "list": policy::allowlist_path().display().to_string(),
        "apps": entries,
    });
    if let Some(cmd) = reallow_command(&entries) {
        out["fix"] = format!(
            "Some apps changed since they were allowed, so the elevated agent refuses them. Allow their current version with `{cmd}` (Windows asks for administrator approval)."
        )
        .into();
    }
    if entries.is_empty() {
        out["note"] = "Nothing is allowed. Add apps with `vink allow add <profile or exe>`.".into();
    }
    out
}

pub fn remove(targets: &[String]) -> Result<serde_json::Value> {
    let mut removed = Vec::new();
    let mut not_listed = Vec::new();
    for target in targets {
        match policy::disallow_app(&exe_to_remove(target)?)? {
            Some(app) => removed.push(display_path(&app.path)),
            None => not_listed.push(target.clone()),
        }
    }
    if removed.is_empty() {
        bail!(
            "{} {} not in the allow list. `vink allow list` shows it.",
            not_listed.join(", "),
            if not_listed.len() == 1 { "is" } else { "are" }
        );
    }
    Ok(serde_json::json!({ "removed": removed, "not_listed": not_listed }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(profile: Option<&str>, path: &str, changed: bool) -> Entry {
        Entry {
            path: path.into(),
            profile: profile.map(Into::into),
            instance: None,
            args: Vec::new(),
            working_dir: None,
            sha256: String::new(),
            changed,
        }
    }

    #[test]
    fn reallow_names_changed_apps_by_profile_or_path() {
        let entries = [
            entry(Some("fl27"), r"C:\Games\FL\start.exe", true),
            // A copy of the same profile.
            entry(Some("fl27"), r"C:\Games\FL\start.exe", true),
            entry(None, r"C:\Tools\tool.exe", true),
            entry(Some("notepad"), r"C:\Windows\notepad.exe", false),
        ];
        assert_eq!(
            reallow_command(&entries).unwrap(),
            r#"vink allow add fl27 "C:\Tools\tool.exe""#
        );
        assert_eq!(reallow_command(&entries[3..]), None);
    }

    #[test]
    fn executables_are_targets_without_a_profile() {
        let t = resolve(r"C:\Games\Does Not Exist\game.exe").unwrap();
        assert!(t.profile.is_none());
        assert!(t.spec.args.is_empty());
        assert!(resolve("no-such-profile-xyz").is_err());
    }

    #[test]
    fn copies_are_allowed_with_their_own_arguments() {
        let dir = std::env::temp_dir().join(format!("vink-allow-copies-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let profile = dir.join("game.toml");
        std::fs::write(
            &profile,
            r#"
[app]
name = "game"
launch_exe = 'C:\Games\game.exe'
args = ["-windowed"]

[instances]
args = ["-save={instance}"]
"#,
        )
        .unwrap();
        let spec = profile.display().to_string();
        let found = resolve_with_copies(&spec, &["b".into()]).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].spec.args, ["-windowed"]);
        assert_eq!(found[0].spec.instance, None);
        assert_eq!(found[1].spec.args, ["-windowed", "-save=b"]);
        assert_eq!(found[1].spec.instance.as_deref(), Some("b"));
        assert!(resolve_with_copies(&spec, &["../x".into()]).is_err());
        assert!(resolve_with_copies(r"C:\Games\game.exe", &["b".into()]).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
