//! The client side of protocol 3 (see `wire.rs`): one persistent
//! connection per agent instance, shared by every thread of this process.
//! Requests on it run concurrently; a reader thread hands each answer to
//! the request with the same `seq`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::failure::Failure;
use crate::protocol::{AgentRequest, AgentResponse, ErrorCode, RequestEnvelopeRef};
use crate::transport::{Pipe, pipe_name};
use crate::wire::{self, Hello};

/// An agent's answer, with the binary payload it carried (a screenshot's
/// image, for example).
pub struct Reply {
    pub resp: AgentResponse,
    pub attachment: Vec<u8>,
}

struct Incoming {
    json: Value,
    bin: Vec<u8>,
}

enum CallError {
    /// The request did not reach the agent, so it can be sent again.
    NotSent(anyhow::Error),
    /// The request was sent but no answer came back.
    NoAnswer(anyhow::Error),
}

pub struct Connection {
    pipe: Pipe,
    write: Mutex<()>,
    next_seq: AtomicU64,
    pending: Mutex<HashMap<u64, mpsc::Sender<Incoming>>>,
    /// Event streams by their subscribe request's seq.
    streams: Mutex<HashMap<u64, mpsc::Sender<Value>>>,
    open: AtomicBool,
    /// Features both this vink and the agent support.
    pub features: Vec<String>,
    pub agent_version: String,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Connection {
    /// Connects to the pipe `name` and exchanges hellos.
    pub fn open(name: &str, timeout: Duration) -> Result<Arc<Self>> {
        let pipe = Pipe::connect(name, timeout).with_context(|| {
            format!(
                "Could not connect to vink agent on {name}. Is the session running (`vink up`)?"
            )
        })?;
        let hello_timeout = timeout.max(Duration::from_secs(2));
        let mut first = wire::MAGIC.to_vec();
        first.extend(wire::encode(
            &serde_json::to_value(wire::HelloFrame {
                hello: Hello::ours(),
            })?,
            &[],
        )?);
        pipe.write_all(&first, Some(hello_timeout))
            .context("Could not send the hello to vink-agent")?;
        let reply = wire::read_hello_reply(&pipe, hello_timeout)?;
        if let Some(message) = reply["error"]["message"].as_str() {
            bail!("{message}");
        }
        let hello: Hello = serde_json::from_value(reply["hello"].clone())
            .context("vink-agent sent an invalid hello")?;
        let conn = Arc::new(Self {
            pipe,
            write: Mutex::new(()),
            next_seq: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
            streams: Mutex::new(HashMap::new()),
            open: AtomicBool::new(true),
            features: hello.shared_features(),
            agent_version: hello.vink_version,
        });
        let reader = Arc::clone(&conn);
        std::thread::Builder::new()
            .name("vink-agent-reader".into())
            .spawn(move || reader.read_loop())
            .context("Could not start the agent reader thread")?;
        Ok(conn)
    }

    /// Sends `req` without an id or deadline, for tests.
    #[cfg(test)]
    pub fn send(&self, req: &AgentRequest, timeout: Duration) -> Result<Reply> {
        let envelope = serde_json::to_value(RequestEnvelopeRef {
            seq: 0,
            id: None,
            deadline_ms: None,
            req,
        })?;
        let incoming = self.call(envelope, &[], timeout).map_err(|e| match e {
            CallError::NotSent(e) | CallError::NoAnswer(e) => e,
        })?;
        Ok(Reply {
            resp: serde_json::from_value(incoming.json)?,
            attachment: incoming.bin,
        })
    }

    pub fn has(&self, feature: &str) -> bool {
        self.features.iter().any(|f| f == feature)
    }

    /// Fails with a clear message when the connected agent lacks `feature`.
    pub fn require(&self, feature: &str) -> Result<()> {
        if !self.has(feature) {
            bail!(
                "The running vink-agent ({}) does not support {feature}. Update the agent and restart the session with `vink shutdown` and `vink up` so it runs this vink ({}).",
                self.agent_version,
                env!("CARGO_PKG_VERSION")
            );
        }
        Ok(())
    }

    /// Fails with a clear message when `req` uses a feature this agent lacks,
    /// so an older agent is not handed JSON it cannot parse.
    pub(crate) fn check_request(&self, req: &AgentRequest) -> Result<()> {
        if uses_mouse_x_buttons(req) {
            self.require("mouse_x_buttons")?;
        }
        if matches!(req, AgentRequest::Control { .. }) {
            self.require("control_turns")?;
        }
        if matches!(req, AgentRequest::RunsForget { .. }) {
            self.require(crate::history::FEATURE)?;
        }
        if matches!(req, AgentRequest::NamedObjects { .. }) {
            self.require(crate::named_objects::FEATURE)?;
        }
        if let Some(uses) = LaunchUses::of(req) {
            self.check_launch(&uses)?;
        }
        Ok(())
    }

    /// Fails if nobody is connected to the agent's session: an app that
    /// starts there gets no input, and some games close.
    fn check_connected(&self) -> Result<()> {
        let session = self
            .pipe
            .server_session()
            .filter(|s| *s != crate::setup::current_session_id());
        if let Some(sid) = session
            && crate::setup::session_disconnected(sid) == Some(true)
        {
            return Err(Failure::of_kind(
                ErrorCode::SessionDisconnected,
                format!(
                    "Session {sid} is disconnected, so nothing was started: run `vink up` to connect it again. The apps in it keep running."
                ),
            )
            .into());
        }
        Ok(())
    }

    fn check_launch(&self, uses: &LaunchUses) -> Result<()> {
        self.check_connected()?;
        for (what, feature) in uses.features() {
            self.require(feature)
                .with_context(|| format!("Cannot launch with {what}"))?;
        }
        Ok(())
    }

    /// Stops the reader, so the pipe closes once the last handle to this
    /// connection is dropped.
    #[cfg(test)]
    pub fn close(&self) {
        self.open.store(false, Ordering::SeqCst);
        self.pipe.cancel_io();
    }

    fn read_loop(&self) {
        while self.open.load(Ordering::SeqCst)
            && let Ok(Some(frame)) = wire::read_frame(&self.pipe, None)
        {
            if let Some(sub) = frame.json.get("sub").and_then(Value::as_u64)
                && frame.json.get("event").is_some()
            {
                let mut streams = lock(&self.streams);
                if let Some(tx) = streams.get(&sub)
                    && tx.send(frame.json["event"].clone()).is_err()
                {
                    streams.remove(&sub);
                }
                continue;
            }
            let Some(seq) = frame.json.get("seq").and_then(Value::as_u64) else {
                continue;
            };
            // A request that gave up waiting has no sender left.
            if let Some(tx) = lock(&self.pending).remove(&seq) {
                let _ = tx.send(Incoming {
                    json: frame.json,
                    bin: frame.bin,
                });
            }
        }
        self.open.store(false, Ordering::SeqCst);
        // Dropping the senders wakes every waiting request and stream.
        lock(&self.pending).clear();
        lock(&self.streams).clear();
    }

    fn call(
        &self,
        envelope: Value,
        attachment: &[u8],
        timeout: Duration,
    ) -> Result<Incoming, CallError> {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        self.call_as(seq, envelope, attachment, timeout)
    }

    fn call_as(
        &self,
        seq: u64,
        mut envelope: Value,
        attachment: &[u8],
        timeout: Duration,
    ) -> Result<Incoming, CallError> {
        envelope["seq"] = seq.into();
        let (tx, rx) = mpsc::channel();
        lock(&self.pending).insert(seq, tx);
        let sent = {
            let _turn = lock(&self.write);
            wire::write_frame(
                &self.pipe,
                &envelope,
                attachment,
                Some(Duration::from_secs(10)),
            )
        };
        if let Err(e) = sent {
            lock(&self.pending).remove(&seq);
            self.open.store(false, Ordering::SeqCst);
            return Err(CallError::NotSent(e));
        }
        match rx.recv_timeout(timeout) {
            Ok(incoming) => Ok(incoming),
            Err(RecvTimeoutError::Timeout) => {
                lock(&self.pending).remove(&seq);
                Err(CallError::NoAnswer(anyhow!(
                    "Timed out after {} ms waiting for vink-agent",
                    timeout.as_millis()
                )))
            }
            Err(RecvTimeoutError::Disconnected) => Err(CallError::NoAnswer(anyhow!(
                "vink-agent closed the connection before answering"
            ))),
        }
    }
}

/// What a launch asks for that an older agent leaves out without a word: it
/// would start the app in another way than it was told.
#[derive(Debug, Clone, Copy, Default)]
pub struct LaunchUses {
    pub env: bool,
    /// Input of its own, not the session's.
    pub own_input: bool,
    pub gamepad: bool,
    pub crash_monitor: bool,
    pub steam: bool,
    pub instance: bool,
    /// The end of the run with its target process.
    pub ends_with_target: bool,
}

impl LaunchUses {
    fn of(req: &AgentRequest) -> Option<Self> {
        let AgentRequest::Launch {
            env,
            input,
            gamepad,
            crash_monitor,
            steam,
            instance,
            linger_ms,
            ..
        } = req
        else {
            return None;
        };
        Some(Self {
            env: !env.is_empty(),
            own_input: !input.is_session(),
            gamepad: *gamepad,
            crash_monitor: *crash_monitor,
            steam: *steam,
            instance: instance.is_some(),
            ends_with_target: linger_ms.is_some(),
        })
    }

