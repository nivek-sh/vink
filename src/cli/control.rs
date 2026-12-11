//! Commands that send one request to the running agent and print its reply.

use anyhow::{Context, Result, bail};

use super::Commands;
use crate::agent::send_request;
use crate::ops::WindowTarget;
use crate::protocol::{AgentRequest, AgentResponse};

pub(crate) fn send(port: u16, req: AgentRequest) -> Result<()> {
    match send_request(port, &req)? {
        AgentResponse::Ok { data } => super::print_json(&data),
        AgentResponse::Error { message, .. } => bail!("Agent error: {message}"),
    }
}

/// Prints events as JSON lines until `count` came or `timeout_ms` passed.
fn stream_events(
    port: u16,
    filter: crate::protocol::EventFilter,
    types: &[String],
    count: Option<usize>,
    timeout_ms: Option<u64>,
) -> Result<()> {
    use std::io::Write;
    use std::time::{Duration, Instant};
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
        if types.is_empty() || types.iter().any(|t| event["type"] == t.as_str()) {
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
fn target(
    profile: Option<String>,
    process: Option<String>,
    title: Option<String>,
    hwnd: Option<isize>,
    client_area: bool,
) -> WindowTarget {
    WindowTarget {
        profile,
        process,
        title,
        hwnd,
        client_area: client_area.then_some(true),
    }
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
            hide_rdp,
            gamepad,
            steam,
            instance,
            instance_objects,
            instance_folders,
            capture_output,
            label,
            log_files,
            crash_monitor,
        } => send(
            port,
            AgentRequest::Launch {
                exe,
                args,
                env: Default::default(),
                working_dir: cwd,
                wait_process,
                timeout_ms,
                run_as_invoker,
                hide_rdp,
                gamepad,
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
            },
        ),
        C::Runs { run, label } => send(port, AgentRequest::Runs { run_id: run, label }),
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
        C::Kill { pid, process, run } => send(
            port,
            AgentRequest::Kill {
                pid,
                process_name: process,
                run_id: run,
            },
        ),
        C::WaitWindow {
            profile,
            process,
            title,
            gone,
            timeout_ms,
        } => {
            let t = target(profile, process, title, None, false).resolve(port)?;
            send(
                t.port,
                AgentRequest::WaitWindow {
                    process_name: t.process,
                    title_contains: t.title,
                    gone,
                    timeout_ms,
                },
            )
        }
        C::Verify {
            profile,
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
            profile,
            process,
            title,
            hwnd,
            continue_on_error,
        } => {
            let text = match steps.strip_prefix('@') {
                Some(path) => std::fs::read_to_string(path)
                    .with_context(|| format!("Could not read {path}"))?,
                None => steps,
            };
            let steps: Vec<crate::plan::Step> =
                serde_json::from_str(&text).context("The steps are not a valid plan")?;
            let t = target(profile, process, title, hwnd, false).resolve(port)?;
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
                profile,
                process,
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
                let t = target(profile, process, None, None, false).resolve(port)?;
                super::print_json(&crate::ops::clipboard_set(&t, text, png, paste)?)
            }
        },
        C::WaitVisual {
            condition,
            profile,
            process,
            title,
            hwnd,
            quiet_ms,
            threshold,
            timeout_ms,
        } => {
            let t = target(profile, process, title, hwnd, false).resolve(port)?;
            let req = AgentRequest::WaitVisual {
                hwnd: t.hwnd,
                process_name: t.process,
                title_contains: t.title,
                condition,
                quiet_ms,
                threshold,
                timeout_ms,
            };
            let data = match send_request(t.port, &req)? {
                AgentResponse::Ok { data } => data,
                AgentResponse::Error { message, .. } => bail!("Agent error: {message}"),
            };
            super::print_json(&data)?;
            if data["met"].as_bool() != Some(true) {
                bail!("{}", data["note"].as_str().unwrap_or("The wait timed out"));
            }
            Ok(())
        }
        C::Events {
            profile,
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
            let t = target(profile, process, title, None, false).resolve(port)?;
            let filter = crate::protocol::EventFilter {
                kinds,
                process_name: t.process,
                title_contains: t.title,
                run_id: run,
                log_paths: logs.into_iter().map(absolute).collect::<Result<_>>()?,
                contains,
                quiet_ms,
                after_seq: after,
            };
            stream_events(t.port, filter, &types, count, timeout_ms)
        }
        C::ProcessStatus {
            profile,
            pid,
            process,
        } => {
            let t = target(profile, process, None, None, false).resolve(port)?;
            send(
                t.port,
                AgentRequest::ProcessStatus {
                    pid,
                    process_name: t.process,
                },
            )
        }
        C::Focus {
            profile,
            hwnd,
            process,
            title,
        } => {
            let t = target(profile, process, title, hwnd, false).resolve(port)?;
            send(
                t.port,
                AgentRequest::Focus {
                    hwnd: t.hwnd,
                    process_name: t.process,
                    title_contains: t.title,
                },
            )
        }
        C::Screenshot {
            out,
            profile,
            hwnd,
            process,
            title,
            client_area,
            max_width,
            method,
            format,
            quality,
            since_frame,
        } => {
            let t = target(profile, process, title, hwnd, client_area).resolve(port)?;
            let max_width =
                max_width.or_else(|| t.profile.as_ref().and_then(|p| p.capture.max_width));
            let out_path = absolute(out)?;
            let req = AgentRequest::Screenshot {
                hwnd: t.hwnd,
                process_name: t.process,
                title_contains: t.title,
                client_area: t.client_area,
                max_width,
                method,
                format: format.unwrap_or_else(|| crate::frames::format_for_path(&out_path)),
                quality,
                since_frame,
            };
            let (data, _) = crate::frames::screenshot(t.port, &req, &out_path)?;
            super::print_json(&data)
        }
        C::Key {
            keys,
            profile,
            hold_ms,
            delay_ms,
            process,
            frame,
        } => {
            let t = target(profile, process, None, None, false).resolve(port)?;
            send(
                t.port,
                AgentRequest::Key {
                    keys,
                    hold_ms,
                    delay_ms,
                    focus_process: t.process,
                    frame_id: frame,
                },
            )
        }
        C::Type {
            text,
            profile,
            hold_ms,
            delay_ms,
            process,
            frame,
        } => {
            let t = target(profile, process, None, None, false).resolve(port)?;
            send(
                t.port,
                AgentRequest::TypeText {
                    text,
                    hold_ms,
                    delay_ms,
                    focus_process: t.process,
                    frame_id: frame,
                },
            )
        }
        C::MouseMove {
            x,
            y,
            profile,
            process,
            hwnd,
            client_area,
            frame,
        } => {
            let t = target(profile, process, None, hwnd, client_area).resolve(port)?;
            send(
                t.port,
                AgentRequest::MouseMove {
                    x,
                    y,
                    relative_to_process: t.process,
                    relative_to_hwnd: t.hwnd,
                    client_area: t.client_area,
                    frame_id: frame,
                },
            )
        }
        C::Click {
            x,
            y,
            profile,
            button,
            double,
            process,
            hwnd,
            client_area,
            hold_ms,
            frame,
        } => {
            let t = target(profile, process, None, hwnd, client_area).resolve(port)?;
            send(
                t.port,
                AgentRequest::Click {
                    x,
                    y,
                    button,
                    double,
                    relative_to_process: t.process,
                    relative_to_hwnd: t.hwnd,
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
            profile,
            button,
            steps,
            duration_ms,
            process,
            hwnd,
            client_area,
            frame,
        } => {
            let t = target(profile, process, None, hwnd, client_area).resolve(port)?;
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
                    client_area: t.client_area,
                    frame_id: frame,
                },
            )
        }
        C::Scroll {
            delta,
            profile,
            horizontal,
            x,
            y,
            process,
            hwnd,
            client_area,
            frame,
        } => {
            let t = target(profile, process, None, hwnd, client_area).resolve(port)?;
            send(
                t.port,
                AgentRequest::Scroll {
                    delta,
                    horizontal,
                    x,
                    y,
                    relative_to_process: t.process,
                    relative_to_hwnd: t.hwnd,
                    client_area: t.client_area,
                    frame_id: frame,
                },
            )
        }
        C::UiTree {
            profile,
            process,
            title,
            hwnd,
            name,
            control_type,
            depth,
            max,
        } => {
            let t = target(profile, process, title, hwnd, false).resolve(port)?;
            send(
                t.port,
                AgentRequest::UiTree {
                    hwnd: t.hwnd,
                    process_name: t.process,
                    title_contains: t.title,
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
            profile,
            process,
            title,
            hwnd,
        } => {
            let t = target(profile, process, title, hwnd, false).resolve(port)?;
            send(
                t.port,
                AgentRequest::UiAct {
                    hwnd: t.hwnd,
                    process_name: t.process,
                    title_contains: t.title,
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
            profile,
            process,
            frame,
        } => {
            let t = target(profile, process, None, None, false).resolve(port)?;
            send(
                t.port,
                AgentRequest::KeyDown {
                    keys,
                    lease_ms,
                    focus_process: t.process,
                    frame_id: frame,
                    release_on_disconnect: false,
                },
            )
        }
        C::KeyUp { keys, profile } => {
            let t = target(profile, None, None, None, false).resolve(port)?;
            send(t.port, AgentRequest::KeyUp { keys })
        }
        C::MouseMoveRelative {
            dx,
            dy,
            steps,
            duration_ms,
            profile,
            process,
            frame,
        } => {
            let t = target(profile, process, None, None, false).resolve(port)?;
            send(
                t.port,
                AgentRequest::MouseMoveRelative {
                    dx,
                    dy,
                    steps,
                    duration_ms,
                    focus_process: t.process,
                    frame_id: frame,
                },
            )
        }
        C::Gamepad {
            profile,
            process,
            title,
            hwnd,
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
            let t = target(profile, process, title, hwnd, false).resolve(port)?;
            let steps = if reset || disconnect {
                Vec::new()
            } else if let Some(seq) = sequence {
                let text = match seq.strip_prefix('@') {
                    Some(path) => std::fs::read_to_string(path)
                        .with_context(|| format!("Could not read {path}"))?,
                    None => seq,
                };
                serde_json::from_str::<Vec<crate::protocol::GamepadStep>>(&text).context(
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
