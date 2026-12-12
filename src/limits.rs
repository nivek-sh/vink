//! Performance limits (7.9): the `[limits]` of a profile or of a scenario, the
//! measurements that are checked against them, and the verdict.
//!
//! There are no statistics: a limit is kept or broken when more than half of
//! the measurements that were asked for say so. One slow run decides nothing,
//! and what could not be measured counts for neither side. So a verdict never
//! depends on what is missing.

use std::collections::BTreeSet;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::case::Outcome;
use crate::history::RunResult;

const DEFAULT_TIMES: u32 = 5;
pub const MOST_TIMES: u32 = 100;
const DEFAULT_SECONDS: u64 = 10;
const DEFAULT_WARMUP: u64 = 2;
/// Measurements that cannot be done before it gives up.
const GIVE_UP: usize = 3;
/// With fewer frames, the slowest 1% is a single one.
const ENOUGH_FRAMES: f64 = 100.0;

/// Where the frame times come from, as `perf.rs` calls it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimingSource {
    EtwDxgi,
    WgcFrameTiming,
}

impl TimingSource {
    fn name(self) -> &'static str {
        match self {
            Self::EtwDxgi => "etw_dxgi",
            Self::WgcFrameTiming => "wgc_frame_timing",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    /// How many times to start the app and measure it (default 5).
    pub times: Option<u32>,
    /// How long each measurement takes (default 10).
    pub seconds: Option<u64>,
    /// How long to wait before it (default 2).
    pub warmup: Option<u64>,
    /// Frame times from another source say nothing about these limits.
    pub timing_source: Option<TimingSource>,
    /// From the launch until its window shows a picture.
    pub max_start_ms: Option<u64>,
    pub min_fps: Option<f64>,
    pub min_fps_1pct_low: Option<f64>,
    pub max_frametime_p99_ms: Option<f64>,
    /// The highest dedicated VRAM.
    pub max_vram_mb: Option<f64>,
    /// In how many measurements it may crash, hang or end with an error code
    /// (default 0).
    pub max_crashes: Option<u32>,
}

/// How often and how long to measure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    pub times: u32,
    pub seconds: u64,
    pub warmup: u64,
}

/// A number that can have a limit.
struct Metric {
    name: &'static str,
    limit: fn(&Limits) -> Option<f64>,
    /// Where a measurement has it.
    at: &'static str,
    /// The limit is the least it may be, not the most.
    least: bool,
    /// It is made from frame times.
    frames: bool,
    /// It is about the slowest frames.
    slowest: bool,
}

const METRICS: [Metric; 5] = [
    Metric {
        name: "max_start_ms",
        limit: |l| l.max_start_ms.map(|ms| ms as f64),
        at: "/start_ms",
        least: false,
        frames: false,
        slowest: false,
    },
    Metric {
        name: "min_fps",
        limit: |l| l.min_fps,
        at: "/fps_avg",
        least: true,
        frames: true,
        slowest: false,
    },
    Metric {
        name: "min_fps_1pct_low",
        limit: |l| l.min_fps_1pct_low,
        at: "/fps_1pct_low",
        least: true,
        frames: true,
        slowest: true,
    },
    Metric {
        name: "max_frametime_p99_ms",
        limit: |l| l.max_frametime_p99_ms,
        at: "/frametime_ms/p99",
        least: false,
        frames: true,
        slowest: true,
    },
    Metric {
        name: "max_vram_mb",
        limit: |l| l.max_vram_mb,
        at: "/vram_mb/dedicated_peak",
        least: false,
        frames: false,
        slowest: false,
    },
];

/// How a measurement went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Went {
    Measured,
    /// It crashed, hung, or ended with an error code.
    AppFailed,
    /// The app ended by itself before the measurement did.
    EndedEarly,
    /// It could not be done here. That is not the app's fault.
    NotDone,
}

#[derive(Debug, Clone, Serialize)]
pub struct Measurement {
    /// Counts from 1.
    pub measurement: u32,
    pub went: Went,
    /// Why its numbers do not count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// What `vink bench` says of one run.
    #[serde(flatten)]
    pub numbers: Map<String, Value>,
}

impl Measurement {
    /// What was measured of a run that ended as `outcome`, or that goes on.
    /// An error: what happened to it was not the app's doing.
    pub fn of(outcome: &Outcome, running: bool, numbers: Map<String, Value>) -> Result<Self> {
        let failed = outcome.failure().is_some();
        let known = matches!(outcome.result, Some(RunResult::Exited));
        ensure!(
            failed || running || known,
            "The app {} during the measurement, and not by itself",
            outcome.text()
        );
        let went = match (failed, running) {
            (true, _) => Went::AppFailed,
            (false, true) => Went::Measured,
            (false, false) => Went::EndedEarly,
        };
        Ok(Self {
            measurement: 0,
            went,
            why: (went != Went::Measured).then(|| match outcome.failure() {
                // `text` says only that it ended.
                Some(code) if known => format!("the app ended with {code}"),
                _ => format!("the app {}", outcome.text()),
            }),
            numbers,
        })
    }

