//! The folders an instance has its own version of.
//!
//! `vink_shim.dll` keeps them apart inside the app (`files.rs` in
//! `crates/vink-shim` explains how). This side decides where an instance
//! keeps its files, and which folders are separated.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, HANDLE, HLOCAL, LocalFree,
};
use windows::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
use windows::Win32::Security::{
    AccessCheck, DACL_SECURITY_INFORMATION, GENERIC_MAPPING, GROUP_SECURITY_INFORMATION,
    GetTokenInformation, OWNER_SECURITY_INFORMATION, PRIVILEGE_SET, PSECURITY_DESCRIPTOR,
    TOKEN_LINKED_TOKEN, TOKEN_QUERY, TokenLinkedToken,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_ALL_ACCESS, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::{
    FOLDERID_Documents, FOLDERID_LocalAppData, FOLDERID_LocalAppDataLow, FOLDERID_Profile,
    FOLDERID_RoamingAppData, FOLDERID_SavedGames, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};
use windows::core::{BOOL, HSTRING};

use crate::protocol::Instance;

/// Metadata file written at the root of each instance store
/// (`%LOCALAPPDATA%\vink\instances\<app_key>\<instance>\.vink-instance.json`).
///
/// Safe against collisions with mirrored app files: mirrored entries directly
/// under a store are always single-letter drive folders (`C`, `D`, ...), and
/// `vink-shim`'s `Files::place` rejects any direct store child whose name is
/// longer than one character, while `Files::stored` and `Files::list` only ever
/// touch paths under `<store>\<drive>\<subfolder>`.
pub const METADATA_FILE: &str = ".vink-instance.json";

/// Environment variable controlling the total store size warning (in MiB; 0 disables).
pub const WARN_LIMIT_ENV: &str = "VINK_INSTANCES_WARN_MB";

/// Default total store size warning limit: 5 GiB (5120 MiB).
pub const DEFAULT_WARN_LIMIT_MB: u64 = 5_120;

const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const MS_PER_DAY: u64 = 86_400_000;

/// Metadata recorded in `<store>\.vink-instance.json` on launch or deploy.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoreMetadata {
    /// Normalized executable path (`C:\...`).
    pub exe: String,
    /// Profile name when launched or deployed via a profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Separated folders (`C:\...`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<String>,
    /// Milliseconds since the Unix epoch when the store was first recorded.
    pub created_ms: u64,
    /// Milliseconds since the Unix epoch when the store was last launched or deployed to.
    pub last_used_ms: u64,
}

/// Summary of one instance store on disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstanceStoreInfo {
    pub app_key: String,
    /// Executable path, when known from metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe: Option<String>,
    /// Profile name, when known from metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    pub instance: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<String>,
    pub size_bytes: u64,
    pub files: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_ms: Option<u64>,
    pub last_used_ms: u64,
    pub running: bool,
    pub store: String,
}

impl InstanceStoreInfo {
    /// Best human-readable label for the app: profile, exe path, or store key.
    fn display_app(&self) -> &str {
        self.profile
            .as_deref()
            .or(self.exe.as_deref())
            .unwrap_or(&self.app_key)
    }
}

/// Output of `vink instances` / `vink_instances(action: "list")`.
#[derive(Debug, Clone, Serialize)]
pub struct InstancesListReport {
    pub stores_dir: String,
    pub agent_running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub instances: Vec<InstanceStoreInfo>,
    pub total_size_bytes: u64,
    pub total_files: u64,
    pub warn_limit_mb: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// A store that `vink instances rm` refused to delete.
#[derive(Debug, Clone, Serialize)]
pub struct SkippedStore {
    pub app_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    pub instance: String,
    pub store: String,
    pub reason: String,
}

/// Output of `vink instances rm` / `vink_instances(action: "remove")`.
#[derive(Debug, Clone, Serialize)]
pub struct InstancesRemoveReport {
    pub dry_run: bool,
    pub agent_running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub removed: Vec<InstanceStoreInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<SkippedStore>,
    pub freed_bytes: u64,
    pub removed_files: u64,
}

/// Which instance stores to remove.
#[derive(Debug, Clone)]
pub enum RemoveSelector {
    One { target: String, instance: String },
    All,
    OlderThanDays(u64),
}

/// Which instances are currently running in the Child Session.
#[derive(Debug, Clone, Default)]
pub struct RunningState {
    /// Lowercased identifiers: `<profile>@<instance>`, `<app_key>@<instance>`,
    /// or any live run's `label`.
    pub labels: HashSet<String>,
    /// Whether the agent answered the query.
    pub agent_running: bool,
    /// Why nobody knows what is running: an agent is there, but it did not
    /// answer. Nothing is deleted in that case.
    pub unknown: Option<String>,
}

impl RunningState {
    /// Builds a running state from a set of labels (used by tests).
    #[cfg(test)]
    pub fn from_labels<I, S>(labels: I, agent_running: bool) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self {
            labels: labels
                .into_iter()
                .map(|s| s.as_ref().to_lowercase())
                .collect(),
            agent_running,
            unknown: None,
        }
    }

    /// Queries the live agent on `port` for running instances.
    ///
    /// Without an agent, nothing runs in the session (`agent_running` is
    /// false). An agent that is there but busy, older or failing is another
    /// matter: its apps may be running, so the answer is `unknown`.
    pub fn query_agent(port: u16) -> Self {
        let req = crate::protocol::AgentRequest::Runs {
            run_id: None,
            label: None,
        };
        let unknown =
            match crate::agent::send_request_with_timeout(port, &req, Duration::from_secs(3)) {
                Ok(crate::protocol::AgentResponse::Ok { data }) => {
                    return Self::from_runs_json(&data["runs"]);
                }
                Ok(crate::protocol::AgentResponse::Error { message, .. }) => Some(message),
                Err(e) if no_agent(&e) => None,
                Err(e) => Some(format!("{e:#}")),
            };
        Self {
            labels: HashSet::new(),
            agent_running: false,
            unknown,
        }
    }

    /// Extracts running instance identifiers from the agent's `runs` JSON array.
    pub fn from_runs_json(runs: &serde_json::Value) -> Self {
        let mut labels = HashSet::new();
        for run in runs.as_array().into_iter().flatten() {
            if run["running"].as_bool() != Some(true) {
                continue;
            }
            let exe_key = run["exe"].as_str().and_then(|e| app_key(Path::new(e)).ok());
            if let Some(label) = run["label"].as_str() {
                labels.insert(label.to_lowercase());
                // Also link by `<app_key>@<instance>` so stores without metadata
                // or from an older agent without `RunInfo.instance` still match.
                if let (Some(key), Some((_, inst))) = (&exe_key, label.rsplit_once('@'))
                    && !inst.is_empty()
                {
                    labels.insert(format!("{key}@{inst}").to_lowercase());
                }
            }
            if let (Some(key), Some(inst)) = (&exe_key, run["instance"].as_str())
                && !inst.is_empty()
            {
                labels.insert(format!("{key}@{inst}").to_lowercase());
            }
        }
        Self {
            labels,
            agent_running: true,
            unknown: None,
        }
    }

    /// What to tell the user when the agent gave no list of runs.
    fn note(&self) -> Option<String> {
        match &self.unknown {
            Some(reason) => Some(format!(
                "the agent did not answer ({reason}): running instances are not marked"
            )),
            None => (!self.agent_running).then(|| "agent not running".to_string()),
        }
    }

    pub(crate) fn is_running(&self, profile: Option<&str>, app_key: &str, instance: &str) -> bool {
        let inst = instance.to_lowercase();
        if let Some(p) = profile
            && self
                .labels
                .contains(&format!("{}@{inst}", p.to_lowercase()))
        {
            return true;
        }
        self.labels
            .contains(&format!("{}@{inst}", app_key.to_lowercase()))
    }
}

/// Whether `error` says that no agent serves the pipe, rather than that one
/// is there and did not answer.
pub(crate) fn no_agent(error: &anyhow::Error) -> bool {
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    error.chain().any(|cause| {
        cause
            .downcast_ref::<windows::core::Error>()
            .is_some_and(|e| e.code() == ERROR_FILE_NOT_FOUND.to_hresult())
    })
}

/// Root directory of all instance stores (`%LOCALAPPDATA%\vink\instances`).
pub fn stores_root() -> Result<PathBuf> {
    #[cfg(test)]
    if let Some(root) = elsewhere::root() {
        return Ok(root);
    }
    Ok(known_folder("localappdata")?.join(r"vink\instances"))
}

/// Lets a test keep instances, states, generations and cases in a folder of
/// its own, instead of with the user's.
#[cfg(test)]
pub(crate) mod elsewhere {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    thread_local!(static ROOT: RefCell<Option<PathBuf>> = const { RefCell::new(None) });

    pub fn root() -> Option<PathBuf> {
        ROOT.with_borrow(Clone::clone)
    }

    /// Runs `work` as if `%LOCALAPPDATA%\vink` were `home`, in this thread.
    pub fn with<T>(home: &Path, work: impl FnOnce() -> T) -> T {
        struct Back(Option<PathBuf>);
        impl Drop for Back {
            fn drop(&mut self) {
                ROOT.replace(self.0.take());
            }
        }
        let _back = Back(ROOT.replace(Some(home.join("instances"))));
        work()
    }
}

