//! The public contract: the agent protocol and the MCP tools, checked against
//! the snapshots in `tests/contract/` (see `docs/PROTOCOL.md`).
//!
//! Both snapshots come from the code: the protocol from the types that travel
//! (schemars reads their serde attributes) and the tools from the registry
//! that answers `tools/list`. Each is flattened to `path -> type`, so a change
//! shows as one changed line in review.
//!
//! A breaking change always fails. An addition fails too, asking to record it:
//! a field that is not in the snapshot could later be removed unnoticed.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use schemars::generate::SchemaSettings;
use serde_json::{Map, Value, json};

use crate::protocol::{
    AgentRequest, AgentResponse, AgentStatus, CaptureResult, ExecResult, LaunchResult,
    PROTOCOL_VERSION, ProcessStatusResult, RequestEnvelopeRef, ResponseEnvelope, WindowInfo,
};

/// Set to `1` to write the snapshots instead of checking them.
const UPDATE_VAR: &str = "VINK_UPDATE_CONTRACT";

/// `path -> type`; a type ending in `!` is always present (or required).
type Shape = BTreeMap<String, String>;

/// Which end reads the value, since each breaks in its own way.
#[derive(Clone, Copy, PartialEq)]
enum Reads {
    /// vink reads it: a new required field breaks the clients there are.
    Vink,
    /// The client reads it: a field that may now be missing breaks it.
    Client,
}

// ---------------------------------------------------------------------------
// Schema -> shape
// ---------------------------------------------------------------------------

