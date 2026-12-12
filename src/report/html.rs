//! The page of a report. It loads nothing and runs nothing: no scripts, and
//! a policy that forbids whatever somebody could smuggle in.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use sha2::{Digest, Sha256};

use super::evidence::Picture;
use super::results::{Repeated, Shadow, after};
use super::{Report, State, Step, Went};
use crate::base64;
use crate::bench::round2;
use crate::case::{Class, OTHER_FILES, plain};
use crate::instances::format_bytes;

/// With the line ends that a browser sees: the policy names its hash, and a
/// checkout may have others.
static STYLE: LazyLock<String> = LazyLock::new(|| include_str!("report.css").replace('\r', ""));

/// Markup being written. `raw` only takes what is written in this file, so
/// everything else has to go through `text`.
#[derive(Default)]
struct Page(String);

impl Page {
    fn raw(&mut self, markup: &'static str) -> &mut Self {
        self.0.push_str(markup);
        self
    }

    /// Any text, as text: on one line, with nothing that a browser would take
    /// for markup, and with what would hide or reorder it written out.
    fn text(&mut self, text: &str) -> &mut Self {
        for c in plain(text).chars() {
            match c {
                '&' => self.0.push_str("&amp;"),
                '<' => self.0.push_str("&lt;"),
                '>' => self.0.push_str("&gt;"),
                '"' => self.0.push_str("&quot;"),
                '\'' => self.0.push_str("&#39;"),
                c => self.0.push(c),
            }
        }
        self
    }

    /// The same, with its lines and tabs.
    fn lines(&mut self, text: &str) -> &mut Self {
        for line in text.lines() {
            for (i, part) in line.split('\t').enumerate() {
                self.raw(if i > 0 { "\t" } else { "" }).text(part);
            }
            self.raw("\n");
        }
        self
    }

    fn p(&mut self, text: &str) -> &mut Self {
        self.raw("<p>").text(text).raw("</p>\n")
    }

    fn fact(&mut self, name: &str, value: &str) -> &mut Self {
        self.raw("<dt>").text(name).raw("</dt><dd>").text(value);
        self.raw("</dd>\n")
    }

    fn list(&mut self, items: &[String]) -> &mut Self {
        self.raw("<ul>\n");
        for item in items {
            self.raw("<li>").text(item).raw("</li>\n");
        }
        self.raw("</ul>\n")
    }

    fn step_link(&mut self, step: &Step) -> &mut Self {
        let number = step.step.step.to_string();
        self.raw("<a href=\"#step-").text(&number).raw("\">step ");
        self.text(&number).raw("</a>, <code>");
        self.text(&step.step.does).raw("</code>")
    }

    fn figure(&mut self, picture: &Picture) -> &mut Self {
        let of = picture.comparison.as_ref().map(|c| format!("{c}: "));
        let says = format!("{}{}", of.unwrap_or_default(), picture.what);
        self.raw("<figure><img alt=\"").text(&says);
        self.raw("\" width=\"").text(&picture.width.to_string());
        self.raw("\" height=\"").text(&picture.height.to_string());
        self.raw("\" src=\"").text(&picture.data);
        self.raw("\"><figcaption>").text(&says).raw(" <small>");
        self.text(&picture.name)
            .raw("</small></figcaption></figure>\n")
    }
}

/// The parts of the page that depend on what came before.
struct Writer<'a> {
    page: Page,
    report: &'a Report,
    /// Pictures that are already in the page: each one goes in once.
    shown: BTreeSet<usize>,
}

pub fn page(report: &Report) -> String {
    let mut w = Writer {
        page: Page::default(),
        report,
        shown: BTreeSet::new(),
    };
    w.head();
    w.verdict();
    w.difference();
    w.repeated();
    w.steps();
    w.evidence();
    w.the_rest();
    w.page.0
}

fn time(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else {
        format!("{:.1} s", ms as f64 / 1000.0)
    }
}