    /// What it uses, and a feature of every agent that has it. Some came
    /// without a feature of their own: an agent of the version in between is
    /// refused too, rather than asked for something it may not do.
    fn features(&self) -> impl Iterator<Item = (&'static str, &'static str)> {
        [
            (self.env, "environment variables", "launch_env"),
            (self.own_input, "its own input", "app_input"),
            (self.gamepad, "a gamepad", "oracles"),
            (self.crash_monitor, "the crash monitor", "oracles"),
            (self.steam, "Steam", "launch_env"),
            (self.instance, "an instance name", "launch_env"),
            (
                self.ends_with_target,
                "its end with the target process",
                "ends_with_target",
            ),
        ]
        .into_iter()
        .filter_map(|(used, what, feature)| used.then_some((what, feature)))
    }
}

/// Fails if the agent at `port` would leave out something of a launch. To
/// know it before anything is stopped or copied for it.
pub fn check_launch(port: u16, uses: &LaunchUses) -> Result<()> {
    let (conn, _) = connection(port, Duration::from_secs(3))?;
    conn.check_launch(uses)
}

/// Events a `subscribe` streams, until dropped.
pub struct EventStream {
    conn: Arc<Connection>,
    sub: u64,
    events: mpsc::Receiver<Value>,
    /// The newest event's seq when the stream started.
    pub seq: u64,
}

impl EventStream {
    /// The next event, or `None` when none came within `timeout`.
    pub fn next(&self, timeout: Duration) -> Result<Option<Value>> {
        match self.events.recv_timeout(timeout) {
            Ok(event) => Ok(Some(crate::events::modern(event))),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                bail!("vink-agent closed the connection; the event stream ended")
            }
        }
    }
}

