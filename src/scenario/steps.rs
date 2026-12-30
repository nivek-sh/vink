//! Does the steps of a scenario. Waiting for a window, finding what a step is
//! about in it and sending the input are those of `vink replay`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use serde_json::Value;

use super::learn::shows;
use super::report::{StepReport, TestOptions};
use super::run::shot;
use super::{Place, Scenario, ScenarioOptions, Step, StepDef};
use crate::bench::{self, PATIENCE_MS, Started};
use crate::frames::capture;
use crate::imagediff::{self, DiffOptions, Image, Rect};
use crate::limits::Limits;
use crate::ops::{ResolvedTarget, RunOptions, WindowTarget};
use crate::protocol::{AgentRequest, AgentResponse, WindowInfo, default_grace_ms};
use crate::recorder::{Expect, WindowRef, World};
use crate::replay::spot::{find, look_for};
use crate::replay::{
    DEFAULT_SIZE_TOLERANCE, Found, Kind, Miss, POLL, POLL_SCREEN, ReplayOptions, Replayer, Session,
    check_health, is_usable, size_miss,
};

/// How long input waits for its window when the step has no timeout.
const WINDOW_MS: u64 = 10_000;

/// The target of a step: the scenario's, with what the step says instead.
fn merged(base: &WindowTarget, over: Option<&WindowTarget>) -> WindowTarget {
    let Some(over) = over else {
        return base.clone();
    };
    let another_app = over.profile.is_some()
        || over.process.is_some()
        || over.run_id.is_some()
        || over.hwnd.is_some();
    let mut t = if another_app || over.instance.is_some() {
        over.clone()
    } else {
        WindowTarget {
            title: over.title.clone().or_else(|| base.title.clone()),
            ..base.clone()
        }
    };
    if over.instance.is_some() && !another_app {
        // Another copy of the same app.
        t.profile.clone_from(&base.profile);
    }
    t.client_area = over.client_area.or(base.client_area);
    t
}

/// Whether a target says which app it is, rather than the whole screen.
fn names_an_app(t: &ResolvedTarget) -> bool {
    t.process.is_some() || t.title.is_some() || t.run_id.is_some() || t.hwnd.is_some()
}

/// The window the agent picks for a target. One with exactly the title asked
/// for goes before one that only contains it.
fn pick(world: &World, t: &ResolvedTarget) -> Option<WindowInfo> {
    let (process, run) = (t.process.as_deref(), t.run_id.as_deref());
    let title = t.title.as_deref();
    let exact = title.and_then(|title| {
        let mut same = world.clone();
        same.windows
            .retain(|w| is_usable(w) && w.title.to_lowercase() == title.to_lowercase());
        same.select(t.hwnd, process, None, run)
    });
    exact
        .or_else(|| world.select(t.hwnd, process, title, run))
        .filter(is_usable)
}

fn said(miss: Miss) -> anyhow::Error {
    anyhow!("Expected {}, found {}", miss.expected, miss.found)
}

fn not_yet<T>(expected: &str, found: impl Into<String>) -> Found<T> {
    Found::Wait(Miss::new(Kind::Condition, expected, found))
}

/// Where a step uses the mouse.
struct Spot {
    point: (i32, i32),
    client_area: bool,
    window: WindowInfo,
    world: World,
}

/// What the steps of a scenario need besides the session.
pub struct Context<'a> {
    pub opts: &'a TestOptions,
    /// The agent instance of the scenario's target.
    pub port: u16,
    /// Where the scenario is.
    pub folder: PathBuf,
    pub artifacts: PathBuf,
    pub env: &'a dyn Fn(&str) -> Option<String>,
}

struct Runner<'a> {
    cx: &'a Context<'a>,
    target: &'a WindowTarget,
    options: &'a ScenarioOptions,
    r: Replayer<'a>,
    /// The run of the last window that a step was for. Its health can still
    /// be asked when it has no window any more.
    run: Option<String>,
    /// The last app that a step started, when it has limits to keep.
    started: Option<Started>,
    limits: Option<&'a Limits>,
    /// What came from environment variables, to keep it out of the report.
    secrets: Vec<String>,
}

