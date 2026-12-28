#![deny(warnings)]

pub mod client;
pub mod lan;
pub mod realtime;
pub mod supervision;

use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::os::raw::{c_char, c_uchar};
use std::str;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use thiserror::Error;
use tungstenite::handshake::server::{Request, Response};
use tungstenite::protocol::{Message, WebSocket, WebSocketConfig};
use tungstenite::{accept_hdr_with_config, Error as WebSocketError};

pub const ARCHIVE_MAGIC: [u8; 4] = *b"SGB1";
pub const ARCHIVE_VERSION: u16 = 1;
pub const MAX_FILES: usize = 256;
pub const MAX_PATH_BYTES: usize = 128;
pub const MAX_MIME_BYTES: usize = 64;
pub const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_TOTAL_BYTES: usize = 32 * 1024 * 1024;
pub const ABI_VERSION: u32 = 1;
pub const RELEASE_ID: &str = "stasis_network-0.1";
const RELEASE_ID_BYTES: &[u8] = b"stasis_network-0.1\0";
pub const MAX_SEATS: usize = 8;
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;
pub const MAX_BUFFERED_PAYLOAD: usize = 1024 * 1024;
pub const MAX_EVENT_RECORDS: usize = 256;
pub const MAX_HTTP_HEADER_BYTES: usize = 8 * 1024;
pub const SESSION_SECRET_BYTES: usize = 32;
pub const RESUME_CREDENTIAL_BYTES: usize = 16;
const SESSION_PATH: &str = "/session";
pub const ADVERTISE_IPV4_ENV: &str = "STASIS_NETWORK_ADVERTISE_IPV4";
pub const SUPERVISION_HANDLE_ENV: &str = "STASIS_NETWORK_SUPERVISION_HANDLE";
pub const SUPERVISION_CONTROL_HANDLE_ENV: &str = "STASIS_NETWORK_SUPERVISION_CONTROL_HANDLE";
pub const SUPERVISION_RESPONSE_HANDLE_ENV: &str = "STASIS_NETWORK_SUPERVISION_RESPONSE_HANDLE";
pub const SUPERVISION_CAPTURE_ROOT_ENV: &str = "STASIS_NETWORK_SUPERVISION_CAPTURE_ROOT";
pub const SUPERVISION_FRAME_MAGIC: &[u8] = b"STASIS-SUPERVISION/1\n";

#[cfg(windows)]
#[doc(hidden)]
pub mod supervision_windows {
    use std::ffi::{OsStr, OsString};
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::mem::{size_of, zeroed};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::MetadataExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::Path;
    use windows_sys::Win32::Foundation::{
        DuplicateHandle, SetHandleInformation, DUPLICATE_SAME_ACCESS, HANDLE_FLAG_INHERIT,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_PIPE};
    use windows_sys::Win32::System::JobObjects::{
        CreateJobObjectW, JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
        QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcess, GetExitCodeProcess,
        InitializeProcThreadAttributeList, TerminateProcess, UpdateProcThreadAttribute,
        WaitForSingleObject, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT,
        EXTENDED_STARTUPINFO_PRESENT, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
        PROC_THREAD_ATTRIBUTE_JOB_LIST, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    };
    use windows_sys::Win32::System::IO::CancelSynchronousIo;

