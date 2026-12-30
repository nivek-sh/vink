use anyhow::{Context, Result, bail};
use serde::Serialize;
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIDevice, IDXGIFactory1};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{
    GetTokenInformation, LookupAccountNameW, PSID, SID_NAME_USE, TOKEN_ELEVATION, TOKEN_QUERY,
    TokenElevation,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE,
    REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTS_CURRENT_SERVER_HANDLE, WTS_INFO_CLASS, WTS_SESSION_INFOW, WTSActive,
    WTSConnectState, WTSDisconnected, WTSDomainName, WTSEnableChildSessions, WTSEnumerateSessionsW,
    WTSFreeMemory, WTSGetActiveConsoleSessionId, WTSGetChildSessionId, WTSINFOW,
    WTSIsChildSessionsEnabled, WTSLogoffSession, WTSQuerySessionInformationW, WTSSessionInfo,
    WTSUserName,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, OpenProcessToken};
use windows::core::{BOOL, Interface, PCWSTR, PWSTR, w};

const TS_POLICY_SUBKEY: PCWSTR = w!(r"SOFTWARE\Policies\Microsoft\Windows NT\Terminal Services");
const WINSTATIONS_SUBKEY: PCWSTR =
    w!(r"SYSTEM\CurrentControlSet\Control\Terminal Server\WinStations");

#[derive(Debug, Clone, Serialize)]
pub struct SystemStatus {
    pub current_pid: u32,
    pub current_session_id: u32,
    pub active_console_session_id: u32,
    pub child_sessions_enabled: Option<bool>,
    pub active_child_session_id: Option<u32>,
    pub rdp_hw_graphics_policy: Option<u32>,
    pub rdp_wddm_driver_policy: Option<u32>,
    pub dwm_frame_interval_ms: Option<u32>,
    pub gpu_adapters: Vec<String>,
}

pub fn current_session_id() -> u32 {
    unsafe {
        let pid = GetCurrentProcessId();
        let mut session_id = 0u32;
        if ProcessIdToSessionId(pid, &mut session_id).is_ok() {
            session_id
        } else {
            u32::MAX
        }
    }
}

pub fn active_console_session_id() -> u32 {
    unsafe { WTSGetActiveConsoleSessionId() }
}

pub fn child_session_id() -> Option<u32> {
    unsafe {
        let mut sid = u32::MAX;
        if WTSGetChildSessionId(&mut sid).as_bool() && sid != u32::MAX {
            Some(sid)
        } else {
            None
        }
    }
}

/// Find non-console Active/Disconnected sessions belonging to the current Windows user
/// (covers disconnected Child Sessions left behind after `vink host` closed).
pub fn find_user_child_sessions() -> Vec<u32> {
    let mut sessions = Vec::new();
    let console_sid = active_console_session_id();
    let cur_sid = current_session_id();
    // Compare accounts by SID: a user name alone matches a local and a domain
    // account with the same name.
    let Ok(me) = crate::transport::current_user_sid_string() else {
        return sessions;
    };

    if let Some(csid) = child_session_id()
        && csid != 0
        && csid != console_sid
        && csid != cur_sid
    {
        sessions.push(csid);
    }

    unsafe {
        let mut p_info: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
        let mut count = 0u32;
        if WTSEnumerateSessionsW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            0,
            1,
            &mut p_info,
            &mut count,
        )
        .is_ok()
            && !p_info.is_null()
        {
            let slice = std::slice::from_raw_parts(p_info, count as usize);
            for info in slice {
                let sid = info.SessionId;
                if sid == 0 || sid == console_sid || sid == cur_sid || sessions.contains(&sid) {
                    continue;
                }
                if info.State != WTSActive && info.State != WTSDisconnected {
                    continue;
                }
                if session_account_sid(sid).as_deref() == Some(me.as_str()) {
                    sessions.push(sid);
                }
            }
            WTSFreeMemory(p_info.cast());
        }
    }

    sessions
}

