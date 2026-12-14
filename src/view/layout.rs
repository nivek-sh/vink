//! Pure layout, targeting, label, pacing, and state logic for `vink view`.
//!
//! Kept free of Win32 and agent calls so every calculation can be unit tested
//! without opening a window or touching a Child Session.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use serde::Serialize;

use crate::process::process_name_matches;
use crate::protocol::{WindowInfo, check_instance_name};

/// Default refresh rate in frames per second.
pub const DEFAULT_FPS: u32 = 30;
pub const MIN_FPS: u32 = 1;
pub const MAX_FPS: u32 = 60;

/// Fallback single-target client size when the target window does not exist yet.
pub const DEFAULT_SINGLE_SIZE: (i32, i32) = (960, 540);
/// Fallback per-cell image size when computing initial mosaic dimensions.
pub const DEFAULT_CELL_SIZE: (u32, u32) = (640, 360);
/// Minimum client dimensions so a resized or tiny target remains usable.
pub const MIN_SINGLE_CLIENT_SIZE: (i32, i32) = (320, 200);
pub const MIN_GRID_CLIENT_SIZE: (i32, i32) = (480, 300);

/// Base header bar height and cell gap at 96 DPI (100% scale).
pub const BASE_HEADER_HEIGHT: i32 = 26;
pub const BASE_GRID_GAP: i32 = 6;

/// Win32 places minimized windows near (-32000, -32000).
const MINIMIZED_COORD_THRESHOLD: i32 = -30_000;

/// Pixel rectangle in client coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn right(self) -> i32 {
        self.x + self.width
    }

    pub const fn bottom(self) -> i32 {
        self.y + self.height
    }

    pub const fn contains(self, (x, y): (i32, i32)) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    pub const fn is_empty(self) -> bool {
        self.width <= 0 || self.height <= 0
    }
}

/// One validated target specification built from CLI flags before resolving
/// against profiles and the running agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetSpec {
    Profile { profile: String },
    ProfileInstance { profile: String, instance: String },
    Run { run_id: String },
    Hwnd { hwnd: isize },
}

/// Validates and expands repeatable target flags into an ordered list of
/// targets.
///
/// Mirrors `vink compare`: with one `--profile` and N `--instance` names,
/// expands to those N copies. Multiple profiles, `--run`, and `--hwnd` can be
/// combined freely.
pub fn build_target_specs(
    profiles: &[String],
    instances: &[String],
    runs: &[String],
    hwnds: &[isize],
) -> Result<Vec<TargetSpec>> {
    if !instances.is_empty() && profiles.is_empty() {
        bail!("--instance requires --profile.");
    }
    if !instances.is_empty() && profiles.len() > 1 {
        bail!(
            "--instance can only be combined with a single --profile; use --run <id> when combining instances of different profiles."
        );
    }

    let mut specs = Vec::new();

    if profiles.len() == 1 && !instances.is_empty() {
        let mut seen_instances: HashSet<String> = HashSet::new();
        for inst in instances {
            check_instance_name(inst)?;
            let key = inst.to_ascii_lowercase();
            if !seen_instances.insert(key) {
                bail!("Duplicate --instance '{inst}'.");
            }
            specs.push(TargetSpec::ProfileInstance {
                profile: profiles[0].clone(),
                instance: inst.clone(),
            });
        }
    } else {
        for profile in profiles {
            specs.push(TargetSpec::Profile {
                profile: profile.clone(),
            });
        }
    }

    let mut seen_runs: HashSet<&str> = HashSet::new();
    for run_id in runs {
        if !seen_runs.insert(run_id.as_str()) {
            bail!("Duplicate --run '{run_id}'.");
        }
        specs.push(TargetSpec::Run {
            run_id: run_id.clone(),
        });
    }

    let mut seen_hwnds: HashSet<isize> = HashSet::new();
    for &hwnd in hwnds {
        if !seen_hwnds.insert(hwnd) {
            bail!("Duplicate --hwnd '{hwnd}'.");
        }
        specs.push(TargetSpec::Hwnd { hwnd });
    }

    if specs.is_empty() {
        bail!(
            "Specify at least one target to view: --profile <name> (with optional --instance <name>), --run <id>, or --hwnd <n>."
        );
    }

    Ok(specs)
}

