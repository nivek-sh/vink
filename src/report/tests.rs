use std::rc::Rc;

use serde_json::json;
use sha2::{Digest, Sha256};

use super::build::{build, last_step_before, meaning};
use super::evidence::{MAX_TEXT, redraw};
use super::results::Found;
use super::*;
use crate::case::tests::{Computer, Crash as Recording, Temp, rezip, step, target, unzip};
use crate::case::{Extra, Outcome, Places, RunReport, judge};
use crate::imagediff::{Image, encode_png, write_png};
use crate::replay::{self, ReplayOptions, fake};

const MB: u64 = 64;
/// Markup in quotes and tags, controls, and marks that reorder a text.
const HOSTILE: &str = "\"><script>alert(1)</script><img src=x onerror='alert(2)'>&amp;\u{202e}gpj\u{2066}\u{200f}\u{1b}[31m\u{7}</pre></style>";

/// A window with a sky, a ground and a box `at` some place.
fn scene(at: u32) -> Image {
    let (width, height) = (320, 180);
    let pixel = |i: u32| {
        let (x, y) = (i % width, i / width);
        if (at..at + 40).contains(&x) && (90..130).contains(&y) {
            [214, 84, 60, 255]
        } else if y < 120 {
            [70 + (y / 2) as u8, 120, 190, 255]
        } else {
            [60, 110, 70, 255]
        }
    };
    Image {
        width,
        height,
        rgba: (0..width * height).flat_map(pixel).collect(),
    }
}

/// A run that crashed on its click, with everything a case can have.
fn crash(ann: &Computer) -> Recording {
    let mut crash = Recording::new(ann);
    let send = |t_ms: u64, req: Value| {
        step(json!({
            "t_ms": t_ms, "took_ms": 5, "port": 47291, "v": 2,
            "req": req, "target": target("r1-1"),
        }))
    };
    crash.recorded[0].took_ms = Some(120);
    let click = json!({ "op": "click", "x": 60, "y": 110, "client_area": true, "run_id": "r1-1" });
    crash.recorded.push(send(2000, click));
    let key = json!({ "op": "key", "keys": ["Return"], "run_id": "r1-1" });
    crash.recorded.push(send(3000, key));

    write_png(&crash.folder.join("bug.1.png"), &scene(40)).unwrap();
    let found = crash.run.crash.as_mut().unwrap();
    found.at_ms = crash.run.started_ms + 2300;
    write_png(
        Path::new(found.last_frame_path.as_ref().unwrap()),
        &scene(200),
    )
    .unwrap();
    let (log, output) = (
        ann.root.join(r"Space\game.log"),
        ann.root.join("output.json"),
    );
    let text = format!("loading {}\nlevel 1\n{HOSTILE}\n", log.display());
    std::fs::write(&log, &text).unwrap();
    let printed = json!({
        "run_id": "r1-1", "output_captured": true, "stdout": ["hello", HOSTILE],
        "stderr": ["\tdeep"],
    });
    std::fs::write(&output, printed.to_string()).unwrap();
    let evidence = crash.run.evidence.as_mut().unwrap();
    evidence.output = Some(output.display().to_string());
    evidence.logs = serde_json::from_value(json!([{
        "path": log, "from": 0, "to": text.len(),
    }]))
    .unwrap();
    crash
}

/// What `vink case run` says when it does the steps of `file` again, with a
/// made-up game that crashes on the click or not.
fn again(file: &Path, crashes: bool) -> RunReport {
    let opened = case::open(&file.display().to_string(), MB).unwrap();
    let recorded = &opened.package.recorded;
    let folder = file.with_extension("images");
    std::fs::create_dir_all(folder.join("images")).unwrap();
    write_png(&folder.join("images/1.png"), &scene(40)).unwrap();
    let mut agent = fake::Fake::new(fake::world(vec![], vec![]));
    agent.paint = Some(Rc::new(|_, _| Ok(scene(40))));
    agent.launches.push_back(Box::new(|f| {
        f.world
            .runs
            .push(fake::run("r9-1", Some("game@case-1"), 10));
        f.open(fake::window(1, 10, "Space"));
        "r9-1".into()
    }));
    if crashes {
        agent.dies_on_click = Some(("r9-1".into(), Some(100)));
    }
    let opts = ReplayOptions::default();
    let replay = replay::run(&mut agent, recorded, &folder, &opts).unwrap();
    let expected = opened.package.case.outcome.clone();
    let found = match crashes {
        true => expected.clone(),
        false => Outcome::default(),
    };
    let (verdict, why) = judge(&expected, &found, &replay);
    RunReport {
        case: opened.package.id,
        verdict,
        why,
        expected,
        found,
        run_id: "r9-1".into(),
        instance: None,
        generation: (!crashes).then(|| "g-fixed".into()),
        differences: vec!["Screen: it was 1280x720, and here it is 1920x1080".into()],
        limits: Vec::new(),
        warnings: Vec::new(),
        still_open: false,
        replay,
    }
}

