use std::thread;
use std::time::Duration;

use anyhow::{Result, bail};
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE,
    MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL,
    MOUSEINPUT, SendInput,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::protocol::MouseButton;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScancodeKey {
    pub code: u16,
    pub extended: bool,
}

pub(crate) fn parse_key_token(token: &str) -> Result<ScancodeKey> {
    let t = token.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        let code = u16::from_str_radix(hex, 16)
            .map_err(|_| anyhow::anyhow!("Invalid hex scancode: {token}"))?;
        return Ok(ScancodeKey {
            code,
            extended: false,
        });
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
        "equal" | "=" => (0x0D, false),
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
        "shift" | "lshift" => (0x2A, false),
        "z" => (0x2C, false),
        "x" => (0x2D, false),
        "c" => (0x2E, false),
        "v" => (0x2F, false),
        "b" => (0x30, false),
        "n" => (0x31, false),
        "m" => (0x32, false),
        "rshift" => (0x36, false),
        "alt" | "lalt" => (0x38, false),
        "ralt" => (0x38, true),
        "space" | " " => (0x39, false),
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
        "f11" => (0x57, false),
        "f12" => (0x58, false),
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
        _ => bail!(
            "Unknown key name '{token}'. Use names like Return, Escape, Space, Up, Down, Left, Right, A-Z, 0-9, F1-F12, combos like Alt+Return, or hex scancode like 0x1C."
        ),
    };

    Ok(ScancodeKey {
        code: key.0,
        extended: key.1,
    })
}

fn make_key_input(key: ScancodeKey, key_up: bool) -> INPUT {
    let mut flags = KEYEVENTF_SCANCODE;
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
                wVk: Default::default(),
                wScan: key.code,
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

fn dispatch_inputs(inputs: &[INPUT]) -> Result<()> {
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        let err = windows::core::Error::from_thread();
        bail!(
            "SendInput delivered {sent}/{} events (error: {err}). Check that the Child Session desktop is active and unlocked.",
            inputs.len()
        );
    }
    Ok(())
}

pub fn send_key_sequence(keys: &[String], hold_ms: u64, delay_ms: u64) -> Result<()> {
    if keys.is_empty() {
        bail!("No keys specified");
    }

    for (idx, step) in keys.iter().enumerate() {
        let combo: Vec<ScancodeKey> = step
            .split('+')
            .map(parse_key_token)
            .collect::<Result<Vec<_>>>()?;

        let downs: Vec<INPUT> = combo.iter().map(|&k| make_key_input(k, false)).collect();
        dispatch_inputs(&downs)?;

        thread::sleep(Duration::from_millis(hold_ms.max(15)));

        let ups: Vec<INPUT> = combo
            .iter()
            .rev()
            .map(|&k| make_key_input(k, true))
            .collect();
        dispatch_inputs(&ups)?;

        if idx + 1 < keys.len() && delay_ms > 0 {
            thread::sleep(Duration::from_millis(delay_ms));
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
                dispatch_inputs(&[make_key_input(k, false)])?;
                thread::sleep(Duration::from_millis(hold_ms.max(15)));
                dispatch_inputs(&[make_key_input(k, true)])?;
            }
            '\t' => {
                let k = ScancodeKey {
                    code: 0x0F,
                    extended: false,
                };
                dispatch_inputs(&[make_key_input(k, false)])?;
                thread::sleep(Duration::from_millis(hold_ms.max(15)));
                dispatch_inputs(&[make_key_input(k, true)])?;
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
                dispatch_inputs(&downs)?;
                if hold_ms > 0 {
                    thread::sleep(Duration::from_millis(hold_ms));
                }
                dispatch_inputs(&ups)?;
            }
        }
        count += 1;
        if idx + 1 < chars.len() && delay_ms > 0 {
            thread::sleep(Duration::from_millis(delay_ms));
        }
    }
    Ok(count)
}