/// Formats one target's display label: `run_label` when known, else the
/// process name, else the window title, else `fallback`. The title is left
/// out next to a process: many apps keep changing it, and the details panel
/// shows it.
pub fn format_target_label(
    run_label: Option<&str>,
    process_name: Option<&str>,
    title: Option<&str>,
    fallback: &str,
) -> String {
    if let Some(label) = run_label.map(str::trim).filter(|s| !s.is_empty()) {
        return label.to_string();
    }
    let proc = process_name.map(str::trim).filter(|s| !s.is_empty());
    let title = title.map(str::trim).filter(|s| !s.is_empty());
    match (proc, title) {
        (Some(p), _) => p.to_string(),
        (None, Some(t)) => t.to_string(),
        (None, None) => fallback.to_string(),
    }
}

/// Formats the native window title: `vink view - <labels>`.
pub fn format_window_title(labels: &[String]) -> String {
    if labels.is_empty() {
        "vink view".to_string()
    } else {
        format!("vink view - {}", labels.join(", "))
    }
}

/// Layout of one cell inside the viewer's client area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellLayout {
    pub index: usize,
    pub outer: Rect,
    /// Label bar above `content`; `None` in single-target plain mirror mode.
    pub header: Option<Rect>,
    /// Area where the letterboxed frame or status text is drawn.
    pub content: Rect,
}

/// Grid geometry for all cells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridLayout {
    pub cols: usize,
    pub rows: usize,
    pub cells: Vec<CellLayout>,
}

/// Scales a 96-DPI pixel value to `dpi`.
pub fn scale_for_dpi(px_at_96: i32, dpi: u32) -> i32 {
    let dpi = dpi.max(48) as i64;
    ((px_at_96 as i64 * dpi + 48) / 96).max(1) as i32
}

/// Chooses the `(cols, rows)` grid that gives each cell the largest fitted
/// image area inside `(canvas_w, canvas_h)`.
pub fn choose_grid_dimensions(
    count: usize,
    canvas_w: i32,
    canvas_h: i32,
    header_h: i32,
    gap: i32,
    aspect_hint: (u32, u32),
) -> (usize, usize) {
    if count == 0 {
        return (0, 0);
    }
    if count == 1 {
        return (1, 1);
    }
    let (aw, ah) = if aspect_hint.0 > 0 && aspect_hint.1 > 0 {
        aspect_hint
    } else {
        (16, 9)
    };
    let gap = gap.max(0);
    let header_h = header_h.max(0);

    let mut best: Option<(u64, usize, usize, usize)> = None;
    for cols in 1..=count {
        let rows = count.div_ceil(cols);
        let avail_w = canvas_w - gap * (cols as i32 + 1);
        let avail_h = canvas_h - gap * (rows as i32 + 1);
        let cell_w = (avail_w / cols as i32).max(1);
        let cell_h = (avail_h / rows as i32 - header_h).max(1);
        let fit = fit_letterbox(Rect::new(0, 0, cell_w, cell_h), aw, ah);
        let area = (fit.width.max(0) as u64) * (fit.height.max(0) as u64);
        let empty_slots = cols * rows - count;

        let better = match best {
            None => true,
            Some((best_area, best_empty, best_cols, _)) => {
                // Maximize image area first; on ties prefer fewer empty slots,
                // then wider (side-by-side) grids.
                (area, std::cmp::Reverse(empty_slots), cols)
                    > (best_area, std::cmp::Reverse(best_empty), best_cols)
            }
        };
        if better {
            best = Some((area, empty_slots, cols, rows));
        }
    }
    let (_, _, cols, rows) = best.unwrap_or((0, 0, count, 1));
    (cols, rows)
}

impl GridLayout {
    /// The same cells below something `by` pixels high.
    pub fn moved_down(mut self, by: i32) -> Self {
        for cell in &mut self.cells {
            cell.outer.y += by;
            cell.content.y += by;
            if let Some(header) = &mut cell.header {
                header.y += by;
            }
        }
        self
    }
}

