//! The space that generations take (E6.2c).
//!
//! **Sharing.** A file that another generation already has is a hard link to
//! it: one content on disk with several names. Windows keeps the content
//! until its last name goes, so deleting a generation takes nothing from the
//! others, and there is no index that an interruption could leave wrong. A
//! link only stays when the content it leads to was just checked. The ids and
//! the folders are the same as without links, and where the disk has none
//! each generation has its own copy.
//!
//! Writing to one name changes them all, so links never leave this folder:
//! an instance gets copies, and a file that a deploy script linked from
//! somewhere else is copied first.
//!
//! **Quota.** It is checked when a generation is complete and still has no
//! name. `create` stops no app and changes no instance, so one that does not
//! fit leaves everything as it was. Nothing is deleted to make room.
//!
//! **What stays.** `Holders::of` is the one place that says what needs a
//! generation.
//!
//! **Cleanup.** `clean` follows the same steps with `dry_run`, up to the
//! moment of deleting. A generation goes away in one rename to a name that
//! `leftovers` finds, so an interruption never leaves half of one.

use std::collections::{HashMap, HashSet};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    FILE_ID_INFO, FILE_INFO_BY_HANDLE_CLASS, FILE_STANDARD_INFO, FileIdInfo, FileStandardInfo,
    GetFileInformationByHandleEx,
};

use super::*;

/// Space that the generations of all apps may take, in MiB. Unset or 0: no
/// limit.
const MAX_ENV: &str = "VINK_GENERATIONS_MB";
/// Space after which `create` warns, in MiB. 0: never.
const WARN_ENV: &str = "VINK_GENERATIONS_WARN_MB";
/// Whole builds of an app are often a few GiB each.
const DEFAULT_WARN_MB: u64 = 20_480;
const MIB: u64 = 1024 * 1024;
/// Generations of each app that `clean` keeps, the last ones built, unless
/// told otherwise. `latest` means the first of them.
const DEFAULT_KEEP: usize = 1;
const MS_PER_DAY: u64 = 86_400_000;

/// In the deploy's temporary folder: where files go when a link or a copy
/// takes their place.
pub(super) const ASIDE: &str = ".aside";

const DELETE: u32 = 0x0001_0000;
const FILE_SHARE_ALL: u32 = 7;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const ERROR_SHARING_VIOLATION: i32 = 32;
/// Read-only, hidden and system: all names of a file have the same ones.
const ATTRIBUTES: u32 = 0x1 | 0x2 | 0x4;

// ---------------------------------------------------------------------------
// Files with several names
// ---------------------------------------------------------------------------

/// What identifies a file on disk, whatever its name: volume and number.
type FileId = (u64, [u8; 16]);

struct OnDisk {
    bytes: u64,
    /// Set when it has more than one name.
    shared: Option<FileId>,
}

/// How the file at `path` is kept, or `None` when it is not there anymore.
fn on_disk(path: &Path) -> Result<Option<OnDisk>> {
    use std::os::windows::io::AsRawHandle;
    fn ask<T: Default>(file: &File, what: FILE_INFO_BY_HANDLE_CLASS) -> Result<T> {
        let mut out = T::default();
        // SAFETY: `out` is the structure that `what` fills, with its size.
        unsafe {
            GetFileInformationByHandleEx(
                HANDLE(file.as_raw_handle()),
                what,
                (&raw mut out).cast(),
                size_of::<T>() as u32,
            )?;
        }
        Ok(out)
    }
    let failed = || format!("Could not read {}", path.display());
    let opened = OpenOptions::new()
        // Only what describes it, so nobody who has it open is in the way.
        .access_mode(0)
        .share_mode(FILE_SHARE_ALL)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path);
    let file = match opened {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(failed),
    };
    let info: FILE_STANDARD_INFO = ask(&file, FileStandardInfo).with_context(failed)?;
    let shared = if info.NumberOfLinks > 1 {
        // A disk that cannot tell counts as one file per name.
        ask::<FILE_ID_INFO>(&file, FileIdInfo).ok()
    } else {
        None
    };
    Ok(Some(OnDisk {
        bytes: info.EndOfFile.max(0) as u64,
        shared: shared.map(|id| (id.VolumeSerialNumber, id.FileId.Identifier)),
    }))
}

