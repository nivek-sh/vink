//! Which copy of an app a command is for, when a profile has several open:
//! the one without a name and its instances.
//!
//! - To act on one (`kill`, and the window commands in `ops.rs`): the only
//!   copy that is running, or else the one without a name.
//! - To ask about one (`health`, `logs`, `process-status`), which may have
//!   ended: the newest run of the copy without a name, or else of the only named one. With `x`
//!   crashed and `x@b` still open, it is about the crash.
//! - `stop` without an instance closes them all.
//!
//! None of them picks one of several without saying so: they fail with the
//! list. `run_id` says which one by itself; `profile` next to it only gives
//! the port of its agent.

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::history::Whose;
use crate::ops::{
    ProfileRunChoice, WindowTarget, fetch_runs, format_running_copies, is_label_of,
    select_profile_run,
};
use crate::profile::{Profile, load_profile};
use crate::protocol::AgentRequest;
use crate::runs::RunInfo;

fn ask(port: u16, req: &AgentRequest) -> Result<Value> {
    crate::client::send_request(port, req)?.into_data()
}

fn profile_and_port(spec: Option<&str>, default_port: u16) -> Result<(Option<Profile>, u16)> {
    let prof = spec.map(load_profile).transpose()?.map(|(_, p)| p);
    let port = prof
        .as_ref()
        .map_or(default_port, |p| p.effective_port(default_port));
    Ok((prof, port))
}

/// Which runs `vink runs` is asked for, and the agent that has them.
pub fn whose_runs(
    default_port: u16,
    profile: Option<&str>,
    instance: Option<&str>,
    label: Option<String>,
) -> Result<(Whose, u16)> {
    check_choice(profile, instance, None)?;
    let (prof, port) = profile_and_port(profile, default_port)?;
    let whose = match (prof.map(|p| p.app.name), instance, label) {
        (Some(name), Some(instance), _) => Whose::Label(format!("{name}@{instance}")),
        (Some(name), None, _) => Whose::Profile(name),
        (None, _, label) => Whose::labelled(label),
    };
    Ok((whose, port))
}

/// `instance` names a copy of a profile, and `run_id` one of any.
pub fn check_choice(
    profile: Option<&str>,
    instance: Option<&str>,
    run_id: Option<&str>,
) -> Result<()> {
    if let Some(name) = instance {
        ensure!(profile.is_some(), "--instance requires --profile");
        ensure!(
            run_id.is_none(),
            "Pass either --run (run_id) or --instance, not both"
        );
        crate::protocol::check_instance_name(name)?;
    }
    Ok(())
}

/// The label of the copy that a question about profile `name` is for, or
/// `None` when the agent knows no run of it.
pub fn copy_asked_for(
    runs: &[RunInfo],
    name: &str,
    instance: Option<&str>,
) -> Result<Option<String>> {
    let known: Vec<&RunInfo> = runs
        .iter()
        .filter(|r| r.label.as_deref().is_some_and(|l| is_label_of(name, l)))
        .collect();
    let labels: BTreeSet<&str> = known.iter().filter_map(|r| r.label.as_deref()).collect();
    let has = |label: &str| labels.contains(label).then(|| label.to_string());
    if let Some(instance) = instance {
        let label = format!("{name}@{instance}");
        if let Some(label) = has(&label) {
            return Ok(Some(label));
        }
        let others = match known.as_slice() {
            [] => String::new(),
            some => format!(" It knows {}.", format_running_copies(some)),
        };
        bail!("The agent knows no run of {label}.{others}");
    }
    if let Some(label) = has(name) {
        return Ok(Some(label));
    }
    match labels.iter().collect::<Vec<_>>().as_slice() {
        [] => Ok(None),
        [only] => Ok(Some(only.to_string())),
        _ => bail!(
            "Profile '{name}' has several copies and none is the unnamed one: {}. Pass --instance <name> (or --run <id>) to choose one.",
            format_running_copies(&known)
        ),
    }
}

/// `vink health`.
pub struct HealthQuery<'a> {
    pub profile: Option<&'a str>,
    pub instance: Option<&'a str>,
    pub run_id: Option<&'a str>,
    pub tail_lines: usize,
    pub include_frame: bool,
    pub max_width: Option<u32>,
    pub format: crate::protocol::ImageFormat,
}

/// The report of a run, and its image if it was asked for.
pub fn health(default_port: u16, q: &HealthQuery) -> Result<(Value, Vec<u8>)> {
    check_choice(q.profile, q.instance, q.run_id)?;
    let (prof, port) = profile_and_port(q.profile, default_port)?;
    crate::client::require(port, "oracles")?;
    let label = match &prof {
        Some(prof) if q.run_id.is_none() => {
            let name = &prof.app.name;
            let label = copy_asked_for(&fetch_runs(port)?, name, q.instance)?;
            Some(label.with_context(|| format!("The agent knows no run of profile '{name}'"))?)
        }
        // The newest run of all.
        _ => None,
    };
    let req = AgentRequest::RunHealth {
        run_id: q.run_id.map(str::to_string),
        label,
        tail_lines: q.tail_lines,
        include_frame: q.include_frame,
        max_width: q.max_width,
        format: q.format,
    };
    let reply = crate::client::request(port, &req, Duration::from_secs(3))?;
    Ok((reply.resp.into_data()?, reply.attachment))
}

