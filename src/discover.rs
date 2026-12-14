//! `vink instances discover`: what an app writes and creates while it runs,
//! and the `[instances]` block that would let a second copy run next to it.
//!
//! The app is launched once through the agent, as `vink run` does, and
//! watched for a while. Three probes:
//!
//! - **Named objects** (agent, `named_objects` request): the session's
//!   namespace before the launch and at the end, and the named mutexes,
//!   events, semaphores and sections the run's processes hold. A mutex the
//!   app created is how most apps find their first copy.
//! - **Files** (here): files created or changed since the launch under the
//!   app's folder, the user's known folders and the shared ones, minus
//!   vink's own folders and caches every app writes. The agent runs as the
//!   same user, so it sees the same disk.
//! - **Registry** (here): keys under `HKCU\Software` whose last write time
//!   changed. Copies share the registry; this only reports it.
//!
//! Nothing is written for one app: what the app is called comes from its
//! profile and its executable, and every list can be extended with flags.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, ensure};
use serde::Serialize;

use crate::agent::send_request;
use crate::named_objects::{NamedObject, NamedObjectsReport, ObjectKind, ObjectScope};
use crate::profile::{Profile, load_profile};
use crate::protocol::AgentRequest;

/// How long the app runs by default, from when its launch returned.
pub const DEFAULT_SECONDS: u64 = 30;
/// How long the app gets to close by itself before it is ended.
pub const DEFAULT_GRACE_MS: u64 = 5_000;
/// How often the objects the app holds are read while it runs.
const POLL: Duration = Duration::from_secs(1);
/// Files of a launch count from a little before it, for coarse file times.
const SLACK: Duration = Duration::from_secs(2);
/// Lines left commented out in the proposed block, per list.
const MAX_COMMENTED: usize = 10;
/// Examples kept per folder or registry key.
const MAX_EXAMPLES: usize = 5;
/// Objects created by other programs that the report lists.
const MAX_OTHER_OBJECTS: usize = 50;

/// Folders whose changes are not the app's own or need no copy each: vink's
/// own, temporary files, and caches Windows and GPU drivers keep for every
/// app. A pattern matches a run of folder names anywhere below a watched
/// folder (`--skip` adds more).
pub const DEFAULT_SKIPS: &[&str] = &[
    "vink",
    "vink-dev",
    "Temp",
    "Packages",
    "CrashDumps",
    "D3DSCache",
    "Microsoft/Windows/INetCache",
    "Microsoft/Windows/WebCache",
    "Microsoft/Windows/Explorer",
    "Microsoft/Windows/Recent",
    "NVIDIA Corporation/NV_Cache",
    "NVIDIA/DXCache",
    "NVIDIA/GLCache",
    "AMD/DxCache",
    "AMD/DxcCache",
    "AMD/VkCache",
    "Intel/ShaderCache",
];

/// Objects that components create inside every app that uses them: Windows'
/// DirectInput and DirectDraw mutexes, the shell's window sections, and the
/// objects Steam's overlay uses to talk to a game. They tell nothing about
/// how an app finds its other copy, and Steam's must keep their names
/// (`--ignore-object` adds more).
pub const DEFAULT_IGNORED_OBJECTS: &[&str] = &[
    "DirectInput.*",
    "__DDraw*",
    "*HWNDInterface:*",
    "*-IPCWrapper",
];

/// Folder names that say nothing about which app a folder is for.
const GENERIC_NAMES: &[&str] = &[
    "app",
    "apps",
    "bin",
    "bin32",
    "bin64",
    "binaries",
    "build",
    "client",
    "common",
    "current",
    "data",
    "debug",
    "game",
    "games",
    "install",
    "launcher",
    "program",
    "programfiles",
    "programfilesx86",
    "programs",
    "release",
    "steamapps",
    "win32",
    "win64",
    "windows",
    "windowsnoeditor",
    "x64",
    "x86",
];

/// `vink instances discover` options.
#[derive(Debug, Clone)]
pub struct DiscoverOptions {
    /// How long the app runs after its launch returned.
    pub seconds: u64,
    /// Start the session first if it is not running.
    pub up: bool,
    /// Leave the app running at the end.
    pub keep_running: bool,
    /// How long the app gets to close before it is ended.
    pub grace_ms: u64,
    /// More folders to watch: full paths or starting with a `{variable}`.
    pub roots: Vec<String>,
    /// More folders to leave out, as in [`DEFAULT_SKIPS`].
    pub skips: Vec<String>,
    /// Object names never to propose; `*` matches any text.
    pub ignore_objects: Vec<String>,
    /// Compare `HKCU\Software` before and after.
    pub registry: bool,
}

impl Default for DiscoverOptions {
    fn default() -> Self {
        Self {
            seconds: DEFAULT_SECONDS,
            up: false,
            keep_running: false,
            grace_ms: DEFAULT_GRACE_MS,
            roots: Vec::new(),
            skips: Vec::new(),
            ignore_objects: Vec::new(),
            registry: true,
        }
    }
}

/// What `vink instances discover` found.
#[derive(Debug, Clone, Serialize)]
pub struct DiscoverReport {
    pub profile: String,
    pub run_id: String,
    /// How long the app was watched, from its launch.
    pub watched_ms: u64,
    /// The app ended by itself before the time was up.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exited: Option<Exited>,
    /// vink stopped the app at the end (not with `--keep-running`).
    pub stopped: bool,
    pub proposal: Proposal,
    /// Folders written while it ran, the proposed ones first.
    pub folders: Vec<FolderFinding>,
    /// Files written directly in a watched folder: they cannot be separated
    /// on their own.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub loose_files: Vec<String>,
    /// Named objects the app's processes held.
    pub objects: Vec<ObjectFinding>,
    /// Objects that appeared in the namespaces while it ran but that the
    /// app did not hold at the end.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub other_new_objects: Vec<NamedObject>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registry: Option<RegistryReport>,
    /// The folders watched, as the proposal writes them.
    pub watched: Vec<String>,
    /// The folders left out.
    pub skipped: Vec<String>,
    pub notes: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Exited {
    pub after_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<u32>,
}

/// The proposed `[instances]` lists and the block to paste in the profile.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Proposal {
    pub objects: Vec<String>,
    pub folders: Vec<String>,
    /// TOML with the proposed entries and, commented out, the doubtful ones.
    pub toml: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct FolderFinding {
    /// As `[instances] folders` writes it.
    pub folder: String,
    pub proposed: bool,
    pub why: String,
    pub files: usize,
    /// Of them, created while it ran.
    pub created: usize,
    pub bytes: u64,
    /// Some of the files, relative to the folder.
    pub examples: Vec<String>,
}

/// What the proposal does with an object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// In `objects`.
    Proposed,
    /// Commented out: worth trying if a second copy still finds the first.
    Candidate,
    LeftOut,
}

#[derive(Debug, Clone, Serialize)]
pub struct ObjectFinding {
    pub scope: ObjectScope,
    pub kind: ObjectKind,
    pub name: String,
    /// The app's processes that held it.
    pub held_by: Vec<String>,
    /// It was not in the namespace before the launch.
    pub new: bool,
    pub verdict: Verdict,
    pub why: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RegistryReport {
    /// Copies share the registry: vink does not give each its own yet.
    pub shared: bool,
    pub keys: Vec<RegistryFinding>,
    /// Groups left out of `keys`, to keep the report short.
    #[serde(skip_serializing_if = "is_zero")]
    pub more: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Serialize)]
pub struct RegistryFinding {
    /// `HKCU\Software\<vendor>\<app>`.
    pub key: String,
    pub likely_the_apps: bool,
    pub added: usize,
    pub changed: usize,
    pub removed: usize,
    /// Some of the keys, relative to `key`.
    pub examples: Vec<String>,
}

