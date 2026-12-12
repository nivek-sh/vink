use super::*;

struct Temp(PathBuf);

impl Temp {
    fn new(tag: &str) -> Self {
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

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// An installed app, a build of it, and two instances.
struct App {
    root: PathBuf,
    prof: Profile,
    _temp: Temp,
}

impl App {
    fn new(tag: &str) -> Self {
        Self::with(tag, "")
    }

    fn with(tag: &str, more: &str) -> Self {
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

    fn exe(&self) -> PathBuf {
        self.root.join(r"app\game.exe")
    }

    fn shelf(&self) -> PathBuf {
        self.root.join("generations")
    }

    fn create(&self) -> Result<CreateReport> {
        create_in(&self.shelf(), &self.prof, None)
    }

    fn files(&self, instance: &str) -> Files {
        Files::in_store(
            &self.root.join("stores").join(instance),
            &self.exe(),
            &self.prof.instances.folders,
        )
        .unwrap()
        .unwrap()
    }

    fn give(&self, instance: &str, id: &str) -> Result<UseReport> {
        let generation = find(&self.shelf(), id)?;
        generation.check_files()?;
        place_in(&self.files(instance), &self.exe(), &[], &generation, None)
    }

    fn back(&self, instance: &str) -> Result<UseReport> {
        let files = self.files(instance);
        let (generation, previous) = last_one(&self.shelf(), &files.store, instance)?;
        place_in(&files, &self.exe(), &[], &generation, Some(previous))
    }

    /// The instance's version of a file of the app.
    fn own(&self, instance: &str, name: &str) -> PathBuf {
        self.files(instance)
            .stored(&self.root.join("app").join(name))
            .unwrap()
    }

    fn read(&self, instance: &str, name: &str) -> Option<String> {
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
    let have = status(&app.files("a").store).unwrap().unwrap();
    assert_eq!((have.id.as_str(), have.changed.count), (id.as_str(), 1));
    let have = status(&app.files("b").store).unwrap().unwrap();
    assert!(have.changed.is_empty());
    assert!(status(&app.files("c").store).unwrap().is_none());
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
    let other = create_in(&app.shelf(), &plain, None).unwrap().info.id;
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
    let have = status(&app.files("a").store).unwrap().unwrap();
    assert_eq!(have.id, one.info.id);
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
    let one = create_in(&app.shelf(), &app.prof, Some("stable"))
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

    let stores = app.root.join("stores");
    app.give("a", &two.id).unwrap();
    let error = format!(
        "{:#}",
        remove_in(&app.shelf(), &stores, &two.id).unwrap_err()
    );
    assert!(error.contains("Instance a has"), "{error}");
    let error = format!(
        "{:#}",
        remove_in(&app.shelf(), &stores, "stable").unwrap_err()
    );
    assert!(error.contains("is stable"), "{error}");
    set_alias(&app.shelf(), "stable", &two.id).unwrap();
    let listed = entries(&app.shelf(), &stores).unwrap();
    let newer = listed.iter().find(|e| e.info.id == two.id).unwrap();
    assert_eq!(
        (&*newer.aliases, &*newer.used_by),
        (&["stable".to_string()][..], &["a".to_string()][..])
    );
    remove_in(&app.shelf(), &stores, &one.id).unwrap();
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
