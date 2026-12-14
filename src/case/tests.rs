use std::cell::RefCell;
use std::io::{Read, Write};

use serde_json::{Value, json};

use super::export::{Made, make};
use super::package::{CASE_FILE, Outcome};
use super::run::{Ready, goes_on, judge, play};
use super::*;
use crate::history::{LaunchContext, RunResult};
use crate::instances::elsewhere;
use crate::protocol::{AgentRequest, AgentResponse};
use crate::recorder::{Blocked, Note, Recorded};
use crate::replay::{self, ReplayOptions, Session as _, fake};
use crate::runs::RunInfo;

/// No agent answers here.
const PORT: u16 = 1;
const MB: u64 = 64;
const IMAGE: &str = "not really a PNG";

pub struct Temp(pub PathBuf);

impl Temp {
    pub fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "vink-case-{tag}-{}-{}",
            std::process::id(),
            instances::now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = instances::remove_store(&self.0);
    }
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// Somebody's computer: the game installed in a folder, and their vink.
pub struct Computer {
    pub root: PathBuf,
    profile: PathBuf,
}

impl Computer {
    pub fn new(temp: &Temp, owner: &str) -> Self {
        let root = temp.0.join(owner);
        write(&root.join(r"Space\game.exe"), "the game, version 1");
        write(&root.join(r"Space\data\levels.txt"), "levels");
        write(&root.join(r"build\mod.dll"), "the mod that fails");
        let path = |p: &str| root.join(p).display().to_string().replace('\\', "/");
        let profile = root.join("game.toml");
        let text = format!(
            r#"
[app]
name = "game"
launch_exe = "{exe}"
args = ["--log", "{log}"]
[session]
startup_apps = true
port = 47999
[instances]
folders = ["{{app_dir}}"]
env = {{ SPACE_KEY = "hunter2", SPACE_HOME = "{{instance_dir}}/home" }}
[state]
paths = ["{{app_dir}}/saves", "{{instance_dir}}/home"]
[[deploy]]
from = "{build}"
to = "{{app_dir}}/mods"
"#,
            exe = path("Space/game.exe"),
            log = path("Space/game.log"),
            build = path("build"),
        );
        write(&profile, &text);
        Self { root, profile }
    }

    fn spec(&self) -> String {
        self.profile.display().to_string()
    }

    fn exe(&self) -> PathBuf {
        self.root.join(r"Space\game.exe")
    }

    pub fn prof(&self) -> Profile {
        load_profile(&self.spec()).unwrap().1
    }

    /// Where an instance keeps its version of a file below `root`.
    fn own(&self, store: &Path, path: &str) -> PathBuf {
        let path = self.root.join(path).display().to_string();
        store.join(path.replacen(':', "", 1))
    }

    pub fn on<T>(&self, work: impl FnOnce() -> T) -> T {
        elsewhere::with(&self.root.join("vink"), work)
    }

    /// Makes a generation with this text as its mod, and answers its id.
    pub fn build(&self, text: &str) -> String {
        write(&self.root.join(r"build\mod.dll"), text);
        generation::create(&self.spec(), None).unwrap().info.id
    }

    fn cases(&self) -> PathBuf {
        self.root.join(r"vink\cases")
    }

    pub fn import(&self, file: &Path) -> Result<ImportReport> {
        self.import_for(file, &self.exe(), false)
    }

    fn import_for(&self, file: &Path, exe: &Path, any_base: bool) -> Result<ImportReport> {
        let opts = ImportOptions {
            file: file.into(),
            exe: Some(exe.into()),
            allow_other_base: any_base,
            max_mb: MB,
        };
        self.on(|| import(&opts))
    }
}

pub fn step(value: Value) -> Recorded {
    serde_json::from_value(value).unwrap()
}

fn run_ref(id: &str) -> Value {
    json!({ "id": id, "label": "game@b", "instance": "b", "exe": "game.exe" })
}

pub fn target(id: &str) -> Value {
    // Each run has a window of its own.
    let pid = if id == "r1-1" { 50 } else { 60 };
    json!({
        "run": run_ref(id),
        "window": {
            "hwnd": pid, "pid": pid, "process": "game.exe", "title": "Space",
            "size": [816, 639], "client": [800, 600]
        }
    })
}

fn launch(id: &str, exe: &str, context: Value) -> Recorded {
    step(json!({
        "t_ms": 0, "port": 47291, "v": 2,
        "req": {
            "op": "launch", "exe": exe, "args": ["--token", "launch-secret"],
            "env": { "SPACE_KEY": "hunter2" }, "label": "game@b", "context": context
        },
        "started": run_ref(id),
    }))
}