    fn pipe_handles() -> io::Result<(OwnedHandle, OwnedHandle)> {
        let mut read = std::ptr::null_mut();
        let mut write = std::ptr::null_mut();
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: 1,
        };
        // SAFETY: valid writable outputs and attributes; successful handles are owned once.
        if unsafe { CreatePipe(&mut read, &mut write, &attributes, 4096) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe {
            (
                OwnedHandle::from_raw_handle(read),
                OwnedHandle::from_raw_handle(write),
            )
        })
    }

    fn inherit(handle: &OwnedHandle, enabled: bool) -> io::Result<()> {
        // SAFETY: the borrowed owned handle stays live through the call.
        if unsafe {
            SetHandleInformation(
                handle.as_raw_handle(),
                HANDLE_FLAG_INHERIT,
                if enabled { HANDLE_FLAG_INHERIT } else { 0 },
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn pipe_to_child() -> io::Result<(File, OwnedHandle)> {
        let (read, write) = pipe_handles()?;
        inherit(&read, false)?;
        Ok((File::from(read), write))
    }

    pub fn pipe_from_parent() -> io::Result<(OwnedHandle, File)> {
        let (read, write) = pipe_handles()?;
        inherit(&write, false)?;
        Ok((read, File::from(write)))
    }

    pub fn raw_handle(handle: &OwnedHandle) -> usize {
        handle.as_raw_handle() as usize
    }

    pub fn is_reparse_point(path: &Path) -> io::Result<bool> {
        let metadata = std::fs::symlink_metadata(path)?;
        Ok(metadata.file_attributes() & 0x400 != 0)
    }

    pub fn duplicate_stdout_file() -> io::Result<File> {
        let stdout = std::io::stdout();
        let source = stdout.as_raw_handle();
        if source.is_null() || source as isize == -1 {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "standard output is unavailable",
            ));
        }
        let process = unsafe { GetCurrentProcess() };
        let mut duplicate = std::ptr::null_mut();
        if unsafe {
            DuplicateHandle(
                process,
                source,
                process,
                &mut duplicate,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: DuplicateHandle returned one independent handle to the stdout pipe.
        Ok(File::from(unsafe {
            OwnedHandle::from_raw_handle(duplicate)
        }))
    }

    pub fn cancel_synchronous_io(thread: &std::thread::JoinHandle<()>) -> io::Result<()> {
        if unsafe { CancelSynchronousIo(thread.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn take_inherited_pipe(name: &str) -> io::Result<File> {
        let raw = std::env::var(name)
            .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "missing inherited pipe"))?;
        std::env::remove_var(name);
        let raw = parse_pipe_handle(&raw)?;
        let handle = raw as windows_sys::Win32::Foundation::HANDLE;
        if unsafe { GetFileType(handle) } != FILE_TYPE_PIPE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "inherited handle is not a pipe",
            ));
        }
        if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(handle) };
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "inherited pipe could not be secured",
            ));
        }
        // SAFETY: the environment transferred sole ownership of this validated handle.
        let owned = unsafe { OwnedHandle::from_raw_handle(handle) };
        Ok(File::from(owned))
    }

    pub fn validate_inherited_pipes(names: &[&str]) -> io::Result<()> {
        let values = names
            .iter()
            .map(|name| {
                std::env::var(name)
                    .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "missing inherited pipe"))
            })
            .collect::<io::Result<Vec<_>>>()?;
        let handles = parse_unique_pipe_handles(&values)?;
        for raw in handles {
            let handle = raw as windows_sys::Win32::Foundation::HANDLE;
            if unsafe { GetFileType(handle) } != FILE_TYPE_PIPE {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "inherited handle is not a pipe",
                ));
            }
        }
        Ok(())
    }

    fn parse_pipe_handle(value: &str) -> io::Result<usize> {
        let raw = value
            .parse::<usize>()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid inherited pipe"))?;
        if raw <= 2 || raw == usize::MAX {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid inherited pipe",
            ));
        }
        Ok(raw)
    }

    fn parse_unique_pipe_handles(values: &[String]) -> io::Result<Vec<usize>> {
        let handles = values
            .iter()
            .map(|value| parse_pipe_handle(value))
            .collect::<io::Result<Vec<_>>>()?;
        let unique = handles
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>();
        if unique.len() != handles.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "inherited pipe handles must be distinct",
            ));
        }
        Ok(handles)
    }

    pub struct Process {
        handle: OwnedHandle,
        id: u32,
    }

    impl Process {
        pub fn id(&self) -> u32 {
            self.id
        }

        pub fn try_wait(&self) -> io::Result<Option<u32>> {
            // SAFETY: handle owns a process and remains live through both calls.
            match unsafe { WaitForSingleObject(self.handle.as_raw_handle(), 0) } {
                WAIT_TIMEOUT => Ok(None),
                WAIT_OBJECT_0 => {
                    let mut code = 0;
                    if unsafe { GetExitCodeProcess(self.handle.as_raw_handle(), &mut code) } == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(Some(code))
                }
                _ => Err(io::Error::last_os_error()),
            }
        }

        pub fn terminate(&self) -> io::Result<()> {
            // SAFETY: this wrapper owns the live process handle.
            if unsafe { TerminateProcess(self.handle.as_raw_handle(), 1) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
    }

    pub struct Job(OwnedHandle);

    impl Job {
        pub fn new() -> io::Result<Self> {
            // SAFETY: null optional attributes/name create an unnamed, non-inheritable job.
            let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: successful creation returns one owned job handle.
            let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
            // SAFETY: the Win32 information structure permits zero initialization.
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if unsafe {
                SetInformationJobObject(
                    raw,
                    JobObjectExtendedLimitInformation,
                    (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(handle))
        }

        pub fn terminate(&self) -> io::Result<()> {
            // SAFETY: this wrapper owns the live job handle.
            if unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        pub fn active_processes(&self) -> io::Result<u32> {
            // SAFETY: zero-initializable output lives through the query, with its exact size.
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { zeroed() };
            if unsafe {
                QueryInformationJobObject(
                    self.0.as_raw_handle(),
                    JobObjectBasicAccountingInformation,
                    (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                    size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    std::ptr::null_mut(),
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(info.ActiveProcesses)
        }

        pub fn spawn(
            &self,
            program: &Path,
            args: &[String],
            overrides: &[(OsString, OsString)],
            stdin: Option<&OwnedHandle>,
            stdout: Option<&OwnedHandle>,
            extra_inherited: &[&OwnedHandle],
        ) -> io::Result<Process> {
            let application = wide(program.as_os_str())?;
            let mut command = quote(program.as_os_str())?;
            for arg in args {
                command.push(b' ' as u16);
                command.extend(quote(OsStr::new(arg))?);
            }
            command.push(0);
            let environment = environment(overrides)?;
            let null: OwnedHandle = OpenOptions::new()
                .read(true)
                .write(true)
                .open("NUL")?
                .into();
            inherit(&null, true)?;
            let input = stdin.unwrap_or(&null).as_raw_handle();
            let output = stdout.unwrap_or(&null).as_raw_handle();
            let mut handles = vec![input, output, null.as_raw_handle()];
            handles.extend(extra_inherited.iter().map(|handle| handle.as_raw_handle()));
            handles.sort_unstable();
            handles.dedup();
            let jobs = [self.0.as_raw_handle()];
            let mut bytes = 0;
            // SAFETY: first call computes storage; usize backing gives pointer alignment.
            unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 2, 0, &mut bytes) };
            if bytes == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
            let list = storage.as_mut_ptr().cast();
            if unsafe { InitializeProcThreadAttributeList(list, 2, 0, &mut bytes) } == 0 {
                return Err(io::Error::last_os_error());
            }
            // Storage, handles and jobs outlive the initialized attribute list and launch.
            let result = (|| {
                for (attribute, values) in [
                    (PROC_THREAD_ATTRIBUTE_HANDLE_LIST, handles.as_slice()),
                    (PROC_THREAD_ATTRIBUTE_JOB_LIST, jobs.as_slice()),
                ] {
                    if unsafe {
                        UpdateProcThreadAttribute(
                            list,
                            0,
                            attribute as usize,
                            values.as_ptr().cast(),
                            std::mem::size_of_val(values),
                            std::ptr::null_mut(),
                            std::ptr::null(),
                        )
                    } == 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                }
                let mut startup: STARTUPINFOEXW = unsafe { zeroed() };
                startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
                startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
                startup.StartupInfo.hStdInput = input;
                startup.StartupInfo.hStdOutput = output;
                startup.StartupInfo.hStdError = null.as_raw_handle();
                startup.lpAttributeList = list;
                let mut info: PROCESS_INFORMATION = unsafe { zeroed() };
                // JOB_LIST attaches atomically, before any code can spawn descendants.
                if unsafe {
                    CreateProcessW(
                        application.as_ptr(),
                        command.as_mut_ptr(),
                        std::ptr::null(),
                        std::ptr::null(),
                        1,
                        EXTENDED_STARTUPINFO_PRESENT
                            | CREATE_UNICODE_ENVIRONMENT
                            | CREATE_NO_WINDOW,
                        environment.as_ptr().cast(),
                        std::ptr::null(),
                        &startup.StartupInfo,
                        &mut info,
                    )
                } == 0
                {
                    return Err(io::Error::last_os_error());
                }
                let handle = unsafe { OwnedHandle::from_raw_handle(info.hProcess) };
                let _thread = unsafe { OwnedHandle::from_raw_handle(info.hThread) };
                Ok(Process {
                    handle,
                    id: info.dwProcessId,
                })
            })();
            unsafe { DeleteProcThreadAttributeList(list) };
            result
        }
    }

    fn wide(value: &OsStr) -> io::Result<Vec<u16>> {
        let mut result: Vec<_> = value.encode_wide().collect();
        if result.contains(&0) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "embedded NUL"));
        }
        result.push(0);
        Ok(result)
    }

    fn quote(value: &OsStr) -> io::Result<Vec<u16>> {
        let mut value = wide(value)?;
        value.pop();
        let mut result = vec![34];
        let mut slashes = 0;
        for unit in value {
            if unit == 92 {
                slashes += 1;
                continue;
            }
            result.extend(std::iter::repeat_n(
                92,
                if unit == 34 { slashes * 2 + 1 } else { slashes },
            ));
            slashes = 0;
            result.push(unit);
        }
        result.extend(std::iter::repeat_n(92, slashes * 2));
        result.push(34);
        Ok(result)
    }

    fn environment(overrides: &[(OsString, OsString)]) -> io::Result<Vec<u16>> {
        let mut vars = std::collections::BTreeMap::new();
        for (key, value) in std::env::vars_os() {
            vars.insert(key.to_string_lossy().to_uppercase(), (key, value));
        }
        // Only the authority's explicit override may receive a readiness handle.
        vars.remove(super::SUPERVISION_HANDLE_ENV);
        for (key, value) in overrides {
            if key.is_empty() || key.encode_wide().any(|unit| unit == 61 || unit == 0) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid environment key",
                ));
            }
            vars.insert(
                key.to_string_lossy().to_uppercase(),
                (key.clone(), value.clone()),
            );
        }
        let mut block = Vec::new();
        for (key, value) in vars.into_values() {
            let mut entry = key;
            entry.push("=");
            entry.push(value);
            block.extend(wide(&entry)?);
        }
        if block.is_empty() {
            block.push(0);
        }
        block.push(0);
        Ok(block)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn windows_arguments_escape_quotes_and_trailing_slashes() {
            for (input, expected) in [
                ("", "\"\""),
                ("a b", "\"a b\""),
                ("a\"b", "\"a\\\"b\""),
                ("a\\", "\"a\\\\\""),
                ("a\\\"b", "\"a\\\\\\\"b\""),
            ] {
                assert_eq!(
                    String::from_utf16(&quote(OsStr::new(input)).unwrap()).unwrap(),
                    expected
                );
            }
            assert!(quote(OsStr::new("a\0b")).is_err());
        }

        #[test]
        fn environment_override_is_unique_and_double_terminated() {
            let block = environment(&[
                (OsString::from("Path"), OsString::from("first-path")),
                (OsString::from("PATH"), OsString::from("second-path")),
                (OsString::from("STASIS_TEST_ENV"), OsString::from("first")),
                (OsString::from("stasis_test_env"), OsString::from("second")),
            ])
            .unwrap();
            assert!(block.ends_with(&[0, 0]));
            let text = String::from_utf16_lossy(&block).to_lowercase();
            assert_eq!(text.matches("stasis_test_env=").count(), 1);
            assert_eq!(
                text.split('\0')
                    .filter(|entry| entry.starts_with("path="))
                    .count(),
                1
            );
            assert!(text.contains("stasis_test_env=second\0"));
            assert!(environment(&[(OsString::from("a=b"), OsString::from("value"))]).is_err());
        }

        #[test]
        fn inherited_pipe_values_reject_aliases_and_pseudo_handles() {
            assert!(parse_pipe_handle("0").is_err());
            assert!(parse_pipe_handle("1").is_err());
            assert!(parse_pipe_handle("2").is_err());
            assert!(parse_pipe_handle(&usize::MAX.to_string()).is_err());
            assert!(parse_pipe_handle("not-a-handle").is_err());
            assert_eq!(
                parse_unique_pipe_handles(&["12".into(), "13".into(), "14".into()]).unwrap(),
                vec![12, 13, 14]
            );
            for values in [
                vec!["12".into(), "12".into(), "13".into()],
                vec!["12".into(), "13".into(), "12".into()],
                vec!["12".into(), "13".into(), "-1".into()],
                vec!["12".into(), "13".into(), usize::MAX.to_string()],
            ] {
                assert!(parse_unique_pipe_handles(&values).is_err());
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum EventKind {
    Connected = 1,
    HttpRequest = 2,
    Message = 3,
    Disconnected = 4,
    Rejected = 5,
    Overflow = 6,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkEvent {
    pub kind: EventKind,
    pub connection: u32,
    pub payload: Vec<u8>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkError {
    InvalidArgument,
    AlreadyStopped,
    QueueFull,
    Io,
}

pub fn fill_session_secret(out: &mut [u8]) -> Result<(), NetworkError> {
    if out.len() < 16 {
        return Err(NetworkError::InvalidArgument);
    }
    getrandom::fill(out).map_err(|_| NetworkError::Io)
}

fn positive_seed_from_bytes(bytes: [u8; 4]) -> i32 {
    let value = u32::from_le_bytes(bytes) & 0x7fff_ffff;
    if value == 0 {
        1
    } else {
        value as i32
    }
}

/// Obtain the hidden deterministic-game seed at the native adapter boundary.
/// A failed OS CSPRNG call is reported as zero; callers must not substitute a
/// clock, tick count, or client-provided value.
pub fn random_game_seed() -> i32 {
    let mut bytes = [0_u8; 4];
    if getrandom::fill(&mut bytes).is_err() {
        return 0;
    }
    positive_seed_from_bytes(bytes)
}

#[derive(Clone)]
pub struct HostOptions {
    pub bind_addr: IpAddr,
    pub port: u16,
    pub bundle: StaticBundle,
    pub expected_origin: Option<String>,
    pub session_secret: Vec<u8>,
    pub max_connections: usize,
    pub max_buffered_bytes: usize,
}
impl HostOptions {
    pub fn loopback(port: u16, bundle: StaticBundle) -> Result<Self, NetworkError> {
        let mut secret = vec![0; SESSION_SECRET_BYTES];
        fill_session_secret(&mut secret)?;
        Ok(Self {
            bind_addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port,
            bundle,
            expected_origin: None,
            session_secret: secret,
            max_connections: MAX_SEATS,
            max_buffered_bytes: MAX_BUFFERED_PAYLOAD,
        })
    }
    fn validate(&self) -> Result<(), NetworkError> {
        if self.session_secret.len() < 16
            || self.session_secret.len() > 64
            || self.max_connections == 0
            || self.max_connections > MAX_SEATS
            || self.max_buffered_bytes < MAX_MESSAGE_BYTES
            || self.max_buffered_bytes > MAX_BUFFERED_PAYLOAD
        {
            return Err(NetworkError::InvalidArgument);
        }
        Ok(())
    }
}

impl fmt::Debug for HostOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HostOptions")
            .field("bind_addr", &self.bind_addr)
            .field("port", &self.port)
            .field("bundle", &self.bundle)
            .field("expected_origin", &self.expected_origin)
            .field("session_secret", &"[REDACTED]")
            .field("max_connections", &self.max_connections)
            .field("max_buffered_bytes", &self.max_buffered_bytes)
            .finish()
    }
}

enum HostCommand {
    Send { connection: u32, payload: Vec<u8> },
    Stop,
}
#[derive(Debug, Clone, Copy)]
struct ResumeRecord {
    handle: u32,
    active: bool,
}
struct Shared {
    stopped: AtomicBool,
    next_connection: AtomicU32,
    active_connections: AtomicUsize,
    buffered_bytes: AtomicUsize,
    overflow_count: AtomicUsize,
    max_connections: usize,
    max_buffered_bytes: usize,
    session_secret: Vec<u8>,
    expected_origin: Option<String>,
    bundle: StaticBundle,
    events: SyncSender<NetworkEvent>,
    writers: Mutex<HashMap<u32, SyncSender<Vec<u8>>>>,
    resume_credentials: Mutex<HashMap<[u8; RESUME_CREDENTIAL_BYTES], ResumeRecord>>,
}
pub struct NetworkHost {
    shared: Arc<Shared>,
    commands: SyncSender<HostCommand>,
    events: Receiver<NetworkEvent>,
    thread: Option<JoinHandle<()>>,
    address: SocketAddr,
    advertise_ipv4: Option<Ipv4Addr>,
}

/// Native UI data for a running LAN host.
///
/// Debug output contains only the display URL. The pairing secret is
/// materialized solely by [`JoinCard::copy_url`].
pub struct JoinCard<'a> {
    display_url: String,
    host: &'a NetworkHost,
}

impl JoinCard<'_> {
    pub fn display_url(&self) -> &str {
        &self.display_url
    }

    pub fn copy_url(&self) -> String {
        format!(
            "{}#secret={}",
            self.display_url,
            hex_encode(&self.host.shared.session_secret)
        )
    }
}

impl fmt::Debug for JoinCard<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JoinCard")
            .field("display_url", &self.display_url)
            .field("copy_url", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum BundleError {
    #[error("bundle header is truncated")]
    Truncated,
    #[error("bundle magic or version is invalid")]
    Header,
    #[error("bundle file count is invalid")]
    FileCount,
    #[error("bundle path is invalid")]
    Path,
    #[error("bundle MIME type is invalid")]
    Mime,
    #[error("bundle file length is invalid")]
    Length,
    #[error("bundle contains duplicate paths")]
    Duplicate,
    #[error("bundle has trailing bytes")]
    Trailing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleFile {
    pub path: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticBundle {
    files: BTreeMap<String, BundleFile>,
}

impl StaticBundle {
    pub fn new(files: Vec<BundleFile>) -> Result<Self, BundleError> {
        if files.is_empty() || files.len() > MAX_FILES {
            return Err(BundleError::FileCount);
        }
        let mut total = 0usize;
        let mut map = BTreeMap::new();
        for file in files {
            validate_path(&file.path)?;
            validate_mime(&file.mime)?;
            if file.bytes.len() > MAX_FILE_BYTES {
                return Err(BundleError::Length);
            }
            total = total
                .checked_add(file.bytes.len())
                .ok_or(BundleError::Length)?;
            if total > MAX_TOTAL_BYTES {
                return Err(BundleError::Length);
            }
            if map.insert(file.path.clone(), file).is_some() {
                return Err(BundleError::Duplicate);
            }
        }
        Ok(Self { files: map })
    }

    pub fn get(&self, path: &str) -> Option<&BundleFile> {
        self.files.get(path)
    }

    pub fn files(&self) -> impl Iterator<Item = &BundleFile> {
        self.files.values()
    }

    pub fn encode(&self) -> Result<Vec<u8>, BundleError> {
        let mut out = Vec::new();
        out.extend_from_slice(&ARCHIVE_MAGIC);
        out.extend_from_slice(&ARCHIVE_VERSION.to_be_bytes());
        out.extend_from_slice(&(self.files.len() as u16).to_be_bytes());
        for file in self.files.values() {
            let path = file.path.as_bytes();
            let mime = file.mime.as_bytes();
            out.extend_from_slice(&(path.len() as u16).to_be_bytes());
            out.extend_from_slice(&(mime.len() as u16).to_be_bytes());
            out.extend_from_slice(&(file.bytes.len() as u32).to_be_bytes());
            out.extend_from_slice(path);
            out.extend_from_slice(mime);
            out.extend_from_slice(&file.bytes);
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, BundleError> {
        let mut cursor = Cursor { bytes, offset: 0 };
        if cursor.take(4)? != ARCHIVE_MAGIC {
            return Err(BundleError::Header);
        }
        if cursor.u16()? != ARCHIVE_VERSION {
            return Err(BundleError::Header);
        }
        let count = cursor.u16()? as usize;
        if count == 0 || count > MAX_FILES {
            return Err(BundleError::FileCount);
        }
        let mut files = Vec::with_capacity(count);
        for _ in 0..count {
            let path_len = cursor.u16()? as usize;
            let mime_len = cursor.u16()? as usize;
            let byte_len = cursor.u32()? as usize;
            if path_len == 0
                || path_len > MAX_PATH_BYTES
                || mime_len == 0
                || mime_len > MAX_MIME_BYTES
                || byte_len > MAX_FILE_BYTES
            {
                return Err(BundleError::Length);
            }
            let path = str::from_utf8(cursor.take(path_len)?)
                .map_err(|_| BundleError::Path)?
                .to_string();
            let mime = str::from_utf8(cursor.take(mime_len)?)
                .map_err(|_| BundleError::Mime)?
                .to_string();
            validate_path(&path)?;
            validate_mime(&mime)?;
            files.push(BundleFile {
                path,
                mime,
                bytes: cursor.take(byte_len)?.to_vec(),
            });
        }
        if cursor.offset != bytes.len() {
            return Err(BundleError::Trailing);
        }
        StaticBundle::new(files)
    }
}

struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8], BundleError> {
        let end = self
            .offset
            .checked_add(length)
            .ok_or(BundleError::Truncated)?;
        let result = self
            .bytes
            .get(self.offset..end)
            .ok_or(BundleError::Truncated)?;
        self.offset = end;
        Ok(result)
    }

    fn u16(&mut self) -> Result<u16, BundleError> {
        Ok(u16::from_be_bytes(
            self.take(2)?
                .try_into()
                .map_err(|_| BundleError::Truncated)?,
        ))
    }

    fn u32(&mut self) -> Result<u32, BundleError> {
        Ok(u32::from_be_bytes(
            self.take(4)?
                .try_into()
                .map_err(|_| BundleError::Truncated)?,
        ))
    }
}

fn validate_path(path: &str) -> Result<(), BundleError> {
    if path.is_empty()
        || path.len() > MAX_PATH_BYTES
        || path.starts_with('/')
        || path.contains('\\')
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || !path.is_ascii()
    {
        return Err(BundleError::Path);
    }
    Ok(())
}

fn validate_mime(mime: &str) -> Result<(), BundleError> {
    if mime.is_empty()
        || mime.len() > MAX_MIME_BYTES
        || !mime.is_ascii()
        || mime.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
    {
        return Err(BundleError::Mime);
    }
    Ok(())
}

impl NetworkHost {
    pub fn bind(port: u16, bundle: StaticBundle) -> Result<Self, NetworkError> {
        Self::bind_with_options(HostOptions::loopback(port, bundle)?)
    }
    pub fn bind_with_options(options: HostOptions) -> Result<Self, NetworkError> {
        Self::bind_with_advertised_ipv4(options, None)
    }
    /// Binds a host with an explicit address for native join-card display.
    ///
    /// Passing `None` checks [`ADVERTISE_IPV4_ENV`] when the listener binds a
    /// wildcard address, then falls back to routing-table selection.
    pub fn bind_with_advertised_ipv4(
        options: HostOptions,
        advertise_ipv4: Option<Ipv4Addr>,
    ) -> Result<Self, NetworkError> {
        options.validate()?;
        if advertise_ipv4.is_some_and(|ip| !is_advertisable(ip)) {
            return Err(NetworkError::InvalidArgument);
        }
        let advertise_ipv4 = resolve_advertised_ipv4(&options, advertise_ipv4)?;
        let listener = TcpListener::bind(SocketAddr::new(options.bind_addr, options.port))
            .map_err(|_| NetworkError::Io)?;
        listener
            .set_nonblocking(true)
            .map_err(|_| NetworkError::Io)?;
        let address = listener.local_addr().map_err(|_| NetworkError::Io)?;
        let (event_tx, event_rx) = mpsc::sync_channel(MAX_EVENT_RECORDS);
        let (command_tx, command_rx) = mpsc::sync_channel(MAX_EVENT_RECORDS);
        let shared = Arc::new(Shared {
            stopped: AtomicBool::new(false),
            next_connection: AtomicU32::new(1),
            active_connections: AtomicUsize::new(0),
            buffered_bytes: AtomicUsize::new(0),
            overflow_count: AtomicUsize::new(0),
            max_connections: options.max_connections,
            max_buffered_bytes: options.max_buffered_bytes,
            session_secret: options.session_secret.clone(),
            expected_origin: options.expected_origin.clone(),
            bundle: options.bundle.clone(),
            events: event_tx,
            writers: Mutex::new(HashMap::new()),
            resume_credentials: Mutex::new(HashMap::new()),
        });
        let thread_shared = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("stasis-network-listener".into())
            .spawn(move || listener_loop(listener, thread_shared, command_rx))
            .map_err(|_| NetworkError::Io)?;
        Ok(Self {
            shared,
            commands: command_tx,
            events: event_rx,
            thread: Some(thread),
            address,
            advertise_ipv4,
        })
    }
    pub fn address(&self) -> SocketAddr {
        self.address
    }
    pub fn session_secret(&self) -> &[u8] {
        &self.shared.session_secret
    }
    pub fn join_url(&self) -> String {
        self.join_card().copy_url()
    }
    pub fn join_card(&self) -> JoinCard<'_> {
        let host = self
            .advertise_ipv4
            .map(|ip| ip.to_string())
            .unwrap_or_else(|| self.address.ip().to_string());
        JoinCard {
            display_url: format!("http://{}:{}/", host, self.address.port()),
            host: self,
        }
    }
    pub fn status(&self) -> u32 {
        if self.shared.stopped.load(Ordering::Acquire) {
            0
        } else {
            1
        }
    }
    pub fn overflow_count(&self) -> usize {
        self.shared.overflow_count.load(Ordering::Acquire)
    }
    pub fn poll(&self) -> Option<NetworkEvent> {
        let event = self.events.try_recv().ok()?;
        release(&self.shared, event.payload.len());
        Some(event)
    }
    pub fn send(&self, connection: u32, payload: &[u8]) -> Result<(), NetworkError> {
        if payload.len() > MAX_MESSAGE_BYTES {
            return Err(NetworkError::InvalidArgument);
        }
        reserve(&self.shared, payload.len())?;
        match self.commands.try_send(HostCommand::Send {
            connection,
            payload: payload.to_vec(),
        }) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => {
                release(&self.shared, payload.len());
                note_overflow(&self.shared, connection);
                Err(NetworkError::QueueFull)
            }
            Err(TrySendError::Disconnected(_)) => {
                release(&self.shared, payload.len());
                Err(NetworkError::AlreadyStopped)
            }
        }
    }
    pub fn stop(&mut self) -> Result<(), NetworkError> {
        if self.shared.stopped.swap(true, Ordering::AcqRel) {
            return Err(NetworkError::AlreadyStopped);
        }
        let _ = self.commands.try_send(HostCommand::Stop);
        if let Some(thread) = self.thread.take() {
            thread.join().map_err(|_| NetworkError::Io)?;
        }
        Ok(())
    }
}
impl Drop for NetworkHost {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn resolve_advertised_ipv4(
    options: &HostOptions,
    advertise_ipv4: Option<Ipv4Addr>,
) -> Result<Option<Ipv4Addr>, NetworkError> {
    resolve_advertised_ipv4_with(
        options.bind_addr,
        advertise_ipv4,
        || std::env::var_os(ADVERTISE_IPV4_ENV),
        lan::native_lan_ipv4,
    )
}

fn resolve_advertised_ipv4_with(
    bind_addr: IpAddr,
    advertise_ipv4: Option<Ipv4Addr>,
    environment: impl FnOnce() -> Option<std::ffi::OsString>,
    enumerate: impl FnOnce() -> Result<Ipv4Addr, lan::LanAddressError>,
) -> Result<Option<Ipv4Addr>, NetworkError> {
    if !bind_addr.is_unspecified() {
        return Ok(None);
    }
    if let Some(ip) = advertise_ipv4 {
        return Ok(Some(ip));
    }
    if let Some(value) = environment() {
        let value = value.to_str().ok_or(NetworkError::InvalidArgument)?;
        return parse_advertise_ipv4(value).map(Some);
    }
    enumerate().map(Some).map_err(|_| NetworkError::Io)
}

fn parse_advertise_ipv4(value: &str) -> Result<Ipv4Addr, NetworkError> {
    let ip = value
        .parse::<Ipv4Addr>()
        .map_err(|_| NetworkError::InvalidArgument)?;
    if is_advertisable(ip) {
        Ok(ip)
    } else {
        Err(NetworkError::InvalidArgument)
    }
}

fn is_advertisable(ip: Ipv4Addr) -> bool {
    !ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast()
}

fn reserve(shared: &Shared, amount: usize) -> Result<(), NetworkError> {
    loop {
        let current = shared.buffered_bytes.load(Ordering::Acquire);
        if amount > shared.max_buffered_bytes.saturating_sub(current) {
            return Err(NetworkError::QueueFull);
        }
        if shared
            .buffered_bytes
            .compare_exchange(
                current,
                current + amount,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            return Ok(());
        }
    }
}
fn release(shared: &Shared, amount: usize) {
    shared.buffered_bytes.fetch_sub(amount, Ordering::AcqRel);
}
fn note_overflow(shared: &Shared, connection: u32) {
    shared.overflow_count.fetch_add(1, Ordering::AcqRel);
    let _ = shared.events.try_send(NetworkEvent {
        kind: EventKind::Overflow,
        connection,
        payload: Vec::new(),
    });
}
fn publish(shared: &Shared, event: NetworkEvent) {
    let length = event.payload.len();
    if length > 0 && reserve(shared, length).is_err() {
        note_overflow(shared, event.connection);
        return;
    }
    if shared.events.try_send(event).is_err() {
        shared.overflow_count.fetch_add(1, Ordering::AcqRel);
        release(shared, length);
    }
}
fn claim_resume(
    shared: &Shared,
    credential: [u8; RESUME_CREDENTIAL_BYTES],
) -> Result<u32, NetworkError> {
    let mut records = shared
        .resume_credentials
        .lock()
        .map_err(|_| NetworkError::Io)?;
    if let Some(record) = records.get_mut(&credential) {
        if record.active {
            return Err(NetworkError::QueueFull);
        }
        record.active = true;
        return Ok(record.handle);
    }
    if records.len() >= MAX_SEATS {
        return Err(NetworkError::QueueFull);
    }
    let mut handle = shared.next_connection.fetch_add(1, Ordering::Relaxed);
    if handle == 0 {
        handle = shared.next_connection.fetch_add(1, Ordering::Relaxed);
    }
    records.insert(
        credential,
        ResumeRecord {
            handle,
            active: true,
        },
    );
    Ok(handle)
}
fn release_resume(shared: &Shared, handle: u32) {
    if let Ok(mut records) = shared.resume_credentials.lock() {
        if let Some(record) = records.values_mut().find(|r| r.handle == handle) {
            record.active = false;
        }
    }
}

fn listener_loop(listener: TcpListener, shared: Arc<Shared>, commands: Receiver<HostCommand>) {
    let mut workers = Vec::new();
    loop {
        match commands.try_recv() {
            Ok(HostCommand::Send {
                connection,
                payload,
            }) => {
                let payload_length = payload.len();
                let sender = shared
                    .writers
                    .lock()
                    .ok()
                    .and_then(|w| w.get(&connection).cloned());
                match sender {
                    Some(sender) => match sender.try_send(payload) {
                        Ok(()) => {}
                        Err(TrySendError::Full(payload)) => {
                            release(&shared, payload.len());
                            note_overflow(&shared, connection);
                        }
                        Err(TrySendError::Disconnected(payload)) => {
                            release(&shared, payload.len());
                            publish(
                                &shared,
                                NetworkEvent {
                                    kind: EventKind::Rejected,
                                    connection,
                                    payload: Vec::new(),
                                },
                            );
                        }
                    },
                    None => {
                        release(&shared, payload_length);
                        publish(
                            &shared,
                            NetworkEvent {
                                kind: EventKind::Rejected,
                                connection,
                                payload: Vec::new(),
                            },
                        );
                    }
                }
            }
            Ok(HostCommand::Stop) | Err(TryRecvError::Disconnected) => break,
            Err(TryRecvError::Empty) => {}
        }
        match listener.accept() {
            Ok((stream, peer)) => {
                if shared.active_connections.load(Ordering::Acquire) >= shared.max_connections {
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                    note_overflow(&shared, 0);
                    continue;
                }
                shared.active_connections.fetch_add(1, Ordering::AcqRel);
                let id = shared.next_connection.fetch_add(1, Ordering::Relaxed);
                let worker_shared = Arc::clone(&shared);
                match thread::Builder::new()
                    .name(format!("stasis-network-connection-{id}"))
                    .spawn(move || connection_loop(stream, peer, id, worker_shared))
                {
                    Ok(worker) => workers.push(worker),
                    Err(_) => {
                        shared.active_connections.fetch_sub(1, Ordering::AcqRel);
                    }
                }
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(2))
            }
            Err(_) => break,
        }
        if shared.stopped.load(Ordering::Acquire) {
            break;
        }
    }
    for worker in workers {
        let _ = worker.join();
    }
}

fn connection_loop(mut stream: TcpStream, peer: SocketAddr, id: u32, shared: Arc<Shared>) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let mut request = vec![0; MAX_HTTP_HEADER_BYTES];
    let header_length = loop {
        if shared.stopped.load(Ordering::Acquire) {
            finish(&shared);
            return;
        }
        match stream.peek(&mut request) {
            Ok(0) => {
                finish(&shared);
                return;
            }
            Ok(read) => {
                if let Some(end) = request[..read].windows(4).position(|w| w == b"\r\n\r\n") {
                    break end + 4;
                }
                if read == request.len() {
                    publish(
                        &shared,
                        NetworkEvent {
                            kind: EventKind::Rejected,
                            connection: id,
                            payload: Vec::new(),
                        },
                    );
                    finish(&shared);
                    return;
                }
            }
            Err(error)
                if error.kind() == ErrorKind::WouldBlock || error.kind() == ErrorKind::TimedOut =>
            {
                continue
            }
            Err(_) => {
                finish(&shared);
                return;
            }
        }
    };
    let text = String::from_utf8_lossy(&request[..header_length]);
    let first = text.lines().next().unwrap_or_default();
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let path = parts.next().unwrap_or_default();
    let websocket_request = path == SESSION_PATH
        && text.lines().any(|line| {
            line.split_once(':')
                .map(|(n, v)| {
                    n.trim().eq_ignore_ascii_case("upgrade")
                        && v.split(',')
                            .any(|t| t.trim().eq_ignore_ascii_case("websocket"))
                })
                .unwrap_or(false)
        });
    if !websocket_request {
        let mut consumed = vec![0; header_length];
        if stream.read_exact(&mut consumed).is_err() {
            finish(&shared);
            return;
        }
    }
    if method != "GET" {
        write_http(
            &mut stream,
            404,
            "text/plain; charset=utf-8",
            b"not found\n",
        );
        publish(
            &shared,
            NetworkEvent {
                kind: EventKind::Rejected,
                connection: id,
                payload: Vec::new(),
            },
        );
        finish(&shared);
        return;
    }
    if websocket_request {
        let config = WebSocketConfig::default()
            .read_buffer_size(8 * 1024)
            .write_buffer_size(0)
            // Tungstenite budgets the complete frame. A 64 KiB server message
            // uses two header bytes and an eight-byte extended length.
            .max_write_buffer_size(MAX_MESSAGE_BYTES + 10)
            .max_message_size(Some(MAX_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_MESSAGE_BYTES));
        let origin = shared.expected_origin.clone();
        let secret = shared.session_secret.clone();
        let claimed_handle = Arc::new(Mutex::new(None));
        let callback_handle = Arc::clone(&claimed_handle);
        let callback_shared = Arc::clone(&shared);
        let callback = move |request: &Request, mut response: Response| {
            let credential = validate_request(request, origin.as_deref(), &secret)?;
            let handle = claim_resume(&callback_shared, credential).map_err(|_| {
                Response::builder()
                    .status(403)
                    .body(Some("resume credential unavailable".to_string()))
                    .expect("response")
            })?;
            if let Ok(mut claimed) = callback_handle.lock() {
                *claimed = Some(handle);
            }
            response.headers_mut().insert(
                "Sec-WebSocket-Protocol",
                tungstenite::http::HeaderValue::from_static("stasis-v1"),
            );
            Ok(response)
        };
        match accept_hdr_with_config(stream, callback, Some(config)) {
            Ok(mut socket) => {
                if let Some(handle) = claimed_handle.lock().ok().and_then(|mut x| x.take()) {
                    websocket_loop(&mut socket, handle, peer, shared.clone());
                }
            }
            Err(_) => {
                if let Ok(mut claimed) = claimed_handle.lock() {
                    if let Some(handle) = claimed.take() {
                        release_resume(&shared, handle);
                    }
                }
                publish(
                    &shared,
                    NetworkEvent {
                        kind: EventKind::Rejected,
                        connection: id,
                        payload: Vec::new(),
                    },
                );
            }
        }
    } else if let Some(file) = static_file(&shared.bundle, path) {
        write_http(&mut stream, 200, &file.mime, &file.bytes);
        publish(
            &shared,
            NetworkEvent {
                kind: EventKind::HttpRequest,
                connection: id,
                payload: path.as_bytes().to_vec(),
            },
        );
    } else {
        write_http(
            &mut stream,
            404,
            "text/plain; charset=utf-8",
            b"not found\n",
        );
        publish(
            &shared,
            NetworkEvent {
                kind: EventKind::Rejected,
                connection: id,
                payload: Vec::new(),
            },
        );
    }
    finish(&shared);
}
fn static_file<'a>(bundle: &'a StaticBundle, path: &str) -> Option<&'a BundleFile> {
    let (path, query) = path
        .split_once('?')
        .map_or((path, None), |(path, query)| (path, Some(query)));
    let root_request = path == "/";
    let key = if root_request {
        "index.html"
    } else {
        path.strip_prefix('/')?
    };
    if key.contains("/")
        && key
            .split('/')
            .any(|s| s.is_empty() || s == "." || s == "..")
    {
        return None;
    }
    let file = bundle.get(key)?;
    let Some(query) = query else {
        return Some(file);
    };
    let mut hash = None;
    for parameter in query.split('&') {
        if parameter.is_empty() {
            return None;
        }
        let Some((name, value)) = parameter.split_once('=') else {
            if root_request {
                continue;
            }
            return None;
        };
        if name == "hash" {
            if hash.is_some()
                || value.len() != 64
                || !value
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            {
                return None;
            }
            hash = Some(value);
        } else if !root_request {
            return None;
        }
    }
    let Some(hash) = hash else {
        return root_request.then_some(file);
    };
    let actual = format!("{:x}", Sha256::digest(&file.bytes));
    (actual == hash).then_some(file)
}
fn write_http(stream: &mut TcpStream, status: u16, mime: &str, body: &[u8]) {
    let reason = if status == 200 { "OK" } else { "Not Found" };
    let header = format!("HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Type: {mime}\r\n\r\n", body.len());
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
}
fn validate_request(
    request: &Request,
    expected_origin: Option<&str>,
    secret: &[u8],
) -> Result<[u8; RESUME_CREDENTIAL_BYTES], tungstenite::handshake::server::ErrorResponse> {
    let reject = || {
        Response::builder()
            .status(403)
            .body(Some("session rejected".to_string()))
            .expect("response")
    };
    if request.uri().path() != SESSION_PATH || request.headers().get("Host").is_none() {
        return Err(reject());
    }
    let Some(origin) = request
        .headers()
        .get("Origin")
        .and_then(|v| v.to_str().ok())
    else {
        return Err(reject());
    };
    let allowed = expected_origin
        .map(|value| value == origin)
        .unwrap_or_else(|| {
            request
                .headers()
                .get("Host")
                .and_then(|h| h.to_str().ok())
                .map(|h| format!("http://{h}") == origin)
                .unwrap_or(false)
        });
    if !allowed {
        return Err(reject());
    }
    let token = hex_encode(secret);
    let protocols = request
        .headers()
        .get("Sec-WebSocket-Protocol")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.split(',').map(str::trim).collect::<Vec<_>>())
        .unwrap_or_default();
    if protocols.len() != 3
        || !protocols.iter().any(|p| *p == token)
        || !protocols.iter().any(|p| *p == "stasis-v1")
    {
        return Err(reject());
    }
    let resumes: Vec<_> = protocols
        .iter()
        .filter_map(|p| p.strip_prefix("stasis-resume-v1."))
        .collect();
    if resumes.len() != 1
        || resumes[0].len() != RESUME_CREDENTIAL_BYTES * 2
        || !resumes[0].bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(reject());
    }
    let mut credential = [0; RESUME_CREDENTIAL_BYTES];
    for (i, pair) in resumes[0].as_bytes().chunks_exact(2).enumerate() {
        credential[i] = (hex_value(pair[0]) << 4) | hex_value(pair[1]);
    }
    Ok(credential)
}
fn hex_value(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        b'A'..=b'F' => byte - b'A' + 10,
        _ => 0,
    }
}
fn websocket_loop(
    socket: &mut WebSocket<TcpStream>,
    id: u32,
    peer: SocketAddr,
    shared: Arc<Shared>,
) {
    let (send_tx, send_rx) = mpsc::sync_channel::<Vec<u8>>(32);
    if let Ok(mut writers) = shared.writers.lock() {
        writers.insert(id, send_tx);
    }
    publish(
        &shared,
        NetworkEvent {
            kind: EventKind::Connected,
            connection: id,
            payload: peer.to_string().into_bytes(),
        },
    );
    'session: loop {
        if shared.stopped.load(Ordering::Acquire) {
            let _ = socket.close(None);
            break;
        }
        while let Ok(payload) = send_rx.try_recv() {
            let length = payload.len();
            if socket.send(Message::Binary(payload.into())).is_err() {
                release(&shared, length);
                // Never silently drop a snapshot and continue the same session.
                break 'session;
            }
            release(&shared, length);
        }
        match socket.read() {
            Ok(Message::Binary(payload)) => publish(
                &shared,
                NetworkEvent {
                    kind: EventKind::Message,
                    connection: id,
                    payload: payload.to_vec(),
                },
            ),
            Ok(Message::Text(payload)) => publish(
                &shared,
                NetworkEvent {
                    kind: EventKind::Message,
                    connection: id,
                    payload: payload.as_bytes().to_vec(),
                },
            ),
            Ok(Message::Ping(payload)) => {
                let _ = socket.send(Message::Pong(payload));
            }
            Ok(Message::Pong(_)) => {}
            Ok(Message::Close(frame)) => {
                let _ = socket.close(frame);
                break;
            }
            Ok(Message::Frame(_)) => {}
            Err(WebSocketError::Io(error))
                if error.kind() == ErrorKind::WouldBlock || error.kind() == ErrorKind::TimedOut =>
            {
                continue
            }
            Err(_) => break,
        }
    }
    if let Ok(mut writers) = shared.writers.lock() {
        writers.remove(&id);
    }
    while let Ok(payload) = send_rx.try_recv() {
        release(&shared, payload.len());
    }
    publish(
        &shared,
        NetworkEvent {
            kind: EventKind::Disconnected,
            connection: id,
            payload: Vec::new(),
        },
    );
    release_resume(&shared, id);
}
fn finish(shared: &Shared) {
    shared.active_connections.fetch_sub(1, Ordering::AcqRel);
}
fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut result = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        result.push(HEX[(b >> 4) as usize] as char);
        result.push(HEX[(b & 15) as usize] as char);
    }
    result
}

