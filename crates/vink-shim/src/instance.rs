//! Lets a second copy of an app start next to the first.
//!
//! Apps that allow only one copy look for the other one in two ways, and
//! both are answered per instance here:
//!
//! - **A named object**, usually a mutex. The names the launch lists get the
//!   instance's name appended, so each instance has its own. Every Win32
//!   variant ends in the `Nt*` functions hooked here. Other names are left
//!   alone: renaming all of them would cut the app off from Steam, the GPU
//!   driver and Windows itself.
//! - **A window**, found with `FindWindow`. Windows of other copies of the
//!   same executable are skipped, unless they belong to this instance.
//!   A copy outside any instance skips the windows of every instance.
//!
//! The agent passes the instance in the environment, which child processes
//! inherit along with the shim.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::hook::install_inline_hook;
use crate::{BOOL, DWORD, GetModuleHandleA, GetProcAddress, HANDLE, LPCSTR, LPCWSTR, LoadLibraryA};

pub type NTSTATUS = i32;

const PROCESS_QUERY_LIMITED_INFORMATION: DWORD = 0x1000;
const SYNCHRONIZE: DWORD = 0x0010_0000;
const ERROR_ACCESS_DENIED: DWORD = 5;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct UnicodeString {
    pub length: u16,
    pub maximum_length: u16,
    pub buffer: *const u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ObjectAttributes {
    pub length: u32,
    pub root_directory: HANDLE,
    pub object_name: *const UnicodeString,
    pub attributes: u32,
    pub security_descriptor: *const c_void,
    pub security_quality_of_service: *const c_void,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcessId() -> DWORD;
    fn OpenProcess(access: DWORD, inherit: BOOL, pid: DWORD) -> HANDLE;
    fn CloseHandle(handle: HANDLE) -> BOOL;
    fn QueryFullProcessImageNameW(
        process: HANDLE,
        flags: DWORD,
        name: *mut u16,
        size: *mut DWORD,
    ) -> BOOL;
    fn GetLastError() -> DWORD;
    fn CreateEventW(security: *const c_void, manual: BOOL, set: BOOL, name: LPCWSTR) -> HANDLE;
    fn OpenEventW(access: DWORD, inherit: BOOL, name: LPCWSTR) -> HANDLE;
}

struct Instance {
    /// `None` for a copy launched without an instance.
    name: Option<String>,
    /// Object names to rename, lowercase; `*` matches any text.
    objects: Vec<Vec<u16>>,
    /// This process's executable, without its folder.
    exe: String,
}

static INSTANCE: OnceLock<Instance> = OnceLock::new();

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn lower(c: u16) -> u16 {
    match u8::try_from(c) {
        Ok(b) => u16::from(b.to_ascii_lowercase()),
        Err(_) => c,
    }
}

/// Whether `name` matches `pattern` (lowercase), where `*` is any text.
fn matches(pattern: &[u16], name: &[u16]) -> bool {
    const STAR: u16 = b'*' as u16;
    let (mut p, mut n) = (0, 0);
    let mut retry: Option<(usize, usize)> = None;
    while n < name.len() {
        if pattern.get(p) == Some(&STAR) {
            retry = Some((p + 1, n));
            p += 1;
        } else if pattern.get(p) == Some(&lower(name[n])) {
            p += 1;
            n += 1;
        } else if let Some((after_star, from)) = retry {
            retry = Some((after_star, from + 1));
            p = after_star;
            n = from + 1;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == STAR)
}

impl Instance {
    /// The instance's own version of an object name, or `None` to keep it.
    fn rename(&self, name: &[u16]) -> Option<Vec<u16>> {
        // Without its namespace: `Local\`, `Global\` or `Session\<n>\`.
        let start = name
            .iter()
            .rposition(|&c| c == u16::from(b'\\'))
            .map_or(0, |i| i + 1);
        let own = &name[start..];
        // vink's own objects keep their names, whatever the patterns say.
        let vinks = "vink-".encode_utf16().eq(own.iter().copied().take(5));
        if own.is_empty() || vinks || !self.objects.iter().any(|p| matches(p, own)) {
            return None;
        }
        let suffix = format!(".vink-{}", self.name.as_ref()?);
        Some(name.iter().copied().chain(suffix.encode_utf16()).collect())
    }
}

/// Calls `original` with the object's name changed for this instance.
///
/// # Safety
///
/// `attributes` is what the app passed to the hooked function.
unsafe fn with_own_name(
    attributes: *const ObjectAttributes,
    original: impl FnOnce(*const ObjectAttributes) -> NTSTATUS,
) -> NTSTATUS {
    let renamed = unsafe {
        attributes
            .as_ref()
            .and_then(|a| a.object_name.as_ref())
            .filter(|n| !n.buffer.is_null() && n.length > 0)
            .and_then(|n| {
                let name = std::slice::from_raw_parts(n.buffer, usize::from(n.length) / 2);
                INSTANCE.get()?.rename(name)
            })
            .filter(|name| name.len() * 2 <= usize::from(u16::MAX))
    };
    let Some(name) = renamed else {
        return original(attributes);
    };
    let bytes = (name.len() * 2) as u16;
    let name = UnicodeString {
        length: bytes,
        maximum_length: bytes,
        buffer: name.as_ptr(),
    };
    // SAFETY: not null, or there would be no name.
    let mut own = unsafe { *attributes };
    own.object_name = &name;
    original(&own)
}

/// A hook on an `Nt*` function whose third argument names the object.
macro_rules! named_object_hook {
    ($orig:ident, $hook:ident $(, $arg:ident: $ty:ty)*) => {
        static $orig: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn $hook(
            handle: *mut HANDLE,
            access: DWORD,
            attributes: *const ObjectAttributes,
            $($arg: $ty,)*
        ) -> NTSTATUS {
            type Original = unsafe extern "system" fn(
                *mut HANDLE, DWORD, *const ObjectAttributes, $($ty,)*
            ) -> NTSTATUS;
            let original = wait_for(&$orig);
            // SAFETY: the trampoline of the function this hook replaced.
            unsafe {
                let original: Original = std::mem::transmute(original);
                with_own_name(attributes, |a| original(handle, access, a, $($arg,)*))
            }
        }
    };
}

/// The trampoline of a hook. Another thread can enter the hook between its
/// installation and the store that follows it.
pub fn wait_for(original: &AtomicUsize) -> usize {
    loop {
        match original.load(Ordering::Acquire) {
            0 => std::hint::spin_loop(),
            address => return address,
        }
    }
}

named_object_hook!(CREATE_MUTANT, hook_create_mutant, owned: u8);
named_object_hook!(OPEN_MUTANT, hook_open_mutant);
named_object_hook!(CREATE_EVENT, hook_create_event, kind: u32, set: u8);
named_object_hook!(OPEN_EVENT, hook_open_event);
named_object_hook!(CREATE_SEMAPHORE, hook_create_semaphore, count: i32, max: i32);
named_object_hook!(OPEN_SEMAPHORE, hook_open_semaphore);
named_object_hook!(
    CREATE_SECTION, hook_create_section,
    size: *const i64, protect: u32, kind: u32, file: HANDLE
);
named_object_hook!(OPEN_SECTION, hook_open_section);

/// The event that says process `pid` belongs to instance `name`, or to any
/// instance without a name.
fn marker(name: Option<&str>, pid: DWORD) -> Vec<u16> {
    wide(&match name {
        Some(name) => format!(r"Local\vink-instance-{name}-{pid}"),
        None => format!(r"Local\vink-instanced-{pid}"),
    })
}

/// Whether the process that creates this marker is running.
fn marked(marker: &[u16]) -> bool {
    // SAFETY: the name ends in a zero, and the handle is closed once.
    unsafe {
        let event = OpenEventW(SYNCHRONIZE, 0, marker.as_ptr());
        if event.is_null() {
            // It exists, but an elevated copy made it.
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        CloseHandle(event);
        true
    }
}

/// File name of a process's executable.
fn exe_of(pid: DWORD) -> Option<String> {
    exe_path(pid)?.rsplit('\\').next().map(str::to_string)
}

/// Path of a process's executable.
pub fn exe_path(pid: DWORD) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as DWORD;
    // SAFETY: `len` is the buffer's size, and the handle is closed once.
    let ok = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let ok = QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(process);
        ok
    };
    if ok == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

/// Whether `pid` is a copy of this app that this one must not find.
fn is_other_copy(pid: DWORD) -> bool {
    let Some(me) = INSTANCE.get() else {
        return false;
    };
    if pid == unsafe { GetCurrentProcessId() }
        || !exe_of(pid).is_some_and(|exe| exe.eq_ignore_ascii_case(&me.exe))
    {
        return false;
    }
    let same = marked(&marker(me.name.as_deref(), pid));
    if me.name.is_some() { !same } else { same }
}

type FnGetWindowThreadProcessId = unsafe extern "system" fn(HANDLE, *mut DWORD) -> DWORD;
static GET_WINDOW_PID: AtomicUsize = AtomicUsize::new(0);

fn hidden(window: HANDLE) -> bool {
    let address = GET_WINDOW_PID.load(Ordering::Acquire);
    if address == 0 {
        return false;
    }
    let mut pid = 0;
    // SAFETY: the address of user32's GetWindowThreadProcessId.
    unsafe {
        let get: FnGetWindowThreadProcessId = std::mem::transmute(address);
        get(window, &mut pid);
    }
    pid != 0 && is_other_copy(pid)
}

/// The `FindWindow` and `FindWindowEx` hooks for one character type. A hidden
/// window is skipped by searching on from it, so a visible one behind it is
/// still found.
macro_rules! find_window_hooks {
    ($text:ty, $find:ident, $hook_find:ident, $find_ex:ident, $hook_find_ex:ident) => {
        static $find: AtomicUsize = AtomicUsize::new(0);
        static $find_ex: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "system" fn $hook_find_ex(
            parent: HANDLE,
            after: HANDLE,
            class: $text,
            title: $text,
        ) -> HANDLE {
            type Original = unsafe extern "system" fn(HANDLE, HANDLE, $text, $text) -> HANDLE;
            let original = wait_for(&$find_ex);
            // SAFETY: the trampoline of the function this hook replaced.
            unsafe {
                let original: Original = std::mem::transmute(original);
                let mut window = original(parent, after, class, title);
                while !window.is_null() && hidden(window) {
                    window = original(parent, window, class, title);
                }
                window
            }
        }

        unsafe extern "system" fn $hook_find(class: $text, title: $text) -> HANDLE {
            type Original = unsafe extern "system" fn($text, $text) -> HANDLE;
            let original = wait_for(&$find);
            // SAFETY: as above.
            unsafe {
                let original: Original = std::mem::transmute(original);
                let window = original(class, title);
                if window.is_null() || !hidden(window) {
                    return window;
                }
                $hook_find_ex(std::ptr::null_mut(), window, class, title)
            }
        }
    };
}

find_window_hooks!(
    LPCSTR,
    FIND_A,
    hook_find_window_a,
    FIND_EX_A,
    hook_find_window_ex_a
);
find_window_hooks!(
    LPCWSTR,
    FIND_W,
    hook_find_window_w,
    FIND_EX_W,
    hook_find_window_ex_w
);

/// Reads the instance from the environment and installs the hooks. Returns
/// how many were installed, or `None` when they already were.
///
/// # Safety
///
/// Must run outside the loader lock, before the app's own code.
pub unsafe fn install() -> Option<usize> {
    let name = std::env::var("VINK_INSTANCE")
        .ok()
        .filter(|n| !n.is_empty());
    let pid = unsafe { GetCurrentProcessId() };
    let instance = Instance {
        objects: std::env::var("VINK_INSTANCE_OBJECTS")
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| l.encode_utf16().map(lower).collect())
            .collect(),
        exe: exe_of(pid).unwrap_or_default(),
        name,
    };
    if let Some(name) = &instance.name {
        // Kept open on purpose: they mark this process until it exits.
        for marker in [marker(Some(name), pid), marker(None, pid)] {
            unsafe { CreateEventW(std::ptr::null(), 1, 0, marker.as_ptr()) };
        }
    }
    let renames = instance.name.is_some() && !instance.objects.is_empty();
    if INSTANCE.set(instance).is_err() {
        return None; // already installed
    }

    let mut installed = 0;
    let mut hook = |module: HANDLE, name: &std::ffi::CStr, detour: usize, orig: &AtomicUsize| {
        // SAFETY: each detour has the signature of the function it replaces.
        unsafe {
            let target = GetProcAddress(module, name.as_ptr().cast());
            if let Some(trampoline) = install_inline_hook(target, detour) {
                orig.store(trampoline, Ordering::Release);
                installed += 1;
            }
        }
    };
    if renames {
        let ntdll = unsafe { GetModuleHandleA(c"ntdll.dll".as_ptr().cast()) };
        hook(
            ntdll,
            c"NtCreateMutant",
            hook_create_mutant as *const () as usize,
            &CREATE_MUTANT,
        );
        hook(
            ntdll,
            c"NtOpenMutant",
            hook_open_mutant as *const () as usize,
            &OPEN_MUTANT,
        );
        hook(
            ntdll,
            c"NtCreateEvent",
            hook_create_event as *const () as usize,
            &CREATE_EVENT,
        );
        hook(
            ntdll,
            c"NtOpenEvent",
            hook_open_event as *const () as usize,
            &OPEN_EVENT,
        );
        hook(
            ntdll,
            c"NtCreateSemaphore",
            hook_create_semaphore as *const () as usize,
            &CREATE_SEMAPHORE,
        );
        hook(
            ntdll,
            c"NtOpenSemaphore",
            hook_open_semaphore as *const () as usize,
            &OPEN_SEMAPHORE,
        );
        hook(
            ntdll,
            c"NtCreateSection",
            hook_create_section as *const () as usize,
            &CREATE_SECTION,
        );
        hook(
            ntdll,
            c"NtOpenSection",
            hook_open_section as *const () as usize,
            &OPEN_SECTION,
        );
    }
    let user32 = unsafe { LoadLibraryA(c"user32.dll".as_ptr().cast()) };
    if !user32.is_null() {
        let get_pid =
            unsafe { GetProcAddress(user32, c"GetWindowThreadProcessId".as_ptr().cast()) };
        GET_WINDOW_PID.store(get_pid as usize, Ordering::Release);
        hook(
            user32,
            c"FindWindowExA",
            hook_find_window_ex_a as *const () as usize,
            &FIND_EX_A,
        );
        hook(
            user32,
            c"FindWindowExW",
            hook_find_window_ex_w as *const () as usize,
            &FIND_EX_W,
        );
        hook(
            user32,
            c"FindWindowA",
            hook_find_window_a as *const () as usize,
            &FIND_A,
        );
        hook(
            user32,
            c"FindWindowW",
            hook_find_window_w as *const () as usize,
            &FIND_W,
        );
    }
    Some(installed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instance(objects: &[&str]) -> Instance {
        Instance {
            name: Some("b".into()),
            objects: objects
                .iter()
                .map(|o| o.encode_utf16().map(lower).collect())
                .collect(),
            exe: "game.exe".into(),
        }
    }

    fn renamed(i: &Instance, name: &str) -> Option<String> {
        let name: Vec<u16> = name.encode_utf16().collect();
        i.rename(&name).map(|n| String::from_utf16(&n).unwrap())
    }

    #[test]
    fn only_listed_names_change_in_any_namespace() {
        let i = instance(&["Football Life 2027 Boot", "CrytekApplication*"]);
        assert_eq!(
            renamed(&i, r"Local\Football Life 2027 Boot").as_deref(),
            Some(r"Local\Football Life 2027 Boot.vink-b")
        );
        assert_eq!(
            renamed(&i, "football life 2027 boot").as_deref(),
            Some("football life 2027 boot.vink-b")
        );
        assert_eq!(
            renamed(&i, r"Global\CrytekApplicationKingdomCome(0)").as_deref(),
            Some(r"Global\CrytekApplicationKingdomCome(0).vink-b")
        );
        for kept in [
            r"Local\Steam3Master_SharedMemFile",
            "Football Life 2027 Boot 2",
            r"Football Life 2027 Boot\other",
            r"Local\",
        ] {
            assert_eq!(renamed(&i, kept), None, "{kept}");
        }
    }

    #[test]
    fn vinks_own_objects_are_never_renamed() {
        let i = instance(&["*"]);
        assert!(renamed(&i, r"Local\anything").is_some());
        assert_eq!(renamed(&i, r"Local\vink-instance-b-42"), None);
        assert_eq!(renamed(&i, r"Local\vink-instanced-42"), None);
        assert_eq!(renamed(&i, r"Local\vink-xinput-42"), None);
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateMutexA(security: *const c_void, owned: BOOL, name: LPCSTR) -> HANDLE;
        fn CreateMutexW(security: *const c_void, owned: BOOL, name: LPCWSTR) -> HANDLE;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn FindWindowA(class: LPCSTR, title: LPCSTR) -> HANDLE;
        fn FindWindowW(class: LPCWSTR, title: LPCWSTR) -> HANDLE;
        fn CreateWindowExW(
            ex_style: DWORD,
            class: LPCWSTR,
            title: LPCWSTR,
            style: DWORD,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: HANDLE,
            menu: HANDLE,
            module: HANDLE,
            param: *const c_void,
        ) -> HANDLE;
    }

    const ERROR_ALREADY_EXISTS: DWORD = 183;
    /// Names the first copy's objects, for the second copy of this binary.
    const FIRST_COPY: &str = "VINK_TEST_FIRST_COPY";
    /// The same for a copy without an instance.
    const PLAIN_COPY: &str = "VINK_TEST_PLAIN_COPY";
    /// Set when that copy must see the first one's window.
    const PLAIN_SEES: &str = "VINK_TEST_PLAIN_SEES";

    /// Creates a mutex, as an app does to find out whether it is the first.
    fn first(name: &str) -> bool {
        unsafe {
            assert!(!CreateMutexW(std::ptr::null(), 0, wide(name).as_ptr()).is_null());
            GetLastError() != ERROR_ALREADY_EXISTS
        }
    }

    /// Opens a window with this title, which stays until the test ends.
    fn window(title: &str) {
        let (class, title) = (wide("Static"), wide(title));
        let null = std::ptr::null_mut();
        let window = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                0,
                0,
                0,
                1,
                1,
                null,
                null,
                null,
                null,
            )
        };
        assert!(!window.is_null());
    }

    fn finds(title: &str) -> (bool, bool) {
        let ansi = std::ffi::CString::new(title).unwrap();
        unsafe {
            (
                !FindWindowA(std::ptr::null(), ansi.as_ptr().cast()).is_null(),
                !FindWindowW(std::ptr::null(), wide(title).as_ptr()).is_null(),
            )
        }
    }

    /// Not a test on its own: the second copy of the app, which the test
    /// below starts in an instance.
    #[test]
    fn second_copy() {
        let Ok(name) = std::env::var(FIRST_COPY) else {
            return;
        };
        let other = format!("{name}_other");
        assert_eq!(finds(&name), (true, true), "the first copy's window");
        assert_eq!(unsafe { install() }, Some(12));

        assert!(first(&name), "a listed name belongs to the instance");
        assert!(!first(&name), "and is shared inside it");
        let ansi = std::ffi::CString::new(name.as_str()).unwrap();
        unsafe {
            CreateMutexA(std::ptr::null(), 0, ansi.as_ptr().cast());
            assert_eq!(GetLastError(), ERROR_ALREADY_EXISTS, "in its ANSI form too");
        }
        assert!(!first(&other), "other names are the system's");
        assert_eq!(finds(&name), (false, false), "its window is hidden");
    }

    /// The copy without an instance, which the test below starts.
    #[test]
    fn plain_copy() {
        let Ok(name) = std::env::var(PLAIN_COPY) else {
            return;
        };
        let window = format!("{name}_window");
        assert_eq!(finds(&window), (true, true), "the first copy's window");
        assert_eq!(unsafe { install() }, Some(4), "only the window hooks");
        assert!(!first(&name), "objects keep their names");
        let seen = std::env::var(PLAIN_SEES).is_ok();
        assert_eq!(finds(&window), (seen, seen), "only instances are hidden");
    }

    /// Other copies of the app are visible to one without an instance, as
    /// always, but those in an instance are not.
    #[test]
    fn a_copy_without_an_instance_does_not_see_the_instances() {
        let name = format!("vink_test_plain_{}", std::process::id());
        assert!(first(&name));
        window(&format!("{name}_window"));
        let copy = |sees: bool| {
            let mut copy = std::process::Command::new(std::env::current_exe().unwrap());
            copy.args(["--exact", "instance::tests::plain_copy", "--nocapture"])
                .env(PLAIN_COPY, &name)
                .env_remove("VINK_INSTANCE");
            if sees {
                copy.env(PLAIN_SEES, "1");
            }
            let out = copy.output().unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        copy(true);
        let pid = std::process::id();
        let mark = unsafe { CreateEventW(std::ptr::null(), 1, 0, marker(None, pid).as_ptr()) };
        assert!(!mark.is_null());
        copy(false);
        unsafe { CloseHandle(mark) };
    }

    #[test]
    fn a_second_copy_does_not_see_the_first() {
        let name = format!("vink_test_copy_{}", std::process::id());
        assert!(first(&name));
        assert!(first(&format!("{name}_other")));
        window(&name);
        let second = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "instance::tests::second_copy", "--nocapture"])
            .env(FIRST_COPY, &name)
            .env("VINK_INSTANCE", "b")
            .env("VINK_INSTANCE_OBJECTS", &name)
            .output()
            .unwrap();
        assert!(
            second.status.success(),
            "{}",
            String::from_utf8_lossy(&second.stderr)
        );
    }

    #[test]
    fn stars_match_any_text() {
        let m = |p: &str, n: &str| {
            let p: Vec<u16> = p.encode_utf16().collect();
            let n: Vec<u16> = n.encode_utf16().collect();
            matches(&p, &n)
        };
        assert!(m("*", "anything") && m("a*c", "ABBBC") && m("a*b*c", "a1b2bc"));
        assert!(m("abc*", "abc") && !m("a*c", "abcd") && !m("", "a") && m("", ""));
    }
}
