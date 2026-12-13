//! Names that people and agents write by hand, such as the arguments of an
//! MCP tool: one that nobody reads is an error, not something to ignore, and
//! the error proposes the right one.

use anyhow::{Result, bail};
use serde_json::{Map, Value};

/// Other names for the same thing: those of an earlier alpha, of the agent's
/// protocol and of the command line. Only to propose the right one.
const OTHER_NAMES: &[(&str, &str)] = &[
    ("wait_ms", "timeout_ms"),
    ("timeout", "timeout_ms"),
    ("image", "image_path"),
    ("process_name", "process"),
    ("focus_process", "process"),
    ("relative_to_process", "process"),
    ("relative_to_hwnd", "hwnd"),
    ("title_contains", "title"),
    ("working_dir", "cwd"),
    ("tail_lines", "tail"),
    ("include_frame", "frame"),
    ("run", "run_id"),
    ("run", "run_ids"),
    ("run_id", "run_ids"),
    ("instance", "instances"),
    ("out", "out_path"),
    ("out", "out_dir"),
    ("path", "out_path"),
    ("compare", "compare_path"),
    ("after", "after_seq"),
    ("frame", "frame_id"),
    ("type", "control_type"),
    ("lease", "lease_ms"),
];

/// The name of `known` that whoever wrote `key` probably wanted.
fn proposal<'a>(key: &str, known: &[&'a str]) -> Option<&'a str> {
    let find = |name: &str| known.iter().copied().find(|k| *k == name);
    let plain = |name: &str| name.replace(['-', '_'], "").to_lowercase();
    let renamed = || {
        OTHER_NAMES
            .iter()
            .filter(|(other, _)| *other == key)
            .find_map(|(_, name)| find(name))
    };
    let near = || {
        known
            .iter()
            .map(|k| (strsim::osa_distance(&plain(key), &plain(k)), *k))
            .filter(|(distance, k)| distance * 3 <= k.len().max(key.len()))
            .min_by_key(|(distance, _)| *distance)
            .map(|(_, k)| k)
    };
    known
        .iter()
        .copied()
        .find(|k| plain(k) == plain(key))
        .or_else(renamed)
        .or_else(near)
}

/// A serde message about an unknown field, with the name that was probably
/// meant next to it. Other messages stay as they are.
pub fn propose_field(message: &str) -> String {
    const UNKNOWN: &str = "unknown field `";
    let Some(start) = message.find(UNKNOWN) else {
        return message.to_string();
    };
    // `key`, then the names it takes: expected `a`, `b` or one of `a`, `b`.
    let names: Vec<&str> = message[start..].split('`').skip(1).step_by(2).collect();
    let Some((key, known)) = names.split_first() else {
        return message.to_string();
    };
    match proposal(key, known) {
        Some(name) => {
            let end = start + UNKNOWN.len() + key.len() + 1;
            format!(
                "{} (did you mean `{name}`?){}",
                &message[..end],
                &message[end..]
            )
        }
        None => message.to_string(),
    }
}

/// Fails when `value` has a key that is not in `known`. `what` is who takes
/// them, for the message.
pub fn check(what: &str, value: &Map<String, Value>, known: &[&str]) -> Result<()> {
    let unknown: Vec<String> = value
        .keys()
        .filter(|key| !known.contains(&key.as_str()))
        .map(|key| match proposal(key, known) {
            Some(name) => format!("`{key}` (did you mean `{name}`?)"),
            None => format!("`{key}`"),
        })
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    let takes = if known.is_empty() {
        "It takes no arguments.".to_string()
    } else {
        format!("It takes {}.", known.join(", "))
    };
    bail!("{what} does not take {}. {takes}", unknown.join(" or "))
}

