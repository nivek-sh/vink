//! Keeps the user's startup programs out of the Child Session.
//!
//! The Child Session is one more logon of the same user, so Explorer would
//! start the programs under the `Run` keys and in the Startup folders there
//! too. A program that is already open on the desktop then often hands over
//! to that copy, which shows its window on the user's desktop.
//!
//! Explorer notes in `SessionInfo\<session id>` that it already started them,
//! so that it does not do it again when it restarts. The host writes that note
//! as soon as the session has an id, about a second before its Explorer runs.
//! The keys are volatile and belong to that session alone: the user's startup
//! settings and other sessions are left as they are.
//!
//! The agent does not depend on Explorer: a Scheduled Task starts it when the
//! session logs on (see `autostart`), so skipping these programs never skips it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context, Result};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_VOLATILE, RegCloseKey, RegCreateKeyExW,
    RegDeleteKeyW,
};
use windows::core::PCWSTR;

use crate::setup::child_session_id;

const SESSION_INFO: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\SessionInfo";

/// Explorer skips the `Run` keys when the first exists, and the Startup
/// folders when the second does.
const NOTES: [&str; 2] = ["RunStuffHasBeenRun", "StartupHasBeenRun"];

/// How often to look for the session before it exists, and for another one
/// after that (the user can log off and on again while the host runs).
const FIRST: Duration = Duration::from_millis(10);
const NEXT: Duration = Duration::from_millis(200);

fn note_startup_done(session_info: &str, session: u32) -> Result<()> {
    for note in NOTES {
        let path = format!(r"{session_info}\{session}\{note}");
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let mut key = HKEY::default();
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(wide.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_VOLATILE,
                KEY_WRITE,
                None,
                &mut key,
                None,
            )
            .ok()
            .with_context(|| format!(r"Creating HKCU\{path}"))?;
            let _ = RegCloseKey(key);
        }
    }
    Ok(())
}

/// Removes the notes left by an older session: Windows reuses session ids,
/// and the notes stay until the user logs off from the desktop.
fn forget_startup(session_info: &str, session: u32) {
    for note in NOTES {
        let path = format!(r"{session_info}\{session}\{note}");
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        // Usually there is none.
        let _ = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(wide.as_ptr())) };
    }
}

/// Decides, for every Child Session that appears until `stop` is set, whether
/// its Explorer starts the startup programs. Call it before connecting.
pub fn watch(startup_apps: bool, stop: Arc<AtomicBool>) -> JoinHandle<()> {
    // Explorer already started them in a session that was open before.
    let mut done = child_session_id();
    std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            let current = child_session_id();
            if current != done
                && let Some(session) = current
            {
                if startup_apps {
                    forget_startup(SESSION_INFO, session);
                } else if let Err(e) = note_startup_done(SESSION_INFO, session) {
                    super::state::log(&format!(
                        "Warning: your startup programs may open in session {session}: {e:#}"
                    ));
                } else {
                    super::state::log(&format!(
                        "Session {session} opens without your startup programs (`vink up --startup-apps` starts them)."
                    ));
                }
            }
            // None once it closes: the next one can get the same id.
            done = current;
            std::thread::sleep(if done.is_none() { FIRST } else { NEXT });
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{ERROR_CHILD_MUST_BE_VOLATILE, ERROR_FILE_NOT_FOUND};
    use windows::Win32::System::Registry::{REG_OPTION_NON_VOLATILE, RegDeleteTreeW};

    #[test]
    fn notes_are_made_for_one_session_and_go_away_by_themselves() {
        let root = format!(r"Software\vink-test-startup-{}", std::process::id());
        note_startup_done(&root, 7).unwrap();
        note_startup_done(&root, 7).unwrap(); // Explorer's own may be there.

        let open = |path: &str, options| {
            let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
            let mut key = HKEY::default();
            unsafe {
                let result = RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    PCWSTR(wide.as_ptr()),
                    None,
                    PCWSTR::null(),
                    options,
                    KEY_WRITE,
                    None,
                    &mut key,
                    None,
                );
                if result.is_ok() {
                    let _ = RegCloseKey(key);
                }
                result
            }
        };
        // Windows refuses to keep something inside a volatile key.
        let kept: Vec<_> = NOTES
            .iter()
            .map(|note| open(&format!(r"{root}\7\{note}\kept"), REG_OPTION_NON_VOLATILE))
            .collect();
        forget_startup(&root, 7);
        forget_startup(&root, 7);
        let again: Vec<_> = NOTES
            .iter()
            .map(|note| unsafe {
                let path = format!(r"{root}\7\{note}");
                let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
                RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(wide.as_ptr()))
            })
            .collect();
        let wide: Vec<u16> = root.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(wide.as_ptr()));
        }
        assert_eq!(kept, [ERROR_CHILD_MUST_BE_VOLATILE; 2]);
        assert_eq!(again, [ERROR_FILE_NOT_FOUND; 2]);
    }
}
