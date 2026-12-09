use std::io::{self, BufRead, Write};

use anyhow::{Context, Result, bail};
use windows::Win32::Security::Credentials::{
    CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW,
    CredWriteW,
};
use windows::Win32::System::Console::{
    CONSOLE_MODE, ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
};
use windows::core::{PCWSTR, PWSTR, w};

const CRED_TARGET: PCWSTR = w!("vink/child-session");

#[derive(Debug, Clone)]
pub struct SavedCredentials {
    pub user: String,
    pub password: String,
}

impl SavedCredentials {
    pub fn split_domain_user(&self) -> (Option<&str>, &str) {
        if let Some((dom, usr)) = self.user.split_once('\\') {
            (Some(dom), usr)
        } else {
            (None, self.user.as_str())
        }
    }
}

pub fn default_username() -> String {
    let user = std::env::var("USERNAME").unwrap_or_default();
    let computer = std::env::var("COMPUTERNAME").unwrap_or_default();
    if !computer.is_empty() && !user.is_empty() {
        format!("{computer}\\{user}")
    } else {
        user
    }
}

fn read_password_hidden(prompt: &str) -> Result<String> {
    print!("{prompt}");
    io::stdout().flush()?;

    unsafe {
        let handle = GetStdHandle(STD_INPUT_HANDLE).context("GetStdHandle(STDIN) failed")?;
        let mut old_mode = CONSOLE_MODE(0);
        let has_console = GetConsoleMode(handle, &mut old_mode).is_ok();
        if has_console {
            let new_mode = CONSOLE_MODE(old_mode.0 & !ENABLE_ECHO_INPUT.0);
            let _ = SetConsoleMode(handle, new_mode);
        }

        let mut line = String::new();
        let read_res = io::stdin().lock().read_line(&mut line);

        if has_console {
            let _ = SetConsoleMode(handle, old_mode);
            println!();
        }

        read_res.context("Failed reading password from stdin")?;
        Ok(line.trim_end_matches(&['\r', '\n'][..]).to_string())
    }
}

pub fn save_credentials_interactive(user_override: Option<String>) -> Result<String> {
    let user = user_override.unwrap_or_else(default_username);
    if user.trim().is_empty() {
        bail!(
            "Username cannot be empty. Pass --user \"DOMAIN\\user\" or --user \"MicrosoftAccount\\email\"."
        );
    }

    let password = read_password_hidden(&format!(
        "Enter Windows password for '{user}' (stored encrypted in Windows Credential Manager): "
    ))?;

    save_credentials(&user, &password)?;
    Ok(user)
}

pub fn save_credentials(user: &str, password: &str) -> Result<()> {
    let mut target_wide: Vec<u16> = "vink/child-session"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut user_wide: Vec<u16> = user.encode_utf16().chain(std::iter::once(0)).collect();
    let pass_wide: Vec<u16> = password.encode_utf16().collect();
    let pass_bytes: Vec<u8> = pass_wide.iter().flat_map(|u| u.to_le_bytes()).collect();

    let cred = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(target_wide.as_mut_ptr()),
        CredentialBlobSize: pass_bytes.len() as u32,
        CredentialBlob: pass_bytes.as_ptr() as *mut u8,
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        UserName: PWSTR(user_wide.as_mut_ptr()),
        ..Default::default()
    };

    unsafe {
        CredWriteW(&cred, 0).context("CredWriteW failed storing vink/child-session credential")?;
    }
    Ok(())
}

pub fn load_credentials() -> Option<SavedCredentials> {
    unsafe {
        let mut pcred: *mut CREDENTIALW = std::ptr::null_mut();
        if CredReadW(CRED_TARGET, CRED_TYPE_GENERIC, Some(0), &mut pcred).is_err()
            || pcred.is_null()
        {
            return None;
        }
        let cred = &*pcred;
        let user = if !cred.UserName.is_null() {
            cred.UserName.to_string().unwrap_or_default()
        } else {
            String::new()
        };
        let password = if !cred.CredentialBlob.is_null() && cred.CredentialBlobSize > 0 {
            let bytes =
                std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize);
            let u16s: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            String::from_utf16_lossy(&u16s)
        } else {
            String::new()
        };
        CredFree(pcred.cast());

        if user.is_empty() {
            None
        } else {
            Some(SavedCredentials { user, password })
        }
    }
}

pub fn delete_credentials() -> Result<bool> {
    unsafe {
        match CredDeleteW(CRED_TARGET, CRED_TYPE_GENERIC, Some(0)) {
            Ok(()) => Ok(true),
            Err(_) => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_domain_and_username() {
        let c1 = SavedCredentials {
            user: r"PC01\alice".into(),
            password: "secret".into(),
        };
        assert_eq!(c1.split_domain_user(), (Some("PC01"), "alice"));

        let c2 = SavedCredentials {
            user: "alice".into(),
            password: "secret".into(),
        };
        assert_eq!(c2.split_domain_user(), (None, "alice"));
    }
}
