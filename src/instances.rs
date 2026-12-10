//! The folders an instance has its own version of.
//!
//! `vink_shim.dll` keeps them apart inside the app (`files.rs` in
//! `crates/vink-shim` explains how). This side decides where an instance
//! keeps its files, and which folders are separated.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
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
fn plain(path: &Path) -> Result<PathBuf> {
    let full = std::path::absolute(path)
        .with_context(|| format!("{} is not a valid path", path.display()))?;
    let text = full.to_string_lossy();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    Ok(PathBuf::from(text.trim_end_matches('\\')))
}

/// What an app's instances are kept under: its name, to recognize it, and
/// its path, because two apps can share a name.
fn app_key(exe: &Path) -> Result<String> {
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

fn known_folder(variable: &str) -> Result<PathBuf> {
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
    // SAFETY: the returned text is copied before it is freed.
    unsafe {
        let path = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None)
            .with_context(|| format!("Windows has no folder for {{{variable}}}"))?;
        let text = path.to_string();
        CoTaskMemFree(Some(path.as_ptr().cast()));
        Ok(PathBuf::from(text?))
    }
}

/// A folder from the settings, with its `{variable}` resolved.
fn expand(folder: &str, exe: &Path) -> Result<PathBuf> {
    let path = match folder.strip_prefix('{').and_then(|f| f.split_once('}')) {
        Some((variable, rest)) => {
            let base = match variable {
                "app_dir" => plain(exe)?
                    .parent()
                    .context("The app has no folder")?
                    .to_path_buf(),
                _ => known_folder(variable)?,
            };
            base.join(rest.trim_start_matches(['/', '\\']))
        }
        None => PathBuf::from(folder),
    };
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
        if instance.folders.is_empty() {
            return Ok(None);
        }
        let store = known_folder("localappdata")?
            .join(r"vink\instances")
            .join(app_key(exe)?)
            .join(&instance.name);
        let folders = instance
            .folders
            .iter()
            .map(|f| expand(f, exe))
            .collect::<Result<_>>()?;
        Ok(Some(Self { store, folders }))
    }

    /// Creates the separated folders in the store, and returns the
    /// environment that tells the shim about them.
    pub fn prepare(&self) -> Result<[(&'static str, String); 2]> {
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

    /// Deletes the instance's files: it starts from the originals again.
    pub fn forget(&self) -> Result<()> {
        match std::fs::remove_dir_all(&self.store) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e).with_context(|| {
                format!(
                    "Could not delete {}. Is the instance still running?",
                    self.store.display()
                )
            }),
            _ => Ok(()),
        }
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
}
