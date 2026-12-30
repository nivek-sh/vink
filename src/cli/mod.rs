//! `vink` command line: argument definitions and dispatch to the handlers.

mod admin;
mod args;
mod case;
mod control;
pub mod output;

use std::time::Instant;

use crate::generation;
use anyhow::{Context, Result};
use clap::{CommandFactory, FromArgMatches};

pub use args::{
    AllowCommand, AuthAction, Cli, Commands, ExpectArgs, GenerationCommand, InstancesCommand,
    MetricsAction, ProfileCommand, RecordCommand, StateCommand,
};

fn print_json(value: &impl serde::Serialize) -> Result<()> {
    output::print(value)
}

/// Long-running or bookkeeping commands whose duration says nothing.
const UNMETERED: &[&str] = &["agent", "host", "mcp", "metrics", "record", "view"];

pub fn run() -> Result<()> {
    let matches = Cli::command().get_matches();
    let name = matches.subcommand_name().unwrap_or_default().to_string();
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(e) => e.format(&mut Cli::command()).exit(),
    };
    if let Some(relay) = &cli.elevated_relay {
        crate::elevate::attach_relay(relay)?;
    }
    if let Some(dir) = &cli.elevated_cwd {
        std::env::set_current_dir(dir)
            .with_context(|| format!("Could not change to {}", dir.display()))?;
    }
    output::init(cli.output);
    crate::update::cleanup_stale_update_files();

    // Commands that need administrator rights start an elevated copy of
    // themselves from a standard console and relay its output.
    if let Commands::Allow { action } = &cli.command
        && cli.elevated_relay.is_none()
    {
        crate::allow::precheck(action)?;
    }
    if cli.elevated_relay.is_none()
        && !crate::setup::is_current_process_elevated()
        && let Some(what) = crate::elevate::admin_reason(&cli.command)
    {
        eprintln!("{what} needs administrator rights; Windows will ask for approval.");
        let format = match output::format() {
            output::Format::Text => "text",
            output::Format::Json => "json",
        };
        let code = crate::elevate::run_elevated(&crate::elevate::forwarded_args(format))?;
        std::process::exit(code as i32);
    }

    let started = Instant::now();
    let result = dispatch(cli);
    if !UNMETERED.contains(&name.as_str()) {
        crate::metrics::record("cli", &name, result.is_ok(), started.elapsed());
    }
    result
}

fn metrics(action: MetricsAction) -> Result<()> {
    use crate::metrics;
    match action {
        MetricsAction::Enable => {
            metrics::set_enabled(true)?;
            eprintln!(
                "Recording command names, results and durations locally. `vink metrics show` summarizes them."
            );
        }
        MetricsAction::Disable => metrics::set_enabled(false)?,
        MetricsAction::Clear => metrics::clear()?,
        MetricsAction::Show => {}
    }
    print_json(&metrics::show())
}

fn diff(
    expected: &std::path::Path,
    actual: &std::path::Path,
    threshold: u8,
    masks: Vec<crate::imagediff::Rect>,
    max_ratio: f64,
    out: Option<&std::path::Path>,
) -> Result<()> {
    let opts = crate::imagediff::DiffOptions { threshold, masks };
    let result = crate::imagediff::compare_files(expected, actual, &opts, out)?;
    let matches = result.changed_ratio <= max_ratio;
    print_json(&serde_json::json!({
        "matches": matches,
        "max_ratio": max_ratio,
        "diff": result,
        "highlight": out.map(|p| p.display().to_string()),
    }))?;
    if !matches {
        std::process::exit(1);
    }
    Ok(())
}

fn record_expect(port: u16, a: ExpectArgs) -> Result<serde_json::Value> {
    use crate::recorder::Expect;
    let target = crate::ops::WindowTarget {
        profile: a.profile,
        instance: a.instance,
        run_id: a.run,
        process: a.process,
        title: a.title,
        hwnd: a.hwnd,
        client_area: a.client_area.then_some(true),
    };
    let on = match (a.text, a.state) {
        (Some(text), _) => Expect::Text { text, lang: a.lang },
        (None, Some(state)) => Expect::Health { state },
        (None, None) if a.image => Expect::Image {
            file: Default::default(),
            client_area: a.client_area,
            threshold: a.threshold,
            max_ratio: a.max_ratio,
            masks: a.mask,
        },
        (None, None) => Expect::Ui {
            name: a.ui,
            control_type: a.ui_type,
            exact: false,
        },
    };
    crate::recorder::expect(port, target, on, a.timeout_ms)
}

