use std::time::Duration;

use anyhow::{Result, bail};
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE,
    MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL,
    MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, SendInput, VIRTUAL_KEY, VK_PAUSE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    XBUTTON1, XBUTTON2,
};

use crate::protocol::MouseButton;
use crate::turns;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ScancodeKey {
    pub code: u16,
    pub extended: bool,
}

/// Pause, the only key whose scancode starts with E1. `SendInput` has no flag
/// for that prefix, so it goes by its virtual key.
pub(crate) const PAUSE: u16 = 0xE11D;

fn parse_hex_scancode(hex: &str, token: &str, force_extended: bool) -> Result<ScancodeKey> {
    let raw = u16::from_str_radix(hex, 16)
        .map_err(|_| anyhow::anyhow!("Invalid hex scancode: {token}"))?;
    if !force_extended && (raw & 0xFF00) == 0xE000 {
        Ok(ScancodeKey {
            code: raw & 0x00FF,
            extended: true,
        })
    } else if raw <= 0xFF {
        Ok(ScancodeKey {
            code: raw,
            extended: force_extended,
        })
    } else {
        bail!(
            "Scancode '{token}' out of range: use 0x00..=0xFF for standard scancodes or 0xE000..=0xE0FF for extended scancodes"
        );
    }
}

pub(crate) fn parse_key_token(token: &str) -> Result<ScancodeKey> {
    let t = token.trim();
    if let Some(rest) = t.strip_prefix("sc:").or_else(|| t.strip_prefix("SC:")) {
        let hex = rest
            .strip_prefix("0x")
            .or_else(|| rest.strip_prefix("0X"))
            .unwrap_or(rest);
        return parse_hex_scancode(hex, token, false);
    }
    if let Some(rest) = t.strip_prefix("ext:").or_else(|| t.strip_prefix("EXT:")) {
        let hex = rest
            .strip_prefix("0x")
            .or_else(|| rest.strip_prefix("0X"))
            .unwrap_or(rest);
        return parse_hex_scancode(hex, token, true);
    }
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        return parse_hex_scancode(hex, token, false);
    }

    let lower = t.to_lowercase();
    let key = match lower.as_str() {
        "esc" | "escape" => (0x01, false),
        "1" => (0x02, false),
        "2" => (0x03, false),
        "3" => (0x04, false),
        "4" => (0x05, false),
        "5" => (0x06, false),
        "6" => (0x07, false),
        "7" => (0x08, false),
        "8" => (0x09, false),
        "9" => (0x0A, false),
        "0" => (0x0B, false),
        "minus" | "-" => (0x0C, false),
        "equal" | "equals" | "=" => (0x0D, false),
        "backspace" | "bs" => (0x0E, false),
        "tab" => (0x0F, false),
        "q" => (0x10, false),
        "w" => (0x11, false),
        "e" => (0x12, false),
        "r" => (0x13, false),
        "t" => (0x14, false),
        "y" => (0x15, false),
        "u" => (0x16, false),
        "i" => (0x17, false),
        "o" => (0x18, false),
        "p" => (0x19, false),
        "lbracket" | "leftbracket" | "bracketleft" | "[" => (0x1A, false),
        "rbracket" | "rightbracket" | "bracketright" | "]" => (0x1B, false),
        "enter" | "return" => (0x1C, false),
        "ctrl" | "lctrl" | "control" => (0x1D, false),
        "rctrl" => (0x1D, true),
        "a" => (0x1E, false),
        "s" => (0x1F, false),
        "d" => (0x20, false),
        "f" => (0x21, false),
        "g" => (0x22, false),
        "h" => (0x23, false),
        "j" => (0x24, false),
        "k" => (0x25, false),
        "l" => (0x26, false),
        "semicolon" | ";" => (0x27, false),
        "quote" | "apostrophe" | "'" => (0x28, false),
        "grave" | "backtick" | "tilde" | "`" | "~" => (0x29, false),
        "shift" | "lshift" => (0x2A, false),
        "backslash" | "\\" => (0x2B, false),
        "z" => (0x2C, false),
        "x" => (0x2D, false),
        "c" => (0x2E, false),
        "v" => (0x2F, false),
        "b" => (0x30, false),
        "n" => (0x31, false),
        "m" => (0x32, false),
        "comma" | "," => (0x33, false),
        "period" | "dot" | "." => (0x34, false),
        "slash" | "forwardslash" | "/" => (0x35, false),
        "rshift" => (0x36, false),
        "numpadmultiply" | "nummul" | "num*" | "multiply" | "kpmultiply" => (0x37, false),
        "printscreen" | "prtsc" | "prtsrc" | "snapshot" => (0x37, true),
        "alt" | "lalt" => (0x38, false),
        "ralt" | "altgr" => (0x38, true),
        "space" | " " => (0x39, false),
        "capslock" | "caps" => (0x3A, false),
        "f1" => (0x3B, false),
        "f2" => (0x3C, false),
        "f3" => (0x3D, false),
        "f4" => (0x3E, false),
        "f5" => (0x3F, false),
        "f6" => (0x40, false),
        "f7" => (0x41, false),
        "f8" => (0x42, false),
        "f9" => (0x43, false),
        "f10" => (0x44, false),
        "pause" | "break" => (PAUSE, false),
        "numlock" => (0x45, false),
        "scrolllock" | "scroll" => (0x46, false),
        "numpad7" | "num7" | "kp7" => (0x47, false),
        "numpad8" | "num8" | "kp8" => (0x48, false),
        "numpad9" | "num9" | "kp9" => (0x49, false),
        "numpadsubtract" | "numsub" | "num-" | "subtract" | "kpsubtract" => (0x4A, false),
        "numpad4" | "num4" | "kp4" => (0x4B, false),
        "numpad5" | "num5" | "kp5" => (0x4C, false),
        "numpad6" | "num6" | "kp6" => (0x4D, false),
        "numpadadd" | "numadd" | "num+" | "add" | "kpadd" => (0x4E, false),
        "numpad1" | "num1" | "kp1" => (0x4F, false),
        "numpad2" | "num2" | "kp2" => (0x50, false),
        "numpad3" | "num3" | "kp3" => (0x51, false),
        "numpad0" | "num0" | "kp0" => (0x52, false),
        "numpaddecimal" | "numdec" | "num." | "decimal" | "kpdecimal" => (0x53, false),
        "oem102" | "intlbackslash" => (0x56, false),
        "f11" => (0x57, false),
        "f12" => (0x58, false),
        "f13" => (0x64, false),
        "f14" => (0x65, false),
        "f15" => (0x66, false),
        "f16" => (0x67, false),
        "f17" => (0x68, false),
        "f18" => (0x69, false),
        "f19" => (0x6A, false),
        "f20" => (0x6B, false),
        "f21" => (0x6C, false),
        "f22" => (0x6D, false),
        "f23" => (0x6E, false),
        "f24" => (0x76, false),
        "numpadenter" | "numenter" | "kpenter" => (0x1C, true),
        "numpaddivide" | "numdiv" | "num/" | "divide" | "kpdivide" => (0x35, true),
        "home" => (0x47, true),
        "up" => (0x48, true),
        "pageup" | "pgup" => (0x49, true),
        "left" => (0x4B, true),
        "right" => (0x4D, true),
        "end" => (0x4F, true),
        "down" => (0x50, true),
        "pagedown" | "pgdn" => (0x51, true),
        "insert" | "ins" => (0x52, true),
        "delete" | "del" => (0x53, true),
        "win" | "lwin" => (0x5B, true),
        "rwin" => (0x5C, true),
        "apps" | "menu" | "contextmenu" => (0x5D, true),
        "volumemute" | "mute" => (0x20, true),
        "volumedown" | "voldown" => (0x2E, true),
        "volumeup" | "volup" => (0x30, true),
        "medianext" => (0x19, true),
        "mediaprev" => (0x10, true),
        "mediastop" => (0x24, true),
        "mediaplaypause" => (0x22, true),
        _ => bail!(
            "Unknown key name '{token}'. Use names like Return, Escape, Space, Up, Down, Left, Right, A-Z, 0-9, F1-F24, Numpad0-9, punctuation (, . / ; ' [ ] \\ ` - =), combos like Alt+Return, or hex scancodes like 0x1C / 0xE048."
        ),
    };

    Ok(ScancodeKey {
        code: key.0,
        extended: key.1,
    })
}

