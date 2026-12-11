//! Windows of other processes on top of a run's app.
//!
//! The Windows Firewall prompt, for example, belongs to a Windows process: it
//! is not among the run's windows nor in a capture of the app's window, but it
//! hides the app on screen and takes the clicks sent there. vink reports such
//! windows and leaves them alone, since answering them is the user's decision.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, IsIconic, WindowFromPoint};

/// Points checked along each side of the app's window.
const GRID: i32 = 9;

/// The taskbar and the desktop: part of every session, nothing to report.
const SHELL_CLASSES: [&str; 5] = [
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "Progman",
    "WorkerW",
    "#32769",
];

/// A window of a process outside every run, on top of the app's window.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct CoveringWindow {
    pub hwnd: isize,
    pub pid: u32,
    pub process_name: String,
    pub title: String,
    /// Roughly how much of the app's window it covers.
    pub covered_pct: u32,
}

/// The centers of a `GRID` x `GRID` division of a rectangle.
fn grid(left: i32, top: i32, width: i32, height: i32) -> Vec<(i32, i32)> {
    let at = |start: i32, size: i32, i: i32| start + size * (2 * i + 1) / (2 * GRID);
    (0..GRID)
        .flat_map(|row| (0..GRID).map(move |col| (at(left, width, col), at(top, height, row))))
        .collect()
}

/// How often each window other than `target` was found, most often first.
fn tally(hits: &[isize], target: isize) -> Vec<(isize, u32)> {
    let mut counts: HashMap<isize, u32> = HashMap::new();
    for &h in hits.iter().filter(|&&h| h != 0 && h != target) {
        *counts.entry(h).or_default() += 1;
    }
    let mut out: Vec<_> = counts.into_iter().collect();
    out.sort_by_key(|&(hwnd, n)| (std::cmp::Reverse(n), hwnd));
    out
}

fn is_shell(hwnd: isize) -> bool {
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(HWND(hwnd as *mut _), &mut buf) }.max(0) as usize;
    let class = String::from_utf16_lossy(&buf[..len]);
    SHELL_CLASSES.contains(&class.as_str())
}

/// The windows on top of the main window of `pids`, except those of any run:
/// the app's own dialogs and the copies next to it are expected.
pub fn covering_windows(pids: &[u32]) -> Vec<CoveringWindow> {
    if pids.is_empty() {
        return Vec::new();
    }
    let windows = crate::process::list_windows(false);
    let Some(main) = windows
        .iter()
        .filter(|w| w.visible && w.width > 0 && w.height > 0 && pids.contains(&w.pid))
        .filter(|w| !unsafe { IsIconic(HWND(w.hwnd as *mut _)) }.as_bool())
        .max_by_key(|w| w.width * w.height)
    else {
        return Vec::new();
    };
    let points = grid(main.left, main.top, main.width, main.height);
    // It skips what lets clicks through, such as GPU overlays.
    let hits: Vec<isize> = points
        .iter()
        .map(|&(x, y)| {
            let under = unsafe { WindowFromPoint(POINT { x, y }) };
            if under.0.is_null() {
                0
            } else {
                crate::provenance::root(under).0 as isize
            }
        })
        .collect();
    tally(&hits, main.hwnd)
        .into_iter()
        .filter_map(|(hwnd, n)| {
            let w = windows.iter().find(|w| w.hwnd == hwnd)?;
            (w.run_id.is_none() && !pids.contains(&w.pid) && !is_shell(hwnd)).then(|| {
                CoveringWindow {
                    hwnd,
                    pid: w.pid,
                    process_name: w.process_name.clone(),
                    title: w.title.clone(),
                    covered_pct: (n * 100).div_ceil(points.len() as u32),
                }
            })
        })
        .collect()
}

/// What to tell the user about a covering window.
pub fn describe(w: &CoveringWindow) -> String {
    let process = if w.process_name.is_empty() {
        format!("pid {}", w.pid)
    } else {
        w.process_name.clone()
    };
    format!(
        "Another window is on top of the app: \"{}\" ({process}, about {}% of it). It takes the clicks sent there. vink does not answer it: if it is a Windows Firewall or permission prompt, the answer is the user's decision (open the preview from the vink icon in the notification area).",
        w.title, w.covered_pct
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_points_stay_inside_the_window() {
        let points = grid(100, 50, 640, 480);
        assert_eq!(points.len(), (GRID * GRID) as usize);
        assert!(
            points
                .iter()
                .all(|&(x, y)| (100..740).contains(&x) && (50..530).contains(&y))
        );
        assert_eq!(points[points.len() / 2], (420, 290));
    }

    #[test]
    fn other_windows_are_counted_most_covering_first() {
        assert_eq!(tally(&[7, 7, 0, 9, 8, 8], 7), [(8, 2), (9, 1)]);
        assert!(tally(&[7, 0], 7).is_empty());
    }

    #[test]
    fn the_message_names_the_window_and_its_process() {
        let mut w = CoveringWindow {
            hwnd: 1,
            pid: 42,
            process_name: "prompt.exe".into(),
            title: "Windows Security".into(),
            covered_pct: 12,
        };
        let text = describe(&w);
        assert!(text.contains("\"Windows Security\" (prompt.exe, about 12% of it)"));
        w.process_name.clear();
        assert!(describe(&w).contains("(pid 42,"));
    }
}
