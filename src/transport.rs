//! Named-pipe transport between vink clients and vink-agent.
//!
//! The agent serves `\\.\pipe\vink\<user SID>\<instance>`. The pipe's DACL
//! only admits the user who runs the agent (or, in admin-only mode,
//! administrators), so other accounts and low-integrity processes cannot send
//! requests. Clients refuse to talk to a pipe served by another account, and
//! connect at identification level so the server cannot impersonate them.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, ERROR_IO_INCOMPLETE, ERROR_IO_PENDING, ERROR_NO_DATA,
    ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, ERROR_SUCCESS, HANDLE, HLOCAL,
    LocalFree, WAIT_TIMEOUT,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_KERNEL_OBJECT,
};
use windows::Win32::Security::{
    EqualSid, GetTokenInformation, IsWellKnownSid, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
    WinBuiltinAdministratorsSid, WinLocalSystemSid,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE, FILE_SHARE_NONE, FlushFileBuffers, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
};
use windows::Win32::System::IO::{
    CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeServerProcessId, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    WaitNamedPipeW,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, INFINITE, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::core::{HRESULT, HSTRING, PWSTR};

/// Who may connect to the agent's pipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipeAccess {
    /// The account that runs the agent, at medium integrity or above.
    CurrentUser,
    /// Elevated administrators only.
    AdminsOnly,
}

struct OwnedHandle(HANDLE);

// SAFETY: the handle is owned exclusively and kernel handles may be used from any thread.
unsafe impl Send for OwnedHandle {}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Reads the user SID of a token as raw bytes plus its string form.
fn token_user_sid(token: HANDLE) -> Result<Vec<u8>> {
    let mut len = 0u32;
    unsafe {
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
    }
    if len == 0 {
        bail!("GetTokenInformation(TokenUser) returned no data");
    }
    let mut buf = vec![0u8; len as usize];
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            len,
            &mut len,
        )
        .context("GetTokenInformation(TokenUser) failed")?;
    }
    Ok(buf)
}

fn sid_ptr(token_user: &[u8]) -> windows::Win32::Security::PSID {
    let tu = token_user.as_ptr().cast::<TOKEN_USER>();
    unsafe { (*tu).User.Sid }
}

fn current_token_user() -> Result<Vec<u8>> {
    let mut token = HANDLE::default();
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)
            .context("OpenProcessToken failed")?;
    }
    let token = OwnedHandle(token);
    token_user_sid(token.0)
}

/// Whether the process runs as the same account as this one.
pub fn is_our_user(pid: u32) -> Result<bool> {
    let theirs = unsafe {
        let process = OwnedHandle(
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
                .context("OpenProcess failed")?,
        );
        let mut token = HANDLE::default();
        OpenProcessToken(process.0, TOKEN_QUERY, &mut token).context("OpenProcessToken failed")?;
        token_user_sid(OwnedHandle(token).0)?
    };
    let ours = current_token_user()?;
    Ok(unsafe { EqualSid(sid_ptr(&theirs), sid_ptr(&ours)) }.is_ok())
}

/// String SID (`S-1-5-21-...`) of the account running this process.
pub fn current_user_sid_string() -> Result<String> {
    let tu = current_token_user()?;
    let mut out = PWSTR::null();
    unsafe {
        ConvertSidToStringSidW(sid_ptr(&tu), &mut out).context("ConvertSidToStringSidW failed")?;
        let s = out.to_string().unwrap_or_default();
        let _ = LocalFree(Some(HLOCAL(out.0.cast())));
        Ok(s)
    }
}

/// Pipe path for an agent instance. The instance number is the `--port` value,
/// kept so existing profiles and flags keep selecting the same agent.
pub fn pipe_name(instance: u16) -> Result<String> {
    Ok(format!(
        r"\\.\pipe\vink\{}\{instance}",
        current_user_sid_string()?
    ))
}

/// SDDL for the pipe: protected DACL plus a mandatory label that blocks
/// lower-integrity writers.
pub fn pipe_sddl(access: PipeAccess, user_sid: &str) -> String {
    match access {
        PipeAccess::CurrentUser => format!("D:P(A;;GA;;;{user_sid})(A;;GA;;;SY)S:(ML;;NW;;;ME)"),
        PipeAccess::AdminsOnly => "D:P(A;;GA;;;BA)(A;;GA;;;SY)S:(ML;;NW;;;HI)".to_string(),
    }
}

