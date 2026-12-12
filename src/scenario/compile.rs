//! `vink record to-scenario`: writes a scenario for `vink test` from a
//! recording, for a person to read, change and keep.
//!
//! The same recording gives the same file. What a recording does not have (a
//! hidden text, a gesture, what happened while it was paused) becomes a step
//! that fails until somebody writes it, where it happened.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use super::cast::Cast;
use super::file::{comment, tidy, toml_value};
use super::learn::{Anchor, Learned, Lessons, Privacy, learn};
use crate::history::StartedFrom;
use crate::imagediff::{self, Image};
use crate::protocol::{AgentRequest, MouseButton, VisualCondition};
use crate::recorder::{
    Blocked, Check, DEFAULT_THRESHOLD, EndedBy, Expect, Note, Recorded, Target, is_active,
};
use crate::replay::{Session, gap_ms};

/// The pause before each input, at most, for the window to stop changing.
const SETTLE_MS: u64 = 500;
/// A shorter pause while something is held says nothing.
const MIN_PAUSE_MS: u64 = 50;
/// What `vink test` does by itself, which does not need saying.
const TIMEOUT_MS: u64 = 10_000;
const QUIET_MS: u64 = 500;
/// A key or button that was down for less was only pressed.
const LONG_KEY_MS: u64 = 200;
const LONG_CLICK_MS: u64 = 500;
/// Longest text in the name of a step.
const MAX_LABEL: usize = 40;

#[derive(Debug, Default)]
pub struct Options {
    /// The recording with the extension `.toml`, unless it is given.
    pub out: Option<PathBuf>,
    pub learn: bool,
    /// The profile of the app that the recording is about.
    pub profile: Option<String>,
    /// Also write what may show a hidden text.
    pub include_private: bool,
    pub force: bool,
}

pub fn to_scenario(file: &Path, opts: &Options) -> Result<Value> {
    if is_active(file) {
        bail!("This recording is not over. Run `vink record stop` first.");
    }
    let recorded = crate::recorder::load(file)?;
    if opts.learn {
        crate::replay::check_agents(&recorded, &Default::default())?;
    }
    let env = |name: &str| std::env::var(name).ok();
    convert(&mut crate::replay::live(), file, &recorded, opts, &env)
}

/// `s` is only used to learn.
pub(super) fn convert(
    s: &mut dyn Session,
    file: &Path,
    recorded: &[Recorded],
    opts: &Options,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Value> {
    if recorded.is_empty() {
        bail!("{} has no steps", file.display());
    }
    if recorded.iter().any(|r| r.v.is_none()) {
        bail!(
            "{} was made by an older vink and does not say which app each step was for. Record it again.",
            file.display()
        );
    }
    let folder = file.parent().unwrap_or(Path::new(""));
    crate::replay::check_images(recorded, folder)?;
    let out = match &opts.out {
        Some(out) => out.clone(),
        None => file.with_extension("toml"),
    };
    if out == file {
        bail!("The scenario needs another name than the recording");
    }
    let refuse = |path: &Path| {
        if path.exists() && !opts.force {
            bail!("{} exists; pass --force to overwrite it", path.display());
        }
        Ok(())
    };
    refuse(&out)?;

    let stem = out.file_stem().unwrap_or_default().to_string_lossy();
    let privacy = Privacy::of(recorded, opts.include_private);
    let lessons = if opts.learn {
        let secrets = secrets(recorded, &stem, env)?;
        learn(s, recorded, folder, &privacy, &secrets)?
    } else {
        Lessons::default()
    };
    let mut draft = Draft {
        recorded,
        lessons: &lessons,
        privacy: &privacy,
        cast: Cast::of(recorded, opts.profile.as_deref(), &privacy)?,
        folder,
        stem: &stem,
        entries: Vec::new(),
        pictures: Vec::new(),
        anchors: BTreeMap::new(),
        fill: Vec::new(),
        notes: Vec::new(),
        held: BTreeSet::new(),
        texts: 0,
        stopped: None,
    };
    draft.write()?;
    let source = file.file_name().unwrap_or_default().to_string_lossy();
    let text = draft.toml(&source, opts.learn)?;
    super::parse(&text, "The scenario that vink wrote")?;

    let beside = |name: &String| out.with_file_name(name);
    for (name, _) in &draft.pictures {
        refuse(&beside(name))?;
    }
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent)?;
    }
    for (name, picture) in &draft.pictures {
        match picture {
            Picture::Saved(from) => fs::copy(from, beside(name)).map(drop)?,
            Picture::New(image) => imagediff::write_png(&beside(name), image)?,
        }
    }
    fs::write(&out, text).with_context(|| format!("Could not write {}", out.display()))?;
    let images: Vec<String> = draft
        .pictures
        .iter()
        .map(|(name, _)| beside(name).display().to_string())
        .collect();
    let mut report = json!({
        "scenario": out.display().to_string(),
        "steps": draft.entries.len(),
        "images": images,
        "found_by": draft.anchors,
        "to_fill_in": draft.fill,
    });
    if let Some(stopped) = &lessons.stopped {
        report["learned_until"] = stopped.as_str().into();
    }
    Ok(report)
}