impl Runner<'_> {
    fn path(&self, p: &Path) -> PathBuf {
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.cx.folder.join(p)
        }
    }

    /// Notes down the app of a `run` or `launch` step and, if its start has a
    /// limit, waits until it shows something.
    fn note_start(&mut self, run_id: Option<&str>, process: Option<String>) -> Result<()> {
        self.run = run_id.map(str::to_string);
        let (Some(limits), Some(run_id)) = (self.limits, self.run.clone()) else {
            return Ok(());
        };
        self.started = Some(match limits.max_start_ms {
            Some(_) => {
                let (s, port) = (self.r.session(), self.cx.port);
                bench::started(s, port, run_id, process, PATIENCE_MS, limits.max_start_ms)?
            }
            None => Started {
                run_id,
                start: Default::default(),
            },
        });
        Ok(())
    }

    fn send(&mut self, req: AgentRequest) -> Result<Value> {
        match self.r.session().send(self.cx.port, &req)? {
            AgentResponse::Ok { data } => Ok(data),
            AgentResponse::Error { message, .. } => bail!("{message}"),
        }
    }

    /// Asks `probe` about the target's window until it says yes.
    fn until<T>(
        &mut self,
        t: &ResolvedTarget,
        timeout_ms: u64,
        every: Duration,
        probe: &mut dyn FnMut(&mut dyn Session, &WindowInfo, World) -> Found<T>,
    ) -> Result<T> {
        let port = self.cx.port;
        let named = [&t.process, &t.title, &t.run_id].into_iter().flatten();
        let app = named.cloned().collect::<Vec<_>>().join(" / ");
        let run = &mut self.run;
        let timeout = Duration::from_millis(timeout_ms);
        let found = self.r.until(timeout, every, &mut |r| {
            let world = match r.world(port) {
                Ok(w) => w,
                Err(m) => return Found::Stop(m),
            };
            let Some(w) = pick(&world, t) else {
                let ended = run.as_deref().and_then(|id| world.run(id));
                let found = match ended.filter(|r| !r.running).map(|r| &r.crash) {
                    Some(Some(c)) => format!("none, because it crashed: {}", c.summary),
                    Some(None) => "none, because it ended".into(),
                    None => "none".into(),
                };
                let expected = format!("a window of {app}");
                return Found::Wait(Miss::new(Kind::MissingWindow, expected, found));
            };
            if w.run_id.is_some() {
                run.clone_from(&w.run_id);
            }
            probe(r.session(), &w, world)
        });
        found.map_err(said)
    }

    fn window(&mut self, t: &ResolvedTarget, timeout_ms: u64) -> Result<(WindowInfo, World)> {
        self.until(t, timeout_ms, POLL, &mut |_, w, world| {
            Found::Yes((w.clone(), world))
        })
    }

    /// The target's window, once it has stopped changing.
    fn settled(&mut self, t: &ResolvedTarget, timeout_ms: u64) -> Result<(WindowInfo, World)> {
        let (w, world) = self.window(t, timeout_ms)?;
        // While something is held, how long it is held is part of the input.
        if self.options.settle_ms > 0 && self.r.holds().is_empty() {
            let longest = self.options.settle_timeout_ms;
            self.r.settle(self.cx.port, &w, longest);
        }
        Ok((w, world))
    }

    /// Sends `req` to the window of `t`, or as it is when that is the screen.
    fn act(&mut self, t: &ResolvedTarget, req: AgentRequest) -> Result<Value> {
        if !names_an_app(t) {
            return self.send(req);
        }
        let (w, world) = self.settled(t, WINDOW_MS)?;
        self.act_in(req, &w, &world)
    }

    fn act_in(&mut self, req: AgentRequest, w: &WindowInfo, world: &World) -> Result<Value> {
        let done = self.r.act_in(self.cx.port, req, w, world);
        done.map(|d| d.result).map_err(|m| match m.kind {
            // The agent says what went wrong.
            Kind::Failed | Kind::OtherControl => anyhow!("{}", m.found),
            _ => said(m),
        })
    }

    /// Waits for what `on` names, and says where it is now.
    fn spot(&mut self, t: &ResolvedTarget, on: &Place, timeout_ms: u64) -> Result<Spot> {
        let (window, world) = self.settled(t, timeout_ms)?;
        let Some(look) = on.look() else {
            let client_area = on.client_area.unwrap_or(t.client_area);
            if let Some(size) = on.window {
                let mut was = WindowRef::of(&window);
                (was.size, was.client) = (size, size);
                let miss = size_miss(&was, &window, client_area, DEFAULT_SIZE_TOLERANCE);
                if let Some(m) = miss {
                    return Err(said(m));
                }
            }
            return Ok(Spot {
                point: on.point().unwrap_or_default(),
                client_area,
                window,
                world,
            });
        };
        let every = match look {
            Expect::Ui { .. } => POLL,
            _ => POLL_SCREEN,
        };
        let (port, folder) = (self.cx.port, self.cx.folder.clone());
        let expected = on.describe();
        let (b, window, world) =
            self.until(t, timeout_ms, every, &mut |s, w, world| match find(
                s, port, w.hwnd, &look, &folder,
            ) {
                Ok(b) => Found::Yes((b, w.clone(), world)),
                Err(found) => not_yet(&expected, found),
            })?;
        let [x, y] = on.at.unwrap_or([b.width / 2, b.height / 2]);
        if !(0..b.width).contains(&x) || !(0..b.height).contains(&y) {
            let size = format!("a size of {}x{}", b.width, b.height);
            bail!("Expected {expected} to have the point {x}, {y}, found {size}");
        }
        Ok(Spot {
            point: (b.x + x, b.y + y),
            client_area: true,
            window,
            world,
        })
    }

    /// Waits until a check holds for the target's window.
    fn expect(&mut self, t: &ResolvedTarget, on: &Expect, timeout_ms: u64) -> Result<()> {
        let (port, folder) = (self.cx.port, self.cx.folder.clone());
        let every = match on {
            Expect::Ui { .. } => POLL,
            _ => POLL_SCREEN,
        };
        let expected = on.describe();
        self.until(
            t,
            timeout_ms,
            every,
            &mut |s, w, _| match look_for(s, port, w.hwnd, on, &folder) {
                Ok(()) => Found::Yes(()),
                Err(found) => not_yet(&expected, found),
            },
        )
    }

    fn expect_text(
        &mut self,
        t: &ResolvedTarget,
        text: &str,
        lang: Option<&str>,
        timeout_ms: u64,
    ) -> Result<()> {
        let on = Expect::Text {
            text: text.into(),
            lang: lang.map(str::to_string),
        };
        if names_an_app(t) && t.client_area {
            return self.expect(t, &on, timeout_ms);
        }
        // The screen, or a window with its title bar.
        let shot = shot(t, None);
        let expected = on.describe();
        let timeout = Duration::from_millis(timeout_ms);
        let found = self.r.until(timeout, POLL_SCREEN, &mut |_| {
            let out = match crate::ocr::read(&shot, lang) {
                Ok(out) => out,
                Err(e) => return not_yet(&expected, format!("{e:#}")),
            };
            match crate::ocr::missing(&out, text) {
                None => Found::Yes(()),
                Some(seen) => not_yet(&expected, format!("the text {seen:?}")),
            }
        });
        found.map_err(said)
    }

    /// What the target shows.
    fn image(&mut self, t: &ResolvedTarget, max_width: Option<u32>) -> Result<Image> {
        if names_an_app(t) && max_width.is_none() {
            let (w, _) = self.window(t, 0)?;
            let s = self.r.session();
            return s.image(self.cx.port, w.hwnd, t.client_area);
        }
        let frame = capture(&shot(t, max_width), None)?;
        let _ = fs::remove_file(&frame.path);
        Ok(frame.image)
    }

    fn expect_screenshot(
        &mut self,
        t: &ResolvedTarget,
        baseline: &Path,
        max_width: Option<u32>,
        (opts, max_ratio): (&DiffOptions, f64),
        timeout_ms: u64,
    ) -> Result<String> {
        if self.cx.opts.update_baselines || !baseline.exists() {
            if names_an_app(t) {
                self.settled(t, timeout_ms)?;
            }
            imagediff::write_png(baseline, &self.image(t, max_width)?)?;
            return Ok(format!("baseline written to {}", baseline.display()));
        }
        let expected = imagediff::load_png(baseline)?;
        let end = self.r.session().now() + Duration::from_millis(timeout_ms);
        let (now, changed) = loop {
            let looked = self.image(t, max_width).and_then(|now| {
                let d = imagediff::diff(&expected, &now, opts)?;
                Ok((now, d.changed_ratio))
            });
            let over = self.r.session().now() >= end;
            match looked {
                Ok((_, ratio)) if ratio <= max_ratio => {
                    return Ok(format!("{:.4}% changed", ratio * 100.0));
                }
                Ok(last) if over => break last,
                Err(e) if over => return Err(e),
                _ => self.r.session().sleep(POLL_SCREEN),
            }
        };
        let dir = self.cx.artifacts.join("diff");
        let highlight = dir.join("highlight.png");
        imagediff::write_png(&dir.join("actual.png"), &now)?;
        imagediff::write_png(&highlight, &imagediff::highlight(&expected, &now, opts))?;
        bail!(
            "{:.3}% of the pixels differ from {} (allowed {:.3}%); see {}",
            changed * 100.0,
            baseline.display(),
            max_ratio * 100.0,
            highlight.display()
        );
    }

    /// Waits for a state of the run, which may have no window any more: then
    /// `t` is an error when it is for one copy of the app.
    fn expect_health(
        &mut self,
        t: Result<ResolvedTarget>,
        on: &Expect,
        timeout_ms: u64,
    ) -> Result<()> {
        let port = self.cx.port;
        let running = t.as_ref().ok().and_then(|t| t.run_id.clone());
        let known = running.or_else(|| self.run.clone());
        let t = match (t, &known) {
            (Err(_), Some(_)) => None,
            (t, _) => Some(t?),
        };
        let timeout = Duration::from_millis(timeout_ms);
        let found = self.r.until(timeout, POLL, &mut |r| {
            let world = match r.world(port) {
                Ok(w) => w,
                Err(m) => return Found::Stop(m),
            };
            let open = || pick(&world, t.as_ref()?)?.run_id;
            let id = known.clone().or_else(open);
            match check_health(on, id.as_deref(), &world) {
                Ok(()) => Found::Yes(()),
                Err(found) => not_yet(&on.describe(), found),
            }
        });
        found.map_err(said)
    }

    /// The text of a `type` step.
    fn text(&mut self, text: Option<&String>, env: Option<&String>) -> Result<String> {
        let Some(name) = env else {
            return Ok(text.cloned().unwrap_or_default());
        };
        let value = (self.cx.env)(name).filter(|v| !v.is_empty());
        let value = value.with_context(|| {
            format!("Set the environment variable {name} to the text to type here")
        })?;
        self.secrets.push(value.clone());
        Ok(value)
    }

    /// Runs one step. Returns a note for the report on success.
    fn step(&mut self, def: &StepDef) -> Result<Option<String>> {
        use AgentRequest as R;
        let (port, default_port) = (self.cx.port, self.cx.opts.port);
        let target = merged(self.target, def.target.as_ref());
        // Only when a step needs it: what `run` starts is not there before.
        let started = self.run.clone();
        let resolve = || {
            let mut t = target.clone().resolve(default_port)?;
            // Once it ended, nothing else says which app a profile is.
            if target.profile.is_some() && !names_an_app(&t) {
                t.run_id = started.clone();
            }
            Ok(t)
        };
        match &def.step {
            Step::Run {
                profile,
                restart,
                deploy,
            } => {
                let spec = profile.clone().or(target.profile);
                let spec = spec.context("run needs a profile (in the step or [target])")?;
                let opts = RunOptions {
                    up: true,
                    deploy: *deploy,
                    restart: *restart,
                    instance: target.instance.filter(|_| profile.is_none()),
                    ..Default::default()
                };
                let out = crate::ops::run_profile(default_port, &spec, &opts)?;
                let process = match self.limits {
                    Some(_) => crate::profile::load_profile(&spec)?.1.app.target_process,
                    None => None,
                };
                self.note_start(out["launch"]["run_id"].as_str(), process)?;
            }
            Step::Launch {
                exe,
                args,
                wait_process,
                timeout_ms,
            } => {
                let out = self.send(R::Launch {
                    exe: exe.clone(),
                    args: args.clone(),
                    env: Default::default(),
                    working_dir: None,
                    wait_process: wait_process.clone(),
                    timeout_ms: *timeout_ms,
                    run_as_invoker: false,
                    elevated: false,
                    hide_rdp: false,
                    gamepad: false,
                    input: Default::default(),
                    steam: false,
                    instance: None,
                    capture_output: false,
                    label: None,
                    log_files: Vec::new(),
                    crash_monitor: false,
                    handover_ms: None,
                    linger_ms: None,
                    context: None,
                })?;
                self.note_start(out["run_id"].as_str(), wait_process.clone())?;
            }
            Step::WaitWindow { gone, timeout_ms } => {
                let found = resolve();
                if *gone && target.instance.is_some() && self.run.is_some() && found.is_err() {
                    // That copy of the app is not running any more.
                    self.r.world(port).map_err(said)?;
                    return Ok(None);
                }
                let t = found?;
                if !names_an_app(&t) {
                    bail!("wait_window needs a target: a profile, a process or a title");
                }
                if !gone {
                    self.window(&t, *timeout_ms)?;
                    return Ok(None);
                }
                let timeout = Duration::from_millis(*timeout_ms);
                let found = self.r.until(timeout, POLL, &mut |r| match r.world(port) {
                    Ok(world) if pick(&world, &t).is_none() => Found::Yes(()),
                    Ok(_) => not_yet("the window to be gone", "it is still open"),
                    Err(m) => Found::Stop(m),
                });
                found.map_err(said)?;
            }
            Step::Key { keys, hold_ms } => {
                let t = resolve()?;
                let req = R::Key {
                    keys: keys.clone(),
                    hold_ms: hold_ms.unwrap_or(80),
                    delay_ms: 80,
                    focus_process: t.process.clone(),
                    run_id: t.run_id.clone(),
                    frame_id: None,
                };
                self.act(&t, req)?;
            }
            Step::KeyDown { keys } => {
                let t = resolve()?;
                let req = R::KeyDown {
                    keys: keys.clone(),
                    // The scenario lets go of them itself.
                    lease_ms: crate::keys::MAX_LEASE_MS,
                    focus_process: t.process.clone(),
                    run_id: t.run_id.clone(),
                    frame_id: None,
                    release_on_disconnect: true,
                };
                self.act(&t, req)?;
            }
            Step::KeyUp { keys } => {
                let t = resolve()?;
                let req = R::KeyUp {
                    keys: keys.clone(),
                    focus_process: t.process.clone(),
                    run_id: t.run_id.clone(),
                };
                self.act(&t, req)?;
            }
            Step::Type { text, text_env } => {
                let text = self.text(text.as_ref(), text_env.as_ref())?;
                let t = resolve()?;
                let req = R::TypeText {
                    text,
                    hold_ms: 20,
                    delay_ms: 25,
                    focus_process: t.process.clone(),
                    run_id: t.run_id.clone(),
                    frame_id: None,
                };
                self.act(&t, req)?;
            }
            Step::Click {
                x,
                y,
                on,
                button,
                double,
                hold_ms,
                timeout_ms,
            } => {
                let t = resolve()?;
                let click = |(x, y): (i32, i32), client_area| R::Click {
                    x,
                    y,
                    button: *button,
                    double: *double,
                    relative_to_process: t.process.clone(),
                    relative_to_hwnd: t.hwnd,
                    run_id: t.run_id.clone(),
                    client_area,
                    hold_ms: hold_ms.unwrap_or(60),
                    frame_id: None,
                };
                if let Some(on) = on {
                    let at = self.spot(&t, on, *timeout_ms)?;
                    self.act_in(click(at.point, at.client_area), &at.window, &at.world)?;
                } else {
                    let at = x.zip(*y).unwrap_or_default();
                    self.act(&t, click(at, t.client_area))?;
                }
            }
            Step::Drag {
                on,
                by,
                button,
                duration_ms,
                timeout_ms,
            } => {
                let at = self.spot(&resolve()?, on, *timeout_ms)?;
                let duration_ms = duration_ms.unwrap_or(250);
                let req = R::Drag {
                    x1: at.point.0,
                    y1: at.point.1,
                    x2: at.point.0 + by[0],
                    y2: at.point.1 + by[1],
                    button: *button,
                    steps: (duration_ms / 16).clamp(2, 100) as u32,
                    duration_ms,
                    relative_to_process: None,
                    relative_to_hwnd: None,
                    run_id: None,
                    client_area: at.client_area,
                    frame_id: None,
                };
                self.act_in(req, &at.window, &at.world)?;
            }
            Step::Scroll {
                delta,
                horizontal,
                on,
                timeout_ms,
            } => {
                let t = resolve()?;
                let scroll = |at: Option<(i32, i32)>, client_area| R::Scroll {
                    delta: *delta,
                    horizontal: *horizontal,
                    x: at.map(|p| p.0),
                    y: at.map(|p| p.1),
                    relative_to_process: None,
                    relative_to_hwnd: None,
                    run_id: None,
                    client_area,
                    frame_id: None,
                };
                if let Some(on) = on {
                    let at = self.spot(&t, on, *timeout_ms)?;
                    let req = scroll(Some(at.point), at.client_area);
                    self.act_in(req, &at.window, &at.world)?;
                } else {
                    self.act(&t, scroll(None, true))?;
                }
            }
            Step::Move { on, timeout_ms } => {
                let at = self.spot(&resolve()?, on, *timeout_ms)?;
                let req = R::MouseMove {
                    x: at.point.0,
                    y: at.point.1,
                    relative_to_process: None,
                    relative_to_hwnd: None,
                    run_id: None,
                    client_area: at.client_area,
                    frame_id: None,
                };
                self.act_in(req, &at.window, &at.world)?;
            }
            Step::MouseMoveRelative {
                dx,
                dy,
                duration_ms,
            } => {
                let t = resolve()?;
                let req = R::MouseMoveRelative {
                    dx: *dx,
                    dy: *dy,
                    steps: (duration_ms / 16).clamp(1, 100) as u32,
                    duration_ms: *duration_ms,
                    focus_process: t.process.clone(),
                    run_id: t.run_id.clone(),
                    frame_id: None,
                };
                self.act(&t, req)?;
            }
            Step::Gamepad {
                slot,
                steps,
                hold,
                reset,
                disconnect,
            } => {
                let t = resolve()?;
                let req = R::Gamepad {
                    pid: None,
                    process_name: t.process.clone(),
                    title_contains: t.title.clone(),
                    hwnd: t.hwnd,
                    run_id: t.run_id.clone(),
                    slot: *slot,
                    steps: steps.clone(),
                    hold: *hold,
                    lease_ms: crate::keys::MAX_LEASE_MS,
                    reset: *reset,
                    disconnect: *disconnect,
                    release_on_disconnect: true,
                };
                self.act(&t, req)?;
            }
            Step::Clipboard { text } => {
                self.send(R::ClipboardSet {
                    text: Some(text.clone()),
                    image: false,
                })?;
            }
            Step::Ui {
                name,
                control_type,
                exact,
                action,
                value,
                timeout_ms,
            } => {
                let t = resolve()?;
                if names_an_app(&t) {
                    let on = Expect::Ui {
                        name: name.clone(),
                        control_type: control_type.clone(),
                        exact: *exact,
                    };
                    self.expect(&t, &on, *timeout_ms)?;
                }
                let req = R::UiAct {
                    hwnd: t.hwnd,
                    process_name: t.process.clone(),
                    title_contains: t.title.clone(),
                    run_id: t.run_id.clone(),
                    name: name.clone(),
                    control_type: control_type.clone(),
                    exact: *exact,
                    action: *action,
                    value: value.clone(),
                };
                let out = self.act(&t, req)?;
                return Ok(out["action"].as_str().map(|a| format!("ui: {a}")));
            }
            Step::Wait {
                until,
                quiet_ms,
                threshold,
                timeout_ms,
            } => {
                let t = resolve()?;
                let req = R::WaitVisual {
                    hwnd: t.hwnd,
                    process_name: t.process.clone(),
                    title_contains: t.title.clone(),
                    run_id: t.run_id.clone(),
                    condition: *until,
                    quiet_ms: *quiet_ms,
                    threshold: *threshold,
                    timeout_ms: *timeout_ms,
                };
                let out = if names_an_app(&t) {
                    let (w, world) = self.window(&t, *timeout_ms)?;
                    self.act_in(req, &w, &world)?
                } else {
                    self.send(req)?
                };
                if out["met"].as_bool() == Some(false) {
                    bail!("It was not so within {timeout_ms} ms");
                }
            }
            Step::ExpectText {
                text,
                timeout_ms,
                lang,
            } => self.expect_text(&resolve()?, text, lang.as_deref(), *timeout_ms)?,
            Step::ExpectUi {
                name,
                control_type,
                exact,
                timeout_ms,
            } => {
                let on = Expect::Ui {
                    name: name.clone(),
                    control_type: control_type.clone(),
                    exact: *exact,
                };
                self.expect(&resolve()?, &on, *timeout_ms)?;
            }
            Step::ExpectScreenshot {
                baseline,
                max_ratio,
                threshold,
                masks,
                max_width,
                timeout_ms,
            } => {
                let opts = DiffOptions {
                    threshold: *threshold,
                    masks: masks
                        .iter()
                        .map(|m| m.parse::<Rect>().map_err(anyhow::Error::msg))
                        .collect::<Result<_>>()?,
                };
                let (t, file) = (resolve()?, self.path(baseline));
                let allowed = (&opts, *max_ratio);
                let note = self.expect_screenshot(&t, &file, *max_width, allowed, *timeout_ms)?;
                return Ok(Some(note));
            }
            Step::ExpectHealth { state, timeout_ms } => {
                let on = Expect::Health { state: *state };
                self.expect_health(resolve(), &on, *timeout_ms)?;
            }
            Step::Exec {
                command,
                shell,
                expect_exit,
                expect_stdout,
                timeout_ms,
            } => {
                let out = self.send(R::Exec {
                    command: command.clone(),
                    shell: *shell,
                    working_dir: None,
                    timeout_ms: *timeout_ms,
                })?;
                let code = out["exit_code"].as_i64();
                if code != Some(*expect_exit as i64) {
                    let got = match code {
                        Some(c) => c.to_string(),
                        None => "none (timed out)".into(),
                    };
                    let stderr = out["stderr"].as_str().unwrap_or_default().trim();
                    bail!("Exit code {got}, expected {expect_exit}. stderr: {stderr:?}");
                }
                if let Some(want) = expect_stdout {
                    let stdout = out["stdout"].as_str().unwrap_or_default();
                    if !stdout.contains(want.as_str()) {
                        bail!("stdout does not contain {want:?}: {stdout:?}");
                    }
                }
            }
            Step::Sleep { ms } => self.r.session().sleep(Duration::from_millis(*ms)),
            Step::Kill { process } => {
                self.send(R::Kill {
                    pid: None,
                    process_name: Some(process.clone()),
                    run_id: None,
                })?;
            }
            Step::Stop {} => {
                let t = resolve()?;
                let world = self.r.world(port).map_err(said)?;
                let open = pick(&world, &t).and_then(|w| w.run_id);
                let run_id = t.run_id.or(open).or_else(|| self.run.clone());
                let run_id = run_id
                    .context("stop is for an app that vink started; end another one with `kill`")?;
                self.send(R::Stop {
                    run_id: Some(run_id),
                    label: None,
                    grace_ms: default_grace_ms(),
                })?;
            }
            Step::Replay {
                file,
                speed,
                timeout_ms,
            } => {
                let opts = ReplayOptions {
                    speed: *speed,
                    port: Some(port),
                    timeout_ms: *timeout_ms,
                    ..Default::default()
                };
                let out = crate::replay::replay(&self.path(file), &opts)?;
                if let Some(deviation) = crate::replay::deviation_text(&out) {
                    bail!("Replay stopped. {deviation}");
                }
            }
            Step::ExpectProcess { running } => {
                let t = resolve()?;
                let out = self.send(R::ProcessStatus {
                    pid: None,
                    process_name: t.process.clone(),
                })?;
                if out["running"].as_bool() != Some(*running) {
                    bail!(
                        "{} is {}running",
                        t.process.as_deref().unwrap_or("the target"),
                        if *running { "not " } else { "" }
                    );
                }
            }
            Step::Todo { what } => bail!("This step is still to be written: {what}"),
        }
        Ok(None)
    }

    /// `text` without the words that came from a variable: OCR puts what the
    /// app shows in the messages.
    fn without_secrets(&self, text: String) -> String {
        if !shows(&text, &self.secrets) {
            return text;
        }
        let hide = |word| match shows(word, &self.secrets) {
            true => "***",
            false => word,
        };
        text.split(' ').map(hide).collect::<Vec<_>>().join(" ")
    }
}

