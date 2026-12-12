use super::super::tests::{App, write};
use super::*;

/// Big enough for the descriptions of a generation to not matter.
const BIG: usize = 200_000;
const ROOM: u64 = 50_000;

const LEVELS: &str = r"mods\data\level.txt";
const MOD: &str = r"mods\mod.dll";

/// An app with a big file that does not change between builds.
fn app(tag: &str) -> App {
    let app = App::new(tag);
    build(&app, "build 1");
    write(&app.root.join(r"build\data\level.txt"), &"x".repeat(BIG));
    app
}

fn build(app: &App, text: &str) {
    write(&app.root.join(r"build\mod.dll"), text);
    // Two generations are never built in the same millisecond.
    std::thread::sleep(std::time::Duration::from_millis(5));
}

fn kept(app: &App, id: &str, name: &str) -> PathBuf {
    app.shelf().join(id).join(FILES).join("app_dir").join(name)
}

fn id_of(path: &Path) -> Option<FileId> {
    on_disk(path).unwrap().unwrap().shared
}

fn roots(app: &App) -> Places {
    let root = app.root.join("generations");
    Places {
        generations: root,
        // `Places::app` adds the name of the app.
        instances: app.root.join("instances"),
        states: app.root.join("states"),
        cases: app.root.join("cases"),
    }
}

fn places(app: &App) -> Places {
    roots(app).app("game")
}

/// Gives an instance in the place where `roots` looks for them.
fn give(app: &App, instance: &str, id: &str) {
    let files = own(app, instance);
    let generation = find(&app.shelf(), id).unwrap();
    place_in(&files, &app.exe(), &[], &generation, None).unwrap();
}

fn own(app: &App, instance: &str) -> Files {
    Files::in_store(
        &app.root.join(r"instances\game").join(instance),
        &app.exe(),
        &app.prof.instances.folders,
    )
    .unwrap()
    .unwrap()
}

fn save_state(app: &App, name: &str, generation: &str) {
    let info = state::StateInfo {
        name: name.into(),
        exe: String::new(),
        profile: None,
        instance: "a".into(),
        generation: Some(generation.into()),
        created_ms: 0,
        parts: Vec::new(),
        paths: Vec::new(),
        files: 0,
        bytes: 0,
        skipped: Vec::new(),
        files_sha256: None,
        failure: None,
    };
    write(
        &app.root.join(r"states\game").join(name).join("state.json"),
        &serde_json::to_string(&info).unwrap(),
    );
}

fn clean(app: &App, what: &Cleaning) -> CleanReport {
    clean_in(&roots(app), None, what, instances::now_ms()).unwrap()
}

fn ids(all: &[Cleaned]) -> Vec<String> {
    all.iter().map(|g| g.id.clone()).collect()
}

fn stored(app: &App) -> u64 {
    let dirs = generation_dirs(&app.shelf()).unwrap();
    let all: Vec<Usage> = dirs.iter().map(|d| Usage::of(d).unwrap()).collect();
    Usage::total(&all)
}

/// What is on disk below `root`, by path, size and hash.
fn all(root: &Path) -> Vec<SavedFile> {
    inventory(root, &names_in(root).unwrap()).unwrap()
}

/// The test the plan asks for (E6.2c).
#[test]
fn deleting_one_generation_leaves_the_files_it_shares() {
    let app = app("shared");
    let one = app.create().unwrap();
    assert_eq!(one.shared_bytes, 0);
    let alone = stored(&app);
    build(&app, "build 2");
    let two = app.create().unwrap();
    assert_eq!(two.shared_bytes, BIG as u64);
    let (one, two) = (one.info.id, two.info.id);
    let (a, b) = (kept(&app, &one, LEVELS), kept(&app, &two, LEVELS));
    assert!(id_of(&a).is_some() && id_of(&a) == id_of(&b));
    assert!(stored(&app) < alone + ROOM);
    let before = all(&app.shelf().join(&two));

    remove_in(&app.places(), &one).unwrap();
    assert!(!app.shelf().join(&one).exists());
    assert_eq!(all(&app.shelf().join(&two)), before);
    // Only one is left with that content, and an instance gets it whole.
    assert!(id_of(&b).is_none());
    app.give("a", &two).unwrap();
    assert_eq!(app.read("a", LEVELS).unwrap(), "x".repeat(BIG));
    assert_eq!(app.read("a", MOD).unwrap(), "build 2");
    find(&app.shelf(), &two).unwrap().check_files().unwrap();
}

