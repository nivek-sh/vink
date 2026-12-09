//! Opt-in local usage metrics.
//!
//! When enabled with `vink metrics enable`, each CLI command and MCP tool call
//! appends one JSON line to `%LOCALAPPDATA%\vink\metrics.jsonl`: when it ran,
//! its name, whether it succeeded and how long it took. Nothing else is
//! recorded (no arguments, paths or error text) and nothing leaves the
//! machine. `vink metrics show` summarizes the file, which helps when
//! reporting flaky or slow commands.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// The log is rotated to `metrics.old.jsonl` past this size.
const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Event {
    /// Unix time in seconds.
    pub ts: u64,
    /// `cli` or `mcp`.
    pub source: String,
    pub name: String,
    pub ok: bool,
    pub ms: u64,
}

fn dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("vink"))
}

fn flag_path() -> Option<PathBuf> {
    dir().map(|d| d.join("metrics-enabled"))
}

fn log_path() -> Option<PathBuf> {
    dir().map(|d| d.join("metrics.jsonl"))
}

fn old_log_path() -> Option<PathBuf> {
    dir().map(|d| d.join("metrics.old.jsonl"))
}

pub fn enabled() -> bool {
    flag_path().is_some_and(|p| p.exists())
}

pub fn set_enabled(on: bool) -> Result<()> {
    let flag = flag_path().context("LOCALAPPDATA is not set")?;
    if on {
        fs::create_dir_all(flag.parent().unwrap())?;
        fs::write(
            &flag,
            "Delete this file or run `vink metrics disable` to stop recording.\n",
        )?;
    } else if flag.exists() {
        fs::remove_file(&flag)?;
    }
    Ok(())
}

pub fn clear() -> Result<()> {
    for p in [log_path(), old_log_path()].into_iter().flatten() {
        if p.exists() {
            fs::remove_file(&p).with_context(|| format!("Could not delete {}", p.display()))?;
        }
    }
    Ok(())
}

/// Appends one event if metrics are enabled. Failures are ignored: metrics
/// must never break a command.
pub fn record(source: &str, name: &str, ok: bool, elapsed: Duration) {
    if !enabled() {
        return;
    }
    let (Some(path), Some(old)) = (log_path(), old_log_path()) else {
        return;
    };
    let event = Event {
        ts: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        source: source.into(),
        name: name.into(),
        ok,
        ms: elapsed.as_millis() as u64,
    };
    let Ok(line) = serde_json::to_string(&event) else {
        return;
    };
    if fs::metadata(&path).is_ok_and(|m| m.len() > MAX_LOG_BYTES) {
        let _ = fs::rename(&path, &old);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{line}");
    }
}

fn read_events() -> Vec<Event> {
    [old_log_path(), log_path()]
        .into_iter()
        .flatten()
        .filter_map(|p| fs::read_to_string(p).ok())
        .flat_map(|text| {
            text.lines()
                .filter_map(|l| serde_json::from_str::<Event>(l).ok())
                .collect::<Vec<_>>()
        })
        .collect()
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Stats {
    pub source: String,
    pub name: String,
    pub calls: usize,
    pub failures: usize,
    pub p50_ms: u64,
    pub p95_ms: u64,
    pub max_ms: u64,
}

fn percentile(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// Per-command call counts, failures and durations, most used first.
pub fn summarize(events: &[Event]) -> Vec<Stats> {
    let mut groups: BTreeMap<(String, String), Vec<&Event>> = BTreeMap::new();
    for e in events {
        groups
            .entry((e.source.clone(), e.name.clone()))
            .or_default()
            .push(e);
    }
    let mut stats: Vec<Stats> = groups
        .into_iter()
        .map(|((source, name), evs)| {
            let mut ms: Vec<u64> = evs.iter().map(|e| e.ms).collect();
            ms.sort_unstable();
            Stats {
                source,
                name,
                calls: evs.len(),
                failures: evs.iter().filter(|e| !e.ok).count(),
                p50_ms: percentile(&ms, 0.5),
                p95_ms: percentile(&ms, 0.95),
                max_ms: ms.last().copied().unwrap_or(0),
            }
        })
        .collect();
    stats.sort_by(|a, b| b.calls.cmp(&a.calls).then_with(|| a.name.cmp(&b.name)));
    stats
}

pub fn show() -> serde_json::Value {
    let events = read_events();
    serde_json::json!({
        "enabled": enabled(),
        "log": log_path().map(|p| p.display().to_string()),
        "events": events.len(),
        "commands": summarize(&events),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(source: &str, name: &str, ok: bool, ms: u64) -> Event {
        Event {
            ts: 0,
            source: source.into(),
            name: name.into(),
            ok,
            ms,
        }
    }

    #[test]
    fn summarizes_per_command() {
        let mut events: Vec<Event> = (1..=10)
            .map(|i| ev("mcp", "vink_click", true, i * 10))
            .collect();
        events.push(ev("mcp", "vink_click", false, 500));
        events.push(ev("cli", "up", true, 3000));
        let stats = summarize(&events);
        assert_eq!(stats[0].name, "vink_click");
        assert_eq!(stats[0].calls, 11);
        assert_eq!(stats[0].failures, 1);
        assert_eq!(stats[0].p50_ms, 60);
        assert_eq!(stats[0].max_ms, 500);
        assert_eq!(stats[1].name, "up");
        assert_eq!(stats[1].p95_ms, 3000);
    }

    #[test]
    fn events_round_trip_as_json_lines() {
        let e = ev("cli", "screenshot", false, 42);
        let line = serde_json::to_string(&e).unwrap();
        assert!(!line.contains('\n'));
        assert_eq!(serde_json::from_str::<Event>(&line).unwrap(), e);
    }

    #[test]
    fn percentile_of_empty_is_zero() {
        assert_eq!(percentile(&[], 0.5), 0);
    }
}
