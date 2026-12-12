//! Replaces parts of an instance's store all at once, or not at all (A2).
//!
//! The new version is prepared aside, inside the store, so changing from one
//! to the other only takes renames on one disk. A journal names the parts
//! before the first rename and goes away after the last one. While it is
//! there, whatever interrupted the change, the previous version is complete
//! between its place and `old`, and `recover` puts it back.
//!
//! ```text
//! <store>\.vink-swap\new\C\Saves    the version being put in
//! <store>\.vink-swap\old\C\Saves    the version that was there
//! <store>\.vink-swap\journal.json   the parts, while they are changing
//! ```
//!
//! The app never sees that folder: `vink_shim.dll` only looks under the
//! store's drive folders, whose names have one letter.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::instances::{self, is_reparse_point};

/// Where a change is prepared, at the root of a store.
const SWAP: &str = ".vink-swap";
const NEW: &str = "new";
const OLD: &str = "old";
const JOURNAL: &str = "journal.json";
/// Held open by the process that is changing a folder.
const LOCK: &str = ".vink-lock";
/// How long to wait for another vink to finish with the same folder.
const LOCK_WAIT: Duration = Duration::from_secs(10);
/// How long to insist on a rename: an antivirus opens new files for a moment.
const RENAME_WAIT: Duration = Duration::from_secs(1);
const RETRY: Duration = Duration::from_millis(25);

const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_SHARING_VIOLATION: i32 = 32;
const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;

/// Keeps other vink processes away from a folder while it lives. Windows
/// releases it when the process ends, however it ends.
pub struct Lock(#[allow(dead_code)] File);

impl Lock {
    /// Waits for `dir`'s lock, up to `LOCK_WAIT`.
    pub fn wait(dir: &Path) -> Result<Self> {
        let deadline = Instant::now() + LOCK_WAIT;
        loop {
            if let Some(lock) = Self::now(dir)? {
                return Ok(lock);
            }
            ensure!(
                Instant::now() < deadline,
                "Another vink is changing {}. Try again when it finishes",
                dir.display()
            );
            std::thread::sleep(RETRY);
        }
    }

    /// `dir`'s lock, or `None` while another process has it.
    pub fn now(dir: &Path) -> Result<Option<Self>> {
        let path = dir.join(LOCK);
        match OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
            .open(&path)
        {
            Ok(file) => Ok(Some(Self(file))),
            // The second one is a lock file that is going away.
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(ERROR_SHARING_VIOLATION | ERROR_ACCESS_DENIED)
                ) && path.exists() =>
            {
                Ok(None)
            }
            Err(e) => Err(e).with_context(|| format!("Could not create {}", path.display())),
        }
    }
}

/// What a change does to one part, written before anything moves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Change {
    /// Relative to the store.
    part: String,
    /// The store had its own version.
    had_old: bool,
    /// The new version has something in its place.
    has_new: bool,
}

/// `text` as a part of a store: below a drive folder (`C\Saves`), `data`, or
/// the record of its generation.
pub fn part(text: &str) -> Result<PathBuf> {
    let path = PathBuf::from(text);
    let first = path.components().next();
    let known = matches!(
        first,
        Some(Component::Normal(n)) if n.len() == 1 || n.eq_ignore_ascii_case(instances::INSTANCE_DATA_SUBDIR)
            || text == crate::generation::RECORD_FILE
    );
    ensure!(
        known && path.components().all(|c| matches!(c, Component::Normal(_))),
        "{text:?} is not a part of an instance"
    );
    Ok(path)
}

/// Whether there is something at `path`, without following a link.
fn exists(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(false),
        Err(e) => Err(e).with_context(|| format!("Could not read {}", path.display())),
    }
}

/// `root\part`, unless a link on the way leads out of `root`.
pub fn below(root: &Path, part: &Path) -> Result<PathBuf> {
    let full = root.join(part);
    for folder in full.ancestors().skip(1).take_while(|f| *f != root) {
        if std::fs::symlink_metadata(folder).is_ok_and(|m| is_reparse_point(&m)) {
            bail!(
                "{} is a link: not changing what it leads to",
                folder.display()
            );
        }
    }
    Ok(full)
}

fn create_parent(path: &Path) -> Result<()> {
    let parent = path.parent().context("It has no parent folder")?;
    std::fs::create_dir_all(parent)
        .with_context(|| format!("Could not create {}", parent.display()))
}

/// Moves `from` to `to`, where there must be nothing.
pub fn rename(from: &Path, to: &Path) -> Result<()> {
    ensure!(!exists(to)?, "{} is in the way", to.display());
    create_parent(to)?;
    let deadline = Instant::now() + RENAME_WAIT;
    loop {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(ERROR_SHARING_VIOLATION | ERROR_ACCESS_DENIED)
                ) && Instant::now() < deadline =>
            {
                std::thread::sleep(RETRY);
            }
            Err(e) => {
                return Err(e).with_context(|| {
                    format!(
                        "Could not move {} to {}. Is a file in it open?",
                        from.display(),
                        to.display()
                    )
                });
            }
        }
    }
}

