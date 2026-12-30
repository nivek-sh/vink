//! The rights of what the agent starts.
//!
//! An elevated agent runs as administrator, and so would every app it starts.
//! Most apps do not need it, and it gets in the way: Windows lets only
//! administrators open a process started with those rights, so the Steam
//! client on the desktop, which runs with the user's standard rights, cannot
//! follow a game and drops it. The elevated agent therefore starts apps with
//! the user's standard rights, unless the launch asks to keep administrator
//! rights (`elevated = true` in the profile).
//!
//! The standard token is a restricted copy of the agent's own, made the way
//! User Account Control filters an administrator's token: the administrator
//! groups only deny, only the privileges of a standard user remain, and the
//! integrity is medium. Windows lets a process start another with a
//! restricted copy of its own token without any extra privilege.

use anyhow::{Context, Result};
use windows::Win32::Foundation::{CloseHandle, E_ACCESSDENIED, HANDLE, HLOCAL, LUID, LocalFree};
use windows::Win32::Security::Authorization::ConvertStringSidToSidW;
use windows::Win32::Security::{
    ACL, CreateRestrictedToken, GetLengthSid, GetSecurityDescriptorDacl, GetSidSubAuthority,
    GetSidSubAuthorityCount, GetTokenInformation, LUA_TOKEN, LUID_AND_ATTRIBUTES,
    LookupPrivilegeValueW, PSID, SID_AND_ATTRIBUTES, SetTokenInformation, TOKEN_ADJUST_DEFAULT,
    TOKEN_ASSIGN_PRIMARY, TOKEN_DEFAULT_DACL, TOKEN_DUPLICATE, TOKEN_MANDATORY_LABEL, TOKEN_OWNER,
    TOKEN_PRIVILEGES, TOKEN_QUERY, TokenDefaultDacl, TokenIntegrityLevel, TokenOwner,
    TokenPrivileges,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::core::{HSTRING, PCWSTR};

use crate::transport::SecurityDescriptor;

/// Medium integrity: what the user's programs run at.
const MEDIUM_INTEGRITY: &str = "S-1-16-8192";
/// `SE_GROUP_INTEGRITY`: the SID is an integrity level.
const SE_GROUP_INTEGRITY: u32 = 0x20;
/// The groups that make a token an administrator's: Administrators, and
/// "local account and member of Administrators".
const ADMINISTRATOR_GROUPS: [&str; 2] = ["S-1-5-32-544", "S-1-5-114"];
/// The privileges Windows gives a standard user.
const STANDARD_PRIVILEGES: [&str; 5] = [
    "SeShutdownPrivilege",
    "SeChangeNotifyPrivilege",
    "SeUndockPrivilege",
    "SeIncreaseWorkingSetPrivilege",
    "SeTimeZonePrivilege",
];

/// An access token, closed when dropped.
pub struct Token(HANDLE);

impl Token {
    pub fn handle(&self) -> HANDLE {
        self.0
    }
}

impl Drop for Token {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// A SID from its text form, freed when dropped.
struct Sid(PSID);

impl Sid {
    fn parse(text: &str) -> Result<Self> {
        let mut sid = PSID::default();
        unsafe { ConvertStringSidToSidW(&HSTRING::from(text), &mut sid) }
            .with_context(|| format!("Invalid SID {text}"))?;
        Ok(Self(sid))
    }
}

impl Drop for Sid {
    fn drop(&mut self) {
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0.0)));
        }
    }
}

/// Whether an app started by this process would get administrator rights
/// that it did not ask for.
pub fn drops_rights(keep_administrator: bool) -> bool {
    !keep_administrator && crate::setup::is_current_process_elevated()
}