/// Computes cell rectangles for `count` targets inside `(canvas_w, canvas_h)`.
///
/// For one target, returns a single full-bleed cell without a header bar. For
/// multiple targets, builds a grid with gaps and a label header above each cell.
pub fn compute_grid(
    count: usize,
    canvas_w: i32,
    canvas_h: i32,
    header_h: i32,
    gap: i32,
    aspect_hint: (u32, u32),
) -> GridLayout {
    if count == 0 || canvas_w <= 0 || canvas_h <= 0 {
        return GridLayout {
            cols: 0,
            rows: 0,
            cells: Vec::new(),
        };
    }
    if count == 1 {
        let full = Rect::new(0, 0, canvas_w, canvas_h);
        return GridLayout {
            cols: 1,
            rows: 1,
            cells: vec![CellLayout {
                index: 0,
                outer: full,
                header: None,
                content: full,
            }],
        };
    }

    let gap = gap.max(0);
    let header_h = header_h.max(0);
    let (cols, rows) =
        choose_grid_dimensions(count, canvas_w, canvas_h, header_h, gap, aspect_hint);

    let total_gap_x = gap * (cols as i32 + 1);
    let total_gap_y = gap * (rows as i32 + 1);
    let usable_w = (canvas_w - total_gap_x).max(cols as i32);
    let usable_h = (canvas_h - total_gap_y).max(rows as i32);

    let mut cells = Vec::with_capacity(count);
    for index in 0..count {
        let col = index % cols;
        let row = index / cols;

        // Distribute rounding remainder evenly across columns/rows so there is
        // no dead strip along the right or bottom edge.
        let x0 = gap + (usable_w * col as i32) / cols as i32 + gap * col as i32;
        let x1 = gap + (usable_w * (col as i32 + 1)) / cols as i32 + gap * col as i32;
        let y0 = gap + (usable_h * row as i32) / rows as i32 + gap * row as i32;
        let y1 = gap + (usable_h * (row as i32 + 1)) / rows as i32 + gap * row as i32;

        let outer = Rect::new(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0));
        let eff_header = header_h.min(outer.height);
        let header = Rect::new(outer.x, outer.y, outer.width, eff_header);
        let content = Rect::new(
            outer.x,
            outer.y + eff_header,
            outer.width,
            (outer.height - eff_header).max(0),
        );
        cells.push(CellLayout {
            index,
            outer,
            header: Some(header),
            content,
        });
    }

    GridLayout { cols, rows, cells }
}

/// Fits a `(src_w, src_h)` image inside `dst`, preserving aspect ratio and
/// centering it (letterbox / pillarbox).
pub fn fit_letterbox(dst: Rect, src_w: u32, src_h: u32) -> Rect {
    if dst.is_empty() || src_w == 0 || src_h == 0 {
        return Rect::default();
    }
    let dst_w = dst.width as u64;
    let dst_h = dst.height as u64;
    let sw = src_w as u64;
    let sh = src_h as u64;

    let (fit_w, fit_h) = if sw * dst_h >= dst_w * sh {
        // Source is wider than or equal to destination: fit width.
        let h = ((dst_w * sh) / sw).clamp(1, dst_h);
        (dst_w, h)
    } else {
        // Source is taller than destination: fit height.
        let w = ((dst_h * sw) / sh).clamp(1, dst_w);
        (w, dst_h)
    };

    let fit_w = fit_w as i32;
    let fit_h = fit_h as i32;
    let x = dst.x + (dst.width - fit_w) / 2;
    let y = dst.y + (dst.height - fit_h) / 2;
    Rect::new(x, y, fit_w, fit_h)
}

