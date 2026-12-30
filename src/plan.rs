//! A short plan of input and waits (`vink act`, `vink_act`), sent to the
//! agent as one `batch` request.

use anyhow::{Result, bail};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::failure::Details;
use crate::ops::ResolvedTarget;
use crate::protocol::{
    AgentRequest, ErrorCode, GamepadStep, LogsFrom, MouseButton, VisualCondition,
};
use crate::uia::UiAction;

/// Which pixels x/y refer to.
#[derive(Deserialize, Default, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum CoordSpace {
    /// The target's window (client area with client_area), in real pixels.
    #[default]
    Window,
    /// The last vink_screenshot of the same target, which may be downscaled.
    Image,
}

/// Where x/y of a step point: a frame or the window.
#[derive(Deserialize, Default, Clone, Debug)]
pub struct Coords {
    #[serde(default)]
    pub coord_space: CoordSpace,
    pub frame_id: Option<String>,
}

/// What each kind of step takes, next to `do`.
const TAKES: &[(&str, &[&str])] = &[
    (
        "click",
        &["x", "y", "button", "double", "coord_space", "frame_id"],
    ),
    ("move", &["x", "y", "coord_space", "frame_id"]),
    (
        "drag",
        &["x1", "y1", "x2", "y2", "button", "coord_space", "frame_id"],
    ),
    (
        "scroll",
        &["delta", "x", "y", "horizontal", "coord_space", "frame_id"],
    ),
    ("key", &["keys"]),
    ("type", &["text"]),
    ("paste", &["text"]),
    ("focus", &[]),
    ("ui", &["name", "control_type", "action", "value", "exact"]),
    ("wait", &["until", "quiet_ms", "threshold", "timeout_ms"]),
    ("wait_window", &["gone", "timeout_ms"]),
    ("wait_log", &["contains", "since", "timeout_ms"]),
    ("sleep", &["ms"]),
    ("key_down", &["keys", "lease_ms"]),
    ("key_up", &["keys"]),
    ("mouse_move_relative", &["dx", "dy", "steps", "duration_ms"]),
    (
        "gamepad",
        &[
            "buttons",
            "lx",
            "ly",
            "rx",
            "ry",
            "lt",
            "rt",
            "hold_ms",
            "delay_ms",
            "slot",
            "hold",
            "lease_ms",
            "reset",
            "disconnect",
        ],
    ),
];

impl<'de> Deserialize<'de> for Step {
    /// Refuses what the kind of step does not read: a `hold_ms` that a click
    /// ignores would not hold anything.
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let value = Value::deserialize(d)?;
        let kind = value["do"].as_str().unwrap_or_default();
        if let Some((_, takes)) = TAKES.iter().find(|(name, _)| *name == kind)
            && let Some(fields) = value.as_object()
        {
            let mut fields = fields.clone();
            fields.retain(|name, _| name != "do");
            crate::known::check(&format!("The step {kind}"), &fields, takes)
                .map_err(D::Error::custom)?;
        }
        Step::deserialize(value).map_err(D::Error::custom)
    }
}

