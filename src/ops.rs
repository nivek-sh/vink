use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use windows::Win32::Foundation::{
    GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation,
};
use windows::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};

use crate::agent::{send_request, send_request_with_timeout};
use crate::history::{InitialState, LaunchContext, StartedFrom};
use crate::host::{find_running_host_hwnd, stop_running_host};
use crate::profile::{Profile, SessionSection, load_profile};
use crate::protocol::{AgentRequest, AgentResponse, VisualCondition};
use crate::setup::{find_user_child_sessions, logoff_child_session_safe};
use serde_json::json;
use sha2::Digest;

const DETACHED_PROCESS_FLAG: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP_FLAG: u32 = 0x0000_0200;

/// Spawns a process that outlives this one without handing it our standard
/// handles. Rust creates every child with handle inheritance on, so a detached
/// host would otherwise keep the caller's stdout pipe open, and anything
/// reading vink's output (`vink up | tee`, CI, the SDKs) would wait until the
/// host exits. The flags are restored afterwards.
fn spawn_detached(cmd: &mut Command) -> std::io::Result<Child> {
    let std_ids: [STD_HANDLE; 3] = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];
    let mut restore: Vec<HANDLE> = Vec::new();
    for id in std_ids {
        let Ok(handle) = (unsafe { GetStdHandle(id) }) else {
            continue;
        };
        if handle.is_invalid() || restore.contains(&handle) {
            continue;
        }
        let mut flags = 0u32;
        if unsafe { GetHandleInformation(handle, &mut flags) }.is_ok()
            && flags & HANDLE_FLAG_INHERIT.0 != 0
            && unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)) }
                .is_ok()
        {
            restore.push(handle);
        }
    }
    let child = cmd.spawn();
    for handle in restore {
        let _ = unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT) };
    }
    child
}

pub fn load_optional_profile(spec: Option<&str>) -> Result<Option<Profile>> {
    match spec {
        Some(s) => Ok(Some(load_profile(s)?.1)),
        None => Ok(None),
    }
}

/// Status of the host (setup, GPU policy, preview window) plus the live agent.
pub fn status_snapshot(port: u16) -> serde_json::Value {
    let agent =
        match send_request_with_timeout(port, &AgentRequest::Status, Duration::from_millis(500)) {
            Ok(AgentResponse::Ok { data }) => Some(data),
            _ => None,
        };
    serde_json::json!({
        "host": crate::setup::query_system_status(),
        "host_window": crate::host::control_preview(crate::host::PreviewAction::Status).ok(),
        "agent": agent,
    })
}

/// Which window an input or capture command targets. A profile supplies the
/// agent instance, the default process and the default client-area setting;
/// explicit values win.
#[derive(Debug, Default, Clone, serde::Deserialize)]
pub struct WindowTarget {
    pub profile: Option<String>,
    pub instance: Option<String>,
    pub run_id: Option<String>,
    pub process: Option<String>,
    pub title: Option<String>,
    pub hwnd: Option<isize>,
    pub client_area: Option<bool>,
}

pub struct ResolvedTarget {
    pub port: u16,
    pub run_id: Option<String>,
    pub process: Option<String>,
    pub title: Option<String>,
    pub hwnd: Option<isize>,
    pub client_area: bool,
    pub profile: Option<Profile>,
}

/// Outcome of choosing a running run for a profile (and optional instance).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProfileRunChoice {
    /// Target this specific run.
    Run(String),
    /// No running run of this profile is known to the agent; fall back to
    /// matching by process name (e.g. an app started outside vink).
    NoRuns,
}