/// The files below `dir`, without links and without what is deleted
/// meanwhile.
fn files_below(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut left = vec![dir.to_path_buf()];
    while let Some(dir) = left.pop() {
        for name in names_in(&dir)? {
            let path = dir.join(name);
            match std::fs::symlink_metadata(&path) {
                Ok(meta) if instances::is_reparse_point(&meta) => {}
                Ok(meta) if meta.is_dir() => left.push(path),
                Ok(_) => out.push(path),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(e).with_context(|| format!("Could not read {}", path.display()));
                }
            }
        }
    }
    Ok(out)
}

/// A temporary folder that takes files out of the way.
struct Aside<'a> {
    dir: &'a Path,
    next: usize,
}

impl<'a> Aside<'a> {
    fn new(dir: &'a Path) -> Self {
        Self { dir, next: 0 }
    }

    /// Moves `path` there and returns where it is now.
    fn take(&mut self, path: &Path) -> Result<PathBuf> {
        loop {
            self.next += 1;
            let to = self.dir.join(self.next.to_string());
            if std::fs::symlink_metadata(&to).is_err() {
                swap::rename(path, &to)?;
                return Ok(to);
            }
        }
    }
}

/// Copies the files in `kept` that have another name somewhere. A deploy
/// script may make links to the build, and building again would write in the
/// generation.
pub(super) fn own_copies(kept: &Path, aside: &Path) -> Result<()> {
    let mut aside = Aside::new(aside);
    for path in files_below(kept)? {
        if on_disk(&path)?.is_some_and(|f| f.shared.is_some()) {
            let linked = aside.take(&path)?;
            std::fs::copy(&linked, &path)
                .with_context(|| format!("Could not copy {}", path.display()))?;
        }
    }
    Ok(())
}

/// Makes `files` of the generation in `staging`, which are in `kept`, be the
/// ones that other generations have, when their content is the same. Returns
/// the bytes that take no more space because of it.
///
/// Needs no lock: a generation deleted meanwhile has nothing to link to, and
/// what is linked already stays.
pub(super) fn share(staging: &Path, kept: &Path, aside: &Path, files: &[SavedFile]) -> Result<u64> {
    let root = staging
        .ancestors()
        .nth(2)
        .context("No generations folder")?;
    let key = |f: &SavedFile| (f.sha256.clone(), f.bytes);
    // Where each content may be: the files of a generation and a path there.
    let mut places: HashMap<_, Vec<(PathBuf, PathBuf)>> = files
        .iter()
        .filter(|f| f.bytes > 0)
        .map(|f| (key(f), Vec::new()))
        .collect();
    for app in folders(root)? {
        for dir in generation_dirs(&app)? {
            let Ok(Some(manifest)) = read_json::<Manifest>(&dir.join(MANIFEST_FILE)) else {
                continue;
            };
            for file in manifest.files {
                let path = PathBuf::from(&file.path);
                if let Some(found) = places.get_mut(&key(&file))
                    && path.components().all(|c| matches!(c, Component::Normal(_)))
                {
                    found.push((dir.join(FILES), path));
                }
            }
        }
    }
    let mut aside = Aside::new(aside);
    // Damaged, or with as many names as Windows allows.
    let mut useless = HashSet::new();
    let mut shared = 0;
    for file in files {
        let Some(found) = places.get_mut(&key(file)) else {
            continue;
        };
        let at = kept.join(&file.path);
        for (dir, path) in found.iter() {
            let Ok(from) = swap::below(dir, path) else {
                continue;
            };
            let Ok(Some(there)) = on_disk(&from) else {
                continue;
            };
            if there.shared.is_some_and(|id| useless.contains(&id))
                || attributes(&from) != attributes(&at)
            {
                continue;
            }
            if link(&from, kept, file, &mut aside)? {
                shared += file.bytes;
                break;
            }
            useless.extend(there.shared);
        }
        // For the next one like it in this same generation.
        found.push((kept.to_path_buf(), PathBuf::from(&file.path)));
    }
    Ok(shared)
}

