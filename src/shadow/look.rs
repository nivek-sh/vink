//! One look at both copies: whether they are in the same state, with the same
//! windows and the same picture.

use std::collections::BTreeSet;

use anyhow::{Context, Result, bail};
use serde::Serialize;

use super::guard::{Shared, has_ended};
use super::{Rules, SIDES};
use crate::compare::extract_error_lines;
use crate::imagediff::{self, DiffOptions, DiffResult, Image, Rect};
use crate::protocol::{AgentRequest, AgentResponse, WindowInfo};
use crate::recorder::World;
use crate::replay::{is_usable, plain_title};
use crate::runs::{RunInfo, RunOutput};

/// Lines of each stream and log file read for error lines.
const TAIL_LINES: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Image,
    Window,
    /// One crashed, closed, stopped responding or wrote another error.
    Error,
    /// One did not answer an action as the other did.
    Response,
}

/// How the copies differ.
#[derive(Debug, Clone)]
pub struct Found {
    pub kind: Kind,
    pub what: String,
    /// What each copy had.
    pub sides: [String; 2],
    pub image: Option<DiffResult>,
    /// Only one of them is still open.
    pub closed: bool,
}

impl Found {
    pub fn new(kind: Kind, what: impl Into<String>, sides: [String; 2]) -> Self {
        Self {
            kind,
            what: what.into(),
            sides,
            image: None,
            closed: false,
        }
    }
}

#[derive(Debug)]
pub enum Look {
    /// With the share of the picture that is different, if it was compared.
    Same(Option<f64>),
    /// Both closed, in the same way; whether they crashed.
    Ended {
        crashed: bool,
    },
    Differs(Found),
    /// They could not be compared.
    Blocked(String),
}

/// A picture of one copy, and the step after which it was taken.
pub struct Frame {
    pub image: Image,
    pub step: usize,
}

pub struct Eyes<'r> {
    pub rules: &'r Rules,
    /// The window each copy's last action was for.
    pub windows: [Option<isize>; 2],
    /// The last picture of each.
    pub frames: [Option<Frame>; 2],
    /// Pictures compared, and how many of those were one flat color.
    pub pictures: usize,
    pub flat: usize,
    /// Error lines each wrote so far, without their numbers.
    errors: [BTreeSet<String>; 2],
    /// Those of before the first look do not count.
    old_errors: [Option<BTreeSet<String>>; 2],
}

fn state(run: &RunInfo) -> String {
    match (&run.crash, run.running, run.exit_code) {
        (Some(c), ..) => format!("crashed: {}", c.summary),
        (None, true, _) if run.hung => "not responding".into(),
        (None, true, _) => "running".into(),
        (None, false, Some(code)) => format!("closed, with exit code {code}"),
        (None, false, None) => "closed".into(),
    }
}

/// Whether the part of `img` that counts is one flat color, as a failed
/// capture or a window that has not painted yet.
fn is_flat(img: &Image, ignore: &[Rect]) -> bool {
    let mut first: Option<[u8; 3]> = None;
    let row = img.width.max(1) as usize;
    img.rgba
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .filter(|(i, _)| {
            let (x, y) = ((i % row) as u32, (i / row) as u32);
            !ignore.iter().any(|r| r.contains(x, y))
        })
        .all(|(_, p)| {
            let f = *first.get_or_insert([p[0], p[1], p[2]]);
            (0..3).all(|c| p[c].abs_diff(f[c]) <= 2)
        })
}

impl<'r> Eyes<'r> {
    pub fn new(rules: &'r Rules) -> Self {
        Self {
            rules,
            windows: [None; 2],
            frames: [None, None],
            pictures: 0,
            flat: 0,
            errors: Default::default(),
            old_errors: [None, None],
        }
    }

    /// What tells the windows of a copy apart: process and title.
    fn key(&self, w: &WindowInfo) -> (String, String) {
        let title = if self.rules.any_title {
            String::new()
        } else {
            plain_title(&w.title)
        };
        (w.process_name.to_lowercase(), title)
    }

