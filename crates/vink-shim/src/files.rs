//! Gives an instance its own version of some folders.
//!
//! The app keeps its paths. Inside the separated folders, what it reads comes
//! from the instance's store when it is there, and from the original
//! otherwise; whatever it creates, changes or deletes only touches the store.
//! So two copies of an app share the gigabytes neither changes, and nothing
//! has to be copied before starting one.
//!
//! The store mirrors the original paths, drive first: in an instance stored
//! in `S`, `C:\Game\app.log` is `S\C\Game\app.log`.
//!
//! - A file opened for writing is copied to the store first.
//! - A deleted original leaves an empty `<name>.vink-deleted` in the store.
//! - A folder listing merges both sides.
//! - Moving an original folder fails as a move to another disk does, which
//!   makes apps copy it instead. Hard links are refused.
//! - Original files are never opened with rights that could change them.
//!
//! Every Win32 file function ends in the `Nt*` functions hooked here.
//! Programs (`.exe`) always start from the original folder, and 32-bit
//! processes get no shim, so they use the original folders.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use crate::hook::install_inline_hook;
use crate::instance::{NTSTATUS, ObjectAttributes, UnicodeString, wait_for};
use crate::{BOOL, DWORD, GetModuleHandleA, GetProcAddress, HANDLE, shim_log};

const fn status(code: u32) -> NTSTATUS {
    code as i32
}

const SUCCESS: NTSTATUS = 0;
const BUFFER_OVERFLOW: NTSTATUS = status(0x8000_0005);
const NO_MORE_FILES: NTSTATUS = status(0x8000_0006);
const INVALID_INFO_CLASS: NTSTATUS = status(0xC000_0003);
const INFO_LENGTH_MISMATCH: NTSTATUS = status(0xC000_0004);
const NO_SUCH_FILE: NTSTATUS = status(0xC000_000F);
const ACCESS_DENIED: NTSTATUS = status(0xC000_0022);
const NAME_NOT_FOUND: NTSTATUS = status(0xC000_0034);
const NAME_COLLISION: NTSTATUS = status(0xC000_0035);
const PATH_NOT_FOUND: NTSTATUS = status(0xC000_003A);
const SHARING_VIOLATION: NTSTATUS = status(0xC000_0043);
const DISK_FULL: NTSTATUS = status(0xC000_007F);
const FILE_IS_A_DIRECTORY: NTSTATUS = status(0xC000_00BA);
const NOT_SUPPORTED: NTSTATUS = status(0xC000_00BB);
const NOT_SAME_DEVICE: NTSTATUS = status(0xC000_00D4);
const DIRECTORY_NOT_EMPTY: NTSTATUS = status(0xC000_0101);
const CANNOT_DELETE: NTSTATUS = status(0xC000_0121);

const DELETE: DWORD = 0x0001_0000;
const DELETE_CHILD: DWORD = 0x40;
const READ_ATTRIBUTES: DWORD = 0x80;
const SYNCHRONIZE: DWORD = 0x0010_0000;
const MAXIMUM_ALLOWED: DWORD = 0x0200_0000;
const GENERIC_EXECUTE: DWORD = 0x2000_0000;
const GENERIC_READ: DWORD = 0x8000_0000;
/// Rights that can change a file: its data, attributes, owner or access,
/// plus the generic write and all. Deleting and renaming are handled in
/// `NtSetInformationFile` instead.
const WRITE_RIGHTS: DWORD = 0x2 | 0x4 | 0x10 | 0x100 | 0x4_0000 | 0x8_0000 | 0x5000_0000;

const SUPERSEDE: u32 = 0;
const OPEN: u32 = 1;
const CREATE: u32 = 2;
const OPEN_IF: u32 = 3;
const OVERWRITE: u32 = 4;
const OVERWRITE_IF: u32 = 5;

/// `IO_STATUS_BLOCK.Information` after a create.
const INFO_CREATED: usize = 2;
const INFO_OVERWRITTEN: usize = 3;

const DIRECTORY_FILE: u32 = 0x1;
const SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
const NON_DIRECTORY_FILE: u32 = 0x40;
const DELETE_ON_CLOSE: u32 = 0x1000;
const OPEN_BY_FILE_ID: u32 = 0x2000;

const ATTR_READONLY: u32 = 0x1;
const ATTR_HIDDEN: u32 = 0x2;
const ATTR_SYSTEM: u32 = 0x4;
const ATTR_DIRECTORY: u32 = 0x10;
const ATTR_REPARSE_POINT: u32 = 0x400;

const BACKSLASH: u16 = b'\\' as u16;
const COLON: u16 = b':' as u16;
const DELETED: &str = ".vink-deleted";
const COPYING: &str = ".vink-copying-";

#[repr(C)]
pub struct IoStatus {
    status: usize,
    information: usize,
}

/// `FILE_BASIC_INFORMATION`.
#[repr(C)]
#[derive(Default)]
struct BasicInfo {
    times: [i64; 4],
    attributes: u32,
    _pad: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetFinalPathNameByHandleW(file: HANDLE, path: *mut u16, len: DWORD, flags: DWORD) -> DWORD;
    fn GetFileType(file: HANDLE) -> DWORD;
    fn MoveFileExW(from: *const u16, to: *const u16, flags: DWORD) -> BOOL;
    fn CloseHandle(handle: HANDLE) -> BOOL;
    fn SetEvent(event: HANDLE) -> BOOL;
    fn GetLastError() -> DWORD;
    fn SetLastError(error: DWORD);
    fn GetCurrentProcessId() -> DWORD;
    fn GetCurrentThreadId() -> DWORD;
}

thread_local! {
    /// Set while vink itself uses files, so its own calls are not redirected.
    static OWN_CALL: Cell<bool> = const { Cell::new(false) };
}

/// Marks this thread's file calls as vink's own, and keeps the app's last
/// error: it must not see errors from calls it did not make.
struct OwnCalls(DWORD);

impl OwnCalls {
    /// `None` when they are vink's own already.
    fn begin() -> Option<Self> {
        OWN_CALL
            .try_with(|own| !own.replace(true))
            .unwrap_or(false)
            .then(|| Self(unsafe { GetLastError() }))
    }
}

impl Drop for OwnCalls {
    fn drop(&mut self) {
        let _ = OWN_CALL.try_with(|own| own.set(false));
        unsafe { SetLastError(self.0) };
    }
}

struct Files {
    /// Where the instance keeps its version, without a final `\`.
    store: Vec<u16>,
    /// The separated folders, as `C:\...` without a final `\`.
    folders: Vec<Folder>,
}

struct Folder {
    path: Vec<u16>,
    /// Where a link on the way to it leads: open files tell that path.
    real: Option<Vec<u16>>,
}

impl Folder {
    /// From `path` or `path|real`.
    fn parse(line: &str) -> Self {
        let (path, real) = match line.split_once('|') {
            Some((path, real)) => (path, Some(real)),
            None => (line, None),
        };
        Self {
            path: utf16(path),
            real: real.map(utf16),
        }
    }
}

static FILES: OnceLock<Files> = OnceLock::new();

fn upper(c: u16) -> u16 {
    if c < 0x80 {
        return u16::from((c as u8).to_ascii_uppercase());
    }
    let Some(ch) = char::from_u32(u32::from(c)) else {
        return c;
    };
    let mut up = ch.to_uppercase();
    match (up.next(), up.next()) {
        (Some(u), None) => u16::try_from(u32::from(u)).unwrap_or(c),
        _ => c,
    }
}

fn same(a: &[u16], b: &[u16]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(&x, &y)| x == y || upper(x) == upper(y))
}

/// What follows `folder` in `path`: nothing, or something starting with `\`.
fn inside<'a>(path: &'a [u16], folder: &[u16]) -> Option<&'a [u16]> {
    let rest = path.get(folder.len()..)?;
    (matches!(rest.first(), None | Some(&BACKSLASH)) && same(&path[..folder.len()], folder))
        .then_some(rest)
}

fn utf16(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn with_suffix(path: &[u16], suffix: &str) -> Vec<u16> {
    path.iter().copied().chain(suffix.encode_utf16()).collect()
}

fn parent(path: &[u16]) -> &[u16] {
    let end = path.iter().rposition(|&c| c == BACKSLASH).unwrap_or(0);
    &path[..end]
}

/// `path` for std's file functions.
fn std_path(path: &[u16]) -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    std::ffi::OsString::from_wide(path).into()
}