/// One step of a plan. Every step acts on the plan's target window.
#[derive(Deserialize, Clone, Debug)]
#[serde(tag = "do", rename_all = "snake_case", remote = "Self")]
pub enum Step {
    Click {
        x: i32,
        y: i32,
        #[serde(default)]
        button: MouseButton,
        double: Option<bool>,
        #[serde(flatten)]
        coords: Coords,
    },
    Move {
        x: i32,
        y: i32,
        #[serde(flatten)]
        coords: Coords,
    },
    Drag {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        #[serde(default)]
        button: MouseButton,
        #[serde(flatten)]
        coords: Coords,
    },
    Scroll {
        delta: i32,
        x: Option<i32>,
        y: Option<i32>,
        horizontal: Option<bool>,
        #[serde(flatten)]
        coords: Coords,
    },
    Key {
        keys: Vec<String>,
    },
    Type {
        text: String,
    },
    /// Copies the text and presses Ctrl+V: long text in one step.
    Paste {
        text: String,
    },
    Focus,
    /// Acts on a UI Automation control by name or type.
    Ui {
        name: Option<String>,
        control_type: Option<String>,
        #[serde(default)]
        action: UiAction,
        value: Option<String>,
        exact: Option<bool>,
    },
    /// Waits until the window settles, changes or shows something.
    Wait {
        until: VisualCondition,
        quiet_ms: Option<u64>,
        threshold: Option<f64>,
        timeout_ms: Option<u64>,
    },
    /// Waits until the target window appears, or is gone.
    WaitWindow {
        gone: Option<bool>,
        timeout_ms: Option<u64>,
    },
    /// Waits until the target's run writes a line with this text.
    WaitLog {
        contains: String,
        #[serde(default)]
        since: LogsFrom,
        timeout_ms: Option<u64>,
    },
    /// Does nothing for a while. Prefer a wait for what should happen.
    Sleep {
        ms: u64,
    },
    /// Press and hold keys with a lease (default 5000 ms).
    KeyDown {
        keys: Vec<String>,
        lease_ms: Option<u64>,
    },
    /// Release held keys (omit or empty to release all).
    KeyUp {
        #[serde(default)]
        keys: Vec<String>,
    },
    /// Relative mouse movement (`MOUSEEVENTF_MOVE` without `ABSOLUTE`).
    MouseMoveRelative {
        dx: i32,
        dy: i32,
        steps: Option<u32>,
        duration_ms: Option<u64>,
    },
    /// Virtual XInput gamepad state, tap, hold, reset, or disconnect.
    Gamepad {
        #[serde(default)]
        buttons: Vec<String>,
        lx: Option<f32>,
        ly: Option<f32>,
        rx: Option<f32>,
        ry: Option<f32>,
        lt: Option<f32>,
        rt: Option<f32>,
        hold_ms: Option<u64>,
        delay_ms: Option<u64>,
        slot: Option<u8>,
        hold: Option<bool>,
        lease_ms: Option<u64>,
        reset: Option<bool>,
        disconnect: Option<bool>,
    },
}

