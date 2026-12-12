//! Waiting on what a window or the screen shows: until it settles, changes
//! or stops being black. Compares small grayscale copies, and skips frames
//! Windows.Graphics.Capture says were not redrawn.

use std::time::{Duration, Instant};

use anyhow::Result;
use serde::Serialize;

use crate::capture::{Thumb, thumbnail};
use crate::imagediff::Rect;
use crate::protocol::VisualCondition;

const POLL: Duration = Duration::from_millis(50);
/// Width of the copies compared: small enough to be cheap, big enough to
/// see a button change.
const THUMB_WIDTH: u32 = 384;
/// Brightness difference (0-255) that counts a pixel as changed.
const PIXEL_DELTA: u8 = 24;
/// Share of pixels that must differ from the frame's main color for
/// `non_black`.
const MIN_CONTENT: f64 = 0.01;

const DEFAULT_STABLE_THRESHOLD: f64 = 0.005;
const DEFAULT_CHANGED_THRESHOLD: f64 = 0.0002;

/// How two copies differ.
#[derive(Debug, Clone, PartialEq)]
pub struct Diff {
    /// Share of pixels that changed (0-1); 1 when the size changed.
    pub ratio: f64,
    /// The box around the changed pixels, in `after`'s pixels.
    pub region: Option<Rect>,
}

