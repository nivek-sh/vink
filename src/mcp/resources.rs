//! MCP resources: the session's status, its windows and each run's logs,
//! readable with `resources/read` and watched with `subscriptions/listen`,
//! which streams `notifications/resources/updated` when they change.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::protocol::{AgentRequest, AgentResponse, EventFilter, EventKind};

pub const STATUS: &str = "vink://session/status";
pub const WINDOWS: &str = "vink://windows";
const RUN_LOGS_TEMPLATE: &str = "vink://run/{run_id}/logs";
const META_SUBSCRIPTION_ID: &str = "io.modelcontextprotocol/subscriptionId";

/// Resources change all the time; clients should read them again.
pub const TTL_MS: u64 = 0;
/// New log lines per file and stream that a run's logs resource holds.
const LOG_TAIL: usize = 200;
/// Changes closer together than this are announced once.
const DEBOUNCE: Duration = Duration::from_millis(250);

pub fn list() -> Value {
    json!([
        {
            "uri": STATUS,
            "name": "session-status",
            "title": "vink session status",
            "description": "Whether the Child Session and its agent run, its size, and the agent's state",
            "mimeType": "application/json",
        },
        {
            "uri": WINDOWS,
            "name": "windows",
            "title": "Windows in the Child Session",
            "description": "Visible top-level windows: process, title, position and size",
            "mimeType": "application/json",
        },
    ])
}

pub fn templates() -> Value {
    json!([{
        "uriTemplate": RUN_LOGS_TEMPLATE,
        "name": "run-logs",
        "title": "What a run wrote",
        "description": "The lines a run's log files gained since it was launched, and its stdout/stderr when captured",
        "mimeType": "application/json",
    }])
}

/// The run id in a `vink://run/<id>/logs` URI.
fn run_of(uri: &str) -> Option<&str> {
    let id = uri.strip_prefix("vink://run/")?.strip_suffix("/logs")?;
    (!id.is_empty() && !id.contains('/')).then_some(id)
}

fn known(uri: &str) -> bool {
    uri == STATUS || uri == WINDOWS || run_of(uri).is_some()
}

fn agent(port: u16, req: AgentRequest) -> Result<Value, String> {
    match crate::agent::send_request(port, &req) {
        Ok(AgentResponse::Ok { data }) => Ok(data),
        Ok(AgentResponse::Error { message, .. }) => Err(message),
        Err(e) => Err(format!("{e:#}")),
    }
}

/// The contents of `uri`, or why it cannot be read: `Err(None)` when there
/// is no such resource.
pub fn read(uri: &str, port: u16) -> Result<Value, Option<String>> {
    let data = if uri == STATUS {
        crate::ops::status_snapshot(port)
    } else if uri == WINDOWS {
        agent(port, AgentRequest::Windows { only_visible: true }).map_err(Some)?
    } else if let Some(run_id) = run_of(uri) {
        let req = AgentRequest::RunOutput {
            run_id: run_id.to_string(),
            tail_lines: LOG_TAIL,
        };
        match agent(port, req) {
            Ok(data) => data,
            Err(e) if e.contains("is unknown to this agent") => return Err(None),
            Err(e) => return Err(Some(e)),
        }
    } else {
        return Err(None);
    };
    Ok(json!([{ "uri": uri, "mimeType": "application/json", "text": data.to_string() }]))
}

/// Writes one JSON-RPC message to the client.
pub type Emit = Arc<dyn Fn(&Value) + Send + Sync>;

static LISTENING: Mutex<Option<HashMap<String, Arc<AtomicBool>>>> = Mutex::new(None);

fn listening() -> std::sync::MutexGuard<'static, Option<HashMap<String, Arc<AtomicBool>>>> {
    LISTENING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Ends the subscription that request `id` opened.
pub fn cancel(id: &Value) {
    if let Some(stop) = listening().as_mut().and_then(|m| m.remove(&id.to_string())) {
        stop.store(true, Ordering::SeqCst);
    }
}

/// The resources an event changes, among `uris`.
fn affected<'a>(
    ev: &Value,
    uris: &'a [String],
    log_paths: &HashMap<String, Vec<String>>,
) -> Vec<&'a str> {
    let kind = ev["type"].as_str().unwrap_or("");
    uris.iter()
        .filter(|u| match u.as_str() {
            WINDOWS => matches!(kind, "window_shown" | "window_closed" | "foreground"),
            STATUS => matches!(kind, "window_shown" | "window_closed" | "run_ended"),
            u => {
                let run = run_of(u).unwrap_or("");
                match kind {
                    "process_exited" | "process_crashed" | "run_ended" => ev["run_id"] == run,
                    "log_line" => log_paths
                        .get(run)
                        .is_some_and(|p| p.iter().any(|p| ev["path"] == p.as_str())),
                    _ => false,
                }
            }
        })
        .map(String::as_str)
        .collect()
}

