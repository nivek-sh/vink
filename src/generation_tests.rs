use super::*;

pub(super) struct Temp(pub PathBuf);

impl Temp {
    pub fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "vink-generation-{tag}-{}-{}",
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

pub(super) fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// An installed app, a build of it, and two instances.
pub(super) struct App {
    pub root: PathBuf,
    pub prof: Profile,
    _temp: Temp,
}

impl App {
    pub fn new(tag: &str) -> Self {
        Self::with(tag, "")
    }

    pub fn with(tag: &str, more: &str) -> Self {
        let temp = Temp::new(tag);
        let root = temp.0.clone();
        write(&root.join(r"app\game.exe"), "the game");
        write(&root.join(r"app\intro.mp4"), "long");
        write(&root.join(r"app\mods\mod.dll"), "installed");
        write(&root.join(r"build\mod.dll"), "build 1");
        write(&root.join(r"build\data\level.txt"), "level 1");
        let path = |p: &str| root.join(p).display().to_string().replace('\\', "/");
        let prof = toml::from_str(&format!(
            r#"
[app]
name = "game"
launch_exe = "{}"
[instances]
folders = ["{{app_dir}}"]
[[deploy]]
from = "{}"
to = "{{app_dir}}/mods"
{more}"#,
            path("app/game.exe"),
            path("build"),
        ))
        .unwrap();
        Self {
            root,
            prof,
            _temp: temp,
        }
    }

    pub fn exe(&self) -> PathBuf {
        self.root.join(r"app\game.exe")
    }

    pub fn shelf(&self) -> PathBuf {
        self.root.join(r"generations\game")
    }

    pub fn places(&self) -> Places {
        Places {
            generations: self.shelf(),
            instances: self.root.join("stores"),
            states: self.root.join("states"),
            cases: self.root.join("cases"),
        }
    }

    pub fn create(&self) -> Result<CreateReport> {
        create_in(&self.shelf(), &self.prof, None, &Quota::default())
    }

    pub fn files(&self, instance: &str) -> Files {
        Files::in_store(
            &self.root.join("stores").join(instance),
            &self.exe(),
            &self.prof.instances.folders,
        )
        .unwrap()
        .unwrap()
    }

    pub fn give(&self, instance: &str, id: &str) -> Result<UseReport> {
        let generation = find(&self.shelf(), id)?;
        generation.check_files()?;
        place_in(&self.files(instance), &self.exe(), &[], &generation, None)
    }

    fn status(&self, instance: &str) -> Option<Status> {
        let store = self.files(instance).store;
        status_in(&self.shelf(), &store, &self.prof, &[]).unwrap()
    }

    fn back(&self, instance: &str) -> Result<UseReport> {
        let files = self.files(instance);
        let (generation, previous) = last_one(&self.shelf(), &files.store, instance)?;
        place_in(&files, &self.exe(), &[], &generation, Some(previous))
    }

    /// The instance's version of a file of the app.
    pub fn own(&self, instance: &str, name: &str) -> PathBuf {
        self.files(instance)
            .stored(&self.root.join("app").join(name))
            .unwrap()
    }