/// The agent requests for `steps` on target `t`, and for each request the
/// index of the step it came from (a paste is two requests).
/// `frame` turns a step's coordinates into the frame id they refer to.
pub fn requests(
    t: &ResolvedTarget,
    steps: Vec<Step>,
    frame: &dyn Fn(&Coords) -> Result<Option<String>>,
) -> Result<(Vec<AgentRequest>, Vec<usize>)> {
    if steps.is_empty() {
        bail!("The plan has no steps");
    }
    let (mut reqs, mut origin) = (Vec::new(), Vec::new());
    let mut in_front = false;
    for (i, step) in steps.into_iter().enumerate() {
        check_reach(t, i, &step, in_front)?;
        in_front |= matches!(step, Step::Focus | Step::Ui { .. } | Step::Click { .. });
        let mut push = |r: AgentRequest| {
            reqs.push(r);
            origin.push(i);
        };
        match step {
            Step::Click {
                x,
                y,
                button,
                double,
                coords,
            } => push(AgentRequest::Click {
                x,
                y,
                button,
                double: double.unwrap_or(false),
                relative_to_process: t.process.clone(),
                relative_to_hwnd: t.hwnd,
                run_id: t.run_id.clone(),
                client_area: t.client_area,
                hold_ms: 60,
                frame_id: frame(&coords)?,
            }),
            Step::Move { x, y, coords } => push(AgentRequest::MouseMove {
                x,
                y,
                relative_to_process: t.process.clone(),
                relative_to_hwnd: t.hwnd,
                run_id: t.run_id.clone(),
                client_area: t.client_area,
                frame_id: frame(&coords)?,
            }),
            Step::Drag {
                x1,
                y1,
                x2,
                y2,
                button,
                coords,
            } => push(AgentRequest::Drag {
                x1,
                y1,
                x2,
                y2,
                button,
                steps: 15,
                duration_ms: 250,
                relative_to_process: t.process.clone(),
                relative_to_hwnd: t.hwnd,
                run_id: t.run_id.clone(),
                client_area: t.client_area,
                frame_id: frame(&coords)?,
            }),
            Step::Scroll {
                delta,
                x,
                y,
                horizontal,
                coords,
            } => push(AgentRequest::Scroll {
                delta,
                horizontal: horizontal.unwrap_or(false),
                x,
                y,
                relative_to_process: t.process.clone(),
                relative_to_hwnd: t.hwnd,
                run_id: t.run_id.clone(),
                client_area: t.client_area,
                frame_id: frame(&coords)?,
            }),
            Step::Key { keys } => {
                if keys.is_empty() {
                    bail!("Step {i}: key needs at least one key name");
                }
                push(AgentRequest::Key {
                    keys,
                    hold_ms: 80,
                    delay_ms: 80,
                    focus_process: t.process.clone(),
                    run_id: t.run_id.clone(),
                    frame_id: None,
                })
            }
            Step::Type { text } => push(AgentRequest::TypeText {
                text,
                hold_ms: 20,
                delay_ms: 25,
                focus_process: t.process.clone(),
                run_id: t.run_id.clone(),
                frame_id: None,
            }),
            Step::Paste { text } => {
                push(AgentRequest::ClipboardSet {
                    text: Some(text),
                    image: false,
                });
                push(AgentRequest::Key {
                    keys: vec!["Ctrl+V".into()],
                    hold_ms: 60,
                    delay_ms: 60,
                    focus_process: t.process.clone(),
                    run_id: t.run_id.clone(),
                    frame_id: None,
                })
            }
            Step::Focus => push(AgentRequest::Focus {
                hwnd: t.hwnd,
                process_name: t.process.clone(),
                title_contains: t.title.clone(),
                run_id: t.run_id.clone(),
            }),
            Step::Ui {
                name,
                control_type,
                action,
                value,
                exact,
            } => push(AgentRequest::UiAct {
                hwnd: t.hwnd,
                process_name: t.process.clone(),
                title_contains: t.title.clone(),
                run_id: t.run_id.clone(),
                name,
                control_type,
                exact: exact.unwrap_or(false),
                action,
                value,
            }),
            Step::Wait {
                until,
                quiet_ms,
                threshold,
                timeout_ms,
            } => push(AgentRequest::WaitVisual {
                hwnd: t.hwnd,
                process_name: t.process.clone(),
                title_contains: t.title.clone(),
                run_id: t.run_id.clone(),
                condition: until,
                quiet_ms: quiet_ms.unwrap_or(500),
                threshold,
                timeout_ms: timeout_ms.unwrap_or(10_000),
            }),
            Step::WaitWindow { gone, timeout_ms } => {
                if t.process.is_none() && t.title.is_none() && t.run_id.is_none() {
                    bail!("Step {i}: wait_window needs a target process, title, or run");
                }
                push(AgentRequest::WaitWindow {
                    process_name: t.process.clone(),
                    title_contains: t.title.clone(),
                    run_id: t.run_id.clone(),
                    gone: gone.unwrap_or(false),
                    timeout_ms: timeout_ms.unwrap_or(15_000),
                })
            }
            Step::WaitLog {
                contains,
                since,
                timeout_ms,
            } => {
                let Some(run_id) = t.run_id.clone() else {
                    bail!(
                        "Step {i}: wait_log reads what a run writes. Pass run_id, or the profile of an app that `vink run` launched."
                    );
                };
                if contains.is_empty() {
                    bail!("Step {i}: wait_log needs the text to look for in contains");
                }
                push(AgentRequest::WaitLog {
                    run_id,
                    contains,
                    since,
                    timeout_ms: timeout_ms.unwrap_or(15_000),
                })
            }
            Step::Sleep { ms } => push(AgentRequest::Pause { ms }),
            Step::KeyDown { keys, lease_ms } => {
                if keys.is_empty() {
                    bail!("Step {i}: key_down needs at least one key name");
                }
                push(AgentRequest::KeyDown {
                    keys,
                    lease_ms: lease_ms.unwrap_or(crate::keys::DEFAULT_LEASE_MS),
                    focus_process: t.process.clone(),
                    run_id: t.run_id.clone(),
                    frame_id: None,
                    release_on_disconnect: false,
                })
            }
            Step::KeyUp { keys } => push(AgentRequest::KeyUp {
                keys,
                focus_process: t.process.clone(),
                run_id: t.run_id.clone(),
            }),
            Step::MouseMoveRelative {
                dx,
                dy,
                steps,
                duration_ms,
            } => push(AgentRequest::MouseMoveRelative {
                dx,
                dy,
                steps: steps.unwrap_or(1),
                duration_ms: duration_ms.unwrap_or(0),
                focus_process: t.process.clone(),
                run_id: t.run_id.clone(),
                frame_id: None,
            }),
            Step::Gamepad {
                buttons,
                lx,
                ly,
                rx,
                ry,
                lt,
                rt,
                hold_ms,
                delay_ms,
                slot,
                hold,
                lease_ms,
                reset,
                disconnect,
            } => {
                let is_reset = reset.unwrap_or(false);
                let is_disconnect = disconnect.unwrap_or(false);
                let steps = if is_reset || is_disconnect {
                    Vec::new()
                } else {
                    vec![GamepadStep {
                        buttons,
                        lx,
                        ly,
                        rx,
                        ry,
                        lt,
                        rt,
                        hold_ms: hold_ms.unwrap_or(100),
                        delay_ms: delay_ms.unwrap_or(60),
                    }]
                };
                push(AgentRequest::Gamepad {
                    pid: None,
                    process_name: t.process.clone(),
                    title_contains: t.title.clone(),
                    hwnd: t.hwnd,
                    run_id: t.run_id.clone(),
                    slot: slot.unwrap_or(0),
                    steps,
                    hold: hold.unwrap_or(false),
                    lease_ms: lease_ms.unwrap_or(crate::keys::DEFAULT_LEASE_MS),
                    reset: is_reset,
                    disconnect: is_disconnect,
                    release_on_disconnect: false,
                })
            }
        }
    }
    Ok((reqs, origin))
}

