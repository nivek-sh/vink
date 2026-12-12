//! Which run and window of this session a recorded one is now. Nothing here
//! talks to the agent: the caller passes the session's runs and windows.
//!
//! A recorded run is the one its launch started during the replay, the one
//! `--link` names, or the only running one of the same app and name. A
//! recorded window is then looked for among that run's windows only. When
//! two fit, there is no link: the replay stops instead of choosing.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::process::process_name_matches;
use crate::protocol::WindowInfo;
use crate::recorder::{Recorded, RunRef, Target, WindowRef, World};
use crate::runs::RunInfo;

/// What a replay found different from the recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    MissingRun,
    AmbiguousRun,
    /// The run ended or crashed.
    RunEnded,
    NotResponding,
    MissingWindow,
    AmbiguousWindow,
    /// The window has another size, so recorded points mean something else.
    OtherSize,
    /// Another app is on top of the point to act on.
    Covered,
    /// A condition did not hold in time.
    Condition,
    /// The request failed.
    Failed,
    /// Nobody answered: the agent or its session is gone.
    NoAgent,
    /// A person has control of the app, or took it meanwhile.
    OtherControl,
    /// The request worked, with another result.
    OtherResult,
    /// The recording does not say what the step acted on.
    Unlinked,
    /// The person left out what they typed here.
    HiddenText,
    /// The person did something that no request does.
    Gesture,
}

