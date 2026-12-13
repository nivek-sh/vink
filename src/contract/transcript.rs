//! vink next to an agent or a client of the oldest version it supports.
//!
//! `tests/contract/alpha.16.json` has what 0.1.0-alpha.16 sends, written by
//! its own types: every request, with all its fields and with as few as
//! possible, and every answer, event and error in the same two ways. It never
//! changes.

use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::client;
use crate::fake_agent::{Answer, FakeAgent, alpha_16};
use crate::protocol::{
    AgentRequest, AgentResponse, AgentStatus, CaptureResult, EventFilter, ExecResult, LaunchResult,
    ProcessStatusResult, RequestEnvelope, RequestEnvelopeRef, WindowInfo,
};
use crate::runs::{RunInfo, RunOutput, StopResult};
use crate::wire::Hello;

fn list(value: &Value) -> &Vec<Value> {
    value.as_array().unwrap()
}

/// What `sent` says and `kept` does not.
fn lost(path: &str, sent: &Value, kept: &Value, out: &mut Vec<String>) {
    match (sent, kept) {
        (Value::Object(sent), Value::Object(kept)) => {
            for (key, value) in sent {
                let other = kept.get(key).unwrap_or(&Value::Null);
                lost(&format!("{path}.{key}"), value, other, out);
            }
        }
        (Value::Array(sent), Value::Array(kept)) if sent.len() == kept.len() => {
            for (i, (a, b)) in sent.iter().zip(kept).enumerate() {
                lost(&format!("{path}[{i}]"), a, b, out);
            }
        }
        // A default may be left out.
        (Value::Bool(false), Value::Null) => {}
        _ if sent != kept => out.push(format!("{path}: {sent} became {kept}")),
        _ => {}
    }
}

#[test]
fn the_agent_reads_every_request_of_alpha_16() {
    let old = alpha_16();
    for sent in list(&old["requests"]) {
        let env: RequestEnvelope =
            serde_json::from_value(sent.clone()).unwrap_or_else(|e| panic!("{sent}: {e}"));
        let kept = serde_json::to_value(RequestEnvelopeRef {
            seq: env.seq.unwrap(),
            id: env.id.as_deref(),
            deadline_ms: env.deadline_ms,
            req: &env.req,
        })
        .unwrap();
        let mut out = Vec::new();
        lost("", sent, &kept, &mut out);
        assert!(out.is_empty(), "{}: {out:?}", sent["op"]);
    }
}

#[test]
fn both_ends_keep_the_features_of_alpha_16() {
    let old: Hello = serde_json::from_value(alpha_16()["hello"]["hello"].clone()).unwrap();
    assert_eq!(old.vink_version, "0.1.0-alpha.16");
    assert_eq!(old.shared_features(), old.features);
    assert_eq!(old.features.len(), 12);
}

fn reads<T: DeserializeOwned>(data: &Value) -> Result<(), serde_json::Error> {
    serde_json::from_value::<T>(data.clone()).map(|_| ())
}

#[test]
fn the_client_reads_every_answer_of_alpha_16() {
    type Reads = fn(&Value) -> Result<(), serde_json::Error>;
    // The answers the client turns into types; it reads the others by key.
    let typed: &[(&str, Reads)] = &[
        ("status", reads::<AgentStatus>),
        ("windows", reads::<Vec<WindowInfo>>),
        ("focus", reads::<WindowInfo>),
        ("launch", reads::<LaunchResult>),
        ("exec", reads::<ExecResult>),
        ("process_status", reads::<ProcessStatusResult>),
        ("screenshot", reads::<CaptureResult>),
        ("kill_run", reads::<StopResult>),
        ("runs_one", reads::<RunInfo>),
        ("run_output", reads::<RunOutput>),
        ("run_health", reads::<crate::health::RunHealthReport>),
        ("gpu_memory", reads::<crate::perf::GpuMemoryReport>),
        ("live_input", reads::<crate::live_input::LiveInputReply>),
        ("runs", |data| reads::<Vec<RunInfo>>(&data["runs"])),
        ("stop", |data| reads::<Vec<StopResult>>(&data["stopped"])),
        ("run_perf", |data| {
            reads::<crate::perf::PerfSnapshot>(&data["perf"])
        }),
        ("receipt", |data| {
            reads::<Option<AgentResponse>>(&data["response"])
        }),
    ];
    let old = alpha_16();
    for (name, read) in typed {
        for sent in list(&old["replies"][name]) {
            let resp: AgentResponse = serde_json::from_value(sent.clone()).unwrap();
            let AgentResponse::Ok { data } = resp else {
                panic!("{sent}");
            };
            read(&data).unwrap_or_else(|e| panic!("{name}: {e} in {data}"));
        }
    }
    for sent in list(&old["errors"]) {
        let AgentResponse::Error { code, .. } = serde_json::from_value(sent.clone()).unwrap()
        else {
            panic!("{sent}");
        };
        assert_eq!(code.as_deref(), sent["code"].as_str());
    }
}

#[test]
fn a_client_of_this_version_talks_to_an_agent_of_alpha_16() {
    let old = alpha_16();
    let hello = serde_json::from_value(old["hello"]["hello"].clone()).unwrap();
    let events: Vec<Value> = list(&old["events"])
        .iter()
        .map(|frame| frame["event"].clone())
        .collect();
    let sent = events.clone();
    let agent = FakeAgent::of(&hello, move |req| match req["op"].as_str().unwrap() {
        "status" => Answer {
            resp: alpha_16()["replies"]["status"][0].clone(),
            ..Default::default()
        },
        "subscribe" => Answer::ok(json!({ "sub": 1, "seq": 0 })).with_events(sent.clone()),
        _ => Answer::ok(json!({})),
    });
    let resp = client::send_request(agent.port, &AgentRequest::Status).unwrap();
    assert!(matches!(resp, AgentResponse::Ok { .. }));
    assert!(client::has_feature(agent.port, "mouse_x_buttons"));
    let err = client::require(agent.port, "control_turns").unwrap_err();
    assert!(err.to_string().contains("0.1.0-alpha.16"), "{err}");

    let stream = client::subscribe(agent.port, EventFilter::default()).unwrap();
    for event in &events {
        let got = stream.next(Duration::from_secs(5)).unwrap().unwrap();
        assert_eq!(got["type"], event["type"]);
        assert_eq!(got["seq"], event["seq"]);
        assert!(got.get("label").is_none(), "{got}");
        let label = event.get("label").or(event.get("run_label"));
        assert_eq!(got.get("run_label"), label);
    }
}