/// A run that crashed, as it was recorded.
pub struct Crash {
    pub recorded: Vec<Recorded>,
    pub folder: PathBuf,
    pub run: RunInfo,
}

impl Crash {
    pub fn new(on: &Computer) -> Self {
        let exe = on.exe().display().to_string();
        let store = on.on(|| instances::store_dir(&on.exe(), "b").unwrap());
        let saves = on.own(&store, r"Space\saves");
        write(&saves.join("slot1.sav"), "my precious save");
        std::fs::create_dir_all(saves.join("empty")).unwrap();
        write(&store.join(r"data\home\settings.ini"), "volume=3");
        let (generation, state) = on.on(|| {
            let made = generation::create(&on.spec(), None).unwrap();
            state::save(PORT, &on.spec(), "b", "before-boss", false).unwrap();
            let (entry, _) = state::with_files(&on.prof()).unwrap().remove(0);
            (made.info.id, entry.info.files_sha256.unwrap())
        });
        let context = json!({
            "profile": "game", "generation": generation,
            "initial_state": {
                "kind": "saved", "name": "before-boss", "id": format!("s-{state}")
            }
        });
        let folder = on.root.join("recordings");
        let dump = |name: &str| on.root.join("dumps").join(name);
        write(&folder.join("bug.1.png"), IMAGE);
        write(&dump("r1-1.dmp"), "memory");
        write(&dump("r1-1.png"), IMAGE);
        let typed = on.root.join(r"Space\levels\1.txt").display().to_string();
        let recorded = vec![
            launch("r1-1", &exe, context),
            step(json!({
                "t_ms": 900, "port": 47291, "v": 2, "req": { "op": "ping" },
                "target": target("r1-1"),
                "wait": [{ "on": "image", "file": "bug.1.png" }],
            })),
            step(json!({
                "t_ms": 1000, "port": 47291, "v": 2,
                "req": {
                    "op": "type_text", "text": typed, "hold_ms": 1, "delay_ms": 1,
                    "run_id": "r1-1"
                },
                "target": target("r1-1"),
            })),
        ];
        // After the files above were written.
        let started = instances::now_ms() + 60_000;
        let run = serde_json::from_value(json!({
            "run_id": "r1-1", "label": "game@b", "instance": "b", "exe": exe,
            "started_ms": started, "ended_ms": started + 2_000,
            "running": false, "processes": [], "output_captured": false,
            "result": "crashed",
            "crash": {
                "pid": 50, "process_name": "game.exe", "exception_code": "0xC0000005",
                "faulting_module": "mod.dll", "faulting_offset": "0x1040",
                "minidump_path": dump("r1-1.dmp"), "last_frame_path": dump("r1-1.png"),
                "summary": "exception 0xC0000005 in mod.dll+0x1040",
                "source": "debugger", "at_ms": 5
            },
            "evidence": { "failed_state": "failed-r1-1" },
        }))
        .unwrap();
        Self {
            recorded,
            folder,
            run,
        }
    }

    pub fn make(&self, on: &Computer, include: &[Extra]) -> Result<Made> {
        let opts = ExportOptions {
            include: include.to_vec(),
            ..Default::default()
        };
        on.on(|| make(&self.recorded, &self.folder, &self.run, &on.prof(), &opts))
    }

    /// A case with the build, the state and the variables, in a file.
    pub fn file(&self, on: &Computer) -> PathBuf {
        let out = on.root.join("bug.zip");
        let all = [Extra::State, Extra::Generation, Extra::Env];
        self.make(on, &all).unwrap().write(&out, true).unwrap();
        out
    }
}

pub type Files = Vec<(String, Vec<u8>)>;

pub fn unzip(file: &Path) -> Files {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(file).unwrap()).unwrap();
    (0..zip.len())
        .map(|i| {
            let mut entry = zip.by_index(i).unwrap();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).unwrap();
            (entry.name().unwrap().to_string(), bytes)
        })
        .collect()
}