#[test]
fn an_instance_never_writes_in_a_generation() {
    let app = app("apart");
    let one = app.create().unwrap().info.id;
    build(&app, "build 2");
    let two = app.create().unwrap().info.id;
    app.give("a", &one).unwrap();
    app.give("b", &two).unwrap();
    let before = [all(&app.shelf()), all(&app.files("b").store)];
    // In place, as an app that keeps the file open does.
    for name in [LEVELS, MOD] {
        let path = app.own("a", name);
        assert!(id_of(&path).is_none(), "{name} is linked");
        let mut file = OpenOptions::new().write(true).open(path).unwrap();
        std::io::Write::write_all(&mut file, b"changed").unwrap();
    }
    assert!(before == [all(&app.shelf()), all(&app.files("b").store)]);
}

#[test]
fn the_same_content_is_one_file_anywhere() {
    // Twice in one build, and in another app.
    let app = app("anywhere");
    let level = "x".repeat(BIG);
    write(&app.root.join(r"build\data\copy.txt"), &level);
    let one = app.create().unwrap();
    assert_eq!(one.shared_bytes, BIG as u64);
    let other = app.root.join(r"generations\other");
    let two = create_in(&other, &app.prof, None, &Quota::default()).unwrap();
    // Building the same again gives the same id, with or without links.
    assert_eq!(two.info.id, one.info.id);
    assert_eq!(two.shared_bytes, 2 * BIG as u64 + 7);
    remove_in(&app.places(), &one.info.id).unwrap();
    find(&other, LATEST).unwrap().check_files().unwrap();
}

#[test]
fn a_damaged_file_is_not_shared() {
    let app = app("damaged");
    let one = app.create().unwrap().info.id;
    std::fs::write(kept(&app, &one, LEVELS), "y".repeat(BIG)).unwrap();
    build(&app, "build 2");
    let two = app.create().unwrap();
    assert_eq!(two.shared_bytes, 0);
    let good = |id: &str| find(&app.shelf(), id).unwrap().check_files().is_ok();
    assert!(good(&two.info.id) && !good(&one));
    // The same build repairs the first one, with what the second one has.
    build(&app, "build 1");
    let again = app.create().unwrap();
    assert_eq!((&again.info.id, again.existed), (&one, false));
    assert!(again.shared_bytes >= BIG as u64);
    assert!(good(&one) && good(&two.info.id));
    assert!(leftovers(&app.shelf()).is_empty());
}

#[test]
fn a_manifest_cannot_bring_files_from_outside() {
    let app = app("outside");
    let one = app.create().unwrap();
    let path = Path::new(&one.dir).join(MANIFEST_FILE);
    let text = std::fs::read_to_string(&path).unwrap();
    let outside = r"..\\..\\..\\..\\build\\data\\level.txt";
    std::fs::write(
        &path,
        text.replace(r"app_dir\\mods\\data\\level.txt", outside),
    )
    .unwrap();
    build(&app, "build 2");
    assert_eq!(app.create().unwrap().shared_bytes, 0);
    assert!(id_of(&app.root.join(r"build\data\level.txt")).is_none());
}

#[test]
fn links_that_a_deploy_makes_become_copies() {
    let mut app = app("linked");
    let built = app.root.join(r"build\data\level.txt");
    let copy = app.prof.deploy[0].clone();
    app.prof.deploy = vec![crate::profile::DeployEntry {
        run: Some(format!(
            "New-Item -ItemType Directory '{{app_dir}}/mods/data' | Out-Null; \
             New-Item -ItemType HardLink -Path '{{app_dir}}/{}' -Target '{}' | Out-Null",
            LEVELS.replace('\\', "/"),
            built.display()
        )),
        from: None,
        to: None,
        ..copy
    }];
    let id = app.create().unwrap().info.id;
    assert!(id_of(&built).is_none());
    std::fs::write(&built, "the next build").unwrap();
    find(&app.shelf(), &id).unwrap().check_files().unwrap();
}

