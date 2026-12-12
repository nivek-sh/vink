//! `vink repeat` (E6.5): do a case several times, each one from the same
//! start, and count how each one went.
//!
//! An attempt that could not be done here tells nothing of the app. It is
//! reported apart, and it is in no rate.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::package::Outcome;
use super::run::{Ready, RunOptions, RunReport, Verdict, deviation_kind, not_the_app};
use crate::history::RunResult;
use crate::replay::Kind;

pub const DEFAULT_TIMES: u32 = 10;
/// Attempts in a row that cannot be done before it gives up.
pub const DEFAULT_SETUP_FAILURES: u32 = 3;
const SUMMARY_FILE: &str = "summary.json";

/// What every attempt should do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Expect {
    /// End as the case did, to know how often it can be done again.
    #[default]
    Same,
    /// Go well, to know if a fix holds.
    Passed,
}

pub struct RepeatOptions {
    pub times: u32,
    pub expect: Expect,
    /// Stop at the first attempt that does not go well.
    pub until_failure: bool,
    /// Attempts in a row that cannot be done before giving up; 0 never does.
    pub max_setup_failures: u32,
    /// Start no attempt after this long; 0 sets no limit.
    pub max_ms: u64,
    /// Where the folder with the results goes.
    pub out_dir: Option<PathBuf>,
    pub run: RunOptions,
}

impl Default for RepeatOptions {
    fn default() -> Self {
        Self {
            times: DEFAULT_TIMES,
            expect: Expect::default(),
            until_failure: false,
            max_setup_failures: DEFAULT_SETUP_FAILURES,
            max_ms: 0,
            out_dir: None,
            run: RunOptions::default(),
        }
    }
}

/// How an attempt went, whatever the case expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    /// Every step went as recorded, and the app did not fail.
    Passed,
    /// It crashed, hung, or ended with an error code.
    AppFailed,
    /// Something did not come in time: a window, a check, or the end.
    TimedOut,
    /// A step went in another way than recorded.
    Deviated,
    /// It could not be done here. That is not the app's fault.
    SetupFailed,
}

impl Class {
    const ALL: [Self; 5] = [
        Self::Passed,
        Self::AppFailed,
        Self::TimedOut,
        Self::Deviated,
        Self::SetupFailed,
    ];

    fn text(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::AppFailed => "app failed",
            Self::TimedOut => "timed out",
            Self::Deviated => "deviated",
            Self::SetupFailed => "not done",
        }
    }
}

/// Why there are no more attempts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Ended {
    AllDone,
    /// `until_failure`
    Failure,
    /// Too many in a row could not be done.
    SetupFailures,
    /// `max_ms`
    OutOfTime,
}

#[derive(Debug, Clone, Serialize)]
pub struct Attempt {
    pub attempt: u32,
    pub class: Class,
    /// The same text for the same failure. Absent when it passed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// Compared with how the case ended.
    pub verdict: Verdict,
    pub why: String,
    /// The step that did not go as recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<u64>,
    /// `vink runs --run` shows it. Absent when the app did not start.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub took_ms: u64,
    /// The file with everything `vink case run` says of it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<String>,
}

/// The attempts that failed in the same way.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Failure {
    pub class: Class,
    pub signature: String,
    /// Whether it is how the case ended.
    pub of_the_case: bool,
    pub count: usize,
    /// Of the attempts that count. Absent when these do not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate: Option<f64>,
    pub attempts: Vec<u32>,
    pub run_ids: Vec<String>,
    /// What the first one said.
    pub why: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RepeatReport {
    pub case: String,
    /// The one that every attempt had.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
    pub expect: Expect,
    /// Every attempt that counts did what was expected, and all of them do.
    pub as_expected: bool,
    /// How the case ended, as the signature of a failure. Absent: it did not
    /// fail.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub case_failure: Option<String>,
    pub asked: u32,
    pub done: usize,
    /// Those that could be done. The rates are of these.
    pub counted: usize,
    /// Absent while it goes on, or if it was interrupted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended: Option<Ended>,
    /// How many ended as the case did.
    pub same: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub same_rate: Option<f64>,
    /// How many there are of each class.
    pub classes: BTreeMap<Class, usize>,
    /// Of `app_failed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_failure_rate: Option<f64>,
    /// The most frequent first.
    pub failures: Vec<Failure>,
    pub attempts: Vec<Attempt>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub differences: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub limits: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    pub dir: String,
}