/// `path` for Win32's file functions, whatever its length.
fn win32_path(path: &[u16]) -> Vec<u16> {
    r"\\?\"
        .encode_utf16()
        .chain(path.iter().copied())
        .chain(std::iter::once(0))
        .collect()
}

fn status_of(error: &std::io::Error) -> NTSTATUS {
    match error.raw_os_error() {
        Some(2) => NAME_NOT_FOUND,
        Some(3) => PATH_NOT_FOUND,
        Some(17) => NOT_SAME_DEVICE,
        Some(32 | 33) => SHARING_VIOLATION,
        Some(39 | 112) => DISK_FULL,
        Some(80 | 183) => NAME_COLLISION,
        _ => ACCESS_DENIED,
    }
}

type FnCreate = unsafe extern "system" fn(
    *mut HANDLE,
    DWORD,
    *const ObjectAttributes,
    *mut IoStatus,
    *const i64,
    u32,
    u32,
    u32,
    u32,
    *const c_void,
    u32,
) -> NTSTATUS;
type FnOpen = unsafe extern "system" fn(
    *mut HANDLE,
    DWORD,
    *const ObjectAttributes,
    *mut IoStatus,
    u32,
    u32,
) -> NTSTATUS;
type FnQueryAttributes =
    unsafe extern "system" fn(*const ObjectAttributes, *mut c_void) -> NTSTATUS;
type FnQueryByName = unsafe extern "system" fn(
    *const ObjectAttributes,
    *mut IoStatus,
    *mut c_void,
    u32,
    u32,
) -> NTSTATUS;
type FnDelete = unsafe extern "system" fn(*const ObjectAttributes) -> NTSTATUS;
type FnSetInformation =
    unsafe extern "system" fn(HANDLE, *mut IoStatus, *const c_void, u32, u32) -> NTSTATUS;
type FnQueryDirectory = unsafe extern "system" fn(
    HANDLE,
    HANDLE,
    *const c_void,
    *const c_void,
    *mut IoStatus,
    *mut c_void,
    u32,
    u32,
    u8,
    *const UnicodeString,
    u8,
) -> NTSTATUS;
type FnQueryDirectoryEx = unsafe extern "system" fn(
    HANDLE,
    HANDLE,
    *const c_void,
    *const c_void,
    *mut IoStatus,
    *mut c_void,
    u32,
    u32,
    u32,
    *const UnicodeString,
) -> NTSTATUS;

static ORIG_CREATE: AtomicUsize = AtomicUsize::new(0);
static ORIG_OPEN: AtomicUsize = AtomicUsize::new(0);
static ORIG_ATTRIBUTES: AtomicUsize = AtomicUsize::new(0);
static ORIG_FULL_ATTRIBUTES: AtomicUsize = AtomicUsize::new(0);
static ORIG_BY_NAME: AtomicUsize = AtomicUsize::new(0);
static ORIG_DELETE: AtomicUsize = AtomicUsize::new(0);
static ORIG_SET_INFORMATION: AtomicUsize = AtomicUsize::new(0);
static ORIG_DIRECTORY: AtomicUsize = AtomicUsize::new(0);
static ORIG_DIRECTORY_EX: AtomicUsize = AtomicUsize::new(0);

/// The function a hook replaced, as a `$ty`.
macro_rules! original {
    ($orig:ident, $ty:ty) => {{
        let address = wait_for(&$orig);
        // SAFETY: the trampoline of a function with this signature.
        unsafe { std::mem::transmute::<usize, $ty>(address) }
    }};
}

/// Calls `call` with `attributes` changed to name `path` (`C:\...`).
fn with_path<T>(
    attributes: Option<&ObjectAttributes>,
    path: &[u16],
    call: impl FnOnce(*const ObjectAttributes) -> T,
) -> T {
    const CASE_INSENSITIVE: u32 = 0x40;
    let name: Vec<u16> = r"\??\".encode_utf16().chain(path.iter().copied()).collect();
    let bytes = u16::try_from(name.len() * 2).unwrap_or(u16::MAX - 1);
    let name = UnicodeString {
        length: bytes,
        maximum_length: bytes,
        buffer: name.as_ptr(),
    };
    let mut own = attributes.copied().unwrap_or(ObjectAttributes {
        length: std::mem::size_of::<ObjectAttributes>() as u32,
        root_directory: std::ptr::null_mut(),
        object_name: std::ptr::null(),
        attributes: CASE_INSENSITIVE,
        security_descriptor: std::ptr::null(),
        security_quality_of_service: std::ptr::null(),
    });
    own.root_directory = std::ptr::null_mut();
    own.object_name = &name;
    call(&own)
}

/// Attributes of a file or folder on disk, or `None` if it does not exist.
fn attributes_of(path: &[u16]) -> Option<u32> {
    let query = original!(ORIG_ATTRIBUTES, FnQueryAttributes);
    let mut info = BasicInfo::default();
    let status = with_path(None, path, |a| unsafe {
        query(a, (&raw mut info).cast::<c_void>())
    });
    match status {
        SUCCESS => Some(info.attributes),
        NAME_NOT_FOUND | PATH_NOT_FOUND | NO_SUCH_FILE => None,
        // There, but it cannot be read.
        _ => Some(0),
    }
}

fn is_dir(attributes: u32) -> bool {
    attributes & ATTR_DIRECTORY != 0
}

/// The `C:\...` path of an open file or folder.
fn path_of(handle: HANDLE) -> Option<Vec<u16>> {
    const FILE_TYPE_DISK: DWORD = 1;
    const FILE_NAME_OPENED: DWORD = 0x8;
    // Asking a pipe for its name can block until its other end acts.
    if unsafe { GetFileType(handle) } != FILE_TYPE_DISK {
        return None;
    }
    let mut buf = vec![0u16; 1024];
    loop {
        let size = buf.len();
        // SAFETY: the buffer's own length is passed.
        let len = unsafe {
            GetFinalPathNameByHandleW(handle, buf.as_mut_ptr(), size as DWORD, FILE_NAME_OPENED)
        } as usize;
        if len == 0 {
            return None;
        }
        if len < size {
            buf.truncate(len);
            break;
        }
        buf.resize(len + 1, 0);
    }
    buf.drain(..buf.len().min(4)); // \\?\
    (buf.get(1) == Some(&COLON)).then_some(buf)
}

/// The path of the current folder, if `handle` is the one the process keeps
/// for it: paths relative to it arrive as that handle and a name.
fn current_folder(handle: HANDLE) -> Option<Vec<u16>> {
    // SAFETY: fixed x64 layout: TEB.Peb, PEB.ProcessParameters, and
    // ProcessParameters.CurrentDirectory (a path and its handle).
    unsafe {
        let peb: *const u8;
        std::arch::asm!(
            "mov {}, gs:[0x60]",
            out(reg) peb,
            options(nostack, readonly, preserves_flags)
        );
        let parameters = *peb.add(0x20).cast::<*const u8>();
        let path = &*parameters.add(0x38).cast::<UnicodeString>();
        if *parameters.add(0x48).cast::<HANDLE>() != handle || path.buffer.is_null() {
            return None;
        }
        let path = std::slice::from_raw_parts(path.buffer, usize::from(path.length) / 2);
        (path.get(1) == Some(&COLON)).then(|| path.to_vec())
    }
}

/// The `C:\...` path an NT name refers to, relative to `root` if not null.
fn dos_path(root: HANDLE, name: &[u16]) -> Option<Vec<u16>> {
    let mut path = if root.is_null() {
        let rest = [r"\??\", r"\DosDevices\", r"\GLOBAL??\"]
            .iter()
            .find_map(|p| {
                let p = utf16(p);
                (name.len() > p.len() && same(&name[..p.len()], &p)).then(|| &name[p.len()..])
            })?;
        if rest.get(1) != Some(&COLON) {
            return None;
        }
        rest.to_vec()
    } else {
        let mut path = current_folder(root).or_else(|| path_of(root))?;
        if path.last() == Some(&BACKSLASH) {
            path.pop();
        }
        if !name.is_empty() {
            path.push(BACKSLASH);
            path.extend_from_slice(name);
        }
        path
    };
    while path.last() == Some(&BACKSLASH) {
        path.pop();
    }
    Some(path)
}

/// Where the instance's version of a path is.
#[derive(Debug, PartialEq, Clone, Copy)]
enum Side {
    /// A file in the store.
    StoredFile,
    /// A folder in the store; the original may exist too.
    StoredFolder,
    /// The instance deleted the original.
    Deleted,
    /// The instance has not touched it.
    Original,
}

/// A path inside a separated folder.
struct Place {
    /// As the app knows it.
    path: Vec<u16>,
    /// `:stream` after the file name, if any.
    stream: Vec<u16>,
}

/// What `NtCreateFile` or `NtOpenFile` is asked for.
#[derive(Clone, Copy)]
struct Request<'a> {
    handle: *mut HANDLE,
    access: DWORD,
    attributes: &'a ObjectAttributes,
    io: *mut IoStatus,
    allocation: *const i64,
    file_attributes: u32,
    share: u32,
    disposition: u32,
    options: u32,
    ea: *const c_void,
    ea_length: u32,
}

