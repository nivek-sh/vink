//! What each copy of a `vink shadow` can reach: its own app, and nothing once
//! the comparison has to stop.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use anyhow::{Result, bail};

use super::SIDES;
use crate::imagediff::Image;
use crate::ocr::OcrOutput;
use crate::process::process_name_matches;
use crate::protocol::{AgentRequest, AgentResponse, WindowInfo};
use crate::recorder::{World, selector};
use crate::replay::{Session, is_usable};
use crate::runs::RunInfo;
use crate::turns::Controller;

/// How long a pause may go on after Ctrl+C.
const NAP: Duration = Duration::from_millis(100);

/// Why nothing more may be sent to either copy.
#[derive(Debug, Clone, PartialEq)]
pub enum Halt {
    Interrupted,
    TimeUp,
    /// A person took control of this copy.
    Person(usize),
    /// This copy closed or crashed.
    Closed(usize),
    /// The agent did not answer, or no longer knows a run.
    Agent(String),
    /// An action would have reached something else than its own copy.
    Reach(String),
}

/// The session that both copies share.
pub struct Shared<'a> {
    session: RefCell<&'a mut dyn Session>,
    pub port: u16,
    pub runs: [String; 2],
    interrupted: &'a dyn Fn() -> bool,
    /// When the whole comparison has to be over.
    end: Option<Duration>,
    pub halt: RefCell<Option<Halt>>,
    /// The last look at the session.
    world: RefCell<World>,
    /// The other copy already did the step that this one is on: it goes ahead
    /// even if that closed the other.
    pub catching_up: Cell<bool>,
    releasing: Cell<bool>,
    /// Whether an input request of the current step went out, by copy.
    pub went_out: [Cell<bool>; 2],
}

/// Why a run is no longer usable.
pub fn has_ended(run: &RunInfo) -> bool {
    !run.running || run.crash.is_some()
}

impl<'a> Shared<'a> {
    pub fn new(
        session: &'a mut dyn Session,
        port: u16,
        runs: [String; 2],
        limit: Option<Duration>,
        interrupted: &'a dyn Fn() -> bool,
    ) -> Self {
        let end = limit.map(|l| session.now() + l);
        Self {
            session: RefCell::new(session),
            port,
            runs,
            interrupted,
            end,
            halt: RefCell::default(),
            world: RefCell::default(),
            catching_up: Cell::new(false),
            releasing: Cell::new(false),
            went_out: Default::default(),
        }
    }

    pub fn halted(&self) -> bool {
        if self.halt.borrow().is_none() {
            if (self.interrupted)() {
                self.stop(Halt::Interrupted);
            } else if self.end.is_some_and(|end| self.now() >= end) {
                self.stop(Halt::TimeUp);
            }
        }
        self.halt.borrow().is_some()
    }

    /// The first reason counts.
    pub fn stop(&self, why: Halt) {
        self.halt.borrow_mut().get_or_insert(why);
    }

    pub fn now(&self) -> Duration {
        self.session.borrow().now()
    }

    pub fn sleep(&self, time: Duration) {
        let end = self.now() + time;
        while !self.halted() {
            let left = end.saturating_sub(self.now());
            if left.is_zero() {
                break;
            }
            self.session.borrow_mut().sleep(left.min(NAP));
        }
    }

    /// The session now. A copy that ended is for the caller to judge.
    pub fn look(&self) -> Result<World> {
        if self.halted() {
            bail!("vink shadow is stopping");
        }
        let looked = self.session.borrow_mut().world(self.port);
        let world = match looked {
            Ok(w) => w,
            Err(e) => {
                self.stop(Halt::Agent(format!("{e:#}")));
                return Err(e);
            }
        };
        for (i, id) in self.runs.iter().enumerate() {
            let Some(run) = world.run(id) else {
                let why = format!("The agent no longer knows run {id}");
                self.stop(Halt::Agent(why.clone()));
                bail!(why);
            };
            let windows = world.windows.iter();
            let mut own = windows.filter(|w| w.run_id.as_ref() == Some(id));
            if run.controller == Some(Controller::Person)
                || own.any(|w| w.controller == Some(Controller::Person))
            {
                self.stop(Halt::Person(i));
                bail!("A person has control of {id}");
            }
        }
        *self.world.borrow_mut() = world.clone();
        Ok(world)
    }

    pub fn image(&self, hwnd: isize, client_area: bool) -> Result<Image> {
        if self.halted() {
            bail!("vink shadow is stopping");
        }
        let mut s = self.session.borrow_mut();
        s.image(self.port, hwnd, client_area)
    }

    /// Sends a request that only reads.
    pub fn read(&self, req: &AgentRequest) -> Result<AgentResponse> {
        self.session.borrow_mut().send(self.port, req)
    }

    /// Runs `f`, in which each copy may only let go of what it holds. `false`
    /// for a copy whose app is gone: it holds nothing, and without a window to
    /// name, the agent would let go of that key in every app.
    pub fn release(&self, side: usize, f: impl FnOnce()) -> bool {
        let world = self.session.borrow_mut().world(self.port);
        // Without an answer the last look has to do; the request fails too.
        if let Ok(world) = world {
            *self.world.borrow_mut() = world;
        }
        let world = self.world.borrow().clone();
        let id = &self.runs[side];
        let open = world.run(id).is_some_and(|r| r.running)
            && world
                .windows
                .iter()
                .any(|w| w.run_id.as_ref() == Some(id) && is_usable(w));
        if open {
            self.releasing.set(true);
            f();
            self.releasing.set(false);
        }
        open
    }
}

