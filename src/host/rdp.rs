//! The MsTscAx (Remote Desktop ActiveX) client that connects to the Child Session.

use std::ffi::c_void;

use std::sync::mpsc::{Receiver, Sender, channel};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{E_NOTIMPL, HWND};
use windows::Win32::System::Com::{
    DISPATCH_FLAGS, DISPATCH_METHOD, DISPATCH_PROPERTYGET, DISPATCH_PROPERTYPUT, DISPPARAMS,
    EXCEPINFO, IConnectionPoint, IConnectionPointContainer, IDispatch, IDispatch_Impl,
    IDispatch_Vtbl, ITypeInfo,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Ole::DISPID_PROPERTYPUT;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, GWLP_USERDATA, SetWindowLongPtrW, WS_CHILD, WS_VISIBLE,
};
use windows::core::{
    BOOL, BSTR, GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, PCWSTR, implement, s, w,
};

use super::state::log;
use crate::auth::load_credentials;

/// COM interface `IMsTscNonScriptable` (`{C1E6743A-41C1-4A74-832A-0DD06C1C7A0E}`).
/// First vtable method after IUnknown is `put_ClearTextPassword(BSTR)`.
#[windows_core::interface("C1E6743A-41C1-4A74-832A-0DD06C1C7A0E")]
unsafe trait IMsTscNonScriptable: IUnknown {
    unsafe fn put_clear_text_password(&self, new_val: *const u16) -> HRESULT;
}

/// COM interface `IMsRdpExtendedSettings` (`{302D8188-0052-4807-806A-362B628F9AC5}`).
/// Inherits directly from `IUnknown`.
#[windows_core::interface("302D8188-0052-4807-806A-362B628F9AC5")]
unsafe trait IMsRdpExtendedSettings: IUnknown {
    unsafe fn put_property(
        &self,
        bstr_property_name: *const u16,
        p_value: *const VARIANT,
    ) -> HRESULT;
    unsafe fn get_property(&self, bstr_property_name: *const u16, p_value: *mut VARIANT)
    -> HRESULT;
}

/// What the control tells about its connection (`IMsTscAxEvents`), with the
/// numbers that its type library gives them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RdpEvent {
    Connecting,
    Connected,
    LoginComplete,
    Disconnected {
        reason: i32,
    },
    FatalError {
        code: i32,
    },
    /// The control connects again by itself.
    AutoReconnecting {
        reason: i32,
    },
    AutoReconnected,
    /// Windows shows something about the logon and waits for a person.
    WarningShown,
    LogonError {
        code: i32,
    },
}

impl RdpEvent {
    /// `first` is the event's first argument.
    fn of(id: i32, first: Option<i32>) -> Option<Self> {
        let code = first.unwrap_or(0);
        Some(match id {
            1 => Self::Connecting,
            2 => Self::Connected,
            3 => Self::LoginComplete,
            4 => Self::Disconnected { reason: code },
            10 => Self::FatalError { code },
            17 | 34 => Self::AutoReconnecting { reason: code },
            18 => Self::WarningShown,
            22 => Self::LogonError { code },
            33 => Self::AutoReconnected,
            _ => return None,
        })
    }
}

/// The dispinterface `IMsTscAxEvents`. It adds nothing to `IDispatch`, but
/// the control asks its listener for this id.
#[windows_core::interface("336D5562-EFA8-482E-8CB3-C5C0FC7A7DB6")]
unsafe trait IMsTscAxEvents: IDispatch {}

#[implement(IMsTscAxEvents)]
struct EventSink {
    events: Sender<RdpEvent>,
}

impl IMsTscAxEvents_Impl for EventSink_Impl {}

impl IDispatch_Impl for EventSink_Impl {
    fn GetTypeInfoCount(&self) -> windows::core::Result<u32> {
        Ok(0)
    }

    fn GetTypeInfo(&self, _: u32, _: u32) -> windows::core::Result<ITypeInfo> {
        Err(E_NOTIMPL.into())
    }