/// [`check`] for `value` and what is inside it, against a JSON schema.
pub fn check_schema(what: &str, value: &Value, schema: &Value) -> Result<()> {
    if let (Some(value), Some(props)) = (value.as_object(), schema["properties"].as_object()) {
        let known: Vec<&str> = props.keys().map(String::as_str).collect();
        check(what, value, &known)?;
        for (key, value) in value {
            check_schema(&format!("`{key}` of {what}"), value, &props[key])?;
        }
    }
    if let (Some(list), Some(items)) = (value.as_array(), schema.get("items")) {
        for (i, value) in list.iter().enumerate() {
            check_schema(&format!("Item {i} in {what}"), value, items)?;
        }
    }
    Ok(())
}

/// Says in the schema that [`check_schema`] refuses other keys.
pub fn announce(schema: &mut Value) {
    if schema["properties"].is_object() {
        for prop in schema["properties"].as_object_mut().unwrap().values_mut() {
            announce(prop);
        }
        schema["additionalProperties"] = false.into();
    }
    if let Some(items) = schema.get_mut("items") {
        announce(items);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const CLICK: &[&str] = &["x", "y", "process", "hwnd", "run_id", "hold_ms", "frame_id"];

    #[test]
    fn the_name_that_was_meant_is_proposed() {
        for (key, meant) in [
            ("proces", "process"),
            ("process_name", "process"),
            ("relative_to_hwnd", "hwnd"),
            ("run", "run_id"),
            ("runId", "run_id"),
            ("hold-ms", "hold_ms"),
            ("hold_msec", "hold_ms"),
        ] {
            assert_eq!(proposal(key, CLICK), Some(meant), "{key}");
        }
        for key in ["title", "z", "observe", "timeout_ms"] {
            assert_eq!(proposal(key, CLICK), None, "{key}");
        }
        // The same old name became another one in each place.
        assert_eq!(proposal("run", &["run_ids"]), Some("run_ids"));
        assert_eq!(proposal("image", &["image_path"]), Some("image_path"));
    }

    #[test]
    fn a_serde_message_gets_the_name_that_was_meant() {
        assert_eq!(
            propose_field(
                "unknown field `lauch_exe`, expected one of `name`, `launch_exe`, `args`"
            ),
            "unknown field `lauch_exe` (did you mean `launch_exe`?), expected one of `name`, `launch_exe`, `args`"
        );
        assert_eq!(
            propose_field("unknown field `pahts`, expected `paths` or `keep_failures`"),
            "unknown field `pahts` (did you mean `paths`?), expected `paths` or `keep_failures`"
        );
        for same in [
            "unknown field `zzz`, expected one of `name`, `launch_exe`",
            "unknown field `zzz`, there are no fields",
            "missing field `name`",
            "invalid type: string \"a\", expected a boolean",
        ] {
            assert_eq!(propose_field(same), same);
        }
    }

    #[test]
    fn every_unknown_key_is_named_at_any_depth() {
        let schema = json!({ "type": "object", "properties": {
            "keys": { "type": "array", "items": { "type": "string" } },
            "env": { "type": "object", "additionalProperties": { "type": "string" } },
            "steps": { "type": "array", "items": { "type": "object", "properties": {
                "lx": { "type": "number" },
            } } },
        } });
        let check = |value: Value| check_schema("vink_x", &value, &schema);
        check(json!({ "keys": ["a"], "env": { "ANY": "1" }, "steps": [{ "lx": 1 }] })).unwrap();
        // What is not an object is for the type to refuse.
        check(json!({ "steps": [7], "keys": { "a": 1 } })).unwrap();
        let err = check(json!({ "key": ["a"], "other": 1 })).unwrap_err();
        assert_eq!(
            err.to_string(),
            "vink_x does not take `key` (did you mean `keys`?) or `other`. It takes keys, env, steps."
        );
        let err = check(json!({ "steps": [{ "lx": 1 }, { "lz": 1 }] })).unwrap_err();
        assert!(
            err.to_string()
                .starts_with("Item 1 in `steps` of vink_x does not take `lz`"),
            "{err}"
        );
    }
}