pub fn rezip(to: &Path, files: &Files) {
    let mut zip = zip::ZipWriter::new(std::fs::File::create(to).unwrap());
    for (name, bytes) in files {
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file(name.as_str(), options).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap();
}

pub fn said<T>(result: Result<T>) -> String {
    format!("{:#}", result.err().expect("it should have failed"))
}

#[test]
fn a_case_has_nothing_private_unless_it_is_asked_for() {
    let temp = Temp::new("private");
    let ann = Computer::new(&temp, "ann");
    let made = Crash::new(&ann).make(&ann, &[]).unwrap();
    let out = ann.root.join("bug.zip");
    made.write(&out, false).unwrap();

    let files = unzip(&out);
    let names: Vec<&str> = files.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        [
            CASE_FILE,
            "evidence/last-frame.png",
            "images/1.png",
            "profile.json",
            "recording.jsonl"
        ]
    );
    let root = ann.root.display().to_string();
    for (name, bytes) in &files {
        let text = String::from_utf8_lossy(bytes).replace(r"\\", r"\");
        for secret in ["hunter2", "launch-secret", "my precious", &root] {
            assert!(!text.contains(secret), "{secret} is in {name}: {text}");
        }
    }
    let view = made.view();
    assert_eq!(view.types, [r"<vink:app_dir>\levels\1.txt"]);
    let left_out = view.left_out.join("\n");
    for what in [
        "saved state",
        "generation",
        "dump",
        "SPACE_KEY",
        "startup",
        "deploy",
    ] {
        assert!(left_out.contains(what), "{what}: {left_out}");
    }
    // The recipient is told what to bring. Where the instance keeps its
    // files is no secret, and the app needs it.
    let needs = view.needs.join("\n");
    for what in ["game.exe", "generation g-", "before-boss", "SPACE_KEY"] {
        assert!(needs.contains(what), "{what}: {needs}");
    }
    assert!(!needs.contains("SPACE_HOME"));
    let env = &view.profile["instances"]["env"];
    assert_eq!(env["SPACE_HOME"], "{instance_dir}/home");
    // What the crash left is named, and is not what the run started from.
    assert_eq!(view.outcome.failed_state.as_deref(), Some("failed-r1-1"));
    assert_eq!(view.starts_from.name.as_deref(), Some("before-boss"));
    assert!(view.text().contains("The other computer must have:"));
    assert!(!made.names(&["game.exe".into()]).is_empty());
    assert!(made.names(&["nobody at all".into()]).is_empty());
}

#[test]
fn the_id_is_of_exactly_what_was_reviewed() {
    let temp = Temp::new("id");
    let ann = Computer::new(&temp, "ann");
    let crash = Crash::new(&ann);
    let first = crash.make(&ann, &[]).unwrap();
    assert_eq!(crash.make(&ann, &[]).unwrap().id, first.id);
    assert_ne!(crash.make(&ann, &[Extra::Dump]).unwrap().id, first.id);

    // A file that changes after the review is not packed.
    write(&crash.folder.join("bug.1.png"), "some other image");
    let out = ann.root.join("bug.zip");
    assert!(said(first.write(&out, false)).contains("changed while"));
    assert!(!out.exists());
    let again = crash.make(&ann, &[]).unwrap();
    assert_ne!(again.id, first.id);

    write(&out, "mine");
    assert!(said(again.write(&out, false)).contains("--force"));
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "mine");
    let mut left = std::fs::read_dir(&ann.root).unwrap().flatten();
    assert!(!left.any(|e| e.file_name().to_string_lossy().contains("partial")));
}