fn attributes(path: &Path) -> Option<u32> {
    use std::os::windows::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).ok()?;
    Some(meta.file_attributes() & ATTRIBUTES)
}

/// Makes `file` of `kept` another name of the file `from`. False, with
/// nothing changed, when it cannot be or `from` does not hold what it should.
fn link(from: &Path, kept: &Path, file: &SavedFile, aside: &mut Aside) -> Result<bool> {
    let at = kept.join(&file.path);
    let own = aside.take(&at)?;
    if std::fs::hard_link(from, &at).is_ok() {
        // Read through the new name, which nobody else moves or replaces.
        let same = inventory(kept, &[PathBuf::from(&file.path)])
            .is_ok_and(|found| found == std::slice::from_ref(file));
        if same {
            // Or it goes away later, with the temporary folder.
            let _ = std::fs::remove_file(&own);
            return Ok(true);
        }
        aside.take(&at)?;
    }
    swap::rename(&own, &at)?;
    Ok(false)
}

// ---------------------------------------------------------------------------
// How much space they take
// ---------------------------------------------------------------------------

/// The folders in `root`, without the ones that are not finished.
fn folders(root: &Path) -> Result<Vec<PathBuf>> {
    Ok(names_in(root)?
        .into_iter()
        .filter(|name| !name.to_string_lossy().starts_with('.'))
        .map(|name| root.join(name))
        .filter(|path| path.is_dir())
        .collect())
}

fn generation_dirs(app_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut all = folders(app_dir)?;
    all.retain(|dir| {
        let name = dir.file_name().unwrap_or_default();
        name.to_string_lossy().starts_with(ID_PREFIX)
    });
    Ok(all)
}

/// What a folder takes on disk.
#[derive(Default)]
struct Usage {
    /// Files with no other name.
    own: u64,
    shared: HashMap<FileId, u64>,
}

impl Usage {
    fn of(dir: &Path) -> Result<Self> {
        let mut out = Self::default();
        for path in files_below(dir)? {
            let Some(file) = on_disk(&path)? else {
                continue;
            };
            match file.shared {
                Some(id) => {
                    out.shared.insert(id, file.bytes);
                }
                None => out.own += file.bytes,
            }
        }
        Ok(out)
    }

    /// What several folders take together.
    fn total<'a>(all: impl IntoIterator<Item = &'a Usage>) -> u64 {
        let mut seen = HashSet::new();
        let mut total = 0;
        for usage in all {
            total += usage.own;
            for (id, bytes) in &usage.shared {
                if seen.insert(id) {
                    total += bytes;
                }
            }
        }
        total
    }
}

/// How much generations may take, in bytes. 0 is no limit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Quota {
    /// All apps together (`VINK_GENERATIONS_MB`).
    pub all: u64,
    /// The app of the profile (`[generations] max_mb`).
    pub app: u64,
    /// Only warns (`VINK_GENERATIONS_WARN_MB`).
    pub warn: u64,
}

impl Quota {
    pub fn of(prof: &Profile) -> Result<Self> {
        let read = |name: &str, default: u64| {
            let text = std::env::var(name).unwrap_or_default();
            Ok::<u64, anyhow::Error>(mib(name, &text, default)?.saturating_mul(MIB))
        };
        Ok(Self {
            all: read(MAX_ENV, 0)?,
            app: prof.generations.max_mb.unwrap_or(0).saturating_mul(MIB),
            warn: read(WARN_ENV, DEFAULT_WARN_MB)?,
        })
    }