    pub fn read(&self, instance: &str, name: &str) -> Option<String> {
        std::fs::read_to_string(self.own(instance, name)).ok()
    }
}

#[test]
fn the_same_files_have_the_same_id_wherever_they_are() {
    let (a, b) = (App::new("id-a"), App::new("id-b"));
    let first = a.create().unwrap();
    assert!(first.info.id.starts_with("g-") && first.info.id.len() == 18);
    assert!(!first.existed);
    assert_eq!((first.info.files, first.info.bytes), (2, 14));
    // Another folder and another moment.
    assert_eq!(b.create().unwrap().info.sha256, first.info.sha256);
    let again = a.create().unwrap();
    assert!(again.existed);
    assert_eq!(again.info.id, first.info.id);
    assert_eq!(again.info.created_ms, first.info.created_ms);

    let manifest = std::fs::read_to_string(Path::new(&first.dir).join(MANIFEST_FILE)).unwrap();
    assert!(manifest.contains(r"app_dir\\mods\\mod.dll"), "{manifest}");
    let user = std::env::var("USERNAME").unwrap_or_default();
    assert!(
        user.is_empty() || !manifest.contains(&format!(r"Users\\{user}")),
        "{manifest}"
    );

    // Each of these makes another generation.
    let mut ids = BTreeSet::from([first.info.id]);
    write(&a.root.join(r"build\mod.dll"), "build 2");
    ids.insert(a.create().unwrap().info.id);
    write(&a.root.join(r"build\more.txt"), "");
    ids.insert(a.create().unwrap().info.id);
    write(&a.root.join(r"app\game.exe"), "the game, updated");
    ids.insert(a.create().unwrap().info.id);
    assert_eq!(ids.len(), 4);
    assert_eq!(infos(&a.shelf()).len(), 4);
    // And none of them touched the app.
    let installed = std::fs::read_to_string(a.root.join(r"app\mods\mod.dll"));
    assert_eq!(installed.unwrap(), "installed");
}

#[test]
fn an_interrupted_deploy_leaves_the_last_complete_generation() {
    let mut app = App::new("interrupted");
    let good = app.create().unwrap().info.id;

    write(&app.root.join(r"build\mod.dll"), "half of build 2");
    let copy = app.prof.deploy[0].clone();
    app.prof.deploy.push(crate::profile::DeployEntry {
        run: Some("exit 7 # {app_dir}".into()),
        from: None,
        to: None,
        ..copy
    });
    let error = format!("{:#}", app.create().unwrap_err());
    assert!(error.contains("exit code 7"), "{error}");
    let left = || -> Vec<String> {
        names_in(&app.shelf())
            .unwrap()
            .iter()
            .map(|n| n.display().to_string())
            .collect()
    };
    assert_eq!(left(), std::slice::from_ref(&good));

    // vink was killed in the middle, and another one is working right now.
    let killed = app.shelf().join(".partial-1-1");
    let busy = app.shelf().join(".partial-2-2");
    write(&killed.join(r"work\C\Game\mod.dll"), "half");
    write(&busy.join(r"work\C\Game\mod.dll"), "half");
    let working = swap::Lock::wait(&busy).unwrap();
    assert_eq!(find(&app.shelf(), LATEST).unwrap().info.id, good);
    app.give("a", LATEST).unwrap();
    assert_eq!(app.read("a", r"mods\mod.dll").unwrap(), "build 1");
    app.prof.deploy.pop();
    app.create().unwrap();
    assert!(!killed.exists() && busy.exists());
    drop(working);
}

#[test]
fn an_instance_gets_a_generation_whole_and_can_go_back() {
    let app = App::new("use");
    let one = app.create().unwrap().info.id;
    let report = app.give("a", &one).unwrap();
    assert!(!report.unchanged && report.previous.is_none());
    assert!(report.other_files.is_empty(), "{report:?}");
    assert!(app.give("a", &one).unwrap().unchanged);

    write(&app.root.join(r"build\mod.dll"), "build 2");
    std::fs::remove_file(app.root.join(r"build\data\level.txt")).unwrap();
    write(&app.root.join(r"build\extra.txt"), "new");
    let two = app.create().unwrap().info.id;
    write(&app.own("a", "save.txt"), "my game");
    write(&app.own("a", r"mods\data\level.txt"), "changed by the app");
    let report = app.give("a", &two).unwrap();
    assert_eq!(report.previous.as_deref(), Some(one.as_str()));
    let level = r"app\mods\data\level.txt";
    assert_eq!(report.replaced_changes.count, 1);
    assert!(report.replaced_changes.files[0].ends_with(level));
    assert_eq!(report.other_files.count, 1);
    assert!(report.other_files.files[0].ends_with("save.txt"));
    assert_eq!(app.read("a", r"mods\mod.dll").unwrap(), "build 2");
    assert_eq!(app.read("a", r"mods\data\level.txt"), None);
    assert_eq!(app.read("a", "save.txt").unwrap(), "my game");
    // It is empty now, and part of the generation.
    assert!(app.own("a", r"mods\data").is_dir());

    let report = app.back("a").unwrap();
    assert_eq!(report.id, one);
    assert_eq!(app.read("a", r"mods\mod.dll").unwrap(), "build 1");
    assert_eq!(app.read("a", r"mods\data\level.txt").unwrap(), "level 1");
    assert_eq!(app.read("a", r"mods\extra.txt"), None);
    let error = format!("{:#}", app.back("a").unwrap_err());
    assert!(error.contains("no generation before"), "{error}");
    let error = format!("{:#}", app.back("b").unwrap_err());
    assert!(error.contains("has no generation"), "{error}");
}

#[test]
fn copies_do_not_share_their_files() {
    let app = App::new("copies");
    let id = app.create().unwrap().info.id;
    app.give("a", &id).unwrap();
    app.give("b", &id).unwrap();
    write(&app.own("a", r"mods\mod.dll"), "changed");
    assert_eq!(app.read("b", r"mods\mod.dll").unwrap(), "build 1");
    find(&app.shelf(), &id).unwrap().check_files().unwrap();
    let have = app.status("a").unwrap();
    assert_eq!((have.id.as_str(), have.changed.count), (id.as_str(), 1));
    let have = app.status("b").unwrap();
    assert!(have.changed.is_empty());
    assert!(app.status("c").is_none());
    // The same one puts it right.
    let report = app.give("a", &id).unwrap();
    assert!(!report.unchanged && report.previous.is_none());
    assert_eq!(report.replaced_changes.count, 1);
    assert_eq!(app.read("a", r"mods\mod.dll").unwrap(), "build 1");
}

#[test]
fn a_removed_original_is_hidden_and_comes_back() {
    let app = App::with(
        "remove",
        "[[deploy]]\nremove = \"{app_dir}/intro.mp4\"\n[[deploy]]\nremove = \"{app_dir}/mods/mod.dll\"",
    );
    let mark = |name: &str| with_mark(&app.own("a", name));
    let created = app.create().unwrap();
    // The second one was deployed, and then removed.
    assert_eq!((created.info.files, created.info.removed), (1, 2));
    app.give("a", &created.info.id).unwrap();
    assert!(mark("intro.mp4").exists() && mark(r"mods\mod.dll").exists());
    assert!(app.give("a", &created.info.id).unwrap().unchanged);

    let mut plain = app.prof.clone();
    plain.deploy.truncate(1);
    let other = create_in(&app.shelf(), &plain, None, &Quota::default())
        .unwrap()
        .info
        .id;
    app.give("a", &other).unwrap();
    assert!(!mark("intro.mp4").exists() && !mark(r"mods\mod.dll").exists());
    assert_eq!(app.read("a", r"mods\mod.dll").unwrap(), "build 1");

    // Without folders of its own there is nowhere to hide it.
    let error = crate::profile::run_deploy(&app.prof, false, false, None).unwrap_err();
    assert!(format!("{error:#}").contains("never deletes originals"));
    assert!(app.root.join(r"app\intro.mp4").exists());
}

#[test]
fn the_app_may_have_deleted_what_a_generation_brings() {
    let app = App::new("deleted");
    let id = app.create().unwrap().info.id;
    let dll = app.own("a", r"mods\mod.dll");
    write(&with_mark(&dll), "");
    write(&with_mark(dll.parent().unwrap()), "");
    app.give("a", &id).unwrap();
    assert!(dll.exists());
    assert!(!with_mark(&dll).exists() && !with_mark(dll.parent().unwrap()).exists());
}

#[test]
fn a_damaged_generation_changes_nothing() {
    let app = App::new("damaged");
    let one = app.create().unwrap();
    app.give("a", &one.info.id).unwrap();
    write(&app.root.join(r"build\mod.dll"), "build 2");
    let two = app.create().unwrap();
    let kept = Path::new(&two.dir)
        .join(FILES)
        .join(r"app_dir\mods\mod.dll");
    write(&kept, "build X");
    let generation = find(&app.shelf(), &two.info.id).unwrap();
    let error = place_in(&app.files("a"), &app.exe(), &[], &generation, None).unwrap_err();
    assert!(format!("{error:#}").contains("damaged"), "{error:#}");
    assert_eq!(app.read("a", r"mods\mod.dll").unwrap(), "build 1");
    let have = app.status("a").unwrap();
    assert_eq!(have.id, one.info.id);
    drop(generation);
    // The same deploy repairs it.
    assert!(!app.create().unwrap().existed);
    app.give("a", &two.info.id).unwrap();
    assert_eq!(app.read("a", r"mods\mod.dll").unwrap(), "build 2");

    let manifest = Path::new(&one.dir).join(MANIFEST_FILE);
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, text.replace("level.txt", "other.txt")).unwrap();
    let error = find(&app.shelf(), &one.info.id).unwrap_err();
    assert!(format!("{error:#}").contains("was changed"), "{error:#}");
}

