//! What `vink test` reports: JSON, and JUnit XML for CI.

use std::path::PathBuf;

use serde::Serialize;

use crate::limits::{Judged, Measurement, Verdict};

pub struct TestOptions {
    pub port: u16,
    pub update_baselines: bool,
    pub artifacts: PathBuf,
}

#[derive(Debug, Serialize)]
pub struct StepReport {
    pub index: usize,
    pub name: String,
    pub ok: bool,
    pub duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct ScenarioReport {
    pub name: String,
    pub file: String,
    pub passed: bool,
    pub duration_ms: u64,
    pub steps: Vec<StepReport>,
    /// Steps not run because an earlier one failed.
    pub skipped: usize,
    /// The verdict of its `[limits]`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits: Option<Judged>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub measurements: Vec<Measurement>,
}

impl ScenarioReport {
    /// Its steps passed, and nobody knows whether the app is within its
    /// limits.
    pub fn inconclusive(&self) -> bool {
        let verdict = self.limits.as_ref().map(|l| l.verdict);
        verdict == Some(Verdict::Inconclusive)
    }

    /// For the line that tells how it went.
    pub fn outcome(&self) -> &'static str {
        match self.passed {
            true => "PASS",
            false if self.inconclusive() => "INCONCLUSIVE",
            false => "FAIL",
        }
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// JUnit XML: one testsuite per scenario, one testcase per step and one per
/// limit.
pub fn junit(reports: &[ScenarioReport]) -> String {
    let checks = |r: &ScenarioReport| r.limits.as_ref().map_or(0, |l| l.checks.len());
    let of = |r: &ScenarioReport, verdict: Verdict| {
        let checks = r.limits.iter().flat_map(|l| &l.checks);
        checks.filter(|c| c.verdict == verdict).count()
    };
    let total: usize = reports
        .iter()
        .map(|r| r.steps.len() + r.skipped + checks(r))
        .sum();
    let failures = reports.iter().filter(|r| !r.passed).count();
    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites name=\"vink\" tests=\"{total}\" failures=\"{failures}\">\n"
    );
    for r in reports {
        out.push_str(&format!(
            "  <testsuite name=\"{}\" tests=\"{}\" failures=\"{}\" errors=\"{}\" skipped=\"{}\" time=\"{:.3}\" file=\"{}\">\n",
            xml_escape(&r.name),
            r.steps.len() + r.skipped + checks(r),
            r.steps.iter().filter(|s| !s.ok).count() + of(r, Verdict::Over),
            of(r, Verdict::Inconclusive),
            r.skipped,
            r.duration_ms as f64 / 1000.0,
            xml_escape(&r.file)
        ));
        for s in &r.steps {
            out.push_str(&format!(
                "    <testcase classname=\"{}\" name=\"{:02} {}\" time=\"{:.3}\"",
                xml_escape(&r.name),
                s.index,
                xml_escape(&s.name),
                s.duration_ms as f64 / 1000.0
            ));
            if s.ok {
                out.push_str(" />\n");
            } else {
                let msg = s.message.clone().unwrap_or_default();
                out.push_str(&format!(
                    ">\n      <failure message=\"{}\">{}</failure>\n",
                    xml_escape(msg.lines().next().unwrap_or_default()),
                    xml_escape(&msg)
                ));
                if !s.artifacts.is_empty() {
                    out.push_str(&format!(
                        "      <system-out>{}</system-out>\n",
                        xml_escape(&s.artifacts.join("\n"))
                    ));
                }
                out.push_str("    </testcase>\n");
            }
        }
        for c in r.limits.iter().flat_map(|l| &l.checks) {
            out.push_str(&format!(
                "    <testcase classname=\"{}\" name=\"limit {} {}\"",
                xml_escape(&r.name),
                c.limit,
                c.value
            ));
            let kind = match c.verdict {
                Verdict::Within => {
                    out.push_str(" />\n");
                    continue;
                }
                Verdict::Over => "failure",
                Verdict::Inconclusive => "error",
            };
            let why = xml_escape(&c.why);
            out.push_str(&format!(
                ">\n      <{kind} message=\"{why}\">{why}</{kind}>\n    </testcase>\n"
            ));
        }
        out.push_str("  </testsuite>\n");
    }
    out.push_str("</testsuites>\n");
    out
}