impl Request<'_> {
    /// Makes the call on `path`.
    fn on(&self, path: &[u16]) -> NTSTATUS {
        let create = original!(ORIG_CREATE, FnCreate);
        with_path(Some(self.attributes), path, |a| unsafe {
            create(
                self.handle,
                self.access,
                a,
                self.io,
                self.allocation,
                self.file_attributes,
                self.share,
                self.disposition,
                self.options,
                self.ea,
                self.ea_length,
            )
        })
    }

    /// Opens an original, without rights that could change it.
    fn on_original(mut self, path: &[u16]) -> NTSTATUS {
        self.access &= !(DELETE | DELETE_CHILD | WRITE_RIGHTS);
        if self.access & MAXIMUM_ALLOWED != 0 {
            self.access = self.access & !MAXIMUM_ALLOWED | GENERIC_READ | GENERIC_EXECUTE;
        }
        if self.access == 0 {
            // Windows refuses to open a file for nothing.
            self.access = READ_ATTRIBUTES;
        }
        self.options &= !DELETE_ON_CLOSE;
        self.disposition = OPEN;
        self.on(path)
    }

    fn set_info(&self, information: usize) {
        if let Some(io) = unsafe { self.io.as_mut() } {
            io.information = information;
        }
    }
}

impl Files {
    /// `path` as the app knows it, if it is in a separated folder.
    fn place(&self, mut path: Vec<u16>) -> Option<Place> {
        // An app can learn the store's paths from its open files.
        if let Some(rest) = inside(&path, &self.store) {
            // S\C\Game -> C:\Game
            let drive = *rest.get(1)?;
            if !matches!(rest.get(2), None | Some(&BACKSLASH)) {
                return None;
            }
            path = [drive, COLON].iter().chain(&rest[2..]).copied().collect();
        }
        let stream = match path.iter().skip(2).position(|&c| c == COLON) {
            Some(at) => path.split_off(at + 2),
            None => Vec::new(),
        };
        if !self
            .folders
            .iter()
            .any(|f| inside(&path, &f.path).is_some())
        {
            path = self.folders.iter().find_map(|f| {
                let rest = inside(&path, f.real.as_ref()?)?;
                Some([&f.path, rest].concat())
            })?;
        }
        Some(Place { path, stream })
    }