/// Configured total store size warning limit in MiB (`VINK_INSTANCES_WARN_MB`,
/// default 5120 MiB = 5 GiB; 0 disables the warning).
pub fn configured_warn_limit_mb() -> u64 {
    std::env::var(WARN_LIMIT_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_WARN_LIMIT_MB)
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn time_to_ms(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub(crate) fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

fn is_dir_attr(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0
}

/// An instance's own files.
#[derive(Debug, Clone)]
pub struct Files {
    /// Where they are kept, mirroring the original paths, drive first:
    /// `C:\Game\app.log` is `<store>\C\Game\app.log`.
    pub store: PathBuf,
    /// The separated folders, as `C:\...`.
    pub folders: Vec<PathBuf>,
}

/// `path` as `C:\...`, without `\\?\`, `..` or a final `\`.
pub(crate) fn plain(path: &Path) -> Result<PathBuf> {
    let full = std::path::absolute(path)
        .with_context(|| format!("{} is not a valid path", path.display()))?;
    let text = full.to_string_lossy();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    Ok(PathBuf::from(text.trim_end_matches('\\')))
}

/// What an app's instances are kept under: its name, to recognize it, and
/// its path, because two apps can share a name.
pub(crate) fn app_key(exe: &Path) -> Result<String> {
    let exe = plain(exe)?;
    let hash = Sha256::digest(exe.to_string_lossy().to_lowercase().as_bytes());
    let name: String = exe
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .take(40)
        .collect();
    Ok(format!(
        "{name}-{:02x}{:02x}{:02x}{:02x}",
        hash[0], hash[1], hash[2], hash[3]
    ))
}

/// Subfolder under an instance's store used for `{instance_dir}`.
///
/// Mirrored paths live under single-character drive letters (`C\...`, `D\...`),
/// so a multi-character name never collides with them and `vink_shim.dll`'s
/// file hook ignores it even when a parent folder such as `{localappdata}` is
/// separated.
pub(crate) const INSTANCE_DATA_SUBDIR: &str = "data";

/// Added to the name of an original that the instance must not see. The
/// shim's `files.rs` writes and reads these marks.
pub(crate) const DELETED_MARK: &str = ".vink-deleted";

/// Where `%LOCALAPPDATA%\vink\instances` lives.
fn store_in(base: &Path, exe: &Path, name: &str) -> Result<PathBuf> {
    crate::protocol::check_instance_name(name)?;
    Ok(base.join(app_key(exe)?).join(name))
}

/// Where `name` of `exe` keeps its files: mirrored folders and `{instance_dir}`.
pub fn store_dir(exe: &Path, name: &str) -> Result<PathBuf> {
    store_in(&stores_root()?, exe, name)
}

/// The `{instance_dir}` folder belonging to `name` of `exe` (`<store>\data`).
pub fn instance_dir(exe: &Path, name: &str) -> Result<PathBuf> {
    Ok(store_dir(exe, name)?.join(INSTANCE_DATA_SUBDIR))
}

#[cfg(test)]
pub(crate) fn instance_dir_in(base: &Path, exe: &Path, name: &str) -> Result<PathBuf> {
    Ok(store_in(base, exe, name)?.join(INSTANCE_DATA_SUBDIR))
}

/// Deletes everything kept for `name` of `exe` (mirrored folders and `{instance_dir}`).
pub fn forget(exe: &Path, name: &str) -> Result<()> {
    forget_dir(&store_dir(exe, name)?)
}

/// How long to insist: Windows lets go of the files of an app a moment after
/// it ends, and later if it crashed.
const FORGET_WAIT: Duration = Duration::from_secs(10);

pub(crate) fn forget_dir(store: &Path) -> Result<()> {
    let deadline = Instant::now() + FORGET_WAIT;
    loop {
        match remove_store(store) {
            Err(e) if in_use(&e) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            done => return done,
        }
    }
}

/// Whether somebody has a file open, or a program runs from it.
fn in_use(e: &anyhow::Error) -> bool {
    let code = e
        .downcast_ref::<std::io::Error>()
        .and_then(|e| e.raw_os_error());
    let codes = [ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION];
    codes.iter().any(|c| code == Some(c.0 as i32))
}

/// Values available to `{variable}` placeholders in `[instances]` settings.
pub struct TemplateVars<'a> {
    pub exe: &'a Path,
    /// Present for named-instance templates (`args`, `env`), absent for `folders`.
    pub instance: Option<InstanceVars<'a>>,
}

/// Per-instance values for `{instance}` and `{instance_dir}`.
pub struct InstanceVars<'a> {
    pub name: &'a str,
    pub dir: &'a Path,
}

pub(crate) fn known_folder(variable: &str) -> Result<PathBuf> {
    let id = match variable {
        "documents" => FOLDERID_Documents,
        "appdata" => FOLDERID_RoamingAppData,
        "localappdata" => FOLDERID_LocalAppData,
        "locallow" => FOLDERID_LocalAppDataLow,
        "saved_games" => FOLDERID_SavedGames,
        "user" => FOLDERID_Profile,
        _ => bail!(
            "{{{variable}}} is not known: use {{app_dir}}, {{documents}}, {{appdata}}, {{localappdata}}, {{locallow}}, {{saved_games}} or {{user}}"
        ),
    };
    known_folder_path(&id).with_context(|| format!("Windows has no folder for {{{variable}}}"))
}

/// Where a Windows known folder is.
pub(crate) fn known_folder_path(id: &windows::core::GUID) -> Result<PathBuf> {
    // SAFETY: the returned text is copied before it is freed.
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)?;
        let text = path.to_string();
        CoTaskMemFree(Some(path.as_ptr().cast()));
        Ok(PathBuf::from(text?))
    }
}

/// Resolves one `{variable}` name, returning `(value, is_path)`.
fn resolve_variable(variable: &str, vars: &TemplateVars<'_>) -> Result<(String, bool)> {
    if let Some(inst) = &vars.instance {
        match variable {
            "instance" => return Ok((inst.name.to_string(), false)),
            "instance_dir" => return Ok((inst.dir.display().to_string(), true)),
            _ => {}
        }
    }
    let path = match variable {
        "app_dir" => plain(vars.exe)?
            .parent()
            .context("The app has no folder")?
            .to_path_buf(),
        "documents" | "appdata" | "localappdata" | "locallow" | "saved_games" | "user" => {
            known_folder(variable)?
        }
        _ => {
            if vars.instance.is_some() {
                bail!(
                    "{{{variable}}} is not known: use {{instance}}, {{instance_dir}}, {{app_dir}}, {{documents}}, {{appdata}}, {{localappdata}}, {{locallow}}, {{saved_games}} or {{user}}"
                );
            }
            bail!(
                "{{{variable}}} is not known: use {{app_dir}}, {{documents}}, {{appdata}}, {{localappdata}}, {{locallow}}, {{saved_games}} or {{user}}"
            );
        }
    };
    Ok((path.display().to_string(), true))
}

/// Expands `{variable}` placeholders in `template`.
///
/// Returns the expanded text and whether `{instance_dir}` was referenced.
/// After any path variable (`{instance_dir}`, `{app_dir}`, `{documents}`, ...),
/// forward slashes in the following text become backslashes so paths passed to
/// Windows apps use native separators.
pub fn expand_template(template: &str, vars: &TemplateVars<'_>) -> Result<(String, bool)> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    let mut in_path = false;
    let mut used_instance_dir = false;

    let push_literal = |out: &mut String, text: &str, in_path: bool| {
        if !in_path {
            out.push_str(text);
            return;
        }
        let mut chars = text.chars().peekable();
        if out.ends_with('\\') && matches!(chars.peek(), Some('/' | '\\')) {
            chars.next();
        }
        for ch in chars {
            out.push(if ch == '/' { '\\' } else { ch });
        }
    };

    while let Some(open) = rest.find('{') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            break;
        };
        if let Some(nested) = after_open[..close].find('{') {
            push_literal(&mut out, &rest[..open + 1 + nested], in_path);
            rest = &rest[open + 1 + nested..];
            continue;
        }
        push_literal(&mut out, &rest[..open], in_path);
        let variable = &after_open[..close];
        let (value, is_path) = resolve_variable(variable, vars)?;
        if variable == "instance_dir" {
            used_instance_dir = true;
        }
        out.push_str(&value);
        in_path |= is_path;
        rest = &after_open[close + 1..];
    }
    push_literal(&mut out, rest, in_path);
    Ok((out, used_instance_dir))
}

/// A folder from the settings, with its `{variable}` resolved.
fn expand(folder: &str, exe: &Path) -> Result<PathBuf> {
    let (expanded, _) = expand_template(
        folder,
        &TemplateVars {
            exe,
            instance: None,
        },
    )?;
    let path = PathBuf::from(&expanded);
    ensure!(
        path.is_absolute(),
        "{folder:?} is not a full path: start it with a drive or a {{variable}}"
    );
    let path = plain(&path)?;
    let text = path.to_string_lossy();
    ensure!(
        text.as_bytes().get(1) == Some(&b':') && text.len() > 3 && !text.contains(['\n', '|']),
        "{folder:?} cannot be separated: it must be a folder on a local drive, and not all of it"
    );
    Ok(path)
}

impl Files {
    /// The files of `instance` of the app `exe`, or `None` if it shares all
    /// of them with the other copies.
    pub fn of(exe: &Path, instance: &Instance) -> Result<Option<Self>> {
        instance.check()?;
        Self::in_store(&store_dir(exe, &instance.name)?, exe, &instance.folders)
    }

