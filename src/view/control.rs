//! Mouse and keyboard of the person at a `vink view` window, for the app it
//! shows.
//!
//! The window turns what it receives into [`LiveEvent`]s and puts them in the
//! [`Lane`] of one target. A thread per target sends them to the agent in
//! order. While it waits for an answer the next events add up, so a fast mouse
//! or a slow app never builds up a delay.

use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MAPVK_VK_TO_VSC_EX, MapVirtualKeyW, VK_BROWSER_BACK, VK_F4, VK_LAUNCH_APP2, VK_LWIN,
    VK_NUMLOCK, VK_PAUSE, VK_RWIN,
};

use super::layout::Rect;
use super::record::steps::Mark;
use crate::input::{PAUSE, ScancodeKey, parse_key_combo};
use crate::live_input::LiveInputReply;
use crate::protocol::{LiveEvent, MouseButton};
use crate::turns::Controller;

/// Default combination that gives the mouse back, or captures it.
pub const DEFAULT_RELEASE_KEY: &str = "Ctrl+Alt+Shift+M";
/// Shows and hides the details panel, with the view's keys.
pub const DEFAULT_DETAILS_KEY: &str = "Ctrl+Alt+Shift+D";

/// How often an idle lane asks what the app does with the cursor, and renews
/// what is held down.
const POLL: Duration = Duration::from_millis(250);

/// When the view keeps the mouse and sends its movement instead of its
/// position, as games with a camera need.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum PointerMode {
    /// While the app hides the cursor and keeps it in place
    #[default]
    Auto,
    /// From a click on the app until the release key
    Capture,
    /// Only with the release key
    Free,
}

/// Options of `vink view` about input.
#[derive(Debug, Clone)]
pub struct ControlOptions {
    /// Start with the mouse and keyboard going to the app. The window's menu
    /// turns it on and off.
    pub on: bool,
    pub pointer: PointerMode,
    pub release_key: Shortcut,
    /// How long the agent waits for a view that hangs before it takes control
    /// back (see `turns.rs`). With 0 the view never takes control.
    pub lease_ms: u64,
}

impl Default for ControlOptions {
    fn default() -> Self {
        Self {
            on: false,
            pointer: PointerMode::Auto,
            release_key: DEFAULT_RELEASE_KEY.parse().expect("a valid default"),
            lease_ms: crate::turns::DEFAULT_LEASE_MS,
        }
    }
}

/// Which modifier keys are down.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

/// A key with Ctrl, Alt or Shift that the view keeps for itself, such as the
/// one that gives the mouse back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shortcut {
    modifiers: Modifiers,
    key: ScancodeKey,
    text: String,
}

impl std::str::FromStr for Shortcut {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        let mut modifiers = Modifiers::default();
        let mut keys = Vec::new();
        for key in parse_key_combo(text)? {
            match (key.code, key.extended) {
                (0x1D, _) => modifiers.ctrl = true,
                (0x38, _) => modifiers.alt = true,
                (0x2A | 0x36, false) => modifiers.shift = true,
                (0x5B | 0x5C, true) => bail!("Windows keeps combinations with the Windows key"),
                _ => keys.push(key),
            }
        }
        let [key] = keys[..] else {
            bail!("It needs exactly one key besides Ctrl, Alt and Shift, such as Ctrl+Alt+M");
        };
        Ok(Self {
            modifiers,
            key,
            text: text.trim().to_string(),
        })
    }
}

impl std::fmt::Display for Shortcut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl Shortcut {
    pub fn is(&self, key: ScancodeKey, modifiers: Modifiers) -> bool {
        self.key == key && self.modifiers == modifiers
    }

    /// Whether both are pressed the same way, whatever their spelling.
    pub fn clashes(&self, other: &Self) -> bool {
        other.is(self.key, self.modifiers)
    }
}