    fn at(&self, pointer: &str) -> Option<&Value> {
        let (first, rest) = match pointer[1..].split_once('/') {
            Some((first, rest)) => (first, Some(rest)),
            None => (&pointer[1..], None),
        };
        let value = self.numbers.get(first)?;
        match rest {
            Some(rest) => value.pointer(&format!("/{rest}")),
            None => Some(value),
        }
    }

    fn number(&self, pointer: &str) -> Option<f64> {
        self.at(pointer)?.as_f64()
    }

    fn source(&self) -> Option<&str> {
        self.at("/timing_source")?.as_str().filter(|s| *s != "none")
    }

    /// In a line, for who waits.
    pub fn progress(&self) -> String {
        let mut out = match (self.went, &self.why) {
            (Went::Measured, _) => "measured".into(),
            (_, Some(why)) => why.clone(),
            (_, None) => String::new(),
        };
        if self.went == Went::Measured {
            for (at, unit) in [("/fps_avg", "FPS"), ("/start_ms", "ms to start")] {
                if let Some(n) = self.number(at) {
                    out.push_str(&format!(", {n} {unit}"));
                }
            }
        }
        out
    }
}

/// Somebody took the app. Starting it again would take it from them.
#[derive(Debug)]
pub struct PersonHasIt;

impl std::fmt::Display for PersonHasIt {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("A person had control of the app during the measurement")
    }
}

impl std::error::Error for PersonHasIt {}

/// Measurements of the same app, one after the other.
#[derive(Debug, Clone)]
pub struct Series {
    pub asked: u32,
    pub measurements: Vec<Measurement>,
    /// A person has the app now.
    taken: bool,
}

impl Series {
    pub fn new(asked: u32) -> Self {
        Self {
            asked,
            measurements: Vec::new(),
            taken: false,
        }
    }

    fn count(&self, went: Went) -> usize {
        self.measurements.iter().filter(|m| m.went == went).count()
    }

    /// Which one comes next, if one does. What could not be done is tried
    /// again, a few times.
    pub fn next(&self) -> Option<u32> {
        let not_done = self.count(Went::NotDone);
        let done = self.measurements.len() - not_done;
        (done < self.asked as usize && not_done < GIVE_UP && !self.taken)
            .then(|| self.measurements.len() as u32 + 1)
    }

    /// An error: it could not be done here.
    pub fn add(&mut self, result: Result<Measurement>) -> &Measurement {
        self.taken |= result.as_ref().is_err_and(|e| e.is::<PersonHasIt>());
        let mut new = result.unwrap_or_else(|e| Measurement {
            measurement: 0,
            went: Went::NotDone,
            why: Some(format!("{e:#}")),
            numbers: Map::new(),
        });
        new.measurement = self.measurements.len() as u32 + 1;
        self.measurements.push(new);
        &self.measurements[self.measurements.len() - 1]
    }

    /// Those whose numbers count.
    pub fn counted(&self) -> impl Iterator<Item = &Measurement> {
        self.measurements
            .iter()
            .filter(|m| m.went == Went::Measured)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Within,
    Over,
    Inconclusive,
}

impl Verdict {
    pub fn text(self) -> &'static str {
        match self {
            Self::Within => "within",
            Self::Over => "over",
            Self::Inconclusive => "inconclusive",
        }
    }

    pub fn exit_code(self) -> i32 {
        match self {
            Self::Within => 0,
            Self::Over => 1,
            Self::Inconclusive => 2,
        }
    }
}

/// One limit, and what each measurement says of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Check {
    pub limit: String,
    pub value: f64,
    pub verdict: Verdict,
    pub why: String,
    /// The middle one of the values that tell something.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median: Option<f64>,
    /// In the order of the measurements. `null`: that one has none.
    pub measured: Vec<Option<f64>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Judged {
    pub verdict: Verdict,
    pub checks: Vec<Check>,
}

/// The middle value, or the mean of the two in the middle.
pub fn median(mut values: Vec<f64>) -> Option<f64> {
    values.sort_by(f64::total_cmp);
    let half = values.len() / 2;
    match values.len() {
        0 => None,
        n if n % 2 == 1 => Some(values[half]),
        _ => Some((values[half - 1] + values[half]) / 2.0),
    }
}

/// Adds a line that is not there yet.
fn note(to: &mut Vec<String>, line: String) {
    if !to.contains(&line) {
        to.push(line);
    }
}