    /// Fails when the generation in `staging`, which will be `id`, does not
    /// fit. The caller keeps what it returns until the generation has its
    /// name: another app's could take the same room.
    pub fn check(&self, app_dir: &Path, staging: &Path, id: &str) -> Result<Option<swap::Lock>> {
        let root = app_dir.parent().context("No generations folder")?;
        let lock = (self.all > 0).then(|| swap::Lock::wait(root)).transpose()?;
        let fits = |limit: u64, apps: &[PathBuf], whose: &str, setting: &str| -> Result<()> {
            let mut all = Vec::new();
            for app in apps {
                for dir in generation_dirs(app)? {
                    // That one is damaged, and this one takes its place.
                    if dir != app_dir.join(id) {
                        all.push(Usage::of(&dir)?);
                    }
                }
            }
            let before = Usage::total(&all);
            all.push(Usage::of(staging)?);
            let after = Usage::total(&all);
            ensure!(
                after <= limit,
                "There is no room for it: it needs {} more, and {whose} generations take {} of the {} that {setting} allows. The generations and instances you have did not change. `vink generation clean --dry-run` shows which ones can be deleted",
                instances::format_bytes(after - before),
                instances::format_bytes(before),
                instances::format_bytes(limit)
            );
            Ok(())
        };
        if self.app > 0 {
            let app = [app_dir.to_path_buf()];
            fits(self.app, &app, "this app's", "[generations] max_mb")?;
        }
        if self.all > 0 {
            fits(self.all, &folders(root)?, "all", MAX_ENV)?;
        }
        Ok(lock)
    }

    /// For when generations take a lot and there is no limit for them.
    pub fn warning(&self, app_dir: &Path) -> Option<String> {
        if self.warn == 0 || self.all > 0 {
            return None;
        }
        let mut all = Vec::new();
        for app in folders(app_dir.parent()?).ok()? {
            for dir in generation_dirs(&app).ok()? {
                all.push(Usage::of(&dir).ok()?);
            }
        }
        let total = Usage::total(&all);
        (total > self.warn).then(|| {
            format!(
                "Generations take {}, over {} (set {WARN_ENV} to change when this is said, or 0 for never). `vink generation clean --dry-run` shows which ones can be deleted, and {MAX_ENV} sets a limit",
                instances::format_bytes(total),
                instances::format_bytes(self.warn)
            )
        })
    }
}

/// A number of MiB. One that is not understood is an error: a limit that is
/// ignored fills the disk.
fn mib(name: &str, text: &str, default: u64) -> Result<u64> {
    match text.trim() {
        "" => Ok(default),
        text => text
            .parse()
            .ok()
            .with_context(|| format!("{name} is {text:?}, and it has to be a number of MiB")),
    }
}

// ---------------------------------------------------------------------------
// What needs them
// ---------------------------------------------------------------------------

/// The folders where vink keeps things, for all apps or for one.
#[derive(Debug, Clone)]
pub(super) struct Places {
    pub generations: PathBuf,
    pub instances: PathBuf,
    pub states: PathBuf,
    /// The cases of every app.
    pub cases: PathBuf,
}

impl Places {
    pub fn roots() -> Result<Self> {
        Ok(Self {
            generations: generations_root()?,
            instances: instances::stores_root()?,
            states: state::states_root()?,
            cases: crate::case::cases_root()?,
        })
    }

    /// The ones of an app, from the ones of all.
    pub fn app(&self, key: &str) -> Self {
        Self {
            generations: self.generations.join(key),
            instances: self.instances.join(key),
            states: self.states.join(key),
            cases: self.cases.clone(),
        }
    }

    /// The apps with generations, or only `key`.
    pub fn apps(&self, key: Option<&str>) -> Result<Vec<Self>> {
        if let Some(key) = key {
            return Ok(vec![self.app(key)]);
        }
        let names = folders(&self.generations)?.into_iter().filter_map(|dir| {
            let name = dir.file_name()?;
            Some(self.app(&name.to_string_lossy()))
        });
        Ok(names.collect())
    }
}

/// The folder name of a profile's app.
pub(super) fn key_of(spec: Option<&str>) -> Result<Option<String>> {
    spec.map(|spec| {
        let (_, prof) = load_profile(spec)?;
        instances::app_key(Path::new(&prof.app.launch_exe))
    })
    .transpose()
}