#[test]
fn another_computer_gets_the_same_build_and_state() {
    let temp = Temp::new("cycle");
    let (ann, bob) = (Computer::new(&temp, "ann"), Computer::new(&temp, "bob"));
    let file = Crash::new(&ann).file(&ann);
    let report = bob.import(&file).unwrap();
    assert!(
        report.missing.is_empty() && report.env.is_empty(),
        "{report:?}"
    );
    assert!(report.other_base.is_empty() && !report.trusted);
    assert_eq!(report.exe, bob.exe().display().to_string());

    bob.on(|| {
        let kept = Kept::open(&find(&bob.cases(), &report.id[..8]).unwrap()).unwrap();
        let prof = local_profile(&kept.package, kept.exe()).unwrap();
        // The profile had it with `/`, and it is one of this computer.
        let log = Path::new(&prof.app.args[1]);
        assert_eq!(log, bob.root.join("Space/game.log"));
        assert!(!prof.session.startup_apps && prof.session.port.is_none());
        assert!(prof.deploy.is_empty());

        // The build and the state are the ones that were packed.
        let id = report.generation.as_deref().unwrap();
        let name = report.state.as_deref().unwrap();
        let build = generation::find_for(&prof, id).unwrap();
        build.carry().unwrap();
        let found = state_for(&kept.package.case, &prof).unwrap();
        assert_eq!(found.as_deref(), Some(name));
        generation::place(&prof, "x", &build, None).unwrap();
        // Whoever has it open keeps it from being deleted.
        drop(build);
        state::restore_profile(&prof, "x", name).unwrap();
        let store = instances::store_dir(&bob.exe(), "x").unwrap();
        let read = |p: PathBuf| std::fs::read_to_string(p).unwrap();
        let own = |p: &str| bob.own(&store, p);
        assert_eq!(read(own(r"Space\mods\mod.dll")), "the mod that fails");
        assert_eq!(read(own(r"Space\saves\slot1.sav")), "my precious save");
        assert!(own(r"Space\saves\empty").is_dir());
        assert_eq!(read(store.join(r"data\home\settings.ini")), "volume=3");

        // The build stays while a case is about it.
        instances::forget(&bob.exe(), "x").unwrap();
        let removed = generation::remove(&bob.spec(), id);
        assert!(said(removed).contains("vink case rm"));
        let removed = remove(&report.id).unwrap();
        assert_eq!(removed.state.as_deref(), Some(name));
        assert!(state::with_files(&prof).unwrap().is_empty());
        generation::remove(&bob.spec(), id).unwrap();
        assert!(list().unwrap().cases.is_empty());
    });
    // Nothing was written in the app's folder.
    assert!(!bob.root.join(r"Space\mods").exists());
    assert!(!bob.root.join(r"Space\saves").exists());
}

#[test]
fn nothing_runs_until_a_person_allows_it() {
    let temp = Temp::new("trust");
    let (ann, bob) = (Computer::new(&temp, "ann"), Computer::new(&temp, "bob"));
    let file = Crash::new(&ann).file(&ann);
    let id = bob.import(&file).unwrap().id;
    let ran = || said(bob.on(|| run(PORT, &id, &RunOptions::default())));
    assert!(ran().contains("vink case trust"));
    bob.on(|| trust(&id, false)).unwrap();
    // Now it is the missing agent that stops it.
    let now = ran();
    assert!(
        !now.contains("vink case trust") && now.contains("did not start"),
        "{now}"
    );
    // The same case for the same app is still allowed, and not for another.
    assert!(bob.import(&file).unwrap().trusted);
    let other = bob.root.join(r"Other\game.exe");
    write(&other, "the game, version 1");
    assert!(!bob.import_for(&file, &other, false).unwrap().trusted);
    assert!(ran().contains("vink case trust"));
    bob.on(|| trust(&id, false)).unwrap();
    assert!(!bob.on(|| trust(&id, true)).unwrap().trusted);
    assert!(ran().contains("vink case trust"));
}

#[test]
fn every_attempt_has_the_build_that_the_first_one_had() {
    let temp = Temp::new("repeat");
    let (ann, bob) = (Computer::new(&temp, "ann"), Computer::new(&temp, "bob"));
    let file = Crash::new(&ann).file(&ann);
    let id = bob.import(&file).unwrap().id;
    let mut opts = RepeatOptions {
        out_dir: Some(bob.root.join("results")),
        ..Default::default()
    };
    let again = |opts: &RepeatOptions| bob.on(|| repeat(PORT, &id, opts, &mut |_| {}));
    // What is wrong from the start is not a result of any attempt.
    assert!(said(again(&opts)).contains("vink case trust"));
    assert!(!bob.root.join("results").exists());
    bob.on(|| trust(&id, false)).unwrap();

    // No agent: nothing to blame the app for.
    let out = again(&opts).unwrap();
    assert_eq!((out.done, out.counted, out.exit_code()), (3, 0, 2));
    assert_eq!(
        out.case_failure.as_deref(),
        Some("crash 0xC0000005 mod.dll+0x1040")
    );
    assert!(out.limits.iter().all(|l| !l.contains("files of its own")));
    let kept = std::fs::read_to_string(Path::new(&out.dir).join("summary.json")).unwrap();
    let kept: Value = serde_json::from_str(&kept).unwrap();
    assert_eq!(kept, serde_json::to_value(&out).unwrap());
    assert_ne!(again(&opts).unwrap().dir, out.dir);

    bob.on(|| {
        let fix = bob.build("a fix");
        opts.run.generation = Some("latest".into());
        let kept = Kept::open(&find(&bob.cases(), &id).unwrap()).unwrap();
        let ready = Ready::of(kept, &opts.run).unwrap();
        assert!(ready.starts_anew().unwrap());
        // Another one is the latest now, and nobody can delete this one.
        assert_ne!(bob.build("another try"), fix);
        assert_eq!(ready.generation(), Some(fix.as_str()));
        assert!(generation::remove(&bob.spec(), &fix).is_err());

        ready.check_same_app().unwrap();
        write(&bob.exe(), "the game, version 2");
        assert!(said(ready.check_same_app()).contains("changed meanwhile"));
    });
}

