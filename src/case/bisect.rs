//! `vink bisect` (E7.2a): which generation of an app was the first to fail.
//!
//! It does a case with one generation after another, each attempt as
//! `vink repeat` does it, and halves what is left each time. A failure is a
//! proof and going well once is not, so the two do not count the same:
//!
//! - One attempt that shows the failure makes a generation bad.
//! - It takes several that go well to make one good: as many as it takes for
//!   the failure to show, going by how often it does where it is known.
//!
//! Every answer comes from those counts (`Search::result`), so when a
//! generation that went well fails later, the search goes on from there.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde::Serialize;

use super::repeat::{self, Attempt, Class, RepeatOptions, RepeatReport, write};
use super::run::{Ready, RunOptions, Verdict};
use crate::generation::{self, Changes, Generation, Info, Source};
use crate::{instances, state};

pub const DEFAULT_TIMES: u32 = 3;
pub const DEFAULT_MAX_TIMES: u32 = 20;
/// How often a generation that fails may be taken for a good one.
const MISSED: f64 = 0.05;
const REPORT_FILE: &str = "bisect.json";

pub struct BisectOptions {
    /// A generation that does not fail.
    pub good: String,
    /// One that does (default: the case's).
    pub bad: Option<String>,
    /// The ones between them, the oldest first (default: by when they were
    /// made).
    pub among: Vec<String>,
    /// Attempts that a good generation needs, at least.
    pub times: u32,
    /// Give up when a good one would need more than this.
    pub max_times: u32,
    /// Every failure counts, not only the case's.
    pub any_failure: bool,
    /// Also try the ones that the search has no need to.
    pub all: bool,
    /// Attempts in a row that cannot be done before a generation is left.
    pub max_setup_failures: u32,
    /// Start no attempt after this long; 0 sets no limit.
    pub max_ms: u64,
    pub out_dir: Option<PathBuf>,
    /// Its `generation` is not used.
    pub run: RunOptions,
}

impl Default for BisectOptions {
    fn default() -> Self {
        Self {
            good: String::new(),
            bad: None,
            among: Vec::new(),
            times: DEFAULT_TIMES,
            max_times: DEFAULT_MAX_TIMES,
            any_failure: false,
            all: false,
            max_setup_failures: repeat::DEFAULT_SETUP_FAILURES,
            max_ms: 0,
            out_dir: None,
            run: RunOptions::default(),
        }
    }
}

/// What the attempts with a generation say of it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Finding {
    /// Not tried, or not often enough.
    #[default]
    Untested,
    Good,
    Bad,
    /// It cannot be told: see `why`.
    Unknown,
}

impl Finding {
    fn text(self) -> &'static str {
        match self {
            Self::Untested => "-",
            Self::Good => "good",
            Self::Bad => "bad",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// `first_bad` fails, and `last_good`, right before it, does not.
    Found,
    /// The good one fails too, or the bad one does not.
    NotBetween,
    /// It fails, then it does not, and then it fails again.
    CameAndWent,
    /// It fails too seldom to tell a good one from a bad one.
    TooRare,
    /// Some could not be told from the others.
    Unsure,
    /// The attempts could not be done here.
    NotDone,
    /// `max_ms`
    OutOfTime,
}

/// A generation and what came out of trying it.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Tried {
    pub generation: String,
    pub created_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    pub result: Finding,
    /// Attempts that showed the failure.
    pub failed: usize,
    pub passed: usize,
    /// Attempts that failed in another way.
    pub other: usize,
    /// Attempts that could not be done. They count for nothing.
    pub not_done: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// Folder with its `summary.json`, as `vink repeat` writes it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    /// In a row.
    #[serde(skip)]
    not_done_now: u32,
}

impl Tried {
    fn of(info: &Info) -> Self {
        Self {
            generation: info.id.clone(),
            created_ms: info.created_ms,
            source: info.source.clone(),
            ..Default::default()
        }
    }

    fn counted(&self) -> usize {
        self.failed + self.passed + self.other
    }
}

/// The failure that the search follows.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    Any,
    Like(String),
}

/// A signature without the place in the module: another build has the same
/// code somewhere else.
fn likeness(signature: &str) -> &str {
    signature
        .rsplit_once("+0x")
        .map_or(signature, |(module, _)| module)
}

