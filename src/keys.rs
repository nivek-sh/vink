//! Held keyboard key leases (`key_down` / `key_up`).
//!
//! Every key held through `key_down` carries a lease deadline (capped at
//! [`MAX_LEASE_MS`]) so a dead or forgetful client can never leave keys stuck
//! down inside the Child Session. A single background watchdog wakes at the
//! earliest deadline and releases any expired key.
//!
//! An app with a keyboard of its own (see `app_input.rs`) has its own held
//! keys: releasing a key in one app leaves it down in the others.
//! Persistent clients (such as `vink mcp`) also set `release_on_disconnect`,
//! releasing their held keys immediately if their pipe closes.

use std::collections::HashMap;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

use crate::app_input::AppInput;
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

/// A held key, and the window of the app it is held in; `None` for the
/// session's keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct HeldKey {
    app: Option<isize>,
    key: ScancodeKey,
}

struct LeaseTable {
    held: HashMap<HeldKey, HeldEntry>,
}

struct Manager {
    table: Mutex<LeaseTable>,
    wake: Condvar,
    releaser: fn(&[HeldKey]) -> Result<()>,
}

/// Releases each key where it is held.
fn send_release(keys: &[HeldKey]) -> Result<()> {
    let mut places: Vec<Option<isize>> = Vec::new();
    for k in keys {
        if !places.contains(&k.app) {
            places.push(k.app);
        }
    }
    let mut result = Ok(());
    for app in places {
        let keys: Vec<ScancodeKey> = keys
            .iter()
            .filter(|k| k.app == app)
            .map(|k| k.key)
            .collect();
        let released = match app {
            None => send_raw_key_up(&keys),
            // A closed app holds nothing.
            Some(window) => AppInput::of_window(window).map_or(Ok(()), |a| a.keys_up(&keys)),
        };
        result = result.and(released);
    }
    result
}

impl Manager {
    fn new(releaser: fn(&[HeldKey]) -> Result<()>) -> Self {
        Self {
            table: Mutex::new(LeaseTable {
                held: HashMap::new(),
            }),
            wake: Condvar::new(),
            releaser,
        }
    }

    /// Returns how many keys are held in the same place.
    fn key_down_with(
        &self,
        app: Option<isize>,
        scancodes: &[ScancodeKey],
        lease: Duration,
        disconnect_owner: Option<u64>,
        press: impl FnOnce(&[ScancodeKey]) -> Result<()>,
    ) -> Result<usize> {
        if scancodes.is_empty() {
            bail!("No keys specified");
        }
        press(scancodes)?;
        let expires = Instant::now() + lease;
        let mut t = self.table.lock().unwrap_or_else(|e| e.into_inner());
        for &k in scancodes {
            t.held.insert(
                HeldKey { app, key: k },
                HeldEntry {
                    expires,
                    disconnect_owner,
                },
            );
        }
        let held = t.held.keys().filter(|k| k.app == app).count();
        drop(t);
        self.wake.notify_one();
        Ok(held)
    }