/// The agent finds the window of a click by process, window or run, and that
/// of a key by process or run. A step whose target says less would act
/// somewhere else than on the window the plan names.
fn check_reach(t: &ResolvedTarget, i: usize, step: &Step, in_front: bool) -> Result<()> {
    if t.process.is_some() || t.run_id.is_some() || (t.hwnd.is_none() && t.title.is_none()) {
        return Ok(());
    }
    match step {
        Step::Click { coords, .. }
        | Step::Move { coords, .. }
        | Step::Drag { coords, .. }
        | Step::Scroll { coords, .. }
            if t.hwnd.is_none()
                && coords.frame_id.is_none()
                && !matches!(coords.coord_space, CoordSpace::Image) =>
        {
            bail!(
                "Step {i}: a title does not say where to click, move or scroll. Pass process, hwnd or run_id, or the frame_id of a screenshot."
            )
        }
        Step::Key { .. }
        | Step::Type { .. }
        | Step::Paste { .. }
        | Step::KeyDown { .. }
        | Step::MouseMoveRelative { .. }
            if !in_front =>
        {
            bail!(
                "Step {i}: it goes to the window in front, which may be another one. Put a focus step before it, or pass process or run_id."
            )
        }
        _ => Ok(()),
    }
}

/// Runs `steps` as one batch and reports each step in the plan's numbering.
pub fn run(
    t: &ResolvedTarget,
    steps: Vec<Step>,
    stop_on_error: bool,
    frame: &dyn Fn(&Coords) -> Result<Option<String>>,
) -> Result<serde_json::Value> {
    let (steps, origin) = requests(t, steps, frame)?;
    if steps
        .iter()
        .any(|s| matches!(s, AgentRequest::WaitLog { .. } | AgentRequest::Pause { .. }))
    {
        crate::client::require(t.port, "log_waits")?;
    }
    let req = AgentRequest::Batch {
        steps,
        stop_on_error,
    };
    let mut data = crate::agent::send_request(t.port, &req)?.into_data()?;
    if let Some(results) = data["steps"].as_array_mut() {
        for (r, i) in results.iter_mut().zip(&origin) {
            r["step"] = (*i).into();
        }
    }
    if let Some(failed) = data["failed_step"].as_u64() {
        data["failed_step"] = origin.get(failed as usize).copied().into();
    }
    data["completed"] = data["steps"]
        .as_array()
        .map(|r| completed_steps(r, &origin))
        .into();
    Ok(data)
}

/// What a program gets of the first step that failed in what [`run`] gives.
pub fn failure(data: &serde_json::Value) -> Option<Details> {
    let failed = data["steps"]
        .as_array()?
        .iter()
        .find(|r| r["ok"] == false)?;
    let code = match failed["code"].as_str() {
        Some(code) => code.to_string(),
        // Its wait ended with an answer: not yet.
        None if failed["data"]["met"] == false => ErrorCode::Timeout.name(),
        None => return None,
    };
    Some(Details {
        code,
        ..Details::default()
    })
}