/// Something that needs a generation, by its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Holder {
    Alias(String),
    /// An instance that has it.
    Instance(String),
    /// An instance that `rollback` would take back to it.
    WayBack(String),
    /// A saved state of an instance that had it.
    State(String),
    /// A case (E6.3b) that is about it.
    Case(String),
}

impl Holder {
    /// Why `clean` keeps the generation.
    fn reason(&self) -> String {
        match self {
            Self::Alias(name) => format!("It is {name}"),
            Self::Instance(name) => format!("Instance {name} has it"),
            Self::WayBack(name) => format!("Instance {name} goes back to it with rollback"),
            Self::State(name) => format!("Saved state {name} was made with it"),
            Self::Case(id) => format!("Case {id} is about it"),
        }
    }

    /// Why generation `id` is not deleted, and what to do about it.
    fn refusal(&self, id: &str) -> String {
        match self {
            Self::Alias(name) => format!(
                "Generation {id} is {name}: give that alias to another one first, or remove it with `vink generation rm --alias`"
            ),
            Self::Instance(name) => format!(
                "Instance {name} has generation {id}: give it another one first, or delete the instance with `vink instances rm`"
            ),
            Self::WayBack(name) => format!(
                "Instance {name} goes back to generation {id} with `vink generation rollback`"
            ),
            Self::State(name) => format!(
                "Saved state {name} was made with generation {id}: delete the state first with `vink state rm`"
            ),
            Self::Case(case) => format!(
                "Case {case} is about generation {id}: remove the case first with `vink case rm`"
            ),
        }
    }
}

/// What needs the generations of an app.
#[derive(Debug, Default)]
pub(super) struct Holders {
    /// The id of a generation, and what needs it.
    found: Vec<(String, Holder)>,
    /// What could not be read. Nobody knows what it needs, so nothing is
    /// deleted while there is any.
    pub unreadable: Vec<String>,
}

impl Holders {
    /// Looks in every place where vink writes down that it needs a
    /// generation.
    ///
    /// To protect them from somewhere else, add a variant to `Holder`, the folder to `Places`, and one more `add`
    /// here with the `(id, holder)` pairs found there. `rm`, `clean` and the
    /// reasons they give follow from that.
    ///
    /// The history of runs (E6.4) is left out on purpose. Every run adds to
    /// it and it goes away by age, so it would keep almost everything for a
    /// month. A record still says which generation it was. What is worth
    /// repeating after a crash is its `failed-<run>` state, which counts.
    pub fn of(app: &Places) -> Self {
        let mut out = Self::default();
        out.add(aliases(&app.generations));
        match names_in(&app.instances) {
            Ok(names) => {
                for name in names {
                    let store = app.instances.join(&name);
                    out.add(instance(&store, &name.to_string_lossy()));
                }
            }
            Err(e) => out.add(Err(e)),
        }
        out.add(states(&app.states));
        out.add(cases(&app.cases));
        out
    }

    fn add(&mut self, found: Result<Vec<(String, Holder)>>) {
        match found {
            Ok(found) => self.found.extend(found),
            Err(e) => self.unreadable.push(format!("{e:#}")),
        }
    }

    fn all<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a Holder> {
        let of_it = self.found.iter().filter(move |(of, _)| of == id);
        of_it.map(|(_, holder)| holder)
    }

    fn names(&self, id: &str, which: impl Fn(&Holder) -> Option<&String>) -> Vec<String> {
        self.all(id).filter_map(which).cloned().collect()
    }

    pub fn aliases(&self, id: &str) -> Vec<String> {
        self.names(id, |h| match h {
            Holder::Alias(name) => Some(name),
            _ => None,
        })
    }

    pub fn instances(&self, id: &str) -> Vec<String> {
        self.names(id, |h| match h {
            Holder::Instance(name) => Some(name),
            _ => None,
        })
    }