    /// Like `place`, for what an app passed to a hooked function.
    ///
    /// # Safety
    ///
    /// `attributes` is what the app passed.
    unsafe fn named(&self, attributes: *const ObjectAttributes) -> Option<Place> {
        let a = unsafe { attributes.as_ref()? };
        let name = unsafe { a.object_name.as_ref() }?;
        let name = if name.buffer.is_null() {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(name.buffer, usize::from(name.length) / 2) }
        };
        self.place(dos_path(a.root_directory, name)?)
    }

    /// The instance's version of `path`, whether it exists or not.
    fn stored(&self, path: &[u16]) -> Vec<u16> {
        let mut stored = self.store.clone();
        stored.push(BACKSLASH);
        stored.push(path[0]);
        stored.extend_from_slice(&path[2..]);
        stored
    }

    fn side(&self, path: &[u16]) -> Side {
        let stored = self.stored(path);
        let found = attributes_of(&stored);
        if found.is_some_and(|a| !is_dir(a)) {
            return Side::StoredFile;
        }
        // A deleted folder stays in the store, to say what was deleted in it.
        if attributes_of(&with_suffix(&stored, DELETED)).is_some() {
            return Side::Deleted;
        }
        match found {
            Some(_) => Side::StoredFolder,
            None => Side::Original,
        }
    }

    /// Attributes of `path` as the instance sees it.
    fn attributes(&self, path: &[u16]) -> Option<u32> {
        match self.side(path) {
            Side::StoredFile | Side::StoredFolder => attributes_of(&self.stored(path)),
            Side::Deleted => None,
            Side::Original => attributes_of(path),
        }
    }

    /// Why `path` does not exist: Windows tells a missing file from a
    /// missing folder on the way to it.
    fn not_found(&self, path: &[u16]) -> NTSTATUS {
        match self.attributes(parent(path)) {
            Some(a) if is_dir(a) => NAME_NOT_FOUND,
            _ => PATH_NOT_FOUND,
        }
    }

    fn make_folder(&self, folder: &[u16]) -> Result<(), NTSTATUS> {
        std::fs::create_dir_all(std_path(&self.stored(folder))).map_err(|e| status_of(&e))
    }

    /// Creates the store's version of the folder `path` is in, if the
    /// instance sees that folder.
    fn prepare_parent(&self, path: &[u16]) -> Result<(), NTSTATUS> {
        let folder = parent(path);
        if !self.attributes(folder).is_some_and(is_dir) {
            return Err(PATH_NOT_FOUND); // as `not_found` says too
        }
        self.make_folder(folder)
    }

    /// Copies an original file to the store, unless it is there already.
    fn copy_up(&self, path: &[u16]) -> Result<(), NTSTATUS> {
        self.prepare_parent(path)?;
        let stored = self.stored(path);
        // Under another name first: nobody may open half a file.
        let ids = unsafe { (GetCurrentProcessId(), GetCurrentThreadId()) };
        let copying = with_suffix(&stored, &format!("{COPYING}{}-{}", ids.0, ids.1));
        std::fs::copy(std_path(path), std_path(&copying)).map_err(|e| status_of(&e))?;
        let (from, to) = (win32_path(&copying), win32_path(&stored));
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } != 0 {
            let name = String::from_utf16_lossy(path);
            shim_log(&format!("copied to the instance: {name}"));
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        let _ = std::fs::remove_file(std_path(&copying));
        match status_of(&error) {
            NAME_COLLISION => Ok(()), // another thread or process was first
            status => Err(status),
        }
    }

    fn mark_deleted(&self, path: &[u16]) -> Result<(), NTSTATUS> {
        self.make_folder(parent(path))?;
        std::fs::write(std_path(&with_suffix(&self.stored(path), DELETED)), [])
            .map_err(|e| status_of(&e))
    }

    fn unmark_deleted(&self, path: &[u16]) {
        let _ = std::fs::remove_file(std_path(&with_suffix(&self.stored(path), DELETED)));
    }

    /// Makes room in the store for a file where a folder was deleted.
    fn clear_deleted_folder(&self, path: &[u16]) {
        let stored = self.stored(path);
        if attributes_of(&stored).is_some_and(is_dir) {
            let _ = std::fs::remove_dir_all(std_path(&stored));
        }
    }

    fn open(&self, place: &Place, request: Request) -> Result<NTSTATUS, NTSTATUS> {
        let status = if place.stream.is_empty() {
            self.open_file(&place.path, request)?
        } else {
            self.open_stream(place, request)?
        };
        if matches!(status, NAME_NOT_FOUND | PATH_NOT_FOUND) {
            return Ok(self.not_found(&place.path));
        }
        // The store's file goes when it closes; the original is hidden now.
        if status >= 0
            && request.options & DELETE_ON_CLOSE != 0
            && attributes_of(&place.path).is_some_and(|a| !is_dir(a))
        {
            self.mark_deleted(&place.path)?;
        }
        Ok(status)
    }

    fn open_stream(&self, place: &Place, request: Request) -> Result<NTSTATUS, NTSTATUS> {
        let path = &place.path;
        let changes = request.access & WRITE_RIGHTS != 0 || request.disposition != OPEN;
        match self.side(path) {
            Side::Deleted => return Ok(NAME_NOT_FOUND),
            Side::Original => match attributes_of(path) {
                Some(a) if changes && is_dir(a) => self.make_folder(path)?,
                Some(_) if changes => self.copy_up(path)?,
                _ => return Ok(request.on_original(&[path, &place.stream[..]].concat())),
            },
            _ => {}
        }
        Ok(request.on(&[self.stored(path), place.stream.clone()].concat()))
    }

    fn open_file(&self, path: &[u16], request: Request) -> Result<NTSTATUS, NTSTATUS> {
        let stored = self.stored(path);
        let writes = request.access & WRITE_RIGHTS != 0;
        let side = self.side(path);
        let original = match side {
            Side::StoredFile | Side::StoredFolder => return Ok(request.on(&stored)),
            Side::Deleted => None,
            Side::Original if request.disposition == OPEN && !writes => {
                return Ok(request.on_original(path));
            }
            Side::Original => attributes_of(path),
        };
        let Some(attributes) = original else {
            return self.create(path, side == Side::Deleted, request);
        };
        if request.disposition == CREATE {
            return Ok(NAME_COLLISION);
        }
        let opens = matches!(request.disposition, OPEN | OPEN_IF);
        if is_dir(attributes) {
            if !opens {
                return Ok(FILE_IS_A_DIRECTORY);
            }
            if !writes || request.options & NON_DIRECTORY_FILE != 0 {
                return Ok(request.on_original(path));
            }
            self.make_folder(path)?;
            return Ok(request.on(&stored));
        }
        if !writes && opens || request.options & DIRECTORY_FILE != 0 {
            return Ok(request.on_original(path));
        }
        if opens {
            self.copy_up(path)?;
            return Ok(request.on(&stored));
        }
        // The new file replaces the original, so its data is not copied.
        let protected = attributes & (ATTR_HIDDEN | ATTR_SYSTEM);
        if attributes & ATTR_READONLY != 0 || protected & !request.file_attributes != 0 {
            return Ok(ACCESS_DENIED);
        }
        self.prepare_parent(path)?;
        let status = Request {
            disposition: OVERWRITE_IF,
            ..request
        }
        .on(&stored);
        if status >= 0 {
            request.set_info(if request.disposition == SUPERSEDE {
                0 // FILE_SUPERSEDED
            } else {
                INFO_OVERWRITTEN
            });
        }
        Ok(status)
    }

    /// Opens what the instance does not have, which creates it or fails.
    fn create(&self, path: &[u16], deleted: bool, request: Request) -> Result<NTSTATUS, NTSTATUS> {
        if matches!(request.disposition, OPEN | OVERWRITE) {
            return Ok(if deleted {
                NAME_NOT_FOUND
            } else {
                request.on_original(path) // with the right error
            });
        }
        self.prepare_parent(path)?;
        let stored = self.stored(path);
        if deleted && request.options & DIRECTORY_FILE == 0 {
            self.clear_deleted_folder(path);
        } else if deleted {
            // The folder still in the store keeps hiding what was deleted
            // from the original.
            let kept = attributes_of(&stored).is_some();
            self.unmark_deleted(path);
            if kept {
                let status = Request {
                    disposition: OPEN_IF,
                    ..request
                }
                .on(&stored);
                request.set_info(INFO_CREATED);
                return Ok(status);
            }
        }
        Ok(request.on(&stored))
    }

    /// Deletes `path`, or takes it back: the file goes when its last handle
    /// closes, and until then the app can change its mind. `set` applies it
    /// to the open file in the store.
    fn delete(
        &self,
        path: &[u16],
        in_store: bool,
        delete: bool,
        ignore_readonly: bool,
        set: impl Fn() -> NTSTATUS,
    ) -> Result<NTSTATUS, NTSTATUS> {
        let has_original = attributes_of(path).is_some();
        if !delete {
            let status = if in_store { set() } else { SUCCESS };
            if status >= 0 && has_original {
                self.unmark_deleted(path);
            }
            return Ok(status);
        }
        let stored = self.stored(path);
        let attributes = attributes_of(if in_store { &stored } else { path }).unwrap_or(0);
        if is_dir(attributes) {
            if self.list(path, None).iter().any(|e| !e.is_dots()) {
                return Ok(DIRECTORY_NOT_EMPTY);
            }
            if has_original {
                self.mark_deleted(path)?;
                return Ok(SUCCESS);
            }
            // Only marks are left in it.
            let marks = std::fs::read_dir(std_path(&stored));
            for mark in marks.into_iter().flatten().flatten() {
                let _ = std::fs::remove_file(mark.path());
            }
            return Ok(set());
        }
        if !in_store {
            if attributes & ATTR_READONLY != 0 && !ignore_readonly {
                return Ok(CANNOT_DELETE);
            }
            self.mark_deleted(path)?;
            // Copied since this handle was opened.
            if attributes_of(&stored).is_some() {
                let _ = std::fs::remove_file(std_path(&stored));
            }
            return Ok(SUCCESS);
        }
        if has_original {
            self.mark_deleted(path)?;
        }
        let status = set();
        if status < 0 && has_original {
            self.unmark_deleted(path);
        }
        Ok(status)
    }

    /// Renames an open file or folder to `to`. `set` renames it on disk,
    /// through its handle, to the path it is given.
    fn rename(
        &self,
        from: &Source,
        to: Vec<u16>,
        replace: bool,
        set: impl Fn(&[u16]) -> NTSTATUS,
    ) -> Result<NTSTATUS, NTSTATUS> {
        let source = from.place.as_ref().map(|p| &p.path[..]);
        let original = source.and_then(attributes_of);
        if original.is_some_and(is_dir) {
            // To its own name it would stay where it is.
            let stays = self
                .place(to)
                .is_some_and(|t| source.is_some_and(|s| same(s, &t.path)));
            return Ok(if stays { SUCCESS } else { NOT_SAME_DEVICE });
        }
        let folder = attributes_of(&from.path).is_some_and(is_dir);
        let target = match self.place(to.clone()) {
            None => to,
            Some(t) => {
                let t = t.path;
                self.prepare_parent(&t)?;
                if let Some(a) = self.attributes(&t)
                    && !source.is_some_and(|s| same(s, &t))
                {
                    if !replace {
                        return Ok(NAME_COLLISION);
                    }
                    if is_dir(a) || folder {
                        return Ok(ACCESS_DENIED);
                    }
                }
                if self.side(&t) == Side::Deleted {
                    if folder && attributes_of(&t).is_some_and(is_dir) {
                        // The original's files would show up in it.
                        return Ok(NOT_SAME_DEVICE);
                    }
                    self.clear_deleted_folder(&t);
                    if folder {
                        self.unmark_deleted(&t);
                    }
                }
                self.stored(&t)
            }
        };
        let Some(source) = source else {
            return Ok(set(&target));
        };
        if from.in_store {
            let status = set(&target);
            if status < 0 {
                return Ok(status);
            }
        } else {
            self.copy_up(source)?;
            let (from, to) = (win32_path(&self.stored(source)), win32_path(&target));
            if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), u32::from(replace)) } == 0 {
                return Err(status_of(&std::io::Error::last_os_error()));
            }
        }
        if original.is_some() {
            self.mark_deleted(source)?;
        }
        Ok(SUCCESS)
    }

    /// What `folder` holds as the instance sees it, sorted as NTFS does.
    fn list(&self, folder: &[u16], pattern: Option<&[u16]>) -> Vec<Entry> {
        let stored = self.stored(folder);
        let mark = utf16(DELETED);
        let marks = scan(&stored, Some(&utf16(&format!("*{DELETED}"))));
        let is_deleted = |name: &[u16]| {
            marks.iter().any(|m| {
                let split = m.name.len().saturating_sub(mark.len());
                same(&m.name[..split], name) && same(&m.name[split..], &mark)
            })
        };
        let is_vinks = |name: &[u16]| {
            let name = String::from_utf16_lossy(name).to_ascii_lowercase();
            name.ends_with(DELETED) || name.contains(COPYING)
        };
        let mut merged = BTreeMap::new();
        for (side, original) in [(folder, true), (&stored[..], false)] {
            for entry in scan(side, pattern) {
                let gone = (original || is_dir(entry.attributes())) && is_deleted(&entry.name);
                if !gone && !is_vinks(&entry.name) {
                    let key: Vec<u16> = entry.name.iter().map(|&c| upper(c)).collect();
                    merged.insert((!entry.is_dots(), key), entry);
                }
            }
        }
        merged.into_values().collect()
    }
}

/// An open file or folder about to be renamed.
struct Source {
    path: Vec<u16>,
    in_store: bool,
    place: Option<Place>,
}

/// One entry of a folder.
struct Entry {
    /// `FILE_ID_BOTH_DIR_INFORMATION` up to the name.
    fixed: [u8; Entry::NAME],
    name: Vec<u16>,
}

