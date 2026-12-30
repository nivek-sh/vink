//! Who controls each app: the agent, or a person at a live view.
//!
//! An app is the agent's until a person presses something in it (`live_input`
//! with a control lease). From then on every other client's input to that app
//! is refused, the orders that were waiting or half done are cancelled, and
//! what they held down goes up. The person gives control back explicitly, or
//! loses it when the connection closes or the lease ends.
//!
//! [`Turns`] is the state machine: no clock, window or thread of its own. One
//! counter orders everything that happens. A request takes its value when it
//! arrives ([`Turns::accept`]) and each change of control raises it, so a
//! request knows whether control changed since, also when the person has given
//! it back already.
//!
//! The rest of the file applies it to the agent's threads. A request runs with
//! its [`Order`] on the thread, says which app it is about ([`aim_at_window`])
//! and sends each event through [`send`], which holds the table's lock: a
//! change of control comes before the event or after it, never in between.
//! Code without an order on its thread is not limited.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, WindowFromPoint,
};

use crate::protocol::ErrorCode;

/// How long a person keeps control without a sign from their view.
pub const DEFAULT_LEASE_MS: u64 = 10_000;
pub const MIN_LEASE_MS: u64 = 1_000;
pub const MAX_LEASE_MS: u64 = 600_000;

/// How late a pause notices that control changed. It sleeps in steps instead
/// of waiting on a condition variable, which only wakes on Windows' 15.6 ms
/// ticks and would blur every key hold and mouse movement.
const PAUSE_STEP: Duration = Duration::from_millis(10);

/// The app control is about: a run with all its processes, or a process that
/// no run owns.
#[derive(Debug, Clone, Default)]
pub struct Place {
    pub run: Option<String>,
    /// Only to name the run.
    pub label: Option<String>,
    /// 0 when only the run is known.
    pub pid: u32,
}

impl Place {
    /// Whether both are the same app. A process may join a run after a person
    /// took control of it, so it also counts by itself.
    pub fn is(&self, other: &Place) -> bool {
        match (&self.run, &other.run) {
            (Some(a), Some(b)) => a == b,
            _ => self.pid != 0 && self.pid == other.pid,
        }
    }

    /// The arguments of `vink control` that name it.
    fn flag(&self) -> String {
        match &self.run {
            Some(run) => format!("--run {run}"),
            None => format!("--pid {}", self.pid),
        }
    }
}

impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.run {
            Some(run) => f.write_str(&crate::runs::describe(run, self.label.as_deref())),
            None => write!(f, "process {}", self.pid),
        }
    }
}

/// Why an order may not go on.
#[derive(Debug, Clone)]
pub enum Refusal {
    /// A person has control now.
    PersonInControl(Place),
    /// Control changed after the order arrived; it is the agent's again.
    ControlChanged(Place),
}

impl Refusal {
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::PersonInControl(_) => ErrorCode::PersonInControl,
            Self::ControlChanged(_) => ErrorCode::ControlChanged,
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PersonInControl(place) => write!(
                f,
                "A person has control of {place}, so this input was not sent, or stopped halfway. Wait until they give it back: `vink control status {flag} --wait 60000`, or vink_control with wait_ms. They do so from the menu of their view's window, by closing the view, or with `vink control release {flag}`. Screenshots and other reads still work.",
                flag = place.flag()
            ),
            Self::ControlChanged(place) => write!(
                f,
                "A person took control of {place} since this input was asked for, so it was cancelled, or stopped halfway, and what it held was released. Control is back with the agent: look at the app again before sending new input.",
            ),
        }
    }
}

impl std::error::Error for Refusal {}

#[derive(Debug, Clone, Copy)]
struct Person {
    connection: u64,
    since: Instant,
    lease: Duration,
    expires: Instant,
}

#[derive(Debug)]
struct Seat {
    place: Place,
    person: Option<Person>,
    /// The counter when control last changed.
    changed_at: u64,
}

/// The state machine. Apps without a seat were always the agent's.
#[derive(Debug, Default)]
pub struct Turns {
    clock: u64,
    seats: Vec<Seat>,
    /// Orders that have not finished, by the counter when they arrived.
    orders: BTreeMap<u64, usize>,
    /// Connections that are still open: only those can have control.
    open: HashSet<u64>,
}