/// The same text for the same failure of the app, or `None` if it did not
/// fail. Two crashes are the same one as `case run` sees it.
fn failure_of(outcome: &Outcome) -> Option<String> {
    if let Some(crash) = &outcome.crash {
        let place = match (&crash.faulting_module, &crash.faulting_offset) {
            (Some(module), Some(offset)) => {
                format!(" {}+{}", module.to_lowercase(), offset.to_lowercase())
            }
            (Some(module), None) => format!(" {}", module.to_lowercase()),
            _ => String::new(),
        };
        return Some(format!("crash {}{place}", crash.exception_code));
    }
    let code = outcome.exit_code.filter(|c| *c != 0);
    match outcome.result {
        Some(RunResult::Crashed) => Some("crash".into()),
        Some(RunResult::Exited) => code.map(|c| format!("exit code {c}")),
        _ => outcome.hung.then(|| "hung".into()),
    }
}

/// How an attempt went, and the signature of what went wrong.
fn classify(run: &RunReport) -> (Class, Option<String>) {
    let (expected, found, replay) = (&run.expected, &run.found, &run.replay);
    let kind = deviation_kind(replay);
    let step = || match replay["deviation"]["step"].as_u64() {
        Some(step) => format!(" at step {step}"),
        None => String::new(),
    };
    let name = |kind: Kind| {
        let value = serde_json::to_value(kind).unwrap_or_default();
        value.as_str().unwrap_or_default().replace('_', " ")
    };
    if not_the_app(expected, found, replay).is_some() {
        let what = kind.filter(|k| k.is_of_the_setup());
        let what = what.map_or_else(|| "closed from outside".into(), name);
        return (Class::SetupFailed, Some(what + &step()));
    }
    if let Some(failure) = failure_of(found) {
        return (Class::AppFailed, Some(failure));
    }
    let ended = found.result == Some(RunResult::Exited);
    let had_to_end = matches!(
        expected.result,
        Some(RunResult::Exited | RunResult::Crashed)
    );
    match kind {
        Some(Kind::NotResponding) => (Class::AppFailed, Some("hung".into())),
        Some(kind @ (Kind::MissingWindow | Kind::Condition)) if !ended => {
            (Class::TimedOut, Some(name(kind) + &step()))
        }
        _ if ended && (kind.is_some() || !had_to_end) => {
            (Class::Deviated, Some(format!("ended by itself{}", step())))
        }
        Some(kind) => (Class::Deviated, Some(name(kind) + &step())),
        // It had to end by then.
        None if !ended && expected.result == Some(RunResult::Exited) => {
            (Class::TimedOut, Some("did not end".into()))
        }
        None => (Class::Passed, None),
    }
}

/// What the attempts say together.
struct Tally {
    attempts: Vec<Attempt>,
    case_failure: Option<String>,
}

fn rate(count: usize, of: usize) -> Option<f64> {
    (of > 0).then(|| count as f64 / of as f64)
}

impl Tally {
    fn class(&self, class: Class) -> usize {
        self.attempts.iter().filter(|a| a.class == class).count()
    }

    fn counted(&self) -> usize {
        self.attempts.len() - self.class(Class::SetupFailed)
    }

    fn failures(&self) -> Vec<Failure> {
        let mut out: Vec<Failure> = Vec::new();
        for a in &self.attempts {
            let Some(signature) = &a.signature else {
                continue;
            };
            let at = out
                .iter()
                .position(|f| f.class == a.class && f.signature == *signature);
            let at = at.unwrap_or_else(|| {
                out.push(Failure {
                    class: a.class,
                    signature: signature.clone(),
                    of_the_case: self.case_failure.as_ref() == Some(signature),
                    count: 0,
                    rate: None,
                    attempts: Vec::new(),
                    run_ids: Vec::new(),
                    why: a.why.clone(),
                });
                out.len() - 1
            });
            let failure = &mut out[at];
            failure.count += 1;
            failure.attempts.push(a.attempt);
            failure.run_ids.extend(a.run_id.clone());
        }
        for f in &mut out {
            if f.class != Class::SetupFailed {
                f.rate = rate(f.count, self.counted());
            }
        }
        // Those that say nothing of the app go last.
        out.sort_by_key(|f| (f.class == Class::SetupFailed, std::cmp::Reverse(f.count)));
        out
    }

