use std::os::windows::process::CommandExt;
use std::time::Instant;

use super::*;
use crate::process::{LaunchSpec, launch_app};

const DAY: u64 = MS_PER_DAY;
const UNLIMITED: Limits = Limits { days: 0, bytes: 0 };

struct Temp(PathBuf);

impl Temp {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "vink-history-{tag}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn store(&self) -> Store {
        let store = store_at(&self.0);
        store.create().unwrap();
        store
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = crate::instances::remove_store(&self.0);
    }
}

fn store_at(dir: &Path) -> Store {
    Store {
        runs: dir.join("history"),
        evidence: dir.join("dumps"),
        protected: None,
    }
}

/// The record of a run that started at `started_ms` and exited right away.
fn record(run_id: &str, started_ms: u64) -> Record {
    Record {
        format: FORMAT,
        agent: Agent {
            pid: 1,
            started: 1,
            port: 1,
        },
        alive: BTreeMap::new(),
        keep: Vec::new(),
        run: RunInfo {
            run_id: run_id.into(),
            exe: r"C:\Game\game.exe".into(),
            started_ms,
            ended_ms: Some(started_ms),
            result: Some(RunResult::Exited),
            exit_code: Some(0),
            ..Default::default()
        },
    }
}

fn open(run_id: &str, started_ms: u64) -> Record {
    let mut record = record(run_id, started_ms);
    record.run.ended_ms = None;
    record.run.result = None;
    record.run.exit_code = None;
    record.run.running = true;
    record
}

fn nothing_runs(_: u32, _: u64) -> bool {
    false
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = files_in(dir).unwrap().into_iter().map(|f| f.name).collect();
    names.sort();
    names
}

#[test]
fn only_run_ids_become_file_names() {
    for good in ["r1-1", "rmlq2z8f1-64", "r1234-1"] {
        assert!(check_run_id(good).is_ok(), "{good}");
    }
    for bad in [
        "",
        "r",
        "r1",
        "r1-",
        "r-1",
        "R1-1",
        r"r1-1\x",
        "r1-1/../x",
        "r1-1.json",
        "r..-1",
        "r1-1-2",
        "x1-1",
        &format!("r1-{}", "1".repeat(64)),
    ] {
        assert!(check_run_id(bad).is_err(), "{bad}");
        let temp = Temp::new("bad-id");
        assert!(temp.store().write(&record(bad, 1)).is_err(), "{bad}");
        assert_eq!(names(&temp.store().runs), [""; 0]);
    }
}

#[test]
fn what_to_delete_is_said_in_one_way() {
    let ids = || vec!["r1-1".to_string()];
    assert!(Selector::new(ids(), None, false).is_ok());
    assert!(Selector::new(vec![], Some(0), false).is_ok());
    assert!(Selector::new(vec![], None, true).is_ok());
    assert!(Selector::new(vec![], None, false).is_err());
    assert!(Selector::new(ids(), None, true).is_err());
    assert!(Selector::new(ids(), Some(1), false).is_err());
    assert!(Selector::new(vec![r"..\x".into()], None, false).is_err());
}

#[test]
fn a_run_without_an_end_is_unknown_once_its_agent_is_gone() {
    let mut lost = open("r1-1", 5);
    lost.alive = [(70, 700)].into();
    // Its agent still looks after it.
    let run = lost.clone().view(&|pid, _| pid == 1);
    assert!(run.running && run.result.is_none() && run.from_history);
    // The agent is gone, and the app goes on.
    let run = lost
        .clone()
        .view(&|pid, started| (pid, started) == (70, 700));
    assert!(run.running && run.result.is_none());
    assert!(run.result_note.unwrap().contains("agent"));
    // Both are gone. Neither a crash nor an exit can be told.
    let run = lost.clone().view(&nothing_runs);
    assert!(!run.running);
    assert_eq!(run.result, Some(RunResult::Unknown));
    assert_eq!((run.ended_ms, run.exit_code), (None, None));
    // A crash that was already written down is still one.
    lost.run.crash = Some(crate::crash::report_from_exit_code(
        70,
        "game.exe".into(),
        0xC000_0005,
        None,
    ));
    assert_eq!(lost.view(&nothing_runs).result, Some(RunResult::Crashed));
}