pub(crate) fn format_running_copies(runs: &[&crate::runs::RunInfo]) -> String {
    runs.iter()
        .map(|r| match &r.label {
            Some(l) => format!("{l} ({})", r.run_id),
            None => r.run_id.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Chooses which running run of `profile_name` to act on.
///
/// - With `instance`: selects the newest running run labelled
///   `<profile>@<instance>`, or fails listing any other running copies.
/// - Without `instance`:
///   - 0 running runs -> `NoRuns` (keep matching by process name).
///   - 1 running run -> use it.
///   - Several -> use the single unnamed copy (`label == profile_name`); if
///     there is none (or more than one), fail listing the running copies and
///     telling the user to pass `--instance` (or `--run`). Never pick silently.
pub(crate) fn select_profile_run(
    runs: &[crate::runs::RunInfo],
    profile_name: &str,
    instance: Option<&str>,
) -> Result<ProfileRunChoice> {
    let active: Vec<&crate::runs::RunInfo> = runs
        .iter()
        .filter(|r| {
            r.running
                && r.label
                    .as_deref()
                    .is_some_and(|l| is_label_of(profile_name, l))
        })
        .collect();

    if let Some(inst) = instance {
        let wanted = format!("{profile_name}@{inst}");
        if let Some(found) = active
            .iter()
            .rev()
            .find(|r| r.label.as_deref() == Some(wanted.as_str()))
        {
            return Ok(ProfileRunChoice::Run(found.run_id.clone()));
        }
        if active.is_empty() {
            bail!(
                "No running copy of profile '{profile_name}' with instance '{inst}'. Start it with `vink run --profile {profile_name} --instance {inst}`."
            );
        }
        bail!(
            "No running copy of profile '{profile_name}' with instance '{inst}'. Running copies: {}. Start it with `vink run --profile {profile_name} --instance {inst}`.",
            format_running_copies(&active)
        );
    }

    match active.as_slice() {
        [] => Ok(ProfileRunChoice::NoRuns),
        [only] => Ok(ProfileRunChoice::Run(only.run_id.clone())),
        many => {
            let unnamed: Vec<&crate::runs::RunInfo> = many
                .iter()
                .copied()
                .filter(|r| r.label.as_deref() == Some(profile_name))
                .collect();
            match unnamed.as_slice() {
                [only] => Ok(ProfileRunChoice::Run(only.run_id.clone())),
                [] => bail!(
                    "Multiple copies of profile '{profile_name}' are running and none is the unnamed copy: {}. Pass --instance <name> (or --run <id>) to choose one.",
                    format_running_copies(many)
                ),
                _ => bail!(
                    "Multiple unnamed copies of profile '{profile_name}' are running: {}. Pass --run <id> (or --instance <name>) to choose one.",
                    format_running_copies(many)
                ),
            }
        }
    }
}

pub(crate) fn fetch_runs(port: u16) -> Result<Vec<crate::runs::RunInfo>> {
    let data = match send_request(
        port,
        &AgentRequest::Runs {
            run_id: None,
            label: None,
        },
    )? {
        AgentResponse::Ok { data } => data,
        AgentResponse::Error { message, .. } => bail!("Agent error: {message}"),
    };
    serde_json::from_value(data["runs"].clone()).context("Invalid runs response from agent")
}

impl WindowTarget {
    pub fn resolve(self, default_port: u16) -> Result<ResolvedTarget> {
        if self.instance.is_some() && self.profile.is_none() {
            bail!("--instance requires --profile");
        }
        if self.instance.is_some() && self.run_id.is_some() {
            bail!("Pass either --run (run_id) or --instance, not both");
        }
        let profile = load_optional_profile(self.profile.as_deref())?;
        let port = profile
            .as_ref()
            .map(|p| p.effective_port(default_port))
            .unwrap_or(default_port);
        let process = self
            .process
            .or_else(|| profile.as_ref().and_then(|p| p.app.target_process.clone()));
        let client_area = self.client_area.unwrap_or_else(|| {
            profile
                .as_ref()
                .map(|p| p.capture.client_area)
                .unwrap_or(false)
        });

        let run_id = if let Some(id) = self.run_id {
            crate::client::require(port, "run_target")?;
            Some(id)
        } else if let Some(inst) = self.instance.as_deref() {
            let prof = profile
                .as_ref()
                .expect("instance checked to require profile");
            prof.instance(inst).check()?;
            crate::client::require(port, "run_target")?;
            let runs = fetch_runs(port)?;
            match select_profile_run(&runs, &prof.app.name, Some(inst))? {
                ProfileRunChoice::Run(id) => Some(id),
                ProfileRunChoice::NoRuns => unreachable!("instance returns Run or Err"),
            }
        } else if let Some(prof) = &profile {
            // An explicit HWND already identifies a single window.
            if self.hwnd.is_some() || !crate::client::has_feature(port, "run_target") {
                None
            } else {
                match fetch_runs(port) {
                    Ok(runs) => match select_profile_run(&runs, &prof.app.name, None)? {
                        ProfileRunChoice::Run(id) => Some(id),
                        ProfileRunChoice::NoRuns => None,
                    },
                    Err(_) => None,
                }
            }
        } else {
            None
        };

        Ok(ResolvedTarget {
            port,
            run_id,
            process,
            title: self.title,
            hwnd: self.hwnd,
            client_area,
            profile,
        })
    }
}

/// `vink up` / `vink_up` options; unset values come from the profile.
#[derive(Debug, Default)]
pub struct UpOptions {
    pub profile: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub visible: bool,
    pub audio: bool,
    pub clipboard: bool,
    /// Let Windows start the user's startup programs in the session.
    pub startup_apps: bool,
    pub wait_ms: u64,
    /// Close a session whose agent is gone or outdated before starting.
    pub repair: bool,
}

impl UpOptions {
    /// The session to open: these options over the profile's.
    fn session(&self, profile: Option<&SessionSection>) -> SessionSection {
        let base = profile.cloned().unwrap_or_default();
        SessionSection {
            width: self.width.unwrap_or(base.width),
            height: self.height.unwrap_or(base.height),
            background: base.background && !self.visible,
            audio: base.audio || self.audio,
            clipboard: base.clipboard || self.clipboard,
            startup_apps: base.startup_apps || self.startup_apps,
            port: base.port,
        }
    }
}

pub fn up(default_port: u16, opts: &UpOptions) -> Result<serde_json::Value> {
    let prof = load_optional_profile(opts.profile.as_deref())?;
    let port = prof
        .as_ref()
        .map(|p| p.effective_port(default_port))
        .unwrap_or(default_port);
    let session = opts.session(prof.as_ref().map(|p| &p.session));
    let (width, height) = (session.width, session.height);
    let repaired = if opts.repair {
        repair_session(port)
    } else {
        None
    };
    let mut res = ensure_session_up(port, &session, opts.wait_ms)?;
    if let Some(closed) = repaired {
        res["repaired"] = closed;
    }
    // Only warn about a size someone asked for, not the 1280x720 fallback.
    let size_requested = opts.width.is_some() || opts.height.is_some() || prof.is_some();
    if size_requested && let Some(warning) = size_mismatch_warning(&res, width, height) {
        res["warning"] = warning.into();
    }
    Ok(res)
}

/// A session that is already running keeps its resolution. Says so when it
/// differs from the one asked for.
fn size_mismatch_warning(up: &serde_json::Value, width: i32, height: i32) -> Option<String> {
    if up["already_running"] != true {
        return None;
    }
    let agent = &up["agent"];
    let (w, h) = (
        agent["screen_width"].as_i64()?,
        agent["screen_height"].as_i64()?,
    );
    if (w, h) == (i64::from(width), i64::from(height)) {
        return None;
    }
    Some(format!(
        "The session is already running at {w}x{h}, so {width}x{height} was not applied. Run `vink shutdown` and then `vink up` again to change it (apps running in the session are closed)."
    ))
}

/// `vink run` / `vink_run` options.
#[derive(Debug, Default)]
pub struct RunOptions {
    pub up: bool,
    pub deploy: bool,
    pub force_deploy: bool,
    pub restart: bool,
    pub no_hide_rdp: bool,
    /// Start another copy of the app under this name.
    pub instance: Option<String>,
    /// Delete the instance's own files first, after stopping it.
    pub fresh: bool,
    /// Put this saved state back into the instance first (`vink state`).
    pub state: Option<String>,
    /// Delete the instance's `[state] paths` first, keeping the rest.
    pub clean_state: bool,
    /// Put this generation in the instance first: an id, an alias or `latest`.
    pub generation: Option<String>,
    /// Override `[instances] vram` (`warn`, `refuse`, `off`) for this launch.
    pub vram: Option<crate::profile::VramPolicy>,
    /// Override `[instances] handover_ms` for this launch (`0` disables).
    pub handover_ms: Option<u64>,
}

/// Launch a profile's app: optionally bring the session up, stop running
/// instances and run the deploy steps first.
pub fn run_profile(default_port: u16, spec: &str, opts: &RunOptions) -> Result<serde_json::Value> {
    let (path, prof) = load_profile(spec)?;
    run_loaded(prof.effective_port(default_port), &path, &prof, opts)
}

/// `run_profile` for a profile that was read already, from `prof_path`.
pub fn run_loaded(
    port: u16,
    prof_path: &std::path::Path,
    prof: &Profile,
    opts: &RunOptions,
) -> Result<serde_json::Value> {
    let resolved = prof.resolve_launch(opts.instance.as_deref())?;

    let up_result = if opts.up {
        let mut res = ensure_session_up(port, &prof.session, 25_000)?;
        if let Some(warning) = size_mismatch_warning(&res, prof.session.width, prof.session.height)
        {
            res["warning"] = warning.into();
        }
        Some(res)
    } else {
        None
    };
    check_elevation(
        port,
        prof,
        opts.instance.as_deref(),
        &resolved.args,
        &resolved.env,
    )?;
    // An older agent would drop the variables and start the app without them.
    if !resolved.env.is_empty() {
        crate::client::require(port, "launch_env")?;
    }
    if !prof.app.input.is_session() {
        crate::client::require(port, "app_input")?;
    }

    let instance = opts.instance.as_deref().map(|name| prof.instance(name));
    let deploy_instance = match &opts.instance {
        Some(name) => Some(prof.deploy_instance(name)?),
        None => None,
    };
    let own_files = deploy_instance.as_ref().and_then(|i| i.files.as_ref());
    check_fresh_allowed(
        opts.fresh,
        opts.instance.as_deref(),
        own_files.is_some(),
        resolved.instance_dir.is_some(),
    )?;
    let touches_state = opts.state.is_some() || opts.clean_state;
    let mut state_parts = Vec::new();
    let mut apart = None;
    if touches_state {
        let name = opts
            .instance
            .as_deref()
            .context("--state and --clean-state need --instance: a state belongs to an instance")?;
        let scope = crate::state::Scope::of_profile(prof, name)?;
        if let Some(state) = &opts.state {
            state_parts = crate::state::check_saved(prof, state)?;
        }
        // Otherwise what the instance has from a generation goes away first.
        if !opts.fresh && opts.generation.is_none() {
            let mut parts = state_parts.clone();
            if opts.clean_state {
                parts.extend(scope.rels());
            }
            crate::generation::check_state_apart(&scope.store, name, &parts)?;
            apart = Some((scope.store, parts));
        }
    }
    let generation = match (&opts.generation, opts.instance.as_deref()) {
        (Some(_), None) => {
            bail!("--generation needs --instance: the original folders are never changed")
        }
        (Some(spec), Some(name)) => {
            ensure!(
                !opts.deploy && !opts.force_deploy,
                "--generation and --deploy both say what is deployed: use one of them"
            );
            ensure!(
                opts.state.is_none() || !prof.state.paths.is_empty(),
                "Without [state] paths in the profile, a saved state may also hold deployed files, and they would mix with the generation's: list its saves and settings there"
            );
            let generation = crate::generation::find_for(prof, spec)?;
            generation.check(prof, name)?;
            generation.check_apart_from(prof, name, &state_parts)?;
            Some(generation)
        }
        (None, _) => None,
    };
    let label = match &instance {
        Some(i) => {
            i.check()?;
            format!("{}@{}", prof.app.name, i.name)
        }
        None => prof.app.name.clone(),
    };
    let mut warnings: Vec<String> = Vec::new();
    if let Some(name) = opts.instance.as_deref()
        && own_files.is_some()
        && (generation.is_some() || !opts.fresh)
        && let Some(agent) = no_own_programs(port)
    {
        warnings.extend(crate::generation::check_programs(
            prof,
            name,
            generation.as_ref(),
            agent,
        )?);
    }
    let touches_files = opts.fresh || touches_state || generation.is_some();
    let replaces = opts.restart || touches_files;
    let replacing = replaces.then_some(label.as_str());
    if prof.instances.max.is_some()
        && let Ok(AgentResponse::Ok { data }) = send_request(
            port,
            &AgentRequest::Runs {
                run_id: None,
                label: None,
            },
        )
    {
        check_instance_limit(&prof.app.name, prof.instances.max, &data["runs"], replacing)?;
    }

    // Nothing below may change the instance's files unless it is known to have ended.
    let stopped = if replaces {
        Some(stop_profile_runs(port, prof, Some(&label), Duration::ZERO)?)
    } else {
        None
    };

    if let Some(name) = opts.instance.as_deref()
        && touches_files
    {
        crate::state::ensure_no_other_run(port, prof, name)?;
    }

    check_vram_before_launch(port, prof, opts.vram, &mut warnings)?;

    if let Some(name) = opts.instance.as_deref()
        && crate::state::recover_instance(std::path::Path::new(&prof.app.launch_exe), name)?
    {
        warnings.push(format!(
            "A change to the files of instance {name} was interrupted. They are back as they were before it"
        ));
        // And so is the generation it had.
        if let Some((store, parts)) = &apart {
            crate::generation::check_state_apart(store, name, parts)?;
        }
    }

    // What a crash left in the instance, kept before anything changes it.
    let failure_state = match opts.instance.as_deref() {
        Some(name) if own_files.is_some() || resolved.instance_dir.is_some() => {
            crate::state::keep_failure(port, prof, name)?
        }
        _ => None,
    };

    if opts.fresh {
        if let Some(files) = own_files {
            files.forget()?;
        } else if let Some(name) = opts.instance.as_deref() {
            crate::instances::forget(std::path::Path::new(&prof.app.launch_exe), name)?;
        }
    }

    let (mut cleaned, mut restored, mut placed) = (None, None, None);
    if let Some(name) = opts.instance.as_deref() {
        if opts.clean_state {
            cleaned = Some(crate::state::clean_profile(prof, name)?);
        }
        if let Some(generation) = &generation {
            let report = crate::generation::place(prof, name, generation, None)?;
            placed = Some(serde_json::to_value(report)?);
        }
        if let Some(state) = &opts.state {
            restored = Some(crate::state::restore_profile(prof, name, state)?);
        }
    }

    let deploy_report = if opts.deploy || opts.force_deploy {
        Some(crate::profile::run_deploy(
            prof,
            opts.force_deploy,
            false,
            deploy_instance.as_ref(),
        )?)
    } else {
        None
    };

    if placed.is_none()
        && own_files.is_some()
        && let Some(name) = opts.instance.as_deref()
    {
        match crate::generation::status(prof, name) {
            Ok(Some(status)) => placed = Some(serde_json::to_value(status)?),
            Ok(None) => {}
            Err(e) => warnings.push(format!("Its generation is unknown: {e:#}")),
        }
    }

    if let Some(dir) = &resolved.instance_dir {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("Could not create instance directory {dir}"))?;
    }

    let context = LaunchContext {
        profile: Some(prof.app.name.clone()),
        profile_sha256: Some(applied_profile_sha256(prof, opts)?),
        generation: placed
            .as_ref()
            .and_then(|p| p["id"].as_str())
            .map(str::to_string),
        generation_changed: placed
            .as_ref()
            .is_some_and(|p| p["changed"]["count"].as_u64().unwrap_or(0) > 0),
        initial_state: Some(match &restored {
            Some(state) => InitialState::saved(&state.name, state.id.clone()),
            None if cleaned.is_some() || opts.fresh => InitialState::of(StartedFrom::Empty),
            None if own_files.is_some() || resolved.instance_dir.is_some() => {
                InitialState::of(StartedFrom::Inherited)
            }
            None => InitialState::of(StartedFrom::Unknown),
        }),
        keep: prof.history.keep.clone(),
    };
    let launch = match send_request(
        port,
        &AgentRequest::Launch {
            exe: prof.app.launch_exe.clone(),
            args: resolved.args,
            env: resolved.env,
            working_dir: prof.app.working_dir.clone(),
            wait_process: prof.app.target_process.clone(),
            timeout_ms: prof.app.wait_timeout_ms,
            run_as_invoker: prof.app.run_as_invoker,
            hide_rdp: !opts.no_hide_rdp && prof.app.hide_rdp,
            gamepad: prof.app.gamepad,
            input: prof.app.input,
            steam: prof.app.steam,
            instance,
            capture_output: false,
            label: Some(label),
            log_files: prof.logs.files.clone(),
            crash_monitor: prof.app.crash_monitor,
            handover_ms: opts.handover_ms.or(prof.instances.handover_ms),
            context: Some(Box::new(context)),
        },
    )? {
        AgentResponse::Ok { data } => data,
        AgentResponse::Error { message, .. } => bail!("Agent error: {message}"),
    };

    if let Some(files) = own_files {
        let _ = files.record_metadata(
            std::path::Path::new(&prof.app.launch_exe),
            Some(&prof.app.name),
        );
    }

    let mut out = serde_json::json!({
        "profile": prof.app.name,
        "profile_path": prof_path.display().to_string(),
        "up": up_result,
        "stopped": stopped,
        "deploy": deploy_report,
        "launch": launch,
    });
    if let Some(kept) = failure_state {
        out["failure_state"] = serde_json::to_value(kept)?;
    }
    if let Some(paths) = cleaned {
        out["clean_state"] = json!(paths);
    }
    if let Some(restored) = restored {
        out["state"] = serde_json::to_value(restored)?;
    }
    if let Some(placed) = placed {
        out["generation"] = placed;
    }
    if opts.instance.is_some()
        && let Some(warning) = crate::instances::default_size_warning()
    {
        warnings.push(warning);
    }
    if !warnings.is_empty() {
        out["warnings"] = json!(warnings);
    }
    if let Some(dir) = resolved.instance_dir {
        out["instance_dir"] = dir.into();
    }
    Ok(out)
}

/// Why the agent would start the original programs and not an instance's own,
/// if it would. The launch reports a missing agent.
fn no_own_programs(port: u16) -> Option<crate::generation::NoPrograms> {
    use crate::generation::NoPrograms;
    let Ok(AgentResponse::Ok { data }) = send_request(port, &AgentRequest::Status) else {
        return None;
    };
    if data["launch_restricted"].as_bool() == Some(true) {
        return Some(NoPrograms::Restricted);
    }
    (!crate::client::has_feature(port, "instance_programs")).then_some(NoPrograms::Older)
}

/// SHA-256 of the profile with its defaults and what `opts` change of it, as
/// a generation's is made. Two runs with the same one were told the same.
pub(crate) fn applied_profile_sha256(prof: &Profile, opts: &RunOptions) -> Result<String> {
    let mut applied = prof.clone();
    applied.app.hide_rdp &= !opts.no_hide_rdp;
    applied.instances.vram = opts.vram.unwrap_or(applied.instances.vram);
    applied.instances.handover_ms = opts.handover_ms.or(applied.instances.handover_ms);
    let text = serde_json::to_string_pretty(&applied)?;
    Ok(crate::state::hex(sha2::Sha256::digest(text)))
}

fn check_fresh_allowed(
    fresh: bool,
    instance: Option<&str>,
    has_folders: bool,
    has_instance_dir: bool,
) -> Result<()> {
    if fresh && (instance.is_none() || (!has_folders && !has_instance_dir)) {
        bail!(
            "--fresh deletes an instance's own files: pass --instance, and use [instances] folders or {{instance_dir}} in [instances] args/env."
        );
    }
    Ok(())
}

/// Refuses to launch when `max` live copies of `profile` are already running.
/// Runs with `replacing_label` are ignored because `--restart` / `--fresh` is
/// about to stop them.
fn check_instance_limit(
    profile: &str,
    max: Option<usize>,
    runs: &serde_json::Value,
    replacing_label: Option<&str>,
) -> Result<()> {
    let Some(limit) = max else {
        return Ok(());
    };
    let live: Vec<(&str, &str)> = runs
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["running"] == true)
        .filter_map(|r| {
            let label = r["label"].as_str()?;
            let id = r["run_id"].as_str().unwrap_or("?");
            (is_label_of(profile, label) && replacing_label != Some(label)).then_some((label, id))
        })
        .collect();
    if live.len() < limit {
        return Ok(());
    }
    if live.is_empty() {
        bail!(
            "Profile '{profile}' does not allow any running copies ([instances] max = 0). Raise or remove [instances] max in the profile."
        );
    }
    let list = live
        .iter()
        .map(|(label, id)| format!("{label} ({id})"))
        .collect::<Vec<_>>()
        .join(", ");
    let noun = if live.len() == 1 { "copy" } else { "copies" };
    bail!(
        "Profile '{profile}' already has {} running {noun} (max = {limit}): {list}. Stop one with `vink stop --run <run_id>` or raise [instances] max in the profile.",
        live.len()
    );
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum VramOutcome {
    Ok,
    Warn(String),
    Refuse(String),
}

fn fmt_mb(mb: f64) -> String {
    if (mb - mb.round()).abs() < 0.05 {
        format!("{} MB", mb.round().max(0.0) as u64)
    } else {
        format!("{mb:.1} MB")
    }
}

/// Decides whether another copy of `profile` fits in free dedicated VRAM.
/// Never blocks (`Refuse`) when memory numbers are unknown.
fn evaluate_vram_check(
    profile: &str,
    policy: crate::profile::VramPolicy,
    configured_vram_mb: Option<u64>,
    margin_mb: u64,
    report: &crate::perf::GpuMemoryReport,
    replacing_label: Option<&str>,
) -> VramOutcome {
    use crate::profile::VramPolicy;
    if policy == VramPolicy::Off {
        return VramOutcome::Ok;
    }
    let profile_runs: Vec<&crate::perf::RunGpuMemory> = report
        .runs
        .iter()
        .filter(|r| {
            r.label
                .as_deref()
                .is_some_and(|l| is_label_of(profile, l) && replacing_label != Some(l))
        })
        .collect();
    if profile_runs.is_empty() {
        return VramOutcome::Ok;
    }

    let Some(free_mb) = report.free_mb.filter(|_| report.source != "unknown") else {
        let reason = report
            .note
            .as_deref()
            .unwrap_or("GPU adapter memory counters are unavailable");
        return VramOutcome::Warn(format!(
            "Skipped GPU memory check: free VRAM is unknown ({reason})."
        ));
    };

    let (needed_mb, need_source) = match configured_vram_mb {
        Some(mb) => (mb as f64, "from [instances] vram_mb"),
        None => {
            let measured: Vec<f64> = profile_runs.iter().filter_map(|r| r.dedicated_mb).collect();
            if measured.is_empty() {
                return VramOutcome::Warn(
                    "Skipped GPU memory check: could not read VRAM usage of running copies. Set [instances] vram_mb in the profile to check against a known size."
                        .into(),
                );
            }
            let largest = measured.into_iter().fold(0.0f64, f64::max);
            (largest, "measured from running copy")
        }
    };

    if needed_mb <= 0.0 {
        return VramOutcome::Ok;
    }

    let required_mb = needed_mb + margin_mb as f64;
    if free_mb >= required_mb {
        return VramOutcome::Ok;
    }

    let mut holders: Vec<&crate::perf::RunGpuMemory> = report
        .runs
        .iter()
        .filter(|r| r.dedicated_mb.is_some_and(|mb| mb > 0.0))
        .collect();
    holders.sort_by(|a, b| {
        b.dedicated_mb
            .unwrap_or(0.0)
            .total_cmp(&a.dedicated_mb.unwrap_or(0.0))
    });
    let holders_text = if holders.is_empty() {
        "no live vink runs report VRAM usage; other apps may hold it".to_string()
    } else {
        holders
            .iter()
            .map(|r| {
                let name = r.label.as_deref().unwrap_or("unlabelled");
                format!(
                    "{name} ({}): {}",
                    r.run_id,
                    fmt_mb(r.dedicated_mb.unwrap_or(0.0))
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };

    let free_text = match report.total_mb {
        Some(total) => format!("{} free of {}", fmt_mb(free_mb), fmt_mb(total)),
        None => format!("{} free", fmt_mb(free_mb)),
    };
    let need_text = if margin_mb > 0 {
        format!(
            "{} + {} margin = {} ({need_source})",
            fmt_mb(needed_mb),
            fmt_mb(margin_mb as f64),
            fmt_mb(required_mb)
        )
    } else {
        format!("{} ({need_source})", fmt_mb(needed_mb))
    };

    match policy {
        VramPolicy::Warn => VramOutcome::Warn(format!(
            "Low GPU memory for another copy of '{profile}': {free_text}, needs {need_text}. Held by: {holders_text}. Launching anyway (set [instances] vram = \"refuse\" or pass --vram refuse to block)."
        )),
        VramPolicy::Refuse => VramOutcome::Refuse(format!(
            "Not enough GPU memory for another copy of '{profile}': {free_text}, needs {need_text}. Held by: {holders_text}. Stop a running copy, adjust [instances] vram_mb / vram_margin_mb, or override with --vram warn or --vram off."
        )),
        VramPolicy::Off => VramOutcome::Ok,
    }
}

/// Checks free VRAM against what another copy of `prof` needs, when another
/// copy of the same profile is already running.
fn check_vram_before_launch(
    port: u16,
    prof: &Profile,
    override_policy: Option<crate::profile::VramPolicy>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let policy = override_policy.unwrap_or(prof.instances.vram);
    if policy == crate::profile::VramPolicy::Off {
        return Ok(());
    }
    let Ok(AgentResponse::Ok { data }) = send_request(
        port,
        &AgentRequest::Runs {
            run_id: None,
            label: None,
        },
    ) else {
        return Ok(());
    };
    let another_copy_running = data["runs"].as_array().into_iter().flatten().any(|r| {
        r["running"] == true
            && r["label"]
                .as_str()
                .is_some_and(|l| is_label_of(&prof.app.name, l))
    });
    if !another_copy_running {
        return Ok(());
    }
    match crate::client::supports(port, "gpu_memory") {
        Ok(false) => {
            warnings.push(
                "Skipped GPU memory check: the running vink-agent does not support gpu_memory. Restart the session with `vink shutdown` and `vink up` to enable it."
                    .into(),
            );
            return Ok(());
        }
        Err(_) => return Ok(()),
        Ok(true) => {}
    }
    let report: crate::perf::GpuMemoryReport = match send_request(port, &AgentRequest::GpuMemory) {
        Ok(AgentResponse::Ok { data }) => match serde_json::from_value(data) {
            Ok(r) => r,
            Err(e) => {
                warnings.push(format!(
                    "Skipped GPU memory check: agent returned an unreadable gpu_memory reply ({e})."
                ));
                return Ok(());
            }
        },
        Ok(AgentResponse::Error { message, .. }) => {
            warnings.push(format!("Skipped GPU memory check: {message}."));
            return Ok(());
        }
        Err(_) => return Ok(()),
    };
    match evaluate_vram_check(
        &prof.app.name,
        policy,
        prof.instances.vram_mb,
        prof.instances.effective_vram_margin_mb(),
        &report,
        None,
    ) {
        VramOutcome::Ok => Ok(()),
        VramOutcome::Warn(msg) => {
            warnings.push(msg);
            Ok(())
        }
        VramOutcome::Refuse(msg) => bail!("{msg}"),
    }
}

/// Fails before anything changes, with the fix, when the agent cannot launch
/// this profile: it needs the elevated agent, or the elevated agent does not
/// allow it as it is now.
fn check_elevation(
    port: u16,
    prof: &Profile,
    instance: Option<&str>,
    args: &[String],
    env: &std::collections::BTreeMap<String, String>,
) -> Result<()> {
    let Ok(AgentResponse::Ok { data: status }) = send_request(port, &AgentRequest::Status) else {
        // The launch reports a missing agent.
        return Ok(());
    };
    let name = &prof.app.name;
    if prof.app.elevated && status["elevated"].as_bool() == Some(false) {
        bail!(
            "Profile {name} needs the elevated agent (elevated = true), but the agent in the session runs without administrator rights. Install the elevated agent with `vink autostart install --elevated` and allow the profile with `vink allow add {name}` (both ask for administrator approval), then restart the session with `vink shutdown` and `vink up`."
        );
    }
    if status["launch_restricted"].as_bool() == Some(true) {
        if !env.is_empty() {
            bail!(
                "Profile {name} sets [instances] env, which this elevated agent does not accept from standard clients. Register it with `vink autostart install --elevated --admin-clients-only` if this app needs it."
            );
        }
        if let Err(e) = crate::policy::check_launch_allowed(
            std::path::Path::new(&prof.app.launch_exe),
            args,
            prof.app.working_dir.as_deref(),
        ) {
            let reason = e
                .downcast_ref::<crate::policy::Denied>()
                .map(|d| d.reason())
                .unwrap_or_else(|| format!("{e:#}"));
            // The copy's own arguments are allowed apart from the profile's.
            let copy = match instance {
                Some(i) if !prof.instances.args.is_empty() => format!(" --instance {i}"),
                _ => String::new(),
            };
            bail!(
                "{reason} Allow profile {name} as it is now with `vink allow add {name}{copy}` (Windows asks for administrator approval)."
            );
        }
    }
    Ok(())
}

/// Stops every copy of a profile, or only its instance `instance`.
pub fn stop_profile(
    default_port: u16,
    spec: &str,
    instance: Option<&str>,
    grace: Duration,
) -> Result<serde_json::Value> {
    let (_, prof) = load_profile(spec)?;
    let port = prof.effective_port(default_port);
    let only = match instance {
        Some(name) => {
            crate::protocol::check_instance_name(name)?;
            let runs = fetch_runs(port)?;
            // Says which copies there are when this one is not running.
            select_profile_run(&runs, &prof.app.name, Some(name))?;
            Some(format!("{}@{name}", prof.app.name))
        }
        None => None,
    };
    let mut out = stop_profile_runs(port, &prof, only.as_deref(), grace)?;
    out["profile"] = prof.app.name.clone().into();
    Ok(out)
}

/// Whether `label` is of a run of profile `name`: its own, or
/// `<name>@<instance>`.
pub(crate) fn is_label_of(name: &str, label: &str) -> bool {
    label
        .strip_prefix(name)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('@'))
}

/// Labels of the runs `name` launched, instances included.
fn profile_labels(runs: &serde_json::Value, name: &str) -> Vec<String> {
    let mut labels: Vec<String> = runs
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["label"].as_str())
        .filter(|l| is_label_of(name, l))
        .map(str::to_string)
        .collect();
    labels.sort();
    labels.dedup();
    labels
}

/// How long vink waits for a stopped copy to end when `[app] stop_timeout_ms` is unset.
pub const DEFAULT_STOP_TIMEOUT_MS: u64 = 10_000;
/// How often vink asks whether a stopped copy has ended.
const STOP_POLL: Duration = Duration::from_millis(100);

/// The agent's list of runs, or `None` when no agent serves `port`, so
/// nothing runs in the session. An agent that is there and does not answer
/// is an error: then nobody knows what runs.
fn known_runs(port: u16) -> Result<Option<serde_json::Value>> {
    let request = AgentRequest::Runs {
        run_id: None,
        label: None,
    };
    match send_request(port, &request) {
        Ok(AgentResponse::Ok { data }) => Ok(Some(data["runs"].clone())),
        Ok(AgentResponse::Error { message, .. }) => bail!("the agent said: {message}"),
        Err(e) if crate::instances::no_agent(&e) => Ok(None),
        Err(e) => Err(e).context("the agent did not answer"),
    }
}

/// The labels in `labels` that some running run still has.
fn still_running(runs: &serde_json::Value, labels: &[String]) -> Vec<String> {
    let mut left: Vec<String> = runs
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["running"].as_bool() == Some(true))
        .filter_map(|r| r["label"].as_str())
        .filter(|l| labels.iter().any(|w| w == l))
        .map(str::to_string)
        .collect();
    left.sort();
    left.dedup();
    left
}

/// Waits until no run labelled one of `labels` is running, asking `runs`
/// every `poll`. Fails when that is not known, or not so by `timeout`.
fn wait_until_ended(
    mut runs: impl FnMut() -> Result<Option<serde_json::Value>>,
    labels: &[String],
    timeout: Duration,
    poll: Duration,
) -> Result<()> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let left = match runs().context("Could not confirm that it stopped")? {
            Some(runs) => still_running(&runs, labels),
            // The agent went away, and its session with it.
            None => Vec::new(),
        };
        if left.is_empty() {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            bail!(
                "{} still running {} ms after it was stopped. Try again, or raise [app] stop_timeout_ms",
                left.join(", "),
                timeout.as_millis()
            );
        }
        std::thread::sleep(poll);
    }
}

