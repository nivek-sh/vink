//! How commands print their results: readable text for a person at a
//! terminal, JSON for scripts, CI and agents.

use std::io::IsTerminal;
use std::sync::OnceLock;

use anyhow::Result;
use serde_json::Value;

/// Value of `--output` (or `VINK_OUTPUT`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum OutputArg {
    /// Text when stdout is a terminal, JSON when it is piped or redirected
    Auto,
    /// Readable text
    Text,
    /// Pretty-printed JSON
    Json,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Text,
    Json,
}

static FORMAT: OnceLock<Format> = OnceLock::new();

/// Fixes the format for this process. `auto` looks at stdout once.
pub fn init(arg: OutputArg) {
    let format = match arg {
        OutputArg::Text => Format::Text,
        OutputArg::Json => Format::Json,
        OutputArg::Auto if std::io::stdout().is_terminal() => Format::Text,
        OutputArg::Auto => Format::Json,
    };
    let _ = FORMAT.set(format);
}

/// The format chosen by [`init`]; JSON when nothing chose one, so library
/// callers and tests keep machine-readable output.
pub fn format() -> Format {
    FORMAT.get().copied().unwrap_or(Format::Json)
}

/// Prints a command result in the chosen format.
pub fn print(value: &impl serde::Serialize) -> Result<()> {
    print_with(value, |_| None)
}

/// Like [`print`], but `text` may render the value itself for people; when
/// it returns `None` the generic text layout is used.
pub fn print_with(
    value: &impl serde::Serialize,
    text: impl FnOnce(&Value) -> Option<String>,
) -> Result<()> {
    let value = serde_json::to_value(value)?;
    match format() {
        Format::Json => println!("{}", serde_json::to_string_pretty(&value)?),
        Format::Text => {
            let out = text(&value).unwrap_or_else(|| render(&value));
            print!("{out}");
            if !out.is_empty() && !out.ends_with('\n') {
                println!();
            }
        }
    }
    Ok(())
}

/// Generic text layout of a JSON value: aligned `Label: value` lines,
/// nested objects indented, lists as `- item`, multi-line strings as
/// indented blocks, and null fields left out.
pub fn render(value: &Value) -> String {
    let mut out = String::new();
    match value {
        Value::Object(_) => write_object(&mut out, value, 0),
        Value::Array(items) if items.is_empty() => out.push_str("(none)\n"),
        Value::Array(items) => write_list(&mut out, items, 0),
        other => {
            write_block(&mut out, &scalar(other), 0);
        }
    }
    out
}

fn pad(indent: usize) -> String {
    " ".repeat(indent)
}

fn write_object(out: &mut String, value: &Value, indent: usize) {
    let Value::Object(map) = value else { return };
    let fields: Vec<(String, &Value)> = map
        .iter()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, v)| (label(k), v))
        .collect();
    let width = fields
        .iter()
        .filter(|(_, v)| inline(v).is_some())
        .map(|(l, _)| l.chars().count() + 1)
        .max()
        .unwrap_or(0);
    for (label, v) in fields {
        match inline(v) {
            Some(text) => {
                let head = format!("{label}:");
                out.push_str(&format!("{}{head:<width$} {text}\n", pad(indent)));
            }
            None => {
                out.push_str(&format!("{}{label}:\n", pad(indent)));
                match v {
                    Value::Object(_) => write_object(out, v, indent + 2),
                    Value::Array(items) => write_list(out, items, indent + 2),
                    other => write_block(out, &scalar(other), indent + 2),
                }
            }
        }
    }
}

fn write_list(out: &mut String, items: &[Value], indent: usize) {
    for item in items {
        match item {
            Value::Object(_) => {
                let mut body = String::new();
                write_object(&mut body, item, indent + 2);
                // Put the first field on the dash line.
                let body = body.strip_prefix(&pad(indent + 2)).unwrap_or(&body);
                out.push_str(&format!("{}- {body}", pad(indent)));
            }
            Value::Array(inner) => {
                out.push_str(&format!("{}-\n", pad(indent)));
                write_list(out, inner, indent + 2);
            }
            other => {
                let text = scalar(other);
                let mut lines = text.lines();
                out.push_str(&format!(
                    "{}- {}\n",
                    pad(indent),
                    lines.next().unwrap_or_default()
                ));
                for line in lines {
                    out.push_str(&format!("{}  {line}\n", pad(indent)));
                }
            }
        }
    }
}