#[test]
fn what_waits_is_written_before_the_history_is_tidied() {
    let temp = Temp::new("backlog");
    let store = temp.store();
    let (tx, rx) = channel();
    let send = |n: u32, warning: &str, captured: Option<Captured>| {
        let mut record = record(&format!("r1-{n}"), 5);
        record.run.warnings = vec![warning.into()];
        tx.send(Job::Write(Box::new(record), captured)).unwrap();
    };
    (0..10).for_each(|n| send(n, "old", None));
    (0..9).for_each(|n| send(n, "new", None));
    let (done, flushed) = channel();
    tx.send(Job::Flush(done)).unwrap();
    send(10, "after", None);
    drop(tx);
    let mut tidied = Vec::new();
    write_records(&store, &rx, || {
        tidied.push((flushed.try_iter().count(), names(&store.runs).len()));
        assert_eq!(
            flushed.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        );
    });
    // Once for all, each run was written once, and the last one was after
    // what the flush waited for.
    assert_eq!(tidied, [(10, 11)]);
    let runs = runs_in(&temp.0);
    let warning = |n: u32| runs[&format!("r1-{n}")].warnings[0].as_str();
    assert_eq!(
        [warning(0), warning(9), warning(10)],
        ["new", "old", "after"]
    );
}

#[test]
fn old_runs_go_first_and_open_ones_stay() {
    let temp = Temp::new("age");
    let store = temp.store();
    let now = 100 * DAY;
    store.write(&record("r1-1", now - 31 * DAY)).unwrap();
    store.write(&record("r1-2", now - 29 * DAY)).unwrap();
    store.write(&open("r1-3", now - 90 * DAY)).unwrap();
    std::fs::write(store.evidence.join("r1-1-pid7.dmp"), "dump").unwrap();
    std::fs::write(store.evidence.join("r1-2-pid7.dmp"), "dump").unwrap();
    // Nobody's, and as old as this test.
    std::fs::write(store.evidence.join("r9-9-last-frame.png"), "png").unwrap();

    store.prune(UNLIMITED, now).unwrap();
    assert_eq!(names(&store.runs).len(), 3);
    let month = Limits { days: 30, bytes: 0 };
    store.prune(month, now).unwrap();
    assert_eq!(names(&store.runs), ["r1-2.json", "r1-3.json"]);
    assert_eq!(
        names(&store.evidence),
        ["r1-2-pid7.dmp", "r9-9-last-frame.png"]
    );
    store.prune(month, now_ms() + 31 * DAY).unwrap();
    assert_eq!(names(&store.runs), ["r1-3.json"]);
    assert_eq!(names(&store.evidence), [""; 0]);
}

#[test]
fn the_size_limit_counts_what_was_kept_and_spares_the_last_run() {
    let temp = Temp::new("size");
    let store = temp.store();
    for n in 1..=3 {
        let id = format!("r1-{n}");
        store.write(&record(&id, n * 1000)).unwrap();
        let dump = store.evidence.join(format!("{id}-pid7.dmp"));
        std::fs::write(dump, vec![0; 10_000]).unwrap();
    }
    // `r1-1` is not the start of `r1-10`.
    store.write(&record("r1-10", 4000)).unwrap();
    let limit = |bytes| Limits { days: 0, bytes };
    store.prune(limit(25_000), 5000).unwrap();
    assert_eq!(names(&store.runs), ["r1-10.json", "r1-2.json", "r1-3.json"]);
    assert_eq!(names(&store.evidence), ["r1-2-pid7.dmp", "r1-3-pid7.dmp"]);
    store.prune(limit(1), 5000).unwrap();
    assert_eq!(names(&store.runs), ["r1-10.json"]);
    assert_eq!(names(&store.evidence), [""; 0]);
}