    fn write_to(&self, out: &mut RepeatReport) {
        let same = |a: &&Attempt| a.verdict == Verdict::Same && a.class != Class::SetupFailed;
        out.done = self.attempts.len();
        out.counted = self.counted();
        out.same = self.attempts.iter().filter(same).count();
        out.same_rate = rate(out.same, out.counted);
        out.classes = Class::ALL.map(|c| (c, self.class(c))).into();
        out.app_failure_rate = rate(self.class(Class::AppFailed), out.counted);
        out.failures = self.failures();
        out.attempts = self.attempts.clone();
        out.as_expected = out.counted > 0 && out.counted == out.done && out.unexpected() == 0;
    }
}

/// What the attempts need from the outside.
trait Stage {
    /// Does the case once. An error: it could not be done here.
    fn attempt(&mut self, nth: u32) -> Result<RunReport>;
    /// How long it has been since the start.
    fn elapsed(&self) -> Duration;
    /// Keeps what there is so far, and the report of the last attempt with
    /// the name that `out` gives it.
    fn keep(&mut self, out: &RepeatReport, last: Option<&RunReport>) -> Result<()>;
}

/// Does the attempts and fills in `out` with them.
fn attempts(stage: &mut dyn Stage, opts: &RepeatOptions, out: &mut RepeatReport) {
    let mut tally = Tally {
        attempts: Vec::new(),
        case_failure: out.case_failure.clone(),
    };
    let mut not_done = 0;
    let mut nth = 0;
    let ended = loop {
        if nth >= opts.times {
            break Ended::AllDone;
        }
        let started = stage.elapsed();
        if nth > 0 && opts.max_ms > 0 && started >= Duration::from_millis(opts.max_ms) {
            break Ended::OutOfTime;
        }
        nth += 1;
        let result = stage.attempt(nth);
        let mut attempt = Attempt {
            attempt: nth,
            class: Class::SetupFailed,
            signature: None,
            verdict: Verdict::Inconclusive,
            why: String::new(),
            step: None,
            run_id: None,
            took_ms: (stage.elapsed() - started).as_millis() as u64,
            report: None,
        };
        match &result {
            Ok(run) => {
                (attempt.class, attempt.signature) = classify(run);
                attempt.verdict = run.verdict;
                attempt.why.clone_from(&run.why);
                attempt.step = run.replay["deviation"]["step"].as_u64();
                attempt.run_id = Some(run.run_id.clone());
                attempt.report = Some(format!("attempt-{nth:04}.json"));
                note(&mut out.differences, &run.differences);
                note(&mut out.warnings, &run.warnings);
            }
            Err(e) => {
                attempt.signature = Some(e.to_string());
                attempt.why = format!("{e:#}");
            }
        }
        let class = attempt.class;
        tally.attempts.push(attempt);
        tally.write_to(out);
        if let Err(e) = stage.keep(out, result.as_ref().ok()) {
            note(&mut out.warnings, &[format!("{e:#}")]);
        }
        if class == Class::SetupFailed {
            not_done += 1;
            if nth < opts.times && not_done == opts.max_setup_failures {
                break Ended::SetupFailures;
            }
            continue;
        }
        not_done = 0;
        if opts.until_failure && class != Class::Passed {
            break Ended::Failure;
        }
    };
    out.ended = Some(ended);
    if let Err(e) = stage.keep(out, None) {
        note(&mut out.warnings, &[format!("{e:#}")]);
    }
}

/// Adds the lines that are not there yet.
fn note(to: &mut Vec<String>, lines: &[String]) {
    for line in lines {
        if !to.contains(line) {
            to.push(line.clone());
        }
    }
}

/// The running agent, and a folder for the results.
struct Live<'a> {
    port: u16,
    ready: &'a Ready,
    run: &'a RunOptions,
    started: std::time::Instant,
    dir: &'a Path,
    progress: &'a mut dyn FnMut(&RepeatReport),
}

impl Stage for Live<'_> {
    fn attempt(&mut self, nth: u32) -> Result<RunReport> {
        if nth > 1 {
            self.ready.check_same_app()?;
        }
        self.ready.run(self.port, self.run)
    }

    fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    fn keep(&mut self, out: &RepeatReport, last: Option<&RunReport>) -> Result<()> {
        if out.ended.is_none() {
            (self.progress)(out);
        }
        let file = out.attempts.last().and_then(|a| a.report.as_ref());
        if let (Some(run), Some(file)) = (last, file) {
            write(&self.dir.join(file), run)?;
        }
        write(&self.dir.join(SUMMARY_FILE), out)
    }
}

