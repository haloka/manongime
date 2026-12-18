#![allow(unsafe_code)]

use std::ffi::c_void;
use std::fmt::{self, Display, Formatter};
use std::mem::size_of;
use std::thread;
use std::time::{Duration, Instant};

use ime_ipc_protocol::{Frame, FrameHeader, HEADER_BYTES, MAX_FRAME_BYTES, ProtocolError};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_NO_DATA,
    ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED,
    ERROR_SEM_TIMEOUT, GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL, LocalFree,
};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::Cryptography::ProcessPrng;
use windows::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetKernelObjectSecurity, GetTokenInformation, PSECURITY_DESCRIPTOR,
    PSID, RevertToSelf, SECURITY_ATTRIBUTES, SetKernelObjectSecurity, TOKEN_ACCESS_MASK,
    TOKEN_APPCONTAINER_INFORMATION, TOKEN_QUERY, TOKEN_USER, TokenAppContainerSid,
    TokenIsAppContainer, TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
    WriteFile,
};
use windows::Win32::System::IO::{
    CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
    GetNamedPipeClientSessionId, GetNamedPipeServerProcessId, GetNamedPipeServerSessionId,
    ImpersonateNamedPipeClient, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentProcessId, GetCurrentThread, OpenProcess,
    OpenProcessToken, OpenThreadToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::core::{BOOL, Error as WindowsError, HRESULT, PCWSTR, PWSTR};

const CLIENT_PIPE_ACCESS: u32 = 0x0012_019B;
const FILE_CREATE_PIPE_INSTANCE_ACCESS: u32 = 0x0000_0004;
const CURRENT_USER_PIPE_ACCESS: u32 = CLIENT_PIPE_ACCESS | FILE_CREATE_PIPE_INSTANCE_ACCESS;
const ENDPOINT_VERSION: u16 = 1;
/// Windows' native named-pipe instance ceiling. Product scalability is provided by sharing one
/// data connection per TIP process; this value is a kernel safety boundary, not an expected client
/// count or a software admission gate.
pub const MAX_PIPE_INSTANCES: u32 = PIPE_UNLIMITED_INSTANCES;
pub const MAX_CONTROL_PIPE_INSTANCES: u32 = 16;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EndpointIdentity {
    pub pipe_name: String,
    pub user_sid: String,
    pub session_id: u32,
}

pub fn random_session_nonce() -> Result<u64, TransportError> {
    for _ in 0..2 {
        let mut bytes = [0_u8; 8];
        // SAFETY: ProcessPrng fills the provided writable byte slice.
        if !unsafe { ProcessPrng(&mut bytes) }.as_bool() {
            return Err(WindowsError::from_thread().into());
        }
        let nonce = u64::from_le_bytes(bytes);
        if nonce != 0 {
            return Ok(nonce);
        }
    }
    Err(TransportError::ZeroRandomNonce)
}

impl EndpointIdentity {
    pub fn current() -> Result<Self, TransportError> {
        Self::current_with_role(EndpointRole::Data, None)
    }

    pub fn current_control() -> Result<Self, TransportError> {
        Self::current_with_role(EndpointRole::Control, None)
    }

    pub fn current_scoped(scope: &str) -> Result<Self, TransportError> {
        Self::current_with_role(EndpointRole::Data, Some(scope))
    }

    pub fn current_control_scoped(scope: &str) -> Result<Self, TransportError> {
        Self::current_with_role(EndpointRole::Control, Some(scope))
    }

    pub fn current_candidate_ui() -> Result<Self, TransportError> {
        Self::current_with_role(EndpointRole::CandidateUi, None)
    }

    pub fn current_candidate_ui_scoped(scope: &str) -> Result<Self, TransportError> {
        Self::current_with_role(EndpointRole::CandidateUi, Some(scope))
    }

    pub fn current_candidate_ui_for_app_containers(
        scope: Option<&str>,
    ) -> Result<Self, TransportError> {
        Self::current_in(EndpointRole::CandidateUi, scope, Namespace::AppContainers)
    }

    /// The data endpoint for TIPs inside AppContainers (docs/158). Windows resolves an
    /// AppContainer's `\\.\pipe\LOCAL\` names inside that container's own namespace, so the
    /// desktop name is out of its reach. This name is outside `LOCAL\`: every AppContainer may
    /// open it (the pipe grants ALL APPLICATION PACKAGES client access), and none can create it,
    /// since an AppContainer may only create pipes under its own `LOCAL\` (measured). A client
    /// inside an AppContainer connects here without asking; see [`PipeClient`].
    pub fn current_for_app_containers(scope: Option<&str>) -> Result<Self, TransportError> {
        Self::current_in(EndpointRole::Data, scope, Namespace::AppContainers)
    }

    /// The control endpoint for TIPs inside AppContainers; see
    /// [`Self::current_for_app_containers`].
    pub fn current_control_for_app_containers(scope: Option<&str>) -> Result<Self, TransportError> {
        Self::current_in(EndpointRole::Control, scope, Namespace::AppContainers)
    }

    /// The endpoint this process reaches as a client: the desktop one, or the AppContainer one
    /// when this process runs inside an AppContainer.
    fn current_with_role(role: EndpointRole, scope: Option<&str>) -> Result<Self, TransportError> {
        let namespace = if current_process_is_app_container() {
            Namespace::AppContainers
        } else {
            Namespace::Desktop
        };
        Self::current_in(role, scope, namespace)
    }

    fn current_in(
        role: EndpointRole,
        scope: Option<&str>,
        namespace: Namespace,
    ) -> Result<Self, TransportError> {
        if scope.is_some_and(|value| value.is_empty() || value.len() > 128) {
            return Err(TransportError::InvalidEndpointScope);
        }
        let user_sid = current_process_user_sid()?;
        // SAFETY: this function has no pointer preconditions.
        let session_id = process_session_id(unsafe { GetCurrentProcessId() })?;
        let pipe_name = endpoint_pipe_name(&user_sid, session_id, scope, role, namespace);
        Ok(Self {
            pipe_name,
            user_sid,
            session_id,
        })
    }
}

fn endpoint_pipe_name(
    user_sid: &str,
    session_id: u32,
    scope: Option<&str>,
    role: EndpointRole,
    namespace: Namespace,
) -> String {
    let sid_hash = fnv1a_128(user_sid.as_bytes());
    let scope_segment = scope
        .map(|value| format!(".test-{:032X}", fnv1a_128(value.as_bytes())))
        .unwrap_or_default();
    let role_segment = match role {
        EndpointRole::Data => "",
        EndpointRole::Control => ".control",
        EndpointRole::CandidateUi => ".candidate-ui",
    };
    let stem = format!("CNIME.M03.{sid_hash:032X}.{session_id}{scope_segment}{role_segment}");
    match namespace {
        Namespace::Desktop => format!(r"\\.\pipe\LOCAL\{stem}.v{ENDPOINT_VERSION}"),
        Namespace::AppContainers => format!(r"\\.\pipe\{stem}.appcontainer.v{ENDPOINT_VERSION}"),
    }
}

/// An AppContainer (package) SID: `S-1-15-2-` and decimal sub-authorities. Capability SIDs
/// (`S-1-15-3-`) and anything that could change a folder path are rejected.
fn is_app_container_sid(value: &str) -> bool {
    value.len() <= 184
        && value.strip_prefix("S-1-15-2-").is_some_and(|rest| {
            rest.split('-').all(|part| {
                !part.is_empty()
                    && part.len() <= 10
                    && part.bytes().all(|byte| byte.is_ascii_digit())
            })
        })
}

/// Whether this process runs inside an AppContainer. A process cannot enter or leave one, so the
/// answer is read once; a token that cannot be read counts as a desktop process, as before.
fn current_process_is_app_container() -> bool {
    static IS_APP_CONTAINER: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *IS_APP_CONTAINER.get_or_init(|| {
        let mut token = HANDLE::default();
        // SAFETY: the pseudo process handle is valid and the token output is writable.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
            return false;
        }
        OwnedHandle::new(token)
            .and_then(|token| token_is_app_container(token.raw()))
            .unwrap_or(false)
    })
}

fn token_is_app_container(token: HANDLE) -> Result<bool, TransportError> {
    let mut value = 0_u32;
    let mut returned = 0;
    // SAFETY: the token allows TOKEN_QUERY and the output is a writable u32 of the stated size.
    unsafe {
        GetTokenInformation(
            token,
            TokenIsAppContainer,
            Some((&raw mut value).cast()),
            u32::try_from(size_of::<u32>()).map_err(|_| TransportError::IntegerConversion)?,
            &mut returned,
        )?;
    };
    Ok(value != 0)
}

/// The AppContainer SID of `token`, or `None` for a desktop token.
fn token_app_container_sid(token: HANDLE) -> Result<Option<String>, TransportError> {
    if !token_is_app_container(token)? {
        return Ok(None);
    }
    let mut required = 0;
    // SAFETY: a zero-size probe intentionally returns insufficient-buffer and writes the size.
    let _ = unsafe { GetTokenInformation(token, TokenAppContainerSid, None, 0, &mut required) };
    if required == 0 {
        return Err(WindowsError::from_thread().into());
    }
    let words = usize::try_from(required)
        .map_err(|_| TransportError::IntegerConversion)?
        .div_ceil(size_of::<usize>());
    let mut storage = vec![0_usize; words];
    // SAFETY: usize storage is suitably aligned and spans at least `required` writable bytes.
    unsafe {
        GetTokenInformation(
            token,
            TokenAppContainerSid,
            Some(storage.as_mut_ptr().cast()),
            required,
            &mut required,
        )?;
    };
    // SAFETY: GetTokenInformation initialized a TOKEN_APPCONTAINER_INFORMATION at the buffer start;
    // its SID points into the same buffer.
    let information = unsafe { &*storage.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>() };
    if information.TokenAppContainer.is_invalid() {
        return Ok(None);
    }
    sid_to_string(information.TokenAppContainer).map(Some)
}