/// How many attempts must go well for a failure that came in `failed` of
/// `all` to have shown, all but `MISSED` of the times.
fn clean_needed(failed: usize, all: usize) -> usize {
    if failed == 0 || failed >= all {
        return 1;
    }
    let goes_well = 1.0 - failed as f64 / all as f64;
    (MISSED.ln() / goes_well.ln()).ceil() as usize
}

/// What the search needs from the outside.
trait Lab {
    /// Does the case once more with the generation at `at`.
    fn attempt(&mut self, at: usize) -> Attempt;
    /// How long it has been since the start.
    fn elapsed(&self) -> Duration;
    /// Told after each attempt.
    fn tell(&mut self, search: &Search, at: usize, last: &Attempt);
}

/// The end of a search, and why.
type Stop = (Outcome, String);

struct Search<'a> {
    opts: &'a BisectOptions,
    target: Option<Target>,
    /// The oldest first. The first one should be good, and the last one bad.
    tried: Vec<Tried>,
    /// Why the generation tried last could not be.
    blocked: Option<String>,
}

impl Search<'_> {
    fn times(&self) -> usize {
        self.opts.times as usize
    }

    /// Attempts that have to go well for a generation to be good.
    fn needed(&self) -> usize {
        let bad = || self.tried.iter().filter(|t| t.failed > 0);
        let all = bad().map(Tried::counted).sum();
        clean_needed(bad().map(|t| t.failed).sum(), all).max(self.times())
    }

    fn result(&self, at: usize) -> Finding {
        let t = &self.tried[at];
        if t.failed > 0 {
            Finding::Bad
        } else if t.why.is_some() {
            Finding::Unknown
        } else if t.passed >= self.needed() {
            Finding::Good
        } else {
            Finding::Untested
        }
    }

    fn is(&self, at: usize, what: Finding) -> bool {
        self.result(at) == what
    }

    fn shows_it(&mut self, attempt: &Attempt) -> bool {
        let Some(signature) = &attempt.signature else {
            return false;
        };
        let like = likeness(signature);
        // A case that went well does not say what to look for.
        match self.target.get_or_insert_with(|| Target::Like(like.into())) {
            Target::Any => true,
            Target::Like(wanted) => wanted == like,
        }
    }

    /// One more attempt with the generation at `at`.
    fn once(&mut self, lab: &mut dyn Lab, at: usize) -> Result<(), Stop> {
        let limit = Duration::from_millis(self.opts.max_ms);
        if !limit.is_zero() && lab.elapsed() >= limit {
            let why = "The time was over before it was known (--max-ms)";
            return Err((Outcome::OutOfTime, why.into()));
        }
        let attempt = lab.attempt(at);
        let stop = self.count(at, &attempt);
        for at in 0..self.tried.len() {
            self.tried[at].result = self.result(at);
        }
        lab.tell(self, at, &attempt);
        stop
    }

    fn count(&mut self, at: usize, attempt: &Attempt) -> Result<(), Stop> {
        if attempt.class == Class::SetupFailed {
            let end = at == 0 || at + 1 == self.tried.len();
            let t = &mut self.tried[at];
            t.not_done += 1;
            t.not_done_now += 1;
            if t.not_done_now < self.opts.max_setup_failures {
                return Ok(());
            }
            let why = format!("{} could not be tried: {}", t.generation, attempt.why);
            t.why = Some(attempt.why.clone());
            // With another generation it would be the same.
            let again = self.blocked.as_ref() == Some(&attempt.why);
            self.blocked = Some(attempt.why.clone());
            if end || again || t.failed > 0 {
                return Err((Outcome::NotDone, why));
            }
            return Ok(());
        }
        self.blocked = None;
        let passed = attempt.class == Class::Passed;
        let failed = !passed && self.shows_it(attempt);
        let enough = self.times();
        let t = &mut self.tried[at];
        t.not_done_now = 0;
        if passed {
            t.passed += 1;
        } else if failed {
            t.failed += 1;
        } else {
            t.other += 1;
            if t.other >= enough && t.other > t.passed {
                let how = attempt.signature.as_deref().unwrap_or_default();
                t.why = Some(format!("It fails in another way: {how}"));
            }
        }
        Ok(())
    }

    /// Tries the generation at `at` until it is known what it is.
    fn decide(&mut self, lab: &mut dyn Lab, at: usize) -> Result<(), Stop> {
        while self.is(at, Finding::Untested) {
            self.once(lab, at)?;
        }
        Ok(())
    }

    /// Whether the last one fails, and how often.
    fn check_bad(&mut self, lab: &mut dyn Lab) -> Result<(), Stop> {
        let last = self.tried.len() - 1;
        loop {
            let t = &self.tried[last];
            let most = self.opts.max_times as usize;
            if t.failed >= self.times() || t.counted() >= most || t.why.is_some() {
                break;
            }
            self.once(lab, last)?;
        }
        let t = &self.tried[last];
        if t.failed > 0 {
            return Ok(());
        }
        let how = t.why.clone().unwrap_or_else(|| {
            format!(
                "It did not show the failure in {} attempts (--max-times)",
                t.counted()
            )
        });
        let why = format!("{} should be bad, and it is not. {how}", t.generation);
        Err((Outcome::NotBetween, why))
    }

    /// The last good one and the first bad one, next to each other.
    fn find(&mut self, lab: &mut dyn Lab) -> Result<(usize, usize), Stop> {
        self.check_bad(lab)?;
        loop {
            let needed = self.needed();
            if needed > self.opts.max_times as usize {
                let why = format!(
                    "It fails so seldom that a good generation would have to go well {needed} times: allow that with --max-times"
                );
                return Err((Outcome::TooRare, why));
            }
            let first = &self.tried[0];
            let name = &first.generation;
            match self.result(0) {
                Finding::Good => {}
                Finding::Untested => {
                    self.decide(lab, 0)?;
                    continue;
                }
                Finding::Bad => {
                    let why = format!("{name} should be good, and it fails too");
                    return Err((Outcome::NotBetween, why));
                }
                Finding::Unknown => {
                    let how = first.why.as_deref().unwrap_or_default();
                    let why = format!("{name} should be good, and it is not. {how}");
                    return Err((Outcome::NotBetween, why));
                }
            }
            let all = 0..self.tried.len();
            let bad = all.clone().find(|&i| self.is(i, Finding::Bad));
            let bad = bad.expect("the last one is bad");
            let good = (0..bad).rev().find(|&i| self.is(i, Finding::Good));
            let good = good.expect("the first one is good");
            // A good one after a bad one is either a mistake, or the failure
            // came more than once.
            if let Some(after) = (bad..all.end).find(|&i| self.is(i, Finding::Good)) {
                if self.tried[after].passed < 2 * needed {
                    self.once(lab, after)?;
                    continue;
                }
                let why = format!(
                    "{} fails, {} does not, and {} fails again: it came more than once",
                    self.tried[bad].generation,
                    self.tried[after].generation,
                    self.tried[all.end - 1].generation
                );
                return Err((Outcome::CameAndWent, why));
            }
            let middle = (good + bad) / 2;
            let left = (good + 1..bad).filter(|&i| self.is(i, Finding::Untested));
            if let Some(next) = left.min_by_key(|i| i.abs_diff(middle)) {
                self.decide(lab, next)?;
                continue;
            }
            let mut rest = all.filter(|&i| self.opts.all && self.is(i, Finding::Untested));
            if let Some(next) = rest.next() {
                self.decide(lab, next)?;
                continue;
            }
            // Both once more, now that the others had their turn.
            if self.tried[bad].failed < 2 {
                self.once(lab, bad)?;
            } else if self.tried[good].passed < 2 * needed {
                self.once(lab, good)?;
            } else if good + 1 < bad {
                let why = "The ones between the last good one and the first bad one could not be told: it is one of the candidates";
                return Err((Outcome::Unsure, why.into()));
            } else {
                return Ok((good, bad));
            }
        }
    }

    /// The ones that may be the first to fail, as far as it is known.
    fn candidates(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut open = Vec::new();
        let mut good_before = false;
        for at in 0..self.tried.len() {
            let name = self.tried[at].generation.clone();
            match self.result(at) {
                Finding::Good => {
                    good_before = true;
                    open.clear();
                }
                Finding::Bad => {
                    open.push(name);
                    if good_before {
                        out.append(&mut open);
                    }
                    good_before = false;
                    open.clear();
                }
                Finding::Unknown | Finding::Untested => open.push(name),
            }
        }
        out
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BisectReport {
    pub case: String,
    /// The failure it looked for. Absent: any, or none was seen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    /// Absent while it goes on, or if it was interrupted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_good: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_bad: Option<String>,
    /// From `last_good` to `first_bad`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes: Option<Changes>,
    /// When it was not found: the ones that may be it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<String>,
    /// Attempts that had to go well for a generation to be good.
    pub good_after: usize,
    pub attempts: usize,
    /// The oldest first.
    pub generations: Vec<Tried>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub limits: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    pub dir: String,
}

impl BisectReport {
    fn fill(&mut self, search: &Search) {
        self.failure = match &search.target {
            Some(Target::Like(what)) => Some(what.clone()),
            Some(Target::Any) | None => None,
        };
        self.good_after = search.needed();
        self.generations.clone_from(&search.tried);
        let all = search.tried.iter();
        self.attempts = all.map(|t| t.counted() + t.not_done).sum();
    }

    /// 0: found. 1: the attempts do not say which one it is. 2: they could
    /// not be done.
    pub fn exit_code(&self) -> i32 {
        match self.outcome {
            Some(Outcome::Found) => 0,
            Some(Outcome::NotDone | Outcome::OutOfTime) | None => 2,
            Some(_) => 1,
        }
    }

    fn named(&self, id: &str) -> String {
        let Some(t) = self.generations.iter().find(|t| t.generation == id) else {
            return id.into();
        };
        let made = instances::format_timestamp_utc(t.created_ms);
        let source = t.source.as_ref().map(|s| format!(", {}", commit(s)));
        format!("{id}, made {made}{}", source.unwrap_or_default())
    }

    pub fn text(&self) -> String {
        let mut out = format!(
            "{}  {} generations, {} attempts\n",
            self.case,
            self.generations.len(),
            self.attempts
        );
        if let Some(failure) = &self.failure {
            out.push_str(&format!("Failure:    {failure}\n"));
        }
        if let (Some(good), Some(bad)) = (&self.last_good, &self.first_bad) {
            out.push_str(&format!("First bad:  {}\n", self.named(bad)));
            out.push_str(&format!("Last good:  {}\n", self.named(good)));
        }
        if let Some(changes) = &self.changes {
            for line in changes.lines() {
                out.push_str(&format!("  {line}\n"));
            }
        }
        if let Some(why) = &self.why {
            out.push_str(&format!("Not found:  {why}\n"));
        }
        for id in &self.candidates {
            out.push_str(&format!("  Candidate: {}\n", self.named(id)));
        }
        let rows = self.generations.iter().map(|t| {
            [
                t.generation.clone(),
                instances::format_timestamp_utc(t.created_ms),
                t.source.as_ref().map_or_else(|| "-".into(), commit),
                t.result.text().into(),
                t.failed.to_string(),
                t.passed.to_string(),
                t.other.to_string(),
                t.not_done.to_string(),
            ]
        });
        out.push_str(&state::table(
            [
                "GENERATION",
                "MADE",
                "COMMIT",
                "RESULT",
                "FAILED",
                "PASSED",
                "OTHER",
                "NOT DONE",
            ],
            rows.collect(),
        ));
        out.push_str(&format!(
            "A good one had to go well {} times.\n",
            self.good_after
        ));
        for t in &self.generations {
            if let (Finding::Unknown, Some(why)) = (t.result, &t.why) {
                out.push_str(&format!("{}: {why}\n", t.generation));
            }
        }
        for (title, lines) in [("Limits:", &self.limits), ("Warnings:", &self.warnings)] {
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

fn commit(source: &Source) -> String {
    let short: String = source.commit.chars().take(12).collect();
    let more = if source.dirty { " with changes" } else { "" };
    format!("{short}{more}")
}

/// The case with the generation of each attempt, in the running agent.
struct Live<'a> {
    port: u16,
    case: &'a str,
    run: &'a RunOptions,
    /// Nobody can delete them while they are here.
    generations: &'a [Generation],
    each: Vec<Option<(Ready, RepeatReport)>>,
    /// What the original files of the app were like at the start.
    limits: Vec<String>,
    started: Instant,
    dir: &'a Path,
    report: &'a mut BisectReport,
    progress: &'a mut dyn FnMut(&str),
}

impl Live<'_> {
    fn ready(&self, at: usize) -> Result<(Ready, RepeatReport)> {
        let id = &self.generations[at].info.id;
        let run = RunOptions {
            generation: Some(id.clone()),
            ..self.run.clone()
        };
        let ready = Ready::new(self.case, &run)?;
        ensure!(
            ready.limits() == self.limits,
            "The files of the app changed meanwhile"
        );
        let dir = self.dir.join(format!("{:02}-{id}", at + 1));
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("Could not create {}", dir.display()))?;
        let out = RepeatReport::new(&ready, &RepeatOptions::default(), &dir);
        Ok((ready, out))
    }

    fn once_more(&mut self, at: usize) -> Result<Attempt> {
        if self.each[at].is_none() {
            self.each[at] = Some(self.ready(at)?);
        }
        let (ready, out) = self.each[at].as_mut().context("It was just made")?;
        out.asked = out.done as u32 + 1;
        let opts = RepeatOptions {
            times: out.asked,
            max_setup_failures: 0,
            ..Default::default()
        };
        let dir = PathBuf::from(&out.dir);
        let mut stage = repeat::Live {
            port: self.port,
            ready,
            run: self.run,
            started: self.started,
            dir: &dir,
            progress: &mut |_| {},
        };
        repeat::attempts(&mut stage, &opts, out);
        repeat::note(&mut self.report.warnings, &out.warnings);
        out.attempts.last().cloned().context("Nothing was done")
    }
}

impl Lab for Live<'_> {
    fn attempt(&mut self, at: usize) -> Attempt {
        let began = self.started.elapsed();
        self.once_more(at).unwrap_or_else(|e| Attempt {
            attempt: 0,
            class: Class::SetupFailed,
            signature: Some(e.to_string()),
            verdict: Verdict::Inconclusive,
            why: format!("{e:#}"),
            step: None,
            run_id: None,
            took_ms: (self.started.elapsed() - began).as_millis() as u64,
            report: None,
        })
    }

    fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    fn tell(&mut self, search: &Search, at: usize, last: &Attempt) {
        self.report.fill(search);
        for (t, each) in self.report.generations.iter_mut().zip(&self.each) {
            t.dir = each.as_ref().map(|(_, out)| out.dir.clone());
        }
        if let Err(e) = write(&self.dir.join(REPORT_FILE), &self.report) {
            repeat::note(&mut self.report.warnings, &[format!("{e:#}")]);
        }
        let t = &search.tried[at];
        let how = match &last.signature {
            Some(what) => format!("{}  {what}", last.class.text()),
            None => last.class.text().into(),
        };
        let known = match search.result(at) {
            Finding::Untested => String::new(),
            found => format!("  ({})", found.text()),
        };
        (self.progress)(&format!("{}  {how}{known}", t.generation));
    }
}

