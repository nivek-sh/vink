//! The table of `docs/PROTOCOL.md` that says what each way of naming a window
//! or a process is called in the agent's protocol, against what travels.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::tools::{TOOLS, call};
use crate::fake_agent::{Answer, FakeAgent};

const TARGETS: [(&str, &str); 4] = [
    ("process", "\"p.exe\""),
    ("title", "\"a title\""),
    ("hwnd", "4242"),
    ("run_id", "\"r9-9\""),
];

/// What a tool needs to send a request at all.
fn least(tool: &str) -> Value {
    match tool {
        "vink_clipboard" => json!({ "action": "set", "text": "a", "paste": true }),
        "vink_click" | "vink_mouse_move" => json!({ "x": 1, "y": 1 }),
        "vink_mouse_move_relative" => json!({ "dx": 1, "dy": 1 }),
        "vink_drag" => json!({ "x1": 1, "y1": 1, "x2": 2, "y2": 2 }),
        "vink_key" | "vink_key_down" => json!({ "keys": ["A"] }),
        "vink_type" => json!({ "text": "a" }),
        "vink_wait_visual" => json!({ "condition": "stable" }),
        "vink_ui_act" => json!({ "name": "OK" }),
        "vink_scroll" => json!({ "delta": -1 }),
        _ => json!({}),
    }
}

/// The op and the name of the field that has `marker`, in a request or in
/// the first step of a batch.
fn find(requests: &[Value], marker: &Value) -> Option<(String, String)> {
    let steps = requests
        .iter()
        .flat_map(|r| r["steps"].as_array().into_iter().flatten());
    requests.iter().chain(steps).find_map(|r| {
        let (field, _) = r.as_object()?.iter().find(|(_, v)| *v == marker)?;
        Some((r["op"].as_str()?.to_string(), field.clone()))
    })
}

#[test]
fn the_table_of_names_is_what_travels() {
    let agent = FakeAgent::new(|req| match req["op"].as_str().unwrap() {
        "clipboard_set" => Answer::ok(json!({})),
        // The first request says it all.
        _ => Answer::error("Enough", None),
    });
    let mut rows = Vec::new();
    for tool in TOOLS {
        let props = tool.definition()["inputSchema"]["properties"].clone();
        if !["process", "title", "hwnd"]
            .iter()
            .any(|p| props.get(p).is_some())
            // Each of its steps goes as its own tool sends it.
            || tool.name == "vink_act"
        {
            continue;
        }
        let mut ops = BTreeMap::new();
        let mut cells = Vec::new();
        for (name, marker) in TARGETS {
            if props.get(name).is_none() {
                cells.push("".to_string());
                continue;
            }
            let marker: Value = serde_json::from_str(marker).unwrap();
            let mut args = least(tool.name);
            args[name] = marker.clone();
            let answer = call(tool.name, args, agent.port);
            let requests = agent.requests();
            let (op, field) = find(&requests, &marker)
                .unwrap_or_else(|| panic!("{} {name}: {requests:?} {answer:?}", tool.name));
            ops.insert(op, ());
            cells.push(format!("`{field}`"));
        }
        let ops: Vec<String> = ops.keys().map(|op| format!("`{op}`")).collect();
        rows.push(format!(
            "| `{}` | {} | {} |",
            tool.name,
            ops.join(", "),
            cells.join(" | ")
        ));
    }
    let doc = include_str!("../../docs/PROTOCOL.md").replace("\r\n", "\n");
    let missing: Vec<&String> = rows.iter().filter(|r| !doc.contains(*r)).collect();
    assert!(
        missing.is_empty(),
        "docs/PROTOCOL.md should have {missing:#?}"
    );
}

/// Where both the tool and the op have a default for the same thing and they
/// are not the same. vink always sends its own, so the agent's only counts
/// for other clients.
#[test]
fn the_table_of_defaults_has_those_that_differ() {
    let read = |text: &str| serde_json::from_str::<Value>(text).unwrap();
    let ops = read(include_str!("../../tests/contract/protocol.json"));
    let tools = read(include_str!("../../tests/contract/mcp-tools.json"));
    let default = |shape: &Value| {
        let (_, default) = shape.as_str()?.split_once(" = ")?;
        Some(default.to_string())
    };
    let mut rows = Vec::new();
    for (tool, fields) in tools["tools"].as_object().unwrap() {
        let op = match tool.as_str() {
            "vink_type" => "type_text",
            "vink_health" => "run_health",
            "vink_logs" => "run_output",
            other => other.trim_start_matches("vink_"),
        };
        for (field, shape) in fields.as_object().unwrap() {
            let sent = match field.as_str() {
                "tail" => "tail_lines",
                other => other,
            };
            let (ours, agents) = (default(shape), default(&ops["requests"][op][sent]));
            if let (Some(ours), Some(agents)) = (ours, agents)
                && ours != agents
            {
                rows.push(format!("| `{tool}` `{field}` | {ours} | {agents} |"));
            }
        }
    }
    assert!(rows.len() > 2, "{rows:?}");
    let doc = include_str!("../../docs/PROTOCOL.md");
    let missing: Vec<&String> = rows.iter().filter(|r| !doc.contains(*r)).collect();
    assert!(
        missing.is_empty(),
        "docs/PROTOCOL.md should have {missing:#?}"
    );
}