#[test]
fn deleting_runs_takes_their_files_and_nothing_else() {
    let temp = Temp::new("forget");
    let store = temp.store();
    let mine = temp.0.join("mine.txt");
    std::fs::write(&mine, "not the history's").unwrap();
    let mut lying = record("r1-1", 1000);
    // A record is not trusted to say which files are its own.
    lying.run.evidence = Some(Evidence {
        output: Some(mine.display().to_string()),
        ..Default::default()
    });
    store.write(&lying).unwrap();
    store.write(&record("r1-2", 2000)).unwrap();
    store.write(&open("r1-3", 3000)).unwrap();
    std::fs::write(store.evidence.join("r1-1-output.json"), "{}").unwrap();
    std::fs::write(store.runs.join("r1-4.json"), "{ half").unwrap();

    let agent_runs = |pid: u32, _: u64| pid == 1;
    let one = Selector::Runs(vec!["r1-1".into(), "r1-3".into()]);
    let done = store.forget(&one, 5000, &agent_runs).unwrap();
    assert_eq!(done.removed, ["r1-1"]);
    assert!(done.freed_bytes > 2);
    assert_eq!(done.kept.len(), 1);
    assert_eq!(done.kept[0].run_id, "r1-3");
    assert!(mine.exists());
    assert_eq!(names(&store.evidence), [""; 0]);

    // One that its agent left open can go, like a file that is no record.
    let done = store.forget(&Selector::All, 5000, &nothing_runs).unwrap();
    assert_eq!(done.removed, ["r1-2", "r1-3"]);
    assert_eq!(names(&store.runs), [""; 0]);
    assert!(mine.exists());
}

#[test]
fn a_damaged_record_hides_no_other() {
    let temp = Temp::new("damaged");
    let store = temp.store();
    store.write(&record("r1-1", 1000)).unwrap();
    std::fs::write(store.runs.join("r1-2.json"), "{\"format\":1,").unwrap();
    std::fs::copy(store.runs.join("r1-1.json"), store.runs.join("r1-3.json")).unwrap();
    std::fs::write(store.runs.join("r1-4.tmp"), "half").unwrap();
    let mut newer = record("r1-5", 1000);
    newer.format = FORMAT + 1;
    store.write(&newer).unwrap();

    let past = past_in(&[store.clone(), store_at(&temp.0.join("nowhere"))]);
    assert_eq!(past.runs.len(), 1);
    assert_eq!(past.runs[0].run_id, "r1-1");
    assert_eq!(past.unreadable.len(), 3, "{:?}", past.unreadable);

    // Only what nobody can be writing anymore.
    store.tidy(now_ms());
    assert!(store.runs.join("r1-4.tmp").exists());
    store.tidy(now_ms() + 120_000);
    assert!(!store.runs.join("r1-4.tmp").exists());
}

#[test]
fn a_store_is_never_a_link() {
    let temp = Temp::new("link");
    let outside = temp.0.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("r1-1.json"), "theirs").unwrap();
    // A junction needs no special rights, unlike a symbolic link.
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(temp.0.join("history"))
        .arg(&outside)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let store = store_at(&temp.0);
    assert!(store.create().is_err());
    assert!(store.records().is_err());
    let what = Selector::All;
    assert!(store.forget(&what, now_ms(), &nothing_runs).is_err());
    assert!(outside.join("r1-1.json").exists());
}