impl Turns {
    pub fn connect(&mut self, connection: u64) {
        self.open.insert(connection);
    }

    /// The connection closed: it loses control everywhere, and a request of it
    /// that is still running cannot take it again. Returns where it had it.
    pub fn disconnect(&mut self, connection: u64) -> Vec<Place> {
        self.open.remove(&connection);
        self.free(|_, person| person.connection == connection)
    }

    /// A request arrived. [`Turns::finish`] it with the value this returns.
    pub fn accept(&mut self) -> u64 {
        *self.orders.entry(self.clock).or_default() += 1;
        self.clock
    }

    pub fn finish(&mut self, accepted: u64) {
        if let Some(n) = self.orders.get_mut(&accepted) {
            *n -= 1;
            if *n == 0 {
                self.orders.remove(&accepted);
            }
        }
        self.forget();
    }

    /// Forgets the free seats that no running order can be older than.
    fn forget(&mut self) {
        let oldest = self.orders.keys().next().copied().unwrap_or(self.clock);
        self.seats
            .retain(|s| s.person.is_some() || s.changed_at > oldest);
    }

    /// A person takes control, or keeps it. Returns whether control changed
    /// hands, or `None` for a connection that closed. The last person to ask
    /// has it.
    pub fn take(
        &mut self,
        place: &Place,
        connection: u64,
        lease: Duration,
        now: Instant,
    ) -> Option<bool> {
        if !self.open.contains(&connection) {
            return None;
        }
        let person = Person {
            connection,
            since: now,
            lease,
            expires: now + lease,
        };
        let mut known = false;
        let mut changed = false;
        for seat in self.seats.iter_mut().filter(|s| s.place.is(place)) {
            known = true;
            if seat.place.run.is_none() {
                seat.place = place.clone();
            }
            match &mut seat.person {
                Some(p) if p.connection == connection => {
                    p.lease = lease;
                    p.expires = now + lease;
                }
                theirs => {
                    *theirs = Some(person);
                    self.clock += 1;
                    seat.changed_at = self.clock;
                    changed = true;
                }
            }
        }
        if !known {
            self.clock += 1;
            self.seats.push(Seat {
                place: place.clone(),
                person: Some(person),
                changed_at: self.clock,
            });
            changed = true;
        }
        Some(changed)
    }

    /// A sign of life from a view: it keeps the control it has.
    pub fn renew(&mut self, connection: u64, now: Instant) {
        for person in self.seats.iter_mut().filter_map(|s| s.person.as_mut()) {
            if person.connection == connection {
                person.expires = now + person.lease;
            }
        }
    }

    /// Gives control back to the agent where `which` says so. Returns those
    /// apps, so that what was held there goes up.
    fn free(&mut self, which: impl Fn(&Place, &Person) -> bool) -> Vec<Place> {
        let mut freed = Vec::new();
        for seat in &mut self.seats {
            if let Some(person) = seat.person
                && which(&seat.place, &person)
            {
                seat.person = None;
                // Also a change: what was asked for meanwhile is old too.
                self.clock += 1;
                seat.changed_at = self.clock;
                freed.push(seat.place.clone());
            }
        }
        self.forget();
        freed
    }

    /// Gives back what belongs to views that went silent.
    pub fn expire(&mut self, now: Instant) -> Vec<Place> {
        if self.seats.iter().all(|s| s.person.is_none()) {
            return Vec::new();
        }
        self.free(|_, person| person.expires <= now)
    }

    /// Whether a request of `connection` that arrived at `accepted` may act on
    /// `place`.
    pub fn check(&self, place: &Place, connection: u64, accepted: u64) -> Result<(), Refusal> {
        for seat in self.seats.iter().filter(|s| s.place.is(place)) {
            match seat.person {
                Some(p) if p.connection == connection => {}
                Some(_) => return Err(Refusal::PersonInControl(seat.place.clone())),
                None if seat.changed_at > accepted => {
                    return Err(Refusal::ControlChanged(seat.place.clone()));
                }
                None => {}
            }
        }
        Ok(())
    }

