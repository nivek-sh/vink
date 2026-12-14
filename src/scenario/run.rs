//! Runs a scenario file: brings the session up, does its steps (`steps.rs`)
//! and reports. With `[limits]` it does them several times, and measures the
//! app after each.
//!
//! While a scenario runs, a background thread keeps the last few frames of
//! the target. When a step fails, those frames and a final screenshot are
//! written to the artifacts folder, so you can see what led to the failure.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;

use super::report::{ScenarioReport, StepReport, TestOptions};
use super::steps::{Context, run_steps};
use super::{Scenario, load};
use crate::bench::{self, Started};
use crate::frames::{Shot, capture};
use crate::limits::{Judged, Limits, Measurement, Series, Verdict};
use crate::ops::{ResolvedTarget, UpOptions, WindowTarget};
use crate::protocol::CaptureMethod;
use crate::replay::Session;

fn safe_name(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The target in full size, unless `max_width` says otherwise.
pub fn shot(t: &ResolvedTarget, max_width: Option<u32>) -> Shot {
    let mut shot = Shot::new(t, max_width, CaptureMethod::Auto);
    shot.max_width = max_width;
    shot
}

/// Keeps the most recent frames of the target while a scenario runs.
struct FrameRing {
    stop: Arc<AtomicBool>,
    frames: Arc<Mutex<VecDeque<PathBuf>>>,
    handle: Option<std::thread::JoinHandle<()>>,
    dir: PathBuf,
}

impl FrameRing {
    fn start(target: WindowTarget, port: u16, keep: usize, interval: Duration) -> Option<Self> {
        if keep == 0 {
            return None;
        }
        let dir = std::env::temp_dir()
            .join("vink")
            .join(format!("ring-{}", std::process::id()));
        fs::create_dir_all(&dir).ok()?;
        let stop = Arc::new(AtomicBool::new(false));
        let frames = Arc::new(Mutex::new(VecDeque::new()));
        let (s, f, d) = (stop.clone(), frames.clone(), dir.clone());
        let handle = std::thread::spawn(move || {
            let mut n = 0u64;
            // Found again when it cannot be captured: a step may start the
            // app, or start it again.
            let mut known = None;
            while !s.load(Ordering::Relaxed) {
                let path = d.join(format!("{n:06}.png"));
                let now = known.take().or_else(|| {
                    let t = target.clone().resolve(port).ok()?;
                    Some(shot(&t, Some(800)))
                });
                if let Some(now) = now
                    && capture(&now, Some(path.to_string_lossy().into_owned())).is_ok()
                {
                    known = Some(now);
                    let mut q = f.lock().unwrap_or_else(|e| e.into_inner());
                    q.push_back(path);
                    while q.len() > keep {
                        if let Some(old) = q.pop_front() {
                            let _ = fs::remove_file(old);
                        }
                    }
                }
                n += 1;
                std::thread::sleep(interval);
            }
        });
        Some(Self {
            stop,
            frames,
            handle: Some(handle),
            dir,
        })
    }

    /// Copies the kept frames to `dest` in order.
    fn save(&self, dest: &Path) -> Vec<String> {
        let q = self.frames.lock().unwrap_or_else(|e| e.into_inner());
        if fs::create_dir_all(dest).is_err() {
            return Vec::new();
        }
        q.iter()
            .enumerate()
            .filter_map(|(i, src)| {
                let to = dest.join(format!("frame_{i:02}.png"));
                fs::copy(src, &to).ok().map(|_| to.display().to_string())
            })
            .collect()
    }
}

impl Drop for FrameRing {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

pub fn run_file(path: &Path, opts: &TestOptions) -> Result<ScenarioReport> {
    let scenario = load(path)?;
    let name = scenario.name.clone().unwrap_or_else(|| {
        path.file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    let started = Instant::now();
    let target = &scenario.target;
    let port = crate::ops::load_optional_profile(target.profile.as_deref())?
        .map(|p| p.effective_port(opts.port))
        .unwrap_or(opts.port);
    let cx = Context {
        opts,
        port,
        folder: path.parent().map(Path::to_path_buf).unwrap_or_default(),
        artifacts: opts.artifacts.join(safe_name(&name)),
        env: &|name| std::env::var(name).ok(),
    };

    if scenario.options.up {
        let res = crate::ops::up(
            opts.port,
            &UpOptions {
                profile: target.profile.clone(),
                timeout_ms: 60_000,
                ..Default::default()
            },
        );
        if let Err(e) = res {
            let took = started.elapsed().as_millis() as u64;
            return Ok(ScenarioReport {
                name,
                file: path.display().to_string(),
                passed: false,
                duration_ms: took,
                skipped: scenario.steps.len(),
                steps: vec![StepReport {
                    index: 0,
                    name: "up".into(),
                    ok: false,
                    duration_ms: took,
                    message: Some(format!("{e:#}")),
                    artifacts: Vec::new(),
                }],
                limits: None,
                measurements: Vec::new(),
            });
        }
    }

    let mut live = crate::replay::live();
    let mut once = |s: &mut dyn Session| once(s, &scenario, &cx);
    let ((steps, mut passed, _), limits, measurements) = match &scenario.limits {
        None => (once(&mut live), None, Vec::new()),
        Some(limits) => with_limits(&mut live, port, limits, &mut once),
    };
    if let Some(limits) = &limits {
        passed = limits.verdict == Verdict::Within;
    }
    Ok(ScenarioReport {
        name,
        file: path.display().to_string(),
        passed,
        duration_ms: started.elapsed().as_millis() as u64,
        skipped: scenario.steps.len() - steps.len(),
        steps,
        limits,
        measurements,
    })
}

/// What `run_steps` answers.
type Steps = (Vec<StepReport>, bool, Option<Started>);

/// Does the steps once, and keeps what the target showed if one fails.
fn once(s: &mut dyn Session, scenario: &Scenario, cx: &Context) -> Steps {
    let (target, port) = (&scenario.target, cx.opts.port);
    let ring = FrameRing::start(
        target.clone(),
        port,
        scenario.options.frames_on_failure,
        Duration::from_millis(scenario.options.frame_interval_ms.max(100)),
    );
    let (mut steps, passed, app) = run_steps(s, scenario, cx);
    if let Some(failed) = steps.last_mut().filter(|_| !passed) {
        let dir = cx.artifacts.join(format!("step_{:02}", failed.index));
        if let Some(r) = &ring {
            failed.artifacts = r.save(&dir.join("frames"));
        }
        let last = dir.join("failure.png");
        let _ = fs::create_dir_all(&dir);
        if let Ok(t) = target.clone().resolve(port)
            && capture(&shot(&t, None), Some(last.to_string_lossy().into_owned())).is_ok()
        {
            failed.artifacts.push(last.display().to_string());
        }
    }
    (steps, passed, app)
}

/// Does the steps and measures the app, as many times as the limits ask for.
/// Without a verdict, a step failed and the app did not: there is nothing to
/// judge.
pub(super) fn with_limits(
    s: &mut dyn Session,
    port: u16,
    limits: &Limits,
    once: &mut dyn FnMut(&mut dyn Session) -> Steps,
) -> (Steps, Option<Judged>, Vec<Measurement>) {
    let plan = Limits::plan(Some(limits), None, None, None);
    let mut series = Series::new(plan.times);
    let mut kept: Option<Steps> = None;
    while series.next().is_some() {
        // Nothing but the app may be busy while it is measured, so the
        // frames for the report are kept only until here.
        let done = once(s);
        let passed = done.1;
        let result = match &done.2 {
            Some(app) if passed => bench::measure(s, port, app, plan, true),
            Some(app) => match bench::failed(s, port, app) {
                Ok(Some(failed)) => Ok(failed),
                Ok(None) | Err(_) => return (done, None, series.measurements),
            },
            None => return (done, None, series.measurements),
        };
        let added = series.add(result);
        eprintln!("{}  {}", added.measurement, added.progress());
        // A crash may be within the limits, and then no step failed.
        if passed || kept.is_none() {
            kept = Some(done);
        }
    }
    let judged = limits.judge(&series);
    (kept.unwrap_or_default(), Some(judged), series.measurements)
}
