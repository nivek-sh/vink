//! Writes values as TOML, one to a line and in the order given, which the
//! `toml` crate does not do.

use serde_json::{Map, Value};

/// `f32` values as a person writes them: 0.1, not 0.10000000149011612.
pub fn tidy(mut step: Value) -> Value {
    for v in step.as_object_mut().into_iter().flat_map(Map::values_mut) {
        if let Some(f) = v.as_f64().filter(|_| v.is_f64()) {
            *v = (f as f32).to_string().parse::<f64>().unwrap_or(f).into();
        }
    }
    step
}

pub fn comment(out: &mut String, lines: &[String]) {
    for line in lines {
        // A title or a name can have line breaks.
        let line: String = line
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        out.push_str(&format!("# {line}\n"));
    }
}

/// A value on one line. The escapes of a JSON string are also those of TOML.
pub fn toml_value(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let fields: Vec<String> = m
                .iter()
                .map(|(k, v)| format!("{k} = {}", toml_value(v)))
                .collect();
            format!("{{ {} }}", fields.join(", "))
        }
        Value::Array(a) => {
            let items: Vec<String> = a.iter().map(toml_value).collect();
            format!("[{}]", items.join(", "))
        }
        // TOML does not allow this one as it is.
        other => other.to_string().replace('\u{7f}', "\\u007F"),
    }
}