    fn person(&self, place: &Place) -> Option<&Person> {
        self.seats
            .iter()
            .filter(|s| s.place.is(place))
            .find_map(|s| s.person.as_ref())
    }

    fn held(&self) -> impl Iterator<Item = (&Place, &Person)> {
        self.seats
            .iter()
            .filter_map(|s| Some((&s.place, s.person.as_ref()?)))
    }
}

/// Who controls an app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Controller {
    /// Commands, MCP tools and other programs.
    Agent,
    /// Someone at a live view.
    Person,
}

/// Who controls one app, as `control` answers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ControlState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_label: Option<String>,
    /// The process, when no run owns it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub controller: Controller,
    /// How long the person has had control.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_ms: Option<u64>,
    /// When the person loses it if their view stays silent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_left_ms: Option<u64>,
}

/// The answer of `control`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ControlReport {
    /// The app that was asked about, or every app a person controls.
    pub apps: Vec<ControlState>,
    /// No person controls any of them, also after waiting.
    pub free: bool,
    /// Apps that this request gave back to the agent.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub released: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

fn state_of(place: &Place, person: Option<&Person>, now: Instant) -> ControlState {
    let ms = |d: Duration| d.as_millis() as u64;
    ControlState {
        run_id: place.run.clone(),
        run_label: place.label.clone(),
        pid: (place.run.is_none() && place.pid != 0).then_some(place.pid),
        controller: person.map_or(Controller::Agent, |_| Controller::Person),
        for_ms: person.map(|p| ms(now.saturating_duration_since(p.since))),
        lease_left_ms: person.map(|p| ms(p.expires.saturating_duration_since(now))),
    }
}

// What follows applies the state machine to the agent's threads.
//
// Locks are taken in this order: runs, this table, then the held keys and the
// gamepads. So nothing here may ask for a run while it holds the table.

static TABLE: Mutex<Option<Turns>> = Mutex::new(None);

/// For a test where a person controls the window in front, and for one that
/// types in it: neither may run during the other.
#[cfg(test)]
pub static FRONT: Mutex<()> = Mutex::new(());
/// Control was given back.
static FREED: Condvar = Condvar::new();

struct Table(MutexGuard<'static, Option<Turns>>);

impl std::ops::Deref for Table {
    type Target = Turns;
    fn deref(&self) -> &Turns {
        self.0.as_ref().expect("set by `table`")
    }
}

impl std::ops::DerefMut for Table {
    fn deref_mut(&mut self) -> &mut Turns {
        self.0.as_mut().expect("set by `table`")
    }
}

/// The table, without the people whose lease ended.
fn table() -> Table {
    debug_assert!(!sending(), "this thread would wait for itself");
    let mut guard = TABLE.lock().unwrap_or_else(PoisonError::into_inner);
    let freed = guard.get_or_insert_default().expire(Instant::now());
    let table = Table(guard);
    let_go(&freed);
    table
}

/// Releases what people who lost control held. The caller holds the table, so
/// that no order of the agent presses anything before.
fn let_go(freed: &[Place]) {
    for place in freed {
        crate::keys::release_place(place, None);
    }
    if !freed.is_empty() {
        FREED.notify_all();
    }
}

struct Current {
    accepted: u64,
    connection: u64,
    /// The apps it is about; the last one is where it sends now. It may go on
    /// only while it may act on all of them, so a batch stops as a whole.
    aims: Vec<Place>,
    /// Inside [`send`], which already has the lock.
    sending: bool,
    /// The process of the window it aims at, if Windows drops its input.
    deaf: Option<u32>,
}

thread_local! {
    static CURRENT: RefCell<Option<Current>> = const { RefCell::new(None) };
}

/// A request from the moment it arrives until it ends.
pub struct Order {
    accepted: u64,
    connection: u64,
}

impl Order {
    pub fn accept(connection: u64) -> Self {
        Self {
            accepted: table().accept(),
            connection,
        }
    }

    /// Runs the rest of the thread's work, until the guard goes, as this order.
    pub fn enter(&self) -> Entered {
        CURRENT.set(Some(Current {
            accepted: self.accepted,
            connection: self.connection,
            aims: Vec::new(),
            sending: false,
            deaf: None,
        }));
        Entered(())
    }
}

impl Drop for Order {
    fn drop(&mut self) {
        table().finish(self.accepted);
    }
}

pub struct Entered(());

impl Drop for Entered {
    fn drop(&mut self) {
        CURRENT.set(None);
    }
}

pub fn connect(connection: u64) {
    table().connect(connection);
}

pub fn disconnect(connection: u64) {
    let mut table = table();
    let freed = table.disconnect(connection);
    let_go(&freed);
}

pub fn place_of_pid(pid: u32) -> Place {
    let (run, label) = match crate::runs::run_for_pid(pid) {
        Some((run, label)) => (Some(run), label),
        None => (None, None),
    };
    Place { run, label, pid }
}

pub fn place_of_run(run_id: &str) -> Place {
    Place {
        run: Some(run_id.into()),
        ..Place::default()
    }
}

pub fn place_of_window(window: isize) -> Option<Place> {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(HWND(window as *mut _), Some(&mut pid)) };
    (pid != 0).then(|| place_of_pid(pid))
}

