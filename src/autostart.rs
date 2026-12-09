use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::setup::is_current_process_elevated;
use crate::update::move_aside;

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum AutostartAction {
    Install,
    Remove,
    Status,
}

pub const ELEVATED_TASK_NAME: &str = "vink-child-agent";

/// Files copied into the protected folder that the elevated task runs from.
const ELEVATED_FILES: &[&str] = &["vink.exe", "vinkw.exe", "vink_shim.dll"];

/// Records which user installation registered the elevated copy.
const SOURCE_MARKER: &str = "installed-from.txt";

/// Full path of a tool in System32, so an elevated vink never resolves it
/// through the application directory or a user-controlled PATH entry.
pub fn system_tool(name: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    PathBuf::from(root).join("System32").join(name)
}

/// Per-user Run key: Explorer starts its entries at every logon of this
/// account, including the Child Session.
const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "vink-child-agent";

/// Command line registered under the Run key: the windowless launcher next
/// to this vink.exe, so no console window opens and no script host is needed.
fn run_command(vinkw: &Path, port: u16) -> String {
    format!(
        "\"{}\" agent --supervise --only-child-session --port {port}",
        vinkw.display()
    )
}

/// The vink.exe a Run command starts (vinkw.exe starts the vink.exe next to it).
pub fn run_command_target(cmd: &str) -> Option<PathBuf> {
    let rest = cmd.trim().strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(PathBuf::from(&rest[..end]).with_file_name("vink.exe"))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn read_user_string(subkey: &str, value: &str) -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::PCWSTR;
    let (k, v) = (wide(subkey), wide(value));
    let mut size = 0u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            PCWSTR(v.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
        .ok()
        .ok()?;
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            PCWSTR(v.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
        .ok()
        .ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

fn write_user_string(subkey: &str, value: &str, data: &str) -> Result<()> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};
    use windows::core::PCWSTR;
    let (k, v, d) = (wide(subkey), wide(value), wide(data));
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            PCWSTR(v.as_ptr()),
            REG_SZ.0,
            Some(d.as_ptr().cast()),
            (d.len() * 2) as u32,
        )
        .ok()
        .with_context(|| format!(r"Writing HKCU\{subkey}\{value}"))
    }
}

/// Deletes a value; true when it existed.
fn delete_user_value(subkey: &str, value: &str) -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RegDeleteKeyValueW};
    use windows::core::PCWSTR;
    let (k, v) = (wide(subkey), wide(value));
    unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(v.as_ptr())) }.is_ok()
}

/// The standard autostart command, when it is installed.
pub fn startup_run_command() -> Option<String> {
    read_user_string(RUN_SUBKEY, RUN_VALUE)
}

fn install_standard_autostart(port: u16) -> Result<String> {
    let vinkw = std::env::current_exe()
        .context("Could not locate vink.exe")?
        .with_file_name("vinkw.exe");
    if !vinkw.is_file() {
        bail!(
            "{} is missing; reinstall vink so the windowless launcher sits next to vink.exe.",
            vinkw.display()
        );
    }
    let cmd = run_command(&vinkw, port);
    write_user_string(RUN_SUBKEY, RUN_VALUE, &cmd)?;
    remove_startup_vbs();
    Ok(cmd)
}

/// Startup-folder VBScript launcher used up to 0.1.0-alpha.9. Windows is
/// turning VBScript off, so it is replaced by the Run key.
fn remove_startup_vbs() -> bool {
    startup_vbs_path()
        .ok()
        .filter(|p| p.exists())
        .is_some_and(|p| fs::remove_file(p).is_ok())
}

pub fn startup_vbs_path() -> Result<PathBuf> {
    let appdata = std::env::var("APPDATA")
        .map_err(|_| anyhow::anyhow!("APPDATA environment variable not set"))?;
    Ok(PathBuf::from(appdata)
        .join(r"Microsoft\Windows\Start Menu\Programs\Startup")
        .join("vink-child-agent.vbs"))
}

/// Launcher used by vink 0.1.0-alpha.3 and earlier. Any user process could
/// rewrite it, so it is removed whenever autostart is installed or removed.
fn legacy_elevated_vbs_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join("vink").join("vink-child-agent.vbs"))
}

/// Folder the elevated task runs vink from. Only administrators can write to
/// Program Files, so a standard process cannot swap the binaries it starts.
pub fn elevated_install_dir() -> PathBuf {
    let root = std::env::var_os("ProgramW6432")
        .or_else(|| std::env::var_os("ProgramFiles"))
        .unwrap_or_else(|| r"C:\Program Files".into());
    PathBuf::from(root).join("vink")
}