pub(crate) struct SecurityDescriptor(PSECURITY_DESCRIPTOR);

// SAFETY: the descriptor is a private LocalAlloc allocation that is only read.
unsafe impl Send for SecurityDescriptor {}

impl SecurityDescriptor {
    pub(crate) fn from_sddl(sddl: &str) -> Result<Self> {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(sddl),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .with_context(|| format!("Invalid security descriptor: {sddl}"))?;
        }
        Ok(Self(sd))
    }

    /// The descriptor itself, while `self` lives.
    pub(crate) fn raw(&self) -> PSECURITY_DESCRIPTOR {
        self.0
    }

    /// For the object to create, while `self` lives.
    pub(crate) fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: false.into(),
        }
    }
}

impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0.0)));
        }
    }
}

pub struct PipeListener {
    name: String,
    security: SecurityDescriptor,
    next: Option<OwnedHandle>,
}

impl PipeListener {
    pub fn bind(name: &str, access: PipeAccess) -> Result<Self> {
        let sid = current_user_sid_string()?;
        let security = SecurityDescriptor::from_sddl(&pipe_sddl(access, &sid))?;
        let mut listener = Self {
            name: name.to_string(),
            security,
            next: None,
        };
        // The first instance fails if another process already owns the name.
        listener.next = Some(listener.create_instance(true).with_context(|| {
            format!("Could not create {name}. Is another vink-agent already running?")
        })?);
        Ok(listener)
    }

    fn create_instance(&self, first: bool) -> Result<OwnedHandle> {
        let sa = self.security.attributes();
        // Overlapped, so one thread can wait for a request while another
        // writes an answer on the same connection.
        let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
        if first {
            open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        let h = unsafe {
            CreateNamedPipeW(
                &HSTRING::from(self.name.as_str()),
                open_mode,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                256 * 1024,
                256 * 1024,
                0,
                Some(&sa),
            )
        };
        if h.is_invalid() {
            bail!(
                "CreateNamedPipeW({}) failed: {}",
                self.name,
                windows::core::Error::from_thread()
            );
        }
        Ok(OwnedHandle(h))
    }

    /// Waits for the next client. A fresh instance is created before the
    /// connected one is handed out, so the pipe name is never left unowned.
    pub fn accept(&mut self) -> Result<Pipe> {
        let current = match self.next.take() {
            Some(h) => h,
            None => self.create_instance(false)?,
        };
        let event = new_event()?;
        let mut ov = OVERLAPPED {
            hEvent: event.0,
            ..Default::default()
        };
        match unsafe { ConnectNamedPipe(current.0, Some(&mut ov)) } {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => {}
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                let mut n = 0u32;
                unsafe { GetOverlappedResult(current.0, &ov, &mut n, true) }
                    .context("ConnectNamedPipe failed")?;
            }
            Err(e) => bail!("ConnectNamedPipe failed: {e}"),
        }
        self.next = Some(self.create_instance(false)?);
        Ok(Pipe { handle: current })
    }
}

/// Why a read or write on a [`Pipe`] failed.
#[derive(Debug)]
pub enum PipeError {
    /// The other end closed the connection.
    Closed,
    /// Nothing happened within the timeout; the operation was cancelled.
    TimedOut,
    Io(windows::core::Error),
}

impl std::fmt::Display for PipeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed => f.write_str("The other end closed the connection"),
            Self::TimedOut => f.write_str("Timed out waiting for the other end of the pipe"),
            Self::Io(e) => write!(f, "Pipe I/O failed: {e}"),
        }
    }
}

impl std::error::Error for PipeError {}

impl From<windows::core::Error> for PipeError {
    fn from(e: windows::core::Error) -> Self {
        let closed = [ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED, ERROR_NO_DATA]
            .iter()
            .any(|c| e.code() == c.to_hresult());
        if closed { Self::Closed } else { Self::Io(e) }
    }
}