/// The AppContainer's own data folder, `%LOCALAPPDATA%\Packages\<name>\AC` for this user. Its
/// processes see it as their `LOCALAPPDATA`, so files the Host places under it are what a TIP
/// inside that container reads as its per-user files.
pub fn app_container_folder(app_container_sid: &str) -> Result<std::path::PathBuf, TransportError> {
    if !is_app_container_sid(app_container_sid) {
        return Err(TransportError::InvalidAppContainerSid);
    }
    let sid = windows::core::HSTRING::from(app_container_sid);
    // SAFETY: the SID string is live for the call; the API allocates the returned path.
    let path = unsafe { windows::Win32::Security::Isolation::GetAppContainerFolderPath(&sid)? };
    // SAFETY: the API returned a NUL-terminated string.
    let text = unsafe { path.to_string() }.map_err(|_| TransportError::StringConversion);
    // SAFETY: GetAppContainerFolderPath allocates the string with CoTaskMemAlloc.
    unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(path.0.cast::<c_void>())) };
    Ok(std::path::PathBuf::from(text?))
}

/// Lets every AppContainer run the client's server check against this process: open it for
/// limited query and read its token's user. A TIP inside an AppContainer can reach the pipe
/// without these two entries, but then has to refuse a server it cannot identify. The grant is
/// that query and nothing else (docs/156, docs/158).
pub fn allow_app_container_server_checks() -> Result<(), TransportError> {
    // SAFETY: the pseudo handle carries full access to this process, READ_CONTROL and WRITE_DAC
    // included, and needs no close.
    let process = unsafe { GetCurrentProcess() };
    add_allow_entry(
        process,
        PROCESS_QUERY_LIMITED_INFORMATION.0,
        ALL_APPLICATION_PACKAGES,
    )?;
    let mut token = HANDLE::default();
    // SAFETY: the process handle is valid and the output is writable.
    unsafe {
        OpenProcessToken(
            process,
            TOKEN_ACCESS_MASK(READ_CONTROL_ACCESS | WRITE_DAC_ACCESS),
            &mut token,
        )?;
    };
    let token = OwnedHandle::new(token)?;
    add_allow_entry(token.raw(), TOKEN_QUERY.0, ALL_APPLICATION_PACKAGES)
}

/// SDDL for ALL APPLICATION PACKAGES (S-1-15-2-1), which every AppContainer token carries.
const ALL_APPLICATION_PACKAGES: &str = "AC";
const READ_CONTROL_ACCESS: u32 = 0x0002_0000;
const WRITE_DAC_ACCESS: u32 = 0x0004_0000;

/// Appends one allow entry. Called once at Host start, on a process and token whose DACLs name no
/// AppContainer; a repeated call only repeats an identical entry, which is harmless, whereas
/// skipping because the SID already appears could keep a narrower or denying entry.
fn add_allow_entry(object: HANDLE, access: u32, sid: &str) -> Result<(), TransportError> {
    let current = kernel_object_dacl_sddl(object)?;
    let descriptor = SecurityDescriptor::from_sddl(&format!("{current}(A;;0x{access:X};;;{sid})"))?;
    // SAFETY: the handle allows WRITE_DAC and the descriptor is a valid self-relative descriptor.
    unsafe { SetKernelObjectSecurity(object, DACL_SECURITY_INFORMATION, descriptor.0)? };
    Ok(())
}

fn kernel_object_dacl_sddl(object: HANDLE) -> Result<String, TransportError> {
    let mut needed = 0;
    // SAFETY: a zero-size probe intentionally fails with insufficient-buffer and writes the size.
    let _ = unsafe {
        GetKernelObjectSecurity(object, DACL_SECURITY_INFORMATION.0, None, 0, &mut needed)
    };
    if needed == 0 {
        return Err(WindowsError::from_thread().into());
    }
    let words = usize::try_from(needed)
        .map_err(|_| TransportError::IntegerConversion)?
        .div_ceil(size_of::<usize>());
    let mut storage = vec![0_usize; words];
    let descriptor = PSECURITY_DESCRIPTOR(storage.as_mut_ptr().cast());
    // SAFETY: the buffer is aligned and spans at least `needed` writable bytes.
    unsafe {
        GetKernelObjectSecurity(
            object,
            DACL_SECURITY_INFORMATION.0,
            Some(descriptor),
            needed,
            &mut needed,
        )?;
    };
    let mut text = PWSTR::null();
    // SAFETY: the descriptor was initialized above; the output string is writable.
    unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut text,
            None,
        )?;
    };
    // SAFETY: the API returned a NUL-terminated LocalAlloc string.
    let result = unsafe { text.to_string() }.map_err(|_| TransportError::StringConversion);
    // SAFETY: this string was allocated by ConvertSecurityDescriptorToStringSecurityDescriptorW.
    unsafe {
        LocalFree(Some(HLOCAL(text.0.cast::<c_void>())));
    }
    result
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EndpointRole {
    Data,
    Control,
    CandidateUi,
}

/// Where an endpoint's name lives: under `LOCAL\` for desktop processes, or outside it for
/// processes inside AppContainers (docs/158).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Namespace {
    Desktop,
    AppContainers,
}

pub struct PipeServer {
    handle: OwnedHandle,
    identity: EndpointIdentity,
    connected: bool,
}

// SAFETY: PipeServer uniquely owns its kernel handle. Moving that ownership to another thread is
// supported by named pipes, and the public API requires `&mut self` for connection-state changes.
unsafe impl Send for PipeServer {}

impl PipeServer {
    pub fn create_current_user() -> Result<Self, TransportError> {
        Self::create_current_user_instance(EndpointRole::Data, None, true, MAX_PIPE_INSTANCES)
    }

    pub fn create_additional_current_user() -> Result<Self, TransportError> {
        Self::create_current_user_instance(EndpointRole::Data, None, false, MAX_PIPE_INSTANCES)
    }

    pub fn create_control_current_user() -> Result<Self, TransportError> {
        Self::create_current_user_instance(
            EndpointRole::Control,
            None,
            true,
            MAX_CONTROL_PIPE_INSTANCES,
        )
    }

    pub fn create_additional_control_current_user() -> Result<Self, TransportError> {
        Self::create_current_user_instance(
            EndpointRole::Control,
            None,
            false,
            MAX_CONTROL_PIPE_INSTANCES,
        )
    }

    pub fn create_scoped_current_user(scope: &str) -> Result<Self, TransportError> {
        Self::create_current_user_instance(
            EndpointRole::Data,
            Some(scope),
            true,
            MAX_PIPE_INSTANCES,
        )
    }

    pub fn create_additional_scoped_current_user(scope: &str) -> Result<Self, TransportError> {
        Self::create_current_user_instance(
            EndpointRole::Data,
            Some(scope),
            false,
            MAX_PIPE_INSTANCES,
        )
    }

    pub fn create_control_scoped_current_user(scope: &str) -> Result<Self, TransportError> {
        Self::create_current_user_instance(
            EndpointRole::Control,
            Some(scope),
            true,
            MAX_CONTROL_PIPE_INSTANCES,
        )
    }

    pub fn create_additional_control_scoped_current_user(
        scope: &str,
    ) -> Result<Self, TransportError> {
        Self::create_current_user_instance(
            EndpointRole::Control,
            Some(scope),
            false,
            MAX_CONTROL_PIPE_INSTANCES,
        )
    }

    /// The data endpoint for TIPs inside AppContainers; see
    /// [`EndpointIdentity::current_for_app_containers`]. Besides this user, every AppContainer
    /// may open it, with a low mandatory label so a low-integrity token can write requests.
    pub fn create_app_containers_data(
        scope: Option<&str>,
        first_instance: bool,
    ) -> Result<Self, TransportError> {
        Self::create_instance(
            EndpointRole::Data,
            scope,
            Namespace::AppContainers,
            first_instance,
            MAX_PIPE_INSTANCES,
        )
    }

    /// The control endpoint for TIPs inside AppContainers; see
    /// [`Self::create_app_containers_data`].
    pub fn create_app_containers_control(scope: Option<&str>) -> Result<Self, TransportError> {
        Self::create_app_containers_control_instance(scope, true)
    }

    pub fn create_additional_app_containers_control(
        scope: Option<&str>,
    ) -> Result<Self, TransportError> {
        Self::create_app_containers_control_instance(scope, false)
    }

    fn create_app_containers_control_instance(
        scope: Option<&str>,
        first_instance: bool,
    ) -> Result<Self, TransportError> {
        Self::create_instance(
            EndpointRole::Control,
            scope,
            Namespace::AppContainers,
            first_instance,
            MAX_CONTROL_PIPE_INSTANCES,
        )
    }

    pub fn create_candidate_ui(
        scope: Option<&str>,
        first_instance: bool,
    ) -> Result<Self, TransportError> {
        Self::create_current_user_instance(
            EndpointRole::CandidateUi,
            scope,
            first_instance,
            MAX_PIPE_INSTANCES,
        )
    }

    pub fn create_app_containers_candidate_ui(
        scope: Option<&str>,
        first_instance: bool,
    ) -> Result<Self, TransportError> {
        Self::create_instance(
            EndpointRole::CandidateUi,
            scope,
            Namespace::AppContainers,
            first_instance,
            MAX_PIPE_INSTANCES,
        )
    }

    fn create_current_user_instance(
        role: EndpointRole,
        scope: Option<&str>,
        first_instance: bool,
        max_instances: u32,
    ) -> Result<Self, TransportError> {
        Self::create_instance(
            role,
            scope,
            Namespace::Desktop,
            first_instance,
            max_instances,
        )
    }