fn session_info_string(session: u32, class: WTS_INFO_CLASS) -> Option<String> {
    unsafe {
        let mut buf = PWSTR::null();
        let mut bytes = 0u32;
        WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            session,
            class,
            &mut buf,
            &mut bytes,
        )
        .ok()?;
        if buf.is_null() {
            return None;
        }
        let s = buf.to_string().unwrap_or_default();
        WTSFreeMemory(buf.0.cast());
        Some(s)
    }
}

/// Whether `session` is disconnected: its windows keep running, but Windows
/// refuses input there until a client connects again. `None` when Windows
/// does not say.
pub fn session_disconnected(session: u32) -> Option<bool> {
    unsafe {
        let mut buf = PWSTR::null();
        let mut bytes = 0u32;
        WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            session,
            WTSConnectState,
            &mut buf,
            &mut bytes,
        )
        .ok()?;
        if buf.is_null() {
            return None;
        }
        let state = (bytes as usize >= std::mem::size_of::<i32>()).then(|| *buf.0.cast::<i32>());
        WTSFreeMemory(buf.0.cast());
        state.map(|s| s == WTSDisconnected.0)
    }
}

/// When a client last connected to `session`, as a Windows file time. It
/// changes each time the session is connected again.
pub fn session_connect_time(session: u32) -> Option<i64> {
    unsafe {
        let mut buf = PWSTR::null();
        let mut bytes = 0u32;
        WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            session,
            WTSSessionInfo,
            &mut buf,
            &mut bytes,
        )
        .ok()?;
        if buf.is_null() {
            return None;
        }
        let time = (bytes as usize >= std::mem::size_of::<WTSINFOW>())
            .then(|| (*buf.0.cast::<WTSINFOW>()).ConnectTime);
        WTSFreeMemory(buf.0.cast());
        time
    }
}

/// String SID of the account logged on to `session`, or `None` when nobody is.
fn session_account_sid(session: u32) -> Option<String> {
    let user = session_info_string(session, WTSUserName).filter(|u| !u.is_empty())?;
    let domain = session_info_string(session, WTSDomainName).unwrap_or_default();
    account_sid_string(&domain, &user)
}

/// String SID of `domain\user`, or of `user` alone when `domain` is empty.
pub(crate) fn account_sid_string(domain: &str, user: &str) -> Option<String> {
    let name: Vec<u16> = if domain.is_empty() {
        user.to_string()
    } else {
        format!("{domain}\\{user}")
    }
    .encode_utf16()
    .chain(Some(0))
    .collect();
    unsafe {
        let mut sid_len = 0u32;
        let mut dom_len = 0u32;
        let mut use_ = SID_NAME_USE::default();
        let _ = LookupAccountNameW(
            PCWSTR::null(),
            PCWSTR(name.as_ptr()),
            None,
            &mut sid_len,
            None,
            &mut dom_len,
            &mut use_,
        );
        if sid_len == 0 {
            return None;
        }
        let mut sid = vec![0u8; sid_len as usize];
        let mut dom = vec![0u16; dom_len.max(1) as usize];
        LookupAccountNameW(
            PCWSTR::null(),
            PCWSTR(name.as_ptr()),
            Some(PSID(sid.as_mut_ptr().cast())),
            &mut sid_len,
            Some(PWSTR(dom.as_mut_ptr())),
            &mut dom_len,
            &mut use_,
        )
        .ok()?;
        let mut out = PWSTR::null();
        ConvertSidToStringSidW(PSID(sid.as_mut_ptr().cast()), &mut out).ok()?;
        let s = out.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(out.0.cast())));
        s
    }
}

/// Safely log off an isolated Child Session. Refuses to ever log off session 0,
/// the active console session, or the caller's current session.
pub fn logoff_child_session_safe(session_id: u32) -> Result<()> {
    let console_sid = active_console_session_id();
    let cur_sid = current_session_id();
    if session_id == 0 || session_id == console_sid || session_id == cur_sid {
        bail!(
            "Safety guard refused to log off protected session {session_id} (console={console_sid}, current={cur_sid})"
        );
    }
    unsafe {
        WTSLogoffSession(Some(WTS_CURRENT_SERVER_HANDLE), session_id, true)
            .with_context(|| format!("WTSLogoffSession({session_id}) failed"))?;
    }
    Ok(())
}

