#![recursion_limit = "256"]

mod agent;
mod allow;
mod auth;
mod autostart;
mod base64;
mod bench;
mod capture;
mod cli;
mod client;
mod clipboard;
mod compare;
#[cfg(test)]
mod contract;
mod cover;
mod crash;
mod dbwin;
mod dispatch;
mod doctor;
#[path = "../crates/vink-shim/src/early.rs"]
mod early;
mod elevate;
mod events;
mod frames;
mod gamepad;
mod health;
mod host;
mod imagediff;
mod init;
mod input;
mod instances;
mod keys;
mod mcp;
mod metrics;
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
mod runs;
mod scaffold;
mod scenario;
mod setup;
mod shim;
mod steam;
mod supervise;
mod transport;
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
