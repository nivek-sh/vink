//! Named kernel objects: the ones in the session's namespace, and the ones
//! the processes of a run hold.
//!
//! An app that allows only one copy usually checks for a named object, most
//! often a mutex, when it starts. `vink instances discover` asks the agent
//! for these lists before and while the app runs, to find that object and
//! propose it for `[instances] objects`.
//!
//! The agent answers because the names live in its session: `Local\` names
//! are in `\Sessions\<id>\BaseNamedObjects`, `Global\` names in
//! `\BaseNamedObjects`. Listing a directory and reading the names of a
//! process's handles take no administrator rights for the user's own
//! processes.

use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE};

use crate::steam::{OBJ_CASE_INSENSITIVE, ObjectAttributes, UnicodeString, unicode};

/// Protocol feature of the `named_objects` request.
pub const FEATURE: &str = "named_objects";

/// The kinds of named objects an app can use to find its other copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ObjectKind {
    Mutex,
    Event,
    Semaphore,
    Section,
}

impl ObjectKind {
    /// From the object manager's type name.
    fn of_type(name: &str) -> Option<Self> {
        match name {
            "Mutant" => Some(Self::Mutex),
            "Event" => Some(Self::Event),
            "Semaphore" => Some(Self::Semaphore),
            "Section" => Some(Self::Section),
            _ => None,
        }
    }
}

/// Where a name lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ObjectScope {
    /// `Local\`: the session's namespace.
    Local,
    /// `Global\`: shared by all sessions.
    Global,
    /// Anywhere else; the name is the full object-manager path.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct NamedObject {
    pub scope: ObjectScope,
    pub kind: ObjectKind,
    /// Without `Local\` or `Global\`.
    pub name: String,
}

/// A named object a process of the run holds a handle to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct HeldObject {
    pub scope: ObjectScope,
    pub kind: ObjectKind,
    pub name: String,
    pub pid: u32,
    /// Executable of the process, without its folder.
    pub process: String,
}

impl HeldObject {
    pub fn object(&self) -> NamedObject {
        NamedObject {
            scope: self.scope,
            kind: self.kind,
            name: self.name.clone(),
        }
    }
}

/// Answer to `named_objects`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct NamedObjectsReport {
    /// The agent's session.
    pub session_id: u32,
    /// Mutexes, events, semaphores and sections in the session's namespace
    /// and the global one. Empty with `held_only`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub objects: Vec<NamedObject>,
    /// With a run: the named objects its processes hold.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<HeldObject>,
    /// The run's live processes when the handles were read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pids: Vec<u32>,
    /// Parts that could not be read, such as a process the agent may not open.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

const DIRECTORY_QUERY: u32 = 0x1;
const STATUS_MORE_ENTRIES: i32 = 0x105;
const STATUS_NO_MORE_ENTRIES: i32 = 0x8000_001A_u32 as i32;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
const STATUS_BUFFER_OVERFLOW: i32 = 0x8000_0005_u32 as i32;
const STATUS_BUFFER_TOO_SMALL: i32 = 0xC000_0023_u32 as i32;
const SYSTEM_EXTENDED_HANDLE_INFORMATION: u32 = 64;
const OBJECT_NAME_INFORMATION: u32 = 1;
const OBJECT_TYPE_INFORMATION: u32 = 2;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtOpenDirectoryObject(
        handle: *mut *mut c_void,
        access: u32,
        attributes: *const ObjectAttributes,
    ) -> i32;
    fn NtQueryDirectoryObject(
        handle: *mut c_void,
        buffer: *mut c_void,
        length: u32,
        return_single_entry: u8,
        restart_scan: u8,
        context: *mut u32,
        returned: *mut u32,
    ) -> i32;
    fn NtQuerySystemInformation(
        class: u32,
        info: *mut c_void,
        length: u32,
        returned: *mut u32,
    ) -> i32;
    fn NtQueryObject(
        handle: *mut c_void,
        class: u32,
        info: *mut c_void,
        length: u32,
        returned: *mut u32,
    ) -> i32;
    fn NtClose(handle: *mut c_void) -> i32;
}

#[repr(C)]
struct DirectoryEntry {
    name: UnicodeString,
    type_name: UnicodeString,
}

