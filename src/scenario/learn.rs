//! What each click of a recording was on. A recording only has the point and
//! the window: to look at the app while it was made would have slowed the
//! person's input, and would have read the screen all the time. So the steps
//! are done again, as `vink replay` does them, and vink looks at the window
//! right before each click, when it is as the person saw it.
//!
//! It prefers what outlives a change of the app: a control with a name, then
//! a text, then the picture around the point. Whatever it takes has to be the
//! only one in the window.

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;

use super::{PLACE_MAX_RATIO, PLACE_THRESHOLD};
use crate::imagediff::{self, Image, Rect};
use crate::ocr::{self, Bounds, OcrOutput};
use crate::protocol::{AgentRequest, WindowInfo};
use crate::recorder::{Blocked, Recorded};
use crate::replay::spot::{Node, controls};
use crate::replay::{ReplayOptions, Session, deviation_text, points, run_watched};

/// Controls that do one thing, wherever in them the click is.
const SIMPLE: [&str; 9] = [
    "button",
    "check_box",
    "radio_button",
    "hyperlink",
    "menu_item",
    "tab_item",
    "list_item",
    "header_item",
    "spinner",
];
/// Controls in which the point matters: a text, or a part that opens a list.
const DETAILED: [&str; 6] = [
    "edit",
    "document",
    "combo_box",
    "split_button",
    "tree_item",
    "data_item",
];
/// What the wheel scrolls. Other containers are not worth a name: the window
/// has a better one for a click in them.
const SCROLLED: [&str; 8] = [
    "list",
    "tree",
    "document",
    "edit",
    "pane",
    "table",
    "data_grid",
    "tab",
];
/// A text of one line is the same all over its control, up to this height.
const ONE_LINE: i32 = 60;
/// Longer names are contents, not names.
const MAX_NAME: usize = 80;
/// Sides of the picture around a point: the first one that is in no other
/// place of the window is used.
const PICTURES: [i32; 3] = [48, 96, 192];

#[derive(Debug, Clone, PartialEq)]
pub enum Anchor {
    Control { name: String, control_type: String },
    Text(String),
    Picture(Image),
}

/// What a step was on, and where in it when that is not its center.
#[derive(Debug, Clone, PartialEq)]
pub struct Learned {
    pub anchor: Anchor,
    pub at: Option<[i32; 2]>,
}

#[derive(Debug, Default)]
pub struct Lessons {
    /// By index of the line: what it was on, or why nothing will do.
    pub places: HashMap<usize, Result<Learned, String>>,
    /// The step of the recording that did not work, if any. Nothing is known
    /// of those after it.
    pub stopped: Option<String>,
}

/// What may be written of a recording in which the person hid a text: what
/// the app shows from then on can show it too.
pub struct Privacy {
    /// The first hidden text.
    first: Option<usize>,
    /// From here on a click may be on the field for it.
    near: usize,
    /// Titles that windows had before.
    titles: Vec<String>,
}

impl Privacy {
    /// `include`: the person wants everything in the file.
    pub fn of(recorded: &[Recorded], include: bool) -> Self {
        let hidden = |r: &Recorded| r.blocked == Some(Blocked::HiddenText);
        let first = recorded.iter().position(hidden).filter(|_| !include);
        let before = &recorded[..first.map_or(recorded.len(), |i| i + 1)];
        let click = |r: &Recorded| matches!(r.req, AgentRequest::Click { .. });
        let windows = before.iter().filter_map(|r| r.target.as_ref());
        Self {
            first,
            near: before.iter().rposition(click).unwrap_or(0),
            titles: windows
                .filter_map(|t| t.window.as_ref())
                .map(|w| w.title.to_lowercase())
                .collect(),
        }
    }

    /// Whether the app was showing a hidden text at line `i`.
    pub fn is_after(&self, i: usize) -> bool {
        self.first.is_some_and(|first| i > first)
    }

    /// Whether a title, or a part of one, may be written.
    pub fn knows_title(&self, title: &str) -> bool {
        let title = title.to_lowercase();
        self.first.is_none() || self.titles.iter().any(|t| t.contains(&title))
    }