#[repr(C)]
pub struct StasisNetworkEvent {
    pub kind: u32,
    pub connection: u32,
    pub length: u32,
    pub payload: [c_uchar; MAX_MESSAGE_BYTES],
}

static REALTIME_SESSION: OnceLock<Mutex<Option<realtime::RealtimeSession>>> = OnceLock::new();

fn realtime_slot() -> &'static Mutex<Option<realtime::RealtimeSession>> {
    REALTIME_SESSION.get_or_init(|| Mutex::new(None))
}

fn realtime_admission_code(outcome: realtime::AdmissionOutcome) -> i32 {
    match outcome {
        realtime::AdmissionOutcome::Accepted | realtime::AdmissionOutcome::AcceptedReordered => 0,
        realtime::AdmissionOutcome::Duplicate => 1,
        realtime::AdmissionOutcome::Inactive => -4,
        realtime::AdmissionOutcome::ResyncRequired => -5,
        realtime::AdmissionOutcome::Malformed => -1,
        realtime::AdmissionOutcome::Conflict => -6,
        realtime::AdmissionOutcome::Stale => -7,
        realtime::AdmissionOutcome::Late => -8,
        realtime::AdmissionOutcome::TooFar => -9,
        realtime::AdmissionOutcome::Full => -10,
    }
}