    pub fn states(&self, id: &str) -> Vec<String> {
        self.names(id, |h| match h {
            Holder::State(name) => Some(name),
            _ => None,
        })
    }

    pub fn cases(&self, id: &str) -> Vec<String> {
        self.names(id, |h| match h {
            Holder::Case(id) => Some(id),
            _ => None,
        })
    }

    /// Why nobody can say that a generation is free, if so.
    fn doubt(&self) -> Option<String> {
        (!self.unreadable.is_empty()).then(|| {
            format!(
                "Something that may need it could not be read: {}",
                self.unreadable.join("; ")
            )
        })
    }

    /// Fails when something that `counts` needs `id`, or may need it.
    fn check_free(&self, id: &str, counts: impl Fn(&Holder) -> bool) -> Result<()> {
        if let Some(holder) = self.all(id).find(|h| counts(h)) {
            bail!("{}", holder.refusal(id));
        }
        if let Some(doubt) = self.doubt() {
            bail!("Generation {id} was not deleted. {doubt}");
        }
        Ok(())
    }
}

fn aliases(app_dir: &Path) -> Result<Vec<(String, Holder)>> {
    Ok(read_aliases(app_dir)?
        .into_iter()
        .map(|(alias, id)| (id, Holder::Alias(alias)))
        .collect())
}

/// What the instance kept in `store` needs. While its files are changing,
/// that includes the generation it has again if the change does not end.
fn instance(store: &Path, name: &str) -> Result<Vec<(String, Holder)>> {
    let mut records: Vec<Record> = read_record(store)?.into_iter().collect();
    if swap::interrupted(store) {
        records.extend(read_json(&swap::version_before(store, RECORD_FILE))?);
    }
    if records.is_empty() {
        // A change may have ended between those two looks.
        records.extend(read_record(store)?);
    }
    let mut out = Vec::new();
    for mut record in records {
        if let Some(before) = record.previous.pop() {
            out.push((before, Holder::WayBack(name.into())));
        }
        out.push((record.id, Holder::Instance(name.into())));
    }
    Ok(out)
}

fn states(app_states: &Path) -> Result<Vec<(String, Holder)>> {
    Ok(state::generations_of(app_states)?
        .into_iter()
        .map(|(state, id)| (id, Holder::State(state)))
        .collect())
}

/// Of any app: an id says what is in a generation, so the same one for
/// another app is only kept for longer.
fn cases(root: &Path) -> Result<Vec<(String, Holder)>> {
    Ok(crate::case::generations_of(root)?
        .into_iter()
        .map(|(case, id)| (id, Holder::Case(case)))
        .collect())
}

// ---------------------------------------------------------------------------
// Deleting them
// ---------------------------------------------------------------------------

/// Whether a vink is putting the generation in `dir` in an instance, or about
/// to: `open` keeps its manifest open and lets nobody delete it. Asking for
/// the right to delete tells that apart from whoever only reads the file, and
/// is in no reader's way.
fn in_use(dir: &Path) -> bool {
    OpenOptions::new()
        .access_mode(DELETE)
        .share_mode(FILE_SHARE_ALL)
        .open(dir.join(MANIFEST_FILE))
        .is_err_and(|e| e.raw_os_error() == Some(ERROR_SHARING_VIOLATION))
}

const IN_USE: &str = "Another vink is using it now";

/// Takes generation `id` away in one step, to a folder that `leftovers`
/// finds. Fails while somebody uses it. The caller holds the lock.
pub(super) fn set_aside(app_dir: &Path, id: &str) -> Result<PathBuf> {
    let dir = app_dir.join(id);
    ensure!(!in_use(&dir), "Generation {id} stays. {IN_USE}");
    let pid = std::process::id();
    let to = app_dir.join(format!("{PARTIAL}removed-{pid}-{id}"));
    instances::remove_store(&to)?;
    swap::rename(&dir, &to)?;
    Ok(to)
}