    fn create_instance(
        role: EndpointRole,
        scope: Option<&str>,
        namespace: Namespace,
        first_instance: bool,
        max_instances: u32,
    ) -> Result<Self, TransportError> {
        let identity = EndpointIdentity::current_in(role, scope, namespace)?;
        let descriptor = SecurityDescriptor::for_endpoint(&identity.user_sid, namespace)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>())
                .map_err(|_| TransportError::IntegerConversion)?,
            lpSecurityDescriptor: descriptor.0.0,
            bInheritHandle: BOOL(0),
        };
        let pipe_name = wide(&identity.pipe_name);
        let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
        if first_instance {
            open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        let pipe_mode =
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
        // SAFETY: the UTF-16 name, security attributes and descriptor live through this call.
        let handle = unsafe {
            CreateNamedPipeW(
                PCWSTR(pipe_name.as_ptr()),
                open_mode,
                pipe_mode,
                max_instances,
                MAX_FRAME_BYTES as u32,
                MAX_FRAME_BYTES as u32,
                0,
                Some(&attributes),
            )
        };
        let handle = OwnedHandle::new(handle)?;
        Ok(Self {
            handle,
            identity,
            connected: false,
        })
    }

    #[must_use]
    pub fn endpoint(&self) -> &EndpointIdentity {
        &self.identity
    }

    pub fn accept(&mut self, timeout: Duration) -> Result<ClientIdentity, TransportError> {
        if self.connected {
            return Err(TransportError::AlreadyConnected);
        }
        let mut operation = OverlappedOperation::new()?;
        // SAFETY: the pipe handle and OVERLAPPED remain live until completion/cancellation.
        match unsafe { ConnectNamedPipe(self.handle.raw(), Some(operation.as_mut_ptr())) } {
            Ok(()) => {}
            Err(error) if is_win32(&error, ERROR_PIPE_CONNECTED.0) => {}
            Err(error) if is_win32(&error, ERROR_IO_PENDING.0) => {
                operation.complete(self.handle.raw(), timeout)?;
            }
            Err(error) => return Err(error.into()),
        }
        self.connected = true;

        let client = match self.validate_client() {
            Ok(client) => client,
            Err(error) => {
                let _ = self.disconnect();
                return Err(error);
            }
        };
        Ok(client)
    }

    /// Reads one complete frame within `timeout`.
    ///
    /// Because the underlying pipe runs in byte mode, an `Err(TransportError::Timeout)` returned
    /// after the header or partial bytes were read leaves the stream mid-frame; callers must
    /// disconnect/drop the connection rather than retrying `read_frame` on the same pipe.
    pub fn read_frame(&self, timeout: Duration) -> Result<Frame, TransportError> {
        if !self.connected {
            return Err(TransportError::NotConnected);
        }
        read_frame(self.handle.raw(), timeout)
    }

    /// Waits indefinitely on a single pending read until the first bytes of the next frame arrive
    /// or `cancelled()` returns true, then reads the remainder of that frame within
    /// `frame_io_timeout`. Avoids repeated idle `CancelIoEx` polling on persistent connections.
    ///
    /// `cancelled` is a terminal shutdown signal: once `Err(TransportError::Timeout)` is returned
    /// (either via `cancelled()` or `frame_io_timeout`), partial bytes may already have been
    /// consumed from the byte stream and the connection must be closed rather than reused.
    pub fn read_frame_until_cancelled(
        &self,
        frame_io_timeout: Duration,
        cancelled: impl Fn() -> bool,
    ) -> Result<Frame, TransportError> {
        if !self.connected {
            return Err(TransportError::NotConnected);
        }
        read_frame_until_cancelled(self.handle.raw(), frame_io_timeout, &cancelled)
    }

    pub fn write_frame(&self, frame: &Frame, timeout: Duration) -> Result<(), TransportError> {
        if !self.connected {
            return Err(TransportError::NotConnected);
        }
        write_frame(self.handle.raw(), frame, timeout)
    }

    #[cfg(feature = "fault-injection")]
    pub fn write_raw_for_fault_injection(
        &self,
        bytes: &[u8],
        timeout: Duration,
    ) -> Result<(), TransportError> {
        if !self.connected {
            return Err(TransportError::NotConnected);
        }
        write_all(self.handle.raw(), bytes, timeout)
    }

    pub fn disconnect(&mut self) -> Result<(), TransportError> {
        if !self.connected {
            return Ok(());
        }
        self.connected = false;
        // SAFETY: this is the server end of the connected named pipe.
        unsafe { DisconnectNamedPipe(self.handle.raw())? };
        Ok(())
    }

    /// Readies this instance for the next client after a failed accept, whatever state the
    /// departed client left it in. A listener that reuses its instance keeps holding the
    /// endpoint name: a single-instance endpoint is never briefly absent, so no other process
    /// can create it in between (docs/156).
    pub fn reset(&mut self) -> Result<(), TransportError> {
        self.connected = false;
        // SAFETY: this is the server end of this instance; it may or may not be connected.
        match unsafe { DisconnectNamedPipe(self.handle.raw()) } {
            Ok(()) => Ok(()),
            Err(error) if is_win32(&error, ERROR_PIPE_NOT_CONNECTED.0) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    fn validate_client(&self) -> Result<ClientIdentity, TransportError> {
        let mut process_id = 0;
        let mut session_id = 0;
        // SAFETY: the server pipe is connected and both outputs are writable.
        unsafe {
            GetNamedPipeClientProcessId(self.handle.raw(), &mut process_id)?;
            GetNamedPipeClientSessionId(self.handle.raw(), &mut session_id)?;
        }
        if session_id != self.identity.session_id {
            return Err(TransportError::ClientSessionMismatch {
                expected: self.identity.session_id,
                actual: session_id,
            });
        }
        let (user_sid, app_container_sid) = connected_client_identity(self.handle.raw())?;
        if user_sid != self.identity.user_sid {
            return Err(TransportError::ClientUserMismatch);
        }
        Ok(ClientIdentity {
            process_id,
            session_id,
            user_sid,
            app_container_sid,
        })
    }
}

impl Drop for PipeServer {
    fn drop(&mut self) {
        let _ = self.disconnect();
    }
}

pub struct PipeClient {
    handle: OwnedHandle,
    identity: EndpointIdentity,
    server: ServerIdentity,
}

// SAFETY: a Windows kernel handle is not bound to the thread that opened it. `PipeClient`
// exclusively owns that handle and is deliberately not `Sync`, so moving the sole owner between
// threads cannot introduce unsynchronised concurrent I/O.
unsafe impl Send for PipeClient {}

impl PipeClient {
    pub fn connect_current_user(timeout: Duration) -> Result<Self, TransportError> {
        Self::connect_current_user_role(EndpointRole::Data, None, timeout)
    }

    pub fn connect_control_current_user(timeout: Duration) -> Result<Self, TransportError> {
        Self::connect_current_user_role(EndpointRole::Control, None, timeout)
    }

    pub fn connect_scoped_current_user(
        scope: &str,
        timeout: Duration,
    ) -> Result<Self, TransportError> {
        Self::connect_current_user_role(EndpointRole::Data, Some(scope), timeout)
    }

    pub fn connect_control_scoped_current_user(
        scope: &str,
        timeout: Duration,
    ) -> Result<Self, TransportError> {
        Self::connect_current_user_role(EndpointRole::Control, Some(scope), timeout)
    }

    pub fn connect_candidate_ui_current_user(timeout: Duration) -> Result<Self, TransportError> {
        Self::connect_current_user_role(EndpointRole::CandidateUi, None, timeout)
    }

    pub fn connect_candidate_ui_scoped_current_user(
        scope: &str,
        timeout: Duration,
    ) -> Result<Self, TransportError> {
        Self::connect_current_user_role(EndpointRole::CandidateUi, Some(scope), timeout)
    }

    /// Connects to an endpoint by its exact name, with the same server checks. The Host uses it
    /// to wake its own AppContainer listeners at shutdown. The `connect_*current_user` calls
    /// instead pick the endpoint for this process: inside an AppContainer, the AppContainer one
    /// (docs/158).
    pub fn connect_endpoint(
        identity: &EndpointIdentity,
        timeout: Duration,
    ) -> Result<Self, TransportError> {
        Self::connect_identity(identity.clone(), timeout)
    }

    fn connect_current_user_role(
        role: EndpointRole,
        scope: Option<&str>,
        timeout: Duration,
    ) -> Result<Self, TransportError> {
        Self::connect_identity(EndpointIdentity::current_with_role(role, scope)?, timeout)
    }

    fn connect_identity(
        identity: EndpointIdentity,
        timeout: Duration,
    ) -> Result<Self, TransportError> {
        let pipe_name = wide(&identity.pipe_name);
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(TransportError::IntegerConversion)?;
        let flags = FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION;
        let handle = loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(TransportError::Timeout);
            }
            let timeout_ms = duration_ms_ceil(remaining)?;
            // SAFETY: the pipe name is a live NUL-terminated UTF-16 string.
            if !unsafe { WaitNamedPipeW(PCWSTR(pipe_name.as_ptr()), timeout_ms) }.as_bool() {
                let error = WindowsError::from_thread();
                if is_win32(&error, ERROR_FILE_NOT_FOUND.0) {
                    // WaitNamedPipe returns immediately when no instance exists yet. Avoid a hot
                    // retry loop while still letting a starting/restarting host appear within the
                    // caller's original absolute deadline.
                    thread::sleep(
                        deadline
                            .saturating_duration_since(Instant::now())
                            .min(Duration::from_millis(1)),
                    );
                    continue;
                }
                if is_win32(&error, ERROR_PIPE_BUSY.0) || is_win32(&error, ERROR_SEM_TIMEOUT.0) {
                    continue;
                }
                return Err(error.into());
            }
            // WaitNamedPipe and CreateFile are not atomic. Concurrent TIP processes can all wake
            // for one listener; losers must return to WaitNamedPipe instead of treating
            // ERROR_PIPE_BUSY/FILE_NOT_FOUND as host failure.
            // SAFETY: arguments request a local existing named pipe with no inherited handle.
            match unsafe {
                CreateFileW(
                    PCWSTR(pipe_name.as_ptr()),
                    GENERIC_READ.0 | GENERIC_WRITE.0,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    flags,
                    None,
                )
            } {
                Ok(handle) => break handle,
                Err(error)
                    if is_win32(&error, ERROR_PIPE_BUSY.0)
                        || is_win32(&error, ERROR_FILE_NOT_FOUND.0) =>
                {
                    continue;
                }
                Err(error) => return Err(error.into()),
            }
        };
        let handle = OwnedHandle::new(handle)?;
        let server = validate_server(handle.raw(), &identity)?;
        Ok(Self {
            handle,
            identity,
            server,
        })
    }

    #[must_use]
    pub fn endpoint(&self) -> &EndpointIdentity {
        &self.identity
    }

    #[must_use]
    pub fn server(&self) -> &ServerIdentity {
        &self.server
    }

    /// Keeps one pending read alive across short cancellation polls. This is for background
    /// completion: a UI responsiveness budget must not destroy a valid in-flight pipe frame.
    pub fn read_frame_cancellable(
        &self,
        timeout: Duration,
        cancelled: impl Fn() -> bool,
    ) -> Result<Frame, TransportError> {
        let deadline = Instant::now() + timeout;
        let mut header_bytes = [0_u8; HEADER_BYTES];
        read_exact_cancellable(self.handle.raw(), &mut header_bytes, deadline, &cancelled)?;
        let header = FrameHeader::decode(&header_bytes)?;
        let mut payload = vec![0_u8; header.payload_len as usize];
        read_exact_cancellable(self.handle.raw(), &mut payload, deadline, &cancelled)?;
        Ok(Frame { header, payload })
    }

    /// Reads one complete frame within `timeout`.
    ///
    /// Any `Err(TransportError::Timeout)` is terminal for framing on this byte-mode pipe; callers
    /// must drop and reconnect rather than issuing another `read_frame` on the same client.
    pub fn read_frame(&self, timeout: Duration) -> Result<Frame, TransportError> {
        read_frame(self.handle.raw(), timeout)
    }

    pub fn write_frame(&self, frame: &Frame, timeout: Duration) -> Result<(), TransportError> {
        write_frame(self.handle.raw(), frame, timeout)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClientIdentity {
    pub process_id: u32,
    pub session_id: u32,
    pub user_sid: String,
    /// The client's AppContainer SID, read from the same token as its user; `None` for a desktop
    /// process, or when the token does not say.
    pub app_container_sid: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServerIdentity {
    pub process_id: u32,
    pub session_id: u32,
    pub user_sid: String,
}

#[derive(Debug)]
pub enum TransportError {
    Windows(WindowsError),
    Protocol(ProtocolError),
    Timeout,
    EndOfStream,
    AlreadyConnected,
    NotConnected,
    ClientSessionMismatch { expected: u32, actual: u32 },
    ClientUserMismatch,
    ClientIdentityUnavailable(WindowsError),
    ServerSessionMismatch { expected: u32, actual: u32 },
    ServerUserMismatch,
    IntegerConversion,
    StringConversion,
    InvalidEndpointScope,
    InvalidAppContainerSid,
    ZeroRandomNonce,
}

impl Display for TransportError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for TransportError {}

impl TransportError {
    #[must_use]
    pub fn is_pipe_capacity_exhausted(&self) -> bool {
        matches!(
            self,
            Self::Windows(error)
                if error.code() == HRESULT::from_win32(ERROR_PIPE_BUSY.0)
        )
    }

    /// Returns true when the peer closed a named-pipe connection while the server was accepting
    /// or validating it. These errors are scoped to that pipe instance; a persistent listener can
    /// safely discard the instance and arm a replacement without restarting the process.
    #[must_use]
    pub fn is_transient_peer_disconnect(&self) -> bool {
        matches!(self, Self::EndOfStream | Self::NotConnected)
            || matches!(
                self,
                Self::Windows(error)
                    if [
                        ERROR_BROKEN_PIPE.0,
                        ERROR_NO_DATA.0,
                        ERROR_PIPE_NOT_CONNECTED.0,
                    ]
                    .into_iter()
                    .any(|code| error.code() == HRESULT::from_win32(code))
            )
    }

    /// Returns true when a connection failed before the persistent listener handed it to a
    /// session worker. Peer disconnects and rejected client identities are local to that instance;
    /// they must not terminate the process-wide data or control endpoint. Any other Windows error
    /// is the server's own fault and stays fatal.
    #[must_use]
    pub fn is_recoverable_listener_accept_error(&self) -> bool {
        self.is_transient_peer_disconnect()
            || matches!(
                self,
                Self::ClientSessionMismatch { .. }
                    | Self::ClientUserMismatch
                    | Self::ClientIdentityUnavailable(_)
            )
    }
}

impl From<WindowsError> for TransportError {
    fn from(value: WindowsError) -> Self {
        Self::Windows(value)
    }
}

impl From<ProtocolError> for TransportError {
    fn from(value: ProtocolError) -> Self {
        Self::Protocol(value)
    }
}

fn read_frame(handle: HANDLE, timeout: Duration) -> Result<Frame, TransportError> {
    let deadline = Instant::now() + timeout;
    let mut header_bytes = [0_u8; HEADER_BYTES];
    read_exact_until(handle, &mut header_bytes, deadline, true)?;
    let header = FrameHeader::decode(&header_bytes)?;
    let payload_len =
        usize::try_from(header.payload_len).map_err(|_| TransportError::IntegerConversion)?;
    let mut payload = vec![0_u8; payload_len];
    if !payload.is_empty() {
        read_exact_until(handle, &mut payload, deadline, true)?;
    }
    Ok(Frame { header, payload })
}

fn read_frame_until_cancelled(
    handle: HANDLE,
    frame_io_timeout: Duration,
    cancelled: &impl Fn() -> bool,
) -> Result<Frame, TransportError> {
    if cancelled() {
        return Err(TransportError::Timeout);
    }
    let mut header_bytes = [0_u8; HEADER_BYTES];
    let transferred = {
        let mut operation = OverlappedOperation::new()?;
        // SAFETY: buffer and OVERLAPPED remain live until completion or cancellation is drained.
        let immediate = unsafe {
            ReadFile(
                handle,
                Some(&mut header_bytes),
                None,
                Some(operation.as_mut_ptr()),
            )
        };
        match immediate {
            Ok(()) => operation.wait(handle, Duration::ZERO)?,
            Err(error) if is_win32(&error, ERROR_IO_PENDING.0) => {
                operation.wait_until_cancelled(handle, cancelled)?
            }
            Err(error) => return Err(error.into()),
        }
    };
    let transferred =
        usize::try_from(transferred).map_err(|_| TransportError::IntegerConversion)?;
    if transferred == 0 || transferred > header_bytes.len() {
        return Err(TransportError::EndOfStream);
    }
    let deadline = Instant::now() + frame_io_timeout;
    if transferred < header_bytes.len() {
        read_exact_cancellable(handle, &mut header_bytes[transferred..], deadline, cancelled)?;
    }
    let header = FrameHeader::decode(&header_bytes)?;
    let payload_len =
        usize::try_from(header.payload_len).map_err(|_| TransportError::IntegerConversion)?;
    let mut payload = vec![0_u8; payload_len];
    if !payload.is_empty() {
        read_exact_cancellable(handle, &mut payload, deadline, cancelled)?;
    }
    Ok(Frame { header, payload })
}

fn write_frame(handle: HANDLE, frame: &Frame, timeout: Duration) -> Result<(), TransportError> {
    let encoded = frame.encode()?;
    write_all(handle, &encoded, timeout)
}

fn read_exact_until(
    handle: HANDLE,
    mut output: &mut [u8],
    deadline: Instant,
    allow_initial_zero: bool,
) -> Result<(), TransportError> {
    let mut first = allow_initial_zero;
    while !output.is_empty() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !first && remaining.is_zero() {
            return Err(TransportError::Timeout);
        }
        first = false;
        let mut operation = OverlappedOperation::new()?;
        // SAFETY: buffer and OVERLAPPED remain live until the operation completes or is canceled.
        let immediate =
            unsafe { ReadFile(handle, Some(output), None, Some(operation.as_mut_ptr())) };
        let transferred = operation.resolve(handle, remaining, immediate)?;
        if transferred == 0 {
            return Err(TransportError::EndOfStream);
        }
        let transferred =
            usize::try_from(transferred).map_err(|_| TransportError::IntegerConversion)?;
        if transferred > output.len() {
            return Err(TransportError::EndOfStream);
        }
        output = &mut output[transferred..];
    }
    Ok(())
}

fn write_all(handle: HANDLE, mut input: &[u8], timeout: Duration) -> Result<(), TransportError> {
    while !input.is_empty() {
        let mut operation = OverlappedOperation::new()?;
        // SAFETY: buffer and OVERLAPPED remain live until the operation completes or is canceled.
        let immediate =
            unsafe { WriteFile(handle, Some(input), None, Some(operation.as_mut_ptr())) };
        let transferred = operation.resolve(handle, timeout, immediate)?;
        if transferred == 0 {
            return Err(TransportError::EndOfStream);
        }
        let transferred =
            usize::try_from(transferred).map_err(|_| TransportError::IntegerConversion)?;
        if transferred > input.len() {
            return Err(TransportError::EndOfStream);
        }
        input = &input[transferred..];
    }
    Ok(())
}

fn read_exact_cancellable(
    handle: HANDLE,
    mut output: &mut [u8],
    deadline: Instant,
    cancelled: &impl Fn() -> bool,
) -> Result<(), TransportError> {
    while !output.is_empty() {
        if cancelled() || Instant::now() >= deadline {
            return Err(TransportError::Timeout);
        }
        let mut operation = OverlappedOperation::new()?;
        // SAFETY: operation completion/cancellation is drained before the buffer is released.
        let immediate =
            unsafe { ReadFile(handle, Some(output), None, Some(operation.as_mut_ptr())) };
        let transferred = match immediate {
            Ok(()) => operation.wait(handle, Duration::ZERO)?,
            Err(error) if is_win32(&error, ERROR_IO_PENDING.0) => {
                operation.wait_cancellable(handle, deadline, cancelled)?
            }
            Err(error) => return Err(error.into()),
        } as usize;
        if transferred == 0 || transferred > output.len() {
            return Err(TransportError::EndOfStream);
        }
        output = &mut output[transferred..];
    }
    Ok(())
}

struct OverlappedOperation {
    event: OwnedHandle,
    value: OVERLAPPED,
}

impl OverlappedOperation {
    fn wait_cancellable(
        &mut self,
        file: HANDLE,
        deadline: Instant,
        cancelled: &impl Fn() -> bool,
    ) -> Result<u32, TransportError> {
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            // A safe callback may unwind. Drain the pending kernel write before unwinding past
            // the caller's buffer/OVERLAPPED, just as on ordinary stop or timeout.
            let cancelled = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(cancelled))
            {
                Ok(cancelled) => cancelled,
                Err(panic) => {
                    let _ = self.cancel_and_drain(file);
                    std::panic::resume_unwind(panic);
                }
            };
            if cancelled || remaining.is_zero() {
                return self.cancel_timeout_or_error(file);
            }
            let mut transferred = 0;
            let timeout_ms = duration_ms_ceil(remaining.min(Duration::from_millis(5)))?;
            // SAFETY: the exact OVERLAPPED and buffer remain live throughout all polls.
            match unsafe {
                GetOverlappedResultEx(file, &self.value, &mut transferred, timeout_ms, false)
            } {
                Ok(()) => return Ok(transferred),
                Err(error) if is_timeout(&error) => continue,
                Err(error) => {
                    let _ = self.cancel_and_drain(file);
                    return Err(error.into());
                }
            }
        }
    }

    fn wait_until_cancelled(
        &mut self,
        file: HANDLE,
        cancelled: &impl Fn() -> bool,
    ) -> Result<u32, TransportError> {
        loop {
            let is_cancelled =
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(cancelled)) {
                    Ok(flag) => flag,
                    Err(panic) => {
                        let _ = self.cancel_and_drain(file);
                        std::panic::resume_unwind(panic);
                    }
                };
            if is_cancelled {
                return self.cancel_timeout_or_error(file);
            }
            let mut transferred = 0;
            // SAFETY: the exact OVERLAPPED and buffer remain live throughout all polls.
            match unsafe {
                GetOverlappedResultEx(file, &self.value, &mut transferred, 100, false)
            } {
                Ok(()) => return Ok(transferred),
                Err(error) if is_timeout(&error) => continue,
                Err(error) => {
                    let _ = self.cancel_and_drain(file);
                    return Err(error.into());
                }
            }
        }
    }

    fn cancel_and_drain(&mut self, file: HANDLE) -> windows::core::Result<u32> {
        // SAFETY: this exact OVERLAPPED belongs to the pending operation; drain before dropping it.
        let _ = unsafe { CancelIoEx(file, Some(&self.value)) };
        let mut completed_bytes = 0;
        // SAFETY: wait for kernel completion/cancellation before releasing buffer/OVERLAPPED.
        unsafe { GetOverlappedResult(file, &self.value, &mut completed_bytes, true) }
            .map(|()| completed_bytes)
    }

    fn cancel_timeout_or_error(&mut self, file: HANDLE) -> Result<u32, TransportError> {
        match self.cancel_and_drain(file) {
            Ok(completed_bytes) => Ok(completed_bytes),
            Err(error) if is_win32(&error, ERROR_OPERATION_ABORTED.0) => {
                Err(TransportError::Timeout)
            }
            Err(error) => Err(error.into()),
        }
    }
    fn new() -> Result<Self, TransportError> {
        // SAFETY: unnamed manual-reset event with no inherited security attributes.
        let event = unsafe { CreateEventW(None, true, false, None)? };
        let event = OwnedHandle::new(event)?;
        let value = OVERLAPPED {
            hEvent: event.raw(),
            ..Default::default()
        };
        Ok(Self { event, value })
    }

    fn as_mut_ptr(&mut self) -> *mut OVERLAPPED {
        &mut self.value
    }

    fn complete(&mut self, file: HANDLE, timeout: Duration) -> Result<u32, TransportError> {
        self.wait(file, timeout)
    }

    fn resolve(
        &mut self,
        file: HANDLE,
        timeout: Duration,
        immediate: windows::core::Result<()>,
    ) -> Result<u32, TransportError> {
        match immediate {
            Ok(()) => self.wait(file, Duration::ZERO),
            Err(error) if is_win32(&error, ERROR_IO_PENDING.0) => self.wait(file, timeout),
            Err(error) => Err(error.into()),
        }
    }

    fn wait(&mut self, file: HANDLE, timeout: Duration) -> Result<u32, TransportError> {
        let mut transferred = 0;
        let timeout_ms = if timeout.is_zero() {
            0
        } else {
            duration_ms_ceil(timeout)?
        };
        // SAFETY: file/event/OVERLAPPED and output remain live until this call returns.
        let result = unsafe {
            GetOverlappedResultEx(file, &self.value, &mut transferred, timeout_ms, false)
        };
        if let Err(error) = result {
            // Ensure no kernel operation can retain pointers into this stack frame or caller
            // buffer before returning, including on timeout.
            if is_timeout(&error) {
                return self.cancel_timeout_or_error(file);
            }
            if let Ok(completed_bytes) = self.cancel_and_drain(file) {
                return Ok(completed_bytes);
            }
            return Err(error.into());
        }
        Ok(transferred)
    }
}

