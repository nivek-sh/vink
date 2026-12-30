//! Commands that send one request to the running agent and print its reply.

use anyhow::{Context, Result, bail};

use super::args::{RunsCommand, Target};
use super::{Commands, output};
use crate::agent::send_request;
use crate::events::EventType;
use crate::history;
use crate::ops::{ResolvedTarget, WindowTarget};
use crate::protocol::{AgentRequest, ControlAction};

pub(crate) fn send(port: u16, req: AgentRequest) -> Result<()> {
    super::print_json(&send_request(port, &req)?.into_data()?)
}

/// Prints events as JSON lines until `count` came or `timeout_ms` passed.
fn stream_events(
    port: u16,
    mut filter: crate::protocol::EventFilter,
    types: &[EventType],
    count: Option<usize>,
    timeout_ms: Option<u64>,
) -> Result<()> {
    use std::io::Write;
    use std::time::{Duration, Instant};
    EventType::ask_for(types, &mut filter)?;
    let stream = crate::client::subscribe(port, filter)?;
    let deadline = timeout_ms.map(|ms| Instant::now() + Duration::from_millis(ms));
    let mut seen = 0;
    while count.is_none_or(|c| seen < c) {
        let wait = match deadline {
            Some(d) if Instant::now() >= d => break,
            Some(d) => d - Instant::now(),
            None => Duration::from_secs(3600),
        };
        let Some(event) = stream.next(wait)? else {
            continue;
        };
        if types.is_empty() || EventType::of(&event).is_some_and(|t| types.contains(&t)) {
            let mut out = std::io::stdout().lock();
            writeln!(out, "{event}")?;
            out.flush()?;
            seen += 1;
        }
    }
    if let Some(c) = count
        && seen < c
    {
        bail!(
            "Timed out after {} ms with {seen} of {c} events",
            timeout_ms.unwrap_or_default()
        );
    }
    Ok(())
}

/// CLI flags are plain switches: `--client-area` forces it on, otherwise the
/// profile decides.
pub(super) fn window(target: Target, client_area: bool) -> WindowTarget {
    WindowTarget {
        profile: target.profile,
        instance: target.instance,
        run_id: target.run,
        process: target.process,
        title: target.title,
        hwnd: target.hwnd,
        client_area: client_area.then_some(true),
    }
}

/// Where to point at: the requests for the mouse take a window by its handle,
/// not by its title.
fn pointed_at(target: Target, client_area: bool, port: u16) -> Result<ResolvedTarget> {
    let mut t = window(target, client_area).resolve(port)?;
    if t.hwnd.is_none()
        && let Some(title) = &t.title
    {
        let req = AgentRequest::WaitWindow {
            process_name: t.process.clone(),
            title_contains: Some(title.clone()),
            run_id: t.run_id.clone(),
            gone: false,
            timeout_ms: 0,
        };
        let found = send_request(t.port, &req)?
            .into_data()
            .with_context(|| format!("No visible window has '{title}' in its title"))?;
        t.hwnd = found["window"]["hwnd"]
            .as_i64()
            .and_then(|h| isize::try_from(h).ok());
    }
    Ok(t)
}

fn send_to_window(
    target: Target,
    port: u16,
    request: impl FnOnce(Option<String>, Option<String>) -> AgentRequest,
) -> Result<()> {
    let t = window(target, false).resolve(port)?;
    super::print_json(&crate::ops::send_to_window(&t, request)?)
}

fn absolute(path: String) -> Result<String> {
    if std::path::Path::new(&path).is_absolute() {
        Ok(path)
    } else {
        Ok(std::env::current_dir()?
            .join(&path)
            .to_string_lossy()
            .into_owned())
    }
}