fn new_event() -> windows::core::Result<OwnedHandle> {
    Ok(OwnedHandle(unsafe {
        CreateEventW(None, true, false, None)?
    }))
}

fn is_timeout(e: &windows::core::Error) -> bool {
    e.code() == HRESULT::from_win32(WAIT_TIMEOUT.0) || e.code() == ERROR_IO_INCOMPLETE.to_hresult()
}

/// One end of a connection, client or agent. Reads and writes may run at
/// the same time from different threads: each operation has its own
/// OVERLAPPED and event.
pub struct Pipe {
    handle: OwnedHandle,
}

// SAFETY: overlapped operations on one handle from several threads are safe
// when each uses its own OVERLAPPED, which `transfer` guarantees.
unsafe impl Sync for Pipe {}

impl Pipe {
    /// Opens the agent's pipe `name`, waiting up to `timeout` while every
    /// instance is busy, and checks who serves it.
    pub fn connect(name: &str, timeout: Duration) -> Result<Self> {
        let deadline = Instant::now() + timeout;
        let wide = HSTRING::from(name);
        let handle = loop {
            let res = unsafe {
                CreateFileW(
                    &wide,
                    (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    None,
                )
            };
            match res {
                Ok(h) => break OwnedHandle(h),
                Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        bail!("vink-agent is busy ({name})");
                    }
                    unsafe {
                        let _ = WaitNamedPipeW(&wide, left.as_millis().max(1) as u32);
                    }
                }
                Err(e) => return Err(e).with_context(|| format!("Could not open {name}")),
            }
        };
        verify_server(handle.0)?;
        Ok(Self { handle })
    }

    /// The Windows session of the process that serves it.
    pub fn server_session(&self) -> Option<u32> {
        let mut pid = 0;
        unsafe { GetNamedPipeServerProcessId(self.handle.0, &mut pid) }.ok()?;
        crate::process::process_session_id(pid)
    }

    /// Runs one overlapped read or write started by `start` and returns the
    /// bytes moved. `None` waits as long as it takes.
    fn transfer(
        &self,
        timeout: Option<Duration>,
        start: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>,
    ) -> Result<u32, PipeError> {
        let event = new_event()?;
        let mut ov = OVERLAPPED {
            hEvent: event.0,
            ..Default::default()
        };
        match start(&mut ov) {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {}
            Err(e) => return Err(e.into()),
        }
        let ms = timeout.map_or(INFINITE, |t| {
            t.as_millis().clamp(1, u32::MAX as u128 - 1) as u32
        });
        let mut n = 0u32;
        match unsafe { GetOverlappedResultEx(self.handle.0, &ov, &mut n, ms, false) } {
            Ok(()) => Ok(n),
            Err(e) if is_timeout(&e) => {
                // Cancel, then wait for the cancel to land so `ov` is not
                // used after it goes out of scope. The operation may have
                // completed meanwhile; then its bytes count.
                unsafe {
                    let _ = CancelIoEx(self.handle.0, Some(&ov));
                }
                match unsafe { GetOverlappedResult(self.handle.0, &ov, &mut n, true) } {
                    Ok(()) => Ok(n),
                    Err(_) => Err(PipeError::TimedOut),
                }
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Fills `buf`, failing with [`PipeError::Closed`] when the other end
    /// hangs up first.
    pub fn read_exact(&self, buf: &mut [u8], timeout: Option<Duration>) -> Result<(), PipeError> {
        let deadline = timeout.map(|t| Instant::now() + t);
        let mut done = 0;
        while done < buf.len() {
            let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
            let chunk = &mut buf[done..];
            let n = self.transfer(left, |ov| unsafe {
                ReadFile(self.handle.0, Some(chunk), None, Some(ov))
            })?;
            if n == 0 {
                return Err(PipeError::Closed);
            }
            done += n as usize;
        }
        Ok(())
    }

    pub fn write_all(&self, data: &[u8], timeout: Option<Duration>) -> Result<(), PipeError> {
        let deadline = timeout.map(|t| Instant::now() + t);
        let mut done = 0;
        while done < data.len() {
            let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
            let chunk = &data[done..];
            let n = self.transfer(left, |ov| unsafe {
                WriteFile(self.handle.0, Some(chunk), None, Some(ov))
            })?;
            if n == 0 {
                return Err(PipeError::Closed);
            }
            done += n as usize;
        }
        Ok(())
    }

    /// Cancels every read and write in progress on this end.
    #[cfg(test)]
    pub fn cancel_io(&self) {
        unsafe {
            let _ = CancelIoEx(self.handle.0, None);
        }
    }

    /// Waits until the other end has read everything written so far.
    pub fn flush(&self) {
        unsafe {
            let _ = FlushFileBuffers(self.handle.0);
        }
    }
}

fn process_image_path(process: HANDLE) -> Option<PathBuf> {
    let mut buf = vec![0u16; 32 * 1024];
    let mut len = buf.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .ok()?;
    }
    Some(PathBuf::from(String::from_utf16_lossy(
        &buf[..len as usize],
    )))
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.as_os_str()
        .to_string_lossy()
        .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
}

/// Who created the pipe, judged by its owner. A standard process can only
/// own objects as its own user; only an elevated or system process can make
/// Administrators or SYSTEM the owner.
#[derive(Debug, PartialEq, Eq)]
enum PipeOwner {
    CurrentUser,
    Privileged,
    Other,
}

fn pipe_owner(pipe: HANDLE) -> Result<PipeOwner> {
    let mut owner = PSID::default();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let err = unsafe {
        GetSecurityInfo(
            pipe,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            Some(&mut sd),
        )
    };
    if err != ERROR_SUCCESS {
        bail!(
            "Could not read the owner of the vink pipe (error {})",
            err.0
        );
    }
    let me = current_token_user();
    let result = unsafe {
        if me
            .as_ref()
            .is_ok_and(|me| EqualSid(owner, sid_ptr(me)).is_ok())
        {
            PipeOwner::CurrentUser
        } else if IsWellKnownSid(owner, WinBuiltinAdministratorsSid).as_bool()
            || IsWellKnownSid(owner, WinLocalSystemSid).as_bool()
        {
            PipeOwner::Privileged
        } else {
            PipeOwner::Other
        }
    };
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    me?;
    Ok(result)
}

/// Accepts the server when it runs as this account, or when it is the
/// protected elevated copy (whose token a standard process may not open).
///
/// An elevated agent in the Child Session cannot even be opened from the
/// desktop session: its process DACL only admits administrators, SYSTEM and
/// its own logon session. Then the pipe's owner decides: a pipe owned by
/// Administrators or SYSTEM was created by an elevated process, which a
/// standard process cannot fake.
fn verify_server(pipe: HANDLE) -> Result<()> {
    let mut pid = 0u32;
    unsafe {
        GetNamedPipeServerProcessId(pipe, &mut pid)
            .context("GetNamedPipeServerProcessId failed")?;
    }
    let process = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(h) => OwnedHandle(h),
        Err(open_err) => {
            return match pipe_owner(pipe) {
                Ok(PipeOwner::CurrentUser | PipeOwner::Privileged) => Ok(()),
                Ok(PipeOwner::Other) => bail!(
                    "The vink pipe is served by another account (PID {pid}); refusing to connect."
                ),
                Err(e) => Err(e).context(format!(
                    "Could not inspect the process serving the vink pipe (PID {pid}): {open_err}"
                )),
            };
        }
    };

    let mut token = HANDLE::default();
    if unsafe { OpenProcessToken(process.0, TOKEN_QUERY, &mut token) }.is_ok() {
        let token = OwnedHandle(token);
        let server = token_user_sid(token.0)?;
        let me = current_token_user()?;
        if unsafe { EqualSid(sid_ptr(&server), sid_ptr(&me)) }.is_ok() {
            return Ok(());
        }
        bail!("The vink pipe is served by another account (PID {pid}); refusing to connect.");
    }

    let image = process_image_path(process.0);
    if let Some(image) = &image
        && same_path(image, &crate::autostart::elevated_exe_path())
    {
        return Ok(());
    }
    bail!(
        "The vink pipe is served by an unexpected process (PID {pid}, {}); refusing to connect.",
        image
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "unknown image".into())
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_pipe_admits_only_the_user_and_system() {
        let sddl = pipe_sddl(PipeAccess::CurrentUser, "S-1-5-21-1-2-3-1001");
        assert_eq!(
            sddl,
            "D:P(A;;GA;;;S-1-5-21-1-2-3-1001)(A;;GA;;;SY)S:(ML;;NW;;;ME)"
        );
        assert!(SecurityDescriptor::from_sddl(&sddl).is_ok());
    }

    #[test]
    fn admin_pipe_requires_high_integrity() {
        let sddl = pipe_sddl(PipeAccess::AdminsOnly, "ignored");
        assert!(sddl.contains("(A;;GA;;;BA)"));
        assert!(sddl.ends_with("S:(ML;;NW;;;HI)"));
        assert!(SecurityDescriptor::from_sddl(&sddl).is_ok());
    }

    #[test]
    fn pipe_name_is_scoped_to_the_user() {
        let name = pipe_name(47291).unwrap();
        assert!(name.starts_with(r"\\.\pipe\vink\S-1-"));
        assert!(name.ends_with(r"\47291"));
    }

    #[test]
    fn reads_and_writes_cross_on_one_connection() {
        let name = format!(r"\\.\pipe\vink-test-{}", std::process::id());
        let mut listener = PipeListener::bind(&name, PipeAccess::CurrentUser).unwrap();
        let server = std::thread::spawn(move || {
            let conn = std::sync::Arc::new(listener.accept().unwrap());
            // One thread waits to read while another writes.
            let reader = std::sync::Arc::clone(&conn);
            let read = std::thread::spawn(move || {
                let mut buf = [0u8; 5];
                reader
                    .read_exact(&mut buf, Some(Duration::from_secs(5)))
                    .unwrap();
                buf
            });
            std::thread::sleep(Duration::from_millis(50));
            conn.write_all(b"ready", Some(Duration::from_secs(5)))
                .unwrap();
            assert_eq!(&read.join().unwrap(), b"hello");
        });
        let client = Pipe::connect(&name, Duration::from_secs(5)).unwrap();
        let mut buf = [0u8; 5];
        client
            .read_exact(&mut buf, Some(Duration::from_secs(5)))
            .unwrap();
        assert_eq!(&buf, b"ready");
        client
            .write_all(b"hello", Some(Duration::from_secs(5)))
            .unwrap();
        server.join().unwrap();
    }

    #[test]
    fn a_pipe_we_create_has_a_trusted_owner() {
        let name = format!(r"\\.\pipe\vink-test-owner-{}", std::process::id());
        let mut listener = PipeListener::bind(&name, PipeAccess::CurrentUser).unwrap();
        let server = std::thread::spawn(move || {
            // The client may hang up before the accept completes.
            let _ = listener.accept();
        });
        let client = Pipe::connect(&name, Duration::from_secs(5)).unwrap();
        // This user when the tests run unelevated, Administrators when elevated (as in CI).
        let owner = pipe_owner(client.handle.0).unwrap();
        let expected = if crate::setup::is_current_process_elevated() {
            PipeOwner::Privileged
        } else {
            PipeOwner::CurrentUser
        };
        assert_eq!(owner, expected);
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn second_listener_on_the_same_name_fails() {
        let name = format!(r"\\.\pipe\vink-test-dup-{}", std::process::id());
        let _first = PipeListener::bind(&name, PipeAccess::CurrentUser).unwrap();
        assert!(PipeListener::bind(&name, PipeAccess::CurrentUser).is_err());
    }

    #[test]
    fn read_times_out_when_the_server_is_silent() {
        let name = format!(r"\\.\pipe\vink-test-silent-{}", std::process::id());
        let mut listener = PipeListener::bind(&name, PipeAccess::CurrentUser).unwrap();
        let server = std::thread::spawn(move || {
            let _conn = listener.accept().unwrap();
            std::thread::sleep(Duration::from_millis(800));
        });
        let client = Pipe::connect(&name, Duration::from_secs(5)).unwrap();
        let mut buf = [0u8; 1];
        let err = client
            .read_exact(&mut buf, Some(Duration::from_millis(200)))
            .unwrap_err();
        assert!(matches!(err, PipeError::TimedOut), "{err}");
        server.join().unwrap();
    }
}
