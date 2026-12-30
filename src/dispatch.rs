//! How the agent runs requests side by side, and what it remembers about them.
//!
//! Every request goes to a lane:
//!
//! - **input**: one at a time (keys, mouse, focus, UI Automation actions), so
//!   two clients never interleave their input. An app with its own keyboard
//!   and mouse (see `app_input.rs`) has an input lane of its own;
//! - **exec**: a pool of [`EXEC_SLOTS`] shell commands;
//! - **free**: no waiting. Captures, queries, waits, launches, and `kill` and
//!   `stop`, which therefore never queue behind input or a long command.
//!
//! A request may carry an `id`. The agent then keeps a receipt:
//! `queued → started → done | expired | indeterminate`. Sending the same id
//! again returns the first result instead of acting twice, and waits for it
//! while the first request still runs. `receipt` reads one without waiting.
//!
//! A `deadline_ms` bounds how long a request may wait for its lane. One that
//! cannot start in time is `expired`, and nothing was done.

use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::protocol::{AgentRequest, AgentResponse, ErrorCode};

/// Shell commands that may run at the same time.
pub const EXEC_SLOTS: usize = 4;
/// Receipts kept; the oldest finished ones are forgotten first.
const KEEP_RECEIPTS: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Lane {
    Input,
    Exec,
    Free,
}

impl Lane {
    fn name(self) -> &'static str {
        match self {
            Lane::Input => "input",
            Lane::Exec => "exec",
            Lane::Free => "free",
        }
    }
}

pub fn lane_of(req: &AgentRequest) -> Lane {
    use AgentRequest as R;
    match req {
        R::Key { .. }
        | R::TypeText { .. }
        | R::MouseMove { .. }
        | R::Click { .. }
        | R::Drag { .. }
        | R::Scroll { .. }
        | R::Focus { .. }
        | R::UiAct { .. }
        | R::ClipboardSet { .. }
        | R::Batch { .. }
        | R::KeyDown { .. }
        | R::KeyUp { .. }
        | R::MouseMoveRelative { .. }
        | R::Gamepad { .. } => Lane::Input,
        // Without events it only renews a lease.
        R::LiveInput { events, .. } if !events.is_empty() => Lane::Input,
        R::Exec { .. } => Lane::Exec,
        R::Ping
        | R::Status
        | R::Receipt { .. }
        | R::Windows { .. }
        | R::Launch { .. }
        | R::WaitWindow { .. }
        | R::WaitVisual { .. }
        | R::WaitLog { .. }
        | R::Pause { .. }
        | R::ClipboardGet { .. }
        | R::ProcessStatus { .. }
        | R::Screenshot { .. }
        | R::Kill { .. }
        | R::Stop { .. }
        | R::Runs { .. }
        | R::RunsForget { .. }
        | R::RunOutput { .. }
        | R::UiTree { .. }
        | R::Subscribe(_)
        | R::Unsubscribe { .. }
        | R::RunPerf { .. }
        | R::RunHealth { .. }
        | R::GpuMemory
        | R::NamedObjects { .. }
        | R::LiveInput { .. }
        | R::Control { .. }
        | R::Shutdown => Lane::Free,
    }
}

/// Requests that change something, so that running them twice matters.
/// Clients give these an id, except to live input: there are many a second,
/// which would push out every other receipt.
pub fn is_action(req: &AgentRequest) -> bool {
    use AgentRequest as R;
    if matches!(req, R::LiveInput { .. }) {
        return false;
    }
    lane_of(req) != Lane::Free
        || matches!(
            req,
            R::Launch { .. } | R::Kill { .. } | R::Stop { .. } | R::RunsForget { .. }
        )
}

pub fn op_name(req: &AgentRequest) -> String {
    serde_json::to_value(req)
        .ok()
        .and_then(|v| v["op"].as_str().map(str::to_string))
        .unwrap_or_default()
}