/// The generations to look at, the oldest first. `notes` gets what there is to
/// know about the ones that came from another computer: nobody knows here when
/// those were made.
fn between(good: &Info, bad: &Info, all: Vec<Info>, notes: &mut Vec<String>) -> Result<Vec<Info>> {
    ensure!(
        good.id != bad.id,
        "The good generation and the bad one are the same: {}",
        good.id
    );
    let place = |wanted: &Info| all.iter().position(|i| i.id == wanted.id);
    let (from, to) = (place(good), place(bad));
    let (from, to) = from
        .zip(to)
        .context("A generation was deleted meanwhile: try again")?;
    ensure!(
        from < to,
        "{} was made after {}, so vink does not know which ones are between them. Name them with --among, the oldest first",
        good.id,
        bad.id
    );
    let mut out: Vec<Info> = all.into_iter().take(to + 1).skip(from).collect();
    out.retain(|i| {
        let end = i.id == good.id || i.id == bad.id;
        if !i.built_here() {
            notes.push(if end {
                format!("{} was not built here, so the ones between were chosen by when it came. If that is not right, name them with --among", i.id)
            } else {
                format!("{} was left out: it was not built here. Name it with --among to try it too", i.id)
            });
        }
        end || i.built_here()
    });
    Ok(out)
}

