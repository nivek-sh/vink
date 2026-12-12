//! Paths that mean the same on another computer.
//!
//! A recording and a profile are full of `C:\Users\somebody\...`. In a case
//! the known folders are written `<vink:user>`, `<vink:app_dir>` and so on.
//! That names the recipient's own folders there, and leaves out whose
//! computer it was. `<` cannot be in a path, so nothing else looks like it.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

use crate::generation::{self, ROOTS};
use crate::instances::Files;
use crate::state::inside;

const OPEN: &str = "<vink:";
/// Stands for `<vink:` itself, when a text already had it.
const LITERAL: &str = "literal";
/// The folder an instance calls `{instance_dir}`.
const INSTANCE_DIR: &str = "instance_dir";
/// Its name inside the instance's store.
const DATA: &str = crate::instances::INSTANCE_DATA_SUBDIR;

/// The known folders of this computer for one app, the deepest first.
pub struct Places(Vec<(&'static str, String)>);

impl Places {
    pub fn of(exe: &Path, instance_dir: Option<&Path>) -> Self {
        let mut all: Vec<(&'static str, String)> = instance_dir
            .map(|dir| (INSTANCE_DIR, dir.display().to_string()))
            .into_iter()
            .collect();
        all.extend(ROOTS.iter().filter_map(|root| {
            let folder = generation::expand_root(root, exe).ok()?;
            Some((*root, folder.display().to_string()))
        }));
        Self::new(all)
    }

    pub fn new(mut all: Vec<(&'static str, String)>) -> Self {
        // The app may be in `C:\`, which is in every other path too.
        all.retain(|(_, folder)| folder.len() > 3);
        all.sort_by_key(|(_, folder)| std::cmp::Reverse(folder.len()));
        Self(all)
    }

    /// Without the folder of the app, to say where the app itself was.
    pub fn without_app(mut self) -> Self {
        self.0.retain(|(name, _)| *name != ROOTS[0]);
        self
    }

    /// `text` with the known folders replaced by their names.
    pub fn hide(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(c) = rest.chars().next() {
            if let Some(after) = rest.strip_prefix(OPEN) {
                out.push_str(&format!("{OPEN}{LITERAL}>"));
                rest = after;
                continue;
            }
            let found = self
                .0
                .iter()
                .find_map(|(name, folder)| Some((name, after_folder(rest, folder)?)));
            if let Some((name, after)) = found {
                out.push_str(&format!("{OPEN}{name}>"));
                rest = after;
                continue;
            }
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
        out
    }

    /// The text that `hide` wrote as `text`, with the folders of this one.
    pub fn show(&self, text: &str) -> Result<String> {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(at) = rest.find(OPEN) {
            out.push_str(&rest[..at]);
            let after = &rest[at + OPEN.len()..];
            let end = after
                .find('>')
                .with_context(|| format!("{text:?} is cut short"))?;
            let name = &after[..end];
            if name == LITERAL {
                out.push_str(OPEN);
            } else {
                let place = self.0.iter().find(|(n, _)| *n == name);
                let (_, folder) = place
                    .with_context(|| format!("There is no {name} folder here for {text:?}"))?;
                out.push_str(folder);
            }
            rest = &after[end + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }

    pub fn hide_all(&self, value: &mut Value) {
        let _ = each_text(value, &mut |text| Ok(self.hide(text)));
    }

    pub fn show_all(&self, value: &mut Value) -> Result<()> {
        each_text(value, &mut |text| self.show(text))
    }
}

/// What follows `folder` at the start of `text`, or `None` when it does not
/// start with it. `/` is as good as `\`.
fn after_folder<'a>(text: &'a str, folder: &str) -> Option<&'a str> {
    let same = |a: char, b: char| {
        let slash = |c| if c == '/' { '\\' } else { c };
        slash(a) == slash(b) || a.to_lowercase().eq(b.to_lowercase())
    };
    let mut rest = text.chars();
    for wanted in folder.chars() {
        if !same(rest.next()?, wanted) {
            return None;
        }
    }
    let rest = rest.as_str();
    // `C:\Users\ann` is not in `C:\Users\anna`.
    let goes_on = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
    (!rest.starts_with(goes_on)).then_some(rest)
}

fn each_text(value: &mut Value, change: &mut dyn FnMut(&str) -> Result<String>) -> Result<()> {
    match value {
        Value::String(text) => *text = change(text)?,
        Value::Array(items) => {
            for item in items {
                each_text(item, change)?;
            }
        }
        Value::Object(fields) => {
            for (_, field) in fields.iter_mut() {
                each_text(field, change)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// How a case names a file of a saved state. `part` is relative to the
/// instance's store: `C\Users\me\Saves\1.sav`, `data\1.sav`.
pub fn portable_part(part: &str, exe: &Path) -> Result<String> {
    let path = Path::new(part);
    if let Some(rest) = inside(path, Path::new(DATA)) {
        return Ok(Path::new(INSTANCE_DIR).join(rest).display().to_string());
    }
    let (drive, rest) = part
        .split_once('\\')
        .filter(|(drive, _)| drive.len() == 1)
        .with_context(|| format!("{part:?} is not a file of an instance"))?;
    let path = PathBuf::from(format!("{drive}:\\")).join(rest);
    Ok(generation::portable(&path, exe)?.display().to_string())
}

/// The file of an instance that a case names `name`, relative to its store.
pub fn local_part(name: &str, exe: &Path, files: Option<&Files>) -> Result<PathBuf> {
    if let Some(rest) = inside(Path::new(name), Path::new(INSTANCE_DIR)) {
        ensure!(
            rest.components()
                .all(|c| matches!(c, std::path::Component::Normal(_))),
            "{name:?} is not a file of an instance"
        );
        return Ok(Path::new(DATA).join(rest));
    }
    let path = generation::located(name, exe)?;
    let Some(files) = files else {
        bail!("The profile has no [instances] folders to put {name} in");
    };
    let stored = files
        .stored(&path)
        .with_context(|| format!("{name} is not inside the profile's [instances] folders"))?;
    Ok(stored.strip_prefix(&files.store)?.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn places(user: &str, app: &str) -> Places {
        Places::new(vec![
            ("user", user.into()),
            ("documents", format!("{user}\\Documents")),
            ("app_dir", app.into()),
        ])
    }

    #[test]
    fn folders_are_named_and_come_back_as_those_of_the_reader() {
        let here = places(r"C:\Users\ann", r"D:\Games\Space");
        let there = places(r"E:\Home\bob", r"C:\Space");
        for (text, hidden, shown) in [
            (
                r"open c:\users\ANN\documents\a.txt",
                r"open <vink:documents>\a.txt",
                r"open E:\Home\bob\Documents\a.txt",
            ),
            (
                "D:/Games/Space/mods",
                "<vink:app_dir>/mods",
                r"C:\Space/mods",
            ),
            (r"C:\Users\ann", "<vink:user>", r"E:\Home\bob"),
            (r"C:\Users\anna\x", r"C:\Users\anna\x", r"C:\Users\anna\x"),
            (
                "a <vink:user> b",
                "a <vink:literal>user> b",
                "a <vink:user> b",
            ),
            ("añ ✓", "añ ✓", "añ ✓"),
        ] {
            assert_eq!(here.hide(text), hidden);
            assert_eq!(there.show(hidden).unwrap(), shown);
        }
        assert!(there.show("<vink:moon>").is_err());
        assert!(there.show("<vink:user").is_err());
    }

    #[test]
    fn every_text_of_a_value_is_changed_but_not_its_keys() {
        let here = places(r"C:\Users\ann", r"D:\Games\Space");
        let mut value = serde_json::json!({ r"C:\Users\ann": [{ "a": r"C:\Users\ann\b" }, 3] });
        here.hide_all(&mut value);
        assert_eq!(
            value,
            serde_json::json!({ r"C:\Users\ann": [{ "a": r"<vink:user>\b" }, 3] })
        );
    }

    #[test]
    fn files_of_a_state_have_the_same_name_everywhere() {
        let exe = Path::new(r"D:\Games\Space\space.exe");
        let name = portable_part(r"D\Games\Space\saves\1.sav", exe).unwrap();
        assert_eq!(name, r"app_dir\saves\1.sav");
        assert_eq!(
            portable_part(r"data\1.sav", exe).unwrap(),
            r"instance_dir\1.sav"
        );
        assert!(portable_part("loose.sav", exe).is_err());

        let there = Path::new(r"C:\Space\space.exe");
        let store = Path::new(r"C:\store");
        let files = Files::in_store(store, there, &["{app_dir}".into()]).unwrap();
        assert_eq!(
            local_part(&name, there, files.as_ref()).unwrap(),
            Path::new(r"C\Space\saves\1.sav")
        );
        assert_eq!(
            local_part(r"instance_dir\1.sav", there, None).unwrap(),
            Path::new(r"data\1.sav")
        );
        assert!(local_part(&name, there, None).is_err());
        assert!(local_part(r"C\Windows\a.dll", there, files.as_ref()).is_err());
        assert!(local_part(r"instance_dir\..\..\a", there, files.as_ref()).is_err());
    }
}