/// The alternatives of a schema's type, e.g. `integer`, `null`, `"left"`,
/// `WindowInfo[]`. Named types stay names; their own shape is listed apart.
fn alternatives(schema: &Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(r) = schema["$ref"].as_str() {
        let name = r.rsplit('/').next().unwrap_or(r);
        // The root type refers to itself as "#".
        out.insert(if name == "#" { "Self" } else { name }.to_string());
        return out;
    }
    if let Some(c) = schema.get("const") {
        out.insert(c.to_string());
        return out;
    }
    if let Some(values) = schema["enum"].as_array() {
        out.extend(values.iter().map(Value::to_string));
        return out;
    }
    for key in ["anyOf", "oneOf"] {
        for s in schema[key].as_array().into_iter().flatten() {
            out.extend(alternatives(s));
        }
    }
    let types: Vec<&str> = match &schema["type"] {
        Value::String(t) => vec![t],
        Value::Array(ts) => ts.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    for t in types {
        if t == "array" {
            let items = match schema.get("items").or_else(|| schema["prefixItems"].get(0)) {
                Some(items) => join(&alternatives(items)),
                None => "any".into(),
            };
            out.insert(format!("[{items}]"));
        } else {
            out.insert(t.to_string());
        }
    }
    if out.is_empty() {
        out.insert("any".into());
    }
    out
}

fn join(alternatives: &BTreeSet<String>) -> String {
    alternatives.iter().cloned().collect::<Vec<_>>().join("|")
}

/// Adds the properties of `schema` to `shape`, inline objects included.
fn add_properties(schema: &Value, prefix: &str, shape: &mut Shape) {
    let required: Vec<&str> = schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    for (name, prop) in schema["properties"].as_object().into_iter().flatten() {
        let path = format!("{prefix}{name}");
        let mark = if required.contains(&name.as_str()) {
            "!"
        } else {
            ""
        };
        shape.insert(path.clone(), format!("{}{mark}", join(&alternatives(prop))));
        add_properties(prop, &format!("{path}."), shape);
        if let Some(items) = prop.get("items") {
            add_properties(items, &format!("{path}[]."), shape);
        }
    }
}

/// A named type: the fields of a struct, or the values of an enum.
fn shape_of(schema: &Value) -> Shape {
    let mut shape = Shape::new();
    add_properties(schema, "", &mut shape);
    if shape.is_empty() {
        shape.insert("(value)".into(), join(&alternatives(schema)));
    }
    shape
}

type Shapes = BTreeMap<String, Shape>;

/// The schema of `T` as it is read (`Reads::Vink`) or written
/// (`Reads::Client`), with the types it uses.
fn schema_of<T: JsonSchema>(reads: Reads) -> Value {
    let settings = match reads {
        Reads::Vink => SchemaSettings::draft2020_12().for_deserialize(),
        Reads::Client => SchemaSettings::draft2020_12().for_serialize(),
    };
    settings.into_generator().into_root_schema_for::<T>().into()
}

fn add_definitions(schema: &Value, types: &mut Shapes) {
    for (name, def) in schema["$defs"].as_object().into_iter().flatten() {
        types.insert(name.clone(), shape_of(def));
    }
}

/// `requests.<op>` and the types their fields use.
fn requests() -> (Shapes, Shapes) {
    let schema = schema_of::<AgentRequest>(Reads::Vink);
    let mut types = Shapes::new();
    add_definitions(&schema, &mut types);
    let mut ops = Shapes::new();
    for variant in schema["oneOf"].as_array().expect("one schema per request") {
        let op = variant["properties"]["op"]["const"]
            .as_str()
            .expect("the request's op")
            .to_string();
        let mut shape = Shape::new();
        add_properties(variant, "", &mut shape);
        // A variant that holds a struct (`subscribe`) takes its fields.
        if let Some(r) = variant["$ref"].as_str() {
            let name = r.rsplit('/').next().unwrap_or_default();
            add_properties(&schema["$defs"][name], "", &mut shape);
        }
        shape.remove("op");
        ops.insert(op, shape);
    }
    (ops, types)
}

/// The types of the answers' `data`, by name, and those they use.
fn responses() -> Shapes {
    let mut types = Shapes::new();
    fn add<T: JsonSchema>(types: &mut Shapes) {
        let schema = schema_of::<T>(Reads::Client);
        types.insert(T::schema_name().into_owned(), shape_of(&schema));
        add_definitions(&schema, types);
    }
    add::<AgentStatus>(&mut types);
    add::<CaptureResult>(&mut types);
    add::<ExecResult>(&mut types);
    add::<LaunchResult>(&mut types);
    add::<ProcessStatusResult>(&mut types);
    add::<WindowInfo>(&mut types);
    add::<crate::dispatch::Receipt>(&mut types);
    add::<crate::health::RunHealthReport>(&mut types);
    add::<crate::perf::GpuMemoryReport>(&mut types);
    add::<crate::perf::PerfSnapshot>(&mut types);
    add::<crate::runs::RunInfo>(&mut types);
    add::<crate::runs::RunOutput>(&mut types);
    add::<crate::runs::StopResult>(&mut types);
    add::<crate::uia::UiNode>(&mut types);
    add::<crate::visual::WaitVisualResult>(&mut types);
    add::<crate::wire::Hello>(&mut types);
    types
}

fn keys(v: &Value) -> Vec<&String> {
    v.as_object()
        .into_iter()
        .flatten()
        .map(|(k, _)| k)
        .collect()
}

/// The fields around every request and answer.
fn envelope() -> Value {
    let request = serde_json::to_value(RequestEnvelopeRef {
        seq: 1,
        id: Some("a"),
        deadline_ms: Some(1),
        req: &AgentRequest::Ping,
    })
    .unwrap();
    let receipt: crate::dispatch::Receipt = serde_json::from_value(json!({
        "id": "a", "op": "ping", "lane": "free", "state": "done", "queued_ms": 0
    }))
    .unwrap();
    let answer = |resp: AgentResponse| {
        serde_json::to_value(ResponseEnvelope {
            seq: Some(1),
            resp: &resp,
            receipt: Some(&receipt),
        })
        .unwrap()
    };
    json!({
        "request": keys(&request),
        "ok": keys(&answer(AgentResponse::ok(1))),
        "error": keys(&answer(AgentResponse::err_code("c", "m"))),
    })
}

fn protocol_contract() -> Value {
    let (requests, request_types) = requests();
    json!({
        "version": PROTOCOL_VERSION,
        "features": crate::wire::FEATURES,
        "envelope": envelope(),
        "requests": requests,
        "request_types": request_types,
        "response_types": responses(),
    })
}

fn mcp_contract() -> Value {
    let tools: Shapes = crate::mcp::tools::TOOLS
        .iter()
        .map(|t| {
            (
                t.name.to_string(),
                tool_shape(&t.definition()["inputSchema"]),
            )
        })
        .collect();
    json!({ "tools": tools })
}

fn tool_shape(schema: &Value) -> Shape {
    let mut shape = Shape::new();
    add_properties(schema, "", &mut shape);
    shape
}

// ---------------------------------------------------------------------------
// Comparison
// ---------------------------------------------------------------------------

#[derive(Debug, Default, PartialEq)]
struct Changes {
    breaking: Vec<String>,
    added: Vec<String>,
}

/// Splits `a|[b|c]|d` at the bars outside brackets and quotes.
fn split_type(ty: &str) -> BTreeSet<&str> {
    let (mut out, mut depth, mut quoted, mut start) = (BTreeSet::new(), 0, false, 0);
    for (i, c) in ty.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '[' if !quoted => depth += 1,
            ']' if !quoted => depth -= 1,
            '|' if !quoted && depth == 0 => {
                out.insert(&ty[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.insert(&ty[start..]);
    out
}

/// Whether everything `old` allowed is still allowed by `new`.
fn keeps(old: &str, new: &str) -> bool {
    let new = split_type(new);
    split_type(old).into_iter().all(|o| {
        new.contains(o)
            || o.strip_prefix('[')
                .and_then(|o| o.strip_suffix(']'))
                .is_some_and(|o| {
                    new.iter().any(|n| {
                        n.strip_prefix('[')
                            .and_then(|n| n.strip_suffix(']'))
                            .is_some_and(|n| keeps(o, n))
                    })
                })
    })
}

fn compare_field(path: &str, old: &str, new: &str, reads: Reads, out: &mut Changes) {
    if old == new {
        return;
    }
    let (old_ty, new_ty) = (old.trim_end_matches('!'), new.trim_end_matches('!'));
    let (was_required, is_required) = (old.ends_with('!'), new.ends_with('!'));
    if !keeps(old_ty, new_ty) {
        out.breaking
            .push(format!("{path}: was {old_ty}, now {new_ty}"));
    } else if reads == Reads::Client
        && !old_ty.contains("null")
        && split_type(new_ty).contains("null")
    {
        out.breaking.push(format!("{path}: may now be null"));
    } else if old_ty != new_ty {
        out.added.push(format!("{path}: {old_ty} -> {new_ty}"));
    }
    match (reads, was_required, is_required) {
        (Reads::Vink, false, true) => out.breaking.push(format!("{path}: is now required")),
        (Reads::Client, true, false) => out.breaking.push(format!("{path}: may now be missing")),
        (_, a, b) if a != b => out.added.push(format!("{path}: {old} -> {new}")),
        _ => {}
    }
}

/// Compares `group.name.field` entries.
fn compare_shapes(group: &str, old: &Value, new: &Value, reads: Reads, out: &mut Changes) {
    let empty = Map::new();
    let map = |v: &Value| v.as_object().cloned().unwrap_or_default();
    let (old, new) = (map(old), map(new));
    for (name, old_shape) in &old {
        let Some(new_shape) = new.get(name) else {
            out.breaking.push(format!("{group}.{name}: removed"));
            continue;
        };
        let old_shape = old_shape.as_object().unwrap_or(&empty);
        let new_shape = new_shape.as_object().unwrap_or(&empty);
        for (field, old_ty) in old_shape {
            let path = format!("{group}.{name}.{field}");
            match new_shape.get(field) {
                None => out.breaking.push(format!("{path}: removed")),
                Some(new_ty) => compare_field(
                    &path,
                    old_ty.as_str().unwrap_or_default(),
                    new_ty.as_str().unwrap_or_default(),
                    reads,
                    out,
                ),
            }
        }
        for (field, ty) in new_shape
            .iter()
            .filter(|(f, _)| !old_shape.contains_key(*f))
        {
            let ty = ty.as_str().unwrap_or_default();
            let path = format!("{group}.{name}.{field}");
            // Inside an object that is itself new or optional, a required
            // field asks nothing of the clients there are.
            let asks_more = reads == Reads::Vink && ty.ends_with('!') && {
                let parent = field
                    .rsplit_once('.')
                    .map(|(p, _)| p.trim_end_matches("[]"));
                parent.is_none_or(|p| old_shape.contains_key(p))
            };
            if asks_more {
                out.breaking
                    .push(format!("{path}: new, and required ({ty})"));
            } else {
                out.added.push(format!("{path}: {ty}"));
            }
        }
    }
    for name in new.keys().filter(|n| !old.contains_key(*n)) {
        out.added.push(format!("{group}.{name}"));
    }
}

/// Compares lists of names, such as the features.
fn compare_names(group: &str, old: &Value, new: &Value, out: &mut Changes) {
    let names = |v: &Value| -> BTreeSet<String> {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| n.as_str().map(str::to_string))
            .collect()
    };
    let (old, new) = (names(old), names(new));
    out.breaking.extend(
        old.difference(&new)
            .map(|n| format!("{group}.{n}: removed")),
    );
    out.added
        .extend(new.difference(&old).map(|n| format!("{group}.{n}")));
}

fn compare_protocol(old: &Value, new: &Value) -> Changes {
    let mut out = Changes::default();
    if old["version"] != new["version"] {
        // A new version is the one way to break the protocol on purpose.
        out.added
            .push(format!("version: {} -> {}", old["version"], new["version"]));
        return out;
    }
    compare_names("features", &old["features"], &new["features"], &mut out);
    for part in ["request", "ok", "error"] {
        compare_names(
            &format!("envelope.{part}"),
            &old["envelope"][part],
            &new["envelope"][part],
            &mut out,
        );
    }
    for (group, reads) in [
        ("requests", Reads::Vink),
        ("request_types", Reads::Vink),
        ("response_types", Reads::Client),
    ] {
        compare_shapes(group, &old[group], &new[group], reads, &mut out);
    }
    out
}

fn compare_mcp(old: &Value, new: &Value) -> Changes {
    let mut out = Changes::default();
    compare_shapes("tools", &old["tools"], &new["tools"], Reads::Vink, &mut out);
    out
}

fn check(file: &str, new: Value, compare: fn(&Value, &Value) -> Changes) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/contract")
        .join(file);
    if std::env::var_os(UPDATE_VAR).is_some_and(|v| v == "1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text = serde_json::to_string_pretty(&new).unwrap() + "\n";
        std::fs::write(&path, text).unwrap();
        return;
    }
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e}. Write it with {UPDATE_VAR}=1", path.display()));
    let old: Value = serde_json::from_str(&text).unwrap();
    let changes = compare(&old, &new);
    let list = |items: &[String]| items.join("\n  ");
    assert!(
        changes.breaking.is_empty(),
        "This change breaks clients or agents in use ({file}):\n  {}\nKeep the old form, or see docs/PROTOCOL.md.",
        list(&changes.breaking)
    );
    assert!(
        changes.added.is_empty(),
        "This change adds to the contract ({file}):\n  {}\nRecord it: run `cargo test contract` with {UPDATE_VAR}=1 and commit tests/contract.",
        list(&changes.added)
    );
}

#[test]
fn protocol_keeps_its_contract() {
    check("protocol.json", protocol_contract(), compare_protocol);
}

#[test]
fn mcp_tools_keep_their_contract() {
    check("mcp-tools.json", mcp_contract(), compare_mcp);
}

// ---------------------------------------------------------------------------
// The comparison itself
// ---------------------------------------------------------------------------

fn tools(fields: Value) -> Value {
    json!({ "tools": { "vink_x": fields } })
}

/// How the tool `vink_x` changes between two sets of fields.
fn tool_change(old: Value, new: Value) -> Changes {
    compare_mcp(&tools(old), &tools(new))
}

#[test]
fn removed_and_renamed_names_break() {
    let old = tools(json!({ "a": "string" }));
    let c = compare_mcp(&old, &json!({ "tools": { "vink_y": { "a": "string" } } }));
    assert_eq!(c.breaking, ["tools.vink_x: removed"]);
    assert_eq!(c.added, ["tools.vink_y"]);
    let c = tool_change(json!({ "a": "string" }), json!({ "b": "string" }));
    assert_eq!(c.breaking, ["tools.vink_x.a: removed"]);
    assert_eq!(c.added, ["tools.vink_x.b: string"]);
    let c = compare_protocol(
        &json!({ "version": 3, "features": ["events", "lanes"] }),
        &json!({ "version": 3, "features": ["events"] }),
    );
    assert_eq!(c.breaking, ["features.lanes: removed"]);
}

#[test]
fn changed_types_and_removed_enum_values_break() {
    let breaks = |old: &str, new: &str| {
        !tool_change(json!({ "a": old }), json!({ "a": new }))
            .breaking
            .is_empty()
    };
    assert!(breaks("integer", "string"));
    assert!(breaks("[integer]", "[string]"));
    assert!(breaks("string", "[string]"));
    assert!(breaks(r#""left"|"right""#, r#""left""#));
    assert!(breaks("integer|null", "integer"));
    assert!(!breaks(r#""left""#, r#""left"|"right""#));
    assert!(!breaks(r#"["a"]"#, r#"["a"|"b"]"#));
    assert!(!breaks("integer", "integer|string"));
}

#[test]
fn required_matters_on_the_side_that_reads() {
    let change = |old: &str, new: &str, reads| {
        let mut out = Changes::default();
        compare_field("a", old, new, reads, &mut out);
        !out.breaking.is_empty()
    };
    assert!(change("string", "string!", Reads::Vink));
    assert!(!change("string!", "string", Reads::Vink));
    assert!(change("string!", "string", Reads::Client));
    assert!(!change("string", "string!", Reads::Client));
    assert!(change("string!", "null|string!", Reads::Client));
    assert!(!change("string", "null|string", Reads::Vink));
}

#[test]
fn new_required_input_breaks_unless_its_object_is_new() {
    let old = json!({ "a": "string" });
    let c = tool_change(old.clone(), json!({ "a": "string", "b": "string!" }));
    assert_eq!(c.breaking, ["tools.vink_x.b: new, and required (string!)"]);
    let c = tool_change(old.clone(), json!({ "a": "string", "b": "string" }));
    assert!(c.breaking.is_empty() && c.added.len() == 1, "{c:?}");
    let c = tool_change(
        old,
        json!({ "a": "string", "steps": "[object]", "steps[].do": "string!" }),
    );
    assert!(c.breaking.is_empty(), "{c:?}");
    let steps = json!({ "steps": "[object]" });
    let c = tool_change(
        steps,
        json!({ "steps": "[object]", "steps[].do": "string!" }),
    );
    assert!(!c.breaking.is_empty());
}

#[test]
fn a_new_protocol_version_may_change_everything() {
    let old = json!({ "version": 3, "features": ["lanes"] });
    let new = json!({ "version": 4, "features": [] });
    let c = compare_protocol(&old, &new);
    assert!(c.breaking.is_empty());
    assert_eq!(c.added, ["version: 3 -> 4"]);
}

#[test]
fn the_snapshot_covers_every_request_and_tool() {
    let (ops, _) = requests();
    let subscribe = &ops["subscribe"];
    assert!(subscribe.contains_key("log_paths"), "{subscribe:?}");
    assert_eq!(ops["click"]["x"], "integer!");
    assert_eq!(ops["launch"]["args"], "[string]");
    assert_eq!(
        mcp_contract()["tools"].as_object().unwrap().len(),
        crate::mcp::tools::TOOLS.len()
    );
}