/// Waits until none of the profile's processes runs in the session.
fn wait_until_gone(port: u16, prof: &Profile, timeout: Duration) -> Result<()> {
    let deadline = std::time::Instant::now() + timeout;
    for name in prof.processes_to_stop() {
        loop {
            let request = AgentRequest::ProcessStatus {
                pid: None,
                process_name: Some(name.clone()),
            };
            let running = match send_request(port, &request) {
                Ok(AgentResponse::Ok { data }) => data["running"].as_bool() == Some(true),
                Ok(AgentResponse::Error { message, .. }) => {
                    bail!("Could not confirm that {name} stopped: the agent said: {message}")
                }
                Err(e) if crate::instances::no_agent(&e) => false,
                Err(e) => {
                    return Err(e).context(format!(
                        "Could not confirm that {name} stopped: the agent did not answer"
                    ));
                }
            };
            if !running {
                break;
            }
            if std::time::Instant::now() >= deadline {
                bail!(
                    "{name} still running {} ms after it was stopped. Try again, or raise [app] stop_timeout_ms",
                    timeout.as_millis()
                );
            }
            std::thread::sleep(STOP_POLL);
        }
    }
    Ok(())
}

/// Stops the runs a profile launched, instances included, or only those
/// labelled `only`, and returns once they have ended. Only when the agent
/// knows no run of the profile, for example after it restarted, falls back
/// to killing its processes by name.
///
/// Fails when the agent refuses, does not answer, or the runs do not end
/// within `[app] stop_timeout_ms`: callers must not change files then.
pub fn stop_profile_runs(
    port: u16,
    prof: &Profile,
    only: Option<&str>,
    grace: Duration,
) -> Result<serde_json::Value> {
    let what = only.unwrap_or(&prof.app.name);
    let Some(runs) =
        known_runs(port).with_context(|| format!("Could not tell whether {what} is running"))?
    else {
        return Ok(serde_json::json!({
            "runs": [],
            "note": "No agent is running, so nothing runs in the session.",
        }));
    };
    let timeout =
        Duration::from_millis(prof.app.stop_timeout_ms.unwrap_or(DEFAULT_STOP_TIMEOUT_MS));
    let labels: Vec<String> = profile_labels(&runs, &prof.app.name)
        .into_iter()
        .filter(|l| only.is_none_or(|o| o == l))
        .collect();
    // By name, a restart of one instance would stop the others too.
    let is_instance = only.is_some_and(|l| l != prof.app.name);
    if !labels.is_empty() || is_instance {
        let mut stopped = Vec::new();
        for label in &labels {
            let request = AgentRequest::Stop {
                run_id: None,
                label: Some(label.clone()),
                grace_ms: grace.as_millis() as u64,
            };
            match send_request(port, &request) {
                Ok(AgentResponse::Ok { data }) => {
                    stopped.extend(data["stopped"].as_array().cloned().unwrap_or_default())
                }
                Ok(AgentResponse::Error { message, .. }) => {
                    bail!("The agent could not stop {label}: {message}")
                }
                Err(e) => {
                    return Err(e)
                        .context(format!("The agent did not answer while stopping {label}"));
                }
            }
        }
        wait_until_ended(|| known_runs(port), &labels, timeout, STOP_POLL)?;
        return Ok(serde_json::json!({ "runs": stopped }));
    }
    let results = stop_profile_processes(port, prof);
    wait_until_gone(port, prof, timeout)?;
    Ok(serde_json::json!({
        "results": results,
        "note": "No run launched from this profile is known to the agent, so its processes were stopped by name. Processes with those names outside vink were stopped too.",
    }))
}

