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
//!
//! The copies in `tests/contract/0.1/` are the interface that 0.1 promises to
//! keep. Nothing here writes them.

mod transcript;

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use schemars::generate::SchemaSettings;
use serde_json::{Map, Value, json};

use crate::events::{EventBody, EventFrame, EventStamp};
use crate::protocol::{
    AgentRequest, AgentResponse, ErrorCode, PROTOCOL_VERSION, ReplyData, RequestEnvelope,
    RequestEnvelopeRef, ResponseEnvelope,
};
use crate::wire::{Hello, HelloError, HelloFrame};

/// Set to `1` to record additions in the snapshots. It records a break only
/// with `breaking`, so none goes in unnoticed.
const UPDATE_VAR: &str = "VINK_UPDATE_CONTRACT";

/// `path -> type`; a type ending in `!` is always present (or required), and
/// one with ` = value` has that default.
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
/// `[WindowInfo]`. Named types stay names; their own shape is listed apart.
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
            if let Some(items) = schema["prefixItems"].as_array() {
                let types = items
                    .iter()
                    .map(|i| join(&alternatives(i)))
                    .collect::<Vec<_>>();
                out.insert(format!("tuple[{}]", types.join(", ")));
            } else {
                let items = schema
                    .get("items")
                    .map_or_else(|| "any".into(), |i| join(&alternatives(i)));
                if let Some(size) = schema
                    .get("maxItems")
                    .filter(|size| **size == schema["minItems"])
                {
                    out.insert(format!("[{items}; {size}]"));
                } else {
                    out.insert(format!("[{items}]"));
                }
            }
        } else if let ("object", Some(values)) = (
            t,
            schema.get("additionalProperties").filter(|v| v.is_object()),
        ) {
            out.insert(format!("map[{}]", join(&alternatives(values))));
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
        let default = prop
            .get("default")
            // Those are the same as leaving it out.
            .filter(|d| !d.is_null() && **d != json!([]) && **d != json!({}))
            .map(|d| format!("{DEFAULT}{d}"))
            .unwrap_or_default();
        let ty = join(&alternatives(prop));
        shape.insert(path.clone(), format!("{ty}{mark}{default}"));
        add_properties(prop, &format!("{path}."), shape);
        for (keyword, suffix) in [("items", "[]"), ("additionalProperties", "{}")] {
            if let Some(items) = prop.get(keyword) {
                add_properties(items, &format!("{path}{suffix}."), shape);
            }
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

const DEFAULT: &str = " = ";

type Shapes = BTreeMap<String, Shape>;

/// The schema of `T` as it is read (`Reads::Vink`) or written
/// (`Reads::Client`), with the types it uses.
fn schema_of<T: JsonSchema>(reads: Reads) -> Value {
    let settings = match reads {
        Reads::Vink => SchemaSettings::draft2020_12().for_deserialize(),
        Reads::Client => SchemaSettings::draft2020_12().for_serialize(),
    };
    let mut schema = settings.into_generator().into_root_schema_for::<T>().into();
    if reads == Reads::Client {
        // Only the side that reads fills them in.
        forget_defaults(&mut schema);
    }
    schema
}

fn forget_defaults(schema: &mut Value) {
    match schema {
        Value::Object(map) => {
            // A field may be called so too.
            if !map.get("default").is_some_and(|d| d.get("type").is_some()) {
                map.remove("default");
            }
            map.values_mut().for_each(forget_defaults);
        }
        Value::Array(list) => list.iter_mut().for_each(forget_defaults),
        _ => {}
    }
}

fn add_definitions(schema: &Value, types: &mut Shapes) {
    for (name, def) in schema["$defs"].as_object().into_iter().flatten() {
        let cases = match name.as_str() {
            "BatchStep" => Some(external_variants(def)),
            "LiveEvent" => Some(tagged_variants(def, "type")),
            _ => None,
        };
        let shape = cases.map_or_else(
            || shape_of(def),
            |cases| {
                cases
                    .into_iter()
                    .flat_map(|(name, fields)| {
                        fields
                            .into_iter()
                            .map(move |(field, ty)| (format!("{name}.{field}"), ty))
                    })
                    .collect()
            },
        );
        if let Some(old) = types.insert(name.clone(), shape.clone()) {
            assert_eq!(old, shape, "Conflicting schemas for {name}");
        }
    }
}

/// The fields of each case of an internally tagged enum.
fn tagged_variants(schema: &Value, tag: &str) -> Shapes {
    variants(schema)
        .map(|variant| {
            let name = variant["properties"][tag]["const"]
                .as_str()
                .expect("variant tag");
            let mut shape = Shape::new();
            if let Some(name) = variant["$ref"]
                .as_str()
                .and_then(|r| r.strip_prefix("#/$defs/"))
            {
                let body = schema["$defs"]
                    .get(name)
                    .expect("variant's referenced fields");
                add_properties(body, "", &mut shape);
            }
            add_properties(variant, "", &mut shape);
            shape.remove(tag);
            (name.into(), shape)
        })
        .collect()
}

fn variants(schema: &Value) -> impl Iterator<Item = &Value> {
    schema["oneOf"]
        .as_array()
        .expect("one schema per variant")
        .iter()
}

fn external_variants(schema: &Value) -> Shapes {
    variants(schema)
        .map(|variant| {
            let props = variant["properties"].as_object().expect("variant wrapper");
            assert_eq!(props.len(), 1, "expected a single variant wrapper");
            let (name, payload) = props.iter().next().unwrap();
            (name.clone(), shape_of(payload))
        })
        .collect()
}

fn add<T: JsonSchema>(reads: Reads, types: &mut Shapes) {
    let schema = schema_of::<T>(reads);
    types.insert(T::schema_name().into_owned(), shape_of(&schema));
    add_definitions(&schema, types);
}

fn protocol_contract() -> Value {
    let request = schema_of::<AgentRequest>(Reads::Vink);
    let mut request_types = Shapes::new();
    add_definitions(&request, &mut request_types);
    add::<RequestEnvelope>(Reads::Vink, &mut request_types);
    add::<Hello>(Reads::Vink, &mut request_types);

    let reply = schema_of::<ReplyData>(Reads::Client);
    let mut response_types = Shapes::new();
    add_definitions(&reply, &mut response_types);
    add::<RequestEnvelopeRef>(Reads::Client, &mut response_types);
    add::<ResponseEnvelope>(Reads::Client, &mut response_types);
    add::<HelloFrame>(Reads::Client, &mut response_types);
    add::<HelloError>(Reads::Client, &mut response_types);
    add::<EventFrame>(Reads::Client, &mut response_types);
    add::<EventStamp>(Reads::Client, &mut response_types);
    add::<ErrorCode>(Reads::Client, &mut response_types);
    // Receipt lookup embeds an ordinary response in its data.
    let answer = schema_of::<AgentResponse>(Reads::Client);
    let events = schema_of::<EventBody>(Reads::Client);
    add_definitions(&events, &mut response_types);

    json!({
        "version": PROTOCOL_VERSION,
        "magic": std::str::from_utf8(&crate::wire::MAGIC).unwrap(),
        "features": crate::wire::FEATURES,
        "requests": tagged_variants(&request, "op"),
        "request_types": request_types,
        "reply_data": external_variants(&reply),
        "response_status": tagged_variants(&answer, "status"),
        "response_types": response_types,
        "events": tagged_variants(&events, "type"),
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
    assert_eq!(
        schema["type"], "object",
        "expected an object schema for tool arguments"
    );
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
    let (mut out, mut depth, mut quoted, mut escaped, mut start) =
        (BTreeSet::new(), 0, false, false, 0);
    for (i, c) in ty.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' if quoted => escaped = true,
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

fn collection_items(ty: &str) -> Option<(&str, &str)> {
    let (kind, items) = ty.split_once('[')?;
    matches!(kind, "" | "map").then_some((kind, items.strip_suffix(']')?))
}

/// Whether everything `old` allowed is still allowed by `new`.
fn keeps(old: &str, new: &str) -> bool {
    let new = split_type(new);
    split_type(old).into_iter().all(|o| {
        new.contains(o)
            || collection_items(o).is_some_and(|(kind, old_items)| {
                new.iter().any(|n| {
                    collection_items(n).is_some_and(|(new_kind, new_items)| {
                        kind == new_kind && keeps(old_items, new_items)
                    })
                })
            })
    })
}

/// Response enum values can grow. New JSON types can surprise a reader
/// even when all of the old types are still possible.
fn adds_response_type(old: &str, new: &str) -> bool {
    let old = split_type(old);
    split_type(new).difference(&old).any(|ty| {
        if ty.starts_with('"') && old.iter().any(|t| t.starts_with('"')) {
            return false;
        }
        !collection_items(ty).is_some_and(|(kind, new_items)| {
            old.iter().any(|t| {
                collection_items(t).is_some_and(|(old_kind, old_items)| {
                    kind == old_kind
                        && keeps(old_items, new_items)
                        && !adds_response_type(old_items, new_items)
                })
            })
        })
    })
}

fn compare_field(path: &str, old: &str, new: &str, reads: Reads, out: &mut Changes) {
    if old == new {
        return;
    }
    let default = |ty: &str| ty.split_once(DEFAULT).map(|(_, d)| d.to_string());
    match (default(old), default(new)) {
        (Some(a), Some(b)) if a != b => out
            .breaking
            .push(format!("{path}: the default was {a}, now {b}")),
        (Some(a), None) => out
            .breaking
            .push(format!("{path}: the default was {a}, now none")),
        (None, Some(b)) => out.added.push(format!("{path}: the default is {b}")),
        _ => {}
    }
    let (old, new) = (
        old.split(DEFAULT).next().unwrap_or(old),
        new.split(DEFAULT).next().unwrap_or(new),
    );
    let (old_ty, new_ty) = (old.trim_end_matches('!'), new.trim_end_matches('!'));
    let (was_required, is_required) = (old.ends_with('!'), new.ends_with('!'));
    if !keeps(old_ty, new_ty) || reads == Reads::Client && adds_response_type(old_ty, new_ty) {
        out.breaking
            .push(format!("{path}: was {old_ty}, now {new_ty}"));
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
    let (old, new) = (
        old.as_object().unwrap_or(&empty),
        new.as_object().unwrap_or(&empty),
    );
    for (name, old_shape) in old {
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
            // A new optional object can have required fields of its own.
            let asks_more = reads == Reads::Vink && ty.ends_with('!') && {
                let parent = field
                    .rsplit_once('.')
                    .map(|(p, _)| p.trim_end_matches("[]"));
                parent.is_none_or(|p| old_shape.contains_key(p.trim_end_matches("{}")))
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
    let newer = new["version"].as_u64() > old["version"].as_u64();
    for field in ["version", "magic"] {
        if old[field] != new[field] && !(newer && field == "version") {
            out.breaking
                .push(format!("{field}: was {}, now {}", old[field], new[field]));
        }
    }
    compare_names("features", &old["features"], &new["features"], &mut out);
    for (group, reads) in [
        ("requests", Reads::Vink),
        ("request_types", Reads::Vink),
        ("reply_data", Reads::Client),
        ("response_status", Reads::Client),
        ("response_types", Reads::Client),
        ("events", Reads::Client),
    ] {
        compare_shapes(group, &old[group], &new[group], reads, &mut out);
    }
    if newer {
        // A new version is the one way to break the protocol on purpose, and
        // it has to say what breaks.
        let broken = std::mem::take(&mut out.breaking);
        out.added
            .push(format!("version: {} -> {}", old["version"], new["version"]));
        out.added
            .extend(broken.into_iter().map(|b| format!("breaks {b}")));
    }
    out
}

fn compare_mcp(old: &Value, new: &Value) -> Changes {
    let mut out = Changes::default();
    compare_shapes("tools", &old["tools"], &new["tools"], Reads::Vink, &mut out);
    out
}

fn contract_file(file: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/contract")
        .join(file)
}

fn recorded(file: &str) -> Value {
    let path = contract_file(file);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap()
}

/// Whether to write the new snapshot, given what [`UPDATE_VAR`] says. `Err`
/// tells what is wrong.
fn verdict(file: &str, changes: &Changes, update: Option<&str>) -> Result<bool, String> {
    let list = |items: &[String]| items.join("\n  ");
    if !changes.breaking.is_empty() && update != Some("breaking") {
        return Err(format!(
            "This change breaks clients or agents in use ({file}):\n  {}\nKeep the old form, or see docs/PROTOCOL.md.",
            list(&changes.breaking)
        ));
    }
    if !changes.added.is_empty() && update.is_none() {
        return Err(format!(
            "This change adds to the contract ({file}):\n  {}\nRecord it: run `cargo test contract` with {UPDATE_VAR}=1 and commit tests/contract.",
            list(&changes.added)
        ));
    }
    Ok(update.is_some())
}

fn check(file: &str, new: Value, compare: fn(&Value, &Value) -> Changes) {
    let update = std::env::var(UPDATE_VAR).ok();
    let changes = compare(&recorded(file), &new);
    match verdict(file, &changes, update.as_deref()) {
        Ok(true) => {
            let text = serde_json::to_string_pretty(&new).unwrap() + "\n";
            std::fs::write(contract_file(file), text).unwrap();
        }
        Ok(false) => {}
        Err(why) => panic!("{why}"),
    }
}

#[test]
fn protocol_keeps_its_contract() {
    check("protocol.json", protocol_contract(), compare_protocol);
}

#[test]
fn mcp_tools_keep_their_contract() {
    check("mcp-tools.json", mcp_contract(), compare_mcp);
}

/// Tools whose names and fields 0.1 does not promise.
const EXPERIMENTAL: &[&str] = &["vink_shadow"];

/// What `new` breaks of the fixed copy of `file`.
fn broken_promises(file: &str, new: &Value, compare: fn(&Value, &Value) -> Changes) -> Vec<String> {
    let mut base = recorded(&format!("0.1/{file}"));
    if let Some(tools) = base["tools"].as_object_mut() {
        tools.retain(|name, _| !EXPERIMENTAL.contains(&name.as_str()));
    }
    let changes = compare(&base, new);
    // A new protocol version lists them apart.
    let by_version = changes
        .added
        .into_iter()
        .filter(|a| a.starts_with("breaks "));
    changes.breaking.into_iter().chain(by_version).collect()
}

#[test]
fn what_0_1_promises_stays() {
    let mut broken = broken_promises("protocol.json", &protocol_contract(), compare_protocol);
    broken.extend(broken_promises(
        "mcp-tools.json",
        &mcp_contract(),
        compare_mcp,
    ));
    assert!(
        broken.is_empty(),
        "This breaks what 0.1 promises, whatever {UPDATE_VAR} says:\n  {}\nSee docs/PROTOCOL.md.",
        broken.join("\n  ")
    );
}

/// Recording a break in the snapshots does not take it out of the promise.
#[test]
fn a_recorded_break_still_breaks_the_promise() {
    let mut new = mcp_contract();
    let tools = new["tools"].as_object_mut().unwrap();
    tools.remove("vink_shadow");
    tools["vink_click"].as_object_mut().unwrap().remove("x");
    assert_eq!(
        broken_promises("mcp-tools.json", &new, compare_mcp),
        ["tools.vink_click.x: removed"]
    );
    let mut new = protocol_contract();
    new["version"] = (PROTOCOL_VERSION + 1).into();
    new["requests"].as_object_mut().unwrap().remove("click");
    assert_eq!(
        broken_promises("protocol.json", &new, compare_protocol),
        ["breaks requests.click: removed"]
    );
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
    assert!(change("integer", "integer|string", Reads::Client));
    assert!(!change(r#"["a"]"#, r#"["a"|"b"]"#, Reads::Client));
    assert!(!change("string", "null|string", Reads::Vink));
}

#[test]
fn a_changed_default_breaks() {
    let change = |old: &str, new: &str| tool_change(json!({ "a": old }), json!({ "a": new }));
    assert_eq!(
        change("integer = 5", "integer = 6").breaking,
        ["tools.vink_x.a: the default was 5, now 6"]
    );
    assert!(!change("integer = 5", "integer").breaking.is_empty());
    let c = change("integer", "integer = 5");
    assert!(c.breaking.is_empty() && c.added.len() == 1, "{c:?}");
    let c = change("integer = 5", "integer|string = 5");
    assert!(c.breaking.is_empty() && c.added.len() == 1, "{c:?}");
    // Requiring what had a default is both.
    assert_eq!(change("integer = 5", "integer!").breaking.len(), 2);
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
    assert_eq!(
        c.added,
        ["version: 3 -> 4", "breaks features.lanes: removed"]
    );
    assert!(
        compare_protocol(&new, &old)
            .breaking
            .iter()
            .any(|msg| msg.starts_with("version:"))
    );
    let v3 = json!({ "version": 3, "magic": "VNK3\n" });
    let changed_magic = json!({ "version": 3, "magic": "VINK\n" });
    assert_eq!(compare_protocol(&v3, &changed_magic).breaking.len(), 1);
}

#[test]
fn recording_a_break_has_to_be_asked_for() {
    let change = |breaking: &[&str], added: &[&str]| Changes {
        breaking: breaking.iter().map(|s| s.to_string()).collect(),
        added: added.iter().map(|s| s.to_string()).collect(),
    };
    let adds = change(&[], &["tools.vink_x"]);
    assert!(verdict("f", &adds, None).is_err());
    assert_eq!(verdict("f", &adds, Some("1")), Ok(true));
    let breaks = change(&["tools.vink_x.a: removed"], &["tools.vink_x.b: string"]);
    for update in [None, Some("1"), Some("true")] {
        let why = verdict("f", &breaks, update).unwrap_err();
        assert!(why.contains("vink_x.a: removed"), "{why}");
    }
    assert_eq!(verdict("f", &breaks, Some("breaking")), Ok(true));
    assert_eq!(verdict("f", &change(&[], &[]), None), Ok(false));
}

#[test]
fn the_snapshot_covers_every_request_and_tool() {
    let snapshot = protocol_contract();
    let ops = &snapshot["requests"];
    assert_eq!(ops["subscribe"]["log_paths"], "[string]");
    assert_eq!(ops["click"]["x"], "integer!");
    assert_eq!(ops["launch"]["args"], "[string]");
    assert_eq!(snapshot["reply_data"]["status"]["event_seq"], "integer!");
    assert_eq!(snapshot["reply_data"]["status"]["pid"], "integer!");
    assert_eq!(snapshot["reply_data"]["scroll"]["frame_id"], "string");
    assert_eq!(
        snapshot["reply_data"]["clipboard_set"]["image"],
        "[integer; 2]|null!"
    );
    assert_eq!(
        snapshot["response_types"]["BatchStep"]["failed.code"],
        "null|string!"
    );
    assert_eq!(
        snapshot["events"]["window_shown"]["run_label"],
        "null|string"
    );
    assert_eq!(
        snapshot["events"]["process_crashed"]["exception_code"],
        "string!"
    );
    assert_eq!(
        snapshot["request_types"]["RequestEnvelope"]["seq"],
        "integer|null"
    );
    assert_eq!(
        snapshot["response_types"]["ResponseEnvelope"]["seq"],
        "integer|null!"
    );
    assert_eq!(
        mcp_contract()["tools"].as_object().unwrap().len(),
        crate::mcp::tools::TOOLS.len()
    );
}

#[test]
fn retiring_a_request_or_event_breaks_the_protocol() {
    let old = json!({
        "version": 3,
        "requests": { "ping": {} },
        "events": { "process_crashed": { "pid": "integer!" } },
        "reply_data": { "ping": { "pong": "boolean!" } },
    });
    let new = json!({
        "version": 3,
        "requests": { "probe": {} },
        "events": { "run_crashed": { "pid": "integer!" } },
        "reply_data": { "ping": { "is_alive": "boolean!" } },
    });
    let changes = compare_protocol(&old, &new);
    assert_eq!(
        changes.breaking,
        [
            "requests.ping: removed",
            "reply_data.ping.pong: removed",
            "events.process_crashed: removed"
        ]
    );
}

#[test]
fn additions_record_the_new_contract_without_a_break() {
    let old = json!({ "version": 3, "features": ["events"], "requests": { "ping": {} } });
    let new = json!({
        "version": 3,
        "features": ["events", "probe"],
        "requests": { "ping": {}, "probe": { "path": "string!" } },
    });
    let changes = compare_protocol(&old, &new);
    assert!(changes.breaking.is_empty());
    assert_eq!(changes.added, ["features.probe", "requests.probe"]);

    let changes = compare_mcp(&json!({ "tools": {} }), &tools(json!({ "a": "string!" })));
    assert!(changes.breaking.is_empty());
    assert_eq!(changes.added, ["tools.vink_x"]);
}