impl Entry {
    const NAME: usize = 104;

    fn attributes(&self) -> u32 {
        u32::from_le_bytes(self.fixed[56..60].try_into().unwrap_or_default())
    }

    fn is_dots(&self) -> bool {
        const DOT: u16 = b'.' as u16;
        matches!(self.name[..], [DOT] | [DOT, DOT])
    }

    /// The entry in the layout of an information class, up to the name.
    fn layout(&self, class: u32) -> Option<Vec<u8>> {
        let f = &self.fixed;
        let ea = &f[64..68];
        let short = &f[68..94]; // its length, padding and 12 characters
        let id = &f[96..104];
        let tag: &[u8] = if self.attributes() & ATTR_REPARSE_POINT != 0 {
            ea
        } else {
            &[0; 4]
        };
        let name_bytes = ((self.name.len() * 2) as u32).to_le_bytes();
        let mut out = f[..60].to_vec();
        out[..8].fill(0);
        out.extend(name_bytes);
        match class {
            1 => {}
            2 => out.extend(ea),
            3 => out.extend([ea, short].concat()),
            12 => {
                out.truncate(8);
                out.extend(name_bytes);
            }
            37 => out.extend([ea, short, &[0; 2], id].concat()),
            38 => out.extend([ea, &[0; 4], id].concat()),
            60 => out.extend([ea, tag, id, &[0; 8]].concat()),
            63 => out.extend([ea, tag, id, &[0; 8], short].concat()),
            _ => return None,
        }
        Some(out)
    }
}

/// The entries of one folder on disk that match `pattern`.
fn scan(folder: &[u16], pattern: Option<&[u16]>) -> Vec<Entry> {
    const LIST_DIRECTORY: DWORD = 0x1;
    const SHARE_ALL: u32 = 0x7;
    const ID_BOTH_DIR_INFORMATION: u32 = 37;
    let mut handle: HANDLE = std::ptr::null_mut();
    let mut io = IoStatus {
        status: 0,
        information: 0,
    };
    let create = original!(ORIG_CREATE, FnCreate);
    let status = with_path(None, folder, |a| unsafe {
        create(
            &mut handle,
            LIST_DIRECTORY | SYNCHRONIZE,
            a,
            &mut io,
            std::ptr::null(),
            0,
            SHARE_ALL,
            OPEN,
            DIRECTORY_FILE | SYNCHRONOUS_IO_NONALERT,
            std::ptr::null(),
            0,
        )
    });
    if status < 0 {
        return Vec::new();
    }
    let query = original!(ORIG_DIRECTORY, FnQueryDirectory);
    let pattern = pattern.map(|p| UnicodeString {
        length: (p.len() * 2) as u16,
        maximum_length: (p.len() * 2) as u16,
        buffer: p.as_ptr(),
    });
    let mut entries = Vec::new();
    let mut buf = vec![0u64; 8192]; // u64s, for the alignment of the entries
    loop {
        let status = unsafe {
            query(
                handle,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                &mut io,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
                ID_BOTH_DIR_INFORMATION,
                0,
                pattern.as_ref().map_or(std::ptr::null(), |p| p),
                0,
            )
        };
        if status != SUCCESS {
            break;
        }
        let filled = io.information.min(buf.len() * 8);
        // SAFETY: the kernel filled this much of the buffer.
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), filled) };
        let mut at = 0;
        while let Some(fixed) = bytes.get(at..at + Entry::NAME) {
            let number =
                |o: usize| u32::from_le_bytes(fixed[o..o + 4].try_into().unwrap_or_default());
            let (next, len) = (number(0) as usize, number(60) as usize);
            let name = at + Entry::NAME;
            let Some(name) = bytes.get(name..name + len) else {
                break;
            };
            entries.push(Entry {
                fixed: fixed.try_into().unwrap_or([0; Entry::NAME]),
                name: name
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes(*c))
                    .collect(),
            });
            if next == 0 {
                break;
            }
            at += next;
        }
    }
    unsafe { CloseHandle(handle) };
    entries
}

/// A listing an app is reading through an open folder.
enum Listing {
    /// The store has no such folder: the app reads the original directly.
    Original,
    Merged {
        entries: Vec<Entry>,
        next: usize,
    },
}

/// By handle, with the folder's path: the app may close the handle, and
/// another folder get the same value.
type Listings = BTreeMap<usize, (Vec<u16>, Listing)>;
static LISTINGS: Mutex<Listings> = Mutex::new(BTreeMap::new());

fn listings() -> MutexGuard<'static, Listings> {
    LISTINGS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Copies entries to the app's buffer. Returns the status and the bytes used.
fn fill(
    entries: &[Entry],
    next: &mut usize,
    out: &mut [u8],
    class: u32,
    single: bool,
) -> (NTSTATUS, usize) {
    if *next >= entries.len() {
        let none = entries.is_empty();
        return (if none { NO_SUCH_FILE } else { NO_MORE_FILES }, 0);
    }
    let (mut at, mut used) = (0, 0);
    let mut previous: Option<usize> = None;
    while let Some(entry) = entries.get(*next) {
        let Some(fixed) = entry.layout(class) else {
            return (INVALID_INFO_CLASS, 0);
        };
        let name: Vec<u8> = entry.name.iter().flat_map(|c| c.to_le_bytes()).collect();
        let name_at = at + fixed.len();
        let end = name_at + name.len();
        if end > out.len() {
            if previous.is_some() {
                break;
            }
            let Some(room) = out.len().checked_sub(name_at) else {
                return (INFO_LENGTH_MISMATCH, 0);
            };
            out[..name_at].copy_from_slice(&fixed);
            out[name_at..].copy_from_slice(&name[..room]);
            *next += 1;
            return (BUFFER_OVERFLOW, out.len());
        }
        if let Some(previous) = previous {
            out[previous..previous + 4].copy_from_slice(&((at - previous) as u32).to_le_bytes());
        }
        out[at..name_at].copy_from_slice(&fixed);
        out[name_at..end].copy_from_slice(&name);
        previous = Some(at);
        used = end;
        at = end.next_multiple_of(8);
        *next += 1;
        if single {
            break;
        }
    }
    (SUCCESS, used)
}

/// A folder query, from either of the functions for it.
struct Query {
    folder: HANDLE,
    event: HANDLE,
    io: *mut IoStatus,
    out: *mut c_void,
    len: u32,
    class: u32,
    single: bool,
    restart: bool,
    pattern: *const UnicodeString,
}

impl Query {
    /// Answers the query, or `None` if the original function should.
    unsafe fn answer(&self) -> Option<NTSTATUS> {
        let files = FILES.get()?;
        let _own = OwnCalls::begin()?;
        let path = files.place(path_of(self.folder)?)?.path;
        let key = self.folder as usize;
        let known = listings().get(&key).is_some_and(|(p, _)| same(p, &path));
        if self.restart || !known {
            let listing = if attributes_of(&files.stored(&path)).is_some() {
                let pattern = unsafe { self.pattern.as_ref() }
                    .filter(|p| !p.buffer.is_null() && p.length > 0)
                    .map(|p| unsafe {
                        std::slice::from_raw_parts(p.buffer, usize::from(p.length) / 2)
                    });
                Listing::Merged {
                    entries: files.list(&path, pattern),
                    next: 0,
                }
            } else {
                Listing::Original
            };
            listings().insert(key, (path, listing));
        }
        let mut all = listings();
        let (_, Listing::Merged { entries, next }) = all.get_mut(&key)? else {
            return None;
        };
        // SAFETY: the app's buffer, with its length.
        let out =
            unsafe { std::slice::from_raw_parts_mut(self.out.cast::<u8>(), self.len as usize) };
        let (status, used) = fill(entries, next, out, self.class, self.single);
        unsafe {
            if let Some(io) = self.io.as_mut() {
                io.status = status as u32 as usize;
                io.information = used;
            }
            if !self.event.is_null() {
                SetEvent(self.event);
            }
        }
        Some(status)
    }
}

unsafe extern "system" fn hook_create(
    handle: *mut HANDLE,
    access: DWORD,
    attributes: *const ObjectAttributes,
    io: *mut IoStatus,
    allocation: *const i64,
    file_attributes: u32,
    share: u32,
    disposition: u32,
    options: u32,
    ea: *const c_void,
    ea_length: u32,
) -> NTSTATUS {
    let answer = unsafe {
        redirect_open(attributes, options, |attributes| Request {
            handle,
            access,
            attributes,
            io,
            allocation,
            file_attributes,
            share,
            disposition,
            options,
            ea,
            ea_length,
        })
    };
    if let Some(status) = answer {
        return status;
    }
    let create = original!(ORIG_CREATE, FnCreate);
    unsafe {
        create(
            handle,
            access,
            attributes,
            io,
            allocation,
            file_attributes,
            share,
            disposition,
            options,
            ea,
            ea_length,
        )
    }
}