#[test]
fn the_originals_it_was_made_for_must_be_there() {
    let app = App::with("base", "[generations]\nbase = [\"{app_dir}/mods\"]");
    let id = app.create().unwrap().info.id;
    let generation = find(&app.shelf(), &id).unwrap();
    let base: Vec<&str> = generation
        .manifest
        .base
        .iter()
        .map(|f| f.path.as_str())
        .collect();
    assert_eq!(base, [r"app_dir\game.exe", r"app_dir\mods\mod.dll"]);
    generation.check_base(&app.exe()).unwrap();
    write(&app.root.join(r"app\mods\mod.dll"), "updated");
    let error = format!("{:#}", generation.check_base(&app.exe()).unwrap_err());
    assert!(error.contains("mod.dll"), "{error}");

    let missing = App::with("base2", "[generations]\nbase = [\"{app_dir}/no.pak\"]");
    let error = format!("{:#}", missing.create().unwrap_err());
    assert!(error.contains("no.pak is not there"), "{error}");
}

#[test]
fn a_deploy_must_stay_in_the_folders_and_out_of_the_state() {
    let refused = |tag: &str, more: &str, why: &str| {
        let app = App::with(tag, more);
        let error = format!("{:#}", app.create().unwrap_err());
        assert!(error.contains(why), "{error}");
        assert!(names_in(&app.shelf()).unwrap().is_empty());
        app
    };
    let outside = refused(
        "outside",
        "[[deploy]]\nfrom = \"C:/Windows/win.ini\"\nto = \"C:/no-such-folder/x.ini\"",
        "not inside [instances] folders",
    );
    assert!(!Path::new("C:/no-such-folder").exists());
    drop(outside);
    refused(
        "instance",
        "[[deploy]]\nrun = \"echo {instance}\"",
        "uses {instance}",
    );
    refused(
        "state",
        "[state]\npaths = [\"{app_dir}/mods/data\"]",
        "[state] paths",
    );
    refused(
        "next-to",
        "[[deploy]]\nrun = \"Set-Content '{app_dir}/../stray.txt' x\"",
        "stray.txt, outside",
    );

    let app = App::with(
        "warned",
        "[[deploy]]\nrun = \"exit 0\"\n[[deploy]]\nrun = \"Set-Content '{app_dir}/tool.exe' x\"",
    );
    let warnings = app.create().unwrap().info.warnings;
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(warnings[0].contains("{app_dir}") && warnings[1].contains("tool.exe"));
}

