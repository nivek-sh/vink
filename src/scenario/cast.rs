//! The apps and windows of a recording, and how the steps of a scenario name
//! them. Run ids, pids and window handles mean nothing in the next session:
//! an app is its profile or its process, and a window its title, which is
//! only written when the app has more than one.

use std::path::Path;

use anyhow::{Result, bail};
use serde_json::{Map, Value};

use super::learn::Privacy;
use crate::protocol::AgentRequest;
use crate::recorder::{Recorded, RunRef, Target, WindowRef};
use crate::replay::plain_title;

struct Window {
    hwnds: Vec<isize>,
    titles: Vec<String>,
    /// Its largest and smallest area.
    area: (i64, i64),
    steps: usize,
}

struct App {
    /// What stays the same when it is started again.
    key: (Option<String>, Option<String>, String),
    /// Its run or process ids, in the order in which they came.
    ids: Vec<String>,
    process: String,
    profile: Option<String>,
    instance: Option<String>,
    windows: Vec<Window>,
}

pub struct Cast {
    apps: Vec<App>,
    /// The app and window with the most steps: the scenario's target.
    main: (usize, usize),
    /// The title of the main window, when the target needs one.
    title: Option<String>,
    /// The first step of the recording starts an app.
    started: bool,
}

fn key(run: Option<&RunRef>, process: &str) -> (Option<String>, Option<String>, String) {
    match run {
        Some(r) => (r.label.clone(), r.instance.clone(), r.exe.to_lowercase()),
        None => (None, None, process.to_lowercase()),
    }
}

fn area(w: &WindowRef) -> i64 {
    i64::from(w.size[0]) * i64::from(w.size[1])
}

/// What all `titles` begin with, so that a counter in them does not matter.
fn common(titles: &[&String]) -> String {
    let mut common = titles[0].as_str();
    for t in &titles[1..] {
        let same = common.char_indices().zip(t.chars());
        let end = same.take_while(|((_, a), b)| a == b).last();
        common = &common[..end.map_or(0, |((i, c), _)| i + c.len_utf8())];
    }
    let mark = |c: char| c.is_whitespace() || matches!(c, '*' | '●' | '•');
    let common = common.trim_matches(mark);
    if common.chars().count() < 3 {
        return titles[0].trim_matches(mark).to_string();
    }
    common.to_string()
}

impl Cast {
    /// `profile` is that of the app with the most steps.
    pub fn of(recorded: &[Recorded], profile: Option<&str>, privacy: &Privacy) -> Result<Self> {
        let mut cast = Self {
            apps: Vec::new(),
            main: (0, 0),
            title: None,
            started: false,
        };
        for rec in recorded {
            if let Some(run) = &rec.started {
                let app = cast.meet(Some(run), &run.exe, &run.id)?;
                if let AgentRequest::Launch {
                    context: Some(c), ..
                } = &rec.req
                {
                    cast.apps[app].profile.clone_from(&c.profile);
                }
            }
            let Some(target) = &rec.target else { continue };
            let pid = target.window.as_ref().map(|w| w.pid.to_string());
            let id = target.run.as_ref().map(|r| r.id.clone()).or(pid);
            let process = target.window.as_ref().map(|w| w.process.as_str());
            let process = process.or(target.run.as_ref().map(|r| r.exe.as_str()));
            let (Some(id), Some(process)) = (id, process) else {
                continue;
            };
            let app = cast.meet(target.run.as_ref(), process, &id)?;
            if let Some(w) = &target.window {
                let waits = matches!(rec.req, AgentRequest::WaitWindow { .. });
                cast.apps[app].see(w, !waits);
            }
        }
        let first = recorded.iter().find(|r| r.note.is_none());
        cast.started = first.is_some_and(|r| r.started.is_some() || !r.ended.is_empty());

        // The first one of those with the most steps.
        let mut most = 0;
        for (a, app) in cast.apps.iter().enumerate() {
            for (w, window) in app.windows.iter().enumerate() {
                if window.steps > most {
                    (most, cast.main) = (window.steps, (a, w));
                }
            }
        }
        if let Some(profile) = profile
            && !cast.apps.is_empty()
        {
            let name = Path::new(profile).file_stem().unwrap_or_default();
            let copy = format!("{}@", name.to_string_lossy());
            for (a, app) in cast.apps.iter_mut().enumerate() {
                let label = app.key.0.as_deref().unwrap_or_default();
                if a == cast.main.0 || format!("{label}@").starts_with(&copy) {
                    app.profile = Some(profile.into());
                }
            }
        }
        let (app, window) = cast.main;
        if cast.needs_title(app, window) {
            let titles = &cast.apps[app].windows[window].titles;
            let title = common(&titles.iter().collect::<Vec<_>>());
            let always = titles.iter().all(|t| t.contains(&title));
            cast.title = Some(title).filter(|t| always && privacy.knows_title(t));
        }
        Ok(cast)
    }

    /// The app of a run or process, new or known.
    fn meet(&mut self, run: Option<&RunRef>, process: &str, id: &str) -> Result<usize> {
        let key = key(run, process);
        let i = match self.apps.iter().position(|a| a.key == key) {
            Some(i) => i,
            None => {
                self.apps.push(App {
                    key,
                    ids: Vec::new(),
                    process: process.into(),
                    profile: None,
                    instance: run.and_then(|r| r.instance.clone()),
                    windows: Vec::new(),
                });
                self.apps.len() - 1
            }
        };
        let app = &mut self.apps[i];
        if app.windows.is_empty() {
            // The process with the window, which a launcher may have started.
            app.process = process.into();
        }
        if app.ids.last().is_none_or(|last| last != id) {
            if app.ids.iter().any(|known| known == id) {
                bail!(
                    "The recording uses two copies of {process} that have the same name, and a scenario could not tell them apart. Record it again with one copy, or start each with `vink run --instance NAME`."
                );
            }
            app.ids.push(id.into());
        }
        Ok(i)
    }