    /// Whether what line `i` was on may only be told by a control's name.
    fn hides(&self, i: usize) -> bool {
        self.first.is_some() && i >= self.near
    }
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Whether `text` shows a word of one of the `secrets`, or a good part of it.
pub fn shows(text: &str, secrets: &[String]) -> bool {
    let shown = words(text);
    secrets.iter().flat_map(|s| words(s)).any(|secret| {
        let long = secret.chars().count() > 2;
        shown.iter().any(|w| {
            *w == secret
                || (long && w.contains(&secret))
                || (w.chars().count() > 4 && secret.contains(w.as_str()))
        })
    })
}

/// Does the steps of `recorded` again with `s`, looking at what each one is
/// on. `secrets` are the hidden texts in order, with which vink fills in the
/// lines that left them out.
pub fn learn(
    s: &mut dyn Session,
    recorded: &[Recorded],
    folder: &Path,
    privacy: &Privacy,
    secrets: &[String],
) -> Result<Lessons> {
    let mut filled = recorded.to_vec();
    let hidden = filled
        .iter_mut()
        .filter(|r| r.blocked == Some(Blocked::HiddenText));
    for (line, secret) in hidden.zip(secrets) {
        (line.blocked, line.unlinked) = (None, None);
        if let AgentRequest::TypeText { text, .. } = &mut line.req {
            text.clone_from(secret);
        }
    }
    let mut lessons = Lessons::default();
    let places = &mut lessons.places;
    // With everything in the file, there is nothing to keep out of it.
    let secrets = if privacy.first.is_some() {
        secrets
    } else {
        &[]
    };
    let mut look = |s: &mut dyn Session, i: usize, w: &WindowInfo, req: &AgentRequest| {
        // A scroll without a point was wherever the mouse had been.
        let recorded = points(&recorded[i].req).is_some_and(|(_, p)| !p.is_empty());
        let Some((client_area, points)) = points(req).filter(|_| recorded) else {
            return;
        };
        let point = match (client_area, points[0]) {
            (true, p) => p,
            (false, (x, y)) => (w.left + x - w.client_left, w.top + y - w.client_top),
        };
        let eye = Eye {
            port: filled[i].port,
            hwnd: w.hwnd,
            point,
            hides: privacy.hides(i),
            secrets,
        };
        places.insert(i, eye.look(s, req));
    };
    let opts = ReplayOptions::default();
    let out = run_watched(s, &filled, folder, &opts, Some(&mut look))?;
    // It says what was expected and found, which can be what was typed.
    let text = deviation_text(&out);
    lessons.stopped = text.map(|text| match shows(&text, secrets) {
        true => format!(
            "Step {} did not work. What went wrong may show a hidden text, so it is not here",
            out["deviation"]["step"]
        ),
        false => text,
    });
    Ok(lessons)
}

/// Looks at one point of a window.
struct Eye<'a> {
    port: u16,
    hwnd: isize,
    /// In the client area.
    point: (i32, i32),
    /// Nothing but the name of a control may be told.
    hides: bool,
    secrets: &'a [String],
}

