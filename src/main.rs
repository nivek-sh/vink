mod agent;
mod auth;
mod autostart;
mod capture;
mod cli;
mod doctor;
mod host;
mod imagediff;
mod init;
mod input;
mod mcp;
mod metrics;
mod ops;
mod policy;
mod process;
mod profile;
mod protocol;
mod scaffold;
mod setup;
mod supervise;
mod transport;
mod update;

fn main() -> anyhow::Result<()> {
    cli::run()
}