#[test]
fn a_read_only_file_stays_so_in_the_generations_left() {
    let app = app("readonly");
    let built = app.root.join(r"build\data\level.txt");
    let set = |read_only: bool| {
        let mut now = std::fs::metadata(&built).unwrap().permissions();
        now.set_readonly(read_only);
        std::fs::set_permissions(&built, now).unwrap();
    };
    set(true);
    let one = app.create().unwrap().info.id;
    build(&app, "build 2");
    let two = app.create().unwrap();
    assert_eq!(two.shared_bytes, BIG as u64);
    // All the names of a file have the same attributes.
    set(false);
    build(&app, "build 3");
    assert_eq!(app.create().unwrap().shared_bytes, 0);

    remove_in(&app.places(), &one).unwrap();
    let left = std::fs::metadata(kept(&app, &two.info.id, LEVELS)).unwrap();
    assert!(left.permissions().readonly());
}

#[test]
fn a_generation_that_does_not_fit_changes_nothing() {
    let app = app("quota");
    let one = create_in(&app.shelf(), &app.prof, Some("stable"), &Quota::default()).unwrap();
    app.give("a", &one.info.id).unwrap();
    let takes = stored(&app);
    let quota = |all: u64, app: u64| Quota { all, app, warn: 0 };
    let create = |quota: &Quota| create_in(&app.shelf(), &app.prof, Some("stable"), quota);
    let now = || {
        [
            all(&app.root.join("generations")),
            all(&app.files("a").store),
        ]
    };
    let before = now();

    // All of it is new.
    write(&app.root.join(r"build\data\level.txt"), &"z".repeat(BIG));
    let small = takes + ROOM;
    for (limit, setting) in [
        (quota(small, 0), "VINK_GENERATIONS_MB"),
        (quota(0, small), "[generations] max_mb"),
    ] {
        let error = format!("{:#}", create(&limit).unwrap_err());
        assert!(
            error.contains("no room") && error.contains(setting) && error.contains("did not"),
            "{error}"
        );
        assert!(now() == before);
    }
    // One that changes little fits, because the rest is shared.
    write(&app.root.join(r"build\data\level.txt"), &"x".repeat(BIG));
    build(&app, "build 2");
    create(&quota(small, small)).unwrap();
    // And what is already there is never too much.
    assert!(create(&quota(1, 1)).unwrap().existed);
}

#[test]
fn repairing_a_generation_takes_the_room_it_had() {
    let app = app("repair");
    let one = app.create().unwrap().info.id;
    let limit = stored(&app) + ROOM;
    std::fs::write(kept(&app, &one, LEVELS), "y".repeat(BIG)).unwrap();
    let quota = Quota {
        all: limit,
        app: limit,
        warn: 0,
    };
    let again = create_in(&app.shelf(), &app.prof, None, &quota).unwrap();
    assert_eq!((again.info.id, again.existed), (one, false));
}

#[test]
fn two_at_once_do_not_take_the_same_room() {
    let app = app("race");
    let mut other = app.prof.clone();
    let more = app.root.join("build2");
    write(&more.join("level.txt"), &"w".repeat(BIG));
    other.deploy[0].from = Some(more.display().to_string());
    // Enough for either of them.
    let quota = Quota {
        all: BIG as u64 + ROOM,
        ..Quota::default()
    };
    let root = app.root.join("generations");
    let results = std::thread::scope(|scope| {
        [("game", &app.prof), ("other", &other)]
            .map(|(name, prof)| {
                let (dir, quota) = (root.join(name), &quota);
                scope.spawn(move || create_in(&dir, prof, None, quota).is_ok())
            })
            .map(|t| t.join().unwrap())
    });
    assert!(results[0] != results[1], "{results:?}");
}

#[test]
fn a_lot_of_space_is_told_once_there_is_no_limit() {
    let app = app("warn");
    let create = |quota: Quota| {
        let report = create_in(&app.shelf(), &app.prof, None, &quota).unwrap();
        (report.storage_warning.clone(), render_create_text(&report))
    };
    let quota = |all, warn| Quota { all, warn, app: 0 };
    let (warning, text) = create(quota(0, 1000));
    assert!(warning.unwrap().contains(WARN_ENV) && text.contains("Warning: Generations take"));
    for enough in [quota(0, 0), quota(0, 1 << 30), quota(1 << 30, 1000)] {
        assert!(create(enough).0.is_none());
    }
}