    fn GetIDsOfNames(
        &self,
        _: *const GUID,
        _: *const PCWSTR,
        _: u32,
        _: u32,
        _: *mut i32,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Invoke(
        &self,
        id: i32,
        _: *const GUID,
        _: u32,
        _: DISPATCH_FLAGS,
        params: *const DISPPARAMS,
        _: *mut VARIANT,
        _: *mut EXCEPINFO,
        _: *mut u32,
    ) -> windows::core::Result<()> {
        // The arguments come last one first.
        let first = unsafe { params.as_ref() }
            .filter(|p| p.cArgs > 0 && !p.rgvarg.is_null())
            .and_then(|p| i32::try_from(unsafe { &*p.rgvarg.add(p.cArgs as usize - 1) }).ok());
        if let Some(event) = RdpEvent::of(id, first) {
            let _ = self.events.send(event);
        }
        Ok(())
    }
}

type FnAtlAxWinInit = unsafe extern "system" fn() -> BOOL;
type FnAtlAxGetControl = unsafe extern "system" fn(hwnd: HWND, pp_unk: *mut *mut c_void) -> HRESULT;

fn format_excep_info(ex: &EXCEPINFO) -> String {
    let source = ex.bstrSource.to_string();
    let desc = ex.bstrDescription.to_string();
    format!(
        "scode=0x{:08X}, wCode={}, source='{}', description='{}'",
        ex.scode as u32, ex.wCode, source, desc
    )
}

fn dispatch_id(disp: &IDispatch, name: &str) -> Result<i32> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let ptr = PCWSTR(wide.as_ptr());
    let mut dispid = 0i32;
    unsafe {
        disp.GetIDsOfNames(&GUID::zeroed(), &ptr, 1, 0, &mut dispid)
            .with_context(|| format!("IDispatch::GetIDsOfNames failed for '{name}'"))?;
    }
    Ok(dispid)
}

/// Overwrites a BSTR's characters in place, so a secret does not linger in
/// freed memory.
fn wipe_bstr(b: &BSTR) {
    if !b.is_empty() {
        unsafe { std::ptr::write_bytes(b.as_ptr() as *mut u16, 0, b.len()) };
    }
}

fn dispatch_put(disp: &IDispatch, name: &str, mut value: VARIANT) -> Result<()> {
    dispatch_put_ref(disp, name, &mut value)
}

/// Like `dispatch_put`, but leaves `value` with the caller so it can wipe it.
fn dispatch_put_ref(disp: &IDispatch, name: &str, value: &mut VARIANT) -> Result<()> {
    let dispid = dispatch_id(disp, name)?;
    let mut named_arg = DISPID_PROPERTYPUT;
    let params = DISPPARAMS {
        rgvarg: value,
        rgdispidNamedArgs: &mut named_arg,
        cArgs: 1,
        cNamedArgs: 1,
    };
    let mut excep = EXCEPINFO::default();
    let mut arg_err = 0u32;
    let res = unsafe {
        disp.Invoke(
            dispid,
            &GUID::zeroed(),
            0,
            DISPATCH_PROPERTYPUT,
            &params,
            None,
            Some(&mut excep),
            Some(&mut arg_err),
        )
    };
    if let Err(e) = res {
        bail!(
            "IDispatch::Invoke(PROPERTYPUT) failed for '{name}': {e} [arg_err={arg_err}, {}]",
            format_excep_info(&excep)
        );
    }
    Ok(())
}

fn dispatch_get(disp: &IDispatch, name: &str) -> Result<VARIANT> {
    let dispid = dispatch_id(disp, name)?;
    let params = DISPPARAMS::default();
    let mut result = VARIANT::default();
    let mut excep = EXCEPINFO::default();
    let res = unsafe {
        disp.Invoke(
            dispid,
            &GUID::zeroed(),
            0,
            DISPATCH_PROPERTYGET,
            &params,
            Some(&mut result),
            Some(&mut excep),
            None,
        )
    };
    if let Err(e) = res {
        bail!(
            "IDispatch::Invoke(PROPERTYGET) failed for '{name}': {e} [{}]",
            format_excep_info(&excep)
        );
    }
    Ok(result)
}

fn dispatch_get_object(disp: &IDispatch, name: &str) -> Result<IDispatch> {
    IDispatch::try_from(&dispatch_get(disp, name)?)
        .with_context(|| format!("Property '{name}' did not return an IDispatch object"))
}

fn dispatch_call_void(disp: &IDispatch, name: &str) -> Result<()> {
    dispatch_call(disp, name, &mut []).map(drop)
}

