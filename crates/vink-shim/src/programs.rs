//! Starts the instance's own version of a program, when the app starts one.
//!
//! Windows creates a process from the path it is given, and the files hooks
//! cannot change that. So the path is looked up in the store first, and what
//! is found there runs as if it were in the original folder (`early.rs`).

use std::path::{Path, PathBuf};

use crate::{early, files};

/// A program of the instance: the path the app asked for, and where it is.
#[derive(Debug, PartialEq, Eq)]
pub struct Own {
    pub original: String,
    pub stored: String,
}

/// The instance's version of what `CreateProcess` would start, if it has one.
pub fn find(app: Option<&str>, command: Option<&str>) -> Option<Own> {
    let own_folder = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let current = std::env::current_dir().ok();
    let folders: Vec<PathBuf> = match app {
        // Only a command is also looked for next to the app.
        Some(_) => current.into_iter().collect(),
        None => own_folder.into_iter().chain(current).collect(),
    };
    first_there(names(app, command), &folders, |path| {
        let stored = files::own_version(path)?;
        early::is_64_bit(Path::new(&stored)).then_some(stored)
    })
}

/// What the program may be called, in the order Windows tries.
fn names(app: Option<&str>, command: Option<&str>) -> Vec<String> {
    if let Some(app) = app {
        return vec![app.to_string()];
    }
    let command = command.unwrap_or_default().trim_start();
    let with_extension = |name: &str| {
        let last = name.rsplit(['\\', '/']).next().unwrap_or(name);
        if last.contains('.') {
            name.to_string()
        } else {
            format!("{name}.exe")
        }
    };
    if let Some(quoted) = command.strip_prefix('"') {
        let name = quoted.split('"').next().unwrap_or_default();
        return vec![with_extension(name)];
    }
    // `C:\My Game\game.exe -x` may be `C:\My`, `C:\My Game\game.exe`...
    command
        .match_indices([' ', '\t'])
        .map(|(at, _)| &command[..at])
        .chain([command])
        .filter(|name| !name.is_empty())
        .map(with_extension)
        .collect()
}

/// The first name that is a file, when the instance has its own version of it.
fn first_there(
    names: Vec<String>,
    folders: &[PathBuf],
    own: impl Fn(&str) -> Option<String>,
) -> Option<Own> {
    for name in names {
        // An absolute name stays as it is.
        for folder in folders {
            let Ok(path) = std::path::absolute(folder.join(&name)) else {
                continue;
            };
            let original = path.display().to_string();
            if let Some(stored) = own(&original) {
                return Some(Own { original, stored });
            }
            if path.is_file() {
                return None;
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_the_ones_windows_tries() {
        assert_eq!(
            names(Some(r"C:\g\a.exe"), Some("b.exe -x")),
            [r"C:\g\a.exe"]
        );
        assert_eq!(
            names(None, Some(r#""C:\My Game\game" -x"#)),
            [r"C:\My Game\game.exe"]
        );
        assert_eq!(
            names(None, Some(r"C:\My Game\game.exe -x")),
            [
                r"C:\My.exe",
                r"C:\My Game\game.exe",
                r"C:\My Game\game.exe -x"
            ]
        );
        assert_eq!(names(None, Some("tool")), ["tool.exe"]);
        assert!(names(None, None).is_empty());
    }

    #[test]
    fn the_first_one_there_decides() {
        let root = std::env::temp_dir().join(format!("vink_programs_{}", std::process::id()));
        let (app, other) = (root.join("app"), root.join("other"));
        for dir in [&app, &other] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(app.join("shared.exe"), "").unwrap();
        let folders = [app.clone(), other.clone()];
        let look = |names: &[&str]| {
            let names = names.iter().map(|n| n.to_string()).collect();
            let own = |path: &str| {
                let name = path.rsplit('\\').next().unwrap();
                (path.starts_with(app.to_str().unwrap()) && name == "own.exe"
                    || path.starts_with(other.to_str().unwrap()) && name == "shared.exe")
                    .then(|| format!("stored {name}"))
            };
            first_there(names, &folders, own).map(|o| (o.original, o.stored))
        };
        let own = app.join("own.exe").display().to_string();
        let found = Some((own.clone(), "stored own.exe".to_string()));
        assert_eq!(look(&["own.exe"]), found);
        assert_eq!(look(&[&own]), found);
        assert_eq!(look(&["none.exe", r"..\app\own.exe"]), found);
        // The original one next to the app comes before the other folder.
        assert_eq!(look(&["shared.exe", "own.exe"]), None);
        assert_eq!(look(&["none.exe"]), None);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