// ---------------------------------------------------------------------------
// Watched folders

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RootKind {
    /// `{app_dir}`: proposed as a whole.
    AppDir,
    /// A folder from `--root`: proposed as a whole.
    Extra,
    /// The user's folder: only its files and its dot folders (`.myapp`).
    User,
    /// A known folder: grouped by the app's folder in it.
    Known,
}

#[derive(Debug, Clone)]
struct Root {
    /// As the proposal writes it: `{appdata}` or a full path with `/`.
    label: String,
    path: PathBuf,
    kind: RootKind,
}

fn folder_key(path: &Path) -> String {
    path.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

fn slashes(path: &str) -> String {
    path.replace('\\', "/").trim_end_matches('/').to_string()
}

/// The folders to watch, most specific first.
fn resolve_roots(exe: &Path, extra: &[String], warnings: &mut Vec<String>) -> Result<Vec<Root>> {
    use windows::Win32::UI::Shell::{FOLDERID_ProgramData, FOLDERID_Public};
    let mut roots = Vec::new();
    let app_dir = crate::instances::plain(exe)?
        .parent()
        .context("The app has no folder")?
        .to_path_buf();
    roots.push(Root {
        label: "{app_dir}".into(),
        path: app_dir,
        kind: RootKind::AppDir,
    });
    for variable in [
        "documents",
        "saved_games",
        "appdata",
        "localappdata",
        "locallow",
        "user",
    ] {
        match crate::instances::known_folder(variable) {
            Ok(path) => roots.push(Root {
                label: format!("{{{variable}}}"),
                path,
                kind: if variable == "user" {
                    RootKind::User
                } else {
                    RootKind::Known
                },
            }),
            Err(e) => warnings.push(format!("{e:#}")),
        }
    }
    for id in [FOLDERID_ProgramData, FOLDERID_Public] {
        if let Ok(path) = crate::instances::known_folder_path(&id) {
            roots.push(Root {
                label: slashes(&path.to_string_lossy()),
                path,
                kind: RootKind::Known,
            });
        }
    }
    for raw in extra {
        let (expanded, _) = crate::instances::expand_template(
            raw,
            &crate::instances::TemplateVars {
                exe,
                instance: None,
            },
        )?;
        let path = PathBuf::from(&expanded);
        ensure!(
            path.is_absolute(),
            "--root {raw:?} is not a full path: start it with a drive or a {{variable}}"
        );
        let label = if raw.starts_with('{') {
            slashes(raw)
        } else {
            slashes(&expanded)
        };
        roots.push(Root {
            label,
            path,
            kind: RootKind::Extra,
        });
    }
    // An extra folder may be a known one already: keep the first.
    let mut seen = HashSet::new();
    roots.retain(|r| seen.insert(folder_key(&r.path)));
    roots.sort_by_key(|r| std::cmp::Reverse(folder_key(&r.path).len()));
    Ok(roots)
}

/// A `--skip` pattern: folder names, compared without case.
#[derive(Debug, Clone)]
struct Skip(Vec<String>);

impl Skip {
    fn new(pattern: &str) -> Self {
        Self(
            pattern
                .split(['/', '\\'])
                .filter(|p| !p.is_empty())
                .map(str::to_lowercase)
                .collect(),
        )
    }

    /// Whether the names, lowercase, contain the pattern's in a row.
    fn matches(&self, parts: &[String]) -> bool {
        !self.0.is_empty() && parts.windows(self.0.len()).any(|w| w == self.0.as_slice())
    }
}

// ---------------------------------------------------------------------------
// Files

/// A file written while the app ran.
#[derive(Debug, Clone)]
struct Written {
    root: usize,
    /// Below the root, the file name last.
    rel: Vec<String>,
    bytes: u64,
    created: bool,
}

fn at_or_after(time: std::io::Result<SystemTime>, since: SystemTime) -> bool {
    time.is_ok_and(|t| t >= since)
}

/// Files under `roots` created or changed at or after `since`.
fn scan_files(roots: &[Root], since: SystemTime, skips: &[Skip]) -> Vec<Written> {
    let keys: HashSet<String> = roots.iter().map(|r| folder_key(&r.path)).collect();
    let mut out = Vec::new();
    for (index, root) in roots.iter().enumerate() {
        let mut stack: Vec<(PathBuf, Vec<String>)> = vec![(root.path.clone(), Vec::new())];
        while let Some((dir, rel)) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                // Junctions and links lead to folders watched elsewhere, or
                // out of the watched ones.
                if meta.file_type().is_symlink() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                let mut parts = rel.clone();
                parts.push(name.clone());
                let lower: Vec<String> = parts.iter().map(|p| p.to_lowercase()).collect();
                if skips.iter().any(|s| s.matches(&lower)) {
                    continue;
                }
                let path = entry.path();
                if meta.is_dir() {
                    if keys.contains(&folder_key(&path)) {
                        continue;
                    }
                    if root.kind == RootKind::User && rel.is_empty() && !name.starts_with('.') {
                        continue;
                    }
                    stack.push((path, parts));
                } else if at_or_after(meta.modified(), since) || at_or_after(meta.created(), since)
                {
                    out.push(Written {
                        root: index,
                        rel: parts,
                        bytes: meta.len(),
                        created: at_or_after(meta.created(), since),
                    });
                }
            }
        }
    }
    out
}

/// What the app is called: by its profile, its executable, its folder and
/// the product name in its version information.
#[derive(Debug, Clone, Default)]
struct AppNames(Vec<String>);

fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

impl AppNames {
    fn new<I: IntoIterator<Item = String>>(names: I) -> Self {
        let mut out: Vec<String> = Vec::new();
        for name in names {
            let n = normalize(&name);
            if n.chars().count() >= 3 && !GENERIC_NAMES.contains(&n.as_str()) && !out.contains(&n) {
                out.push(n);
            }
        }
        Self(out)
    }

    fn of_profile(prof: &Profile, exe: &Path) -> Self {
        let stem = |p: &Path| {
            p.file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        let mut names = vec![prof.app.name.clone(), stem(exe)];
        if let Some(target) = &prof.app.target_process {
            names.push(stem(Path::new(target)));
        }
        let mut dir = exe.parent();
        for _ in 0..2 {
            let Some(d) = dir else { break };
            if let Some(name) = d.file_name() {
                names.push(name.to_string_lossy().into_owned());
            }
            dir = d.parent();
        }
        names.extend(product_name(exe));
        Self::new(names)
    }

    /// The name of the app that `folder` (one folder name) matches.
    fn matching(&self, folder: &str) -> Option<&str> {
        let c = normalize(folder);
        let n = c.chars().count();
        self.0
            .iter()
            .find(|t| {
                **t == c
                    || (t.chars().count() >= 4 && c.contains(t.as_str()))
                    || (n >= 5 && t.contains(&c) && n * 2 >= t.chars().count())
            })
            .map(String::as_str)
    }

    fn match_any<'a>(&self, parts: impl IntoIterator<Item = &'a String>) -> Option<&str> {
        parts.into_iter().find_map(|p| self.matching(p))
    }
}