impl Kind {
    /// The step could not be tied to its app, or could not reach it. That
    /// tells nothing about how the app behaves.
    pub fn is_of_the_setup(self) -> bool {
        matches!(
            self,
            Self::MissingRun
                | Self::AmbiguousRun
                | Self::AmbiguousWindow
                | Self::OtherSize
                | Self::Covered
                | Self::Unlinked
                | Self::NoAgent
                | Self::OtherControl
                | Self::HiddenText
                | Self::Gesture
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Miss {
    pub kind: Kind,
    pub expected: String,
    pub found: String,
}

impl Miss {
    pub fn new(kind: Kind, expected: impl Into<String>, found: impl Into<String>) -> Self {
        Self {
            kind,
            expected: expected.into(),
            found: found.into(),
        }
    }
}

/// The answer to "which one is it now?".
#[derive(Debug, PartialEq)]
pub enum Found<T> {
    Yes(T),
    /// Not yet; it may come.
    Wait(Miss),
    /// Waiting does not help.
    Stop(Miss),
}

/// The links made so far.
#[derive(Debug, Default)]
pub struct Links {
    /// Run ids by recorded run id.
    runs: HashMap<String, String>,
    /// Window handle and pid by recorded window handle.
    windows: HashMap<isize, (isize, u32)>,
    /// Pids by recorded pid, for apps without a run.
    pids: HashMap<u32, u32>,
    /// `--link`: run ids by recorded run id or label.
    given: HashMap<String, String>,
    /// Recorded runs that a step of the recording launches.
    launches: HashSet<String>,
    /// Every title each recorded window had: a title often changes while an
    /// app loads, and a replay may look earlier or later.
    titles: HashMap<isize, Vec<String>>,
    /// Accept the only window there is, whatever its title.
    pub any_title: bool,
}

fn run_text(r: &RunInfo) -> String {
    match &r.label {
        Some(l) => format!("{l} ({})", r.run_id),
        None => format!("{} ({})", r.exe, r.run_id),
    }
}

fn window_text(w: &WindowInfo) -> String {
    format!("'{}' ({}, pid {})", w.title, w.process_name, w.pid)
}

fn list(items: impl Iterator<Item = String>, none: &str) -> String {
    let all: Vec<String> = items.collect();
    if all.is_empty() {
        none.into()
    } else {
        all.join(", ")
    }
}

/// A title without what changes by itself: numbers (an FPS counter, a build)
/// and the mark of an unsaved document.
pub fn plain_title(title: &str) -> String {
    let letters: String = title
        .chars()
        .filter(|c| !c.is_numeric() && !matches!(c, '*' | '●' | '•'))
        .collect();
    letters
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub fn is_usable(w: &WindowInfo) -> bool {
    w.visible && w.width > 0 && w.height > 0
}

/// Whether `title` contains `part` in any case, as the agent compares them.
pub fn title_has(title: &str, part: &str) -> bool {
    title.to_lowercase().contains(&part.to_lowercase())
}

impl Links {
    pub fn new(recorded: &[Recorded], given: &[(String, String)], any_title: bool) -> Self {
        let mut titles: HashMap<isize, Vec<String>> = HashMap::new();
        let windows = recorded.iter().filter_map(|r| r.target.as_ref());
        for w in windows.filter_map(|t| t.window.as_ref()) {
            let seen = titles.entry(w.hwnd).or_default();
            if !seen.contains(&w.title) {
                seen.push(w.title.clone());
            }
        }
        let started = recorded.iter().filter_map(|r| r.started.as_ref());
        Self {
            given: given.iter().cloned().collect(),
            launches: started.map(|r| r.id.clone()).collect(),
            titles,
            any_title,
            ..Self::default()
        }
    }

    /// The replay launched `now` where the recording launched `recorded`.
    pub fn launched(&mut self, recorded: &RunRef, now: &str) {
        self.runs.insert(recorded.id.clone(), now.to_string());
    }

    /// `target` was just read from window `w`: it stands for itself.
    pub fn take(&mut self, target: &Target, w: &WindowInfo) {
        if let Some(run) = &target.run {
            self.launched(run, &run.id);
        }
        self.windows.insert(w.hwnd, (w.hwnd, w.pid));
        self.pids.insert(w.pid, w.pid);
    }

    /// Whether the window that `target` is linked to is still there.
    pub fn is_open(&self, target: &Target, world: &World) -> bool {
        let linked = target.window.as_ref();
        linked
            .and_then(|w| self.windows.get(&w.hwnd))
            .is_none_or(|&(hwnd, pid)| world.window(hwnd).is_some_and(|w| w.pid == pid))
    }

    /// Why the run that `target` is linked to has ended, if it has.
    pub fn ended(&self, target: &Target, world: &World) -> Option<Miss> {
        let id = self.runs.get(&target.run.as_ref()?.id)?;
        match trouble::<()>(id, world) {
            Some(Found::Stop(miss)) => Some(miss),
            _ => None,
        }
    }

    /// Recorded run ids and what they are now.
    pub fn report(&self) -> Vec<(String, String)> {
        let mut all: Vec<_> = self
            .runs
            .iter()
            .map(|(a, b)| (a.clone(), b.clone()))
            .collect();
        all.sort();
        all
    }

    /// The run `recorded` is now. A linked run that ended is still that run.
    pub fn run(&mut self, recorded: &RunRef, world: &World) -> Found<String> {
        if let Some(now) = self.runs.get(&recorded.id) {
            return Found::Yes(now.clone());
        }
        let wanted = || format!("a running copy of {}", recorded.name());
        let given = self.given.get(&recorded.id).or_else(|| {
            let label = recorded.label.as_ref()?;
            self.given.get(label)
        });
        if let Some(id) = given {
            if !world.run(id).is_some_and(|r| r.running) {
                return Found::Stop(Miss::new(
                    Kind::MissingRun,
                    format!("run {id}, given with --link, to be running"),
                    "no such running run",
                ));
            }
            if self.runs.values().any(|v| v == id) {
                return Found::Stop(Miss::new(
                    Kind::AmbiguousRun,
                    wanted(),
                    format!("run {id}, given with --link, already stands for another copy"),
                ));
            }
            let id = id.clone();
            self.runs.insert(recorded.id.clone(), id.clone());
            return Found::Yes(id);
        }
        // Another running copy is not the one this recording starts.
        if self.launches.contains(&recorded.id) {
            return Found::Stop(Miss::new(
                Kind::MissingRun,
                format!(
                    "the copy of {} that the recording launches",
                    recorded.name()
                ),
                "its launch did not work in this replay",
            ));
        }
        let running: Vec<&RunInfo> = world.runs.iter().filter(|r| r.running).collect();
        let same: Vec<&&RunInfo> = running
            .iter()
            .filter(|r| recorded.same_app(r) && !self.runs.values().any(|v| *v == r.run_id))
            .collect();
        match same[..] {
            [only] => {
                let id = only.run_id.clone();
                self.runs.insert(recorded.id.clone(), id.clone());
                Found::Yes(id)
            }
            [] => Found::Wait(Miss::new(
                Kind::MissingRun,
                wanted(),
                list(running.iter().map(|r| run_text(r)), "no running app"),
            )),
            _ => Found::Stop(Miss::new(
                Kind::AmbiguousRun,
                wanted(),
                format!(
                    "{} of them: {}",
                    same.len(),
                    list(same.iter().map(|r| run_text(r)), "")
                ),
            )),
        }
    }

    /// The window `target` is now. `title` is the title the recorded request
    /// asked for, if any; otherwise the recorded window's counts.
    pub fn window(
        &mut self,
        target: &Target,
        title: Option<&str>,
        world: &World,
    ) -> Found<WindowInfo> {
        let Some(recorded) = &target.window else {
            return Found::Stop(Miss::new(
                Kind::Unlinked,
                "a window",
                "the recording has none for this step",
            ));
        };
        let run = match &target.run {
            Some(r) => match self.run(r, world) {
                Found::Yes(id) => Some(id),
                Found::Wait(m) => return Found::Wait(m),
                Found::Stop(m) => return Found::Stop(m),
            },
            None => None,
        };
        if let Some(id) = &run
            && let Some(m) = trouble(id, world)
        {
            return m;
        }
        let expected = || match (&target.run, title) {
            (Some(r), Some(t)) => format!("a window of {} with {t:?} in its title", r.name()),
            (Some(r), None) => format!("the window {:?} of {}", recorded.title, r.name()),
            (None, Some(t)) => {
                format!("a window of {} with {t:?} in its title", recorded.process)
            }
            (None, None) => format!("the window {:?} of {}", recorded.title, recorded.process),
        };
        let candidates = self.candidates(recorded, run.as_deref(), world);

        // Linked before: the same window, as long as it is there.
        if let Some(&(hwnd, pid)) = self.windows.get(&recorded.hwnd)
            && let Some(w) = world.window(hwnd).filter(|w| w.pid == pid)
        {
            if !is_usable(w) {
                return Found::Wait(Miss::new(Kind::MissingWindow, expected(), "it is hidden"));
            }
            if title.is_some_and(|t| !title_has(&w.title, t)) {
                return Found::Wait(Miss::new(Kind::MissingWindow, expected(), window_text(w)));
            }
            return Found::Yes(w.clone());
        }

        // Without a run, only the process name tells copies apart: it does not.
        if run.is_none() {
            let mut pids: Vec<u32> = candidates.iter().map(|w| w.pid).collect();
            pids.sort_unstable();
            pids.dedup();
            if pids.len() > 1 {
                return Found::Stop(Miss::new(
                    Kind::AmbiguousWindow,
                    expected(),
                    format!(
                        "{} copies of it: {}",
                        pids.len(),
                        list(candidates.iter().map(|w| window_text(w)), "")
                    ),
                ));
            }
        }

        let fits = |test: &dyn Fn(&WindowInfo) -> bool| -> Vec<&WindowInfo> {
            candidates.iter().copied().filter(|w| test(w)).collect()
        };
        let mut best = match title {
            Some(t) => fits(&|w| title_has(&w.title, t)),
            None => {
                let only = [recorded.title.clone()];
                let seen = self.titles.get(&recorded.hwnd);
                let titles = seen.map_or(&only[..], Vec::as_slice);
                let exact = fits(&|w| titles.contains(&w.title));
                if exact.is_empty() {
                    let plain: Vec<String> = titles.iter().map(|t| plain_title(t)).collect();
                    fits(&|w| plain.contains(&plain_title(&w.title)))
                } else {
                    exact
                }
            }
        };
        if best.is_empty() && self.any_title && title.is_none() {
            best = candidates.clone();
        }
        match best[..] {
            [only] => {
                let w = only.clone();
                self.windows.insert(recorded.hwnd, (w.hwnd, w.pid));
                if run.is_none() {
                    self.pids.insert(recorded.pid, w.pid);
                }
                Found::Yes(w)
            }
            [] => Found::Wait(Miss::new(
                Kind::MissingWindow,
                expected(),
                list(
                    candidates.iter().map(|w| window_text(w)),
                    "no window of that app",
                ),
            )),
            _ => Found::Wait(Miss::new(
                Kind::AmbiguousWindow,
                expected(),
                format!(
                    "{} windows that fit: {}",
                    best.len(),
                    list(best.iter().map(|w| window_text(w)), "")
                ),
            )),
        }
    }

    /// The windows `recorded` can be: of its run, or without one of any
    /// process with its name, and not linked to another recorded window.
    fn candidates<'a>(
        &self,
        recorded: &WindowRef,
        run: Option<&str>,
        world: &'a World,
    ) -> Vec<&'a WindowInfo> {
        world
            .windows
            .iter()
            .filter(|w| {
                is_usable(w)
                    && process_name_matches(&w.process_name, &recorded.process)
                    && match (run, self.pids.get(&recorded.pid)) {
                        (Some(id), _) => w.run_id.as_deref() == Some(id),
                        (None, Some(&pid)) => w.pid == pid,
                        (None, None) => !self.pids.values().any(|&p| p == w.pid),
                    }
                    && !self
                        .windows
                        .iter()
                        .any(|(was, now)| *was != recorded.hwnd && now.0 == w.hwnd)
            })
            .collect()
    }

    /// Whether a window that fits `target` is open, for waits until it is
    /// gone. Looks only in the linked run, or in the process that the
    /// recorded window was linked to.
    pub fn still_open(
        &self,
        target: &Target,
        process: Option<&str>,
        title: Option<&str>,
        run: Option<&str>,
        world: &World,
    ) -> bool {
        let linked = target
            .window
            .as_ref()
            .and_then(|w| self.windows.get(&w.hwnd));
        world.windows.iter().any(|w| {
            is_usable(w)
                && match (run, linked) {
                    (Some(id), _) => w.run_id.as_deref() == Some(id),
                    (None, Some(&(_, pid))) => w.pid == pid,
                    (None, None) => true,
                }
                && process.is_none_or(|p| process_name_matches(&w.process_name, p))
                && title.is_none_or(|t| title_has(&w.title, t))
        })
    }
}

/// Why nothing can be done with a linked run right now.
fn trouble<T>(id: &str, world: &World) -> Option<Found<T>> {
    let Some(run) = world.run(id) else {
        return Some(Found::Stop(Miss::new(
            Kind::RunEnded,
            format!("run {id} to be running"),
            "the agent no longer knows it",
        )));
    };
    let expected = || format!("{} to be running", run_text(run));
    if !run.running {
        let found = match (&run.crash, run.exit_code) {
            (Some(c), _) => format!("it crashed: {}", c.summary),
            (None, Some(code)) => format!("it ended with exit code {code}"),
            (None, None) => "it ended".into(),
        };
        return Some(Found::Stop(Miss::new(Kind::RunEnded, expected(), found)));
    }
    if run.hung {
        return Some(Found::Wait(Miss::new(
            Kind::NotResponding,
            format!("{} to respond", run_text(run)),
            "its window is not responding",
        )));
    }
    None
}

/// Whether `w` still has its recorded size, up to `tolerance` pixels a side.
/// Points are relative to the client area or to the whole window.
pub fn size_miss(
    recorded: &WindowRef,
    w: &WindowInfo,
    client_area: bool,
    tolerance: u32,
) -> Option<Miss> {
    let (was, now, what) = if client_area {
        (
            recorded.client,
            [w.client_width, w.client_height],
            "client area",
        )
    } else {
        (recorded.size, [w.width, w.height], "window")
    };
    let off = was[0].abs_diff(now[0]).max(was[1].abs_diff(now[1]));
    (off > tolerance).then(|| {
        Miss::new(
            Kind::OtherSize,
            format!("a {what} of {}x{}", was[0], was[1]),
            format!("{}x{}", now[0], now[1]),
        )
    })
}

/// A point of `w`, on the screen.
pub fn on_screen(w: &WindowInfo, client_area: bool, (x, y): (i32, i32)) -> (i32, i32) {
    if client_area {
        (w.client_left + x, w.client_top + y)
    } else {
        (w.left + x, w.top + y)
    }
}

/// Another app that would get a click meant for `w` at a screen point: one
/// with the same process name, or another run. Other windows (the shell's are
/// often invisible) are not judged.
pub fn covered_by<'a>(
    w: &WindowInfo,
    (x, y): (i32, i32),
    world: &'a World,
) -> Option<&'a WindowInfo> {
    let has_point = |o: &WindowInfo| {
        is_usable(o) && (o.left..o.left + o.width).contains(&x) && {
            (o.top..o.top + o.height).contains(&y)
        }
    };
    world
        .windows
        .iter()
        // Front to back: what is behind the window does not matter.
        .take_while(|o| o.hwnd != w.hwnd || !has_point(o))
        .find(|o| {
            let own = o.pid == w.pid || (w.run_id.is_some() && o.run_id == w.run_id);
            let another_copy =
                o.run_id.is_some() || o.process_name.eq_ignore_ascii_case(&w.process_name);
            !own && another_copy && has_point(o)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::fake::{run, window, world};

    fn recorded(run: Option<(&str, &str)>, hwnd: isize, title: &str) -> Target {
        Target {
            run: run.map(|(id, label)| RunRef {
                id: id.into(),
                label: Some(label.into()),
                instance: None,
                exe: "game.exe".into(),
            }),
            window: Some(WindowRef {
                hwnd,
                pid: 1,
                process: "game.exe".into(),
                title: title.into(),
                size: [816, 639],
                client: [800, 600],
            }),
        }
    }

    fn kind<T: std::fmt::Debug>(f: Found<T>) -> (&'static str, Kind) {
        match f {
            Found::Yes(v) => panic!("linked to {v:?}"),
            Found::Wait(m) => ("wait", m.kind),
            Found::Stop(m) => ("stop", m.kind),
        }
    }

    fn hwnd(f: Found<WindowInfo>) -> isize {
        match f {
            Found::Yes(w) => w.hwnd,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn two_copies_under_one_name_are_never_chosen_between() {
        let w = world(
            vec![run("n1", Some("game"), 11), run("n2", Some("game"), 12)],
            vec![window(101, 11, "Game"), window(102, 12, "Game")],
        );
        let target = recorded(Some(("r1", "game")), 7, "Game");
        let mut links = Links::default();
        assert_eq!(
            kind(links.window(&target, None, &w)),
            ("stop", Kind::AmbiguousRun)
        );
        // The user says which one, by the recorded id or by the label.
        for key in ["r1", "game"] {
            let mut links = Links::new(&[], &[(key.into(), "n2".into())], false);
            assert_eq!(hwnd(links.window(&target, None, &w)), 102);
        }
        let mut links = Links::new(&[], &[("r1".into(), "n9".into())], false);
        assert_eq!(
            kind(links.window(&target, None, &w)),
            ("stop", Kind::MissingRun)
        );
    }

    #[test]
    fn copies_are_told_apart_by_instance_and_by_launch() {
        let w = world(
            vec![
                run("n1", Some("game@b"), 12),
                run("n2", Some("game"), 11),
                run("n3", Some("game"), 13),
            ],
            vec![
                window(102, 12, "Game"),
                window(101, 11, "Game"),
                window(103, 13, "Game"),
            ],
        );
        let mut links = Links::default();
        let b = recorded(Some(("r2", "game@b")), 8, "Game");
        assert_eq!(hwnd(links.window(&b, None, &w)), 102);
        // The replay launched n3 itself, which leaves n2 for the other one.
        let launched = recorded(Some(("r3", "game")), 9, "Game");
        links.launched(launched.run.as_ref().unwrap(), "n3");
        let before = recorded(Some(("r1", "game")), 7, "Game");
        assert_eq!(hwnd(links.window(&before, None, &w)), 101);
        assert_eq!(hwnd(links.window(&launched, None, &w)), 103);
    }

    #[test]
    fn apps_outside_vink_need_to_be_the_only_copy() {
        let target = recorded(None, 7, "Game");
        let mut one = world(vec![], vec![window(101, 11, "Game")]);
        let mut links = Links::default();
        assert_eq!(hwnd(links.window(&target, None, &one)), 101);
        // Once linked, another copy does not matter.
        one.windows.insert(0, window(102, 12, "Game"));
        assert_eq!(hwnd(links.window(&target, None, &one)), 101);
        // A different title does not prove which copy it is.
        one.windows[0].title = "Other".into();
        assert_eq!(
            kind(Links::default().window(&target, None, &one)),
            ("stop", Kind::AmbiguousWindow)
        );
    }

    #[test]
    fn a_window_is_found_by_its_title_within_the_run() {
        let mut w = world(
            vec![run("n1", Some("game"), 11)],
            vec![window(101, 11, "Loading")],
        );
        let target = recorded(Some(("r1", "game")), 7, "Game - 60 FPS");
        let mut links = Links::default();
        // A splash screen is not the window.
        assert_eq!(
            kind(links.window(&target, None, &w)),
            ("wait", Kind::MissingWindow)
        );
        w.windows.push(window(105, 11, "*Game - 144 FPS"));
        w = world(w.runs, w.windows);
        assert_eq!(hwnd(links.window(&target, None, &w)), 105);
        // The link outlives a new title, unless the step asks for one.
        w.windows[1].title = "Results".into();
        assert_eq!(hwnd(links.window(&target, None, &w)), 105);
        assert_eq!(hwnd(links.window(&target, Some("result"), &w)), 105);
        assert_eq!(
            kind(links.window(&target, Some("Game"), &w)),
            ("wait", Kind::MissingWindow)
        );
        // Closed and opened again in the same run.
        w.windows[1] = window(106, 11, "Game - 30 FPS");
        w = world(w.runs, w.windows);
        assert_eq!(hwnd(links.window(&target, None, &w)), 106);
    }

    #[test]
    fn two_windows_with_one_title_do_not_link() {
        let w = world(
            vec![run("n1", Some("game"), 11)],
            vec![window(101, 11, "Game"), window(102, 11, "Game")],
        );
        let target = recorded(Some(("r1", "game")), 7, "Game");
        assert_eq!(
            kind(Links::default().window(&target, None, &w)),
            ("wait", Kind::AmbiguousWindow)
        );
    }

    #[test]
    fn any_title_takes_only_the_single_window() {
        let mut w = world(
            vec![run("n1", Some("game"), 11)],
            vec![window(101, 11, "Today's page")],
        );
        let target = recorded(Some(("r1", "game")), 7, "Yesterday's page");
        assert_eq!(
            hwnd(Links::new(&[], &[], true).window(&target, None, &w)),
            101
        );
        w.windows.push(window(102, 11, "Another"));
        w = world(w.runs, w.windows);
        assert_eq!(
            kind(Links::new(&[], &[], true).window(&target, None, &w)),
            ("wait", Kind::AmbiguousWindow)
        );
    }

    #[test]
    fn an_ended_or_hung_run_is_told_apart_from_a_slow_one() {
        let target = recorded(Some(("r1", "game")), 7, "Game");
        let mut links = Links::default();
        links.launched(target.run.as_ref().unwrap(), "n1");
        let mut w = world(vec![run("n1", Some("game"), 11)], vec![]);
        assert_eq!(
            kind(links.window(&target, None, &w)),
            ("wait", Kind::MissingWindow)
        );
        w.runs[0].hung = true;
        assert_eq!(
            kind(links.window(&target, None, &w)),
            ("wait", Kind::NotResponding)
        );
        w.runs[0].running = false;
        assert_eq!(
            kind(links.window(&target, None, &w)),
            ("stop", Kind::RunEnded)
        );
    }

    #[test]
    fn sizes_are_compared_where_the_points_are() {
        let target = recorded(None, 7, "Game");
        let was = target.window.as_ref().unwrap();
        let mut w = window(101, 11, "Game");
        (w.left, w.top) = (500, 300);
        assert_eq!(size_miss(was, &w, true, 0), None);
        assert_eq!(size_miss(was, &w, false, 0), None);
        w.client_width += 3;
        assert_eq!(size_miss(was, &w, true, 4), None);
        assert_eq!(size_miss(was, &w, false, 0), None);
        let miss = size_miss(was, &w, true, 2).unwrap();
        assert_eq!(miss.kind, Kind::OtherSize);
        assert_eq!(
            (miss.expected.as_str(), miss.found.as_str()),
            ("a client area of 800x600", "803x600")
        );
    }

    #[test]
    fn only_another_copy_in_front_covers_a_point() {
        let mine = window(101, 11, "Game");
        let copy = window(102, 12, "Game");
        let at = (50, 50);
        let mut w = world(vec![], vec![mine.clone(), copy.clone()]);
        assert!(covered_by(&mine, at, &w).is_none());
        w.windows.reverse();
        assert_eq!(covered_by(&mine, at, &w).unwrap().hwnd, 102);
        // Outside the copy, and behind a window of its own app.
        assert!(covered_by(&mine, (5000, 50), &w).is_none());
        w.windows[0].pid = 11;
        assert!(covered_by(&mine, at, &w).is_none());
        // The shell's invisible full-screen windows do not count.
        w.windows[0].pid = 9;
        w.windows[0].process_name = "TextInputHost.exe".into();
        assert!(covered_by(&mine, at, &w).is_none());
        // Another app that vink runs does.
        w.windows[0].run_id = Some("n5".into());
        assert!(covered_by(&mine, at, &w).is_some());
        // A drag that ends outside the window must not end in the copy.
        let mut beside = copy;
        beside.left = 1000;
        let w = world(vec![], vec![mine.clone(), beside]);
        assert!(covered_by(&mine, (1100, 50), &w).is_some());
    }
}