/// Trailing lines of a profile's log files.
/// `vink verify` / `vink_verify_change` options.
/// The longest `verify` waits for a window that already shows something
/// to settle (at least four times `quiet_ms`).
const STABLE_BUDGET_MS: u64 = 10_000;

#[derive(Debug)]
pub struct VerifyOptions {
    pub up: bool,
    pub deploy: bool,
    pub force_deploy: bool,
    /// Wait for the window to show something and then settle.
    pub wait: bool,
    pub quiet_ms: u64,
    pub timeout_ms: u64,
    /// New lines kept per log file and stream.
    pub tail: usize,
    /// Verify this instance of the profile (e.g. `b`).
    pub instance: Option<String>,
}

#[cfg(test)]
mod verify_tests {
    use super::*;

    #[test]
    fn finds_error_lines_in_logs_and_stderr() {
        let out = json!({
            "stderr": ["Traceback (most recent call last):", "fine"],
            "logs": [{ "lines": ["loading", "ERROR: no texture", "Unhandled Exception: x"] }],
        });
        assert_eq!(
            error_lines(&out),
            [
                "Traceback (most recent call last):",
                "ERROR: no texture",
                "Unhandled Exception: x"
            ]
        );
        assert!(error_lines(&json!(null)).is_empty());
    }