fn write_block(out: &mut String, text: &str, indent: usize) {
    for line in text.lines() {
        out.push_str(&format!("{}{line}\n", pad(indent)));
    }
}

/// One-line rendering of a value, or `None` when it needs its own lines.
fn inline(v: &Value) -> Option<String> {
    match v {
        Value::Object(map) if map.values().all(Value::is_null) => Some("(none)".into()),
        Value::Object(_) => None,
        Value::Array(items) if items.is_empty() => Some("(none)".into()),
        Value::Array(items) => {
            if items.iter().any(|i| i.is_object() || i.is_array()) {
                return None;
            }
            let parts: Vec<String> = items.iter().map(scalar).collect();
            let joined = parts.join(", ");
            (joined.len() <= 60 && !joined.contains('\n')).then_some(joined)
        }
        other => {
            let text = scalar(other);
            (!text.contains('\n')).then_some(text)
        }
    }
}

fn scalar(v: &Value) -> String {
    match v {
        Value::Null => "-".into(),
        Value::Bool(true) => "yes".into(),
        Value::Bool(false) => "no".into(),
        Value::Number(n) => n.to_string(),
        // `\\?\C:\...` is how Windows spells long paths internally; people know `C:\...`.
        Value::String(s) => s.strip_prefix(r"\\?\").unwrap_or(s).to_string(),
        other => other.to_string(),
    }
}

/// `session_id` → `Session ID`.
fn label(key: &str) -> String {
    let words: Vec<String> = key
        .split('_')
        .filter(|w| !w.is_empty())
        .map(|w| match w {
            "id" | "pid" | "url" | "gpu" | "cpu" | "hwnd" | "ocr" | "uia" | "rdp" | "vbs"
            | "json" | "dxgi" | "vram" | "exe" => w.to_uppercase(),
            "sha256" => "SHA-256".into(),
            "ms" | "mb" | "kb" => w.to_string(),
            _ => w.to_string(),
        })
        .collect();
    let mut text = words.join(" ");
    if let Some(first) = text.get(0..1) {
        text = first.to_uppercase() + &text[1..];
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn labels_read_like_words() {
        assert_eq!(label("session_id"), "Session ID");
        assert_eq!(label("vink_version"), "Vink version");
        assert_eq!(label("elevated_exe"), "Elevated EXE");
        assert_eq!(label("sha256"), "SHA-256");
    }

    #[test]
    fn objects_align_and_skip_nulls() {
        let text = render(&json!({
            "agent_stopped": true,
            "pid": 42,
            "child_session_id": null,
        }));
        assert_eq!(text, "Agent stopped: yes\nPID:           42\n");
    }

    #[test]
    fn multi_line_strings_become_blocks() {
        let text = render(&json!({
            "notes": ["Run this:\n    vink up\nThen check."],
        }));
        assert_eq!(
            text,
            "Notes:\n  - Run this:\n        vink up\n    Then check.\n"
        );
    }

    #[test]
    fn nested_objects_and_lists_indent() {
        let text = render(&json!({
            "agent": { "session_id": 25, "gpu_adapters": [] },
            "apps": [{ "path": "C:\\a.exe", "sha256": "ab" }],
        }));
        assert_eq!(
            text,
            "Agent:\n  Session ID:   25\n  GPU adapters: (none)\nApps:\n  - Path:    C:\\a.exe\n    SHA-256: ab\n"
        );
    }

    #[test]
    fn verbatim_paths_lose_their_prefix() {
        let text = render(&json!({ "path": r"\\?\C:\Games\a.exe" }));
        assert_eq!(text, "Path: C:\\Games\\a.exe\n");
    }

    #[test]
    fn short_scalar_lists_stay_on_one_line() {
        let text = render(&json!({ "logged_off_sessions": [23, 24] }));
        assert_eq!(text, "Logged off sessions: 23, 24\n");
    }
}