/// Whole or not at all: somebody may read it meanwhile.
fn write(path: &Path, what: &impl Serialize) -> Result<()> {
    let text = serde_json::to_string_pretty(what)? + "\n";
    crate::swap::write_whole(path, &text)
        .with_context(|| format!("Could not write {}", path.display()))
}

/// `vink repeat`. `progress` gets what there is after each attempt.
pub fn repeat(
    port: u16,
    spec: &str,
    opts: &RepeatOptions,
    progress: &mut dyn FnMut(&RepeatReport),
) -> Result<RepeatReport> {
    ensure!(opts.times > 0, "There is nothing to do 0 times");
    ensure!(
        !opts.run.keep_open,
        "An attempt cannot leave the app open: the next one starts it again"
    );
    // What is wrong before the first attempt is an error, not a result.
    let ready = Ready::new(spec, &opts.run)?;
    let root = match &opts.out_dir {
        Some(dir) => dir.clone(),
        None => std::env::temp_dir().join("vink").join("repeat"),
    };
    let dir = crate::shadow::evidence::new_folder(&root, "repeat")?;
    let package = ready.package();
    let mut out = RepeatReport {
        case: package.id.clone(),
        generation: ready.generation().map(str::to_string),
        expect: opts.expect,
        as_expected: false,
        case_failure: failure_of(&package.case.outcome),
        asked: opts.times,
        done: 0,
        counted: 0,
        ended: None,
        same: 0,
        same_rate: None,
        classes: BTreeMap::new(),
        app_failure_rate: None,
        failures: Vec::new(),
        attempts: Vec::new(),
        differences: Vec::new(),
        limits: ready.limits().to_vec(),
        warnings: Vec::new(),
        dir: dir.display().to_string(),
    };
    if !ready.starts_anew()? {
        out.limits.push("The app has no files of its own to put back, so each attempt started from what the one before left".into());
    }
    let mut live = Live {
        port,
        ready: &ready,
        run: &opts.run,
        started: std::time::Instant::now(),
        dir: &dir,
        progress,
    };
    attempts(&mut live, opts, &mut out);
    Ok(out)
}

fn percent(rate: Option<f64>) -> String {
    rate.map_or_else(String::new, |r| format!(" ({:.0}%)", r * 100.0))
}

impl RepeatReport {
    /// How many of those that count did not do what was expected.
    fn unexpected(&self) -> usize {
        self.counted
            - match self.expect {
                Expect::Same => self.same,
                Expect::Passed => self.classes.get(&Class::Passed).copied().unwrap_or(0),
            }
    }

    /// 0: every attempt did what was expected. 1: some did not. 2: some could
    /// not be done, so nobody knows.
    pub fn exit_code(&self) -> i32 {
        match (self.as_expected, self.unexpected()) {
            (true, _) => 0,
            (false, 0) => 2,
            (false, _) => 1,
        }
    }

    /// The last attempt, in a line.
    pub fn progress(&self) -> String {
        let Some(last) = self.attempts.last() else {
            return String::new();
        };
        let what = match (&last.signature, last.class) {
            (Some(s), _) => format!("  {s}"),
            (None, _) => String::new(),
        };
        format!(
            "{}/{}  {}{what}",
            last.attempt,
            self.asked,
            last.class.text()
        )
    }

