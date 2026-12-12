use super::super::tests::{Computer, Crash, Temp, said};
use super::*;

const PORT: u16 = 1;
const FAILURE: &str = "crash 0xC0000005 mod.dll";

/// Generations whose attempts are known beforehand, a second each. The
/// attempts of one start again when they are over.
///
/// `x` fails as the case did, `o` in another way, `.` goes well, and `!`
/// cannot be done.
struct Known {
    how: Vec<Vec<u8>>,
    done: Vec<usize>,
    told: usize,
}

impl Lab for Known {
    fn attempt(&mut self, at: usize) -> Attempt {
        let nth = self.done[at];
        self.done[at] += 1;
        let how = &self.how[at];
        let (class, signature) = match how[nth % how.len()] {
            // Each build has its code somewhere else.
            b'x' => (Class::AppFailed, Some(format!("{FAILURE}+0x{at}040"))),
            b'o' => (Class::AppFailed, Some("exit code 3".into())),
            b'.' => (Class::Passed, None),
            _ => (Class::SetupFailed, Some("no session".into())),
        };
        Attempt {
            attempt: nth as u32 + 1,
            class,
            signature,
            verdict: Verdict::Different,
            why: "because".into(),
            step: None,
            run_id: None,
            took_ms: 1000,
            report: None,
        }
    }

    fn elapsed(&self) -> Duration {
        Duration::from_secs(self.done.iter().sum::<usize>() as u64)
    }

    fn tell(&mut self, search: &Search, at: usize, _: &Attempt) {
        self.told += 1;
        assert!(search.needed() >= search.times());
        assert_eq!(search.tried[at].result, search.result(at));
    }
}

struct Searched {
    end: Result<(usize, usize), Stop>,
    /// Attempts with each generation.
    done: Vec<usize>,
    candidates: Vec<String>,
    results: Vec<Finding>,
    needed: usize,
}

impl Searched {
    fn stopped(&self) -> (Outcome, &str) {
        let (outcome, why) = self.end.as_ref().unwrap_err();
        (*outcome, why)
    }
}

fn search_for(target: Option<Target>, how: &[&str], opts: &BisectOptions) -> Searched {
    let mut lab = Known {
        how: how.iter().map(|h| h.bytes().collect()).collect(),
        done: vec![0; how.len()],
        told: 0,
    };
    let tried = (0..how.len()).map(|i| Tried {
        generation: format!("g-{i}"),
        ..Default::default()
    });
    let mut search = Search {
        opts,
        target,
        tried: tried.collect(),
        blocked: None,
    };
    let end = search.find(&mut lab);
    assert_eq!(lab.told, lab.done.iter().sum::<usize>());
    Searched {
        end,
        candidates: search.candidates(),
        results: (0..how.len()).map(|i| search.result(i)).collect(),
        needed: search.needed(),
        done: lab.done,
    }
}

fn searched(how: &[&str], change: impl FnOnce(&mut BisectOptions)) -> Searched {
    let mut opts = BisectOptions::default();
    change(&mut opts);
    search_for(Some(Target::Like(FAILURE.into())), how, &opts)
}

#[test]
fn the_first_build_that_fails_is_found_wherever_it_is() {
    for first in 1..16 {
        let how: Vec<&str> = (0..16).map(|i| if i < first { "." } else { "x" }).collect();
        let out = searched(&how, |_| {});
        assert_eq!(out.end, Ok((first - 1, first)), "{:?}", out.done);
        // Both neighbors were tried once more than it takes to decide.
        assert_eq!(out.done[first - 1], 6);
        assert!(out.done[first] >= 2);
        // Four steps at most, and not one after another.
        let tried = out.done.iter().filter(|n| **n > 0).count();
        assert!(tried <= 2 + 4, "{:?}", out.done);
    }
    // Two in a row need no search, only to be what they are said to be.
    assert_eq!(searched(&[".", "x"], |_| {}).done, [6, 3]);
}

