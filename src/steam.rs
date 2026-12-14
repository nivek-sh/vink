//! Lets Steam games in the Child Session use the Steam client that runs on
//! the user's desktop.
//!
//! A Steam game talks to the client through a few named objects, and Windows
//! keeps those names per session: the game looks for them in its own session
//! and concludes that Steam is not running. Steam runs once per user, so
//! starting it in the Child Session would mean closing it on the desktop.
//!
//! Instead, the agent creates object-manager symbolic links with the same
//! names in the Child Session, pointing at the desktop session's objects. It
//! takes no administrator rights, no injection and no change to the game,
//! which uses the user's own client, account and licenses. The links resolve
//! by name, so they keep working when Steam restarts.
//!
//! The links live as long as the agent keeps their handles.

use std::ffi::c_void;
use std::path::{Component, Path};
use std::sync::Mutex;

use anyhow::{Context, Result, bail};

/// The objects `steam_api64.dll`, `steamclient64.dll` and the Steam DRM
/// wrapper open. Overlay, controller and web view objects are left alone.
const OBJECTS: [&str; 5] = [
    "STEAM_DIPC_CONSUME",
    "STEAM_DRM_IPC",
    "Steam3Master_SharedMemConnect",
    "Steam3Master_SharedMemFile",
    "Steam3Master_SharedMemLock",
];

#[repr(C)]
pub(crate) struct UnicodeString {
    pub(crate) length: u16,
    pub(crate) maximum_length: u16,
    pub(crate) buffer: *mut u16,
}

#[repr(C)]
pub(crate) struct ObjectAttributes {
    pub(crate) length: u32,
    pub(crate) root_directory: *mut c_void,
    pub(crate) object_name: *const UnicodeString,
    pub(crate) attributes: u32,
    pub(crate) security_descriptor: *const c_void,
    pub(crate) security_quality_of_service: *const c_void,
}

pub(crate) const OBJ_CASE_INSENSITIVE: u32 = 0x40;
const SYMBOLIC_LINK_QUERY: u32 = 0x1;
const SYMBOLIC_LINK_ALL_ACCESS: u32 = 0xF_0001;
const STATUS_OBJECT_NAME_COLLISION: i32 = 0xC000_0035_u32 as i32;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtCreateSymbolicLinkObject(
        handle: *mut *mut c_void,
        access: u32,
        attributes: *const ObjectAttributes,
        target: *const UnicodeString,
    ) -> i32;
    fn NtOpenSymbolicLinkObject(
        handle: *mut *mut c_void,
        access: u32,
        attributes: *const ObjectAttributes,
    ) -> i32;
    fn NtQuerySymbolicLinkObject(
        handle: *mut c_void,
        target: *mut UnicodeString,
        returned: *mut u32,
    ) -> i32;
    fn NtClose(handle: *mut c_void) -> i32;
}

/// Text as a `UNICODE_STRING` that borrows `buf`.
pub(crate) fn unicode(buf: &mut [u16]) -> UnicodeString {
    let bytes = std::mem::size_of_val(buf) as u16;
    UnicodeString {
        length: bytes,
        maximum_length: bytes,
        buffer: buf.as_mut_ptr(),
    }
}

/// A symbolic link in the object manager, gone when dropped.
struct Link(*mut c_void);

// SAFETY: kernel handles may be used from any thread.
unsafe impl Send for Link {}

impl Drop for Link {
    fn drop(&mut self) {
        unsafe { NtClose(self.0) };
    }
}

impl Link {
    /// Links `name` to `target`, both full object-manager paths. `None` when
    /// the same link already exists (another vink agent made it).
    fn create(name: &str, target: &str) -> Result<Option<Link>> {
        let mut name_buf: Vec<u16> = name.encode_utf16().collect();
        let mut target_buf: Vec<u16> = target.encode_utf16().collect();
        let name_str = unicode(&mut name_buf);
        let target_str = unicode(&mut target_buf);
        // Games may run with fewer rights than an elevated agent.
        let security = crate::rights::shared_object_security()?;
        let attributes = ObjectAttributes {
            length: std::mem::size_of::<ObjectAttributes>() as u32,
            root_directory: std::ptr::null_mut(),
            object_name: &name_str,
            attributes: OBJ_CASE_INSENSITIVE,
            security_descriptor: security.raw().0,
            security_quality_of_service: std::ptr::null(),
        };
        let mut handle = std::ptr::null_mut();
        // SAFETY: the strings and attributes outlive the calls.
        let status = unsafe {
            NtCreateSymbolicLinkObject(
                &mut handle,
                SYMBOLIC_LINK_ALL_ACCESS,
                &attributes,
                &target_str,
            )
        };
        if status >= 0 {
            return Ok(Some(Link(handle)));
        }
        if status == STATUS_OBJECT_NAME_COLLISION && unsafe { link_target(&attributes) } == target {
            return Ok(None);
        }
        bail!("NtCreateSymbolicLinkObject({name}) failed with 0x{status:08X}");
    }
}