#[test]
fn another_version_of_the_app_is_noticed_before_anything_is_kept() {
    let temp = Temp::new("base");
    let (ann, bob) = (Computer::new(&temp, "ann"), Computer::new(&temp, "bob"));
    let file = Crash::new(&ann).file(&ann);
    write(&bob.exe(), "the game, version 2");
    assert!(said(bob.import(&file)).contains("another version"));
    assert!(!bob.root.join("vink").exists());

    let report = bob.import_for(&file, &bob.exe(), true).unwrap();
    assert_eq!(report.other_base.len(), 1);
    bob.on(|| {
        trust(&report.id, false).unwrap();
        let ran = run(PORT, &report.id, &RunOptions::default());
        assert!(said(ran).contains("--allow-other-base"));
    });
}

#[test]
fn a_damaged_or_tampered_file_is_refused() {
    let temp = Temp::new("damage");
    let (ann, bob) = (Computer::new(&temp, "ann"), Computer::new(&temp, "bob"));
    let good = unzip(&Crash::new(&ann).file(&ann));
    let bad = bob.root.join("bad.zip");
    let refused = |files: &Files, why: &str| {
        rezip(&bad, files);
        let said = said(bob.import(&bad));
        assert!(said.contains(why), "{why:?}: {said}");
        assert!(!bob.root.join("vink").exists(), "{why}");
    };

    // Each file but the description: changed, longer or missing.
    for i in 1..good.len() {
        let mut files = good.clone();
        files[i].1[0] ^= 1;
        refused(&files, "damaged");
        files[i].1[0] ^= 1;
        files[i].1.push(b' ');
        refused(&files, "damaged");
        files.remove(i);
        refused(&files, "missing");
    }
    let mut files = good.clone();
    files.push(("evidence/extra.exe".into(), b"hello".to_vec()));
    refused(&files, "does not name");
    refused(&good[1..].to_vec(), "not a case");
    write(&bad, "PK not a zip");
    assert!(said(bob.import(&bad)).contains("not a ZIP"));

    // Somebody who writes the description too.
    let tampered = |why: &str, change: &dyn Fn(&mut Value)| {
        let mut files = good.clone();
        let mut case: Value = serde_json::from_slice(&files[0].1).unwrap();
        change(&mut case);
        files[0].1 = serde_json::to_vec_pretty(&case).unwrap();
        refused(&files, why);
    };
    tampered("newer vink", &|c| c["format"] = 99.into());
    tampered("not a name", &|c| {
        c["files"][0]["path"] = "../../evil.exe".into();
    });
    tampered("twice", &|c| {
        let first = c["files"][0].clone();
        c["files"].as_array_mut().unwrap().push(first);
    });
    tampered("--max-mb", &|c| {
        c["files"][0]["bytes"] = (MB * 1024 * 1024 + 1).into();
    });
    tampered("generation is not", &|c| {
        c["generation"]["id"] = "g-0123456789abcdef".into();
    });
    tampered("state/", &|c| {
        c["start"]["holds"]["files"][0]["sha256"] = "00".into();
    });
    tampered("not a path", &|c| {
        c["base"][0]["path"] = r"app_dir\..\..\x".into();
    });
}

#[test]
fn only_steps_that_a_recording_has_are_accepted() {
    let temp = Temp::new("steps");
    let ann = Computer::new(&temp, "ann");
    let crash = Crash::new(&ann);
    let refused = |why: &str, change: &dyn Fn(&mut Vec<Recorded>)| {
        let mut recorded = crash.recorded.clone();
        change(&mut recorded);
        let changed = Crash {
            recorded,
            folder: crash.folder.clone(),
            run: crash.run.clone(),
        };
        let said = said(changed.make(&ann, &[]));
        assert!(said.contains(why), "{why:?}: {said}");
    };
    refused("does not start the app", &|r| {
        r.remove(0);
    });
    refused("older vink", &|r| r[1].v = None);
    refused("shutdown", &|r| {
        r[1].req = serde_json::from_value(json!({ "op": "shutdown" })).unwrap();
    });
    refused("another generation", &|r| {
        r.push(launch("r1-2", "game.exe", json!({})));
    });
    refused("one copy of one app", &|r| {
        let mut other = r[0].clone();
        other.started.as_mut().unwrap().label = Some("other".into());
        r.push(other);
    });
}

