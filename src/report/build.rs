//! Puts a report together, and says in words what its runs mean.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;

use super::evidence::{self, Gallery};
use super::results::{self, Bench, Found, Repeated};
use super::{About, Crash, FORMAT, Options, Report, Run, State, Step, Stop, Went};
use crate::case::{self, Opened, Outcome, RunReport, Verdict};
use crate::history::RunResult;
use crate::instances::format_timestamp_utc;
use crate::recorder::Recorded;

/// Nothing here depends on when it is made: the same case and results give
/// the same report.
pub fn build(opened: &mut Opened, opts: &Options) -> Result<Report> {
    let view = opened.view();
    let places = opened.places()?;
    let case = opened.package.case.clone();
    let recorded = opened.package.recorded.clone();

    let mut gallery = Gallery::new(opts.no_pictures);
    let mut missing = Vec::new();
    let texts = evidence::of_case(opened, &places, &mut gallery, &mut missing)?;

    let generation = view.generation.as_ref().map(|b| b.id.clone());
    let mut runs = vec![Run {
        generation: generation.clone(),
        ..original(&case.outcome, &recorded, case.started_ms)
    }];
    let mut went = Vec::new();
    let mut repeated = Vec::new();
    let mut comparisons = Vec::new();
    let mut measured = Vec::new();
    let mut numbers = Vec::new();
    let mut names = BTreeSet::new();
    for path in &opts.with {
        let name = name_for(path, &mut names);
        let of_this_case = |case: &String| {
            ensure!(
                *case == view.id,
                "{} is a result of the case {case}, and this is {}",
                path.display(),
                view.id
            );
            Ok(())
        };
        match results::read(path, &places)? {
            Found::Case(result) => {
                of_this_case(&result.case)?;
                let (run, steps) = again(name, &case.outcome, &result, recorded.len())?;
                runs.push(run);
                went.push(steps);
            }
            Found::Repeat(mut result) => {
                of_this_case(&result.case)?;
                // Those of the case are told once.
                result.limits.retain(|limit| !view.limits.contains(limit));
                repeated.push(Repeated::of(name, *result));
            }
            Found::Shadow(mut shadow) => {
                shadow.name = name;
                let folder = path.parent().unwrap_or(Path::new(""));
                evidence::of_shadow(&shadow, folder, &mut gallery, &mut missing);
                comparisons.push(*shadow);
            }
            Found::Bench(mut bench, values) => {
                bench.name = name;
                measured.push(*bench);
                numbers.push(values);
            }
        }
    }

    let steps = std::iter::zip(view.steps.clone(), &recorded).enumerate();
    let steps = steps.map(|(i, (step, rec))| Step {
        step,
        recorded_ms: rec.t_ms,
        went: went.iter().map(|w: &Vec<Went>| w[i].clone()).collect(),
    });
    let mut report = Report {
        format: FORMAT,
        made_with: concat!("vink ", env!("CARGO_PKG_VERSION")).into(),
        headline: String::new(),
        case: About {
            started: format_timestamp_utc(view.started_ms),
            began_with: view.start_text(),
            generation,
            id: view.id,
            app: view.app,
            environment: view.environment,
            vink_version: view.vink_version,
            needs: view.needs,
        },
        runs,
        results_part: None,
        steps: steps.collect(),
        repeated,
        comparisons,
        performance: results::side_by_side(&numbers),
        measured,
        pictures: gallery.pictures,
        texts,
        missing: Vec::new(),
        limits: view.limits,
    };
    report.headline = headline(&report);
    report.results_part = where_they_part(&report);
    report.missing = not_known(&report, &case.outcome, &view.left_out);
    report.missing.append(&mut missing);
    report.missing.append(&mut gallery.refused);
    let more = limits(&report);
    report.limits.extend(more);
    Ok(report)
}

/// What a result is called: its file, which the person named.
fn name_for(path: &Path, taken: &mut BTreeSet<String>) -> String {
    let mut stem = path.file_stem().unwrap_or_default();
    // `vink shadow` and `vink repeat` give each result a folder of its own.
    if stem == "report" || stem == "summary" {
        stem = path.parent().and_then(Path::file_name).unwrap_or(stem);
    }
    let stem = stem.to_string_lossy();
    let mut name = stem.to_string();
    let mut n = 1;
    while !taken.insert(name.clone()) {
        n += 1;
        name = format!("{stem} ({n})");
    }
    name
}

fn original(outcome: &Outcome, recorded: &[Recorded], started_ms: u64) -> Run {
    let failed = outcome.failure().is_some();
    let crash = outcome.crash.as_ref();
    Run {
        name: "Original run".into(),
        state: if failed { State::Fails } else { State::Clean },
        says: if failed {
            "This is the failure that the case is about".into()
        } else {
            "It did not fail: the case is about what its steps check".into()
        },
        verdict: None,
        why: None,
        ended: outcome.text(),
        crash: crash.map(Crash::from),
        ran_ms: outcome.ran_ms,
        generation: None,
        stopped_at: None,
        crashed_after: crash
            .and_then(|c| last_step_before(recorded, c.at_ms.checked_sub(started_ms)?)),
        differences: Vec::new(),
        notes: outcome.note.clone().into_iter().collect(),
    }
}