fn bench(fps: f64) -> Value {
    json!({
        "profile": "game", "run_id": "r7-1", "duration_s": 10.02, "warmup_s": 2,
        "ended_early": false, "timing_source": "etw_dxgi", "etw_note": null,
        "frames": (fps * 10.0) as u64, "fps_avg": fps, "fps_1pct_low": fps / 2.0,
        "frametime_ms": {
            "avg": 1000.0 / fps, "p50": 1000.0 / fps, "p95": 20.5, "p99": 24.0, "max": 40.0
        },
        "stalls": { "count": 0, "threshold_ms": 100.0, "longest_ms": 0.0 },
        "vram_mb": {
            "dedicated_avg": null, "dedicated_peak": null, "shared_avg": 1.0, "shared_peak": 1.0
        },
        "gpu_util_pct": null, "memory_mb": { "avg": 300.0, "peak": 320.5 },
        "present_vs_capture": null, "crashed": false, "hung": false, "crash": null,
    })
}

/// A case, and results of it, in a folder of their own.
struct Made {
    temp: Temp,
    ann: Computer,
    file: PathBuf,
}

impl Made {
    fn new(tag: &str) -> Self {
        Self::of(tag, &[Extra::Output, Extra::Logs], |_| {})
    }

    fn of(tag: &str, include: &[Extra], change: impl FnOnce(&mut Recording)) -> Self {
        let temp = Temp::new(&format!("report-{tag}"));
        let ann = Computer::new(&temp, "ann");
        let mut crash = crash(&ann);
        change(&mut crash);
        let file = temp.0.join("bug.zip");
        let made = crash.make(&ann, include).unwrap();
        made.write(&file, false).unwrap();
        Self { temp, ann, file }
    }

    /// Saves a result as `name`.json.
    fn save(&self, name: &str, result: &impl Serialize) -> PathBuf {
        let file = self.temp.0.join(format!("{name}.json"));
        std::fs::write(&file, serde_json::to_string_pretty(result).unwrap()).unwrap();
        file
    }

    fn opts(&self, with: &[&PathBuf]) -> Options {
        Options {
            case: self.file.display().to_string(),
            with: with.iter().map(|p| (*p).clone()).collect(),
            out: self.temp.0.join("report.html"),
            json: Some(self.temp.0.join("report.json")),
            max_mb: MB,
            ..Default::default()
        }
    }

    fn try_build(&self, opts: &Options) -> Result<Report> {
        self.ann
            .on(|| build(&mut case::open(&opts.case, MB)?, opts))
    }

    fn report(&self, with: &[&PathBuf]) -> Report {
        self.try_build(&self.opts(with)).unwrap()
    }
}

fn said<T>(result: Result<T>) -> String {
    format!("{:#}", result.err().expect("it should have failed"))
}

/// The tags of a page, each with its attributes. Fails when there is one that
/// this module does not write, or that would load or run something.
fn tags(page: &str) -> Vec<(String, String)> {
    let (head, rest) = page.split_once("<style>").unwrap();
    let (_, body) = rest.split_once("</style>").unwrap();
    let mut out = Vec::new();
    for part in [head, body] {
        for tag in part.split('<').skip(1) {
            let (tag, _) = tag.split_once('>').expect("every tag is closed");
            let (name, attributes) = tag.split_once(' ').unwrap_or((tag, ""));
            out.push((name.to_string(), attributes.to_string()));
        }
    }
    let known = "!DOCTYPE html head meta title body main header footer section div h1 h2 h3 h4 p \
        dl dt dd ul li table thead tbody tr th td code pre small strong br a figure figcaption \
        img details summary";
    for (name, attributes) in &out {
        let name = name.trim_start_matches('/');
        assert!(known.split_whitespace().any(|k| k == name), "<{name}>");
        // Quotes cannot be closed early, so every odd part is a value.
        for attribute in attributes.split('"').step_by(2) {
            let attribute = attribute.trim().trim_end_matches('=');
            let known = [
                "",
                "lang",
                "charset",
                "name",
                "content",
                "http-equiv",
                "class",
                "id",
                "scope",
                "tabindex",
                "role",
                "aria-label",
                "href",
                "alt",
                "width",
                "height",
                "src",
                "html",
            ];
            assert!(known.contains(&attribute), "<{name} {attribute}>");
        }
        if let Some((_, to)) = attributes.split_once("href=\"") {
            assert!(to.starts_with("#step-"), "{to}");
        }
        if let Some((_, from)) = attributes.split_once("src=\"") {
            assert!(from.starts_with("data:image/png;base64,"));
        }
    }
    out
}