impl Drop for OverlappedOperation {
    fn drop(&mut self) {
        // Keep the event field observably owned until after OVERLAPPED is no longer used.
        let _ = self.event.raw();
    }
}

struct OwnedHandle(HANDLE);

impl OwnedHandle {
    fn new(handle: HANDLE) -> Result<Self, TransportError> {
        if handle.is_invalid() {
            Err(WindowsError::from_thread().into())
        } else {
            Ok(Self(handle))
        }
    }

    const fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: this wrapper uniquely owns the handle.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

struct SecurityDescriptor(PSECURITY_DESCRIPTOR);

impl SecurityDescriptor {
    fn for_endpoint(user_sid: &str, namespace: Namespace) -> Result<Self, TransportError> {
        Self::from_sddl(&endpoint_sddl(user_sid, namespace))
    }

    fn from_sddl(sddl: &str) -> Result<Self, TransportError> {
        let sddl = wide(sddl);
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: the SDDL string is NUL-terminated and descriptor is writable.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )?
        };
        Ok(Self(descriptor))
    }
}

/// The pipe's security: SYSTEM and this user as before. The AppContainer endpoint also admits
/// every AppContainer (ALL APPLICATION PACKAGES) with client access only, under a low mandatory
/// label for their low-integrity tokens. Client access leaves out FILE_CREATE_PIPE_INSTANCE: the
/// TIP's GENERIC_READ | GENERIC_WRITE open does not need it (measured, docs/156), and without it
/// no AppContainer can add its own server instance behind this name.
fn endpoint_sddl(user_sid: &str, namespace: Namespace) -> String {
    let mut sddl = format!("D:P(A;;GA;;;SY)(A;;0x{CURRENT_USER_PIPE_ACCESS:08X};;;{user_sid})");
    if namespace == Namespace::AppContainers {
        sddl.push_str(&format!(
            "(A;;0x{CLIENT_PIPE_ACCESS:08X};;;{ALL_APPLICATION_PACKAGES})S:(ML;;NW;;;LW)"
        ));
    }
    sddl
}

impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: ConvertStringSecurityDescriptor... allocated this buffer with LocalAlloc.
            unsafe {
                LocalFree(Some(HLOCAL(self.0.0)));
            }
        }
    }
}

fn current_process_user_sid() -> Result<String, TransportError> {
    // SAFETY: pseudo process handle is always valid and needs no close.
    process_token_user_sid(unsafe { GetCurrentProcess() })
}

fn validate_server(
    pipe: HANDLE,
    endpoint: &EndpointIdentity,
) -> Result<ServerIdentity, TransportError> {
    let mut process_id = 0;
    // SAFETY: this is a connected client pipe handle and the PID output is writable.
    unsafe { GetNamedPipeServerProcessId(pipe, &mut process_id)? };
    let mut session_id = 0;
    // SAFETY: this is a connected client pipe handle and the session output is writable.
    unsafe { GetNamedPipeServerSessionId(pipe, &mut session_id)? };
    if session_id != endpoint.session_id {
        return Err(TransportError::ServerSessionMismatch {
            expected: endpoint.session_id,
            actual: session_id,
        });
    }
    let user_sid = process_user_sid(process_id)?;
    if user_sid != endpoint.user_sid {
        return Err(TransportError::ServerUserMismatch);
    }
    Ok(ServerIdentity {
        process_id,
        session_id,
        user_sid,
    })
}

fn process_user_sid(process_id: u32) -> Result<String, TransportError> {
    // SAFETY: the requested access is read-only and process_id came from the kernel pipe API.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id)? };
    let process = OwnedHandle::new(process)?;
    process_token_user_sid(process.raw())
}

fn process_token_user_sid(process: HANDLE) -> Result<String, TransportError> {
    let mut token = HANDLE::default();
    // SAFETY: process is queryable and token output is writable.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token)? };
    let token = OwnedHandle::new(token)?;
    token_user_sid(token.raw())
}