/// `SYSTEM_HANDLE_TABLE_ENTRY_INFO_EX`.
#[repr(C)]
#[derive(Clone, Copy)]
struct HandleEntry {
    _object: usize,
    pid: usize,
    handle: usize,
    _access: u32,
    _backtrace: u16,
    type_index: u16,
    _attributes: u32,
    _reserved: u32,
}

/// # Safety
///
/// `s.buffer` must point to `s.length` bytes, or be null.
unsafe fn text(s: &UnicodeString) -> String {
    if s.buffer.is_null() || s.length == 0 {
        return String::new();
    }
    let len = usize::from(s.length) / 2;
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(s.buffer, len) })
}

/// Name and type of every object in an object-manager directory.
pub fn list_directory(path: &str) -> Result<Vec<(String, String)>> {
    let mut name_buf: Vec<u16> = path.encode_utf16().collect();
    let name = unicode(&mut name_buf);
    let attributes = ObjectAttributes {
        length: std::mem::size_of::<ObjectAttributes>() as u32,
        root_directory: std::ptr::null_mut(),
        object_name: &name,
        attributes: OBJ_CASE_INSENSITIVE,
        security_descriptor: std::ptr::null(),
        security_quality_of_service: std::ptr::null(),
    };
    let mut dir = std::ptr::null_mut();
    // SAFETY: the name and attributes outlive the call.
    let status = unsafe { NtOpenDirectoryObject(&mut dir, DIRECTORY_QUERY, &attributes) };
    if status < 0 {
        bail!("Could not open {path}: NTSTATUS 0x{status:08X}");
    }
    let mut out = Vec::new();
    // u64 keeps the entries aligned.
    let mut buf = vec![0u64; 1 << 17];
    let size = (buf.len() * 8) as u32;
    let mut context = 0u32;
    let mut restart = 1u8;
    let result = loop {
        let mut returned = 0u32;
        // SAFETY: the buffer is `size` bytes and lives through the parsing below.
        let status = unsafe {
            NtQueryDirectoryObject(
                dir,
                buf.as_mut_ptr().cast(),
                size,
                0,
                restart,
                &mut context,
                &mut returned,
            )
        };
        restart = 0;
        if status == STATUS_NO_MORE_ENTRIES {
            break Ok(());
        }
        if status < 0 {
            break Err(anyhow::anyhow!(
                "Could not list {path}: NTSTATUS 0x{status:08X}"
            ));
        }
        let entries = buf.as_ptr().cast::<DirectoryEntry>();
        for i in 0.. {
            // SAFETY: the array ends with an empty entry inside the buffer.
            let entry = unsafe { &*entries.add(i) };
            if entry.name.buffer.is_null() {
                break;
            }
            out.push(unsafe { (text(&entry.name), text(&entry.type_name)) });
        }
        if status != STATUS_MORE_ENTRIES {
            break Ok(());
        }
    };
    // SAFETY: opened above.
    unsafe { NtClose(dir) };
    result.map(|()| out)
}