/// This process's token with the user's standard rights: the
/// Administrators group only denies, administrator privileges are gone, the
/// integrity is medium, and what a process with it creates is open to the
/// user and SYSTEM, as with any program the user starts.
pub fn standard_token() -> Result<Token> {
    let own = unsafe {
        let mut own = HANDLE::default();
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT,
            &mut own,
        )
        .context("Reading this process's rights failed")?;
        Token(own)
    };
    let groups = ADMINISTRATOR_GROUPS
        .iter()
        .map(|sid| Sid::parse(sid))
        .collect::<Result<Vec<_>>>()?;
    let disable: Vec<SID_AND_ATTRIBUTES> = groups
        .iter()
        .map(|sid| SID_AND_ATTRIBUTES {
            Sid: sid.0,
            Attributes: 0,
        })
        .collect();
    let delete = privileges_beyond_standard(&own)?;
    let token = unsafe {
        let mut token = HANDLE::default();
        CreateRestrictedToken(
            own.0,
            LUA_TOKEN,
            Some(&disable),
            Some(&delete),
            None,
            &mut token,
        )
        .context("Preparing the standard rights failed (CreateRestrictedToken)")?;
        Token(token)
    };

    let user = Sid::parse(&crate::transport::current_user_sid_string()?)?;
    let medium = Sid::parse(MEDIUM_INTEGRITY)?;
    unsafe {
        let label = TOKEN_MANDATORY_LABEL {
            Label: SID_AND_ATTRIBUTES {
                Sid: medium.0,
                Attributes: SE_GROUP_INTEGRITY,
            },
        };
        SetTokenInformation(
            token.0,
            TokenIntegrityLevel,
            (&raw const label).cast(),
            (std::mem::size_of::<TOKEN_MANDATORY_LABEL>() + GetLengthSid(medium.0) as usize) as u32,
        )
        .context("Setting medium integrity failed")?;

        // An administrator's objects belong to Administrators, which this
        // token can no longer use.
        let owner = TOKEN_OWNER { Owner: user.0 };
        SetTokenInformation(
            token.0,
            TokenOwner,
            (&raw const owner).cast(),
            std::mem::size_of::<TOKEN_OWNER>() as u32,
        )
        .context("Setting the owner of new objects failed")?;

        let defaults = SecurityDescriptor::from_sddl(&default_dacl_sddl(
            &crate::transport::current_user_sid_string()?,
        ))?;
        let mut present = false.into();
        let mut defaulted = false.into();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        GetSecurityDescriptorDacl(defaults.raw(), &mut present, &mut dacl, &mut defaulted)
            .context("Reading the default access failed")?;
        let default_dacl = TOKEN_DEFAULT_DACL { DefaultDacl: dacl };
        SetTokenInformation(
            token.0,
            TokenDefaultDacl,
            (&raw const default_dacl).cast(),
            std::mem::size_of::<TOKEN_DEFAULT_DACL>() as u32,
        )
        .context("Setting the default access of new objects failed")?;
    }
    Ok(token)
}

/// The privileges of `token` that a standard user does not have.
fn privileges_beyond_standard(token: &Token) -> Result<Vec<LUID_AND_ATTRIBUTES>> {
    let standard = STANDARD_PRIVILEGES
        .iter()
        .filter_map(|name| {
            let mut luid = LUID::default();
            unsafe { LookupPrivilegeValueW(PCWSTR::null(), &HSTRING::from(*name), &mut luid) }
                .ok()
                .map(|_| luid)
        })
        .collect::<Vec<_>>();
    let mut len = 0;
    unsafe {
        let _ = GetTokenInformation(token.0, TokenPrivileges, None, 0, &mut len);
    }
    // u64 for the alignment of TOKEN_PRIVILEGES.
    let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
    unsafe {
        GetTokenInformation(
            token.0,
            TokenPrivileges,
            Some(buf.as_mut_ptr().cast()),
            len,
            &mut len,
        )
        .context("Reading this process's privileges failed")?;
        let list = &*(buf.as_ptr() as *const TOKEN_PRIVILEGES);
        let all =
            std::slice::from_raw_parts(list.Privileges.as_ptr(), list.PrivilegeCount as usize);
        Ok(all
            .iter()
            .filter(|p| {
                !standard
                    .iter()
                    .any(|l| l.LowPart == p.Luid.LowPart && l.HighPart == p.Luid.HighPart)
            })
            .map(|p| LUID_AND_ATTRIBUTES {
                Luid: p.Luid,
                Attributes: Default::default(),
            })
            .collect())
    }
}

/// Who may open what a process with the standard token creates, its own
/// process included: the user and SYSTEM.
fn default_dacl_sddl(user_sid: &str) -> String {
    format!("D:(A;;GA;;;{user_sid})(A;;GA;;;SY)")
}

/// Whether Windows drops the input this process sends to the windows of `pid`:
/// a program may not press keys in one with more rights than its own.
pub fn refuses_input(pid: u32) -> bool {
    let denied = |e: &windows::core::Error| e.code() == E_ACCESSDENIED;
    let level = |process: HANDLE| -> windows::core::Result<u32> {
        let mut token = HANDLE::default();
        unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }?;
        integrity_rid(Token(token).handle())
    };
    let theirs = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
        // Closed as a token is.
        .and_then(|process| level(Token(process).handle()));
    match (theirs, level(unsafe { GetCurrentProcess() })) {
        (Ok(theirs), Ok(own)) => theirs > own,
        // Only a process with more rights hides them. One that ended does not.
        (Err(e), _) => denied(&e),
        _ => false,
    }
}