#[test]
fn a_fixed_build_is_shown_next_to_the_one_that_fails() {
    let made = Made::new("pair");
    let broken = made.save("broken", &again(&made.file, true));
    let fixed = made.save("fixed", &again(&made.file, false));
    let before = made.save("before", &bench(30.0));
    let after = made.save("after", &bench(60.0));
    let shadow = crate::shadow::tests::keep_a_difference(&made.temp.0).join("report.json");
    let opts = made.opts(&[&broken, &fixed, &shadow, &before, &after]);
    let written = made.ann.on(|| write(&opts)).unwrap();

    let page = std::fs::read_to_string(&opts.out).unwrap();
    let json = std::fs::read_to_string(opts.json.as_ref().unwrap()).unwrap();
    // The page comes from the data and from nothing else, and is the same the
    // next time.
    let report: Report = serde_json::from_str(&json).unwrap();
    assert_eq!(html::page(&report), page);
    assert_eq!(report, made.try_build(&opts).unwrap());
    // To look at it: an existing folder, where the sample and its input go.
    if let Some(dir) = std::env::var_os("VINK_REPORT_SAMPLE") {
        let (dir, made_of) = (Path::new(&dir), [&opts.out, &made.file, &broken, &fixed]);
        for file in made_of.into_iter().chain(&opts.json) {
            std::fs::copy(file, dir.join(file.file_name().unwrap())).unwrap();
        }
    }

    assert_eq!(
        report.headline,
        format!(
            "game fails in broken, and does not fail in fixed. {}: the two copies differ after step 3",
            report.comparisons[0].name
        )
    );
    assert_eq!(written.headline, report.headline);
    let states: Vec<State> = report.runs.iter().map(|r| r.state).collect();
    assert_eq!(states, [State::Fails, State::Fails, State::Clean]);
    assert_eq!(report.runs[0].crashed_after, Some(4));
    let stop = report.runs[1].stopped_at.as_ref().unwrap();
    assert_eq!((stop.step, stop.kind.as_str()), (4, "run_ended"));
    assert!(report.runs[2].stopped_at.is_none());
    let part = report.results_part.as_ref().unwrap();
    assert!(
        part.starts_with("The results part at step 4: click"),
        "{part}"
    );
    let went: Vec<Option<bool>> = report.steps[3].went.iter().map(|w| w.ok).collect();
    assert_eq!(went, [Some(false), Some(true)]);

    let fps = report.performance.iter().find(|m| m.what == "FPS, average");
    let fps = fps.unwrap();
    assert_eq!(fps.values, [Some(30.0), Some(60.0)]);
    assert_eq!(fps.change_pct, Some(100.0));
    let vram = report
        .performance
        .iter()
        .find(|m| m.what == "VRAM, highest");
    assert_eq!(vram.unwrap().values, [None, None]);

    // Both pictures of the case and the three of the comparison, once each.
    assert_eq!(report.pictures.len(), 5, "{:?}", report.missing);
    assert_eq!(page.matches("<img ").count(), 5);
    assert_eq!(report.pictures[1].steps, [2]);
    let difference = report.comparisons[0].difference.as_ref().unwrap();
    assert!(difference.does.as_ref().unwrap().starts_with("click x=30"));
    for text in [
        "Does not fail",
        "Not measured",
        "The same as the original run",
        "vink saw the crash after",
        "g-fixed",
    ] {
        assert!(page.contains(text), "{text}");
    }
    let missing = report.missing.join("\n");
    assert!(!missing.contains("Frame times"), "{missing}");
    assert!(missing.contains("crash dump"), "{missing}");
    assert!(written.text().contains("Written to"));
}

#[test]
fn the_page_loads_and_runs_nothing() {
    let made = Made::new("policy");
    let page = html::page(&made.report(&[]));
    tags(&page);
    let (_, rest) = page.split_once("<style>").unwrap();
    let (style, _) = rest.split_once("</style>").unwrap();
    // A browser reads a line end as \n, and compares the hash after that.
    assert!(!page.contains('\r'));
    let hash = crate::base64::encode(&Sha256::digest(style.as_bytes()));
    assert!(page.contains(&format!("style-src 'sha256-{hash}'\">")));
    assert!(page.contains("default-src 'none'; img-src data:;"));
    for outside in ["http:", "https:", "url(", "@import", "@font-face"] {
        assert!(!page.contains(outside), "{outside}");
    }
}

