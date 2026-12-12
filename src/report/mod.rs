//! `vink report` (E6.6): one page that says what failed in a case, at which
//! step, and whether a fixed build still fails.
//!
//! The page is for somebody without vink and maybe without a network, so it
//! has everything in itself. It is made from a [`Report`] and from nothing
//! else, and `--json` writes that same value: both always say the same.
//!
//! - `build`: the report, from a case and the results that `--with` gives.
//! - `results`: those results, as other vink commands wrote them.
//! - `evidence`: the pictures and texts that go in, checked and cut.
//! - `html`: the page. The only place where text becomes markup.
//!
//! Everything in a case or a result is somebody else's text. What is not
//! known is said (`missing`), and no number is worked out to fill a gap.

mod build;
mod evidence;
mod html;
mod results;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use self::evidence::{Picture, Text};
use self::results::{Bench, Metric, Repeated, Shadow};
use crate::case::{self, Verdict};
use crate::crash::CrashReport;
use crate::history::Environment;
use crate::swap;

/// Of the JSON. A change that a reader could trip over needs a new one.
pub const FORMAT: u32 = 1;

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// The file of a case, or the id of one that is kept here.
    pub case: String,
    /// Results to put next to the original run, in this order.
    pub with: Vec<PathBuf>,
    pub out: PathBuf,
    pub json: Option<PathBuf>,
    pub no_pictures: bool,
    pub force: bool,
    /// Most the case may unpack to.
    pub max_mb: u64,
}

/// What a run says about the failure of the case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// It has the failure, or another one.
    Fails,
    /// It did not fail, and it did not go as recorded either.
    Other,
    /// It does not tell.
    Unknown,
    /// It got to the end without failing.
    Clean,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub format: u32,
    pub made_with: String,
    pub headline: String,
    pub case: About,
    /// The original first, and then each result of `vink case run`.
    pub runs: Vec<Run>,
    /// Where the results part, when there are two or more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub results_part: Option<String>,
    pub steps: Vec<Step>,
    /// Results of `vink repeat`.
    pub repeated: Vec<Repeated>,
    /// Results of `vink shadow`.
    pub comparisons: Vec<Shadow>,
    /// Results of `vink bench`, and their numbers side by side.
    pub measured: Vec<Bench>,
    pub performance: Vec<Metric>,
    pub pictures: Vec<Picture>,
    pub texts: Vec<Text>,
    pub missing: Vec<String>,
    pub limits: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct About {
    pub id: String,
    pub app: String,
    pub started: String,
    pub began_with: String,
    pub generation: Option<String>,
    pub environment: Environment,
    pub vink_version: String,
    /// What another computer must have to run it.
    pub needs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub name: String,
    pub state: State,
    /// What that means, in a sentence.
    pub says: String,
    /// The verdict of `vink case run`, and its reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    pub ended: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crash: Option<Crash>,
    pub ran_ms: Option<u64>,
    pub generation: Option<String>,
    /// The first step that did not go as recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_at: Option<Stop>,
    /// The original: the last step sent before vink saw the crash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crashed_after: Option<usize>,
    /// How its computer was not the one of the case.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub differences: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// A crash, without the paths of the computer it was on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Crash {
    pub summary: String,
    pub exception_code: String,
    pub exception_name: Option<String>,
    pub faulting_module: Option<String>,
    pub faulting_offset: Option<String>,
    pub access_violation: Option<String>,
}

impl From<&CrashReport> for Crash {
    fn from(c: &CrashReport) -> Self {
        Self {
            summary: c.summary.clone(),
            exception_code: c.exception_code.clone(),
            exception_name: c.exception_name.clone(),
            faulting_module: c.faulting_module.clone(),
            faulting_offset: c.faulting_offset.clone(),
            access_violation: c.access_violation.clone(),
        }
    }
}