pub fn is_child_sessions_enabled() -> Option<bool> {
    unsafe {
        let mut enabled = BOOL(0);
        if WTSIsChildSessionsEnabled(&mut enabled).as_bool() {
            Some(enabled.as_bool())
        } else {
            None
        }
    }
}

pub fn is_current_process_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

/// One DXGI adapter, as `vink status` and `vink doctor` show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuAdapter {
    pub name: String,
    pub vram_mb: u64,
    /// `software`, `display+render` or `render-only`.
    pub role: &'static str,
    /// The user-mode driver version Windows reports, as `a.b.c.d`.
    pub driver: Option<String>,
}

impl GpuAdapter {
    /// Name, VRAM and role: the form `gpu_adapters` in `vink status` uses.
    pub fn label(&self) -> String {
        format!("{} ({} MB VRAM, {})", self.name, self.vram_mb, self.role)
    }

    /// [`label`](Self::label) with the driver version, when Windows gives one.
    pub fn label_with_driver(&self) -> String {
        match &self.driver {
            Some(d) => format!(
                "{} ({} MB VRAM, {}, driver {d})",
                self.name, self.vram_mb, self.role
            ),
            None => self.label(),
        }
    }

    pub fn is_software(&self) -> bool {
        self.role == "software"
    }
}

/// A driver version from `IDXGIAdapter::CheckInterfaceSupport`: four 16-bit
/// parts, most significant first, as Device Manager shows it.
pub fn format_driver_version(raw: i64) -> String {
    let v = raw as u64;
    format!(
        "{}.{}.{}.{}",
        (v >> 48) & 0xFFFF,
        (v >> 32) & 0xFFFF,
        (v >> 16) & 0xFFFF,
        v & 0xFFFF
    )
}

/// Whether the adapters an agent lists, by their labels, are all software.
pub fn only_software(labels: &[serde_json::Value]) -> bool {
    !labels.is_empty()
        && labels
            .iter()
            .all(|l| l.as_str().is_some_and(|l| l.ends_with("software)")))
}

/// Whether this session has a graphics card.
pub fn has_gpu() -> bool {
    gpu_adapters().iter().any(|a| !a.is_software())
}

pub fn enumerate_gpu_adapters() -> Vec<String> {
    gpu_adapters().iter().map(GpuAdapter::label).collect()
}

pub fn gpu_adapters() -> Vec<GpuAdapter> {
    let mut adapters = Vec::new();
    let mut seen_luids = Vec::new();
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return adapters;
        };
        let mut idx = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(idx) {
            if let Ok(desc) = adapter.GetDesc1() {
                let luid = (desc.AdapterLuid.HighPart, desc.AdapterLuid.LowPart);
                let has_output = adapter.EnumOutputs(0).is_ok();
                let len = desc
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.Description.len());
                let name = String::from_utf16_lossy(&desc.Description[..len]);
                let vram_mb = (desc.DedicatedVideoMemory / (1024 * 1024)) as u64;

                // In RDP WDDM sessions, DXGI exposes both the WDDM indirect display adapter
                // backed by the physical GPU (with an output) and the raw PCI adapter.
                // Tag each entry clearly instead of looking like an unexplained duplicate.
                let role = if (desc.Flags & 2) != 0 {
                    "software"
                } else if has_output {
                    "display+render"
                } else if seen_luids.contains(&luid) {
                    idx += 1;
                    continue;
                } else {
                    "render-only"
                };
                seen_luids.push(luid);
                // Answers for IDXGIDevice with the user-mode driver version.
                let driver = adapter
                    .CheckInterfaceSupport(&IDXGIDevice::IID)
                    .ok()
                    .filter(|&v| v != 0)
                    .map(format_driver_version);
                adapters.push(GpuAdapter {
                    name,
                    vram_mb,
                    role,
                    driver,
                });
            }
            idx += 1;
        }
    }
    adapters
}