/// The named objects of the four kinds in a session's namespace and the
/// global one.
pub fn namespace_objects(session: u32, warnings: &mut Vec<String>) -> Vec<NamedObject> {
    let mut out = Vec::new();
    let dirs = [
        (ObjectScope::Local, crate::steam::named_objects(session)),
        (ObjectScope::Global, r"\BaseNamedObjects".to_string()),
    ];
    for (scope, dir) in dirs {
        if scope == ObjectScope::Global && session == 0 {
            continue;
        }
        match list_directory(&dir) {
            Ok(entries) => out.extend(entries.into_iter().filter_map(|(name, ty)| {
                Some(NamedObject {
                    scope,
                    kind: ObjectKind::of_type(&ty)?,
                    name,
                })
            })),
            Err(e) => warnings.push(format!("{e:#}")),
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Splits a full object-manager name into its scope and short name.
pub fn split_path(path: &str, session: u32) -> (ObjectScope, String) {
    let local = format!(r"{}\", crate::steam::named_objects(session));
    let starts = |prefix: &str| {
        path.get(..prefix.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
    };
    if session != 0 && starts(&local) {
        return (ObjectScope::Local, path[local.len()..].to_string());
    }
    let global = r"\BaseNamedObjects\";
    if starts(global) {
        return (ObjectScope::Global, path[global.len()..].to_string());
    }
    (ObjectScope::Other, path.to_string())
}

/// Every handle open on the system.
fn system_handles() -> Result<Vec<HandleEntry>> {
    let mut size: usize = 4 << 20;
    for _ in 0..8 {
        let mut buf = vec![0u64; size / 8];
        let mut returned = 0u32;
        // SAFETY: the buffer is `size` bytes.
        let status = unsafe {
            NtQuerySystemInformation(
                SYSTEM_EXTENDED_HANDLE_INFORMATION,
                buf.as_mut_ptr().cast(),
                size as u32,
                &mut returned,
            )
        };
        if status == STATUS_INFO_LENGTH_MISMATCH {
            size = (returned as usize).max(size) + (1 << 20);
            continue;
        }
        if status < 0 {
            bail!("Could not list the system's handles: NTSTATUS 0x{status:08X}");
        }
        let header = std::mem::size_of::<usize>() * 2;
        let count = buf[0] as usize;
        let max = (size - header) / std::mem::size_of::<HandleEntry>();
        let count = count.min(max);
        // SAFETY: `count` entries follow the two-word header inside the buffer.
        let entries = unsafe {
            let first = buf.as_ptr().cast::<u8>().add(header).cast::<HandleEntry>();
            std::slice::from_raw_parts(first, count)
        };
        return Ok(entries.to_vec());
    }
    bail!("Could not list the system's handles: the list kept growing")
}

/// A `UNICODE_STRING` result of `NtQueryObject`, read as text.
///
/// # Safety
///
/// `handle` must be a handle this process owns.
unsafe fn query_text(handle: HANDLE, class: u32) -> Option<String> {
    let mut size = 1024usize;
    for _ in 0..4 {
        let mut buf = vec![0u64; size.div_ceil(8)];
        let mut returned = 0u32;
        let status = unsafe {
            NtQueryObject(
                handle.0,
                class,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
                &mut returned,
            )
        };
        if matches!(
            status,
            STATUS_INFO_LENGTH_MISMATCH | STATUS_BUFFER_OVERFLOW | STATUS_BUFFER_TOO_SMALL
        ) {
            size = (returned as usize).max(size * 2);
            continue;
        }
        if status < 0 {
            return None;
        }
        // Both answers start with the UNICODE_STRING.
        let s = unsafe { &*buf.as_ptr().cast::<UnicodeString>() };
        return Some(unsafe { text(s) });
    }
    None
}

struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the handle is this process's own.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// The named mutexes, events, semaphores and sections that `pids` hold.
///
/// Only those four kinds are named: asking for the name of some other
/// handles, such as a pipe, can block.
pub fn held_by(pids: &[u32], session: u32, warnings: &mut Vec<String>) -> Vec<HeldObject> {
    let handles = match system_handles() {
        Ok(handles) => handles,
        Err(e) => {
            warnings.push(format!("{e:#}"));
            return Vec::new();
        }
    };
    let mut processes: HashMap<u32, Option<Owned>> = HashMap::new();
    let mut kinds: HashMap<u16, Option<ObjectKind>> = HashMap::new();
    let mut found: BTreeMap<(u32, NamedObject), String> = BTreeMap::new();
    let mut names: HashMap<u32, String> = HashMap::new();
    for entry in &handles {
        let Ok(pid) = u32::try_from(entry.pid) else {
            continue;
        };
        if !pids.contains(&pid) {
            continue;
        }
        if kinds.get(&entry.type_index) == Some(&None) {
            continue;
        }
        let process = processes.entry(pid).or_insert_with(|| {
            // SAFETY: plain Win32 call; the handle is closed when dropped.
            match unsafe { OpenProcess(PROCESS_DUP_HANDLE, false, pid) } {
                Ok(h) => Some(Owned(h)),
                Err(e) => {
                    warnings.push(format!(
                        "Could not read the objects of {} (pid {pid}): {}",
                        crate::process::process_name_for_pid(pid),
                        e.message()
                    ));
                    None
                }
            }
        });
        let Some(process) = process else {
            continue;
        };
        let mut dup = HANDLE::default();
        // SAFETY: duplicates a handle of the other process into this one.
        let copied = unsafe {
            DuplicateHandle(
                process.0,
                HANDLE(entry.handle as *mut c_void),
                GetCurrentProcess(),
                &mut dup,
                0,
                false,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if copied.is_err() {
            continue;
        }
        let dup = Owned(dup);
        let kind = *kinds.entry(entry.type_index).or_insert_with(|| {
            // SAFETY: `dup` is this process's handle.
            unsafe { query_text(dup.0, OBJECT_TYPE_INFORMATION) }
                .and_then(|t| ObjectKind::of_type(&t))
        });
        let Some(kind) = kind else {
            continue;
        };
        // SAFETY: as above; the kind is one whose name never blocks.
        let Some(path) = (unsafe { query_text(dup.0, OBJECT_NAME_INFORMATION) }) else {
            continue;
        };
        if path.is_empty() {
            continue;
        }
        let (scope, name) = split_path(&path, session);
        let process = names
            .entry(pid)
            .or_insert_with(|| crate::process::process_name_for_pid(pid))
            .clone();
        found.insert((pid, NamedObject { scope, kind, name }), process);
    }
    found
        .into_iter()
        .map(|((pid, o), process)| HeldObject {
            scope: o.scope,
            kind: o.kind,
            name: o.name,
            pid,
            process,
        })
        .collect()
}

/// What the agent answers to `named_objects`.
pub fn report(run_pids: Option<Vec<u32>>, held_only: bool) -> NamedObjectsReport {
    let session_id = crate::setup::current_session_id();
    let mut warnings = Vec::new();
    let objects = if held_only {
        Vec::new()
    } else {
        namespace_objects(session_id, &mut warnings)
    };
    let pids = run_pids.unwrap_or_default();
    let held = if pids.is_empty() {
        Vec::new()
    } else {
        held_by(&pids, session_id, &mut warnings)
    };
    NamedObjectsReport {
        session_id,
        objects,
        held,
        pids,
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::HSTRING;

    #[test]
    fn names_are_split_by_namespace() {
        assert_eq!(
            split_path(r"\Sessions\3\BaseNamedObjects\My Boot", 3),
            (ObjectScope::Local, "My Boot".to_string())
        );
        assert_eq!(
            split_path(r"\sessions\3\basenamedobjects\X", 3),
            (ObjectScope::Local, "X".to_string())
        );
        assert_eq!(
            split_path(r"\BaseNamedObjects\Y(0)", 3),
            (ObjectScope::Global, "Y(0)".to_string())
        );
        assert_eq!(
            split_path(r"\Sessions\4\BaseNamedObjects\Z", 3),
            (
                ObjectScope::Other,
                r"\Sessions\4\BaseNamedObjects\Z".to_string()
            )
        );
        assert_eq!(
            split_path(r"\KernelObjects\LowMemoryCondition", 3),
            (
                ObjectScope::Other,
                r"\KernelObjects\LowMemoryCondition".to_string()
            )
        );
    }

    #[test]
    fn a_mutex_this_process_creates_is_listed_and_held() {
        let session = crate::setup::current_session_id();
        let name = format!("discover-test-{}-mutex", std::process::id());
        // SAFETY: plain Win32 call; closed below.
        let mutex =
            unsafe { CreateMutexW(None, false, &HSTRING::from(format!(r"Local\{name}"))) }.unwrap();
        let mut warnings = Vec::new();
        let listed = namespace_objects(session, &mut warnings);
        let wanted = NamedObject {
            scope: ObjectScope::Local,
            kind: ObjectKind::Mutex,
            name: name.clone(),
        };
        assert!(listed.contains(&wanted), "{warnings:?}");
        let held = held_by(&[std::process::id()], session, &mut warnings);
        assert!(
            held.iter().any(|h| h.object() == wanted),
            "{held:?} {warnings:?}"
        );
        assert!(held.iter().all(|h| h.pid == std::process::id()));
        // SAFETY: created above.
        unsafe { CloseHandle(mutex) }.unwrap();
        let mut warnings = Vec::new();
        let listed = namespace_objects(session, &mut warnings);
        assert!(!listed.contains(&wanted));
    }

    #[test]
    fn the_report_reads_without_optional_parts() {
        let report: NamedObjectsReport =
            serde_json::from_value(serde_json::json!({"session_id": 2})).unwrap();
        assert!(report.objects.is_empty() && report.held.is_empty());
    }
}