#[test]
fn what_others_wrote_is_shown_and_never_obeyed() {
    let made = Made::of("hostile", &[Extra::Output, Extra::Logs], |crash| {
        for rec in &mut crash.recorded {
            if let Some(window) = rec.target.as_mut().and_then(|t| t.window.as_mut()) {
                window.title = HOSTILE.into();
            }
        }
        let found = crash.run.crash.as_mut().unwrap();
        found.summary = HOSTILE.into();
        found.faulting_module = Some(HOSTILE.into());
        crash.run.origin = serde_json::from_value(json!({
            "agent_version": "", "vink_version": HOSTILE,
            "environment": {
                "windows": HOSTILE, "gpu": [HOSTILE], "screen": "", "elevated": false
            },
        }))
        .ok();
        crash.run.result_note = Some(HOSTILE.into());
        crash.recorded[2].req = serde_json::from_value(json!({
            "op": "type_text", "text": HOSTILE, "hold_ms": 1, "delay_ms": 1, "run_id": "r1-1"
        }))
        .unwrap();
    });
    let mut result = serde_json::to_value(again(&made.file, true)).unwrap();
    result["why"] = HOSTILE.into();
    result["differences"] = json!([HOSTILE]);
    result["replay"]["deviation"]["expected"] = HOSTILE.into();
    result["replay"]["deviation"]["hint"] = HOSTILE.into();
    result["replay"]["steps"][0]["note"] = HOSTILE.into();
    let folder = crate::shadow::tests::keep_a_difference(&made.temp.0);
    let shadow = folder.join("report.json");
    let mut value: Value =
        serde_json::from_str(&std::fs::read_to_string(&shadow).unwrap()).unwrap();
    value["difference"]["a"] = HOSTILE.into();
    value["copies"]["a"]["label"] = HOSTILE.into();
    value["limits"] = json!([HOSTILE]);
    value["steps"][1]["checkpoint"] = HOSTILE.into();
    std::fs::write(&shadow, value.to_string()).unwrap();
    let mut slow = bench(30.0);
    for field in ["timing_source", "etw_note", "run_id", "profile"] {
        slow[field] = HOSTILE.into();
    }
    // A file can have this name in Windows, with no quotes or tags.
    let result = made.save("a & b 'c' \u{202e}x", &result);
    let report = made.report(&[&result, &shadow, &made.save("slow", &slow)]);
    let page = html::page(&report);

    tags(&page);
    let hidden =
        |c: char| (c.is_control() && !"\n\t".contains(c)) || "\u{202e}\u{2066}\u{200f}".contains(c);
    assert_eq!(page.chars().find(|c| hidden(*c)), None);
    // It is all there, as text.
    let shown = "&quot;&gt;&lt;script&gt;alert(1)&lt;/script&gt;&lt;img src=x onerror=&#39;";
    assert!(page.matches(shown).count() > 20);
    assert!(page.contains(r"a &amp; b &#39;c&#39; \u{202e}x"));
    // The data has it as it was.
    assert!(report.texts.iter().any(|t| t.text.contains(HOSTILE)));
}

#[test]
fn a_bench_with_limits_says_its_verdict() {
    let made = Made::new("limits");
    let mut slow = bench(30.0);
    slow.as_object_mut().unwrap().remove("run_id");
    (slow["times"], slow["counted"]) = (5.into(), 4.into());
    slow["start_ms"] = 1200.into();
    slow["measurements"] = json!([]);
    slow["limits"] = json!({ "verdict": "over", "checks": [{
        "limit": "min_fps", "value": 55.0, "verdict": "over", "measured": [30.0, null],
        "why": "4 of 5 measurements are under it",
    }] });
    let page = html::page(&made.report(&[&made.save("slow", &slow)]));
    for text in [
        "the middle of 4 measurements of 5",
        "It was over a limit. min_fps = 55: over. 4 of 5 measurements are under it",
        "1200 ms",
    ] {
        assert!(page.contains(text), "{text}");
    }
}