/// `ProductName` from the executable's version information.
fn product_name(exe: &Path) -> Option<String> {
    use windows::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
    };
    use windows::core::{HSTRING, w};
    let file = HSTRING::from(exe.as_os_str());
    // SAFETY: the block lives through the queries; the values point into it.
    unsafe {
        let size = GetFileVersionInfoSizeW(&file, None);
        if size == 0 {
            return None;
        }
        let mut block = vec![0u8; size as usize];
        GetFileVersionInfoW(&file, None, size, block.as_mut_ptr().cast()).ok()?;
        let mut value = std::ptr::null_mut();
        let mut len = 0u32;
        if !VerQueryValueW(
            block.as_ptr().cast(),
            w!("\\VarFileInfo\\Translation"),
            &mut value,
            &mut len,
        )
        .as_bool()
            || len < 4
        {
            return None;
        }
        let lang = *value.cast::<u16>();
        let page = *value.cast::<u16>().add(1);
        let key = HSTRING::from(format!(
            "\\StringFileInfo\\{lang:04x}{page:04x}\\ProductName"
        ));
        if !VerQueryValueW(block.as_ptr().cast(), &key, &mut value, &mut len).as_bool() || len == 0
        {
            return None;
        }
        let text = std::slice::from_raw_parts(value.cast::<u16>(), len as usize);
        let text = String::from_utf16_lossy(text);
        let text = text.trim_end_matches('\0').trim();
        (!text.is_empty()).then(|| text.to_string())
    }
}

/// Groups the written files into the folders to propose.
fn group_files(
    roots: &[Root],
    files: &[Written],
    names: &AppNames,
    is_new: &dyn Fn(&Path) -> bool,
) -> (Vec<FolderFinding>, Vec<String>) {
    struct Group {
        root: usize,
        /// Below the root; empty for a root proposed as a whole.
        parts: Vec<String>,
        files: Vec<usize>,
    }
    let mut groups: BTreeMap<(usize, String), Group> = BTreeMap::new();
    let mut loose = Vec::new();
    for (i, file) in files.iter().enumerate() {
        let root = &roots[file.root];
        let whole = matches!(root.kind, RootKind::AppDir | RootKind::Extra);
        if !whole && file.rel.len() < 2 {
            loose.push(format!("{}/{}", root.label, file.rel.join("/")));
            continue;
        }
        let top = if whole {
            String::new()
        } else {
            file.rel[0].to_lowercase()
        };
        groups
            .entry((file.root, top))
            .or_insert_with(|| Group {
                root: file.root,
                parts: Vec::new(),
                files: Vec::new(),
            })
            .files
            .push(i);
    }
    let mut out = Vec::new();
    for group in groups.values_mut() {
        let root = &roots[group.root];
        let whole = matches!(root.kind, RootKind::AppDir | RootKind::Extra);
        if !whole {
            // The folder all of them are in, one or two levels down.
            let first = &files[group.files[0]].rel;
            let mut common = first[..first.len() - 1].to_vec();
            for &i in &group.files {
                let parent = &files[i].rel[..files[i].rel.len() - 1];
                let same = common
                    .iter()
                    .zip(parent)
                    .take_while(|(a, b)| a.eq_ignore_ascii_case(b))
                    .count();
                common.truncate(same);
            }
            common.truncate(2);
            if common.is_empty() {
                common.push(first[0].clone());
            }
            group.parts = common;
        }
        let folder = if group.parts.is_empty() {
            root.label.clone()
        } else {
            format!("{}/{}", root.label, group.parts.join("/"))
        };
        let (proposed, why) = match root.kind {
            RootKind::AppDir => (true, "the app's own folder".to_string()),
            RootKind::Extra => (true, "in a folder given with --root".to_string()),
            _ => {
                let path = group.parts.iter().fold(root.path.clone(), |p, c| p.join(c));
                if let Some(name) = names.match_any(&group.parts) {
                    (true, format!("its name matches the app (\"{name}\")"))
                } else if is_new(&root.path.join(&group.parts[0])) || is_new(&path) {
                    (true, "the folder was created while the app ran".to_string())
                } else {
                    (
                        false,
                        "written while the app ran, maybe by another program: add it if it is the app's"
                            .to_string(),
                    )
                }
            }
        };
        let skip = group.parts.len();
        let mut examples: Vec<String> = group
            .files
            .iter()
            .map(|&i| files[i].rel[skip..].join("/"))
            .collect();
        examples.sort();
        examples.truncate(MAX_EXAMPLES);
        out.push(FolderFinding {
            folder,
            proposed,
            why,
            files: group.files.len(),
            created: group.files.iter().filter(|&&i| files[i].created).count(),
            bytes: group.files.iter().map(|&i| files[i].bytes).sum(),
            examples,
        });
    }
    out.sort_by(|a, b| {
        b.proposed
            .cmp(&a.proposed)
            .then(b.files.cmp(&a.files))
            .then(a.folder.cmp(&b.folder))
    });
    loose.sort();
    (out, loose)
}

// ---------------------------------------------------------------------------
// Registry

/// Keys under a registry key, lowercase path to (path, last write time).
type RegistrySnapshot = HashMap<String, (String, u64)>;

const SOFTWARE: &str = "Software";

/// Every key under `HKCU\<path>` with its last write time.
fn registry_snapshot(path: &str) -> Result<RegistrySnapshot> {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegOpenKeyExW,
    };
    use windows::core::HSTRING;
    let mut key = HKEY::default();
    // SAFETY: plain Win32 calls; the key is closed below.
    unsafe {
        let err = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(path),
            Some(0),
            KEY_READ,
            &mut key,
        );
        ensure!(
            err == ERROR_SUCCESS,
            "Could not read HKCU\\{path}: error {}",
            err.0
        );
        let mut out = HashMap::new();
        walk_key(key, path.to_string(), &mut out);
        let _ = RegCloseKey(key);
        Ok(out)
    }
}