/// Does the steps with `s` until one fails. Returns the steps done, the one
/// that failed included, whether all passed, and the app to measure if the
/// scenario has limits.
pub fn run_steps(
    s: &mut dyn Session,
    scenario: &Scenario,
    cx: &Context,
) -> (Vec<StepReport>, bool, Option<Started>) {
    let replay = ReplayOptions {
        settle_ms: scenario.options.settle_ms,
        ..Default::default()
    };
    let mut runner = Runner {
        cx,
        target: &scenario.target,
        options: &scenario.options,
        r: Replayer::new(s, &[], &cx.folder, &replay),
        run: None,
        started: None,
        limits: scenario.limits.as_ref(),
        secrets: Vec::new(),
    };
    let mut steps = Vec::new();
    let mut passed = true;
    for (i, def) in scenario.steps.iter().enumerate() {
        let began = runner.r.session().now();
        let outcome = runner.step(def);
        let took = runner.r.session().now() - began;
        passed = outcome.is_ok();
        let message = outcome.unwrap_or_else(|e| Some(format!("{e:#}")));
        let kind = def.step.kind();
        steps.push(StepReport {
            index: i + 1,
            name: def.label.clone().unwrap_or_else(|| kind.to_string()),
            ok: passed,
            duration_ms: took.as_millis() as u64,
            message: message.map(|m| runner.without_secrets(m)),
            artifacts: Vec::new(),
        });
        if !passed {
            break;
        }
    }
    let _ = runner.r.let_go();
    (steps, passed, runner.started)
}