/// Calls a method with its arguments in reverse order.
fn dispatch_call(disp: &IDispatch, name: &str, args: &mut [VARIANT]) -> Result<VARIANT> {
    let dispid = dispatch_id(disp, name)?;
    let params = DISPPARAMS {
        rgvarg: args.as_mut_ptr(),
        cArgs: args.len() as u32,
        ..Default::default()
    };
    let mut result = VARIANT::default();
    let mut excep = EXCEPINFO::default();
    let mut arg_err = 0u32;
    let res = unsafe {
        disp.Invoke(
            dispid,
            &GUID::zeroed(),
            0,
            DISPATCH_METHOD,
            &params,
            Some(&mut result),
            Some(&mut excep),
            Some(&mut arg_err),
        )
    };
    if let Err(e) = res {
        bail!(
            "IDispatch::Invoke(METHOD) failed for '{name}': {e} [arg_err={arg_err}, {}]",
            format_excep_info(&excep)
        );
    }
    Ok(result)
}

fn set_extended_bool(ext: &IMsRdpExtendedSettings, name: &str, val: bool) -> Result<()> {
    let bstr = BSTR::from(name);
    let var = VARIANT::from(val);
    let hr = unsafe { ext.put_property(bstr.as_ptr(), &var) };
    drop(bstr);
    hr.ok()
        .with_context(|| format!("IMsRdpExtendedSettings::put_Property('{name}') failed"))?;
    Ok(())
}

/// Session settings applied to the RDP control before connecting.
pub struct RdpSettings<'a> {
    pub width: i32,
    pub height: i32,
    pub audio: bool,
    pub clipboard: bool,
    /// Program the Child Session starts instead of Explorer.
    pub start_program: Option<&'a str>,
}

/// An MsTscAx control hosted in an AtlAxWin child window.
pub struct RdpClient {
    unk: IUnknown,
    disp: IDispatch,
    ext: IMsRdpExtendedSettings,
    /// What it said since the last look. Never sent without a listener.
    pub events: Receiver<RdpEvent>,
    listening: Option<(IConnectionPoint, u32)>,
}

/// Has the control tell its events. Its answer undoes it.
fn listen(unk: &IUnknown, events: Sender<RdpEvent>) -> Result<(IConnectionPoint, u32)> {
    let sink = IMsTscAxEvents::from(EventSink { events }).cast::<IUnknown>()?;
    let points: IConnectionPointContainer = unk.cast()?;
    unsafe {
        let point = points.FindConnectionPoint(&IMsTscAxEvents::IID)?;
        let cookie = point.Advise(&sink)?;
        Ok((point, cookie))
    }
}

impl RdpClient {
    /// Creates the ActiveX control inside `parent`, trying the newest
    /// MsRdpClient version first.
    pub fn create(parent: HWND, width: i32, height: i32) -> Result<Self> {
        let atl = unsafe { LoadLibraryW(w!("atl.dll")) }
            .context("Failed to load C:\\Windows\\System32\\atl.dll")?;
        let atl_init: FnAtlAxWinInit = unsafe {
            let p = GetProcAddress(atl, s!("AtlAxWinInit"))
                .context("AtlAxWinInit export not found in atl.dll")?;
            std::mem::transmute(p)
        };
        let atl_get_control: FnAtlAxGetControl = unsafe {
            let p = GetProcAddress(atl, s!("AtlAxGetControl"))
                .context("AtlAxGetControl export not found in atl.dll")?;
            std::mem::transmute(p)
        };
        if !unsafe { atl_init() }.as_bool() {
            bail!("AtlAxWinInit failed");
        }

        let hinstance = unsafe { GetModuleHandleW(None) }?;
        let candidates = [
            (
                "{A0C63C30-F08D-4AB4-907C-34905D770C7D}",
                "MsRdpClient10NotSafeForScripting",
            ),
            (
                "{8B918B82-7985-4C24-89DF-C33AD2BBFBCD}",
                "MsRdpClient9NotSafeForScripting",
            ),
            (
                "{A3BC03A0-041D-42E3-AD22-882B7865C9C5}",
                "MsTscAx.MsTscAx.9",
            ),
        ];

        for (clsid_str, label) in candidates {
            let clsid_wide: Vec<u16> = clsid_str.encode_utf16().chain(std::iter::once(0)).collect();
            let Ok(ax_hwnd) = (unsafe {
                CreateWindowExW(
                    Default::default(),
                    w!("AtlAxWin"),
                    PCWSTR(clsid_wide.as_ptr()),
                    WS_CHILD | WS_VISIBLE,
                    0,
                    0,
                    width,
                    height,
                    Some(parent),
                    None,
                    Some(hinstance.into()),
                    None,
                )
            }) else {
                continue;
            };

            let mut ptr: *mut c_void = std::ptr::null_mut();
            let hr = unsafe { atl_get_control(ax_hwnd, &mut ptr) };
            if hr.is_ok() && !ptr.is_null() {
                // The parent resizes this child on WM_SIZE.
                unsafe {
                    SetWindowLongPtrW(parent, GWLP_USERDATA, ax_hwnd.0 as isize);
                }
                log(&format!("Created RDP ActiveX control: {label}"));
                let unk = unsafe { IUnknown::from_raw(ptr) };
                let disp: IDispatch = unk.cast().context("Failed to query IDispatch on MsTscAx")?;
                let ext: IMsRdpExtendedSettings = unk
                    .cast()
                    .context("Failed to query IMsRdpExtendedSettings on MsTscAx")?;
                let (tell, events) = channel();
                let listening = listen(&unk, tell)
                    .inspect_err(|e| {
                        log(&format!(
                            "Warning: the RDP control tells no events, so a refused connection only shows as a timeout: {e:#}"
                        ));
                    })
                    .ok();
                return Ok(Self {
                    unk,
                    disp,
                    ext,
                    events,
                    listening,
                });
            }
        }
        bail!("Failed to create MsTscAx ActiveX child window via AtlAxWin")
    }