/// Plan steps whose requests all succeeded.
fn completed_steps(results: &[serde_json::Value], origin: &[usize]) -> usize {
    let mut done = std::collections::BTreeMap::<usize, bool>::new();
    for (r, &i) in results.iter().zip(origin) {
        let ok = r["ok"].as_bool() == Some(true);
        done.entry(i).and_modify(|d| *d &= ok).or_insert(ok);
    }
    // A step whose second request never ran is not complete.
    let ran = results.len();
    done.retain(|&i, _| {
        origin
            .iter()
            .rposition(|&o| o == i)
            .is_some_and(|last| last < ran)
    });
    done.values().filter(|&&d| d).count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_step_does_not_act_on_another_window_than_the_one_named() {
        let plan = |title: bool, hwnd: bool, steps: serde_json::Value| {
            let t = ResolvedTarget {
                run_id: None,
                process: None,
                title: title.then(|| "Notes".to_string()),
                hwnd: hwnd.then_some(7),
                ..target()
            };
            let steps = serde_json::from_value(steps).unwrap();
            requests(&t, steps, &|c| Ok(c.frame_id.clone())).is_ok()
        };
        let click = json!({ "do": "click", "x": 1, "y": 1 });
        let on_frame = json!({ "do": "click", "x": 1, "y": 1, "frame_id": "f" });
        let key = json!({ "do": "key", "keys": ["A"] });
        let focus = json!({ "do": "focus" });
        for (title, hwnd, steps, works) in [
            (true, false, json!([click]), false),
            (true, false, json!([focus, click]), false),
            (true, false, json!([on_frame]), true),
            (false, true, json!([click, key]), true),
            (true, false, json!([key]), false),
            (false, true, json!([key]), false),
            (true, false, json!([focus, key]), true),
            (
                true,
                false,
                json!([{ "do": "wait", "until": "stable" }]),
                true,
            ),
            // Nothing was named: the screen, and the window in front.
            (false, false, json!([click, key]), true),
        ] {
            assert_eq!(
                plan(title, hwnd, steps.clone()),
                works,
                "{title} {hwnd} {steps}"
            );
        }
    }

    fn target() -> ResolvedTarget {
        ResolvedTarget {
            port: 1,
            run_id: Some("r1-2".into()),
            process: Some("notepad.exe".into()),
            title: None,
            hwnd: None,
            client_area: true,
            profile: None,
        }
    }

    fn no_frame(c: &Coords) -> Result<Option<String>> {
        Ok(c.frame_id.clone())
    }

    #[test]
    fn steps_become_requests_on_the_target() {
        let steps: Vec<Step> = serde_json::from_value(json!([
            { "do": "focus" },
            { "do": "click", "x": 10, "y": 20, "frame_id": "1-2" },
            { "do": "wait", "until": "changed" },
            { "do": "paste", "text": "hola" },
            { "do": "key", "keys": ["Return"] },
            { "do": "key_down", "keys": ["W"], "lease_ms": 1500 },
            { "do": "mouse_move_relative", "dx": -40, "dy": 15, "steps": 3, "duration_ms": 30 },
            { "do": "key_up", "keys": ["W"] },
            { "do": "gamepad", "buttons": ["a"], "lx": 1.0, "rt": 0.5, "hold_ms": 120 },
        ]))
        .unwrap();
        let (reqs, origin) = requests(&target(), steps, &no_frame).unwrap();
        let ops: Vec<String> = reqs.iter().map(crate::dispatch::op_name).collect();
        assert_eq!(
            ops,
            [
                "focus",
                "click",
                "wait_visual",
                "clipboard_set",
                "key",
                "key",
                "key_down",
                "mouse_move_relative",
                "key_up",
                "gamepad"
            ]
        );
        assert_eq!(origin, [0, 1, 2, 3, 3, 4, 5, 6, 7, 8]);
        match &reqs[1] {
            AgentRequest::Click {
                relative_to_process,
                run_id,
                client_area,
                frame_id,
                ..
            } => {
                assert_eq!(relative_to_process.as_deref(), Some("notepad.exe"));
                assert_eq!(run_id.as_deref(), Some("r1-2"));
                assert!(*client_area);
                assert_eq!(frame_id.as_deref(), Some("1-2"));
            }
            other => panic!("{other:?}"),
        }
        match &reqs[5] {
            AgentRequest::Key { run_id, .. } => assert_eq!(run_id.as_deref(), Some("r1-2")),
            other => panic!("{other:?}"),
        }
        match &reqs[9] {
            AgentRequest::Gamepad { run_id, .. } => assert_eq!(run_id.as_deref(), Some("r1-2")),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_step_refuses_what_its_kind_does_not_read() {
        let schema = crate::mcp::tools::find("vink_act").unwrap().definition();
        let props = &schema["inputSchema"]["properties"]["steps"]["items"]["properties"];
        let kinds: Vec<&str> = props["do"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| k.as_str().unwrap())
            .collect();
        assert_eq!(kinds, TAKES.iter().map(|(k, _)| *k).collect::<Vec<_>>());
        let parse = |step: Value| serde_json::from_value::<Step>(step);
        for (kind, takes) in TAKES {
            let sample = |name: &str| match &props[name] {
                p if p["enum"].is_array() => p["enum"][0].clone(),
                p if p["type"] == "string" => json!("x"),
                p if p["type"] == "array" => json!(["x"]),
                p if p["type"] == "boolean" => json!(true),
                _ => json!(1),
            };
            let mut step = json!({ "do": kind });
            for name in *takes {
                step[name] = sample(name);
            }
            parse(step.clone()).unwrap_or_else(|e| panic!("{kind}: {e}"));
            for name in props.as_object().unwrap().keys().filter(|n| *n != "do") {
                let mut step = step.clone();
                step[name] = json!({ "of": "no type" });
                let why = parse(step).unwrap_err().to_string();
                // What it takes, it reads: the wrong type is what fails then.
                let refused = why.contains(&format!("does not take `{name}`"));
                assert_eq!(
                    refused,
                    !takes.contains(&name.as_str()),
                    "{kind}.{name}: {why}"
                );
            }
        }
        let why = parse(json!({ "do": "click", "x": 1, "y": 1, "hold_ms": 500 })).unwrap_err();
        assert!(
            why.to_string()
                .contains("The step click does not take `hold_ms`")
        );
    }

    #[test]
    fn empty_and_bad_plans_are_refused() {
        assert!(requests(&target(), vec![], &no_frame).is_err());
        let steps = vec![Step::Key { keys: vec![] }];
        assert!(requests(&target(), steps, &no_frame).is_err());
        assert!(serde_json::from_value::<Step>(json!({ "do": "fly" })).is_err());
    }

    #[test]
    fn click_and_drag_steps_accept_x_buttons() {
        let steps: Vec<Step> = serde_json::from_value(json!([
            { "do": "click", "x": 10, "y": 20, "button": "x1", "double": true },
            { "do": "drag", "x1": 1, "y1": 2, "x2": 3, "y2": 4, "button": "x2" },
            { "do": "drag", "x1": 5, "y1": 6, "x2": 7, "y2": 8 },
        ]))
        .unwrap();
        let (reqs, _) = requests(&target(), steps, &no_frame).unwrap();
        assert!(matches!(
            reqs[0],
            AgentRequest::Click {
                button: MouseButton::X1,
                double: true,
                ..
            }
        ));
        assert!(matches!(
            reqs[1],
            AgentRequest::Drag {
                button: MouseButton::X2,
                ..
            }
        ));
        assert!(matches!(
            reqs[2],
            AgentRequest::Drag {
                button: MouseButton::Left,
                ..
            }
        ));
    }

    #[test]
    fn completed_counts_plan_steps() {
        let ok = json!({ "ok": true });
        let bad = json!({ "ok": false });
        // Step 1 (a paste) failed at its key press.
        let results = [ok.clone(), ok.clone(), bad.clone()];
        assert_eq!(completed_steps(&results, &[0, 1, 1, 2]), 1);
        // Step 1 stopped after its first request.
        assert_eq!(completed_steps(&[ok.clone(), bad], &[0, 1, 1]), 1);
        assert_eq!(
            completed_steps(&[ok.clone(), ok.clone(), ok], &[0, 1, 1]),
            2
        );
    }
}