#[test]
fn a_case_stops_nothing_that_it_did_not_start() {
    let temp = Temp::new("stops");
    let ann = Computer::new(&temp, "ann");
    let mut crash = Crash::new(&ann);
    let stop = |ended: Value| {
        step(json!({
            "t_ms": 0, "port": 47291, "v": 2, "ended": ended,
            "req": { "op": "stop", "label": "game@b", "grace_ms": 1 },
        }))
    };
    let without = crash.make(&ann, &[]).unwrap();
    assert!(!without.case.left_out.join("\n").contains("stopped"));
    // As `vink run` does before it starts the app, with a copy open or not.
    let earlier = json!({ "run": run_ref("r0-9") });
    let both = json!([earlier, { "run": run_ref("r1-1") }]);
    crash.recorded.insert(0, stop(json!([earlier])));
    crash.recorded.insert(0, stop(json!([])));
    let process = json!([{ "process": "game.exe" }]);
    crash.recorded.push(stop(process.clone()));
    crash.recorded.push(stop(both.clone()));
    let made = crash.make(&ann, &[]).unwrap();
    assert_eq!(made.recorded.len(), without.recorded.len() + 1);
    let kept = &made.recorded.last().unwrap().ended;
    assert_eq!(json!(kept), json!([{ "run": run_ref("r1-1") }]));
    assert!(made.case.left_out.join("\n").contains("stopped"));

    // Nor one that somebody made by hand.
    for ended in [json!([earlier]), process, both] {
        let mut steps = made.recorded.clone();
        steps.push(stop(ended));
        let said = said(package::check_steps(&steps, &made.case.files));
        assert!(said.contains("does not start"), "{said}");
    }
}

#[test]
fn a_case_says_what_a_person_did_not_record() {
    let temp = Temp::new("marks");
    let ann = Computer::new(&temp, "ann");
    let mut crash = Crash::new(&ann);
    let mut mark = |change: &dyn Fn(&mut Recorded)| {
        let mut rec = Recorded::new(3000, 47291, AgentRequest::Ping);
        change(&mut rec);
        crash.recorded.push(rec);
    };
    mark(&|r| r.note = Some(Note::Paused { ms: 1500 }));
    mark(&|r| {
        r.blocked = Some(Blocked::HiddenText);
        r.unlinked = Some("left out".into());
    });
    let view = crash.make(&ann, &[]).unwrap().view();
    let limits = view.limits.join("\n");
    assert!(limits.contains("typed or did: 5"), "{limits}");
    assert!(!limits.contains("name no app"), "{limits}");
    let text = view.text();
    assert!(text.contains("paused for 1.5 s"), "{text}");
    assert!(text.contains("nothing: what was typed here"), "{text}");
}

#[test]
fn what_cannot_be_included_is_an_error_and_not_a_surprise() {
    let temp = Temp::new("include");
    let ann = Computer::new(&temp, "ann");
    let crash = Crash::new(&ann);
    assert!(said(crash.make(&ann, &[Extra::Output])).contains("output"));
    assert!(said(crash.make(&ann, &[Extra::Logs])).contains("log"));
    ann.on(|| state::remove(&ann.spec(), "before-boss").unwrap());
    assert!(said(crash.make(&ann, &[Extra::State])).contains("before-boss"));
    let made = crash.make(&ann, &[]).unwrap();
    let limits = made.view().limits.join("\n");
    assert!(limits.contains("before-boss"), "{limits}");
    assert!(made.case.start.holds.is_none());
}

/// One fake agent for the replay and for what starts the app.
struct Shared<'a>(&'a RefCell<fake::Fake>);

