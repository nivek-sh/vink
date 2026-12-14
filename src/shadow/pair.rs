//! Takes both copies through the recording, a step at a time.

use std::path::Path;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

use super::guard::{Halt, Shared, Side};
use super::look::{Eyes, Found, Frame, Kind, Look};
use super::{Action, Plan, Rules, SIDES};
use crate::imagediff::DiffResult;
use crate::protocol::AgentRequest;
use crate::recorder::{Control, Expect, Recorded};
use crate::replay::{
    Done, ENDING, Kind as MissKind, Miss, POLL, POLL_SCREEN, ReplayOptions, Replayer, Session,
    Step, gap_ms, hint,
};

/// The first difference between the copies.
#[derive(Debug, Clone, Serialize)]
pub struct Difference {
    pub kind: Kind,
    /// The step after which it showed; 0 is before the first one.
    pub step: usize,
    /// The last step after which both were the same.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_equal_step: Option<usize>,
    pub what: String,
    pub a: String,
    pub b: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<DiffResult>,
}

/// Why there is no verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Interrupted,
    /// `--max-ms` passed.
    TimeUp,
    PersonInControl,
    Agent,
    /// An action would not have stayed within its own copy.
    SharedInput,
    /// A picture, a window or a log was missing until the timeout.
    Incomplete,
    /// Neither copy did what the recording has.
    BothDeviate,
    /// Both closed before the recording ended.
    BothClosed,
    BothCrashed,
    /// Every picture was one flat color.
    FlatPictures,
    /// The app read none of the input.
    InputNotRead,
}