fn realtime_admission_precedence(outcome: realtime::AdmissionOutcome) -> u8 {
    match outcome {
        realtime::AdmissionOutcome::ResyncRequired => 100,
        realtime::AdmissionOutcome::Conflict => 90,
        realtime::AdmissionOutcome::Full => 80,
        realtime::AdmissionOutcome::Malformed => 70,
        realtime::AdmissionOutcome::Inactive => 60,
        realtime::AdmissionOutcome::Stale => 50,
        realtime::AdmissionOutcome::Late => 40,
        realtime::AdmissionOutcome::TooFar => 30,
        realtime::AdmissionOutcome::Duplicate => 20,
        realtime::AdmissionOutcome::AcceptedReordered => 10,
        realtime::AdmissionOutcome::Accepted => 0,
    }
}

pub const REALTIME_NATIVE_MAX_PAYLOAD: usize = realtime::MAX_ENVELOPE_BYTES;

pub fn submit_realtime_payload_bytes(bytes: &[u8]) -> i32 {
    if bytes.len() > REALTIME_NATIVE_MAX_PAYLOAD {
        return -1;
    }
    let Ok(envelope) = realtime::ControlEnvelope::decode(bytes) else {
        return -1;
    };
    if envelope.transitions().iter().any(|transition| {
        transition.seat as usize >= realtime::REALTIME_MAX_SEATS
            || transition.epoch > realtime::GUEST_MAX_EPOCH
            || transition.sequence > i32::MAX as u32
            || transition.apply_tick > realtime::GUEST_MAX_TICK
    }) {
        return -1;
    }
    let Ok(mut slot) = realtime_slot().lock() else {
        return -2;
    };
    let Some(session) = slot.as_mut() else {
        return -3;
    };
    let report = session.submit_envelope(&envelope);
    report
        .outcomes()
        .iter()
        .copied()
        .max_by_key(|outcome| realtime_admission_precedence(*outcome))
        .map(realtime_admission_code)
        .unwrap_or(0)
}

