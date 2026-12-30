//! End-to-end tests against a real Child Session.
//!
//! They bring a session up (or reuse the running one) and drive copies of the
//! sample app `dx11-spin`, whose title says what input it got. They need a
//! machine where `vink doctor` passes, so they are skipped unless VINK_E2E=1:
//!
//! ```text
//! $env:VINK_E2E = "1"; cargo test --test e2e -- --nocapture
//! ```
//!
//! Set VINK_E2E_SHUTDOWN=1 to also log the session off at the end, and
//! VINK_E2E_REPAIR=1 to also break a session on purpose and repair it.
//!
//! `dx11-spin` is built on its own with `cargo build --release` in
//! `examples/dx11-spin`, or VINK_E2E_SPIN gives the path of its exe. The tests
//! are skipped without it. An elevated agent must have
//! that exe in its list (`vink allow add`).

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

/// The tests share one session, its input and the names of their copies, so
/// they run one at a time.
static SESSION: Mutex<()> = Mutex::new(());

fn one_at_a_time() -> MutexGuard<'static, ()> {
    SESSION.lock().unwrap_or_else(|e| e.into_inner())
}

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

/// The basic round trip: a session, a launch, keys and text, a screenshot,
/// the process status, and stopping the app.
#[test]
fn launch_drive_capture_and_stop() {
    let _session = one_at_a_time();
    let Some(exe) = spin() else { return };

    let up = vink(&["up", "--timeout-ms", "60000"]);
    assert!(
        up["agent"]["is_isolated_session"]
            .as_bool()
            .unwrap_or(false),
        "{up}"
    );
    let a = Copy::launch(&exe, "e2e-round", "session");
    a.vink(&["key", "Right"]);
    a.vink(&["type", "ab"]);
    a.shows(&["player 220,200", "input 3 "]);

    let frame = std::env::temp_dir().join("vink-e2e-frame.png");
    let shot = a.vink(&[
        "screenshot",
        "--client-area",
        "--out",
        frame.to_str().unwrap(),
    ]);
    assert!(shot["width"].as_u64().unwrap_or(0) > 0, "{shot}");
    let png = std::fs::read(&frame).expect("screenshot file missing");
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    let _ = std::fs::remove_file(&frame);

    let status = a.vink(&["process-status"]);
    assert_eq!(status["running"], true, "{status}");

    a.vink(&["stop"]);
    a.vink(&["wait-window", "--gone", "--timeout-ms", "10000"]);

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
    let _session = one_at_a_time();
    if !std::env::var("VINK_E2E_REPAIR").is_ok_and(|v| v == "1") {
        eprintln!("skipped: set VINK_E2E_REPAIR=1 (logs the Child Session off)");
        return;
    }

    vink(&["up", "--timeout-ms", "60000"]);
    let stopped = vink(&["shutdown", "--keep-session"]);
    assert_eq!(stopped["agent_stopped"], true, "{stopped}");
    let status = vink(&["status"]);
    assert!(status["agent"].is_null(), "{status}");

    let plain = Command::new(env!("CARGO_BIN_EXE_vink"))
        .args(["up", "--timeout-ms", "3000"])
        .output()
        .expect("failed to run vink");
    assert!(!plain.status.success());
    assert!(
        String::from_utf8_lossy(&plain.stderr).contains("--repair"),
        "{}",
        String::from_utf8_lossy(&plain.stderr)
    );

    let up = vink(&["up", "--repair", "--timeout-ms", "90000"]);
    assert!(
        up["repaired"]["logged_off_sessions"]
            .as_array()
            .is_some_and(|s| !s.is_empty()),
        "{up}"
    );
    assert_eq!(up["agent"]["is_isolated_session"], true, "{up}");
}

/// `dx11-spin.exe`, when the tests with two copies can run.
fn spin() -> Option<String> {
    if !enabled() {
        eprintln!("skipped: set VINK_E2E=1 to run against a real Child Session");
        return None;
    }
    let built = concat!(
        env!("CARGO_MANIFEST_DIR"),
        r"\examples\dx11-spin\target\release\dx11-spin.exe"
    );
    let exe = std::env::var_os("VINK_E2E_SPIN").map_or_else(|| built.into(), PathBuf::from);
    if !exe.is_file() {
        eprintln!("skipped: {} does not exist", exe.display());
        return None;
    }
    Some(exe.display().to_string())
}

/// A running copy of dx11-spin, stopped when dropped.
struct Copy {
    run: String,
}

impl Drop for Copy {
    fn drop(&mut self) {
        let _ = Command::new(env!("CARGO_BIN_EXE_vink"))
            .args(["stop", "--run", &self.run])
            .output();
    }
}