/// What a window message says about a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyPress {
    /// A key for the app.
    App(ScancodeKey),
    /// A character without a key; `WM_CHAR` brings it.
    Character,
    /// Windows or the view itself uses it.
    Ours,
}

/// The key of a `WM_KEYDOWN` and the like.
pub fn key_of(vk: u16, lparam: isize, alt: bool) -> KeyPress {
    /// `VK_PACKET`: text from an emoji panel or another program.
    const PACKET: u16 = 0xE7;
    let plain = |code| {
        KeyPress::App(ScancodeKey {
            code,
            extended: false,
        })
    };
    let media = VK_BROWSER_BACK.0..=VK_LAUNCH_APP2.0;
    match vk {
        PACKET => KeyPress::Character,
        v if v == VK_LWIN.0 || v == VK_RWIN.0 || media.contains(&v) => KeyPress::Ours,
        // Closes the view.
        v if v == VK_F4.0 && alt => KeyPress::Ours,
        // Their messages carry other scancodes than the ones Windows takes.
        v if v == VK_NUMLOCK.0 => plain(0x45),
        v if v == VK_PAUSE.0 => plain(PAUSE),
        _ => {
            let bits = lparam as u32;
            let code = (bits >> 16 & 0xFF) as u16;
            if code != 0 {
                return KeyPress::App(ScancodeKey {
                    code,
                    extended: bits >> 24 & 1 != 0,
                });
            }
            // Programs that press keys may leave the scancode out.
            let scan = unsafe { MapVirtualKeyW(vk.into(), MAPVK_VK_TO_VSC_EX) };
            if scan == 0 {
                return KeyPress::Ours;
            }
            KeyPress::App(ScancodeKey {
                code: (scan & 0xFF) as u16,
                extended: scan & 0xFF00 == 0xE000,
            })
        }
    }
}

/// The pixel of the app under a point of the view. `image` is where the view
/// draws the app and `app` the size of what it draws. Points outside give
/// pixels outside: a drag may leave the window.
pub fn to_app(image: Rect, app: (u32, u32), (x, y): (i32, i32)) -> (i32, i32) {
    let scale = |v: i32, start: i32, length: i32, size: u32| {
        let at = (f64::from(v - start) + 0.5) / f64::from(length.max(1));
        (at * f64::from(size)).floor() as i32
    };
    (
        scale(x, image.x, image.width, app.0),
        scale(y, image.y, image.height, app.1),
    )
}

/// The movement between two positions of a mouse that only reports where it
/// is, as one seen through Remote Desktop. `screen` is what 0..=65535 spans.
pub fn absolute_delta(from: (i32, i32), to: (i32, i32), screen: (i32, i32)) -> (i32, i32) {
    let pixels = |v: i32, size: i32| i64::from(v) * i64::from(size) / 65_535;
    (
        (pixels(to.0, screen.0) - pixels(from.0, screen.0)) as i32,
        (pixels(to.1, screen.1) - pixels(from.1, screen.1)) as i32,
    )
}

/// An event on its way to the app.
#[derive(Debug, Clone, PartialEq)]
pub struct Queued {
    pub event: LiveEvent,
    /// The person was recording this app when it happened.
    pub mark: Option<Mark>,
}

/// Events that wait to be sent.
#[derive(Debug, Default)]
struct Queue {
    events: Vec<Queued>,
    /// Some of the events being sent now belong to a recording.
    sending_marked: bool,
    /// The view is in front and this target has its mouse and keyboard.
    active: bool,
    /// The view controls this target, so it says now and then that it is there.
    in_control: bool,
    give_back: bool,
    stopped: bool,
}