fn to_absolute_coords(x: i32, y: i32) -> (i32, i32) {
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

fn resolve_screen_xy(x: i32, y: i32, relative_rect: Option<RECT>) -> (i32, i32) {
    match relative_rect {
        Some(r) => (r.left + x, r.top + y),
        None => (x, y),
    }
}

fn button_flags(button: MouseButton) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS) {
    match button {
        MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
    }
}

pub fn send_mouse_move(x: i32, y: i32, relative_rect: Option<RECT>) -> Result<(i32, i32)> {
    let (screen_x, screen_y) = resolve_screen_xy(x, y, relative_rect);
    let (ax, ay) = to_absolute_coords(screen_x, screen_y);
    let move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
    dispatch_inputs(&[make_mouse_input(ax, ay, 0, move_flags)])?;
    Ok((screen_x, screen_y))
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
    let (down_flag, up_flag) = button_flags(button);

    let move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
    dispatch_inputs(&[make_mouse_input(ax, ay, 0, move_flags)])?;
    thread::sleep(Duration::from_millis(20));

    let clicks = if double { 2 } else { 1 };
    for c in 0..clicks {
        dispatch_inputs(&[make_mouse_input(ax, ay, 0, down_flag | move_flags)])?;
        thread::sleep(Duration::from_millis(hold_ms.max(20)));
        dispatch_inputs(&[make_mouse_input(ax, ay, 0, up_flag | move_flags)])?;
        if c + 1 < clicks {
            thread::sleep(Duration::from_millis(50));
        }
    }

    Ok((screen_x, screen_y))
}

pub fn send_mouse_drag(
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    button: MouseButton,
    steps: u32,
    duration_ms: u64,
    relative_rect: Option<RECT>,
) -> Result<((i32, i32), (i32, i32))> {
    let (sx1, sy1) = resolve_screen_xy(x1, y1, relative_rect);
    let (sx2, sy2) = resolve_screen_xy(x2, y2, relative_rect);
    let (ax1, ay1) = to_absolute_coords(sx1, sy1);
    let (down_flag, up_flag) = button_flags(button);
    let move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;

    dispatch_inputs(&[make_mouse_input(ax1, ay1, 0, move_flags)])?;
    thread::sleep(Duration::from_millis(20));
    dispatch_inputs(&[make_mouse_input(ax1, ay1, 0, down_flag | move_flags)])?;

    let steps = steps.max(1);
    let step_delay = (duration_ms / steps as u64).max(5);
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let cx = sx1 + ((sx2 - sx1) as f64 * t).round() as i32;
        let cy = sy1 + ((sy2 - sy1) as f64 * t).round() as i32;
        let (acx, acy) = to_absolute_coords(cx, cy);
        dispatch_inputs(&[make_mouse_input(acx, acy, 0, move_flags)])?;
        thread::sleep(Duration::from_millis(step_delay));
    }

    let (ax2, ay2) = to_absolute_coords(sx2, sy2);
    dispatch_inputs(&[make_mouse_input(ax2, ay2, 0, up_flag | move_flags)])?;
    Ok(((sx1, sy1), (sx2, sy2)))
}

pub fn send_mouse_scroll(
    delta: i32,
    horizontal: bool,
    pos: Option<(i32, i32)>,
    relative_rect: Option<RECT>,
) -> Result<Option<(i32, i32)>> {
    let moved_to = if let Some((x, y)) = pos {
        let xy = send_mouse_move(x, y, relative_rect)?;
        thread::sleep(Duration::from_millis(15));
        Some(xy)
    } else {
        None
    };

    let flag = if horizontal {
        MOUSEEVENTF_HWHEEL
    } else {
        MOUSEEVENTF_WHEEL
    };
    let wheel_units = (delta.saturating_mul(120)) as i32 as u32;
    dispatch_inputs(&[make_mouse_input(0, 0, wheel_units, flag)])?;
    Ok(moved_to)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