    fn runs(list: &[(&str, bool)]) -> serde_json::Value {
        json!(
            list.iter()
                .map(|(label, running)| json!({ "label": label, "running": running }))
                .collect::<Vec<_>>()
        )
    }

    #[test]
    fn a_stopped_copy_counts_as_ended_only_when_the_agent_says_so() {
        let b = vec!["fl27@b".to_string()];
        let fast = Duration::from_millis(1);
        // Ends after two answers; the other copy keeps running throughout.
        let mut answers = vec![
            runs(&[("fl27@b", true), ("fl27@a", true)]),
            runs(&[("fl27@b", true), ("fl27@a", true)]),
            runs(&[("fl27@b", false), ("fl27@a", true)]),
        ]
        .into_iter();
        let mut asked = 0;
        wait_until_ended(
            || {
                asked += 1;
                Ok(answers.next())
            },
            &b,
            Duration::from_secs(5),
            fast,
        )
        .unwrap();
        assert_eq!(asked, 3);

        // Too slow: it gives up and says which copy.
        let slow = wait_until_ended(
            || Ok(Some(runs(&[("fl27@b", true)]))),
            &b,
            Duration::from_millis(20),
            fast,
        )
        .unwrap_err();
        assert!(
            format!("{slow:#}").contains("fl27@b still running"),
            "{slow:#}"
        );

        // An agent that does not answer is not an agent that stopped it.
        let silent = wait_until_ended(
            || bail!("the agent did not answer"),
            &b,
            Duration::from_secs(5),
            fast,
        )
        .unwrap_err();
        assert!(
            format!("{silent:#}").contains("Could not confirm"),
            "{silent:#}"
        );

        // An agent that went away took its session with it.
        wait_until_ended(|| Ok(None), &b, Duration::from_secs(5), fast).unwrap();
    }

    #[test]
    fn only_running_runs_with_the_stopped_labels_count() {
        let list = runs(&[
            ("fl27@b", false),
            ("fl27@b", true),
            ("fl27@bb", true),
            ("fl27", true),
        ]);
        assert_eq!(still_running(&list, &["fl27@b".into()]), ["fl27@b"]);
        assert!(still_running(&list, &["fl27@c".into()]).is_empty());
        assert!(still_running(&json!(null), &["fl27@b".into()]).is_empty());
    }

    #[test]
    fn a_profile_owns_its_runs_and_its_instances() {
        let runs = json!([
            { "label": "fl27" }, { "label": "fl27@b" }, { "label": "fl27@b" },
            { "label": "fl27-beta" }, { "label": "fl2" }, {}
        ]);
        assert_eq!(profile_labels(&runs, "fl27"), ["fl27", "fl27@b"]);
        assert!(profile_labels(&json!(null), "fl27").is_empty());
    }

    #[test]
    fn drops_null_fields_at_every_depth() {
        let mut v = json!({ "a": null, "b": [{ "c": null, "d": 1 }], "e": { "f": null } });
        drop_nulls(&mut v);
        assert_eq!(v, json!({ "b": [{ "d": 1 }], "e": {} }));
    }

    #[test]
    fn fresh_covers_folders_and_instance_dir() {
        assert!(check_fresh_allowed(false, None, false, false).is_ok());
        assert!(check_fresh_allowed(true, Some("b"), true, false).is_ok());
        assert!(check_fresh_allowed(true, Some("b"), false, true).is_ok());
        assert!(check_fresh_allowed(true, Some("b"), true, true).is_ok());
        assert!(check_fresh_allowed(true, None, true, true).is_err());
        assert!(check_fresh_allowed(true, Some("b"), false, false).is_err());
    }
}

/// Whether a log or stderr line looks like a failure.
pub(crate) fn looks_like_error(line: &str) -> bool {
    let l = line.to_lowercase();
    [
        "error",
        "exception",
        "fatal",
        "panic",
        "traceback",
        "assert",
    ]
    .iter()
    .any(|w| l.contains(w))
}