#[test]
fn a_limit_is_a_number() {
    assert_eq!(mib("X", "", 7).unwrap(), 7);
    assert_eq!(mib("X", " 12 ", 7).unwrap(), 12);
    assert_eq!(mib("X", "0", 7).unwrap(), 0);
    for bad in ["10GB", "-1", "1.5", "a lot"] {
        let error = mib("X", bad, 7).unwrap_err().to_string();
        assert!(error.contains(bad) && error.contains("MiB"), "{error}");
    }
}

#[test]
fn the_preview_says_what_the_cleanup_then_does() {
    let app = app("clean");
    let mut built = Vec::new();
    for n in 1..=8 {
        build(&app, &format!("build {n}"));
        built.push(app.create().unwrap().info.id);
    }
    let [free, stable, back, has, saved, also, cut, last] = &built[..] else {
        unreachable!()
    };
    set_alias(&app.shelf(), "stable", stable).unwrap();
    give(&app, "a", also);
    give(&app, "a", back);
    give(&app, "a", has);
    save_state(&app, "level3", saved);
    // vink was killed while it deleted this one.
    let aside = set_aside(&app.shelf(), cut).unwrap();
    // This one is working.
    let busy = app.shelf().join(".partial-2-2");
    write(&busy.join(r"work\C\Game\mod.dll"), "half");
    let working = swap::Lock::wait(&busy).unwrap();

    let what = Cleaning {
        dry_run: true,
        ..Cleaning::default()
    };
    let now = || {
        let names = names_in(&app.shelf()).unwrap();
        (
            generation_dirs(&app.shelf())
                .unwrap()
                .iter()
                .map(|d| all(d))
                .collect::<Vec<_>>(),
            names,
        )
    };
    let before = now();
    let preview = clean(&app, &what);
    assert!(now() == before);
    assert_eq!(ids(&preview.removed), [also.clone(), free.clone()]);
    let why = |id: &str| {
        let one = preview.kept.iter().find(|g| g.id == id).unwrap();
        one.reasons.join("; ")
    };
    assert_eq!(why(stable), "It is stable");
    assert_eq!(why(back), "Instance a goes back to it with rollback");
    assert_eq!(why(has), "Instance a has it");
    assert_eq!(why(saved), "Saved state level3 was made with it");
    assert_eq!(why(last), "It is the last one built");
    assert_eq!(preview.leftovers, [aside.display().to_string()]);
    // The big file stays with the ones that stay.
    assert!(preview.freed_bytes > 0 && preview.freed_bytes < ROOM);
    let text = render_clean_text(&preview);
    assert!(
        text.contains("Would delete:") && text.contains("Would free"),
        "{text}"
    );

    let real = clean(&app, &Cleaning::default());
    let strip = |report: &CleanReport| {
        let mut value = serde_json::to_value(report).unwrap();
        value["dry_run"] = true.into();
        value
    };
    assert_eq!(strip(&real), strip(&preview));
    assert!(!app.shelf().join(free).exists() && !aside.exists() && busy.exists());
    assert_eq!(real.stored_bytes - real.freed_bytes, stored(&app));
    for id in [stable, back, has, saved, last] {
        find(&app.shelf(), id).unwrap().check_files().unwrap();
    }
    let again = clean(&app, &Cleaning::default());
    assert!(
        again.removed.is_empty() && again.freed_bytes == 0,
        "{again:?}"
    );
    assert!(render_clean_text(&again).contains("No generation to delete"));
    drop(working);
}

#[test]
fn what_to_clean_can_be_chosen() {
    let app = app("choose");
    let mut built = Vec::new();
    for n in 1..=4 {
        build(&app, &format!("build {n}"));
        built.push(app.create().unwrap().info);
    }
    built.reverse();
    let id = |n: usize| built[n].id.clone();
    let would = |older_than_days, keep, now| {
        let what = Cleaning {
            older_than_days,
            keep,
            dry_run: true,
        };
        ids(&clean_in(&roots(&app), Some("game"), &what, now)
            .unwrap()
            .removed)
    };
    let now = instances::now_ms();
    assert_eq!(would(None, None, now), [id(1), id(2), id(3)]);
    assert_eq!(would(None, Some(3), now), [id(3)]);
    assert_eq!(would(None, Some(0), now).len(), 4);
    assert!(would(Some(2), None, now).is_empty());
    let later = built[2].built_ms + 2 * MS_PER_DAY;
    assert_eq!(would(Some(2), None, later), [id(2), id(3)]);
    // Another app's are not looked at, and may not exist.
    let what = Cleaning::default();
    let other = clean_in(&roots(&app), Some("other"), &what, now).unwrap();
    assert!(other.removed.is_empty() && other.kept.is_empty());
    assert!(!app.root.join(r"generations\other").exists());
}

