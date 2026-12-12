//! `vink case`: the arguments of each action, and what it prints.

use anyhow::Result;

use super::args::{CaseCommand, CaseHow, RepeatArgs};
use super::output;
use crate::case::{self, ExportOptions, ImportOptions, RepeatOptions, RunOptions, Verdict};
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
            keep_open,
            how,
        } => {
            let opts = RunOptions {
                keep_open,
                ..how.into()
            };
            let report = case::run(port, &case, &opts)?;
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

impl From<CaseHow> for RunOptions {
    fn from(how: CaseHow) -> Self {
        Self {
            up: how.up,
            env: how.env,
            generation: how.generation,
            allow_other_base: how.allow_other_base,
            keep_open: false,
            replay: ReplayOptions {
                speed: how.speed,
                timeout_ms: how.timeout_ms,
                settle_ms: how.settle_ms,
                size_tolerance: how.size_tolerance,
                any_title: how.any_title,
                allow_unlinked: how.allow_unlinked,
                ..Default::default()
            },
        }
    }
}

/// `vink repeat`. Answers the exit code.
pub fn repeat(port: u16, args: RepeatArgs) -> Result<i32> {
    let opts = RepeatOptions {
        times: args.times,
        expect: args.expect,
        until_failure: args.until_failure,
        max_setup_failures: args.max_setup_failures,
        max_ms: args.max_ms,
        out_dir: args.out,
        run: args.how.into(),
    };
    let report = case::repeat(port, &args.case, &opts, &mut |so_far| {
        eprintln!("{}", so_far.progress());
    })?;
    output::print_with(&report, |_| Some(report.text()))?;
    Ok(report.exit_code())
}