#[test]
fn only_a_png_of_a_sane_size_gets_in() {
    let picture = scene(10);
    let good = encode_png(&picture).unwrap();
    let (width, height, drawn) = redraw(&good).unwrap();
    assert_eq!((width, height), (320, 180));
    assert_eq!(crate::imagediff::decode_png(&drawn).unwrap(), picture);

    // What somebody hid after the picture does not come along.
    let more = [&good[..], b"<script>secret</script>"].concat();
    assert_eq!(redraw(&more).unwrap().2, drawn);

    let jpeg = crate::wic::encode_jpeg(320, 180, &picture.rgba, 80).unwrap();
    for (bytes, why) in [
        (&b"<svg onload=alert(1)>"[..], "not a PNG"),
        (b"", "not a PNG"),
        (&good[..20], "not a PNG"),
        (&good[..good.len() / 2], "damaged"),
        (&jpeg, "not a PNG"),
    ] {
        assert!(said(redraw(bytes)).contains(why), "{why}");
    }
    let mut huge = good.clone();
    huge[16..24].copy_from_slice(&[0x7F, 0xFF, 0xFF, 0xFF, 0x7F, 0xFF, 0xFF, 0xFF]);
    assert!(said(redraw(&huge)).contains("too large"));
}

#[test]
fn a_picture_that_is_refused_is_said_and_the_rest_stays() {
    let made = Made::of("refused", &[], |crash| {
        std::fs::write(crash.folder.join("bug.1.png"), "<svg/>").unwrap();
    });
    let report = made.report(&[]);
    assert_eq!(report.pictures.len(), 1);
    let missing = report.missing.join("\n");
    assert!(
        missing.contains("what step 2 expects to see: It is not a PNG"),
        "{missing}"
    );

    let opts = Options {
        no_pictures: true,
        ..made.opts(&[])
    };
    let report = made.try_build(&opts).unwrap();
    assert!(report.pictures.is_empty());
    assert!(report.missing.join("\n").contains("made without them"));
    assert!(!html::page(&report).contains("<img"));
}

#[test]
fn what_is_not_known_is_said_and_not_made_up() {
    let made = Made::of("missing", &[], |crash| {
        let found = crash.run.crash.as_mut().unwrap();
        (found.faulting_module, found.faulting_offset) = (None, None);
        // Before the run: a clock that was set.
        found.at_ms = 5;
        std::fs::remove_file(found.last_frame_path.as_ref().unwrap()).unwrap();
        crash.run.evidence = None;
        crash.recorded[0].req = serde_json::from_value(json!({
            "op": "launch", "exe": "game.exe"
        }))
        .unwrap();
    });
    let report = made.report(&[]);
    assert_eq!(report.runs[0].crashed_after, None);
    assert!(report.headline.starts_with("game crashed: "));
    let missing = report.missing.join("\n");
    for what in [
        "Whether it still happens",
        "Frame times, FPS and VRAM",
        "Where in the app the crash was",
        "After which step",
        "Which build",
        "What the app printed",
        "Logs",
        "last picture before the crash",
        "Not in the case: the crash dump",
    ] {
        assert!(missing.contains(what), "{what}: {missing}");
    }
    let page = html::page(&report);
    assert!(page.contains("Nobody measured it"));
    assert!(page.contains("<dt>GPU</dt><dd>Not known</dd>"));
    assert!(page.contains("<dt>In the module</dt><dd>Not known</dd>"));
}