#[no_mangle]
/// Submits `length` RTC1 byte values stored as signed 32-bit ABI elements.
///
/// # Safety
///
/// `payload` must be non-null, correctly aligned, and valid for `length`
/// contiguous `i32` reads.
pub unsafe extern "C" fn stasis_realtime_submit_payload(payload: *const i32, length: i32) -> i32 {
    if payload.is_null() || length < 0 || length as usize > REALTIME_NATIVE_MAX_PAYLOAD {
        return -1;
    }
    let values = unsafe { std::slice::from_raw_parts(payload, length as usize) };
    let Ok(bytes) = values
        .iter()
        .copied()
        .map(u8::try_from)
        .collect::<Result<Vec<_>, _>>()
    else {
        return -1;
    };
    submit_realtime_payload_bytes(&bytes)
}

#[no_mangle]
/// Encodes one transition into caller-owned signed 32-bit ABI elements.
///
/// # Safety
///
/// `out_payload` must be valid for `capacity` contiguous `i32` writes.
pub unsafe extern "C" fn stasis_realtime_build_payload(
    out_payload: *mut i32,
    capacity: i32,
    seat: i32,
    epoch: i32,
    sequence: i32,
    apply_tick: i32,
    buttons: i32,
    axis_x: i32,
    axis_y: i32,
) -> i32 {
    if out_payload.is_null()
        || capacity < 0
        || seat < 0
        || seat as usize >= realtime::REALTIME_MAX_SEATS
        || epoch <= 0
        || epoch > realtime::GUEST_MAX_EPOCH as i32
        || sequence <= 0
        || apply_tick < 0
    {
        return -1;
    }
    let Ok(envelope) = realtime::ControlEnvelope::from_transition(realtime::ScheduledTransition {
        seat: seat as u8,
        epoch: epoch as u32,
        sequence: sequence as u32,
        apply_tick: apply_tick as u64,
        state: realtime::ControlState::new(
            match u16::try_from(buttons) {
                Ok(value) => value,
                Err(_) => return -1,
            },
            match i8::try_from(axis_x) {
                Ok(value) => value,
                Err(_) => return -1,
            },
            match i8::try_from(axis_y) {
                Ok(value) => value,
                Err(_) => return -1,
            },
        ),
    }) else {
        return -1;
    };
    let bytes = envelope.encode();
    if (capacity as usize) < bytes.len() {
        return -11;
    }
    unsafe {
        for (index, byte) in bytes.iter().copied().enumerate() {
            *out_payload.add(index) = i32::from(byte);
        }
    }
    bytes.len() as i32
}

#[no_mangle]
pub extern "C" fn stasis_realtime_resync_required() -> i32 {
    realtime_slot()
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().map(|session| session.resync_required()))
        .map(i32::from)
        .unwrap_or(-1)
}

#[no_mangle]
pub extern "C" fn stasis_realtime_record_hash(tick: i32, hash_low: i32, hash_high: i32) -> i32 {
    if tick < 0 {
        return -1;
    }
    let Ok(mut slot) = realtime_slot().lock() else {
        return -2;
    };
    let Some(session) = slot.as_mut() else {
        return -3;
    };
    let hash = realtime_guest_hash(hash_low, hash_high);
    match session.record_authoritative_hash(tick as u64, hash) {
        Ok(()) => 0,
        Err(_) => -1,
    }
}

fn realtime_guest_hash(hash_low: i32, hash_high: i32) -> u64 {
    u64::from(hash_low as u32) | (u64::from(hash_high as u32) << 32)
}

#[no_mangle]
/// Applies a bounded authoritative snapshot from caller-owned ABI arrays.
///
/// # Safety
///
/// Every array pointer must be non-null, correctly aligned, and valid for
/// `seat_count` contiguous `i32` reads.
pub unsafe extern "C" fn stasis_realtime_apply_snapshot(
    revision: i32,
    tick: i32,
    seat_count: i32,
    buttons: *const i32,
    axis_x: *const i32,
    axis_y: *const i32,
    sequences: *const i32,
    epochs: *const i32,
    active: *const i32,
) -> i32 {
    if revision <= 0
        || tick < 0
        || seat_count <= 0
        || seat_count as usize > realtime::REALTIME_MAX_SEATS
        || buttons.is_null()
        || axis_x.is_null()
        || axis_y.is_null()
        || sequences.is_null()
        || epochs.is_null()
        || active.is_null()
    {
        return -1;
    }
    let Ok(mut slot) = realtime_slot().lock() else {
        return -2;
    };
    let Some(session) = slot.as_mut() else {
        return -3;
    };
    if seat_count as usize != session.seats() {
        return -1;
    }
    let mut controls = [realtime::ControlState::neutral(); realtime::REALTIME_MAX_SEATS];
    let mut sequence_floors = [0_u32; realtime::REALTIME_MAX_SEATS];
    let mut seat_epochs = [1_u32; realtime::REALTIME_MAX_SEATS];
    let mut active_seats = [false; realtime::REALTIME_MAX_SEATS];
    for index in 0..seat_count as usize {
        let button = unsafe { *buttons.add(index) };
        let x = unsafe { *axis_x.add(index) };
        let y = unsafe { *axis_y.add(index) };
        let sequence = unsafe { *sequences.add(index) };
        let epoch = unsafe { *epochs.add(index) };
        let is_active = unsafe { *active.add(index) };
        let (Ok(button), Ok(x), Ok(y), Ok(sequence), Ok(epoch)) = (
            u16::try_from(button),
            i8::try_from(x),
            i8::try_from(y),
            u32::try_from(sequence),
            u32::try_from(epoch),
        ) else {
            return -1;
        };
        if sequence > i32::MAX as u32
            || epoch > realtime::GUEST_MAX_EPOCH
            || !matches!(is_active, 0 | 1)
        {
            return -1;
        }
        let state = realtime::ControlState::new(button, x, y);
        controls[index] = state;
        sequence_floors[index] = sequence;
        seat_epochs[index] = epoch;
        active_seats[index] = is_active != 0;
    }
    let snapshot = realtime::AuthoritativeSnapshot::new(
        revision as u64,
        tick as u64,
        controls,
        sequence_floors,
        seat_epochs,
        active_seats,
    );
    match session.apply_authoritative_snapshot(snapshot) {
        Ok(()) => 0,
        Err(_) => -1,
    }
}

#[no_mangle]
pub extern "C" fn stasis_realtime_start(
    simulation_hz: i32,
    presentation_hz: i32,
    control_hz: i32,
    input_delay_ticks: i32,
    seats: i32,
) -> i32 {
    let (Ok(simulation_hz), Ok(presentation_hz), Ok(control_hz), Ok(input_delay_ticks), Ok(seats)) = (
        u32::try_from(simulation_hz),
        u32::try_from(presentation_hz),
        u32::try_from(control_hz),
        u32::try_from(input_delay_ticks),
        usize::try_from(seats),
    ) else {
        return -1;
    };
    let Ok(config) = realtime::RealtimeConfig::new(
        simulation_hz,
        presentation_hz,
        control_hz,
        input_delay_ticks,
    ) else {
        return -1;
    };
    let Ok(mut slot) = realtime_slot().lock() else {
        return -2;
    };
    if slot.is_some() {
        return -3;
    }
    let Ok(session) = realtime::RealtimeSession::new(config, seats) else {
        return -1;
    };
    *slot = Some(session);
    0
}