/// Where an existing link points; empty when it is not a link.
///
/// # Safety
///
/// `attributes` must point to a valid name.
unsafe fn link_target(attributes: &ObjectAttributes) -> String {
    let mut handle = std::ptr::null_mut();
    if unsafe { NtOpenSymbolicLinkObject(&mut handle, SYMBOLIC_LINK_QUERY, attributes) } < 0 {
        return String::new();
    }
    let link = Link(handle);
    let mut buf = [0u16; 512];
    let mut target = unicode(&mut buf);
    target.length = 0;
    let status = unsafe { NtQuerySymbolicLinkObject(link.0, &mut target, std::ptr::null_mut()) };
    if status < 0 {
        return String::new();
    }
    let len = usize::from(target.length) / 2;
    String::from_utf16_lossy(&buf[..len])
}

/// The directory that holds a session's `Local\` objects.
pub(crate) fn named_objects(session: u32) -> String {
    match session {
        0 => r"\BaseNamedObjects".into(),
        n => format!(r"\Sessions\{n}\BaseNamedObjects"),
    }
}

/// The links this agent made, and the session they point to.
static BRIDGE: Mutex<Option<(u32, Vec<Link>)>> = Mutex::new(None);

/// What a game needs to reach the desktop's Steam.
#[derive(Debug, Default, PartialEq)]
pub struct Bridge {
    /// Tell the game its app id, so it does not ask Steam to start it again:
    /// Steam would open it on the desktop, outside the Child Session.
    pub env: Vec<(&'static str, String)>,
    pub warnings: Vec<String>,
}

/// Connects this session to the running Steam client and prepares the launch
/// of `exe`. Fails when Steam is not running.
pub fn connect(exe: &Path) -> Result<Bridge> {
    let Some(steam) = steam_session() else {
        bail!(
            "Steam is not running. Open Steam on your desktop, sign in, and launch again (the launch asked for the Steam bridge)."
        );
    };
    let here = crate::setup::current_session_id();
    if steam != here {
        link_session(here, steam)?;
    }
    let mut bridge = Bridge::default();
    match app_id(exe) {
        Some(id) => {
            bridge.env = vec![("SteamAppId", id.to_string()), ("SteamGameId", id.to_string())];
        }
        None => bridge.warnings.push(format!(
            "No Steam app id found for {}: if the game asks Steam to start it again, it opens on your desktop instead of in the Child Session. To prevent it, create a steam_appid.txt with the app id next to the executable.",
            exe.display()
        )),
    }
    Ok(bridge)
}

fn link_session(here: u32, steam: u32) -> Result<()> {
    let mut made = BRIDGE.lock().unwrap_or_else(|e| e.into_inner());
    if made.as_ref().is_some_and(|(session, _)| *session == steam) {
        return Ok(());
    }
    // Steam moved to another session: the old links would be in the way.
    *made = None;
    let (from, to) = (named_objects(here), named_objects(steam));
    let mut links = Vec::new();
    for name in OBJECTS {
        let link = Link::create(&format!(r"{from}\{name}"), &format!(r"{to}\{name}"))
            .with_context(|| {
                format!(
                    "Could not connect this session to Steam in session {steam}. If Steam ran in the Child Session before, restart the session with `vink shutdown` and `vink up`"
                )
            })?;
        links.extend(link);
    }
    *made = Some((steam, links));
    Ok(())
}

/// Session of the running Steam client, from the process id Steam records
/// for its games.
fn steam_session() -> Option<u32> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;
    let mut pid = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Valve\Steam\ActiveProcess"),
            w!("pid"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut pid as *mut u32).cast()),
            Some(&mut size),
        )
    };
    // Steam leaves its last pid behind when it crashes; it may be reused.
    if status.is_err()
        || pid == 0
        || !crate::process::process_name_for_pid(pid).eq_ignore_ascii_case("steam.exe")
    {
        return None;
    }
    crate::process::process_session_id(pid)
}

