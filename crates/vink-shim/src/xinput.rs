//! Virtual XInput controller hooks backed by per-process shared memory
//! (`Local\vink-xinput-<pid>`).
//!
//! Covers `xinput1_4.dll`, `xinput1_3.dll`, and `xinput9_1_0.dll` — both
//! statically linked at launch and dynamically loaded later via `LoadLibraryExW`.
//! Each slot uses a lock-free sequence lock so the target game never blocks
//! while polling `XInputGetState` / `XInputGetStateEx` (ordinal 100).

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{
    AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering, fence,
};

use crate::hook::install_inline_hook;
use crate::shim_log;

type BOOL = i32;
type DWORD = u32;
type HANDLE = *mut c_void;
type HMODULE = *mut c_void;
type LPVOID = *mut c_void;
type LPCSTR = *const u8;
type LPCWSTR = *const u16;

const FILE_MAP_READ: DWORD = 0x0004;
const FILE_MAP_WRITE: DWORD = 0x0002;
const ERROR_SUCCESS: DWORD = 0;
const ERROR_EMPTY: DWORD = 4306;
const XINPUT_DEVTYPE_GAMEPAD: u8 = 0x01;
const XINPUT_DEVSUBTYPE_GAMEPAD: u8 = 0x01;
const BATTERY_TYPE_WIRED: u8 = 0x01;
const BATTERY_LEVEL_FULL: u8 = 0x03;
const XINPUT_GAMEPAD_GUIDE: u16 = 0x0400;