/// The events that can change `uris`, and each run's log files.
fn filter_for(port: u16, uris: &[String]) -> (EventFilter, HashMap<String, Vec<String>>) {
    let mut kinds = BTreeSet::new();
    let mut log_paths = HashMap::new();
    for uri in uris {
        match uri.as_str() {
            WINDOWS => {
                kinds.insert(EventKind::Window as u8);
                kinds.insert(EventKind::Foreground as u8);
            }
            STATUS => {
                kinds.insert(EventKind::Window as u8);
                kinds.insert(EventKind::Process as u8);
            }
            u => {
                kinds.insert(EventKind::Process as u8);
                if let Some(run) = run_of(u) {
                    let req = AgentRequest::Runs {
                        run_id: Some(run.to_string()),
                        label: None,
                    };
                    let files: Vec<String> = agent(port, req)
                        .ok()
                        .and_then(|i| serde_json::from_value(i["log_files"].clone()).ok())
                        .unwrap_or_default();
                    if !files.is_empty() {
                        kinds.insert(EventKind::Log as u8);
                    }
                    log_paths.insert(run.to_string(), files);
                }
            }
        }
    }
    let all = [
        EventKind::Window,
        EventKind::Foreground,
        EventKind::Process,
        EventKind::Log,
    ];
    let filter = EventFilter {
        kinds: all
            .into_iter()
            .filter(|k| kinds.contains(&(*k as u8)))
            .collect(),
        log_paths: log_paths.values().flatten().cloned().collect(),
        ..Default::default()
    };
    (filter, log_paths)
}

/// `subscriptions/listen`: acknowledges, then announces changes to the
/// subscribed resources until the client cancels the request.
pub fn listen(id: Value, params: &Value, port: u16, emit: Emit) {
    let meta = json!({ META_SUBSCRIPTION_ID: id });
    let uris: Vec<String> = params["notifications"]["resourceSubscriptions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|u| u.as_str())
        .filter(|u| known(u))
        .map(str::to_string)
        .collect();
    // Only what vink can announce is acknowledged.
    emit(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/subscriptions/acknowledged",
        "params": { "_meta": meta, "notifications": { "resourceSubscriptions": uris } },
    }));
    let stop = Arc::new(AtomicBool::new(false));
    listening()
        .get_or_insert_with(HashMap::new)
        .insert(id.to_string(), stop.clone());
    std::thread::spawn(move || {
        let updated = |uri: &str| {
            emit(&json!({
                "jsonrpc": "2.0",
                "method": "notifications/resources/updated",
                "params": { "_meta": meta, "uri": uri },
            }))
        };
        let mut connected = None;
        while !uris.is_empty() && !stop.load(Ordering::SeqCst) {
            let (filter, log_paths) = filter_for(port, &uris);
            let Ok(stream) = crate::client::subscribe(port, filter) else {
                // The session is down; the status says so once.
                if connected != Some(false) && uris.iter().any(|u| u == STATUS) {
                    updated(STATUS);
                }
                connected = Some(false);
                std::thread::sleep(Duration::from_secs(2));
                continue;
            };
            if connected == Some(false) && uris.iter().any(|u| u == STATUS) {
                updated(STATUS);
            }
            connected = Some(true);
            let mut pending = BTreeSet::new();
            let mut first_pending = None;
            while !stop.load(Ordering::SeqCst) {
                match stream.next(Duration::from_millis(100)) {
                    Ok(Some(ev)) => {
                        for uri in affected(&ev, &uris, &log_paths) {
                            pending.insert(uri.to_string());
                        }
                        first_pending.get_or_insert_with(Instant::now);
                    }
                    Ok(None) => {}
                    Err(_) => break,
                }
                if first_pending.is_some_and(|t| t.elapsed() >= DEBOUNCE) {
                    for uri in std::mem::take(&mut pending) {
                        updated(&uri);
                    }
                    first_pending = None;
                }
            }
        }
        listening().as_mut().map(|m| m.remove(&id.to_string()));
        emit(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "resultType": "complete", "_meta": meta },
        }));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_logs_uris_name_a_run() {
        assert_eq!(run_of("vink://run/r12-3/logs"), Some("r12-3"));
        assert_eq!(run_of("vink://run//logs"), None);
        assert_eq!(run_of("vink://run/a/b/logs"), None);
        assert!(known(STATUS) && known(WINDOWS) && !known("vink://nope"));
    }

    #[test]
    fn events_map_to_the_resources_they_change() {
        let uris = vec![
            STATUS.to_string(),
            WINDOWS.to_string(),
            "vink://run/r1/logs".to_string(),
        ];
        let paths = HashMap::from([("r1".to_string(), vec!["C:/a.log".to_string()])]);
        let fg = json!({ "type": "foreground" });
        assert_eq!(affected(&fg, &uris, &paths), [WINDOWS]);
        let line = json!({ "type": "log_line", "path": "C:/a.log" });
        assert_eq!(affected(&line, &uris, &paths), ["vink://run/r1/logs"]);
        let other = json!({ "type": "log_line", "path": "C:/b.log" });
        assert!(affected(&other, &uris, &paths).is_empty());
        let crashed = json!({ "type": "process_crashed", "run_id": "r1" });
        assert_eq!(affected(&crashed, &uris, &paths), ["vink://run/r1/logs"]);
        let ended = json!({ "type": "run_ended", "run_id": "r1" });
        assert_eq!(
            affected(&ended, &uris, &paths),
            [STATUS, "vink://run/r1/logs"]
        );
    }
}
