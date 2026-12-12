//! A pretend vink-agent on a real pipe, for tests of the client side: it says
//! which features it has, keeps the requests it gets, and answers them with
//! what the test gives. Nothing is done on the computer.

use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::protocol::PROTOCOL_VERSION;
use crate::transport::{Pipe, PipeAccess, PipeListener, pipe_name};
use crate::wire::{self, Hello};

/// What `vink-agent` 0.1.0-alpha.16, the oldest one supported, sends and
/// reads. Written by its own code.
pub const ALPHA_16: &str = include_str!("../tests/contract/alpha.16.json");

pub fn alpha_16() -> Value {
    serde_json::from_str(ALPHA_16).unwrap()
}

/// An answer to one request, and the events that follow it.
#[derive(Default)]
pub struct Answer {
    pub resp: Value,
    pub attachment: Vec<u8>,
    pub events: Vec<Value>,
}

impl Answer {
    pub fn ok(data: Value) -> Self {
        Self {
            resp: json!({ "status": "ok", "data": data }),
            ..Default::default()
        }
    }

    pub fn error(message: &str, code: Option<&str>) -> Self {
        let mut resp = json!({ "status": "error", "message": message });
        if let Some(code) = code {
            resp["code"] = code.into();
        }
        Self {
            resp,
            ..Default::default()
        }
    }

    pub fn with_events(mut self, events: Vec<Value>) -> Self {
        self.events = events;
        self
    }

    pub fn with_attachment(mut self, bytes: &[u8]) -> Self {
        self.attachment = bytes.to_vec();
        self
    }
}

type Answers = Arc<dyn Fn(&Value) -> Answer + Send + Sync>;

pub struct FakeAgent {
    pub port: u16,
    seen: Arc<Mutex<Vec<Value>>>,
}

impl FakeAgent {
    /// An agent of this version.
    pub fn new(answer: impl Fn(&Value) -> Answer + Send + Sync + 'static) -> Self {
        Self::of(&Hello::ours(), answer)
    }

    /// An agent that greets with `hello`, such as one of an older vink.
    pub fn of(hello: &Hello, answer: impl Fn(&Value) -> Answer + Send + Sync + 'static) -> Self {
        assert_eq!(hello.protocol, PROTOCOL_VERSION);
        static NEXT: AtomicU16 = AtomicU16::new(0);
        // Not the ports of a real agent, and another one in each process.
        let first = 10_000 + (std::process::id() % 150) as u16 * 200;
        let (port, listener) = (0..200)
            .find_map(|_| {
                let port = first + NEXT.fetch_add(1, Ordering::Relaxed) % 200;
                let name = pipe_name(port).unwrap();
                Some((
                    port,
                    PipeListener::bind(&name, PipeAccess::CurrentUser).ok()?,
                ))
            })
            .expect("a free pipe name");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (log, hello, answer) = (
            Arc::clone(&seen),
            hello.clone(),
            Arc::new(answer) as Answers,
        );
        // It ends with the tests.
        std::thread::spawn(move || {
            let mut listener = listener;
            while let Ok(pipe) = listener.accept() {
                let (log, hello, answer) = (Arc::clone(&log), hello.clone(), Arc::clone(&answer));
                std::thread::spawn(move || serve(&pipe, &hello, &log, &answer));
            }
        });
        Self { port, seen }
    }

    /// The requests so far, as they came and without their seq, id and
    /// deadline. Forgets them.
    pub fn requests(&self) -> Vec<Value> {
        let mut seen = std::mem::take(&mut *self.seen.lock().unwrap());
        for req in &mut seen {
            for key in ["seq", "id", "deadline_ms"] {
                req.as_object_mut().unwrap().remove(key);
            }
        }
        seen
    }
}

const PATIENCE: Option<Duration> = Some(Duration::from_secs(5));

fn serve(pipe: &Pipe, hello: &Hello, log: &Mutex<Vec<Value>>, answer: &Answers) {
    let mut magic = [0u8; wire::MAGIC.len()];
    if pipe.read_exact(&mut magic, PATIENCE).is_err() || magic != wire::MAGIC {
        return;
    }
    let Ok(Some(_)) = wire::read_frame(pipe, PATIENCE) else {
        return;
    };
    let _ = wire::write_frame(pipe, &json!({ "hello": hello }), &[], PATIENCE);
    while let Ok(Some(frame)) = wire::read_frame(pipe, None) {
        let seq = frame.json["seq"].clone();
        let reply = answer(&frame.json);
        log.lock().unwrap().push(frame.json);
        let mut resp = reply.resp;
        resp["seq"] = seq.clone();
        let mut frames = vec![(resp, reply.attachment)];
        // A stream is named after the seq of its request.
        frames.extend(
            reply
                .events
                .into_iter()
                .map(|event| (json!({ "sub": seq, "event": event }), Vec::new())),
        );
        for (json, bin) in frames {
            if wire::write_frame(pipe, &json, &bin, PATIENCE).is_err() {
                return;
            }
        }
    }
}
