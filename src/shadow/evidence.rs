//! What is kept of a comparison that did not end well: both pictures, their
//! difference, and the actions up to there.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::pair::Trace;
use super::{Plan, Rules, SIDES};
use crate::compare::compose_side_by_side;
use crate::imagediff::{DiffOptions, highlight, write_png};

/// Writes it to a new folder in `root`, and notes where in `out`. The verdict
/// stands also when that fails.
pub fn keep(root: &Path, out: &mut Value, plan: &Plan, rules: &Rules, trace: &Trace) {
    out["evidence"] = match write(root, out, plan, rules, trace) {
        Ok(v) => v,
        Err(e) => json!({ "error": format!("{e:#}") }),
    };
}

/// A folder in `root` that did not exist, named after `what` and the time.
pub(crate) fn new_folder(root: &Path, what: &str) -> Result<PathBuf> {
    let root = std::path::absolute(root)?;
    fs::create_dir_all(&root).with_context(|| format!("Could not create {}", root.display()))?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.map_or(0, |d| d.as_millis());
    let mut n = 0;
    loop {
        let name = match n {
            0 => format!("{what}-{now}"),
            n => format!("{what}-{now}-{n}"),
        };
        let folder = root.join(name);
        match fs::create_dir(&folder) {
            Ok(()) => return Ok(folder),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 100 => n += 1,
            Err(e) => {
                return Err(e).with_context(|| format!("Could not create {}", folder.display()));
            }
        }
    }
}

fn write(root: &Path, out: &Value, plan: &Plan, rules: &Rules, trace: &Trace) -> Result<Value> {
    let folder = new_folder(root, "shadow")?;
    let write_json = |name: &str, v: &Value| {
        let text = serde_json::to_string_pretty(v)? + "\n";
        fs::write(folder.join(name), text).with_context(|| format!("Could not write {name}"))
    };
    // First what explains it, so that a picture that fails costs nothing else.
    write_json("report.json", out)?;
    let sent = trace.steps.iter().filter(|s| !s.sent_to.is_empty());
    let actions: Vec<Value> = sent
        .filter_map(|s| {
            let action = plan.actions.iter().find(|a| a.step == s.step)?;
            Some(json!({ "step": s.step, "sent_to": s.sent_to, "request": action.rec.req }))
        })
        .collect();
    write_json("actions.json", &json!(actions))?;
    let mut files = json!({ "report": "report.json", "actions": "actions.json" });

    for (frame, name) in trace.frames.iter().zip(SIDES) {
        files[name] = match frame {
            Some(f) => {
                let file = format!("{name}.png");
                write_png(&folder.join(&file), &f.image)?;
                json!({ "file": file, "after_step": f.step })
            }
            None => Value::Null,
        };
    }
    if let [Some(a), Some(b)] = &trace.frames {
        let (a, b) = (&a.image, &b.image);
        let diff = ((a.width, a.height) == (b.width, b.height)).then(|| {
            let opts = DiffOptions {
                threshold: rules.threshold,
                masks: rules.ignore.clone(),
            };
            highlight(a, b, &opts)
        });
        if let Some(diff) = &diff {
            write_png(&folder.join("diff.png"), diff)?;
            files["diff"] = "diff.png".into();
        }
        let all = compose_side_by_side(a, b, diff.as_ref());
        write_png(&folder.join("side-by-side.png"), &all)?;
        files["side_by_side"] = "side-by-side.png".into();
    }
    Ok(json!({ "folder": folder.display().to_string(), "files": files }))
}