fn lets_go(req: &AgentRequest) -> bool {
    matches!(
        req,
        AgentRequest::KeyUp { .. } | AgentRequest::Gamepad { reset: true, .. }
    )
}

/// The session as one copy's replay sees it.
pub struct Side<'s, 'a> {
    pub shared: &'s Shared<'a>,
    pub side: usize,
}

impl Side<'_, '_> {
    /// Why `req` could reach something else than this copy, or go through
    /// the keyboard and mouse that all apps share.
    fn reach(&self, req: &AgentRequest) -> Option<String> {
        use AgentRequest as R;
        let name = SIDES[self.side];
        let id = &self.shared.runs[self.side];
        let world = self.shared.world.borrow();
        let elsewhere = || Some(format!("An action for {name} did not name its run, {id}"));
        let own = |w: &&WindowInfo| w.run_id.as_ref() == Some(id);
        let (hwnd, process) = match req {
            R::UiTree { hwnd, .. } | R::Screenshot { hwnd, .. } => (*hwnd, None),
            _ => {
                let mut req = req.clone();
                let Some(sel) = selector(&mut req) else {
                    return Some(format!(
                        "{} is not for one copy only",
                        crate::dispatch::op_name(&req)
                    ));
                };
                if sel.run_id.as_ref() != Some(id) {
                    return elsewhere();
                }
                (sel.hwnd.and_then(|h| *h), sel.process.clone())
            }
        };
        if let Some(hwnd) = hwnd
            && !world.windows.iter().filter(own).any(|w| w.hwnd == hwnd)
        {
            return elsewhere();
        }
        let own_keyboard = matches!(
            req,
            R::Key { .. }
                | R::TypeText { .. }
                | R::KeyDown { .. }
                | R::KeyUp { .. }
                | R::MouseMove { .. }
                | R::MouseMoveRelative { .. }
                | R::Click { .. }
                | R::Drag { .. }
                | R::Scroll { .. }
        );
        // What is held goes up wherever it is.
        if !own_keyboard || self.shared.releasing.get() {
            return None;
        }
        let run = world.run(id)?;
        let shared = world
            .windows
            .iter()
            .filter(own)
            .filter(|w| is_usable(w) && hwnd.is_none_or(|h| w.hwnd == h))
            .filter(|w| {
                let p = process.as_deref();
                p.is_none_or(|p| process_name_matches(&w.process_name, p))
            })
            .find(|w| !run.own_input.iter().any(|o| o.pid == w.pid))?;
        Some(format!(
            "'{}' ({}, pid {}) of {name} has no keyboard and mouse of its own",
            shared.title, shared.process_name, shared.pid
        ))
    }
}

impl Session for Side<'_, '_> {
    fn send(&mut self, port: u16, req: &AgentRequest) -> Result<AgentResponse> {
        let s = self.shared;
        let releasing = s.releasing.get() && lets_go(req);
        if !releasing && s.halted() {
            bail!("vink shadow is stopping");
        }
        if let Some(why) = self.reach(req) {
            if !releasing {
                s.stop(Halt::Reach(why.clone()));
            }
            bail!(why);
        }
        let mut req = req.clone();
        // If vink is killed, the agent lets go at once instead of waiting for
        // the lease to end.
        if let AgentRequest::KeyDown {
            release_on_disconnect,
            ..
        }
        | AgentRequest::Gamepad {
            release_on_disconnect,
            ..
        } = &mut req
        {
            *release_on_disconnect = true;
        }
        if crate::dispatch::lane_of(&req) == crate::dispatch::Lane::Input
            && !matches!(req, AgentRequest::Focus { .. })
        {
            s.went_out[self.side].set(true);
        }
        let answer = s.session.borrow_mut().send(port, &req);
        let resp = match answer {
            Ok(resp) => resp,
            Err(e) => {
                s.stop(Halt::Agent(format!("{e:#}")));
                return Err(e);
            }
        };
        match resp.code() {
            Some("person_in_control" | "control_changed") => {
                s.stop(Halt::Person(self.side));
                // The agent let go of it when the person took control.
                if releasing {
                    return Ok(AgentResponse::Ok {
                        data: serde_json::Value::Null,
                    });
                }
            }
            // It was not done, or nobody knows: the copies cannot be compared.
            Some("busy" | "expired" | "indeterminate" | "id_reused")
                if let AgentResponse::Error { message, .. } = &resp =>
            {
                s.stop(Halt::Agent(message.clone()));
            }
            _ => {}
        }
        Ok(resp)
    }

    fn world(&mut self, _port: u16) -> Result<World> {
        let world = self.shared.look()?;
        // Nothing starts in one copy after the other has closed.
        for (i, id) in self.shared.runs.iter().enumerate() {
            let ended = world.run(id).is_some_and(has_ended);
            if ended && !(self.shared.catching_up.get() && i != self.side) {
                self.shared.stop(Halt::Closed(i));
                bail!("{} closed", SIDES[i]);
            }
        }
        Ok(world)
    }

    fn image(&mut self, _port: u16, hwnd: isize, client_area: bool) -> Result<Image> {
        self.shared.image(hwnd, client_area)
    }

    fn text(&mut self, port: u16, hwnd: isize, lang: Option<&str>) -> Result<OcrOutput> {
        if self.shared.halted() {
            bail!("vink shadow is stopping");
        }
        let mut s = self.shared.session.borrow_mut();
        s.text(port, hwnd, lang)
    }

    fn now(&self) -> Duration {
        self.shared.now()
    }

    fn sleep(&mut self, time: Duration) {
        self.shared.sleep(time);
    }
}