#[test]
fn the_elevated_store_is_in_program_files_and_only_readable() {
    let store = Store::elevated().unwrap();
    let root = store.protected.clone().unwrap();
    let sid = crate::transport::current_user_sid_string().unwrap();
    assert!(root.ends_with(Path::new(r"vink\history").join(&sid)));
    assert!(
        root.starts_with(
            system_folder(&windows::Win32::UI::Shell::FOLDERID_ProgramFilesX64).unwrap()
        )
    );
    assert!(store.runs.starts_with(&root) && store.evidence.starts_with(&root));

    // The same access on a folder of this test, whose owner cannot be an
    // administrator here: not even the owner writes in it.
    let temp = Temp::new("dacl");
    let dir = temp.0.join(r"vink\history\user");
    let sddl = protected_dacl(&sid);
    create_protected(&dir, &sddl).unwrap();
    create_protected(&dir, &sddl).unwrap();
    assert!(files_in(&dir).is_ok());
    if !crate::setup::is_current_process_elevated() {
        assert!(std::fs::write(dir.join("r1-1.json"), "mine").is_err());
        let opened = std::process::Command::new("icacls")
            .arg(&dir)
            .args(["/grant", &format!("*{sid}:F")])
            .output()
            .unwrap();
        assert!(!opened.status.success(), "{opened:?}");
    }
}

#[test]
fn settings_that_make_no_sense_do_not_stop_the_agent() {
    let with = |pairs: &'static [(&str, &str)]| {
        Settings::read(|name| {
            let found = pairs.iter().find(|(n, _)| *n == name);
            found.map(|(_, value)| value.to_string())
        })
    };
    let default = with(&[]);
    assert!(default.recording);
    assert_eq!(default.keep, DEFAULT_KEEP);
    assert_eq!(default.limits.days, 30);
    assert_eq!(default.limits.bytes, 512 << 20);
    assert_eq!(
        with(&[(DAYS_ENV, "lots"), (MB_ENV, ""), (KEEP_ENV, "dumps")]),
        default
    );
    let set = with(&[
        (OFF_ENV, "off"),
        (DAYS_ENV, "0"),
        (MB_ENV, "1"),
        (KEEP_ENV, "output, dump"),
    ]);
    assert!(!set.recording);
    assert_eq!((set.limits.days, set.limits.bytes), (0, 1 << 20));
    assert_eq!(set.keep, [Keep::Output, Keep::Dump]);
    assert_eq!(with(&[(KEEP_ENV, "none")]).keep, []);
}

#[test]
fn what_a_client_says_of_a_launch_is_checked() {
    let said = LaunchContext {
        profile: Some("game".into()),
        profile_sha256: Some("a".repeat(64)),
        generation: Some("g-0123456789abcdef".into()),
        generation_changed: true,
        initial_state: Some(InitialState::saved("level3", Some("s-12ab".into()))),
        keep: Some(vec![]),
    };
    assert_eq!(said.checked(), said);
    let env = [("TOKEN".to_string(), "secret".to_string())].into();
    let origin = Origin::of(&said, &env);
    assert_eq!(origin.env_names, ["TOKEN"]);
    assert_eq!(origin.generation, said.generation);

    let odd = LaunchContext {
        profile: Some("x".repeat(MAX_TEXT + 1)),
        profile_sha256: Some("not a hash".into()),
        generation: Some(r"g-..\x".into()),
        initial_state: Some(InitialState::saved("a\nb", Some("12ab".into()))),
        ..Default::default()
    }
    .checked();
    assert_eq!(
        (odd.profile, odd.profile_sha256, odd.generation),
        (None, None, None)
    );
    let state = odd.initial_state.unwrap();
    assert_eq!(state.kind, StartedFrom::Saved);
    assert_eq!((state.id, state.name), (None, None));
}

#[test]
fn a_saved_state_without_a_list_of_files_says_it_has_no_id() {
    let old = InitialState::saved("level3", None);
    assert_eq!(old.id, None);
    assert!(old.note.is_some());
    // A launch without context says nothing it does not know.
    let origin = serde_json::to_value(Origin::of(&Default::default(), &BTreeMap::new())).unwrap();
    assert_eq!(origin["initial_state"], json!({ "kind": "unknown" }));
    assert!(origin["generation"].is_null() && origin.get("generation").is_some());
}