#[test]
fn names_choose_one_generation_or_none() {
    let app = App::new("names");
    let one = create_in(&app.shelf(), &app.prof, Some("stable"), &Quota::default())
        .unwrap()
        .info;
    write(&app.root.join(r"build\mod.dll"), "build 2");
    std::thread::sleep(std::time::Duration::from_millis(5));
    let two = app.create().unwrap().info;
    let id = |spec: &str| find(&app.shelf(), spec).map(|g| g.info.id);
    assert_eq!(id("stable").unwrap(), one.id);
    assert_eq!(id(LATEST).unwrap(), two.id);
    assert_eq!(id(&one.id[..8]).unwrap(), one.id);
    assert_eq!(
        id(&format!("g-{}", two.sha256.to_uppercase())).unwrap(),
        two.id
    );
    for (spec, why) in [
        ("g-12", "too short"),
        ("other", "no generation other"),
        ("g-zzzz", "no generation g-zzzz"),
    ] {
        let error = format!("{:#}", id(spec).unwrap_err());
        assert!(error.contains(why), "{error}");
    }
    for bad in ["latest", "g-1234", "..", "a/b", ""] {
        assert!(check_alias(bad).is_err(), "{bad}");
    }

    let places = app.places();
    app.give("a", &two.id).unwrap();
    let error = format!("{:#}", remove_in(&places, &two.id).unwrap_err());
    assert!(error.contains("Instance a has"), "{error}");
    let error = format!("{:#}", remove_in(&places, "stable").unwrap_err());
    assert!(error.contains("is stable"), "{error}");
    set_alias(&app.shelf(), "stable", &two.id).unwrap();
    let listed = entries(&places, &Holders::of(&places));
    let newer = listed.iter().find(|e| e.info.id == two.id).unwrap();
    assert_eq!(
        (&*newer.aliases, &*newer.used_by),
        (&["stable".to_string()][..], &["a".to_string()][..])
    );
    remove_in(&places, &one.id).unwrap();
    assert_eq!(infos(&app.shelf()).len(), 1);
    // Forgetting a name leaves the generation.
    assert_eq!(unname_in(&app.shelf(), "stable").unwrap().id, two.id);
    assert!(read_aliases(&app.shelf()).unwrap().is_empty());
    assert!(unname_in(&app.shelf(), "stable").is_err());
    assert_eq!(infos(&app.shelf()).len(), 1);
    // The instance had none before, and the app's own files are untouched.
    assert!(app.root.join(r"app\mods\mod.dll").exists());
}