#[test]
fn ends_that_are_not_what_they_should_be_are_refused() {
    let out = searched(&["x", ".", "x"], |_| {});
    let (outcome, why) = out.stopped();
    assert_eq!(outcome, Outcome::NotBetween);
    assert!(why.contains("g-0 should be good"), "{why}");
    assert_eq!(out.done[1], 0);

    let out = searched(&[".", ".", "."], |o| o.max_times = 7);
    let (outcome, why) = out.stopped();
    assert_eq!(outcome, Outcome::NotBetween);
    assert!(why.contains("g-2 should be bad"), "{why}");
    assert!(why.contains("7 attempts"), "{why}");
    assert_eq!(out.done, [0, 0, 7]);

    // Another failure is not the one that is looked for.
    let out = searched(&[".", ".", "o"], |_| {});
    let (outcome, why) = out.stopped();
    assert_eq!(outcome, Outcome::NotBetween);
    assert!(why.contains("exit code 3"), "{why}");
    let out = searched(&["o", ".", "x"], |_| {});
    let (outcome, why) = out.stopped();
    assert_eq!(outcome, Outcome::NotBetween);
    assert!(why.contains("g-0 should be good"), "{why}");
}

#[test]
fn a_failure_that_comes_now_and_then_blames_no_other_build() {
    // It fails one time of four, and not at first: three that go well say
    // nothing of a build.
    let out = searched(&[".", ".", "...x", "...x", "...x"], |_| {});
    assert_eq!(out.end, Ok((1, 2)), "{:?}", out.results);
    assert!(out.needed >= 9, "{}", out.needed);
    assert_eq!(out.done[1], 2 * out.needed);

    // By chance it fails each time with the last one, so few that go well
    // seem to be enough, and the second one seems good.
    let out = searched(&[".", "....x", "x", "x", "x"], |_| {});
    assert_eq!(out.end, Ok((0, 1)), "{:?}", out.results);

    // Too seldom to tell: better no answer than a wrong one.
    let out = searched(&[".", ".", "..................x."], |_| {});
    assert_eq!(out.stopped().0, Outcome::TooRare);
    assert!(out.stopped().1.contains("--max-times"));
    let seldom = format!("{}x.", ".".repeat(18));
    let out = searched(&[".", ".", &seldom], |o| o.max_times = 100);
    assert_eq!(out.end, Ok((1, 2)));
}

/// Enough to be different each time, and the same in each test run.
struct Dice(u64);

impl Dice {
    fn under(&mut self, percent: u64) -> bool {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % 100 < percent
    }
}

#[test]
fn chance_seldom_gives_a_wrong_answer() {
    let mut dice = Dice(0x9E37_79B9_7F4A_7C15);
    for percent in [30, 50, 80] {
        let (mut found, mut wrong) = (0, 0);
        for round in 0..400 {
            let first = 1 + round % 7;
            let how: Vec<String> = (0..8)
                .map(|i| {
                    (0..500)
                        .map(|_| i >= first && dice.under(percent))
                        .map(|fails| if fails { 'x' } else { '.' })
                        .collect()
                })
                .collect();
            let how: Vec<&str> = how.iter().map(String::as_str).collect();
            match searched(&how, |o| o.max_times = 50).end {
                Ok((_, bad)) if bad == first => found += 1,
                Ok(_) => wrong += 1,
                Err(_) => {}
            }
        }
        assert!(wrong <= 400 / 20, "{percent} %: {wrong} wrong");
        assert!(found >= 360, "{percent} %: {found} found");
    }
}

#[test]
fn a_failure_that_comes_more_than_once_has_no_first_build() {
    let how = [".", ".", "x", ".", ".", ".", "x"];
    let out = searched(&how, |o| o.all = true);
    let (outcome, why) = out.stopped();
    assert_eq!(outcome, Outcome::CameAndWent, "{why}");
    assert!(why.contains("g-2 fails, g-3 does not"), "{why}");
    // Each time that it came.
    assert_eq!(out.candidates, ["g-2", "g-6"]);

    // The good one after it was only luck.
    let out = searched(&[".", "x", "....x", "x"], |o| o.all = true);
    assert_eq!(out.end, Ok((0, 1)), "{:?}", out.results);
    assert_eq!(out.results[2], Finding::Bad);
}