    /// Points the control at the current user's Child Session.
    pub fn configure(&self, settings: &RdpSettings) -> Result<()> {
        let disp = &self.disp;
        dispatch_put(disp, "Server", VARIANT::from(BSTR::from("localhost")))?;
        dispatch_put(disp, "DesktopWidth", VARIANT::from(settings.width))?;
        dispatch_put(disp, "DesktopHeight", VARIANT::from(settings.height))?;
        dispatch_put(disp, "ColorDepth", VARIANT::from(32i32))?;

        let saved_creds = load_credentials();
        if let Some(creds) = &saved_creds {
            let (domain, user) = creds.split_domain_user();
            if let Some(dom) = domain {
                let _ = dispatch_put(disp, "Domain", VARIANT::from(BSTR::from(dom)));
            }
            if let Err(e) = dispatch_put(disp, "UserName", VARIANT::from(BSTR::from(user))) {
                log(&format!("Warning: could not set UserName: {e}"));
            }
            log(&format!(
                "Loaded saved credentials for '{}' from Windows Credential Manager",
                creds.user
            ));
        }

        if let Ok(adv) = dispatch_get_object(disp, "AdvancedSettings9")
            .or_else(|_| dispatch_get_object(disp, "AdvancedSettings7"))
            .or_else(|_| dispatch_get_object(disp, "AdvancedSettings2"))
            .or_else(|_| dispatch_get_object(disp, "AdvancedSettings"))
        {
            if let Err(e) = dispatch_put(&adv, "EnableCredSspSupport", VARIANT::from(true)) {
                log(&format!("Warning: EnableCredSspSupport failed: {e}"));
            }
            if let Some(creds) = &saved_creds {
                let pass_bstr = BSTR::from(creds.password.as_str());
                let mut pass_variant = VARIANT::from(pass_bstr.clone());
                let adv_ok = dispatch_put_ref(&adv, "ClearTextPassword", &mut pass_variant).is_ok();
                // The control keeps its own copy; wipe ours before they are freed.
                wipe_bstr(unsafe { &pass_variant.Anonymous.Anonymous.Anonymous.bstrVal });
                if !adv_ok && let Ok(non_script) = self.unk.cast::<IMsTscNonScriptable>() {
                    let hr = unsafe { non_script.put_clear_text_password(pass_bstr.as_ptr()) };
                    if hr.is_err() {
                        log(&format!(
                            "Warning: IMsTscNonScriptable::ClearTextPassword failed: {hr:?}"
                        ));
                    }
                }
                wipe_bstr(&pass_bstr);
            }
            let _ = dispatch_put(&adv, "NetworkConnectionType", VARIANT::from(6i32));
            let _ = dispatch_put(&adv, "Compress", VARIANT::from(0i32));
            let _ = dispatch_put(&adv, "DisplayConnectionBar", VARIANT::from(false));
            let _ = dispatch_put(&adv, "SmartSizing", VARIANT::from(true));
            let _ = dispatch_put(&adv, "RedirectClipboard", VARIANT::from(settings.clipboard));
            let _ = dispatch_put(&adv, "RedirectPrinters", VARIANT::from(false));
            // The host connects again itself, and knows when not to.
            let _ = dispatch_put(&adv, "EnableAutoReconnect", VARIANT::from(false));
        }

        set_extended_bool(&self.ext, "ConnectToChildSession", true)?;

        if let Ok(sec) = dispatch_get_object(disp, "SecuredSettings2")
            .or_else(|_| dispatch_get_object(disp, "SecuredSettings"))
        {
            let audio_mode = if settings.audio { 0i32 } else { 2i32 };
            if let Err(e) = dispatch_put(&sec, "AudioRedirectionMode", VARIANT::from(audio_mode)) {
                log(&format!("Warning: AudioRedirectionMode failed: {e}"));
            } else {
                log(&format!(
                    "Audio redirection: {}",
                    if settings.audio {
                        "enabled (host speakers)"
                    } else {
                        "muted (use --audio to enable)"
                    }
                ));
            }

            if let Some(cmd) = settings.start_program {
                match dispatch_put(&sec, "StartProgram", VARIANT::from(BSTR::from(cmd))) {
                    Ok(()) => log(&format!("Configured StartProgram: {cmd}")),
                    Err(e) => log(&format!("Warning: could not set StartProgram: {e}")),
                }
                if let Ok(exe) = std::env::current_exe()
                    && let Some(dir) = exe.parent()
                {
                    let _ = dispatch_put(
                        &sec,
                        "WorkDir",
                        VARIANT::from(BSTR::from(dir.to_string_lossy().as_ref())),
                    );
                }
            }
        }
        Ok(())
    }

