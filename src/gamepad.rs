//! Virtual XInput gamepad driver for Child Session apps.
//!
//! Writes controller state into per-process shared memory
//! (`Local\vink-xinput-<pid>`) read by the XInput hooks in `vink_shim.dll`.
//! No kernel driver or administrator privileges are required, and gamepad state
//! is strictly isolated to the target process inside the Child Session.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, STILL_ACTIVE};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
    PAGE_READWRITE, UnmapViewOfFile,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, IsWow64Process, OpenProcess, PROCESS_CREATE_THREAD,
    PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_OPERATION,
    PROCESS_VM_READ, PROCESS_VM_WRITE,
};
use windows::core::{BOOL, PCWSTR};

use crate::keys::{MAX_LEASE_MS, MIN_LEASE_MS};
use crate::protocol::{GamepadShim, GamepadStep, ReplyData};
use crate::turns::{self, Place};

const XINPUT_SHM_MAGIC: u32 = 0x564B_5850; // "VKXP"
const XINPUT_SHM_VERSION: u32 = 1;
const MAX_SLOTS: usize = 4;

/// Must match `crates/vink-shim/src/xinput.rs` layout identically.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct XInputGamepadWire {
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub thumb_lx: i16,
    pub thumb_ly: i16,
    pub thumb_rx: i16,
    pub thumb_ry: i16,
}

#[repr(C)]
struct XInputSlotWire {
    connected: AtomicU32,
    seq: AtomicU32,
    reserved: u32,
    gamepad: XInputGamepadWire,
    _pad: u32,
}

#[repr(C)]
struct XInputShm {
    magic: u32,
    version: u32,
    slots: [XInputSlotWire; MAX_SLOTS],
    /// When the app last read each slot (`GetTickCount64`), 0 if never.
    polled: [AtomicU64; MAX_SLOTS],
}

/// Parse an XInput button name (or hex bitmask like `0x1000`) into its `wButtons` bit.
pub fn parse_button(name: &str) -> Result<u16> {
    let t = name.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        let mask = u16::from_str_radix(hex, 16)
            .map_err(|_| anyhow::anyhow!("Invalid hex gamepad button mask '{name}'"))?;
        return Ok(mask);
    }
    let bit = match t.to_lowercase().as_str() {
        "dpad_up" | "up" | "dup" => 0x0001,
        "dpad_down" | "down" | "ddown" => 0x0002,
        "dpad_left" | "left" | "dleft" => 0x0004,
        "dpad_right" | "right" | "dright" => 0x0008,
        "start" | "menu" => 0x0010,
        "back" | "view" | "select" => 0x0020,
        "ls" | "left_thumb" | "left_stick" | "l3" => 0x0040,
        "rs" | "right_thumb" | "right_stick" | "r3" => 0x0080,
        "lb" | "left_shoulder" | "left_bumper" | "l1" => 0x0100,
        "rb" | "right_shoulder" | "right_bumper" | "r1" => 0x0200,
        "guide" | "xbox" | "home" => 0x0400,
        "a" | "cross" => 0x1000,
        "b" | "circle" => 0x2000,
        "x" | "square" => 0x4000,
        "y" | "triangle" => 0x8000,
        _ => bail!(
            "Unknown gamepad button '{name}'. Use a, b, x, y, lb, rb, ls, rs, start, back, guide, dpad_up, dpad_down, dpad_left, dpad_right (or aliases up/down/left/right/l1/r1/l3/r3), or hex mask 0x...."
        ),
    };
    Ok(bit)
}

/// Normalize a stick axis in `-1.0..=1.0` into an XInput `i16`.
pub fn norm_stick(v: f32) -> i16 {
    let c = v.clamp(-1.0, 1.0);
    if c <= -1.0 {
        i16::MIN
    } else if c >= 1.0 {
        i16::MAX
    } else {
        (c * f32::from(i16::MAX)).round() as i16
    }
}

