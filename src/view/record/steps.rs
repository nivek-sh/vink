//! What a person did at a view, as the steps of a recording: a click, a drag,
//! a typed text, a key. No window, agent or file here.
//!
//! [`Steps`] gets the events that the app got, each with a [`Mark`] the window
//! put on it when it happened. Something that may still grow, such as a text
//! or the first half of a double click, waits in [`Tail`].
//!
//! Text that the person leaves out never gets this far: the window drops the
//! characters, and the keys that made them only start a [`Blocked::HiddenText`]
//! step, which does not say how many there were.

use crate::input::{ScancodeKey, parse_key_token};
use crate::protocol::{AgentRequest, LiveEvent, MouseButton};
use crate::recorder::Blocked;

/// A pause after which a text, a click or a scroll is over.
pub const IDLE_MS: u64 = 1_000;
/// How far the mouse may move, in pixels of the app, in what is still a click.
const CLICK_SLOP: i32 = 4;
/// A movement of a captured mouse is cut into steps of this length, and where
/// it stops for this long.
const TURN_MS: u64 = 500;
const TURN_GAP_MS: u64 = 150;
/// How long a modifier key may belong to a combination of the view's own.
const CHORD_MS: u64 = 1_500;
/// The longest a single step holds a key or a button: a request must end long
/// before its client stops waiting for it.
const MAX_HOLD_MS: u64 = 10_000;
const MAX_DRAG_MS: u64 = 30_000;
const REPEAT_HOLD_MS: u64 = 20;
const TYPE_HOLD_MS: u64 = 20;
const TYPE_DELAY_MS: u64 = 25;

/// What to do with the keys that make text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Typing {
    /// Leave out what you type; a replay stops there and says so
    #[default]
    Hide,
    /// Write it down as text, for forms and editors
    Text,
    /// Write down the keys you press and hold, for games
    Keys,
}

/// What the window knew when it got an event.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Mark {
    /// Since the recording started, without its pauses.
    pub at_ms: u64,
    pub typing: Typing,
    /// The characters this key made: empty when they are left out, or still
    /// to come as with an accent. `None` for a key that makes none.
    pub typed: Option<String>,
    /// The view kept the mouse, so there is no position.
    pub captured: bool,
    /// The view let go of it, not the person: the view lost the keyboard, or
    /// it was a combination of its own.
    pub let_go: bool,
    /// The size of the app's client area, as the person saw it.
    pub size: Option<(u32, u32)>,
}

/// An event that the app got.
#[derive(Debug, Clone, PartialEq)]
pub struct Sent {
    pub event: LiveEvent,
    pub mark: Mark,
    pub hwnd: isize,
    /// Which description of the window it was for (`Trace::places`).
    pub place: usize,
}

#[derive(Debug, Clone)]
pub struct Step {
    pub t_ms: u64,
    /// `None` where it would say something about a hidden text.
    pub took_ms: Option<u64>,
    pub place: usize,
    pub req: AgentRequest,
    pub blocked: Option<Blocked>,
    /// A modifier that only moved the camera so far, so it may turn out to
    /// belong to a combination of the view's own.
    unsure: Option<ScancodeKey>,
}

type Point = (i32, i32);

fn near(a: Point, b: Point) -> bool {
    (a.0 - b.0).abs() <= CLICK_SLOP && (a.1 - b.1).abs() <= CLICK_SLOP
}

/// The last thing that happened, while more of it may come.
#[derive(Debug)]
struct Tail {
    first_ms: u64,
    last_ms: u64,
    hwnd: isize,
    place: usize,
    what: What,
}