pub(crate) fn read_hklm_dword(subkey: PCWSTR, value_name: PCWSTR) -> Option<u32> {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey, Some(0), KEY_READ, &mut hkey) != ERROR_SUCCESS
        {
            return None;
        }
        let mut val_type = REG_VALUE_TYPE::default();
        let mut data = 0u32;
        let mut data_size = std::mem::size_of::<u32>() as u32;
        let res = RegQueryValueExW(
            hkey,
            value_name,
            None,
            Some(&mut val_type),
            Some((&mut data as *mut u32).cast::<u8>()),
            Some(&mut data_size),
        );
        let _ = RegCloseKey(hkey);
        if res == ERROR_SUCCESS && val_type == REG_DWORD {
            Some(data)
        } else {
            None
        }
    }
}

fn write_hklm_dword(subkey: PCWSTR, value_name: PCWSTR, value: u32) -> Result<()> {
    unsafe {
        let mut hkey = HKEY::default();
        let err = RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            subkey,
            Some(0),
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        );
        if err != ERROR_SUCCESS {
            bail!(
                "Failed to open/create HKLM registry key (Win32 error {}). Run this command in an elevated Administrator terminal.",
                err.0
            );
        }
        let bytes = value.to_le_bytes();
        let set_err = RegSetValueExW(hkey, value_name, Some(0), REG_DWORD, Some(&bytes));
        let _ = RegCloseKey(hkey);
        if set_err != ERROR_SUCCESS {
            bail!(
                "Failed to write registry DWORD value (Win32 error {}). Run as Administrator.",
                set_err.0
            );
        }
        Ok(())
    }
}

pub fn query_system_status() -> SystemStatus {
    SystemStatus {
        current_pid: unsafe { GetCurrentProcessId() },
        current_session_id: current_session_id(),
        active_console_session_id: active_console_session_id(),
        child_sessions_enabled: is_child_sessions_enabled(),
        active_child_session_id: child_session_id(),
        rdp_hw_graphics_policy: read_hklm_dword(TS_POLICY_SUBKEY, w!("bEnumerateHWBeforeSW")),
        rdp_wddm_driver_policy: read_hklm_dword(TS_POLICY_SUBKEY, w!("fEnableWddmDriver")),
        dwm_frame_interval_ms: dwm_frame_interval_ms(),
        gpu_adapters: enumerate_gpu_adapters(),
    }
}

/// DWMFRAMEINTERVAL for remote sessions, if set. Unset, Windows caps them
/// at about 30 FPS.
pub fn dwm_frame_interval_ms() -> Option<u32> {
    read_hklm_dword(WINSTATIONS_SUBKEY, w!("DWMFRAMEINTERVAL"))
}

/// Frame interval `vink init` sets: 15 ms (about 60 FPS) unless one is
/// already set, or the one asked for. 0 keeps Windows' default.
pub const INIT_FRAME_INTERVAL_MS: u32 = 15;

pub fn init_frame_interval(requested: Option<u32>, current: Option<u32>) -> Option<u32> {
    requested
        .or_else(|| current.is_none().then_some(INIT_FRAME_INTERVAL_MS))
        .filter(|&ms| ms > 0)
}

pub fn run_setup(frame_interval_ms: Option<u32>) -> Result<SystemStatus> {
    unsafe {
        let ok = WTSEnableChildSessions(true);
        if !ok.as_bool() {
            let err = windows::core::Error::from_thread();
            bail!(
                "WTSEnableChildSessions(TRUE) failed: {err}. Make sure you run `vink setup` in an Administrator terminal on Windows 10/11 Pro."
            );
        }
    }

    write_hklm_dword(TS_POLICY_SUBKEY, w!("bEnumerateHWBeforeSW"), 1)
        .context("Setting bEnumerateHWBeforeSW (hardware GPU for RDP sessions)")?;
    write_hklm_dword(TS_POLICY_SUBKEY, w!("fEnableWddmDriver"), 1)
        .context("Setting fEnableWddmDriver (WDDM display driver for RDP sessions)")?;

    if let Some(interval_ms) = frame_interval_ms {
        write_hklm_dword(WINSTATIONS_SUBKEY, w!("DWMFRAMEINTERVAL"), interval_ms)
            .context("Setting DWMFRAMEINTERVAL")?;
    }

    Ok(query_system_status())
}