pub const XINPUT_SHM_MAGIC: u32 = 0x564B_5850; // "VKXP"
pub const XINPUT_SHM_VERSION: u32 = 1;
pub const MAX_SLOTS: usize = 4;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct XInputGamepad {
    pub wButtons: u16,
    pub bLeftTrigger: u8,
    pub bRightTrigger: u8,
    pub sThumbLX: i16,
    pub sThumbLY: i16,
    pub sThumbRX: i16,
    pub sThumbRY: i16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct XInputState {
    pub dwPacketNumber: DWORD,
    pub Gamepad: XInputGamepad,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct XInputVibration {
    pub wLeftMotorSpeed: u16,
    pub wRightMotorSpeed: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct XInputCapabilities {
    pub Type: u8,
    pub SubType: u8,
    pub Flags: u16,
    pub Gamepad: XInputGamepad,
    pub Vibration: XInputVibration,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct XInputBatteryInformation {
    pub BatteryType: u8,
    pub BatteryLevel: u8,
}

#[repr(C)]
pub struct XInputSlotWire {
    pub connected: AtomicU32,
    pub seq: AtomicU32,
    pub reserved: u32,
    pub gamepad: XInputGamepad,
    pub _pad: u32,
}

#[repr(C)]
pub struct XInputShm {
    pub magic: u32,
    pub version: u32,
    pub slots: [XInputSlotWire; MAX_SLOTS],
    /// When the app last read each slot (`GetTickCount64`), 0 if never. The
    /// only part the shim writes.
    pub polled: [AtomicU64; MAX_SLOTS],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcessId() -> DWORD;
    fn GetTickCount64() -> u64;
    fn GetModuleHandleA(lpModuleName: LPCSTR) -> HMODULE;
    fn GetProcAddress(hModule: HMODULE, lpProcName: LPCSTR) -> LPVOID;
    fn OpenFileMappingW(dwDesiredAccess: DWORD, bInheritHandle: BOOL, lpName: LPCWSTR) -> HANDLE;
    fn MapViewOfFile(
        hFileMappingObject: HANDLE,
        dwDesiredAccess: DWORD,
        dwFileOffsetHigh: DWORD,
        dwFileOffsetLow: DWORD,
        dwNumberOfBytesToMap: usize,
    ) -> LPVOID;
    fn CloseHandle(hObject: HANDLE) -> BOOL;
}

type FnXInputGetState = unsafe extern "system" fn(DWORD, *mut XInputState) -> DWORD;
type FnXInputGetCapabilities =
    unsafe extern "system" fn(DWORD, DWORD, *mut XInputCapabilities) -> DWORD;
type FnXInputSetState = unsafe extern "system" fn(DWORD, *mut XInputVibration) -> DWORD;
type FnXInputGetBatteryInformation =
    unsafe extern "system" fn(DWORD, u8, *mut XInputBatteryInformation) -> DWORD;
type FnXInputGetKeystroke = unsafe extern "system" fn(DWORD, DWORD, LPVOID) -> DWORD;
type FnLoadLibraryExW = unsafe extern "system" fn(LPCWSTR, HANDLE, DWORD) -> HMODULE;

struct DllHooks {
    hooked: AtomicBool,
    orig_get_state: AtomicUsize,
    orig_get_state_ex: AtomicUsize,
    orig_get_caps: AtomicUsize,
    orig_set_state: AtomicUsize,
    orig_get_battery: AtomicUsize,
    orig_get_keystroke: AtomicUsize,
}

impl DllHooks {
    const fn new() -> Self {
        Self {
            hooked: AtomicBool::new(false),
            orig_get_state: AtomicUsize::new(0),
            orig_get_state_ex: AtomicUsize::new(0),
            orig_get_caps: AtomicUsize::new(0),
            orig_set_state: AtomicUsize::new(0),
            orig_get_battery: AtomicUsize::new(0),
            orig_get_keystroke: AtomicUsize::new(0),
        }
    }
}

const DLL_NAMES: [&std::ffi::CStr; 3] = [c"xinput1_4.dll", c"xinput1_3.dll", c"xinput9_1_0.dll"];

static DLL_HOOKS: [DllHooks; 3] = [DllHooks::new(), DllHooks::new(), DllHooks::new()];
static HOOKED_LOAD_LIBRARY: AtomicBool = AtomicBool::new(false);
static ORIG_LOAD_LIBRARY_EX_W: AtomicUsize = AtomicUsize::new(0);

static SHM_PTR: AtomicPtr<XInputShm> = AtomicPtr::new(null_mut());
/// The view can be written, to say when the app reads.
static SHM_WRITABLE: AtomicBool = AtomicBool::new(false);
static LAST_SHM_PROBE_MS: AtomicU64 = AtomicU64::new(0);

/// Lazily map `Local\vink-xinput-<pid>` for read access, rate-limiting failed
/// retries to once every 50 ms so polling loops pay near-zero overhead.
fn shm_view() -> Option<&'static XInputShm> {
    let ptr = SHM_PTR.load(Ordering::Acquire);
    if !ptr.is_null() {
        return Some(unsafe { &*ptr });
    }

    let now = unsafe { GetTickCount64() };
    let last = LAST_SHM_PROBE_MS.load(Ordering::Relaxed);
    if now.saturating_sub(last) < 50 {
        return None;
    }
    LAST_SHM_PROBE_MS.store(now, Ordering::Relaxed);

    let pid = unsafe { GetCurrentProcessId() };
    let name: Vec<u16> = format!("Local\\vink-xinput-{pid}\0")
        .encode_utf16()
        .collect();
    // Reading is what the gamepad needs; saying when is an extra.
    let mut access = FILE_MAP_READ | FILE_MAP_WRITE;
    let mut mapping = unsafe { OpenFileMappingW(access, 0, name.as_ptr()) };
    if mapping.is_null() {
        access = FILE_MAP_READ;
        mapping = unsafe { OpenFileMappingW(access, 0, name.as_ptr()) };
    }
    if mapping.is_null() {
        return None;
    }

    let view = unsafe { MapViewOfFile(mapping, access, 0, 0, std::mem::size_of::<XInputShm>()) }
        as *mut XInputShm;
    // The mapped view keeps a kernel reference after the mapping handle closes.
    unsafe { CloseHandle(mapping) };
    if view.is_null() {
        return None;
    }

    let hdr = unsafe { &*view };
    if hdr.magic != XINPUT_SHM_MAGIC || hdr.version != XINPUT_SHM_VERSION {
        return None;
    }

    if access & FILE_MAP_WRITE != 0 {
        SHM_WRITABLE.store(true, Ordering::Release);
    }
    // Publish atomically; if another thread raced us, keep the winner.
    match SHM_PTR.compare_exchange(null_mut(), view, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => Some(unsafe { &*view }),
        Err(existing) if !existing.is_null() => Some(unsafe { &*existing }),
        Err(_) => None,
    }
}

/// Read slot `user_index` from shared memory if connected.
fn read_virtual_state(user_index: DWORD, include_guide: bool) -> Option<XInputState> {
    if (user_index as usize) >= MAX_SLOTS {
        return None;
    }
    let shm = shm_view()?;
    if SHM_WRITABLE.load(Ordering::Acquire) {
        let now = unsafe { GetTickCount64() };
        shm.polled[user_index as usize].store(now, Ordering::Relaxed);
    }
    let slot = &shm.slots[user_index as usize];
    if slot.connected.load(Ordering::Acquire) == 0 {
        return None;
    }

    for _ in 0..8 {
        let s1 = slot.seq.load(Ordering::Acquire);
        if (s1 & 1) != 0 {
            std::hint::spin_loop();
            continue;
        }
        let mut gp = unsafe { std::ptr::read_volatile(&slot.gamepad) };
        fence(Ordering::Acquire);
        let s2 = slot.seq.load(Ordering::Acquire);
        if s1 == s2 {
            if !include_guide {
                gp.wButtons &= !XINPUT_GAMEPAD_GUIDE;
            }
            return Some(XInputState {
                dwPacketNumber: s1 >> 1,
                Gamepad: gp,
            });
        }
    }
    None
}

fn is_virtual_connected(user_index: DWORD) -> bool {
    if (user_index as usize) >= MAX_SLOTS {
        return false;
    }
    shm_view().is_some_and(|shm| {
        shm.slots[user_index as usize]
            .connected
            .load(Ordering::Acquire)
            != 0
    })
}

unsafe extern "system" fn hooked_get_state<const IDX: usize>(
    user_index: DWORD,
    p_state: *mut XInputState,
) -> DWORD {
    if !p_state.is_null()
        && let Some(state) = read_virtual_state(user_index, false)
    {
        unsafe { *p_state = state };
        return ERROR_SUCCESS;
    }
    let orig = DLL_HOOKS[IDX].orig_get_state.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnXInputGetState = unsafe { std::mem::transmute(orig) };
        return unsafe { f(user_index, p_state) };
    }
    1167 // ERROR_DEVICE_NOT_CONNECTED
}

unsafe extern "system" fn hooked_get_state_ex<const IDX: usize>(
    user_index: DWORD,
    p_state: *mut XInputState,
) -> DWORD {
    if !p_state.is_null()
        && let Some(state) = read_virtual_state(user_index, true)
    {
        unsafe { *p_state = state };
        return ERROR_SUCCESS;
    }
    let orig = DLL_HOOKS[IDX].orig_get_state_ex.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnXInputGetState = unsafe { std::mem::transmute(orig) };
        return unsafe { f(user_index, p_state) };
    }
    1167
}

unsafe extern "system" fn hooked_get_caps<const IDX: usize>(
    user_index: DWORD,
    flags: DWORD,
    p_caps: *mut XInputCapabilities,
) -> DWORD {
    if !p_caps.is_null() && is_virtual_connected(user_index) {
        unsafe {
            *p_caps = XInputCapabilities {
                Type: XINPUT_DEVTYPE_GAMEPAD,
                SubType: XINPUT_DEVSUBTYPE_GAMEPAD,
                Flags: 0,
                Gamepad: XInputGamepad {
                    wButtons: 0xF3FF,
                    bLeftTrigger: 0xFF,
                    bRightTrigger: 0xFF,
                    sThumbLX: i16::MAX,
                    sThumbLY: i16::MAX,
                    sThumbRX: i16::MAX,
                    sThumbRY: i16::MAX,
                },
                Vibration: XInputVibration {
                    wLeftMotorSpeed: 0xFFFF,
                    wRightMotorSpeed: 0xFFFF,
                },
            };
        }
        return ERROR_SUCCESS;
    }
    let orig = DLL_HOOKS[IDX].orig_get_caps.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnXInputGetCapabilities = unsafe { std::mem::transmute(orig) };
        return unsafe { f(user_index, flags, p_caps) };
    }
    1167
}