impl Drop for EventStream {
    fn drop(&mut self) {
        lock(&self.conn.streams).remove(&self.sub);
        if self.conn.open.load(Ordering::SeqCst)
            && let Ok(envelope) = serde_json::to_value(RequestEnvelopeRef {
                seq: 0,
                id: None,
                deadline_ms: None,
                req: &AgentRequest::Unsubscribe { sub: self.sub },
            })
        {
            let _ = self.conn.call(envelope, &[], Duration::from_secs(2));
        }
    }
}

/// Starts streaming the events `filter` asks for from agent `port`.
pub fn subscribe(port: u16, filter: crate::protocol::EventFilter) -> Result<EventStream> {
    require(port, "events")?;
    let (conn, _) = connection(port, Duration::from_secs(3))?;
    // The stream is keyed by the request's seq, and registered before the
    // request goes out, so no event can arrive before it.
    let sub = conn.next_seq.fetch_add(1, Ordering::Relaxed);
    let (tx, events) = mpsc::channel();
    lock(&conn.streams).insert(sub, tx);
    let envelope = serde_json::to_value(RequestEnvelopeRef {
        seq: sub,
        id: None,
        deadline_ms: None,
        req: &AgentRequest::Subscribe(filter),
    })?;
    let answer = conn
        .call_as(sub, envelope, &[], Duration::from_secs(10))
        .map_err(|e| match e {
            CallError::NotSent(e) | CallError::NoAnswer(e) => e,
        });
    let resp = answer.and_then(|i| Ok(serde_json::from_value::<AgentResponse>(i.json)?));
    match resp {
        Ok(AgentResponse::Ok { data }) => Ok(EventStream {
            seq: data["seq"].as_u64().unwrap_or(0),
            conn,
            sub,
            events,
        }),
        Ok(refused) => {
            lock(&conn.streams).remove(&sub);
            Err(refused.into_data().unwrap_err())
        }
        Err(e) => {
            lock(&conn.streams).remove(&sub);
            Err(e.context("Could not subscribe to vink-agent events"))
        }
    }
}