impl Limits {
    pub fn check(&self) -> Result<()> {
        let times = self.times.unwrap_or(DEFAULT_TIMES);
        ensure!(
            (1..=MOST_TIMES).contains(&times),
            "[limits] times must be from 1 to {MOST_TIMES}"
        );
        ensure!(self.seconds != Some(0), "[limits] seconds must be over 0");
        for m in &METRICS {
            ensure!(
                (m.limit)(self).is_none_or(|v| v.is_finite() && v > 0.0),
                "[limits] {} must be over 0",
                m.name
            );
        }
        Ok(())
    }

    /// How to measure: what was asked for, or what `limits` say. Without
    /// limits, once is enough.
    pub fn plan(
        limits: Option<&Self>,
        times: Option<u32>,
        seconds: Option<u64>,
        warmup: Option<u64>,
    ) -> Plan {
        let own = |of: fn(&Self) -> Option<u64>| limits.and_then(of);
        let usual = limits.map_or(1, |l| l.times.unwrap_or(DEFAULT_TIMES));
        Plan {
            times: times.unwrap_or(usual).max(1),
            seconds: seconds
                .or(own(|l| l.seconds))
                .unwrap_or(DEFAULT_SECONDS)
                .max(1),
            warmup: warmup.or(own(|l| l.warmup)).unwrap_or(DEFAULT_WARMUP),
        }
    }

    pub fn judge(&self, series: &Series) -> Judged {
        let checks = METRICS
            .iter()
            .filter_map(|m| Some(self.judge_one(m, (m.limit)(self)?, series)))
            .chain([self.judge_crashes(series)]);
        let checks: Vec<Check> = checks.collect();
        let any = |v: Verdict| checks.iter().any(|c| c.verdict == v);
        let verdict = [Verdict::Over, Verdict::Inconclusive]
            .into_iter()
            .find(|v| any(*v));
        Judged {
            verdict: verdict.unwrap_or(Verdict::Within),
            checks,
        }
    }

    fn judge_one(&self, metric: &Metric, limit: f64, series: &Series) -> Check {
        let sources: BTreeSet<&str> = series.counted().filter_map(Measurement::source).collect();
        let (mut within, mut over) = (0, 0);
        let (mut measured, mut telling, mut silent) = (Vec::new(), Vec::new(), Vec::new());
        for m in &series.measurements {
            let value = m.number(metric.at).filter(|_| m.went == Went::Measured);
            let (value, says) = self.read(metric, limit, m, value, &sources);
            measured.push(value);
            match says {
                Ok(true) => within += 1,
                Ok(false) => over += 1,
                Err(why) => {
                    note(&mut silent, why);
                    continue;
                }
            }
            telling.extend(value);
        }
        let asked = series.asked as usize;
        let needed = asked / 2 + 1;
        let beyond = if metric.least { "under" } else { "over" };
        let (verdict, mut why) = if over >= needed {
            let why = format!("{over} of {asked} measurements are {beyond} it");
            (Verdict::Over, why)
        } else if within >= needed {
            let why = format!("{within} of {asked} measurements are within it");
            (Verdict::Within, why)
        } else {
            let why = format!(
                "It takes {needed} of {asked} measurements to tell: {within} are within it and {over} {beyond} it"
            );
            (Verdict::Inconclusive, why)
        };
        if !silent.is_empty() {
            why.push_str(&format!(". Some say nothing: {}", silent.join("; ")));
        }
        Check {
            limit: metric.name.into(),
            value: limit,
            verdict,
            why,
            median: median(telling),
            measured,
        }
    }

    /// What a measurement says: whether it is within the limit, or why it
    /// does not tell.
    fn read(
        &self,
        metric: &Metric,
        limit: f64,
        m: &Measurement,
        value: Option<f64>,
        sources: &BTreeSet<&str>,
    ) -> (Option<f64>, Result<bool, String>) {
        if m.went != Went::Measured {
            let why = m.why.clone().unwrap_or_default();
            return (None, Err(why));
        }
        if metric.at == "/start_ms" && value.is_none() {
            return match m.number("/no_picture_after_ms") {
                // It is not known when, but it is known that too late.
                Some(after) if after >= limit => (Some(after), Ok(false)),
                Some(after) => (
                    None,
                    Err(format!("it had shown no picture after {after} ms")),
                ),
                None => (None, Err("vink did not see when it started".into())),
            };
        }
        if metric.at.starts_with("/vram") && value == Some(0.0) {
            let why = "Windows reported no VRAM for its processes";
            return (None, Err(why.into()));
        }
        let Some(number) = value else {
            return (None, Err("it was not measured".into()));
        };
        if metric.frames
            && let Err(why) = self.trust(metric, limit, number, m, sources)
        {
            return (value, Err(why));
        }
        let within = if metric.least {
            number >= limit
        } else {
            number <= limit
        };
        (value, Ok(within))
    }