/// The connected client's user and, inside an AppContainer, its container SID.
fn connected_client_identity(pipe: HANDLE) -> Result<(String, Option<String>), TransportError> {
    // Whether a client can be impersonated, and whether its token can be opened, is the client's
    // doing: it may refuse impersonation, connect anonymously, or hold a token this process has
    // no access to. Both failures are `ClientIdentityUnavailable` and reject that client only.
    let impersonation =
        ImpersonationGuard::begin(pipe).map_err(TransportError::ClientIdentityUnavailable)?;
    let mut raw = HANDLE::default();
    // SAFETY: the calling thread is impersonating the connected pipe client and the token output
    // is writable. OpenAsSelf makes the access check in the server's security context.
    let token = unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut raw) }
        .map_err(TransportError::ClientIdentityUnavailable)
        .and_then(|()| OwnedHandle::new(raw));
    // The thread leaves the client's context before anything else is decided. One that cannot
    // leave it must not go on serving, so that error is the server's and is not a rejection.
    impersonation.revert()?;
    let token = token?;
    let user_sid = token_user_sid(token.raw())?;
    // Only bookkeeping depends on the container (docs/158), so a token that does not say is
    // served as a desktop client rather than turned away.
    let app_container_sid = token_app_container_sid(token.raw()).unwrap_or(None);
    Ok((user_sid, app_container_sid))
}

fn token_user_sid(token: HANDLE) -> Result<String, TransportError> {
    let mut required = 0;
    // SAFETY: a zero-size probe intentionally returns insufficient-buffer and writes the size.
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut required) };
    if required == 0 {
        return Err(WindowsError::from_thread().into());
    }
    let required_usize =
        usize::try_from(required).map_err(|_| TransportError::IntegerConversion)?;
    let words = required_usize.div_ceil(size_of::<usize>());
    let mut storage = vec![0_usize; words];
    // SAFETY: usize storage is suitably aligned and spans at least `required` writable bytes.
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(storage.as_mut_ptr().cast()),
            required,
            &mut required,
        )?
    };
    // SAFETY: GetTokenInformation initialized a TOKEN_USER at the aligned buffer start.
    let token_user = unsafe { &*storage.as_ptr().cast::<TOKEN_USER>() };
    sid_to_string(token_user.User.Sid)
}

fn sid_to_string(sid: PSID) -> Result<String, TransportError> {
    let mut string_sid = PWSTR::null();
    // SAFETY: the caller passes a valid SID that outlives this call; output is writable.
    unsafe { ConvertSidToStringSidW(sid, &mut string_sid)? };
    // SAFETY: ConvertSidToStringSidW returns a NUL-terminated LocalAlloc string.
    let result = unsafe { string_sid.to_string() }.map_err(|_| TransportError::StringConversion);
    // SAFETY: this string was allocated by ConvertSidToStringSidW.
    unsafe {
        LocalFree(Some(HLOCAL(string_sid.0.cast::<c_void>())));
    }
    result
}

struct ImpersonationGuard {
    active: bool,
}

impl ImpersonationGuard {
    fn begin(pipe: HANDLE) -> Result<Self, WindowsError> {
        // SAFETY: `pipe` is the connected server end of a named pipe.
        unsafe { ImpersonateNamedPipeClient(pipe)? };
        Ok(Self { active: true })
    }

    fn revert(mut self) -> Result<(), TransportError> {
        // SAFETY: this thread successfully called ImpersonateNamedPipeClient above.
        unsafe { RevertToSelf()? };
        self.active = false;
        Ok(())
    }
}

impl Drop for ImpersonationGuard {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: an active guard means this thread is still impersonating the pipe client.
            let _ = unsafe { RevertToSelf() };
        }
    }
}

fn process_session_id(process_id: u32) -> Result<u32, TransportError> {
    let mut session_id = 0;
    // SAFETY: output is writable and process_id identifies an existing process.
    unsafe { ProcessIdToSessionId(process_id, &mut session_id)? };
    Ok(session_id)
}