#[test]
fn the_agent_knows_better_than_the_history() {
    let live = vec![json!({ "run_id": "r2-1", "started_ms": 30, "running": true })];
    let mut labelled = record("r1-2", 20).run;
    labelled.label = Some("game@b".into());
    let past = vec![record("r2-1", 30).run, labelled, record("r1-1", 10).run];
    let ids = |list: &Value| -> Vec<String> {
        let runs = list["runs"].as_array().unwrap().iter();
        runs.map(|r| r["run_id"].as_str().unwrap().to_string())
            .collect()
    };
    let all = merge(live.clone(), past.clone(), &Whose::Everyone, 10).unwrap();
    assert_eq!(ids(&all), ["r1-1", "r1-2", "r2-1"]);
    assert_eq!(all["runs"][2]["running"], true);
    let last = merge(live, past.clone(), &Whose::Everyone, 1).unwrap();
    assert_eq!(
        (ids(&last), &last["older"]),
        (vec!["r2-1".into()], &json!(2))
    );
    let one = merge(Vec::new(), past, &Whose::Label("game@b".into()), 10).unwrap();
    assert_eq!(ids(&one), ["r1-2"]);
    let text = render_list_text(&one).unwrap();
    assert!(text.contains("r1-2") && text.contains("exited"), "{text}");
}

#[test]
fn a_run_says_which_of_its_files_are_gone_and_where_its_state_is() {
    let temp = Temp::new("missing");
    let here = temp.0.join("r1-1-last-frame.png");
    std::fs::write(&here, "png").unwrap();
    let mut run = record("r1-1", 10).run;
    let mut crash = crate::crash::report_from_exit_code(
        7,
        "game.exe".into(),
        0xC000_0005,
        Some(here.display().to_string()),
    );
    let gone = temp.0.join("r1-1-pid7.dmp").display().to_string();
    crash.minidump_path = Some(gone.clone());
    run.crash = Some(crash);
    let states = [
        (("r1-1".to_string(), 10), "failed-r1-1".to_string()),
        // Another agent's run, from when ids were used again.
        (("r1-1".to_string(), 99), "failed-r1-1-99".to_string()),
    ];
    let mut value = serde_json::to_value(&run).unwrap();
    complete(&mut value, &states.into());
    assert_eq!(value["evidence"]["missing"], json!([gone]));
    assert_eq!(value["evidence"]["failed_state"], "failed-r1-1");
    // What the client adds is still a run for every other reader.
    assert!(serde_json::from_value::<RunInfo>(value).is_ok());
}

// ---------------------------------------------------------------------------
// Agents that end and start again, as copies of this test program
// ---------------------------------------------------------------------------

/// What the copy does, and where its history is.
const ROLE: &str = "VINK_TEST_HISTORY_ROLE";
const DIR: &str = "VINK_TEST_HISTORY_DIR";
const REPORT: &str = "REPORT ";
const SECRET: &str = "not-for-the-disk";

/// Starts an agent's history in `dir`, does `role` and ends as a killed agent
/// would: without a word. Returns what the role reported.
fn agent(dir: &Path, role: &str) -> Value {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // Files and not pipes: what outlives the agent may hold them open.
    let (said, errors) = (dir.join("stdout.txt"), dir.join("stderr.txt"));
    std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "history::tests::agent_process", "--nocapture"])
        .env(ROLE, role)
        .env(DIR, dir)
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(std::fs::File::create(&said).unwrap())
        .stderr(std::fs::File::create(&errors).unwrap())
        .status()
        .unwrap();
    let read = |path| String::from_utf8_lossy(&std::fs::read(path).unwrap()).into_owned();
    let text = read(&said);
    let report = text.lines().find_map(|l| l.split_once(REPORT));
    let (_, report) = report.unwrap_or_else(|| panic!("{role} failed: {text}\n{}", read(&errors)));
    serde_json::from_str(report).unwrap()
}