/// Split a key chord such as `"Ctrl+Shift+A"` or `"Ctrl+Num+"` into scancodes.
pub(crate) fn parse_key_combo(step: &str) -> Result<Vec<ScancodeKey>> {
    let trimmed = step.trim();
    if trimmed.is_empty() {
        bail!("Empty key token");
    }
    // Single token without a combo separator (or ending in "num+").
    if trimmed.eq_ignore_ascii_case("num+") {
        return Ok(vec![parse_key_token(trimmed)?]);
    }
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut chars = trimmed.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '+' {
            // Preserve `num+` when followed by end-of-string or another `+`.
            if cur.trim().eq_ignore_ascii_case("num") && matches!(chars.peek(), None | Some('+')) {
                cur.push('+');
                continue;
            }
            parts.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    parts.push(cur);
    parts.iter().map(|p| parse_key_token(p)).collect()
}

fn make_key_input(key: ScancodeKey, key_up: bool) -> INPUT {
    let (mut flags, vk, code) = if key.code == PAUSE {
        (KEYBD_EVENT_FLAGS(0), VK_PAUSE, 0x45)
    } else {
        (KEYEVENTF_SCANCODE, VIRTUAL_KEY(0), key.code)
    };
    if key.extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: code,
                dwFlags: KEYBD_EVENT_FLAGS(flags.0),
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn make_unicode_input(code_unit: u16, key_up: bool) -> INPUT {
    let mut flags = KEYEVENTF_UNICODE;
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: Default::default(),
                wScan: code_unit,
                dwFlags: KEYBD_EVENT_FLAGS(flags.0),
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Sends what presses, types or moves something, unless the app is no longer
/// this request's to control. What goes up always goes, through
/// [`dispatch_inputs`].
fn press_inputs(inputs: &[INPUT]) -> Result<()> {
    let keyboard = inputs.iter().any(|i| i.r#type == INPUT_KEYBOARD);
    if keyboard {
        turns::send_to_front(|| dispatch_inputs(inputs))
    } else {
        turns::send(|| dispatch_inputs(inputs))
    }
}

/// Holds what `down` pressed for a while, then sends `up`, also after an error,
/// so nothing stays down.
fn press_for(down: &[INPUT], hold: Duration, up: &[INPUT]) -> Result<()> {
    let held = press_inputs(down).and_then(|()| Ok(turns::pause(hold)?));
    let released = dispatch_inputs(up);
    held.and(released)
}

/// How long input refused as a whole is tried again while the session is
/// connected, in ms: right after logon, Windows shows its own desktop for a
/// moment, and refuses input and keeps windows from the front meanwhile.
const INPUT_WAIT_ENV: &str = "VINK_INPUT_WAIT_MS";
const DEFAULT_INPUT_WAIT: Duration = Duration::from_millis(3000);
const INPUT_RETRY_EVERY: Duration = Duration::from_millis(100);

/// How long refused input, or a window that does not come to the front, is
/// tried again.
pub(crate) fn input_wait() -> Duration {
    std::env::var(INPUT_WAIT_ENV)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .map_or(DEFAULT_INPUT_WAIT, Duration::from_millis)
}

/// The session this process runs in, if Windows says it is disconnected:
/// then input is refused there until `vink up` connects it again.
pub(crate) fn disconnected_session() -> Option<u32> {
    let session = crate::setup::current_session_id();
    (crate::setup::session_disconnected(session) == Some(true)).then_some(session)
}

/// What to tell when input failed because the session is disconnected.
pub(crate) fn disconnected_error(session: u32, detail: &str) -> anyhow::Error {
    crate::failure::Failure::of_kind(
        crate::protocol::ErrorCode::SessionDisconnected,
        format!(
            "Session {session} is disconnected: run `vink up` to connect it again. Its apps keep running, but Windows refuses input there ({detail})."
        ),
    )
    .into()
}

fn dispatch_inputs(inputs: &[INPUT]) -> Result<()> {
    if cfg!(test) {
        bail!("Tests do not touch the desktop's mouse and keyboard");
    }
    let send = || unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    let mut sent = send();
    // Only when nothing went: a part that went would be sent twice.
    if sent == 0 && !inputs.is_empty() {
        let deadline = std::time::Instant::now() + input_wait();
        while sent == 0 && std::time::Instant::now() < deadline && disconnected_session().is_none()
        {
            turns::pause(INPUT_RETRY_EVERY)?;
            sent = send();
        }
    }
    if sent as usize != inputs.len() {
        let err = windows::core::Error::from_thread();
        if let Some(session) = disconnected_session() {
            return Err(disconnected_error(
                session,
                &format!("SendInput delivered {sent}/{} events", inputs.len()),
            ));
        }
        bail!(
            "SendInput delivered {sent}/{} events (error: {err}). Check that the Child Session desktop is active and unlocked.",
            inputs.len()
        );
    }
    Ok(())
}

pub(crate) fn send_raw_key_down(keys: &[ScancodeKey]) -> Result<()> {
    press_inputs(&key_downs(keys))
}

pub(crate) fn send_raw_key_up(keys: &[ScancodeKey]) -> Result<()> {
    dispatch_inputs(&key_ups(keys))
}

fn key_downs(keys: &[ScancodeKey]) -> Vec<INPUT> {
    keys.iter().map(|&k| make_key_input(k, false)).collect()
}

fn key_ups(keys: &[ScancodeKey]) -> Vec<INPUT> {
    let ups = keys.iter().rev().map(|&k| make_key_input(k, true));
    ups.collect()
}

pub fn send_key_sequence(keys: &[String], hold_ms: u64, delay_ms: u64) -> Result<()> {
    if keys.is_empty() {
        bail!("No keys specified");
    }

    for (idx, step) in keys.iter().enumerate() {
        let combo = parse_key_combo(step)?;

        let hold = Duration::from_millis(hold_ms.max(15));
        press_for(&key_downs(&combo), hold, &key_ups(&combo))?;

        if idx + 1 < keys.len() && delay_ms > 0 {
            turns::pause(Duration::from_millis(delay_ms))?;
        }
    }
    Ok(())
}

pub fn send_unicode_text(text: &str, hold_ms: u64, delay_ms: u64) -> Result<usize> {
    let mut count = 0usize;
    let chars: Vec<char> = text.chars().collect();
    for (idx, ch) in chars.iter().enumerate() {
        match ch {
            '\r' => continue,
            '\n' => {
                let k = ScancodeKey {
                    code: 0x1C,
                    extended: false,
                };
                let hold = Duration::from_millis(hold_ms.max(15));
                press_for(&key_downs(&[k]), hold, &key_ups(&[k]))?;
            }
            '\t' => {
                let k = ScancodeKey {
                    code: 0x0F,
                    extended: false,
                };
                let hold = Duration::from_millis(hold_ms.max(15));
                press_for(&key_downs(&[k]), hold, &key_ups(&[k]))?;
            }
            _ => {
                let mut utf16 = [0u16; 2];
                let units = ch.encode_utf16(&mut utf16);
                let downs: Vec<INPUT> = units
                    .iter()
                    .map(|&u| make_unicode_input(u, false))
                    .collect();
                let ups: Vec<INPUT> = units
                    .iter()
                    .rev()
                    .map(|&u| make_unicode_input(u, true))
                    .collect();
                press_for(&downs, Duration::from_millis(hold_ms), &ups)?;
            }
        }
        count += 1;
        if idx + 1 < chars.len() && delay_ms > 0 {
            turns::pause(Duration::from_millis(delay_ms))?;
        }
    }
    Ok(count)
}

pub(crate) fn to_absolute_coords(x: i32, y: i32) -> (i32, i32) {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);

        let nx = (((x - vx) as i64 * 65535) / (vw - 1).max(1) as i64).clamp(0, 65535) as i32;
        let ny = (((y - vy) as i64 * 65535) / (vh - 1).max(1) as i64).clamp(0, 65535) as i32;
        (nx, ny)
    }
}

fn make_mouse_input(dx: i32, dy: i32, mouse_data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: mouse_data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

pub(crate) fn resolve_screen_xy(x: i32, y: i32, relative_rect: Option<RECT>) -> (i32, i32) {
    match relative_rect {
        Some(r) => (r.left + x, r.top + y),
        None => (x, y),
    }
}

/// The `MOUSEEVENTF_*` flag and `mouseData` (`XBUTTON1`/`XBUTTON2` for side
/// buttons, 0 for the rest) for pressing or releasing `button`.
fn button_event(button: MouseButton, down: bool) -> (MOUSE_EVENT_FLAGS, u32) {
    match (button, down) {
        (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
        (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (MouseButton::X1, true) => (MOUSEEVENTF_XDOWN, u32::from(XBUTTON1)),
        (MouseButton::X1, false) => (MOUSEEVENTF_XUP, u32::from(XBUTTON1)),
        (MouseButton::X2, true) => (MOUSEEVENTF_XDOWN, u32::from(XBUTTON2)),
        (MouseButton::X2, false) => (MOUSEEVENTF_XUP, u32::from(XBUTTON2)),
    }
}

fn make_mouse_button_input(
    dx: i32,
    dy: i32,
    button: MouseButton,
    down: bool,
    extra_flags: MOUSE_EVENT_FLAGS,
) -> INPUT {
    let (flag, data) = button_event(button, down);
    make_mouse_input(dx, dy, data, flag | extra_flags)
}

pub fn send_mouse_move(x: i32, y: i32, relative_rect: Option<RECT>) -> Result<(i32, i32)> {
    let (screen_x, screen_y) = resolve_screen_xy(x, y, relative_rect);
    let (ax, ay) = to_absolute_coords(screen_x, screen_y);
    let move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
    press_inputs(&[make_mouse_input(ax, ay, 0, move_flags)])?;
    Ok((screen_x, screen_y))
}

/// Split a relative mouse delta `(dx, dy)` across `steps` without losing
/// remainder counts to integer rounding.
pub(crate) fn split_relative_deltas(dx: i32, dy: i32, steps: u32) -> Vec<(i32, i32)> {
    let steps = steps.max(1);
    let mut out = Vec::with_capacity(steps as usize);
    let mut sent_x = 0i32;
    let mut sent_y = 0i32;
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let target_x = (dx as f64 * t).round() as i32;
        let target_y = (dy as f64 * t).round() as i32;
        out.push((target_x - sent_x, target_y - sent_y));
        sent_x = target_x;
        sent_y = target_y;
    }
    out
}

/// Send relative mouse motion (`MOUSEEVENTF_MOVE` without `MOUSEEVENTF_ABSOLUTE`),
/// used by 3D games and raw-input cameras.
pub fn send_mouse_move_relative(dx: i32, dy: i32, steps: u32, duration_ms: u64) -> Result<()> {
    let chunks = split_relative_deltas(dx, dy, steps);
    let step_delay = if chunks.len() > 1 && duration_ms > 0 {
        duration_ms / (chunks.len() as u64)
    } else {
        0
    };
    for (idx, (sx, sy)) in chunks.iter().enumerate() {
        press_inputs(&[make_mouse_input(*sx, *sy, 0, MOUSEEVENTF_MOVE)])?;
        if idx + 1 < chunks.len() && step_delay > 0 {
            turns::pause(Duration::from_millis(step_delay))?;
        }
    }
    Ok(())
}

pub fn send_mouse_click(
    x: i32,
    y: i32,
    button: MouseButton,
    double: bool,
    relative_rect: Option<RECT>,
    hold_ms: u64,
) -> Result<(i32, i32)> {
    let (screen_x, screen_y) = resolve_screen_xy(x, y, relative_rect);
    let (ax, ay) = to_absolute_coords(screen_x, screen_y);

    let move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
    press_inputs(&[make_mouse_input(ax, ay, 0, move_flags)])?;
    turns::pause(Duration::from_millis(20))?;

    let clicks = if double { 2 } else { 1 };
    for c in 0..clicks {
        press_for(
            &[make_mouse_button_input(ax, ay, button, true, move_flags)],
            Duration::from_millis(hold_ms.max(20)),
            &[make_mouse_button_input(ax, ay, button, false, move_flags)],
        )?;
        if c + 1 < clicks {
            turns::pause(Duration::from_millis(50))?;
        }
    }

    Ok((screen_x, screen_y))
}

pub fn send_mouse_drag(
    (x1, y1): (i32, i32),
    (x2, y2): (i32, i32),
    button: MouseButton,
    steps: u32,
    duration_ms: u64,
    relative_rect: Option<RECT>,
) -> Result<((i32, i32), (i32, i32))> {
    let (sx1, sy1) = resolve_screen_xy(x1, y1, relative_rect);
    let (sx2, sy2) = resolve_screen_xy(x2, y2, relative_rect);
    let (ax1, ay1) = to_absolute_coords(sx1, sy1);
    let move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;

    press_inputs(&[make_mouse_input(ax1, ay1, 0, move_flags)])?;
    turns::pause(Duration::from_millis(20))?;
    press_inputs(&[make_mouse_button_input(ax1, ay1, button, true, move_flags)])?;

    let moved = (|| {
        let steps = steps.max(1);
        let step_delay = (duration_ms / steps as u64).max(5);
        for i in 1..=steps {
            let t = i as f64 / steps as f64;
            let cx = sx1 + ((sx2 - sx1) as f64 * t).round() as i32;
            let cy = sy1 + ((sy2 - sy1) as f64 * t).round() as i32;
            let (acx, acy) = to_absolute_coords(cx, cy);
            press_inputs(&[make_mouse_input(acx, acy, 0, move_flags)])?;
            turns::pause(Duration::from_millis(step_delay))?;
        }
        Ok(())
    })();
    // Also after an error, so the button does not stay down. Then it goes up
    // where the cursor is: the end of the drag was never reached.
    let released = if moved.is_ok() {
        let (ax2, ay2) = to_absolute_coords(sx2, sy2);
        dispatch_inputs(&[make_mouse_button_input(ax2, ay2, button, false, move_flags)])
    } else {
        send_mouse_button(button, false)
    };
    moved.and(released)?;
    Ok(((sx1, sy1), (sx2, sy2)))
}

/// Presses or releases a button where the cursor is.
pub(crate) fn send_mouse_button(button: MouseButton, down: bool) -> Result<()> {
    let input = [make_mouse_button_input(
        0,
        0,
        button,
        down,
        MOUSE_EVENT_FLAGS(0),
    )];
    if down {
        press_inputs(&input)
    } else {
        dispatch_inputs(&input)
    }
}

/// Turns the wheel where the cursor is. One notch is 120 units; touchpads send
/// less.
pub(crate) fn send_mouse_wheel(units: i32, horizontal: bool) -> Result<()> {
    let flag = if horizontal {
        MOUSEEVENTF_HWHEEL
    } else {
        MOUSEEVENTF_WHEEL
    };
    press_inputs(&[make_mouse_input(0, 0, units as u32, flag)])
}

pub fn send_mouse_scroll(
    delta: i32,
    horizontal: bool,
    pos: Option<(i32, i32)>,
    relative_rect: Option<RECT>,
) -> Result<Option<(i32, i32)>> {
    let moved_to = if let Some((x, y)) = pos {
        let xy = send_mouse_move(x, y, relative_rect)?;
        turns::pause(Duration::from_millis(15))?;
        Some(xy)
    } else {
        None
    };

    send_mouse_wheel(delta.saturating_mul(120), horizontal)?;
    Ok(moved_to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        MAPVK_VSC_TO_VK_EX, MapVirtualKeyW, VK_NUMLOCK,
    };

    #[test]
    fn pause_and_num_lock_are_the_keys_they_say() {
        // As Windows reads the scancode that `SendInput` gets.
        let vk = |name: &str| {
            let key = parse_key_token(name).unwrap();
            assert!(!key.extended, "{name}");
            unsafe { MapVirtualKeyW(key.code.into(), MAPVK_VSC_TO_VK_EX) as u16 }
        };
        assert_eq!(vk("pause"), VK_PAUSE.0);
        assert_eq!(vk("numlock"), VK_NUMLOCK.0);
        let pause = make_key_input(parse_key_token("pause").unwrap(), false);
        assert_eq!(unsafe { pause.Anonymous.ki.wVk }, VK_PAUSE);
    }

    #[test]
    fn parses_named_and_hex_scancodes() {
        assert_eq!(
            parse_key_token("Return").unwrap(),
            ScancodeKey {
                code: 0x1C,
                extended: false
            }
        );
        assert_eq!(
            parse_key_token("Down").unwrap(),
            ScancodeKey {
                code: 0x50,
                extended: true
            }
        );
        assert_eq!(
            parse_key_token("F10").unwrap(),
            ScancodeKey {
                code: 0x44,
                extended: false
            }
        );
        assert_eq!(
            parse_key_token("0x1C").unwrap(),
            ScancodeKey {
                code: 0x1C,
                extended: false
            }
        );
        assert!(parse_key_token("NotARealKey").is_err());
    }

    #[test]
    fn parses_numpad_punctuation_extended_and_combos() {
        assert_eq!(
            parse_key_token("Numpad0").unwrap(),
            ScancodeKey {
                code: 0x52,
                extended: false
            }
        );
        assert_eq!(
            parse_key_token("NumpadEnter").unwrap(),
            ScancodeKey {
                code: 0x1C,
                extended: true
            }
        );
        assert_eq!(
            parse_key_token("NumpadDivide").unwrap(),
            ScancodeKey {
                code: 0x35,
                extended: true
            }
        );
        assert_eq!(
            parse_key_token("Num+").unwrap(),
            ScancodeKey {
                code: 0x4E,
                extended: false
            }
        );
        assert_eq!(
            parse_key_token("[").unwrap(),
            ScancodeKey {
                code: 0x1A,
                extended: false
            }
        );
        assert_eq!(
            parse_key_token(";").unwrap(),
            ScancodeKey {
                code: 0x27,
                extended: false
            }
        );
        assert_eq!(
            parse_key_token("`").unwrap(),
            ScancodeKey {
                code: 0x29,
                extended: false
            }
        );
        assert_eq!(
            parse_key_token("F24").unwrap(),
            ScancodeKey {
                code: 0x76,
                extended: false
            }
        );
        assert_eq!(
            parse_key_token("0xE048").unwrap(),
            ScancodeKey {
                code: 0x48,
                extended: true
            }
        );
        assert_eq!(
            parse_key_token("ext:0x35").unwrap(),
            ScancodeKey {
                code: 0x35,
                extended: true
            }
        );
        assert_eq!(
            parse_key_token("sc:0x1C").unwrap(),
            ScancodeKey {
                code: 0x1C,
                extended: false
            }
        );
        assert!(parse_key_token("0x1234").is_err());

        assert_eq!(
            parse_key_combo("Ctrl+Num+").unwrap(),
            vec![
                ScancodeKey {
                    code: 0x1D,
                    extended: false
                },
                ScancodeKey {
                    code: 0x4E,
                    extended: false
                }
            ]
        );
    }

    #[test]
    fn relative_deltas_preserve_exact_totals() {
        for (dx, dy, steps) in [(100, -55, 7), (-3, 1, 5), (0, 0, 1), (17, 19, 4)] {
            let chunks = split_relative_deltas(dx, dy, steps);
            assert_eq!(chunks.len(), steps.max(1) as usize);
            let sum_x: i32 = chunks.iter().map(|c| c.0).sum();
            let sum_y: i32 = chunks.iter().map(|c| c.1).sum();
            assert_eq!((sum_x, sum_y), (dx, dy));
        }
    }

    #[test]
    fn mouse_button_inputs_carry_flags_and_xbutton_data() {
        let move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
        let cases = [
            (MouseButton::Left, true, MOUSEEVENTF_LEFTDOWN, 0u32),
            (MouseButton::Left, false, MOUSEEVENTF_LEFTUP, 0),
            (MouseButton::Right, true, MOUSEEVENTF_RIGHTDOWN, 0),
            (MouseButton::Right, false, MOUSEEVENTF_RIGHTUP, 0),
            (MouseButton::Middle, true, MOUSEEVENTF_MIDDLEDOWN, 0),
            (MouseButton::Middle, false, MOUSEEVENTF_MIDDLEUP, 0),
            (
                MouseButton::X1,
                true,
                MOUSEEVENTF_XDOWN,
                u32::from(XBUTTON1),
            ),
            (MouseButton::X1, false, MOUSEEVENTF_XUP, u32::from(XBUTTON1)),
            (
                MouseButton::X2,
                true,
                MOUSEEVENTF_XDOWN,
                u32::from(XBUTTON2),
            ),
            (MouseButton::X2, false, MOUSEEVENTF_XUP, u32::from(XBUTTON2)),
        ];
        for (button, down, expected_flag, expected_data) in cases {
            let plain = make_mouse_button_input(0, 0, button, down, MOUSE_EVENT_FLAGS(0));
            assert_eq!(plain.r#type, INPUT_MOUSE);
            let mi = unsafe { plain.Anonymous.mi };
            assert_eq!(mi.dwFlags, expected_flag);
            assert_eq!(mi.mouseData, expected_data);
            assert_eq!((mi.dx, mi.dy), (0, 0));

            let moved = make_mouse_button_input(1234, 5678, button, down, move_flags);
            let mi = unsafe { moved.Anonymous.mi };
            assert_eq!(mi.dwFlags, expected_flag | move_flags);
            assert_eq!(mi.mouseData, expected_data);
            assert_eq!((mi.dx, mi.dy), (1234, 5678));
        }
    }
}