    /// Releases `scancodes`, or every held key, in `app` or everywhere.
    /// Returns how many were released and how many stay held there.
    fn key_up(&self, app: Option<isize>, scancodes: &[ScancodeKey]) -> Result<(usize, usize)> {
        let here = |k: &HeldKey| app.is_none() || k.app == app;
        let mut t = self.table.lock().unwrap_or_else(|e| e.into_inner());
        let mut release: Vec<HeldKey> = t
            .held
            .keys()
            .filter(|k| here(k) && (scancodes.is_empty() || scancodes.contains(&k.key)))
            .copied()
            .collect();
        // Named keys are released even if vink does not hold them.
        for &key in scancodes {
            if !release.iter().any(|k| k.key == key) {
                release.push(HeldKey { app, key });
            }
        }
        for k in &release {
            t.held.remove(k);
        }
        let remaining = t.held.keys().filter(|k| here(k)).count();
        drop(t);
        self.wake.notify_one();
        if !release.is_empty() {
            (self.releaser)(&release)?;
        }
        Ok((release.len(), remaining))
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
            let _ = (self.releaser)(&expired);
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
            let _ = (self.releaser)(&owned);
            self.wake.notify_one();
        }
        count
    }

    fn release_all(&self) -> usize {
        let mut t = self.table.lock().unwrap_or_else(|e| e.into_inner());
        let all: Vec<HeldKey> = t.held.drain().map(|(k, _)| k).collect();
        drop(t);
        let count = all.len();
        if !all.is_empty() {
            let _ = (self.releaser)(&all);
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
    app: Option<&AppInput>,
    keys: &[String],
    lease_ms: u64,
    disconnect_owner: Option<u64>,
) -> Result<(u64, usize)> {
    let scancodes = parse_keys(keys)?;
    let clamped = lease_ms.clamp(MIN_LEASE_MS, MAX_LEASE_MS);
    let held = manager().key_down_with(
        app.map(AppInput::window),
        &scancodes,
        Duration::from_millis(clamped),
        disconnect_owner,
        |keys| app.map_or_else(|| send_raw_key_down(keys), |a| a.keys_down(keys)),
    )?;
    Ok((clamped, held))
}

/// Release `keys`, or all currently held keys when `keys` is empty, in one
/// app with its own keyboard or everywhere.
/// Returns `(released_count, remaining_held_count)`.
pub fn key_up(app: Option<&AppInput>, keys: &[String]) -> Result<(usize, usize)> {
    let scancodes = if keys.is_empty() {
        Vec::new()
    } else {
        parse_keys(keys)?
    };
    manager().key_up(app.map(AppInput::window), &scancodes)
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
    use std::cell::RefCell;

    thread_local! {
        static RELEASED: RefCell<Vec<HeldKey>> = const { RefCell::new(Vec::new()) };
    }

    fn note_release(keys: &[HeldKey]) -> Result<()> {
        RELEASED.with_borrow_mut(|r| r.extend(keys));
        Ok(())
    }

    fn released() -> usize {
        RELEASED.with_borrow(Vec::len)
    }

    #[test]
    fn leases_expire_and_release_keys() {
        let mgr = Manager::new(note_release);
        let w = parse_keys(&["W".into(), "Shift".into()]).unwrap();
        let held = mgr
            .key_down_with(None, &w, Duration::from_millis(40), Some(7), |_| Ok(()))
            .unwrap();
        assert_eq!(held, 2);

        // Before expiry nothing is released.
        assert!(mgr.release_expired(Instant::now()).is_some());
        assert_eq!(released(), 0);

        // After expiry both keys are released.
        let future = Instant::now() + Duration::from_millis(100);
        assert!(mgr.release_expired(future).is_none());
        assert_eq!(released(), 2);
    }

    #[test]
    fn disconnect_releases_only_owned_keys() {
        let mgr = Manager::new(note_release);
        let w = parse_keys(&["W".into()]).unwrap();
        let s = parse_keys(&["S".into()]).unwrap();
        mgr.key_down_with(None, &w, Duration::from_secs(10), Some(1), |_| Ok(()))
            .unwrap();
        mgr.key_down_with(None, &s, Duration::from_secs(10), None, |_| Ok(()))
            .unwrap();

        assert_eq!(mgr.release_for_connection(1), 1);
        assert_eq!(released(), 1);
        assert_eq!(mgr.release_all(), 1);
        assert_eq!(released(), 2);
    }

    #[test]
    fn empty_key_up_releases_all_held_keys() {
        let mgr = Manager::new(note_release);
        let keys = parse_keys(&["A".into(), "D".into()]).unwrap();
        mgr.key_down_with(None, &keys, Duration::from_secs(5), None, |_| Ok(()))
            .unwrap();
        assert_eq!(mgr.key_up(None, &[]).unwrap(), (2, 0));
        assert_eq!(released(), 2);
    }

    #[test]
    fn each_app_holds_its_own_keys() {
        let mgr = Manager::new(note_release);
        let w = parse_keys(&["W".into()]).unwrap();
        for app in [Some(1), Some(2), None] {
            let held = mgr.key_down_with(app, &w, Duration::from_secs(5), None, |_| Ok(()));
            assert_eq!(held.unwrap(), 1);
        }
        assert_eq!(mgr.key_up(Some(1), &w).unwrap(), (1, 0));
        let expected = HeldKey {
            app: Some(1),
            key: w[0],
        };
        RELEASED.with_borrow(|r| assert_eq!(r[..], [expected]));
        // Without an app, wherever it is still held.
        assert_eq!(mgr.key_up(None, &w).unwrap(), (2, 0));
        // A key vink does not hold goes to the session.
        assert_eq!(mgr.key_up(None, &w).unwrap(), (1, 0));
        RELEASED.with_borrow(|r| assert_eq!(r.last().unwrap().app, None));
    }
}