/// Launches `cmd /c <command>`, or a process that lasts a minute.
fn launch(command: Option<&str>, keep: Option<Vec<Keep>>) -> String {
    let (exe, args) = match command {
        Some(command) => ("cmd.exe", vec!["/c".into(), command.to_string()]),
        None => (
            "ping.exe",
            ["-n", "60", "127.0.0.1"].map(String::from).into(),
        ),
    };
    let launched = launch_app(LaunchSpec {
        exe: &format!(r"C:\Windows\System32\{exe}"),
        args: &args,
        env: &[("TOKEN".to_string(), SECRET.to_string())].into(),
        working_dir: None,
        wait_process: None,
        timeout_ms: 5_000,
        run_as_invoker: false,
        elevated: false,
        hide_rdp: false,
        gamepad: false,
        input: Default::default(),
        steam: false,
        instance: None,
        own_programs: false,
        capture_output: command.is_some(),
        label: None,
        crash_monitor: false,
        handover_ms: None,
        context: LaunchContext {
            profile: Some("game".into()),
            keep,
            ..Default::default()
        },
    });
    launched.unwrap().run_id.unwrap()
}

fn wait_result(run_id: &str) -> RunInfo {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let run = crate::runs::info(run_id).unwrap();
        if run.result.is_some() {
            return run;
        }
        assert!(Instant::now() < deadline, "{run_id} never ended: {run:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Not a test on its own: the agents of the tests below.
#[test]
fn agent_process() {
    let (Some(role), Some(dir)) = (std::env::var_os(ROLE), std::env::var_os(DIR)) else {
        return;
    };
    let settings = Settings {
        recording: true,
        limits: UNLIMITED,
        keep: DEFAULT_KEEP.into(),
    };
    start_in(Ok(store_at(Path::new(&dir))), 7, settings);
    let report = match role.to_str().unwrap() {
        "start" => json!(crate::runs::list(None)),
        "many" => {
            let crashed = launch(Some("exit -1073741819"), None);
            wait_result(&crashed);
            let mut ids = vec![crashed.clone()];
            for n in 0..66 {
                let id = launch(Some(&format!("exit {n}")), None);
                wait_result(&id);
                ids.push(id);
            }
            let known = crate::runs::list(None).len();
            json!({ "ids": ids, "known": known, "knows_crash": crate::runs::info(&crashed).is_ok() })
        }
        "output" => {
            let id = launch(Some("echo a line to keep"), Some(vec![Keep::Output]));
            json!(wait_result(&id).evidence)
        }
        "abandon" => json!([launch(None, None), launch(None, None)]),
        "go_on" => {
            let runs = crate::runs::list(None);
            let [stopped, failed] = &runs[..] else {
                panic!("{runs:?}")
            };
            crate::runs::stop(&stopped.run_id, Duration::ZERO).unwrap();
            end_with(failed.processes[0].pid, 0xC000_0005);
            let results = [&stopped.run_id, &failed.run_id].map(|id| wait_result(id).result);
            json!({ "runs": runs, "results": results })
        }
        other => panic!("{other}"),
    };
    flush();
    println!("\n{REPORT}{report}");
    std::process::exit(0);
}

/// Ends a process of these tests with this exit code.
fn end_with(pid: u32, code: u32) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    unsafe {
        let process = OpenProcess(PROCESS_TERMINATE, false, pid).unwrap();
        TerminateProcess(process, code).unwrap();
        CloseHandle(process).unwrap();
    }
}

/// The runs in `dir`'s history, by id, read as a client does.
fn runs_in(dir: &Path) -> BTreeMap<String, RunInfo> {
    let past = past_in(&[store_at(dir)]);
    assert_eq!(past.unreadable, [""; 0]);
    let runs = past.runs.into_iter();
    runs.map(|run| (run.run_id.clone(), run)).collect()
}

#[test]
fn a_crash_outlives_the_last_64_runs_and_its_agent() {
    let temp = Temp::new("many");
    let first = agent(&temp.0, "many");
    let ids: Vec<String> = serde_json::from_value(first["ids"].clone()).unwrap();
    assert_eq!(first["known"], 64);
    assert_eq!(first["knows_crash"], false);

    let after_first = runs_in(&temp.0);
    assert_eq!(after_first.len(), 67);
    let crash = &after_first[&ids[0]];
    assert_eq!(crash.result, Some(RunResult::Crashed));
    assert_eq!(crash.crash.as_ref().unwrap().exception_code, "0xC0000005");
    for (n, id) in ids[1..].iter().enumerate() {
        let run = &after_first[id];
        assert_eq!(run.result, Some(RunResult::Exited), "{run:?}");
        assert_eq!(run.exit_code, Some(n as u32));
    }

    // Another agent repeats no id, and changes nothing of what ended.
    let second = agent(&temp.0, "many");
    let after_second = runs_in(&temp.0);
    assert_eq!(after_second.len(), 134);
    assert_ne!(second["ids"][0], first["ids"][0]);
    let same = serde_json::to_value(&after_second[&ids[0]]).unwrap();
    assert_eq!(same, serde_json::to_value(crash).unwrap());

    // Only the names of the variables, in any file.
    let store = store_at(&temp.0);
    for item in files_in(&store.runs).unwrap() {
        let text = std::fs::read_to_string(&item.path).unwrap();
        assert!(!text.contains(SECRET), "{}", item.name);
        assert!(text.contains("TOKEN"), "{}", item.name);
    }
}

#[test]
fn the_output_is_kept_only_when_asked() {
    let temp = Temp::new("output");
    let evidence = agent(&temp.0, "output");
    let path = evidence["output"].as_str().unwrap();
    let kept: RunOutput = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert!(
        kept.stdout.iter().any(|l| l.contains("a line to keep")),
        "{kept:?}"
    );
    agent(&temp.0, "many");
    assert_eq!(names(&store_at(&temp.0).evidence).len(), 1);
}

#[test]
fn a_run_goes_on_under_the_same_id_with_the_next_agent() {
    let temp = Temp::new("go-on");
    let ids: Vec<String> = serde_json::from_value(agent(&temp.0, "abandon")).unwrap();
    // Nobody looks after them, and a client can tell.
    for run in runs_in(&temp.0).values() {
        assert!(run.running && run.result_note.is_some(), "{run:?}");
    }
    let next = agent(&temp.0, "go_on");
    for (run, id) in next["runs"].as_array().unwrap().iter().zip(&ids) {
        assert_eq!(run["run_id"], id.as_str());
        assert_eq!(run["running"], true);
        assert_eq!(run["origin"]["profile"], "game");
    }
    assert_eq!(next["results"], json!(["stopped", "crashed"]));
    let runs = runs_in(&temp.0);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[&ids[0]].result, Some(RunResult::Stopped));
    assert_eq!(runs[&ids[1]].result, Some(RunResult::Crashed));
}

#[test]
fn a_run_nobody_saw_end_stays_unknown() {
    let temp = Temp::new("unknown");
    let ids: Vec<String> = serde_json::from_value(agent(&temp.0, "abandon")).unwrap();
    for run in runs_in(&temp.0).values() {
        // Even with a code that would say something to somebody looking.
        end_with(run.processes[0].pid, 0xC000_0005);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while runs_in(&temp.0).values().any(|r| r.running) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    // To a client first, and then written down by the next agent.
    for restarted in [false, true] {
        if restarted {
            assert_eq!(agent(&temp.0, "start"), json!([]));
        }
        let runs = runs_in(&temp.0);
        for id in &ids {
            let run = &runs[id];
            assert_eq!(run.result, Some(RunResult::Unknown));
            assert!(run.crash.is_none() && run.exit_code.is_none());
            assert!(run.ended_ms.is_none() && run.result_note.is_some());
        }
    }
    let written = store_at(&temp.0).records().unwrap().runs;
    assert!(
        written
            .iter()
            .all(|(r, _)| r.run.result == Some(RunResult::Unknown))
    );
}