    pub fn connect(&self) -> Result<()> {
        dispatch_call_void(&self.disp, "Connect")
    }

    pub fn disconnect(&self) {
        let _ = dispatch_call_void(&self.disp, "Disconnect");
    }

    /// Whether [`Self::events`] gets anything.
    pub fn is_listening(&self) -> bool {
        self.listening.is_some()
    }

    /// The control's `ExtendedDisconnectReason`, and Windows' words for it
    /// with `reason`.
    pub fn why_disconnected(&self, reason: i32) -> (i32, String) {
        let extended = dispatch_get(&self.disp, "ExtendedDisconnectReason")
            .ok()
            .and_then(|v| i32::try_from(&v).ok())
            .unwrap_or(0);
        // Unsigned in the type library, and the last argument goes first.
        let mut args = [VARIANT::from(extended as u32), VARIANT::from(reason as u32)];
        let text = dispatch_call(&self.disp, "GetErrorDescription", &mut args)
            .ok()
            .and_then(|v| BSTR::try_from(&v).ok())
            .map(|b| b.to_string())
            .unwrap_or_default();
        (
            extended,
            text.split_whitespace().collect::<Vec<_>>().join(" "),
        )
    }
}

impl Drop for RdpClient {
    fn drop(&mut self) {
        if let Some((point, cookie)) = self.listening.take() {
            let _ = unsafe { point.Unadvise(cookie) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_listener_hears_what_the_control_says() {
        let (tell, events) = channel();
        let sink: IMsTscAxEvents = EventSink { events: tell }.into();
        // As the control finds it: by the id of its events.
        let sink: IUnknown = sink.cast().unwrap();
        let sink: IDispatch = sink
            .cast::<IMsTscAxEvents>()
            .and_then(|events| events.cast())
            .unwrap();
        let say = |id: i32, args: &mut [VARIANT]| {
            let params = DISPPARAMS {
                rgvarg: args.as_mut_ptr(),
                cArgs: args.len() as u32,
                ..Default::default()
            };
            unsafe {
                sink.Invoke(
                    id,
                    &GUID::zeroed(),
                    0,
                    DISPATCH_METHOD,
                    &params,
                    None,
                    None,
                    None,
                )
            }
            .unwrap();
        };
        say(1, &mut []);
        say(4, &mut [VARIANT::from(3335i32)]);
        // OnRemoteDesktopSizeChange: not about the connection.
        say(12, &mut [VARIANT::from(720i32), VARIANT::from(1280i32)]);
        // The reason is the first argument, so the last one here.
        say(17, &mut [VARIANT::from(1i32), VARIANT::from(2308i32)]);
        assert_eq!(
            events.try_iter().collect::<Vec<_>>(),
            [
                RdpEvent::Connecting,
                RdpEvent::Disconnected { reason: 3335 },
                RdpEvent::AutoReconnecting { reason: 2308 },
            ]
        );
    }
}