/// Normalize a trigger in `0.0..=1.0` into an XInput `u8`.
pub fn norm_trigger(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Convert a [`GamepadStep`] into its XInput wire representation.
pub fn step_to_wire(step: &GamepadStep) -> Result<XInputGamepadWire> {
    let mut buttons = 0u16;
    for b in &step.buttons {
        buttons |= parse_button(b)?;
    }
    Ok(XInputGamepadWire {
        buttons,
        left_trigger: step.lt.map_or(0, norm_trigger),
        right_trigger: step.rt.map_or(0, norm_trigger),
        thumb_lx: step.lx.map_or(0, norm_stick),
        thumb_ly: step.ly.map_or(0, norm_stick),
        thumb_rx: step.rx.map_or(0, norm_stick),
        thumb_ry: step.ry.map_or(0, norm_stick),
    })
}

struct ShmMapping {
    handle: HANDLE,
    view: *mut XInputShm,
    shim_injected: bool,
}

// SAFETY: kernel mapping handle + view are protected by the Registry mutex and
// written through atomic seqlock updates.
unsafe impl Send for ShmMapping {}

impl Drop for ShmMapping {
    fn drop(&mut self) {
        unsafe {
            if !self.view.is_null() {
                let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.view.cast::<c_void>(),
                });
            }
            if !self.handle.is_invalid() {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

impl ShmMapping {
    fn create(pid: u32) -> Result<Self> {
        let name: Vec<u16> = format!("Local\\vink-xinput-{pid}\0")
            .encode_utf16()
            .collect();
        let size = std::mem::size_of::<XInputShm>() as u32;
        // The app may run with fewer rights than an elevated agent.
        let security = crate::rights::shared_object_security()?;
        let attributes = security.attributes();
        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                Some(&attributes),
                PAGE_READWRITE,
                0,
                size,
                PCWSTR(name.as_ptr()),
            )
        }
        .with_context(|| format!("CreateFileMappingW(Local\\vink-xinput-{pid}) failed"))?;

        let view_addr = unsafe { MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, size as usize) };
        if view_addr.Value.is_null() {
            unsafe {
                let _ = CloseHandle(handle);
            }
            bail!("MapViewOfFile(Local\\vink-xinput-{pid}) failed");
        }
        let view = view_addr.Value.cast::<XInputShm>();
        unsafe {
            if (*view).magic != XINPUT_SHM_MAGIC || (*view).version != XINPUT_SHM_VERSION {
                std::ptr::write_bytes(view, 0, 1);
                (*view).magic = XINPUT_SHM_MAGIC;
                (*view).version = XINPUT_SHM_VERSION;
            }
        }
        Ok(Self {
            handle,
            view,
            shim_injected: false,
        })
    }

    /// How long ago the app read `slot`, or `None` if it never did.
    fn polled_ms_ago(&self, slot: usize) -> Option<u64> {
        // SAFETY: the view lives as long as `self`.
        let last = unsafe { &(*self.view).polled[slot] }.load(Ordering::Relaxed);
        let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
        (last != 0).then(|| now.saturating_sub(last))
    }

    fn write_slot(&self, slot: usize, connected: bool, state: XInputGamepadWire) {
        unsafe {
            let slot_ptr = std::ptr::addr_of_mut!((*self.view).slots[slot]);
            let seq = &(*slot_ptr).seq;
            let conn = &(*slot_ptr).connected;
            let prev = seq.load(Ordering::Relaxed) & !1;
            seq.store(prev.wrapping_add(1), Ordering::Release);
            std::ptr::write_volatile(std::ptr::addr_of_mut!((*slot_ptr).gamepad), state);
            conn.store(u32::from(connected), Ordering::Release);
            seq.store(prev.wrapping_add(2), Ordering::Release);
        }
    }
}

struct HoldLease {
    expires: Instant,
    disconnect_owner: Option<u64>,
    /// The app it is held in, for whoever takes control of it.
    place: Option<Place>,
}

struct RegistryState {
    mappings: HashMap<u32, ShmMapping>,
    leases: HashMap<(u32, u8), HoldLease>,
}

struct Registry {
    state: Mutex<RegistryState>,
    wake: Condvar,
}

fn registry() -> &'static Registry {
    static INSTANCE: OnceLock<Registry> = OnceLock::new();
    INSTANCE.get_or_init(|| {
        std::thread::Builder::new()
            .name("vink-gamepad-leases".into())
            .spawn(|| watchdog_loop(registry()))
            .expect("spawn gamepad lease watchdog");
        Registry {
            state: Mutex::new(RegistryState {
                mappings: HashMap::new(),
                leases: HashMap::new(),
            }),
            wake: Condvar::new(),
        }
    })
}

pub(crate) fn process_alive(pid: u32) -> bool {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code).is_ok();
        let _ = CloseHandle(h);
        ok && code == STILL_ACTIVE.0 as u32
    }
}