pub fn run(port: u16, command: Commands) -> Result<()> {
    use Commands as C;
    match command {
        C::Windows { all } => send(port, AgentRequest::Windows { only_visible: !all }),
        C::Launch {
            exe,
            args,
            cwd,
            wait_process,
            timeout_ms,
            run_as_invoker,
            elevated,
            hide_rdp,
            gamepad,
            input,
            steam,
            instance,
            instance_objects,
            instance_folders,
            capture_output,
            label,
            log_files,
            crash_monitor,
        } => {
            if let Some(name) = &instance {
                crate::state::recover_instance(std::path::Path::new(&exe), name)?;
            }
            send(
                port,
                AgentRequest::Launch {
                    exe,
                    args,
                    env: Default::default(),
                    working_dir: cwd,
                    wait_process,
                    timeout_ms,
                    run_as_invoker,
                    elevated,
                    hide_rdp,
                    gamepad,
                    input,
                    steam,
                    instance: instance.map(|name| crate::protocol::Instance {
                        name,
                        objects: instance_objects,
                        folders: instance_folders,
                    }),
                    capture_output,
                    label,
                    log_files,
                    crash_monitor,
                    handover_ms: None,
                    linger_ms: None,
                    context: None,
                },
            )
        }
        C::Runs {
            action:
                Some(RunsCommand::Rm {
                    runs,
                    older_than,
                    all,
                }),
            ..
        } => {
            let what = history::Selector::new(runs, older_than, all)?;
            let report = history::forget(port, &what)?;
            output::print_with(&report, |_| Some(history::render_forgotten_text(&report)))
        }
        C::Runs { run: Some(run), .. } => super::print_json(&history::show(port, &run)?),
        C::Runs {
            profile,
            instance,
            label,
            history,
            limit,
            ..
        } => {
            let (whose, port) =
                crate::copies::whose_runs(port, profile.as_deref(), instance.as_deref(), label)?;
            if history {
                let listed = history::list(port, &whose, limit)?;
                output::print_with(&listed, history::render_list_text)
            } else {
                let runs = crate::ops::fetch_runs(port)?.into_iter();
                let runs: Vec<_> = runs.filter(|r| whose.has(r.label.as_deref())).collect();
                super::print_json(&serde_json::json!({ "runs": runs }))
            }
        }
        C::Exec {
            command,
            shell,
            cwd,
            timeout_ms,
        } => send(
            port,
            AgentRequest::Exec {
                command,
                shell,
                working_dir: cwd,
                timeout_ms,
            },
        ),
        C::Kill {
            pid,
            process,
            run,
            profile,
            instance,
            all,
        } => super::print_json(&crate::copies::kill(
            port,
            crate::copies::KillTarget {
                profile,
                instance,
                run_id: run,
                pid,
                process,
                all,
            },
        )?),
        C::WaitWindow {
            profile,
            instance,
            run,
            process,
            title,
            gone,
            timeout_ms,
        } => {
            let t = window(
                Target {
                    profile,
                    instance,
                    run,
                    process,
                    title,
                    hwnd: None,
                },
                false,
            )
            .resolve(port)?;
            send(
                t.port,
                AgentRequest::WaitWindow {
                    process_name: t.process,
                    title_contains: t.title,
                    run_id: t.run_id,
                    gone,
                    timeout_ms,
                },
            )
        }
        C::Verify {
            profile,
            instance,
            no_deploy,
            force_deploy,
            no_wait,
            quiet_ms,
            timeout_ms,
            tail,
            out,
        } => {
            let (mut report, t) = crate::ops::verify_change(
                port,
                &profile,
                &crate::ops::VerifyOptions {
                    up: true,
                    deploy: !no_deploy,
                    force_deploy,
                    wait: !no_wait,
                    quiet_ms,
                    timeout_ms,
                    tail,
                    instance,
                },
            )?;
            if let Some(out) = out {
                let out = absolute(out)?;
                let shot = crate::frames::Shot::new(&t, None, crate::protocol::CaptureMethod::Auto);
                let format = crate::frames::format_for_path(&out);
                match crate::frames::request(&shot, Some(out), format, None, None) {
                    Ok(captured) => report["screenshot"] = captured.meta,
                    Err(e) => {
                        report["screenshot"] = serde_json::json!({ "error": format!("{e:#}") })
                    }
                }
            }
            super::print_json(&report)?;
            if report["ok"] != true {
                bail!("{}", report["problems"]);
            }
            Ok(())
        }
        C::Act {
            steps,
            target,
            continue_on_error,
        } => {
            let text = match steps.strip_prefix('@') {
                Some(path) => std::fs::read_to_string(path)
                    .with_context(|| format!("Could not read {path}"))?,
                None => steps,
            };
            let steps: Vec<crate::plan::Step> =
                serde_json::from_str(&text).context("The steps are not a valid plan")?;
            let t = window(target, false).resolve(port)?;
            let data = crate::plan::run(&t, steps, !continue_on_error, &|c| {
                if c.coord_space == crate::plan::CoordSpace::Image && c.frame_id.is_none() {
                    bail!("coord_space \"image\" needs a frame_id on the command line");
                }
                Ok(c.frame_id.clone())
            })?;
            super::print_json(&data)?;
            if let Some(step) = data["failed_step"].as_u64() {
                bail!("Step {step} failed");
            }
            Ok(())
        }
        C::Clipboard { action } => match action {
            crate::cli::args::ClipboardCommand::Get { image } => {
                let (mut data, png) = crate::ops::clipboard_get(port, image.is_some())?;
                if let Some(path) = image {
                    if png.is_empty() {
                        bail!("The clipboard holds no image");
                    }
                    std::fs::write(&path, &png)
                        .with_context(|| format!("Could not write {path}"))?;
                    data["image_path"] = path.into();
                }
                super::print_json(&data)
            }
            crate::cli::args::ClipboardCommand::Set {
                text,
                file,
                image,
                paste,
                target,
            } => {
                let text = match file {
                    Some(f) => Some(
                        std::fs::read_to_string(&f)
                            .with_context(|| format!("Could not read {f}"))?,
                    ),
                    None => text,
                };
                let png = image
                    .map(|p| std::fs::read(&p).with_context(|| format!("Could not read {p}")))
                    .transpose()?;
                let t = window(target, false).resolve(port)?;
                super::print_json(&crate::ops::clipboard_set(&t, text, png, paste)?)
            }
        },
        C::WaitVisual {
            condition,
            target,
            quiet_ms,
            threshold,
            timeout_ms,
        } => {
            let t = window(target, false).resolve(port)?;
            let req = AgentRequest::WaitVisual {
                hwnd: t.hwnd,
                process_name: t.process,
                title_contains: t.title,
                run_id: t.run_id,
                condition,
                quiet_ms,
                threshold,
                timeout_ms,
            };
            let data = send_request(t.port, &req)?.into_data()?;
            super::print_json(&data)?;
            if data["met"].as_bool() != Some(true) {
                bail!("{}", data["note"].as_str().unwrap_or("The wait timed out"));
            }
            Ok(())
        }
        C::Events {
            profile,
            instance,
            process,
            title,
            run,
            kinds,
            types,
            logs,
            contains,
            quiet_ms,
            after,
            count,
            timeout_ms,
        } => {
            let t = window(
                Target {
                    profile,
                    instance,
                    run,
                    process,
                    title,
                    hwnd: None,
                },
                false,
            )
            .resolve(port)?;
            let filter = crate::protocol::EventFilter {
                kinds,
                process_name: t.process,
                title_contains: t.title,
                run_id: t.run_id,
                log_paths: logs.into_iter().map(absolute).collect::<Result<_>>()?,
                contains,
                quiet_ms,
                after_seq: after,
            };
            stream_events(t.port, filter, &types, count, timeout_ms)
        }
        C::ProcessStatus {
            profile,
            instance,
            run,
            pid,
            process,
        } => {
            let target = window(
                Target {
                    profile,
                    instance,
                    run,
                    process,
                    ..Target::default()
                },
                false,
            );
            super::print_json(&crate::copies::process_status(port, target, pid, None)?)
        }
        C::Control {
            action,
            target,
            pid,
            wait,
        } => {
            let t = window(target, false).resolve(port)?;
            let request = AgentRequest::Control {
                action,
                run_id: t.run_id,
                pid,
                process_name: t.process,
                title_contains: t.title,
                hwnd: t.hwnd,
                wait_ms: wait,
            };
            if action == ControlAction::Release
                && let AgentRequest::Control {
                    run_id: None,
                    pid: None,
                    process_name: None,
                    title_contains: None,
                    hwnd: None,
                    ..
                } = &request
            {
                bail!(
                    "Name the app to give back, such as --run or --profile. `vink control` lists the ones that a person controls."
                );
            }
            let data = send_request(t.port, &request)?.into_data()?;
            let report: crate::turns::ControlReport = serde_json::from_value(data)?;
            super::print_json(&report)?;
            if wait > 0 && !report.free {
                bail!("A person still has control after {wait} ms");
            }
            Ok(())
        }
        C::Focus { target } => {
            let t = window(target, false).resolve(port)?;
            send(
                t.port,
                AgentRequest::Focus {
                    hwnd: t.hwnd,
                    process_name: t.process,
                    title_contains: t.title,
                    run_id: t.run_id,
                },
            )
        }
        C::Screenshot {
            out,
            target,
            client_area,
            max_width,
            method,
            format,
            quality,
            since_frame,
        } => {
            let t = window(target, client_area).resolve(port)?;
            let max_width =
                max_width.or_else(|| t.profile.as_ref().and_then(|p| p.capture.max_width));
            let out_path = absolute(out)?;
            let req = AgentRequest::Screenshot {
                hwnd: t.hwnd,
                process_name: t.process,
                title_contains: t.title,
                run_id: t.run_id,
                client_area: t.client_area,
                max_width,
                method,
                format: format.unwrap_or_else(|| crate::frames::format_for_path(&out_path)),
                quality,
                since_frame,
                transient: false,
            };
            let (mut data, _) = crate::frames::screenshot(t.port, &req, &out_path)?;
            if let Some(id) = crate::frames::frame_id(&data) {
                data["click_with"] =
                    format!("vink click <x> <y> --frame {id} (x and y in this image's pixels)")
                        .into();
            }
            super::print_json(&data)
        }
        C::Key {
            keys,
            target,
            hold_ms,
            delay_ms,
            frame,
        } => send_to_window(target, port, |focus_process, run_id| AgentRequest::Key {
            keys,
            hold_ms,
            delay_ms,
            focus_process,
            run_id,
            frame_id: frame,
        }),
        C::Type {
            text,
            target,
            hold_ms,
            delay_ms,
            frame,
        } => send_to_window(target, port, |focus_process, run_id| {
            AgentRequest::TypeText {
                text,
                hold_ms,
                delay_ms,
                focus_process,
                run_id,
                frame_id: frame,
            }
        }),
        C::MouseMove {
            x,
            y,
            target,
            client_area,
            frame,
        } => {
            let t = pointed_at(target, client_area, port)?;
            send(
                t.port,
                AgentRequest::MouseMove {
                    x,
                    y,
                    relative_to_process: t.process,
                    relative_to_hwnd: t.hwnd,
                    run_id: t.run_id,
                    client_area: t.client_area,
                    frame_id: frame,
                },
            )
        }
        C::Click {
            x,
            y,
            target,
            button,
            double,
            client_area,
            hold_ms,
            frame,
        } => {
            let t = pointed_at(target, client_area, port)?;
            send(
                t.port,
                AgentRequest::Click {
                    x,
                    y,
                    button,
                    double,
                    relative_to_process: t.process,
                    relative_to_hwnd: t.hwnd,
                    run_id: t.run_id,
                    client_area: t.client_area,
                    hold_ms,
                    frame_id: frame,
                },
            )
        }
        C::Drag {
            x1,
            y1,
            x2,
            y2,
            target,
            button,
            steps,
            duration_ms,
            client_area,
            frame,
        } => {
            let t = pointed_at(target, client_area, port)?;
            send(
                t.port,
                AgentRequest::Drag {
                    x1,
                    y1,
                    x2,
                    y2,
                    button,
                    steps,
                    duration_ms,
                    relative_to_process: t.process,
                    relative_to_hwnd: t.hwnd,
                    run_id: t.run_id,
                    client_area: t.client_area,
                    frame_id: frame,
                },
            )
        }
        C::Scroll {
            delta,
            target,
            horizontal,
            x,
            y,
            client_area,
            frame,
        } => {
            let t = pointed_at(target, client_area, port)?;
            send(
                t.port,
                AgentRequest::Scroll {
                    delta,
                    horizontal,
                    x,
                    y,
                    relative_to_process: t.process,
                    relative_to_hwnd: t.hwnd,
                    run_id: t.run_id,
                    client_area: t.client_area,
                    frame_id: frame,
                },
            )
        }
        C::UiTree {
            target,
            name,
            control_type,
            depth,
            max,
        } => {
            let t = window(target, false).resolve(port)?;
            send(
                t.port,
                AgentRequest::UiTree {
                    hwnd: t.hwnd,
                    process_name: t.process,
                    title_contains: t.title,
                    run_id: t.run_id,
                    name,
                    control_type,
                    max_depth: depth,
                    max_nodes: max,
                },
            )
        }
        C::UiAct {
            name,
            control_type,
            exact,
            action,
            value,
            target,
        } => {
            let t = window(target, false).resolve(port)?;
            send(
                t.port,
                AgentRequest::UiAct {
                    hwnd: t.hwnd,
                    process_name: t.process,
                    title_contains: t.title,
                    run_id: t.run_id,
                    name,
                    control_type,
                    exact,
                    action,
                    value,
                },
            )
        }
        C::KeyDown {
            keys,
            lease_ms,
            target,
            frame,
        } => send_to_window(target, port, |focus_process, run_id| {
            AgentRequest::KeyDown {
                keys,
                lease_ms,
                focus_process,
                run_id,
                frame_id: frame,
                release_on_disconnect: false,
            }
        }),
        C::KeyUp { keys, target } => {
            send_to_window(target, port, |focus_process, run_id| AgentRequest::KeyUp {
                keys,
                focus_process,
                run_id,
            })
        }
        C::MouseMoveRelative {
            dx,
            dy,
            steps,
            duration_ms,
            target,
            frame,
        } => send_to_window(target, port, |focus_process, run_id| {
            AgentRequest::MouseMoveRelative {
                dx,
                dy,
                steps,
                duration_ms,
                focus_process,
                run_id,
                frame_id: frame,
            }
        }),
        C::Gamepad {
            target,
            pid,
            slot,
            buttons,
            lx,
            ly,
            rx,
            ry,
            lt,
            rt,
            hold_ms,
            delay_ms,
            sequence,
            hold,
            lease_ms,
            reset,
            disconnect,
        } => {
            let t = window(target, false).resolve(port)?;
            let steps = if reset || disconnect {
                Vec::new()
            } else if let Some(seq) = sequence {
                let text = match seq.strip_prefix('@') {
                    Some(path) => std::fs::read_to_string(path)
                        .with_context(|| format!("Could not read {path}"))?,
                    None => seq,
                };
                let mut json = serde_json::Deserializer::from_str(&text);
                crate::protocol::strict_gamepad_steps(&mut json)
                    .and_then(|steps| json.end().map(|()| steps))
                    .context(
                        "Invalid --sequence JSON (expected an array of gamepad step objects)",
                    )?
            } else {
                vec![crate::protocol::GamepadStep {
                    buttons,
                    lx,
                    ly,
                    rx,
                    ry,
                    lt,
                    rt,
                    hold_ms,
                    delay_ms,
                }]
            };
            send(
                t.port,
                AgentRequest::Gamepad {
                    pid,
                    process_name: t.process,
                    title_contains: t.title,
                    hwnd: t.hwnd,
                    run_id: t.run_id,
                    slot,
                    steps,
                    hold,
                    lease_ms,
                    reset,
                    disconnect,
                    release_on_disconnect: false,
                },
            )
        }
        _ => unreachable!("cli::run handles every other command"),
    }
}
