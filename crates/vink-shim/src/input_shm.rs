//! What vink's agent and the shim share about one process's keyboard and
//! mouse (`Local\vink-input-<pid>`). Both crates compile this file.
//!
//! The agent writes the input, the shim writes what the app asked Windows
//! for. Every field is atomic: the two sides are different processes.

use std::sync::atomic::{AtomicI32, AtomicU8, AtomicU32, AtomicU64, Ordering};

pub const MAGIC: u32 = 0x564B_494E; // "VKIN"
pub const VERSION: u32 = 1;
/// Raw input events kept for the app to read. A game reads them every frame.
pub const RAW_EVENTS: usize = 256;
/// High half of the `lParam` of a `WM_INPUT` that names one of [`Shm::raw`].
/// Real raw input handles never look like this.
pub const RAW_TAG: u32 = 0x7E56_494E;

/// In [`Shm::keys`]: the key is down.
pub const KEY_DOWN: u8 = 0x80;
/// In [`Shm::keys`]: the key's toggle is on (Caps Lock and the like).
pub const KEY_TOGGLED: u8 = 0x01;

/// The app takes raw input from the device.
pub const RAW_REGISTERED: u32 = 1 << 31;

pub const RAW_MOUSE: u32 = 0;
pub const RAW_KEYBOARD: u32 = 1;

/// In [`Shm::taken`]: how the app got input that vink sent.
pub const TAKEN_MESSAGES: u32 = 1;
pub const TAKEN_KEY_STATE: u32 = 1 << 1;
pub const TAKEN_CURSOR: u32 = 1 << 2;
pub const TAKEN_RAW: u32 = 1 << 3;

/// One raw mouse or keyboard event.
///
/// Mouse: flags, button flags, button data, x, y.
/// Keyboard: scan code, flags, virtual key, message.
#[repr(C)]
pub struct RawEvent {
    /// Number of the event held here, plus one; 0 while it is being written.
    pub number: AtomicU32,
    pub kind: AtomicU32,
    pub data: [AtomicI32; 5],
}

/// A device the app registered for raw input.
#[repr(C)]
pub struct RawDevice {
    pub hwnd: AtomicU64,
    /// Its `RIDEV_*` flags, with [`RAW_REGISTERED`]; 0 when not registered.
    pub flags: AtomicU32,
    /// For the mouse, 1 while the app hides the cursor. Shims before this
    /// field leave it at 0.
    pub note: AtomicU32,
}

#[repr(C)]
pub struct Shm {
    pub magic: AtomicU32,
    pub version: AtomicU32,

    // Written by the agent.
    /// The window the app should believe has the focus; 0 until it is known.
    pub window: AtomicU64,
    cursor: AtomicU64,
    pub keys: [AtomicU8; 256],
    /// How many times each key went down, so a short press is not missed.
    pub presses: [AtomicU32; 256],
    raw_next: AtomicU32,
    /// `TAKEN_*`, written by the shim. Shims before this field leave it at 0.
    pub taken: AtomicU32,
    raw: [RawEvent; RAW_EVENTS],

    // Written by the shim.
    pub raw_mouse: RawDevice,
    pub raw_keyboard: RawDevice,
    /// Hooks that are in place; 0 until the shim has started.
    pub hooks: AtomicU32,
    /// The app confined the cursor to `clip`.
    pub clipped: AtomicU32,
    pub clip: [AtomicI32; 4],
}

pub fn mapping_name(pid: u32) -> Vec<u16> {
    format!("Local\\vink-input-{pid}\0")
        .encode_utf16()
        .collect()
}

impl Shm {
    /// Notes down that the app got some of vink's input this way.
    pub fn take(&self, how: u32) {
        if self.taken.load(Ordering::Relaxed) & how != how {
            self.taken.fetch_or(how, Ordering::Relaxed);
        }
    }

    /// The agent has sent the app some input.
    pub fn was_sent_input(&self) -> bool {
        self.cursor() != (0, 0)
            || self.raw_next.load(Ordering::Acquire) != 0
            || self.presses.iter().any(|p| p.load(Ordering::Acquire) != 0)
    }

    pub fn cursor(&self) -> (i32, i32) {
        let both = self.cursor.load(Ordering::Acquire);
        (both as u32 as i32, (both >> 32) as u32 as i32)
    }

    pub fn set_cursor(&self, x: i32, y: i32) {
        let both = u64::from(x as u32) | (u64::from(y as u32) << 32);
        self.cursor.store(both, Ordering::Release);
    }

    /// The nearest point where the app lets the cursor be.
    pub fn confine(&self, x: i32, y: i32) -> (i32, i32) {
        if self.clipped.load(Ordering::Acquire) == 0 {
            return (x, y);
        }
        let [left, top, right, bottom] =
            std::array::from_fn(|i| self.clip[i].load(Ordering::Acquire));
        (
            x.min(right.saturating_sub(1)).max(left),
            y.min(bottom.saturating_sub(1)).max(top),
        )
    }

    pub fn set_key(&self, vk: u8, down: bool) {
        let key = &self.keys[vk as usize];
        let was = key.load(Ordering::Acquire);
        let mut now = was & KEY_TOGGLED;
        if down {
            now |= KEY_DOWN;
            if was & KEY_DOWN == 0 {
                now ^= KEY_TOGGLED;
                self.presses[vk as usize].fetch_add(1, Ordering::AcqRel);
            }
        }
        key.store(now, Ordering::Release);
    }

    pub fn is_down(&self, vk: u8) -> bool {
        self.keys[vk as usize].load(Ordering::Acquire) & KEY_DOWN != 0
    }

    /// Stores a raw event and returns the `lParam` its `WM_INPUT` carries.
    pub fn push_raw(&self, kind: u32, data: [i32; 5]) -> isize {
        let n = self.raw_next.fetch_add(1, Ordering::AcqRel);
        let slot = &self.raw[n as usize % RAW_EVENTS];
        slot.number.store(0, Ordering::Release);
        slot.kind.store(kind, Ordering::Release);
        for (to, from) in slot.data.iter().zip(data) {
            to.store(from, Ordering::Release);
        }
        slot.number.store(n.wrapping_add(1), Ordering::Release);
        ((u64::from(RAW_TAG) << 32) | u64::from(n)) as isize
    }

    /// The event a `WM_INPUT` names. `None` when it is not one of vink's, and
    /// `Some(None)` when the app was too late and it has been replaced.
    pub fn raw_event(&self, lparam: isize) -> Option<Option<(u32, [i32; 5])>> {
        let value = lparam as u64;
        if (value >> 32) as u32 != RAW_TAG {
            return None;
        }
        let n = value as u32;
        let slot = &self.raw[n as usize % RAW_EVENTS];
        let number = n.wrapping_add(1);
        if slot.number.load(Ordering::Acquire) != number {
            return Some(None);
        }
        let kind = slot.kind.load(Ordering::Acquire);
        let data = std::array::from_fn(|i| slot.data[i].load(Ordering::Acquire));
        // Replaced while it was read.
        Some((slot.number.load(Ordering::Acquire) == number).then_some((kind, data)))
    }
}