/// Open connections by agent instance.
static CONNECTIONS: Mutex<Vec<(u16, Arc<Connection>)>> = Mutex::new(Vec::new());

/// The open connection to agent `port`, or a new one. `true` when new.
pub fn connection(port: u16, connect_timeout: Duration) -> Result<(Arc<Connection>, bool)> {
    let mut conns = lock(&CONNECTIONS);
    conns.retain(|(_, c)| c.open.load(Ordering::SeqCst));
    if let Some((_, c)) = conns.iter().find(|(p, _)| *p == port) {
        return Ok((Arc::clone(c), false));
    }
    let conn = Connection::open(&pipe_name(port)?, connect_timeout)?;
    conns.push((port, Arc::clone(&conn)));
    Ok((conn, true))
}

/// Fails with a clear message when the agent on `port` lacks `feature`:
/// it runs an older vink of the same protocol.
pub fn require(port: u16, feature: &str) -> Result<()> {
    let (conn, _) = connection(port, Duration::from_secs(3))?;
    conn.require(feature)
}

/// Whether the agent on `port` offers `feature`. `false` when the agent is not
/// reachable or runs an older vink without it.
pub fn has_feature(port: u16, feature: &str) -> bool {
    connection(port, Duration::from_secs(3))
        .map(|(conn, _)| conn.has(feature))
        .unwrap_or(false)
}

/// Whether the running agent on `port` announced `feature` in its hello.
pub fn supports(port: u16, feature: &str) -> Result<bool> {
    let (conn, _) = connection(port, Duration::from_secs(3))?;
    Ok(conn.has(feature))
}

/// How long an input or exec request may wait for its lane before the agent
/// drops it unrun.
const QUEUE_DEADLINE: Duration = Duration::from_secs(15);

fn new_request_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("c{}-{started}-{n}", std::process::id())
}