    /// The same for `folders` of the app `exe`, kept in `store`.
    pub fn in_store(store: &Path, exe: &Path, folders: &[String]) -> Result<Option<Self>> {
        if folders.is_empty() {
            return Ok(None);
        }
        Ok(Some(Self {
            store: store.to_path_buf(),
            folders: folders
                .iter()
                .map(|f| expand(f, exe))
                .collect::<Result<_>>()?,
        }))
    }

    /// Creates the separated folders in the store, and returns the
    /// environment that tells the shim about them.
    pub fn prepare(&self) -> Result<[(&'static str, String); 2]> {
        // The client puts it right before it asks for a launch. This side
        // may be the elevated agent, which moves nothing in here.
        ensure!(
            !crate::swap::interrupted(&self.store),
            "A change to the files in {} was interrupted. `vink run` and `vink launch` with this instance undo it before they start the app: update vink if yours does not",
            self.store.display()
        );
        let mut lines = Vec::new();
        for folder in &self.folders {
            let stored = self.stored(folder).context("Not a separated folder")?;
            std::fs::create_dir_all(&stored)
                .with_context(|| format!("Could not create {}", stored.display()))?;
            let mut line = folder.display().to_string();
            // Files opened through a link tell the path it leads to.
            if let Ok(real) = std::fs::canonicalize(folder) {
                let real = plain(&real)?.display().to_string();
                if !real.eq_ignore_ascii_case(&line) && real.as_bytes().get(1) == Some(&b':') {
                    line = format!("{line}|{real}");
                }
            }
            lines.push(line);
        }
        Ok([
            ("VINK_INSTANCE_FILES", self.store.display().to_string()),
            ("VINK_INSTANCE_FOLDERS", lines.join("\n")),
        ])
    }

    /// The instance's version of `path`, or `None` if `path` is not in a
    /// separated folder.
    pub fn stored(&self, path: &Path) -> Option<PathBuf> {
        let path = plain(path).ok()?;
        let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
        let wanted = lower(&path);
        self.folders
            .iter()
            .any(|f| wanted.starts_with(lower(f)))
            .then(|| {
                let text = path.to_string_lossy();
                let (drive, rest) = (&text[..1], text[2..].trim_start_matches('\\'));
                self.store.join(drive).join(rest)
            })
    }

    /// Records or updates `.vink-instance.json` in this store with the app's
    /// path, optional profile name, separated folders, and timestamps.
    /// Preserves an existing `created_ms` and (when `profile` is `None`) any
    /// previously recorded `profile`.
    pub fn record_metadata(&self, exe: &Path, profile: Option<&str>) -> Result<()> {
        write_store_metadata(&self.store, exe, profile, &self.folders, now_ms())
    }

    /// Deletes the instance's files: it starts from the originals again.
    pub fn forget(&self) -> Result<()> {
        forget_dir(&self.store)
    }

    /// Fails unless a standard user can change every separated folder.
    ///
    /// A standard user can write to the store. For an elevated app, that is
    /// as good as writing to the original folder: they could put a DLL in
    /// it. So the elevated agent only separates folders where they could
    /// do so anyway.
    pub fn check_standard_user_can_write(&self) -> Result<()> {
        let token = standard_token()?;
        for folder in &self.folders {
            let exists = folder.is_dir();
            // What is missing would be created in the closest folder there is.
            let closest = folder.ancestors().find(|f| f.is_dir());
            let inside = std::fs::read_dir(folder).into_iter().flatten().flatten();
            let checked = closest
                .map(Path::to_path_buf)
                .into_iter()
                .chain(inside.filter(|_| exists).map(|e| e.path()));
            for path in checked {
                ensure!(
                    can_write(&token, &path)?,
                    "The elevated agent cannot separate {}: changing {} needs administrator rights. Leave that folder out of the instance's folders.",
                    folder.display(),
                    path.display()
                );
            }
        }
        Ok(())
    }
}

struct Token(HANDLE);

impl Drop for Token {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// This user's token without administrator rights.
fn standard_token() -> Result<Token> {
    unsafe {
        let mut own = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut own)?;
        let own = Token(own);
        let mut linked = TOKEN_LINKED_TOKEN::default();
        let mut len = 0;
        GetTokenInformation(
            own.0,
            TokenLinkedToken,
            Some((&raw mut linked).cast()),
            std::mem::size_of_val(&linked) as u32,
            &mut len,
        )
        .context("This account has no standard rights to compare with")?;
        Ok(Token(linked.LinkedToken))
    }
}

/// Whether the user of `token` can write to a file, or add to a folder.
fn can_write(token: &Token, path: &Path) -> Result<bool> {
    let wanted = FILE_ADD_FILE.0 | FILE_ADD_SUBDIRECTORY.0;
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the descriptor is freed once, after its last use.
    unsafe {
        GetNamedSecurityInfoW(
            &HSTRING::from(path),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            None,
            None,
            None,
            None,
            &mut descriptor,
        )
        .ok()
        .with_context(|| format!("Could not read who can change {}", path.display()))?;
        let mapping = GENERIC_MAPPING {
            GenericRead: FILE_GENERIC_READ.0,
            GenericWrite: FILE_GENERIC_WRITE.0,
            GenericExecute: FILE_GENERIC_EXECUTE.0,
            GenericAll: FILE_ALL_ACCESS.0,
        };
        let mut privileges = PRIVILEGE_SET::default();
        let mut len = std::mem::size_of_val(&privileges) as u32;
        let (mut granted, mut allowed) = (0, BOOL(0));
        let checked = AccessCheck(
            descriptor,
            token.0,
            wanted,
            &mapping,
            Some(&mut privileges),
            &mut len,
            &mut granted,
            &mut allowed,
        );
        LocalFree(Some(HLOCAL(descriptor.0)));
        checked.with_context(|| format!("Could not check who can change {}", path.display()))?;
        Ok(allowed.as_bool())
    }
}

/// Writes or updates `<store>\.vink-instance.json`.
pub fn write_store_metadata(
    store: &Path,
    exe: &Path,
    profile: Option<&str>,
    folders: &[PathBuf],
    timestamp_ms: u64,
) -> Result<()> {
    std::fs::create_dir_all(store)
        .with_context(|| format!("Could not create {}", store.display()))?;
    // The elevated agent writes here too, and a standard user can change this
    // folder: a link in the way would make it write somewhere else.
    let path = store.join(METADATA_FILE);
    for place in [store, path.as_path()] {
        if std::fs::symlink_metadata(place).is_ok_and(|m| is_reparse_point(&m)) {
            bail!("{} is a link: not writing through it", place.display());
        }
    }
    let existing = read_store_metadata(store);
    let exe_norm = plain(exe)
        .unwrap_or_else(|_| exe.to_path_buf())
        .display()
        .to_string();
    let meta = StoreMetadata {
        exe: exe_norm,
        profile: profile
            .map(str::to_string)
            .or_else(|| existing.as_ref().and_then(|m| m.profile.clone())),
        folders: folders.iter().map(|f| f.display().to_string()).collect(),
        created_ms: existing.map_or(timestamp_ms, |m| m.created_ms),
        last_used_ms: timestamp_ms,
    };
    let json = serde_json::to_string_pretty(&meta)?;
    std::fs::write(&path, json).with_context(|| format!("Could not write {}", path.display()))
}

/// Reads `<store>\.vink-instance.json` if present and valid.
pub fn read_store_metadata(store: &Path) -> Option<StoreMetadata> {
    let path = store.join(METADATA_FILE);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if is_reparse_point(&meta) || !meta.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(&path).ok()?;
    serde_json::from_str(&text).ok()
}

/// Deletes an instance store directory without ever following symlinks,
/// NTFS junctions or other reparse points out of the store.
///
/// Shared by `--fresh` (`Files::forget`) and `vink instances rm`.
pub fn remove_store(store: &Path) -> Result<()> {
    match remove_tree_no_follow(store) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e).with_context(|| {
            format!(
                "Could not delete {}. Is the instance still running?",
                store.display()
            )
        }),
        _ => Ok(()),
    }
}

fn remove_tree_no_follow(path: &Path) -> std::io::Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if is_reparse_point(&meta) {
        // Delete only the link or junction itself; never descend into its target.
        return if is_dir_attr(&meta) {
            std::fs::remove_dir(path)
        } else {
            std::fs::remove_file(path)
        };
    }
    if meta.is_dir() {
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            remove_tree_no_follow(&entry.path())?;
        }
        std::fs::remove_dir(path)
    } else {
        remove_regular_file(path, &meta)
    }
}

fn remove_regular_file(path: &Path, meta: &std::fs::Metadata) -> std::io::Result<()> {
    use std::os::windows::fs::MetadataExt;
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e)
            if e.kind() == std::io::ErrorKind::PermissionDenied
                && meta.file_attributes() & FILE_ATTRIBUTE_READONLY != 0 =>
        {
            let mut perms = meta.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = std::fs::set_permissions(path, perms);
            std::fs::remove_file(path)
        }
        Err(e) => Err(e),
    }
}

struct StoreStats {
    size_bytes: u64,
    files: u64,
    newest_mtime_ms: u64,
}

