//! Results of other vink commands that were saved to a file. They may be
//! somebody else's, so nothing in them chooses what else is read.

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Crash, State, evidence};
use crate::bench::metric_delta;
use crate::case::{self, Class, Places, RepeatReport, RunReport};
use crate::limits::Judged;
use crate::protocol::AgentRequest;

/// More than this is not a result.
const MAX_BYTES: u64 = 64 * 1024 * 1024;

pub enum Found {
    Case(Box<RunReport>),
    Shadow(Box<Shadow>),
    Bench(Box<Bench>, Value),
    Repeat(Box<RepeatReport>),
}

/// What a report says of a `vink repeat`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Repeated {
    pub name: String,
    pub state: State,
    /// What that means, in a sentence.
    pub says: String,
    pub result: RepeatReport,
}

impl Repeated {
    pub fn of(name: String, result: RepeatReport) -> Self {
        let count = |class| result.classes.get(&class).copied().unwrap_or(0);
        let (counted, failed) = (result.counted, count(Class::AppFailed));
        let other = count(Class::TimedOut) + count(Class::Deviated);
        let (state, says) = if counted == 0 {
            let says = "No attempt could be done, so this says nothing about the app";
            (State::Unknown, says.into())
        } else if failed > 0 {
            let says = format!("The app failed in {failed} of {counted} attempts");
            (State::Fails, says)
        } else if other > 0 {
            let says = format!(
                "The app never failed, but {other} of {counted} attempts did not go as recorded"
            );
            (State::Other, says)
        } else {
            let says = format!("All {counted} attempts went well");
            (State::Clean, says)
        };
        Self {
            name,
            state,
            says,
            result,
        }
    }

    /// Its name, and how many attempts that is about.
    pub fn title(&self) -> String {
        let failed = self.result.classes.get(&Class::AppFailed).copied();
        let of = self.result.counted;
        match self.state {
            State::Fails => format!("{} ({} of {of} attempts)", self.name, failed.unwrap_or(0)),
            _ => format!("{} ({of} attempts)", self.name),
        }
    }
}