/// Scales `(w, h)` down proportionally so it fits inside `(max_w, max_h)`.
/// Never scales up.
pub fn clamp_aspect_size(w: i32, h: i32, max_w: i32, max_h: i32) -> (i32, i32) {
    if w <= 0 || h <= 0 || max_w <= 0 || max_h <= 0 {
        return (w.max(1), h.max(1));
    }
    if w <= max_w && h <= max_h {
        return (w, h);
    }
    let fit = fit_letterbox(Rect::new(0, 0, max_w, max_h), w as u32, h as u32);
    (fit.width.max(1), fit.height.max(1))
}

/// Computes the initial client-area size `(width, height)` for the viewer.
///
/// For one target, matches the app's size (clamped proportionally to the
/// monitor's work area when larger). For multiple targets, sizes a grid that
/// fits comfortably inside the work area.
pub fn initial_client_size(
    count: usize,
    known_sizes: &[(u32, u32)],
    header_h: i32,
    gap: i32,
    work_area: Option<(i32, i32)>,
) -> (i32, i32) {
    if count <= 1 {
        let (raw_w, raw_h) = known_sizes
            .first()
            .copied()
            .filter(|&(w, h)| w > 0 && h > 0)
            .map(|(w, h)| (w as i32, h as i32))
            .unwrap_or(DEFAULT_SINGLE_SIZE);
        let (w, h) = match work_area {
            Some((mw, mh)) if mw > 0 && mh > 0 => clamp_aspect_size(raw_w, raw_h, mw, mh),
            _ => (raw_w, raw_h),
        };
        return (
            w.max(MIN_SINGLE_CLIENT_SIZE.0),
            h.max(MIN_SINGLE_CLIENT_SIZE.1),
        );
    }

    let cols = (count as f64).sqrt().ceil() as usize;
    let rows = count.div_ceil(cols);
    let cell_w = known_sizes
        .iter()
        .filter(|&&(w, h)| w > 0 && h > 0)
        .map(|&(w, _)| w)
        .max()
        .unwrap_or(DEFAULT_CELL_SIZE.0) as i32;
    let cell_h = known_sizes
        .iter()
        .filter(|&&(w, h)| w > 0 && h > 0)
        .map(|&(_, h)| h)
        .max()
        .unwrap_or(DEFAULT_CELL_SIZE.1) as i32;

    let gap = gap.max(0);
    let header_h = header_h.max(0);
    let raw_w = cell_w * cols as i32 + gap * (cols as i32 + 1);
    let raw_h = (cell_h + header_h) * rows as i32 + gap * (rows as i32 + 1);

    let (w, h) = match work_area {
        Some((mw, mh)) if mw > 0 && mh > 0 => {
            // Leave a modest margin around a multi-cell mosaic so window chrome
            // and the taskbar stay clear.
            let max_w = ((mw as i64 * 85) / 100).max(MIN_GRID_CLIENT_SIZE.0 as i64) as i32;
            let max_h = ((mh as i64 * 85) / 100).max(MIN_GRID_CLIENT_SIZE.1 as i64) as i32;
            clamp_aspect_size(raw_w, raw_h, max_w, max_h)
        }
        _ => (raw_w, raw_h),
    };
    (w.max(MIN_GRID_CLIENT_SIZE.0), h.max(MIN_GRID_CLIENT_SIZE.1))
}

/// Frame pacing helper for one target pull loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FramePacer {
    fps: u32,
    interval: Duration,
}

impl FramePacer {
    pub fn new(fps: u32) -> Self {
        let clamped = fps.clamp(MIN_FPS, MAX_FPS);
        let interval = Duration::from_micros(1_000_000 / u64::from(clamped));
        Self {
            fps: clamped,
            interval,
        }
    }

    pub const fn fps(self) -> u32 {
        self.fps
    }

    /// When to ask for the next frame, given when this one was `due` and the
    /// time `now`. Counting from `due` makes up for waits that Windows
    /// stretches to its timer tick; one that is a whole frame late starts
    /// over from `now` instead of asking for a burst.
    pub fn next_due(self, due: Instant, now: Instant) -> Instant {
        let next = due + self.interval;
        if next + self.interval < now {
            now
        } else {
            next
        }
    }