/// Reads a REG_SZ value from HKLM.
pub(crate) fn read_hklm_string(subkey: PCWSTR, value_name: PCWSTR) -> Option<String> {
    use windows::Win32::System::Registry::{RRF_RT_REG_SZ, RegGetValueW};
    let mut buf = vec![0u16; 512];
    let mut size = (buf.len() * 2) as u32;
    let res = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey,
            value_name,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if res != ERROR_SUCCESS {
        return None;
    }
    let len = (size as usize / 2).saturating_sub(1).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// True when the HKLM key exists.
pub(crate) fn hklm_key_exists(subkey: PCWSTR) -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey, Some(0), KEY_READ, &mut hkey) == ERROR_SUCCESS
        {
            let _ = RegCloseKey(hkey);
            true
        } else {
            false
        }
    }
}

/// True when Windows reports a restart is pending (servicing, Windows Update,
/// or queued file renames).
pub fn reboot_pending() -> bool {
    hklm_key_exists(w!(
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootPending"
    )) || hklm_key_exists(w!(
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Auto Update\RebootRequired"
    ))
}

pub fn rdp_gpu_policies() -> (Option<u32>, Option<u32>) {
    (
        read_hklm_dword(TS_POLICY_SUBKEY, w!("bEnumerateHWBeforeSW")),
        read_hklm_dword(TS_POLICY_SUBKEY, w!("fEnableWddmDriver")),
    )
}

#[derive(Debug, Clone, Serialize)]
pub struct WindowsVersion {
    pub product_name: Option<String>,
    pub edition_id: Option<String>,
    pub build: Option<u32>,
}

pub fn windows_version() -> WindowsVersion {
    let key = w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    WindowsVersion {
        product_name: read_hklm_string(key, w!("ProductName")),
        edition_id: read_hklm_string(key, w!("EditionID")),
        build: read_hklm_string(key, w!("CurrentBuildNumber")).and_then(|b| b.trim().parse().ok()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_sid_matches_the_token_and_tells_accounts_apart() {
        let me = crate::transport::current_user_sid_string().unwrap();
        let user = std::env::var("USERNAME").unwrap();
        let domain = std::env::var("USERDOMAIN").unwrap_or_default();
        assert_eq!(
            account_sid_string(&domain, &user).as_deref(),
            Some(me.as_str())
        );
        assert_eq!(
            account_sid_string("NT AUTHORITY", "SYSTEM").as_deref(),
            Some("S-1-5-18")
        );
        assert_eq!(account_sid_string("", "vink-no-such-account-xyz"), None);
    }

    #[test]
    fn driver_versions_read_as_device_manager_shows_them() {
        let raw = (32i64 << 48) | (15 << 16) | 6614;
        assert_eq!(format_driver_version(raw), "32.0.15.6614");
        assert_eq!(format_driver_version(-1), "65535.65535.65535.65535");
    }

    #[test]
    fn adapter_labels_add_the_driver_only_when_known() {
        let mut gpu = GpuAdapter {
            name: "Some GPU".into(),
            vram_mb: 8000,
            role: "display+render",
            driver: None,
        };
        assert_eq!(gpu.label(), "Some GPU (8000 MB VRAM, display+render)");
        assert_eq!(gpu.label_with_driver(), gpu.label());
        gpu.driver = Some("1.2.3.4".into());
        assert_eq!(gpu.label(), "Some GPU (8000 MB VRAM, display+render)");
        assert_eq!(
            gpu.label_with_driver(),
            "Some GPU (8000 MB VRAM, display+render, driver 1.2.3.4)"
        );
        assert!(!gpu.is_software());
    }
}