/// What a report says of a `vink shadow`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Shadow {
    /// How the report calls it.
    #[serde(default)]
    pub name: String,
    pub outcome: String,
    pub copies: Copies,
    pub equal_checkpoints: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub difference: Option<Difference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_comparable: Option<NotComparable>,
    #[serde(default)]
    pub steps: Vec<Checkpoint>,
    #[serde(default)]
    pub not_compared: Vec<String>,
    #[serde(default)]
    pub limits: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Copies {
    pub a: Copy,
    pub b: Copy,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Copy {
    pub run_id: String,
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Difference {
    pub kind: String,
    /// The step after which it showed; 0 is before the first one.
    pub step: usize,
    /// What that step was.
    #[serde(default)]
    pub does: Option<String>,
    pub last_equal_step: Option<usize>,
    pub what: String,
    pub a: String,
    pub b: String,
    /// Share of the picture that is not the same.
    #[serde(default)]
    pub changed_ratio: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotComparable {
    pub reason: String,
    pub step: usize,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub step: usize,
    pub op: String,
    pub checkpoint: String,
    pub changed_ratio: Option<f64>,
    pub note: Option<String>,
}

/// "after step 3"
pub fn after(step: usize) -> String {
    match step {
        0 => "before the first step".into(),
        n => format!("after step {n}"),
    }
}

impl Shadow {
    /// What it found, in a few words.
    pub fn says(&self) -> String {
        match (&self.difference, &self.not_comparable) {
            (Some(d), _) => format!("the two copies differ {}", after(d.step)),
            (_, Some(_)) => "the two copies could not be compared".into(),
            _ => "the two copies are the same at every comparison".into(),
        }
    }
}

/// What a report says of a `vink bench`, besides its numbers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bench {
    #[serde(default)]
    pub name: String,
    pub profile: Option<String>,
    /// Absent when it measured several runs.
    pub run_id: Option<String>,
    /// How many times it was asked to measure, and how many of them count.
    /// The numbers are the middle ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub times: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counted: Option<u32>,
    /// What it says of the `[limits]` of the profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<Judged>,
    pub duration_s: Option<f64>,
    pub warmup_s: Option<f64>,
    #[serde(default)]
    pub ended_early: bool,
    pub timing_source: Option<String>,
    /// Why the frame times do not come from the app itself.
    pub etw_note: Option<String>,
    #[serde(default)]
    pub hung: bool,
    pub crash: Option<Crash>,
}

/// One number of each `vink bench`. `None` was not measured.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Metric {
    pub what: String,
    pub unit: String,
    pub values: Vec<Option<f64>>,
    /// From the first to the second, when there are two.
    pub change_pct: Option<f64>,
}

/// Reads a result, without the folders of this computer.
pub fn read(path: &Path, places: &Places) -> Result<Found> {
    let read = || -> Result<Found> {
        let size = std::fs::metadata(path)?.len();
        ensure!(size <= MAX_BYTES, "It is too long to be a result");
        let text = evidence::decode(&std::fs::read(path)?);
        let mut value: Value = serde_json::from_str(&text).context("It is not JSON")?;
        places.hide_to_read(&mut value);
        parse(value)
    };
    read().with_context(|| format!("{} cannot be used as a result", path.display()))
}

fn parse(value: Value) -> Result<Found> {
    let has = |name: &str| value.get(name).is_some();
    if has("verdict") && has("replay") {
        return Ok(Found::Case(serde_json::from_value(value)?));
    }
    if has("attempts") && has("as_expected") {
        return Ok(Found::Repeat(serde_json::from_value(value)?));
    }
    if has("fps_avg") && has("timing_source") {
        let bench = serde_json::from_value(value.clone())?;
        return Ok(Found::Bench(Box::new(bench), value));
    }
    if !(has("outcome") && has("copies")) {
        bail!(
            "It is not what `vink case run --output json` or `vink bench --out` write, nor the summary.json that `vink repeat` keeps or the report.json of `vink shadow`"
        );
    }
    let action = value["difference"]["action"].clone();
    let ratio = value["difference"]["image"]["changed_ratio"].as_f64();
    let mut shadow: Shadow = serde_json::from_value(value)?;
    let (d, n) = (&shadow.difference, &shadow.not_comparable);
    let whole = match shadow.outcome.as_str() {
        "equal" => d.is_none() && n.is_none(),
        "different" => d.is_some() && n.is_none(),
        "not_comparable" => d.is_none() && n.is_some(),
        _ => false,
    };
    ensure!(whole, "It does not say what the comparison found");
    if let Some(d) = &mut shadow.difference {
        let req: Option<AgentRequest> = serde_json::from_value(action).ok();
        d.does = req.map(|req| case::request_text(&req));
        d.changed_ratio = ratio;
    }
    Ok(Found::Shadow(Box::new(shadow)))
}

/// The numbers of each `vink bench`, one row each.
pub fn side_by_side(benches: &[Value]) -> Vec<Metric> {
    if benches.is_empty() {
        return Vec::new();
    }
    let row = |(what, unit, at): (&str, &str, &str)| {
        let number = |b: &Value| b.pointer(at).and_then(Value::as_f64);
        let values: Vec<Option<f64>> = benches.iter().map(number).collect();
        let change_pct = match values[..] {
            [first, second] => metric_delta(second, first).1,
            _ => None,
        };
        Metric {
            what: what.into(),
            unit: unit.into(),
            values,
            change_pct,
        }
    };
    [
        ("Start, until its first picture", "ms", "/start_ms"),
        ("Frames measured", "", "/frames"),
        ("FPS, average", "", "/fps_avg"),
        ("FPS, slowest 1%", "", "/fps_1pct_low"),
        ("Frame time, median", "ms", "/frametime_ms/p50"),
        ("Frame time, p95", "ms", "/frametime_ms/p95"),
        ("Frame time, p99", "ms", "/frametime_ms/p99"),
        ("Frame time, longest", "ms", "/frametime_ms/max"),
        ("Stalls", "", "/stalls/count"),
        ("VRAM, average", "MB", "/vram_mb/dedicated_avg"),
        ("VRAM, highest", "MB", "/vram_mb/dedicated_peak"),
        ("GPU use, average", "%", "/gpu_util_pct/avg"),
        ("Memory, highest", "MB", "/memory_mb/peak"),
    ]
    .map(row)
    .into()
}