impl Copy {
    fn launch(exe: &str, instance: &str, input: &str) -> Self {
        let launch = vink(&["launch", exe, "--instance", instance, "--input", input]);
        let run = launch["run_id"].as_str().expect("no run").to_string();
        let copy = Self { run };
        assert_eq!(launch["shim_injected"], true, "{launch}");
        let warnings = launch["warnings"].as_array().map_or(0, Vec::len);
        assert_eq!(warnings, 0, "{launch}");
        copy.title();
        copy
    }

    /// Runs `vink <args> --run <this copy>`.
    fn vink(&self, args: &[&str]) -> Value {
        vink(&[args, &["--run", &self.run]].concat())
    }

    fn title(&self) -> String {
        let found = self.vink(&["wait-window", "--timeout-ms", "20000"]);
        let title = found["window"]["title"].as_str();
        title.unwrap_or_else(|| panic!("{found}")).to_string()
    }

    /// Waits for a title with every one of `parts`; it is refreshed twice a
    /// second.
    fn shows(&self, parts: &[&str]) -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let title = self.title();
            if parts.iter().all(|p| title.contains(p)) {
                return title;
            }
            assert!(Instant::now() < deadline, "no {parts:?} in: {title}");
            thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Frames that polling saw the Left and Right arrow keys down.
fn polled(title: &str) -> (u32, u32) {
    let rest = title.split("| polled L").nth(1).expect(title);
    let mut words = rest.split_whitespace();
    let left = words.next().unwrap().parse().unwrap();
    let right = words.next().unwrap().trim_start_matches('R').parse();
    (left, right.unwrap())
}

/// Two copies that share the session's keyboard and mouse take turns: each
/// one gets only what is sent to it.
#[test]
fn two_copies_take_turns_with_the_session_input() {
    let _session = one_at_a_time();
    let Some(exe) = spin() else { return };
    vink(&["up", "--timeout-ms", "60000"]);
    let a = Copy::launch(&exe, "e2e-a", "session");
    let b = Copy::launch(&exe, "e2e-b", "session");
    assert_ne!(a.run, b.run);
    // Right after logon Windows may leave a new window behind, so each one is
    // brought to the front on purpose.
    a.vink(&["focus"]);
    b.vink(&["focus"]);
    let title = a.shows(&["front 0"]);
    assert!(!title.contains("lost 0"), "{title}");

    a.vink(&["key", "Right"]);
    b.vink(&["key", "Down", "Down"]);
    a.vink(&["click", "300", "200", "--client-area"]);
    b.vink(&["click", "500", "400", "--client-area"]);
    a.shows(&["player 220,200", "click 300,200", "input 2 "]);
    b.shows(&["player 200,240", "click 500,400", "input 3 "]);
}

/// The host has no parent that runs, so a client that ends its whole process
/// tree, as some do after each turn, leaves the session connected.
#[test]
fn the_session_outlives_the_program_that_opened_it() {
    if !enabled() {
        return;
    }
    let _session = one_at_a_time();
    vink(&["up", "--timeout-ms", "60000"]);
    vink(&["shutdown", "--host-only"]);
    thread::sleep(Duration::from_secs(1));
    let up = vink(&["up", "--timeout-ms", "60000"]);
    let host = up["host_pid"].as_u64().expect("a new host");
    let query = format!(
        "$p = (Get-CimInstance Win32_Process -Filter 'ProcessId={host}').ParentProcessId; [bool](Get-Process -Id $p -ErrorAction SilentlyContinue)"
    );
    let out = Command::new("powershell")
        .args(["-NoProfile", "-Command", &query])
        .output()
        .expect("failed to run powershell");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "False");
    let status = vink(&["status"]);
    assert_eq!(status["connection"]["phase"], "connected", "{status}");
    assert_eq!(status["connection"]["running"], true, "{status}");
}

/// When the window that keeps the session connected closes, the apps keep
/// running but Windows refuses their input. `vink status` and the refused
/// input say so, and `vink up` connects the session again with the apps in it.
#[test]
fn up_connects_a_disconnected_session_again() {
    let _session = one_at_a_time();
    let Some(exe) = spin() else { return };
    vink(&["up", "--timeout-ms", "60000"]);
    let a = Copy::launch(&exe, "e2e-a", "session");
    vink(&["shutdown", "--host-only"]);
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let status = vink(&["status"]);
        if status["warnings"].to_string().contains("disconnected") {
            break;
        }
        assert!(Instant::now() < deadline, "no warning: {status}");
        thread::sleep(Duration::from_millis(250));
    }
    // A click fails at SendInput, and a key already when its window cannot
    // come to the front: both say why.
    for args in [
        &["click", "300", "200", "--client-area"][..],
        &["key", "Right"][..],
    ] {
        let refused = Command::new(env!("CARGO_BIN_EXE_vink"))
            .args(args)
            .args(["--run", &a.run])
            .output()
            .expect("failed to run vink");
        assert!(!refused.status.success(), "{args:?}");
        let said = String::from_utf8_lossy(&refused.stderr);
        assert!(
            said.contains("disconnected") && said.contains("vink up"),
            "{args:?}: {said}"
        );
    }

    let up = vink(&["up", "--timeout-ms", "60000"]);
    assert_eq!(up["reconnected"], true, "{up}");
    assert!(vink(&["status"])["warnings"].is_null());
    a.vink(&["click", "300", "200", "--client-area"]);
    a.shows(&["click 300,200", "input 1 "]);
    // Captures show the app as it is now, not as it was before.
    let seq = || a.vink(&["screenshot", "--max-width", "64"])["frame"]["content_seq"].as_u64();
    let before = seq();
    thread::sleep(Duration::from_millis(500));
    assert_ne!(seq(), before, "the capture stayed on one frame");
}