/// `vink bisect`. `progress` gets a line after each attempt.
pub fn bisect(
    port: u16,
    case: &str,
    opts: &BisectOptions,
    progress: &mut dyn FnMut(&str),
) -> Result<BisectReport> {
    ensure!(
        opts.times > 0 && opts.max_setup_failures > 0,
        "There is nothing to do 0 times"
    );
    ensure!(
        opts.max_times >= opts.times,
        "--max-times has to be at least --times"
    );
    ensure!(
        !opts.run.keep_open,
        "An attempt cannot leave the app open: the next one starts it again"
    );
    // What is wrong before the first attempt is an error, not a result.
    let run = RunOptions {
        generation: opts.bad.clone(),
        ..opts.run.clone()
    };
    let ready = Ready::new(case, &run)?;
    let package = ready.package();
    ensure!(
        ready.starts_anew()?,
        "The app has no files of its own to put a generation in: the profile needs [instances] folders, and the run of the case an instance"
    );
    let prof = ready.profile();
    let bad = ready
        .generation()
        .context("The case has no generation: say which one fails with --bad")?;
    let open = |spec: &str| generation::find_for(prof, spec);
    let (good, bad) = (open(&opts.good)?, open(bad)?);
    let mut warnings = Vec::new();
    let generations: Vec<Generation> = if opts.among.is_empty() {
        let all = between(
            &good.info,
            &bad.info,
            generation::by_age(prof)?,
            &mut warnings,
        )?;
        all.iter().map(|i| open(&i.id)).collect::<Result<_>>()?
    } else {
        ensure!(
            good.info.id != bad.info.id,
            "The good generation and the bad one are the same: {}",
            good.info.id
        );
        let mut all = vec![good];
        for spec in &opts.among {
            let one = open(spec)?;
            if all.iter().all(|g| g.info.id != one.info.id) && one.info.id != bad.info.id {
                all.push(one);
            }
        }
        all.push(bad);
        all
    };
    let target = if opts.any_failure {
        Some(Target::Any)
    } else {
        let failure = package.case.outcome.failure();
        failure.map(|f| Target::Like(likeness(&f).into()))
    };
    let root = match &opts.out_dir {
        Some(dir) => dir.clone(),
        None => std::env::temp_dir().join("vink").join("bisect"),
    };
    let dir = crate::shadow::evidence::new_folder(&root, "bisect")?;
    let mut search = Search {
        opts,
        target,
        tried: generations.iter().map(|g| Tried::of(&g.info)).collect(),
        blocked: None,
    };
    // Those of the case with this app, whatever the generation.
    let limits = ready.limits().to_vec();
    let mut report = BisectReport {
        case: package.id.clone(),
        failure: None,
        outcome: None,
        why: None,
        last_good: None,
        first_bad: None,
        changes: None,
        candidates: Vec::new(),
        good_after: opts.times as usize,
        attempts: 0,
        generations: Vec::new(),
        limits: limits.clone(),
        warnings,
        dir: dir.display().to_string(),
    };
    report.fill(&search);
    let mut lab = Live {
        port,
        case: &package.id,
        run: &opts.run,
        generations: &generations,
        each: generations.iter().map(|_| None).collect(),
        limits,
        started: Instant::now(),
        dir: &dir,
        report: &mut report,
        progress,
    };
    let found = search.find(&mut lab);
    match found {
        Ok((good, bad)) => {
            report.outcome = Some(Outcome::Found);
            report.last_good = Some(generations[good].info.id.clone());
            report.first_bad = Some(generations[bad].info.id.clone());
            report.changes = Some(generations[good].changes_to(&generations[bad]));
        }
        Err((outcome, why)) => {
            report.outcome = Some(outcome);
            report.why = Some(why);
            report.candidates = search.candidates();
        }
    }
    if let Err(e) = write(&dir.join(REPORT_FILE), &report) {
        repeat::note(&mut report.warnings, &[format!("{e:#}")]);
    }
    Ok(report)
}

#[cfg(test)]
#[path = "bisect_tests.rs"]
mod tests;