fn dispatch(cli: Cli) -> Result<()> {
    let port = cli.port;

    use Commands as C;
    match cli.command {
        C::Metrics { action } => metrics(action),
        C::Test {
            paths,
            junit,
            artifacts,
            update_baselines,
        } => {
            let opts = crate::scenario::TestOptions {
                port,
                update_baselines,
                artifacts,
            };
            let mut reports = Vec::new();
            for file in crate::scenario::collect(&paths)? {
                let report = crate::scenario::run_file(&file, &opts)?;
                eprintln!(
                    "[{}] {} ({} ms)",
                    report.outcome(),
                    report.name,
                    report.duration_ms
                );
                reports.push(report);
            }
            if let Some(path) = junit {
                std::fs::write(&path, crate::scenario::junit(&reports))?;
            }
            let inconclusive = reports.iter().filter(|r| r.inconclusive()).count();
            let failed = reports.iter().filter(|r| !r.passed).count() - inconclusive;
            print_json(&serde_json::json!({
                "passed": failed + inconclusive == 0,
                "scenarios": reports.len(),
                "failed": failed,
                "inconclusive": inconclusive,
                "reports": reports,
            }))?;
            match (failed, inconclusive) {
                (0, 0) => Ok(()),
                (0, _) => std::process::exit(2),
                _ => std::process::exit(1),
            }
        }
        C::Record { action } => print_json(&match action {
            RecordCommand::Start { file, force } => crate::recorder::start(&file, force)?,
            RecordCommand::Expect(args) => record_expect(port, *args)?,
            RecordCommand::Stop => crate::recorder::stop()?,
            RecordCommand::Status => crate::recorder::status(),
            RecordCommand::ToScenario {
                recording,
                out,
                learn,
                profile,
                include_private,
                force,
            } => crate::scenario::compile::to_scenario(
                &recording,
                &crate::scenario::compile::Options {
                    out,
                    learn,
                    profile,
                    include_private,
                    force,
                },
            )?,
        }),
        C::Replay {
            file,
            speed,
            keep_going,
            to_port,
            timeout_ms,
            settle_ms,
            size_tolerance,
            links,
            any_title,
            allow_unlinked,
        } => {
            let out = crate::replay::replay(
                &file,
                &crate::replay::ReplayOptions {
                    speed,
                    port: to_port,
                    keep_going,
                    timeout_ms,
                    settle_ms,
                    size_tolerance,
                    links,
                    any_title,
                    allow_unlinked,
                },
            )?;
            print_json(&out)?;
            if out["failed"].as_u64().unwrap_or(0) > 0 {
                std::process::exit(1);
            }
            Ok(())
        }
        C::Ocr {
            image,
            profile,
            instance,
            run,
            process,
            title,
            hwnd,
            client_area,
            lang,
            find,
        } => {
            let source = match image {
                Some(path) => crate::ocr::OcrSource::File(path),
                None => {
                    let t = crate::ops::WindowTarget {
                        profile,
                        instance,
                        run_id: run,
                        process,
                        title,
                        hwnd,
                        client_area: client_area.then_some(true),
                    }
                    .resolve(port)?;
                    let mut shot = crate::frames::Shot::new(&t, None, Default::default());
                    // Full resolution: OCR needs the pixels, and coordinates
                    // then match click coordinates.
                    shot.max_width = None;
                    crate::ocr::OcrSource::Capture(shot)
                }
            };
            print_json(&crate::ocr::run(source, lang.as_deref(), find.as_deref())?)
        }
        C::Diff {
            expected,
            actual,
            threshold,
            mask,
            max_ratio,
            out,
        } => diff(
            &expected,
            &actual,
            threshold,
            mask,
            max_ratio,
            out.as_deref(),
        ),
        // Setup, diagnostics and configuration.
        C::Setup { frame_interval_ms } => admin::setup(frame_interval_ms),
        C::Init {
            elevated,
            no_auth,
            frame_interval_ms,
            as_admin,
        } => admin::init(
            port,
            crate::init::InitOptions {
                elevated,
                no_auth,
                frame_interval_ms,
            },
            as_admin,
        ),
        C::Doctor { report } => admin::doctor(port, report),
        C::Profile { action } => admin::profile(port, action),
        C::Autostart {
            action,
            elevated,
            allow_exec,
            admin_clients_only,
        } => crate::autostart::handle_autostart(
            action,
            crate::autostart::AutostartOptions {
                elevated,
                allow_exec,
                admin_clients_only,
            },
            port,
        ),
        C::Allow { action } => match action {
            AllowCommand::Add { targets, instance } => {
                print_json(&crate::allow::add(&targets, &instance)?)
            }
            AllowCommand::List => print_json(&crate::allow::list()),
            AllowCommand::Remove { targets } => print_json(&crate::allow::remove(&targets)?),
        },
        C::Auth { action, user } => admin::auth(action, user),
        C::Agent {
            supervise: true, ..
        } => crate::supervise::run_supervised(
            port,
            crate::supervise::child_args(std::env::args_os().skip(1)),
        ),
        C::Agent {
            allow_console_input,
            only_child_session,
            disable_exec,
            allow_exec,
            admin_clients_only,
            supervise: false,
        } => admin::agent(
            port,
            allow_console_input,
            only_child_session,
            disable_exec,
            allow_exec,
            admin_clients_only,
        ),
        C::Update {
            check,
            version,
            prerelease,
            force,
            restart,
        } => output::print_with(
            &crate::update::run_update(crate::update::UpdateOptions {
                check_only: check,
                version,
                prerelease,
                force,
                restart,
                port,
            })?,
            crate::update::render_text,
        ),
        C::Mcp => crate::mcp::run_mcp_stdio_server(port),

        // Session lifecycle and profiles.
        C::Status => print_json(&crate::ops::status_snapshot(port)),
        C::Up {
            profile,
            width,
            height,
            visible,
            audio,
            clipboard,
            startup_apps,
            timeout_ms,
            wait_unlock_ms,
            repair,
        } => print_json(&crate::ops::up(
            port,
            &crate::ops::UpOptions {
                profile,
                width,
                height,
                visible,
                audio,
                clipboard,
                startup_apps,
                timeout_ms,
                wait_unlock_ms,
                repair,
            },
        )?),
        C::Run {
            profile,
            no_up,
            deploy,
            force_deploy,
            restart,
            no_hide_rdp,
            instance,
            fresh,
            state,
            clean_state,
            generation,
            vram,
            handover_ms,
        } => print_json(&crate::ops::run_profile(
            port,
            &profile,
            &crate::ops::RunOptions {
                up: !no_up,
                deploy,
                force_deploy,
                restart,
                no_hide_rdp,
                instance,
                fresh,
                state,
                clean_state,
                generation,
                vram,
                handover_ms,
            },
        )?),
        C::Stop {
            profile,
            run,
            instance,
            grace_ms,
        } => print_json(&crate::copies::stop(
            port,
            profile.as_deref(),
            instance.as_deref(),
            run.as_deref(),
            std::time::Duration::from_millis(grace_ms),
        )?),
        C::Deploy {
            profile,
            force,
            dry_run,
            instance,
        } => {
            let (_, prof) = crate::profile::load_profile(&profile)?;
            let instance = instance.map(|i| prof.deploy_instance(&i)).transpose()?;
            let instance = instance.as_ref();
            print_json(&crate::profile::run_deploy(
                &prof, force, dry_run, instance,
            )?)
        }
        C::Logs {
            profile,
            instance,
            run,
            tail,
            file,
            history,
            host: false,
        } => print_json(&crate::copies::logs(
            port,
            &crate::copies::LogsQuery {
                profile: profile.as_deref(),
                instance: instance.as_deref(),
                run_id: run.as_deref(),
                tail,
                file: file.as_deref(),
                history,
            },
        )?),
        C::Logs {
            host: true, tail, ..
        } => print_json(&crate::host::state::tail(tail)?),
        C::Host { detach: true, .. } => {
            let exe = std::env::current_exe()?;
            let args: Vec<String> = std::env::args()
                .skip(1)
                .filter(|a| a != "--detach")
                .collect();
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            println!(
                "{}",
                serde_json::to_string(&crate::process::spawn_detached(&exe, &args)?)?
            );
            Ok(())
        }
        C::Host {
            width,
            height,
            background,
            audio,
            clipboard,
            startup_apps,
            no_start_agent,
            shell,
            reconnect_attempts,
            detach: false,
        } => crate::host::run_child_session_host(crate::host::HostOptions {
            width,
            height,
            port,
            background,
            audio,
            clipboard,
            startup_apps,
            start_agent: !no_start_agent,
            custom_shell: shell,
            reconnect_attempts,
        }),
        C::Preview { action } => print_json(&crate::host::control_preview(action)?),
        C::Shutdown {
            host_only: true, ..
        } => print_json(&crate::host::stop_running_host()?),
        C::Shutdown { keep_session, .. } => {
            print_json(&crate::ops::shutdown_session(port, keep_session))
        }
        C::Health {
            run,
            profile,
            instance,
            tail,
            out,
            max_width,
        } => {
            let format = out
                .as_deref()
                .map(crate::frames::format_for_path)
                .unwrap_or_default();
            let (mut report, frame_bytes) = crate::copies::health(
                port,
                &crate::copies::HealthQuery {
                    profile: profile.as_deref(),
                    instance: instance.as_deref(),
                    run_id: run.as_deref(),
                    tail_lines: tail,
                    include_frame: out.is_some(),
                    max_width,
                    format,
                },
            )?;
            if let Some(out_path) = out
                && !frame_bytes.is_empty()
            {
                crate::capture::write_png_file(&out_path, &frame_bytes)?;
                report["frame"]["exported_path"] = out_path.into();
            }
            print_json(&report)
        }
        C::Bench {
            profile,
            instance,
            run,
            times,
            seconds,
            warmup,
            deploy,
            force_deploy,
            keep_running,
            out,
            compare,
        } => {
            let opts = crate::bench::BenchOptions {
                profile,
                instance,
                run_id: run,
                times,
                seconds,
                warmup,
                deploy,
                force_deploy,
                keep_running,
                out,
                compare,
            };
            let mut progress = |m: &crate::limits::Measurement| {
                eprintln!("{}  {}", m.measurement, m.progress());
            };
            let code = match crate::bench::run(port, &opts, &mut progress) {
                Ok(report) => {
                    output::print_with(&report, crate::bench::text)?;
                    crate::bench::exit_code(&report)
                }
                // 1 says that the app is over a limit.
                Err(e) => {
                    eprintln!("Error: {e:#}");
                    2
                }
            };
            std::process::exit(code);
        }
        C::State { action } => match action {
            StateCommand::Save {
                name,
                profile,
                instance,
                force,
            } => {
                let report = crate::state::save(port, &profile, &instance, &name, force)?;
                output::print_with(&report, |_| Some(crate::state::render_save_text(&report)))
            }
            StateCommand::Restore {
                name,
                profile,
                instance,
            } => {
                let outcome = crate::state::restore(port, &profile, &instance, &name)?;
                output::print_with(&outcome, |_| {
                    Some(crate::state::render_restore_text(&outcome))
                })
            }
            StateCommand::List { profile } => {
                let report = crate::state::list(profile.as_deref())?;
                output::print_with(&report, |_| Some(crate::state::render_list_text(&report)))
            }
            StateCommand::Rm { name, profile } => {
                let report = crate::state::remove(&profile, &name)?;
                output::print_with(&report, |_| {
                    Some(format!(
                        "Removed state {} ({}).\n",
                        report.removed, report.dir
                    ))
                })
            }
        },
        C::Case { action } => case::run(port, action),
        C::Report {
            case,
            with,
            out,
            json,
            no_pictures,
            force,
            max_mb,
        } => {
            let written = crate::report::write(&crate::report::Options {
                case,
                with,
                out,
                json,
                no_pictures,
                force,
                max_mb,
            })?;
            output::print_with(&written, |_| Some(written.text()))
        }
        C::Generation { action } => match action {
            GenerationCommand::Create { profile, alias } => {
                let report = generation::create(&profile, alias.as_deref())?;
                output::print_with(&report, |_| Some(generation::render_create_text(&report)))
            }
            GenerationCommand::Use {
                generation,
                profile,
                instance,
            } => {
                let report = generation::use_one(port, &profile, &instance, &generation)?;
                output::print_with(&report, |_| Some(generation::render_use_text(&report)))
            }
            GenerationCommand::Rollback { profile, instance } => {
                let report = generation::rollback(port, &profile, &instance)?;
                output::print_with(&report, |_| Some(generation::render_use_text(&report)))
            }
            GenerationCommand::List { profile } => {
                let report = generation::list(profile.as_deref())?;
                output::print_with(&report, |_| Some(generation::render_list_text(&report)))
            }
            GenerationCommand::Alias {
                alias,
                generation,
                profile,
            } => {
                let report = generation::name(&profile, &alias, &generation)?;
                output::print_with(&report, |_| {
                    Some(format!("{} is now {}.\n", report.alias, report.id))
                })
            }
            GenerationCommand::Clean {
                profile,
                older_than,
                keep,
                dry_run,
            } => {
                let what = generation::Cleaning {
                    older_than_days: older_than,
                    keep,
                    dry_run,
                };
                let report = generation::clean(profile.as_deref(), &what)?;
                output::print_with(&report, |_| Some(generation::render_clean_text(&report)))
            }
            GenerationCommand::Rm {
                alias: Some(alias),
                profile,
                ..
            } => {
                let report = generation::unname(&profile, &alias)?;
                output::print_with(&report, |_| {
                    Some(format!(
                        "Removed the alias {}. {} stays.\n",
                        report.removed_alias, report.id
                    ))
                })
            }
            GenerationCommand::Rm {
                generation,
                profile,
                ..
            } => {
                let generation = generation.context("Give the generation to remove")?;
                let report = generation::remove(&profile, &generation)?;
                output::print_with(&report, |_| {
                    Some(format!(
                        "Removed generation {} ({}).\n",
                        report.removed, report.dir
                    ))
                })
            }
        },
        C::Instances { warn_mb, action } => match action {
            None | Some(InstancesCommand::List) => {
                let report = crate::instances::list_stores(port, warn_mb)?;
                output::print_with(&report, |_| {
                    Some(crate::instances::render_list_text(&report))
                })
            }
            Some(InstancesCommand::Rm {
                target,
                instance,
                all,
                older_than,
                dry_run,
            }) => {
                let selector =
                    crate::instances::resolve_remove_selector(target, instance, all, older_than)?;
                let report = crate::instances::remove_stores(port, &selector, dry_run)?;
                output::print_with(&report, |_| {
                    Some(crate::instances::render_remove_text(&report))
                })
            }
            Some(InstancesCommand::Discover {
                profile,
                seconds,
                up,
                keep_running,
                grace_ms,
                roots,
                skips,
                ignore_objects,
                no_registry,
            }) => {
                let opts = crate::discover::DiscoverOptions {
                    seconds,
                    up,
                    keep_running,
                    grace_ms,
                    roots,
                    skips,
                    ignore_objects,
                    registry: !no_registry,
                };
                let report = crate::discover::discover(port, &profile, &opts)?;
                output::print_with(&report, |_| Some(crate::discover::render_text(&report)))
            }
        },
        C::Compare {
            profile,
            instances,
            runs,
            seconds,
            tail,
            no_image,
            out,
            highlight,
            threshold,
            mask,
            max_ratio,
            client_area,
            max_width,
            method,
            format,
            quality,
        } => {
            let format = format.unwrap_or_else(|| {
                out.as_deref()
                    .map(crate::frames::format_for_path)
                    .unwrap_or_default()
            });
            let outcome = crate::compare::run(
                port,
                &crate::compare::CompareOptions {
                    profile,
                    instances,
                    runs,
                    seconds,
                    tail,
                    no_image,
                    highlight,
                    threshold,
                    masks: mask,
                    max_ratio,
                    client_area: client_area.then_some(true),
                    max_width,
                    method,
                    format,
                    quality,
                    out_path: out,
                    encode_image: false,
                },
            )?;
            output::print_with(&outcome.report, |_| {
                Some(crate::compare::render_text(&outcome.report))
            })
        }
        C::Repeat(args) => {
            let code = case::repeat(port, *args).unwrap_or_else(|e| {
                // 1 says that the attempts went in another way.
                eprintln!("Error: {e:#}");
                2
            });
            std::process::exit(code);
        }
        C::Bisect(args) => {
            let code = case::bisect(port, *args).unwrap_or_else(|e| {
                // 1 says that the attempts did not tell.
                eprintln!("Error: {e:#}");
                2
            });
            std::process::exit(code);
        }
        C::Shadow(opts) => {
            crate::shadow::stop_on_ctrl_c();
            let code = match crate::shadow::run(port, &opts) {
                Ok(out) => {
                    output::print_with(&out, |_| Some(crate::shadow::render_text(&out)))?;
                    crate::shadow::exit_code(&out)
                }
                // 1 says that the copies differ.
                Err(e) => {
                    eprintln!("Error: {e:#}");
                    2
                }
            };
            std::process::exit(code);
        }
        C::View {
            profiles,
            instances,
            runs,
            hwnds,
            fps,
            max_width,
            window_frame,
            format,
            quality,
            method,
            control,
            pointer,
            release_key,
            details,
            details_key,
            control_lease,
            record,
        } => {
            let report = crate::view::run(
                port,
                &crate::view::ViewOptions {
                    profiles,
                    instances,
                    runs,
                    hwnds,
                    fps,
                    max_width,
                    window_frame,
                    format,
                    quality,
                    method,
                    control: crate::view::control::ControlOptions {
                        on: control,
                        pointer,
                        release_key,
                        lease_ms: control_lease,
                    },
                    record: record.into(),
                    details: crate::view::DetailsOptions {
                        shown: details,
                        key: details_key,
                    },
                },
            )?;
            output::print_with(&report, |_| Some(crate::view::render_text(&report)))
        }

        // Requests to the running agent.
        command => control::run(port, command),
    }
}
