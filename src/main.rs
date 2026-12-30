#![recursion_limit = "256"]

mod account;
mod agent;
mod allow;
mod app_input;
mod auth;
mod autostart;
mod base64;
mod bench;
mod capture;
mod case;
mod cli;
mod client;
mod clipboard;
mod compare;
#[cfg(test)]
mod contract;
mod copies;
mod cover;
mod crash;
mod dbwin;
mod discover;
mod dispatch;
mod doctor;
#[path = "../crates/vink-shim/src/early.rs"]
mod early;
mod elevate;
mod events;
mod failure;
#[cfg(test)]
mod fake_agent;
mod frames;
mod gamepad;
mod generation;
mod health;
mod history;
#[cfg(test)]
#[allow(non_snake_case, non_camel_case_types, clippy::upper_case_acronyms)]
#[path = "../crates/vink-shim/src/hook.rs"]
mod hook;
mod host;
mod imagediff;
mod init;
mod input;
#[cfg(test)]
#[path = "../crates/vink-shim/src/input_hooks.rs"]
#[allow(dead_code)]
mod input_hooks;
// The shim uses the other half.
#[allow(dead_code)]
#[path = "../crates/vink-shim/src/input_shm.rs"]
mod input_shm;
mod instances;
mod keys;
mod known;
mod leave_job;
mod limits;
mod live_input;
mod mcp;
mod metrics;
mod named_objects;
mod ocr;
mod ops;
mod perf;
mod plan;
mod policy;
mod process;
mod profile;
mod protocol;
mod provenance;
mod recorder;
mod replay;
mod report;
mod rights;
mod runs;
mod scaffold;
mod scenario;
mod setup;
mod shadow;
mod shim;
mod state;
mod steam;
mod supervise;
mod swap;
mod transport;
mod turns;
mod uia;
mod update;
mod view;
mod visual;
mod wgc;
mod wic;
mod wire;

fn main() -> anyhow::Result<()> {
    cli::run()
}

/// For the shim's hooks, which the tests run as well.
#[cfg(test)]
fn shim_log(message: &str) {
    eprintln!("[shim] {message}");
}
