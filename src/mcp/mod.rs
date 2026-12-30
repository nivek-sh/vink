//! MCP stdio server (JSON-RPC 2.0). Tools live in [`tools`].

mod listing;
mod observe;
mod resources;
pub(crate) mod tools;

#[cfg(test)]
mod names_tests;

pub use listing::Listing;

use std::io::{self, BufRead, Write};

use anyhow::{Context, Result};
use serde_json::{Value, json};

/// MCP revisions this server speaks. They are stateless: every request
/// names its version and the client's capabilities in `_meta`, with no
/// `initialize` handshake.
const PROTOCOL_VERSIONS: &[&str] = &["2026-07-28"];

const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

/// JSON-RPC error codes.
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;
const UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;

/// How long clients may cache `server/discover` and `tools/list`: they only
/// change with a new vink or other options, which restart the server.
const CACHE_TTL_MS: u64 = 3_600_000;

const INSTRUCTIONS: &str = "Use vink_up or vink_run to start and automate Windows GPU apps/games inside an isolated Child Session without disturbing the user's primary desktop. Call vink_screenshot to inspect rendered frames inline.";

use crate::base64::encode as base64_encode;

fn server_info() -> Value {
    json!({ "name": "vink", "version": env!("CARGO_PKG_VERSION") })
}