impl replay::Session for Shared<'_> {
    fn send(&mut self, port: u16, req: &AgentRequest) -> Result<AgentResponse> {
        self.0.borrow_mut().send(port, req)
    }

    fn world(&mut self, port: u16) -> Result<crate::recorder::World> {
        self.0.borrow_mut().world(port)
    }

    fn image(&mut self, port: u16, hwnd: isize, area: bool) -> Result<crate::imagediff::Image> {
        self.0.borrow_mut().image(port, hwnd, area)
    }

    fn text(
        &mut self,
        port: u16,
        hwnd: isize,
        lang: Option<&str>,
    ) -> Result<crate::ocr::OcrOutput> {
        self.0.borrow_mut().text(port, hwnd, lang)
    }

    fn now(&self) -> std::time::Duration {
        self.0.borrow().now()
    }

    fn sleep(&mut self, time: std::time::Duration) {
        self.0.borrow_mut().sleep(time);
    }
}

#[test]
fn the_steps_start_the_app_of_the_case_and_reach_it() {
    let temp = Temp::new("play");
    let ann = Computer::new(&temp, "ann");
    let mut recorded = Crash::new(&ann).recorded;
    recorded.remove(1);
    let again = json!({ "initial_state": { "kind": "inherited" } });
    recorded.push(launch("r1-2", "game.exe", again));
    recorded.push(step(json!({
        "t_ms": 5000, "port": 47291, "v": 2,
        "req": { "op": "key", "keys": ["Return"], "run_id": "r1-2" },
        "target": target("r1-2"),
    })));
    // Another copy of the game is open, with the label the case had.
    let mine = fake::run("r9-1", Some("game@b"), 10);
    let agent = fake::world(vec![mine], vec![fake::window(1, 10, "Space")]);
    let mut agent = fake::Fake::new(agent);
    for (id, pid) in [("r9-2", 20), ("r9-3", 30)] {
        agent.launches.push_back(Box::new(move |f| {
            f.world.runs.push(fake::run(id, Some("game@case-1"), pid));
            f.open(fake::window(pid as isize, pid, "Space"));
            id.into()
        }));
    }
    let agent = RefCell::new(agent);
    let asked = RefCell::new(Vec::new());
    let opts = ReplayOptions::default();
    let request = recorded[0].req.clone();
    let mut start = |nth: usize, from: &LaunchContext| {
        let kind = from.initial_state.as_ref().unwrap().kind;
        asked.borrow_mut().push((nth, kind));
        match agent.borrow_mut().send(PORT, &request)? {
            AgentResponse::Ok { data } => Ok(data),
            AgentResponse::Error { message, .. } => bail!(message),
        }
    };
    let mut shared = Shared(&agent);
    let played = play(&mut shared, &mut start, &recorded, Path::new(""), &opts).unwrap();
    assert_eq!(played.replay["failed"], 0, "{:#}", played.replay);
    assert_eq!(played.run_id, "r9-3");
    assert_eq!(
        *asked.borrow(),
        [(0, StartedFrom::Saved), (1, StartedFrom::Inherited)]
    );
    let got: Vec<(String, u32)> = agent
        .borrow()
        .got
        .iter()
        .map(|(op, pid, _)| (op.clone(), *pid))
        .collect();
    assert_eq!(got, [("type_text".into(), 20), ("key".into(), 30)]);

    // An app that does not start is not a result of the case.
    let mut fails = |_: usize, _: &LaunchContext| -> Result<Value> { bail!("no agent") };
    let mut shared = Shared(&agent);
    let failed = play(&mut shared, &mut fails, &recorded, Path::new(""), &opts);
    assert!(said(failed).contains("did not start"));
}

