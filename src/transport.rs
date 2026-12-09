//! Named-pipe transport between vink clients and vink-agent.
//!
//! The agent serves `\\.\pipe\vink\<user SID>\<instance>`. The pipe's DACL
//! only admits the user who runs the agent (or, in admin-only mode,
//! administrators), so other accounts and low-integrity processes cannot send
//! requests. Clients refuse to talk to a pipe served by another account, and
//! connect at identification level so the server cannot impersonate them.

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::FromRawHandle;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_SUCCESS, HANDLE,
    HLOCAL, LocalFree, WAIT_TIMEOUT,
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
    CreateEventW, GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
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

struct SecurityDescriptor(PSECURITY_DESCRIPTOR);

// SAFETY: the descriptor is a private LocalAlloc allocation that is only read.
unsafe impl Send for SecurityDescriptor {}

impl SecurityDescriptor {
    fn from_sddl(sddl: &str) -> Result<Self> {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(sddl),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .with_context(|| format!("Invalid pipe security descriptor: {sddl}"))?;
        }
        Ok(Self(sd))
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
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.security.0.0,
            bInheritHandle: false.into(),
        };
        let mut open_mode = PIPE_ACCESS_DUPLEX;
        if first {
            open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        let h = unsafe {
            CreateNamedPipeW(
                &HSTRING::from(self.name.as_str()),
                open_mode,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                64 * 1024,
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
    pub fn accept(&mut self) -> Result<PipeConnection> {
        let current = match self.next.take() {
            Some(h) => h,
            None => self.create_instance(false)?,
        };
        if let Err(e) = unsafe { ConnectNamedPipe(current.0, None) }
            && e.code() != ERROR_PIPE_CONNECTED.to_hresult()
        {
            bail!("ConnectNamedPipe failed: {e}");
        }
        self.next = Some(self.create_instance(false)?);
        let handle = current.0;
        std::mem::forget(current);
        Ok(PipeConnection {
            file: unsafe { File::from_raw_handle(handle.0 as _) },
        })
    }
}

/// Server side of one client connection.
pub struct PipeConnection {
    file: File,
}

impl PipeConnection {
    pub fn read_line(&mut self) -> Result<String> {
        let mut reader = BufReader::new(&self.file);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        Ok(line)
    }

    pub fn write_line(&mut self, line: &str) -> Result<()> {
        self.file.write_all(line.as_bytes())?;
        self.file.write_all(b"\n")?;
        // Wait until the client has read the reply before the handle closes.
        unsafe {
            let _ = FlushFileBuffers(HANDLE(std::os::windows::io::AsRawHandle::as_raw_handle(
                &self.file,
            )));
        }
        Ok(())
    }
}

/// Client side of a connection, using overlapped I/O so reads can time out.
pub struct PipeClient {
    handle: OwnedHandle,
    event: OwnedHandle,
}

fn is_timeout(e: &windows::core::Error) -> bool {
    e.code() == HRESULT::from_win32(WAIT_TIMEOUT.0)
}

impl PipeClient {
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
        let event = unsafe { CreateEventW(None, true, false, None)? };
        Ok(Self {
            handle,
            event: OwnedHandle(event),
        })
    }

    fn wait_io(
        &self,
        ov: &mut OVERLAPPED,
        started: windows::core::Result<()>,
        timeout: Duration,
    ) -> Result<u32> {
        let mut n = 0u32;
        match started {
            Ok(()) => unsafe {
                GetOverlappedResult(self.handle.0, ov, &mut n, true)?;
            },
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                let ms = timeout.as_millis().min(u32::MAX as u128 - 1) as u32;
                if let Err(e) =
                    unsafe { GetOverlappedResultEx(self.handle.0, ov, &mut n, ms, false) }
                {
                    if is_timeout(&e) {
                        unsafe {
                            let _ = CancelIoEx(self.handle.0, Some(ov));
                            let _ = GetOverlappedResult(self.handle.0, ov, &mut n, true);
                        }
                        bail!(
                            "Timed out after {} ms waiting for vink-agent",
                            timeout.as_millis()
                        );
                    }
                    return Err(e.into());
                }
            }
            Err(e) => return Err(e.into()),
        }
        Ok(n)
    }

    fn overlapped(&self) -> OVERLAPPED {
        OVERLAPPED {
            hEvent: self.event.0,
            ..Default::default()
        }
    }

    pub fn write_line(&mut self, line: &str, timeout: Duration) -> Result<()> {
        let mut data = line.as_bytes().to_vec();
        data.push(b'\n');
        let mut written = 0usize;
        while written < data.len() {
            let mut ov = self.overlapped();
            let started =
                unsafe { WriteFile(self.handle.0, Some(&data[written..]), None, Some(&mut ov)) };
            let n = self.wait_io(&mut ov, started, timeout)?;
            if n == 0 {
                bail!("vink-agent closed the pipe while receiving the request");
            }
            written += n as usize;
        }
        Ok(())
    }

    pub fn read_line(&mut self, timeout: Duration) -> Result<String> {
        let deadline = Instant::now() + timeout;
        let mut out = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let mut ov = self.overlapped();
            let started = unsafe { ReadFile(self.handle.0, Some(&mut buf), None, Some(&mut ov)) };
            let n = match self.wait_io(&mut ov, started, left.max(Duration::from_millis(1))) {
                Ok(n) => n as usize,
                Err(e) if out.is_empty() => return Err(e),
                Err(_) => break,
            };
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
            if out.ends_with(b"\n") {
                break;
            }
        }
        String::from_utf8(out).context("vink-agent sent invalid UTF-8")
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
    fn round_trips_a_line_over_the_pipe() {
        let name = format!(r"\\.\pipe\vink-test-{}", std::process::id());
        let mut listener = PipeListener::bind(&name, PipeAccess::CurrentUser).unwrap();
        let server = std::thread::spawn(move || {
            let mut conn = listener.accept().unwrap();
            let line = conn.read_line().unwrap();
            conn.write_line(&format!("echo:{}", line.trim())).unwrap();
        });
        let mut client = PipeClient::connect(&name, Duration::from_secs(5)).unwrap();
        client.write_line("hello", Duration::from_secs(5)).unwrap();
        let reply = client.read_line(Duration::from_secs(5)).unwrap();
        assert_eq!(reply.trim(), "echo:hello");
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
        let client = PipeClient::connect(&name, Duration::from_secs(5)).unwrap();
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
        let mut client = PipeClient::connect(&name, Duration::from_secs(5)).unwrap();
        let err = client.read_line(Duration::from_millis(200)).unwrap_err();
        assert!(err.to_string().contains("Timed out"), "{err:#}");
        server.join().unwrap();
    }
}
