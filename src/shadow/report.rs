//! The result of a comparison. Says what was compared, what was left out and
//! what could not be known.

use std::path::Path;

use serde_json::{Value, json};

use super::pair::{Trace, Verdict};
use super::{Plan, Rules};
use crate::runs::RunInfo;

pub fn report(
    file: &Path,
    copies: &[RunInfo; 2],
    plan: &Plan,
    rules: &Rules,
    trace: &Trace,
) -> Value {
    let copy = |r: &RunInfo| json!({ "run_id": r.run_id, "label": r.label });
    let count =
        |f: &dyn Fn(&super::pair::StepReport) -> bool| trace.steps.iter().filter(|s| f(s)).count();
    let mut out = json!({
        "outcome": "equal",
        "experimental": true,
        "recording": file.display().to_string(),
        "copies": { "a": copy(&copies[0]), "b": copy(&copies[1]) },
        "steps_in_recording": plan.recorded.len(),
        "steps_to_do": plan.actions.len(),
        "equal_checkpoints": count(&|s| s.checkpoint == "equal"),
        "elapsed_ms": trace.elapsed.as_millis() as u64,
    });
    match &trace.verdict {
        Verdict::Equal => {}
        Verdict::Different(d) => {
            out["outcome"] = "different".into();
            out["difference"] = json!(d);
            if let Some(action) = plan.actions.iter().find(|a| a.step == d.step) {
                out["difference"]["action"] = json!(action.rec.req);
            }
        }
        Verdict::NotComparable {
            reason,
            step,
            message,
        } => {
            out["outcome"] = "not_comparable".into();
            out["not_comparable"] = json!({ "reason": reason, "step": step, "message": message });
        }
    }

    let image = json!({
        "window": "the one the last step was for, else the largest",
        "area": if rules.client_area { "client" } else { "window" },
        "pictures": trace.pictures,
        "threshold": rules.threshold,
        "max_ratio": rules.max_ratio,
    });
    out["compared"] = json!({
        "state": "whether each copy is open, responds and crashed, and its exit code",
        "windows": if rules.any_title {
            "the process and the number of the open windows"
        } else {
            "the process and the title, without digits, of the open windows"
        },
        "image": if rules.image { image } else { Value::Null },
        "errors": rules.log_errors.then_some("new error lines of the output and the logs, without digits"),
        "timeout_ms": rules.timeout().as_millis() as u64,
        "settle_ms": rules.settle.as_millis() as u64,
    });

    let mut left_out = Vec::new();
    if rules.image {
        left_out.extend(rules.ignore.iter().map(|r| {
            format!(
                "the region {},{},{},{} of the window",
                r.x, r.y, r.width, r.height
            )
        }));
        left_out.push("what the other windows of each copy show".into());
    } else {
        left_out.push("what the windows show (no_image)".into());
    }
    if !rules.log_errors {
        left_out.push("error lines in the output and the logs (see log_errors)".into());
    }
    left_out.push("sound, files and performance".into());
    out["not_compared"] = json!(left_out);

    let mut limits = vec![
        "Each step goes to a and right after to b, not at the same instant.".to_string(),
        format!(
            "A difference that shows only after both were the same for {} ms counts for a later step (see settle_ms).",
            rules.settle.as_millis()
        ),
    ];
    let without: Vec<usize> = trace
        .steps
        .iter()
        .filter(|s| s.checkpoint.starts_with("skipped"))
        .map(|s| s.step)
        .collect();
    if !without.is_empty() {
        limits.push(format!(
            "Nothing was compared right after steps {without:?}. A difference there shows at the next comparison."
        ));
    }
    if trace.flat > 0 {
        limits.push(format!(
            "{} of {} pictures were one flat color in both copies, which is also what a failed capture looks like.",
            trace.flat, trace.pictures
        ));
    }
    if trace.closed {
        limits.push("Both copies closed, so what they last showed was not compared.".into());
    }
    limits.extend(trace.warnings.iter().cloned());
    out["limits"] = json!(limits);

    if !plan.skipped.is_empty() {
        out["skipped"] = json!(plan.skipped);
    }
    if trace.released.iter().any(|r| !r.is_empty()) {
        out["released"] = json!({ "a": trace.released[0], "b": trace.released[1] });
    }
    if !trace.not_released.is_empty() {
        // The agent lets go of it when vink ends.
        out["not_released"] = json!(trace.not_released);
    }
    out["steps"] = json!(trace.steps);
    out
}

/// 0 equal, 1 different, 2 not comparable.
pub fn exit_code(out: &Value) -> i32 {
    match out["outcome"].as_str() {
        Some("equal") => 0,
        Some("different") => 1,
        _ => 2,
    }
}

/// A few lines for a terminal.
pub fn render_text(out: &Value) -> String {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let after = |v: &Value| match v["step"].as_u64() {
        None | Some(0) => "before the first step".to_string(),
        Some(step) => format!("after step {step}"),
    };
    let d = &out["difference"];
    let n = &out["not_comparable"];
    let mut lines = vec![match out["outcome"].as_str() {
        Some("equal") => format!(
            "Equal: {} steps, the same in both copies at {} comparisons",
            out["steps_to_do"], out["equal_checkpoints"]
        ),
        Some("different") => format!(
            "Different {}, {}: {}\n  a: {}\n  b: {}",
            after(d),
            text(&d["kind"]),
            text(&d["what"]),
            text(&d["a"]),
            text(&d["b"])
        ),
        _ => format!("Not comparable, {}: {}", after(n), text(&n["message"])),
    }];
    if let Some(ratio) = d["image"]["changed_ratio"].as_f64() {
        let allowed = &out["compared"]["image"]["max_ratio"];
        lines.push(format!(
            "  {:.2}% of the picture differs (allowed: {:.2}%)",
            ratio * 100.0,
            allowed.as_f64().unwrap_or_default() * 100.0
        ));
    }
    for (title, list) in [
        ("Skipped steps", &out["skipped"]),
        ("Not compared", &out["not_compared"]),
        ("Limits", &out["limits"]),
        ("Could not let go of", &out["not_released"]),
    ] {
        let items = list.as_array().map_or(&[][..], Vec::as_slice);
        if !items.is_empty() {
            lines.push(format!("{title}:"));
        }
        lines.extend(items.iter().map(|i| match i.as_str() {
            Some(s) => format!("  - {s}"),
            None => format!(
                "  - {} ({}): {}",
                i["step"],
                text(&i["op"]),
                text(&i["why"])
            ),
        }));
    }
    let evidence = &out["evidence"];
    if let Some(folder) = evidence["folder"].as_str() {
        lines.push(format!("Evidence: {folder}"));
    }
    if let Some(error) = evidence["error"].as_str() {
        lines.push(format!("The evidence could not be kept: {error}"));
    }
    lines.push("vink shadow is experimental: its options and result may change.".into());
    lines.join("\n")
}