fn watchdog_loop(reg: &Registry) {
    loop {
        let now = Instant::now();
        let next_wait = {
            let mut st = reg.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut expired = Vec::new();
            let mut next: Option<Instant> = None;
            st.leases.retain(|&key, lease| {
                if lease.expires <= now {
                    expired.push(key);
                    false
                } else {
                    next = Some(next.map_or(lease.expires, |n| n.min(lease.expires)));
                    true
                }
            });
            for (pid, slot) in expired {
                if let Some(m) = st.mappings.get(&pid) {
                    m.write_slot(slot as usize, true, XInputGamepadWire::default());
                }
            }
            next.map(|d| d.saturating_duration_since(Instant::now()))
        };

        let st = reg.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.leases.is_empty() {
            drop(reg.wake.wait(st).unwrap_or_else(|e| e.into_inner()));
        } else if let Some(dur) = next_wait
            && !dur.is_zero()
        {
            drop(
                reg.wake
                    .wait_timeout(st, dur)
                    .unwrap_or_else(|e| e.into_inner()),
            );
        }
    }
}

/// Pre-create `Local\vink-xinput-<pid>` with slot 0 connected (neutral) when a
/// process is launched with `gamepad = true`, so frame-0 XInput probes see it.
pub fn prepare_for_launch(pid: u32, shim_injected: bool) -> Result<()> {
    let mut st = registry().state.lock().unwrap_or_else(|e| e.into_inner());
    let mapping = match st.mappings.entry(pid) {
        std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
        std::collections::hash_map::Entry::Vacant(v) => v.insert(ShmMapping::create(pid)?),
    };
    if shim_injected {
        mapping.shim_injected = true;
    }
    mapping.write_slot(0, true, XInputGamepadWire::default());
    Ok(())
}

/// Inject `vink_shim.dll` with `FLAG_XINPUT` into an already-running process
/// in the current Child Session.
fn ensure_xinput_shim(pid: u32) -> Result<bool> {
    let h = unsafe {
        OpenProcess(
            PROCESS_CREATE_THREAD
                | PROCESS_QUERY_INFORMATION
                | PROCESS_VM_OPERATION
                | PROCESS_VM_WRITE
                | PROCESS_VM_READ,
            false,
            pid,
        )
    }
    .with_context(|| format!("Could not open target PID {pid} to attach XInput shim"))?;

    let res = (|| -> Result<()> {
        let mut is_wow64 = BOOL(0);
        if unsafe { IsWow64Process(h, &mut is_wow64).is_ok() } && is_wow64.as_bool() {
            bail!(
                "PID {pid} is a 32-bit (WoW64) process; virtual XInput gamepad supports 64-bit processes only"
            );
        }
        let dll = crate::process::resolve_shim_dll_path().context(
            "vink_shim.dll not found next to vink.exe; cannot attach virtual XInput gamepad",
        )?;
        unsafe { crate::shim::inject_into_process(h, &dll, crate::shim::FLAG_XINPUT, None) }
            .map(|_| ())
    })();

    unsafe {
        let _ = CloseHandle(h);
    }
    res?;
    Ok(true)
}

/// Picks a live PID from a run's processes when no window matched (e.g. before
/// the window opens or for a windowless process). Combines with `process_name`
/// when given, preferring newer processes (e.g. a game spawned by a launcher).
pub(crate) fn select_run_process_pid(
    processes: &[crate::runs::RunProcess],
    live_pids: &[u32],
    process_name: Option<&str>,
) -> Option<u32> {
    if let Some(name) = process_name {
        return processes
            .iter()
            .rev()
            .find(|p| {
                live_pids.contains(&p.pid) && crate::process::process_name_matches(&p.name, name)
            })
            .map(|p| p.pid);
    }
    processes
        .iter()
        .rev()
        .find(|p| live_pids.contains(&p.pid))
        .map(|p| p.pid)
        .or_else(|| live_pids.last().copied())
}