    /// Whether the frame times of `m` can be held against the limit.
    fn trust(
        &self,
        metric: &Metric,
        limit: f64,
        number: f64,
        m: &Measurement,
        sources: &BTreeSet<&str>,
    ) -> Result<(), String> {
        let source = m
            .source()
            .ok_or("nobody knows where its frame times come from")?;
        match self.timing_source.map(TimingSource::name) {
            Some(wanted) if wanted != source => {
                return Err(format!(
                    "the frame times come from {source}, and the limit is for {wanted}"
                ));
            }
            None if sources.len() > 1 => {
                let all: Vec<&str> = sources.iter().copied().collect();
                return Err(format!(
                    "the frame times come from {}, which cannot be compared",
                    all.join(" and ")
                ));
            }
            _ => {}
        }
        // The frames that did not come are in no frame time.
        match m
            .at("/present_vs_capture/diagnosis")
            .and_then(Value::as_str)
        {
            Some("window_minimized") => return Err("its window was minimized".into()),
            Some("no_visible_window") => return Err("it had no window at the end".into()),
            Some(d) if d.starts_with("app_stopped_presenting") => {
                return Err("it had stopped drawing at the end".into());
            }
            _ => {}
        }
        let frames = m.number("/frames").unwrap_or(0.0);
        if metric.slowest && frames < ENOUGH_FRAMES {
            return Err(format!(
                "{frames} frames are too few for the slowest 1% (it takes {ENOUGH_FRAMES}): measure for more seconds"
            ));
        }
        // This source sees what gets to the screen, so never more than that,
        // and it may miss one now and then. Half as many is the app's doing.
        let refresh = m.number("/present_vs_capture/dwm_refresh_hz");
        if source == TimingSource::WgcFrameTiming.name()
            && let Some(hz) = refresh.filter(|hz| *hz > 0.0)
        {
            let hidden = match metric.least {
                true => limit >= hz && number < limit && number >= hz / 2.0,
                false => limit <= 1000.0 / hz && number > limit && number <= 2000.0 / hz,
            };
            if hidden {
                return Err(format!(
                    "{source} sees at most the {hz} frames per second of the screen, so it cannot tell"
                ));
            }
        }
        Ok(())
    }

    /// All of them count here: each one that could not be done might have
    /// been a crash.
    fn judge_crashes(&self, series: &Series) -> Check {
        let most = self.max_crashes.unwrap_or(0) as usize;
        let (asked, failed) = (series.asked as usize, series.count(Went::AppFailed));
        let done = series.measurements.len() - series.count(Went::NotDone);
        let missing = asked.saturating_sub(done);
        let verdict = match failed {
            n if n > most => Verdict::Over,
            n if n + missing > most => Verdict::Inconclusive,
            _ => Verdict::Within,
        };
        let mut why = format!("It failed in {failed} of {done} measurements");
        let reasons = |went: Went| {
            let mut all = Vec::new();
            for m in series.measurements.iter().filter(|m| m.went == went) {
                note(&mut all, m.why.clone().unwrap_or_default());
            }
            all.join("; ")
        };
        if failed > 0 {
            why.push_str(&format!(": {}", reasons(Went::AppFailed)));
        }
        let not_done = series.count(Went::NotDone);
        if not_done > 0 {
            let what = reasons(Went::NotDone);
            why.push_str(&format!(". {not_done} could not be done: {what}"));
        }
        let failed = |m: &Measurement| match m.went {
            Went::NotDone => None,
            went => Some(f64::from(u8::from(went == Went::AppFailed))),
        };
        Check {
            limit: "max_crashes".into(),
            value: most as f64,
            verdict,
            why,
            median: None,
            measured: series.measurements.iter().map(failed).collect(),
        }
    }
}

impl Judged {
    pub fn headline(&self) -> &'static str {
        match self.verdict {
            Verdict::Within => "within the limits",
            Verdict::Over => "over a limit",
            Verdict::Inconclusive => "inconclusive",
        }
    }

    /// Each limit with every measurement, and why.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for c in &self.checks {
            let each = c.measured.iter().map(|v| match v {
                Some(v) => crate::bench::round2(*v).to_string(),
                None => "-".into(),
            });
            out.push_str(&format!(
                "  {:<13} {} = {}: {}\n{:16}{}\n",
                c.verdict.text(),
                c.limit,
                c.value,
                each.collect::<Vec<_>>().join(", "),
                "",
                c.why
            ));
        }
        out
    }
}

#[cfg(test)]
#[path = "limits_tests.rs"]
mod tests;