/// Log lines that look like a failure.
fn error_lines(output: &serde_json::Value) -> Vec<String> {
    let mut found: Vec<String> = output["stderr"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(
            output["logs"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|f| f["lines"].as_array().into_iter().flatten()),
        )
        .filter_map(|l| l.as_str())
        .filter(|l| looks_like_error(l))
        .map(str::to_string)
        .collect();
    found.truncate(20);
    found
}

/// The loop of checking a change in one call: restarts the profile's app
/// (stopping it, deploying, launching), waits for its window to settle, and
/// reports what it shows, what it logged since the launch, whether it still
/// runs, and how long each phase took.
pub fn verify_change(
    default_port: u16,
    spec: &str,
    opts: &VerifyOptions,
) -> Result<(serde_json::Value, ResolvedTarget)> {
    let started = Instant::now();
    let (_, prof) = load_profile(spec)?;
    let run = run_profile(
        default_port,
        spec,
        &RunOptions {
            up: opts.up,
            deploy: opts.deploy,
            force_deploy: opts.force_deploy,
            restart: true,
            no_hide_rdp: false,
            instance: opts.instance.clone(),
            fresh: false,
            state: None,
            clean_state: false,
            generation: None,
            vram: None,
            handover_ms: None,
        },
    )?;
    let run_ms = started.elapsed().as_millis() as u64;
    let port = prof.effective_port(default_port);
    let run_id = run["launch"]["run_id"].as_str().map(str::to_string);
    if opts.instance.is_some() {
        crate::client::require(port, "run_target")?;
    }
    let target_run_id = if crate::client::has_feature(port, "run_target") {
        run_id.clone()
    } else {
        None
    };
    let t = ResolvedTarget {
        port,
        run_id: target_run_id,
        process: prof.app.target_process.clone(),
        title: None,
        hwnd: None,
        client_area: prof.capture.client_area,
        profile: Some(prof.clone()),
    };
    let mut problems = Vec::new();
    let mut notes = Vec::new();

    let waited = Instant::now();
    let mut wait = serde_json::Value::Null;
    if opts.wait {
        let deadline = Instant::now() + Duration::from_millis(opts.timeout_ms);
        for condition in [VisualCondition::NonBlack, VisualCondition::Stable] {
            let mut left = deadline.saturating_duration_since(Instant::now());
            if condition == VisualCondition::Stable {
                // Games keep animating: once something is shown, waiting for
                // it to settle is worth a few seconds, not the whole timeout.
                left = left.min(Duration::from_millis(
                    STABLE_BUDGET_MS.max(opts.quiet_ms * 4),
                ));
            }
            let req = AgentRequest::WaitVisual {
                hwnd: t.hwnd,
                process_name: t.process.clone(),
                title_contains: t.title.clone(),
                run_id: t.run_id.clone(),
                condition,
                quiet_ms: opts.quiet_ms,
                threshold: None,
                timeout_ms: left.as_millis() as u64,
            };
            wait = match send_request(t.port, &req)? {
                AgentResponse::Ok { data } => data,
                AgentResponse::Error { message, .. } => json!({ "met": false, "note": message }),
            };
            if wait["met"] != true && condition == VisualCondition::Stable {
                notes.push(format!(
                    "The window was still changing after {} ms (an animation?); the report shows it as it was",
                    left.as_millis()
                ));
            } else if wait["met"] != true {
                problems.push(format!(
                    "The window did not show anything within {} ms: {}",
                    opts.timeout_ms,
                    wait["note"].as_str().unwrap_or("timed out")
                ));
                break;
            }
        }
    }
    let wait_ms = waited.elapsed().as_millis() as u64;

    let agent_data = |req: AgentRequest| match send_request(t.port, &req) {
        Ok(AgentResponse::Ok { data }) => data,
        Ok(AgentResponse::Error { message, .. }) => json!({ "error": message }),
        Err(e) => json!({ "error": format!("{e:#}") }),
    };
    let (status, output) = match &run_id {
        Some(id) => (
            agent_data(AgentRequest::Runs {
                run_id: Some(id.clone()),
                label: None,
            }),
            agent_data(AgentRequest::RunOutput {
                run_id: id.clone(),
                tail_lines: opts.tail,
            }),
        ),
        None => (json!(null), json!(null)),
    };
    if let Some(summary) = status["crash"]["summary"].as_str() {
        problems.push(format!("The app crashed: {summary}"));
    } else if status["running"] == false {
        problems.push(format!(
            "The app is no longer running (exit code {})",
            status["exit_code"]
        ));
    }
    if status["hung"] == true {
        problems.push("The app window is hung (Not Responding)".into());
    }
    let covered_by: Vec<crate::cover::CoveringWindow> =
        serde_json::from_value(status["covered_by"].clone()).unwrap_or_default();
    notes.extend(covered_by.iter().map(crate::cover::describe));
    let own_input: Vec<crate::app_input::OwnInput> =
        serde_json::from_value(status["own_input"].clone()).unwrap_or_default();
    notes.extend(own_input.into_iter().filter_map(|i| i.warning));
    let log_errors = error_lines(&output);
    if !log_errors.is_empty() {
        problems.push(format!("{} log lines look like errors", log_errors.len()));
    }

    let deploy = run["deploy"].as_object().map(|d| {
        json!({
            "copied": d.get("copied").and_then(|c| c.as_array()).map_or(0, Vec::len),
            "skipped": d.get("skipped").and_then(|c| c.as_array()).map_or(0, Vec::len),
            "bytes_copied": d.get("bytes_copied"),
            "commands": d.get("commands").and_then(|c| c.as_array()).map(|cmds| {
                cmds.iter()
                    .map(|c| json!({ "run": c["run"], "exit_code": c["exit_code"], "duration_ms": c["duration_ms"] }))
                    .collect::<Vec<_>>()
            }),
        })
    });
    // Only what tells whether the change works, to keep the answer short.
    let launch = &run["launch"];
    let processes: Vec<_> = status["processes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| {
            json!({ "pid": p["pid"], "name": p["name"], "running": p["running"],
                "exit_code": p["exit_code"], "memory_mb": p["memory_mb"], "cpu_ms": p["cpu_ms"] })
        })
        .collect();
    let mut logs = output;
    if let Some(l) = logs.as_object_mut() {
        l.remove("run_id");
    }
    let mut report = json!({
        "profile": prof.app.name,
        "instance": opts.instance,
        "ok": problems.is_empty(),
        "problems": problems,
        "notes": (!notes.is_empty()).then_some(notes),
        "run_id": run_id,
        "phases_ms": { "stop_deploy_launch": run_ms, "wait": wait_ms, "total": started.elapsed().as_millis() as u64 },
        "deploy": deploy,
        "launch": { "target_pid": launch["target_pid"], "target_hwnd": launch["target_hwnd"], "warnings": launch["warnings"] },
        "covered_by": (!covered_by.is_empty()).then_some(&covered_by),
        "wait": wait,
        "status": { "running": status["running"], "exit_code": status["exit_code"], "hung": status["hung"], "crash": status["crash"], "processes": processes, "error": status["error"] },
        "logs": logs,
        "log_errors": log_errors,
    });
    drop_nulls(&mut report);
    Ok((report, t))
}

/// Removes the fields that are null, at every depth.
fn drop_nulls(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(map) => {
            map.retain(|_, x| !x.is_null());
            map.values_mut().for_each(drop_nulls);
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(drop_nulls),
        _ => {}
    }
}

/// Replaces what the session's clipboard holds with `text`, a PNG image,
/// or both; with `paste`, then presses Ctrl+V in the target window.
pub fn clipboard_set(
    t: &ResolvedTarget,
    text: Option<String>,
    png: Option<Vec<u8>>,
    paste: bool,
) -> Result<serde_json::Value> {
    if text.is_none() && png.is_none() {
        bail!("Give text or an image to put on the clipboard");
    }
    crate::client::require(t.port, "attachments")?;
    let req = AgentRequest::ClipboardSet {
        text,
        image: png.is_some(),
    };
    let reply = crate::client::request_with(
        t.port,
        &req,
        png.as_deref().unwrap_or_default(),
        Duration::from_secs(3),
    )?;
    let mut data = match reply.resp {
        AgentResponse::Ok { data } => data,
        AgentResponse::Error { message, .. } => bail!("Agent error: {message}"),
    };
    if paste {
        let key = AgentRequest::Key {
            keys: vec!["Ctrl+V".into()],
            hold_ms: 60,
            delay_ms: 60,
            focus_process: t.process.clone(),
            run_id: t.run_id.clone(),
            frame_id: None,
        };
        data["pasted"] = match send_request(t.port, &key)? {
            AgentResponse::Ok { data } => data,
            AgentResponse::Error { message, .. } => bail!("Copied, but pasting failed: {message}"),
        };
    }
    Ok(data)
}

/// What the session's clipboard holds, and its image as PNG when `image`.
pub fn clipboard_get(port: u16, image: bool) -> Result<(serde_json::Value, Vec<u8>)> {
    let reply = crate::client::request(
        port,
        &AgentRequest::ClipboardGet { image },
        Duration::from_secs(3),
    )?;
    match reply.resp {
        AgentResponse::Ok { data } => Ok((data, reply.attachment)),
        AgentResponse::Error { message, .. } => bail!("Agent error: {message}"),
    }
}

/// What `vink logs` reads. With a run id, what that run wrote. With a
/// profile, what its newest run wrote since it was launched, or the tail of
/// the profile's log files when the agent knows no such run or `history` is
/// set. `file` keeps only log files whose path contains it.
pub fn logs(
    default_port: u16,
    profile: Option<&str>,
    run_id: Option<&str>,
    tail: usize,
    file: Option<&str>,
    history: bool,
) -> Result<serde_json::Value> {
    let prof = profile.map(load_profile).transpose()?.map(|(_, p)| p);
    let port = prof
        .as_ref()
        .map_or(default_port, |p| p.effective_port(default_port));
    let run_output = |run_id: &str| -> Result<serde_json::Value> {
        let req = AgentRequest::RunOutput {
            run_id: run_id.to_string(),
            tail_lines: tail,
        };
        let mut data = match send_request(port, &req)? {
            AgentResponse::Ok { data } => data,
            AgentResponse::Error { message, .. } => bail!("Agent error: {message}"),
        };
        if let Some(f) = file
            && let Some(logs) = data.get_mut("logs").and_then(|l| l.as_array_mut())
        {
            let f = f.to_lowercase();
            logs.retain(|l| {
                l["path"]
                    .as_str()
                    .is_some_and(|p| p.to_lowercase().contains(&f))
            });
        }
        Ok(data)
    };
    if let Some(run_id) = run_id {
        return run_output(run_id);
    }
    let Some(prof) = prof else {
        bail!("logs needs a profile or a run id");
    };
    let name = prof.app.name.clone();
    if !history && let Some(run_id) = newest_run_with_logs(port, &name) {
        let mut data = run_output(&run_id)?;
        data["profile"] = name.into();
        return Ok(data);
    }
    Ok(serde_json::json!({
        "profile": name,
        "files": crate::profile::read_profile_logs(&prof, tail, file),
    }))
}

/// The newest run of profile `name`, instances included, that knows where its
/// log files started.
fn newest_run_with_logs(port: u16, name: &str) -> Option<String> {
    let req = AgentRequest::Runs {
        run_id: None,
        label: None,
    };
    let Ok(AgentResponse::Ok { data }) = send_request(port, &req) else {
        return None;
    };
    data["runs"]
        .as_array()?
        .iter()
        .rev()
        .filter(|r| r["label"].as_str().is_some_and(|l| is_label_of(name, l)))
        .find(|r| r["log_files"].as_array().is_some_and(|a| !a.is_empty()))
        .and_then(|r| r["run_id"].as_str())
        .map(str::to_string)
}

