//! The state of the user's Windows account, as far as it keeps the Child
//! Session from opening: Windows locks an account after a number of failed
//! logons, whatever program made them.

use std::time::{Duration, Instant};

use windows::Win32::NetworkManagement::NetManagement::{
    NetApiBufferFree, NetUserGetInfo, NetUserModalsGet, UF_ACCOUNTDISABLE, UF_LOCKOUT, USER_INFO_2,
    USER_MODALS_INFO_3,
};
use windows::core::PCWSTR;

/// `TIMEQ_FOREVER`: until an administrator unlocks it.
const FOREVER: u32 = u32::MAX;

/// When Windows locks a local account, and for how long.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockoutPolicy {
    /// Failed logons that lock it. 0 never does.
    pub threshold: u32,
    /// How long it stays locked. `None` until an administrator unlocks it.
    pub duration_s: Option<u64>,
    /// How long a failed logon counts.
    pub window_s: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccountState {
    pub locked: bool,
    pub disabled: bool,
    /// Failed logons that count towards the lock.
    pub failed_logons: u32,
}

/// Reads one level of information that NetAPI allocates.
fn read<T: Copy>(call: impl FnOnce(*mut *mut u8) -> u32) -> Option<T> {
    let mut buf: *mut u8 = std::ptr::null_mut();
    let status = call(&mut buf);
    if buf.is_null() {
        return None;
    }
    let value = (status == 0).then(|| unsafe { buf.cast::<T>().read_unaligned() });
    unsafe { NetApiBufferFree(Some(buf as *const _)) };
    value
}

pub fn lockout_policy() -> Option<LockoutPolicy> {
    let info: USER_MODALS_INFO_3 = read(|buf| unsafe { NetUserModalsGet(PCWSTR::null(), 3, buf) })?;
    Some(LockoutPolicy {
        threshold: info.usrmod3_lockout_threshold,
        duration_s: (info.usrmod3_lockout_duration != FOREVER)
            .then_some(info.usrmod3_lockout_duration.into()),
        window_s: info.usrmod3_lockout_observation_window.into(),
    })
}

/// The account this process runs as. `None` when this PC does not hold it,
/// like one of a domain.
pub fn state() -> Option<AccountState> {
    let name = std::env::var("USERNAME").ok()?;
    let name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let info: USER_INFO_2 =
        read(|buf| unsafe { NetUserGetInfo(PCWSTR::null(), PCWSTR(name.as_ptr()), 2, buf) })?;
    let flags = info.usri2_flags.0;
    Some(AccountState {
        locked: flags & UF_LOCKOUT.0 != 0,
        disabled: flags & UF_ACCOUNTDISABLE.0 != 0,
        failed_logons: info.usri2_bad_pw_count,
    })
}

/// Waits until the account is not locked, at most `max`. Asking does not
/// count as a logon. Returns whether it is open now.
pub fn wait_unlocked(max: Duration) -> bool {
    wait_until(max, Duration::from_secs(2), || {
        !state().is_some_and(|s| s.locked)
    })
}

fn wait_until(max: Duration, every: Duration, open: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + max;
    loop {
        if open() {
            return true;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        std::thread::sleep(every.min(left));
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn it_waits_only_as_long_as_it_was_told() {
        let tick = Duration::from_millis(1);
        assert!(wait_until(Duration::ZERO, tick, || true));
        assert!(!wait_until(Duration::ZERO, tick, || false));
        let asked = Cell::new(0);
        assert!(wait_until(Duration::from_secs(30), tick, || {
            asked.set(asked.get() + 1);
            asked.get() == 3
        }));
    }
}