/// Counts app files and bytes in `store` without following reparse points and
/// without counting the root `.vink-instance.json` metadata file.
fn measure_store(store: &Path) -> StoreStats {
    let Ok(root_meta) = std::fs::symlink_metadata(store) else {
        return StoreStats {
            size_bytes: 0,
            files: 0,
            newest_mtime_ms: 0,
        };
    };
    let mut stats = StoreStats {
        size_bytes: 0,
        files: 0,
        newest_mtime_ms: root_meta.modified().map(time_to_ms).unwrap_or(0),
    };
    if is_reparse_point(&root_meta) || !root_meta.is_dir() {
        return stats;
    }
    let mut stack = vec![store.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let is_store_root = dir == store;
        for entry in entries.flatten() {
            if is_store_root
                && entry
                    .file_name()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(METADATA_FILE)
            {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if let Ok(m) = meta.modified() {
                stats.newest_mtime_ms = stats.newest_mtime_ms.max(time_to_ms(m));
            }
            // Never follow junctions or symlinks out of the store.
            if is_reparse_point(&meta) {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                stats.files += 1;
                stats.size_bytes = stats.size_bytes.saturating_add(meta.len());
            }
        }
    }
    stats
}

/// Warning text when total store size exceeds `warn_limit_mb` MiB (0 disables).
pub fn size_warning(total_bytes: u64, warn_limit_mb: u64) -> Option<String> {
    if warn_limit_mb == 0 {
        return None;
    }
    size_warning_bytes(total_bytes, warn_limit_mb.saturating_mul(1024 * 1024))
}

fn size_warning_bytes(total_bytes: u64, limit_bytes: u64) -> Option<String> {
    if limit_bytes == 0 || total_bytes <= limit_bytes {
        return None;
    }
    Some(format!(
        "Instance stores use {} (over the {} limit; set {WARN_LIMIT_ENV} to change, or 0 to disable). Clean up with `vink instances rm --older-than 7` or `vink instances rm --all`.",
        format_bytes(total_bytes),
        format_bytes(limit_bytes),
    ))
}

/// Checks whether the stores under `root` pass `warn_limit_mb` MiB.
pub fn size_warning_in(root: &Path, warn_limit_mb: u64) -> Option<String> {
    if warn_limit_mb == 0 || !root.is_dir() {
        return None;
    }
    let report = list_stores_in(root, &RunningState::default(), warn_limit_mb).ok()?;
    report.warning
}

/// Checks whether the default `%LOCALAPPDATA%\vink\instances` stores pass the
/// configured size warning limit (`VINK_INSTANCES_WARN_MB`).
pub fn default_size_warning() -> Option<String> {
    let limit_mb = configured_warn_limit_mb();
    if limit_mb == 0 {
        return None;
    }
    let root = stores_root().ok()?;
    size_warning_in(&root, limit_mb)
}

/// Lists all instance stores under `root`.
pub fn list_stores_in(
    root: &Path,
    running: &RunningState,
    warn_limit_mb: u64,
) -> Result<InstancesListReport> {
    let mut instances = Vec::new();
    if root.exists() {
        let root_meta = std::fs::symlink_metadata(root)
            .with_context(|| format!("Could not read {}", root.display()))?;
        if !is_reparse_point(&root_meta) && root_meta.is_dir() {
            for app_entry in std::fs::read_dir(root)
                .with_context(|| format!("Could not list {}", root.display()))?
            {
                let Ok(app_entry) = app_entry else {
                    continue;
                };
                let app_path = app_entry.path();
                let Ok(app_meta) = std::fs::symlink_metadata(&app_path) else {
                    continue;
                };
                if is_reparse_point(&app_meta) || !app_meta.is_dir() {
                    continue;
                }
                let app_key_name = app_entry.file_name().to_string_lossy().into_owned();
                let Ok(inst_entries) = std::fs::read_dir(&app_path) else {
                    continue;
                };
                for inst_entry in inst_entries.flatten() {
                    let store_path = inst_entry.path();
                    let Ok(inst_meta) = std::fs::symlink_metadata(&store_path) else {
                        continue;
                    };
                    if is_reparse_point(&inst_meta) || !inst_meta.is_dir() {
                        continue;
                    }
                    let inst_name = inst_entry.file_name().to_string_lossy().into_owned();
                    let meta = read_store_metadata(&store_path);
                    let stats = measure_store(&store_path);
                    let profile = meta.as_ref().and_then(|m| m.profile.clone());
                    let is_running =
                        running.is_running(profile.as_deref(), &app_key_name, &inst_name);
                    let last_used_ms = meta
                        .as_ref()
                        .map(|m| m.last_used_ms)
                        .unwrap_or(stats.newest_mtime_ms);
                    instances.push(InstanceStoreInfo {
                        app_key: app_key_name.clone(),
                        exe: meta.as_ref().map(|m| m.exe.clone()),
                        profile,
                        instance: inst_name,
                        folders: meta.as_ref().map(|m| m.folders.clone()).unwrap_or_default(),
                        size_bytes: stats.size_bytes,
                        files: stats.files,
                        created_ms: meta.as_ref().map(|m| m.created_ms),
                        last_used_ms,
                        running: is_running,
                        store: store_path.display().to_string(),
                    });
                }
            }
        }
    }
    instances.sort_by(|a, b| {
        (
            a.display_app().to_lowercase(),
            a.app_key.to_lowercase(),
            a.instance.to_lowercase(),
        )
            .cmp(&(
                b.display_app().to_lowercase(),
                b.app_key.to_lowercase(),
                b.instance.to_lowercase(),
            ))
    });
    let total_size_bytes: u64 = instances.iter().map(|i| i.size_bytes).sum();
    let total_files: u64 = instances.iter().map(|i| i.files).sum();
    let warning = size_warning(total_size_bytes, warn_limit_mb);
    let note = running.note();
    Ok(InstancesListReport {
        stores_dir: root.display().to_string(),
        agent_running: running.agent_running,
        note,
        instances,
        total_size_bytes,
        total_files,
        warn_limit_mb,
        warning,
    })
}

/// Lists all instance stores under `%LOCALAPPDATA%\vink\instances`, querying
/// the live agent on `port` for running instances.
pub fn list_stores(port: u16, warn_limit_mb: Option<u64>) -> Result<InstancesListReport> {
    let root = stores_root()?;
    let running = RunningState::query_agent(port);
    let limit = warn_limit_mb.unwrap_or_else(configured_warn_limit_mb);
    list_stores_in(&root, &running, limit)
}

/// Stem before the `-<8 hex chars>` suffix of an app store key.
fn app_key_stem(key: &str) -> Option<&str> {
    let (stem, hash) = key.rsplit_once('-')?;
    (hash.len() == 8 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some(stem)
}

fn matches_target_exact(
    store: &InstanceStoreInfo,
    target: &str,
    profile_key: Option<&str>,
    exe_key: Option<&str>,
) -> bool {
    if store
        .profile
        .as_deref()
        .is_some_and(|p| p.eq_ignore_ascii_case(target))
    {
        return true;
    }
    if store.app_key.eq_ignore_ascii_case(target) {
        return true;
    }
    if profile_key.is_some_and(|k| store.app_key.eq_ignore_ascii_case(k)) {
        return true;
    }
    if exe_key.is_some_and(|k| store.app_key.eq_ignore_ascii_case(k)) {
        return true;
    }
    if store
        .exe
        .as_deref()
        .is_some_and(|e| e.eq_ignore_ascii_case(target))
    {
        return true;
    }
    false
}

fn matches_target_name(store: &InstanceStoreInfo, target: &str) -> bool {
    if let Some(exe) = store.exe.as_deref() {
        let p = Path::new(exe);
        if p.file_name()
            .is_some_and(|f| f.to_string_lossy().eq_ignore_ascii_case(target))
            || p.file_stem()
                .is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case(target))
        {
            return true;
        }
    }
    app_key_stem(&store.app_key).is_some_and(|stem| stem.eq_ignore_ascii_case(target))
}

fn stop_hint(store: &InstanceStoreInfo) -> String {
    match &store.profile {
        Some(p) => format!("`vink stop --profile {p} --instance {}`", store.instance),
        None => "`vink stop --run <run_id>` (see `vink runs`)".to_string(),
    }
}

/// Removes matching instance stores under `root` (or previews with `dry_run`).
///
/// Refuses to delete any running instance: for a single target it returns an
/// error telling the user to stop it first; for `--all` and `--older-than` it
/// leaves running instances untouched and reports them under `skipped`.
pub fn remove_stores_in(
    root: &Path,
    selector: &RemoveSelector,
    dry_run: bool,
    running: &RunningState,
    now_ms: u64,
) -> Result<InstancesRemoveReport> {
    if let (Some(reason), false) = (&running.unknown, dry_run) {
        bail!(
            "The agent did not say which instances are running ({reason}), so nothing was deleted. Try again, or close the session first with `vink shutdown`."
        );
    }
    let list = list_stores_in(root, running, 0)?;
    let mut to_remove = Vec::new();
    let mut skipped = Vec::new();

    match selector {
        RemoveSelector::One { target, instance } => {
            let profile_key = crate::profile::load_profile(target)
                .ok()
                .and_then(|(_, p)| app_key(Path::new(&p.app.launch_exe)).ok());
            let exe_key = (target.contains(['\\', '/', ':']))
                .then(|| app_key(Path::new(target)).ok())
                .flatten();

            let inst_matches: Vec<InstanceStoreInfo> = list
                .instances
                .into_iter()
                .filter(|s| s.instance.eq_ignore_ascii_case(instance))
                .collect();

            let mut matched: Vec<InstanceStoreInfo> = inst_matches
                .iter()
                .filter(|s| {
                    matches_target_exact(s, target, profile_key.as_deref(), exe_key.as_deref())
                })
                .cloned()
                .collect();
            if matched.is_empty() {
                matched = inst_matches
                    .into_iter()
                    .filter(|s| matches_target_name(s, target))
                    .collect();
            }

            if matched.is_empty() {
                bail!(
                    "No instance store found for '{target}' instance '{instance}'. Run `vink instances` to list them."
                );
            }
            if matched.len() > 1 {
                let choices: Vec<String> = matched.iter().map(|s| s.app_key.clone()).collect();
                bail!(
                    "Multiple apps match '{target}' with instance '{instance}': {}. Pass the profile name, full exe path, or app key.",
                    choices.join(", ")
                );
            }
            let store = matched.pop().unwrap();
            if store.running {
                bail!(
                    "Instance '{}' of '{}' is running. Stop it first with {}.",
                    store.instance,
                    store.display_app(),
                    stop_hint(&store),
                );
            }
            to_remove.push(store);
        }
        RemoveSelector::All | RemoveSelector::OlderThanDays(_) => {
            let cutoff_ms = match selector {
                RemoveSelector::OlderThanDays(days) => {
                    Some(now_ms.saturating_sub(days.saturating_mul(MS_PER_DAY)))
                }
                _ => None,
            };
            for store in list.instances {
                if let Some(cutoff) = cutoff_ms
                    && store.last_used_ms > cutoff
                {
                    continue;
                }
                if store.running {
                    skipped.push(SkippedStore {
                        reason: format!("running; stop it first with {}", stop_hint(&store)),
                        app_key: store.app_key,
                        exe: store.exe,
                        profile: store.profile,
                        instance: store.instance,
                        store: store.store,
                    });
                } else {
                    to_remove.push(store);
                }
            }
        }
    }

    let mut freed_bytes = 0u64;
    let mut removed_files = 0u64;
    for store in &to_remove {
        if !dry_run {
            let path = Path::new(&store.store);
            remove_store(path)?;
            // Clean up the empty `<app_key>` folder when its last instance goes.
            if let Some(parent) = path.parent()
                && parent != root
            {
                let _ = std::fs::remove_dir(parent);
            }
        }
        freed_bytes = freed_bytes.saturating_add(store.size_bytes);
        removed_files = removed_files.saturating_add(store.files);
    }

    let note = running.note();
    Ok(InstancesRemoveReport {
        dry_run,
        agent_running: running.agent_running,
        note,
        removed: to_remove,
        skipped,
        freed_bytes,
        removed_files,
    })
}

/// Validates CLI/MCP remove options into a single [`RemoveSelector`].
pub fn resolve_remove_selector(
    target: Option<String>,
    instance: Option<String>,
    all: bool,
    older_than_days: Option<u64>,
) -> Result<RemoveSelector> {
    let has_one = target.is_some() || instance.is_some();
    let modes = usize::from(has_one) + usize::from(all) + usize::from(older_than_days.is_some());
    if modes == 0 {
        bail!(
            "Specify what to remove: <profile or app> <instance>, --all, or --older-than <days>."
        );
    }
    if modes > 1 {
        bail!("Choose only one of <profile or app> <instance>, --all, or --older-than <days>.");
    }
    if all {
        return Ok(RemoveSelector::All);
    }
    if let Some(days) = older_than_days {
        return Ok(RemoveSelector::OlderThanDays(days));
    }
    let Some(target) = target else {
        bail!("Pass both <profile or app> and <instance>.");
    };
    if let Some(instance) = instance {
        return Ok(RemoveSelector::One { target, instance });
    }
    if let Some((a, b)) = target.rsplit_once('@')
        && !a.is_empty()
        && !b.is_empty()
    {
        return Ok(RemoveSelector::One {
            target: a.to_string(),
            instance: b.to_string(),
        });
    }
    bail!(
        "Pass an instance name: `vink instances rm <profile or app> <instance>`, or use --all or --older-than <days>."
    );
}

/// Removes matching instance stores under `%LOCALAPPDATA%\vink\instances`.
pub fn remove_stores(
    port: u16,
    selector: &RemoveSelector,
    dry_run: bool,
) -> Result<InstancesRemoveReport> {
    let root = stores_root()?;
    let running = RunningState::query_agent(port);
    remove_stores_in(&root, selector, dry_run, &running, now_ms())
}

/// Formats a byte count for humans (`0 B`, `12.4 KiB`, `3.2 MiB`, `5.0 GiB`).
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if (bytes as f64) < MIB {
        format!("{:.1} KiB", bytes as f64 / KIB)
    } else if (bytes as f64) < GIB {
        format!("{:.1} MiB", bytes as f64 / MIB)
    } else {
        format!("{:.1} GiB", bytes as f64 / GIB)
    }
}