#[test]
fn a_generation_in_use_is_not_deleted() {
    let app = app("in-use");
    let one = app.create().unwrap().info.id;
    build(&app, "build 2");
    app.create().unwrap();
    let before = all(&app.shelf().join(&one));
    // `vink run` chose it, and has not put it in the instance yet.
    let chosen = find(&app.shelf(), &one).unwrap();
    let error = format!("{:#}", remove_in(&app.places(), &one).unwrap_err());
    assert!(error.contains("is using it"), "{error}");
    for dry_run in [true, false] {
        let report = clean(
            &app,
            &Cleaning {
                dry_run,
                ..Cleaning::default()
            },
        );
        assert!(report.removed.is_empty());
        assert_eq!(report.kept[1].reasons, [IN_USE]);
    }
    // Windows says no by itself, whoever asks.
    std::fs::rename(app.shelf().join(&one), app.shelf().join("other")).unwrap_err();
    place_in(&app.files("a"), &app.exe(), &[], &chosen, None).unwrap();
    assert_eq!(all(&app.shelf().join(&one)), before);
    drop(chosen);
    let error = format!("{:#}", remove_in(&app.places(), &one).unwrap_err());
    assert!(error.contains("Instance a has"), "{error}");
}

#[test]
fn saved_states_and_interrupted_changes_keep_theirs() {
    let app = app("holders");
    let one = app.create().unwrap().info.id;
    save_state(&app, "level3", &one);
    let error = format!("{:#}", remove_in(&places(&app), &one).unwrap_err());
    assert!(
        error.contains("level3") && error.contains("vink state rm"),
        "{error}"
    );
    std::fs::remove_dir_all(app.root.join(r"states\game\level3")).unwrap();

    // A change of generation was cut when the old record was already out.
    give(&app, "a", &one);
    let store = own(&app, "a").store;
    let out = swap::version_before(&store, RECORD_FILE);
    std::fs::create_dir_all(out.parent().unwrap()).unwrap();
    std::fs::rename(store.join(RECORD_FILE), &out).unwrap();
    write(&store.join(r".vink-swap\journal.json"), "[]");
    let error = format!("{:#}", remove_in(&places(&app), &one).unwrap_err());
    assert!(error.contains("Instance a has"), "{error}");
    let listed = entries(&places(&app), &Holders::of(&places(&app)));
    assert_eq!(listed[0].used_by, ["a"]);
}