    /// The window of each copy that is compared. The same one in both: that
    /// of the last action, or the largest.
    pub fn pair(&self, world: &World, runs: &[String; 2]) -> Option<[WindowInfo; 2]> {
        let acted = |i: usize| {
            let w = world.window(self.windows[i]?)?;
            (is_usable(w) && w.run_id.as_ref() == Some(&runs[i])).then(|| w.clone())
        };
        if let (Some(a), Some(b)) = (acted(0), acted(1)) {
            return Some([a, b]);
        }
        let select = |i: usize| world.select(None, None, None, Some(&runs[i]));
        let a = select(0).filter(is_usable)?;
        let of_b = world.windows.iter().filter(|w| {
            is_usable(w) && w.run_id.as_ref() == Some(&runs[1]) && self.key(w) == self.key(&a)
        });
        let b = of_b.max_by_key(|w| w.width * w.height)?.clone();
        Some([a, b])
    }

    /// Looks at both once, after `step`.
    pub fn look(&mut self, s: &Shared, step: usize) -> Look {
        match self.compare(s, step) {
            Ok(look) => look,
            Err(e) => Look::Blocked(format!("{e:#}")),
        }
    }

    fn compare(&mut self, s: &Shared, step: usize) -> Result<Look> {
        let world = s.look()?;
        let [Some(a), Some(b)] = [world.run(&s.runs[0]), world.run(&s.runs[1])] else {
            bail!("The agent no longer knows one of the runs");
        };
        let states = || [state(a), state(b)];
        match [has_ended(a), has_ended(b)] {
            [true, true] => {
                let code = |r: &RunInfo| r.crash.as_ref().map(|c| c.exception_code.clone());
                if code(a) == code(b) && a.exit_code == b.exit_code {
                    return Ok(Look::Ended {
                        crashed: a.crash.is_some(),
                    });
                }
                return Ok(Look::Differs(Found::new(
                    Kind::Error,
                    "how the app ended",
                    states(),
                )));
            }
            [false, false] => {}
            _ => {
                let mut found = Found::new(Kind::Error, "whether the app is open", states());
                found.closed = true;
                return Ok(Look::Differs(found));
            }
        }
        if a.hung && b.hung {
            bail!("Neither copy is responding");
        }
        if a.hung != b.hung {
            return Ok(Look::Differs(Found::new(
                Kind::Error,
                "whether the app responds",
                states(),
            )));
        }
        if self.rules.log_errors
            && let Some(found) = self.compare_errors(s)?
        {
            return Ok(Look::Differs(found));
        }
        if let Some(found) = self.compare_windows(&world, &s.runs) {
            return Ok(Look::Differs(found));
        }
        let pair = self
            .pair(&world, &s.runs)
            .context("The copies have no window to compare")?;
        let size = |w: &WindowInfo| {
            if self.rules.client_area {
                [w.client_width, w.client_height]
            } else {
                [w.width, w.height]
            }
        };
        let sizes = [size(&pair[0]), size(&pair[1])];
        if sizes[0] != sizes[1] {
            return Ok(Look::Differs(Found::new(
                Kind::Window,
                format!("the size of the window '{}'", pair[0].title),
                sizes.map(|[w, h]| format!("{w}x{h}")),
            )));
        }
        if !self.rules.image {
            return Ok(Look::Same(None));
        }
        self.compare_pictures(s, step, &pair)
    }

    fn compare_windows(&self, world: &World, runs: &[String; 2]) -> Option<Found> {
        let of = |i: usize| -> Vec<&WindowInfo> {
            let all = world.windows.iter();
            all.filter(|w| is_usable(w) && w.run_id.as_ref() == Some(&runs[i]))
                .collect()
        };
        let keys = |i: usize| {
            let mut keys: Vec<_> = of(i).into_iter().map(|w| self.key(w)).collect();
            keys.sort();
            keys
        };
        if keys(0) == keys(1) {
            return None;
        }
        let text = |i: usize| {
            let names: Vec<String> = of(i)
                .iter()
                .map(|w| format!("'{}' ({})", w.title, w.process_name))
                .collect();
            if names.is_empty() {
                "none".into()
            } else {
                names.join(", ")
            }
        };
        Some(Found::new(
            Kind::Window,
            "the open windows",
            [text(0), text(1)],
        ))
    }