/// Writes `text` to `path` so that the file is either there whole or not.
pub fn write_whole(path: &Path, text: &str) -> Result<()> {
    // With the whole name: somebody may have a `report.tmp` next to theirs.
    let mut aside = path.as_os_str().to_owned();
    aside.push(".tmp");
    let aside = Path::new(&aside);
    let written = File::create(aside).and_then(|mut file| {
        file.write_all(text.as_bytes())?;
        file.sync_all()
    });
    written
        .and_then(|()| std::fs::rename(aside, path))
        .with_context(|| format!("Could not write {}", path.display()))
}

/// Whether a change of `store` was interrupted, so its files are in two
/// places until `recover` runs.
pub fn interrupted(store: &Path) -> bool {
    store.join(SWAP).join(JOURNAL).exists()
}

/// Where the version of `part` that a change of `store` takes away is until
/// the change is done.
pub fn version_before(store: &Path, part: &str) -> PathBuf {
    store.join(SWAP).join(OLD).join(part)
}

/// Undoes a change of `store` that was interrupted. True when there was one.
pub fn recover(store: &Path) -> Result<bool> {
    if !exists(&store.join(SWAP))? {
        return Ok(false);
    }
    let _lock = Lock::wait(store)?;
    recover_locked(store)
}

fn recover_locked(store: &Path) -> Result<bool> {
    let swap = store.join(SWAP);
    let undone = undo(store).with_context(|| {
        format!(
            "A change to this instance was interrupted and could not be undone yet. Nothing was lost: what is missing is in {}. Close what has those files open and try again",
            swap.display()
        )
    })?;
    // Without a journal nothing of the instance is in there.
    instances::remove_store(&swap)?;
    Ok(undone)
}

/// Puts back what the journal says was there, if there is a journal. It can
/// be interrupted and run again.
fn undo(store: &Path) -> Result<bool> {
    let swap = store.join(SWAP);
    ensure!(
        !std::fs::symlink_metadata(&swap).is_ok_and(|m| is_reparse_point(&m)),
        "{} is a link",
        swap.display()
    );
    let journal = swap.join(JOURNAL);
    let text = match std::fs::read_to_string(&journal) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e).with_context(|| format!("Could not read {}", journal.display())),
    };
    let changes: Vec<Change> =
        serde_json::from_str(&text).with_context(|| format!("{} is damaged", journal.display()))?;
    for change in changes.iter().rev() {
        let rel = part(&change.part)?;
        let at = below(store, &rel)?;
        let (old, new) = (swap.join(OLD).join(&rel), swap.join(NEW).join(&rel));
        let old_is_out = exists(&old)?;
        if change.had_old && !old_is_out {
            // It never moved, or an earlier try put it back.
            continue;
        }
        if exists(&at)? {
            if change.has_new && !exists(&new)? {
                rename(&at, &new)?;
            } else if old_is_out {
                // Not ours: a launch creates the empty folder. Anything
                // else is somebody's file, and this fails instead.
                std::fs::remove_dir(&at)
                    .with_context(|| format!("{} is in the way", at.display()))?;
            }
        }
        if old_is_out {
            rename(&old, &at)?;
        }
    }
    std::fs::remove_file(&journal)
        .with_context(|| format!("Could not delete {}", journal.display()))?;
    Ok(true)
}

/// Replaces `parts` of `store` with what `prepare` puts in the folder it is
/// given, at the same relative paths. A part it leaves out ends up without a
/// version of its own. When anything fails, the store stays as it was.
pub fn replace<T>(
    store: &Path,
    parts: &[PathBuf],
    prepare: impl FnOnce(&Path) -> Result<T>,
) -> Result<T> {
    replace_with(store, parts, prepare, &mut || Ok(()))
}

/// `replace`, calling `before_each` before every change on disk, so that
/// tests can stop it there.
fn replace_with<T>(
    store: &Path,
    parts: &[PathBuf],
    prepare: impl FnOnce(&Path) -> Result<T>,
    before_each: &mut dyn FnMut() -> Result<()>,
) -> Result<T> {
    std::fs::create_dir_all(store)
        .with_context(|| format!("Could not create {}", store.display()))?;
    let _lock = Lock::wait(store)?;
    recover_locked(store)?;
    let swap = store.join(SWAP);
    let new = swap.join(NEW);
    let prepared = std::fs::create_dir_all(&new)
        .with_context(|| format!("Could not create {}", new.display()))
        .and_then(|()| prepare(&new))
        .and_then(|done| Ok((done, plan(store, &new, parts)?)));
    let (done, changes) = match prepared {
        Ok(ready) => ready,
        Err(e) => {
            let _ = instances::remove_store(&swap);
            return Err(e);
        }
    };
    if let Err(e) = swap_in(store, &changes, before_each) {
        return Err(match recover_locked(store) {
            Ok(_) => e.context("Nothing was changed"),
            Err(undo) => e.context(format!("{undo:#}")),
        });
    }
    // The change is done. What is left in here is the previous version, and
    // the next change removes it if this cannot.
    let _ = instances::remove_store(&swap);
    Ok(done)
}