/// The environment variable for the hidden text number `n`, from 1.
fn variable(stem: &str, n: usize) -> String {
    let name: String = stem
        .chars()
        .map(|c| match c {
            c if c.is_ascii_alphanumeric() => c.to_ascii_uppercase(),
            _ => '_',
        })
        .collect();
    let digit = name.starts_with(|c: char| c.is_ascii_digit());
    let prefix = if digit { "VINK_" } else { "" };
    format!("{prefix}{name}_TEXT_{n}")
}

/// The hidden texts, which are needed to do the steps again, and also to see
/// them in what the app shows and keep them out of the file.
fn secrets(
    recorded: &[Recorded],
    stem: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Vec<String>> {
    let hidden = |r: &&Recorded| r.blocked == Some(Blocked::HiddenText);
    let names = (1..=recorded.iter().filter(hidden).count()).map(|n| variable(stem, n));
    names
        .map(|name| {
            let value = env(&name).filter(|v| !v.is_empty());
            value.with_context(|| {
                format!(
                    "The recording has a hidden text. Set the environment variable {name} to it: vink types it while it learns, and does not write it anywhere."
                )
            })
        })
        .collect()
}

enum Picture {
    /// A file of the recording.
    Saved(PathBuf),
    New(Image),
}

/// A step, as it goes to the file.
struct Entry {
    comments: Vec<String>,
    fields: Map<String, Value>,
}

struct Draft<'a> {
    recorded: &'a [Recorded],
    lessons: &'a Lessons,
    privacy: &'a Privacy,
    cast: Cast,
    folder: &'a Path,
    stem: &'a str,
    entries: Vec<Entry>,
    /// Files to put next to the scenario.
    pictures: Vec<(String, Picture)>,
    /// How many steps find their place in each way.
    anchors: BTreeMap<&'static str, usize>,
    /// What somebody still has to write.
    fill: Vec<String>,
    /// Comments for the next step.
    notes: Vec<String>,
    /// Keys and gamepads that are down.
    held: BTreeSet<String>,
    /// Hidden texts so far.
    texts: usize,
    /// The app that the last step stopped.
    stopped: Option<usize>,
}