unsafe extern "system" fn hooked_set_state<const IDX: usize>(
    user_index: DWORD,
    p_vib: *mut XInputVibration,
) -> DWORD {
    if is_virtual_connected(user_index) {
        return ERROR_SUCCESS;
    }
    let orig = DLL_HOOKS[IDX].orig_set_state.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnXInputSetState = unsafe { std::mem::transmute(orig) };
        return unsafe { f(user_index, p_vib) };
    }
    1167
}

unsafe extern "system" fn hooked_get_battery<const IDX: usize>(
    user_index: DWORD,
    dev_type: u8,
    p_bat: *mut XInputBatteryInformation,
) -> DWORD {
    if !p_bat.is_null() && is_virtual_connected(user_index) {
        unsafe {
            *p_bat = XInputBatteryInformation {
                BatteryType: BATTERY_TYPE_WIRED,
                BatteryLevel: BATTERY_LEVEL_FULL,
            };
        }
        return ERROR_SUCCESS;
    }
    let orig = DLL_HOOKS[IDX].orig_get_battery.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnXInputGetBatteryInformation = unsafe { std::mem::transmute(orig) };
        return unsafe { f(user_index, dev_type, p_bat) };
    }
    1167
}

unsafe extern "system" fn hooked_get_keystroke<const IDX: usize>(
    user_index: DWORD,
    reserved: DWORD,
    p_ks: LPVOID,
) -> DWORD {
    if is_virtual_connected(user_index) {
        return ERROR_EMPTY;
    }
    let orig = DLL_HOOKS[IDX].orig_get_keystroke.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnXInputGetKeystroke = unsafe { std::mem::transmute(orig) };
        return unsafe { f(user_index, reserved, p_ks) };
    }
    1167
}

