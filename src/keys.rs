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
//!
//! Mouse buttons that a person holds down in a live view (`live_input.rs`) are
//! kept here too. `key_up` does not release those.

use std::collections::HashMap;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

use crate::app_input::AppInput;
use crate::input::{
    ScancodeKey, parse_key_combo, send_mouse_button, send_raw_key_down, send_raw_key_up,
};
use crate::protocol::MouseButton;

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

/// Something that can be held down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Held {
    Key(ScancodeKey),
    Button(MouseButton),
}

/// A held key or button, and the window of the app it is held in; `None` for
/// the session's keyboard and mouse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct HeldKey {
    app: Option<isize>,
    key: Held,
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
        let input = match app.map(AppInput::of_window) {
            None => None,
            Some(Some(input)) => Some(input),
            // A closed app holds nothing.
            Some(None) => continue,
        };
        let mut scancodes = Vec::new();
        for held in keys.iter().filter(|k| k.app == app) {
            match held.key {
                Held::Key(key) => scancodes.push(key),
                Held::Button(button) => {
                    result = result.and(match &input {
                        None => send_mouse_button(button, false),
                        Some(app) => app.press(button, false, false),
                    });
                }
            }
        }
        if !scancodes.is_empty() {
            result = result.and(match &input {
                None => send_raw_key_up(&scancodes),
                Some(app) => app.keys_up(&scancodes),
            });
        }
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
        keys: &[Held],
        lease: Duration,
        disconnect_owner: Option<u64>,
        press: impl FnOnce() -> Result<()>,
    ) -> Result<usize> {
        if keys.is_empty() {
            bail!("No keys specified");
        }
        press()?;
        let expires = Instant::now() + lease;
        let mut t = self.table.lock().unwrap_or_else(|e| e.into_inner());
        for &k in keys {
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

    /// Releases `key` where the connection holds it, which may be another
    /// window than its client thinks; in `app` when it does not.
    fn let_go(&self, conn_id: u64, app: Option<isize>, key: Held) -> Result<()> {
        let mut t = self.table.lock().unwrap_or_else(|e| e.into_inner());
        let mut release = Vec::new();
        t.held.retain(|&k, entry| {
            let this = k.key == key && entry.disconnect_owner == Some(conn_id);
            if this {
                release.push(k);
            }
            !this
        });
        drop(t);
        if release.is_empty() {
            release.push(HeldKey { app, key });
        }
        self.wake.notify_one();
        (self.releaser)(&release)
    }

    /// Gives what a connection holds at least another `lease`.
    fn renew(&self, conn_id: u64, lease: Duration) {
        let expires = Instant::now() + lease;
        let mut t = self.table.lock().unwrap_or_else(|e| e.into_inner());
        for entry in t.held.values_mut() {
            if entry.disconnect_owner == Some(conn_id) {
                entry.expires = entry.expires.max(expires);
            }
        }
    }

    fn held_by(&self, conn_id: u64) -> usize {
        let t = self.table.lock().unwrap_or_else(|e| e.into_inner());
        let owned = |e: &&HeldEntry| e.disconnect_owner == Some(conn_id);
        t.held.values().filter(owned).count()
    }

    /// Releases `scancodes`, or every held key, in `app` or everywhere.
    /// Returns how many were released and how many stay held there.
    fn key_up(&self, app: Option<isize>, scancodes: &[ScancodeKey]) -> Result<(usize, usize)> {
        let named = |key: &Held| match key {
            Held::Key(key) => scancodes.is_empty() || scancodes.contains(key),
            Held::Button(_) => false,
        };
        let here = |k: &HeldKey| matches!(k.key, Held::Key(_)) && (app.is_none() || k.app == app);
        let mut t = self.table.lock().unwrap_or_else(|e| e.into_inner());
        let mut release: Vec<HeldKey> = t
            .held
            .keys()
            .filter(|k| here(k) && named(&k.key))
            .copied()
            .collect();
        // Named keys are released even if vink does not hold them.
        for key in scancodes.iter().map(|&key| Held::Key(key)) {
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
    let held: Vec<Held> = scancodes.iter().map(|&key| Held::Key(key)).collect();
    let clamped = lease_ms.clamp(MIN_LEASE_MS, MAX_LEASE_MS);
    let held = manager().key_down_with(
        app.map(AppInput::window),
        &held,
        Duration::from_millis(clamped),
        disconnect_owner,
        || {
            app.map_or_else(
                || send_raw_key_down(&scancodes),
                |a| a.keys_down(&scancodes),
            )
        },
    )?;
    Ok((clamped, held))
}

fn lease_of(ms: u64) -> Duration {
    Duration::from_millis(ms.clamp(MIN_LEASE_MS, MAX_LEASE_MS))
}

/// Presses a key or button for a live client, until [`let_go`], the end of the
/// lease or of its connection.
pub(crate) fn hold(
    app: Option<&AppInput>,
    item: Held,
    double: bool,
    lease_ms: u64,
    connection: u64,
) -> Result<()> {
    let press = || match (item, app) {
        (Held::Key(key), None) => send_raw_key_down(&[key]),
        (Held::Key(key), Some(app)) => app.keys_down(&[key]),
        (Held::Button(button), None) => send_mouse_button(button, true),
        (Held::Button(button), Some(app)) => app.press(button, true, double),
    };
    let place = app.map(AppInput::window);
    manager()
        .key_down_with(place, &[item], lease_of(lease_ms), Some(connection), press)
        .map(drop)
}

/// Releases what [`hold`] pressed for the connection.
pub(crate) fn let_go(app: Option<&AppInput>, item: Held, connection: u64) -> Result<()> {
    manager().let_go(connection, app.map(AppInput::window), item)
}

/// Gives what a live client holds another lease.
pub fn renew(connection: u64, lease_ms: u64) {
    manager().renew(connection, lease_of(lease_ms));
}

/// How many keys and buttons a connection holds.
pub fn held_by(connection: u64) -> usize {
    manager().held_by(connection)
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

    fn keys(names: &[String]) -> Vec<Held> {
        let keys = parse_keys(names).unwrap();
        keys.into_iter().map(Held::Key).collect()
    }

    fn released() -> usize {
        RELEASED.with_borrow(Vec::len)
    }

    #[test]
    fn leases_expire_and_release_keys() {
        let mgr = Manager::new(note_release);
        let w = keys(&["W".into(), "Shift".into()]);
        let held = mgr
            .key_down_with(None, &w, Duration::from_millis(40), Some(7), || Ok(()))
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
        let w = keys(&["W".into()]);
        let s = keys(&["S".into()]);
        mgr.key_down_with(None, &w, Duration::from_secs(10), Some(1), || Ok(()))
            .unwrap();
        mgr.key_down_with(None, &s, Duration::from_secs(10), None, || Ok(()))
            .unwrap();

        assert_eq!(mgr.release_for_connection(1), 1);
        assert_eq!(released(), 1);
        assert_eq!(mgr.release_all(), 1);
        assert_eq!(released(), 2);
    }

    #[test]
    fn empty_key_up_releases_all_held_keys() {
        let mgr = Manager::new(note_release);
        let a_and_d = keys(&["A".into(), "D".into()]);
        mgr.key_down_with(None, &a_and_d, Duration::from_secs(5), None, || Ok(()))
            .unwrap();
        assert_eq!(mgr.key_up(None, &[]).unwrap(), (2, 0));
        assert_eq!(released(), 2);
    }

    #[test]
    fn each_app_holds_its_own_keys() {
        let mgr = Manager::new(note_release);
        let w = keys(&["W".into()]);
        let scancode = parse_keys(&["W".into()]).unwrap();
        for app in [Some(1), Some(2), None] {
            let held = mgr.key_down_with(app, &w, Duration::from_secs(5), None, || Ok(()));
            assert_eq!(held.unwrap(), 1);
        }
        assert_eq!(mgr.key_up(Some(1), &scancode).unwrap(), (1, 0));
        let expected = HeldKey {
            app: Some(1),
            key: w[0],
        };
        RELEASED.with_borrow(|r| assert_eq!(r[..], [expected]));
        // Without an app, wherever it is still held.
        assert_eq!(mgr.key_up(None, &scancode).unwrap(), (2, 0));
        // A key vink does not hold goes to the session.
        assert_eq!(mgr.key_up(None, &scancode).unwrap(), (1, 0));
        RELEASED.with_borrow(|r| assert_eq!(r.last().unwrap().app, None));
    }
    #[test]
    fn a_live_client_holds_a_button_while_it_renews_it() {
        let mgr = Manager::new(note_release);
        let button = Held::Button(MouseButton::Left);
        let short = Duration::from_millis(40);
        for app in [None, Some(1)] {
            mgr.key_down_with(app, &[button], short, Some(7), || Ok(()))
                .unwrap();
        }
        assert_eq!((mgr.held_by(7), mgr.held_by(8)), (2, 0));
        // Releasing every key is not about the mouse.
        assert_eq!(mgr.key_up(None, &[]).unwrap(), (0, 0));

        mgr.renew(8, Duration::from_secs(60));
        mgr.renew(7, Duration::from_secs(5));
        let later = Instant::now() + Duration::from_secs(1);
        assert!(mgr.release_expired(later).is_some());
        assert_eq!(released(), 0);

        // Another client's is not touched, and the window may have changed.
        mgr.let_go(8, Some(2), button).unwrap();
        assert_eq!((released(), mgr.held_by(7)), (1, 2));
        mgr.let_go(7, Some(3), button).unwrap();
        assert_eq!((released(), mgr.held_by(7)), (3, 0));
    }

    #[test]
    fn x_buttons_release_on_lease_expiry_and_disconnect() {
        let mgr = Manager::new(note_release);
        let x1 = Held::Button(MouseButton::X1);
        let x2 = Held::Button(MouseButton::X2);

        // Both X1 and X2 held at once; both expire together.
        mgr.key_down_with(Some(10), &[x1], Duration::from_millis(40), Some(1), || {
            Ok(())
        })
        .unwrap();
        mgr.key_down_with(Some(10), &[x2], Duration::from_millis(40), Some(1), || {
            Ok(())
        })
        .unwrap();
        assert_eq!(mgr.held_by(1), 2);
        let future = Instant::now() + Duration::from_millis(100);
        assert!(mgr.release_expired(future).is_none());
        assert_eq!(mgr.held_by(1), 0);
        RELEASED.with_borrow(|r| {
            assert_eq!(r.len(), 2);
            assert!(r.contains(&HeldKey {
                app: Some(10),
                key: x1,
            }));
            assert!(r.contains(&HeldKey {
                app: Some(10),
                key: x2,
            }));
        });

        // Both X1 and X2 held at once; closing the connection releases both.
        RELEASED.with_borrow_mut(Vec::clear);
        mgr.key_down_with(None, &[x1], Duration::from_secs(10), Some(2), || Ok(()))
            .unwrap();
        mgr.key_down_with(Some(11), &[x2], Duration::from_secs(10), Some(2), || Ok(()))
            .unwrap();
        assert_eq!(mgr.release_for_connection(2), 2);
        assert_eq!(mgr.held_by(2), 0);
        RELEASED.with_borrow(|r| {
            assert_eq!(r.len(), 2);
            assert!(r.contains(&HeldKey { app: None, key: x1 }));
            assert!(r.contains(&HeldKey {
                app: Some(11),
                key: x2,
            }));
        });
    }
}