/// The right, middle and side buttons and both wheels reach the app, with the
/// session's input and with the app's own.
#[test]
fn every_button_and_wheel_arrives() {
    let _session = one_at_a_time();
    let Some(exe) = spin() else { return };
    vink(&["up", "--timeout-ms", "60000"]);
    for input in ["session", "shim"] {
        let a = Copy::launch(&exe, "e2e-buttons", input);
        for button in ["right", "middle", "x1", "x2", "x2"] {
            a.vink(&["click", "300", "200", "--client-area", "--button", button]);
        }
        a.vink(&["scroll", "2", "--x", "300", "--y", "200", "--client-area"]);
        a.vink(&[
            "scroll",
            "-1",
            "--horizontal",
            "--x",
            "300",
            "--y",
            "200",
            "--client-area",
        ]);
        // The left button is the only one counted as input.
        a.shows(&["input 0 ", "buttons R1 M1 X1 1 X2 2 | wheel 2,-1"]);
    }
}

/// Two copies with their own keyboard and mouse are driven at the same time,
/// and neither has to be in front.
#[test]
fn two_copies_get_their_own_input_at_once() {
    let _session = one_at_a_time();
    let Some(exe) = spin() else { return };
    vink(&["up", "--timeout-ms", "60000"]);
    let a = Copy::launch(&exe, "e2e-a", "shim");
    let b = Copy::launch(&exe, "e2e-b", "shim");
    // Both believe it from the start, whichever Windows put in front.
    a.shows(&["input 0 ", "front 1 moves 0 lost 0"]);
    b.shows(&["input 0 ", "front 1 moves 0 lost 0"]);
    let hold = Duration::from_millis(1500);
    let hold_ms = hold.as_millis().to_string();

    let started = Instant::now();
    thread::scope(|s| {
        for (copy, key) in [(&a, "Left"), (&b, "Right")] {
            let hold_ms = &hold_ms;
            s.spawn(move || copy.vink(&["key", key, "--hold-ms", hold_ms]));
        }
    });
    let took = started.elapsed();
    assert!(took < hold * 2, "they took turns: {took:?}");

    thread::scope(|s| {
        s.spawn(|| a.vink(&["mouse-move-relative", "120", "45", "--steps", "10"]));
        s.spawn(|| b.vink(&["mouse-move-relative", "-30", "15", "--steps", "10"]));
    });
    thread::scope(|s| {
        s.spawn(|| a.vink(&["click", "300", "200", "--client-area"]));
        s.spawn(|| b.vink(&["click", "500", "400", "--client-area"]));
    });

    let seen = [
        "player 180,200",
        "click 300,200",
        "input 2 ",
        "raw 120,45",
        "front 1",
        "lost 0",
    ];
    let a = polled(&a.shows(&seen));
    let seen = [
        "player 220,200",
        "click 500,400",
        "input 2 ",
        "raw -30,15",
        "front 1",
        "lost 0",
    ];
    let b = polled(&b.shows(&seen));
    assert!(a.0 > 30 && a.1 == 0, "left key only: {a:?}");
    assert!(b.1 > 30 && b.0 == 0, "right key only: {b:?}");
}

/// The session's mouse does not reach an app with its own, even under it.
#[test]
fn the_session_mouse_stays_away_from_an_app_with_its_own() {
    let _session = one_at_a_time();
    let Some(exe) = spin() else { return };
    vink(&["up", "--timeout-ms", "60000"]);
    let below = Copy::launch(&exe, "e2e-a", "session");
    let above = Copy::launch(&exe, "e2e-b", "shim");
    // Moving the mouse does not bring the window to the front, so the real
    // cursor ends on the copy above.
    for x in 0..10 {
        let x = (400 + x * 10).to_string();
        below.vink(&["mouse-move", &x, "300", "--client-area"]);
    }
    thread::sleep(Duration::from_secs(1));
    let title = above.title();
    assert!(title.contains("moves 0 lost 0"), "{title}");
    // Input for no one in particular goes to what is in front, as always.
    above.vink(&["focus"]);
    vink(&["key", "Right"]);
    above.shows(&["player 220,200", "input 1 "]);
}