/// The `deviation` of a replay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stop {
    pub step: usize,
    pub kind: String,
    pub expected: String,
    pub found: String,
    #[serde(default)]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    #[serde(flatten)]
    pub step: case::Step,
    /// When it was recorded, since the recording began.
    pub recorded_ms: u64,
    /// How it went in each result of `vink case run`, in their order.
    pub went: Vec<Went>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Went {
    /// Absent: the steps ended before it.
    pub ok: Option<bool>,
    pub took_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// What `vink report` did.
#[derive(Debug, Serialize)]
pub struct Written {
    pub file: String,
    pub bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub json: Option<String>,
    pub headline: String,
    pub missing: Vec<String>,
    /// Places where the name of this user or computer is still written.
    pub names_you: Vec<String>,
    pub before_you_share_it: &'static str,
}

const READ_IT: &str = "Nothing was sent anywhere. The report has typed text, commands, window titles, logs and pictures as they were, and vink cannot read the pictures: open it and look before you share it";

/// `vink report`: writes the page, and its data if it was asked for.
pub fn write(opts: &Options) -> Result<Written> {
    ensure!(
        !opts.json.as_ref().is_some_and(|json| same(json, &opts.out)),
        "--out and --json are the same file"
    );
    for file in [Some(&opts.out), opts.json.as_ref()].into_iter().flatten() {
        // Not even with --force: they would be gone.
        let mut from = opts.with.iter().map(PathBuf::as_path);
        ensure!(
            !same(Path::new(&opts.case), file) && !from.any(|f| same(f, file)),
            "{} is what the report is made from",
            file.display()
        );
        ensure!(
            opts.force || std::fs::symlink_metadata(file).is_err(),
            "{} exists: pass --force to replace it",
            file.display()
        );
    }
    let report = build::build(&mut case::open(&opts.case, opts.max_mb)?, opts)?;
    let page = html::page(&report);
    // The data first: once there is a page, there is all of it.
    if let Some(file) = &opts.json {
        save(file, &(serde_json::to_string_pretty(&report)? + "\n"))?;
    }
    save(&opts.out, &page)?;
    Ok(Written {
        file: opts.out.display().to_string(),
        bytes: page.len() as u64,
        json: opts.json.as_ref().map(|p| p.display().to_string()),
        names_you: report.names(&case::this_user())?,
        headline: report.headline,
        missing: report.missing,
        before_you_share_it: READ_IT,
    })
}

/// Whether both are the same file, or would be.
fn same(a: &Path, b: &Path) -> bool {
    let key = |p: &Path| {
        let full = std::fs::canonicalize(p).or_else(|_| std::path::absolute(p));
        full.map(|p| p.to_string_lossy().to_lowercase()).ok()
    };
    key(a).is_some_and(|a| Some(a) == key(b))
}

fn save(file: &Path, text: &str) -> Result<()> {
    if let Some(folder) = file.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(folder)
            .with_context(|| format!("Could not create {}", folder.display()))?;
    }
    swap::write_whole(file, text)
}

impl Written {
    pub fn text(&self) -> String {
        let mut out = format!("{}\n", case::plain(&self.headline));
        for (title, lines) in [
            ("Missing:", &self.missing),
            (
                "Your name or your computer's is still in it:",
                &self.names_you,
            ),
        ] {
            if !lines.is_empty() {
                out.push_str(&format!("\n{title}\n"));
                for line in lines {
                    out.push_str(&format!("  {}\n", case::plain(line)));
                }
            }
        }
        out.push_str(&format!("\nWritten to {}\n", self.file));
        if let Some(json) = &self.json {
            out.push_str(&format!("Its data is in {json}\n"));
        }
        out.push_str(&format!("{}.\n", self.before_you_share_it));
        out
    }
}

impl Report {
    /// The results of `vink case run`.
    pub fn results(&self) -> &[Run] {
        self.runs.get(1..).unwrap_or_default()
    }

    /// Where `names` are still written.
    pub fn names(&self, names: &[String]) -> Result<Vec<String>> {
        let mut out = Vec::new();
        look(&serde_json::to_value(self)?, "", names, &mut out);
        Ok(out)
    }
}

/// Adds each text of `value`, which is at `at`, that has one of `names`.
fn look(value: &Value, at: &str, names: &[String], out: &mut Vec<String>) {
    match value {
        Value::String(text) => {
            let text = text.to_lowercase();
            let found = names.iter().find(|n| text.contains(&n.to_lowercase()));
            out.extend(found.map(|name| format!("{name:?} in {at}")));
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                look(item, &format!("{at} {}", i + 1), names, out);
            }
        }
        Value::Object(fields) => {
            // The letters of a picture are not a name.
            for (name, field) in fields.iter().filter(|(name, _)| *name != "data") {
                let before = if at.is_empty() { "" } else { ", " };
                look(field, &format!("{at}{before}{name}"), names, out);
            }
        }
        _ => {}
    }
}