#[test]
fn paths_are_written_without_the_drive_when_they_can() {
    let exe = Path::new(r"D:\Games\Game\game.exe");
    for (path, name) in [
        (r"D:\Games\Game\mods\a.dll", r"app_dir\mods\a.dll"),
        (r"d:\games\game", "app_dir"),
        (r"D:\Games\Other\a.dll", r"D\Games\Other\a.dll"),
    ] {
        assert_eq!(portable(Path::new(path), exe).unwrap(), Path::new(name));
    }
    let data = expand_root("localappdata", exe).unwrap();
    let name = portable(&data.join(r"Game\x.ini"), exe).unwrap();
    assert_eq!(name, Path::new(r"localappdata\Game\x.ini"));
    assert_eq!(
        located(&name.display().to_string(), exe).unwrap(),
        data.join(r"Game\x.ini")
    );
    assert_eq!(
        located(r"D\Games\Other\a.dll", exe).unwrap(),
        Path::new(r"D:\Games\Other\a.dll")
    );
    for bad in [r"..\x", r"app_dir\..\x", r"C:\x", r"other\x", r"\x", ""] {
        assert!(located(bad, exe).is_err(), "{bad}");
    }
}

#[test]
fn parts_inside_another_one_are_left_out() {
    let parts = [r"C\a b\x", r"C\A", r"C\a\c", r"C\a.txt", r"C\a", r"C\a\b\d"];
    assert_eq!(
        topmost(parts.map(PathBuf::from).to_vec()),
        [r"C\A", r"C\a b\x", r"C\a.txt"].map(PathBuf::from)
    );
}