fn has_order() -> bool {
    CURRENT.with_borrow(Option::is_some)
}

/// Inside [`send`], with the table locked by this thread.
fn sending() -> bool {
    CURRENT.with_borrow(|c| c.as_ref().is_some_and(|c| c.sending))
}

fn refusal_of(table: &Turns, current: &Current) -> Result<(), Refusal> {
    current
        .aims
        .iter()
        .try_for_each(|place| table.check(place, current.connection, current.accepted))
}

/// Whether the order on this thread may go on.
pub fn check() -> Result<(), Refusal> {
    CURRENT.with_borrow(|current| match current {
        Some(current) if !current.sending && !current.aims.is_empty() => {
            refusal_of(&table(), current)
        }
        _ => Ok(()),
    })
}

/// From now on the order on this thread acts on `place`.
pub fn aim_at(place: Place) -> Result<(), Refusal> {
    CURRENT.with_borrow_mut(|current| {
        if let Some(current) = current {
            current.aims.retain(|p| !p.is(&place));
            current.aims.push(place);
        }
    });
    check()
}

/// The same for the app of a process.
pub fn aim_at_pid(pid: u32) -> Result<(), Refusal> {
    match has_order() {
        true => aim_at(place_of_pid(pid)),
        false => Ok(()),
    }
}

/// The same for the app of a window. A window that is gone is no one's.
pub fn aim_at_window(window: isize) -> Result<(), Refusal> {
    match has_order().then(|| place_of_window(window)).flatten() {
        Some(place) => {
            let deaf = Some(place.pid).filter(|&pid| crate::rights::refuses_input(pid));
            CURRENT.with_borrow_mut(|c| {
                if let Some(current) = c {
                    current.deaf = deaf;
                }
            });
            aim_at(place)
        }
        None => Ok(()),
    }
}

/// The process of the last window the order on this thread aimed at, if
/// Windows drops the input sent to it. Asking forgets it.
pub fn take_deaf() -> Option<u32> {
    CURRENT.with_borrow_mut(|c| c.as_mut().and_then(|c| c.deaf.take()))
}

/// The same for the window in front, which gets keys without a target.
pub fn aim_at_front() -> Result<(), Refusal> {
    aim_at_window(unsafe { GetForegroundWindow() }.0 as isize)
}

/// The same for the window at a point of the screen.
pub fn aim_at_point((x, y): (i32, i32)) -> Result<(), Refusal> {
    aim_at_window(unsafe { WindowFromPoint(POINT { x, y }) }.0 as isize)
}

/// The app the order on this thread sends to now.
pub fn aimed() -> Option<Place> {
    CURRENT.with_borrow(|c| c.as_ref().and_then(|c| c.aims.last().cloned()))
}

/// Sends input for the order on this thread, unless control changed. `f` runs
/// with the table locked, so it must be short and may not ask for a run.
pub fn send<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    send_to(None, f)
}