unsafe fn hook_xinput_module<const IDX: usize>(hmod: HMODULE) -> bool {
    if hmod.is_null() || DLL_HOOKS[IDX].hooked.swap(true, Ordering::AcqRel) {
        return false;
    }
    let slot = &DLL_HOOKS[IDX];
    let mut hooked_any = false;

    let gs = unsafe { GetProcAddress(hmod, c"XInputGetState".as_ptr().cast()) };
    if let Some(t) =
        unsafe { install_inline_hook(gs, hooked_get_state::<IDX> as *const () as usize) }
    {
        slot.orig_get_state.store(t, Ordering::Release);
        hooked_any = true;
    }

    // Ordinal 100 = XInputGetStateEx (present in xinput1_4 and xinput1_3).
    let gs_ex = unsafe { GetProcAddress(hmod, 100usize as LPCSTR) };
    if !gs_ex.is_null()
        && gs_ex != gs
        && let Some(t) =
            unsafe { install_inline_hook(gs_ex, hooked_get_state_ex::<IDX> as *const () as usize) }
    {
        slot.orig_get_state_ex.store(t, Ordering::Release);
        hooked_any = true;
    }

    let gc = unsafe { GetProcAddress(hmod, c"XInputGetCapabilities".as_ptr().cast()) };
    if let Some(t) =
        unsafe { install_inline_hook(gc, hooked_get_caps::<IDX> as *const () as usize) }
    {
        slot.orig_get_caps.store(t, Ordering::Release);
    }

    let ss = unsafe { GetProcAddress(hmod, c"XInputSetState".as_ptr().cast()) };
    if let Some(t) =
        unsafe { install_inline_hook(ss, hooked_set_state::<IDX> as *const () as usize) }
    {
        slot.orig_set_state.store(t, Ordering::Release);
    }

    let gb = unsafe { GetProcAddress(hmod, c"XInputGetBatteryInformation".as_ptr().cast()) };
    if let Some(t) =
        unsafe { install_inline_hook(gb, hooked_get_battery::<IDX> as *const () as usize) }
    {
        slot.orig_get_battery.store(t, Ordering::Release);
    }

    let gk = unsafe { GetProcAddress(hmod, c"XInputGetKeystroke".as_ptr().cast()) };
    if let Some(t) =
        unsafe { install_inline_hook(gk, hooked_get_keystroke::<IDX> as *const () as usize) }
    {
        slot.orig_get_keystroke.store(t, Ordering::Release);
    }

    if hooked_any {
        shim_log(&format!(
            "Hooked {} (state_ex={})",
            DLL_NAMES[IDX].to_string_lossy(),
            slot.orig_get_state_ex.load(Ordering::Acquire) != 0
        ));
    }
    hooked_any
}