/// Resolve the target PID inside the agent's own Child Session.
fn resolve_target_pid(
    pid: Option<u32>,
    hwnd: Option<isize>,
    process_name: Option<&str>,
    title_contains: Option<&str>,
    run_id: Option<&str>,
) -> Result<u32> {
    if let Some(p) = pid {
        crate::process::ensure_in_current_session(p)?;
        return Ok(p);
    }
    if let Some(win) = crate::process::find_window(hwnd, process_name, title_contains, run_id)? {
        return Ok(win.pid);
    }
    if let Some(rid) = run_id {
        let info = crate::runs::info(rid)?;
        let live = crate::runs::run_pids(rid)?;
        if let Some(p) = select_run_process_pid(&info.processes, &live, process_name) {
            return Ok(p);
        }
        match process_name {
            Some(name) => bail!("No running process '{name}' found in run {rid} for gamepad input"),
            None => bail!("No running process found in run {rid} for gamepad input"),
        }
    }
    if let Some(name) = process_name
        && let Some(&p) = crate::process::find_pids_in_current_session(name).first()
    {
        return Ok(p);
    }
    bail!(
        "No target process found for gamepad input (pass --pid, --process, --title, --run, or --profile)"
    )
}

pub struct GamepadParams<'a> {
    pub pid: Option<u32>,
    pub hwnd: Option<isize>,
    pub process_name: Option<&'a str>,
    pub title_contains: Option<&'a str>,
    pub run_id: Option<&'a str>,
    pub slot: u8,
    pub steps: &'a [GamepadStep],
    pub hold: bool,
    pub lease_ms: u64,
    pub reset: bool,
    pub disconnect: bool,
    pub disconnect_owner: Option<u64>,
}

/// Execute a virtual gamepad request against a process in the Child Session.
pub fn execute(params: GamepadParams<'_>) -> Result<ReplyData<'static>> {
    if usize::from(params.slot) >= MAX_SLOTS {
        bail!("Gamepad slot {} out of range (valid: 0..=3)", params.slot);
    }

    // Parse all steps upfront so an invalid button name fails before touching state.
    let compiled: Vec<(XInputGamepadWire, u64, u64)> = params
        .steps
        .iter()
        .map(|s| Ok((step_to_wire(s)?, s.hold_ms, s.delay_ms)))
        .collect::<Result<_>>()?;

    if !params.reset && !params.disconnect && compiled.is_empty() {
        bail!("Gamepad request needs at least one step, or reset/disconnect");
    }

    let pid = resolve_target_pid(
        params.pid,
        params.hwnd,
        params.process_name,
        params.title_contains,
        params.run_id,
    )?;
    turns::aim_at_pid(pid)?;

    // Ensure shared memory exists and prune any exited PIDs.
    let needs_inject = {
        let mut st = registry().state.lock().unwrap_or_else(|e| e.into_inner());
        let dead: Vec<u32> = st
            .mappings
            .keys()
            .copied()
            .filter(|&p| p != pid && !process_alive(p))
            .collect();
        for p in dead {
            st.mappings.remove(&p);
            st.leases.retain(|&(lp, _), _| lp != p);
        }
        let mapping = match st.mappings.entry(pid) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(v) => v.insert(ShmMapping::create(pid)?),
        };
        !mapping.shim_injected
    };

    let injected_now = if needs_inject {
        ensure_xinput_shim(pid)?;
        let mut st = registry().state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = st.mappings.get_mut(&pid) {
            m.shim_injected = true;
        }
        true
    } else {
        false
    };

    let write_state = |connected: bool, wire: XInputGamepadWire| {
        let st = registry().state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = st.mappings.get(&pid) {
            m.write_slot(usize::from(params.slot), connected, wire);
        }
    };
    let shim = || {
        let st = registry().state.lock().unwrap_or_else(|e| e.into_inner());
        let mapping = st.mappings.get(&pid);
        GamepadShim {
            injected_now,
            shim_attached: mapping.is_some_and(|m| m.shim_injected),
            polled_ms_ago: mapping.and_then(|m| m.polled_ms_ago(usize::from(params.slot))),
        }
    };
    let clear_lease = || {
        let mut st = registry().state.lock().unwrap_or_else(|e| e.into_inner());
        st.leases.remove(&(pid, params.slot));
        registry().wake.notify_one();
    };

    if params.disconnect {
        clear_lease();
        write_state(false, XInputGamepadWire::default());
        return Ok(ReplyData::GamepadDisconnected {
            pid,
            slot: params.slot,
            connected: false,
            shim: shim(),
        });
    }

    if params.reset {
        clear_lease();
        write_state(true, XInputGamepadWire::default());
        return Ok(ReplyData::GamepadReset {
            pid,
            slot: params.slot,
            connected: true,
            reset: true,
            shim: shim(),
        });
    }

    let mut held_lease_ms = None;
    for (idx, &(wire, hold_ms, delay_ms)) in compiled.iter().enumerate() {
        let is_last = idx + 1 == compiled.len();
        let keep = params.hold && is_last;
        let clamped = params.lease_ms.clamp(MIN_LEASE_MS, MAX_LEASE_MS);
        let place = turns::aimed();
        // Pressed and noted at once for whoever takes control of the app.
        turns::send(|| {
            clear_lease();
            write_state(true, wire);
            if keep {
                let mut st = registry().state.lock().unwrap_or_else(|e| e.into_inner());
                st.leases.insert(
                    (pid, params.slot),
                    HoldLease {
                        expires: Instant::now() + Duration::from_millis(clamped),
                        disconnect_owner: params.disconnect_owner,
                        place,
                    },
                );
                registry().wake.notify_one();
            }
            Ok(())
        })?;

        if keep {
            held_lease_ms = Some(clamped);
        } else {
            let held = turns::pause(Duration::from_millis(hold_ms));
            // Also when control changed, so nothing stays pressed.
            write_state(true, XInputGamepadWire::default());
            held?;
            if !is_last && delay_ms > 0 {
                turns::pause(Duration::from_millis(delay_ms))?;
            }
        }
    }

    Ok(ReplyData::GamepadSteps {
        pid,
        slot: params.slot,
        connected: true,
        steps_executed: compiled.len(),
        holding: params.hold,
        lease_ms: held_lease_ms,
        shim: shim(),
    })
}