/// [`send`] for the session's keyboard, which types in whatever window is in
/// front: another app may have come forward since the order aimed.
pub fn send_to_front<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    // As when a held key is sent: this thread has the table already.
    if sending() {
        return f();
    }
    let someone = has_order() && table().held().next().is_some();
    let front = someone
        .then(|| place_of_window(unsafe { GetForegroundWindow() }.0 as isize))
        .flatten();
    send_to(front.as_ref(), f)
}

fn send_to<T>(also: Option<&Place>, f: impl FnOnce() -> Result<T>) -> Result<T> {
    struct Sent;
    impl Drop for Sent {
        fn drop(&mut self) {
            CURRENT.with_borrow_mut(|c| {
                if let Some(c) = c {
                    c.sending = false;
                }
            });
        }
    }

    if !CURRENT.with_borrow(|c| c.as_ref().is_some_and(|c| !c.sending)) {
        return f();
    }
    let table = table();
    CURRENT.with_borrow_mut(|current| {
        let Some(current) = current else {
            return Ok(());
        };
        refusal_of(&table, current)?;
        if let Some(place) = also
            && table
                .person(place)
                .is_some_and(|p| p.connection != current.connection)
        {
            return Err(Refusal::PersonInControl(place.clone()));
        }
        current.sending = true;
        Ok(())
    })?;
    let _sent = Sent;
    let result = f();
    drop(table);
    result
}

/// Sleeps, unless control changes for the order on this thread.
pub fn pause(duration: Duration) -> Result<(), Refusal> {
    if !has_order() {
        std::thread::sleep(duration);
        return Ok(());
    }
    let end = Instant::now() + duration;
    loop {
        check()?;
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        std::thread::sleep(left.min(PAUSE_STEP));
    }
}

fn lease_of(ms: u64) -> Duration {
    Duration::from_millis(ms.clamp(MIN_LEASE_MS, MAX_LEASE_MS))
}

/// The person at `connection` takes control of an app. Everything others hold
/// down there goes up before this returns.
pub fn take(place: &Place, connection: u64, lease_ms: u64) {
    let mut table = table();
    if table.take(place, connection, lease_of(lease_ms), Instant::now()) == Some(true) {
        crate::keys::release_place(place, Some(connection));
        crate::gamepad::release_place(place);
    }
}

pub fn renew(connection: u64) {
    table().renew(connection, Instant::now());
}

/// Whether a person controls `place`, and whether it is `connection`.
pub fn controller_of(place: &Place, connection: u64) -> (Controller, bool) {
    match table().person(place) {
        Some(p) => (Controller::Person, p.connection == connection),
        None => (Controller::Agent, false),
    }
}

/// Notes who controls each window's app, where a person does.
pub fn mark_windows(windows: &mut [crate::protocol::WindowInfo]) {
    let table = table();
    if table.held().next().is_none() {
        return;
    }
    for w in windows {
        let place = Place {
            run: w.run_id.clone(),
            label: None,
            pid: w.pid,
        };
        w.controller = table.person(&place).map(|_| Controller::Person);
    }
}

/// The connections of the people who control something.
pub fn people() -> Vec<u64> {
    table().held().map(|(_, p)| p.connection).collect()
}

/// Forgets the person of `place`, or everyone, whose app ended.
fn drop_ended(place: Option<&Place>) {
    let held: Vec<Place> = table()
        .held()
        .filter(|(held, _)| place.is_none_or(|p| held.is(p)))
        .map(|(held, _)| held.clone())
        .collect();
    let ended: Vec<Place> = held
        .into_iter()
        .filter(|place| {
            let run = place.run.as_deref();
            !crate::gamepad::process_alive(place.pid) && !run.is_some_and(crate::runs::is_running)
        })
        .collect();
    if !ended.is_empty() {
        let mut table = table();
        let freed = table.free(|place, _| ended.iter().any(|e| e.is(place)));
        let_go(&freed);
    }
}