/// Formats Unix milliseconds as `YYYY-MM-DD HH:MMZ`, or `-` when unknown.
pub fn format_timestamp_utc(ms: u64) -> String {
    if ms == 0 {
        return "-".into();
    }
    let secs = ms / 1000;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    // Howard Hinnant's civil-from-days algorithm (days since 1970-01-01).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02} {hour:02}:{min:02}Z")
}

/// Renders `vink instances` as a human-readable table.
pub fn render_list_text(report: &InstancesListReport) -> String {
    let mut out = String::new();
    if let Some(note) = &report.note {
        out.push_str(&format!("Note: {note}.\n"));
    }
    if report.instances.is_empty() {
        out.push_str(&format!("No instance stores in {}.\n", report.stores_dir));
        return out;
    }

    let headers = [
        "APP",
        "PROFILE",
        "INSTANCE",
        "SIZE",
        "FILES",
        "LAST USED",
        "RUNNING",
    ];
    let rows: Vec<[String; 7]> = report
        .instances
        .iter()
        .map(|s| {
            [
                s.exe.clone().unwrap_or_else(|| s.app_key.clone()),
                s.profile.clone().unwrap_or_else(|| "-".into()),
                s.instance.clone(),
                format_bytes(s.size_bytes),
                s.files.to_string(),
                format_timestamp_utc(s.last_used_ms),
                if s.running { "yes".into() } else { "no".into() },
            ]
        })
        .collect();

    let mut widths = [0usize; 7];
    for i in 0..7 {
        widths[i] = headers[i].len();
        for row in &rows {
            widths[i] = widths[i].max(row[i].chars().count());
        }
    }

    let write_row = |out: &mut String, cols: &[String; 7]| {
        for (i, col) in cols.iter().enumerate() {
            if i > 0 {
                out.push_str("  ");
            }
            if i == 6 {
                out.push_str(col);
            } else {
                let w = widths[i];
                out.push_str(&format!("{col:<w$}"));
            }
        }
        out.push('\n');
    };

    let header_row = headers.map(str::to_string);
    write_row(&mut out, &header_row);
    for row in &rows {
        write_row(&mut out, row);
    }

    let count = report.instances.len();
    let noun = if count == 1 { "instance" } else { "instances" };
    let file_noun = if report.total_files == 1 {
        "file"
    } else {
        "files"
    };
    out.push_str(&format!(
        "\nTotal: {count} {noun}, {} {file_noun}, {}\n",
        report.total_files,
        format_bytes(report.total_size_bytes),
    ));

    if let Some(warning) = &report.warning {
        out.push_str(&format!("Warning: {warning}\n"));
    }
    out
}