impl Queue {
    /// Adds an event, or joins it to the last one when nothing is lost.
    fn push(&mut self, event: LiveEvent, mark: Option<Mark>) {
        use LiveEvent as E;
        // What is recorded never joins what is not.
        let last = self.events.last_mut();
        let last = last.filter(|q| q.mark.is_some() == mark.is_some());
        match (last.map(|q| &mut q.event), &event) {
            (Some(E::Move { x, y }), E::Move { x: nx, y: ny }) => (*x, *y) = (*nx, *ny),
            (Some(E::MoveBy { dx, dy }), E::MoveBy { dx: mx, dy: my }) => {
                *dx = dx.saturating_add(*mx);
                *dy = dy.saturating_add(*my);
            }
            (
                Some(E::Wheel { units, horizontal }),
                E::Wheel {
                    units: more,
                    horizontal: h,
                },
            ) if horizontal == h => *units = units.saturating_add(*more),
            // A key that repeats faster than the app takes it.
            (Some(last @ E::Key { down: true, .. }), E::Key { down: true, .. })
                if *last == event => {}
            _ => self.events.push(Queued { event, mark }),
        }
    }
}

fn is_side_button(event: &LiveEvent) -> bool {
    matches!(event, LiveEvent::Button { button, .. } if button.is_x())
}

/// Whether the events need an agent that knows `mouse_x_buttons`.
pub fn has_side_buttons(events: &[Queued]) -> bool {
    events.iter().any(|q| is_side_button(&q.event))
}

/// Leaves what an agent without `mouse_x_buttons` takes.
pub fn drop_side_buttons(events: &mut Vec<Queued>) {
    events.retain(|q| !is_side_button(&q.event));
}

/// What the last answers for a target said.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answer {
    pub cursor_hidden: bool,
    pub cursor_confined: bool,
    /// The person at this view controls the app.
    pub has_control: bool,
    pub error: Option<String>,
}

/// What a lane does next.
enum Next {
    /// No events when it is only time to ask again.
    Send(Vec<Queued>),
    GiveBack,
}

/// The input of one target on its way to the agent.
#[derive(Default)]
pub struct Lane {
    queue: Mutex<Queue>,
    wake: Condvar,
    answer: Mutex<Answer>,
    sent: Mutex<u64>,
}

