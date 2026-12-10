//! Held keyboard key leases (`key_down` / `key_up`).
//!
//! Every key held through `key_down` carries a lease deadline (capped at
//! [`MAX_LEASE_MS`]) so a dead or forgetful client can never leave keys stuck
//! down inside the Child Session. A single background watchdog wakes at the
//! earliest deadline and sends `KEYEVENTF_KEYUP` for any expired key.
//! Persistent clients (such as `vink mcp`) also set `release_on_disconnect`,
//! releasing their held keys immediately if their pipe closes.

use std::collections::HashMap;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

use crate::input::{ScancodeKey, parse_key_combo, send_raw_key_down, send_raw_key_up};

/// Default hold lease when the caller omits `lease_ms`.
pub const DEFAULT_LEASE_MS: u64 = 5_000;
/// Minimum allowed lease duration.
pub const MIN_LEASE_MS: u64 = 100;
/// Maximum allowed lease duration so keys cannot stay stuck indefinitely.
pub const MAX_LEASE_MS: u64 = 60_000;

#[derive(Debug, Clone, Copy)]
struct HeldEntry {
    expires: Instant,
    /// Connection id if the key should also be released when that connection closes.
    disconnect_owner: Option<u64>,
}

struct LeaseTable {
    held: HashMap<ScancodeKey, HeldEntry>,
}

struct Manager {
    table: Mutex<LeaseTable>,
    wake: Condvar,
    releaser: fn(&[ScancodeKey]),
}

fn send_release(keys: &[ScancodeKey]) {
    if !keys.is_empty() {
        let _ = send_raw_key_up(keys);
    }
}

impl Manager {
    fn new(releaser: fn(&[ScancodeKey])) -> Self {
        Self {
            table: Mutex::new(LeaseTable {
                held: HashMap::new(),
            }),
            wake: Condvar::new(),
            releaser,
        }
    }

    fn key_down_with(
        &self,
        scancodes: &[ScancodeKey],
        lease: Duration,
        disconnect_owner: Option<u64>,
        press: impl FnOnce(&[ScancodeKey]) -> Result<()>,
    ) -> Result<Vec<ScancodeKey>> {
        if scancodes.is_empty() {
            bail!("No keys specified");
        }
        press(scancodes)?;
        let expires = Instant::now() + lease;
        let mut t = self.table.lock().unwrap_or_else(|e| e.into_inner());
        for &k in scancodes {
            t.held.insert(
                k,
                HeldEntry {
                    expires,
                    disconnect_owner,
                },
            );
        }
        let all: Vec<ScancodeKey> = t.held.keys().copied().collect();
        drop(t);
        self.wake.notify_one();
        Ok(all)
    }

    fn key_up_with(
        &self,
        scancodes: &[ScancodeKey],
        release: impl FnOnce(&[ScancodeKey]) -> Result<()>,
    ) -> Result<(Vec<ScancodeKey>, usize)> {
        let mut t = self.table.lock().unwrap_or_else(|e| e.into_inner());
        let to_release: Vec<ScancodeKey> = if scancodes.is_empty() {
            t.held.drain().map(|(k, _)| k).collect()
        } else {
            for &k in scancodes {
                t.held.remove(&k);
            }
            scancodes.to_vec()
        };
        let remaining = t.held.len();
        drop(t);
        if !to_release.is_empty() {
            release(&to_release)?;
        }
        self.wake.notify_one();
        Ok((to_release, remaining))
    }

    fn release_expired(&self, now: Instant) -> Option<Duration> {
        let mut t = self.table.lock().unwrap_or_else(|e| e.into_inner());
        let mut expired = Vec::new();
        let mut next: Option<Instant> = None;
        t.held.retain(|&k, entry| {
            if entry.expires <= now {
                expired.push(k);
                false
            } else {
                next = Some(next.map_or(entry.expires, |n| n.min(entry.expires)));
                true
            }
        });
        drop(t);
        if !expired.is_empty() {
            (self.releaser)(&expired);
        }
        next.map(|deadline| deadline.saturating_duration_since(Instant::now()))
    }

    fn release_for_connection(&self, conn_id: u64) -> usize {
        let mut t = self.table.lock().unwrap_or_else(|e| e.into_inner());
        let mut owned = Vec::new();
        t.held.retain(|&k, entry| {
            if entry.disconnect_owner == Some(conn_id) {
                owned.push(k);
                false
            } else {
                true
            }
        });
        drop(t);
        let count = owned.len();
        if !owned.is_empty() {
            (self.releaser)(&owned);
            self.wake.notify_one();
        }
        count
    }

    fn release_all(&self) -> usize {
        let mut t = self.table.lock().unwrap_or_else(|e| e.into_inner());
        let all: Vec<ScancodeKey> = t.held.drain().map(|(k, _)| k).collect();
        drop(t);
        let count = all.len();
        if !all.is_empty() {
            (self.releaser)(&all);
            self.wake.notify_one();
        }
        count
    }
}

