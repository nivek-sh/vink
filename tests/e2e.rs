//! End-to-end test against a real Child Session.
//!
//! It brings a session up (or reuses the running one), launches Notepad,
//! types into it, takes a screenshot and closes Notepad again. It needs a
//! machine where `vink doctor` passes, so it is skipped unless VINK_E2E=1:
//!
//! ```text
//! $env:VINK_E2E = "1"; cargo test --test e2e -- --nocapture
//! ```
//!
//! Set VINK_E2E_SHUTDOWN=1 to also log the session off at the end, and
//! VINK_E2E_REPAIR=1 to also break a session on purpose and repair it.

use std::process::Command;

use serde_json::Value;

const NOTEPAD: &str = r"C:\Windows\System32\notepad.exe";

fn enabled() -> bool {
    std::env::var("VINK_E2E").is_ok_and(|v| v == "1")
}

fn vink(args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_vink"))
        .args(args)
        .output()
        .expect("failed to run vink");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "vink {args:?} failed ({}):\n{stdout}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("vink {args:?}: not JSON ({e}):\n{stdout}"))
}

#[test]
fn notepad_round_trip() {
    if !enabled() {
        eprintln!("skipped: set VINK_E2E=1 to run against a real Child Session");
        return;
    }

    let up = vink(&["up", "--wait-ms", "60000"]);
    assert!(
        up["agent"]["is_isolated_session"]
            .as_bool()
            .unwrap_or(false),
        "{up}"
    );

    // Start from a clean slate; a missing Notepad is not an error here.
    let _ = Command::new(env!("CARGO_BIN_EXE_vink"))
        .args(["kill", "--process", "notepad.exe"])
        .output();

    let launch = vink(&[
        "launch",
        NOTEPAD,
        "--wait-process",
        "notepad.exe",
        "--timeout-ms",
        "20000",
        "--no-hide-rdp",
    ]);
    assert!(launch["launched_pid"].as_u64().is_some(), "{launch}");

    vink(&[
        "wait-window",
        "--process",
        "notepad.exe",
        "--timeout-ms",
        "20000",
    ]);
    // Windows 11 Notepad reopens the tabs of its last session. Type into a
    // new tab so the test never touches the user's documents.
    vink(&["key", "Ctrl+N", "--process", "notepad.exe"]);
    vink(&["type", "vink e2e", "--process", "notepad.exe"]);

    let frame = std::env::temp_dir().join("vink-e2e-frame.png");
    let shot = vink(&[
        "screenshot",
        "--process",
        "notepad.exe",
        "--client-area",
        "--out",
        frame.to_str().unwrap(),
    ]);
    assert!(shot["width"].as_u64().unwrap_or(0) > 0, "{shot}");
    let png = std::fs::read(&frame).expect("screenshot file missing");
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");

    let status = vink(&["process-status", "--process", "notepad.exe"]);
    assert_eq!(status["running"], true, "{status}");

    // Empty the new tab so Notepad does not restore it next time.
    vink(&["key", "Ctrl+A", "Delete", "--process", "notepad.exe"]);
    vink(&["kill", "--process", "notepad.exe"]);
    vink(&[
        "wait-window",
        "--process",
        "notepad.exe",
        "--gone",
        "--timeout-ms",
        "10000",
    ]);

    if std::env::var("VINK_E2E_SHUTDOWN").is_ok_and(|v| v == "1") {
        vink(&["shutdown"]);
    }
}

/// Stops only the agent, which leaves the host and the Child Session open
/// with nothing answering (what a crash or an old version leaves behind),
/// then checks that `up` points to `--repair` and that `up --repair` brings a
/// working session back. It logs the session off, closing every app in it,
/// so it runs only with VINK_E2E_REPAIR=1. The new session needs autostart
/// (`vink autostart install`) to start its agent.
#[test]
fn repair_after_agent_stops() {
    if !std::env::var("VINK_E2E_REPAIR").is_ok_and(|v| v == "1") {
        eprintln!("skipped: set VINK_E2E_REPAIR=1 (logs the Child Session off)");
        return;
    }

    vink(&["up", "--wait-ms", "60000"]);
    let stopped = vink(&["shutdown", "--keep-session"]);
    assert_eq!(stopped["agent_stopped"], true, "{stopped}");
    let status = vink(&["status"]);
    assert!(status["agent"].is_null(), "{status}");

    let plain = Command::new(env!("CARGO_BIN_EXE_vink"))
        .args(["up", "--wait-ms", "3000"])
        .output()
        .expect("failed to run vink");
    assert!(!plain.status.success());
    assert!(
        String::from_utf8_lossy(&plain.stderr).contains("--repair"),
        "{}",
        String::from_utf8_lossy(&plain.stderr)
    );

    let up = vink(&["up", "--repair", "--wait-ms", "90000"]);
    assert!(
        up["repaired"]["logged_off_sessions"]
            .as_array()
            .is_some_and(|s| !s.is_empty()),
        "{up}"
    );
    assert_eq!(up["agent"]["is_isolated_session"], true, "{up}");
}