impl Eye<'_> {
    fn look(&self, s: &mut dyn Session, req: &AgentRequest) -> Result<Learned, String> {
        let scroll = matches!(req, AgentRequest::Scroll { .. });
        let exact = matches!(req, AgentRequest::Drag { .. });
        if let Some(found) = self.control(s, scroll, exact) {
            return Ok(found);
        }
        if scroll {
            // What is under the mouse is what moves away.
            return Err("no list or text with a name is there".into());
        }
        if self.hides {
            return Err("what is near a hidden text is left out".into());
        }
        let text = s.text(self.port, self.hwnd, None).ok();
        if let Some(found) = text.as_ref().and_then(|t| self.text(t, exact)) {
            return Ok(found);
        }
        // A picture says no less than a text, but vink cannot read it.
        let readable = text.is_some_and(|t| !shows(&t.text, self.secrets));
        if !self.secrets.is_empty() && !readable {
            return Err("a picture may show the hidden text".into());
        }
        self.picture(s)
    }

    /// Where the point is in `b`, when it matters and is not the center.
    fn at(&self, b: &Bounds) -> Option<[i32; 2]> {
        let at = [self.point.0 - b.x, self.point.1 - b.y];
        (at != [b.width / 2, b.height / 2]).then_some(at)
    }

    /// The smallest control with a name at the point.
    fn control(&self, s: &mut dyn Session, scroll: bool, exact: bool) -> Option<Learned> {
        let nodes = controls(s, self.port, self.hwnd, None, None, false).ok()?;
        let fits = |n: &&Node| {
            let (name, kind) = (n.control.name.trim(), n.control.control_type.as_str());
            let known = if scroll {
                SCROLLED.contains(&kind)
            } else {
                SIMPLE.contains(&kind) || DETAILED.contains(&kind)
            };
            known && n.has(self.point) && !name.is_empty() && name.chars().count() <= MAX_NAME
        };
        let node = nodes.iter().filter(fits).min_by_key(|n| n.area())?;
        let same = |n: &&Node| {
            let (a, b) = (&n.control, &node.control);
            a.control_type == b.control_type && a.name.eq_ignore_ascii_case(&b.name)
        };
        let control = &node.control;
        if nodes.iter().filter(same).count() > 1 || shows(&control.name, self.secrets) {
            return None;
        }
        let matters = match control.control_type.as_str() {
            _ if scroll => false,
            "edit" | "document" => node.height > ONE_LINE,
            kind => DETAILED.contains(&kind),
        };
        let bounds = Bounds {
            x: node.x,
            y: node.y,
            width: node.width,
            height: node.height,
        };
        Some(Learned {
            anchor: Anchor::Control {
                name: control.name.clone(),
                control_type: control.control_type.clone(),
            },
            at: self.at(&bounds).filter(|_| matters || exact),
        })
    }

    /// The words at the point, with those next to them on their line.
    fn text(&self, out: &OcrOutput, exact: bool) -> Option<Learned> {
        let (x, y) = self.point;
        let has = |b: &Bounds| {
            (b.x - 2..=b.x + b.width + 2).contains(&x) && {
                (b.y - 2..=b.y + b.height + 2).contains(&y)
            }
        };
        let (line, i) = out.lines.iter().find_map(|l| {
            let i = l.words.iter().position(|w| has(&w.bounds))?;
            Some((&l.words, i))
        })?;
        // More than a space between two words: another entry of a menu.
        let together = |a: usize, b: usize| {
            let (a, b) = (&line[a].bounds, &line[b].bounds);
            (b.x - a.x - a.width) * 10 <= a.height.max(b.height) * 7
        };
        let (mut from, mut to) = (i, i);
        while from > 0 && together(from - 1, from) {
            from -= 1;
        }
        while to + 1 < line.len() && together(to, to + 1) {
            to += 1;
        }
        let parts: Vec<&str> = line[from..=to].iter().map(|w| w.text.as_str()).collect();
        let text = parts.join(" ");
        let letters = text.chars().filter(|c| c.is_alphabetic()).count();
        let digits = text.chars().filter(|c| c.is_numeric()).count();
        // A number is what changes, and one letter is often a misread icon.
        let is_name = letters >= 2 && letters > digits && text.chars().count() <= MAX_NAME;
        if !is_name || shows(&text, self.secrets) {
            return None;
        }
        match &ocr::find(out, &text)[..] {
            [only] if has(&only.bounds) => Some(Learned {
                at: self.at(&only.bounds).filter(|_| exact),
                anchor: Anchor::Text(text),
            }),
            _ => None,
        }
    }

    /// What is around the point.
    fn picture(&self, s: &mut dyn Session) -> Result<Learned, String> {
        let image = s.image(self.port, self.hwnd, true);
        let image = image.map_err(|e| format!("the window could not be read: {e:#}"))?;
        let (width, height) = (image.width as i32, image.height as i32);
        let (x, y) = self.point;
        if !(0..width).contains(&x) || !(0..height).contains(&y) {
            return Err("it is outside the window's contents".into());
        }
        for side in PICTURES {
            let (w, h) = (side.min(width), side.min(height));
            let bounds = Bounds {
                x: (x - w / 2).clamp(0, width - w),
                y: (y - h / 2).clamp(0, height - h),
                width: w,
                height: h,
            };
            let place = Rect {
                x: bounds.x as u32,
                y: bounds.y as u32,
                width: w as u32,
                height: h as u32,
            };
            let Ok(part) = imagediff::crop(&image, place) else {
                continue;
            };
            if !imagediff::is_flat(&part, PLACE_THRESHOLD)
                && imagediff::find(&image, &part, PLACE_THRESHOLD, PLACE_MAX_RATIO).len() == 1
            {
                return Ok(Learned {
                    anchor: Anchor::Picture(part),
                    at: self.at(&bounds),
                });
            }
        }
        Err("nothing there tells it from the rest of the window".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_of_a_secret_is_recognized() {
        let secrets = ["Ana María 42".to_string(), "correcthorse".to_string()];
        for text in [
            "Hello, ana!",
            "Maríana",
            "42",
            "correctho...",
            "correcthorse",
        ] {
            assert!(shows(text, &secrets), "{text}");
        }
        // A short one only counts as a whole word.
        for text in ["Save", "420", "or", "", "Horn"] {
            assert!(!shows(text, &secrets), "{text}");
        }
        assert!(!shows("anything", &[]));
    }
}