/// The integrity level of a token, as the last part of its SID.
fn integrity_rid(token: HANDLE) -> windows::core::Result<u32> {
    let mut buf = [0u64; 32];
    let mut len = 0;
    unsafe {
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr().cast()),
            std::mem::size_of_val(&buf) as u32,
            &mut len,
        )?;
        let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let count = *GetSidSubAuthorityCount(label.Label.Sid);
        Ok(*GetSidSubAuthority(label.Label.Sid, u32::from(count) - 1))
    }
}

/// For named objects the agent shares with the apps it starts: the user,
/// SYSTEM and Administrators get full access, and a medium-integrity app may
/// write to it even when the agent is elevated.
pub fn shared_object_sddl(user_sid: &str) -> String {
    format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{user_sid})S:(ML;;NW;;;ME)")
}

/// [`shared_object_sddl`] for the user running this process.
pub fn shared_object_security() -> Result<SecurityDescriptor> {
    SecurityDescriptor::from_sddl(&shared_object_sddl(
        &crate::transport::current_user_sid_string()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows::Win32::System::Threading::{
        CREATE_NO_WINDOW, CreateProcessAsUserW, GetExitCodeProcess, OpenProcessToken,
        PROCESS_INFORMATION, STARTUPINFOW, WaitForSingleObject,
    };
    use windows::core::{PCWSTR, PWSTR};

    fn integrity_rid(token: HANDLE) -> u32 {
        super::integrity_rid(token).unwrap()
    }

    #[test]
    fn only_a_process_with_more_rights_refuses_input() {
        assert!(!refuses_input(std::process::id()));
        // The kernel, whose token nobody may read, and a process that is gone.
        assert!(refuses_input(4));
        let mut gone = std::process::Command::new("cmd")
            .args(["/c", "exit"])
            .spawn()
            .unwrap();
        gone.wait().unwrap();
        let pid = gone.id();
        drop(gone);
        assert!(!refuses_input(pid));
    }

    fn is_elevated(token: HANDLE) -> bool {
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0;
        unsafe {
            GetTokenInformation(
                token,
                TokenElevation,
                Some((&raw mut elevation).cast()),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            )
            .unwrap();
        }
        elevation.TokenIsElevated != 0
    }

    #[test]
    fn shared_objects_let_the_user_write_at_medium_integrity() {
        let sddl = shared_object_sddl("S-1-5-21-1-2-3-1001");
        assert_eq!(
            sddl,
            "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;S-1-5-21-1-2-3-1001)S:(ML;;NW;;;ME)"
        );
        SecurityDescriptor::from_sddl(&sddl).unwrap();
        shared_object_security().unwrap();
        SecurityDescriptor::from_sddl(&default_dacl_sddl("S-1-5-21-1-2-3-1001")).unwrap();
    }

    /// In CI the tests run elevated, so this starts a process with fewer
    /// rights than the test's, as the elevated agent does.
    #[test]
    fn a_process_started_with_the_standard_token_is_not_elevated() {
        let token = standard_token().unwrap();
        assert!(!is_elevated(token.handle()));
        assert!(privileges_beyond_standard(&token).unwrap().is_empty());
        assert!(integrity_rid(token.handle()) <= 0x2000);

        let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let exe: Vec<u16> = format!(r"{system}\System32\cmd.exe")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut cmd: Vec<u16> = "cmd.exe /c exit 7\0".encode_utf16().collect();
        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        unsafe {
            CreateProcessAsUserW(
                Some(token.handle()),
                PCWSTR(exe.as_ptr()),
                Some(PWSTR(cmd.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_NO_WINDOW,
                None,
                PCWSTR::null(),
                &si,
                &mut pi,
            )
            .expect("a restricted copy of the own token needs no extra privilege");
            let mut child = HANDLE::default();
            OpenProcessToken(pi.hProcess, TOKEN_QUERY, &mut child).unwrap();
            let child = Token(child);
            assert!(!is_elevated(child.handle()));
            assert!(privileges_beyond_standard(&child).unwrap().is_empty());
            assert!(integrity_rid(child.handle()) <= 0x2000);
            assert_eq!(WaitForSingleObject(pi.hProcess, 10_000), WAIT_OBJECT_0);
            let mut code = 0;
            GetExitCodeProcess(pi.hProcess, &mut code).unwrap();
            assert_eq!(code, 7);
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
        }
    }
}