pub fn elevated_exe_path() -> PathBuf {
    elevated_install_dir().join("vink.exe")
}

fn current_windows_user_id() -> String {
    let user = std::env::var("USERNAME").unwrap_or_default();
    let domain = std::env::var("USERDOMAIN")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_default();
    if !domain.is_empty() && !user.is_empty() {
        format!("{domain}\\{user}")
    } else {
        user
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn query_elevated_task_xml() -> Option<String> {
    let out = Command::new(system_tool("schtasks.exe"))
        .args(["/Query", "/TN", ELEVATED_TASK_NAME, "/XML"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn is_elevated_task_installed() -> bool {
    query_elevated_task_xml().is_some()
}

/// True when the elevated task or its Program Files folder exists, so
/// removing autostart needs administrator rights.
pub fn elevated_parts_installed() -> bool {
    is_elevated_task_installed() || elevated_install_dir().join("vink.exe").exists()
}

/// True when the registered elevated task still runs a launcher from a
/// user-writable folder (the layout used before 0.1.0-alpha.4).
pub fn elevated_task_is_legacy() -> bool {
    query_elevated_task_xml().is_some_and(|xml| xml.to_ascii_lowercase().contains("wscript.exe"))
}

fn elevated_task_has_arg(arg: &str) -> bool {
    query_elevated_task_xml().is_some_and(|xml| xml.contains(arg))
}

fn is_reparse_point(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    fs::symlink_metadata(path)
        .map(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
        .unwrap_or(false)
}

/// Copies vink into the protected folder, replacing files that may be running.
fn copy_to_elevated_dir(src_dir: &Path, dest_dir: &Path) -> Result<()> {
    if is_reparse_point(dest_dir) {
        bail!(
            "{} is a link, not a folder. Remove it before installing elevated autostart.",
            dest_dir.display()
        );
    }
    fs::create_dir_all(dest_dir)
        .with_context(|| format!("Could not create {}", dest_dir.display()))?;
    for name in ELEVATED_FILES {
        let src = src_dir.join(name);
        if !src.is_file() {
            bail!(
                "{} is missing next to vink.exe. Reinstall vink or rebuild the workspace.",
                src.display()
            );
        }
        let dest = dest_dir.join(name);
        if dest.exists() {
            move_aside(&dest)?;
        }
        fs::copy(&src, &dest)
            .with_context(|| format!("Failed to copy {} to {}", src.display(), dest.display()))?;
    }
    let source = src_dir.join("vink.exe");
    fs::write(
        dest_dir.join(SOURCE_MARKER),
        source.display().to_string().as_bytes(),
    )?;
    Ok(())
}

/// The vink.exe that registered the elevated copy, if any.
pub fn elevated_source_exe() -> Option<PathBuf> {
    fs::read_to_string(elevated_install_dir().join(SOURCE_MARKER))
        .ok()
        .map(|s| PathBuf::from(s.trim()))
}

/// Arguments the elevated task passes to the agent.
fn elevated_agent_args(port: u16, opts: &AutostartOptions) -> String {
    let mut args = format!("agent --supervise --only-child-session --port {port}");
    if opts.allow_exec {
        args.push_str(" --allow-exec");
    }
    if opts.admin_clients_only {
        args.push_str(" --admin-clients-only");
    }
    args
}

fn task_xml(user_id: &str, command: &Path, arguments: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\n\
<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\r\n\
  <RegistrationInfo>\r\n\
    <Description>Starts vink-agent elevated inside Windows Child Sessions (exits immediately in main console session).</Description>\r\n\
  </RegistrationInfo>\r\n\
  <Triggers>\r\n\
    <LogonTrigger>\r\n\
      <Enabled>true</Enabled>\r\n\
      <UserId>{user}</UserId>\r\n\
    </LogonTrigger>\r\n\
  </Triggers>\r\n\
  <Principals>\r\n\
    <Principal id=\"Author\">\r\n\
      <UserId>{user}</UserId>\r\n\
      <LogonType>InteractiveToken</LogonType>\r\n\
      <RunLevel>HighestAvailable</RunLevel>\r\n\
    </Principal>\r\n\
  </Principals>\r\n\
  <Settings>\r\n\
    <MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>\r\n\
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\r\n\
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\r\n\
    <AllowHardTerminate>true</AllowHardTerminate>\r\n\
    <StartWhenAvailable>false</StartWhenAvailable>\r\n\
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>\r\n\
    <AllowStartOnDemand>true</AllowStartOnDemand>\r\n\
    <Enabled>true</Enabled>\r\n\
    <Hidden>true</Hidden>\r\n\
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\r\n\
    <Priority>7</Priority>\r\n\
  </Settings>\r\n\
  <Actions Context=\"Author\">\r\n\
    <Exec>\r\n\
      <Command>{command}</Command>\r\n\
      <Arguments>{arguments}</Arguments>\r\n\
    </Exec>\r\n\
  </Actions>\r\n\
</Task>\r\n",
        user = xml_escape(user_id),
        command = xml_escape(&command.display().to_string()),
        arguments = xml_escape(arguments),
    )
}

/// Executables named by `--allow-app` (no arguments) and `--allow-profile`
/// (the profile's arguments and working folder).
fn apps_to_allow(opts: &AutostartOptions) -> Result<Vec<(PathBuf, crate::policy::LaunchSpec)>> {
    let mut apps: Vec<_> = opts
        .allow_apps
        .iter()
        .map(|a| (PathBuf::from(a), crate::policy::LaunchSpec::default()))
        .collect();
    for name in &opts.allow_profiles {
        let (_, prof) = crate::profile::load_profile(name)?;
        let spec = crate::policy::LaunchSpec {
            args: prof.app.args.clone(),
            working_dir: prof.app.working_dir.clone(),
        };
        apps.push((PathBuf::from(prof.app.launch_exe), spec));
    }
    Ok(apps)
}

fn install_elevated_task(port: u16, opts: &AutostartOptions) -> Result<()> {
    if !is_current_process_elevated() {
        bail!(
            "Installing the elevated agent needs administrator rights. Run `vink autostart install --elevated` and approve the Windows prompt."
        );
    }
    let exe = std::env::current_exe().context("Could not locate vink.exe")?;
    let src_dir = exe
        .parent()
        .context("vink.exe has no parent folder")?
        .to_path_buf();
    // Resolve and hash the apps first, so a typo fails before anything changes.
    let apps = apps_to_allow(opts)?;
    let dest_dir = elevated_install_dir();
    copy_to_elevated_dir(&src_dir, &dest_dir)?;
    for (app, spec) in &apps {
        let entry = crate::policy::allow_app(app, spec)?;
        println!(
            "Allowed the elevated agent to launch {} (SHA-256 {})",
            entry.path, entry.sha256
        );
    }

    let xml = task_xml(
        &current_windows_user_id(),
        &dest_dir.join("vinkw.exe"),
        &elevated_agent_args(port, opts),
    );
    // Keep the task definition in the protected folder so no standard process
    // can change it between writing and registering.
    let xml_path = dest_dir.join("vink-child-agent.xml");
    let mut utf16_bytes = vec![0xFFu8, 0xFEu8];
    for u in xml.encode_utf16() {
        utf16_bytes.extend_from_slice(&u.to_le_bytes());
    }
    fs::write(&xml_path, &utf16_bytes)?;

    let out = Command::new(system_tool("schtasks.exe"))
        .args(["/Create", "/TN", ELEVATED_TASK_NAME, "/XML"])
        .arg(&xml_path)
        .arg("/F")
        .output()?;
    let _ = fs::remove_file(&xml_path);

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        bail!(
            "Failed to register elevated Scheduled Task '{ELEVATED_TASK_NAME}'.\nstdout: {stdout}\nstderr: {stderr}"
        );
    }

    // The elevated task replaces the standard autostart.
    delete_user_value(RUN_SUBKEY, RUN_VALUE);
    remove_startup_vbs();
    remove_legacy_launcher();
    Ok(())
}

fn remove_legacy_launcher() {
    if let Some(vbs) = legacy_elevated_vbs_path()
        && vbs.exists()
    {
        let _ = fs::remove_file(vbs);
    }
}

/// An app the elevated agent may launch, as the reinstall command names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowedEntry {
    /// The executable, without the `\\?\` prefix.
    pub path: String,
    /// A profile that launches it, if there is one.
    pub profile: Option<String>,
    /// The executable changed (or is gone) since an administrator allowed it.
    pub changed: bool,
}

/// What `vink autostart install --elevated` needs to register the elevated
/// agent again without losing anything: the instance, the flags in the task,
/// and the apps it may launch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ElevatedSettings {
    pub port: u16,
    pub allow_exec: bool,
    pub admin_clients_only: bool,
    pub apps: Vec<AllowedEntry>,
}

impl ElevatedSettings {
    /// The command to run; it asks Windows for administrator approval.
    pub fn command(&self) -> String {
        let mut cmd = String::from("vink autostart install --elevated");
        if self.port != crate::protocol::DEFAULT_PORT {
            cmd.push_str(&format!(" --port {}", self.port));
        }
        for app in &self.apps {
            match &app.profile {
                Some(name) => cmd.push_str(&format!(" --allow-profile {name}")),
                None => cmd.push_str(&format!(" --allow-app \"{}\"", app.path)),
            }
        }
        if self.allow_exec {
            cmd.push_str(" --allow-exec");
        }
        if self.admin_clients_only {
            cmd.push_str(" --admin-clients-only");
        }
        cmd
    }

    /// Apps that changed since they were allowed, for a warning.
    pub fn changed_apps(&self) -> Vec<String> {
        self.apps
            .iter()
            .filter(|a| a.changed)
            .map(|a| match &a.profile {
                Some(name) => format!("{name} ({})", a.path),
                None => a.path.clone(),
            })
            .collect()
    }
}

fn task_port(xml: &str) -> Option<u16> {
    let rest = &xml[xml.find("--port ")? + "--port ".len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn display_path(path: &str) -> String {
    path.strip_prefix(r"\\?\").unwrap_or(path).to_string()
}

/// Reads the current elevated setup from the Scheduled Task and the allow
/// list, naming each allowed app by the profile that launches it.
pub fn current_elevated_settings() -> Option<ElevatedSettings> {
    let xml = query_elevated_task_xml()?;
    let profiles: Vec<(String, String)> = crate::profile::list_profiles()
        .into_iter()
        .filter_map(|p| {
            let exe = fs::canonicalize(&p.launch_exe).ok()?;
            Some((p.name, exe.display().to_string()))
        })
        .collect();
    let apps = crate::policy::load_allowlist()
        .apps
        .into_iter()
        .map(|app| {
            let profile = profiles
                .iter()
                .find(|(_, exe)| exe.eq_ignore_ascii_case(&app.path))
                .map(|(name, _)| name.clone());
            let changed = crate::update::sha256_hex(Path::new(&app.path))
                .map(|h| !h.eq_ignore_ascii_case(&app.sha256))
                .unwrap_or(true);
            AllowedEntry {
                path: display_path(&app.path),
                profile,
                changed,
            }
        })
        .collect();
    Some(ElevatedSettings {
        port: task_port(&xml).unwrap_or(crate::protocol::DEFAULT_PORT),
        allow_exec: xml.contains("--allow-exec"),
        admin_clients_only: xml.contains("--admin-clients-only"),
        apps,
    })
}

/// Tells the user how to bring the elevated agent up to date: the exact
/// command, how to restart the session afterwards, and which allowed apps
/// changed since they were allowed.
pub fn elevated_update_hint() -> String {
    let dir = elevated_install_dir();
    let Some(settings) = current_elevated_settings() else {
        return format!(
            "The elevated agent in {} still runs the previous version. Run `vink autostart install --elevated` to update it (Windows asks for administrator approval).",
            dir.display()
        );
    };
    let mut hint = format!(
        "The elevated agent in {} still runs the previous version. To update it and keep its settings, run (Windows asks for administrator approval):\n    {}\nThen restart the session with `vink shutdown` and `vink up`.",
        dir.display(),
        settings.command()
    );
    let changed = settings.changed_apps();
    if !changed.is_empty() {
        hint.push_str(&format!(
            "\nChanged since an administrator allowed them: {}. The command allows their current version.",
            changed.join(", ")
        ));
    }
    hint
}

/// Refreshes the protected copy after an update, when this process may write it.
/// Returns a hint for the user when the copy is outdated and cannot be refreshed.
pub fn refresh_elevated_copy() -> Option<String> {
    let dest_dir = elevated_install_dir();
    if !dest_dir.join("vink.exe").is_file() {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let src_dir = exe.parent()?.to_path_buf();
    if elevated_source_exe().is_some_and(|s| !s.eq(&src_dir.join("vink.exe"))) {
        return None;
    }
    if is_current_process_elevated() && copy_to_elevated_dir(&src_dir, &dest_dir).is_ok() {
        return None;
    }
    Some(elevated_update_hint())
}

#[derive(Debug, Clone, Default)]
pub struct AutostartOptions {
    pub elevated: bool,
    pub allow_apps: Vec<String>,
    pub allow_profiles: Vec<String>,
    pub allow_exec: bool,
    pub admin_clients_only: bool,
}

pub fn handle_autostart(action: AutostartAction, opts: AutostartOptions, port: u16) -> Result<()> {
    let elevated_only = !opts.allow_apps.is_empty()
        || !opts.allow_profiles.is_empty()
        || opts.allow_exec
        || opts.admin_clients_only;
    if elevated_only && !(opts.elevated && matches!(action, AutostartAction::Install)) {
        bail!(
            "--allow-app, --allow-profile, --allow-exec and --admin-clients-only only apply to `vink autostart install --elevated`."
        );
    }
    match action {
        AutostartAction::Install => {
            if opts.elevated {
                install_elevated_task(port, &opts)?;
                println!(
                    "Installed ELEVATED Child Session autostart task ('{ELEVATED_TASK_NAME}') for user '{}'.\nIt runs vink from {}, which only administrators can change.\n(Exits immediately in your main console session; starts vink-agent elevated without UAC whenever a Child Session opens.)",
                    current_windows_user_id(),
                    elevated_install_dir().display()
                );
            } else {
                let cmd = install_standard_autostart(port)?;
                remove_legacy_launcher();
                println!(
                    "Installed standard (non-elevated) Child Session autostart:\n  HKCU\\{RUN_SUBKEY}\\{RUN_VALUE} = {cmd}\n(Tip: for UAC/Admin apps like FL 2027, run `vink autostart install --elevated` once as Administrator.)"
                );
            }
        }
        AutostartAction::Remove => {
            let mut removed = false;
            if delete_user_value(RUN_SUBKEY, RUN_VALUE) {
                println!("Removed standard autostart: HKCU\\{RUN_SUBKEY}\\{RUN_VALUE}");
                removed = true;
            }
            if remove_startup_vbs() {
                println!("Removed the old Startup-folder launcher (vink-child-agent.vbs)");
                removed = true;
            }
            if is_elevated_task_installed() {
                let out = Command::new(system_tool("schtasks.exe"))
                    .args(["/Delete", "/TN", ELEVATED_TASK_NAME, "/F"])
                    .output()?;
                if !out.status.success() {
                    bail!(
                        "Could not remove the elevated Scheduled Task. Run `vink autostart remove` again and approve the Windows prompt."
                    );
                }
                println!("Removed elevated Scheduled Task: {ELEVATED_TASK_NAME}");
                removed = true;
            }
            let dest_dir = elevated_install_dir();
            if dest_dir.join("vink.exe").exists() {
                match fs::remove_dir_all(&dest_dir) {
                    Ok(()) => println!("Removed {}", dest_dir.display()),
                    Err(e) => eprintln!(
                        "Could not delete {} ({e}). Stop the agent with `vink shutdown` and run `vink autostart remove` again.",
                        dest_dir.display()
                    ),
                }
                removed = true;
            }
            remove_legacy_launcher();
            if !removed {
                println!("No autostart launcher or Scheduled Task was installed.");
            }
        }
        AutostartAction::Status => {
            let task_installed = is_elevated_task_installed();
            crate::cli::output::print(&serde_json::json!({
                    "elevated_task_installed": task_installed,
                    "elevated_task_name": ELEVATED_TASK_NAME,
                    "elevated_task_legacy": task_installed && elevated_task_is_legacy(),
                    "elevated_exe": elevated_exe_path().is_file().then(|| elevated_exe_path().display().to_string()),
                    "elevated_source_exe": elevated_source_exe().map(|p| p.display().to_string()),
                    "elevated_allow_exec": task_installed && elevated_task_has_arg("--allow-exec"),
                    "elevated_admin_clients_only": task_installed && elevated_task_has_arg("--admin-clients-only"),
                    "elevated_allowed_apps": crate::policy::load_allowlist().apps,
                    "elevated_reinstall_command": task_installed.then(|| current_elevated_settings().map(|s| s.command())).flatten(),
                    "startup_run_command": startup_run_command(),
                    "startup_vbs_installed": startup_vbs_path().is_ok_and(|p| p.exists()),
            }))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_command_points_at_the_launcher_next_to_vink() {
        let cmd = run_command(Path::new(r"C:\Users\a b\vink\vinkw.exe"), 47291);
        assert_eq!(
            cmd,
            r#""C:\Users\a b\vink\vinkw.exe" agent --supervise --only-child-session --port 47291"#
        );
        assert_eq!(
            run_command_target(&cmd),
            Some(PathBuf::from(r"C:\Users\a b\vink\vink.exe"))
        );
        assert_eq!(run_command_target("vinkw.exe agent"), None);
    }

    #[test]
    fn user_registry_values_round_trip() {
        let key = format!(r"Software\vink-test-{}", std::process::id());
        assert_eq!(read_user_string(&key, "v"), None);
        write_user_string(&key, "v", "hello wörld").unwrap();
        assert_eq!(read_user_string(&key, "v").as_deref(), Some("hello wörld"));
        assert!(delete_user_value(&key, "v"));
        assert!(!delete_user_value(&key, "v"));
        assert_eq!(read_user_string(&key, "v"), None);
        let k = wide(&key);
        unsafe {
            let _ = windows::Win32::System::Registry::RegDeleteKeyW(
                windows::Win32::System::Registry::HKEY_CURRENT_USER,
                windows::core::PCWSTR(k.as_ptr()),
            );
        }
    }

    #[test]
    fn task_runs_the_protected_launcher_directly() {
        let xml = task_xml(
            r"PC\alice",
            Path::new(r"C:\Program Files\vink\vinkw.exe"),
            &elevated_agent_args(47291, &AutostartOptions::default()),
        );
        assert!(xml.contains(r"<Command>C:\Program Files\vink\vinkw.exe</Command>"));
        assert!(xml.contains(
            "<Arguments>agent --supervise --only-child-session --port 47291</Arguments>"
        ));
        assert!(!xml.contains("wscript"));
        assert!(xml.contains("<UserId>PC\\alice</UserId>"));
    }

    #[test]
    fn reinstall_command_keeps_every_setting() {
        let settings = ElevatedSettings {
            port: 47292,
            allow_exec: true,
            admin_clients_only: false,
            apps: vec![
                AllowedEntry {
                    path: r"C:\Games\FL\FL 2027 start.exe".into(),
                    profile: Some("fl27".into()),
                    changed: false,
                },
                AllowedEntry {
                    path: r"C:\Tools\tool.exe".into(),
                    profile: None,
                    changed: true,
                },
            ],
        };
        assert_eq!(
            settings.command(),
            r#"vink autostart install --elevated --port 47292 --allow-profile fl27 --allow-app "C:\Tools\tool.exe" --allow-exec"#
        );
        assert_eq!(
            settings.changed_apps(),
            vec![r"C:\Tools\tool.exe".to_string()]
        );
    }

    #[test]
    fn reinstall_command_is_short_for_the_defaults() {
        let settings = ElevatedSettings {
            port: crate::protocol::DEFAULT_PORT,
            ..Default::default()
        };
        assert_eq!(settings.command(), "vink autostart install --elevated");
    }

    #[test]
    fn reads_the_port_and_strips_the_long_path_prefix() {
        let xml = task_xml(
            r"PC\alice",
            Path::new(r"C:\Program Files\vink\vinkw.exe"),
            &elevated_agent_args(47300, &AutostartOptions::default()),
        );
        assert_eq!(task_port(&xml), Some(47300));
        assert_eq!(display_path(r"\\?\C:\Games\a.exe"), r"C:\Games\a.exe");
    }

    #[test]
    fn escapes_xml_special_characters() {
        assert_eq!(xml_escape(r#"a&b<c>"d'"#), "a&amp;b&lt;c&gt;&quot;d&apos;");
    }

    #[test]
    fn system_tools_resolve_inside_system32() {
        let p = system_tool("schtasks.exe");
        assert!(p.ends_with(r"System32\schtasks.exe"));
    }
}

#[cfg(test)]
mod option_tests {
    use super::*;

    #[test]
    fn elevated_task_forwards_policy_flags() {
        let opts = AutostartOptions {
            elevated: true,
            allow_exec: true,
            admin_clients_only: true,
            ..Default::default()
        };
        assert_eq!(
            elevated_agent_args(5, &opts),
            "agent --supervise --only-child-session --port 5 --allow-exec --admin-clients-only"
        );
    }

    #[test]
    fn policy_flags_require_elevated_install() {
        let opts = AutostartOptions {
            allow_exec: true,
            ..Default::default()
        };
        let err = handle_autostart(AutostartAction::Status, opts, 1).unwrap_err();
        assert!(err.to_string().contains("only apply to"));
    }
}