/// The fields of an object, for [`Draft::push`].
fn fields(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

/// `text` in quotes, cut to fit the name of a step.
fn quoted(text: &str) -> String {
    let cut: String = text.chars().take(MAX_LABEL).collect();
    let more = if cut.len() < text.len() { "..." } else { "" };
    format!("\"{cut}{more}\"")
}

impl Draft<'_> {
    fn note(&mut self, text: impl Into<String>) {
        self.notes.push(text.into());
    }

    /// Adds a step. The target is empty for the scenario's.
    fn push(&mut self, kind: &str, label: &str, target: Map<String, Value>, rest: Value) {
        let mut all = Map::new();
        if !label.is_empty() {
            all.insert("label".into(), label.into());
        }
        all.insert("do".into(), kind.into());
        if !target.is_empty() {
            all.insert("target".into(), target.into());
        }
        // `null` stands for what does not need saying.
        all.extend(fields(rest).into_iter().filter(|(_, v)| !v.is_null()));
        self.entries.push(Entry {
            comments: std::mem::take(&mut self.notes),
            fields: all,
        });
        self.stopped = None;
    }

    /// The number of the next step.
    fn number(&self) -> usize {
        self.entries.len() + 1
    }

    fn todo(&mut self, what: String) {
        self.fill.push(format!("step {}: {what}", self.number()));
        self.push("todo", "", Map::new(), json!({ "what": what }));
    }

    fn picture(&mut self, picture: Picture) -> String {
        let name = format!("{}.step-{:02}.png", self.stem, self.number());
        self.pictures.push((name.clone(), picture));
        name
    }

    fn write(&mut self) -> Result<()> {
        if self.cast.needs_start() {
            self.push(
                "run",
                "start the app",
                Map::new(),
                json!({ "restart": true }),
            );
        }
        let recorded = self.recorded;
        for (i, rec) in recorded.iter().enumerate() {
            let previous = i.checked_sub(1).map(|p| &recorded[p]);
            self.line(i, rec, gap_ms(previous, rec))?;
        }
        Ok(())
    }

    fn line(&mut self, i: usize, rec: &Recorded, gap: u64) -> Result<()> {
        use AgentRequest as R;
        if let Some(note) = &rec.note {
            self.about_the_recording(note);
            return Ok(());
        }
        if !self.held.is_empty() && gap >= MIN_PAUSE_MS {
            // How long it is held is part of the input.
            self.push("sleep", "", Map::new(), json!({ "ms": gap }));
        }
        for check in &rec.wait {
            self.check(i, rec.target.as_ref(), check)?;
        }
        if rec.blocked == Some(Blocked::Gesture) {
            self.todo(
                "The person held a mouse button while they did something else, which vink cannot do. Write the steps that do the same."
                    .into(),
            );
            return Ok(());
        }
        if rec.blocked == Some(Blocked::HiddenText) {
            self.texts += 1;
            let name = variable(self.stem, self.texts);
            let target = self.target(rec.target.as_ref())?;
            let what = format!("set the environment variable {name} to the hidden text");
            self.fill.push(format!("step {}: {what}", self.number()));
            self.note("This text was hidden while recording.");
            self.push(
                "type",
                "type the hidden text",
                target,
                json!({ "text_env": name }),
            );
            return Ok(());
        }
        if let Some(why) = &rec.unlinked {
            self.todo(format!(
                "Do the `{}` of the recording. vink does not know its app: {why}.",
                rec.op()
            ));
            return Ok(());
        }
        match &rec.req {
            // Only its checks count, and each step brings its window up.
            R::Ping | R::Focus { .. } => {}
            R::Launch { .. } => self.launch(rec)?,
            R::Stop { .. } | R::Kill { .. } => self.end(rec)?,
            R::Exec { .. } => self.exec(rec),
            R::WaitWindow { .. } => self.wait_window(rec)?,
            R::WaitVisual {
                condition,
                quiet_ms,
                threshold,
                timeout_ms,
                ..
            } => {
                if rec.seen.met == Some(false) {
                    self.note("The recording waited here for something that did not come.");
                    return Ok(());
                }
                let target = self.target(rec.target.as_ref())?;
                let label = match condition {
                    VisualCondition::Stable => "wait until the window stops changing",
                    VisualCondition::Changed => "wait until the window changes",
                    VisualCondition::NonBlack => "wait until the window shows something",
                };
                let rest = json!({
                    "until": condition,
                    "quiet_ms": unless(*quiet_ms, QUIET_MS),
                    "threshold": threshold,
                    "timeout_ms": unless(*timeout_ms, TIMEOUT_MS),
                });
                self.push("wait", label, target, rest);
            }
            R::ClipboardSet {
                text: Some(text), ..
            } => {
                let label = format!("copy {}", quoted(text));
                self.push("clipboard", &label, Map::new(), json!({ "text": text }));
            }
            _ => self.input(i, rec)?,
        }
        Ok(())
    }

    fn about_the_recording(&mut self, note: &Note) {
        match note {
            Note::Paused { ms } => self.todo(format!(
                "The recording was paused for {:.1} s. Write the steps for what was done then, or delete this one if it was nothing.",
                *ms as f64 / 1000.0
            )),
            Note::Ended { why, .. } => match why {
                EndedBy::AppEnded => self.note("The app ended here."),
                EndedBy::Person | EndedBy::ViewClosed => {}
                _ => self.todo(format!(
                    "The recording ended because {}. Write the steps that are missing, or delete this one.",
                    why.describe()
                )),
            },
            Note::Started => {}
        }
    }

    /// The target of a step for `target`, when it is not the scenario's.
    fn target(&mut self, target: Option<&Target>) -> Result<Map<String, Value>> {
        let Some(target) = target else {
            return Ok(Map::new());
        };
        let Some(title) = self.cast.title(target) else {
            return self.cast.target(target, None);
        };
        if self.privacy.knows_title(&title) {
            return self.cast.target(target, Some(&title));
        }
        // It fails until somebody writes it: no window has this title.
        let n = self.cast.window_number(target);
        let blank = format!("FILL IN the title of window {n}");
        let what = format!("write a part of the title of window {n}");
        if !self.fill.iter().any(|f| f.ends_with(&what)) {
            self.fill.push(format!("step {}: {what}", self.number()));
        }
        self.note(
            "The title of this window may show the hidden text. Write a part of it that does not.",
        );
        self.cast.target(target, Some(&blank))
    }

    fn check(&mut self, i: usize, target: Option<&Target>, check: &Check) -> Result<()> {
        let mut to = self.target(target)?;
        let timeout = check.timeout_ms.and_then(|t| unless(t, TIMEOUT_MS));
        let label = format!("expect {}", check.on.describe());
        match &check.on {
            Expect::Ui {
                name,
                control_type,
                exact,
            } => {
                let rest = json!({
                    "name": name,
                    "type": control_type,
                    "exact": unless(*exact, false),
                    "timeout_ms": timeout,
                });
                self.push("expect_ui", &label, to, rest);
            }
            Expect::Text { text, lang } => {
                let label = format!("expect the text {}", quoted(text));
                let rest = json!({ "text": text, "lang": lang, "timeout_ms": timeout });
                self.push("expect_text", &label, to, rest);
            }
            Expect::Image {
                file,
                client_area,
                threshold,
                max_ratio,
                masks,
            } => {
                if self.privacy.is_after(i) {
                    self.note(
                        "Look at this picture before you share it: it was taken after the hidden text.",
                    );
                }
                let baseline = self.picture(Picture::Saved(self.folder.join(file)));
                let masks: Vec<String> = masks
                    .iter()
                    .map(|m| format!("{},{},{},{}", m.x, m.y, m.width, m.height))
                    .collect();
                if !client_area {
                    to.insert("client_area".into(), false.into());
                }
                let rest = json!({
                    "baseline": baseline,
                    "max_ratio": max_ratio,
                    "threshold": unless(*threshold, DEFAULT_THRESHOLD),
                    "masks": Some(masks).filter(|m| !m.is_empty()),
                    "timeout_ms": timeout,
                });
                let label = "expect the window to look as it did";
                self.push("expect_screenshot", label, to, rest);
            }
            Expect::Health { state } => {
                let label = format!("expect the app to be {}", state.name());
                let rest = json!({ "state": state, "timeout_ms": timeout });
                self.push("expect_health", &label, to, rest);
            }
        }
        Ok(())
    }

    fn launch(&mut self, rec: &Recorded) -> Result<()> {
        let AgentRequest::Launch {
            exe,
            args,
            env,
            working_dir,
            wait_process,
            timeout_ms,
            context,
            ..
        } = &rec.req
        else {
            return Ok(());
        };
        let app = rec.started.as_ref().and_then(|r| self.cast.app_of(r));
        if let Some(app) = app.filter(|&a| self.cast.has_profile(a)) {
            if self.stopped == Some(app) {
                // `restart` does that.
                self.entries.pop();
            }
            let context = context.as_deref();
            if context.is_some_and(|c| c.generation.is_some()) {
                self.note("The recording began with the files of a generation. Put them back before the test.");
            }
            match context.and_then(|c| Some(c.initial_state.as_ref()?.kind)) {
                Some(StartedFrom::Saved) => {
                    self.note("The recording began with a saved state. Put it back before the test.");
                }
                Some(StartedFrom::Empty) => self.note(
                    "The recording began without saved files. Delete them before the test.",
                ),
                Some(StartedFrom::Inherited) => self.note(
                    "The recording began with the files that the instance had then. The test begins with those it has now.",
                ),
                Some(StartedFrom::Unknown) | None => {}
            }
            let target = self.cast.app_target(app)?;
            self.push("run", "start the app", target, json!({ "restart": true }));
            return Ok(());
        }
        let name = exe.rsplit(['\\', '/']).next().unwrap_or(exe);
        if working_dir.is_some() || !env.is_empty() {
            let mut also: Vec<&str> = env.keys().map(String::as_str).collect();
            if working_dir.is_some() {
                also.insert(0, "a working folder");
            }
            self.note(format!(
                "The recording also gave it {}. For that, use a profile and the step `run`.",
                also.join(", ")
            ));
        }
        let rest = json!({
            "exe": exe,
            "args": Some(args).filter(|a| !a.is_empty()),
            "wait_process": wait_process,
            "timeout_ms": unless(*timeout_ms, TIMEOUT_MS),
        });
        self.push("launch", &format!("start {name}"), Map::new(), rest);
        Ok(())
    }

    fn end(&mut self, rec: &Recorded) -> Result<()> {
        let mut done = Vec::new();
        for ended in &rec.ended {
            if done.contains(&ended) {
                continue;
            }
            done.push(ended);
            if let Some(process) = &ended.process {
                let label = format!("end {process}");
                self.push("kill", &label, Map::new(), json!({ "process": process }));
            } else if let Some(run) = &ended.run {
                let app = self.cast.app_of(run);
                let target = app.map_or(Ok(Map::new()), |a| self.cast.app_target(a))?;
                self.push("stop", "stop the app", target, json!({}));
                self.stopped = app;
            }
        }
        Ok(())
    }

    fn exec(&mut self, rec: &Recorded) {
        let AgentRequest::Exec {
            command,
            shell,
            working_dir,
            timeout_ms,
        } = &rec.req
        else {
            return;
        };
        if working_dir.is_some() {
            self.note("It ran in a folder of its own. Go there in the command.");
        }
        let rest = json!({
            "command": command,
            "shell": unless(*shell, Default::default()),
            "expect_exit": rec.seen.exit_code.and_then(|c| unless(c, 0)),
            "timeout_ms": unless(*timeout_ms, TIMEOUT_MS),
        });
        self.push(
            "exec",
            &format!("run {}", quoted(command)),
            Map::new(),
            rest,
        );
    }

    fn wait_window(&mut self, rec: &Recorded) -> Result<()> {
        let AgentRequest::WaitWindow {
            process_name,
            title_contains,
            gone,
            timeout_ms,
            ..
        } = &rec.req
        else {
            return Ok(());
        };
        let target = match (&rec.target, title_contains) {
            (Some(target), Some(title)) => self.cast.target(target, Some(title))?,
            (Some(target), None) => self.target(Some(target))?,
            (None, _) => fields(json!({ "process": process_name, "title": title_contains }))
                .into_iter()
                .filter(|(_, v)| !v.is_null())
                .collect(),
        };
        let mut label = String::from("wait for the window");
        if let Some(title) = title_contains {
            label = format!("{label} {}", quoted(title));
        }
        if *gone {
            label = format!("{label} to close");
        }
        let rest = json!({
            "gone": unless(*gone, false),
            "timeout_ms": unless(*timeout_ms, TIMEOUT_MS),
        });
        self.push("wait_window", &label, target, rest);
        Ok(())
    }

    /// Where line `i` used the mouse, for `on`, and a name for it.
    fn place(&mut self, i: usize, (x, y): (i32, i32), client_area: bool) -> (Value, String) {
        let lesson = self.lessons.places.get(&i);
        let Some(Ok(Learned { anchor, at })) = lesson else {
            *self.anchors.entry("position").or_default() += 1;
            let target = self.recorded[i].target.as_ref();
            let window = target.and_then(|t| t.window.as_ref());
            let size = window.map(|w| if client_area { w.client } else { w.size });
            self.note(match lesson {
                Some(Err(why)) => format!("By position: {why}."),
                _ => "By position.".into(),
            });
            let mut on = fields(json!({ "x": x, "y": y }));
            if let Some(size) = size {
                on.insert("window".into(), json!(size));
            }
            if !client_area {
                on.insert("client_area".into(), false.into());
            }
            return (on.into(), format!("{x}, {y}"));
        };
        let (way, mut on, name) = match anchor {
            Anchor::Control { name, control_type } => (
                "control",
                json!({ "name": name, "type": control_type, "exact": true }),
                quoted(name),
            ),
            Anchor::Text(text) => ("text", json!({ "text": text }), quoted(text)),
            Anchor::Picture(image) => {
                let file = self.picture(Picture::New(image.clone()));
                (
                    "image",
                    json!({ "image": file }),
                    format!("what {file} shows"),
                )
            }
        };
        *self.anchors.entry(way).or_default() += 1;
        if let Some(at) = at {
            on["at"] = json!(at);
        }
        (on, name)
    }

    fn input(&mut self, i: usize, rec: &Recorded) -> Result<()> {
        use AgentRequest as R;
        let to = self.target(rec.target.as_ref())?;
        match &rec.req {
            R::Key { keys, hold_ms, .. } => {
                let (first, n) = (keys.first().cloned().unwrap_or_default(), keys.len());
                let label = if n > 1 && keys.iter().all(|k| *k == first) {
                    format!("press {first} {n} times")
                } else {
                    format!("press {}", keys.join(", "))
                };
                let hold = Some(*hold_ms).filter(|ms| *ms >= LONG_KEY_MS);
                self.push("key", &label, to, json!({ "keys": keys, "hold_ms": hold }));
            }
            R::KeyDown { keys, .. } => {
                self.held.extend(keys.iter().map(|k| k.to_lowercase()));
                let label = format!("hold {}", keys.join(", "));
                self.push("key_down", &label, to, json!({ "keys": keys }));
            }
            R::KeyUp { keys, .. } => {
                let all = keys.is_empty();
                self.held.retain(|held| {
                    let gamepad = held.starts_with("gamepad ");
                    gamepad || (!all && !keys.iter().any(|k| k.to_lowercase() == *held))
                });
                let label = format!("let go of {}", keys.join(", "));
                let label = if all { "let go of all keys" } else { &label };
                self.push("key_up", label, to, json!({ "keys": keys }));
            }
            R::TypeText { text, .. } => {
                let label = format!("type {}", quoted(text));
                self.push("type", &label, to, json!({ "text": text }));
            }
            R::MouseMove {
                x, y, client_area, ..
            } => {
                let (on, name) = self.place(i, (*x, *y), *client_area);
                self.push("move", &format!("point at {name}"), to, json!({ "on": on }));
            }
            R::Click {
                x,
                y,
                button,
                double,
                client_area,
                hold_ms,
                ..
            } => {
                let (on, name) = self.place(i, (*x, *y), *client_area);
                let what = match (button, double) {
                    (MouseButton::Left, false) => "click".to_string(),
                    (MouseButton::Left, true) => "double-click".to_string(),
                    (other, _) => format!("{}-click", json!(other).as_str().unwrap_or_default()),
                };
                let rest = json!({
                    "on": on,
                    "button": unless(*button, MouseButton::Left),
                    "double": unless(*double, false),
                    "hold_ms": Some(*hold_ms).filter(|ms| *ms > LONG_CLICK_MS),
                });
                self.push("click", &format!("{what} {name}"), to, rest);
            }
            R::Drag {
                x1,
                y1,
                x2,
                y2,
                button,
                duration_ms,
                client_area,
                ..
            } => {
                let (on, name) = self.place(i, (*x1, *y1), *client_area);
                let rest = json!({
                    "on": on,
                    "by": [x2 - x1, y2 - y1],
                    "button": unless(*button, MouseButton::Left),
                    "duration_ms": duration_ms,
                });
                self.push("drag", &format!("drag {name}"), to, rest);
            }
            R::Scroll {
                delta,
                horizontal,
                x,
                y,
                client_area,
                ..
            } => {
                let place = x.zip(*y).map(|point| self.place(i, point, *client_area).0);
                let way = match (horizontal, *delta > 0) {
                    (false, true) => "up",
                    (false, false) => "down",
                    (true, true) => "right",
                    (true, false) => "left",
                };
                let rest = json!({
                    "delta": delta,
                    "horizontal": unless(*horizontal, false),
                    "on": place,
                });
                self.push("scroll", &format!("scroll {way}"), to, rest);
            }
            R::MouseMoveRelative {
                dx,
                dy,
                duration_ms,
                ..
            } => {
                let rest = json!({
                    "dx": dx,
                    "dy": dy,
                    "duration_ms": unless(*duration_ms, 0),
                });
                self.push("mouse_move_relative", "turn with the mouse", to, rest);
            }
            R::Gamepad {
                slot,
                steps,
                hold,
                reset,
                disconnect,
                ..
            } => {
                let name = format!("gamepad {slot}");
                if *hold {
                    self.held.insert(name);
                } else {
                    self.held.remove(&name);
                }
                let steps = steps.iter().map(|s| tidy(json!(s))).collect::<Vec<_>>();
                let rest = json!({
                    "slot": unless(*slot, 0),
                    "steps": Some(steps).filter(|s| !s.is_empty()),
                    "hold": unless(*hold, false),
                    "reset": unless(*reset, false),
                    "disconnect": unless(*disconnect, false),
                });
                self.push("gamepad", "use the gamepad", to, rest);
            }
            R::UiAct {
                name,
                control_type,
                exact,
                action,
                value,
                ..
            } => {
                // The control it was, rather than what was asked for.
                let (name, kind, exact) = match &rec.seen.control {
                    Some(c) if !c.name.is_empty() => (Some(&c.name), Some(&c.control_type), true),
                    _ => (name.as_ref(), control_type.as_ref(), *exact),
                };
                let action = json!(action);
                let verb = action.as_str().unwrap_or_default().replace('_', " ");
                let what = name.or(kind).map_or(String::new(), |n| quoted(n));
                let rest = json!({
                    "name": name,
                    "type": kind,
                    "exact": unless(exact, false),
                    "action": Some(&action).filter(|a| *a != "invoke"),
                    "value": value,
                });
                self.push("ui", &format!("{verb} {what}"), to, rest);
            }
            other => self.todo(format!(
                "Do the `{}` of the recording, which `vink test` has no step for.",
                crate::dispatch::op_name(other)
            )),
        }
        Ok(())
    }

    fn toml(&self, source: &str, learned: bool) -> Result<String> {
        let mut head = vec![format!(
            "Made from {source} by `vink record to-scenario`. Change what you need."
        )];
        if self.anchors.contains_key("position") {
            head.push("A step by position needs a window of the same size, with everything in the same place.".into());
            if !learned {
                head.push("With --learn, vink does the steps again and looks for the control, text or picture at each one.".into());
            }
        }
        if self.lessons.stopped.is_some() {
            head.push("vink could not do all the steps again, so it does not know what the last ones were on.".into());
        }
        if !self.cast.is_started() {
            head.push("The app has to be open: the recording does not start it.".into());
        }
        let mut out = String::new();
        comment(&mut out, &head);
        let table = |out: &mut String, name: &str, fields: &Map<String, Value>| {
            out.push_str(&format!("\n{name}\n"));
            for (key, v) in fields {
                out.push_str(&format!("{key} = {}\n", toml_value(v)));
            }
        };
        out.push_str(&format!("name = {}\n", toml_value(&json!(self.stem))));
        table(&mut out, "[target]", &self.cast.base()?);
        let options = fields(json!({ "settle_ms": SETTLE_MS }));
        table(&mut out, "[options]", &options);
        for e in &self.entries {
            if !e.comments.is_empty() {
                out.push('\n');
                comment(&mut out, &e.comments);
            }
            let mut step = String::new();
            table(&mut step, "[[steps]]", &e.fields);
            let blank = usize::from(!e.comments.is_empty());
            out.push_str(&step[blank..]);
        }
        if !self.notes.is_empty() {
            out.push('\n');
            comment(&mut out, &self.notes);
        }
        Ok(out)
    }
}

/// `value`, unless it is what `vink test` takes without being told.
fn unless<T: PartialEq>(value: T, default: T) -> Option<T> {
    (value != default).then_some(value)
}