    fn compare_pictures(
        &mut self,
        s: &Shared,
        step: usize,
        pair: &[WindowInfo; 2],
    ) -> Result<Look> {
        // One right after the other, so that what moves is nearly the same.
        let shots: Vec<Result<Image>> = pair
            .iter()
            .map(|w| s.image(w.hwnd, self.rules.client_area))
            .collect();
        let mut missing = None;
        for (i, shot) in shots.into_iter().enumerate() {
            match shot {
                Ok(image) => self.frames[i] = Some(Frame { image, step }),
                Err(e) => {
                    let why = format!("There is no picture of {}: {e:#}", SIDES[i]);
                    missing.get_or_insert(why);
                }
            }
        }
        if let Some(why) = missing {
            bail!(why);
        }
        let [Some(a), Some(b)] = &self.frames else {
            bail!("There is no picture to compare");
        };
        let opts = DiffOptions {
            threshold: self.rules.threshold,
            masks: self.rules.ignore.clone(),
        };
        let diff = imagediff::diff(&a.image, &b.image, &opts)?;
        if diff.compared_pixels == 0 {
            bail!("The ignored regions cover the whole window, so there is no picture to compare");
        }
        if diff.changed_ratio <= self.rules.max_ratio {
            let masks = &self.rules.ignore;
            self.pictures += 1;
            self.flat += usize::from(is_flat(&a.image, masks) && is_flat(&b.image, masks));
            return Ok(Look::Same(Some(diff.changed_ratio)));
        }
        let mut found = Found::new(
            Kind::Image,
            format!("what the window '{}' shows", pair[0].title),
            pair.each_ref()
                .map(|w| format!("'{}' (pid {})", w.title, w.pid)),
        );
        found.image = Some(diff);
        Ok(Look::Differs(found))
    }

    /// Error lines that only one of them wrote since the comparison began.
    fn compare_errors(&mut self, s: &Shared) -> Result<Option<Found>> {
        for (i, id) in s.runs.iter().enumerate() {
            let req = AgentRequest::RunOutput {
                run_id: id.clone(),
                tail_lines: TAIL_LINES,
            };
            let data = match s.read(&req)? {
                AgentResponse::Ok { data } => data,
                AgentResponse::Error { message, .. } => {
                    bail!("The log of {} cannot be read: {message}", SIDES[i])
                }
            };
            let output: RunOutput =
                serde_json::from_value(data).context("An answer vink cannot read")?;
            let lines = extract_error_lines(&output);
            // Times, pids and other numbers are rarely the same.
            self.errors[i].extend(lines.iter().map(|l| plain_title(l)));
            if self.old_errors[i].is_none() {
                self.old_errors[i] = Some(self.errors[i].clone());
            }
        }
        let new = |i: usize| -> BTreeSet<&String> {
            let old = self.old_errors[i].as_ref();
            let lines = self.errors[i].iter();
            lines
                .filter(|l| old.is_none_or(|o| !o.contains(*l)))
                .collect()
        };
        let (a, b) = (new(0), new(1));
        if a == b {
            return Ok(None);
        }
        let only = |x: &BTreeSet<&String>, y: &BTreeSet<&String>| {
            let lines: Vec<&str> = x.difference(y).map(|l| l.as_str()).collect();
            if lines.is_empty() {
                "none".into()
            } else {
                lines.join(" | ")
            }
        };
        Ok(Some(Found::new(
            Kind::Error,
            "error lines that only one of them wrote",
            [only(&a, &b), only(&b, &a)],
        )))
    }
}