fn plan(store: &Path, new: &Path, parts: &[PathBuf]) -> Result<Vec<Change>> {
    // Sorted, what is inside a part comes right after it.
    let mut sorted: Vec<&PathBuf> = parts.iter().collect();
    sorted.sort();
    for pair in sorted.windows(2) {
        ensure!(
            !pair[1].starts_with(pair[0]),
            "{} and {} overlap",
            pair[0].display(),
            pair[1].display()
        );
    }
    parts
        .iter()
        .map(|rel| {
            let text = rel.display().to_string();
            part(&text)?;
            Ok(Change {
                had_old: exists(&below(store, rel)?)?,
                has_new: exists(&new.join(rel))?,
                part: text,
            })
        })
        .collect()
}

fn swap_in(
    store: &Path,
    changes: &[Change],
    before_each: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let swap = store.join(SWAP);
    let journal = swap.join(JOURNAL);
    before_each()?;
    write_whole(&journal, &serde_json::to_string_pretty(changes)?)?;
    for change in changes {
        let rel = part(&change.part)?;
        let at = below(store, &rel)?;
        if change.had_old {
            before_each()?;
            rename(&at, &swap.join(OLD).join(&rel))?;
        }
        if change.has_new {
            before_each()?;
            rename(&swap.join(NEW).join(&rel), &at)?;
        }
    }
    before_each()?;
    std::fs::remove_file(&journal)
        .with_context(|| format!("Could not delete {}", journal.display()))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use super::*;

    struct Temp(PathBuf);

    impl Temp {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "vink-swap-{tag}-{}-{}",
                std::process::id(),
                instances::now_ms()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = instances::remove_store(&self.0);
        }
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// Every file under `root` with its text.
    fn files(root: &Path) -> BTreeMap<String, String> {
        fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(root, &path, out);
                } else {
                    let name = path.strip_prefix(root).unwrap().display().to_string();
                    out.insert(name, std::fs::read_to_string(&path).unwrap());
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(root, root, &mut out);
        out
    }

    /// A part with both versions, one only the new version has, one only the
    /// old one has, one neither has, and a file that is a part by itself.
    fn parts() -> Vec<PathBuf> {
        [
            r"C\Saves",
            r"C\Added",
            r"D\Gone",
            r"C\Never",
            r"data\set.ini",
        ]
        .map(PathBuf::from)
        .to_vec()
    }

    fn old_store(store: &Path) {
        write(&store.join(r"C\Saves\a.sav"), "old a");
        write(&store.join(r"C\Saves\deep\b.sav"), "old b");
        write(&store.join(r"D\Gone\c.sav"), "old c");
        write(&store.join(r"data\set.ini"), "old set");
        write(&store.join(r"C\Game\mod.dll"), "deployed");
    }

    fn put_new(new: &Path) -> Result<()> {
        write(&new.join(r"C\Saves\a.sav"), "new a");
        write(&new.join(r"C\Added\d.sav"), "new d");
        write(&new.join(r"data\set.ini"), "new set");
        Ok(())
    }

    fn new_files() -> BTreeMap<String, String> {
        [
            (r"C\Saves\a.sav", "new a"),
            (r"C\Added\d.sav", "new d"),
            (r"data\set.ini", "new set"),
            (r"C\Game\mod.dll", "deployed"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .into()
    }

    #[test]
    fn a_change_that_fails_at_any_step_leaves_the_old_version() {
        let temp = Temp::new("fails");
        let mut steps = 0;
        loop {
            let store = temp.0.join(format!("s{steps}"));
            old_store(&store);
            let before = files(&store);
            let mut left = steps;
            let result = replace_with(&store, &parts(), put_new, &mut || {
                ensure!(left > 0, "the disk said no");
                left -= 1;
                Ok(())
            });
            if result.is_ok() {
                assert_eq!(files(&store), new_files());
                break;
            }
            let error = format!("{:#}", result.unwrap_err());
            assert!(error.contains("Nothing was changed"), "{error}");
            assert_eq!(files(&store), before, "step {steps}");
            assert!(!interrupted(&store));
            steps += 1;
        }
        // The journal, three parts out, three in, and the journal again.
        assert_eq!(steps, 8);
    }

    #[test]
    fn a_change_cut_at_any_step_is_undone_later() {
        let temp = Temp::new("cut");
        for steps in 1..8 {
            let store = temp.0.join(format!("s{steps}"));
            old_store(&store);
            let before = files(&store);
            let mut left = steps;
            // A panic leaves the disk as a process that was killed would.
            let cut = catch_unwind(AssertUnwindSafe(|| {
                replace_with(&store, &parts(), put_new, &mut || {
                    if left == 0 {
                        std::panic::resume_unwind(Box::new("killed"));
                    }
                    left -= 1;
                    Ok(())
                })
            }));
            assert!(cut.is_err());
            assert!(interrupted(&store), "step {steps}");
            assert!(recover(&store).unwrap());
            assert_eq!(files(&store), before, "step {steps}");
            assert!(!interrupted(&store));
            assert!(!recover(&store).unwrap());
        }
    }

    #[test]
    fn a_file_in_use_stops_the_change_and_a_later_try_works() {
        let temp = Temp::new("open");
        let store = temp.0.join("store");
        old_store(&store);
        let before = files(&store);
        // `D\Gone` is the third part, so the first two already moved.
        let open = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(store.join(r"D\Gone\c.sav"))
            .unwrap();
        let error = replace(&store, &parts(), put_new).unwrap_err();
        assert!(
            format!("{error:#}").contains("Nothing was changed"),
            "{error:#}"
        );
        assert_eq!(files(&store), before);
        drop(open);
        replace(&store, &parts(), put_new).unwrap();
        assert_eq!(files(&store), new_files());
    }

    #[test]
    fn what_cannot_be_prepared_changes_nothing() {
        let temp = Temp::new("prepare");
        let store = temp.0.join("store");
        old_store(&store);
        let before = files(&store);
        let error = replace(&store, &parts(), |new| -> Result<()> {
            put_new(new)?;
            bail!("There is not enough space on the disk")
        })
        .unwrap_err();
        assert!(error.to_string().contains("not enough space"));
        assert_eq!(files(&store), before);
        assert!(!store.join(SWAP).exists());
    }

    #[test]
    fn an_interrupted_change_never_deletes_a_file_it_does_not_know() {
        let temp = Temp::new("unknown");
        let store = temp.0.join("store");
        old_store(&store);
        let before = files(&store);
        let mut left = 2;
        let _ = catch_unwind(AssertUnwindSafe(|| {
            replace_with(&store, &parts(), put_new, &mut || {
                if left == 0 {
                    std::panic::resume_unwind(Box::new("killed"));
                }
                left -= 1;
                Ok(())
            })
        }));
        // `C\Saves` is out and the new one is not in yet. A launch creates
        // the folder, and an app writes to it.
        write(&store.join(r"C\Saves\mine.sav"), "played");
        let error = format!("{:#}", recover(&store).unwrap_err());
        assert!(error.contains("Nothing was lost"), "{error}");
        assert!(store.join(r"C\Saves\mine.sav").exists());
        assert!(interrupted(&store));
        std::fs::remove_file(store.join(r"C\Saves\mine.sav")).unwrap();
        assert!(recover(&store).unwrap());
        assert_eq!(files(&store), before);
    }

    #[test]
    fn parts_stay_in_the_store_and_apart() {
        for bad in [
            "",
            r"..\x",
            r"C:\x",
            r"\x",
            r"C\..\..\x",
            SWAP,
            ".vink-instance.json",
        ] {
            assert!(part(bad).is_err(), "{bad:?}");
        }
        assert!(part(r"C\Saves").is_ok());
        assert!(part(r"data\cache").is_ok());

        let temp = Temp::new("apart");
        let store = temp.0.join("store");
        old_store(&store);
        let nested = [PathBuf::from(r"C\Saves"), PathBuf::from(r"C\Saves\deep")];
        assert!(replace(&store, &nested, |_| Ok(())).is_err());

        // A junction needs no special rights, unlike a symbolic link.
        let outside = temp.0.join("outside");
        write(&outside.join(r"Saves\theirs.txt"), "not yours");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(store.join("E"))
            .arg(&outside)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let error = replace(&store, &[PathBuf::from(r"E\Saves")], |_| Ok(())).unwrap_err();
        assert!(format!("{error:#}").contains("is a link"), "{error:#}");
        assert!(outside.join(r"Saves\theirs.txt").exists());
    }

    #[test]
    fn one_process_at_a_time_changes_a_folder() {
        let temp = Temp::new("lock");
        let held = Lock::now(&temp.0).unwrap().unwrap();
        assert!(Lock::now(&temp.0).unwrap().is_none());
        drop(held);
        assert!(Lock::now(&temp.0).unwrap().is_some());
        assert!(!temp.0.join(LOCK).exists());
    }
}