#[test]
fn a_case_keeps_the_generation_it_is_about() {
    let app = app("cases");
    let one = app.create().unwrap().info.id;
    build(&app, "build 2");
    app.create().unwrap();
    let local = app.root.join(r"cases\c-1234\local.json");
    write(
        &local,
        &format!(r#"{{"exe":"C:\\game.exe","imported_ms":1,"generation":"{one}"}}"#),
    );
    let error = format!("{:#}", remove_in(&places(&app), &one).unwrap_err());
    assert!(error.contains("vink case rm"), "{error}");
    let report = clean(&app, &Cleaning::default());
    assert_eq!(report.kept[1].reasons, ["Case c-1234 is about it"]);
    let listed = entries(&places(&app), &Holders::of(&places(&app)));
    assert_eq!(listed[1].cases, ["c-1234"]);
    // One that says nothing may be about any of them.
    write(&local, "{ half");
    let error = format!("{:#}", remove_in(&places(&app), &one).unwrap_err());
    assert!(error.contains("c-1234"), "{error}");
    std::fs::remove_dir_all(app.root.join("cases")).unwrap();
    assert_eq!(ids(&clean(&app, &Cleaning::default()).removed), [one]);
}

#[test]
fn nothing_is_deleted_while_something_cannot_be_read() {
    let app = app("doubt");
    let one = app.create().unwrap().info.id;
    build(&app, "build 2");
    app.create().unwrap();
    give(&app, "a", &one);
    let record = own(&app, "a").store.join(RECORD_FILE);
    write(&record, "{ half");
    let error = format!("{:#}", remove_in(&places(&app), &one).unwrap_err());
    assert!(
        error.contains("not deleted") && error.contains(RECORD_FILE),
        "{error}"
    );
    let report = clean(&app, &Cleaning::default());
    assert!(report.removed.is_empty() && report.kept[1].reasons[0].contains(RECORD_FILE));
    // Listing them still works, and says it.
    let holders = Holders::of(&places(&app));
    assert_eq!(entries(&places(&app), &holders).len(), 2);
    assert_eq!(holders.unreadable.len(), 1);
}

#[test]
fn a_description_does_not_lead_to_another_folder() {
    let app = app("escape");
    let one = app.create().unwrap();
    build(&app, "build 2");
    app.create().unwrap();
    let info = Path::new(&one.dir).join(INFO_FILE);
    let text = std::fs::read_to_string(&info).unwrap();
    std::fs::write(&info, text.replace(&one.info.id, r"..\\..\\app")).unwrap();
    let report = clean(&app, &Cleaning::default());
    assert!(report.removed.is_empty(), "{report:?}");
    assert!(report.kept[1].reasons[0].contains("cannot be read"));
    assert!(app.exe().exists());
    // Asked by its name, it goes.
    remove_in(&app.places(), &one.info.id).unwrap();
    assert!(!Path::new(&one.dir).exists());
}

/// Ids are names that people and other records keep: a new version must give
/// the same ones. This one is from before generations shared files.
#[test]
fn ids_do_not_change() {
    let app = App::new("stable-id");
    assert_eq!(app.create().unwrap().info.id, "g-10379d617d98e6c2");
}

/// Tells the copy of this test program where to work.
const ROOT: &str = "VINK_TEST_GENERATIONS_DIR";

/// Not a test on its own: the process that the next one kills. It creates
/// generations that share most of their files, and deletes the old ones,
/// until then.
#[test]
fn working_process() {
    let Some(root) = std::env::var_os(ROOT).map(PathBuf::from) else {
        return;
    };
    let text = std::fs::read_to_string(root.join("profile.json")).unwrap();
    let prof: Profile = serde_json::from_str(&text).unwrap();
    let places = Places {
        generations: root.join("generations"),
        instances: root.join("instances"),
        states: root.join("states"),
        cases: root.join("cases"),
    };
    let shelf = places.generations.join("game");
    let mut n = 0;
    loop {
        n += 1;
        write(&root.join(r"build\mod.dll"), &format!("{n}"));
        create_in(&shelf, &prof, None, &Quota::default()).unwrap();
        clean_in(&places, None, &Cleaning::default(), instances::now_ms()).unwrap();
    }
}

#[test]
fn a_process_killed_at_any_moment_leaves_whole_generations() {
    use std::process::{Command, Stdio};
    let app = app("killed");
    for n in 0..40 {
        let name = app.root.join(format!(r"build\data\{n}.txt"));
        write(&name, &format!("{n} ").repeat(2_000));
    }
    let stable = create_in(&app.shelf(), &app.prof, Some("stable"), &Quota::default()).unwrap();
    let before = all(Path::new(&stable.dir));
    let prof = serde_json::to_string(&app.prof).unwrap();
    write(&app.root.join("profile.json"), &prof);
    let (mut cut, mut seen) = (0, BTreeSet::new());
    for round in 0..60 {
        // Enough on any PC: a slow one needs more tries to be caught at it.
        if round >= 12 && seen.len() > 1 && cut > 0 {
            break;
        }
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "generation::storage::tests::working_process",
                "--nocapture",
            ])
            .env(ROOT, &app.root)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(250 + 37 * round));
        let ended = child.try_wait().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(ended.is_none(), "it ended by itself: {ended:?}");
        cut += leftovers(&app.shelf()).len();
        for dir in generation_dirs(&app.shelf()).unwrap() {
            let generation = open(&dir).unwrap();
            generation.check_files().unwrap();
            seen.insert(generation.info.id.clone());
        }
        assert_eq!(all(Path::new(&stable.dir)), before);
    }
    // It did work, and it was cut in the middle of something.
    assert!(seen.len() > 1 && cut > 0, "{seen:?} {cut}");
    build(&app, "the last one");
    let last = app.create().unwrap();
    assert!(last.shared_bytes > BIG as u64);
    assert!(leftovers(&app.shelf()).is_empty());
}