#[test]
fn folders_of_this_computer_are_hidden_and_its_names_are_reported() {
    let made = Made::new("private");
    let home = std::env::var("USERPROFILE").unwrap();
    let mut result = again(&made.file, false);
    result.limits = vec![
        format!(r"It ran with other files: {home}\game.exe"),
        "by somebody".into(),
    ];
    result.why = "hidden before: <vink:user>".into();
    result.generation = None;
    let mut slow = bench(30.0);
    slow["crash"] = json!({
        "pid": 1, "process_name": "game.exe", "exception_code": "0xC0000005",
        "minidump_path": format!(r"{home}\r7-1.dmp"), "summary": "it crashed",
        "source": "debugger", "at_ms": 1
    });
    let report = made.report(&[&made.save("fixed", &result), &made.save("slow", &slow)]);
    assert_eq!(
        report.runs[1].notes[0],
        r"It ran with other files: <vink:user>\game.exe"
    );
    assert_eq!(
        report.runs[1].why.as_deref(),
        Some("hidden before: <vink:user>")
    );
    // It asked for no other build, and its files say that it was one.
    let page = html::page(&report);
    assert!(!page.contains("The same as the original run"));
    assert!(page.contains("<dd>Another one: see"));
    let text = serde_json::to_string(&report).unwrap();
    assert!(!text.contains("r7-1.dmp"));
    let names = report.names(&["SomeBody".into()]).unwrap();
    assert_eq!(names, [r#""SomeBody" in runs 2, notes 2"#]);
    // The letters of a picture are not looked at.
    assert!(report.names(&["iVBORw0KGgo".into()]).unwrap().is_empty());
}

#[test]
fn a_log_without_the_imported_app_still_hides_the_users_folder() {
    let home = std::env::var("USERPROFILE").unwrap();
    let mut value = json!(format!(r"open {home}\a.txt and <vink:user>"));
    Places::without_any_app().hide_to_read(&mut value);
    assert_eq!(value, r"open <vink:user>\a.txt and <vink:user>");
}

/// What `vink repeat` keeps: some attempts crashed, and one was not done.
fn repeated(case: &str) -> Value {
    json!({
        "case": case, "generation": "g-again", "expect": "same", "as_expected": false,
        "case_failure": "crash 0xC0000005 mod.dll+0x1040",
        "asked": 5, "done": 4, "counted": 3, "ended": "out_of_time",
        "same": 2, "same_rate": 0.6666, "app_failure_rate": 0.6666,
        "classes": {
            "passed": 1, "app_failed": 2, "timed_out": 0, "deviated": 0, "setup_failed": 1
        },
        "failures": [
            {
                "class": "app_failed", "signature": "crash 0xC0000005 mod.dll+0x1040",
                "of_the_case": true, "count": 2, "rate": 0.6666, "attempts": [1, 4],
                "run_ids": ["r5-1", "r5-4"], "why": HOSTILE,
            },
            {
                "class": "setup_failed", "signature": HOSTILE, "of_the_case": false,
                "count": 1, "attempts": [3], "run_ids": [], "why": "No agent",
            },
        ],
        "attempts": [
            { "attempt": 1, "class": "app_failed", "signature": "crash", "verdict": "same",
              "why": HOSTILE, "step": 4, "run_id": "r5-1", "took_ms": 2100,
              "report": "attempt-0001.json" },
            { "attempt": 2, "class": "passed", "verdict": "different", "why": "It is open",
              "run_id": "r5-2", "took_ms": 900 },
            { "attempt": 3, "class": "setup_failed", "signature": HOSTILE,
              "verdict": "inconclusive", "why": "No agent", "took_ms": 5 },
            { "attempt": 4, "class": "app_failed", "signature": "crash", "verdict": "same",
              "why": "The same crash", "run_id": "r5-4", "took_ms": 2000 },
        ],
        "limits": ["A limit of its own"], "dir": r"C:\somewhere",
    })
}

#[test]
fn a_repeated_case_says_how_many_times_it_failed() {
    let made = Made::new("repeated");
    let case = again(&made.file, true).case;
    let (mut never, mut none) = (repeated(&case), repeated(&case));
    never["classes"] = json!({ "passed": 3, "setup_failed": 1 });
    never["failures"] = json!([]);
    none["classes"] = json!({ "setup_failed": 3 });
    none["counted"] = 0.into();
    // Each one is kept as this file, in a folder of its own.
    let files = [("often", repeated(&case)), ("fixed", never), ("away", none)];
    let files = files.map(|(name, value)| {
        let file = made.temp.0.join(name).join("summary.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, value.to_string()).unwrap();
        file
    });
    let opts = made.opts(&files.each_ref());
    let written = made.ann.on(|| write(&opts)).unwrap();
    assert_eq!(
        written.headline,
        "game fails in often (2 of 3 attempts), and cannot be judged in away (0 attempts), and does not fail in fixed (3 attempts)"
    );
    let page = std::fs::read_to_string(&opts.out).unwrap();
    tags(&page);
    let json = std::fs::read_to_string(opts.json.as_ref().unwrap()).unwrap();
    assert_eq!(
        html::page(&serde_json::from_str::<Report>(&json).unwrap()),
        page
    );
    for text in [
        "4 of 5 that were asked for",
        "<dd>2 (67%)</dd>",
        "1 (not the app&#39;s fault, so not in the shares)",
        "As in the original run",
        "<td>1, 4</td>",
        "g-again",
        "A limit of its own",
        "may still come in another one",
    ] {
        assert!(page.contains(text), "{text}");
    }
    assert!(!page.contains("<script"));
    assert!(!written.missing.iter().any(|m| m.contains("still happens")));

    let other = made.save("other", &repeated("c-0123456789abcdef"));
    assert!(said(made.try_build(&made.opts(&[&other]))).contains("result of the case"));
}

#[test]
fn only_results_of_this_case_are_taken() {
    let made = Made::new("results");
    let good = serde_json::to_value(again(&made.file, true)).unwrap();
    let refused = |why: &str, value: Value| {
        let file = made.save("bad", &value);
        let said = said(made.try_build(&made.opts(&[&file])));
        assert!(said.contains(why) && said.contains("bad"), "{why}: {said}");
    };
    let change = |path: &str, to: Value| {
        let mut value = good.clone();
        *value.pointer_mut(path).unwrap() = to;
        value
    };
    refused(
        "result of the case",
        change("/case", "c-0123456789abcdef".into()),
    );
    refused(
        "cannot be used as a result",
        change("/verdict", "fine".into()),
    );
    refused("damaged", change("/replay/steps/0/step", 0.into()));
    refused("damaged", change("/replay/steps/0/step", 99.into()));
    refused("damaged", change("/replay/deviation", "oops".into()));
    refused("It is not what", json!({ "requests": 3 }));
    refused("It is not what", json!([1]));
    let copies = json!({ "a": { "run_id": "1" }, "b": { "run_id": "2" } });
    for outcome in ["different", "not_comparable", "fine"] {
        refused(
            "what the comparison found",
            json!({ "outcome": outcome, "copies": copies }),
        );
    }
    let file = made.temp.0.join("bad.json");
    std::fs::write(&file, "PK").unwrap();
    assert!(said(made.try_build(&made.opts(&[&file]))).contains("not JSON"));

    // As Windows PowerShell saves it, and twice with the same name.
    let wide = good.to_string();
    let wide = [0xFEFF].into_iter().chain(wide.encode_utf16());
    let bytes: Vec<u8> = wide.flat_map(u16::to_le_bytes).collect();
    std::fs::write(&file, bytes).unwrap();
    let report = made.report(&[&file, &file]);
    let names: Vec<&str> = report.runs.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["Original run", "bad", "bad (2)"]);
    let part = report.results_part.unwrap();
    assert!(part.starts_with("The results do not part"), "{part}");
}

#[test]
fn a_comparison_without_its_pictures_says_so() {
    let made = Made::new("shadow");
    let folder = crate::shadow::tests::keep_a_difference(&made.temp.0);
    // Its text names the folder, and that is not followed.
    let mut value: Value =
        serde_json::from_str(&std::fs::read_to_string(folder.join("report.json")).unwrap())
            .unwrap();
    value["evidence"] = json!({ "folder": folder, "files": { "a": { "file": "a.png" } } });
    let moved = made.save("moved", &value);
    let report = made.report(&[&moved]);
    assert!(report.pictures.iter().all(|p| p.comparison.is_none()));
    assert!(report.missing.join("\n").contains("The pictures of moved"));

    value["outcome"] = "equal".into();
    value.as_object_mut().unwrap().remove("difference");
    let places = Places::without_any_app();
    match results::read(&made.save("equal", &value), &places).unwrap() {
        Found::Shadow(shadow) => assert!(shadow.says().contains("are the same")),
        _ => panic!("it is a comparison"),
    }
}

#[test]
fn a_verdict_is_told_as_what_it_means_for_the_failure() {
    let failure: Outcome = serde_json::from_value(json!({
        "result": "crashed",
        "crash": {
            "pid": 1, "process_name": "game.exe", "exception_code": "0xC0000005",
            "summary": "mod.dll+0x1040", "source": "debugger", "at_ms": 0
        }
    }))
    .unwrap();
    let outcome = |value: Value| -> Outcome { serde_json::from_value(value).unwrap() };
    let open = Outcome::default();
    let hung = outcome(json!({ "hung": true }));
    let exited = |code: u32| outcome(json!({ "result": "exited", "exit_code": code }));
    let stopped = outcome(json!({ "result": "stopped", "exit_code": 1 }));
    let killed = outcome(json!({ "result": "killed" }));
    let stop = Stop {
        step: 3,
        kind: "condition".into(),
        expected: "a".into(),
        found: "b".into(),
        hint: None,
    };
    let at = Some(&stop);
    use State::*;
    use Verdict::*;
    for (was, now, verdict, stop, state) in [
        (&failure, &failure, Same, at, Fails),
        (&failure, &failure, Different, None, Fails),
        (&open, &failure, Different, None, Fails),
        (&failure, &hung, Different, None, Fails),
        (&failure, &open, Different, None, Clean),
        (&failure, &stopped, Different, None, Clean),
        (&failure, &exited(0), Different, None, Clean),
        (&failure, &exited(3), Different, None, Fails),
        (&exited(3), &exited(3), Same, None, Fails),
        (&exited(3), &exited(0), Different, None, Clean),
        (&failure, &killed, Different, None, Unknown),
        // Not crashing is not enough to say that it is fixed.
        (&failure, &open, Different, at, Other),
        (&failure, &open, Inconclusive, at, Unknown),
        (&open, &open, Same, None, Clean),
        (&open, &open, Different, at, Other),
        (&open, &exited(0), Different, None, Other),
    ] {
        let result = RunReport {
            case: String::new(),
            verdict,
            why: String::new(),
            expected: was.clone(),
            found: now.clone(),
            run_id: String::new(),
            instance: None,
            generation: None,
            differences: Vec::new(),
            limits: Vec::new(),
            warnings: Vec::new(),
            still_open: false,
            replay: Value::Null,
        };
        let (got, says) = meaning(was, &result, stop);
        assert_eq!(got, state, "{was:?} {now:?} {verdict:?}: {says}");
    }
}

#[test]
fn the_step_of_a_crash_is_told_only_when_the_times_settle_it() {
    let at = |t_ms: u64| step(json!({ "t_ms": t_ms, "port": 1, "req": { "op": "ping" } }));
    let launch = |t_ms: u64, took: Option<u64>| {
        let run = json!({ "id": "r1-1", "exe": "game.exe" });
        let mut rec = step(json!({
            "t_ms": t_ms, "port": 1, "started": run, "req": { "op": "ping" }
        }));
        rec.took_ms = took;
        rec
    };
    let steps = vec![launch(100, Some(50)), at(1000), at(2000)];
    for (ms, step) in [
        (0, Some(1)),
        (849, Some(1)),
        // The second step was sent at about that moment.
        (850, None),
        (899, None),
        (900, Some(2)),
        (5000, Some(3)),
        (u64::MAX, Some(3)),
    ] {
        assert_eq!(last_step_before(&steps, ms), step, "{ms}");
    }
    assert_eq!(last_step_before(&[launch(100, None), at(1000)], 10), None);
    let twice = [launch(0, Some(1)), launch(50, Some(1))];
    assert_eq!(last_step_before(&twice, 10), None);
    assert_eq!(last_step_before(&[at(1)], 10), None);
}

#[test]
fn a_long_log_keeps_its_end() {
    let long: String = (0..60_000).map(|i| format!("line {i}\n")).collect();
    let made = Made::of("long", &[Extra::Logs], |crash| {
        let log = &mut crash.run.evidence.as_mut().unwrap().logs[0];
        std::fs::write(&log.path, &long).unwrap();
        log.to = Some(long.len() as u64);
    });
    let report = made.report(&[]);
    let log = &report.texts[0];
    assert!(log.text.len() <= MAX_TEXT && log.text.starts_with("line "));
    assert!(log.text.ends_with("line 59999\n"));
    assert_eq!(log.cut as usize + log.text.len(), long.len());
    assert!(html::page(&report).contains("Only its end"));
}

#[test]
fn nothing_is_overwritten_by_surprise() {
    let made = Made::new("write");
    let result = made.save("broken", &again(&made.file, true));
    let opts = made.opts(&[&result]);
    let run = |opts: &Options| made.ann.on(|| write(opts));
    run(&opts).unwrap();
    assert!(said(run(&opts)).contains("--force"));
    let force = |change: &dyn Fn(&mut Options)| {
        let mut opts = Options {
            force: true,
            ..opts.clone()
        };
        change(&mut opts);
        run(&opts)
    };
    force(&|_| {}).unwrap();
    for source in [&result, &made.file] {
        let refused = said(force(&|o| o.out.clone_from(source)));
        assert!(refused.contains("made from"), "{refused}");
        let refused = said(force(&|o| o.json = Some(source.clone())));
        assert!(refused.contains("made from"), "{refused}");
    }
    let refused = said(force(&|o| o.json = Some(o.out.clone())));
    assert!(refused.contains("same file"), "{refused}");
}

#[test]
fn an_imported_case_is_reported_by_its_id() {
    let made = Made::new("kept");
    let id = made.ann.import(&made.file).unwrap().id;
    let opts = Options {
        case: id.clone(),
        ..made.opts(&[])
    };
    let report = made.try_build(&opts).unwrap();
    assert_eq!(report, made.report(&[]));
    assert_eq!(report.case.id, id);
    // Where the app is here is known now, so its folder is hidden too.
    let log = &report.texts[0].text;
    assert!(
        log.starts_with("loading <vink:app_dir>\\game.log\n"),
        "{log}"
    );
}

#[test]
fn a_damaged_case_gives_no_report() {
    let made = Made::new("damaged");
    let mut files = unzip(&made.file);
    files.last_mut().unwrap().1[0] ^= 1;
    rezip(&made.file, &files);
    let opts = made.opts(&[]);
    assert!(said(made.ann.on(|| write(&opts))).contains("damaged"));
    assert!(!opts.out.exists());
}