/// After a lost response: the result of request `id` from its receipt, or
/// an error saying it is still running. `None` when the agent does not know
/// the id (the request never arrived, or the agent restarted).
fn recover_from_receipt(port: u16, id: &str, waited: Duration) -> Result<Option<AgentResponse>> {
    let Ok(AgentResponse::Ok { data }) = send_request(
        port,
        &AgentRequest::Receipt {
            request_id: id.to_string(),
        },
    ) else {
        return Ok(None);
    };
    let state = data["receipt"]["state"].as_str().unwrap_or_default();
    if matches!(state, "queued" | "started") {
        bail!(
            "No answer from the agent within {} s: it is still running {} (request {id}). It was not sent again.",
            waited.as_secs(),
            data["receipt"]["op"].as_str().unwrap_or("the request")
        );
    }
    Ok(serde_json::from_value(data["response"].clone()).ok())
}

fn read_timeout(req: &AgentRequest) -> Duration {
    match req {
        AgentRequest::Batch { steps, .. } => {
            let waits: Duration = steps.iter().map(read_timeout).sum();
            waits.max(Duration::from_secs(60))
        }
        AgentRequest::Exec { timeout_ms, .. }
        | AgentRequest::Launch { timeout_ms, .. }
        | AgentRequest::WaitWindow { timeout_ms, .. }
        | AgentRequest::WaitVisual { timeout_ms, .. }
        | AgentRequest::WaitLog { timeout_ms, .. }
        | AgentRequest::Pause { ms: timeout_ms } => {
            Duration::from_millis(timeout_ms.saturating_add(15_000)).max(Duration::from_secs(60))
        }
        AgentRequest::Control { wait_ms, .. } => {
            Duration::from_millis(wait_ms.saturating_add(15_000)).max(Duration::from_secs(60))
        }
        AgentRequest::MouseMoveRelative { duration_ms, .. } => {
            Duration::from_millis(duration_ms.saturating_add(15_000)).max(Duration::from_secs(60))
        }
        AgentRequest::Gamepad { steps, .. } => {
            let total_ms: u64 = steps
                .iter()
                .map(|s| s.hold_ms.saturating_add(s.delay_ms))
                .fold(0u64, u64::saturating_add);
            Duration::from_millis(total_ms.saturating_add(15_000)).max(Duration::from_secs(60))
        }
        _ => Duration::from_secs(60),
    }
}

pub fn send_request(port: u16, req: &AgentRequest) -> Result<AgentResponse> {
    Ok(request(port, req, Duration::from_secs(3))?.resp)
}

pub fn send_request_with_timeout(
    port: u16,
    req: &AgentRequest,
    connect_timeout: Duration,
) -> Result<AgentResponse> {
    Ok(request(port, req, connect_timeout)?.resp)
}

/// Sends `req` to agent `port` and waits for its answer and payload.
pub fn request(port: u16, req: &AgentRequest, connect_timeout: Duration) -> Result<Reply> {
    request_with(port, req, &[], connect_timeout)
}

fn uses_mouse_x_buttons(req: &AgentRequest) -> bool {
    match req {
        AgentRequest::Click { button, .. } | AgentRequest::Drag { button, .. } => button.is_x(),
        AgentRequest::LiveInput { events, .. } => events.iter().any(|e| {
            matches!(
                e,
                crate::protocol::LiveEvent::Button { button, .. } if button.is_x()
            )
        }),
        AgentRequest::Batch { steps, .. } => steps.iter().any(uses_mouse_x_buttons),
        _ => false,
    }
}