/// `vink logs`.
pub struct LogsQuery<'a> {
    pub profile: Option<&'a str>,
    pub instance: Option<&'a str>,
    pub run_id: Option<&'a str>,
    pub tail: usize,
    /// Only log files whose path contains it.
    pub file: Option<&'a str>,
    /// The end of the profile's log files, whoever wrote it.
    pub history: bool,
}

/// What a run wrote since it was launched, with its `run_id` and `label`. Of
/// a profile whose runs followed no log file, or with `history`, the end of
/// its log files instead: `profile` and `files`.
pub fn logs(default_port: u16, q: &LogsQuery) -> Result<Value> {
    check_choice(q.profile, q.instance, q.run_id)?;
    ensure!(
        !q.history || (q.run_id.is_none() && q.instance.is_none()),
        "history reads the log files of a profile, not those of one run or instance"
    );
    let (prof, port) = profile_and_port(q.profile, default_port)?;
    let run_output = |run_id: &str, label: Option<&str>| -> Result<Value> {
        let mut data = ask(
            port,
            &AgentRequest::RunOutput {
                run_id: run_id.to_string(),
                tail_lines: q.tail,
            },
        )?;
        data["label"] = label.into();
        if let Some(f) = q.file
            && let Some(logs) = data.get_mut("logs").and_then(|l| l.as_array_mut())
        {
            let f = f.to_lowercase();
            let path = |l: &Value| l["path"].as_str().map(str::to_lowercase);
            logs.retain(|l| path(l).is_some_and(|p| p.contains(&f)));
        }
        Ok(data)
    };
    if let Some(run_id) = q.run_id {
        let mut data = run_output(run_id, None)?;
        let of = AgentRequest::Runs {
            run_id: Some(run_id.into()),
            label: None,
        };
        data["label"] = ask(port, &of)?["label"].clone();
        return Ok(data);
    }
    let Some(prof) = prof else {
        bail!("logs needs a profile or a run id");
    };
    let name = &prof.app.name;
    if !q.history
        && let Some(run) = run_with_logs(port, name, q.instance)?
    {
        let mut data = run_output(&run.run_id, run.label.as_deref())?;
        data["profile"] = name.as_str().into();
        return Ok(data);
    }
    Ok(json!({
        "profile": name,
        "files": crate::profile::read_profile_logs(&prof, q.tail, q.file),
    }))
}

/// The run whose output answers for a profile, if its log files do not.
fn run_with_logs(port: u16, name: &str, instance: Option<&str>) -> Result<Option<RunInfo>> {
    let runs = match fetch_runs(port) {
        Ok(runs) => runs,
        Err(e) if instance.is_some() => return Err(e),
        // Its log files are there without an agent.
        Err(_) => return Ok(None),
    };
    let Some(label) = copy_asked_for(&runs, name, instance)? else {
        return Ok(None);
    };
    let mut of_it = runs
        .into_iter()
        .rev()
        .filter(|r| r.label.as_ref() == Some(&label))
        .collect::<Vec<_>>();
    let with_logs = of_it.iter().position(|r| !r.log_files.is_empty());
    Ok(match with_logs {
        Some(at) => Some(of_it.swap_remove(at)),
        // The profile's files are not those of a named copy.
        None if label != name => Some(of_it.swap_remove(0)),
        None => None,
    })
}

/// `vink kill`.
#[derive(Debug, Default)]
pub struct KillTarget {
    pub profile: Option<String>,
    pub instance: Option<String>,
    pub run_id: Option<String>,
    pub pid: Option<u32>,
    pub process: Option<String>,
    /// Every copy of the profile.
    pub all: bool,
}

/// Ends every run of the profile, what an app left behind included.
fn kill_all(port: u16, prof: &Profile) -> Result<Value> {
    let name = &prof.app.name;
    let running: Vec<String> = fetch_runs(port)?
        .into_iter()
        .filter(|r| r.running && r.label.as_deref().is_some_and(|l| is_label_of(name, l)))
        .map(|r| r.run_id)
        .collect();
    ensure!(
        !running.is_empty(),
        "No copy of profile '{name}' is running"
    );
    let (mut runs, mut killed, mut failed) = (Vec::new(), Vec::new(), Vec::new());
    for run_id in running {
        let req = AgentRequest::Kill {
            pid: None,
            process_name: None,
            run_id: Some(run_id.clone()),
        };
        // One that cannot be ended is no reason to leave the others.
        match ask(port, &req) {
            Ok(done) => {
                killed.extend(killed_pids(&done));
                runs.push(done);
            }
            Err(e) => failed.push(format!("{run_id}: {e:#}")),
        }
    }
    ensure!(
        failed.is_empty(),
        "Killed {} of {} copies of '{name}'. {}",
        runs.len(),
        runs.len() + failed.len(),
        failed.join("; ")
    );
    Ok(serde_json::json!({ "killed_pids": killed, "runs": runs }))
}