#[test]
fn the_verdict_tells_the_same_failure_from_another() {
    let crash = |module: &str, offset: &str| -> Outcome {
        serde_json::from_value(json!({
            "result": "crashed",
            "crash": {
                "pid": 1, "process_name": "game.exe", "exception_code": "0xC0000005",
                "faulting_module": module, "faulting_offset": offset,
                "summary": format!("{module}+{offset}"), "source": "debugger", "at_ms": 0
            }
        }))
        .unwrap()
    };
    let ended = |result: Option<RunResult>, exit_code: Option<u32>| Outcome {
        result,
        exit_code,
        ..Default::default()
    };
    let clean = json!({});
    let stopped_at = |kind: &str| {
        json!({ "deviation": {
            "kind": kind, "step": 3, "op": "click", "expected": "a", "found": "b"
        }})
    };
    let failure = crash("mod.dll", "0x1040");
    let open = ended(None, None);
    let killed = ended(Some(RunResult::Killed), None);
    let hung = Outcome {
        hung: true,
        ..Default::default()
    };
    let exited = |code| ended(Some(RunResult::Exited), Some(code));
    use Verdict::*;
    for (was, now, replay, verdict) in [
        (&failure, &crash("MOD.DLL", "0x1040"), &clean, Same),
        // The same crash, a step earlier.
        (&failure, &failure, &stopped_at("run_ended"), Same),
        (&failure, &crash("mod.dll", "0x2000"), &clean, Different),
        (&failure, &crash("game.exe", "0x1040"), &clean, Different),
        // Fixed.
        (&failure, &open, &clean, Different),
        (&open, &failure, &clean, Different),
        (&open, &open, &clean, Same),
        (&open, &open, &stopped_at("condition"), Different),
        // Not being able to do the steps says nothing of the app.
        (&open, &open, &stopped_at("ambiguous_run"), Inconclusive),
        (&failure, &open, &stopped_at("other_size"), Inconclusive),
        (&failure, &open, &stopped_at("no_agent"), Inconclusive),
        (&open, &open, &stopped_at("other_control"), Inconclusive),
        (&open, &open, &stopped_at("hidden_text"), Inconclusive),
        // Somebody closed it before it could get there.
        (&failure, &killed, &clean, Inconclusive),
        (&open, &killed, &stopped_at("run_ended"), Inconclusive),
        (&open, &killed, &clean, Same),
        (&hung, &hung, &clean, Same),
        (&hung, &open, &clean, Different),
        (&hung, &killed, &clean, Inconclusive),
        (&exited(3), &exited(3), &clean, Same),
        (&exited(3), &exited(0), &clean, Different),
        (&exited(0), &open, &clean, Different),
        // A person or a script closed it: that is not how the app behaves.
        (&ended(Some(RunResult::Stopped), None), &open, &clean, Same),
    ] {
        let (got, why) = judge(was, now, replay);
        assert_eq!(got, verdict, "{was:?} {now:?} {replay}: {why}");
        assert!(!why.is_empty());
        assert!(!why.contains("Only the exception"), "{why}");
    }
    let mut vague = failure.clone();
    if let Some(crash) = &mut vague.crash {
        (crash.faulting_module, crash.faulting_offset) = (None, None);
    }
    let (got, why) = judge(&vague, &failure, &clean);
    assert!(got == Same && why.contains("Only the exception"), "{why}");
}

#[test]
fn a_case_waits_until_the_app_ends_or_hangs_as_it_had() {
    let case = |result: Option<RunResult>, hung: bool| Outcome {
        result,
        hung,
        ..Default::default()
    };
    let now = |result: Option<RunResult>, hung: bool| RunInfo {
        running: result.is_none(),
        result,
        hung,
        ..Default::default()
    };
    let (open, hangs) = (now(None, false), now(None, true));
    let crashed = now(Some(RunResult::Crashed), false);
    // Exported while the app was still ending: the crash, but no result yet.
    let only_the_crash: Outcome = serde_json::from_value(json!({ "crash": {
        "pid": 50, "process_name": "game.exe", "exception_code": "0xC0000005",
        "summary": "exception 0xC0000005", "source": "debugger", "at_ms": 5
    }}))
    .unwrap();
    for (was, run, waits) in [
        (case(Some(RunResult::Crashed), false), &open, true),
        (case(Some(RunResult::Crashed), false), &hangs, true),
        (case(Some(RunResult::Crashed), false), &crashed, false),
        (case(None, true), &open, true),
        (case(None, true), &hangs, false),
        (case(None, true), &crashed, false),
        (case(None, false), &open, false),
        (case(Some(RunResult::Stopped), false), &open, false),
        (only_the_crash.clone(), &open, true),
        (only_the_crash.clone(), &crashed, false),
    ] {
        assert_eq!(goes_on(&was, run), waits, "{was:?} {run:?}");
    }
}

#[test]
fn ids_are_found_by_their_start_unless_two_fit() {
    let temp = Temp::new("find");
    let root = temp.0.join("cases");
    for id in ["c-0123456789abcdef", "c-0123999999999999"] {
        std::fs::create_dir_all(root.join(id)).unwrap();
    }
    let one = find(&root, "c-01234").unwrap();
    assert!(one.ends_with("c-0123456789abcdef"));
    assert!(
        find(&root, "01239")
            .unwrap()
            .ends_with("c-0123999999999999")
    );
    for (spec, why) in [
        ("c-0123", "or"),
        ("c-01", "at least"),
        ("c-ffff", "no case"),
        ("../..", "not the id"),
    ] {
        assert!(said(find(&root, spec)).contains(why), "{spec}");
    }
}
