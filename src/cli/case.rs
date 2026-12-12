//! `vink case`: the arguments of each action, and what it prints.

use anyhow::Result;

use super::args::CaseCommand;
use super::output;
use crate::case::{self, ExportOptions, ImportOptions, RunOptions, Verdict};
use crate::replay::ReplayOptions;

pub fn run(port: u16, action: CaseCommand) -> Result<()> {
    match action {
        CaseCommand::Export {
            recording,
            out,
            profile,
            run,
            include,
            no_frame,
            reviewed,
            force,
        } => {
            let report = case::export(
                port,
                &ExportOptions {
                    recording,
                    out,
                    profile,
                    run,
                    include,
                    no_frame,
                    reviewed,
                    force,
                },
            )?;
            output::print_with(&report, |_| Some(report.text()))
        }
        CaseCommand::Show { case, max_mb } => {
            let view = case::show(&case, max_mb)?;
            output::print_with(&view, |_| Some(view.text()))
        }
        CaseCommand::Import {
            file,
            exe,
            allow_other_base,
            max_mb,
        } => {
            let report = case::import(&ImportOptions {
                file,
                exe,
                allow_other_base,
                max_mb,
            })?;
            output::print_with(&report, |_| Some(case::render_import_text(&report)))
        }
        CaseCommand::Trust { case, revoke } => {
            let report = case::trust(&case, revoke)?;
            output::print_with(&report, |_| {
                Some(if report.trusted {
                    format!("{} may run here, with {}.\n", report.id, report.exe)
                } else {
                    format!("{} may not run here anymore.\n", report.id)
                })
            })
        }
        CaseCommand::Run {
            case,
            up,
            env,
            generation,
            allow_other_base,
            keep_open,
            timeout_ms,
            speed,
            settle_ms,
            size_tolerance,
            any_title,
            allow_unlinked,
        } => {
            let report = case::run(
                port,
                &case,
                &RunOptions {
                    up,
                    env,
                    generation,
                    allow_other_base,
                    keep_open,
                    replay: ReplayOptions {
                        speed,
                        timeout_ms,
                        settle_ms,
                        size_tolerance,
                        any_title,
                        allow_unlinked,
                        ..Default::default()
                    },
                },
            )?;
            output::print_with(&report, |_| Some(report.text()))?;
            if report.verdict != Verdict::Same {
                std::process::exit(1);
            }
            Ok(())
        }
        CaseCommand::List => {
            let report = case::list()?;
            output::print_with(&report, |_| Some(case::render_list_text(&report)))
        }
        CaseCommand::Rm { case } => {
            let report = case::remove(&case)?;
            output::print_with(&report, |_| Some(case::render_remove_text(&report)))
        }
    }
}