/// Deletes generation `id` unless something that `counts` needs it. The
/// caller holds the lock.
pub(super) fn discard(
    app: &Places,
    id: &str,
    counts: impl Fn(&Holder) -> bool + Copy,
) -> Result<()> {
    Holders::of(app).check_free(id, counts)?;
    let aside = set_aside(&app.generations, id)?;
    // An instance may have got it just before. From here on none can.
    if let Err(e) = Holders::of(app).check_free(id, counts) {
        swap::rename(&aside, &app.generations.join(id))?;
        return Err(e);
    }
    // It is not a generation anymore, and `tidy` ends what this cannot.
    let _ = instances::remove_store(&aside);
    Ok(())
}

/// What `vink generation clean` deletes.
#[derive(Debug, Clone, Default)]
pub struct Cleaning {
    /// Only the ones last built at least this many days ago.
    pub older_than_days: Option<u64>,
    /// How many of the last ones built stay for each app (default 1).
    pub keep: Option<usize>,
    /// Only say what it would do.
    pub dry_run: bool,
}

/// A generation that `clean` deletes or keeps.
#[derive(Debug, Clone, Serialize)]
pub struct Cleaned {
    pub app_key: String,
    pub id: String,
    /// Absent when its description cannot be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub built_ms: Option<u64>,
    /// With the files that other generations also have.
    pub bytes: u64,
    /// Why it stays.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
}

/// `vink generation clean`.
#[derive(Debug, Clone, Serialize)]
pub struct CleanReport {
    /// Nothing was deleted: this is what would be.
    pub dry_run: bool,
    pub removed: Vec<Cleaned>,
    pub kept: Vec<Cleaned>,
    /// What interrupted deploys and deletions left, deleted too.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub leftovers: Vec<String>,
    /// What the generations of all apps took before, each shared file once.
    pub stored_bytes: u64,
    /// Without the files that a generation that stays also has.
    pub freed_bytes: u64,
}

/// Deletes the generations that nothing needs, of one profile's app or of
/// all of them. With `dry_run` it only says which ones.
pub fn clean(spec: Option<&str>, what: &Cleaning) -> Result<CleanReport> {
    let key = key_of(spec)?;
    clean_in(&Places::roots()?, key.as_deref(), what, instances::now_ms())
}

fn clean_in(roots: &Places, key: Option<&str>, what: &Cleaning, now: u64) -> Result<CleanReport> {
    let mut report = CleanReport {
        dry_run: what.dry_run,
        removed: Vec::new(),
        kept: Vec::new(),
        leftovers: Vec::new(),
        stored_bytes: 0,
        freed_bytes: 0,
    };
    // Of every app: they may share files with the ones that go.
    let mut usage: BTreeMap<PathBuf, Usage> = BTreeMap::new();
    for app in folders(&roots.generations)? {
        for dir in generation_dirs(&app)? {
            let takes = Usage::of(&dir)?;
            usage.insert(dir, takes);
        }
    }
    let mut gone = BTreeSet::new();
    for app in roots.apps(key)? {
        // Nothing was built yet: taking the lock needs the folder.
        if !app.generations.is_dir() {
            continue;
        }
        let _lock = swap::Lock::wait(&app.generations)?;
        for dir in leftovers(&app.generations) {
            usage.insert(dir.clone(), Usage::of(&dir)?);
            report.leftovers.push(dir.display().to_string());
            gone.insert(dir);
        }
        if !what.dry_run {
            tidy(&app.generations);
        }
        for mut one in choose(&app, what, now)? {
            let dir = app.generations.join(&one.id);
            one.bytes = usage.get(&dir).map_or(0, |u| Usage::total([u]));
            if one.reasons.is_empty()
                && !what.dry_run
                && let Err(e) = discard(&app, &one.id, |_| true)
            {
                one.reasons.push(format!("{e:#}"));
            }
            if one.reasons.is_empty() {
                gone.insert(dir);
                report.removed.push(one);
            } else {
                report.kept.push(one);
            }
        }
    }
    report.stored_bytes = Usage::total(usage.values());
    let stay = usage.iter().filter(|(dir, _)| !gone.contains(*dir));
    report.freed_bytes = report.stored_bytes - Usage::total(stay.map(|(_, usage)| usage));
    Ok(report)
}