/// `request` with binary data for the agent, such as an image to copy.
pub fn request_with(
    port: u16,
    req: &AgentRequest,
    attachment: &[u8],
    connect_timeout: Duration,
) -> Result<Reply> {
    let read_timeout = read_timeout(req);
    // Actions get an id, so a lost response can be recovered from the
    // receipt without acting twice. Queued requests give up after
    // QUEUE_DEADLINE rather than run when nobody expects them.
    let id = crate::dispatch::is_action(req).then(new_request_id);
    let deadline_ms = (crate::dispatch::lane_of(req) != crate::dispatch::Lane::Free)
        .then_some(QUEUE_DEADLINE.as_millis() as u64);
    let envelope = serde_json::to_value(RequestEnvelopeRef {
        seq: 0,
        id: id.as_deref(),
        deadline_ms,
        req,
    })?;

    let before = crate::recorder::before(port, req);
    let mut retried = false;
    let incoming = loop {
        let (conn, fresh) = connection(port, connect_timeout)?;
        conn.check_request(req)?;
        match conn.call(envelope.clone(), attachment, read_timeout) {
            Ok(incoming) => break incoming,
            // The kept connection broke (the agent restarted, say) before
            // the request reached it: send it once more on a new one.
            Err(CallError::NotSent(_)) if !fresh && !retried => retried = true,
            Err(CallError::NotSent(e)) => {
                return Err(e.context("Failed sending the request to vink-agent"));
            }
            Err(CallError::NoAnswer(e)) => {
                if let Some(id) = &id
                    && let Some(resp) = recover_from_receipt(port, id, read_timeout)?
                {
                    if let AgentResponse::Ok { data } = &resp {
                        crate::recorder::record(port, req, data, before);
                    }
                    return Ok(Reply {
                        resp,
                        attachment: Vec::new(),
                    });
                }
                return Err(e.context("Failed reading response from vink agent"));
            }
        }
    };

    let resp: AgentResponse = serde_json::from_value(incoming.json.clone())
        .with_context(|| format!("Invalid response from agent: {}", incoming.json))?;
    if let AgentResponse::Ok { data } = &resp {
        crate::recorder::record(port, req, data, before);
    }
    Ok(Reply {
        resp,
        attachment: incoming.bin,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{PipeAccess, PipeListener};

    /// Each agent takes what it has and is not even asked for the rest: it
    /// would start the app without it, and say that all went well.
    #[test]
    fn a_launch_asks_an_older_agent_only_for_what_it_has() {
        use crate::fake_agent::{Answer, FakeAgent, alpha_16};
        let alpha_11 = ["receipts", "lanes", "attachments", "events"];
        let alpha_13 = [&alpha_11[..], &["game_input", "oracles"]].concat();
        let alpha_16: wire::Hello =
            serde_json::from_value(alpha_16()["hello"]["hello"].clone()).unwrap();
        let alpha_16: Vec<&str> = alpha_16.features.iter().map(String::as_str).collect();
        let all = [
            ("env", serde_json::json!({ "A": "b" })),
            ("input", "shim".into()),
            ("gamepad", true.into()),
            ("crash_monitor", true.into()),
            ("steam", true.into()),
            ("instance", serde_json::json!({ "name": "b" })),
        ];
        for (version, features, takes) in [
            ("0.1.0-alpha.11", &alpha_11[..], &[][..]),
            ("0.1.0-alpha.13", &alpha_13, &["gamepad", "crash_monitor"]),
            // It has the last two, but does not say so.
            ("0.1.0-alpha.15", &alpha_13, &["gamepad", "crash_monitor"]),
            (
                "0.1.0-alpha.16",
                &alpha_16,
                &all.each_ref().map(|(k, _)| *k),
            ),
        ] {
            let hello = wire::Hello {
                protocol: crate::protocol::PROTOCOL_VERSION,
                vink_version: version.into(),
                features: features.iter().map(|f| f.to_string()).collect(),
            };
            let agent = FakeAgent::of(&hello, |_| Answer::ok(serde_json::json!({})));
            let launch = |key: Option<&(&str, Value)>| {
                let mut req = serde_json::json!({ "op": "launch", "exe": "x.exe" });
                if let Some((key, value)) = key {
                    req[key] = value.clone();
                }
                send_request(agent.port, &serde_json::from_value(req).unwrap())
            };
            launch(None).unwrap();
            assert_eq!(agent.requests().len(), 1);
            for field in &all {
                let sent = launch(Some(field));
                assert_eq!(
                    sent.is_ok(),
                    takes.contains(&field.0),
                    "{version} {field:?}"
                );
                assert_eq!(agent.requests().len(), usize::from(sent.is_ok()));
                if let Err(e) = sent {
                    let why = format!("{e:#}");
                    assert!(why.contains("Cannot launch with"), "{why}");
                    assert!(why.contains(version), "{why}");
                }
            }
        }
    }

    #[test]
    fn missing_feature_in_agent_hello_fails_with_update_message() {
        let name = format!(r"\\.\pipe\vink-test-feat-{}", std::process::id());
        let mut listener = PipeListener::bind(&name, PipeAccess::CurrentUser).unwrap();
        let server = std::thread::spawn(move || {
            let pipe = listener.accept().unwrap();
            let mut magic = [0u8; wire::MAGIC.len()];
            pipe.read_exact(&mut magic, Some(Duration::from_secs(5)))
                .unwrap();
            let _ = wire::read_frame(&pipe, Some(Duration::from_secs(5))).unwrap();
            let old_hello = wire::Hello {
                protocol: crate::protocol::PROTOCOL_VERSION,
                vink_version: "0.1.0-alpha.14".into(),
                features: vec!["receipts".into(), "attachments".into()],
            };
            wire::write_frame(
                &pipe,
                &serde_json::json!({ "hello": old_hello }),
                &[],
                Some(Duration::from_secs(5)),
            )
            .unwrap();
            let _ = wire::read_frame(&pipe, Some(Duration::from_secs(2)));
        });

        let conn = Connection::open(&name, Duration::from_secs(5)).unwrap();
        assert!(conn.has("attachments"));
        assert!(!conn.has("run_target"));
        let err = conn.require("run_target").unwrap_err().to_string();
        assert!(err.contains("run_target"), "{err}");
        assert!(err.contains("0.1.0-alpha.14"), "{err}");
        assert!(err.contains("Update the agent"), "{err}");

        use crate::protocol::{LiveEvent, MouseButton};
        let click = |button| AgentRequest::Click {
            x: 1,
            y: 2,
            button,
            double: false,
            relative_to_process: None,
            relative_to_hwnd: None,
            run_id: None,
            client_area: false,
            hold_ms: 60,
            frame_id: None,
        };
        let drag = |button| AgentRequest::Drag {
            x1: 1,
            y1: 2,
            x2: 3,
            y2: 4,
            button,
            steps: 5,
            duration_ms: 100,
            relative_to_process: None,
            relative_to_hwnd: None,
            run_id: None,
            client_area: false,
            frame_id: None,
        };
        let live = |button| AgentRequest::LiveInput {
            hwnd: 1,
            run_id: None,
            area: crate::provenance::Area::Client,
            events: vec![LiveEvent::Button {
                button,
                down: true,
                double: false,
            }],
            lease_ms: 1000,
            control_lease_ms: None,
        };
        // Older buttons still work against an older agent.
        for b in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
            conn.check_request(&click(b)).unwrap();
            conn.check_request(&drag(b)).unwrap();
            conn.check_request(&live(b)).unwrap();
        }
        // Side buttons fail clearly before being sent.
        for b in [MouseButton::X1, MouseButton::X2] {
            for req in [
                click(b),
                drag(b),
                live(b),
                AgentRequest::Batch {
                    steps: vec![click(b)],
                    stop_on_error: true,
                },
            ] {
                let err = conn.check_request(&req).unwrap_err().to_string();
                assert!(err.contains("mouse_x_buttons"), "{err}");
                assert!(err.contains("0.1.0-alpha.14"), "{err}");
            }
        }

        let control = serde_json::from_value(serde_json::json!({ "op": "control" })).unwrap();
        let err = conn.check_request(&control).unwrap_err().to_string();
        assert!(err.contains("control_turns"), "{err}");
        assert!(err.contains("0.1.0-alpha.14"), "{err}");

        conn.close();
        drop(conn);
        server.join().unwrap();
    }
}