/// Renders `vink instances rm` for humans.
pub fn render_remove_text(report: &InstancesRemoveReport) -> String {
    let mut out = String::new();
    if let Some(note) = &report.note {
        out.push_str(&format!("Note: {note}.\n"));
    }
    if report.removed.is_empty() && report.skipped.is_empty() {
        out.push_str("Nothing to remove.\n");
        return out;
    }
    if !report.removed.is_empty() {
        let count = report.removed.len();
        let noun = if count == 1 { "instance" } else { "instances" };
        let file_noun = if report.removed_files == 1 {
            "file"
        } else {
            "files"
        };
        if report.dry_run {
            out.push_str(&format!(
                "Would remove {count} {noun} ({} {file_noun}, would free {}):\n",
                report.removed_files,
                format_bytes(report.freed_bytes),
            ));
        } else {
            out.push_str(&format!(
                "Removed {count} {noun} ({} {file_noun}, freed {}):\n",
                report.removed_files,
                format_bytes(report.freed_bytes),
            ));
        }
        for s in &report.removed {
            out.push_str(&format!(
                "  {}  {}  {}  {}\n",
                s.display_app(),
                s.instance,
                format_bytes(s.size_bytes),
                s.store,
            ));
        }
    }
    if !report.skipped.is_empty() {
        out.push_str("Skipped:\n");
        for s in &report.skipped {
            let app = s
                .profile
                .as_deref()
                .or(s.exe.as_deref())
                .unwrap_or(&s.app_key);
            out.push_str(&format!("  {app}  {}  ({})\n", s.instance, s.reason));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instance(folders: &[&str]) -> Instance {
        Instance {
            name: "b".into(),
            objects: Vec::new(),
            folders: folders.iter().map(|f| f.to_string()).collect(),
        }
    }

    #[test]
    fn an_interrupted_change_keeps_the_app_from_starting() {
        let store = std::env::temp_dir().join(format!("vink-prepare-{}", std::process::id()));
        let files = Files {
            store: store.clone(),
            folders: vec![PathBuf::from(r"C:\Saves")],
        };
        let journal = store.join(r".vink-swap\journal.json");
        std::fs::create_dir_all(journal.parent().unwrap()).unwrap();
        files.prepare().unwrap();
        std::fs::remove_dir_all(store.join("C")).unwrap();
        std::fs::write(&journal, "[]").unwrap();
        let refused = files.prepare().unwrap_err();
        assert!(refused.to_string().contains("interrupted"), "{refused}");
        assert!(!store.join("C").exists());
        remove_store(&store).unwrap();
    }

    #[test]
    fn folders_come_from_variables_or_full_paths() {
        let exe = Path::new(r"D:\Games\My Game\bin\game.exe");
        let expanded = |f: &str| expand(f, exe).map(|p| p.display().to_string());
        assert_eq!(expanded("{app_dir}").unwrap(), r"D:\Games\My Game\bin");
        assert_eq!(expanded("{app_dir}/..").unwrap(), r"D:\Games\My Game");
        assert_eq!(
            expanded("{app_dir}/mods/").unwrap(),
            r"D:\Games\My Game\bin\mods"
        );
        assert_eq!(expanded("E:/Data/Saves").unwrap(), r"E:\Data\Saves");
        let documents = expanded("{documents}/My Game").unwrap();
        assert!(documents.ends_with(r"\My Game"), "{documents}");
        for wrong in [
            "mods",
            "{mods}/x",
            r"D:\",
            r"\\server\share\x",
            "D:/a\nD:/b",
            "",
        ] {
            assert!(expanded(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn each_app_and_instance_has_its_own_store() {
        let of = |exe: &str, folders: &[&str]| Files::of(Path::new(exe), &instance(folders));
        assert!(of(r"D:\Game\game.exe", &[]).unwrap().is_none());
        let files = of(r"D:\Game\game.exe", &["{app_dir}"]).unwrap().unwrap();
        // The elevated agent has the path in its verbatim form.
        let same = of(r"\\?\D:\GAME\game.exe", &["{app_dir}"])
            .unwrap()
            .unwrap();
        assert_eq!(files.store, same.store);
        let other = of(r"D:\Other\game.exe", &["{app_dir}"]).unwrap().unwrap();
        assert_ne!(files.store, other.store);
        assert_eq!(
            files.stored(Path::new(r"d:\game\mods\a.dll")).unwrap(),
            files.store.join(r"d\game\mods\a.dll")
        );
        assert!(files.stored(Path::new(r"D:\Games\a.dll")).is_none());
        assert!(files.stored(Path::new(r"D:\Game\..\a.dll")).is_none());
    }

    #[test]
    fn protected_folders_are_told_from_the_users() {
        // Without UAC's two tokens there is nothing to compare.
        let Ok(token) = standard_token() else {
            return;
        };
        // An elevated process gets its standard token; a standard one gets
        // the elevated token, which can write to both.
        let elevated = crate::setup::is_current_process_elevated();
        assert!(can_write(&token, &std::env::temp_dir()).unwrap());
        let windows = std::env::var("SystemRoot").unwrap();
        assert_eq!(
            can_write(&token, Path::new(&windows)).unwrap(),
            !elevated,
            "elevated: {elevated}"
        );
    }

    /// Unique temporary root per test, cleaned up on drop.
    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new(name: &str) -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "vink_instances_test_{name}_{}_{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = remove_tree_no_follow(&self.0);
        }
    }

    fn make_store(
        root: &Path,
        app_key: &str,
        instance: &str,
        files: &[(&str, &[u8])],
        meta: Option<(&str, Option<&str>, &[&str], u64)>,
    ) -> PathBuf {
        let store = root.join(app_key).join(instance);
        std::fs::create_dir_all(&store).unwrap();
        for (rel, bytes) in files {
            let p = store.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, bytes).unwrap();
        }
        if let Some((exe, profile, folders, ts)) = meta {
            let folders: Vec<PathBuf> = folders.iter().map(PathBuf::from).collect();
            write_store_metadata(&store, Path::new(exe), profile, &folders, ts).unwrap();
        }
        store
    }

    #[test]
    fn metadata_preserves_created_and_profile_across_updates() {
        let tmp = TempRoot::new("meta");
        let store = tmp.0.join("game-12345678").join("b");
        let folders = vec![PathBuf::from(r"D:\Games\MyGame")];

        write_store_metadata(
            &store,
            Path::new(r"D:\Games\MyGame\game.exe"),
            Some("mygame"),
            &folders,
            1_700_000_000_000,
        )
        .unwrap();
        // A later launch without a profile keeps the recorded profile and created_ms.
        write_store_metadata(
            &store,
            Path::new(r"\\?\D:\Games\MyGame\game.exe"),
            None,
            &folders,
            1_700_000_060_000,
        )
        .unwrap();

        let meta = read_store_metadata(&store).unwrap();
        assert_eq!(meta.exe, r"D:\Games\MyGame\game.exe");
        assert_eq!(meta.profile.as_deref(), Some("mygame"));
        assert_eq!(meta.folders, vec![r"D:\Games\MyGame"]);
        assert_eq!(meta.created_ms, 1_700_000_000_000);
        assert_eq!(meta.last_used_ms, 1_700_000_060_000);
    }

    #[test]
    fn lists_stores_with_and_without_metadata_and_measures_sizes() {
        let tmp = TempRoot::new("list");
        let key_a = app_key(Path::new(r"D:\Games\Alpha\alpha.exe")).unwrap();
        make_store(
            &tmp.0,
            &key_a,
            "b",
            &[
                (r"D\Games\Alpha\mod.dll", &[1u8; 4096]),
                (r"D\Games\Alpha\cfg\settings.ini", b"k=v"),
            ],
            Some((
                r"D:\Games\Alpha\alpha.exe",
                Some("alpha"),
                &[r"D:\Games\Alpha"],
                1_750_000_000_000,
            )),
        );
        // Legacy store without `.vink-instance.json`.
        make_store(
            &tmp.0,
            "legacy-deadbeef",
            "c",
            &[(r"C\Legacy\save.dat", &[7u8; 512])],
            None,
        );

        let running = RunningState::from_labels(["alpha@b"], true);
        let report = list_stores_in(&tmp.0, &running, DEFAULT_WARN_LIMIT_MB).unwrap();
        assert!(report.agent_running);
        assert!(report.note.is_none());
        assert_eq!(report.instances.len(), 2);
        assert_eq!(report.total_files, 3);
        assert_eq!(report.total_size_bytes, 4096 + 3 + 512);
        assert!(report.warning.is_none());

        let with_meta = report.instances.iter().find(|s| s.instance == "b").unwrap();
        assert_eq!(with_meta.exe.as_deref(), Some(r"D:\Games\Alpha\alpha.exe"));
        assert_eq!(with_meta.profile.as_deref(), Some("alpha"));
        assert_eq!(with_meta.files, 2);
        assert_eq!(with_meta.size_bytes, 4099);
        assert_eq!(with_meta.last_used_ms, 1_750_000_000_000);
        assert!(with_meta.running);

        let legacy = report.instances.iter().find(|s| s.instance == "c").unwrap();
        assert_eq!(legacy.app_key, "legacy-deadbeef");
        assert!(legacy.exe.is_none());
        assert!(legacy.profile.is_none());
        assert_eq!(legacy.files, 1);
        assert_eq!(legacy.size_bytes, 512);
        assert!(legacy.last_used_ms > 0);
        assert!(!legacy.running);

        let table = render_list_text(&report);
        assert!(table.contains("APP"), "{table}");
        assert!(table.contains(r"D:\Games\Alpha\alpha.exe"), "{table}");
        assert!(table.contains("legacy-deadbeef"), "{table}");
        assert!(table.contains("yes"), "{table}");
        assert!(table.contains("no"), "{table}");
        assert!(!table.contains("agent not running"), "{table}");
    }

    #[test]
    fn offline_agent_reports_note_once_and_marks_nothing_running() {
        let tmp = TempRoot::new("offline");
        make_store(
            &tmp.0,
            "app-11223344",
            "b",
            &[(r"C\App\a.txt", b"hi")],
            None,
        );
        make_store(
            &tmp.0,
            "app-11223344",
            "c",
            &[(r"C\App\b.txt", b"hi")],
            None,
        );

        let offline = RunningState::default();
        let report = list_stores_in(&tmp.0, &offline, DEFAULT_WARN_LIMIT_MB).unwrap();
        assert!(!report.agent_running);
        assert_eq!(report.note.as_deref(), Some("agent not running"));
        assert!(report.instances.iter().all(|s| !s.running));

        let text = render_list_text(&report);
        assert_eq!(text.matches("agent not running").count(), 1, "{text}");
    }

    #[test]
    fn nothing_is_deleted_when_the_agent_did_not_answer() {
        let tmp = TempRoot::new("unknown");
        let store = make_store(
            &tmp.0,
            "game-00000001",
            "b",
            &[(r"C\App\a.txt", b"x")],
            None,
        );
        let silent = RunningState {
            unknown: Some("vink-agent is busy".into()),
            ..RunningState::default()
        };

        let error = remove_stores_in(&tmp.0, &RemoveSelector::All, false, &silent, 0)
            .unwrap_err()
            .to_string();
        assert!(error.contains("vink-agent is busy"), "{error}");
        assert!(error.contains("nothing was deleted"), "{error}");
        assert!(store.join(r"C\App\a.txt").is_file());

        // A dry run deletes nothing, so it may answer, and it says why the
        // running column cannot be trusted.
        let report = remove_stores_in(&tmp.0, &RemoveSelector::All, true, &silent, 0).unwrap();
        assert_eq!(report.removed.len(), 1);
        assert!(report.note.unwrap().contains("did not answer"));

        let listed = list_stores_in(&tmp.0, &silent, 0).unwrap();
        assert!(listed.note.unwrap().contains("did not answer"));
    }

    #[test]
    fn the_metadata_is_not_written_through_a_link() {
        let tmp = TempRoot::new("meta-link");
        let outside = tmp.0.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let store = tmp.0.join("game-00000001").join("b");
        std::fs::create_dir_all(store.parent().unwrap()).unwrap();
        let linked = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&store)
            .arg(&outside)
            .output()
            .unwrap();
        assert!(linked.status.success(), "{linked:?}");

        let error = write_store_metadata(&store, Path::new(r"C:\Game\game.exe"), None, &[], 1)
            .unwrap_err()
            .to_string();
        assert!(error.contains("is a link"), "{error}");
        assert!(!outside.join(METADATA_FILE).exists());
    }

    #[test]
    fn running_detection_matches_profile_and_profileless_runs() {
        let exe_a = r"D:\Games\A\game.exe";
        let exe_b = r"D:\Games\B\tool.exe";
        let key_a = app_key(Path::new(exe_a)).unwrap();
        let key_b = app_key(Path::new(exe_b)).unwrap();
        let runs = serde_json::json!([
            { "running": true, "label": "mygame@b", "exe": exe_a },
            { "running": true, "exe": exe_b, "instance": "solo" },
            { "running": false, "label": "mygame@stopped", "exe": exe_a, "instance": "stopped" },
        ]);
        let state = RunningState::from_runs_json(&runs);
        assert!(state.agent_running);
        assert!(state.is_running(Some("mygame"), &key_a, "b"));
        // Even a store without metadata matches via app_key@instance.
        assert!(state.is_running(None, &key_a, "b"));
        // Profile-less `vink launch --instance solo` matches via RunInfo.instance + exe.
        assert!(state.is_running(None, &key_b, "solo"));
        assert!(!state.is_running(Some("mygame"), &key_a, "stopped"));
    }

    #[test]
    fn rm_one_and_dry_run_and_running_refusal() {
        let tmp = TempRoot::new("rm_one");
        let exe = r"D:\Games\MyGame\game.exe";
        let key = app_key(Path::new(exe)).unwrap();
        let store_b = make_store(
            &tmp.0,
            &key,
            "b",
            &[(r"D\Games\MyGame\save.bin", &[9u8; 2048])],
            Some((
                exe,
                Some("mygame"),
                &[r"D:\Games\MyGame"],
                1_750_000_000_000,
            )),
        );
        let store_c = make_store(
            &tmp.0,
            &key,
            "c",
            &[(r"D\Games\MyGame\save.bin", &[8u8; 1024])],
            Some((
                exe,
                Some("mygame"),
                &[r"D:\Games\MyGame"],
                1_750_000_000_000,
            )),
        );

        let running = RunningState::from_labels(["mygame@b"], true);

        // Refuses to remove a running instance and says to stop it first.
        let err = remove_stores_in(
            &tmp.0,
            &RemoveSelector::One {
                target: "mygame".into(),
                instance: "b".into(),
            },
            false,
            &running,
            1_750_000_100_000,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("running") && msg.contains("Stop it first"),
            "{msg}"
        );
        assert!(store_b.exists(), "running store must stay on disk");

        // Dry-run reports what would be removed without touching disk.
        let dry = remove_stores_in(
            &tmp.0,
            &RemoveSelector::One {
                target: "mygame".into(),
                instance: "c".into(),
            },
            true,
            &running,
            1_750_000_100_000,
        )
        .unwrap();
        assert!(dry.dry_run);
        assert_eq!(dry.removed.len(), 1);
        assert_eq!(dry.freed_bytes, 1024);
        assert_eq!(dry.removed_files, 1);
        assert!(store_c.exists(), "dry-run must not delete files");
        let dry_text = render_remove_text(&dry);
        assert!(dry_text.contains("Would remove"), "{dry_text}");

        // Real removal deletes only `c` and leaves `b` intact.
        let done = remove_stores_in(
            &tmp.0,
            &RemoveSelector::One {
                target: exe.into(),
                instance: "c".into(),
            },
            false,
            &running,
            1_750_000_100_000,
        )
        .unwrap();
        assert!(!done.dry_run);
        assert_eq!(done.removed.len(), 1);
        assert_eq!(done.freed_bytes, 1024);
        assert!(!store_c.exists());
        assert!(store_b.exists());
    }

    #[test]
    fn rm_all_skips_running_and_cleans_empty_app_dir() {
        let tmp = TempRoot::new("rm_all");
        let store_live = make_store(
            &tmp.0,
            "alpha-11111111",
            "a",
            &[(r"C\A\f.bin", &[1u8; 100])],
            Some((
                r"C:\A\alpha.exe",
                Some("alpha"),
                &[r"C:\A"],
                1_750_000_000_000,
            )),
        );
        let store_dead = make_store(
            &tmp.0,
            "beta-22222222",
            "b",
            &[(r"C\B\f.bin", &[2u8; 250])],
            None,
        );

        let running = RunningState::from_labels(["alpha@a"], true);
        let report = remove_stores_in(
            &tmp.0,
            &RemoveSelector::All,
            false,
            &running,
            1_750_000_100_000,
        )
        .unwrap();
        assert_eq!(report.removed.len(), 1);
        assert_eq!(report.removed[0].app_key, "beta-22222222");
        assert_eq!(report.freed_bytes, 250);
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.skipped[0].instance, "a");
        assert!(report.skipped[0].reason.contains("stop it first"));
        assert!(store_live.exists());
        assert!(!store_dead.exists());
        assert!(
            !tmp.0.join("beta-22222222").exists(),
            "empty app folder should be pruned"
        );
    }

    #[test]
    fn rm_older_than_removes_only_stale_stopped_stores() {
        let tmp = TempRoot::new("rm_older");
        let now = 1_760_000_000_000u64;
        let old_ts = now - 10 * MS_PER_DAY;
        let fresh_ts = now - 2 * MS_PER_DAY;

        let store_old = make_store(
            &tmp.0,
            "game-aaaaaaaa",
            "old",
            &[(r"C\G\a.dat", &[1u8; 300])],
            Some((r"C:\G\game.exe", Some("game"), &[r"C:\G"], old_ts)),
        );
        let store_old_running = make_store(
            &tmp.0,
            "game-aaaaaaaa",
            "old_live",
            &[(r"C\G\b.dat", &[1u8; 400])],
            Some((r"C:\G\game.exe", Some("game"), &[r"C:\G"], old_ts)),
        );
        let store_fresh = make_store(
            &tmp.0,
            "game-aaaaaaaa",
            "fresh",
            &[(r"C\G\c.dat", &[1u8; 500])],
            Some((r"C:\G\game.exe", Some("game"), &[r"C:\G"], fresh_ts)),
        );

        let running = RunningState::from_labels(["game@old_live"], true);
        let report = remove_stores_in(
            &tmp.0,
            &RemoveSelector::OlderThanDays(7),
            false,
            &running,
            now,
        )
        .unwrap();
        assert_eq!(report.removed.len(), 1);
        assert_eq!(report.removed[0].instance, "old");
        assert_eq!(report.freed_bytes, 300);
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.skipped[0].instance, "old_live");
        assert!(!store_old.exists());
        assert!(store_old_running.exists());
        assert!(store_fresh.exists());
    }

    #[test]
    fn deleting_and_measuring_never_follow_a_junction_out_of_the_store() {
        let tmp = TempRoot::new("junction");
        let stores_root = tmp.0.join("stores");
        let outside = tmp.0.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let secret = outside.join("keep_me.txt");
        std::fs::write(&secret, b"must survive").unwrap();

        let store = make_store(
            &stores_root,
            "game-cafebabe",
            "b",
            &[(r"C\Game\own.txt", b"own")],
            Some((
                r"C:\Game\game.exe",
                Some("game"),
                &[r"C:\Game"],
                1_750_000_000_000,
            )),
        );
        let junction = store.join(r"C\Game\linked_out");
        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction.display().to_string(),
                &outside.display().to_string(),
            ])
            .output()
            .expect("cmd mklink /J");
        assert!(
            status.status.success(),
            "mklink /J failed: {}",
            String::from_utf8_lossy(&status.stderr)
        );
        assert!(junction.join("keep_me.txt").exists());

        // Measuring the store must not descend into the junction target.
        let list = list_stores_in(
            &stores_root,
            &RunningState::from_labels([""; 0], true),
            DEFAULT_WARN_LIMIT_MB,
        )
        .unwrap();
        assert_eq!(list.instances.len(), 1);
        assert_eq!(list.instances[0].files, 1);
        assert_eq!(list.instances[0].size_bytes, 3);

        // Removing via `remove_stores_in` (which calls `remove_store`, same as `--fresh`)
        // must remove the store and junction without touching `outside/keep_me.txt`.
        let rm = remove_stores_in(
            &stores_root,
            &RemoveSelector::One {
                target: "game".into(),
                instance: "b".into(),
            },
            false,
            &RunningState::from_labels([""; 0], true),
            1_750_000_100_000,
        )
        .unwrap();
        assert_eq!(rm.removed.len(), 1);
        assert!(!store.exists());
        assert_eq!(std::fs::read(&secret).unwrap(), b"must survive");

        // Also test `Files::forget` directly with a junction inside the store.
        let store2 = make_store(
            &stores_root,
            "game-cafebabe",
            "fresh_test",
            &[(r"C\Game\x.txt", b"x")],
            None,
        );
        let junction2 = store2.join(r"C\Game\linked_out");
        let status2 = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction2.display().to_string(),
                &outside.display().to_string(),
            ])
            .output()
            .unwrap();
        assert!(status2.status.success());
        let files = Files {
            store: store2.clone(),
            folders: vec![PathBuf::from(r"C:\Game")],
        };
        files.forget().unwrap();
        assert!(!store2.exists());
        assert_eq!(std::fs::read(&secret).unwrap(), b"must survive");
    }

    /// A crashed app has just ended, and Windows still has its files.
    #[test]
    fn an_instance_is_forgotten_once_windows_lets_go_of_it() {
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = TempRoot::new("busy");
        let files = [(r"C\Game\mod.dll", &b"mod"[..])];
        let store = make_store(&tmp.0, "game-cafebabe", "b", &files, None);
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(store.join(r"C\Game\mod.dll"))
            .unwrap();
        let let_go = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(held);
        });
        forget_dir(&store).unwrap();
        assert!(!store.exists());
        let_go.join().unwrap();
    }

    #[test]
    fn size_warning_triggers_above_limit_and_can_be_disabled() {
        let tmp = TempRoot::new("warn");
        // Write 1 MiB + 1 byte so a 1 MiB limit triggers.
        let payload = vec![0u8; 1024 * 1024 + 1];
        make_store(
            &tmp.0,
            "big-12345678",
            "b",
            &[(r"C\Big\pak.bin", &payload)],
            None,
        );

        let over = list_stores_in(&tmp.0, &RunningState::from_labels([""; 0], true), 1).unwrap();
        let warning = over.warning.as_deref().expect("expected size warning");
        assert!(warning.contains("vink instances rm"), "{warning}");
        assert!(warning.contains(WARN_LIMIT_ENV), "{warning}");
        assert!(render_list_text(&over).contains("Warning:"));

        // Higher limit or 0 (disabled) produces no warning.
        let under = list_stores_in(&tmp.0, &RunningState::from_labels([""; 0], true), 2).unwrap();
        assert!(under.warning.is_none());
        let disabled =
            list_stores_in(&tmp.0, &RunningState::from_labels([""; 0], true), 0).unwrap();
        assert!(disabled.warning.is_none());
        assert!(size_warning_in(&tmp.0, 1).is_some());
        assert!(size_warning_in(&tmp.0, 0).is_none());
    }

    #[test]
    fn formatting_and_selector_validation() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(2 * 1024 * 1024), "2.0 MiB");
        assert_eq!(format_bytes(5 * 1024 * 1024 * 1024), "5.0 GiB");

        assert_eq!(format_timestamp_utc(0), "-");
        assert_eq!(format_timestamp_utc(1_000), "1970-01-01 00:00Z");
        // 2000-02-29 12:34:00 UTC (leap day)
        assert_eq!(format_timestamp_utc(951_827_640_000), "2000-02-29 12:34Z");

        assert!(resolve_remove_selector(None, None, false, None).is_err());
        assert!(resolve_remove_selector(Some("fl27".into()), None, true, None).is_err());
        assert!(resolve_remove_selector(Some("fl27".into()), None, false, None).is_err());
        match resolve_remove_selector(Some("fl27@b".into()), None, false, None).unwrap() {
            RemoveSelector::One { target, instance } => {
                assert_eq!(target, "fl27");
                assert_eq!(instance, "b");
            }
            _ => panic!("expected One"),
        }
    }
    #[test]
    fn expands_every_instance_template_variable() {
        let exe = Path::new(r"D:\Games\My Game\bin\game.exe");
        let dir = Path::new(r"C:\Temp\vink-test\game-01234567\b\data");
        let vars = TemplateVars {
            exe,
            instance: Some(InstanceVars { name: "b", dir }),
        };

        let (text, used) = expand_template("{instance}", &vars).unwrap();
        assert_eq!(text, "b");
        assert!(!used);

        let (text, used) = expand_template("{instance_dir}/user", &vars).unwrap();
        assert_eq!(text, r"C:\Temp\vink-test\game-01234567\b\data\user");
        assert!(used);

        let (text, used) =
            expand_template("--user-data-dir={instance_dir}/profiles/{instance}", &vars).unwrap();
        assert_eq!(
            text,
            r"--user-data-dir=C:\Temp\vink-test\game-01234567\b\data\profiles\b"
        );
        assert!(used);

        let (text, used) = expand_template("{app_dir}/cfg/my.ini", &vars).unwrap();
        assert_eq!(text, r"D:\Games\My Game\bin\cfg\my.ini");
        assert!(!used);

        // Non-path flags and URLs keep their forward slashes.
        let (text, used) = expand_template("/fullscreen", &vars).unwrap();
        assert_eq!(text, "/fullscreen");
        assert!(!used);
        let (text, used) = expand_template("http://127.0.0.1/{instance}/api", &vars).unwrap();
        assert_eq!(text, "http://127.0.0.1/b/api");
        assert!(!used);

        // Root-drive app_dir does not double the separator.
        let root_vars = TemplateVars {
            exe: Path::new(r"C:\game.exe"),
            instance: Some(InstanceVars { name: "b", dir }),
        };
        let (text, _) = expand_template("{app_dir}/cfg", &root_vars).unwrap();
        assert_eq!(text, r"C:\cfg");

        // Every known Windows folder variable expands to an absolute path with `\`.
        for var in [
            "documents",
            "appdata",
            "localappdata",
            "locallow",
            "saved_games",
            "user",
        ] {
            let (text, used) = expand_template(&format!("{{{var}}}/My Game"), &vars).unwrap();
            assert!(!used, "{var}");
            assert!(text.ends_with(r"\My Game"), "{var} -> {text}");
            assert!(!text.contains('/'), "{var} -> {text}");
        }
    }

    #[test]
    fn unknown_template_variable_lists_valid_ones() {
        let exe = Path::new(r"D:\Games\My Game\game.exe");
        let dir = Path::new(r"C:\Temp\vink-test\game-01234567\b\data");
        let inst_vars = TemplateVars {
            exe,
            instance: Some(InstanceVars { name: "b", dir }),
        };
        let err = expand_template("--flag={bogus}/x", &inst_vars)
            .unwrap_err()
            .to_string();
        for expected in [
            "{bogus}",
            "{instance}",
            "{instance_dir}",
            "{app_dir}",
            "{documents}",
            "{appdata}",
            "{localappdata}",
            "{locallow}",
            "{saved_games}",
            "{user}",
        ] {
            assert!(err.contains(expected), "missing {expected} in: {err}");
        }

        // Folder templates reject `{instance_dir}` and list the folder variables.
        let folder_err = expand("{instance_dir}/x", exe).unwrap_err().to_string();
        assert!(folder_err.contains("{instance_dir}"), "{folder_err}");
        assert!(folder_err.contains("{app_dir}"), "{folder_err}");
    }

    #[test]
    fn instance_dir_lives_under_store_and_forget_deletes_both() {
        let base = std::env::temp_dir().join(format!("vink_instdir_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let exe_a = Path::new(r"D:\Games\One\game.exe");
        let exe_b = Path::new(r"D:\Games\Two\game.exe");

        let store_b = store_in(&base, exe_a, "b").unwrap();
        let dir_b = instance_dir_in(&base, exe_a, "b").unwrap();
        let dir_c = instance_dir_in(&base, exe_a, "c").unwrap();
        let dir_other_app = instance_dir_in(&base, exe_b, "b").unwrap();

        assert_eq!(dir_b, store_b.join("data"));
        assert_ne!(dir_b, dir_c);
        assert_ne!(dir_b, dir_other_app);
        // Rejects path traversal in instance names.
        assert!(store_in(&base, exe_a, "../escape").is_err());

        // Populate both a mirrored drive folder and `{instance_dir}` under `<store>`.
        let mirrored = store_b.join(r"D\Games\One\mods\a.dll");
        let user_cfg = dir_b.join(r"user\settings.ini");
        std::fs::create_dir_all(mirrored.parent().unwrap()).unwrap();
        std::fs::create_dir_all(user_cfg.parent().unwrap()).unwrap();
        std::fs::write(&mirrored, b"mod").unwrap();
        std::fs::write(&user_cfg, b"cfg").unwrap();

        forget_dir(&store_b).unwrap();
        assert!(!dir_b.exists(), "forget must delete instance_dir");
        assert!(!mirrored.exists(), "forget must delete mirrored files");
        assert!(!store_b.exists(), "forget must delete the store root");
        // Deleting an already-absent store is a no-op.
        forget_dir(&store_b).unwrap();

        let _ = std::fs::remove_dir_all(&base);
    }
}