/// The start of a program, as far as what decides where it runs from.
fn program(path: &Path, machine: u16, text: &str) {
    let mut data = vec![0u8; 0x40];
    data[0x3C] = 0x40;
    data.extend(b"PE\0\0");
    data.extend(machine.to_le_bytes());
    data.extend(text.as_bytes());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, data).unwrap();
}

const X64: u16 = 0x8664;
const X86: u16 = 0x014C;

#[test]
fn a_generation_with_the_app_needs_an_agent_that_can_start_it() {
    let app = App::with("programs", "");
    let build = app.root.join("build");
    let mut whole = app;
    // The build is the whole app.
    whole.prof.deploy[0].to = Some("{app_dir}".into());
    program(&build.join("game.exe"), X64, "build 1");
    let one = whole.create().unwrap();
    assert!(!one.limits.iter().any(|l| l.contains("64-bit")), "{one:?}");
    // The original program does not run anymore, so it may change.
    write(&whole.root.join(r"app\game.exe"), "rebuilt");
    let generation = find(&whole.shelf(), &one.info.id).unwrap();
    generation.check_base(&whole.exe()).unwrap();

    let check = |instance: &str, generation, agent| {
        check_programs_in(&whole.files(instance), &whole.exe(), generation, agent)
    };
    for agent in [NoPrograms::Restricted, NoPrograms::Older] {
        assert!(check("a", None, agent).unwrap().is_none());
        let error = check("a", Some(&generation), agent)
            .unwrap_err()
            .to_string();
        assert!(error.contains("its own version of the app"), "{error}");
    }
    // And the same when it has it already.
    whole.give("a", &one.info.id).unwrap();
    check("a", None, NoPrograms::Restricted).unwrap_err();

    // Another program only may not be the right one.
    program(&build.join("game.exe"), X86, "build 2");
    program(&build.join("tool.exe"), X64, "build 2");
    let two = whole.create().unwrap();
    let shared = two.info.warnings.iter().find(|w| w.contains("64-bit"));
    assert!(
        shared.is_some_and(|w| w.contains("game.exe") && !w.contains("tool.exe")),
        "{two:?}"
    );
    let generation = find(&whole.shelf(), &two.info.id).unwrap();
    let warning = check("a", Some(&generation), NoPrograms::Older).unwrap();
    assert!(warning.is_some_and(|w| w.contains("tool.exe")));
    // This one runs the original app, so it is tied to it.
    write(&whole.root.join(r"app\game.exe"), "rebuilt again");
    generation.check_base(&whole.exe()).unwrap_err();
}