/// Scan currently loaded XInput DLLs and hook any that are not yet hooked.
pub unsafe fn hook_loaded_xinput_dlls() -> usize {
    let mut count = 0;
    let m0 = unsafe { GetModuleHandleA(DLL_NAMES[0].as_ptr().cast()) };
    if unsafe { hook_xinput_module::<0>(m0) } {
        count += 1;
    }
    let m1 = unsafe { GetModuleHandleA(DLL_NAMES[1].as_ptr().cast()) };
    if unsafe { hook_xinput_module::<1>(m1) } {
        count += 1;
    }
    let m2 = unsafe { GetModuleHandleA(DLL_NAMES[2].as_ptr().cast()) };
    if unsafe { hook_xinput_module::<2>(m2) } {
        count += 1;
    }
    count
}

/// Fast ASCII case-insensitive check whether a UTF-16 path mentions "xinput".
unsafe fn wide_contains_xinput(ptr: LPCWSTR) -> bool {
    if ptr.is_null() {
        return false;
    }
    const NEEDLE: [u8; 6] = *b"xinput";
    let mut matched = 0usize;
    let mut i = 0usize;
    while i < 512 {
        let ch = unsafe { *ptr.add(i) };
        if ch == 0 {
            break;
        }
        let b = if ch < 128 {
            (ch as u8).to_ascii_lowercase()
        } else {
            0
        };
        if b == NEEDLE[matched] {
            matched += 1;
            if matched == NEEDLE.len() {
                return true;
            }
        } else {
            matched = usize::from(b == NEEDLE[0]);
        }
        i += 1;
    }
    false
}

unsafe extern "system" fn hooked_load_library_ex_w(
    lib_file_name: LPCWSTR,
    file: HANDLE,
    flags: DWORD,
) -> HMODULE {
    let orig = ORIG_LOAD_LIBRARY_EX_W.load(Ordering::Acquire);
    if orig == 0 {
        return null_mut();
    }
    let f: FnLoadLibraryExW = unsafe { std::mem::transmute(orig) };
    let hmod = unsafe { f(lib_file_name, file, flags) };
    if !hmod.is_null() && unsafe { wide_contains_xinput(lib_file_name) } {
        unsafe { hook_loaded_xinput_dlls() };
    }
    hmod
}