/// # Safety
///
/// `key` must be an open registry key.
unsafe fn walk_key(
    key: windows::Win32::System::Registry::HKEY,
    path: String,
    out: &mut RegistrySnapshot,
) {
    use windows::Win32::Foundation::{ERROR_SUCCESS, FILETIME};
    use windows::Win32::System::Registry::{
        HKEY, KEY_READ, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryInfoKeyW,
    };
    use windows::core::{PCWSTR, PWSTR};
    let mut subkeys = 0u32;
    let mut max_len = 0u32;
    let mut time = FILETIME::default();
    let err = unsafe {
        RegQueryInfoKeyW(
            key,
            None,
            None,
            None,
            Some(&mut subkeys),
            Some(&mut max_len),
            None,
            None,
            None,
            None,
            None,
            Some(&mut time),
        )
    };
    if err != ERROR_SUCCESS {
        return;
    }
    let stamp = (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    out.insert(path.to_lowercase(), (path.clone(), stamp));
    let mut name = vec![0u16; max_len as usize + 1];
    for index in 0..subkeys {
        let mut len = name.len() as u32;
        let err = unsafe {
            RegEnumKeyExW(
                key,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            )
        };
        if err != ERROR_SUCCESS {
            continue;
        }
        let child_name = String::from_utf16_lossy(&name[..len as usize]);
        name[len as usize] = 0;
        let mut child = HKEY::default();
        let err =
            unsafe { RegOpenKeyExW(key, PCWSTR(name.as_ptr()), Some(0), KEY_READ, &mut child) };
        if err == ERROR_SUCCESS {
            unsafe {
                walk_key(child, format!("{path}\\{child_name}"), out);
                let _ = RegCloseKey(child);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Added,
    Changed,
    Removed,
}

/// The keys that differ, grouped by `<vendor>\<app>` below `base`.
fn registry_changes(
    base: &str,
    before: &RegistrySnapshot,
    after: &RegistrySnapshot,
    names: &AppNames,
) -> RegistryReport {
    let mut changes: Vec<(&str, Change)> = Vec::new();
    for (key, (path, stamp)) in after {
        match before.get(key) {
            None => changes.push((path, Change::Added)),
            Some((_, old)) if old != stamp => changes.push((path, Change::Changed)),
            _ => {}
        }
    }
    for (key, (path, _)) in before {
        if !after.contains_key(key) {
            changes.push((path, Change::Removed));
        }
    }
    // A key's time also changes when a key is added under it or removed.
    let mut parents: HashSet<String> = HashSet::new();
    for (path, change) in &changes {
        if *change != Change::Changed {
            let lower = path.to_lowercase();
            let mut rest = lower.as_str();
            while let Some((parent, _)) = rest.rsplit_once('\\') {
                parents.insert(parent.to_string());
                rest = parent;
            }
        }
    }
    changes.retain(|(path, change)| {
        *change != Change::Changed || !parents.contains(&path.to_lowercase())
    });
    let mut groups: BTreeMap<String, (Vec<String>, RegistryFinding)> = BTreeMap::new();
    for (path, change) in changes {
        let parts: Vec<&str> = path.split('\\').collect();
        let below = &parts[base.split('\\').count().min(parts.len())..];
        // The base itself only changes because a key was added under it.
        if below.is_empty() {
            continue;
        }
        let head: Vec<String> = below.iter().take(2).map(|s| s.to_string()).collect();
        let key = format!("HKCU\\{base}\\{}", head.join("\\"));
        let (_, finding) = groups.entry(key.to_lowercase()).or_insert_with(|| {
            (
                head.clone(),
                RegistryFinding {
                    key,
                    likely_the_apps: false,
                    added: 0,
                    changed: 0,
                    removed: 0,
                    examples: Vec::new(),
                },
            )
        });
        match change {
            Change::Added => finding.added += 1,
            Change::Changed => finding.changed += 1,
            Change::Removed => finding.removed += 1,
        }
        let rest = below[head.len()..].join("\\");
        if !rest.is_empty() {
            finding.examples.push(rest);
        }
    }
    let mut keys: Vec<RegistryFinding> = groups
        .into_values()
        .map(|(head, mut f)| {
            f.likely_the_apps = names.match_any(&head).is_some();
            f.examples.sort();
            f.examples.truncate(MAX_EXAMPLES);
            f
        })
        .collect();
    keys.sort_by(|a, b| {
        b.likely_the_apps
            .cmp(&a.likely_the_apps)
            .then((b.added + b.changed + b.removed).cmp(&(a.added + a.changed + a.removed)))
            .then(a.key.cmp(&b.key))
    });
    const MAX_KEYS: usize = 50;
    let more = keys.len().saturating_sub(MAX_KEYS);
    keys.truncate(MAX_KEYS);
    RegistryReport {
        shared: true,
        keys,
        more,
    }
}

// ---------------------------------------------------------------------------
// Named objects

/// `*` matches any text; no case.
fn wildcard(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && p[pi] != '*' && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// Whether `name` has one of `pids` as a number of its own (not inside a
/// longer run of letters and digits, as in a hash).
fn has_pid(name: &str, pids: &BTreeSet<u32>) -> bool {
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .filter_map(|part| part.parse::<u32>().ok())
        .any(|n| pids.contains(&n))
}

fn kind_name(kind: ObjectKind) -> &'static str {
    match kind {
        ObjectKind::Mutex => "mutex",
        ObjectKind::Event => "event",
        ObjectKind::Semaphore => "semaphore",
        ObjectKind::Section => "section",
    }
}

/// What the proposal does with each object the app held.
fn judge_objects(
    before: Option<&BTreeSet<NamedObject>>,
    held: &BTreeMap<NamedObject, BTreeSet<String>>,
    pids: &BTreeSet<u32>,
    ignore: &[String],
) -> Vec<ObjectFinding> {
    let mut out: Vec<ObjectFinding> = held
        .iter()
        .map(|(object, processes)| {
            let new = before.is_none_or(|b| !b.contains(object));
            let (verdict, why) = if object.scope == ObjectScope::Other {
                (
                    Verdict::LeftOut,
                    "outside the session's and the global namespace".to_string(),
                )
            } else if object.name.to_lowercase().starts_with("vink-") {
                (Verdict::LeftOut, "vink's own".to_string())
            } else if let Some(p) = ignore.iter().find(|p| wildcard(p, &object.name)) {
                (Verdict::LeftOut, format!("--ignore-object {p:?}"))
            } else if DEFAULT_IGNORED_OBJECTS
                .iter()
                .any(|p| wildcard(p, &object.name))
            {
                (
                    Verdict::LeftOut,
                    "a Windows or Steam component makes it in every app that uses it".to_string(),
                )
            } else if has_pid(&object.name, pids) {
                (
                    Verdict::LeftOut,
                    "its name has a process id, so each copy has its own already".to_string(),
                )
            } else if !new {
                (
                    Verdict::LeftOut,
                    "it existed before the app started: shared with other programs".to_string(),
                )
            } else if object.kind == ObjectKind::Mutex {
                (
                    Verdict::Proposed,
                    "a mutex the app created: how most apps find their first copy".to_string(),
                )
            } else {
                (
                    Verdict::Candidate,
                    format!(
                        "{} the app created: add it if a second copy still finds the first",
                        kind_name(object.kind)
                    ),
                )
            };
            ObjectFinding {
                scope: object.scope,
                kind: object.kind,
                name: object.name.clone(),
                held_by: processes.iter().cloned().collect(),
                new,
                verdict,
                why,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        a.verdict
            .cmp(&b.verdict)
            .then(a.kind.cmp(&b.kind))
            .then(a.name.cmp(&b.name))
    });
    out
}

// ---------------------------------------------------------------------------
// The block

fn toml_string(text: &str) -> String {
    toml::Value::String(text.to_string()).to_string()
}

fn toml_list(out: &mut String, key: &str, items: &[(&str, Option<&str>)], more: usize) {
    if items.is_empty() {
        return;
    }
    out.push_str(&format!("{key} = [\n"));
    for (value, comment) in items {
        match comment {
            None => out.push_str(&format!("    {},\n", toml_string(value))),
            Some(why) => out.push_str(&format!("    # {},  # {why}\n", toml_string(value))),
        }
    }
    if more > 0 {
        out.push_str(&format!("    # ... {more} more in the report\n"));
    }
    out.push_str("]\n");
}

/// The proposal: what is certain enough to use, and the rest commented out.
fn propose(objects: &[ObjectFinding], folders: &[FolderFinding]) -> Proposal {
    let proposed_objects: Vec<String> = objects
        .iter()
        .filter(|o| o.verdict == Verdict::Proposed)
        .map(|o| o.name.clone())
        .collect();
    let proposed_folders: Vec<String> = folders
        .iter()
        .filter(|f| f.proposed)
        .map(|f| f.folder.clone())
        .collect();
    let mut object_lines: Vec<(&str, Option<&str>)> = proposed_objects
        .iter()
        .map(|o| (o.as_str(), None))
        .collect();
    let candidates: Vec<&ObjectFinding> = objects
        .iter()
        .filter(|o| o.verdict == Verdict::Candidate)
        .collect();
    object_lines.extend(
        candidates
            .iter()
            .take(MAX_COMMENTED)
            .map(|o| (o.name.as_str(), Some(kind_name(o.kind)))),
    );
    let mut folder_lines: Vec<(&str, Option<&str>)> = proposed_folders
        .iter()
        .map(|f| (f.as_str(), None))
        .collect();
    let doubtful: Vec<&FolderFinding> = folders.iter().filter(|f| !f.proposed).collect();
    folder_lines.extend(
        doubtful
            .iter()
            .take(MAX_COMMENTED)
            .map(|f| (f.folder.as_str(), Some("maybe another program's"))),
    );
    let mut toml = String::from("[instances]\n");
    if object_lines.is_empty() && folder_lines.is_empty() {
        toml.push_str("# Nothing found that two copies would share.\n");
    }
    toml_list(
        &mut toml,
        "objects",
        &object_lines,
        candidates.len().saturating_sub(MAX_COMMENTED),
    );
    toml_list(
        &mut toml,
        "folders",
        &folder_lines,
        doubtful.len().saturating_sub(MAX_COMMENTED),
    );
    Proposal {
        objects: proposed_objects,
        folders: proposed_folders,
        toml,
    }
}

// ---------------------------------------------------------------------------
// Running it

/// The objects the app held, gathered while it ran.
#[derive(Default)]
struct Watch {
    held: BTreeMap<NamedObject, BTreeSet<String>>,
    pids: BTreeSet<u32>,
    after: Option<BTreeSet<NamedObject>>,
    exited: Option<Exited>,
    warnings: Vec<String>,
}

impl Watch {
    fn take(&mut self, report: NamedObjectsReport) {
        for h in &report.held {
            self.held
                .entry(h.object())
                .or_default()
                .insert(h.process.clone());
            self.pids.insert(h.pid);
        }
        self.pids.extend(report.pids);
        for w in report.warnings {
            if !self.warnings.contains(&w) {
                self.warnings.push(w);
            }
        }
    }
}

fn ask_objects(port: u16, run_id: Option<&str>, held_only: bool) -> Result<NamedObjectsReport> {
    let data = send_request(
        port,
        &AgentRequest::NamedObjects {
            run_id: run_id.map(str::to_string),
            held_only,
        },
    )?
    .into_data()?;
    serde_json::from_value(data).context("Invalid named_objects answer from the agent")
}

fn run_info(port: u16, run_id: &str) -> Result<crate::runs::RunInfo> {
    let data = send_request(
        port,
        &AgentRequest::Runs {
            run_id: Some(run_id.to_string()),
            label: None,
        },
    )?
    .into_data()?;
    serde_json::from_value(data).context("Invalid runs answer from the agent")
}

fn watch(port: u16, run_id: &str, started: Instant, seconds: u64, objects: bool) -> Result<Watch> {
    let mut seen = Watch::default();
    let deadline = started + Duration::from_secs(seconds);
    loop {
        if objects {
            seen.take(ask_objects(port, Some(run_id), true)?);
        }
        let info = run_info(port, run_id)?;
        seen.pids.extend(info.processes.iter().map(|p| p.pid));
        if !info.running {
            seen.exited = Some(Exited {
                after_ms: started.elapsed().as_millis() as u64,
                exit_code: info.exit_code,
            });
            break;
        }
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        std::thread::sleep(POLL.min(deadline - now));
    }
    if objects {
        let last = ask_objects(port, Some(run_id), false)?;
        seen.after = Some(last.objects.iter().cloned().collect());
        seen.take(last);
    }
    Ok(seen)
}

/// Launches the profile's app once, watches it, and proposes its
/// `[instances]` block.
pub fn discover(default_port: u16, spec: &str, opts: &DiscoverOptions) -> Result<DiscoverReport> {
    ensure!(
        (1..=3600).contains(&opts.seconds),
        "--seconds must be between 1 and 3600"
    );
    let (path, prof) = load_profile(spec)?;
    let port = prof.effective_port(default_port);
    if opts.up {
        crate::ops::ensure_session_up(port, &prof.session, 25_000)?;
    }
    let runs = crate::ops::fetch_runs(port)
        .context("The session is not running: start it with `vink up`, or pass --up")?;
    let running: Vec<&str> = runs
        .iter()
        .filter(|r| r.running)
        .filter_map(|r| r.label.as_deref())
        .filter(|l| crate::ops::is_label_of(&prof.app.name, l))
        .collect();
    ensure!(
        running.is_empty(),
        "{} is running already ({}). Stop it first with `vink stop -P {}`: discovery watches the first copy start",
        prof.app.name,
        running.join(", "),
        prof.app.name
    );

    let mut warnings = Vec::new();
    let exe = PathBuf::from(&prof.app.launch_exe);
    let roots = resolve_roots(&exe, &opts.roots, &mut warnings)?;
    let skip_patterns: Vec<String> = DEFAULT_SKIPS
        .iter()
        .map(|s| s.to_string())
        .chain(opts.skips.iter().cloned())
        .collect();
    let skips: Vec<Skip> = skip_patterns.iter().map(|s| Skip::new(s)).collect();
    let names = AppNames::of_profile(&prof, &exe);

    let objects = crate::client::supports(port, crate::named_objects::FEATURE)?;
    if !objects {
        warnings.push(
            "The running vink-agent cannot list named objects, so none are proposed. Restart the session with `vink shutdown` and `vink up` so it runs this vink."
                .into(),
        );
    }
    let before_objects: Option<BTreeSet<NamedObject>> = if objects {
        let report = ask_objects(port, None, false)?;
        warnings.extend(report.warnings);
        Some(report.objects.into_iter().collect())
    } else {
        None
    };
    let registry_before = if opts.registry {
        match registry_snapshot(SOFTWARE) {
            Ok(s) => Some(s),
            Err(e) => {
                warnings.push(format!("{e:#}"));
                None
            }
        }
    } else {
        None
    };

    let since = SystemTime::now() - SLACK;
    let started = Instant::now();
    let launched = crate::ops::run_loaded(port, &path, &prof, &crate::ops::RunOptions::default())?;
    let run_id = launched["launch"]["run_id"]
        .as_str()
        .context("The agent did not say which run it started")?
        .to_string();
    if let Some(list) = launched["warnings"].as_array() {
        warnings.extend(list.iter().filter_map(|w| w.as_str().map(str::to_string)));
    }

    let watched = watch(port, &run_id, started, opts.seconds, objects);
    let watched_ms = started.elapsed().as_millis() as u64;
    let mut stopped = false;
    let ended = matches!(&watched, Ok(w) if w.exited.is_some());
    if !opts.keep_running && !ended {
        match send_request(
            port,
            &AgentRequest::Stop {
                run_id: Some(run_id.clone()),
                label: None,
                grace_ms: opts.grace_ms,
            },
        )
        .and_then(|r| r.into_data())
        {
            Ok(_) => stopped = true,
            Err(e) => warnings.push(format!("Could not stop run {run_id}: {e:#}")),
        }
    }
    let mut watched = watched?;
    warnings.append(&mut watched.warnings);

    // What the app wrote while closing counts too.
    let files = scan_files(&roots, since, &skips);
    let is_new = |p: &Path| at_or_after(std::fs::metadata(p).and_then(|m| m.created()), since);
    let (folders, loose_files) = group_files(&roots, &files, &names, &is_new);

    let registry = match &registry_before {
        Some(before) => match registry_snapshot(SOFTWARE) {
            Ok(after) => Some(registry_changes(SOFTWARE, before, &after, &names)),
            Err(e) => {
                warnings.push(format!("{e:#}"));
                None
            }
        },
        None => None,
    };

    let found = judge_objects(
        before_objects.as_ref(),
        &watched.held,
        &watched.pids,
        &opts.ignore_objects,
    );
    let other_new_objects: Vec<NamedObject> = match (&before_objects, &watched.after) {
        (Some(before), Some(after)) => after
            .iter()
            .filter(|o| !before.contains(o) && !watched.held.contains_key(o))
            .take(MAX_OTHER_OBJECTS)
            .cloned()
            .collect(),
        _ => Vec::new(),
    };
    let proposal = propose(&found, &folders);

    let mut notes = vec![
        "Named objects: a mutex the app created and held is proposed; events, semaphores and sections it created are left commented out. Objects that existed before the launch, or whose name has a process id, are left out.".to_string(),
        "Folders: {app_dir} is proposed when the app wrote in it; other folders when their name matches the app's profile, executable, folder or product name, or when they were created while it ran. The rest is commented out: other programs on this PC write at the same time.".to_string(),
        "If a second copy still finds the first with this block, it may look for its window: an instance never sees the windows of the other copies, so try the commented-out objects next.".to_string(),
    ];
    if registry.as_ref().is_some_and(|r| !r.keys.is_empty()) {
        notes.push(
            "Registry keys are shared between copies: vink does not give each copy its own yet."
                .into(),
        );
    }
    if let Some(exited) = &watched.exited {
        notes.push(format!(
            "The app ended by itself after {:.1} s{}: what it does later was not seen. If it handed over to another program, point the profile's target_process at it.",
            exited.after_ms as f64 / 1000.0,
            exited
                .exit_code
                .map(|c| format!(" (exit code {c})"))
                .unwrap_or_default()
        ));
    }
    if opts.keep_running && watched.exited.is_none() {
        notes.push(format!(
            "The app is still running (run {run_id}): what it writes when it closes was not seen. Stop it with `vink stop --run {run_id}`."
        ));
    }

    Ok(DiscoverReport {
        profile: prof.app.name.clone(),
        run_id,
        watched_ms,
        exited: watched.exited,
        stopped,
        proposal,
        folders,
        loose_files,
        objects: found,
        other_new_objects,
        registry,
        watched: roots.iter().map(|r| r.label.clone()).collect(),
        skipped: skip_patterns,
        notes,
        warnings,
    })
}

// ---------------------------------------------------------------------------
// Text

fn scope_prefix(scope: ObjectScope) -> &'static str {
    match scope {
        ObjectScope::Local => "Local\\",
        ObjectScope::Global => "Global\\",
        ObjectScope::Other => "",
    }
}

/// The report for people: the block first, then what it is based on.
pub fn render_text(report: &DiscoverReport) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let ending = match (&report.exited, report.stopped) {
        (Some(_), _) => "until it ended by itself",
        (None, true) => "then stopped it",
        (None, false) => "and left it running",
    };
    let _ = writeln!(
        out,
        "Watched {} for {:.0} s (run {}), {ending}.\n",
        report.profile,
        report.watched_ms as f64 / 1000.0,
        report.run_id
    );
    let _ = writeln!(out, "Proposed block for the profile:\n");
    for line in report.proposal.toml.lines() {
        let _ = writeln!(out, "    {line}");
    }
    let _ = writeln!(out);

    if report.folders.is_empty() {
        let _ = writeln!(out, "Folders written: none.");
    } else {
        let _ = writeln!(out, "Folders written ({}):", report.folders.len());
        for f in &report.folders {
            let _ = writeln!(
                out,
                "  {} {}  {} file{} ({} new), {}: {}",
                if f.proposed { "+" } else { "?" },
                f.folder,
                f.files,
                if f.files == 1 { "" } else { "s" },
                f.created,
                crate::instances::format_bytes(f.bytes),
                f.why
            );
            for e in &f.examples {
                let _ = writeln!(out, "      {e}");
            }
        }
    }
    if !report.loose_files.is_empty() {
        let _ = writeln!(
            out,
            "Files written directly in a watched folder (not separated on their own):"
        );
        for f in report.loose_files.iter().take(MAX_EXAMPLES * 2) {
            let _ = writeln!(out, "  {f}");
        }
        if report.loose_files.len() > MAX_EXAMPLES * 2 {
            let _ = writeln!(
                out,
                "  ... {} more",
                report.loose_files.len() - MAX_EXAMPLES * 2
            );
        }
    }
    let _ = writeln!(out);

    let shown: Vec<&ObjectFinding> = report
        .objects
        .iter()
        .filter(|o| o.verdict != Verdict::LeftOut)
        .collect();
    let left_out = report.objects.len() - shown.len();
    if shown.is_empty() {
        let _ = writeln!(out, "Named objects the app created: none to propose.");
    } else {
        let _ = writeln!(out, "Named objects the app created ({}):", shown.len());
        for o in shown {
            let _ = writeln!(
                out,
                "  {} {} {}{}  ({}): {}",
                if o.verdict == Verdict::Proposed {
                    "+"
                } else {
                    "?"
                },
                kind_name(o.kind),
                scope_prefix(o.scope),
                o.name,
                o.held_by.join(", "),
                o.why
            );
        }
    }
    if left_out > 0 {
        let _ = writeln!(
            out,
            "  {left_out} other named object{} it held left out (see --output json).",
            if left_out == 1 { "" } else { "s" }
        );
    }
    let _ = writeln!(out);

    if let Some(registry) = &report.registry {
        if registry.keys.is_empty() {
            let _ = writeln!(out, "Registry keys changed under HKCU\\Software: none.");
        } else {
            let _ = writeln!(
                out,
                "Registry keys changed (shared between copies; vink does not separate them yet):"
            );
            for k in &registry.keys {
                let _ = writeln!(
                    out,
                    "  {} {}  {} added, {} changed, {} removed{}",
                    if k.likely_the_apps { "+" } else { "?" },
                    k.key,
                    k.added,
                    k.changed,
                    k.removed,
                    if k.likely_the_apps {
                        ": likely the app's"
                    } else {
                        ""
                    }
                );
            }
            if registry.more > 0 {
                let _ = writeln!(out, "  ... {} more", registry.more);
            }
        }
        let _ = writeln!(out);
    }

    let _ = writeln!(out, "How it was chosen:");
    for n in &report.notes {
        let _ = writeln!(out, "  - {n}");
    }
    if !report.warnings.is_empty() {
        let _ = writeln!(out, "\nWarnings:");
        for w in &report.warnings {
            let _ = writeln!(out, "  - {w}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(label: &str, path: &str, kind: RootKind) -> Root {
        Root {
            label: label.into(),
            path: PathBuf::from(path),
            kind,
        }
    }

    fn written(root: usize, rel: &str, created: bool) -> Written {
        Written {
            root,
            rel: rel.split('/').map(str::to_string).collect(),
            bytes: 10,
            created,
        }
    }

    fn object(scope: ObjectScope, kind: ObjectKind, name: &str) -> NamedObject {
        NamedObject {
            scope,
            kind,
            name: name.into(),
        }
    }

    #[test]
    fn skips_match_folder_names_in_a_row_without_case() {
        let skip = Skip::new("NVIDIA/DXCache");
        let parts = |p: &str| -> Vec<String> { p.split('/').map(str::to_lowercase).collect() };
        assert!(skip.matches(&parts("NVIDIA/DXCache")));
        assert!(skip.matches(&parts("x/nvidia/dxcache/y")));
        assert!(!skip.matches(&parts("NVIDIA/Other/DXCache")));
        assert!(Skip::new("Temp").matches(&parts("a/TEMP")));
        assert!(!Skip::new("").matches(&parts("a")));
    }

    #[test]
    fn app_names_come_from_the_profile_and_skip_generic_ones() {
        let names = AppNames::new(
            ["vlc", "Big Ambitions", "Win64", "bin", "x", "FL_2027"]
                .into_iter()
                .map(String::from),
        );
        assert_eq!(names.0, ["vlc", "bigambitions", "fl2027"]);
        assert_eq!(names.matching("vlc"), Some("vlc"));
        assert_eq!(names.matching("vlc-cache"), None, "short names match whole");
        assert_eq!(names.matching("Big Ambitions"), Some("bigambitions"));
        assert_eq!(names.matching("Big Ambitions Mods"), Some("bigambitions"));
        assert_eq!(names.matching("Hovgaard Games"), None);
        assert_eq!(names.matching("Microsoft"), None);
        let company = AppNames::new(["Microsoft Corporation".to_string()]);
        assert_eq!(
            company.matching("Microsoft"),
            None,
            "too short a part of it"
        );
    }

    #[test]
    fn files_are_grouped_into_the_folders_to_propose() {
        let roots = vec![
            root("{app_dir}", r"C:\Games\Big", RootKind::AppDir),
            root("{locallow}", r"C:\U\AppData\LocalLow", RootKind::Known),
            root("{appdata}", r"C:\U\AppData\Roaming", RootKind::Known),
            root("{localappdata}", r"C:\U\AppData\Local", RootKind::Known),
            root("{user}", r"C:\U", RootKind::User),
            root("D:/Mods", r"D:\Mods", RootKind::Extra),
        ];
        let files = vec![
            written(0, "logs/a.log", true),
            written(0, "settings.ini", false),
            written(1, "Hovgaard Games/Big Ambitions/Player.log", false),
            written(1, "Hovgaard Games/Big Ambitions/Saves/1.sav", true),
            written(2, "Other Vendor/Thing/state.json", false),
            written(2, "Other Vendor/Else/x.json", false),
            written(3, "IconCache.db", false),
            written(3, "Fresh/Deep/Deeper/f.txt", true),
            written(4, ".bigambitions/config", false),
            written(5, "build/out.dll", false),
        ];
        let names = AppNames::new(["Big Ambitions".to_string()]);
        let is_new = |p: &Path| p.ends_with("Fresh");
        let (folders, loose) = group_files(&roots, &files, &names, &is_new);
        let get = |name: &str| folders.iter().find(|f| f.folder == name).unwrap();
        let app = get("{app_dir}");
        assert!(app.proposed);
        assert_eq!((app.files, app.created), (2, 1));
        assert_eq!(app.examples, ["logs/a.log", "settings.ini"]);
        let low = get("{locallow}/Hovgaard Games/Big Ambitions");
        assert!(low.proposed, "{}", low.why);
        assert_eq!(low.examples, ["Player.log", "Saves/1.sav"]);
        let other = get("{appdata}/Other Vendor");
        assert!(!other.proposed);
        assert!(get("{localappdata}/Fresh/Deep").proposed);
        assert!(get("{user}/.bigambitions").proposed);
        assert!(get("D:/Mods").proposed);
        assert_eq!(loose, ["{localappdata}/IconCache.db"]);
        assert!(folders.last().is_some_and(|f| !f.proposed));
    }

    #[test]
    fn scanning_finds_new_files_and_leaves_out_skips_links_and_other_roots() {
        let base = std::env::temp_dir().join(format!("vink-discover-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let app = base.join("app");
        let inner = app.join("inner");
        std::fs::create_dir_all(app.join("Temp")).unwrap();
        std::fs::create_dir_all(inner.join("x")).unwrap();
        std::fs::create_dir_all(app.join("keep")).unwrap();
        std::fs::write(app.join("keep").join("a.txt"), b"hello").unwrap();
        std::fs::write(app.join("Temp").join("t.txt"), b"t").unwrap();
        std::fs::write(inner.join("x").join("i.txt"), b"i").unwrap();
        let roots = vec![
            root("{inner}", &inner.to_string_lossy(), RootKind::Known),
            root("{app_dir}", &app.to_string_lossy(), RootKind::AppDir),
        ];
        let skips = vec![Skip::new("Temp")];
        let since = SystemTime::now() - Duration::from_secs(60);
        let mut found: Vec<(usize, String)> = scan_files(&roots, since, &skips)
            .into_iter()
            .map(|w| (w.root, w.rel.join("/")))
            .collect();
        found.sort();
        assert_eq!(
            found,
            [(0, "x/i.txt".to_string()), (1, "keep/a.txt".to_string())]
        );
        let later = SystemTime::now() + Duration::from_secs(60);
        assert!(scan_files(&roots, later, &skips).is_empty());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn only_dot_folders_of_the_user_folder_are_watched() {
        let base = std::env::temp_dir().join(format!("vink-discover-user-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join(".app")).unwrap();
        std::fs::create_dir_all(base.join("Downloads")).unwrap();
        std::fs::write(base.join(".app").join("c"), b"1").unwrap();
        std::fs::write(base.join("Downloads").join("d"), b"1").unwrap();
        std::fs::write(base.join(".profile"), b"1").unwrap();
        let roots = vec![root("{user}", &base.to_string_lossy(), RootKind::User)];
        let since = SystemTime::now() - Duration::from_secs(60);
        let mut found: Vec<String> = scan_files(&roots, since, &[])
            .into_iter()
            .map(|w| w.rel.join("/"))
            .collect();
        found.sort();
        assert_eq!(found, [".app/c", ".profile"]);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_mutex_the_app_created_is_proposed_and_others_are_not() {
        let boot = object(ObjectScope::Local, ObjectKind::Mutex, "My Game Boot");
        let shared = object(ObjectScope::Local, ObjectKind::Mutex, "ZonesCounterMutex");
        let per_pid = object(
            ObjectScope::Local,
            ObjectKind::Mutex,
            "SM0:4242:304:WilStaging_02",
        );
        let hashed = object(
            ObjectScope::Global,
            ObjectKind::Mutex,
            "Studio_Game_cb33f528f0fef0293ab5cfafef86d307",
        );
        let event = object(ObjectScope::Local, ObjectKind::Event, "MyGameReady");
        let own = object(ObjectScope::Local, ObjectKind::Mutex, "vink-instanced-4242");
        let other = object(ObjectScope::Other, ObjectKind::Section, r"\KernelObjects\X");
        let ignored = object(ObjectScope::Local, ObjectKind::Mutex, "Crash Reporter Lock");
        let windows = object(
            ObjectScope::Local,
            ObjectKind::Mutex,
            "DirectInput.{5944E682-C92E-11CF-BFC7-444553540000}",
        );
        let steam = object(
            ObjectScope::Local,
            ObjectKind::Mutex,
            "SteamXInput_mutex-IPCWrapper",
        );
        let before: BTreeSet<NamedObject> = [shared.clone()].into();
        let held: BTreeMap<NamedObject, BTreeSet<String>> = [
            &boot, &shared, &per_pid, &hashed, &event, &own, &other, &ignored, &windows, &steam,
        ]
        .into_iter()
        .map(|o| (o.clone(), BTreeSet::from(["game.exe".to_string()])))
        .collect();
        let pids = BTreeSet::from([4242]);
        let found = judge_objects(Some(&before), &held, &pids, &["crash*".to_string()]);
        let verdict = |o: &NamedObject| found.iter().find(|f| f.name == o.name).unwrap().verdict;
        assert_eq!(verdict(&boot), Verdict::Proposed);
        assert_eq!(verdict(&hashed), Verdict::Proposed);
        assert_eq!(verdict(&event), Verdict::Candidate);
        for o in [&shared, &per_pid, &own, &other, &ignored, &windows, &steam] {
            assert_eq!(verdict(o), Verdict::LeftOut, "{}", o.name);
        }
        assert_eq!(found[0].verdict, Verdict::Proposed);
        // Without the namespace from before, everything held counts as new.
        let found = judge_objects(None, &held, &pids, &[]);
        assert_eq!(
            found
                .iter()
                .find(|f| f.name == shared.name)
                .unwrap()
                .verdict,
            Verdict::Proposed
        );
    }

    #[test]
    fn process_ids_count_only_as_numbers_of_their_own() {
        let pids = BTreeSet::from([1234]);
        assert!(has_pid("SM0:1234:304", &pids));
        assert!(has_pid("Lock_1234", &pids));
        assert!(!has_pid("abc1234def", &pids));
        assert!(!has_pid("12345", &pids));
    }

    #[test]
    fn wildcards_match_like_the_shim() {
        assert!(wildcard("crash*", "Crash Reporter"));
        assert!(wildcard("*boot", "My Game BOOT"));
        assert!(wildcard("a*c*e", "abcde"));
        assert!(!wildcard("a*c*e", "abcd"));
        assert!(wildcard("*", ""));
        assert!(!wildcard("x", "xy"));
    }

    #[test]
    fn the_block_is_valid_toml_with_the_proposed_entries() {
        let objects = vec![
            ObjectFinding {
                scope: ObjectScope::Local,
                kind: ObjectKind::Mutex,
                name: r#"Game "Boot" \ 1"#.into(),
                held_by: vec!["g.exe".into()],
                new: true,
                verdict: Verdict::Proposed,
                why: String::new(),
            },
            ObjectFinding {
                scope: ObjectScope::Local,
                kind: ObjectKind::Event,
                name: "Ready".into(),
                held_by: vec!["g.exe".into()],
                new: true,
                verdict: Verdict::Candidate,
                why: String::new(),
            },
        ];
        let folder = |name: &str, proposed: bool| FolderFinding {
            folder: name.into(),
            proposed,
            why: String::new(),
            files: 1,
            created: 0,
            bytes: 1,
            examples: Vec::new(),
        };
        let folders = vec![
            folder("{app_dir}", true),
            folder("{locallow}/Vendor/Game", true),
            folder("{appdata}/Other", false),
        ];
        let proposal = propose(&objects, &folders);
        #[derive(serde::Deserialize)]
        struct Doc {
            instances: crate::profile::InstancesSection,
        }
        let doc: Doc = toml::from_str(&proposal.toml).unwrap();
        assert_eq!(doc.instances.objects, [r#"Game "Boot" \ 1"#]);
        assert_eq!(
            doc.instances.folders,
            ["{app_dir}", "{locallow}/Vendor/Game"]
        );
        assert_eq!(proposal.objects, doc.instances.objects);
        assert_eq!(proposal.folders, doc.instances.folders);
        assert!(proposal.toml.contains(r#"# "Ready","#));
        assert!(proposal.toml.contains(r#"# "{appdata}/Other","#));

        let empty = propose(&[], &[]);
        let doc: Doc = toml::from_str(&empty.toml).unwrap();
        assert!(doc.instances.is_empty());
        assert!(empty.toml.contains("Nothing found"));
    }

    #[test]
    fn registry_changes_are_grouped_by_vendor_and_app() {
        let snap = |keys: &[(&str, u64)]| -> RegistrySnapshot {
            keys.iter()
                .map(|(k, t)| (k.to_lowercase(), (k.to_string(), *t)))
                .collect()
        };
        let before = snap(&[
            ("Software", 1),
            ("Software\\Vendor", 1),
            ("Software\\Vendor\\Big Ambitions", 1),
            ("Software\\Vendor\\Big Ambitions\\Settings", 1),
            ("Software\\Old", 1),
            ("Software\\Same", 1),
        ]);
        let after = snap(&[
            ("Software", 2),
            ("Software\\Vendor", 1),
            ("Software\\Vendor\\Big Ambitions", 2),
            ("Software\\Vendor\\Big Ambitions\\Settings", 2),
            ("Software\\Vendor\\Big Ambitions\\Unity", 2),
            ("Software\\Same", 1),
        ]);
        let names = AppNames::new(["Big Ambitions".to_string()]);
        let report = registry_changes("Software", &before, &after, &names);
        assert!(report.shared);
        assert_eq!(report.keys.len(), 2, "{:?}", report.keys);
        let app = &report.keys[0];
        assert_eq!(app.key, "HKCU\\Software\\Vendor\\Big Ambitions");
        assert!(app.likely_the_apps);
        // Big Ambitions itself changed only because Unity was added.
        assert_eq!((app.added, app.changed, app.removed), (1, 1, 0));
        assert_eq!(app.examples, ["Settings", "Unity"]);
        let old = &report.keys[1];
        assert_eq!(old.key, "HKCU\\Software\\Old");
        assert_eq!((old.added, old.changed, old.removed), (0, 0, 1));
        assert!(!old.likely_the_apps);
    }

    #[test]
    fn the_registry_snapshot_sees_a_key_change() {
        use windows::Win32::Foundation::ERROR_SUCCESS;
        use windows::Win32::System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_VOLATILE, RegCloseKey, RegCreateKeyExW,
            RegDeleteTreeW,
        };
        use windows::core::HSTRING;
        let base = format!("Software\\vink-test-discover-{}", std::process::id());
        let create = |path: &str| unsafe {
            let mut key = HKEY::default();
            let err = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(path),
                None,
                None,
                REG_OPTION_VOLATILE,
                KEY_WRITE,
                None,
                &mut key,
                None,
            );
            assert_eq!(err, ERROR_SUCCESS);
            let _ = RegCloseKey(key);
        };
        create(&base);
        create(&format!("{base}\\A"));
        let before = registry_snapshot(&base).unwrap();
        assert_eq!(before.len(), 2);
        create(&format!("{base}\\A\\B"));
        let after = registry_snapshot(&base).unwrap();
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(base.as_str()));
        }
        assert_eq!(after.len(), 3);
        let report = registry_changes(&base, &before, &after, &AppNames::default());
        assert_eq!(report.keys.len(), 1, "{:?}", report.keys);
        assert_eq!(report.keys[0].key, format!("HKCU\\{base}\\A\\B"));
        assert_eq!((report.keys[0].added, report.keys[0].changed), (1, 0));
    }

    #[test]
    fn roots_put_the_most_specific_first_and_take_variables() {
        let exe = std::env::current_exe().unwrap();
        let mut warnings = Vec::new();
        let roots = resolve_roots(
            &exe,
            &["{localappdata}/SomeTool".to_string()],
            &mut warnings,
        )
        .unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        let lens: Vec<usize> = roots.iter().map(|r| folder_key(&r.path).len()).collect();
        assert!(lens.windows(2).all(|w| w[0] >= w[1]));
        let labels: Vec<&str> = roots.iter().map(|r| r.label.as_str()).collect();
        for l in [
            "{app_dir}",
            "{appdata}",
            "{localappdata}",
            "{locallow}",
            "{user}",
        ] {
            assert!(labels.contains(&l), "{labels:?}");
        }
        let extra = roots.iter().find(|r| r.kind == RootKind::Extra).unwrap();
        assert_eq!(extra.label, "{localappdata}/SomeTool");
        assert!(extra.path.ends_with("SomeTool"));
        assert!(resolve_roots(&exe, &["relative".to_string()], &mut warnings).is_err());
    }

    #[test]
    fn the_text_shows_the_block_and_the_reasons() {
        let report = DiscoverReport {
            profile: "mygame".into(),
            run_id: "r1-1".into(),
            watched_ms: 30_000,
            exited: None,
            stopped: true,
            proposal: Proposal {
                objects: vec!["Boot".into()],
                folders: vec!["{app_dir}".into()],
                toml: "[instances]\nobjects = [\n    \"Boot\",\n]\n".into(),
            },
            folders: vec![FolderFinding {
                folder: "{app_dir}".into(),
                proposed: true,
                why: "the app's own folder".into(),
                files: 2,
                created: 1,
                bytes: 2048,
                examples: vec!["a.log".into()],
            }],
            loose_files: vec![],
            objects: vec![ObjectFinding {
                scope: ObjectScope::Local,
                kind: ObjectKind::Mutex,
                name: "Boot".into(),
                held_by: vec!["game.exe".into()],
                new: true,
                verdict: Verdict::Proposed,
                why: "a mutex".into(),
            }],
            other_new_objects: vec![],
            registry: Some(RegistryReport {
                shared: true,
                keys: vec![],
                more: 0,
            }),
            watched: vec!["{app_dir}".into()],
            skipped: vec![],
            notes: vec!["note".into()],
            warnings: vec![],
        };
        let text = render_text(&report);
        assert!(text.contains("Watched mygame for 30 s (run r1-1), then stopped it."));
        assert!(text.contains("    [instances]"));
        assert!(text.contains("+ {app_dir}  2 files (1 new), 2.0 KiB: the app's own folder"));
        assert!(text.contains("+ mutex Local\\Boot  (game.exe)"));
        assert!(text.contains("Registry keys changed under HKCU\\Software: none."));
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["objects"][0]["verdict"], "proposed");
        assert_eq!(json["objects"][0]["kind"], "mutex");
    }
}