impl Lane {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(test)]
    pub fn push(&self, event: LiveEvent) {
        self.push_marked(event, None);
    }

    /// With a `mark`, the event also goes to the recording once the app got it.
    pub fn push_marked(&self, event: LiveEvent, mark: Option<Mark>) {
        self.lock().push(event, mark);
        self.wake.notify_one();
    }

    /// Nothing for the recording is on its way.
    pub fn is_quiet(&self) -> bool {
        let queue = self.lock();
        !queue.sending_marked && queue.events.iter().all(|q| q.mark.is_none())
    }

    /// Whether to keep asking about the cursor.
    pub fn set_active(&self, active: bool) {
        let mut queue = self.lock();
        if queue.active != active {
            queue.active = active;
            self.wake.notify_one();
        }
    }

    /// Gives control back to the agent, after the events that wait.
    pub fn give_back(&self) {
        self.lock().give_back = true;
        self.wake.notify_one();
    }

    pub fn stop(&self) {
        self.lock().stopped = true;
        self.wake.notify_one();
    }

    pub fn answer(&self) -> Answer {
        self.answer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Says what the agent answered, without an agent.
    #[cfg(test)]
    pub fn set_answer(&self, answer: Answer) {
        *self.answer.lock().unwrap_or_else(|e| e.into_inner()) = answer;
    }

    /// The app hides its cursor and keeps it in one place, as games do while
    /// the mouse turns the camera: it reads the mouse as movement.
    pub fn wants_movement(&self) -> bool {
        let answer = self.answer();
        answer.cursor_hidden && answer.cursor_confined
    }

    /// What waits to be sent, for tests without an agent.
    #[cfg(test)]
    pub fn take(&self) -> Vec<LiveEvent> {
        self.take_marked().into_iter().map(|q| q.event).collect()
    }

    #[cfg(test)]
    pub fn take_marked(&self) -> Vec<Queued> {
        std::mem::take(&mut self.lock().events)
    }

    pub fn sent(&self) -> u64 {
        *self.sent.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `None` at the end.
    fn next(&self) -> Option<Next> {
        let due = Instant::now() + POLL;
        let mut queue = self.lock();
        loop {
            if !queue.events.is_empty() {
                let events = std::mem::take(&mut queue.events);
                queue.sending_marked = events.iter().any(|q| q.mark.is_some());
                return Some(Next::Send(events));
            }
            if queue.stopped {
                return None;
            }
            if std::mem::take(&mut queue.give_back) {
                return Some(Next::GiveBack);
            }
            if !queue.active && !queue.in_control {
                queue = self.wake.wait(queue).unwrap_or_else(|e| e.into_inner());
                continue;
            }
            let left = due.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Some(Next::Send(Vec::new()));
            }
            (queue, _) = self
                .wake
                .wait_timeout(queue, left)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Sends the events until [`Lane::stop`]. `give_back` returns control to
    /// the agent, and `changed` hears when an answer says something new.
    pub fn run(
        &self,
        mut send: impl FnMut(Vec<Queued>) -> Result<LiveInputReply>,
        give_back: impl Fn() -> Result<()>,
        changed: impl Fn(),
    ) {
        while let Some(next) = self.next() {
            let answer = match next {
                Next::Send(events) => {
                    let count = events.len() as u64;
                    send(events).map(|reply| {
                        *self.sent.lock().unwrap_or_else(|e| e.into_inner()) += count;
                        Answer {
                            cursor_hidden: reply.cursor_hidden,
                            cursor_confined: reply.cursor_confined,
                            has_control: reply.has_control,
                            error: None,
                        }
                    })
                }
                Next::GiveBack => give_back().map(|()| Answer::default()),
            };
            let answer = answer.unwrap_or_else(|e| Answer {
                // Still so, until the agent says otherwise.
                has_control: self.answer().has_control,
                error: Some(format!("{e:#}")),
                ..Answer::default()
            });
            {
                let mut queue = self.lock();
                queue.in_control = answer.has_control;
                queue.sending_marked = false;
            }
            let mut last = self.answer.lock().unwrap_or_else(|e| e.into_inner());
            if *last != answer {
                *last = answer;
                drop(last);
                changed();
            }
        }
    }
}

/// A key or button that the view pressed in an app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pressed {
    Key(ScancodeKey),
    Button(MouseButton),
}

impl Pressed {
    fn event(self, down: bool, double: bool) -> LiveEvent {
        match self {
            Self::Key(key) => LiveEvent::Key {
                scancode: key.code,
                extended: key.extended,
                down,
            },
            Self::Button(button) => LiveEvent::Button {
                button,
                down,
                double,
            },
        }
    }
}

/// Which target has the mouse and keyboard, and what it holds down.
#[derive(Debug, Default)]
pub struct Hands {
    target: Option<usize>,
    pressed: Vec<Pressed>,
}

impl Hands {
    pub fn target(&self) -> Option<usize> {
        self.target
    }

    /// Gives them to another target. Returns what goes up in the old one.
    pub fn give_to(&mut self, target: Option<usize>) -> Option<(usize, Vec<LiveEvent>)> {
        if self.target == target {
            return None;
        }
        let old = self.target;
        let up = self.let_go();
        self.target = target;
        old.map(|old| (old, up))
    }

    /// Everything that is down goes up.
    pub fn let_go(&mut self) -> Vec<LiveEvent> {
        let pressed = std::mem::take(&mut self.pressed);
        pressed
            .into_iter()
            .rev()
            .map(|p| p.event(false, false))
            .collect()
    }

    /// `repeat` is a key that was down already.
    pub fn press(&mut self, what: Pressed, repeat: bool, double: bool) -> Option<LiveEvent> {
        self.target?;
        let held = self.pressed.contains(&what);
        // Pressed before the target had the keyboard, so not meant for it.
        if repeat && !held {
            return None;
        }
        if !held {
            self.pressed.push(what);
        }
        Some(what.event(true, double))
    }

    pub fn release(&mut self, what: Pressed) -> Option<LiveEvent> {
        let at = self.pressed.iter().position(|p| *p == what)?;
        self.pressed.remove(at);
        Some(what.event(false, false))
    }

    pub fn holds_button(&self) -> bool {
        self.pressed.iter().any(|p| matches!(p, Pressed::Button(_)))
    }
}

/// Who controls an app, seen from one view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// The agent is older than `control_turns`: whoever sends input.
    Unknown,
    Agent,
    You,
    /// Someone at another view.
    Other,
}