/// The last step sent within `ms` of the start of the app. `None` when the
/// recording leaves room for doubt: the app started at some moment of the
/// step that launched it, and with two launches nobody knows which one it was.
pub fn last_step_before(recorded: &[Recorded], ms: u64) -> Option<usize> {
    let mut launches = recorded.iter().filter(|r| r.started.is_some());
    let (launch, None) = (launches.next()?, launches.next()) else {
        return None;
    };
    let sent_by = |start: u64| {
        let until = start.saturating_add(ms);
        recorded.iter().rposition(|r| r.t_ms <= until)
    };
    let earliest = sent_by(launch.t_ms)?;
    let latest = sent_by(launch.t_ms.saturating_add(launch.took_ms?))?;
    (earliest == latest).then_some(earliest + 1)
}

/// A result of `vink case run`, and how each of the `count` steps went.
fn again(
    name: String,
    was: &Outcome,
    result: &RunReport,
    count: usize,
) -> Result<(Run, Vec<Went>)> {
    #[derive(Deserialize)]
    struct Did {
        step: usize,
        ok: bool,
        took_ms: Option<u64>,
        note: Option<String>,
    }
    let part = |part: &str| result.replay.get(part).cloned().unwrap_or(Value::Null);
    let damaged = || format!("The steps of {name} are damaged");
    let did: Vec<Did> = serde_json::from_value(part("steps")).with_context(damaged)?;
    let stopped_at: Option<Stop> =
        serde_json::from_value(part("deviation")).with_context(damaged)?;
    let mut went = vec![
        Went {
            ok: None,
            took_ms: None,
            note: None,
        };
        count
    ];
    for did in did {
        let of = did.step.checked_sub(1).and_then(|i| went.get_mut(i));
        *of.with_context(damaged)? = Went {
            ok: Some(did.ok),
            took_ms: did.took_ms,
            note: did.note,
        };
    }
    let (state, says) = meaning(was, result, stopped_at.as_ref());
    let run = Run {
        name,
        state,
        says,
        verdict: Some(result.verdict),
        why: Some(result.why.clone()),
        ended: result.found.text(),
        crash: result.found.crash.as_ref().map(Crash::from),
        ran_ms: result.found.ran_ms,
        generation: result.generation.clone(),
        stopped_at,
        crashed_after: None,
        differences: result.differences.clone(),
        notes: [&result.limits[..], &result.warnings].concat(),
    };
    Ok((run, went))
}

/// What a result says about the failure of the case. `vink case run` only
/// says whether it ended the same: a fix and another failure are both
/// `different` for it.
pub fn meaning(was: &Outcome, now: &RunReport, stop: Option<&Stop>) -> (State, String) {
    let (failed, found) = (was.failure().is_some(), &now.found);
    let crashed = found.crash.is_some() || found.result == Some(RunResult::Crashed);
    let says = |state, text: &str| (state, text.to_string());
    if now.verdict == Verdict::Same {
        return if failed {
            says(State::Fails, "The same failure happens")
        } else {
            says(State::Clean, "It goes as the original run")
        };
    }
    if crashed && failed {
        return says(State::Fails, "It fails in another way: it crashes");
    }
    if crashed {
        return says(State::Fails, "It crashes, and the original run did not");
    }
    if found.hung {
        return says(State::Fails, "It stops responding");
    }
    if found.failure().is_some() {
        return says(State::Fails, "It ends with an error, in another way");
    }
    if now.verdict == Verdict::Inconclusive {
        return says(
            State::Unknown,
            "The steps could not be done, so this says nothing about the app",
        );
    }
    if let Some(stop) = stop {
        let first = if failed {
            "The original failure does not show, but"
        } else {
            "Not as the original run:"
        };
        let text = format!("{first} step {} does not go as recorded", stop.step);
        return (State::Other, text);
    }
    match found.result {
        Some(RunResult::Killed | RunResult::Unknown) => says(
            State::Unknown,
            "Every step went as recorded, and nobody saw how the app ended",
        ),
        // Still open, closed by vink, or closed by itself without an error.
        _ if failed => says(
            State::Clean,
            "The failure does not happen: every step went as recorded",
        ),
        _ => (
            State::Other,
            format!("Every step went as recorded, but the app {}", found.text()),
        ),
    }
}