    /// Backoff delay while waiting for a window to appear, restore, or
    /// reconnect. Caps at 250 ms so state transitions remain responsive.
    pub fn idle_backoff(consecutive_misses: u32) -> Duration {
        match consecutive_misses {
            0 => Duration::from_millis(50),
            1 => Duration::from_millis(100),
            2 => Duration::from_millis(175),
            _ => Duration::from_millis(250),
        }
    }
}

/// Live state of one cell in the viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CellStatus {
    Waiting,
    Live,
    Minimized,
    Closed,
    Disconnected,
}

impl CellStatus {
    pub const fn overlay_text(self) -> &'static str {
        match self {
            Self::Waiting => "Waiting for window...",
            Self::Live => "",
            Self::Minimized => "Minimized",
            Self::Closed => "Closed",
            Self::Disconnected => "Agent disconnected",
        }
    }

    pub const fn report_name(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Live => "live",
            Self::Minimized => "minimized",
            Self::Closed => "closed",
            Self::Disconnected => "disconnected",
        }
    }
}

/// Whether every target has ended and the viewer should exit.
pub fn all_targets_closed(statuses: &[CellStatus]) -> bool {
    !statuses.is_empty() && statuses.iter().all(|s| *s == CellStatus::Closed)
}

/// Detects a minimized Win32 window from `WindowInfo`.
///
/// Minimized windows stay `visible == true`, move to (-32000, -32000), and
/// report a 0x0 client rectangle.
pub fn is_minimized_window(w: &WindowInfo) -> bool {
    w.visible
        && ((w.left <= MINIMIZED_COORD_THRESHOLD && w.top <= MINIMIZED_COORD_THRESHOLD)
            || (w.client_width == 0 && w.client_height == 0))
}

/// Detects a minimized window from `FrameInfo.origin` on the screenshot hot
/// path without needing an extra `Windows` RPC.
pub const fn is_minimized_origin(origin: [i32; 2]) -> bool {
    origin[0] <= MINIMIZED_COORD_THRESHOLD && origin[1] <= MINIMIZED_COORD_THRESHOLD
}

/// Returns the window's usable `(width, height)` for initial sizing, or `None`
/// if it is minimized or empty.
pub fn target_window_size(w: &WindowInfo, client_area: bool) -> Option<(u32, u32)> {
    if is_minimized_window(w) {
        return None;
    }
    let (ww, wh) = if client_area && w.client_width > 0 && w.client_height > 0 {
        (w.client_width, w.client_height)
    } else {
        (w.width, w.height)
    };
    (ww > 0 && wh > 0).then_some((ww as u32, wh as u32))
}