    pub fn text(&self) -> String {
        let mut out = format!("{}  {} of {} attempts", self.case, self.done, self.asked);
        out.push_str(match self.ended {
            Some(Ended::AllDone) | None => "\n",
            Some(Ended::Failure) => ", until one failed\n",
            Some(Ended::SetupFailures) => {
                ": it gave up, because the last ones could not be done here\n"
            }
            Some(Ended::OutOfTime) => ", until its time was over\n",
        });
        if let Some(generation) = &self.generation {
            out.push_str(&format!("  With {generation}\n"));
        }
        out.push_str(&format!(
            "  As the case: {} of {}{}\n",
            self.same,
            self.counted,
            percent(self.same_rate)
        ));
        for (class, count) in self.classes.iter().filter(|(_, n)| **n > 0) {
            let rate = (*class != Class::SetupFailed).then(|| rate(*count, self.counted));
            let note = match rate {
                Some(rate) => percent(rate),
                None => " (not in the rates)".into(),
            };
            out.push_str(&format!("  {:<11} {count}{note}\n", class.text()));
        }
        if !self.failures.is_empty() {
            out.push_str("What went wrong:\n");
        }
        for f in &self.failures {
            let of_the_case = if f.of_the_case {
                ", as in the case"
            } else {
                ""
            };
            let list: Vec<String> = f.attempts.iter().map(u32::to_string).collect();
            out.push_str(&format!(
                "  {}x {}: {}{of_the_case}\n     Attempts {}\n     {}\n",
                f.count,
                f.class.text(),
                f.signature,
                list.join(", "),
                f.why
            ));
            if !f.run_ids.is_empty() {
                out.push_str(&format!("     Runs {}\n", f.run_ids.join(", ")));
            }
        }
        for (title, lines) in [
            ("This computer is not the same:", &self.differences),
            ("Limits:", &self.limits),
            ("Warnings:", &self.warnings),
        ] {
            if !lines.is_empty() {
                out.push_str(&format!("{title}\n"));
                for line in lines {
                    out.push_str(&format!("  {line}\n"));
                }
            }
        }
        out.push_str(&format!("Kept in {}\n", self.dir));
        out
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::super::run::judge;
    use super::*;

    fn crash(offset: &str) -> Value {
        json!({
            "result": "crashed",
            "crash": {
                "pid": 1, "process_name": "game.exe", "exception_code": "0xC0000005",
                "faulting_module": "Mod.dll", "faulting_offset": offset,
                "summary": format!("exception 0xC0000005 in Mod.dll+{offset}"),
                "source": "debugger", "at_ms": 0
            }
        })
    }

    fn stopped_at(kind: &str) -> Value {
        json!({ "deviation": {
            "kind": kind, "step": 3, "op": "click", "expected": "a", "found": "b"
        }})
    }

    /// What `case run` says when the case ended as `expected`, and here the
    /// app ended as `found`.
    fn ran(expected: &Value, found: &Value, replay: Value) -> RunReport {
        let read = |v: &Value| -> Outcome { serde_json::from_value(v.clone()).unwrap() };
        let (expected, found) = (read(expected), read(found));
        let (verdict, why) = judge(&expected, &found, &replay);
        RunReport {
            case: "c-1".into(),
            verdict,
            why,
            expected,
            found,
            run_id: "r1-1".into(),
            instance: None,
            generation: None,
            differences: vec!["GPU: another".into()],
            limits: Vec::new(),
            warnings: Vec::new(),
            still_open: false,
            replay,
        }
    }

    #[test]
    fn each_attempt_is_blamed_on_what_failed() {
        let exited = |code: u32| json!({ "result": "exited", "exit_code": code });
        let (open, clean) = (json!({}), json!({}));
        let failure = crash("0x1040");
        let by = |how: &str| json!({ "result": how });
        use Class::*;
        for (was, now, replay, class, signature) in [
            (&open, &open, &clean, Passed, None),
            (&exited(0), &exited(0), &clean, Passed, None),
            // The case crashed and here it does not: that went well.
            (&failure, &open, &clean, Passed, None),
            (&failure, &exited(0), &clean, Passed, None),
            (
                &failure,
                &crash("0x1040"),
                &stopped_at("run_ended"),
                AppFailed,
                Some("crash 0xC0000005 mod.dll+0x1040"),
            ),
            (&open, &exited(3), &clean, AppFailed, Some("exit code 3")),
            (
                &open,
                &json!({ "hung": true }),
                &stopped_at("not_responding"),
                AppFailed,
                Some("hung"),
            ),
            (
                &open,
                &open,
                &stopped_at("condition"),
                TimedOut,
                Some("condition at step 3"),
            ),
            (
                &open,
                &open,
                &stopped_at("missing_window"),
                TimedOut,
                Some("missing window at step 3"),
            ),
            (&exited(0), &open, &clean, TimedOut, Some("did not end")),
            (
                &open,
                &open,
                &stopped_at("other_result"),
                Deviated,
                Some("other result at step 3"),
            ),
            (&open, &exited(0), &clean, Deviated, Some("ended by itself")),
            (
                &open,
                &exited(0),
                &stopped_at("run_ended"),
                Deviated,
                Some("ended by itself at step 3"),
            ),
            // None of these is about the app.
            (
                &failure,
                &open,
                &stopped_at("no_agent"),
                SetupFailed,
                Some("no agent at step 3"),
            ),
            (
                &open,
                &open,
                &stopped_at("other_control"),
                SetupFailed,
                Some("other control at step 3"),
            ),
            (
                &open,
                &by("killed"),
                &stopped_at("run_ended"),
                SetupFailed,
                Some("closed from outside at step 3"),
            ),
            (
                &failure,
                &by("unknown"),
                &clean,
                SetupFailed,
                Some("closed from outside"),
            ),
            // As in the case, or when it was over.
            (&by("stopped"), &by("stopped"), &clean, Passed, None),
            (&open, &by("stopped"), &clean, Passed, None),
        ] {
            let run = ran(was, now, replay.clone());
            let got = classify(&run);
            assert_eq!(
                (got.0, got.1.as_deref()),
                (class, signature),
                "{was} {now} {replay}"
            );
            assert_eq!(
                class == SetupFailed,
                run.verdict == Verdict::Inconclusive,
                "{was} {now} {replay}: {}",
                run.why
            );
        }
    }

    /// Attempts that are known beforehand, a second each.
    struct Known {
        results: Vec<Option<RunReport>>,
        now: u64,
        kept: Vec<(usize, Option<Ended>, bool)>,
        disk_full: bool,
    }

    impl Known {
        /// For a case that crashed: `x` crashes as it did, `y` in another
        /// place, `t` does not show its window in time, `.` goes well, and
        /// `!` cannot be done.
        fn new(how: &str) -> Self {
            let case = crash("0x1040");
            let run = |found: Value, replay: Value| Some(ran(&case, &found, replay));
            let results = how.chars().map(|c| match c {
                'x' => run(crash("0x1040"), stopped_at("run_ended")),
                'y' => run(crash("0x2000"), json!({})),
                't' => run(json!({}), stopped_at("missing_window")),
                '.' => run(json!({}), json!({})),
                _ => None,
            });
            Self {
                results: results.collect(),
                now: 0,
                kept: Vec::new(),
                disk_full: false,
            }
        }
    }

    impl Stage for Known {
        fn attempt(&mut self, nth: u32) -> Result<RunReport> {
            self.now += 1000;
            self.results[nth as usize - 1]
                .take()
                .context("connection 4712 refused")
                .context("The app of the case did not start")
        }

        fn elapsed(&self) -> Duration {
            Duration::from_millis(self.now)
        }

        fn keep(&mut self, out: &RepeatReport, last: Option<&RunReport>) -> Result<()> {
            self.kept.push((out.done, out.ended, last.is_some()));
            ensure!(!self.disk_full, "The disk is full");
            Ok(())
        }
    }

    fn empty(opts: &RepeatOptions) -> RepeatReport {
        RepeatReport {
            case: "c-1".into(),
            generation: None,
            expect: opts.expect,
            as_expected: false,
            case_failure: failure_of(&serde_json::from_value(crash("0x1040")).unwrap()),
            asked: opts.times,
            done: 0,
            counted: 0,
            ended: None,
            same: 0,
            same_rate: None,
            classes: BTreeMap::new(),
            app_failure_rate: None,
            failures: Vec::new(),
            attempts: Vec::new(),
            differences: Vec::new(),
            limits: Vec::new(),
            warnings: Vec::new(),
            dir: "here".into(),
        }
    }

    fn repeated(how: &str, change: impl FnOnce(&mut RepeatOptions)) -> (RepeatReport, Known) {
        let mut opts = RepeatOptions {
            times: how.len() as u32,
            ..Default::default()
        };
        change(&mut opts);
        let (mut stage, mut out) = (Known::new(how), empty(&opts));
        attempts(&mut stage, &opts, &mut out);
        (out, stage)
    }

    #[test]
    fn the_summary_has_exactly_the_attempts_that_failed() {
        let (out, stage) = repeated("..x!.xty.x", |_| {});
        assert_eq!((out.done, out.counted, out.same), (10, 9, 3));
        assert_eq!(out.ended, Some(Ended::AllDone));
        assert_eq!(out.same_rate, Some(3.0 / 9.0));
        assert_eq!(out.app_failure_rate, Some(4.0 / 9.0));
        let value = serde_json::to_value(&out).unwrap();
        assert_eq!(
            value["classes"],
            json!({
                "passed": 4, "app_failed": 4, "timed_out": 1, "deviated": 0, "setup_failed": 1
            })
        );
        let got: Vec<_> = out
            .failures
            .iter()
            .map(|f| (f.signature.as_str(), f.attempts.as_slice(), f.of_the_case))
            .collect();
        assert_eq!(
            got,
            [
                ("crash 0xC0000005 mod.dll+0x1040", &[3, 6, 10][..], true),
                ("missing window at step 3", &[7][..], false),
                ("crash 0xC0000005 mod.dll+0x2000", &[8][..], false),
                // Not the app's: in no rate, and after the others.
                ("The app of the case did not start", &[4][..], false),
            ]
        );
        assert_eq!(out.failures[0].rate, Some(3.0 / 9.0));
        assert_eq!(out.failures[0].run_ids.len(), 3);
        assert_eq!(out.failures[3].rate, None);
        assert!(out.failures[3].why.contains("4712"));
        assert_eq!(out.attempts[2].step, Some(3));
        assert_eq!(out.attempts[2].report.as_deref(), Some("attempt-0003.json"));
        assert_eq!(out.attempts[3].report, None);
        assert_eq!(out.attempts[9].took_ms, 1000);
        assert_eq!(out.differences.len(), 1);

        // Something is there after each one, and the end is told once.
        let kept: Vec<_> = (1..=10).map(|n| (n, None, n != 4)).collect();
        assert_eq!(stage.kept[..10], kept);
        assert_eq!(stage.kept[10..], [(10, Some(Ended::AllDone), false)]);

        let text = out.text();
        for line in [
            "10 of 10 attempts",
            "As the case: 3 of 9 (33%)",
            "app failed  4 (44%)",
            "not done    1 (not in the rates)",
            "3x app failed: crash 0xC0000005 mod.dll+0x1040, as in the case",
            "Attempts 3, 6, 10",
        ] {
            assert!(text.contains(line), "{line}: {text}");
        }
    }

    #[test]
    fn the_exit_code_says_whether_every_attempt_did_what_was_expected() {
        let code = |how: &str, expect: Expect| {
            let (out, _) = repeated(how, |o| o.expect = expect);
            assert_eq!(out.as_expected, out.exit_code() == 0);
            out.exit_code()
        };
        for (how, same, passed) in [
            ("xxx", 0, 1),
            ("...", 1, 0),
            ("x.x", 1, 1),
            ("xyx", 1, 1),
            // Nobody knows what those would have done.
            ("x!x", 2, 1),
            (".!.", 1, 2),
            ("!", 2, 2),
        ] {
            assert_eq!(code(how, Expect::Same), same, "{how}");
            assert_eq!(code(how, Expect::Passed), passed, "{how}");
        }
    }

    #[test]
    fn it_stops_when_it_was_told_to() {
        let (out, _) = repeated(".!.tx", |o| o.until_failure = true);
        assert_eq!((out.done, out.ended), (4, Some(Ended::Failure)));

        // Only those in a row count.
        let (out, _) = repeated("!!.!!!..", |_| {});
        assert_eq!((out.done, out.ended), (6, Some(Ended::SetupFailures)));
        let (out, _) = repeated("!!.!!!", |_| {});
        assert_eq!(out.ended, Some(Ended::AllDone));
        let (out, _) = repeated("!!!!!", |o| o.max_setup_failures = 0);
        assert_eq!((out.done, out.ended), (5, Some(Ended::AllDone)));
        assert_eq!((out.same_rate, out.app_failure_rate), (None, None));

        let (out, _) = repeated(".....", |o| o.max_ms = 2500);
        assert_eq!((out.done, out.ended), (3, Some(Ended::OutOfTime)));
        // It did not see all it was asked for, but nothing went wrong.
        assert_eq!(out.asked, 5);
    }

    #[test]
    fn the_attempts_go_on_when_they_cannot_be_kept() {
        let opts = RepeatOptions {
            times: 3,
            ..Default::default()
        };
        let (mut stage, mut out) = (Known::new("x.x"), empty(&opts));
        stage.disk_full = true;
        attempts(&mut stage, &opts, &mut out);
        assert_eq!(out.same, 2);
        assert_eq!(out.warnings, ["The disk is full"]);
    }
}
