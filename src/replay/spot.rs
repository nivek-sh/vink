//! What is in a window, and where: a control, a text that OCR reads, or a
//! picture. Checks ask whether it is there ([`look_for`]), and the steps of a
//! scenario where to click it ([`find`]).

use std::path::Path;

use serde::Deserialize;

use super::Session;
use crate::imagediff::{self, DiffOptions};
use crate::ocr::{self, Bounds};
use crate::protocol::{AgentRequest, AgentResponse};
use crate::recorder::{Control, Expect};

/// As many controls as a window can have before vink stops reading them.
const MAX_NODES: usize = 5_000;

/// A control in a `ui_tree` answer.
#[derive(Debug, Clone, Deserialize)]
pub struct Node {
    pub depth: u32,
    #[serde(flatten)]
    pub control: Control,
    /// Its bounds and center, in pixels of the client area.
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    #[serde(default)]
    pub width: i32,
    #[serde(default)]
    pub height: i32,
    pub center_x: i32,
    pub center_y: i32,
    pub enabled: bool,
}

impl Node {
    pub fn has(&self, (x, y): (i32, i32)) -> bool {
        (self.x..self.x + self.width).contains(&x) && (self.y..self.y + self.height).contains(&y)
    }

    pub fn area(&self) -> i64 {
        i64::from(self.width) * i64::from(self.height)
    }
}

/// The controls of a window that a name and type match, in the order in which
/// `ui_act` looks for them.
pub fn controls(
    s: &mut dyn Session,
    port: u16,
    hwnd: isize,
    name: Option<&str>,
    control_type: Option<&str>,
    exact: bool,
) -> Result<Vec<Node>, String> {
    let req = AgentRequest::UiTree {
        hwnd: Some(hwnd),
        process_name: None,
        title_contains: None,
        run_id: None,
        name: name.map(str::to_string),
        control_type: control_type.map(str::to_string),
        max_depth: 64,
        max_nodes: MAX_NODES,
    };
    let data = match s.send(port, &req) {
        Ok(AgentResponse::Ok { data }) => data,
        Ok(AgentResponse::Error { message, .. }) => return Err(message),
        Err(e) => return Err(format!("{e:#}")),
    };
    let nodes: Vec<Node> = serde_json::from_value(data["nodes"].clone())
        .map_err(|e| format!("an answer vink cannot read: {e}"))?;
    Ok(nodes
        .into_iter()
        // The window itself is not one of its controls.
        .filter(|n| n.depth > 0)
        .filter(|n| !exact || name.is_none_or(|w| n.control.name.eq_ignore_ascii_case(w)))
        .collect())
}

/// Whether `now` is the recorded control. An automation id settles it;
/// without one, the names must match.
pub fn same_control(was: &Control, now: &Control) -> bool {
    was.control_type == now.control_type
        && if was.automation_id.is_empty() {
            was.name == now.name
        } else {
            was.automation_id == now.automation_id
        }
}

pub fn control_text(c: &Control) -> String {
    format!("the {} {:?}", c.control_type, c.name)
}

fn read(
    s: &mut dyn Session,
    port: u16,
    hwnd: isize,
    lang: Option<&str>,
) -> Result<ocr::OcrOutput, String> {
    s.text(port, hwnd, lang).map_err(|e| format!("{e:#}"))
}

/// Looks once whether `on` holds for a window; `Err` says what is there.
pub fn look_for(
    s: &mut dyn Session,
    port: u16,
    hwnd: isize,
    on: &Expect,
    folder: &Path,
) -> Result<(), String> {
    let text = |e: anyhow::Error| format!("{e:#}");
    match on {
        Expect::Ui {
            name,
            control_type,
            exact,
        } => {
            let (name, control_type) = (name.as_deref(), control_type.as_deref());
            let found = controls(s, port, hwnd, name, control_type, *exact)?;
            match found.first() {
                Some(_) => Ok(()),
                None => Err("no such control".into()),
            }
        }
        Expect::Text { text: want, lang } => {
            let out = read(s, port, hwnd, lang.as_deref())?;
            ocr::missing(&out, want).map_or(Ok(()), |seen| Err(format!("the text {seen:?}")))
        }
        Expect::Image {
            file,
            client_area,
            threshold,
            max_ratio,
            masks,
        } => {
            let expected = imagediff::load_png(&folder.join(file)).map_err(text)?;
            let now = s.image(port, hwnd, *client_area).map_err(text)?;
            let opts = DiffOptions {
                threshold: *threshold,
                masks: masks.clone(),
            };
            let d = imagediff::diff(&expected, &now, &opts).map_err(text)?;
            if d.changed_ratio <= *max_ratio {
                Ok(())
            } else {
                Err(format!("{:.2}% of it different", d.changed_ratio * 100.0))
            }
        }
        Expect::Health { .. } => Ok(()),
    }
}

/// Looks once for the only place in the client area of a window where `on`
/// is; an image is a part of what the window shows. `Err` says why there is
/// none: with two that fit, vink does not choose.
pub fn find(
    s: &mut dyn Session,
    port: u16,
    hwnd: isize,
    on: &Expect,
    folder: &Path,
) -> Result<Bounds, String> {
    let text = |e: anyhow::Error| format!("{e:#}");
    let mut instead = String::from("nothing like it");
    let mut places: Vec<Bounds> = match on {
        Expect::Ui {
            name,
            control_type,
            exact,
        } => {
            let (name, control_type) = (name.as_deref(), control_type.as_deref());
            let all = controls(s, port, hwnd, name, control_type, *exact)?;
            instead = if all.is_empty() {
                "no such control".into()
            } else {
                "it is disabled".into()
            };
            all.iter()
                .filter(|n| n.enabled)
                .map(|n| Bounds {
                    x: n.x,
                    y: n.y,
                    width: n.width,
                    height: n.height,
                })
                .collect()
        }
        Expect::Text { text: want, lang } => {
            let out = read(s, port, hwnd, lang.as_deref())?;
            if let Some(seen) = ocr::missing(&out, want) {
                instead = format!("the text {seen:?}");
            }
            let found = ocr::find(&out, want).into_iter();
            found.map(|m| m.bounds).collect()
        }
        Expect::Image {
            file,
            threshold,
            max_ratio,
            ..
        } => {
            let part = imagediff::load_png(&folder.join(file)).map_err(text)?;
            let now = s.image(port, hwnd, true).map_err(text)?;
            let found = imagediff::find(&now, &part, *threshold, *max_ratio).into_iter();
            found
                .map(|r| Bounds {
                    x: r.x as i32,
                    y: r.y as i32,
                    width: r.width as i32,
                    height: r.height as i32,
                })
                .collect()
        }
        Expect::Health { .. } => Vec::new(),
    };
    match places.len() {
        0 => Err(instead),
        1 => Ok(places.remove(0)),
        n => Err(format!("{n} of them in the window")),
    }
}
