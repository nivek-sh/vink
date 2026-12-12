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

/// Prefix for the non-elevated per-user Scheduled Task. The user's SID is
/// appended so it never collides with the administrator-owned elevated task
/// or with another user's standard task on the same PC.
const STANDARD_TASK_PREFIX: &str = "vink-child-agent-";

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

/// Per-user Run key that started the standard agent up to 0.1.0-alpha.15.
/// Explorer started it along with the user's other startup programs, so vink
/// could not keep those out of the session without losing its agent too.
const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "vink-child-agent";

/// Task name for the standard (non-elevated) agent of the current user.
pub fn standard_task_name() -> String {
    match crate::transport::current_user_sid_string() {
        Ok(sid) if !sid.is_empty() => format!("{STANDARD_TASK_PREFIX}{sid}"),
        _ => format!("{STANDARD_TASK_PREFIX}user"),
    }
}

/// Principal and trigger user id for the standard task. A SID matches the
/// caller's token across local, domain, Microsoft and Entra ID accounts.
fn standard_task_user_id() -> String {
    crate::transport::current_user_sid_string()
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(current_windows_user_id)
}

/// Arguments the standard task passes to `vinkw.exe`.
fn standard_agent_args(port: u16) -> String {
    format!("agent --supervise --only-child-session --port {port}")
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

#[cfg(test)]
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

/// Minimal abstraction over Windows Task Scheduler so install, migration,
/// status and removal logic can be tested without touching the live machine.
trait TaskStore {
    /// XML definition of a registered task, or `None` when absent/unreadable.
    fn query_xml(&self, name: &str) -> Option<String>;

    /// Registers or updates a task from XML under the current user's
    /// interactive token (`TASK_CREATE_OR_UPDATE`, `TASK_LOGON_INTERACTIVE_TOKEN`).
    fn register_xml(&self, name: &str, xml: &str) -> Result<()>;

    /// Removes a task. Returns `Ok(true)` if it existed, `Ok(false)` if not.
    fn delete(&self, name: &str) -> Result<bool>;
}

/// Native Task Scheduler COM backend (`Schedule.Service`).
///
/// Using the COM API registers tasks in memory without writing a temp XML file
/// or spawning `schtasks.exe`.
struct ComTaskStore;

impl ComTaskStore {
    fn open_root_folder() -> Result<(ComGuard, windows::Win32::System::Com::IDispatch)> {
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IDispatch};
        use windows::Win32::System::Variant::VARIANT;
        use windows::core::{BSTR, GUID};

        // CLSID_TaskScheduler (`Schedule.Service`).
        const CLSID_TASK_SCHEDULER: GUID = GUID::from_u128(0x0f87369f_a4e5_4cfc_bd3e_73e6154572dd);

        let guard = ComGuard::init()?;
        let service: IDispatch =
            unsafe { CoCreateInstance(&CLSID_TASK_SCHEDULER, None, CLSCTX_INPROC_SERVER) }
                .context("Could not create Task Scheduler COM object (Schedule.Service)")?;
        com_invoke_method(&service, "Connect", &mut [])
            .context("Could not connect to Windows Task Scheduler")?;
        let mut root_arg = [VARIANT::from(BSTR::from(r"\"))];
        let folder_var = com_invoke_method(&service, "GetFolder", &mut root_arg)
            .context("Could not open Task Scheduler root folder")?;
        let folder = IDispatch::try_from(&folder_var)
            .context("Task Scheduler GetFolder did not return an IDispatch")?;
        Ok((guard, folder))
    }

    fn register(name: &str, xml: &str, flags: i32, sddl: Option<&str>) -> Result<()> {
        use windows::Win32::Foundation::E_ACCESSDENIED;
        use windows::Win32::System::Variant::VARIANT;
        use windows::core::BSTR;

        const TASK_LOGON_INTERACTIVE_TOKEN: i32 = 3;

        let (_guard, folder) = Self::open_root_folder()?;
        // IDispatch::Invoke takes arguments in reverse parameter order:
        // RegisterTask(path, xmlText, flags, userId, password, logonType, sddl)
        let mut args = [
            sddl.map_or_else(VARIANT::default, |s| VARIANT::from(BSTR::from(s))),
            VARIANT::from(TASK_LOGON_INTERACTIVE_TOKEN),
            VARIANT::default(),
            VARIANT::default(),
            VARIANT::from(flags),
            VARIANT::from(BSTR::from(xml)),
            VARIANT::from(BSTR::from(name)),
        ];
        match com_invoke_method(&folder, "RegisterTask", &mut args) {
            Ok(_) => Ok(()),
            Err(err) if err.hr == E_ACCESSDENIED => bail!(
                "Task Scheduler denied creating standard autostart task '{name}' ({}). \
                 Check whether another user owns that task or a policy blocks user scheduled tasks.",
                err.message
            ),
            Err(err) => bail!(
                "Failed to register standard Scheduled Task '{name}': {}",
                err.message
            ),
        }
    }
}

/// Lets the user change and remove a task that an elevated process registers.
/// The task itself runs without administrator rights, so this gives the user
/// nothing they could not set up themselves.
fn task_sddl(sid: &str) -> String {
    format!("D:(A;;FA;;;BA)(A;;FA;;;SY)(A;;FA;;;{sid})")
}

impl TaskStore for ComTaskStore {
    fn query_xml(&self, name: &str) -> Option<String> {
        use windows::Win32::System::Com::IDispatch;
        use windows::Win32::System::Variant::VARIANT;
        use windows::core::BSTR;

        let (_guard, folder) = Self::open_root_folder().ok()?;
        let mut args = [VARIANT::from(BSTR::from(name))];
        let task_var = com_invoke_method(&folder, "GetTask", &mut args).ok()?;
        let task = IDispatch::try_from(&task_var).ok()?;
        let xml_var = com_get_property(&task, "Xml").ok()?;
        BSTR::try_from(&xml_var).ok().map(|b| b.to_string())
    }

    fn register_xml(&self, name: &str, xml: &str) -> Result<()> {
        const TASK_CREATE_OR_UPDATE: i32 = 6;

        // A task created from an administrator console belongs to the
        // Administrators group, and its user could only read it: a later
        // `vink autostart remove` without elevation would fail.
        let sddl = if is_current_process_elevated() {
            Some(task_sddl(&crate::transport::current_user_sid_string()?))
        } else {
            None
        };
        Self::register(name, xml, TASK_CREATE_OR_UPDATE, sddl.as_deref())
    }

    fn delete(&self, name: &str) -> Result<bool> {
        use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
        use windows::Win32::System::Variant::VARIANT;
        use windows::core::{BSTR, HRESULT};

        let (_guard, folder) = Self::open_root_folder()?;
        // Reverse order for DeleteTask(name, flags).
        let mut args = [VARIANT::from(0i32), VARIANT::from(BSTR::from(name))];
        match com_invoke_method(&folder, "DeleteTask", &mut args) {
            Ok(_) => Ok(true),
            Err(err)
                if err.hr == HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0)
                    || err.hr == HRESULT::from_win32(ERROR_PATH_NOT_FOUND.0) =>
            {
                Ok(false)
            }
            Err(err) => bail!("Failed to remove Scheduled Task '{name}': {}", err.message),
        }
    }
}

struct ComGuard {
    uninit: bool,
}

impl ComGuard {
    fn init() -> Result<Self> {
        use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self { uninit: true })
        } else if hr == RPC_E_CHANGED_MODE {
            // COM is already initialized on this thread (e.g. OleInitialize STA
            // in `vink host`); Schedule.Service supports both STA and MTA.
            Ok(Self { uninit: false })
        } else {
            hr.ok().context("CoInitializeEx failed")?;
            unreachable!()
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.uninit {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

struct ComInvokeError {
    hr: windows::core::HRESULT,
    message: String,
}

impl std::fmt::Display for ComInvokeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::fmt::Debug for ComInvokeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ComInvokeError {}

fn com_dispatch_id(
    disp: &windows::Win32::System::Com::IDispatch,
    name: &str,
) -> std::result::Result<i32, ComInvokeError> {
    use windows::core::{GUID, PCWSTR};

    let w = wide(name);
    let ptr = PCWSTR(w.as_ptr());
    let mut dispid = 0i32;
    unsafe { disp.GetIDsOfNames(&GUID::zeroed(), &ptr, 1, 0, &mut dispid) }.map_err(|e| {
        ComInvokeError {
            hr: e.code(),
            message: format!("IDispatch::GetIDsOfNames('{name}') failed: {e}"),
        }
    })?;
    Ok(dispid)
}

fn com_invoke_raw(
    disp: &windows::Win32::System::Com::IDispatch,
    name: &str,
    flags: windows::Win32::System::Com::DISPATCH_FLAGS,
    args: &mut [windows::Win32::System::Variant::VARIANT],
) -> std::result::Result<windows::Win32::System::Variant::VARIANT, ComInvokeError> {
    use windows::Win32::Foundation::DISP_E_EXCEPTION;
    use windows::Win32::System::Com::{DISPPARAMS, EXCEPINFO};
    use windows::Win32::System::Variant::VARIANT;
    use windows::core::{GUID, HRESULT};

    let dispid = com_dispatch_id(disp, name)?;
    let params = DISPPARAMS {
        rgvarg: if args.is_empty() {
            std::ptr::null_mut()
        } else {
            args.as_mut_ptr()
        },
        rgdispidNamedArgs: std::ptr::null_mut(),
        cArgs: args.len() as u32,
        cNamedArgs: 0,
    };
    let mut result = VARIANT::default();
    let mut excep = EXCEPINFO::default();
    let mut arg_err = 0u32;
    let res = unsafe {
        disp.Invoke(
            dispid,
            &GUID::zeroed(),
            0,
            flags,
            &params,
            Some(&mut result),
            Some(&mut excep),
            Some(&mut arg_err),
        )
    };
    if let Err(e) = res {
        let hr = if e.code() == DISP_E_EXCEPTION && excep.scode != 0 {
            HRESULT(excep.scode)
        } else {
            e.code()
        };
        let desc = excep.bstrDescription.to_string();
        let message = if desc.is_empty() {
            format!("{name} failed (0x{:08X}): {e}", hr.0 as u32)
        } else {
            format!("{name} failed (0x{:08X}): {desc}", hr.0 as u32)
        };
        return Err(ComInvokeError { hr, message });
    }
    Ok(result)
}

fn com_invoke_method(
    disp: &windows::Win32::System::Com::IDispatch,
    name: &str,
    args: &mut [windows::Win32::System::Variant::VARIANT],
) -> std::result::Result<windows::Win32::System::Variant::VARIANT, ComInvokeError> {
    com_invoke_raw(
        disp,
        name,
        windows::Win32::System::Com::DISPATCH_METHOD,
        args,
    )
}

fn com_get_property(
    disp: &windows::Win32::System::Com::IDispatch,
    name: &str,
) -> std::result::Result<windows::Win32::System::Variant::VARIANT, ComInvokeError> {
    com_invoke_raw(
        disp,
        name,
        windows::Win32::System::Com::DISPATCH_PROPERTYGET,
        &mut [],
    )
}

/// Locations and dependencies for standard autostart operations so tests can
/// redirect the registry key, Startup folder, and Task Scheduler cleanly.
struct StandardAutostartEnv<'a> {
    tasks: &'a dyn TaskStore,
    standard_task: String,
    elevated_task: &'a str,
    user_id: String,
    run_subkey: &'a str,
    startup_vbs: Option<PathBuf>,
    legacy_elevated_vbs: Option<PathBuf>,
}

impl StandardAutostartEnv<'static> {
    fn live() -> Self {
        Self {
            tasks: &ComTaskStore,
            standard_task: standard_task_name(),
            elevated_task: ELEVATED_TASK_NAME,
            user_id: standard_task_user_id(),
            run_subkey: RUN_SUBKEY,
            startup_vbs: startup_vbs_path().ok(),
            legacy_elevated_vbs: legacy_elevated_vbs_path(),
        }
    }
}

/// Outcome of installing (or migrating) the standard Scheduled Task.
#[derive(Debug, PartialEq, Eq)]
struct StandardInstallOutcome {
    /// False when the elevated agent already serves this instance: a second
    /// agent would only compete with it for the pipe.
    registered: bool,
    removed_run_key: bool,
    removed_startup_vbs: bool,
}

/// Registers the task first and then removes the older launchers, so a failure
/// in between leaves the previous autostart working.
fn install_standard_in(
    env: &StandardAutostartEnv<'_>,
    vinkw: &Path,
    port: u16,
) -> Result<StandardInstallOutcome> {
    let elevated_serves = env
        .tasks
        .query_xml(env.elevated_task)
        .is_some_and(|xml| task_serves(&xml, port));
    if !elevated_serves {
        if !vinkw.is_file() {
            bail!(
                "{} is missing; reinstall vink so the windowless launcher sits next to vink.exe.",
                vinkw.display()
            );
        }
        let xml = standard_task_xml(&env.user_id, vinkw, &standard_agent_args(port));
        env.tasks.register_xml(&env.standard_task, &xml)?;
    }
    let (removed_run_key, removed_startup_vbs) = remove_old_launchers(env);
    Ok(StandardInstallOutcome {
        registered: !elevated_serves,
        removed_run_key,
        removed_startup_vbs,
    })
}

/// Removes what started the agent in older versions. Says whether the Run
/// value and the Startup-folder script were there.
fn remove_old_launchers(env: &StandardAutostartEnv<'_>) -> (bool, bool) {
    remove_file_if_exists(env.legacy_elevated_vbs.as_deref());
    (
        delete_user_value(env.run_subkey, RUN_VALUE),
        remove_file_if_exists(env.startup_vbs.as_deref()),
    )
}

/// Whether a task starts an agent for this instance. A task turned off in
/// Task Scheduler stays registered but starts nothing.
fn task_serves(xml: &str, port: u16) -> bool {
    !task_is_disabled(xml) && task_port(xml).unwrap_or(crate::protocol::DEFAULT_PORT) == port
}

/// The trigger and the task itself can each be turned off.
fn task_is_disabled(xml: &str) -> bool {
    xml.contains("<Enabled>false</Enabled>")
}

fn starts_with_startup_programs_in(env: &StandardAutostartEnv<'_>, port: u16) -> bool {
    let has_old_launcher = read_user_string(env.run_subkey, RUN_VALUE).is_some()
        || env.startup_vbs.as_deref().is_some_and(Path::exists);
    has_old_launcher
        && ![env.elevated_task, &env.standard_task].iter().any(|name| {
            env.tasks
                .query_xml(name)
                .is_some_and(|xml| task_serves(&xml, port))
        })
}

fn remove_file_if_exists(path: Option<&Path>) -> bool {
    path.filter(|p| p.exists())
        .is_some_and(|p| fs::remove_file(p).is_ok())
}

/// The command older versions left under the Run key, when it is still there.
pub fn startup_run_command() -> Option<String> {
    read_user_string(RUN_SUBKEY, RUN_VALUE)
}

/// What the standard Scheduled Task does, read in one go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandardTask {
    /// The vink.exe it starts (vinkw.exe starts the vink.exe next to it).
    pub target: Option<PathBuf>,
    pub port: Option<u16>,
    pub enabled: bool,
}

impl StandardTask {
    fn from_xml(xml: &str) -> Self {
        Self {
            target: task_command_target(xml),
            port: task_port(xml),
            enabled: !task_is_disabled(xml),
        }
    }
}

/// The standard agent's Scheduled Task, when it is registered.
pub fn standard_task() -> Option<StandardTask> {
    ComTaskStore
        .query_xml(&standard_task_name())
        .map(|xml| StandardTask::from_xml(&xml))
}

/// Whether Explorer starts the agent of this instance along with the user's
/// startup programs, so skipping them would leave the session without it.
/// True only for an autostart from an older version that was never renewed.
pub fn starts_with_the_startup_programs(port: u16) -> bool {
    starts_with_startup_programs_in(&StandardAutostartEnv::live(), port)
}

/// Startup-folder VBScript launcher used up to 0.1.0-alpha.9. Windows is
/// turning VBScript off.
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

fn xml_unescape(s: &str) -> String {
    s.replace("&apos;", "'")
        .replace("&quot;", "\"")
        .replace("&gt;", ">")
        .replace("&lt;", "<")
        .replace("&amp;", "&")
}

fn xml_tag_value(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(xml_unescape(xml[start..end].trim()))
}

/// The `vink.exe` a Scheduled Task XML starts (`vinkw.exe` runs the `vink.exe`
/// next to it).
fn task_command_target(xml: &str) -> Option<PathBuf> {
    let cmd = xml_tag_value(xml, "Command")?;
    let trimmed = cmd.trim().trim_matches('"');
    if trimmed.is_empty() {
        return None;
    }
    Some(PathBuf::from(trimmed).with_file_name("vink.exe"))
}

fn query_elevated_task_xml() -> Option<String> {
    ComTaskStore.query_xml(ELEVATED_TASK_NAME)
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

/// Task Scheduler XML for the standard (non-elevated) agent.
///
/// Windows lets a standard user register a logon trigger only for their own
/// account, so both the trigger and the principal name it ([MS-TSCH]
/// 3.2.5.4.2). The task is not hidden: the user should find it in Task
/// Scheduler, and a hidden one looks like malware. Priority 5 is normal; the
/// default, 7, would also slow down every app the agent launches.
fn standard_task_xml(user_id: &str, command: &Path, arguments: &str) -> String {
    build_task_xml(
        "Starts vink-agent inside Windows Child Sessions (exits immediately in main console session).",
        user_id,
        "LeastPrivilege",
        false,
        5,
        command,
        arguments,
    )
}

fn task_xml(user_id: &str, command: &Path, arguments: &str) -> String {
    build_task_xml(
        "Starts vink-agent elevated inside Windows Child Sessions (exits immediately in main console session).",
        user_id,
        "HighestAvailable",
        true,
        7,
        command,
        arguments,
    )
}

fn build_task_xml(
    description: &str,
    user_id: &str,
    run_level: &str,
    hidden: bool,
    priority: u8,
    command: &Path,
    arguments: &str,
) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\n\
<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\r\n\
  <RegistrationInfo>\r\n\
    <Description>{description}</Description>\r\n\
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
      <RunLevel>{run_level}</RunLevel>\r\n\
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
    <Hidden>{hidden}</Hidden>\r\n\
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\r\n\
    <Priority>{priority}</Priority>\r\n\
  </Settings>\r\n\
  <Actions Context=\"Author\">\r\n\
    <Exec>\r\n\
      <Command>{command}</Command>\r\n\
      <Arguments>{arguments}</Arguments>\r\n\
    </Exec>\r\n\
  </Actions>\r\n\
</Task>\r\n",
        description = xml_escape(description),
        user = xml_escape(user_id),
        command = xml_escape(&command.display().to_string()),
        arguments = xml_escape(arguments),
    )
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
    let dest_dir = elevated_install_dir();
    // The allow list in this folder is kept: `vink allow` manages it.
    copy_to_elevated_dir(&src_dir, &dest_dir)?;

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

    // The elevated agent replaces the standard one.
    let env = StandardAutostartEnv::live();
    if let Err(e) = env.tasks.delete(&env.standard_task) {
        eprintln!("Warning: the standard agent still starts too: {e:#}");
    }
    remove_old_launchers(&env);
    Ok(())
}