/// A counted lock that can give up at a deadline.
struct Gate {
    size: usize,
    state: Mutex<GateState>,
    freed: Condvar,
}

#[derive(Default, Clone, Copy)]
struct GateState {
    busy: usize,
    waiting: usize,
}

struct Permit(Arc<Gate>);

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.lock().busy -= 1;
        self.0.freed.notify_all();
    }
}

impl Gate {
    fn new(size: usize) -> Self {
        Self {
            size,
            state: Mutex::new(GateState::default()),
            freed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits for a slot until `deadline`; `None` when it passed first.
    fn acquire(self: &Arc<Self>, deadline: Option<Instant>) -> Option<Permit> {
        let mut s = self.lock();
        s.waiting += 1;
        loop {
            if s.busy < self.size {
                s.waiting -= 1;
                s.busy += 1;
                return Some(Permit(Arc::clone(self)));
            }
            s = match deadline {
                None => self.freed.wait(s).unwrap_or_else(|e| e.into_inner()),
                Some(d) => {
                    let now = Instant::now();
                    if now >= d {
                        s.waiting -= 1;
                        return None;
                    }
                    self.freed
                        .wait_timeout(s, d - now)
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
            };
        }
    }

    fn report(&self) -> LaneCounts {
        let s = *self.lock();
        LaneCounts {
            size: self.size,
            busy: s.busy,
            waiting: s.waiting,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct LaneStatus {
    input: LaneCounts,
    exec: LaneCounts,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
struct LaneCounts {
    size: usize,
    busy: usize,
    waiting: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum State {
    Queued,
    Started,
    Done,
    /// The deadline passed before the request could start; nothing was done.
    Expired,
    /// The agent failed while running it; it may have partly happened.
    Indeterminate,
}

impl State {
    fn finished(self) -> bool {
        matches!(self, State::Done | State::Expired | State::Indeterminate)
    }
}

/// What the agent remembers about a request with an id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Receipt {
    pub id: String,
    pub op: String,
    pub lane: Lane,
    pub state: State,
    /// Milliseconds spent waiting for the lane.
    pub queued_ms: u64,
    /// Milliseconds spent running, so far when still running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_ms: Option<u64>,
    /// This answer is the result of an earlier request with the same id;
    /// nothing ran again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replayed: bool,
}

struct Entry {
    op: String,
    lane: Lane,
    fingerprint: String,
    state: State,
    response: Option<AgentResponse>,
    received: Instant,
    started: Option<Instant>,
    finished: Option<Instant>,
}

fn ms(d: Duration) -> u64 {
    d.as_millis().min(u128::from(u64::MAX)) as u64
}

impl Entry {
    fn receipt(&self, id: &str, replayed: bool) -> Receipt {
        let now = Instant::now();
        let left_queue = self.started.or(self.finished).unwrap_or(now);
        Receipt {
            id: id.to_string(),
            op: self.op.clone(),
            lane: self.lane,
            state: self.state,
            queued_ms: ms(left_queue - self.received),
            run_ms: self.started.map(|s| ms(self.finished.unwrap_or(now) - s)),
            replayed,
        }
    }
}

#[derive(Default)]
struct Store {
    entries: HashMap<String, Entry>,
    order: VecDeque<String>,
}

impl Store {
    fn insert(&mut self, id: String, entry: Entry) {
        while self.entries.len() >= KEEP_RECEIPTS {
            let oldest_finished = self
                .order
                .iter()
                .position(|k| self.entries.get(k).is_none_or(|e| e.state.finished()));
            let Some(i) = oldest_finished else { break };
            if let Some(k) = self.order.remove(i) {
                self.entries.remove(&k);
            }
        }
        self.order.push_back(id.clone());
        self.entries.insert(id, entry);
    }
}

pub struct Dispatcher {
    input: Arc<Gate>,
    /// By process, for the apps with their own input.
    apps: Mutex<HashMap<u32, Arc<Gate>>>,
    exec: Arc<Gate>,
    store: Mutex<Store>,
    changed: Condvar,
}

impl Default for Dispatcher {
    fn default() -> Self {
        Self {
            input: Arc::new(Gate::new(1)),
            apps: Mutex::default(),
            exec: Arc::new(Gate::new(EXEC_SLOTS)),
            store: Mutex::new(Store::default()),
            changed: Condvar::new(),
        }
    }
}

fn panic_message(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panic".into())
}

impl Dispatcher {
    fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The input lane of one app.
    fn app(&self, pid: u32) -> Arc<Gate> {
        let mut apps = self.apps.lock().unwrap_or_else(|e| e.into_inner());
        // Forget the lanes nobody uses: their apps may be gone.
        apps.retain(|p, gate| *p == pid || Arc::strong_count(gate) > 1);
        Arc::clone(apps.entry(pid).or_insert_with(|| Arc::new(Gate::new(1))))
    }

    /// Runs `req` in its lane with `handler`, or returns the result of an
    /// earlier request with the same id. `app_lane` names the process an
    /// input request is for, if it has its own input.
    pub fn run(
        &self,
        id: Option<String>,
        deadline_ms: Option<u64>,
        req: AgentRequest,
        app_lane: impl FnOnce(&AgentRequest) -> Option<u32>,
        handler: impl FnOnce(AgentRequest) -> AgentResponse,
    ) -> (AgentResponse, Option<Receipt>) {
        let received = Instant::now();
        let lane = lane_of(&req);
        let op = op_name(&req);

        if let Some(id) = &id {
            let fingerprint = serde_json::to_string(&req).unwrap_or_default();
            let mut store = self.store();
            if let Some(e) = store.entries.get(id) {
                if e.fingerprint != fingerprint {
                    return (
                        AgentResponse::err_code(
                            ErrorCode::IdReused,
                            format!(
                                "Request id {id} was already used for a different request ({}). Give every request its own id.",
                                e.op
                            ),
                        ),
                        None,
                    );
                }
                // A retry: wait for the first request instead of acting again.
                loop {
                    match store.entries.get(id) {
                        Some(e) if e.state.finished() => {
                            let resp = e.response.clone().unwrap_or_else(|| {
                                AgentResponse::err("The first request left no result")
                            });
                            return (resp, Some(e.receipt(id, true)));
                        }
                        Some(_) => {
                            store = self.changed.wait(store).unwrap_or_else(|e| e.into_inner());
                        }
                        None => break,
                    }
                }
            }
            store.insert(
                id.clone(),
                Entry {
                    op: op.clone(),
                    lane,
                    fingerprint,
                    state: State::Queued,
                    response: None,
                    received,
                    started: None,
                    finished: None,
                },
            );
        }

        let deadline = deadline_ms.map(|d| received + Duration::from_millis(d));
        let gate = match lane {
            Lane::Input => Some(match app_lane(&req) {
                Some(pid) => self.app(pid),
                None => Arc::clone(&self.input),
            }),
            Lane::Exec => Some(Arc::clone(&self.exec)),
            Lane::Free => None,
        };
        let permit = match gate.map(|g| g.acquire(deadline)) {
            Some(None) => {
                let resp = AgentResponse::err_code(
                    ErrorCode::Expired,
                    format!(
                        "Not started: {op} waited {} ms for the {} lane, past its deadline of {} ms. Nothing was done.",
                        ms(received.elapsed()),
                        lane.name(),
                        deadline_ms.unwrap_or_default()
                    ),
                );
                return self.finish(id.as_deref(), State::Expired, resp);
            }
            Some(Some(p)) => Some(p),
            None => None,
        };

        if let Some(id) = &id
            && let Some(e) = self.store().entries.get_mut(id)
        {
            e.state = State::Started;
            e.started = Some(Instant::now());
        }
        let result = catch_unwind(AssertUnwindSafe(|| handler(req)));
        drop(permit);
        match result {
            Ok(resp) => self.finish(id.as_deref(), State::Done, resp),
            Err(p) => {
                let message = panic_message(p.as_ref());
                eprintln!("[vink-agent] {op} failed: {message}");
                let resp = AgentResponse::err_code(
                    ErrorCode::Indeterminate,
                    format!(
                        "The agent failed while running {op} ({message}); it may have partly happened. Check the session before trying again."
                    ),
                );
                self.finish(id.as_deref(), State::Indeterminate, resp)
            }
        }
    }

    fn finish(
        &self,
        id: Option<&str>,
        state: State,
        resp: AgentResponse,
    ) -> (AgentResponse, Option<Receipt>) {
        let Some(id) = id else {
            return (resp, None);
        };
        let mut store = self.store();
        let receipt = store.entries.get_mut(id).map(|e| {
            e.state = state;
            e.finished = Some(Instant::now());
            e.response = Some(resp.clone());
            e.receipt(id, false)
        });
        drop(store);
        self.changed.notify_all();
        (resp, receipt)
    }

    /// The receipt for `id` and, once finished, its result. Does not wait.
    pub fn receipt(&self, id: &str) -> Option<(Receipt, Option<AgentResponse>)> {
        let store = self.store();
        let e = store.entries.get(id)?;
        Some((e.receipt(id, false), e.response.clone()))
    }

    /// Busy and waiting requests per lane, for `status`.
    pub fn lanes(&self) -> LaneStatus {
        LaneStatus {
            input: self.input.report(),
            exec: self.exec.report(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// No app has its own input.
    fn session(_: &AgentRequest) -> Option<u32> {
        None
    }

    fn click() -> AgentRequest {
        AgentRequest::Click {
            x: 1,
            y: 2,
            button: crate::protocol::MouseButton::Left,
            double: false,
            relative_to_process: None,
            relative_to_hwnd: None,
            run_id: None,
            client_area: false,
            hold_ms: 1,
            frame_id: None,
        }
    }

    fn ok(n: usize) -> AgentResponse {
        AgentResponse::Ok {
            data: serde_json::json!({ "n": n }),
        }
    }

    #[test]
    fn the_same_id_runs_once_and_replays_the_result() {
        let d = Dispatcher::default();
        let runs = AtomicUsize::new(0);
        let handler = |_| ok(runs.fetch_add(1, Ordering::SeqCst));
        let (first, r1) = d.run(Some("a".into()), None, click(), session, handler);
        let (again, r2) = d.run(Some("a".into()), None, click(), session, |_| ok(99));
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(
            serde_json::to_value(&first).unwrap(),
            serde_json::to_value(&again).unwrap()
        );
        let (r1, r2) = (r1.unwrap(), r2.unwrap());
        assert_eq!((r1.state, r1.replayed), (State::Done, false));
        assert_eq!((r2.state, r2.replayed), (State::Done, true));
        assert_eq!(d.receipt("a").unwrap().0.state, State::Done);
        assert!(d.receipt("b").is_none());
    }

    #[test]
    fn an_id_cannot_name_two_requests() {
        let d = Dispatcher::default();
        d.run(Some("a".into()), None, click(), session, |_| ok(0));
        let (resp, _) = d.run(Some("a".into()), None, AgentRequest::Ping, session, |_| {
            ok(1)
        });
        assert_eq!(resp.code(), Some("id_reused"));
    }

    #[test]
    fn a_request_that_waits_past_its_deadline_does_nothing() {
        let d = Arc::new(Dispatcher::default());
        let held = d.input.acquire(None).unwrap();
        let ran = AtomicUsize::new(0);
        let (resp, receipt) = d.run(Some("late".into()), Some(50), click(), session, |_| {
            ran.fetch_add(1, Ordering::SeqCst);
            ok(0)
        });
        drop(held);
        assert_eq!(resp.code(), Some("expired"));
        assert_eq!(receipt.unwrap().state, State::Expired);
        assert_eq!(ran.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_failure_while_running_is_indeterminate() {
        let d = Dispatcher::default();
        let (resp, receipt) = d.run(Some("p".into()), None, click(), session, |_| panic!("boom"));
        assert_eq!(resp.code(), Some("indeterminate"));
        assert_eq!(receipt.unwrap().state, State::Indeterminate);
        // The lane is free again.
        assert!(d.input.acquire(Some(Instant::now())).is_some());
    }

    #[test]
    fn a_retry_waits_for_the_running_request() {
        let d = Arc::new(Dispatcher::default());
        let runs = Arc::new(AtomicUsize::new(0));
        let first = {
            let (d, runs) = (d.clone(), runs.clone());
            std::thread::spawn(move || {
                d.run(Some("slow".into()), None, click(), session, |_| {
                    std::thread::sleep(Duration::from_millis(200));
                    ok(runs.fetch_add(1, Ordering::SeqCst))
                })
            })
        };
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(d.receipt("slow").unwrap().0.state, State::Started);
        let (_, retry) = d.run(Some("slow".into()), None, click(), session, |_| ok(99));
        let (_, original) = first.join().unwrap();
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert!(retry.unwrap().replayed);
        assert_eq!(original.unwrap().state, State::Done);
    }

    #[test]
    fn free_requests_do_not_wait_for_input() {
        let d = Dispatcher::default();
        let _held = d.input.acquire(None).unwrap();
        let started = Instant::now();
        let (resp, _) = d.run(None, Some(10), AgentRequest::Status, session, |_| ok(1));
        assert!(matches!(resp, AgentResponse::Ok { .. }));
        assert!(started.elapsed() < Duration::from_millis(500));
        assert_eq!(lane_of(&click()), Lane::Input);
        assert!(is_action(&click()));
        assert!(!is_action(&AgentRequest::Status));
    }

    #[test]
    fn an_app_with_its_own_input_waits_only_for_itself() {
        let d = Dispatcher::default();
        let soon = Some(50);
        let _session = d.input.acquire(None).unwrap();
        let (first, _) = d.run(
            None,
            soon,
            click(),
            |_| Some(1),
            |_| {
                // While one app gets input, so can another, but not the same one.
                let (other, _) = d.run(None, soon, click(), |_| Some(2), |_| ok(2));
                assert!(matches!(other, AgentResponse::Ok { .. }));
                let (same, _) = d.run(None, soon, click(), |_| Some(1), |_| ok(3));
                assert!(matches!(same, AgentResponse::Error { .. }));
                ok(1)
            },
        );
        assert!(matches!(first, AgentResponse::Ok { .. }));
        let (shared, _) = d.run(None, soon, click(), session, |_| ok(4));
        assert!(matches!(shared, AgentResponse::Error { .. }));
    }

    #[test]
    fn exec_runs_several_commands_at_once() {
        let d = Dispatcher::default();
        let permits: Vec<_> = (0..EXEC_SLOTS)
            .map(|_| d.exec.acquire(Some(Instant::now())).unwrap())
            .collect();
        assert!(d.exec.acquire(Some(Instant::now())).is_none());
        assert_eq!(d.lanes().exec.busy, EXEC_SLOTS);
        drop(permits);
        assert_eq!(d.lanes().exec.busy, 0);
    }

    #[test]
    fn old_finished_receipts_make_room() {
        let d = Dispatcher::default();
        for i in 0..KEEP_RECEIPTS + 10 {
            d.run(Some(format!("r{i}")), None, click(), session, |_| ok(i));
        }
        assert!(d.receipt("r0").is_none());
        assert!(d.receipt(&format!("r{}", KEEP_RECEIPTS + 9)).is_some());
        assert_eq!(d.store().entries.len(), KEEP_RECEIPTS);
    }
}