pub fn diff(before: &Thumb, after: &Thumb) -> Diff {
    if (before.width, before.height) != (after.width, after.height) {
        return Diff {
            ratio: 1.0,
            region: Some(Rect {
                x: 0,
                y: 0,
                width: after.width,
                height: after.height,
            }),
        };
    }
    let w = after.width as usize;
    let (mut changed, mut x0, mut y0, mut x1, mut y1) = (0usize, usize::MAX, usize::MAX, 0, 0);
    for (i, (a, b)) in before.luma.iter().zip(&after.luma).enumerate() {
        if a.abs_diff(*b) > PIXEL_DELTA {
            changed += 1;
            let (x, y) = (i % w, i / w);
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
    }
    Diff {
        ratio: changed as f64 / after.luma.len().max(1) as f64,
        region: (changed > 0).then(|| Rect {
            x: x0 as u32,
            y: y0 as u32,
            width: (x1 - x0 + 1) as u32,
            height: (y1 - y0 + 1) as u32,
        }),
    }
}

/// Share of pixels whose brightness differs from the frame's most common
/// one. A frame of one flat color scores 0, whatever the color: black from
/// a failed capture, or the white a window shows before its first frame.
pub fn content(t: &Thumb) -> f64 {
    let mut histogram = [0usize; 256];
    for &l in &t.luma {
        histogram[l as usize] += 1;
    }
    let main = (0..256).max_by_key(|&i| histogram[i]).unwrap_or(0) as i32;
    let n = t
        .luma
        .iter()
        .filter(|&&l| (l as i32 - main).abs() > PIXEL_DELTA as i32)
        .count();
    n as f64 / t.luma.len().max(1) as f64
}

/// `r` (pixels of `t`) in pixels of the full image, rounded outwards.
fn to_source(r: Rect, t: &Thumb) -> Rect {
    let sx = t.source.0 as f64 / t.width.max(1) as f64;
    let sy = t.source.1 as f64 / t.height.max(1) as f64;
    let x0 = (r.x as f64 * sx).floor() as u32;
    let y0 = (r.y as f64 * sy).floor() as u32;
    let x1 = (((r.x + r.width) as f64 * sx).ceil() as u32).min(t.source.0);
    let y1 = (((r.y + r.height) as f64 * sy).ceil() as u32).min(t.source.1);
    Rect {
        x: x0,
        y: y0,
        width: x1.saturating_sub(x0),
        height: y1.saturating_sub(y0),
    }
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct WaitVisualResult {
    pub condition: VisualCondition,
    /// The condition held before the timeout.
    pub met: bool,
    pub elapsed_ms: u64,
    /// Copies taken and compared; frames not redrawn are not copied.
    pub checks: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hwnd: Option<isize>,
    /// `changed`: the largest share of pixels that differed from the start.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change: Option<f64>,
    /// `changed`: where it changed, in pixels of the window (or screen).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<Rect>,
    /// `stable`: how long it had not changed when the wait ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quiet_for_ms: Option<u64>,
    /// `non_black`: share of pixels that differ from the frame's main color.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Where to look: a window (found again if it closes and reopens) or the
/// screen.
pub struct Target<'a> {
    pub hwnd: Option<isize>,
    pub process_name: Option<&'a str>,
    pub title_contains: Option<&'a str>,
    pub run_id: Option<&'a str>,
}

impl Target<'_> {
    fn is_window(&self) -> bool {
        self.hwnd.is_some()
            || self.process_name.is_some()
            || self.title_contains.is_some()
            || self.run_id.is_some()
    }

    fn find(&self) -> Result<Option<isize>> {
        Ok(crate::process::find_window(
            self.hwnd,
            self.process_name,
            self.title_contains,
            self.run_id,
        )?
        .map(|w| w.hwnd))
    }
}

pub fn wait(
    target: &Target,
    condition: VisualCondition,
    quiet_ms: u64,
    threshold: Option<f64>,
    timeout_ms: u64,
) -> Result<WaitVisualResult> {
    let threshold = threshold.unwrap_or(match condition {
        VisualCondition::Stable => DEFAULT_STABLE_THRESHOLD,
        _ => DEFAULT_CHANGED_THRESHOLD,
    });
    let quiet = Duration::from_millis(quiet_ms);
    let start = Instant::now();
    let deadline = start + Duration::from_millis(timeout_ms);
    let mut res = WaitVisualResult {
        condition,
        met: false,
        elapsed_ms: 0,
        checks: 0,
        hwnd: None,
        change: None,
        region: None,
        quiet_for_ms: None,
        content: None,
        note: None,
    };
    // `changed` compares with the first copy, `stable` with the copy taken
    // when it last changed.
    let mut anchor: Option<Thumb> = None;
    let mut quiet_since = start;
    let mut last_seq = None;
    let mut last_error = None;
    let mut hwnd = None;
    loop {
        if target.is_window() && hwnd.is_none() {
            hwnd = target.find()?;
            res.hwnd = hwnd.or(res.hwnd);
        }
        if hwnd.is_some() || !target.is_window() {
            // Not redrawn since the last copy: nothing can have changed.
            let seq = crate::wgc::content_seq(hwnd);
            let redrawn = anchor.is_none() || seq.is_none() || seq != last_seq;
            if redrawn {
                match thumbnail(hwnd, THUMB_WIDTH) {
                    Ok(t) => {
                        res.checks += 1;
                        last_seq = t.content_seq;
                        last_error = None;
                        match condition {
                            VisualCondition::NonBlack => {
                                let c = content(&t);
                                res.content = Some(round(c));
                                res.met = c >= MIN_CONTENT;
                                anchor = Some(t);
                            }
                            VisualCondition::Changed => match &anchor {
                                None => anchor = Some(t),
                                Some(a) => {
                                    let d = diff(a, &t);
                                    if d.ratio > res.change.unwrap_or(0.0) {
                                        res.change = Some(round(d.ratio));
                                        res.region = d.region.map(|r| to_source(r, &t));
                                    }
                                    res.met = d.ratio > threshold;
                                }
                            },
                            VisualCondition::Stable => {
                                if anchor
                                    .as_ref()
                                    .is_none_or(|a| diff(a, &t).ratio > threshold)
                                {
                                    anchor = Some(t);
                                    quiet_since = Instant::now();
                                }
                            }
                        }
                    }
                    Err(e) => {
                        // The window may have closed; look for it again.
                        last_error = Some(format!("{e:#}"));
                        if target.is_window() {
                            hwnd = None;
                        }
                    }
                }
            }
            if condition == VisualCondition::Stable && anchor.is_some() {
                let q = quiet_since.elapsed();
                res.quiet_for_ms = Some(q.as_millis() as u64);
                res.met = q >= quiet;
            }
        }
        if res.met || Instant::now() >= deadline {
            break;
        }
        // Inside a batch, ends when a person takes control.
        crate::turns::pause(POLL)?;
    }
    res.elapsed_ms = start.elapsed().as_millis() as u64;
    if !res.met {
        res.note = Some(if target.is_window() && res.hwnd.is_none() {
            "No matching window appeared".into()
        } else if let Some(e) = last_error {
            format!("Capture failed: {e}")
        } else {
            match condition {
                VisualCondition::Stable => "It kept changing until the timeout".into(),
                VisualCondition::Changed => "It did not change enough before the timeout".into(),
                VisualCondition::NonBlack => {
                    "It showed only one flat color (black, or a window not painted yet) until the timeout".into()
                }
            }
        });
    }
    Ok(res)
}

fn round(x: f64) -> f64 {
    (x * 100_000.0).round() / 100_000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thumb(w: u32, h: u32, fill: u8) -> Thumb {
        Thumb {
            width: w,
            height: h,
            luma: vec![fill; (w * h) as usize],
            source: (w * 4, h * 4),
            content_seq: None,
        }
    }

    #[test]
    fn same_copies_do_not_differ() {
        let a = thumb(8, 4, 100);
        let d = diff(&a, &a.clone());
        assert_eq!(d.ratio, 0.0);
        assert_eq!(d.region, None);
    }

    #[test]
    fn diff_finds_the_changed_box() {
        let a = thumb(8, 4, 100);
        let mut b = a.clone();
        // (2,1) and (4,2) change; a small flicker does not count.
        b.luma[8 + 2] = 200;
        b.luma[2 * 8 + 4] = 0;
        b.luma[0] = 110;
        let d = diff(&a, &b);
        assert_eq!(d.ratio, 2.0 / 32.0);
        let r = d.region.unwrap();
        assert_eq!((r.x, r.y, r.width, r.height), (2, 1, 3, 2));
        let s = to_source(r, &b);
        assert_eq!((s.x, s.y, s.width, s.height), (8, 4, 12, 8));
    }

    #[test]
    fn a_new_size_is_a_full_change() {
        let d = diff(&thumb(8, 4, 0), &thumb(4, 4, 0));
        assert_eq!(d.ratio, 1.0);
        assert_eq!(d.region.unwrap().width, 4);
    }

    #[test]
    fn content_ignores_frames_of_one_flat_color() {
        let mut black = thumb(10, 10, 5);
        assert_eq!(content(&black), 0.0);
        black.luma[..3].fill(200);
        assert_eq!(content(&black), 0.03);
        // A window that has not painted yet is often plain white.
        let mut white = thumb(10, 10, 255);
        assert_eq!(content(&white), 0.0);
        white.luma[..20].fill(40);
        assert_eq!(content(&white), 0.2);
    }
}
