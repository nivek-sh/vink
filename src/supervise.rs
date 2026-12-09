//! `vink agent --supervise`: restarts the agent when it crashes.
//!
//! The agent is the start program of the Child Session, so without a
//! supervisor a crash leaves the session without anyone to drive it. The
//! supervisor runs the agent as a child process and starts it again after an
//! abnormal exit, backing off and giving up when it keeps crashing.
//!
//! It stops for good when the agent exits cleanly (a `shutdown` request, or
//! `--only-child-session` in the console session) or when another agent
//! already serves the pipe.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::agent::send_request_with_timeout;
use crate::protocol::{AgentRequest, AgentResponse};

/// Restarts allowed within [`RestartPolicy::window`] before giving up.
const MAX_RESTARTS: usize = 5;
const RESTART_WINDOW: Duration = Duration::from_secs(60);

/// Decides whether and when to restart after a crash.
pub struct RestartPolicy {
    recent: VecDeque<Instant>,
    max: usize,
    window: Duration,
}

impl Default for RestartPolicy {
    fn default() -> Self {
        Self {
            recent: VecDeque::new(),
            max: MAX_RESTARTS,
            window: RESTART_WINDOW,
        }
    }
}

impl RestartPolicy {
    /// Records a crash at `now`. Returns how long to wait before restarting,
    /// or None when the agent crashed too often to keep trying.
    pub fn on_crash(&mut self, now: Instant) -> Option<Duration> {
        while self
            .recent
            .front()
            .is_some_and(|t| now.duration_since(*t) >= self.window)
        {
            self.recent.pop_front();
        }
        if self.recent.len() >= self.max {
            return None;
        }
        self.recent.push_back(now);
        // 1s, 2s, 4s, 8s, ... capped at 15s.
        let exp = (self.recent.len() - 1).min(4) as u32;
        Some(Duration::from_secs(1 << exp).min(Duration::from_secs(15)))
    }
}

/// The agent's own arguments, without `--supervise`.
pub fn child_args(args: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    args.into_iter().filter(|a| a != "--supervise").collect()
}

fn agent_answers(port: u16) -> bool {
    matches!(
        send_request_with_timeout(port, &AgentRequest::Ping, Duration::from_millis(500)),
        Ok(AgentResponse::Ok { .. })
    )
}

pub fn run_supervised(port: u16, args: Vec<OsString>) -> Result<()> {
    let exe = std::env::current_exe().context("Could not locate vink.exe")?;
    let mut policy = RestartPolicy::default();
    loop {
        let status = Command::new(&exe)
            .args(&args)
            .status()
            .with_context(|| format!("Failed to start {}", exe.display()))?;
        if status.success() {
            return Ok(());
        }
        if agent_answers(port) {
            eprintln!("[vink-supervisor] Another vink-agent serves instance {port}; exiting.");
            return Ok(());
        }
        let Some(delay) = policy.on_crash(Instant::now()) else {
            bail!(
                "vink-agent exited abnormally {MAX_RESTARTS} times within {}s ({status}); not restarting it again",
                RESTART_WINDOW.as_secs()
            );
        };
        eprintln!(
            "[vink-supervisor] vink-agent exited ({status}); restarting in {}s",
            delay.as_secs()
        );
        std::thread::sleep(delay);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backs_off_then_gives_up() {
        let mut p = RestartPolicy::default();
        let t0 = Instant::now();
        let delays: Vec<_> = (0..5)
            .map(|i| p.on_crash(t0 + Duration::from_secs(i)))
            .collect();
        assert_eq!(
            delays,
            [1, 2, 4, 8, 15].map(|s| Some(Duration::from_secs(s)))
        );
        assert_eq!(p.on_crash(t0 + Duration::from_secs(10)), None);
    }

    #[test]
    fn forgets_crashes_outside_the_window() {
        let mut p = RestartPolicy::default();
        let t0 = Instant::now();
        for i in 0..5 {
            p.on_crash(t0 + Duration::from_secs(i));
        }
        // A minute after the first crash only four remain in the window.
        assert_eq!(
            p.on_crash(t0 + Duration::from_secs(60)),
            Some(Duration::from_secs(15))
        );
        // Much later the agent gets a fresh budget.
        assert_eq!(
            p.on_crash(t0 + Duration::from_secs(600)),
            Some(Duration::from_secs(1))
        );
    }

    #[test]
    fn drops_only_the_supervise_flag() {
        let args = child_args(
            ["agent", "--supervise", "--port", "5"]
                .iter()
                .map(OsString::from),
        );
        assert_eq!(args, ["agent", "--port", "5"]);
    }
}