/// The app id of the game `exe` belongs to: from `steam_appid.txt` next to
/// it, or from the manifest of the Steam library it is installed in.
fn app_id(exe: &Path) -> Option<u32> {
    let file = exe.parent()?.join("steam_appid.txt");
    if let Some(id) = std::fs::read_to_string(file)
        .ok()
        .and_then(|text| text.trim().parse().ok())
    {
        return Some(id);
    }
    // <library>\steamapps\common\<installdir>\...\game.exe
    let common = exe.ancestors().find(|p| {
        p.file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("common"))
            && p.parent()
                .and_then(Path::file_name)
                .is_some_and(|n| n.eq_ignore_ascii_case("steamapps"))
    })?;
    let Component::Normal(install_dir) = exe.strip_prefix(common).ok()?.components().next()? else {
        return None;
    };
    std::fs::read_dir(common.parent()?)
        .ok()?
        .flatten()
        .filter(|f| {
            let name = f.file_name().to_string_lossy().to_ascii_lowercase();
            name.starts_with("appmanifest_") && name.ends_with(".acf")
        })
        .filter_map(|f| std::fs::read_to_string(f.path()).ok())
        .find(|text| {
            acf_value(text, "installdir").is_some_and(|d| install_dir.eq_ignore_ascii_case(d))
        })
        .and_then(|text| acf_value(&text, "appid")?.parse().ok())
}

/// First value of `key` in a Steam manifest, one `"key" "value"` per line.
fn acf_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        let mut parts = line.split('"').skip(1).step_by(2);
        parts
            .next()
            .filter(|k| k.eq_ignore_ascii_case(key))
            .and_then(|_| parts.next())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, OpenFileMappingW, PAGE_READWRITE,
    };
    use windows::core::HSTRING;

    fn opens(name: &str) -> bool {
        let opened = unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, &HSTRING::from(name)) };
        opened.map(|h| unsafe { CloseHandle(h) }).is_ok()
    }

    #[test]
    fn links_lead_to_the_target_until_dropped() {
        let dir = named_objects(crate::setup::current_session_id());
        let pid = std::process::id();
        let (name, target) = (format!("vink_link_{pid}"), format!("vink_target_{pid}"));
        let link = Link::create(&format!(r"{dir}\{name}"), &format!(r"{dir}\{target}"))
            .unwrap()
            .expect("a new link");
        assert!(!opens(&name), "the target does not exist yet");

        // Steam can start, or restart, after the link was made.
        let map = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                0,
                4096,
                &HSTRING::from(target.as_str()),
            )
        }
        .unwrap();
        assert!(opens(&name));

        // A second agent finds the same link, and a different one is an error.
        let same = Link::create(&format!(r"{dir}\{name}"), &format!(r"{dir}\{target}"));
        assert!(same.unwrap().is_none());
        assert!(Link::create(&format!(r"{dir}\{name}"), &format!(r"{dir}\other")).is_err());

        drop(link);
        assert!(!opens(&name));
        let _ = unsafe { CloseHandle(map) };
    }

    #[test]
    fn app_ids_come_from_the_file_or_the_library_manifest() {
        let root = std::env::temp_dir().join(format!("vink_steam_{}", std::process::id()));
        let apps = root.join("SteamApps");
        let game = apps.join("common").join("My Game");
        let bin = game.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(
            apps.join("appmanifest_1.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\t\"1\"\n\t\"installdir\"\t\t\"Other\"\n}\n",
        )
        .unwrap();
        std::fs::write(
            apps.join("appmanifest_42.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\t\"42\"\n\t\"installdir\"\t\t\"my game\"\n}\n",
        )
        .unwrap();
        assert_eq!(app_id(&bin.join("game.exe")), Some(42));
        std::fs::write(bin.join("steam_appid.txt"), "480\r\n").unwrap();
        assert_eq!(app_id(&bin.join("game.exe")), Some(480));
        assert_eq!(app_id(&root.join("game.exe")), None);
        assert_eq!(app_id(&apps.join("common").join("game.exe")), None);
        let _ = std::fs::remove_dir_all(&root);
    }
}