unsafe extern "system" fn hook_open(
    handle: *mut HANDLE,
    access: DWORD,
    attributes: *const ObjectAttributes,
    io: *mut IoStatus,
    share: u32,
    options: u32,
) -> NTSTATUS {
    let answer = unsafe {
        redirect_open(attributes, options, |attributes| Request {
            handle,
            access,
            attributes,
            io,
            allocation: std::ptr::null(),
            file_attributes: 0,
            share,
            disposition: OPEN,
            options,
            ea: std::ptr::null(),
            ea_length: 0,
        })
    };
    if let Some(status) = answer {
        return status;
    }
    let open = original!(ORIG_OPEN, FnOpen);
    unsafe { open(handle, access, attributes, io, share, options) }
}

unsafe fn redirect_open<'a>(
    attributes: *const ObjectAttributes,
    options: u32,
    request: impl FnOnce(&'a ObjectAttributes) -> Request<'a>,
) -> Option<NTSTATUS> {
    let files = FILES.get()?;
    if options & OPEN_BY_FILE_ID != 0 {
        return None;
    }
    let _own = OwnCalls::begin()?;
    let place = unsafe { files.named(attributes) }?;
    let request = request(unsafe { attributes.as_ref() }?);
    let status = files.open(&place, request).unwrap_or_else(|e| e);
    if status >= 0
        && let Some(handle) = unsafe { request.handle.as_ref() }
    {
        // A new handle starts a new listing.
        listings().remove(&(*handle as usize));
    }
    Some(status)
}

/// Answers a query about a path by asking about the instance's version of it.
unsafe fn redirect_query(
    attributes: *const ObjectAttributes,
    query: impl Fn(*const ObjectAttributes) -> NTSTATUS,
) -> Option<NTSTATUS> {
    let files = FILES.get()?;
    let _own = OwnCalls::begin()?;
    let Place { path, stream } = unsafe { files.named(attributes) }?;
    let side = match files.side(&path) {
        Side::Deleted => return Some(files.not_found(&path)),
        Side::Original => path.clone(),
        _ => files.stored(&path),
    };
    let status = with_path(
        unsafe { attributes.as_ref() },
        &[side, stream].concat(),
        query,
    );
    Some(match status {
        NAME_NOT_FOUND | PATH_NOT_FOUND => files.not_found(&path),
        status => status,
    })
}

macro_rules! query_hook {
    ($hook:ident, $orig:ident, $ty:ty $(, $arg:ident: $arg_ty:ty)*) => {
        unsafe extern "system" fn $hook(
            attributes: *const ObjectAttributes,
            $($arg: $arg_ty,)*
        ) -> NTSTATUS {
            let query = original!($orig, $ty);
            let ask = |a| unsafe { query(a, $($arg,)*) };
            unsafe { redirect_query(attributes, ask) }.unwrap_or_else(|| ask(attributes))
        }
    };
}

query_hook!(hook_attributes, ORIG_ATTRIBUTES, FnQueryAttributes, out: *mut c_void);
query_hook!(hook_full_attributes, ORIG_FULL_ATTRIBUTES, FnQueryAttributes, out: *mut c_void);
query_hook!(
    hook_by_name, ORIG_BY_NAME, FnQueryByName,
    io: *mut IoStatus, out: *mut c_void, len: u32, class: u32
);

unsafe extern "system" fn hook_delete(attributes: *const ObjectAttributes) -> NTSTATUS {
    let delete = original!(ORIG_DELETE, FnDelete);
    if let (Some(files), Some(_own)) = (FILES.get(), OwnCalls::begin())
        && let Some(place) = unsafe { files.named(attributes) }
    {
        let path = &place.path;
        let in_store = match files.side(path) {
            Side::Deleted => return files.not_found(path),
            Side::Original if attributes_of(path).is_none() => return files.not_found(path),
            side => side != Side::Original,
        };
        let on_stored = || {
            let attributes = unsafe { attributes.as_ref() };
            with_path(attributes, &files.stored(path), |a| unsafe { delete(a) })
        };
        return files
            .delete(path, in_store, true, false, on_stored)
            .unwrap_or_else(|e| e);
    }
    unsafe { delete(attributes) }
}

/// `FILE_INFORMATION_CLASS` values that name, link or delete a file.
const RENAME: u32 = 10;
const LINK: u32 = 11;
const DISPOSITION: u32 = 13;
const DISPOSITION_EX: u32 = 64;
const RENAME_EX: u32 = 65;
const LINK_EX: u32 = 72;

unsafe extern "system" fn hook_set_information(
    handle: HANDLE,
    io: *mut IoStatus,
    info: *const c_void,
    len: u32,
    class: u32,
) -> NTSTATUS {
    let names = [RENAME, RENAME_EX, LINK, LINK_EX].contains(&class);
    let deletes = [DISPOSITION, DISPOSITION_EX].contains(&class);
    let answer = if info.is_null() {
        None
    } else if names {
        unsafe { redirect_rename(handle, io, info.cast(), len, class) }
    } else if deletes {
        unsafe { redirect_disposition(handle, io, info.cast(), len, class) }
    } else {
        None
    };
    if let Some(status) = answer {
        if let Some(io) = unsafe { io.as_mut() } {
            io.status = status as u32 as usize;
            io.information = 0;
        }
        return status;
    }
    let set = original!(ORIG_SET_INFORMATION, FnSetInformation);
    unsafe { set(handle, io, info, len, class) }
}

fn source(files: &Files, handle: HANDLE) -> Option<Source> {
    let path = path_of(handle)?;
    Some(Source {
        in_store: inside(&path, &files.store).is_some(),
        place: files.place(path.clone()),
        path,
    })
}

unsafe fn redirect_disposition(
    handle: HANDLE,
    io: *mut IoStatus,
    info: *const u8,
    len: u32,
    class: u32,
) -> Option<NTSTATUS> {
    const IGNORE_READONLY: u32 = 0x10;
    let files = FILES.get()?;
    let _own = OwnCalls::begin()?;
    let set = original!(ORIG_SET_INFORMATION, FnSetInformation);
    let from = source(files, handle)?;
    let path = &from.place.as_ref()?.path;
    let flags = match (class, len) {
        (DISPOSITION, 1..) => u32::from(unsafe { *info }),
        (_, 4..) => unsafe { info.cast::<u32>().read_unaligned() },
        _ => return Some(INFO_LENGTH_MISMATCH),
    };
    let ignore_readonly = class == DISPOSITION_EX && flags & IGNORE_READONLY != 0;
    let status = files.delete(
        path,
        from.in_store,
        flags & 1 != 0,
        ignore_readonly,
        || unsafe { set(handle, io, info.cast(), len, class) },
    );
    Some(status.unwrap_or_else(|e| e))
}

unsafe fn redirect_rename(
    handle: HANDLE,
    io: *mut IoStatus,
    info: *const u8,
    len: u32,
    class: u32,
) -> Option<NTSTATUS> {
    // FILE_RENAME_INFORMATION: flags, root folder at 8, name length at 16.
    const NAME: usize = 20;
    let files = FILES.get()?;
    let _own = OwnCalls::begin()?;
    let set = original!(ORIG_SET_INFORMATION, FnSetInformation);
    if (len as usize) < NAME {
        return None;
    }
    // SAFETY: the app's buffer, with its length.
    let info = unsafe { std::slice::from_raw_parts(info, len as usize) };
    let flags = &info[..8];
    let root = usize::from_le_bytes(info[8..16].try_into().ok()?) as HANDLE;
    let name_len = u32::from_le_bytes(info[16..20].try_into().ok()?) as usize;
    let name: Vec<u16> = info
        .get(NAME..NAME + name_len)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    let from = source(files, handle)?;
    let to = if root.is_null() && !name.contains(&BACKSLASH) {
        // A new name in the same folder.
        let own = from.place.as_ref().map_or(&from.path, |p| &p.path);
        [parent(own), &[BACKSLASH], &name].concat()
    } else {
        dos_path(root, &name)?
    };
    if from.place.is_none() && files.place(to.clone()).is_none() {
        return None;
    }
    if matches!(class, LINK | LINK_EX) {
        return Some(NOT_SUPPORTED);
    }
    let rename = |target: &[u16]| {
        let name: Vec<u8> = r"\??\"
            .encode_utf16()
            .chain(target.iter().copied())
            .flat_map(u16::to_le_bytes)
            .collect();
        let name_len = (name.len() as u32).to_le_bytes();
        let mut bytes = [flags, &[0; 8], &name_len, &name].concat();
        bytes.resize(bytes.len().max(24).next_multiple_of(8), 0);
        // In u64s, for the alignment the kernel asks for.
        let new: Vec<u64> = bytes
            .as_chunks::<8>()
            .0
            .iter()
            .map(|c| u64::from_le_bytes(*c))
            .collect();
        unsafe { set(handle, io, new.as_ptr().cast(), bytes.len() as u32, class) }
    };
    let status = files.rename(&from, to, flags[0] & 1 != 0, rename);
    Some(status.unwrap_or_else(|e| e))
}