/// Every generation of `app`, the last one built first, with the reasons to
/// keep it. The ones without any can go. The caller holds the lock.
fn choose(app: &Places, what: &Cleaning, now: u64) -> Result<Vec<Cleaned>> {
    let app_key = app.generations.file_name().unwrap_or_default();
    let holders = Holders::of(app);
    let mut infos: HashMap<String, Info> = infos(&app.generations)
        .into_iter()
        .map(|info| (info.id.clone(), info))
        .collect();
    let mut all: Vec<(String, Option<Info>)> = generation_dirs(&app.generations)?
        .iter()
        .map(|dir| dir.file_name().unwrap_or_default().to_string_lossy())
        .map(|id| (id.clone().into_owned(), infos.remove(id.as_ref())))
        .collect();
    // The ones that cannot be read go last.
    all.sort_by_key(|(_, info)| std::cmp::Reverse(info.as_ref().map(|i| i.built_ms)));
    let keep = what.keep.unwrap_or(DEFAULT_KEEP);
    let mut out = Vec::new();
    for (i, (id, info)) in all.into_iter().enumerate() {
        let mut reasons: Vec<String> = holders.all(&id).map(Holder::reason).collect();
        reasons.extend(holders.doubt());
        match &info {
            None => reasons.push(
                "Its description cannot be read: `vink generation rm` deletes it, given its whole id"
                    .into(),
            ),
            Some(_) if i < keep => reasons.push(if keep == 1 {
                "It is the last one built".into()
            } else {
                format!("It is one of the last {keep} built")
            }),
            Some(info) => {
                if let Some(days) = what.older_than_days
                    && now.saturating_sub(info.built_ms) < days.saturating_mul(MS_PER_DAY)
                {
                    reasons.push(format!("It was built less than {days} days ago"));
                }
            }
        }
        if in_use(&app.generations.join(&id)) {
            reasons.push(IN_USE.into());
        }
        out.push(Cleaned {
            app_key: app_key.to_string_lossy().into_owned(),
            id,
            built_ms: info.as_ref().map(|i| i.built_ms),
            profile: info.map(|i| i.profile),
            bytes: 0,
            reasons,
        });
    }
    Ok(out)
}

pub fn render_clean_text(report: &CleanReport) -> String {
    let say = |would: &'static str, did: &'static str| if report.dry_run { would } else { did };
    let table = |all: &[Cleaned], last: &str| {
        let row = |g: &Cleaned| {
            [
                g.id.clone(),
                g.profile.clone().unwrap_or_else(|| "-".into()),
                instances::format_timestamp_utc(g.built_ms.unwrap_or(0)),
                instances::format_bytes(g.bytes),
                g.reasons.join("; "),
            ]
        };
        let rows = all.iter().map(row).collect();
        state::table(["ID", "PROFILE", "BUILT", "SIZE", last], rows)
    };
    let mut out = String::new();
    if report.removed.is_empty() {
        out.push_str("No generation to delete.\n");
    } else {
        out.push_str(say("Would delete:\n", "Deleted:\n"));
        out.push_str(&table(&report.removed, ""));
    }
    if !report.kept.is_empty() {
        out.push_str(say("\nWould keep:\n", "\nKept:\n"));
        out.push_str(&table(&report.kept, "WHY"));
    }
    if !report.leftovers.is_empty() {
        out.push_str(&format!(
            "\n{} {} unfinished folders that interrupted commands left.\n",
            say("Would also delete", "Also deleted"),
            report.leftovers.len()
        ));
    }
    out.push_str(&format!(
        "\n{} {} of the {} that all generations {}. A file that several have counts once.\n",
        say("Would free", "Freed"),
        instances::format_bytes(report.freed_bytes),
        instances::format_bytes(report.stored_bytes),
        say("take", "took"),
    ));
    out
}

#[cfg(test)]
#[path = "storage_tests.rs"]
mod tests;