#[derive(Debug, Clone)]
pub enum Verdict {
    Equal,
    Different(Box<Difference>),
    NotComparable {
        reason: Reason,
        step: usize,
        message: String,
    },
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct StepReport {
    pub step: usize,
    pub op: String,
    pub sent_to: Vec<&'static str>,
    /// What the comparison after it said, or why there was none.
    pub checkpoint: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed_ratio: Option<f64>,
    /// How long the comparison waited for both.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waited_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

pub struct Trace {
    pub verdict: Verdict,
    pub steps: Vec<StepReport>,
    /// Both closed in the same way after the last step.
    pub closed: bool,
    pub pictures: usize,
    pub flat: usize,
    /// What each copy still held when the comparison ended, and went up.
    pub released: [Vec<String>; 2],
    pub not_released: Vec<String>,
    pub frames: [Option<Frame>; 2],
    /// Why the input of an app may not have reached it.
    pub warnings: Vec<String>,
    pub elapsed: Duration,
}

struct Pair<'p, 'a> {
    shared: &'p Shared<'a>,
    players: [Replayer<'p>; 2],
    eyes: Eyes<'p>,
    steps: Vec<StepReport>,
    last_equal: Option<usize>,
    closed: bool,
    released: [Vec<String>; 2],
    not_released: Vec<String>,
}

fn ms(d: Duration) -> u64 {
    d.as_millis() as u64
}

/// Compares the copies that run as `runs`, with `plan`.
pub fn compare(
    session: &mut dyn Session,
    port: u16,
    runs: [String; 2],
    plan: &Plan,
    folder: &Path,
    rules: &Rules,
    interrupted: &dyn Fn() -> bool,
) -> Trace {
    let shared = Shared::new(session, port, runs, rules.limit, interrupted);
    let started = shared.now();
    let opts = ReplayOptions {
        port: Some(port),
        timeout_ms: rules.timeout_ms,
        // The checkpoints wait until both are the same for a while.
        settle_ms: 0,
        size_tolerance: rules.size_tolerance,
        any_title: rules.any_title,
        ..ReplayOptions::default()
    };
    let mut a = Side {
        shared: &shared,
        side: 0,
    };
    let mut b = Side {
        shared: &shared,
        side: 1,
    };
    let mut pair = Pair {
        shared: &shared,
        players: [
            Replayer::new(&mut a, &plan.recorded, folder, &opts),
            Replayer::new(&mut b, &plan.recorded, folder, &opts),
        ],
        eyes: Eyes::new(rules),
        steps: Vec::new(),
        last_equal: None,
        closed: false,
        released: Default::default(),
        not_released: Vec::new(),
    };
    for (player, now) in pair.players.iter_mut().zip(&shared.runs) {
        player.bind(port, &plan.run, now);
    }
    let mut verdict = pair.run(plan);
    pair.release();
    let warnings = pair.judge_input(&mut verdict, plan);
    if let Verdict::Different(d) = &verdict
        && d.kind != Kind::Image
    {
        pair.take_last_pictures(d.step);
    }
    if matches!(verdict, Verdict::Equal) && pair.eyes.pictures > 0 {
        let last = plan.actions.last().map_or(0, |a| a.step);
        if pair.eyes.flat == pair.eyes.pictures {
            verdict = Verdict::NotComparable {
                reason: Reason::FlatPictures,
                step: last,
                message: "Every picture of both copies was one flat color, which is also what a failed capture looks like".into(),
            };
        }
    }
    Trace {
        verdict,
        steps: pair.steps,
        closed: pair.closed,
        pictures: pair.eyes.pictures,
        flat: pair.eyes.flat,
        released: pair.released,
        not_released: pair.not_released,
        frames: pair.eyes.frames,
        warnings,
        elapsed: shared.now() - started,
    }
}

impl Pair<'_, '_> {
    fn run(&mut self, plan: &Plan) -> Verdict {
        self.steps.push(StepReport {
            op: "start".into(),
            ..StepReport::default()
        });
        if let Some(v) = self.check(0) {
            return self.finish(v, 0, plan);
        }
        let mut previous: Option<&Action> = None;
        for (i, action) in plan.actions.iter().enumerate() {
            let gap = gap_ms(previous.map(|p| &p.rec), &action.rec);
            self.steps.push(StepReport {
                step: action.step,
                op: action.op.clone(),
                ..StepReport::default()
            });
            let done = previous.map_or(0, |p| p.step);
            let stop = self.act(action, gap, done);
            if let Some(report) = self.steps.last_mut() {
                let sent = self.shared.went_out.iter().zip(SIDES);
                report.sent_to = sent.filter(|(s, _)| s.get()).map(|(_, n)| n).collect();
            }
            if let Some(v) = stop {
                return v;
            }
            match plan.actions.get(i + 1) {
                None => self.release(),
                Some(next) => {
                    let held = self.players.iter().any(|p| !p.holds().is_empty());
                    let soon = gap_ms(Some(&action.rec), &next.rec) < self.eyes.rules.burst_ms;
                    if held || soon {
                        self.note(if held {
                            "skipped: input is held"
                        } else {
                            "skipped: the next step follows at once"
                        });
                        previous = Some(action);
                        continue;
                    }
                }
            }
            if let Some(v) = self.check(action.step) {
                return self.finish(v, action.step, plan);
            }
            previous = Some(action);
        }
        Verdict::Equal
    }

    /// Both closed in the same way: that is a verdict only at the end.
    fn finish(&mut self, stop: Stop, step: usize, plan: &Plan) -> Verdict {
        let crashed = match stop {
            Stop::Verdict(v) => return v,
            Stop::Ended { crashed } => crashed,
        };
        self.closed = true;
        let last = plan.actions.last().map_or(0, |a| a.step);
        let (reason, message) = if crashed {
            (Reason::BothCrashed, "Both copies crashed".to_string())
        } else if step < last {
            let left = plan.actions.iter().filter(|a| a.step > step).count();
            (
                Reason::BothClosed,
                format!("Both copies closed with {left} steps left"),
            )
        } else {
            return Verdict::Equal;
        };
        Verdict::NotComparable {
            reason,
            step,
            message,
        }
    }

    fn note(&mut self, checkpoint: &'static str) {
        if let Some(report) = self.steps.last_mut() {
            report.checkpoint = checkpoint;
        }
    }

    /// Does one step in both copies. `done` is the step before it.
    fn act(&mut self, action: &Action, gap: u64, done: usize) -> Option<Verdict> {
        self.shared.went_out.iter().for_each(|s| s.set(false));
        let (step, rec) = (action.step, &action.rec);
        // Neither gets the step until both can do it.
        let wait = self.players.iter().map(|p| p.longest_wait(rec)).max();
        let end = self.shared.now() + wait.unwrap_or_default();
        let every = if rec
            .wait
            .iter()
            .any(|c| matches!(c.on, Expect::Text { .. } | Expect::Image { .. }))
        {
            POLL_SCREEN
        } else {
            POLL
        };
        loop {
            let ready = [self.players[0].ready(rec), self.players[1].ready(rec)];
            if self.shared.halted() {
                return Some(self.halted(done));
            }
            if ready.iter().all(Result::is_ok) {
                break;
            }
            let left = end.saturating_sub(self.shared.now());
            if left.is_zero() {
                return self.unlike(step, &ready);
            }
            self.shared.sleep(every.min(left));
        }

        let a = self.players[0].step(rec, gap);
        let sent = self.shared.went_out[0].get();
        if self.shared.halted() {
            let closed = matches!(*self.shared.halt.borrow(), Some(Halt::Closed(_)));
            if !(closed && sent) {
                return Some(self.halted(done));
            }
            // The step may have closed it, and may close the other as well.
            self.shared.halt.replace(None);
        }
        if a.is_err() && !sent {
            let b = self.players[1].ready(rec);
            if self.shared.halted() {
                return Some(self.halted(done));
            }
            return self.unlike(step, &[a.map(drop), b]);
        }
        // UI Automation clicks with the session's mouse when the control has
        // no action of its own, and these apps do not see that mouse.
        if let Ok(done) = &a
            && matches!(rec.req, AgentRequest::UiAct { .. })
            && done.result["action"] == "click"
        {
            return Some(Verdict::NotComparable {
                reason: Reason::SharedInput,
                step,
                message: "The control has no action of its own, so UI Automation clicked it with the mouse that all apps share. Record the step with `vink click` instead".into(),
            });
        }

        self.shared.catching_up.set(true);
        let b = self.players[1].step(rec, gap);
        self.shared.catching_up.set(false);
        if self.shared.halted() {
            let closed = matches!(*self.shared.halt.borrow(), Some(Halt::Closed(_)));
            if !closed {
                return Some(self.halted(step));
            }
            // What happened to each is for the checkpoint to say.
            self.shared.halt.replace(None);
            return None;
        }
        self.answers(step, rec, a, b)
    }

    /// Compares what each copy answered to a step.
    fn answers(
        &mut self,
        step: usize,
        rec: &Recorded,
        a: Step<Done>,
        b: Step<Done>,
    ) -> Option<Verdict> {
        match (&a, &b) {
            (Ok(a), Ok(b)) => {
                if a.hwnd.is_some() && b.hwnd.is_some() {
                    self.eyes.windows = [a.hwnd, b.hwnd];
                }
                let used = |v: &Value| {
                    let c: Option<Control> = serde_json::from_value(v["control"].clone()).ok();
                    c.map(|c| {
                        let action = v["action"].as_str().unwrap_or_default();
                        format!(
                            "{action} on the {} {:?} {}",
                            c.control_type, c.name, c.automation_id
                        )
                    })
                };
                let sides = [used(&a.result), used(&b.result)];
                if sides[0] == sides[1] {
                    return None;
                }
                let sides = sides.map(|s| s.unwrap_or_else(|| "no control".into()));
                let found = Found::new(Kind::Response, "the control the action used", sides);
                Some(self.different(step, found))
            }
            // Both waited in vain for the same thing, and it changed nothing.
            (Err(x), Err(y))
                if x.kind == y.kind && matches!(rec.req, AgentRequest::WaitVisual { .. }) =>
            {
                if let Some(report) = self.steps.last_mut() {
                    report.note = Some(format!(
                        "In both: expected {}, found {}",
                        x.expected, x.found
                    ));
                }
                None
            }
            _ => self.unlike(step, &[a.map(drop), b.map(drop)]),
        }
    }

    /// What it means that one or both did not do a step as recorded.
    fn unlike(&mut self, step: usize, outcomes: &[Step<()>; 2]) -> Option<Verdict> {
        let text = |r: &Step<()>| match r {
            Ok(()) => "as recorded".to_string(),
            Err(m) => m.found.clone(),
        };
        let sides = [text(&outcomes[0]), text(&outcomes[1])];
        let first: &Miss = outcomes.iter().find_map(|o| o.as_ref().err())?;
        if let [Err(a), Err(b)] = outcomes
            && a.kind == b.kind
        {
            let mut message = format!(
                "Neither copy did step {step} as recorded: expected {}, found {} in a and {} in b",
                a.expected, a.found, b.found
            );
            if let Some(hint) = hint(a.kind) {
                message.push_str(&format!(". {hint}"));
            }
            return Some(Verdict::NotComparable {
                reason: Reason::BothDeviate,
                step,
                message,
            });
        }
        let kind = match first.kind {
            MissKind::MissingWindow
            | MissKind::AmbiguousWindow
            | MissKind::OtherSize
            | MissKind::Covered => Kind::Window,
            MissKind::RunEnded | MissKind::NotResponding => Kind::Error,
            _ => Kind::Response,
        };
        Some(self.different(step, Found::new(kind, first.expected.clone(), sides)))
    }

    fn different(&mut self, step: usize, found: Found) -> Verdict {
        self.note("different");
        let [a, b] = found.sides;
        Verdict::Different(Box::new(Difference {
            kind: found.kind,
            step,
            last_equal_step: self.last_equal,
            what: found.what,
            a,
            b,
            image: found.image,
        }))
    }

    /// The verdict when nothing more may be sent. `done` is the last step
    /// that both copies did.
    fn halted(&mut self, done: usize) -> Verdict {
        let halt = self.shared.halt.borrow().clone();
        self.note("not reached");
        let (reason, message) = match halt {
            Some(Halt::Closed(i)) => {
                self.shared.halt.replace(None);
                // Both did the same so far, so it is a difference by itself,
                // unless the other one closes too.
                let end = self.check(done);
                // The check was for the step before this one.
                self.note("not reached");
                return match end {
                    Some(Stop::Verdict(v)) => v,
                    ended => {
                        self.closed = true;
                        let crashed = matches!(ended, Some(Stop::Ended { crashed: true }));
                        let (reason, how) = if crashed {
                            (Reason::BothCrashed, "crashed")
                        } else {
                            (Reason::BothClosed, "closed")
                        };
                        Verdict::NotComparable {
                            reason,
                            step: done,
                            message: format!("{} {how}, and then the other copy", SIDES[i]),
                        }
                    }
                };
            }
            Some(Halt::Person(i)) => (
                Reason::PersonInControl,
                format!("A person took control of {}", SIDES[i]),
            ),
            Some(Halt::TimeUp) => (
                Reason::TimeUp,
                "The time for the whole comparison is over; see --max-ms (max_ms)".into(),
            ),
            Some(Halt::Agent(why)) => (Reason::Agent, why),
            Some(Halt::Reach(why)) => (Reason::SharedInput, why),
            Some(Halt::Interrupted) | None => (Reason::Interrupted, "It was interrupted".into()),
        };
        Verdict::NotComparable {
            reason,
            step: done,
            message,
        }
    }

    /// Waits until both copies have been the same for a while. `None` when
    /// they were, and the comparison goes on.
    fn check(&mut self, step: usize) -> Option<Stop> {
        let began = self.shared.now();
        let mut end = began + self.eyes.rules.timeout();
        let mut same_since: Option<Duration> = None;
        loop {
            let look = self.eyes.look(self.shared, step);
            if self.shared.halted() {
                return Some(Stop::Verdict(self.halted(step)));
            }
            let now = self.shared.now();
            let waited = Some(ms(now - began));
            let mut pause = POLL_SCREEN;
            match look {
                Look::Same(ratio) => {
                    let quiet = now - *same_since.get_or_insert(now);
                    let left = self.eyes.rules.settle.saturating_sub(quiet);
                    if left.is_zero() {
                        self.last_equal = Some(step);
                        self.note("equal");
                        if let Some(report) = self.steps.last_mut() {
                            report.changed_ratio = ratio;
                            report.waited_ms = waited;
                        }
                        return None;
                    }
                    pause = pause.min(left);
                }
                Look::Ended { crashed } => {
                    self.note("both closed");
                    return Some(Stop::Ended { crashed });
                }
                Look::Differs(found) => {
                    same_since = None;
                    if found.closed {
                        // Nothing more is sent. The other may be closing too.
                        self.release();
                        end = end.min(now + ENDING);
                    }
                    if now >= end {
                        let v = self.different(step, found);
                        return Some(Stop::Verdict(v));
                    }
                    pause = pause.min(end - now);
                }
                Look::Blocked(why) => {
                    same_since = None;
                    if now >= end {
                        self.note("not comparable");
                        return Some(Stop::Verdict(Verdict::NotComparable {
                            reason: Reason::Incomplete,
                            step,
                            message: why,
                        }));
                    }
                    pause = pause.min(end - now);
                }
            }
            self.shared.sleep(pause);
        }
    }

    /// Lets go of everything both copies hold.
    fn release(&mut self) {
        for (i, player) in self.players.iter_mut().enumerate() {
            if player.holds().is_empty() {
                continue;
            }
            let (released, failed) = (&mut self.released[i], &mut self.not_released);
            let open = self.shared.release(i, || {
                let (up, not) = player.let_go();
                released.extend(up);
                failed.extend(not.into_iter().map(|f| format!("{}: {f}", SIDES[i])));
            });
            if !open {
                // It went with the app.
                player.forget_held();
            }
        }
    }

    /// Two apps that ignore the input also stay the same. Says so, and
    /// returns what else the shim noticed.
    fn judge_input(&self, verdict: &mut Verdict, plan: &Plan) -> Vec<String> {
        let mut warnings = Vec::new();
        if self.closed || !matches!(verdict, Verdict::Equal) {
            return warnings;
        }
        let Ok(world) = self.shared.look() else {
            return warnings;
        };
        for (id, name) in self.shared.runs.iter().zip(SIDES) {
            let inputs = world.run(id).map(|r| r.own_input.as_slice());
            for input in inputs.unwrap_or_default() {
                let Some(warning) = &input.warning else {
                    continue;
                };
                let message = format!("{name} (pid {}): {warning}", input.pid);
                if input.read_through.is_empty() {
                    *verdict = Verdict::NotComparable {
                        reason: Reason::InputNotRead,
                        step: plan.actions.last().map_or(0, |a| a.step),
                        message: message.clone(),
                    };
                }
                warnings.push(message);
            }
        }
        warnings
    }

    /// Pictures of both as they are now, for a difference that was not in
    /// them. A copy that closed keeps its last one.
    fn take_last_pictures(&mut self, step: usize) {
        let rules = self.eyes.rules;
        if !rules.image {
            return;
        }
        let Ok(world) = self.shared.look() else {
            return;
        };
        for (i, id) in self.shared.runs.iter().enumerate() {
            let acted = self.eyes.windows[i].and_then(|h| world.window(h).cloned());
            let w = acted.or_else(|| world.select(None, None, None, Some(id)));
            if let Some(w) = w
                && let Ok(image) = self.shared.image(w.hwnd, rules.client_area)
            {
                self.eyes.frames[i] = Some(Frame { image, step });
            }
        }
    }
}

enum Stop {
    Verdict(Verdict),
    Ended { crashed: bool },
}