#[derive(Debug)]
enum What {
    Text(String),
    Hidden,
    Click {
        button: MouseButton,
        at: Point,
        double: bool,
        hold_ms: u64,
    },
    Wheel {
        units: i32,
        horizontal: bool,
        at: Option<Point>,
    },
    Turn {
        dx: i32,
        dy: i32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum State {
    /// Not written yet: how it goes on says what it is.
    Waiting,
    /// Written as a key that went down.
    Held,
    /// Written, or part of a text or of another key's combination.
    Done,
}

/// A key that is down.
#[derive(Debug)]
struct Press {
    key: ScancodeKey,
    at_ms: u64,
    last_ms: u64,
    place: usize,
    /// How often it arrived: a key that stays down repeats.
    count: usize,
    /// The modifiers it was pressed with.
    with: Vec<String>,
    state: State,
    /// A modifier that another key or a text used.
    used: bool,
    /// Bytes it added to the text being typed.
    typed: usize,
}

/// A mouse button that is down.
#[derive(Debug)]
struct Hold {
    button: MouseButton,
    from: Point,
    /// When the step began: the first click of a double one.
    at_ms: u64,
    down_ms: u64,
    place: usize,
    double: bool,
    far: bool,
    /// Something else happened meanwhile, which no single step can say.
    mixed: bool,
    /// Keys that went up meanwhile.
    up: Vec<Press>,
}

#[derive(Debug, Default)]
pub struct Steps {
    out: Vec<Step>,
    tail: Option<Tail>,
    keys: Vec<Press>,
    button: Option<Hold>,
    at: Option<Point>,
    /// The last step is a hidden text: another one would only tell how the
    /// person paused.
    hid: bool,
}

fn is_modifier(key: ScancodeKey) -> bool {
    matches!(
        (key.code, key.extended),
        (0x1D | 0x38, _) | (0x2A | 0x36, false)
    )
}

fn is_ctrl_or_alt(key: ScancodeKey) -> bool {
    matches!(key.code, 0x1D | 0x38)
}

/// Keys that make text on some keyboard layout.
fn makes_text(key: ScancodeKey) -> bool {
    !key.extended
        && matches!(key.code,
            0x02..=0x0D | 0x10..=0x1B | 0x1E..=0x29 | 0x2B..=0x35 | 0x39 | 0x56 | 0x73 | 0x7D | 0x7E)
}

/// A digit of the number pad. With Alt they spell a character's code.
fn is_pad_digit(key: ScancodeKey) -> bool {
    !key.extended && matches!(key.code, 0x47..=0x49 | 0x4B..=0x4D | 0x4F..=0x52)
}

/// The name `vink key` takes for a key.
pub fn key_name(key: ScancodeKey) -> String {
    const NAMES: &str = "Escape 1 2 3 4 5 6 7 8 9 0 Minus Equals Backspace Tab Q W E R T Y U I O P \
        LBracket RBracket Return Ctrl RCtrl A S D F G H J K L Semicolon Quote Grave Shift \
        Backslash Z X C V B N M Comma Period Slash RShift NumMultiply PrintScreen Alt RAlt Space \
        CapsLock F1 F2 F3 F4 F5 F6 F7 F8 F9 F10 F11 F12 F13 F14 F15 F16 F17 F18 F19 F20 F21 F22 \
        F23 F24 Pause NumLock ScrollLock Num7 Num8 Num9 NumSub Num4 Num5 Num6 NumAdd Num1 Num2 \
        Num3 Num0 NumDec OEM102 NumEnter NumDiv Home Up PageUp Left Right End Down PageDown \
        Insert Delete Menu";
    NAMES
        .split_whitespace()
        .find(|n| parse_key_token(n).is_ok_and(|k| k == key))
        .map_or_else(
            || {
                let prefix = if key.extended { 0xE000 } else { 0 };
                format!("0x{:02X}", prefix | key.code)
            },
            str::to_string,
        )
}

fn key_down(name: String) -> AgentRequest {
    AgentRequest::KeyDown {
        keys: vec![name],
        // It goes up by itself after this long, and when the replay ends.
        lease_ms: crate::keys::MAX_LEASE_MS,
        focus_process: None,
        run_id: None,
        frame_id: None,
        release_on_disconnect: true,
    }
}

fn key_up(name: String) -> AgentRequest {
    AgentRequest::KeyUp {
        keys: vec![name],
        focus_process: None,
        run_id: None,
    }
}

impl Steps {
    /// The steps that are certain by now.
    pub fn take(&mut self, now: u64) -> Vec<Step> {
        let unsure = |s: &Step| {
            let Some(key) = s.unsure else { return false };
            now < s.t_ms + CHORD_MS && self.keys.iter().any(|p| p.key == key)
        };
        let end = self.out.iter().position(unsure).unwrap_or(self.out.len());
        self.out.drain(..end).collect()
    }

    /// Nothing happened for a while.
    pub fn idle(&mut self, now: u64) {
        if self.button.is_none()
            && self
                .tail
                .as_ref()
                .is_some_and(|t| now >= t.last_ms + IDLE_MS)
        {
            self.settle();
        }
    }

    /// The recording pauses, ends or gets a check: whatever is going on ends
    /// here. A button that is still down leaves nothing.
    pub fn finish(&mut self, now: u64) {
        let hold = self.button.take();
        self.settle();
        for press in hold.into_iter().flat_map(|h| h.up) {
            self.release(press, now);
        }
        for press in std::mem::take(&mut self.keys) {
            match press.state {
                State::Held => self.release(press, now),
                State::Waiting if !is_modifier(press.key) => self.tap(press, now),
                _ => {}
            }
        }
        self.hid = false;
        self.at = None;
    }

    pub fn feed(&mut self, sent: Sent) {
        let other_window = |t: &Tail| t.hwnd != sent.hwnd;
        if self.tail.as_ref().is_some_and(other_window) {
            self.settle();
        }
        match sent.event {
            LiveEvent::Move { x, y } => {
                self.at = Some((x, y));
                if let Some(hold) = &mut self.button {
                    hold.far |= !near(hold.from, (x, y));
                }
            }
            LiveEvent::MoveBy { dx, dy } => self.turn(&sent, dx, dy),
            LiveEvent::Button {
                button,
                down,
                double,
            } => {
                if down {
                    self.button_down(&sent, button, double);
                } else {
                    self.button_up(&sent, button);
                }
            }
            LiveEvent::Wheel { units, horizontal } => self.wheel(&sent, units, horizontal),
            LiveEvent::Key {
                scancode,
                extended,
                down,
            } => {
                let key = ScancodeKey {
                    code: scancode,
                    extended,
                };
                if down {
                    self.key_down(&sent, key);
                } else {
                    self.key_up(&sent, key);
                }
            }
            LiveEvent::Text { ref text } => {
                if let Some(hold) = &mut self.button {
                    hold.mixed = true;
                } else {
                    self.type_text(&sent, text);
                }
            }
        }
    }

    fn push(&mut self, t_ms: u64, end_ms: u64, place: usize, req: AgentRequest) {
        self.hid = false;
        self.out.push(Step {
            t_ms,
            took_ms: Some(end_ms.saturating_sub(t_ms)),
            place,
            req,
            blocked: None,
            unsure: None,
        });
    }

    fn block(&mut self, t_ms: u64, place: usize, req: AgentRequest, why: Blocked) {
        self.push(t_ms, t_ms, place, req);
        if let Some(step) = self.out.last_mut() {
            step.took_ms = None;
            step.blocked = Some(why);
        }
    }

    fn start(&mut self, sent: &Sent, what: What) {
        self.tail = Some(Tail {
            first_ms: sent.mark.at_ms,
            last_ms: sent.mark.at_ms,
            hwnd: sent.hwnd,
            place: sent.place,
            what,
        });
    }

    /// Writes what was waiting for more.
    fn settle(&mut self) {
        let Some(t) = self.tail.take() else {
            return;
        };
        let took = t.last_ms.saturating_sub(t.first_ms);
        let type_text = |text| AgentRequest::TypeText {
            text,
            hold_ms: TYPE_HOLD_MS,
            delay_ms: TYPE_DELAY_MS,
            focus_process: None,
            run_id: None,
            frame_id: None,
        };
        let req = match t.what {
            What::Text(text) if text.is_empty() => return,
            What::Text(text) => type_text(text),
            What::Hidden => {
                if !self.hid {
                    let req = type_text(String::new());
                    self.block(t.first_ms, t.place, req, Blocked::HiddenText);
                    self.hid = true;
                }
                return;
            }
            What::Click {
                button,
                at,
                double,
                hold_ms,
            } => AgentRequest::Click {
                x: at.0,
                y: at.1,
                button,
                double,
                relative_to_process: None,
                relative_to_hwnd: None,
                run_id: None,
                client_area: true,
                hold_ms: hold_ms.clamp(20, MAX_HOLD_MS),
                frame_id: None,
            },
            What::Wheel {
                units,
                horizontal,
                at,
            } => {
                // At least one notch: a touchpad sends less at a time.
                let notches = (f64::from(units) / 120.0).round() as i32;
                AgentRequest::Scroll {
                    delta: if notches == 0 {
                        units.signum()
                    } else {
                        notches
                    },
                    horizontal,
                    x: at.map(|p| p.0),
                    y: at.map(|p| p.1),
                    relative_to_process: None,
                    relative_to_hwnd: None,
                    run_id: None,
                    client_area: true,
                    frame_id: None,
                }
            }
            What::Turn { dx, dy } => AgentRequest::MouseMoveRelative {
                dx,
                dy,
                steps: (took / 16).clamp(1, 100) as u32,
                duration_ms: took,
                focus_process: None,
                run_id: None,
                frame_id: None,
            },
        };
        self.push(t.first_ms, t.last_ms, t.place, req);
    }

    /// A key that went down and up, or repeated.
    fn tap(&mut self, press: Press, now: u64) {
        let name = key_name(press.key);
        let combo = [&press.with[..], std::slice::from_ref(&name)]
            .concat()
            .join("+");
        let end = now.max(press.last_ms);
        let took = end - press.at_ms;
        if press.count == 1 && press.with.is_empty() && took > MAX_HOLD_MS {
            self.push(
                press.at_ms,
                press.at_ms,
                press.place,
                key_down(name.clone()),
            );
            self.push(end, end, press.place, key_up(name));
            return;
        }
        let between = (press.last_ms - press.at_ms) / (press.count as u64 - 1).max(1);
        let (hold_ms, delay_ms) = if press.count > 1 {
            let longest = MAX_DRAG_MS / press.count as u64;
            let delay = between.min(longest).saturating_sub(REPEAT_HOLD_MS);
            (REPEAT_HOLD_MS, delay)
        } else {
            (took.clamp(20, MAX_HOLD_MS), 0)
        };
        let req = AgentRequest::Key {
            keys: vec![combo; press.count],
            hold_ms,
            delay_ms,
            focus_process: None,
            run_id: None,
            frame_id: None,
        };
        self.push(press.at_ms, end, press.place, req);
    }

    fn release(&mut self, press: Press, now: u64) {
        self.push(now, now, press.place, key_up(key_name(press.key)));
    }

    /// Another key or a text begins: the keys before it are complete, also if
    /// they are still on their way up.
    fn end_taps(&mut self, now: u64) {
        while let Some(i) = self
            .keys
            .iter()
            .position(|p| p.state == State::Waiting && !is_modifier(p.key))
        {
            let mut left = Press {
                state: State::Done,
                with: Vec::new(),
                ..self.keys[i]
            };
            std::mem::swap(&mut left, &mut self.keys[i]);
            self.tap(left, now);
        }
    }

    /// The mouse acts, or another key of a game: what is down now counts as
    /// held. `turns`: the mouse only moved the camera.
    fn hold_keys(&mut self, turns: bool) {
        if !turns {
            for step in &mut self.out {
                step.unsure = None;
            }
        }
        let is_space = |p: &Press| p.key.code == 0x39 && !p.key.extended && p.typed > 0;
        if let Some(i) = self.keys.iter().position(is_space)
            && let Some(Tail {
                what: What::Text(text),
                ..
            }) = &mut self.tail
        {
            // Space is still down, as to drag the page with the mouse.
            let press = &mut self.keys[i];
            text.truncate(text.len().saturating_sub(press.typed));
            (press.typed, press.state) = (0, State::Waiting);
        }
        let held: Vec<(ScancodeKey, u64, usize)> = self
            .keys
            .iter_mut()
            .filter(|p| p.state == State::Waiting)
            .map(|p| {
                p.state = State::Held;
                (p.key, p.at_ms, p.place)
            })
            .collect();
        if held.is_empty() {
            return;
        }
        self.settle();
        for (key, at_ms, place) in held {
            self.push(at_ms, at_ms, place, key_down(key_name(key)));
            if turns
                && is_modifier(key)
                && let Some(step) = self.out.last_mut()
            {
                step.unsure = Some(key);
            }
        }
    }

    fn key_down(&mut self, sent: &Sent, key: ScancodeKey) {
        let Mark {
            at_ms,
            typing,
            ref typed,
            ..
        } = sent.mark;
        let known = self.keys.iter().position(|p| p.key == key);
        if let Some(hold) = &mut self.button {
            hold.mixed |= known.is_none();
            return;
        }
        let alt = |p: &Press| p.key.code == 0x38;
        let text = match typed {
            _ if typing == Typing::Keys => None,
            Some(text) => Some(text.as_str()),
            None if is_pad_digit(key)
                && self.keys.iter().any(alt)
                && !self.keys.iter().any(|p| p.key.code == 0x1D) =>
            {
                Some("")
            }
            // Better to hide one that makes no text than to write one that does.
            None if typing == Typing::Hide
                && makes_text(key)
                && !self.keys.iter().any(|p| is_ctrl_or_alt(p.key)) =>
            {
                Some("")
            }
            None => None,
        };
        if let Some(i) = known {
            let press = &mut self.keys[i];
            press.last_ms = at_ms;
            if press.state == State::Waiting {
                // A game sees a key that stays down, not its repeats.
                press.count += usize::from(typing != Typing::Keys && !is_modifier(key));
            }
            if press.state != State::Done || text.is_none() {
                return;
            }
        }
        let mut press = Press {
            key,
            at_ms,
            last_ms: at_ms,
            place: sent.place,
            count: 1,
            with: Vec::new(),
            state: State::Waiting,
            used: false,
            typed: 0,
        };
        if let Some(text) = text {
            let shown = typing == Typing::Text;
            self.type_text(sent, text);
            for p in &mut self.keys {
                p.used = true;
            }
            let added = if shown { text.len() } else { 0 };
            match known {
                Some(i) => self.keys[i].typed += added,
                None => {
                    (press.state, press.typed) = (State::Done, added);
                    self.keys.push(press);
                }
            }
            return;
        }
        if !is_modifier(key) {
            if typing == Typing::Keys {
                self.hold_keys(false);
            } else {
                self.settle();
                self.end_taps(at_ms);
                let with = self.keys.iter_mut();
                press.with = with
                    .filter(|p| p.state == State::Waiting)
                    .map(|p| {
                        p.used = true;
                        key_name(p.key)
                    })
                    .collect();
            }
            self.settle();
        }
        self.keys.push(press);
    }

    fn key_up(&mut self, sent: &Sent, key: ScancodeKey) {
        let now = sent.mark.at_ms;
        if let Some(i) = self.keys.iter().position(|p| p.key == key) {
            let press = self.keys.remove(i);
            if sent.mark.let_go && press.state == State::Held {
                // It only moved the camera while the person pressed a
                // combination of the view's own.
                let unsure = |s: &Step| s.unsure == Some(key);
                if let Some(i) = self.out.iter().rposition(unsure) {
                    self.out.remove(i);
                    return;
                }
            }
            match press.state {
                State::Held => match &mut self.button {
                    Some(hold) => hold.up.push(press),
                    None => {
                        self.settle();
                        self.release(press, now);
                    }
                },
                State::Waiting if is_modifier(key) && (press.used || sent.mark.let_go) => {}
                State::Waiting => {
                    self.settle();
                    self.tap(press, now);
                }
                State::Done => {}
            }
        }
        // Alt goes up after the code of a character.
        if let Some(text) = sent.mark.typed.as_deref()
            && sent.mark.typing != Typing::Keys
            && self.button.is_none()
        {
            self.type_text(sent, text);
        }
    }

    fn type_text(&mut self, sent: &Sent, more: &str) {
        let hide = sent.mark.typing == Typing::Hide;
        if self
            .keys
            .iter()
            .any(|p| p.state == State::Waiting && !is_modifier(p.key))
        {
            self.settle();
            self.end_taps(sent.mark.at_ms);
        }
        // Later keys cannot be told from the end of this text any more.
        self.keys.iter_mut().for_each(|p| {
            if sent.event != key_event(p.key) {
                p.typed = 0;
            }
        });
        if let Some(tail) = &mut self.tail {
            let joined = match &mut tail.what {
                What::Text(text) if !hide => {
                    text.push_str(more);
                    true
                }
                What::Hidden => hide,
                _ => false,
            };
            if joined {
                tail.last_ms = sent.mark.at_ms;
                return;
            }
        }
        self.settle();
        let what = if hide {
            What::Hidden
        } else {
            What::Text(more.into())
        };
        self.start(sent, what);
    }

    fn button_down(&mut self, sent: &Sent, button: MouseButton, double: bool) {
        if let Some(hold) = &mut self.button {
            hold.mixed = true;
            return;
        }
        self.hold_keys(false);
        let middle = || {
            let (w, h) = sent.mark.size.unwrap_or_default();
            (w as i32 / 2, h as i32 / 2)
        };
        let from = match self.at {
            Some(at) if !sent.mark.captured => at,
            // A captured mouse is kept in the middle.
            _ => middle(),
        };
        let first_half = double
            && matches!(&self.tail, Some(Tail { what: What::Click { button: b, at, double: false, .. }, .. })
                if *b == button && near(*at, from));
        let at_ms = if first_half {
            self.tail.take().map(|t| t.first_ms)
        } else {
            self.settle();
            None
        };
        self.button = Some(Hold {
            button,
            from,
            at_ms: at_ms.unwrap_or(sent.mark.at_ms),
            down_ms: sent.mark.at_ms,
            place: sent.place,
            double: first_half,
            far: false,
            mixed: false,
            up: Vec::new(),
        });
    }

    fn button_up(&mut self, sent: &Sent, button: MouseButton) {
        if self.button.as_ref().is_none_or(|h| h.button != button) {
            return;
        }
        let Some(hold) = self.button.take() else {
            return;
        };
        let now = sent.mark.at_ms;
        let to = self.at.filter(|_| !sent.mark.captured);
        if hold.mixed {
            self.block(hold.at_ms, hold.place, AgentRequest::Ping, Blocked::Gesture);
        } else if let Some(to) = to.filter(|_| hold.far) {
            let took = now.saturating_sub(hold.at_ms).min(MAX_DRAG_MS);
            let req = AgentRequest::Drag {
                x1: hold.from.0,
                y1: hold.from.1,
                x2: to.0,
                y2: to.1,
                button,
                steps: (took / 16).clamp(2, 100) as u32,
                duration_ms: took,
                relative_to_process: None,
                relative_to_hwnd: None,
                run_id: None,
                client_area: true,
                frame_id: None,
            };
            self.push(hold.at_ms, now, hold.place, req);
        } else {
            let click = What::Click {
                button,
                at: hold.from,
                double: hold.double,
                hold_ms: now.saturating_sub(hold.down_ms),
            };
            self.start(sent, click);
            if let Some(tail) = &mut self.tail {
                (tail.first_ms, tail.place) = (hold.at_ms, hold.place);
            }
        }
        if !hold.up.is_empty() {
            self.settle();
        }
        for press in hold.up {
            self.release(press, now);
        }
    }

    fn wheel(&mut self, sent: &Sent, units: i32, horizontal: bool) {
        if let Some(hold) = &mut self.button {
            hold.mixed = true;
            return;
        }
        self.hold_keys(false);
        let at = self.at.filter(|_| !sent.mark.captured);
        if let Some(Tail {
            last_ms,
            what:
                What::Wheel {
                    units: sum,
                    horizontal: h,
                    at: was,
                },
            ..
        }) = &mut self.tail
            && *h == horizontal
            && sum.signum() == units.signum()
            && was.zip(at).is_none_or(|(a, b)| near(a, b))
        {
            *sum = sum.saturating_add(units);
            *last_ms = sent.mark.at_ms;
            return;
        }
        self.settle();
        let what = What::Wheel {
            units,
            horizontal,
            at,
        };
        self.start(sent, what);
    }

    fn turn(&mut self, sent: &Sent, dx: i32, dy: i32) {
        if let Some(hold) = &mut self.button {
            hold.mixed = true;
            return;
        }
        self.hold_keys(true);
        let now = sent.mark.at_ms;
        if let Some(Tail {
            first_ms,
            last_ms,
            what: What::Turn { dx: x, dy: y },
            ..
        }) = &mut self.tail
            && now <= *last_ms + TURN_GAP_MS
            && now < *first_ms + TURN_MS
        {
            (*x, *y) = (x.saturating_add(dx), y.saturating_add(dy));
            *last_ms = now;
            return;
        }
        self.settle();
        self.start(sent, What::Turn { dx, dy });
    }
}

fn key_event(key: ScancodeKey) -> LiveEvent {
    LiveEvent::Key {
        scancode: key.code,
        extended: key.extended,
        down: true,
    }
}