/// Install XInput hooks for already-loaded DLLs plus a `LoadLibraryExW`
/// watcher for dynamically loaded XInput DLLs.
pub unsafe fn install_xinput_hooks() -> (usize, bool) {
    let loaded = unsafe { hook_loaded_xinput_dlls() };
    let mut watcher = ORIG_LOAD_LIBRARY_EX_W.load(Ordering::Acquire) != 0;
    if !HOOKED_LOAD_LIBRARY.swap(true, Ordering::AcqRel) {
        let kb = unsafe { GetModuleHandleA(c"kernelbase.dll".as_ptr().cast()) };
        if !kb.is_null() {
            let ll = unsafe { GetProcAddress(kb, c"LoadLibraryExW".as_ptr().cast()) };
            if let Some(t) =
                unsafe { install_inline_hook(ll, hooked_load_library_ex_w as *const () as usize) }
            {
                ORIG_LOAD_LIBRARY_EX_W.store(t, Ordering::Release);
                watcher = true;
            }
        }
    }
    let _ = null::<u8>();
    (loaded, watcher)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INVALID_HANDLE_VALUE: HANDLE = (-1isize) as HANDLE;
    const PAGE_READWRITE: DWORD = 0x04;
    const FILE_MAP_ALL_ACCESS: DWORD = 0x000F_001F;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(lpLibFileName: LPCWSTR) -> HMODULE;
        fn CreateFileMappingW(
            hFile: HANDLE,
            lpFileMappingAttributes: LPVOID,
            flProtect: DWORD,
            dwMaximumSizeHigh: DWORD,
            dwMaximumSizeLow: DWORD,
            lpName: LPCWSTR,
        ) -> HANDLE;
        fn UnmapViewOfFile(lpBaseAddress: *const c_void) -> BOOL;
    }

    #[test]
    fn xinput_hook_reads_virtual_state_from_shared_memory_after_dynamic_load() {
        let (_, watcher) = unsafe { install_xinput_hooks() };
        assert!(watcher, "LoadLibraryExW watcher must install");

        // Create Local\vink-xinput-<pid> and populate slot 0.
        let pid = unsafe { GetCurrentProcessId() };
        let name: Vec<u16> = format!("Local\\vink-xinput-{pid}\0")
            .encode_utf16()
            .collect();
        let hmap = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                null_mut(),
                PAGE_READWRITE,
                0,
                std::mem::size_of::<XInputShm>() as DWORD,
                name.as_ptr(),
            )
        };
        assert!(!hmap.is_null());
        let view = unsafe {
            MapViewOfFile(
                hmap,
                FILE_MAP_ALL_ACCESS,
                0,
                0,
                std::mem::size_of::<XInputShm>(),
            )
        } as *mut XInputShm;
        assert!(!view.is_null());

        unsafe {
            (*view).magic = XINPUT_SHM_MAGIC;
            (*view).version = XINPUT_SHM_VERSION;
            let slot = &mut (*view).slots[0];
            slot.seq.store(1, Ordering::Release);
            slot.gamepad = XInputGamepad {
                wButtons: 0x1000 | XINPUT_GAMEPAD_GUIDE, // A + Guide
                bLeftTrigger: 128,
                bRightTrigger: 255,
                sThumbLX: 16000,
                sThumbLY: -16000,
                sThumbRX: 4000,
                sThumbRY: -4000,
            };
            slot.connected.store(1, Ordering::Release);
            slot.seq.store(2, Ordering::Release);
        }

        // Dynamically load xinput1_4.dll: our LoadLibraryExW hook must intercept it.
        let dll: Vec<u16> = "xinput1_4.dll\0".encode_utf16().collect();
        let hmod = unsafe { LoadLibraryW(dll.as_ptr()) };
        assert!(!hmod.is_null(), "xinput1_4.dll should exist on Windows 11");

        let gs: FnXInputGetState =
            unsafe { std::mem::transmute(GetProcAddress(hmod, c"XInputGetState".as_ptr().cast())) };
        let gs_ex: FnXInputGetState =
            unsafe { std::mem::transmute(GetProcAddress(hmod, 100usize as LPCSTR)) };
        let gc: FnXInputGetCapabilities = unsafe {
            std::mem::transmute(GetProcAddress(
                hmod,
                c"XInputGetCapabilities".as_ptr().cast(),
            ))
        };

        let mut state = XInputState::default();
        assert_eq!(unsafe { gs(0, &mut state) }, ERROR_SUCCESS);
        assert_eq!(state.dwPacketNumber, 1);
        // Standard XInputGetState masks out the Guide bit; A remains set.
        assert_eq!(state.Gamepad.wButtons, 0x1000);
        assert_eq!(state.Gamepad.bRightTrigger, 255);
        assert_eq!(state.Gamepad.sThumbLX, 16000);

        // XInputGetStateEx (ordinal 100) preserves the Guide bit.
        let mut state_ex = XInputState::default();
        assert_eq!(unsafe { gs_ex(0, &mut state_ex) }, ERROR_SUCCESS);
        assert_eq!(state_ex.Gamepad.wButtons, 0x1000 | XINPUT_GAMEPAD_GUIDE);

        let mut caps = XInputCapabilities::default();
        assert_eq!(unsafe { gc(0, 0, &mut caps) }, ERROR_SUCCESS);
        assert_eq!(caps.Type, XINPUT_DEVTYPE_GAMEPAD);
        assert_eq!(caps.SubType, XINPUT_DEVSUBTYPE_GAMEPAD);

        unsafe {
            UnmapViewOfFile(view.cast());
            CloseHandle(hmap);
        }
    }
}