unsafe extern "system" fn hook_directory(
    folder: HANDLE,
    event: HANDLE,
    apc: *const c_void,
    context: *const c_void,
    io: *mut IoStatus,
    out: *mut c_void,
    len: u32,
    class: u32,
    single: u8,
    pattern: *const UnicodeString,
    restart: u8,
) -> NTSTATUS {
    let query = Query {
        folder,
        event,
        io,
        out,
        len,
        class,
        single: single != 0,
        restart: restart != 0,
        pattern,
    };
    if apc.is_null()
        && let Some(status) = unsafe { query.answer() }
    {
        return status;
    }
    let original = original!(ORIG_DIRECTORY, FnQueryDirectory);
    unsafe {
        original(
            folder, event, apc, context, io, out, len, class, single, pattern, restart,
        )
    }
}

unsafe extern "system" fn hook_directory_ex(
    folder: HANDLE,
    event: HANDLE,
    apc: *const c_void,
    context: *const c_void,
    io: *mut IoStatus,
    out: *mut c_void,
    len: u32,
    class: u32,
    flags: u32,
    pattern: *const UnicodeString,
) -> NTSTATUS {
    const RESTART_SCAN: u32 = 0x1;
    const RETURN_SINGLE_ENTRY: u32 = 0x2;
    let query = Query {
        folder,
        event,
        io,
        out,
        len,
        class,
        single: flags & RETURN_SINGLE_ENTRY != 0,
        restart: flags & RESTART_SCAN != 0,
        pattern,
    };
    if apc.is_null()
        && let Some(status) = unsafe { query.answer() }
    {
        return status;
    }
    let original = original!(ORIG_DIRECTORY_EX, FnQueryDirectoryEx);
    unsafe {
        original(
            folder, event, apc, context, io, out, len, class, flags, pattern,
        )
    }
}

/// The store's version of `path`, if the instance has its own.
pub fn own_version(path: &str) -> Option<String> {
    let files = FILES.get()?;
    let _own = OwnCalls::begin()?;
    let place = files.place(utf16(path))?;
    (files.side(&place.path) == Side::StoredFile)
        .then(|| String::from_utf16_lossy(&files.stored(&place.path)))
}

/// Whether this process has separated folders.
pub fn active() -> bool {
    FILES.get().is_some()
}

