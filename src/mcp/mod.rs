//! MCP stdio server (JSON-RPC 2.0). Tools live in [`tools`].

mod observe;
mod tools;

use std::io::{self, BufRead, Write};

use anyhow::{Context, Result};
use serde_json::{Value, json};

/// MCP revisions this server implements with the `initialize` handshake,
/// newest first. vink only serves tools (text and image content) and ping
/// over stdio, which these revisions define the same way.
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] =
    &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// The version to answer `initialize` with: the client's when supported,
/// otherwise the newest this server supports, so the client can decide
/// whether to continue (MCP lifecycle, version negotiation).
fn negotiate_protocol_version(requested: Option<&str>) -> &'static str {
    requested
        .and_then(|r| SUPPORTED_PROTOCOL_VERSIONS.iter().find(|&&v| v == r))
        .copied()
        .unwrap_or(SUPPORTED_PROTOCOL_VERSIONS[0])
}

use crate::base64::encode as base64_encode;

fn list_tools_payload() -> Value {
    json!({ "tools": tools::TOOLS.iter().map(|t| t.definition()).collect::<Vec<_>>() })
}

pub fn handle_jsonrpc_message(msg: &Value, default_port: u16) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

    // Notifications (no `id`) do not receive a JSON-RPC response.
    let req_id = id?;

    let response = match method {
        "initialize" => {
            let version =
                negotiate_protocol_version(params.get("protocolVersion").and_then(|v| v.as_str()));
            json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": version,
                    "capabilities": {
                        "tools": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": "vink",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "instructions": "Use vink_up or vink_run to start and automate Windows GPU apps/games inside an isolated Child Session without disturbing the user's primary desktop. Call vink_screenshot to inspect rendered frames inline."
                }
            })
        }
        "ping" => json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {}
        }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": list_tools_payload()
        }),
        "tools/call" => {
            let tool_name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let tool_args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match tools::call(tool_name, tool_args, default_port) {
                Ok(result) => json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": result,
                }),
                Err(e) => json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{
                            "type": "text",
                            "text": format!("{e:#}"),
                        }],
                        "isError": true,
                    }
                }),
            }
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {
                "code": -32601,
                "message": format!("Method not found: {method}"),
            }
        }),
    };

    Some(response)
}

pub fn run_mcp_stdio_server(default_port: u16) -> Result<()> {
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();

    for line in stdin.lock().lines() {
        let line = line.context("Failed reading JSON-RPC line from stdin")?;
        let trimmed = line.trim().trim_start_matches('\u{FEFF}').trim();
        if trimmed.is_empty() {
            continue;
        }

        let resp = match serde_json::from_str::<Value>(trimmed) {
            Ok(val) => handle_jsonrpc_message(&val, default_port),
            Err(e) => Some(json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": {
                    "code": -32700,
                    "message": format!("Parse error: {e}"),
                }
            })),
        };

        if let Some(reply) = resp {
            let serialized = serde_json::to_string(&reply)?;
            writeln!(stdout, "{serialized}")?;
            stdout.flush()?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialize_negotiates_only_supported_versions() {
        let init = |v: Value| {
            let req = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": v } });
            handle_jsonrpc_message(&req, 47291).unwrap()["result"]["protocolVersion"].clone()
        };
        assert_eq!(init(json!("2024-11-05")), "2024-11-05");
        assert_eq!(init(json!("2025-06-18")), "2025-06-18");
        // Unknown, future or missing versions get the newest supported one.
        assert_eq!(init(json!("2099-01-01")), SUPPORTED_PROTOCOL_VERSIONS[0]);
        assert_eq!(init(json!("garbage")), SUPPORTED_PROTOCOL_VERSIONS[0]);
        assert_eq!(init(Value::Null), SUPPORTED_PROTOCOL_VERSIONS[0]);
    }

    #[test]
    fn mcp_initialize_and_tools_list_work() {
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        });
        let init_resp = handle_jsonrpc_message(&init_req, 47291).unwrap();
        assert_eq!(init_resp["id"], 1);
        assert_eq!(init_resp["result"]["serverInfo"]["name"], "vink");

        // Notifications must not emit a response.
        let notif = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        assert!(handle_jsonrpc_message(&notif, 47291).is_none());

        let list_req = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" });
        let list_resp = handle_jsonrpc_message(&list_req, 47291).unwrap();
        let tools = list_resp["result"]["tools"].as_array().unwrap();
        assert!(tools.len() >= 20);
        assert!(tools.iter().any(|t| t["name"] == "vink_screenshot"));
        assert!(tools.iter().any(|t| t["name"] == "vink_exec"));
        assert!(tools.iter().any(|t| t["name"] == "vink_run"));
    }

    #[test]
    fn mcp_calls_vink_profiles_successfully() {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "vink_profiles",
                "arguments": {}
            }
        });
        let resp = handle_jsonrpc_message(&req, 47291).unwrap();
        assert_eq!(resp["result"]["isError"], false);
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("fl27"));
    }

    #[test]
    fn mcp_reports_invalid_arguments_as_tool_errors() {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "vink_click", "arguments": { "x": "left", "y": 1 } }
        });
        let resp = handle_jsonrpc_message(&req, 47291).unwrap();
        assert_eq!(resp["result"]["isError"], true);
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("Invalid arguments"), "{text}");
    }

    #[test]
    fn mcp_unknown_method_is_a_jsonrpc_error() {
        let req = json!({ "jsonrpc": "2.0", "id": 5, "method": "resources/list" });
        let resp = handle_jsonrpc_message(&req, 47291).unwrap();
        assert_eq!(resp["error"]["code"], -32601);
    }
}