fn result(id: Value, mut result: Value) -> Value {
    // Every result is final: vink never asks the client for input mid-call.
    result["resultType"] = json!("complete");
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error(id: Value, code: i64, message: impl Into<String>, data: Option<Value>) -> Value {
    let mut err = json!({ "code": code, "message": message.into() });
    if let Some(data) = data {
        err["data"] = data;
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": err })
}

fn unsupported_version(id: &Value, requested: &Value) -> Value {
    error(
        id.clone(),
        UNSUPPORTED_PROTOCOL_VERSION,
        "Unsupported protocol version",
        Some(json!({ "supported": PROTOCOL_VERSIONS, "requested": requested })),
    )
}

/// Checks the `_meta` every request carries: a supported version and the
/// client's capabilities.
fn check_meta(id: &Value, meta: &Value) -> Result<(), Value> {
    let Some(version) = meta.get(META_PROTOCOL_VERSION) else {
        return Err(error(
            id.clone(),
            INVALID_PARAMS,
            format!("_meta lacks {META_PROTOCOL_VERSION}"),
            Some(json!({ "supported": PROTOCOL_VERSIONS })),
        ));
    };
    if !PROTOCOL_VERSIONS.contains(&version.as_str().unwrap_or_default()) {
        return Err(unsupported_version(id, version));
    }
    if !meta
        .get(META_CLIENT_CAPABILITIES)
        .is_some_and(Value::is_object)
    {
        return Err(error(
            id.clone(),
            INVALID_PARAMS,
            format!("_meta lacks {META_CLIENT_CAPABILITIES}"),
            None,
        ));
    }
    Ok(())
}

fn call_tool(id: Value, params: &Value, default_port: u16) -> Value {
    let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
    if !tools::exists(name) {
        return error(id, INVALID_PARAMS, format!("Unknown tool: {name}"), None);
    }
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let value = tools::call(name, args, default_port).unwrap_or_else(|e| observe::error_result(&e));
    result(id, value)
}

/// Writes one JSON-RPC message to stdout; subscriptions write from their
/// own threads, so messages never interleave.
fn emit(msg: &Value) {
    static OUT: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _turn = OUT.lock().unwrap_or_else(|e| e.into_inner());
    let mut stdout = io::stdout().lock();
    let _ = writeln!(stdout, "{msg}");
    let _ = stdout.flush();
}

fn read_resource(id: Value, params: &Value, default_port: u16) -> Value {
    let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
    match resources::read(uri, default_port) {
        Ok(contents) => result(
            id,
            json!({ "contents": contents, "ttlMs": resources::TTL_MS, "cacheScope": "private" }),
        ),
        Err(None) => error(
            id,
            INVALID_PARAMS,
            "Resource not found",
            Some(json!({ "uri": uri })),
        ),
        Err(Some(message)) => error(id, INTERNAL_ERROR, message, Some(json!({ "uri": uri }))),
    }
}

pub fn handle_jsonrpc_message(msg: &Value, default_port: u16, listing: &Listing) -> Option<Value> {
    let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
    if method == "notifications/cancelled" {
        resources::cancel(&params["requestId"]);
    }
    // Notifications (no `id`), such as notifications/cancelled, do not
    // receive a JSON-RPC response.
    let id = msg.get("id").cloned()?;

    // A client still on the handshake revisions learns which one to use.
    if method == "initialize" {
        let requested = params
            .get("protocolVersion")
            .cloned()
            .unwrap_or(Value::Null);
        return Some(unsupported_version(&id, &requested));
    }

    let meta = params.get("_meta").cloned().unwrap_or(Value::Null);
    if let Err(e) = check_meta(&id, &meta) {
        return Some(e);
    }

    let response = match method {
        "server/discover" => result(
            id,
            json!({
                "supportedVersions": PROTOCOL_VERSIONS,
                "capabilities": { "tools": {}, "resources": { "subscribe": true } },
                "instructions": listing.instructions(INSTRUCTIONS),
                "ttlMs": CACHE_TTL_MS,
                "cacheScope": "public",
                "_meta": { META_SERVER_INFO: server_info() },
            }),
        ),
        "tools/list" => result(
            id,
            json!({
                "tools": listing.definitions(),
                "ttlMs": CACHE_TTL_MS,
                "cacheScope": "public",
            }),
        ),
        "tools/call" => call_tool(id, &params, default_port),
        "resources/list" => result(
            id,
            json!({ "resources": resources::list(), "ttlMs": CACHE_TTL_MS, "cacheScope": "public" }),
        ),
        "resources/templates/list" => result(
            id,
            json!({ "resourceTemplates": resources::templates(), "ttlMs": CACHE_TTL_MS, "cacheScope": "public" }),
        ),
        "resources/read" => read_resource(id, &params, default_port),
        // Answered when the client cancels it; notifications come before.
        "subscriptions/listen" => {
            resources::listen(id, &params, default_port, std::sync::Arc::new(emit));
            return None;
        }
        _ => error(
            id,
            METHOD_NOT_FOUND,
            format!("Method not found: {method}"),
            None,
        ),
    };

    Some(response)
}

pub fn run_mcp_stdio_server(default_port: u16, listing: &Listing) -> Result<()> {
    let stdin = io::stdin();

    for line in stdin.lock().lines() {
        let line = line.context("Failed reading JSON-RPC line from stdin")?;
        let trimmed = line.trim().trim_start_matches('\u{FEFF}').trim();
        if trimmed.is_empty() {
            continue;
        }

        let resp = match serde_json::from_str::<Value>(trimmed) {
            Ok(val) => handle_jsonrpc_message(&val, default_port, listing),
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
            emit(&reply);
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(id: u64, method: &str, mut params: Value) -> Value {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        });
        let req = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        handle_jsonrpc_message(&req, 47291, &Listing::default()).unwrap()
    }

    #[test]
    fn discover_describes_the_server() {
        let resp = request(1, "server/discover", json!({}));
        let r = &resp["result"];
        assert_eq!(r["resultType"], "complete");
        assert_eq!(r["supportedVersions"], json!(["2026-07-28"]));
        assert_eq!(
            r["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
            "vink"
        );
        assert!(r["ttlMs"].as_u64().is_some());
        assert_eq!(r["cacheScope"], "public");
        assert!(r["capabilities"]["tools"].is_object());
    }

    #[test]
    fn requests_need_a_supported_version_and_capabilities() {
        let req = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": { "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2099-01-01",
            "io.modelcontextprotocol/clientCapabilities": {},
        }}});
        let resp = handle_jsonrpc_message(&req, 47291, &Listing::default()).unwrap();
        assert_eq!(resp["error"]["code"], -32022);
        assert_eq!(resp["error"]["data"]["requested"], "2099-01-01");
        assert_eq!(resp["error"]["data"]["supported"], json!(["2026-07-28"]));

        let req = json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": { "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        }}});
        let resp = handle_jsonrpc_message(&req, 47291, &Listing::default()).unwrap();
        assert_eq!(resp["error"]["code"], -32602);

        let req = json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/list" });
        let resp = handle_jsonrpc_message(&req, 47291, &Listing::default()).unwrap();
        assert_eq!(resp["error"]["code"], -32602);
    }

    #[test]
    fn initialize_is_answered_with_the_supported_versions() {
        let req = json!({ "jsonrpc": "2.0", "id": 5, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } });
        let resp = handle_jsonrpc_message(&req, 47291, &Listing::default()).unwrap();
        assert_eq!(resp["error"]["code"], -32022);
        assert_eq!(resp["error"]["data"]["requested"], "2025-06-18");
        assert_eq!(resp["error"]["data"]["supported"], json!(["2026-07-28"]));
    }

    #[test]
    fn notifications_get_no_response() {
        let notif = json!({ "jsonrpc": "2.0", "method": "notifications/cancelled" });
        assert!(handle_jsonrpc_message(&notif, 47291, &Listing::default()).is_none());
    }

    #[test]
    fn tools_list_is_cacheable_and_offers_the_rest() {
        let resp = request(6, "tools/list", json!({}));
        let r = &resp["result"];
        assert_eq!(r["resultType"], "complete");
        assert_eq!(r["cacheScope"], "public");
        let tools = r["tools"].as_array().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "vink_screenshot"));
        assert!(tools.iter().any(|t| t["name"] == "vink_run"));
        assert!(tools.iter().any(|t| t["name"] == "vink_more"));
        assert!(!tools.iter().any(|t| t["name"] == "vink_profiles"));
        // The SDKs, and clients that know its name, call it anyway.
        let resp = request(
            7,
            "tools/call",
            json!({ "name": "vink_profiles", "arguments": {} }),
        );
        assert_eq!(resp["result"]["isError"], false);
    }

    #[test]
    fn calls_vink_profiles_successfully() {
        let resp = request(
            7,
            "tools/call",
            json!({ "name": "vink_profiles", "arguments": {} }),
        );
        assert_eq!(resp["result"]["resultType"], "complete");
        assert_eq!(resp["result"]["isError"], false);
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("fl27"));
    }

    #[test]
    fn bad_arguments_are_tool_errors_and_unknown_tools_protocol_errors() {
        let resp = request(
            8,
            "tools/call",
            json!({ "name": "vink_click", "arguments": { "x": "left", "y": 1 } }),
        );
        assert_eq!(resp["result"]["isError"], true);
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("Invalid arguments"), "{text}");

        let resp = request(9, "tools/call", json!({ "name": "vink_nope" }));
        assert_eq!(resp["error"]["code"], -32602);
    }

    #[test]
    fn unknown_methods_are_jsonrpc_errors() {
        let resp = request(10, "prompts/list", json!({}));
        assert_eq!(resp["error"]["code"], -32601);
    }

    #[test]
    fn resources_are_listed_and_unknown_ones_not_found() {
        let list = request(11, "resources/list", json!({}));
        let uris: Vec<&str> = list["result"]["resources"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["uri"].as_str())
            .collect();
        assert_eq!(uris, ["vink://session/status", "vink://windows"]);
        assert_eq!(list["result"]["resultType"], "complete");
        let templates = request(12, "resources/templates/list", json!({}));
        assert_eq!(
            templates["result"]["resourceTemplates"][0]["uriTemplate"],
            "vink://run/{run_id}/logs"
        );
        let missing = request(13, "resources/read", json!({ "uri": "vink://nope" }));
        assert_eq!(missing["error"]["code"], -32602);
        assert_eq!(missing["error"]["data"]["uri"], "vink://nope");
    }
}