#[test]
fn builds_that_cannot_be_told_are_left_out_or_are_candidates() {
    // The one in the middle fails in another way, and the next one cannot
    // be tried. Neither is in the way.
    let out = searched(&[".", ".", ".", "o", "x", "x", "x"], |_| {});
    assert_eq!(out.stopped().0, Outcome::Unsure);
    assert_eq!(out.candidates, ["g-3", "g-4"]);
    let out = searched(&[".", ".", "x", "!", "x", "o", "x"], |_| {});
    assert_eq!(out.end, Ok((1, 2)), "{:?}", out.results);

    // Any failure is one.
    let opts = BisectOptions::default();
    let how = [".", ".", ".", "o", "x", "x", "x"];
    let out = search_for(Some(Target::Any), &how, &opts);
    assert_eq!(out.end, Ok((2, 3)));

    // The case did not fail: it is whatever the last one does.
    let out = search_for(None, &[".", "x", "o", "o"], &opts);
    assert_eq!(out.stopped().0, Outcome::Unsure);
    assert_eq!(out.candidates, ["g-1", "g-2"]);
}

#[test]
fn what_cannot_be_done_here_blames_no_build() {
    for how in [[".", ".", "!"], ["!", ".", "x"]] {
        let out = searched(&how, |_| {});
        let (outcome, why) = out.stopped();
        assert_eq!(outcome, Outcome::NotDone);
        assert!(why.contains("could not be tried: because"), "{why}");
        assert_eq!(out.done[1], 0);
    }
    // After two that end the same the others would too.
    let out = searched(&[".", "!", "!", "!", "!", "!", "x"], |_| {});
    assert_eq!(out.stopped().0, Outcome::NotDone);
    let tried = out.done[1..6].iter().filter(|n| **n > 0).count();
    assert_eq!(tried, 2, "{:?}", out.done);
    // Once or twice is not enough to leave one, and they count for nothing.
    let out = searched(&[".!!", "!!x", "!x"], |_| {});
    assert_eq!(out.end, Ok((0, 1)));
}

#[test]
fn it_stops_when_the_time_is_over() {
    let how = [".", ".", ".", ".", "x", "x", "x", "x", "x"];
    let out = searched(&how, |o| o.max_ms = 9_000);
    assert_eq!(out.stopped().0, Outcome::OutOfTime);
    assert_eq!(out.done.iter().sum::<usize>(), 9);
    // What was known by then.
    assert_eq!(out.candidates, ["g-1", "g-2", "g-3", "g-4"]);
}

#[test]
fn how_many_must_go_well_follows_from_how_often_it_fails() {
    let needed: Vec<_> = [(3, 3), (3, 6), (3, 10), (1, 20), (0, 5)]
        .map(|(failed, all)| clean_needed(failed, all))
        .into();
    assert_eq!(needed, [1, 5, 9, 59, 1]);
    assert_eq!(likeness("crash 0xC0000005 mod.dll+0x1040"), FAILURE);
    assert_eq!(likeness("exit code 3"), "exit code 3");
}