fn killed_pids(killed: &Value) -> Vec<Value> {
    let pids = |key: &str| killed[key].as_array().cloned().unwrap_or_default();
    [pids("closed"), pids("terminated")].concat()
}

/// Ends a process, or those of a run. `killed_pids` has them all.
pub fn kill(default_port: u16, t: KillTarget) -> Result<Value> {
    check_choice(
        t.profile.as_deref(),
        t.instance.as_deref(),
        t.run_id.as_deref(),
    )?;
    let by_process = t.pid.is_some() || t.process.is_some();
    ensure!(
        !(by_process && (t.run_id.is_some() || t.instance.is_some())),
        "A run or an instance is killed whole: do not pass a pid or a process with it"
    );
    ensure!(
        t.pid.is_none() || t.process.is_none(),
        "Pass either a pid or a process, not both"
    );
    let (prof, port) = profile_and_port(t.profile.as_deref(), default_port)?;
    if t.all {
        ensure!(
            !by_process && t.run_id.is_none() && t.instance.is_none(),
            "All the copies of a profile: do not pass a run, an instance, a pid or a process with it"
        );
        return kill_all(
            port,
            prof.as_ref()
                .context("To kill all the copies, pass a profile")?,
        );
    }
    let mut req = (t.pid, t.process, t.run_id);
    if let Some(prof) = &prof
        && !by_process
        && req.2.is_none()
    {
        match select_profile_run(&fetch_runs(port)?, &prof.app.name, t.instance.as_deref())? {
            ProfileRunChoice::Run(id) => req.2 = Some(id),
            // It was started outside vink.
            ProfileRunChoice::NoRuns => {
                let process = prof.app.target_process.clone();
                req.1 = Some(process.with_context(|| {
                    format!("No copy of profile '{}' is running", prof.app.name)
                })?);
            }
        }
    }
    let (pid, process_name, run_id) = req;
    ensure!(
        pid.is_some() || process_name.is_some() || run_id.is_some(),
        "kill needs a pid, a process, a run or a profile"
    );
    let mut data = ask(
        port,
        &AgentRequest::Kill {
            pid,
            process_name,
            run_id,
        },
    )?;
    if data.get("killed_pids").is_none() {
        data["killed_pids"] = killed_pids(&data).into();
    }
    Ok(data)
}

/// `vink stop`: `stopped` has what was stopped, and is empty if nothing ran.
pub fn stop(
    default_port: u16,
    profile: Option<&str>,
    instance: Option<&str>,
    run_id: Option<&str>,
    grace: Duration,
) -> Result<Value> {
    check_choice(profile, instance, run_id)?;
    if let Some(run_id) = run_id {
        let (_, port) = profile_and_port(profile, default_port)?;
        return ask(
            port,
            &AgentRequest::Stop {
                run_id: Some(run_id.into()),
                label: None,
                grace_ms: grace.as_millis() as u64,
            },
        );
    }
    let profile = profile.context("stop needs a profile or a run id")?;
    crate::ops::stop_profile(default_port, profile, instance, grace)
}

/// `vink process-status`: one run, one process, or without a target the runs
/// the agent has.
pub fn process_status(
    default_port: u16,
    target: WindowTarget,
    pid: Option<u32>,
    label: Option<String>,
) -> Result<Value> {
    check_choice(
        target.profile.as_deref(),
        target.instance.as_deref(),
        target.run_id.as_deref(),
    )?;
    let by_process = pid.is_some() || target.process.is_some();
    let by_run = target.run_id.is_some() || target.instance.is_some();
    ensure!(
        !(by_process && by_run),
        "A run or an instance is one thing and a pid or a process another: pass only one"
    );
    if target.profile.is_none() && !by_process && !by_run {
        return ask(
            default_port,
            &AgentRequest::Runs {
                run_id: None,
                label,
            },
        );
    }
    ensure!(label.is_none(), "A label lists runs: pass it alone");
    if by_run {
        let (prof, port) = profile_and_port(target.profile.as_deref(), default_port)?;
        let run_id = match (target.run_id, prof) {
            (Some(id), _) => id,
            (None, prof) => {
                let name = prof.context("--instance requires --profile")?.app.name;
                let runs = fetch_runs(port)?;
                let label = copy_asked_for(&runs, &name, target.instance.as_deref())?;
                let newest = runs.iter().rev().find(|r| r.label == label);
                newest.context("No run with that label")?.run_id.clone()
            }
        };
        return crate::history::show(port, &run_id);
    }
    let t = target.resolve(default_port)?;
    ask(
        t.port,
        &AgentRequest::ProcessStatus {
            pid,
            process_name: t.process,
        },
    )
}

#[cfg(test)]
#[path = "copies_tests.rs"]
mod tests;