/// A state as its CSS class, and in words: color is not the only sign.
fn mark(state: State, failed: bool) -> (&'static str, &'static str) {
    match state {
        State::Fails => ("fails", "Fails"),
        State::Other => ("other", "Another result"),
        State::Unknown => ("unknown", "Does not tell"),
        State::Clean if failed => ("clean", "Does not fail"),
        State::Clean => ("clean", "As recorded"),
    }
}

impl Writer<'_> {
    fn head(&mut self) {
        let hash = base64::encode(&Sha256::digest(STYLE.as_bytes()));
        let p = &mut self.page;
        p.raw("<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n");
        p.raw("<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src data:; base-uri 'none'; form-action 'none'; style-src 'sha256-");
        p.text(&hash).raw("'\">\n");
        p.raw("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n");
        p.raw("<meta name=\"color-scheme\" content=\"light dark\">\n");
        p.raw("<meta name=\"referrer\" content=\"no-referrer\">\n<title>");
        p.text(&self.report.headline).raw("</title>\n<style>");
        p.raw(&STYLE).raw("</style>\n</head>\n<body>\n<main>\n");
    }

    fn verdict(&mut self) {
        let report = self.report;
        let failed = report.runs[0].state == State::Fails;
        let p = &mut self.page;
        p.raw("<header><p class=\"of\">Report of the case ");
        p.text(&report.case.id).raw("</p>\n<h1>");
        p.text(&report.headline)
            .raw("</h1></header>\n<div class=\"runs\">\n");
        for (i, run) in report.runs.iter().enumerate() {
            let (class, word) = mark(run.state, failed);
            let word = if i == 0 && !failed {
                "Did not fail"
            } else {
                word
            };
            p.raw("<section class=\"run ").raw(class);
            p.raw("\"><h2>").text(&run.name);
            p.raw("</h2>\n<p class=\"mark\">").raw(word).raw("</p>\n");
            p.p(&run.says).raw("<dl>\n");
            p.fact("The app", &run.ended);
            let step = run.stopped_at.as_ref().map(|s| s.step);
            if let Some(step) = step {
                p.fact("First step that failed", &step.to_string());
            } else if i > 0 {
                p.fact("First step that failed", "None");
            }
            let other = run.notes.iter().any(|n| n.starts_with(OTHER_FILES));
            let build = match &run.generation {
                Some(generation) => generation,
                None if i == 0 => "Not known: it had no generation",
                None if other => "Another one: see what to keep in mind",
                None => "The same as the original run",
            };
            p.fact("Build", build);
            if let Some(ms) = run.ran_ms {
                p.fact("It ran for", &time(ms));
            }
            p.raw("</dl></section>\n");
        }
        for repeated in &report.repeated {
            let (class, word) = mark(repeated.state, failed);
            let result = &repeated.result;
            p.raw("<section class=\"run ").raw(class);
            p.raw("\"><h2>").text(&repeated.name);
            p.raw("</h2>\n<p class=\"mark\">").raw(word).raw("</p>\n");
            p.p(&repeated.says).raw("<dl>\n");
            let same = format!("{} of {}", result.same, result.counted);
            p.fact("Ended as the original run", &same);
            let build = match &result.generation {
                Some(_) if result.generation == report.case.generation => {
                    "The same as the original run"
                }
                Some(generation) => generation,
                None => "Not known: it had no generation",
            };
            p.fact("Build", build).raw("</dl></section>\n");
        }
        p.raw("</div>\n");
    }

    fn step(&self, number: usize) -> Option<&Step> {
        self.report.steps.get(number.checked_sub(1)?)
    }

    /// Puts in the pictures that `wanted` says and are not there yet.
    fn pictures(&mut self, wanted: impl Fn(&Picture) -> bool) {
        let all = self.report.pictures.iter().enumerate();
        let new: Vec<(usize, &Picture)> = all
            .filter(|(i, p)| wanted(p) && !self.shown.contains(i))
            .collect();
        if new.is_empty() {
            return;
        }
        self.page.raw("<div class=\"pictures\">\n");
        for (i, picture) in new {
            self.page.figure(picture);
            self.shown.insert(i);
        }
        self.page.raw("</div>\n");
    }

    /// The first thing that went wrong in each run.
    fn difference(&mut self) {
        let report = self.report;
        self.page.raw("<h2>The first difference</h2>\n");
        if let Some(part) = &report.results_part {
            self.page.raw("<p class=\"part\">").text(part).raw("</p>\n");
        }
        for run in &report.runs {
            self.page.raw("<h3>").text(&run.name).raw("</h3>\n");
            if let Some(stop) = &run.stopped_at {
                self.page.raw("<p>It did not go as recorded at ");
                match self.step(stop.step).cloned() {
                    Some(step) => self.page.step_link(&step),
                    None => self.page.text(&format!("step {}", stop.step)),
                };
                self.page.raw(".</p>\n<dl>\n");
                self.page.fact("Expected", &stop.expected);
                self.page.fact("Found", &stop.found);
                if let Some(hint) = &stop.hint {
                    self.page.fact("If the test is wrong", hint);
                }
                self.page.raw("</dl>\n");
            } else if run.verdict.is_some() {
                self.page.p("Every step went as recorded.");
            }
            if let Some(step) = run.crashed_after.and_then(|n| self.step(n)).cloned() {
                self.page.raw("<p>vink saw the crash after ");
                self.page.step_link(&step).raw(".</p>\n");
            }
            self.page.p(&format!("The app {}.", run.ended));
            match &run.stopped_at {
                Some(stop) => self.pictures(|p| p.steps.contains(&stop.step)),
                None if run.verdict.is_none() => {
                    self.pictures(|p| p.comparison.is_none() && p.steps.is_empty());
                }
                None => {}
            }
        }
        for shadow in &report.comparisons {
            self.comparison(shadow);
        }
    }

    /// How each attempt of a repeated case went.
    fn repeated(&mut self) {
        let p = &mut self.page;
        for Repeated {
            name, says, result, ..
        } in &self.report.repeated
        {
            p.raw("<h2>The attempts of ").text(name).raw("</h2>\n");
            p.p(&format!("{says}."));
            let share = |rate: Option<f64>| {
                rate.map_or_else(String::new, |r| format!(" ({:.0}%)", r * 100.0))
            };
            p.raw("<dl>\n");
            let asked = format!("{} of {} that were asked for", result.done, result.asked);
            p.fact("Attempts", &asked);
            for (class, count) in result.classes.iter().filter(|(_, n)| **n > 0) {
                let rate = match class {
                    Class::SetupFailed => " (not the app's fault, so not in the shares)".into(),
                    _ => share(Some(*count as f64 / result.counted.max(1) as f64)),
                };
                p.fact(class.text(), &format!("{count}{rate}"));
            }
            p.raw("</dl>\n");
            if !result.failures.is_empty() {
                p.raw("<div class=\"wide\" tabindex=\"0\" role=\"region\" aria-label=\"What went wrong\"><table>\n<thead><tr><th scope=\"col\">What went wrong</th><th scope=\"col\">How often</th><th scope=\"col\">Attempts</th><th scope=\"col\">The first time</th></tr></thead>\n<tbody>\n");
                for f in &result.failures {
                    p.raw("<tr><th scope=\"row\">").text(f.class.text());
                    p.raw(": <code>").text(&f.signature).raw("</code>");
                    if f.of_the_case {
                        p.raw("<br><strong>As in the original run</strong>");
                    }
                    let list: Vec<String> = f.attempts.iter().map(u32::to_string).collect();
                    p.raw("</th><td>");
                    p.text(&format!("{}{}", f.count, share(f.rate)));
                    p.raw("</td><td>").text(&list.join(", "));
                    p.raw("</td><td>").text(&f.why).raw("</td></tr>\n");
                }
                p.raw("</tbody></table></div>\n");
            }
            p.raw("<details><summary>Every attempt of ").text(name);
            p.raw("</summary>\n<div class=\"wide\" tabindex=\"0\" role=\"region\" aria-label=\"Attempts\"><table>\n<thead><tr><th scope=\"col\">Attempt</th><th scope=\"col\">How it went</th><th scope=\"col\">Why</th><th scope=\"col\">It took</th><th scope=\"col\">Run</th></tr></thead>\n<tbody>\n");
            for a in &result.attempts {
                p.raw("<tr><th scope=\"row\">").text(&a.attempt.to_string());
                p.raw("</th><td>").text(a.class.text());
                p.raw("</td><td>").text(&a.why);
                p.raw("</td><td>").text(&time(a.took_ms));
                p.raw("</td><td>").text(a.run_id.as_deref().unwrap_or("-"));
                p.raw("</td></tr>\n");
            }
            p.raw("</tbody></table></div></details>\n");
            for (title, items) in [
                ("Its computer was not the same", &result.differences),
                ("Notes of the attempts", &result.warnings),
                ("Limits", &result.limits),
            ] {
                if !items.is_empty() {
                    p.raw("<h3>").raw(title).raw("</h3>\n").list(items);
                }
            }
        }
    }

    fn comparison(&mut self, shadow: &Shadow) {
        let p = &mut self.page;
        p.raw("<h3>").text(&shadow.name);
        p.raw(": two copies at once</h3>\n<p>In ")
            .text(&shadow.name);
        p.raw(" ").text(&shadow.says()).raw(".</p>\n<dl>\n");
        for (name, copy) in [("Copy a", &shadow.copies.a), ("Copy b", &shadow.copies.b)] {
            let label = copy.label.as_deref().unwrap_or("no name");
            p.fact(name, &format!("{label} (run {})", copy.run_id));
        }
        if let Some(d) = &shadow.difference {
            let does = d.does.as_ref().map(|does| format!(": {does}"));
            let step = format!("{}{}", after(d.step), does.unwrap_or_default());
            p.fact("It shows", &step);
            if let Some(last) = d.last_equal_step {
                p.fact("The same until", &after(last));
            }
            p.fact("What differs", &format!("{} ({})", d.what, d.kind));
            p.fact("In a", &d.a).fact("In b", &d.b);
            if let Some(ratio) = d.changed_ratio {
                p.fact("Of the picture", &format!("{:.2}%", ratio * 100.0));
            }
        }
        if let Some(n) = &shadow.not_comparable {
            p.fact("When", &after(n.step));
            p.fact("Why", &format!("{} ({})", n.message, n.reason));
        }
        p.raw("</dl>\n");
        self.pictures(|p| p.comparison.as_ref() == Some(&shadow.name));
        let p = &mut self.page;
        let count = shadow.equal_checkpoints.map(|n| n.to_string());
        p.raw("<details><summary>Every comparison of ")
            .text(&shadow.name);
        p.raw("</summary>\n<p>The same at ");
        p.text(count.as_deref().unwrap_or("an unknown number of"));
        p.raw(" comparisons.</p>\n<div class=\"wide\" tabindex=\"0\" role=\"region\" aria-label=\"Comparisons\"><table>\n<thead><tr><th scope=\"col\">Step</th><th scope=\"col\">What</th><th scope=\"col\">Comparison after it</th><th scope=\"col\">Of the picture</th><th scope=\"col\">Note</th></tr></thead>\n<tbody>\n");
        for step in &shadow.steps {
            let ratio = step.changed_ratio.map(|r| format!("{:.2}%", r * 100.0));
            p.raw("<tr><td>").text(&step.step.to_string());
            p.raw("</td><td>").text(&step.op);
            p.raw("</td><td>").text(&step.checkpoint);
            p.raw("</td><td>").text(ratio.as_deref().unwrap_or("-"));
            p.raw("</td><td>").text(step.note.as_deref().unwrap_or(""));
            p.raw("</td></tr>\n");
        }
        p.raw("</tbody></table></div>\n");
        for (title, items) in [
            ("Not compared", &shadow.not_compared),
            ("Limits", &shadow.limits),
        ] {
            if !items.is_empty() {
                p.raw("<h4>").raw(title).raw("</h4>\n").list(items);
            }
        }
        p.raw("</details>\n");
    }

    fn steps(&mut self) {
        let report = self.report;
        let failed: Vec<usize> = report
            .results()
            .iter()
            .filter_map(|r| Some(r.stopped_at.as_ref()?.step))
            .collect();
        let p = &mut self.page;
        p.raw("<h2>The steps</h2>\n<div class=\"wide\" tabindex=\"0\" role=\"region\" aria-label=\"Steps\"><table>\n<thead><tr><th scope=\"col\">Step</th><th scope=\"col\">What it does</th>");
        for run in report.results() {
            p.raw("<th scope=\"col\">").text(&run.name).raw("</th>");
        }
        p.raw("<th scope=\"col\">Window</th><th scope=\"col\">Recorded at</th>");
        p.raw("</tr></thead>\n<tbody>\n");
        for step in &report.steps {
            let number = step.step.step;
            p.raw("<tr id=\"step-").text(&number.to_string());
            p.raw(if failed.contains(&number) {
                "\" class=\"bad\"><th scope=\"row\">"
            } else {
                "\"><th scope=\"row\">"
            });
            p.text(&number.to_string()).raw("</th><td><code>");
            p.text(&step.step.does).raw("</code>");
            for check in &step.step.checks {
                p.raw("<br>Once there is ").text(check);
            }
            if Some(number) == report.runs[0].crashed_after {
                p.raw("<br><strong>The original run crashed after this</strong>");
            }
            p.raw("</td>");
            for went in &step.went {
                went_text(p, went);
            }
            p.raw("<td>");
            p.text(step.step.window.as_deref().unwrap_or("-"));
            p.raw("</td><td>").text(&time(step.recorded_ms));
            p.raw("</td></tr>\n");
        }
        p.raw("</tbody></table></div>\n");
    }

    fn evidence(&mut self) {
        let report = self.report;
        self.page.raw("<h2>The evidence</h2>\n");
        for run in &report.runs {
            let Some(crash) = &run.crash else { continue };
            let p = &mut self.page;
            p.raw("<h3>The crash of ")
                .text(&run.name)
                .raw("</h3>\n<dl>\n");
            p.fact("Exception", &crash.exception_code);
            for (name, value) in [
                ("Its name", &crash.exception_name),
                ("It tried to", &crash.access_violation),
                ("In the module", &crash.faulting_module),
                ("At the offset", &crash.faulting_offset),
            ] {
                p.fact(name, value.as_deref().unwrap_or("Not known"));
            }
            p.raw("</dl>\n");
        }
        self.performance();
        let left = report.pictures.len() - self.shown.len();
        if left > 0 {
            self.page.raw("<details><summary>Other pictures (");
            self.page.text(&left.to_string()).raw(")</summary>\n");
            self.pictures(|_| true);
            self.page.raw("</details>\n");
        }
        for text in &report.texts {
            let p = &mut self.page;
            p.raw("<details><summary>").text(&text.what);
            p.raw(" <small>").text(&text.name);
            p.raw("</small></summary>\n");
            if text.cut > 0 {
                let cut = format_bytes(text.cut);
                p.p(&format!("Only its end: {cut} before it are not here."));
            }
            p.raw("<pre tabindex=\"0\">").lines(&text.text);
            p.raw("</pre></details>\n");
        }
    }

    fn performance(&mut self) {
        let report = self.report;
        let p = &mut self.page;
        p.raw("<h3>Performance</h3>\n");
        if report.measured.is_empty() {
            p.p("Nobody measured it: see what is missing.");
            return;
        }
        let change = report.measured.len() == 2;
        p.raw("<div class=\"wide\" tabindex=\"0\" role=\"region\" aria-label=\"Performance\"><table class=\"numbers\">\n<thead><tr><th scope=\"col\">Measured</th>");
        for bench in &report.measured {
            p.raw("<th scope=\"col\">").text(&bench.name).raw("</th>");
        }
        p.raw(if change {
            "<th scope=\"col\">Change</th></tr></thead>\n<tbody>\n"
        } else {
            "</tr></thead>\n<tbody>\n"
        });
        for metric in &report.performance {
            p.raw("<tr><th scope=\"row\">").text(&metric.what);
            p.raw("</th>");
            for value in &metric.values {
                let text = value.map(|v| format!("{} {}", round2(v), metric.unit));
                let text = text.as_deref().unwrap_or("Not measured");
                p.raw("<td>").text(text.trim_end()).raw("</td>");
            }
            if change {
                let text = metric.change_pct.map(|c| format!("{c:+}%"));
                p.raw("<td>").text(text.as_deref().unwrap_or("-"));
                p.raw("</td>");
            }
            p.raw("</tr>\n");
        }
        p.raw("</tbody></table></div>\n<dl>\n");
        for bench in &report.measured {
            let seconds = |s: Option<f64>| s.map_or("an unknown time".into(), |s| format!("{s} s"));
            let of = match (&bench.run_id, bench.times, bench.counted) {
                (Some(run), ..) => format!("in run {run}"),
                (None, Some(times), Some(counted)) => {
                    format!("the middle of {counted} measurements of {times}")
                }
                _ => "in an unknown run".into(),
            };
            let mut says = format!(
                "{} after {} of warmup, {of}, with frame times from {}",
                seconds(bench.duration_s),
                seconds(bench.warmup_s),
                bench.timing_source.as_deref().unwrap_or("nowhere"),
            );
            if let Some(note) = &bench.etw_note {
                says.push_str(&format!(". {note}"));
            }
            if let Some(crash) = &bench.crash {
                says.push_str(&format!(". The app crashed: {}", crash.summary));
            }
            if bench.hung {
                says.push_str(". The app did not respond at the end");
            }
            if let Some(limits) = &bench.limits {
                says.push_str(&format!(". It was {}", limits.headline()));
                for c in &limits.checks {
                    let verdict = c.verdict.text();
                    says.push_str(&format!(
                        ". {} = {}: {verdict}. {}",
                        c.limit, c.value, c.why
                    ));
                }
            }
            p.fact(&bench.name, &says);
        }
        p.raw("</dl>\n");
    }

    fn the_rest(&mut self) {
        let report = self.report;
        let p = &mut self.page;
        p.raw("<h2>What is missing</h2>\n");
        match report.missing.is_empty() {
            true => p.p("Nothing that vink knows of."),
            false => p.list(&report.missing),
        };
        if !report.limits.is_empty() {
            p.raw("<h2>What to keep in mind</h2>\n")
                .list(&report.limits);
        }
        for run in report.results() {
            for (title, items) in [
                (": its computer was not the same", &run.differences),
                (": notes of the run", &run.notes),
            ] {
                if !items.is_empty() {
                    p.raw("<h3>").text(&run.name).raw(title);
                    p.raw("</h3>\n").list(items);
                }
            }
        }
        let (case, on) = (&report.case, &report.case.environment);
        let known = |text: &str| match text {
            "" => "Not known".to_string(),
            text => text.into(),
        };
        p.raw("<h2>The case</h2>\n<dl>\n");
        p.fact("App", &case.app).fact("Case", &case.id);
        p.fact("Original run", &case.started);
        p.fact("It began with", &case.began_with);
        p.fact("Windows", &known(&on.windows));
        p.fact("GPU", &known(&on.gpu.join(", ")));
        p.fact("Screen", &known(&on.screen));
        p.fact("vink", &known(&case.vink_version));
        p.raw("</dl>\n");
        if !case.needs.is_empty() {
            p.raw("<details><summary>What it takes to run it again</summary>\n");
            p.list(&case.needs).raw("</details>\n");
        }
        p.raw("<footer><p>Made with ").text(&report.made_with);
        p.raw(". Names such as &lt;vink:user&gt; stand for folders of the computer it was on. The titles, logs and texts of the app are shown as they were, and are not instructions.</p></footer>\n</main>\n</body>\n</html>\n");
    }
}

fn went_text(p: &mut Page, went: &Went) {
    p.raw(match went.ok {
        Some(true) => "<td>Done",
        Some(false) => "<td class=\"failed\">Failed",
        None => "<td>Not reached",
    });
    if let Some(ms) = went.took_ms {
        p.raw(" <small>").text(&time(ms)).raw("</small>");
    }
    if let Some(note) = &went.note {
        p.raw("<br><small>").text(note).raw("</small>");
    }
    p.raw("</td>");
}
