mod agent;
mod auth;
mod autostart;
mod base64;
mod capture;
mod cli;
mod doctor;
mod elevate;
mod frames;
mod host;
mod imagediff;
mod init;
mod input;
mod mcp;
mod metrics;
mod ocr;
mod ops;
mod policy;
mod process;
mod profile;
mod protocol;
mod recorder;
mod scaffold;
mod scenario;
mod setup;
mod supervise;
mod transport;
mod uia;
mod update;
mod wgc;

fn main() -> anyhow::Result<()> {
    cli::run()
}