#[no_mangle]
pub extern "C" fn stasis_realtime_stop() -> i32 {
    let Ok(mut slot) = realtime_slot().lock() else {
        return -1;
    };
    *slot = None;
    0
}

#[no_mangle]
pub extern "C" fn stasis_realtime_current_tick() -> i32 {
    realtime_slot()
        .lock()
        .ok()
        .and_then(|slot| {
            slot.as_ref()
                .and_then(|session| i32::try_from(session.current_tick()).ok())
        })
        .unwrap_or(-1)
}

#[no_mangle]
pub extern "C" fn stasis_realtime_current_epoch(seat: i32) -> i32 {
    let Ok(seat) = usize::try_from(seat) else {
        return -1;
    };
    realtime_slot()
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().and_then(|session| session.epoch(seat)))
        .and_then(|epoch| i32::try_from(epoch).ok())
        .unwrap_or(-1)
}

#[no_mangle]
pub extern "C" fn stasis_realtime_schedule(
    seat: i32,
    epoch: i32,
    sequence: i32,
    apply_tick: i32,
    buttons: i32,
    axis_x: i32,
    axis_y: i32,
) -> i32 {
    if seat < 0
        || seat as usize >= realtime::REALTIME_MAX_SEATS
        || epoch <= 0
        || epoch > realtime::GUEST_MAX_EPOCH as i32
        || sequence <= 0
        || apply_tick < 0
        || buttons < 0
        || buttons > i32::from(u16::MAX)
        || !(-128..=127).contains(&axis_x)
        || !(-128..=127).contains(&axis_y)
    {
        return -1;
    }
    let Ok(mut slot) = realtime_slot().lock() else {
        return -2;
    };
    let Some(session) = slot.as_mut() else {
        return -3;
    };
    let outcome = session.submit_transition(realtime::ScheduledTransition {
        seat: seat as u8,
        epoch: epoch as u32,
        sequence: sequence as u32,
        apply_tick: apply_tick as u64,
        state: realtime::ControlState::new(buttons as u16, axis_x as i8, axis_y as i8),
    });
    realtime_admission_code(outcome)
}

#[no_mangle]
pub extern "C" fn stasis_realtime_advance() -> i32 {
    let Ok(mut slot) = realtime_slot().lock() else {
        return -1;
    };
    let Some(session) = slot.as_mut() else {
        return -2;
    };
    if session.current_tick() >= realtime::GUEST_MAX_TICK {
        return -4;
    }
    match session.advance_tick() {
        Ok(_) => 0,
        Err(realtime::TickError::Exhausted) => -3,
    }
}

#[no_mangle]
/// Writes the latest completed control state for `seat` to caller-owned outputs.
///
/// # Safety
///
/// Each output pointer must be non-null, correctly aligned, and valid for one
/// write of its pointee type.
pub unsafe extern "C" fn stasis_realtime_read_control(
    seat: i32,
    out_buttons: *mut i32,
    out_axis_x: *mut i32,
    out_axis_y: *mut i32,
) -> i32 {
    if seat < 0 || out_buttons.is_null() || out_axis_x.is_null() || out_axis_y.is_null() {
        return -1;
    }
    let Ok(slot) = realtime_slot().lock() else {
        return -2;
    };
    let Some(control) = slot
        .as_ref()
        .and_then(|session| session.control(seat as usize))
    else {
        return -3;
    };
    unsafe {
        *out_buttons = i32::from(control.buttons);
        *out_axis_x = i32::from(control.axis_x);
        *out_axis_y = i32::from(control.axis_y);
    }
    0
}

#[no_mangle]
pub extern "C" fn stasis_realtime_disconnect(seat: i32) -> i32 {
    let Ok(seat) = usize::try_from(seat) else {
        return -3;
    };
    let Ok(mut slot) = realtime_slot().lock() else {
        return -1;
    };
    let Some(session) = slot.as_mut() else {
        return -2;
    };
    if session
        .epoch(seat)
        .is_some_and(|epoch| epoch >= realtime::GUEST_MAX_EPOCH)
    {
        return -4;
    }
    session.disconnect(seat).map(|_| 0).unwrap_or(-3)
}

#[no_mangle]
pub extern "C" fn stasis_realtime_reconnect(seat: i32) -> i32 {
    let Ok(seat) = usize::try_from(seat) else {
        return -3;
    };
    let Ok(mut slot) = realtime_slot().lock() else {
        return -1;
    };
    let Some(session) = slot.as_mut() else {
        return -2;
    };
    if session
        .epoch(seat)
        .is_some_and(|epoch| epoch >= realtime::GUEST_MAX_EPOCH)
    {
        return -4;
    }
    session.reconnect(seat).map(|_| 0).unwrap_or(-3)
}

#[no_mangle]
pub extern "C" fn stasis_realtime_pause() -> i32 {
    let Ok(mut slot) = realtime_slot().lock() else {
        return -1;
    };
    let Some(session) = slot.as_mut() else {
        return -2;
    };
    if (0..session.seats()).any(|seat| {
        session
            .epoch(seat)
            .is_some_and(|epoch| epoch >= realtime::GUEST_MAX_EPOCH)
    }) {
        return -4;
    }
    session.pause().map(|_| 0).unwrap_or(-3)
}

#[no_mangle]
pub extern "C" fn stasis_realtime_focus_lost() -> i32 {
    let Ok(mut slot) = realtime_slot().lock() else {
        return -1;
    };
    let Some(session) = slot.as_mut() else {
        return -2;
    };
    if (0..session.seats()).any(|seat| {
        session
            .epoch(seat)
            .is_some_and(|epoch| epoch >= realtime::GUEST_MAX_EPOCH)
    }) {
        return -4;
    }
    session.focus_lost().map(|_| 0).unwrap_or(-3)
}

#[no_mangle]
pub extern "C" fn stasis_realtime_rematch() -> i32 {
    let Ok(mut slot) = realtime_slot().lock() else {
        return -1;
    };
    let Some(session) = slot.as_mut() else {
        return -2;
    };
    if (0..session.seats()).any(|seat| {
        session
            .epoch(seat)
            .is_some_and(|epoch| epoch >= realtime::GUEST_MAX_EPOCH)
    }) {
        return -4;
    }
    session.rematch().map(|_| 0).unwrap_or(-3)
}
#[no_mangle]
pub extern "C" fn stasis_network_abi_version() -> u32 {
    ABI_VERSION
}
#[no_mangle]
pub extern "C" fn stasis_network_release_id() -> *const c_char {
    RELEASE_ID_BYTES.as_ptr().cast()
}
#[no_mangle]
pub extern "C" fn stasis_network_supported() -> i32 {
    if cfg!(any(
        target_os = "windows",
        target_os = "android",
        target_os = "ios",
        target_os = "linux",
        target_os = "macos"
    )) {
        1
    } else {
        0
    }
}
#[no_mangle]
pub extern "C" fn stasis_network_random_seed() -> i32 {
    random_game_seed()
}
#[no_mangle]
pub extern "C" fn stasis_network_host_start(
    port: u16,
    content: *const c_uchar,
    content_len: usize,
    out_port: *mut u16,
) -> *mut NetworkHost {
    if content.is_null() || out_port.is_null() || content_len > MAX_TOTAL_BYTES + 1024 {
        return std::ptr::null_mut();
    }
    let Ok(bundle) =
        StaticBundle::decode(unsafe { std::slice::from_raw_parts(content, content_len) })
    else {
        return std::ptr::null_mut();
    };
    match NetworkHost::bind(port, bundle) {
        Ok(host) => {
            unsafe {
                *out_port = host.address().port();
            }
            Box::into_raw(Box::new(host))
        }
        Err(_) => std::ptr::null_mut(),
    }
}
#[no_mangle]
pub extern "C" fn stasis_network_host_start_bind(
    port: u16,
    bind_ipv4: u32,
    content: *const c_uchar,
    content_len: usize,
    out_port: *mut u16,
) -> *mut NetworkHost {
    if content.is_null() || out_port.is_null() || content_len > MAX_TOTAL_BYTES + 1024 {
        return std::ptr::null_mut();
    }
    let Ok(bundle) =
        StaticBundle::decode(unsafe { std::slice::from_raw_parts(content, content_len) })
    else {
        return std::ptr::null_mut();
    };
    let Ok(mut options) = HostOptions::loopback(port, bundle) else {
        return std::ptr::null_mut();
    };
    options.bind_addr = if bind_ipv4 == 0 {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    } else {
        IpAddr::V4(Ipv4Addr::from(bind_ipv4.to_be_bytes()))
    };
    match NetworkHost::bind_with_options(options) {
        Ok(host) => {
            unsafe {
                *out_port = host.address().port();
            }
            Box::into_raw(Box::new(host))
        }
        Err(_) => std::ptr::null_mut(),
    }
}
#[no_mangle]
pub unsafe extern "C" fn stasis_network_host_poll(
    host: *mut NetworkHost,
    out: *mut StasisNetworkEvent,
) -> i32 {
    if host.is_null() || out.is_null() {
        return -1;
    }
    let Some(event) = (&*host).poll() else {
        return 0;
    };
    (*out).kind = event.kind as u32;
    (*out).connection = event.connection;
    (*out).length = event.payload.len() as u32;
    (&mut (*out).payload)[..event.payload.len()].copy_from_slice(&event.payload);
    1
}
#[no_mangle]
pub unsafe extern "C" fn stasis_network_host_send(
    host: *mut NetworkHost,
    connection: u32,
    payload: *const c_uchar,
    length: usize,
) -> i32 {
    if host.is_null() || payload.is_null() || length > MAX_MESSAGE_BYTES {
        return -1;
    }
    (&*host)
        .send(connection, std::slice::from_raw_parts(payload, length))
        .map(|_| 0)
        .unwrap_or(-2)
}
#[no_mangle]
pub unsafe extern "C" fn stasis_network_host_status(host: *mut NetworkHost) -> i32 {
    if host.is_null() {
        -1
    } else {
        (&*host).status() as i32
    }
}
#[no_mangle]
pub unsafe extern "C" fn stasis_network_host_overflow_count(host: *mut NetworkHost) -> u32 {
    if host.is_null() {
        0
    } else {
        (&*host).overflow_count().min(u32::MAX as usize) as u32
    }
}
#[no_mangle]
pub unsafe extern "C" fn stasis_network_host_port(host: *mut NetworkHost) -> u16 {
    if host.is_null() {
        0
    } else {
        (&*host).address().port()
    }
}
#[no_mangle]
pub unsafe extern "C" fn stasis_network_host_copy_join_url(
    host: *mut NetworkHost,
    out: *mut c_char,
    capacity: usize,
    out_length: *mut usize,
) -> i32 {
    if host.is_null() || out.is_null() || out_length.is_null() {
        return -1;
    }
    let bytes = (&*host).join_url();
    let bytes = bytes.as_bytes();
    if capacity <= bytes.len() {
        return -2;
    }
    unsafe {
        std::slice::from_raw_parts_mut(out.cast::<u8>(), bytes.len()).copy_from_slice(bytes);
        *out.add(bytes.len()) = 0;
        *out_length = bytes.len();
    }
    0
}