fn duration_ms_ceil(duration: Duration) -> Result<u32, TransportError> {
    let millis = duration.as_millis();
    let rounded = millis.saturating_add(u128::from(
        !duration.subsec_nanos().is_multiple_of(1_000_000),
    ));
    u32::try_from(rounded.max(1)).map_err(|_| TransportError::IntegerConversion)
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn fnv1a_128(input: &[u8]) -> u128 {
    const OFFSET: u128 = 0x6C62_272E_07BB_0142_62B8_2175_6295_C58D;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013B;
    input.iter().fold(OFFSET, |hash, byte| {
        (hash ^ u128::from(*byte)).wrapping_mul(PRIME)
    })
}

fn is_win32(error: &WindowsError, code: u32) -> bool {
    error.code() == HRESULT::from_win32(code)
}

fn is_timeout(error: &WindowsError) -> bool {
    error.code() == HRESULT::from_win32(windows::Win32::Foundation::WAIT_TIMEOUT.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use windows::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_CANNOT_IMPERSONATE, ERROR_CANT_OPEN_ANONYMOUS,
    };

    #[test]
    fn cancellation_callback_unwind_drains_the_pending_read_before_reusing_the_pipe()
    -> Result<(), TransportError> {
        let scope = format!("cancel-unwind-{}", random_session_nonce()?);
        let mut server = PipeServer::create_scoped_current_user(&scope)?;
        let frame = Frame::new(
            ime_ipc_protocol::MessageKind::Health,
            vec![9; 32],
            1,
            2,
            0,
            0,
        )?;
        let reply = frame.clone();
        let (release, ready) = std::sync::mpsc::channel();
        let (consumed, reply_read) = std::sync::mpsc::channel::<()>();
        let producer = thread::spawn(move || -> Result<(), TransportError> {
            server.accept(Duration::from_secs(2))?;
            let _ = server.read_frame(Duration::from_secs(2))?;
            ready.recv_timeout(Duration::from_secs(2)).unwrap();
            server.write_frame(&reply, Duration::from_secs(1))?;
            // Dropping the server disconnects the pipe, and that discards a reply the client has
            // not read yet.
            let _ = reply_read.recv_timeout(Duration::from_secs(2));
            Ok(())
        });
        let client = PipeClient::connect_scoped_current_user(&scope, Duration::from_secs(2))?;
        client.write_frame(&frame, Duration::from_secs(1))?;
        let polls = std::cell::Cell::new(0);
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            client.read_frame_cancellable(Duration::from_secs(2), || {
                polls.set(polls.get() + 1);
                assert!(polls.get() < 2, "injected cancellation callback panic");
                false
            })
        }));
        release.send(()).unwrap();
        assert!(failed.is_err());
        // An orphaned first read would steal bytes from this next complete response.
        let response = client.read_frame(Duration::from_secs(1))?;
        consumed.send(()).unwrap();
        assert_eq!(response.encode()?, frame.encode()?);
        producer.join().unwrap()?;
        Ok(())
    }

    #[test]
    fn cancellable_read_preserves_a_frame_split_across_many_wait_polls()
    -> Result<(), TransportError> {
        let scope = format!("slow-frame-{}", random_session_nonce()?);
        let mut server = PipeServer::create_scoped_current_user(&scope)?;
        let frame = Frame::new(
            ime_ipc_protocol::MessageKind::Health,
            vec![7; 32],
            1,
            2,
            0,
            0,
        )?;
        let encoded = frame.encode()?;
        let producer = thread::spawn(move || -> Result<(), TransportError> {
            server.accept(Duration::from_secs(2))?;
            let _ = server.read_frame(Duration::from_secs(2))?;
            for fragment in encoded.chunks(11) {
                thread::sleep(Duration::from_millis(12));
                write_all(server.handle.raw(), fragment, Duration::from_secs(1))?;
            }
            Ok(())
        });
        let client = PipeClient::connect_scoped_current_user(&scope, Duration::from_secs(2))?;
        client.write_frame(&frame, Duration::from_secs(1))?;
        let response = client.read_frame_cancellable(Duration::from_secs(2), || false)?;
        assert_eq!(response.encode()?, frame.encode()?);
        producer.join().unwrap()?;
        Ok(())
    }

    #[test]
    fn transient_peer_disconnect_classification_is_narrow() {
        for code in [
            ERROR_BROKEN_PIPE.0,
            ERROR_NO_DATA.0,
            ERROR_PIPE_NOT_CONNECTED.0,
        ] {
            let error =
                TransportError::Windows(WindowsError::from_hresult(HRESULT::from_win32(code)));
            assert!(error.is_transient_peer_disconnect(), "win32={code}");
        }
        assert!(TransportError::EndOfStream.is_transient_peer_disconnect());
        assert!(TransportError::NotConnected.is_transient_peer_disconnect());
        assert!(!TransportError::Timeout.is_transient_peer_disconnect());
        assert!(!TransportError::Protocol(ProtocolError::BadMagic).is_transient_peer_disconnect());
    }

    #[test]
    fn listener_accept_rejects_a_client_without_impersonation_qos_without_global_failure()
    -> Result<(), TransportError> {
        let scope = format!(
            "accept-without-impersonation-qos-{}",
            random_session_nonce()?
        );
        let mut server = PipeServer::create_scoped_current_user(&scope)?;
        let identity = EndpointIdentity::current_scoped(&scope)?;
        let accept = thread::spawn(move || server.accept(Duration::from_secs(2)));

        let pipe_name = wide(&identity.pipe_name);
        // Deliberately omit SECURITY_SQOS_PRESENT/SECURITY_IDENTIFICATION. This mirrors a generic
        // local named-pipe client rather than the authenticated CNIME client wrapper.
        let raw = unsafe {
            CreateFileW(
                PCWSTR(pipe_name.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            )
        }?;
        let raw = OwnedHandle::new(raw)?;
        let error = accept
            .join()
            .expect("accept thread panicked")
            .expect_err("client without impersonation QoS must be rejected");
        assert!(error.is_recoverable_listener_accept_error());
        assert!(matches!(
            &error,
            TransportError::ClientIdentityUnavailable(error)
                if error.code() == HRESULT::from_win32(ERROR_CANNOT_IMPERSONATE.0)
        ));
        drop(raw);
        Ok(())
    }

    #[test]
    fn listener_accept_rejects_an_anonymous_client_without_global_failure()
    -> Result<(), TransportError> {
        use windows::Win32::Storage::FileSystem::SECURITY_ANONYMOUS;

        let scope = format!("accept-anonymous-{}", random_session_nonce()?);
        let mut server = PipeServer::create_scoped_current_user(&scope)?;
        let identity = EndpointIdentity::current_scoped(&scope)?;
        let (results, outcomes) = std::sync::mpsc::channel();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let listener = thread::spawn(move || {
            for _ in 0..2 {
                results.send(server.accept(Duration::from_secs(2))).unwrap();
            }
            // The instance stays connected until the second client has checked its server.
            let _ = held.recv_timeout(Duration::from_secs(2));
        });

        let pipe_name = wide(&identity.pipe_name);
        // A client that withholds its identity: the server can impersonate it, but the anonymous
        // token cannot be opened to read a user from.
        let raw = unsafe {
            CreateFileW(
                PCWSTR(pipe_name.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS,
                None,
            )
        }?;
        let raw = OwnedHandle::new(raw)?;
        let error = outcomes
            .recv()
            .unwrap()
            .expect_err("a client without an identity must be rejected");
        assert!(error.is_recoverable_listener_accept_error(), "{error}");
        assert!(matches!(
            &error,
            TransportError::ClientIdentityUnavailable(error)
                if error.code() == HRESULT::from_win32(ERROR_CANT_OPEN_ANONYMOUS.0)
        ));
        drop(raw);
        // The rejection is local to that connection: the same instance serves the next client.
        let client = PipeClient::connect_scoped_current_user(&scope, Duration::from_secs(2))?;
        let accepted = outcomes.recv().unwrap()?;
        // SAFETY: this function has no pointer preconditions.
        assert_eq!(accepted.process_id, unsafe { GetCurrentProcessId() });
        release.send(()).unwrap();
        listener.join().expect("listener thread panicked");
        drop(client);
        Ok(())
    }

    #[test]
    fn only_an_unreadable_client_identity_makes_a_windows_error_recoverable() {
        let denied = || WindowsError::from_hresult(HRESULT::from_win32(ERROR_ACCESS_DENIED.0));
        assert!(
            TransportError::ClientIdentityUnavailable(denied())
                .is_recoverable_listener_accept_error()
        );
        // The same code from the server's own calls, such as leaving the client's context, is
        // not a rejected client: the listener must stop.
        assert!(!TransportError::Windows(denied()).is_recoverable_listener_accept_error());
        assert!(
            !TransportError::ClientIdentityUnavailable(denied()).is_transient_peer_disconnect()
        );
    }

    #[test]
    fn endpoint_is_stable_session_local_and_contains_no_raw_sid() -> Result<(), TransportError> {
        let first = EndpointIdentity::current()?;
        let second = EndpointIdentity::current()?;
        assert_eq!(first, second);
        assert!(first.pipe_name.starts_with(r"\\.\pipe\LOCAL\CNIME.M03."));
        assert!(first.pipe_name.ends_with(".v1"));
        assert!(!first.pipe_name.contains(&first.user_sid));
        assert!(first.pipe_name.len() < 256);
        Ok(())
    }

    #[test]
    fn control_endpoint_is_distinct_but_keeps_the_same_security_identity()
    -> Result<(), TransportError> {
        let data = EndpointIdentity::current()?;
        let control = EndpointIdentity::current_control()?;
        assert_ne!(data.pipe_name, control.pipe_name);
        assert!(control.pipe_name.ends_with(".control.v1"));
        assert_eq!(data.user_sid, control.user_sid);
        assert_eq!(data.session_id, control.session_id);
        assert!(control.pipe_name.len() < 256);
        Ok(())
    }

    #[test]
    fn scoped_endpoints_are_isolated_and_do_not_expose_the_scope() -> Result<(), TransportError> {
        let first = EndpointIdentity::current_scoped("m071-control-capacity-a")?;
        let second = EndpointIdentity::current_scoped("m071-control-capacity-b")?;
        let control = EndpointIdentity::current_control_scoped("m071-control-capacity-a")?;
        assert_ne!(first.pipe_name, second.pipe_name);
        assert_ne!(first.pipe_name, control.pipe_name);
        assert!(!first.pipe_name.contains("m071-control-capacity-a"));
        assert_eq!(first.user_sid, control.user_sid);
        assert_eq!(first.session_id, control.session_id);
        assert!(matches!(
            EndpointIdentity::current_scoped(""),
            Err(TransportError::InvalidEndpointScope)
        ));
        Ok(())
    }

    #[test]
    fn fnv128_is_fixed_for_cross_version_endpoint_discovery() {
        assert_eq!(
            fnv1a_128(b"S-1-5-21-test"),
            0x5779_C88F_3A40_2BF2_421D_50E6_C3C6_55FF
        );
    }

    #[test]
    fn session_nonce_uses_system_randomness_and_is_nonzero() -> Result<(), TransportError> {
        let first = random_session_nonce()?;
        let second = random_session_nonce()?;
        assert_ne!(first, 0);
        assert_ne!(second, 0);
        assert_ne!(first, second);
        Ok(())
    }

    #[test]
    fn concurrent_clients_retry_the_wait_then_open_race() -> Result<(), TransportError> {
        const CLIENTS: usize = 12;
        let scope = format!("concurrent-connect-{}", random_session_nonce()?);
        let mut next_listener = Some(PipeServer::create_scoped_current_user(&scope)?);
        let start = Arc::new(Barrier::new(CLIENTS + 1));
        let release = Arc::new(Barrier::new(CLIENTS + 1));
        let clients = (0..CLIENTS)
            .map(|_| {
                let scope = scope.clone();
                let start = Arc::clone(&start);
                let release = Arc::clone(&release);
                thread::spawn(move || {
                    start.wait();
                    let client =
                        PipeClient::connect_scoped_current_user(&scope, Duration::from_secs(2))?;
                    release.wait();
                    drop(client);
                    Ok::<(), TransportError>(())
                })
            })
            .collect::<Vec<_>>();

        start.wait();
        let mut connected = Vec::with_capacity(CLIENTS);
        for index in 0..CLIENTS {
            let mut listener = next_listener.take().expect("next listener is armed");
            listener.accept(Duration::from_secs(2))?;
            if index + 1 < CLIENTS {
                next_listener = Some(PipeServer::create_additional_scoped_current_user(&scope)?);
            }
            connected.push(listener);
        }
        release.wait();
        for client in clients {
            client.join().expect("client thread panicked")?;
        }
        assert_eq!(connected.len(), CLIENTS);
        Ok(())
    }

    const SEARCH_SID: &str =
        "S-1-15-2-283421221-3183566570-1718213290-751554359-3541592344-2312209569-3374928651";

    #[test]
    fn candidate_ui_scoped_pipe_serves_desktop_and_app_container_identities()
    -> Result<(), TransportError> {
        let scope = format!("cand-ui-{}", random_session_nonce()?);
        let mut server = PipeServer::create_candidate_ui(Some(&scope), true)?;
        let identity = server.endpoint().clone();
        assert_eq!(
            identity,
            EndpointIdentity::current_candidate_ui_scoped(&scope)?
        );
        let ac_identity = EndpointIdentity::current_candidate_ui_for_app_containers(Some(&scope))?;
        assert!(ac_identity.pipe_name.contains(".candidate-ui."));

        let frame = Frame::new(
            ime_ipc_protocol::MessageKind::Health,
            vec![1; 8],
            1,
            1,
            0,
            0,
        )?;
        let expected = frame.encode()?;
        let (release, released) = std::sync::mpsc::channel::<()>();
        let server_thread = thread::spawn(move || -> Result<Vec<u8>, TransportError> {
            server.accept(Duration::from_secs(2))?;
            let received = server.read_frame(Duration::from_secs(2))?;
            server.write_frame(&received, Duration::from_secs(1))?;
            let _ = released.recv_timeout(Duration::from_secs(2));
            received.encode().map_err(TransportError::Protocol)
        });
        let client =
            PipeClient::connect_candidate_ui_scoped_current_user(&scope, Duration::from_secs(2))?;
        client.write_frame(&frame, Duration::from_secs(1))?;
        let reply = client.read_frame(Duration::from_secs(1))?;
        assert_eq!(reply.encode()?, expected);
        let _ = release.send(());
        assert_eq!(
            server_thread.join().expect("server thread panicked")?,
            expected
        );
        Ok(())
    }

    #[test]
    fn app_container_endpoint_is_outside_local_with_the_desktop_stem() {
        let user = "S-1-5-21-1-2-3-1001";
        for (role, scope) in [
            (EndpointRole::Data, None),
            (EndpointRole::Control, None),
            (EndpointRole::CandidateUi, None),
            (EndpointRole::Data, Some("scope")),
            (EndpointRole::CandidateUi, Some("scope")),
        ] {
            let desktop = endpoint_pipe_name(user, 1, scope, role, Namespace::Desktop);
            let containers = endpoint_pipe_name(user, 1, scope, role, Namespace::AppContainers);
            let stem = desktop
                .strip_prefix(r"\\.\pipe\LOCAL\")
                .and_then(|leaf| leaf.strip_suffix(".v1"))
                .expect("desktop name");
            // Not under LOCAL\, which Windows resolves inside each AppContainer's own namespace.
            assert_eq!(containers, format!(r"\\.\pipe\{stem}.appcontainer.v1"));
        }
    }

    #[test]
    fn a_desktop_process_still_reaches_the_desktop_endpoint() -> Result<(), TransportError> {
        assert!(!current_process_is_app_container());
        assert!(
            EndpointIdentity::current()?
                .pipe_name
                .starts_with(r"\\.\pipe\LOCAL\")
        );
        assert!(
            EndpointIdentity::current_control()?
                .pipe_name
                .starts_with(r"\\.\pipe\LOCAL\")
        );
        Ok(())
    }

    #[test]
    fn only_package_sids_name_an_app_container_folder() {
        assert!(is_app_container_sid(SEARCH_SID));
        for bad in [
            "",
            "S-1-15-2-",
            "S-1-15-2-1--2",
            "S-1-15-3-1024-1065365936",
            "S-1-5-21-1-2-3-1001",
            r"S-1-15-2-1\..\x",
            "S-1-15-2-1-2 ",
            "S-1-15-2-12345678901",
        ] {
            assert!(!is_app_container_sid(bad), "{bad:?}");
        }
        assert!(matches!(
            app_container_folder("S-1-15-3-1"),
            Err(TransportError::InvalidAppContainerSid)
        ));
    }

    #[test]
    fn app_container_security_admits_every_container_with_a_low_label() {
        let user = "S-1-5-21-1-2-3-1001";
        assert_eq!(
            endpoint_sddl(user, Namespace::Desktop),
            format!("D:P(A;;GA;;;SY)(A;;0x0012019F;;;{user})")
        );
        assert_eq!(
            endpoint_sddl(user, Namespace::AppContainers),
            format!("D:P(A;;GA;;;SY)(A;;0x0012019F;;;{user})(A;;0x0012019B;;;AC)S:(ML;;NW;;;LW)")
        );
    }

    #[test]
    fn windows_search_container_folder_is_its_package_folder() -> Result<(), TransportError> {
        let folder = app_container_folder(SEARCH_SID)?;
        assert!(
            folder
                .to_string_lossy()
                .to_lowercase()
                .ends_with(r"\packages\microsoftwindows.client.cbs_cw5n1h2txyewy\ac"),
            "{}",
            folder.display()
        );
        assert!(matches!(
            app_container_folder("S-1-5-21-1-2-3-1001"),
            Err(TransportError::InvalidAppContainerSid)
        ));
        Ok(())
    }

    #[test]
    fn a_reset_instance_serves_the_next_client_and_the_name_never_lapses()
    -> Result<(), TransportError> {
        let scope = format!("reuse-{}", random_session_nonce()?);
        // A single-instance endpoint, like the control endpoint.
        let mut server = PipeServer::create_control_scoped_current_user(&scope)?;
        let identity = server.endpoint().clone();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let served = thread::spawn(move || -> Result<u32, TransportError> {
            let mut count = 0;
            for _ in 0..3 {
                server.accept(Duration::from_secs(2))?;
                let frame = server.read_frame(Duration::from_secs(2))?;
                server.write_frame(&frame, Duration::from_secs(1))?;
                let _ = server.read_frame(Duration::from_millis(500));
                server.reset()?;
                count += 1;
            }
            // Hold the instance until the client side has checked the name.
            let _ = released.recv_timeout(Duration::from_secs(2));
            Ok(count)
        });
        let frame = Frame::new(
            ime_ipc_protocol::MessageKind::Health,
            vec![1; 8],
            1,
            2,
            0,
            0,
        )?;
        for _ in 0..3 {
            let client = PipeClient::connect_endpoint(&identity, Duration::from_secs(2))?;
            client.write_frame(&frame, Duration::from_secs(1))?;
            assert_eq!(
                client.read_frame(Duration::from_secs(1))?.encode()?,
                frame.encode()?
            );
            drop(client);
            // While the one instance is being reused, nobody else can create the name.
            assert!(PipeServer::create_control_scoped_current_user(&scope).is_err());
        }
        release.send(()).unwrap();
        assert_eq!(served.join().expect("server thread panicked")?, 3);
        Ok(())
    }

    #[test]
    fn app_container_endpoint_still_serves_this_user_by_exact_name() -> Result<(), TransportError> {
        let scope = format!("app-containers-{}", random_session_nonce()?);
        let mut server = PipeServer::create_app_containers_data(Some(&scope), true)?;
        let identity = server.endpoint().clone();
        assert_eq!(
            identity,
            EndpointIdentity::current_for_app_containers(Some(&scope))?
        );
        // A second first instance of the same name is refused: nobody can squat it under us.
        assert!(PipeServer::create_app_containers_data(Some(&scope), true).is_err());
        let accept = thread::spawn(move || {
            server
                .accept(Duration::from_secs(2))
                .map(|client| (server, client))
        });
        let client = PipeClient::connect_endpoint(&identity, Duration::from_secs(2))?;
        let (server, accepted) = accept.join().expect("accept thread panicked")?;
        // SAFETY: this function has no pointer preconditions.
        assert_eq!(client.server().process_id, unsafe { GetCurrentProcessId() });
        // This test runs as a desktop process.
        assert_eq!(accepted.app_container_sid, None);
        drop(client);
        drop(server);
        Ok(())
    }

    #[test]
    fn read_frame_until_cancelled_survives_idle_gaps_and_exits_on_cancel()
    -> Result<(), TransportError> {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let scope = format!("idle-cancel-{}", random_session_nonce()?);
        let mut server = PipeServer::create_scoped_current_user(&scope)?;
        let identity = server.endpoint().clone();
        let stop = Arc::new(AtomicBool::new(false));
        let server_stop = Arc::clone(&stop);

        let server_thread = thread::spawn(move || -> Result<Vec<u64>, TransportError> {
            server.accept(Duration::from_secs(2))?;
            let mut seen_request_ids = Vec::new();
            loop {
                match server.read_frame_until_cancelled(Duration::from_millis(500), || {
                    server_stop.load(Ordering::Acquire)
                }) {
                    Ok(frame) => {
                        seen_request_ids.push(frame.header.request_id);
                        server.write_frame(&frame, Duration::from_millis(500))?;
                    }
                    Err(TransportError::Timeout) if server_stop.load(Ordering::Acquire) => break,
                    Err(error) => return Err(error),
                }
            }
            Ok(seen_request_ids)
        });

        let client = PipeClient::connect_endpoint(&identity, Duration::from_secs(2))?;
        let mut expected = Vec::new();
        for request_id in 1_u64..=6 {
            // Pause longer than the internal 100 ms wait slice so the server loops on a single
            // pending ReadFile without cancelling or corrupting stream framing.
            if request_id <= 3 {
                thread::sleep(Duration::from_millis(120));
            }
            let frame = Frame::new(
                ime_ipc_protocol::MessageKind::Health,
                request_id.to_le_bytes().to_vec(),
                42,
                request_id,
                0,
                0,
            )?;
            client.write_frame(&frame, Duration::from_secs(1))?;
            let reply = client.read_frame(Duration::from_secs(1))?;
            assert_eq!(reply.header.request_id, request_id);
            expected.push(request_id);
        }

        // Let the server settle into idle wait again, then cancel cleanly.
        thread::sleep(Duration::from_millis(80));
        stop.store(true, Ordering::Release);
        let started_cancel = Instant::now();
        let seen = server_thread.join().expect("server thread panicked")?;
        assert_eq!(seen, expected);
        assert!(
            started_cancel.elapsed() < Duration::from_secs(1),
            "read_frame_until_cancelled must exit promptly once cancelled"
        );
        drop(client);
        Ok(())
    }

    #[test]
    fn overlapped_read_frame_tight_timeout_never_loses_completed_frames()
    -> Result<(), TransportError> {
        let scope = format!("cancel-race-{}", random_session_nonce()?);
        let mut server = PipeServer::create_scoped_current_user(&scope)?;
        let identity = server.endpoint().clone();
        const ROUNDS: u64 = 120;

        let server_thread = thread::spawn(move || -> Result<u64, TransportError> {
            server.accept(Duration::from_secs(2))?;
            let mut received = 0_u64;
            let deadline = Instant::now() + Duration::from_secs(5);
            while received < ROUNDS && Instant::now() < deadline {
                // Intentionally poll a 0-byte-payload (single 40-byte header ReadFile) frame with
                // a tight timeout matching the client's write cadence to exercise the
                // timeout-vs-completion race in OverlappedOperation::wait: completed bytes must
                // never be discarded on cancel. (Production multi-part frames use
                // `read_frame_until_cancelled` and close the pipe on any `Timeout`.)
                match server.read_frame(Duration::from_millis(2)) {
                    Ok(frame) => {
                        received += 1;
                        assert_eq!(frame.header.request_id, received);
                        server.write_frame(&frame, Duration::from_secs(1))?;
                    }
                    Err(TransportError::Timeout) => continue,
                    Err(error) => return Err(error),
                }
            }
            Ok(received)
        });

        let client = PipeClient::connect_endpoint(&identity, Duration::from_secs(2))?;
        for request_id in 1_u64..=ROUNDS {
            thread::sleep(Duration::from_millis(2));
            let frame = Frame::new(
                ime_ipc_protocol::MessageKind::Health,
                Vec::new(),
                7,
                request_id,
                0,
                0,
            )?;
            client.write_frame(&frame, Duration::from_secs(1))?;
            let reply = client.read_frame(Duration::from_secs(1))?;
            assert_eq!(reply.header.request_id, request_id);
        }
        assert_eq!(server_thread.join().expect("server thread panicked")?, ROUNDS);
        drop(client);
        Ok(())
    }

    #[test]
    fn read_frame_until_cancelled_reports_peer_disconnect_as_transient_not_timeout()
    -> Result<(), TransportError> {
        let scope = format!("idle-disconnect-{}", random_session_nonce()?);
        let mut server = PipeServer::create_scoped_current_user(&scope)?;
        let identity = server.endpoint().clone();

        let server_thread = thread::spawn(move || -> TransportError {
            server.accept(Duration::from_secs(2)).expect("accept client");
            server
                .read_frame_until_cancelled(Duration::from_millis(500), || false)
                .expect_err("closing client pipe must fail read_frame_until_cancelled")
        });

        let client = PipeClient::connect_endpoint(&identity, Duration::from_secs(2))?;
        thread::sleep(Duration::from_millis(30));
        drop(client);

        let err = server_thread.join().expect("server thread panicked");
        assert!(
            err.is_transient_peer_disconnect(),
            "peer disconnect must classify as transient disconnect, not {err:?}"
        );
        Ok(())
    }
}