#[test]
fn what_would_not_be_the_same_elsewhere_is_told() {
    let mut app = App::new("limits");
    let has = |all: &[String], what: &str| all.iter().any(|l| l.contains(what));
    let plain = app.create().unwrap();
    assert!(plain.info.warnings.is_empty(), "{plain:?}");
    assert!(has(&plain.limits, "[generations] base") && has(&plain.limits, "[state] paths"));

    app.prof.generations.base = vec!["{app_dir}/intro.mp4".into()];
    app.prof.state.paths = vec!["{app_dir}/saves".into()];
    let intro = app.root.join(r"app\intro.mp4").display().to_string();
    let copy = app.prof.deploy[0].clone();
    let script = format!(
        "Set-Content -LiteralPath '{{app_dir}}/utf8.ini' -Value '{{app_dir}}' -Encoding utf8; \
         Set-Content -LiteralPath '{{app_dir}}/utf16.ini' -Value '{{app_dir}}' -Encoding unicode; \
         Set-Content -LiteralPath '{{app_dir}}/fine.ini' -Value '.partial- no'; \
         Add-Content -LiteralPath '{intro}' -Value 'more'"
    );
    app.prof.deploy.push(crate::profile::DeployEntry {
        run: Some(script),
        from: None,
        to: None,
        ..copy
    });
    let report = app.create().unwrap();
    assert_eq!(report.limits, report.info.warnings);
    let about = |what: &str| report.limits.iter().find(|l| l.contains(what)).unwrap();
    let originals = about("original folders changed");
    assert!(originals.contains("intro.mp4") && !originals.contains("game.exe"));
    let tied = about("temporary folder");
    assert!(
        tied.contains("utf8.ini") && tied.contains("utf16.ini") && !tied.contains("fine.ini"),
        "{tied}"
    );

    // They go with it to the instance.
    app.prof.deploy.pop();
    app.prof.generations.base.clear();
    let id = app.create().unwrap().info.id;
    app.give("a", &id).unwrap();
    write(&app.own("a", "cache.bin"), "x");
    let have = app.status("a").unwrap();
    assert!(has(&have.limits, "[generations] base"), "{have:?}");
    assert!(have.changed.is_empty() && have.other_files.count == 1);
    instances::remove_store(&app.shelf().join(&id)).unwrap();
    assert!(has(&app.status("a").unwrap().limits, &id));
}

#[test]
fn a_state_never_takes_files_of_the_generation() {
    let app = App::new("apart");
    let store = app.files("a").store;
    let part = |name: &str| {
        let own = app.own("a", name);
        own.strip_prefix(&store).unwrap().to_path_buf()
    };
    let whole = [part("")];
    write(&app.own("a", "save.dat"), "progress");
    check_state_apart(&store, "a", &whole).unwrap();
    app.give("a", &app.create().unwrap().info.id).unwrap();
    for state in [whole, [part("mods")], [part(r"MODS\mod.dll")]] {
        let error = check_state_apart(&store, "a", &state).unwrap_err();
        assert!(error.to_string().contains("mod"), "{error}");
    }
    check_state_apart(&store, "a", &[part("saves"), part("save.dat")]).unwrap();
}

/// The test the plan asks for (E6.2b).
#[test]
fn changing_one_copy_changes_nothing_else() {
    let app = App::new("alternate");
    let all = |root: &Path| {
        let found = inventory(root, &names_in(root).unwrap()).unwrap();
        let records = [RECORD_FILE, ".vink-instance.json"];
        found
            .into_iter()
            .filter(|f| !records.contains(&f.path.as_str()))
            .collect::<Vec<_>>()
    };
    let one = app.create().unwrap().info.id;
    write(&app.root.join(r"build\mod.dll"), "build 2");
    let two = app.create().unwrap().info.id;
    for instance in ["a", "b"] {
        app.give(instance, &one).unwrap();
        write(&app.own(instance, r"saves\slot1.sav"), "start");
    }
    let save = app.root.join("saved");
    let state = app.own("a", "saves");
    write(&save.join("slot1.sav"), "start");
    let fixed = || {
        let b = app.files("b").store;
        [app.root.join("app"), b, app.shelf(), save.clone()].map(|root| all(&root))
    };
    let before = fixed();

    write(&app.own("a", r"mods\mod.dll"), "patched");
    write(&app.own("a", "game.log"), "crash");
    write(&app.own("a", r"saves\slot1.sav"), "lost");
    for (id, build) in [(&two, "build 2"), (&one, "build 1"), (&two, "build 2")] {
        app.give("a", id).unwrap();
        assert_eq!(app.read("a", r"mods\mod.dll").unwrap(), build);
        assert_eq!(app.read("a", r"saves\slot1.sav").unwrap(), "lost");
        assert!(fixed() == before);
    }
    // Clean, with the first save.
    app.files("a").forget().unwrap();
    app.give("a", &one).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::copy(save.join("slot1.sav"), state.join("slot1.sav")).unwrap();
    assert_eq!(all(&app.files("a").store), before[1]);
    assert!(fixed() == before);
}