impl Turn {
    pub fn of(controller: Option<Controller>, has_control: bool) -> Self {
        match controller {
            _ if has_control => Self::You,
            None => Self::Unknown,
            Some(Controller::Agent) => Self::Agent,
            Some(Controller::Person) => Self::Other,
        }
    }

    pub(crate) fn text(self) -> Option<&'static str> {
        match self {
            Self::Unknown => None,
            Self::Agent => Some("the agent has control"),
            Self::You => Some("you have control"),
            Self::Other => Some("another person has control"),
        }
    }
}

/// What the header of a cell says.
pub fn cell_label(label: &str, turn: Turn) -> String {
    match turn.text() {
        Some(text) => format!("{label} - {text}"),
        None => label.into(),
    }
}

/// What the window title says about input to the app that gets it, or to the
/// only one. `takes` is whether a click there takes control.
pub fn title_note(
    on: bool,
    captured: bool,
    takes: bool,
    turn: Turn,
    error: Option<&str>,
    release: &Shortcut,
) -> String {
    let who = turn.text();
    let note = match error {
        _ if !on => who.map(String::from),
        Some(error) => Some(format!("input failed: {error}")),
        None if captured => {
            let who = who.map(|w| format!("{w}; ")).unwrap_or_default();
            Some(format!("{who}{release} releases the mouse"))
        }
        None => Some(match (turn, who) {
            (Turn::You, Some(who)) => who.into(),
            (_, Some(who)) if takes => format!("{who} until you click or type"),
            (Turn::Other, Some(who)) => who.into(),
            _ => "controlling".into(),
        }),
    };
    note.map(|n| format!(" ({n})")).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn key(code: u16) -> ScancodeKey {
        ScancodeKey {
            code,
            extended: false,
        }
    }

    #[test]
    fn events_that_wait_join_without_losing_any() {
        let mut queue = Queue::default();
        let button = |down| Pressed::Button(MouseButton::Left).event(down, false);
        let w = |down| Pressed::Key(key(0x11)).event(down, false);
        for event in [
            LiveEvent::Move { x: 1, y: 1 },
            LiveEvent::Move { x: 5, y: 6 },
            button(true),
            LiveEvent::Move { x: 7, y: 8 },
            button(false),
            LiveEvent::MoveBy { dx: 2, dy: -1 },
            LiveEvent::MoveBy { dx: 3, dy: -4 },
            w(true),
            w(true),
            w(false),
        ] {
            queue.push(event, None);
        }
        let events: Vec<_> = queue.events.into_iter().map(|q| q.event).collect();
        assert_eq!(
            events,
            [
                LiveEvent::Move { x: 5, y: 6 },
                button(true),
                LiveEvent::Move { x: 7, y: 8 },
                button(false),
                LiveEvent::MoveBy { dx: 5, dy: -5 },
                w(true),
                w(false),
            ]
        );
    }

    #[test]
    fn a_lane_sends_in_order_and_tells_what_changed() {
        let lane = Arc::new(Lane::default());
        let changes = Arc::new(AtomicU32::new(0));
        let (tell, told) = std::sync::mpsc::channel();
        let thread = std::thread::spawn({
            let (lane, changes) = (Arc::clone(&lane), Arc::clone(&changes));
            move || {
                lane.run(
                    |events| {
                        let events: Vec<_> = events.into_iter().map(|q| q.event).collect();
                        tell.send(events.clone()).unwrap();
                        if events.contains(&LiveEvent::Move { x: 9, y: 9 }) {
                            bail!("gone");
                        }
                        Ok(LiveInputReply {
                            cursor_hidden: true,
                            ..Default::default()
                        })
                    },
                    || Ok(()),
                    || {
                        changes.fetch_add(1, Ordering::SeqCst);
                    },
                )
            }
        });
        lane.push(LiveEvent::Move { x: 1, y: 2 });
        assert_eq!(told.recv().unwrap(), [LiveEvent::Move { x: 1, y: 2 }]);
        // It asks again by itself while the target has the mouse, also when
        // the window says so again and again.
        lane.set_active(true);
        let started = Instant::now();
        while told.try_recv().is_err() {
            lane.set_active(true);
            std::thread::sleep(Duration::from_millis(5));
            assert!(started.elapsed() < POLL * 4, "it never asked");
        }
        assert!(lane.answer().cursor_hidden);
        lane.set_active(false);
        lane.push(LiveEvent::Move { x: 9, y: 9 });
        while !told
            .recv()
            .unwrap()
            .contains(&LiveEvent::Move { x: 9, y: 9 })
        {}
        lane.stop();
        thread.join().unwrap();
        assert_eq!(lane.answer().error.as_deref(), Some("gone"));
        assert_eq!((lane.sent(), changes.load(Ordering::SeqCst)), (1, 2));
    }

    #[test]
    fn what_is_recorded_keeps_its_marks_until_it_is_sent() {
        let lane = Lane::default();
        let mark = |at_ms| {
            Some(Mark {
                at_ms,
                ..Default::default()
            })
        };
        lane.push(LiveEvent::Move { x: 1, y: 1 });
        assert!(lane.is_quiet());
        lane.push_marked(LiveEvent::Move { x: 2, y: 2 }, mark(5));
        lane.push_marked(LiveEvent::Move { x: 3, y: 3 }, mark(9));
        lane.push(LiveEvent::Move { x: 4, y: 4 });
        assert!(!lane.is_quiet());
        lane.stop();
        let mut sent = Vec::new();
        let send = |events| {
            assert!(!lane.is_quiet(), "on its way");
            sent = events;
            Ok(LiveInputReply::default())
        };
        lane.run(send, || Ok(()), || {});
        assert!(lane.is_quiet());
        let sent: Vec<_> = sent
            .into_iter()
            .map(|q| (q.event, q.mark.map(|m| m.at_ms)))
            .collect();
        let at = |x| LiveEvent::Move { x, y: x };
        assert_eq!(sent, [(at(1), None), (at(3), Some(5)), (at(4), None)]);
    }

    #[test]
    fn a_lane_in_control_says_it_is_there_until_it_gives_control_back() {
        let lane = Arc::new(Lane::default());
        let (tell, told) = std::sync::mpsc::channel();
        let thread = std::thread::spawn({
            let lane = Arc::clone(&lane);
            move || {
                let gave = tell.clone();
                lane.run(
                    |events| {
                        tell.send(format!("{} events", events.len())).unwrap();
                        Ok(LiveInputReply {
                            has_control: true,
                            ..Default::default()
                        })
                    },
                    || {
                        gave.send("give back".into()).unwrap();
                        Ok(())
                    },
                    || {},
                )
            }
        });
        // Never active: as when another window is in front.
        lane.push(LiveEvent::Move { x: 1, y: 2 });
        assert_eq!(told.recv().unwrap(), "1 events");
        assert_eq!(told.recv_timeout(POLL * 8).unwrap(), "0 events");
        assert!(lane.answer().has_control);

        lane.give_back();
        let mut last = told.recv_timeout(POLL * 8).unwrap();
        while last != "give back" {
            last = told.recv_timeout(POLL * 8).unwrap();
        }
        assert!(told.recv_timeout(POLL * 2).is_err(), "it went on asking");
        assert!(!lane.answer().has_control);
        lane.stop();
        thread.join().unwrap();
    }

    #[test]
    fn another_target_gets_nothing_that_was_down() {
        let mut hands = Hands::default();
        let w = Pressed::Key(key(0x11));
        let left = Pressed::Button(MouseButton::Left);
        assert_eq!(hands.press(w, false, false), None, "no target yet");
        assert_eq!(hands.give_to(Some(0)), None);
        assert!(hands.press(w, false, false).is_some());
        assert!(hands.press(w, true, false).is_some(), "it repeats");
        assert!(hands.press(left, false, true).is_some());
        assert!(hands.holds_button());

        let up = vec![left.event(false, false), w.event(false, false)];
        assert_eq!(hands.give_to(Some(1)), Some((0, up)));
        // W is still down on the desk.
        assert_eq!(hands.press(w, true, false), None);
        assert_eq!(hands.release(w), None);
        assert!(!hands.holds_button());

        // Both side buttons can be down at once, and go up with the target.
        let x1 = Pressed::Button(MouseButton::X1);
        let x2 = Pressed::Button(MouseButton::X2);
        assert_eq!(hands.press(x1, false, false), Some(x1.event(true, false)));
        assert_eq!(hands.press(x2, false, true), Some(x2.event(true, true)));
        assert!(hands.holds_button());
        assert_eq!(hands.release(x1), Some(x1.event(false, false)));
        assert!(hands.holds_button(), "x2 is still held");
        assert_eq!(
            hands.give_to(Some(0)),
            Some((1, vec![x2.event(false, false)]))
        );
        assert!(!hands.holds_button());
    }

    #[test]
    fn an_older_agent_still_gets_what_is_not_a_side_button() {
        let left_up = Pressed::Button(MouseButton::Left).event(false, false);
        let x1 = Pressed::Button(MouseButton::X1);
        let mut events = [
            x1.event(true, false),
            left_up.clone(),
            x1.event(false, false),
        ]
        .map(|event| Queued { event, mark: None })
        .to_vec();
        assert!(has_side_buttons(&events));
        drop_side_buttons(&mut events);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event, left_up);
        assert!(!has_side_buttons(&events));
    }

    #[test]
    fn points_of_the_view_are_pixels_of_the_app() {
        let image = Rect::new(10, 20, 640, 360);
        let app = (1280, 720);
        assert_eq!(to_app(image, app, (10, 20)), (1, 1));
        assert_eq!(to_app(image, app, (649, 379)), (1279, 719));
        assert_eq!(to_app(image, app, (330, 200)), (641, 361));
        assert_eq!(to_app(image, app, (0, 380)), (-19, 721), "outside");
        let same = Rect::new(0, 0, 800, 600);
        assert_eq!(to_app(same, (800, 600), (123, 456)), (123, 456));
    }

    #[test]
    fn absolute_mice_give_movement() {
        let screen = (1921, 1081);
        assert_eq!(absolute_delta((0, 0), (65_535, 65_535), screen), screen);
        assert_eq!(absolute_delta((5000, 5000), (5000, 5000), screen), (0, 0));
    }

    #[test]
    fn the_view_keys_differ_however_they_are_spelt() {
        let release: Shortcut = DEFAULT_RELEASE_KEY.parse().unwrap();
        let details: Shortcut = DEFAULT_DETAILS_KEY.parse().unwrap();
        assert!(!details.clashes(&release));
        let same: Shortcut = "shift+ctrl+alt+m".parse().unwrap();
        assert!(same.clashes(&release));
    }

    #[test]
    fn release_key_matches_only_its_own_modifiers() {
        let release: Shortcut = DEFAULT_RELEASE_KEY.parse().unwrap();
        let all = Modifiers {
            ctrl: true,
            alt: true,
            shift: true,
        };
        assert!(release.is(key(0x32), all));
        assert!(!release.is(
            key(0x32),
            Modifiers {
                shift: false,
                ..all
            }
        ));
        assert!(!release.is(key(0x31), all));
        let alone: Shortcut = "F12".parse().unwrap();
        assert!(alone.is(key(0x58), Modifiers::default()));
        for wrong in ["Ctrl+Alt", "A+B", "Win+M", "nothing"] {
            assert!(wrong.parse::<Shortcut>().is_err(), "{wrong}");
        }
    }

    #[test]
    fn keys_come_from_their_messages() {
        let lparam = |scan: isize, extended: isize| 1 | scan << 16 | extended << 24;
        let app = |code, extended| KeyPress::App(ScancodeKey { code, extended });
        assert_eq!(key_of(0x41, lparam(0x1E, 0), false), app(0x1E, false));
        // Right Ctrl and the arrows are extended.
        assert_eq!(key_of(0x11, lparam(0x1D, 1), false), app(0x1D, true));
        assert_eq!(
            key_of(VK_NUMLOCK.0, lparam(0x45, 1), false),
            app(0x45, false)
        );
        assert_eq!(
            key_of(VK_PAUSE.0, lparam(0x45, 0), false),
            app(PAUSE, false)
        );
        // Without a scancode, the one of the key.
        assert_eq!(key_of(0x41, 1, false), app(0x1E, false));
        assert_eq!(key_of(VK_F4.0, lparam(0x3E, 0), true), KeyPress::Ours);
        assert_eq!(key_of(VK_F4.0, lparam(0x3E, 0), false), app(0x3E, false));
        assert_eq!(key_of(VK_LWIN.0, lparam(0x5B, 1), false), KeyPress::Ours);
        assert_eq!(key_of(0xE7, 1, false), KeyPress::Character);
    }

    #[test]
    fn the_title_says_how_to_get_the_mouse_back() {
        let release: Shortcut = "Ctrl+Alt+Q".parse().unwrap();
        // As with an agent that does not know turns.
        let note =
            |on, captured, error| title_note(on, captured, true, Turn::Unknown, error, &release);
        assert_eq!(note(false, false, Some("x")), "");
        assert_eq!(note(true, false, None), " (controlling)");
        assert_eq!(note(true, true, None), " (Ctrl+Alt+Q releases the mouse)");
        assert_eq!(
            note(true, true, Some("no agent")),
            " (input failed: no agent)"
        );
    }

    #[test]
    fn the_view_says_who_has_control() {
        let release: Shortcut = "Ctrl+Alt+Q".parse().unwrap();
        let note = |on, takes, turn| title_note(on, false, takes, turn, None, &release);
        assert_eq!(note(false, true, Turn::Agent), " (the agent has control)");
        assert_eq!(
            note(true, true, Turn::Agent),
            " (the agent has control until you click or type)"
        );
        assert_eq!(note(true, true, Turn::You), " (you have control)");
        assert_eq!(
            note(true, true, Turn::Other),
            " (another person has control until you click or type)"
        );
        // Without a lease the app is shared.
        assert_eq!(note(true, false, Turn::Agent), " (controlling)");
        assert_eq!(
            note(true, false, Turn::Other),
            " (another person has control)"
        );
        assert_eq!(
            title_note(true, true, true, Turn::You, None, &release),
            " (you have control; Ctrl+Alt+Q releases the mouse)"
        );

        assert_eq!(cell_label("game", Turn::Unknown), "game");
        assert_eq!(cell_label("game", Turn::You), "game - you have control");
        assert_eq!(Turn::of(Some(Controller::Person), true), Turn::You);
        assert_eq!(Turn::of(Some(Controller::Person), false), Turn::Other);
        assert_eq!(Turn::of(None, false), Turn::Unknown);
    }
}
