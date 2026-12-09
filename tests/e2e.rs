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
//! Set VINK_E2E_SHUTDOWN=1 to also log the session off at the end.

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