/// What `vink autostart install --elevated` needs to register the elevated
/// agent again without losing anything: the instance and the flags in the
/// task. The allow list stays where it is; `apps` says which apps changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ElevatedSettings {
    pub port: u16,
    pub allow_exec: bool,
    pub admin_clients_only: bool,
    pub apps: Vec<crate::allow::Entry>,
}

impl ElevatedSettings {
    /// The command to run; it asks Windows for administrator approval.
    pub fn command(&self) -> String {
        let mut cmd = String::from("vink autostart install --elevated");
        if self.port != crate::protocol::DEFAULT_PORT {
            cmd.push_str(&format!(" --port {}", self.port));
        }
        if self.allow_exec {
            cmd.push_str(" --allow-exec");
        }
        if self.admin_clients_only {
            cmd.push_str(" --admin-clients-only");
        }
        cmd
    }

    /// `vink allow add ...` for the apps that changed since they were allowed.
    pub fn reallow_command(&self) -> Option<String> {
        crate::allow::reallow_command(&self.apps)
    }
}

fn task_port(xml: &str) -> Option<u16> {
    let rest = &xml[xml.find("--port ")? + "--port ".len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Reads the current elevated setup from the Scheduled Task and the allow
/// list, naming each allowed app by the profile that launches it.
pub fn current_elevated_settings() -> Option<ElevatedSettings> {
    let xml = query_elevated_task_xml()?;
    let apps = crate::allow::entries();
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
    if let Some(cmd) = settings.reallow_command() {
        hint.push_str(&format!(
            "\nSome allowed apps changed since an administrator allowed them. Allow their current version with:\n    {cmd}"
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
    pub allow_exec: bool,
    pub admin_clients_only: bool,
}

fn report_old_launchers(run_key: bool, startup_vbs: bool) {
    if run_key {
        println!("Removed the older autostart: HKCU\\{RUN_SUBKEY}\\{RUN_VALUE}");
    }
    if startup_vbs {
        println!("Removed the old Startup-folder launcher (vink-child-agent.vbs)");
    }
}

pub fn handle_autostart(action: AutostartAction, opts: AutostartOptions, port: u16) -> Result<()> {
    let elevated_only = opts.allow_exec || opts.admin_clients_only;
    if elevated_only && !(opts.elevated && matches!(action, AutostartAction::Install)) {
        bail!(
            "--allow-exec and --admin-clients-only only apply to `vink autostart install --elevated`."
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
                if !opts.admin_clients_only && crate::policy::load_allowlist().apps.is_empty() {
                    println!(
                        "Next, choose the apps it may launch: `vink allow add <profile or exe>` (Windows asks for administrator approval)."
                    );
                }
            } else {
                let env = StandardAutostartEnv::live();
                let vinkw = std::env::current_exe()
                    .context("Could not locate vink.exe")?
                    .with_file_name("vinkw.exe");
                let outcome = install_standard_in(&env, &vinkw, port)?;
                if outcome.registered {
                    println!(
                        "Installed standard (non-elevated) Child Session autostart task ('{}'):\n  {} {}\n(Exits immediately in your main console session. For apps that need administrator rights: `vink autostart install --elevated`, then `vink allow add <profile or exe>`. Windows asks for approval.)",
                        env.standard_task,
                        vinkw.display(),
                        standard_agent_args(port),
                    );
                } else {
                    println!(
                        "The elevated agent already starts in the Child Session, so the standard one was not installed. To use the standard agent instead, run `vink autostart remove` (Windows asks for administrator approval) and then `vink autostart install`."
                    );
                }
                report_old_launchers(outcome.removed_run_key, outcome.removed_startup_vbs);
            }
        }
        AutostartAction::Remove => {
            let env = StandardAutostartEnv::live();
            // Before the task, so a Task Scheduler failure does not leave them.
            let (run_key, startup_vbs) = remove_old_launchers(&env);
            report_old_launchers(run_key, startup_vbs);
            let mut removed = run_key || startup_vbs;
            if env.tasks.delete(&env.standard_task)? {
                println!("Removed standard Scheduled Task: {}", env.standard_task);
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
            if !removed {
                println!("No autostart launcher or Scheduled Task was installed.");
            }
        }
        AutostartAction::Status => {
            let standard = standard_task();
            let task_installed = is_elevated_task_installed();
            crate::cli::output::print(&serde_json::json!({
                    "standard_task_installed": standard.is_some(),
                    "standard_task_name": standard_task_name(),
                    "standard_task_enabled": standard.as_ref().map(|t| t.enabled),
                    "standard_task_exe": standard.as_ref().and_then(|t| t.target.as_ref()).map(|p| p.display().to_string()),
                    "standard_task_port": standard.as_ref().and_then(|t| t.port),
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
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use super::*;

    #[derive(Default)]
    struct FakeTaskStore {
        tasks: RefCell<BTreeMap<String, String>>,
    }

    impl FakeTaskStore {
        fn insert(&self, name: &str, xml: &str) {
            self.tasks
                .borrow_mut()
                .insert(name.to_string(), xml.to_string());
        }

        fn contains(&self, name: &str) -> bool {
            self.tasks.borrow().contains_key(name)
        }
    }

    impl TaskStore for FakeTaskStore {
        fn query_xml(&self, name: &str) -> Option<String> {
            self.tasks.borrow().get(name).cloned()
        }

        fn register_xml(&self, name: &str, xml: &str) -> Result<()> {
            self.tasks
                .borrow_mut()
                .insert(name.to_string(), xml.to_string());
            Ok(())
        }

        fn delete(&self, name: &str) -> Result<bool> {
            Ok(self.tasks.borrow_mut().remove(name).is_some())
        }
    }

    /// Task Scheduler blocked by a policy.
    struct RefusingTaskStore;

    impl TaskStore for RefusingTaskStore {
        fn query_xml(&self, _: &str) -> Option<String> {
            None
        }

        fn register_xml(&self, _: &str, _: &str) -> Result<()> {
            bail!("denied")
        }

        fn delete(&self, _: &str) -> Result<bool> {
            bail!("denied")
        }
    }

    /// Removes a throwaway HKCU subkey when dropped.
    struct TempRegKey(String);

    impl Drop for TempRegKey {
        fn drop(&mut self) {
            let k = wide(&self.0);
            unsafe {
                let _ = windows::Win32::System::Registry::RegDeleteTreeW(
                    windows::Win32::System::Registry::HKEY_CURRENT_USER,
                    windows::core::PCWSTR(k.as_ptr()),
                );
            }
        }
    }

    /// Removes a throwaway temp folder when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("vink-autostart-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn user_registry_values_round_trip() {
        let key = TempRegKey(format!(r"Software\vink-test-{}", std::process::id()));
        assert_eq!(read_user_string(&key.0, "v"), None);
        write_user_string(&key.0, "v", "hello wörld").unwrap();
        assert_eq!(
            read_user_string(&key.0, "v").as_deref(),
            Some("hello wörld")
        );
        assert!(delete_user_value(&key.0, "v"));
        assert!(!delete_user_value(&key.0, "v"));
        assert_eq!(read_user_string(&key.0, "v"), None);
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
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
    }

    #[test]
    fn standard_task_xml_is_least_privilege_visible_and_scoped_to_user() {
        let xml = standard_task_xml(
            "S-1-5-21-100-200-300-1001",
            Path::new(r"C:\Users\a & b\vink\vinkw.exe"),
            &standard_agent_args(47299),
        );
        assert!(xml.contains("<LogonTrigger>"));
        assert!(xml.contains("<UserId>S-1-5-21-100-200-300-1001</UserId>"));
        assert!(xml.contains("<LogonType>InteractiveToken</LogonType>"));
        assert!(xml.contains("<RunLevel>LeastPrivilege</RunLevel>"));
        assert!(xml.contains("<Hidden>false</Hidden>"));
        assert!(xml.contains("<Priority>5</Priority>"));
        assert!(xml.contains("<MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>"));
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(xml.contains(r"<Command>C:\Users\a &amp; b\vink\vinkw.exe</Command>"));
        assert_eq!(
            task_command_target(&xml),
            Some(PathBuf::from(r"C:\Users\a & b\vink\vink.exe"))
        );
        assert_eq!(task_port(&xml), Some(47299));
    }

    #[test]
    fn standard_task_name_is_per_user_and_distinct_from_elevated() {
        let name = standard_task_name();
        assert!(name.starts_with(STANDARD_TASK_PREFIX));
        assert_ne!(name, ELEVATED_TASK_NAME);
    }

    /// Task Scheduler, Run key and launcher files that belong to one test.
    struct Sandbox {
        dir: TempDir,
        run: TempRegKey,
        tasks: FakeTaskStore,
    }

    impl Sandbox {
        fn new(tag: &str) -> Self {
            let dir = TempDir::new(tag);
            fs::write(dir.0.join("vinkw.exe"), b"").unwrap();
            Self {
                dir,
                run: TempRegKey(format!(r"Software\vink-test-{}-{tag}", std::process::id())),
                tasks: FakeTaskStore::default(),
            }
        }

        fn env(&self) -> StandardAutostartEnv<'_> {
            StandardAutostartEnv {
                tasks: &self.tasks,
                standard_task: "vink-child-agent-S-1-5-21-test".into(),
                elevated_task: ELEVATED_TASK_NAME,
                user_id: "S-1-5-21-test".into(),
                run_subkey: &self.run.0,
                startup_vbs: Some(self.dir.0.join("startup.vbs")),
                legacy_elevated_vbs: Some(self.dir.0.join("elevated.vbs")),
            }
        }

        fn vinkw(&self) -> PathBuf {
            self.dir.0.join("vinkw.exe")
        }

        fn add_run_value(&self) {
            write_user_string(&self.run.0, RUN_VALUE, r#""C:\old\vinkw.exe" agent"#).unwrap();
        }

        fn add_elevated_task(&self, port: u16) {
            let xml = task_xml(
                r"PC\alice",
                Path::new(r"C:\Program Files\vink\vinkw.exe"),
                &elevated_agent_args(port, &AutostartOptions::default()),
            );
            self.tasks.insert(ELEVATED_TASK_NAME, &xml);
        }
    }

    #[test]
    fn install_moves_an_older_autostart_to_the_task() {
        let sandbox = Sandbox::new("migrate");
        let env = sandbox.env();
        sandbox.add_run_value();
        // Not vink's: it has to survive.
        write_user_string(&sandbox.run.0, "other-app", "other.exe").unwrap();
        fs::write(env.startup_vbs.as_ref().unwrap(), b"' old").unwrap();
        fs::write(env.legacy_elevated_vbs.as_ref().unwrap(), b"' old").unwrap();
        // Explorer starts the agent, so the host must not skip Run.
        assert!(starts_with_startup_programs_in(&env, 47291));

        let outcome = install_standard_in(&env, &sandbox.vinkw(), 47291).unwrap();
        assert_eq!(
            outcome,
            StandardInstallOutcome {
                registered: true,
                removed_run_key: true,
                removed_startup_vbs: true,
            }
        );
        assert!(sandbox.tasks.contains(&env.standard_task));
        assert_eq!(read_user_string(&sandbox.run.0, RUN_VALUE), None);
        assert_eq!(
            read_user_string(&sandbox.run.0, "other-app").as_deref(),
            Some("other.exe")
        );
        assert!(!env.startup_vbs.as_ref().unwrap().exists());
        assert!(!env.legacy_elevated_vbs.as_ref().unwrap().exists());
        assert!(!starts_with_startup_programs_in(&env, 47291));
    }

    #[test]
    fn a_failed_install_keeps_the_older_autostart() {
        let sandbox = Sandbox::new("failed");
        let mut env = sandbox.env();
        sandbox.add_run_value();
        env.tasks = &RefusingTaskStore;
        assert!(install_standard_in(&env, &sandbox.vinkw(), 47291).is_err());
        assert!(read_user_string(&sandbox.run.0, RUN_VALUE).is_some());
        assert!(starts_with_startup_programs_in(&env, 47291));
    }

    #[test]
    fn install_leaves_an_instance_to_its_elevated_agent() {
        let sandbox = Sandbox::new("elevated");
        let env = sandbox.env();
        sandbox.add_elevated_task(47291);
        sandbox.add_run_value();

        // `vink init` runs this too, so it must not be an error.
        let outcome = install_standard_in(&env, &sandbox.vinkw(), 47291).unwrap();
        assert!(!outcome.registered && outcome.removed_run_key);
        assert!(!sandbox.tasks.contains(&env.standard_task));

        // Another instance has no agent yet.
        let outcome = install_standard_in(&env, &sandbox.vinkw(), 47300).unwrap();
        assert!(outcome.registered);
    }

    #[test]
    fn startup_programs_are_skipped_only_when_a_task_starts_this_agent() {
        let sandbox = Sandbox::new("decision");
        let env = sandbox.env();
        // No autostart at all: nothing would be lost.
        assert!(!starts_with_startup_programs_in(&env, 47291));
        sandbox.add_run_value();
        sandbox.add_elevated_task(47291);
        assert!(!starts_with_startup_programs_in(&env, 47291));
        // The task starts the agent of another instance.
        assert!(starts_with_startup_programs_in(&env, 47300));
        // Turned off in Task Scheduler.
        let xml = sandbox.tasks.query_xml(ELEVATED_TASK_NAME).unwrap();
        let (head, settings) = xml.split_once("<Settings>").unwrap();
        let settings = settings.replace("<Enabled>true", "<Enabled>false");
        sandbox
            .tasks
            .insert(ELEVATED_TASK_NAME, &format!("{head}<Settings>{settings}"));
        assert!(starts_with_startup_programs_in(&env, 47291));
    }

    #[test]
    fn reads_the_standard_task_back() {
        let xml = standard_task_xml(
            "S-1-5-21-test",
            Path::new(r"C:\vink\vinkw.exe"),
            &standard_agent_args(47299),
        );
        assert_eq!(
            StandardTask::from_xml(&xml),
            StandardTask {
                target: Some(PathBuf::from(r"C:\vink\vink.exe")),
                port: Some(47299),
                enabled: true,
            }
        );
    }

    #[test]
    fn task_scheduler_accepts_the_standard_task() {
        // Windows checks the definition and registers nothing.
        const TASK_VALIDATE_ONLY: i32 = 1;
        let name = format!("vink-test-{}", std::process::id());
        let user = crate::transport::current_user_sid_string().unwrap();
        let xml = standard_task_xml(
            &user,
            Path::new(r"C:\a & b\vinkw.exe"),
            &standard_agent_args(47291),
        );
        ComTaskStore::register(&name, &xml, TASK_VALIDATE_ONLY, None).unwrap();
        let broken = xml.replace("LeastPrivilege", "NoSuchLevel");
        assert!(ComTaskStore::register(&name, &broken, TASK_VALIDATE_ONLY, None).is_err());
        assert_eq!(ComTaskStore.query_xml(&name), None);
    }

    #[test]
    fn com_task_store_reads_nonexistent_task_as_none() {
        // Read-only sanity check against the live Task Scheduler COM API.
        assert_eq!(
            ComTaskStore.query_xml("vink-nonexistent-task-check-0000"),
            None
        );
    }

    #[test]
    fn reinstall_command_keeps_every_setting() {
        let app = |profile: Option<&str>, path: &str, changed| crate::allow::Entry {
            path: path.into(),
            profile: profile.map(Into::into),
            instance: None,
            args: Vec::new(),
            working_dir: None,
            sha256: String::new(),
            changed,
        };
        let settings = ElevatedSettings {
            port: 47292,
            allow_exec: true,
            admin_clients_only: false,
            apps: vec![
                app(Some("fl27"), r"C:\Games\FL\FL 2027 start.exe", false),
                app(None, r"C:\Tools\tool.exe", true),
            ],
        };
        assert_eq!(
            settings.command(),
            "vink autostart install --elevated --port 47292 --allow-exec"
        );
        assert_eq!(
            settings.reallow_command().unwrap(),
            r#"vink allow add "C:\Tools\tool.exe""#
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
    }

    #[test]
    fn escapes_and_unescapes_xml_special_characters() {
        let raw = r#"a&b<c>"d'"#;
        let escaped = xml_escape(raw);
        assert_eq!(escaped, "a&amp;b&lt;c&gt;&quot;d&apos;");
        assert_eq!(xml_unescape(&escaped), raw);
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