fn manager() -> &'static Manager {
    static INSTANCE: OnceLock<Manager> = OnceLock::new();
    INSTANCE.get_or_init(|| {
        let m = Manager::new(send_release);
        std::thread::Builder::new()
            .name("vink-key-leases".into())
            .spawn(|| watchdog_loop(manager()))
            .expect("spawn key lease watchdog");
        m
    })
}

fn watchdog_loop(mgr: &Manager) {
    loop {
        let wait = mgr.release_expired(Instant::now());
        let t = mgr.table.lock().unwrap_or_else(|e| e.into_inner());
        if t.held.is_empty() {
            drop(mgr.wake.wait(t).unwrap_or_else(|e| e.into_inner()));
        } else if let Some(dur) = wait
            && !dur.is_zero()
        {
            drop(
                mgr.wake
                    .wait_timeout(t, dur)
                    .unwrap_or_else(|e| e.into_inner()),
            );
        }
    }
}

/// Flatten a list of key names or `+`-combos into scancodes.
pub fn parse_keys(keys: &[String]) -> Result<Vec<ScancodeKey>> {
    let mut out = Vec::new();
    for step in keys {
        for k in parse_key_combo(step)? {
            if !out.contains(&k) {
                out.push(k);
            }
        }
    }
    Ok(out)
}

/// Press and hold `keys` with a lease of `lease_ms` (clamped to 100..=60000 ms).
/// Returns `(clamped_lease_ms, held_count)`.
pub fn key_down(
    keys: &[String],
    lease_ms: u64,
    disconnect_owner: Option<u64>,
) -> Result<(u64, usize)> {
    let scancodes = parse_keys(keys)?;
    let clamped = lease_ms.clamp(MIN_LEASE_MS, MAX_LEASE_MS);
    let held = manager().key_down_with(
        &scancodes,
        Duration::from_millis(clamped),
        disconnect_owner,
        send_raw_key_down,
    )?;
    Ok((clamped, held.len()))
}

/// Release `keys`, or all currently held keys when `keys` is empty.
/// Returns `(released_count, remaining_held_count)`.
pub fn key_up(keys: &[String]) -> Result<(usize, usize)> {
    let scancodes = if keys.is_empty() {
        Vec::new()
    } else {
        parse_keys(keys)?
    };
    let (released, remaining) = manager().key_up_with(&scancodes, send_raw_key_up)?;
    Ok((released.len(), remaining))
}

/// Release every key owned by `conn_id` (when a client disconnects).
pub fn release_for_connection(conn_id: u64) -> usize {
    manager().release_for_connection(conn_id)
}

/// Release every currently held key (e.g. before agent shutdown).
pub fn release_all() -> usize {
    manager().release_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static RELEASED: AtomicUsize = AtomicUsize::new(0);

    fn count_release(keys: &[ScancodeKey]) {
        RELEASED.fetch_add(keys.len(), Ordering::SeqCst);
    }

    #[test]
    fn leases_expire_and_release_keys() {
        RELEASED.store(0, Ordering::SeqCst);
        let mgr = Manager::new(count_release);
        let w = parse_keys(&["W".into(), "Shift".into()]).unwrap();
        let held = mgr
            .key_down_with(&w, Duration::from_millis(40), Some(7), |_| Ok(()))
            .unwrap();
        assert_eq!(held.len(), 2);

        // Before expiry nothing is released.
        assert!(mgr.release_expired(Instant::now()).is_some());
        assert_eq!(RELEASED.load(Ordering::SeqCst), 0);

        // After expiry both keys are released.
        let future = Instant::now() + Duration::from_millis(100);
        assert!(mgr.release_expired(future).is_none());
        assert_eq!(RELEASED.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn disconnect_releases_only_owned_keys() {
        RELEASED.store(0, Ordering::SeqCst);
        let mgr = Manager::new(count_release);
        let w = parse_keys(&["W".into()]).unwrap();
        let s = parse_keys(&["S".into()]).unwrap();
        mgr.key_down_with(&w, Duration::from_secs(10), Some(1), |_| Ok(()))
            .unwrap();
        mgr.key_down_with(&s, Duration::from_secs(10), None, |_| Ok(()))
            .unwrap();

        assert_eq!(mgr.release_for_connection(1), 1);
        assert_eq!(RELEASED.load(Ordering::SeqCst), 1);
        assert_eq!(mgr.release_all(), 1);
        assert_eq!(RELEASED.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn empty_key_up_releases_all_held_keys() {
        let mgr = Manager::new(|_| {});
        let keys = parse_keys(&["A".into(), "D".into()]).unwrap();
        mgr.key_down_with(&keys, Duration::from_secs(5), None, |_| Ok(()))
            .unwrap();
        let (released, remaining) = mgr.key_up_with(&[], |_| Ok(())).unwrap();
        assert_eq!(released.len(), 2);
        assert_eq!(remaining, 0);
    }
}
