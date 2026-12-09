//! Commands that send one request to the running agent and print its reply.

use anyhow::{Result, bail};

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
        C::Ping => send(port, AgentRequest::Ping),
        C::Windows { all } => send(port, AgentRequest::Windows { only_visible: !all }),
        C::Launch {
            exe,
            args,
            cwd,
            wait_process,
            timeout_ms,
            run_as_invoker,
            hide_rdp,
            no_hide_rdp,
            capture_output,
            label,
        } => send(
            port,
            AgentRequest::Launch {
                exe,
                args,
                working_dir: cwd,
                wait_process,
                timeout_ms,
                run_as_invoker,
                hide_rdp: hide_rdp && !no_hide_rdp,
                capture_output,
                label,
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
        C::ProcessStatus { run: Some(run), .. } => send(
            port,
            AgentRequest::Runs {
                run_id: Some(run),
                label: None,
            },
        ),
        C::ProcessStatus {
            profile,
            pid,
            process,
            run: None,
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
                out_path: out_path.clone(),
                inline: true,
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
            match send_request(t.port, &req)? {
                AgentResponse::Ok { mut data } => {
                    crate::frames::save_inline_image(&mut data, &out_path)?;
                    super::print_json(&data)
                }
                AgentResponse::Error { message, .. } => bail!("Agent error: {message}"),
            }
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
        _ => unreachable!("cli::run handles every other command"),
    }
}