/// Reset any held gamepad slots owned by a disconnecting client connection.
pub fn release_for_connection(conn_id: u64) -> usize {
    release_where(|lease| lease.disconnect_owner == Some(conn_id))
}

/// Reset the gamepad slots held in an app that a person takes control of.
pub(crate) fn release_place(place: &Place) -> usize {
    release_where(|lease| lease.place.as_ref().is_some_and(|p| p.is(place)))
}

fn release_where(which: impl Fn(&HoldLease) -> bool) -> usize {
    let mut st = registry().state.lock().unwrap_or_else(|e| e.into_inner());
    let mut owned = Vec::new();
    st.leases.retain(|&key, lease| {
        let this = which(lease);
        if this {
            owned.push(key);
        }
        !this
    });
    for &(pid, slot) in &owned {
        if let Some(m) = st.mappings.get(&pid) {
            m.write_slot(usize::from(slot), true, XInputGamepadWire::default());
        }
    }
    if !owned.is_empty() {
        registry().wake.notify_one();
    }
    owned.len()
}

/// Reset all held gamepad slots (e.g. before agent shutdown).
pub fn release_all() -> usize {
    let mut st = registry().state.lock().unwrap_or_else(|e| e.into_inner());
    let all: Vec<(u32, u8)> = st.leases.drain().map(|(k, _)| k).collect();
    for &(pid, slot) in &all {
        if let Some(m) = st.mappings.get(&pid) {
            m.write_slot(usize::from(slot), true, XInputGamepadWire::default());
        }
    }
    if !all.is_empty() {
        registry().wake.notify_one();
    }
    all.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_buttons_and_aliases() {
        assert_eq!(parse_button("a").unwrap(), 0x1000);
        assert_eq!(parse_button("B").unwrap(), 0x2000);
        assert_eq!(parse_button("x").unwrap(), 0x4000);
        assert_eq!(parse_button("y").unwrap(), 0x8000);
        assert_eq!(parse_button("dpad_up").unwrap(), 0x0001);
        assert_eq!(parse_button("down").unwrap(), 0x0002);
        assert_eq!(parse_button("lb").unwrap(), 0x0100);
        assert_eq!(parse_button("r1").unwrap(), 0x0200);
        assert_eq!(parse_button("l3").unwrap(), 0x0040);
        assert_eq!(parse_button("guide").unwrap(), 0x0400);
        assert_eq!(parse_button("0x0010").unwrap(), 0x0010);
        assert!(parse_button("turbo_z").is_err());
    }

    #[test]
    fn normalizes_sticks_and_triggers() {
        assert_eq!(norm_stick(0.0), 0);
        assert_eq!(norm_stick(1.0), 32767);
        assert_eq!(norm_stick(2.5), 32767);
        assert_eq!(norm_stick(-1.0), -32768);
        assert_eq!(norm_stick(-5.0), -32768);
        assert_eq!(norm_stick(0.5), 16384);

        assert_eq!(norm_trigger(0.0), 0);
        assert_eq!(norm_trigger(1.0), 255);
        assert_eq!(norm_trigger(1.5), 255);
        assert_eq!(norm_trigger(-0.2), 0);
        assert_eq!(norm_trigger(0.5), 128);
    }

    #[test]
    fn converts_step_to_wire() {
        let step = GamepadStep {
            buttons: vec!["a".into(), "rb".into()],
            lx: Some(1.0),
            ly: Some(-1.0),
            rx: None,
            ry: Some(0.5),
            lt: Some(0.5),
            rt: Some(1.0),
            hold_ms: 120,
            delay_ms: 50,
        };
        let wire = step_to_wire(&step).unwrap();
        assert_eq!(wire.buttons, 0x1200);
        assert_eq!(wire.left_trigger, 128);
        assert_eq!(wire.right_trigger, 255);
        assert_eq!(wire.thumb_lx, 32767);
        assert_eq!(wire.thumb_ly, -32768);
        assert_eq!(wire.thumb_rx, 0);
        assert_eq!(wire.thumb_ry, 16384);
    }

    #[test]
    fn shared_memory_mapping_round_trips_locally() {
        // Use a unique synthetic PID key outside real process IDs for unit testing.
        let synthetic_pid = 0x7000_0000u32 ^ std::process::id();
        let m = ShmMapping::create(synthetic_pid).unwrap();
        let wire = XInputGamepadWire {
            buttons: 0x1000,
            left_trigger: 100,
            right_trigger: 200,
            thumb_lx: 12345,
            thumb_ly: -12345,
            thumb_rx: 0,
            thumb_ry: 0,
        };
        m.write_slot(0, true, wire);
        let shm = unsafe { &*m.view };
        assert_eq!(shm.magic, XINPUT_SHM_MAGIC);
        assert_eq!(shm.version, XINPUT_SHM_VERSION);
        assert_eq!(shm.slots[0].connected.load(Ordering::Acquire), 1);
        assert_eq!(shm.slots[0].seq.load(Ordering::Acquire), 2);
        assert_eq!(shm.slots[0].gamepad, wire);
    }

    #[test]
    fn taking_control_of_an_app_lets_go_of_its_gamepad_only() {
        let pids = [0x7100_0021, 0x7100_0022];
        let place = |pid| Place {
            pid,
            ..Place::default()
        };
        let pressed = XInputGamepadWire {
            buttons: 0x1000,
            ..Default::default()
        };
        let buttons = |pid| {
            let st = registry().state.lock().unwrap();
            unsafe { (*st.mappings[&pid].view).slots[1].gamepad.buttons }
        };
        for pid in pids {
            let mapping = ShmMapping::create(pid).unwrap();
            mapping.write_slot(1, true, pressed);
            let lease = HoldLease {
                expires: Instant::now() + Duration::from_secs(60),
                disconnect_owner: None,
                place: Some(place(pid)),
            };
            let mut st = registry().state.lock().unwrap();
            st.mappings.insert(pid, mapping);
            st.leases.insert((pid, 1), lease);
        }
        assert_eq!(release_place(&place(pids[0])), 1);
        assert_eq!(pids.map(buttons), [0, 0x1000]);
        assert_eq!(release_place(&place(pids[1])), 1);
    }

    #[test]
    fn select_run_process_pid_picks_matching_live_process_in_run() {
        let procs = vec![
            crate::runs::RunProcess {
                pid: 100,
                name: "launcher.exe".into(),
                running: false,
                exit_code: Some(0),
                ownership: crate::runs::Ownership::Job,
                memory_mb: None,
                cpu_ms: None,
            },
            crate::runs::RunProcess {
                pid: 200,
                name: "game.exe".into(),
                running: true,
                exit_code: None,
                ownership: crate::runs::Ownership::Inferred,
                memory_mb: None,
                cpu_ms: None,
            },
        ];
        assert_eq!(
            select_run_process_pid(&procs, &[200], Some("game.exe")),
            Some(200)
        );
        assert_eq!(select_run_process_pid(&procs, &[200], None), Some(200));
        // Exited launcher is never picked even if asked for by name.
        assert_eq!(
            select_run_process_pid(&procs, &[200], Some("launcher.exe")),
            None
        );
        // Process outside live_pids is not picked.
        assert_eq!(select_run_process_pid(&procs, &[], Some("game.exe")), None);
    }
}