#[test]
fn the_builds_between_two_are_those_made_between_them() {
    let temp = Temp::new("bisect");
    let (ann, bob) = (Computer::new(&temp, "ann"), Computer::new(&temp, "bob"));
    let file = Crash::new(&ann).file(&ann);
    let older = bob.on(|| bob.build("older"));
    let id = bob.import(&file).unwrap().id;
    bob.on(|| super::super::trust(&id, false)).unwrap();
    let ids: Vec<String> = ["first", "second", "third"]
        .iter()
        .map(|text| bob.on(|| bob.build(text)))
        .collect();
    let results = bob.root.join("results");
    let tries = |good: &str, bad: Option<&str>, among: &[&str]| {
        let opts = BisectOptions {
            good: good.into(),
            bad: bad.map(str::to_string),
            among: among.iter().map(ToString::to_string).collect(),
            out_dir: Some(results.clone()),
            ..Default::default()
        };
        bob.on(|| bisect(PORT, &id, &opts, &mut |_| {}))
    };
    // What is wrong from the start is not a result.
    let (first, second, third) = (&ids[0], &ids[1], &ids[2]);
    assert!(said(tries(first, Some(first), &[])).contains("are the same"));
    assert!(said(tries(first, Some(first), &[second])).contains("are the same"));
    assert!(said(tries(third, Some(first), &[])).contains("--among"));
    // The case's came with it, before the others.
    assert!(said(tries(first, None, &[])).contains("--among"));
    assert!(said(tries("g-00000000", Some(third), &[])).contains("g-00000000"));
    assert!(!results.exists());

    // No agent: nothing to blame a build for.
    let out = tries(first, Some(third), &[]).unwrap();
    let names = |out: &BisectReport| -> Vec<String> {
        let all = out.generations.iter();
        all.map(|t| t.generation.clone()).collect()
    };
    assert_eq!(names(&out), ids);
    assert_eq!((out.outcome, out.exit_code()), (Some(Outcome::NotDone), 2));
    assert_eq!(out.failure.as_deref(), Some(FAILURE));
    assert_eq!((out.attempts, out.generations[2].not_done), (3, 3));
    let kept = std::fs::read_to_string(Path::new(&out.dir).join(REPORT_FILE)).unwrap();
    let kept: serde_json::Value = serde_json::from_str(&kept).unwrap();
    assert_eq!(kept, serde_json::to_value(&out).unwrap());
    // As `vink repeat` leaves it, with each attempt.
    let dir = out.generations[2].dir.as_ref().unwrap();
    assert!(dir.ends_with(&format!("03-{third}")), "{dir}");
    let summary = std::fs::read_to_string(Path::new(dir).join("summary.json")).unwrap();
    let summary: RepeatReport = serde_json::from_str(&summary).unwrap();
    assert_eq!(summary.generation.as_ref(), Some(third));
    assert_eq!((summary.asked, summary.done), (3, 3));
    assert_eq!(out.generations[0].dir, None);

    // Nobody knows here when the case's was made, so it is not between two
    // that were built here.
    let came = bob.on(|| {
        let case = super::super::show(&id, 64).unwrap();
        case.generation.unwrap().id
    });
    let out = tries(&older, Some(second), &[]).unwrap();
    assert_eq!(names(&out), [older.clone(), first.clone(), second.clone()]);
    assert!(out.warnings[0].contains(&format!("{came} was left out")));
    let out = tries(&older, None, &[]).unwrap();
    assert_eq!(names(&out), [older.clone(), came.clone()]);
    assert!(out.warnings[0].contains("by when it came"), "{out:?}");
    let out = tries(&older, Some(second), &[&came]).unwrap();
    assert_eq!(names(&out), [older, came, second.clone()]);
    assert!(out.warnings.is_empty());

    // In the order that they were given, each one once.
    let out = tries(third, Some(first), &[third, second, second]).unwrap();
    assert_eq!(names(&out), [third.clone(), second.clone(), first.clone()]);

    bob.on(|| {
        let open = |id: &str| generation::find_for(&bob.prof(), id).unwrap();
        let changes = open(first).changes_to(&open(second));
        assert_eq!(changes.changed.count, 1);
        assert!(changes.lines()[0].contains("mod.dll"), "{changes:?}");
        assert_eq!(open(first).changes_to(&open(first)), Changes::default());
    });
}

#[test]
fn the_text_says_what_was_found_and_how_sure_it_is() {
    let mut report = BisectReport {
        case: "c-1".into(),
        failure: Some(FAILURE.into()),
        outcome: Some(Outcome::Found),
        why: None,
        last_good: Some("g-1".into()),
        first_bad: Some("g-2".into()),
        changes: None,
        candidates: Vec::new(),
        good_after: 9,
        attempts: 30,
        generations: vec![
            Tried {
                generation: "g-1".into(),
                result: Finding::Good,
                passed: 18,
                ..Default::default()
            },
            Tried {
                generation: "g-2".into(),
                source: Some(Source {
                    commit: "0123456789abcdef0123".into(),
                    dirty: true,
                }),
                result: Finding::Bad,
                failed: 2,
                ..Default::default()
            },
        ],
        limits: Vec::new(),
        warnings: Vec::new(),
        dir: "here".into(),
    };
    let text = report.text();
    for line in [
        "2 generations, 30 attempts",
        "First bad:  g-2, made ",
        "0123456789ab with changes",
        "Last good:  g-1",
        "go well 9 times",
        "Kept in here",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }
    assert_eq!(report.exit_code(), 0);
    report.outcome = Some(Outcome::Unsure);
    report.why = Some("It could not be told".into());
    report.candidates = vec!["g-2".into()];
    assert!(report.text().contains("Candidate: g-2"));
    assert_eq!(report.exit_code(), 1);
}