/// The answer in one or two sentences.
fn headline(report: &Report) -> String {
    let failed = report.runs[0].state == State::Fails;
    let clean = if failed {
        "does not fail in"
    } else {
        "goes as recorded in"
    };
    let mut parts = Vec::new();
    for (state, says) in [
        (State::Fails, "fails in"),
        (State::Other, "goes another way in"),
        (State::Unknown, "cannot be judged in"),
        (State::Clean, clean),
    ] {
        let of = report.results().iter().filter(|r| r.state == state);
        let mut names: Vec<String> = of.map(|r| r.name.clone()).collect();
        let of = report.repeated.iter().filter(|r| r.state == state);
        names.extend(of.map(Repeated::title));
        if !names.is_empty() {
            parts.push(format!("{says} {}", names.join(" and ")));
        }
    }
    if parts.is_empty() {
        parts.push(report.runs[0].ended.clone());
    }
    let mut out = format!("{} {}", report.case.app, parts.join(", and "));
    for shadow in &report.comparisons {
        out.push_str(&format!(". {}: {}", shadow.name, shadow.says()));
    }
    out
}

/// Where two or more results stop going the same way.
fn where_they_part(report: &Report) -> Option<String> {
    let [first, others @ ..] = report.results() else {
        return None;
    };
    if others.is_empty() {
        return None;
    }
    let apart = |s: &&Step| s.went.iter().any(|w| w.ok != s.went[0].ok);
    Some(match report.steps.iter().find(apart) {
        Some(s) => format!("The results part at step {}: {}", s.step.step, s.step.does),
        None if others.iter().any(|r| r.ended != first.ended) => {
            "Every step went the same way in all the results. They part in how the app ended".into()
        }
        None => "The results do not part: every step and the end are the same".into(),
    })
}

/// What would help, and is not here. `left_out` is what the case says.
fn not_known(report: &Report, outcome: &Outcome, left_out: &[String]) -> Vec<String> {
    let left = left_out.iter().map(|w| format!("Not in the case: {w}"));
    let mut out: Vec<String> = left.collect();
    let said = |what: &str| left_out.iter().any(|l| l.contains(what));
    let has = |name: &str| report.texts.iter().any(|t| t.name.starts_with(name));
    let crashed = outcome.crash.is_some();
    let results = !report.results().is_empty();
    for (lacks, what) in [
        (
            !results && report.repeated.is_empty(),
            "Whether it still happens: there is no result of `vink case run` or `vink repeat` here",
        ),
        (
            report.measured.is_empty(),
            "Frame times, FPS and VRAM: a case does not have them, and there is no result of `vink bench` here",
        ),
        (
            crashed && !outcome.knows_the_place(),
            "Where in the app the crash was: the profile did not have `crash_monitor = true`",
        ),
        (
            crashed && report.runs[0].crashed_after.is_none(),
            "After which step the original crash came: the times in the case do not settle it",
        ),
        (
            outcome.result.is_none(),
            "How the original run ended: it was still running when the case was made",
        ),
        (
            outcome.result == Some(RunResult::Unknown),
            "How the original run ended: nobody saw it",
        ),
        (
            report.case.generation.is_none(),
            "Which build the original run was exactly: it had no generation",
        ),
        (
            !has(case::OUTPUT) && !said("--include output"),
            "What the app printed in the original run: it was not kept",
        ),
        (
            !has(case::LOGS) && !said("--include logs"),
            "Logs of the original run: the case has none",
        ),
        (
            results,
            "Pictures, output and logs of the results: `vink case run` does not keep them",
        ),
    ] {
        if lacks {
            out.push(what.into());
        }
    }
    out
}

/// What the results cannot tell.
fn limits(report: &Report) -> Vec<String> {
    let mut out = Vec::new();
    if !report.results().is_empty() {
        out.push("Each result is one run. A failure that depends on timing may stay away once, also without a fix".into());
    }
    if report.repeated.iter().any(|r| r.state == State::Clean) {
        out.push("A failure that came in no attempt may still come in another one. The more attempts, the less likely that is".into());
    }
    if !report.comparisons.is_empty() {
        out.push("vink does not know whether a comparison of two copies used the steps and the builds of this case".into());
    }
    let measured = &report.measured;
    if !measured.is_empty() {
        out.push("The performance was measured in runs of its own, and vink does not know of which build. The name of each one is all there is to tell".into());
    }
    for bench in measured {
        if let Some(of) = bench.profile.as_ref().filter(|p| **p != report.case.app) {
            let (name, app) = (&bench.name, &report.case.app);
            out.push(format!("{name} measured {of}, and the case is about {app}"));
        }
        if bench.ended_early {
            out.push(format!(
                "{} ended before its time, because the app did",
                bench.name
            ));
        }
    }
    let source = |b: &Bench| b.timing_source.clone();
    if measured.iter().any(|b| source(b) != source(&measured[0])) {
        out.push("The frame times come from different sources, so their difference may not be one of the app".into());
    }
    out
}