pub fn ensure_session_up(
    port: u16,
    session: &SessionSection,
    wait_ms: u64,
) -> Result<serde_json::Value> {
    if let Some(data) = probe_agent(port)? {
        return Ok(serde_json::json!({
            "already_running": true,
            "host_spawned": false,
            "agent": data,
        }));
    }

    let mut host_spawned = false;
    let mut host_pid = None;
    if find_running_host_hwnd().is_none() {
        let exe = std::env::current_exe().context("Could not locate current vink.exe")?;
        let mut cmd = Command::new(&exe);
        cmd.args([
            "--port",
            &port.to_string(),
            "host",
            "--width",
            &session.width.to_string(),
            "--height",
            &session.height.to_string(),
        ]);
        if session.background {
            cmd.arg("--background");
        }
        if session.audio {
            cmd.arg("--audio");
        }
        if session.clipboard {
            cmd.arg("--clipboard");
        }
        if session.startup_apps {
            cmd.arg("--startup-apps");
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(DETACHED_PROCESS_FLAG | CREATE_NEW_PROCESS_GROUP_FLAG);

        let child =
            spawn_detached(&mut cmd).context("Failed to spawn detached `vink host` process")?;
        host_pid = Some(child.id());
        host_spawned = true;
    }

    let deadline = Instant::now() + Duration::from_millis(wait_ms.max(2_000));
    while Instant::now() < deadline {
        if let Some(data) = probe_agent(port)? {
            return Ok(serde_json::json!({
                "already_running": false,
                "host_spawned": host_spawned,
                "host_pid": host_pid,
                "agent": data,
            }));
        }
        std::thread::sleep(Duration::from_millis(350));
    }

    bail!(
        "Timed out after {wait_ms}ms waiting for vink-agent (instance {port}). Check `vink auth status` and `vink autostart status`, or inspect the session with `vink preview show`. If a session is open but its agent is gone, `vink up --repair` restarts it."
    );
}

/// The agent's status if it answers. A version mismatch is an error right
/// away instead of a timeout, because waiting will not fix it.
fn probe_agent(port: u16) -> Result<Option<serde_json::Value>> {
    match send_request_with_timeout(port, &AgentRequest::Status, Duration::from_millis(400)) {
        Ok(AgentResponse::Ok { data }) => Ok(Some(data)),
        Ok(AgentResponse::Error { message, .. }) if message.contains("Protocol mismatch") => bail!(
            "{message}\nRun `vink up --repair` to restart the session with this version (apps running in it are closed)."
        ),
        _ => Ok(None),
    }
}

/// True when a session or host exists but no compatible agent answers.
fn session_needs_repair(port: u16) -> bool {
    let agent_ok = matches!(
        send_request_with_timeout(port, &AgentRequest::Status, Duration::from_millis(400)),
        Ok(AgentResponse::Ok { .. })
    );
    !agent_ok && (find_running_host_hwnd().is_some() || !find_user_child_sessions().is_empty())
}

/// Closes a half-started session (host running or Child Session open, but no
/// compatible agent) so the next `up` starts a fresh one.
fn repair_session(port: u16) -> Option<serde_json::Value> {
    if !session_needs_repair(port) {
        return None;
    }
    let closed = shutdown_session(port, false);
    // Give the host and the logoff a moment before starting again.
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline
        && (find_running_host_hwnd().is_some() || !find_user_child_sessions().is_empty())
    {
        std::thread::sleep(Duration::from_millis(250));
    }
    Some(closed)
}

pub fn stop_profile_processes(port: u16, prof: &Profile) -> Vec<serde_json::Value> {
    let mut results = Vec::new();
    for proc_name in prof.processes_to_stop() {
        let res = send_request(
            port,
            &AgentRequest::Kill {
                pid: None,
                process_name: Some(proc_name.clone()),
                run_id: None,
            },
        );
        match res {
            Ok(AgentResponse::Ok { data }) => {
                results.push(serde_json::json!({
                    "process": proc_name,
                    "stopped": true,
                    "detail": data,
                }));
            }
            _ => {
                results.push(serde_json::json!({
                    "process": proc_name,
                    "stopped": false,
                }));
            }
        }
    }
    results
}

pub fn shutdown_session(port: u16, keep_session: bool) -> serde_json::Value {
    let mut agent_sid: Option<u32> = None;
    let mut agent_stopped = false;

    if let Ok(AgentResponse::Ok { data }) =
        send_request_with_timeout(port, &AgentRequest::Status, Duration::from_millis(500))
    {
        agent_sid = data
            .get("session_id")
            .and_then(|v| v.as_u64())
            .map(|v| v as u32);
    }
    if send_request_with_timeout(port, &AgentRequest::Shutdown, Duration::from_millis(500)).is_ok()
    {
        agent_stopped = true;
    }

    if keep_session {
        return serde_json::json!({
            "agent_stopped": agent_stopped,
            "host_closed": false,
            "logged_off_sessions": Vec::<u32>::new(),
        });
    }

    let host_closed = stop_running_host().is_ok();
    if host_closed {
        std::thread::sleep(Duration::from_millis(350));
    }

    let mut target_sids = find_user_child_sessions();
    if let Some(sid) = agent_sid
        && !target_sids.contains(&sid)
    {
        target_sids.push(sid);
    }

    let mut logged_off = Vec::new();
    let mut logoff_errors = Vec::new();
    for sid in target_sids {
        match logoff_child_session_safe(sid) {
            Ok(()) => logged_off.push(sid),
            Err(e) => logoff_errors.push(format!("session {sid}: {e:#}")),
        }
    }

    serde_json::json!({
        "agent_stopped": agent_stopped,
        "host_closed": host_closed,
        "logged_off_sessions": logged_off,
        "logoff_errors": logoff_errors,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn up_options_go_over_the_profiles_session() {
        let alone = UpOptions::default().session(None);
        assert_eq!((alone.width, alone.height), (1280, 720));
        assert!(alone.background && !alone.startup_apps);

        let profile: SessionSection =
            toml::from_str("width = 1920\nheight = 1080\nstartup_apps = true").unwrap();
        let opts = UpOptions {
            height: Some(900),
            visible: true,
            audio: true,
            ..Default::default()
        };
        let both = opts.session(Some(&profile));
        assert_eq!((both.width, both.height), (1920, 900));
        assert!(both.startup_apps && both.audio);
        assert!(!both.background && !both.clipboard);
    }
    use crate::runs::RunInfo;

    #[test]
    fn the_profile_hash_is_of_what_was_applied() {
        let profile = |extra: &str| -> Profile {
            toml::from_str(&format!(
                "[app]\nname = 'game'\nlaunch_exe = 'C:/Game/game.exe'\nhide_rdp = true\n{extra}"
            ))
            .unwrap()
        };
        let options = |no_hide_rdp, handover_ms| RunOptions {
            no_hide_rdp,
            handover_ms,
            ..Default::default()
        };
        let hash = |p: &Profile, o: &RunOptions| applied_profile_sha256(p, o).unwrap();
        let plain = hash(&profile(""), &options(false, None));
        assert_eq!(plain.len(), 64);
        // The default written down is the same profile.
        assert_eq!(
            hash(&profile("wait_timeout_ms = 30000"), &options(false, None)),
            plain
        );
        assert_ne!(hash(&profile(""), &options(true, None)), plain);
        assert_ne!(hash(&profile(""), &options(false, Some(1))), plain);

        // `keep = []` is not the same as saying nothing.
        assert_eq!(profile("").history.keep, None);
        assert_eq!(profile("[history]\nkeep = []").history.keep, Some(vec![]));
        assert_eq!(
            profile("[history]\nkeep = ['output']").history.keep,
            Some(vec![crate::history::Keep::Output])
        );
    }

    fn run_info(id: &str, label: Option<&str>, running: bool) -> RunInfo {
        RunInfo {
            run_id: id.into(),
            label: label.map(str::to_string),
            instance: None,
            exe: "game.exe".into(),
            running,
            exit_code: (!running).then_some(0),
            ..Default::default()
        }
    }

    #[test]
    fn running_session_with_another_size_is_reported() {
        let up = |running: bool| {
            serde_json::json!({
                "already_running": running,
                "agent": { "screen_width": 1280, "screen_height": 720 },
            })
        };
        let warning = size_mismatch_warning(&up(true), 1920, 1080).unwrap();
        assert!(warning.contains("1280x720") && warning.contains("vink shutdown"));
        assert_eq!(size_mismatch_warning(&up(true), 1280, 720), None);
        assert_eq!(size_mismatch_warning(&up(false), 1920, 1080), None);
    }

    #[test]
    fn profile_alone_uses_single_run_or_unnamed_copy_and_falls_back_when_none() {
        // No runs of the profile (or only exited / other profile runs) -> NoRuns.
        let runs = vec![
            run_info("r1-1", Some("mygame"), false),
            run_info("r1-2", Some("mygame-beta"), true),
            run_info("r1-3", None, true),
        ];
        assert_eq!(
            select_profile_run(&runs, "mygame", None).unwrap(),
            ProfileRunChoice::NoRuns
        );

        // One running run (unnamed) -> use it.
        let runs = vec![run_info("r1-1", Some("mygame"), true)];
        assert_eq!(
            select_profile_run(&runs, "mygame", None).unwrap(),
            ProfileRunChoice::Run("r1-1".into())
        );

        // One running run (named instance only) -> use it.
        let runs = vec![
            run_info("r1-1", Some("mygame"), false),
            run_info("r1-2", Some("mygame@b"), true),
        ];
        assert_eq!(
            select_profile_run(&runs, "mygame", None).unwrap(),
            ProfileRunChoice::Run("r1-2".into())
        );

        // Named and unnamed copies both running -> use the unnamed copy.
        let runs = vec![
            run_info("r1-1", Some("mygame"), true),
            run_info("r1-2", Some("mygame@b"), true),
        ];
        assert_eq!(
            select_profile_run(&runs, "mygame", None).unwrap(),
            ProfileRunChoice::Run("r1-1".into())
        );
    }

    #[test]
    fn profile_alone_fails_loudly_when_multiple_named_instances_are_running() {
        let runs = vec![
            run_info("r1-1", Some("mygame@a"), true),
            run_info("r1-2", Some("mygame@b"), true),
        ];
        let err = select_profile_run(&runs, "mygame", None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("mygame@a (r1-1)"), "{err}");
        assert!(err.contains("mygame@b (r1-2)"), "{err}");
        assert!(err.contains("--instance"), "{err}");

        // Multiple unnamed copies also fail rather than picking silently.
        let dup_unnamed = vec![
            run_info("r1-1", Some("mygame"), true),
            run_info("r1-2", Some("mygame"), true),
        ];
        let err = select_profile_run(&dup_unnamed, "mygame", None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("r1-1") && err.contains("r1-2"), "{err}");
        assert!(err.contains("--run"), "{err}");
    }

    #[test]
    fn instance_selects_its_exact_running_copy_or_fails_listing_others() {
        let runs = vec![
            run_info("r1-1", Some("mygame"), true),
            run_info("r1-2", Some("mygame@b"), true),
            run_info("r1-3", Some("mygame@c"), false),
        ];
        assert_eq!(
            select_profile_run(&runs, "mygame", Some("b")).unwrap(),
            ProfileRunChoice::Run("r1-2".into())
        );
        let err = select_profile_run(&runs, "mygame", Some("c"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("instance 'c'"), "{err}");
        assert!(err.contains("mygame (r1-1)"), "{err}");
        assert!(err.contains("mygame@b (r1-2)"), "{err}");
    }

    #[test]
    fn window_target_rejects_instance_without_profile_or_with_run_id() {
        let err = WindowTarget {
            instance: Some("b".into()),
            ..Default::default()
        }
        .resolve(47291)
        .err()
        .unwrap()
        .to_string();
        assert!(err.contains("--profile"), "{err}");

        let err = WindowTarget {
            profile: Some("notepad".into()),
            instance: Some("b".into()),
            run_id: Some("r1-1".into()),
            ..Default::default()
        }
        .resolve(47291)
        .err()
        .unwrap()
        .to_string();
        assert!(err.contains("not both"), "{err}");
    }

    #[test]
    fn instance_limit_counts_only_live_runs_of_the_profile() {
        let runs = json!([
            { "run_id": "r1-1", "label": "mygame", "running": true },
            { "run_id": "r1-2", "label": "mygame@b", "running": false },
            { "run_id": "r1-3", "label": "mygame-beta", "running": true },
            { "run_id": "r1-4", "label": "other", "running": true },
        ]);
        // No limit: always allowed.
        assert!(check_instance_limit("mygame", None, &runs, None).is_ok());
        // 1 live copy < max 2: allowed (dead mygame@b and other profiles not counted).
        assert!(check_instance_limit("mygame", Some(2), &runs, None).is_ok());
        // 1 live copy == max 1: refused and lists the running copy.
        let err = check_instance_limit("mygame", Some(1), &runs, None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("mygame (r1-1)"), "{err}");
        assert!(err.contains("max = 1"), "{err}");
        assert!(
            !err.contains("r1-2"),
            "dead run should not be listed: {err}"
        );
        // Restarting mygame itself at max = 1 is allowed because it will be stopped.
        assert!(check_instance_limit("mygame", Some(1), &runs, Some("mygame")).is_ok());
        // Starting a new instance c with --restart at max = 1 is still refused.
        assert!(check_instance_limit("mygame", Some(1), &runs, Some("mygame@c")).is_err());

        // Over the limit (3 live, max = 2): lists all 3.
        let over = json!([
            { "run_id": "r1-1", "label": "mygame", "running": true },
            { "run_id": "r1-2", "label": "mygame@b", "running": true },
            { "run_id": "r1-3", "label": "mygame@c", "running": true },
        ]);
        let err = check_instance_limit("mygame", Some(2), &over, None)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("mygame (r1-1)")
                && err.contains("mygame@b (r1-2)")
                && err.contains("mygame@c (r1-3)"),
            "{err}"
        );
    }

    fn vram_report(
        total_mb: Option<f64>,
        free_mb: Option<f64>,
        runs: Vec<(&str, Option<&str>, Option<f64>)>,
    ) -> crate::perf::GpuMemoryReport {
        let known = free_mb.is_some();
        crate::perf::GpuMemoryReport {
            adapter: Some("Test GPU".into()),
            source: if known { "dxgi+pdh" } else { "unknown" }.into(),
            total_mb,
            used_mb: total_mb.zip(free_mb).map(|(t, f)| (t - f).max(0.0)),
            free_mb,
            runs: runs
                .into_iter()
                .map(|(id, label, mb)| crate::perf::RunGpuMemory {
                    run_id: id.into(),
                    label: label.map(str::to_string),
                    dedicated_mb: mb,
                })
                .collect(),
            note: (!known).then(|| "PDH unavailable".into()),
        }
    }

    #[test]
    fn vram_check_handles_all_modes_and_sources() {
        use crate::profile::VramPolicy;

        // No other copy of this profile running -> always Ok, even with low free VRAM.
        let low_other = vram_report(
            Some(8192.0),
            Some(500.0),
            vec![("r1-1", Some("other"), Some(7500.0))],
        );
        assert_eq!(
            evaluate_vram_check(
                "mygame",
                VramPolicy::Refuse,
                Some(5000),
                512,
                &low_other,
                None
            ),
            VramOutcome::Ok
        );

        // Fits with margin (6000 free >= 5000 + 512).
        let fits = vram_report(
            Some(12288.0),
            Some(6000.0),
            vec![("r1-1", Some("mygame"), Some(5000.0))],
        );
        assert_eq!(
            evaluate_vram_check("mygame", VramPolicy::Refuse, None, 512, &fits, None),
            VramOutcome::Ok
        );

        // Does not fit using largest measured running copy (3000 free < 4800 + 512).
        let tight = vram_report(
            Some(8192.0),
            Some(3000.0),
            vec![
                ("r1-1", Some("mygame"), Some(3200.0)),
                ("r1-2", Some("mygame@b"), Some(4800.0)),
                ("r1-3", Some("other"), Some(400.0)),
            ],
        );
        // Off mode ignores it.
        assert_eq!(
            evaluate_vram_check("mygame", VramPolicy::Off, None, 512, &tight, None),
            VramOutcome::Ok
        );
        // Warn mode returns a warning naming free, needed, and the runs holding memory.
        match evaluate_vram_check("mygame", VramPolicy::Warn, None, 512, &tight, None) {
            VramOutcome::Warn(msg) => {
                assert!(msg.contains("3000 MB free"), "{msg}");
                assert!(msg.contains("4800 MB"), "{msg}");
                assert!(msg.contains("512 MB margin"), "{msg}");
                assert!(msg.contains("mygame@b (r1-2): 4800 MB"), "{msg}");
                assert!(msg.contains("mygame (r1-1): 3200 MB"), "{msg}");
                assert!(msg.contains("other (r1-3): 400 MB"), "{msg}");
            }
            other => panic!("expected Warn, got {other:?}"),
        }
        // Refuse mode blocks with the same numbers.
        match evaluate_vram_check("mygame", VramPolicy::Refuse, None, 512, &tight, None) {
            VramOutcome::Refuse(msg) => {
                assert!(msg.contains("3000 MB free"), "{msg}");
                assert!(msg.contains("4800 MB"), "{msg}");
                assert!(msg.contains("--vram warn"), "{msg}");
            }
            other => panic!("expected Refuse, got {other:?}"),
        }

        // Configured vram_mb overrides measured usage.
        let small_measured = vram_report(
            Some(8192.0),
            Some(4000.0),
            vec![("r1-1", Some("mygame"), Some(500.0))],
        );
        assert_eq!(
            evaluate_vram_check(
                "mygame",
                VramPolicy::Refuse,
                None,
                512,
                &small_measured,
                None
            ),
            VramOutcome::Ok
        );
        match evaluate_vram_check(
            "mygame",
            VramPolicy::Refuse,
            Some(5000),
            0,
            &small_measured,
            None,
        ) {
            VramOutcome::Refuse(msg) => {
                assert!(msg.contains("5000 MB (from [instances] vram_mb)"), "{msg}");
            }
            other => panic!("expected Refuse from vram_mb, got {other:?}"),
        }

        // Unknown free memory: never blocks even in Refuse mode, skips with a note.
        let unknown = vram_report(
            Some(8192.0),
            None,
            vec![("r1-1", Some("mygame"), Some(4000.0))],
        );
        match evaluate_vram_check(
            "mygame",
            VramPolicy::Refuse,
            Some(5000),
            512,
            &unknown,
            None,
        ) {
            VramOutcome::Warn(msg) => {
                assert!(
                    msg.contains("unknown") && msg.contains("PDH unavailable"),
                    "{msg}"
                );
            }
            other => panic!("expected Warn note on unknown, got {other:?}"),
        }

        // Unknown per-run usage when vram_mb is omitted: never blocks, skips with a note.
        let no_proc = vram_report(
            Some(8192.0),
            Some(1000.0),
            vec![("r1-1", Some("mygame"), None)],
        );
        match evaluate_vram_check("mygame", VramPolicy::Refuse, None, 512, &no_proc, None) {
            VramOutcome::Warn(msg) => assert!(msg.contains("vram_mb"), "{msg}"),
            other => panic!("expected Warn note on unknown per-run usage, got {other:?}"),
        }

        // Non-GPU app (0 MB dedicated VRAM) does not warn even when free VRAM < margin.
        let zero_vram = vram_report(
            Some(8192.0),
            Some(200.0),
            vec![("r1-1", Some("notepad"), Some(0.0))],
        );
        assert_eq!(
            evaluate_vram_check("notepad", VramPolicy::Refuse, None, 512, &zero_vram, None),
            VramOutcome::Ok
        );
    }
}