    /// Whether the recording starts the app it is about.
    pub fn is_started(&self) -> bool {
        self.started || self.needs_start()
    }

    /// Whether the scenario can start the app although the recording does not.
    pub fn needs_start(&self) -> bool {
        !self.started
            && self
                .apps
                .get(self.main.0)
                .is_some_and(|a| a.profile.is_some())
    }

    pub fn app_of(&self, run: &RunRef) -> Option<usize> {
        let key = key(Some(run), "");
        self.apps.iter().position(|a| a.key == key)
    }

    pub fn has_profile(&self, app: usize) -> bool {
        self.apps[app].profile.is_some()
    }

    fn find(&self, target: &Target) -> Option<(usize, Option<usize>)> {
        let w = target.window.as_ref();
        let key = key(target.run.as_ref(), w.map_or("", |w| w.process.as_str()));
        let app = self.apps.iter().position(|a| a.key == key)?;
        let windows = &self.apps[app].windows;
        let window = w.and_then(|w| windows.iter().position(|o| o.hwnds.contains(&w.hwnd)));
        Some((app, window))
    }

    /// Whether the agent would pick another window without a title: it takes
    /// the largest one of the app.
    fn needs_title(&self, app: usize, window: usize) -> bool {
        let windows = &self.apps[app].windows;
        let mine = windows[window].area.1;
        let larger = windows
            .iter()
            .enumerate()
            .any(|(i, o)| i != window && o.area.0 >= mine);
        larger || (self.main.0 == app && self.main.1 != window && self.title.is_some())
    }

    /// The title that names the window of a step, if it needs one.
    pub fn title(&self, target: &Target) -> Option<String> {
        let (app, window) = self.find(target)?;
        let window = window?;
        if !self.needs_title(app, window) {
            return None;
        }
        if (app, window) == self.main && self.title.is_some() {
            return self.title.clone();
        }
        let now = plain_title(&target.window.as_ref()?.title);
        let titles = self.apps[app].windows[window].titles.iter();
        let alike: Vec<&String> = titles.filter(|t| plain_title(t) == now).collect();
        Some(common(&alike))
    }

    /// Tells the windows without a title in the scenario apart.
    pub fn window_number(&self, target: &Target) -> usize {
        let Some((app, window)) = self.find(target) else {
            return 0;
        };
        let before: usize = self.apps[..app].iter().map(|a| a.windows.len()).sum();
        before + window.unwrap_or(0) + 1
    }

    /// What a step says to be for `target`: nothing for the scenario's.
    pub fn target(&self, target: &Target, title: Option<&str>) -> Result<Map<String, Value>> {
        let mut out = match self.find(target) {
            Some((app, _)) => self.app_target(app)?,
            None => Map::new(),
        };
        let own = out.is_empty() && title.is_some() && title == self.title.as_deref();
        if let Some(title) = title.filter(|_| !own) {
            out.insert("title".into(), title.into());
        }
        Ok(out)
    }

    /// The same for an app, whatever its window.
    pub fn app_target(&self, app: usize) -> Result<Map<String, Value>> {
        if app == self.main.0 {
            return Ok(Map::new());
        }
        self.name(app)
    }

    fn name(&self, app: usize) -> Result<Map<String, Value>> {
        let mut out = Map::new();
        let Some(a) = self.apps.get(app) else {
            return Ok(out);
        };
        if let Some(profile) = &a.profile {
            out.insert("profile".into(), profile.as_str().into());
            if let Some(instance) = &a.instance {
                out.insert("instance".into(), instance.as_str().into());
            }
            return Ok(out);
        }
        let same = |o: &App| o.process.eq_ignore_ascii_case(&a.process);
        if self.apps.iter().filter(|o| same(o)).count() > 1 {
            bail!(
                "The recording uses more than one copy of {}, which only a profile can tell apart. Start them with `vink run` while you record, or name the profile with --profile.",
                a.process
            );
        }
        out.insert("process".into(), a.process.as_str().into());
        Ok(out)
    }

    /// The target of the scenario.
    pub fn base(&self) -> Result<Map<String, Value>> {
        let mut out = self.name(self.main.0)?;
        if let Some(title) = &self.title {
            out.insert("title".into(), title.as_str().into());
        }
        out.insert("client_area".into(), true.into());
        Ok(out)
    }
}

impl App {
    fn see(&mut self, w: &WindowRef, acts: bool) {
        // After the app starts again, the window with the same title is it.
        let plain = plain_title(&w.title);
        let same = |o: &Window| o.titles.iter().any(|t| plain_title(t) == plain);
        let i = self.windows.iter().position(|o| o.hwnds.contains(&w.hwnd));
        let i = i.or_else(|| self.windows.iter().position(same));
        let i = i.unwrap_or_else(|| {
            self.windows.push(Window {
                hwnds: Vec::new(),
                titles: Vec::new(),
                area: (area(w), area(w)),
                steps: 0,
            });
            self.windows.len() - 1
        });
        let window = &mut self.windows[i];
        if !window.hwnds.contains(&w.hwnd) {
            window.hwnds.push(w.hwnd);
        }
        if !window.titles.contains(&w.title) {
            window.titles.push(w.title.clone());
        }
        window.area = (window.area.0.max(area(w)), window.area.1.min(area(w)));
        window.steps += usize::from(acts);
    }
}