/// Who controls `place`, or every app that a person controls. Waits up to
/// `wait` until no person does.
pub fn status(place: Option<&Place>, wait: Duration) -> ControlReport {
    let end = Instant::now() + wait;
    loop {
        drop_ended(place);
        let table = table();
        let now = Instant::now();
        let apps: Vec<ControlState> = match place {
            Some(place) => vec![state_of(place, table.person(place), now)],
            None => table
                .held()
                .map(|(place, person)| state_of(place, Some(person), now))
                .collect(),
        };
        let free = apps.iter().all(|a| a.controller == Controller::Agent);
        if free || now >= end {
            return ControlReport {
                apps,
                free,
                released: 0,
            };
        }
        // Leases end by themselves, so look again now and then.
        let step = (end - now).min(Duration::from_millis(200));
        drop(
            FREED
                .wait_timeout(table.0, step)
                .unwrap_or_else(PoisonError::into_inner),
        );
    }
}

/// Gives an app back to the agent, whoever has it; without one, everything
/// `connection` controls.
pub fn release(place: Option<&Place>, connection: u64) -> ControlReport {
    let released = {
        let mut table = table();
        let freed = table.free(|at, person| match place {
            Some(place) => at.is(place),
            None => person.connection == connection,
        });
        let_go(&freed);
        freed.len()
    };
    ControlReport {
        released,
        ..status(place, Duration::ZERO)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: u64 = 1;
    const OTHER_VIEW: u64 = 2;
    const AGENT: u64 = 3;
    const LEASE: Duration = Duration::from_secs(10);

    fn run(id: &str) -> Place {
        place_of_run(id)
    }

    fn pid(pid: u32) -> Place {
        Place {
            pid,
            ..Place::default()
        }
    }

    fn turns() -> Turns {
        let mut turns = Turns::default();
        for connection in [VIEW, OTHER_VIEW, AGENT] {
            turns.connect(connection);
        }
        turns
    }

    fn code(result: Result<(), Refusal>) -> Option<&'static str> {
        result.err().map(|r| match r {
            Refusal::PersonInControl(_) => "person",
            Refusal::ControlChanged(_) => "changed",
        })
    }

    #[test]
    fn a_batch_stops_when_a_person_takes_its_app_and_the_others_go_on() {
        let mut t = turns();
        let now = Instant::now();
        let (a, b) = (run("a"), run("b"));
        let batch_a = t.accept();
        let batch_b = t.accept();
        assert_eq!(code(t.check(&a, AGENT, batch_a)), None, "first step");

        assert_eq!(t.take(&a, VIEW, LEASE, now), Some(true));
        assert_eq!(code(t.check(&a, AGENT, batch_a)), Some("person"));
        assert_eq!(code(t.check(&b, AGENT, batch_b)), None, "another app");
        assert_eq!(code(t.check(&a, VIEW, batch_a)), None, "the person");

        // Still cancelled once the person is done; only a new order runs.
        let sent_meanwhile = t.accept();
        assert_eq!(t.free(|place, _| place.is(&a)).len(), 1);
        assert_eq!(code(t.check(&a, AGENT, batch_a)), Some("changed"));
        assert_eq!(code(t.check(&a, AGENT, sent_meanwhile)), Some("changed"));
        assert_eq!(code(t.check(&b, AGENT, batch_b)), None);
        let new = t.accept();
        assert_eq!(code(t.check(&a, AGENT, new)), None);
    }

    #[test]
    fn the_last_person_to_ask_has_control() {
        let mut t = turns();
        let now = Instant::now();
        let a = run("a");
        assert_eq!(t.take(&a, VIEW, LEASE, now), Some(true));
        assert_eq!(t.take(&a, VIEW, LEASE, now), Some(false), "has it already");
        let click = t.accept();
        assert_eq!(code(t.check(&a, VIEW, click)), None);
        assert_eq!(t.take(&a, OTHER_VIEW, LEASE, now), Some(true));
        assert_eq!(code(t.check(&a, VIEW, click)), Some("person"));
        // The first view closes later, and takes nothing from the second.
        assert!(t.disconnect(VIEW).is_empty());
        assert_eq!(t.person(&a).unwrap().connection, OTHER_VIEW);
    }

    #[test]
    fn a_lost_connection_gives_control_back_and_cannot_take_it_again() {
        let mut t = turns();
        let now = Instant::now();
        let (a, b) = (run("a"), run("b"));
        t.take(&a, VIEW, LEASE, now);
        t.take(&b, OTHER_VIEW, LEASE, now);
        let waiting = t.accept();
        let freed = t.disconnect(VIEW);
        assert!(freed.len() == 1 && freed[0].is(&a));
        assert_eq!(code(t.check(&a, AGENT, waiting)), Some("changed"));
        let new = t.accept();
        assert_eq!(code(t.check(&a, AGENT, new)), None);
        assert_eq!(code(t.check(&b, AGENT, new)), Some("person"));
        // A click of the closed view that was still on its way.
        assert_eq!(t.take(&a, VIEW, LEASE, now), None);
        assert_eq!(code(t.check(&a, AGENT, new)), None);
    }

    #[test]
    fn a_view_that_hangs_loses_control_when_its_lease_ends() {
        let mut t = turns();
        let now = Instant::now();
        let a = run("a");
        t.take(&a, VIEW, LEASE, now);
        assert!(t.expire(now + LEASE / 2).is_empty());
        t.renew(VIEW, now + LEASE / 2);
        t.renew(OTHER_VIEW, now + LEASE * 9);
        assert!(t.expire(now + LEASE).is_empty(), "it was renewed");
        let waiting = t.accept();
        assert_eq!(t.expire(now + LEASE * 2).len(), 1);
        assert_eq!(code(t.check(&a, AGENT, waiting)), Some("changed"));
        let new = t.accept();
        assert_eq!(code(t.check(&a, AGENT, new)), None);
        // It wakes up: a click takes control again, asking about it does not.
        t.renew(VIEW, now + LEASE * 2);
        assert!(t.person(&a).is_none());
        assert_eq!(t.take(&a, VIEW, LEASE, now + LEASE * 2), Some(true));
    }

    #[test]
    fn a_process_keeps_its_person_when_it_turns_out_to_be_of_a_run() {
        let mut t = turns();
        let now = Instant::now();
        t.take(&pid(7), VIEW, LEASE, now);
        let order = t.accept();
        let known = Place { pid: 7, ..run("a") };
        assert_eq!(code(t.check(&known, AGENT, order)), Some("person"));
        assert_eq!(
            code(t.check(&run("a"), AGENT, order)),
            None,
            "not known yet"
        );
        assert_eq!(t.take(&known, VIEW, LEASE, now), Some(false));
        assert_eq!(code(t.check(&run("a"), AGENT, order)), Some("person"));
        assert_eq!(code(t.check(&pid(8), AGENT, order)), None);
        // Unknown processes are not all the same one.
        assert!(!pid(0).is(&pid(0)));
        // A new run with a process number that was used before.
        assert!(!known.is(&Place { pid: 7, ..run("b") }));
    }

    #[test]
    fn forgets_an_app_once_no_order_is_older_than_its_last_change() {
        let mut t = turns();
        let now = Instant::now();
        let a = run("a");
        let old = t.accept();
        for _ in 0..3 {
            t.take(&a, VIEW, LEASE, now);
            t.free(|_, _| true);
        }
        assert_eq!(t.seats.len(), 1);
        let new = t.accept();
        t.finish(old);
        assert!(t.seats.is_empty(), "nothing it could still refuse");
        assert_eq!(code(t.check(&a, AGENT, new)), None);
        t.finish(new);
        assert!(t.orders.is_empty());
    }

    #[test]
    fn refusals_say_who_has_control_and_how_to_get_it_back() {
        let place = Place {
            label: Some("game@b".into()),
            ..run("r1-2")
        };
        let text = Refusal::PersonInControl(place.clone()).to_string();
        for part in [
            "person",
            "game@b (r1-2)",
            "vink control status --run r1-2 --wait",
            "vink control release --run r1-2",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        let text = Refusal::ControlChanged(place).to_string();
        assert!(text.contains("game@b (r1-2)"), "{text}");
        assert!(text.contains("cancelled"), "{text}");
        let text = Refusal::PersonInControl(pid(42)).to_string();
        assert!(text.contains("process 42"), "{text}");
        assert!(text.contains("release --pid 42"), "{text}");
    }

    // The rest goes through the agent's own table, with processes and
    // connections no other test uses.

    const FAKE: u32 = 0x7100_0000;

    #[test]
    fn an_order_sends_nothing_after_control_changed() {
        let (agent, view) = (71_001, 71_002);
        connect(agent);
        connect(view);
        let (a, b) = (pid(FAKE + 1), pid(FAKE + 2));
        let order = Order::accept(agent);
        let mut sent = 0;
        {
            let _entered = order.enter();
            aim_at(a.clone()).unwrap();
            send(|| {
                sent += 1;
                // As when a held key is sent inside.
                send(|| Ok(()))?;
                send_to_front(|| Ok(()))
            })
            .unwrap();

            let taker = std::thread::spawn({
                let a = a.clone();
                move || {
                    std::thread::sleep(Duration::from_millis(50));
                    take(&a, view, DEFAULT_LEASE_MS);
                }
            });
            let started = Instant::now();
            pause(Duration::from_secs(20)).unwrap_err();
            assert!(started.elapsed() < Duration::from_secs(5), "it woke up");
            taker.join().unwrap();

            let error = send(|| {
                sent += 1;
                Ok(())
            })
            .unwrap_err();
            let refusal = error.downcast_ref::<Refusal>().unwrap();
            assert!(matches!(refusal, Refusal::PersonInControl(_)));
            // A batch stops as a whole, also where nobody took control.
            aim_at(b.clone()).unwrap_err();
        }
        assert_eq!(sent, 1);
        // Without an order nothing is refused.
        send(|| Ok(())).unwrap();
        check().unwrap();

        // Another order for the other app is not affected.
        let other = Order::accept(agent);
        {
            let _entered = other.enter();
            aim_at(b).unwrap();
            send(|| Ok(())).unwrap();
        }

        assert_eq!(controller_of(&a, view), (Controller::Person, true));
        assert_eq!(controller_of(&a, agent), (Controller::Person, false));
        assert_eq!(release(Some(&a), agent).released, 1);
        assert_eq!(controller_of(&a, view), (Controller::Agent, false));
        {
            let _entered = order.enter();
            let refused = aim_at(a.clone()).unwrap_err();
            assert!(matches!(refused, Refusal::ControlChanged(_)));
        }
        {
            let order = Order::accept(agent);
            let _entered = order.enter();
            aim_at(a).unwrap();
        }
        disconnect(agent);
        disconnect(view);
    }

    #[test]
    fn waiting_for_control_ends_when_the_view_closes() {
        let view = 72_001;
        connect(view);
        // This process, because the app of a person must be running.
        let here = pid(std::process::id());
        take(&here, view, DEFAULT_LEASE_MS);
        let state = status(Some(&here), Duration::ZERO);
        assert!(!state.free);
        assert_eq!(state.apps[0].controller, Controller::Person);
        assert!(state.apps[0].lease_left_ms.unwrap() > 0);

        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            disconnect(view);
        });
        let started = Instant::now();
        let state = status(Some(&here), Duration::from_secs(20));
        assert!(state.free && started.elapsed() < Duration::from_secs(5));
        assert_eq!(state.apps[0].controller, Controller::Agent);
        closer.join().unwrap();
    }

    #[test]
    fn the_wait_of_a_batch_ends_when_a_person_takes_its_app() {
        let (agent, view) = (75_001, 75_002);
        connect(agent);
        connect(view);
        let app = pid(FAKE + 4);
        let order = Order::accept(agent);
        let _entered = order.enter();
        aim_at(app.clone()).unwrap();
        let taker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            take(&app, view, DEFAULT_LEASE_MS);
        });
        let started = Instant::now();
        let error = crate::process::wait_for_window(
            Some("vink-no-such-process.exe"),
            None,
            None,
            false,
            20_000,
        )
        .unwrap_err();
        assert!(error.downcast_ref::<Refusal>().is_some(), "{error:#}");
        assert!(started.elapsed() < Duration::from_secs(5));
        taker.join().unwrap();
        disconnect(view);
    }

    #[test]
    fn an_app_that_ended_has_no_person() {
        let view = 73_001;
        connect(view);
        let gone = pid(FAKE + 3);
        take(&gone, view, DEFAULT_LEASE_MS);
        assert!(status(Some(&gone), Duration::ZERO).free);
        disconnect(view);
    }
}