/// Picks the best window in `windows` matching a viewer target.
///
/// Mirrors `process::select_window` on the client side using `WindowInfo`'s
/// `run_id` and `process_name`, but also retains minimized visible windows so
/// the viewer can report "Minimized" instead of "Waiting" or "Closed".
pub fn select_matching_window<'a>(
    windows: &'a [WindowInfo],
    hwnd: Option<isize>,
    run_id: Option<&str>,
    process: Option<&str>,
) -> Option<&'a WindowInfo> {
    if let Some(target_hwnd) = hwnd {
        return windows.iter().find(|w| w.hwnd == target_hwnd);
    }
    if run_id.is_none() && process.is_none() {
        return None;
    }

    let mut candidates: Vec<&WindowInfo> = windows
        .iter()
        .filter(|w| {
            let run_ok = match run_id {
                Some(id) => w.run_id.as_deref() == Some(id),
                None => true,
            };
            let proc_ok = match process {
                Some(p) => process_name_matches(&w.process_name, p),
                None => true,
            };
            let has_area = (w.width > 0 && w.height > 0) || is_minimized_window(w);
            run_ok && proc_ok && has_area
        })
        .collect();

    // If a run owns multiple windows and none matched `process` (e.g. a
    // launcher profile whose child window has a different executable), fall
    // back to any window owned by that run.
    if candidates.is_empty()
        && let Some(id) = run_id
        && process.is_some()
    {
        candidates = windows
            .iter()
            .filter(|w| {
                w.run_id.as_deref() == Some(id)
                    && ((w.width > 0 && w.height > 0) || is_minimized_window(w))
            })
            .collect();
    }

    candidates.sort_by_key(|w| {
        let minimized = is_minimized_window(w);
        let area = i64::from(w.width.max(0)) * i64::from(w.height.max(0));
        (!w.visible, minimized, -area)
    });
    candidates.into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_window(
        hwnd: isize,
        proc_name: &str,
        title: &str,
        w: i32,
        h: i32,
        run_id: Option<&str>,
        run_label: Option<&str>,
    ) -> WindowInfo {
        WindowInfo {
            hwnd,
            pid: 100,
            process_name: proc_name.into(),
            title: title.into(),
            visible: true,
            left: 10,
            top: 20,
            width: w,
            height: h,
            client_left: 18,
            client_top: 50,
            client_width: (w - 16).max(0),
            client_height: (h - 38).max(0),
            run_id: run_id.map(str::to_string),
            run_label: run_label.map(str::to_string),
            controller: None,
        }
    }

    #[test]
    fn builds_single_and_combined_target_specs() {
        let s = build_target_specs(&["fl27".into()], &[], &[], &[]).unwrap();
        assert_eq!(
            s,
            vec![TargetSpec::Profile {
                profile: "fl27".into()
            }]
        );

        let multi_inst = build_target_specs(
            &["fl27".into()],
            &["a".into(), "b".into(), "c".into()],
            &[],
            &[],
        )
        .unwrap();
        assert_eq!(
            multi_inst,
            vec![
                TargetSpec::ProfileInstance {
                    profile: "fl27".into(),
                    instance: "a".into(),
                },
                TargetSpec::ProfileInstance {
                    profile: "fl27".into(),
                    instance: "b".into(),
                },
                TargetSpec::ProfileInstance {
                    profile: "fl27".into(),
                    instance: "c".into(),
                },
            ]
        );

        let combined =
            build_target_specs(&["fl27".into()], &["b".into()], &["r1-2".into()], &[0x1234])
                .unwrap();
        assert_eq!(
            combined,
            vec![
                TargetSpec::ProfileInstance {
                    profile: "fl27".into(),
                    instance: "b".into(),
                },
                TargetSpec::Run {
                    run_id: "r1-2".into(),
                },
                TargetSpec::Hwnd { hwnd: 0x1234 },
            ]
        );

        let two_profiles =
            build_target_specs(&["fl27".into(), "notepad".into()], &[], &[], &[]).unwrap();
        assert_eq!(two_profiles.len(), 2);
    }

    #[test]
    fn rejects_invalid_target_combinations() {
        assert!(build_target_specs(&[], &[], &[], &[]).is_err());
        assert!(build_target_specs(&[], &["b".into()], &[], &[]).is_err());
        assert!(
            build_target_specs(&["fl27".into(), "notepad".into()], &["b".into()], &[], &[])
                .is_err()
        );
        assert!(build_target_specs(&["fl27".into()], &["a".into(), "A".into()], &[], &[]).is_err());
        assert!(build_target_specs(&["fl27".into()], &["bad name".into()], &[], &[]).is_err());
        assert!(build_target_specs(&[], &[], &["r1-1".into(), "r1-1".into()], &[]).is_err());
        assert!(build_target_specs(&[], &[], &[], &[42, 42]).is_err());
    }

    #[test]
    fn formats_labels_and_window_titles() {
        assert_eq!(
            format_target_label(Some("fl27@b"), Some("FL_2027.exe"), Some("Game"), "r1-2"),
            "fl27@b"
        );
        assert_eq!(
            format_target_label(None, Some("notepad.exe"), Some("notes.txt"), "hwnd 1"),
            "notepad.exe"
        );
        assert_eq!(
            format_target_label(Some("  "), Some("game.exe"), Some(""), "hwnd 1"),
            "game.exe"
        );
        assert_eq!(
            format_target_label(None, None, Some("Untitled"), "hwnd 1"),
            "Untitled"
        );
        assert_eq!(format_target_label(None, None, None, "hwnd 99"), "hwnd 99");

        assert_eq!(format_window_title(&["fl27".into()]), "vink view - fl27");
        assert_eq!(
            format_window_title(&["fl27".into(), "fl27@b".into()]),
            "vink view - fl27, fl27@b"
        );
        assert_eq!(format_window_title(&[]), "vink view");
    }

    #[test]
    fn single_target_layout_has_no_header_and_fills_canvas() {
        let grid = compute_grid(1, 1280, 720, 26, 6, (16, 9));
        assert_eq!((grid.cols, grid.rows), (1, 1));
        assert_eq!(grid.cells.len(), 1);
        assert_eq!(grid.cells[0].header, None);
        assert_eq!(grid.cells[0].outer, Rect::new(0, 0, 1280, 720));
        assert_eq!(grid.cells[0].content, Rect::new(0, 0, 1280, 720));
    }

    #[test]
    fn grid_layout_adapts_to_count_and_aspect_without_overlap() {
        // Two 16:9 targets in a landscape window -> 2x1 side by side.
        let g2_wide = compute_grid(2, 1600, 500, 24, 6, (16, 9));
        assert_eq!((g2_wide.cols, g2_wide.rows), (2, 1));
        assert_eq!(g2_wide.cells.len(), 2);
        assert!(g2_wide.cells[0].header.is_some());
        assert!(g2_wide.cells[0].outer.right() <= g2_wide.cells[1].outer.x);

        // Two 16:9 targets in a tall narrow window -> 1x2 stacked.
        let g2_tall = compute_grid(2, 500, 1000, 24, 6, (16, 9));
        assert_eq!((g2_tall.cols, g2_tall.rows), (1, 2));
        assert!(g2_tall.cells[0].outer.bottom() <= g2_tall.cells[1].outer.y);

        // Three and four targets in 1280x720 -> 2x2.
        let g3 = compute_grid(3, 1280, 720, 24, 6, (16, 9));
        assert_eq!((g3.cols, g3.rows), (2, 2));
        assert_eq!(g3.cells.len(), 3);

        let g4 = compute_grid(4, 1280, 720, 24, 6, (16, 9));
        assert_eq!((g4.cols, g4.rows), (2, 2));
        for cell in &g4.cells {
            assert!(cell.outer.x >= 0 && cell.outer.y >= 0);
            assert!(cell.outer.right() <= 1280 && cell.outer.bottom() <= 720);
            let hdr = cell.header.unwrap();
            assert_eq!(hdr.y + hdr.height, cell.content.y);
            assert_eq!(hdr.height + cell.content.height, cell.outer.height);
        }
    }

    #[test]
    fn letterbox_preserves_aspect_and_stays_inside_dst() {
        let dst = Rect::new(10, 20, 800, 600);

        // 16:9 inside 4:3 -> letterboxed top/bottom.
        let r = fit_letterbox(dst, 1280, 720);
        assert_eq!(r.width, 800);
        assert_eq!(r.height, 450);
        assert_eq!(r.x, 10);
        assert_eq!(r.y, 20 + 75);

        // 4:3 inside 16:9 -> pillarboxed left/right.
        let wide = Rect::new(0, 0, 1280, 720);
        let p = fit_letterbox(wide, 800, 600);
        assert_eq!(p.height, 720);
        assert_eq!(p.width, 960);
        assert_eq!(p.x, 160);
        assert_eq!(p.y, 0);

        // Exact match -> fills completely.
        let exact = fit_letterbox(wide, 1280, 720);
        assert_eq!(exact, wide);

        // Zero inputs -> empty rect.
        assert!(fit_letterbox(dst, 0, 720).is_empty());
        assert!(fit_letterbox(Rect::new(0, 0, 0, 100), 100, 100).is_empty());
    }

    #[test]
    fn initial_size_matches_single_app_and_clamps_to_work_area() {
        assert_eq!(
            initial_client_size(1, &[(1280, 720)], 26, 6, Some((1920, 1040))),
            (1280, 720)
        );
        // Oversized single app scales proportionally into work area.
        let (w, h) = initial_client_size(1, &[(3840, 2160)], 26, 6, Some((1920, 1000)));
        assert!(w <= 1920 && h <= 1000);
        assert!((w as f64 / h as f64 - 16.0 / 9.0).abs() < 0.02);

        // Unknown single target uses fallback size.
        assert_eq!(
            initial_client_size(1, &[], 26, 6, Some((1920, 1040))),
            DEFAULT_SINGLE_SIZE
        );

        // Two 1280x720 targets clamp proportionally to 85% of work area.
        let (gw, gh) =
            initial_client_size(2, &[(1280, 720), (1280, 720)], 26, 6, Some((1920, 1040)));
        assert!(gw <= (1920 * 85) / 100 + 1);
        assert!(gh <= (1040 * 85) / 100 + 1);
    }

    #[test]
    fn frame_pacer_clamps_fps_and_computes_sleep() {
        assert_eq!(FramePacer::new(0).fps(), MIN_FPS);
        assert_eq!(FramePacer::new(120).fps(), MAX_FPS);

        let p30 = FramePacer::new(30);
        assert_eq!(p30.interval, Duration::from_micros(33_333));
        let due = Instant::now();
        let after = |ms| due + Duration::from_millis(ms);
        let next = due + p30.interval;
        assert_eq!(p30.next_due(due, after(10)), next);
        assert_eq!(
            p30.next_due(due, after(40)),
            next,
            "a short delay is made up"
        );
        assert_eq!(
            p30.next_due(due, after(500)),
            after(500),
            "a long one is not"
        );

        assert_eq!(FramePacer::idle_backoff(0), Duration::from_millis(50));
        assert_eq!(FramePacer::idle_backoff(10), Duration::from_millis(250));
    }

    #[test]
    fn detects_minimized_and_closed_states() {
        let mut win = sample_window(1, "notepad.exe", "Note", 800, 600, None, None);
        assert!(!is_minimized_window(&win));
        assert_eq!(target_window_size(&win, false), Some((800, 600)));
        assert_eq!(target_window_size(&win, true), Some((784, 562)));

        win.left = -32_000;
        win.top = -32_000;
        win.width = 160;
        win.height = 28;
        win.client_width = 0;
        win.client_height = 0;
        assert!(is_minimized_window(&win));
        assert!(is_minimized_origin([-32_000, -32_000]));
        assert!(!is_minimized_origin([0, 0]));
        assert_eq!(target_window_size(&win, false), None);

        assert!(!all_targets_closed(&[]));
        assert!(!all_targets_closed(&[CellStatus::Closed, CellStatus::Live]));
        assert!(!all_targets_closed(&[
            CellStatus::Closed,
            CellStatus::Minimized
        ]));
        assert!(all_targets_closed(&[
            CellStatus::Closed,
            CellStatus::Closed
        ]));
    }

    #[test]
    fn selects_matching_window_by_hwnd_run_or_process() {
        let mut min_win = sample_window(20, "game.exe", "Game", 160, 28, Some("r1-2"), Some("g@b"));
        min_win.left = -32_000;
        min_win.top = -32_000;
        min_win.client_width = 0;
        min_win.client_height = 0;

        let windows = vec![
            sample_window(10, "game.exe", "Game A", 1280, 720, Some("r1-1"), Some("g")),
            min_win,
            sample_window(30, "notepad.exe", "Notes", 600, 400, None, None),
        ];

        assert!(select_matching_window(&windows, None, None, None).is_none());
        assert_eq!(
            select_matching_window(&windows, Some(30), None, None).map(|w| w.hwnd),
            Some(30)
        );
        assert_eq!(
            select_matching_window(&windows, None, Some("r1-2"), Some("game.exe")).map(|w| w.hwnd),
            Some(20)
        );
        assert_eq!(
            select_matching_window(&windows, None, None, Some("notepad")).map(|w| w.hwnd),
            Some(30)
        );
        // Run fallback when launcher process differs from window process.
        assert_eq!(
            select_matching_window(&windows, None, Some("r1-1"), Some("launcher.exe"))
                .map(|w| w.hwnd),
            Some(10)
        );
    }
}