/// Reads the separated folders from the environment and installs the hooks.
/// Returns how many were installed, or `None` when nothing is separated or
/// they were installed before.
///
/// # Safety
///
/// Runs in `DllMain` too, so it must not load libraries or wait for threads.
pub unsafe fn install() -> Option<usize> {
    let store = std::env::var("VINK_INSTANCE_FILES").ok()?;
    let folders = std::env::var("VINK_INSTANCE_FOLDERS").ok()?;
    let folders: Vec<_> = folders
        .lines()
        .filter(|l| !l.is_empty())
        .map(Folder::parse)
        .collect();
    if store.is_empty() || folders.is_empty() {
        return None;
    }
    FILES
        .set(Files {
            store: utf16(&store),
            folders,
        })
        .ok()?;
    // In this order: the first ones are what the others call.
    let hooks: [(&std::ffi::CStr, usize, &AtomicUsize); 9] = [
        (
            c"NtQueryAttributesFile",
            hook_attributes as *const () as usize,
            &ORIG_ATTRIBUTES,
        ),
        (
            c"NtCreateFile",
            hook_create as *const () as usize,
            &ORIG_CREATE,
        ),
        (
            c"NtQueryDirectoryFile",
            hook_directory as *const () as usize,
            &ORIG_DIRECTORY,
        ),
        (
            c"NtQueryDirectoryFileEx",
            hook_directory_ex as *const () as usize,
            &ORIG_DIRECTORY_EX,
        ),
        (
            c"NtSetInformationFile",
            hook_set_information as *const () as usize,
            &ORIG_SET_INFORMATION,
        ),
        (c"NtOpenFile", hook_open as *const () as usize, &ORIG_OPEN),
        (
            c"NtQueryFullAttributesFile",
            hook_full_attributes as *const () as usize,
            &ORIG_FULL_ATTRIBUTES,
        ),
        (
            c"NtQueryInformationByName",
            hook_by_name as *const () as usize,
            &ORIG_BY_NAME,
        ),
        (
            c"NtDeleteFile",
            hook_delete as *const () as usize,
            &ORIG_DELETE,
        ),
    ];
    let ntdll = unsafe { GetModuleHandleA(c"ntdll.dll".as_ptr().cast()) };
    let mut installed = 0;
    for (name, detour, orig) in hooks {
        // SAFETY: each detour has the signature of the function it replaces.
        unsafe {
            let target = GetProcAddress(ntdll, name.as_ptr().cast());
            if let Some(trampoline) = install_inline_hook(target, detour) {
                orig.store(trampoline, Ordering::Release);
                installed += 1;
            }
        }
    }
    Some(installed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::path::Path;

    const ROOT: &str = "VINK_TEST_FILES_ROOT";

    /// What the app finds in `folder`, sorted.
    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn error(result: std::io::Result<impl Sized>) -> Option<i32> {
        result.err().and_then(|e| e.raw_os_error())
    }

    /// Every file under `folder` with what it holds.
    fn snapshot(folder: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut found = Vec::new();
        let mut folders = vec![folder.to_path_buf()];
        while let Some(f) = folders.pop() {
            for entry in fs::read_dir(f).unwrap().flatten() {
                if entry.path().is_dir() {
                    folders.push(entry.path());
                } else {
                    found.push((entry.path(), fs::read(entry.path()).unwrap()));
                }
            }
        }
        found.sort();
        found
    }

    /// Not a test on its own: the app, which the test below starts in an
    /// instance. It uses std's file functions, as any app would use Win32's.
    #[test]
    fn app_in_an_instance() {
        let Ok(root) = std::env::var(ROOT) else {
            return;
        };
        let root = PathBuf::from(root);
        let app = root.join("app");
        assert_eq!(unsafe { install() }, Some(9));

        // Reading changes nothing.
        assert_eq!(fs::read_to_string(app.join("config.ini")).unwrap(), "a=1");
        assert_eq!(names(&app), ["config.ini", "data", "old.txt", "state.bin"]);

        // Writing at once, in part, and at the end.
        fs::write(app.join("config.ini"), "a=2").unwrap();
        assert_eq!(fs::read_to_string(app.join("CONFIG.INI")).unwrap(), "a=2");
        let mut state = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(app.join("state.bin"))
            .unwrap();
        state.write_all(b"XY").unwrap();
        state.seek(SeekFrom::Start(0)).unwrap();
        let mut text = String::new();
        state.read_to_string(&mut text).unwrap();
        assert_eq!(text, "XY23456789");
        drop(state);
        let log = app.join("data").join("app.log");
        let mut append = fs::OpenOptions::new().append(true).open(&log).unwrap();
        append.write_all(b"second\n").unwrap();
        drop(append);
        assert_eq!(fs::read_to_string(&log).unwrap(), "first\nsecond\n");

        // New files and folders, also relative to the current folder.
        std::env::set_current_dir(&app).unwrap();
        fs::create_dir("saves").unwrap();
        fs::write(r"saves\slot1", "save").unwrap();
        assert_eq!(fs::read(app.join(r"saves\slot1")).unwrap(), b"save");
        assert_eq!(names(Path::new("saves")), ["slot1"]);
        assert_eq!(error(fs::create_dir("data")), Some(183), "it exists");
        assert_eq!(error(fs::write(r"missing\x", "")), Some(3), "no folder");
        assert_eq!(error(fs::read(r"missing\x")), Some(3));
        assert_eq!(error(fs::read(r"saves\x")), Some(2));
        assert_eq!(error(fs::metadata(r"saves\x")), Some(2));
        assert_eq!(
            error(
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open("old.txt")
            ),
            Some(80)
        );

        // Deleting, and creating again.
        fs::remove_file("old.txt").unwrap();
        assert!(!Path::new("old.txt").exists());
        assert_eq!(error(fs::read("old.txt")), Some(2));
        assert_eq!(error(fs::remove_file("old.txt")), Some(2));
        assert_eq!(names(&app), ["config.ini", "data", "saves", "state.bin"]);
        fs::write("old.txt", "new").unwrap();
        assert_eq!(fs::read_to_string("old.txt").unwrap(), "new");
        fs::remove_file("old.txt").unwrap();
        assert!(!Path::new("old.txt").exists(), "the original stays hidden");

        // Renaming: the usual way to save a file safely, and an original.
        fs::write("config.tmp", "a=3").unwrap();
        fs::rename("config.tmp", "config.ini").unwrap();
        assert_eq!(fs::read_to_string("config.ini").unwrap(), "a=3");
        fs::rename(r"data\level.dat", r"data\level.bak").unwrap();
        assert_eq!(fs::read_to_string(r"data\level.bak").unwrap(), "level");
        assert_eq!(names(Path::new("data")), ["app.log", "level.bak", "sub"]);
        assert_eq!(error(fs::rename("data", "data2")), Some(17), "copy it");
        fs::rename("data", "DATA").unwrap();
        fs::rename("saves", "saves2").unwrap();
        assert_eq!(names(Path::new("saves2")), ["slot1"]);
        assert!(!Path::new("saves").exists());

        // A folder goes with everything in it, and comes back empty.
        fs::remove_dir_all("data").unwrap();
        assert!(!Path::new("data").exists());
        assert_eq!(error(fs::read(r"data\sub\deep.txt")), Some(3));
        fs::create_dir("data").unwrap();
        assert_eq!(names(Path::new("data")), [""; 0]);
        assert!(!Path::new(r"data\app.log").exists());
        fs::create_dir(r"data\sub").unwrap();
        assert_eq!(names(Path::new(r"data\sub")), [""; 0]);

        // Outside the folder, nothing is separated.
        assert_eq!(names(&root), ["app", "outside.txt", "store"]);
        fs::write(root.join("outside.txt"), "changed").unwrap();
        fs::rename("state.bin", root.join("moved.bin")).unwrap();
        assert_eq!(fs::read(root.join("moved.bin")).unwrap(), b"XY23456789");
        fs::rename(root.join("moved.bin"), "back.bin").unwrap();
        assert_eq!(names(&app), ["back.bin", "config.ini", "data", "saves2"]);
        assert_eq!(error(fs::hard_link("config.ini", "link")), Some(50));
    }

    #[test]
    fn an_instance_never_changes_the_original() {
        let root = std::env::temp_dir().join(format!("vink_files_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let app = root.join("app");
        let store = root.join("store");
        fs::create_dir_all(app.join(r"data\sub")).unwrap();
        for (name, text) in [
            ("config.ini", "a=1"),
            ("old.txt", "old"),
            ("state.bin", "0123456789"),
            (r"data\app.log", "first\n"),
            (r"data\level.dat", "level"),
            (r"data\sub\deep.txt", "deep"),
        ] {
            fs::write(app.join(name), text).unwrap();
        }
        fs::write(root.join("outside.txt"), "outside").unwrap();
        // As the agent does: the folder exists in the store from the start.
        let path = app.to_str().unwrap();
        let drive = &path[..1];
        fs::create_dir_all(store.join(drive).join(&path[3..])).unwrap();
        let before = snapshot(&app);

        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "files::tests::app_in_an_instance", "--nocapture"])
            .env(ROOT, &root)
            .env("VINK_INSTANCE_FILES", &store)
            .env("VINK_INSTANCE_FOLDERS", path)
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        assert!(snapshot(&app) == before, "the original changed");
        assert_eq!(fs::read(root.join("outside.txt")).unwrap(), b"changed");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn paths_map_to_the_store_and_back() {
        let files = Files {
            store: utf16(r"C:\Store\b"),
            folders: [r"D:\Game", r"C:\Users\me\Saves|E:\Cloud\Saves"]
                .map(Folder::parse)
                .into(),
        };
        let place = |p: &str| {
            files.place(utf16(p)).map(|p| {
                let text = |t: &[u16]| String::from_utf16(t).unwrap();
                (text(&p.path), text(&p.stream))
            })
        };
        let path = |p: &str| Some((p.to_string(), String::new()));
        assert_eq!(place(r"d:\GAME\a.txt"), path(r"d:\GAME\a.txt"));
        assert_eq!(place(r"D:\Game"), path(r"D:\Game"));
        assert_eq!(place(r"D:\Games\a.txt"), None);
        assert_eq!(place(r"D:\"), None);
        assert_eq!(place(r"C:\store\B\D\Game\a.txt"), path(r"D:\Game\a.txt"));
        assert_eq!(place(r"C:\Store\b"), None);
        assert_eq!(place(r"C:\Store\b\.vink-instance.json"), None);
        // Multi-character subfolders under the store (such as `{instance_dir}`
        // at `<store>\data`) are never mistaken for mirrored drive letters.
        assert_eq!(place(r"C:\Store\b\data\user\cfg.ini"), None);
        let under_separated = Files {
            store: utf16(r"C:\Users\me\AppData\Local\vink\instances\game-01234567\b"),
            folders: [r"C:\Users\me\AppData\Local"].map(Folder::parse).into(),
        };
        assert!(
            under_separated
                .place(utf16(
                    r"C:\Users\me\AppData\Local\vink\instances\game-01234567\b\data\user\cfg.ini"
                ))
                .is_none()
        );
        assert_eq!(place(r"E:\Cloud\Saves\1"), path(r"C:\Users\me\Saves\1"));
        assert_eq!(
            place(r"D:\Game\a.txt:Zone.Identifier"),
            Some((r"D:\Game\a.txt".into(), ":Zone.Identifier".into()))
        );
        assert_eq!(
            String::from_utf16(&files.stored(&utf16(r"D:\Game\a.txt"))).unwrap(),
            r"C:\Store\b\D\Game\a.txt"
        );
    }

    #[test]
    fn listings_fit_the_apps_buffer() {
        let entry = |name: &str| Entry {
            fixed: [0; Entry::NAME],
            name: utf16(name),
        };
        let entries = [entry("one"), entry("second"), entry("3")];
        let mut next = 0;
        let mut out = [0u8; 64 + 6 + 2 + 64 + 12];
        // Two fit, and the third comes with the next query.
        assert_eq!(
            fill(&entries, &mut next, &mut out, 1, false),
            (SUCCESS, 148)
        );
        assert_eq!(u32::from_le_bytes(out[..4].try_into().unwrap()), 72);
        assert_eq!(u32::from_le_bytes(out[72..76].try_into().unwrap()), 0);
        assert_eq!(out[60], 6);
        assert_eq!(out[72 + 60], 12);
        assert_eq!(fill(&entries, &mut next, &mut out, 1, false), (SUCCESS, 66));
        assert_eq!(
            fill(&entries, &mut next, &mut out, 1, false),
            (NO_MORE_FILES, 0)
        );
        assert_eq!(fill(&[], &mut 0, &mut out, 1, false), (NO_SUCH_FILE, 0));
        // One at a time, if the app asks so.
        assert_eq!(fill(&entries, &mut 0, &mut out, 12, true), (SUCCESS, 18));
        // Not even the first name fits.
        let small = &mut out[..68];
        assert_eq!(
            fill(&entries, &mut 0, small, 1, false),
            (BUFFER_OVERFLOW, 68)
        );
        assert_eq!(
            fill(&entries, &mut 0, &mut out, 99, false),
            (INVALID_INFO_CLASS, 0)
        );
        for (class, size) in [
            (1, 64),
            (2, 68),
            (3, 94),
            (12, 12),
            (37, 104),
            (38, 80),
            (60, 88),
            (63, 114),
        ] {
            assert_eq!(
                entries[0].layout(class).unwrap().len(),
                size,
                "class {class}"
            );
        }
    }
}