/// Publishes the complete private join URL to the supervisor pipe, when present.
///
/// The pipe handle is inherited from `stasis-network-supervise` and is never
/// written to a console or diagnostic stream. The URL is materialized through
/// the same native join-card path used by the copy UI.
#[no_mangle]
pub unsafe extern "C" fn stasis_network_host_publish_supervision_join_url(
    host: *mut NetworkHost,
) -> i32 {
    let Some(raw_handle) = std::env::var_os(SUPERVISION_HANDLE_ENV) else {
        return 0;
    };
    if host.is_null() {
        return -1;
    }
    #[cfg(not(windows))]
    {
        let _ = raw_handle;
        return -2;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::Storage::FileSystem::{GetFileType, WriteFile, FILE_TYPE_PIPE};

        let Ok(value) = raw_handle.to_string_lossy().parse::<usize>() else {
            return -2;
        };
        if value == 0 {
            return -2;
        }
        let handle = value as HANDLE;
        if GetFileType(handle) != FILE_TYPE_PIPE
            || windows_sys::Win32::Foundation::SetHandleInformation(
                handle,
                windows_sys::Win32::Foundation::HANDLE_FLAG_INHERIT,
                0,
            ) == 0
        {
            CloseHandle(handle);
            std::env::remove_var(SUPERVISION_HANDLE_ENV);
            return -3;
        }
        let mut url = [0 as c_char; 513];
        let mut url_length = 0;
        let copied =
            stasis_network_host_copy_join_url(host, url.as_mut_ptr(), url.len(), &mut url_length);
        let result = if copied != 0 || url_length == 0 || url_length > 512 {
            -2
        } else {
            let mut frame = Vec::with_capacity(SUPERVISION_FRAME_MAGIC.len() + 4 + url_length);
            frame.extend_from_slice(SUPERVISION_FRAME_MAGIC);
            frame.extend_from_slice(&(url_length as u32).to_be_bytes());
            frame.extend_from_slice(std::slice::from_raw_parts(
                url.as_ptr().cast::<u8>(),
                url_length,
            ));
            let mut offset = 0;
            let mut status = 1;
            while offset < frame.len() {
                let mut written = 0;
                let ok = WriteFile(
                    handle,
                    frame[offset..].as_ptr(),
                    (frame.len() - offset) as u32,
                    &mut written,
                    std::ptr::null_mut(),
                );
                if ok == 0 || written == 0 {
                    status = -3;
                    break;
                }
                offset += written as usize;
            }
            frame.fill(0);
            status
        };
        url.fill(0);
        CloseHandle(handle);
        std::env::remove_var(SUPERVISION_HANDLE_ENV);
        result
    }
}
#[no_mangle]
pub unsafe extern "C" fn stasis_network_host_copy_join_card(
    host: *mut NetworkHost,
    out: *mut c_char,
    capacity: usize,
    out_length: *mut usize,
) -> i32 {
    if host.is_null() || out.is_null() || out_length.is_null() {
        return -1;
    }
    let card = (&*host).join_card();
    let bytes = card.display_url().as_bytes();
    if capacity <= bytes.len() {
        return -2;
    }
    unsafe {
        std::slice::from_raw_parts_mut(out.cast::<u8>(), bytes.len()).copy_from_slice(bytes);
        *out.add(bytes.len()) = 0;
        *out_length = bytes.len();
    }
    0
}
#[no_mangle]
pub unsafe extern "C" fn stasis_network_host_stop(host: *mut NetworkHost) {
    if !host.is_null() {
        let mut host = Box::from_raw(host);
        let _ = host.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::thread;
    use std::time::{Duration, Instant};
    use tungstenite::client::IntoClientRequest;
    use tungstenite::connect;

    #[test]
    fn realtime_guest_abi_signatures_and_hash_lanes_are_exact() {
        let _: unsafe extern "C" fn(*mut i32, i32, i32, i32, i32, i32, i32, i32, i32) -> i32 =
            stasis_realtime_build_payload;
        let _: extern "C" fn(i32, i32, i32) -> i32 = stasis_realtime_record_hash;
        let _: extern "C" fn(i32, i32, i32, i32, i32, i32, i32) -> i32 = stasis_realtime_schedule;
        assert_eq!(
            realtime_guest_hash(0x0123_4567, 0x89ab_cdef_u32 as i32),
            0x89ab_cdef_0123_4567
        );
    }

    #[test]
    fn positive_seed_mapping_is_bounded_and_nonzero() {
        assert_eq!(positive_seed_from_bytes([0, 0, 0, 0]), 1);
        assert_eq!(positive_seed_from_bytes([0xff, 0xff, 0xff, 0xff]), i32::MAX);
        assert!(positive_seed_from_bytes([1, 2, 3, 4]) > 0);
    }

    #[test]
    fn c_abi_random_seed_is_positive() {
        let seed = stasis_network_random_seed();
        assert!(seed > 0 && seed <= i32::MAX);
    }

    fn fixture() -> StaticBundle {
        StaticBundle::new(vec![
            BundleFile {
                path: "game.js".into(),
                mime: "text/javascript".into(),
                bytes: b"guest".to_vec(),
            },
            BundleFile {
                path: "index.html".into(),
                mime: "text/html; charset=utf-8".into(),
                bytes: b"<html/>".to_vec(),
            },
        ])
        .expect("fixture")
    }

    #[test]
    fn offline_mobile_abi_round_trips_chat_and_refreshes_full_snapshot_on_resume() {
        use crate::client::*;
        const TIMEOUT: Duration = Duration::from_secs(5);

        // Release socket workers even if an assertion fails midway through the exchange.
        struct Host(*mut NetworkHost);
        impl Drop for Host {
            fn drop(&mut self) {
                unsafe { stasis_network_host_stop(self.0) }
            }
        }
        struct Guest(*mut NetworkClient);
        impl Drop for Guest {
            fn drop(&mut self) {
                unsafe { stasis_network_client_destroy(self.0) }
            }
        }

        let bytes = fixture().encode().expect("encode");
        let mut port = 0;
        let host = stasis_network_host_start_bind(
            0,
            u32::from(Ipv4Addr::LOCALHOST),
            bytes.as_ptr(),
            bytes.len(),
            &mut port,
        );
        assert!(!host.is_null());
        let _host = Host(host);
        assert_ne!(port, 0);
        // Each handle has one owner. All calls below borrow it until final teardown.
        unsafe {
            let mut invite = [0u8; 512];
            let mut len = 0;
            assert_eq!(
                stasis_network_host_copy_join_url(
                    host,
                    invite.as_mut_ptr().cast(),
                    invite.len(),
                    &mut len
                ),
                0
            );
            assert!(invite.starts_with(format!("http://127.0.0.1:{port}/#secret=").as_bytes()));
            assert!(stasis_network_client_create(invite.as_ptr().cast(), len - 1).is_null());
            let next_event = |kind: EventKind, expected: Option<&[u8]>| {
                let deadline = Instant::now() + TIMEOUT;
                let mut event = StasisNetworkEvent {
                    kind: 0,
                    connection: 0,
                    length: 0,
                    payload: [0; MAX_MESSAGE_BYTES],
                };
                while stasis_network_host_poll(host, &mut event) == 0 {
                    assert!(Instant::now() < deadline, "missing host event {kind:?}");
                    thread::sleep(Duration::from_millis(5));
                }
                assert_eq!(event.kind, kind as u32);
                if let Some(expected) = expected {
                    assert!(&event.payload[..event.length as usize] == expected);
                }
                event.connection
            };
            // A syntactically valid invite with the wrong secret must never get a seat.
            let mut wrong = invite;
            wrong[len - 1] = if wrong[len - 1] == b'0' { b'1' } else { b'0' };
            let rejected = Guest(stasis_network_client_create(wrong.as_ptr().cast(), len));
            assert!(!rejected.0.is_null());
            assert_eq!(stasis_network_client_connect(rejected.0), 0);
            next_event(EventKind::Rejected, Some(&[]));
            drop(rejected);

            let guest = stasis_network_client_create(invite.as_ptr().cast(), len);
            assert!(!guest.is_null());
            let _guest = Guest(guest);
            let wait_connected = || {
                let deadline = Instant::now() + TIMEOUT;
                while stasis_network_client_status(guest) != STATUS_CONNECTED {
                    assert!(Instant::now() < deadline, "guest failed to connect");
                    thread::sleep(Duration::from_millis(5));
                }
            };
            assert_eq!(stasis_network_client_connect(guest), 0);
            let peer = next_event(EventKind::Connected, None);
            wait_connected();
            let from_guest = |message: &[u8]| {
                assert_eq!(
                    stasis_network_client_send(guest, message.as_ptr(), message.len()),
                    0
                );
                assert_eq!(next_event(EventKind::Message, Some(message)), peer);
            };
            let from_host = |message: &[u8]| {
                assert_eq!(
                    stasis_network_host_send(host, peer, message.as_ptr(), message.len()),
                    0
                );
                let mut out = vec![0; MAX_MESSAGE_BYTES];
                let deadline = Instant::now() + TIMEOUT;
                loop {
                    let n = stasis_network_client_poll(guest, out.as_mut_ptr(), out.len());
                    if n != 0 {
                        assert_eq!(n, message.len() as i32);
                        assert!(&out[..n as usize] == message);
                        break;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "missing {}-byte host message",
                        message.len()
                    );
                    thread::sleep(Duration::from_millis(5));
                }
            };
            let oversized = vec![0; MAX_MESSAGE_BYTES + 1];
            assert_eq!(
                stasis_network_host_send(host, peer, oversized.as_ptr(), oversized.len()),
                -1
            );
            assert_eq!(
                stasis_network_client_send(guest, oversized.as_ptr(), oversized.len()),
                -1
            );
            from_guest("Ready? ðŸŽ£".as_bytes());
            from_host(b"Ready!");
            from_guest(&[1, 0, 255, 42]);
            from_host(&[2, 0, 255, 42]);
            assert_eq!(stasis_network_client_checkpoint(guest, 1, 42), 0);
            assert_eq!(stasis_network_client_set_background(guest, 1), 0);
            assert_eq!(next_event(EventKind::Disconnected, None), peer);
            assert_eq!(stasis_network_client_set_background(guest, 0), 0);
            assert_eq!(next_event(EventKind::Connected, None), peer);
            wait_connected();
            assert_eq!(stasis_network_client_resume_seat(guest), 1);
            assert_eq!(stasis_network_client_last_sequence(guest), 42);
            // The game explicitly requests and applies fresh state after reconnect.
            from_guest(&[3, 1, 42]);
            let mut snapshot = vec![0xff; MAX_MESSAGE_BYTES];
            snapshot[..4].copy_from_slice(&[4, 1, 0, 45]);
            from_host(&snapshot);
            assert_eq!(stasis_network_client_checkpoint(guest, 1, 45), 0);
            from_guest(&[5, 1, 45]);
            assert_eq!(stasis_network_host_overflow_count(host), 0);
        }
    }

    #[test]
    fn archive_round_trips_in_deterministic_path_order() {
        let bundle = fixture();
        let encoded = bundle.encode().expect("encode");
        let decoded = StaticBundle::decode(&encoded).expect("decode");
        assert_eq!(decoded, bundle);
        assert_eq!(
            decoded
                .files()
                .map(|file| file.path.as_str())
                .collect::<Vec<_>>(),
            vec!["game.js", "index.html"]
        );
    }

    #[test]
    fn archive_rejects_traversal_duplicate_trailing_and_truncation() {
        assert_eq!(
            StaticBundle::new(vec![BundleFile {
                path: "../x".into(),
                mime: "text/plain".into(),
                bytes: vec![]
            }]),
            Err(BundleError::Path)
        );
        assert_eq!(
            StaticBundle::new(vec![
                BundleFile {
                    path: "x".into(),
                    mime: "text/plain".into(),
                    bytes: vec![]
                },
                BundleFile {
                    path: "x".into(),
                    mime: "text/plain".into(),
                    bytes: vec![]
                }
            ]),
            Err(BundleError::Duplicate)
        );
        let encoded = fixture().encode().expect("encode");
        assert_eq!(
            StaticBundle::decode(&encoded[..encoded.len() - 1]),
            Err(BundleError::Truncated)
        );
        let mut trailing = encoded;
        trailing.push(0);
        assert_eq!(StaticBundle::decode(&trailing), Err(BundleError::Trailing));
    }

    #[test]
    fn archive_accepts_bounded_file_count_and_rejects_overflow() {
        let files = (0..MAX_FILES)
            .map(|index| BundleFile {
                path: format!("assets/{index}.bin"),
                mime: "application/octet-stream".into(),
                bytes: Vec::new(),
            })
            .collect::<Vec<_>>();
        let maximum = StaticBundle::new(files).expect("maximum file count");
        assert_eq!(maximum.files().count(), MAX_FILES);
        let encoded = maximum.encode().expect("encode maximum file count");
        assert_eq!(
            StaticBundle::decode(&encoded)
                .expect("decode maximum file count")
                .files()
                .count(),
            MAX_FILES
        );

        let mut too_many = (0..=MAX_FILES)
            .map(|index| BundleFile {
                path: format!("assets/{index}.bin"),
                mime: "application/octet-stream".into(),
                bytes: Vec::new(),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            StaticBundle::new(std::mem::take(&mut too_many)),
            Err(BundleError::FileCount)
        );
    }

    fn host_bundle() -> StaticBundle {
        StaticBundle::new(vec![
            BundleFile {
                path: "game.js".into(),
                mime: "text/javascript".into(),
                bytes: b"guest".to_vec(),
            },
            BundleFile {
                path: "index.html".into(),
                mime: "text/html; charset=utf-8".into(),
                bytes: b"<html>guest</html>".to_vec(),
            },
            BundleFile {
                path: "game.wasm".into(),
                mime: "application/wasm".into(),
                bytes: b"wasm".to_vec(),
            },
            BundleFile {
                path: "assets/fonts/ui.ttf".into(),
                mime: "font/ttf".into(),
                bytes: b"font-bytes".to_vec(),
            },
        ])
        .expect("bundle")
    }

    #[test]
    fn static_files_accept_content_hash_queries_and_reject_invalid_targets() {
        let bundle = host_bundle();
        let game_hash = format!("{:x}", Sha256::digest(b"guest"));
        let wasm_hash = format!("{:x}", Sha256::digest(b"wasm"));
        let font_hash = format!("{:x}", Sha256::digest(b"font-bytes"));
        assert_eq!(static_file(&bundle, "/").expect("root").path, "index.html");
        assert_eq!(
            static_file(&bundle, "/?stasis-hud=1")
                .expect("root query")
                .path,
            "index.html"
        );
        assert_eq!(
            static_file(&bundle, &format!("/game.js?hash={game_hash}"))
                .expect("hashed game.js")
                .path,
            "game.js"
        );
        assert_eq!(
            static_file(&bundle, &format!("/game.wasm?hash={wasm_hash}"))
                .expect("hashed Wasm")
                .path,
            "game.wasm"
        );
        assert_eq!(
            static_file(
                &bundle,
                &format!("/assets/fonts/ui.ttf?hash={font_hash}&stasis-hud=1")
            ),
            None
        );
        assert_eq!(
            static_file(&bundle, &format!("/assets/fonts/ui.ttf?hash={font_hash}"))
                .expect("hashed asset")
                .path,
            "assets/fonts/ui.ttf"
        );
        for target in [
            "/game.wasm?hash=bad",
            &format!("/game.wasm?hash={wasm_hash}&hash={wasm_hash}"),
            "/game.wasm?hash=0123456789abcdef0123456789abcdef0123456789abcdef0123456789ABCDEf",
            &format!("/game.wasm?hash={wasm_hash}#fragment"),
            "/game.wasm?hash=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef%2e%2e",
            "/game.wasm?cache=1",
            "/../game.wasm",
            "/assets/../game.wasm",
            "/assets//fonts/ui.ttf",
            "/assets/./fonts/ui.ttf",
            "/assets/%2e%2e/game.wasm",
        ] {
            assert!(
                static_file(&bundle, target).is_none(),
                "accepted invalid static target {target}"
            );
        }
    }

    fn wait_event(host: &NetworkHost, kind: EventKind) -> NetworkEvent {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(event) = host.poll() {
                if event.kind == kind {
                    return event;
                }
            }
            assert!(Instant::now() < deadline, "timed out waiting for {kind:?}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn loopback_bundle_and_websocket_round_trip() {
        let mut host = NetworkHost::bind(0, host_bundle()).expect("bind");
        let mut http = TcpStream::connect(host.address()).expect("http connect");
        http.write_all(b"GET /game.wasm HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .expect("request");
        let mut response = Vec::new();
        http.read_to_end(&mut response).expect("response");
        assert!(response.windows(b"200 OK".len()).any(|w| w == b"200 OK"));
        assert!(response.ends_with(b"wasm"));
        let _ = wait_event(&host, EventKind::HttpRequest);

        let mut asset_http = TcpStream::connect(host.address()).expect("asset http connect");
        asset_http
            .write_all(b"GET /assets/fonts/ui.ttf HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .expect("asset request");
        let mut asset_response = Vec::new();
        asset_http
            .read_to_end(&mut asset_response)
            .expect("asset response");
        assert!(asset_response.starts_with(b"HTTP/1.1 200 OK\r\n"));
        assert!(asset_response
            .windows(b"Content-Type: font/ttf\r\n".len())
            .any(|w| { w == b"Content-Type: font/ttf\r\n" }));
        assert!(asset_response.ends_with(b"font-bytes"));
        let _ = wait_event(&host, EventKind::HttpRequest);

        let url = format!("ws://{}/session", host.address());
        let token = hex_encode(host.session_secret());
        let mut request = url.into_client_request().expect("request");
        request.headers_mut().insert(
            "Origin",
            format!("http://{}", host.address())
                .parse()
                .expect("origin"),
        );
        request.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            format!("stasis-v1, {token}, stasis-resume-v1.00112233445566778899aabbccddeeff")
                .parse()
                .expect("protocol"),
        );
        let (mut socket, _) = connect(request).expect("websocket");
        let connected = wait_event(&host, EventKind::Connected);
        assert!(!connected.payload.is_empty());
        socket
            .send(Message::Binary(vec![1, 2, 3].into()))
            .expect("send");
        let event = wait_event(&host, EventKind::Message);
        assert_eq!(event.payload, vec![1, 2, 3]);
        host.send(event.connection, b"ack").expect("host send");
        assert_eq!(socket.read().expect("receive").into_data(), b"ack".to_vec());
        let _ = socket.close(None);
        host.stop().expect("stop");
    }

    #[test]
    fn malformed_resume_and_wrong_origin_are_rejected() {
        let mut host = NetworkHost::bind(0, host_bundle()).expect("bind");
        let token = hex_encode(host.session_secret());
        let mut request = format!("ws://{}/session", host.address())
            .into_client_request()
            .expect("request");
        request
            .headers_mut()
            .insert("Origin", "http://wrong.example".parse().expect("origin"));
        request.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            format!("stasis-v1, {token}, stasis-resume-v1.0011")
                .parse()
                .expect("protocol"),
        );
        assert!(connect(request).is_err());
        assert_eq!(
            wait_event(&host, EventKind::Rejected).kind,
            EventKind::Rejected
        );
        host.stop().expect("stop");
    }

    #[test]
    fn advertise_override_validation_is_deterministic() {
        assert_eq!(
            parse_advertise_ipv4("192.168.50.12"),
            Ok(Ipv4Addr::new(192, 168, 50, 12))
        );
        assert_eq!(parse_advertise_ipv4("127.0.0.1"), Ok(Ipv4Addr::LOCALHOST));
        for invalid in [
            "",
            "hostname.local",
            "::1",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
        ] {
            assert_eq!(
                parse_advertise_ipv4(invalid),
                Err(NetworkError::InvalidArgument),
                "accepted invalid override {invalid}"
            );
        }
    }

    #[test]
    fn address_resolution_precedence_and_failure_policy() {
        let wildcard = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
        let chosen = Ipv4Addr::new(192, 168, 4, 10);
        assert_eq!(
            resolve_advertised_ipv4_with(
                wildcard,
                Some(chosen),
                || panic!("explicit override must bypass environment"),
                || panic!("explicit override must bypass enumeration")
            ),
            Ok(Some(chosen))
        );
        assert_eq!(
            resolve_advertised_ipv4_with(
                wildcard,
                None,
                || Some("192.168.4.10".into()),
                || panic!("environment override must bypass enumeration")
            ),
            Ok(Some(chosen))
        );
        assert_eq!(
            resolve_advertised_ipv4_with(
                wildcard,
                None,
                || Some("secret-invalid-value".into()),
                || panic!("invalid override must not fall back")
            ),
            Err(NetworkError::InvalidArgument)
        );
        assert_eq!(
            resolve_advertised_ipv4_with(
                IpAddr::V4(chosen),
                None,
                || panic!("concrete bind must bypass environment"),
                || panic!("concrete bind must bypass enumeration")
            ),
            Ok(None)
        );
        assert_eq!(
            resolve_advertised_ipv4_with(wildcard, None, || None, || Ok(chosen)),
            Ok(Some(chosen))
        );
        for error in [
            lan::LanAddressError::EnumerationFailed,
            lan::LanAddressError::NoUsableAddress,
            lan::LanAddressError::MultipleUsableAddresses,
        ] {
            assert_eq!(
                resolve_advertised_ipv4_with(wildcard, None, || None, || Err(error)),
                Err(NetworkError::Io)
            );
        }
    }

    #[test]
    fn wildcard_bind_uses_explicit_advertise_override() {
        let mut options = HostOptions::loopback(0, host_bundle()).expect("options");
        options.bind_addr = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
        let mut host =
            NetworkHost::bind_with_advertised_ipv4(options, Some(Ipv4Addr::new(192, 168, 50, 12)))
                .expect("bind");
        let card = host.join_card();
        assert_eq!(
            card.display_url(),
            format!("http://192.168.50.12:{}/", host.address().port())
        );
        assert!(card.copy_url().starts_with(card.display_url()));
        assert!(card.copy_url().contains("#secret="));
        host.stop().expect("stop");
    }

    #[test]
    fn join_card_and_options_debug_redact_pairing_secret() {
        let secret = b"visible-secret-value".to_vec();
        let mut options = HostOptions::loopback(0, host_bundle()).expect("options");
        options.session_secret = secret.clone();
        let options_debug = format!("{options:?}");
        assert!(options_debug.contains("[REDACTED]"));
        assert!(!options_debug.contains("visible-secret-value"));

        let mut host = NetworkHost::bind_with_options(options).expect("bind");
        let card = host.join_card();
        let card_debug = format!("{card:?}");
        assert!(card_debug.contains(card.display_url()));
        assert!(card_debug.contains("[REDACTED]"));
        assert!(!card_debug.contains(&hex_encode(&secret)));
        assert!(!card.display_url().contains("secret"));
        assert!(card.copy_url().contains(&hex_encode(&secret)));
        let display_url = card.display_url().as_bytes().to_vec();
        drop(card);

        let mut native_card = vec![0 as c_char; 128];
        let mut native_length = 0;
        let result = unsafe {
            stasis_network_host_copy_join_card(
                &mut host,
                native_card.as_mut_ptr(),
                native_card.len(),
                &mut native_length,
            )
        };
        assert_eq!(result, 0);
        let native_card = native_card[..native_length]
            .iter()
            .map(|byte| *byte as u8)
            .collect::<Vec<_>>();
        assert_eq!(native_card, display_url);
        assert!(!native_card
            .windows(secret.len())
            .any(|bytes| bytes == secret));
        host.stop().expect("stop");
    }
}
