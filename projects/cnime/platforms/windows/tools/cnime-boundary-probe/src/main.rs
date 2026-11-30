#![allow(unsafe_code)]

use std::error::Error;
use std::ffi::c_void;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::Win32::Foundation::{
    APPMODEL_ERROR_NO_PACKAGE, CloseHandle, ERROR_INSUFFICIENT_BUFFER, HANDLE, HLOCAL, LocalFree,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW};
use windows::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeleteAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows::Win32::Security::{
    CreateRestrictedToken, DISABLE_MAX_PRIVILEGE, GetLengthSid, GetSidSubAuthority,
    GetSidSubAuthorityCount, GetTokenInformation, PSID, SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES,
    SetTokenInformation, TOKEN_ADJUST_DEFAULT, TOKEN_ADJUST_SESSIONID,
    TOKEN_APPCONTAINER_INFORMATION, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY, TOKEN_USER, TokenAppContainerSid, TokenIntegrityLevel, TokenIsAppContainer,
    TokenUser,
};
use windows::Win32::Storage::Packaging::Appx::GetPackageFamilyName;
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::SystemServices::SE_GROUP_INTEGRITY;
use windows::Win32::System::Threading::{
    CREATE_SUSPENDED, CreateProcessAsUserW, CreateProcessW, CreateProcessWithTokenW,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
    GetExitCodeProcess, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    OpenProcess, OpenProcessToken, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
    PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, ResumeThread, STARTUPINFOEXW,
    STARTUPINFOW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows::core::{Error as WindowsError, PCWSTR, PWSTR};

const LOW_INTEGRITY_SID: &str = "S-1-16-4096";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

fn main() {
    if let Err(error) = run() {
        eprintln!("cnime-boundary-probe error: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    match Command::parse(std::env::args().skip(1))? {
        Command::Inspect { process_id } => {
            println!("{}", inspect_process(process_id)?.to_json());
        }
        Command::AppContainerSid { name } => {
            let sid = derive_app_container_sid(&name)?;
            println!(
                "{{\"status\":\"passed\",\"name\":\"{}\",\"sid\":\"{}\"}}",
                json(&name),
                json(&sid_to_string(sid.0)?)
            );
        }
        Command::LaunchLow {
            executable,
            arguments,
            timeout,
        } => {
            let child = launch_low_integrity(&executable, &arguments)?;
            report_child("low", child, timeout, None)?;
        }
        Command::LaunchAppContainer {
            name,
            executable,
            arguments,
            timeout,
        } => {
            let _ = unsafe { DeleteAppContainerProfile(&windows::core::HSTRING::from(&name)) };
            let profile = TestAppContainerProfile::create(&name)?;
            let sid_text = sid_to_string(profile.sid.0)?;
            let child = launch_app_container(&executable, &arguments, profile.sid.0)?;
            report_child("appcontainer", child, timeout, Some((&name, &sid_text)))?;
        }
        Command::CreatePipe {
            name,
            max_instances,
        } => std::process::exit(try_create_pipe(&name, max_instances)),
    }
    Ok(())
}

/// Tries to add a server instance to the pipe `name` and holds it for a moment. Run inside an
/// AppContainer, it shows whether that container can put its own server behind a CNIME endpoint
/// name (docs/156). Exit code: 0 created, otherwise the Win32 error (5 = access denied).
fn try_create_pipe(name: &str, max_instances: u32) -> i32 {
    use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
    use windows::Win32::System::Pipes::{
        CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
    };
    let wide_name = wide(name);
    // SAFETY: the name is a live NUL-terminated UTF-16 string; no security attributes are passed.
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide_name.as_ptr()),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            max_instances,
            4096,
            4096,
            0,
            None,
        )
    };
    if handle.is_invalid() {
        let code = WindowsError::from_thread().code().0 & 0xFFFF;
        println!("{{\"status\":\"refused\",\"win32\":{code}}}");
        return code;
    }
    println!("{{\"status\":\"created\"}}");
    std::thread::sleep(Duration::from_millis(500));
    // SAFETY: this process created the handle above and closes it once.
    let _ = unsafe { CloseHandle(handle) };
    0
}

#[derive(Debug)]
enum Command {
    Inspect {
        process_id: u32,
    },
    AppContainerSid {
        name: String,
    },
    LaunchLow {
        executable: PathBuf,
        arguments: Vec<String>,
        timeout: Duration,
    },
    LaunchAppContainer {
        name: String,
        executable: PathBuf,
        arguments: Vec<String>,
        timeout: Duration,
    },
    CreatePipe {
        name: String,
        max_instances: u32,
    },
}

impl Command {
    fn parse(mut arguments: impl Iterator<Item = String>) -> Result<Self, Box<dyn Error>> {
        let command = arguments.next().ok_or("command is required")?;
        let values: Vec<String> = arguments.collect();
        match command.as_str() {
            "inspect" => {
                if values.len() != 2 || values[0] != "--pid" {
                    return Err("usage: inspect --pid PID".into());
                }
                Ok(Self::Inspect {
                    process_id: values[1].parse()?,
                })
            }
            "appcontainer-sid" => {
                if values.len() != 2 || values[0] != "--name" {
                    return Err("usage: appcontainer-sid --name NAME".into());
                }
                Ok(Self::AppContainerSid {
                    name: values[1].clone(),
                })
            }
            "launch-low" => {
                let (timeout, executable, child_arguments) = parse_launch(values, None)?;
                Ok(Self::LaunchLow {
                    executable,
                    arguments: child_arguments,
                    timeout,
                })
            }
            "create-pipe" => {
                if values.len() != 4 || values[0] != "--name" || values[2] != "--max-instances" {
                    return Err("usage: create-pipe --name PIPE --max-instances N".into());
                }
                Ok(Self::CreatePipe {
                    name: values[1].clone(),
                    max_instances: values[3].parse()?,
                })
            }
            "launch-appcontainer" => {
                let mut name = None;
                let (timeout, executable, child_arguments) = parse_launch(values, Some(&mut name))?;
                Ok(Self::LaunchAppContainer {
                    name: name.ok_or("--name is required")?,
                    executable,
                    arguments: child_arguments,
                    timeout,
                })
            }
            _ => Err(format!("unknown command: {command}").into()),
        }
    }
}

fn parse_launch(
    values: Vec<String>,
    mut app_container_name: Option<&mut Option<String>>,
) -> Result<(Duration, PathBuf, Vec<String>), Box<dyn Error>> {
    let separator = values
        .iter()
        .position(|value| value == "--")
        .ok_or("launch command requires -- before the executable")?;
    let mut timeout = DEFAULT_TIMEOUT;
    let mut index = 0;
    while index < separator {
        let option = values[index].as_str();
        let value = values
            .get(index + 1)
            .ok_or_else(|| format!("missing value for {option}"))?;
        match option {
            "--timeout-ms" => timeout = Duration::from_millis(value.parse()?),
            "--name" => {
                let target = app_container_name
                    .as_deref_mut()
                    .ok_or("--name is only valid for launch-appcontainer")?;
                *target = Some(value.clone());
            }
            _ => return Err(format!("unknown launch option: {option}").into()),
        }
        index += 2;
    }
    let executable = values
        .get(separator + 1)
        .ok_or("executable is required after --")?;
    if timeout.is_zero() {
        return Err("--timeout-ms must be positive".into());
    }
    Ok((
        timeout,
        PathBuf::from(executable),
        values[(separator + 2)..].to_vec(),
    ))
}

struct OwnedHandle(HANDLE);

impl OwnedHandle {
    fn new(handle: HANDLE) -> Result<Self, WindowsError> {
        if handle.is_invalid() {
            Err(WindowsError::from_thread())
        } else {
            Ok(Self(handle))
        }
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

struct OwnedSid(PSID);

impl Drop for OwnedSid {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                windows::Win32::Security::FreeSid(self.0);
            }
        }
    }
}

struct LocalSid(PSID);

impl Drop for LocalSid {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                LocalFree(Some(HLOCAL(self.0.0)));
            }
        }
    }
}

struct ChildProcess {
    process: OwnedHandle,
    thread: OwnedHandle,
    process_id: u32,
    completed: bool,
}

impl Drop for ChildProcess {
    fn drop(&mut self) {
        if !self.completed {
            let _ = unsafe { TerminateProcess(self.process.0, 0xC000_013A) };
            let _ = unsafe { WaitForSingleObject(self.process.0, 5_000) };
        }
    }
}

fn launch_low_integrity(
    executable: &Path,
    arguments: &[String],
) -> Result<ChildProcess, Box<dyn Error>> {
    if !executable.is_file() {
        return Err(format!("child executable does not exist: {}", executable.display()).into());
    }
    let mut current_token = HANDLE::default();
    unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE
                | TOKEN_ASSIGN_PRIMARY
                | TOKEN_QUERY
                | TOKEN_ADJUST_DEFAULT
                | TOKEN_ADJUST_SESSIONID,
            &mut current_token,
        )?
    };
    let current_token = OwnedHandle::new(current_token)?;
    let mut restricted_token = HANDLE::default();
    unsafe {
        CreateRestrictedToken(
            current_token.0,
            DISABLE_MAX_PRIVILEGE,
            None,
            None,
            None,
            &mut restricted_token,
        )?
    };
    let restricted_token = OwnedHandle::new(restricted_token)?;

    let mut low_sid = PSID::default();
    unsafe {
        ConvertStringSidToSidW(
            &windows::core::HSTRING::from(LOW_INTEGRITY_SID),
            &mut low_sid,
        )?
    };
    let low_sid = LocalSid(low_sid);
    let label = TOKEN_MANDATORY_LABEL {
        Label: SID_AND_ATTRIBUTES {
            Sid: low_sid.0,
            Attributes: SE_GROUP_INTEGRITY as u32,
        },
    };
    let label_bytes = size_of::<TOKEN_MANDATORY_LABEL>()
        .checked_add(unsafe { GetLengthSid(low_sid.0) } as usize)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or("low integrity label length overflow")?;
    unsafe {
        SetTokenInformation(
            restricted_token.0,
            TokenIntegrityLevel,
            (&raw const label).cast::<c_void>(),
            label_bytes,
        )?
    };

    create_suspended_with_token(restricted_token.0, executable, arguments)
}

fn create_suspended_with_token(
    token: HANDLE,
    executable: &Path,
    arguments: &[String],
) -> Result<ChildProcess, Box<dyn Error>> {
    let application = wide_os(executable);
    let mut command_line = wide(&build_command_line(executable, arguments));
    let mut startup = STARTUPINFOW {
        cb: u32::try_from(size_of::<STARTUPINFOW>())?,
        ..Default::default()
    };
    let mut information = PROCESS_INFORMATION::default();
    let current_directory = executable
        .parent()
        .ok_or("child executable has no parent")?;
    let directory = wide_os(current_directory);
    let primary = unsafe {
        CreateProcessAsUserW(
            Some(token),
            PCWSTR(application.as_ptr()),
            Some(PWSTR(command_line.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_SUSPENDED,
            None,
            PCWSTR(directory.as_ptr()),
            &raw const startup,
            &mut information,
        )
    };
    if primary.is_err() {
        information = PROCESS_INFORMATION::default();
        startup = STARTUPINFOW {
            cb: u32::try_from(size_of::<STARTUPINFOW>())?,
            ..Default::default()
        };
        unsafe {
            CreateProcessWithTokenW(
                token,
                Default::default(),
                PCWSTR(application.as_ptr()),
                Some(PWSTR(command_line.as_mut_ptr())),
                CREATE_SUSPENDED,
                None,
                PCWSTR(directory.as_ptr()),
                &raw const startup,
                &mut information,
            )?
        };
    }
    Ok(child_from_information(information)?)
}

struct TestAppContainerProfile {
    name: windows::core::HSTRING,
    sid: OwnedSid,
}

impl TestAppContainerProfile {
    fn create(name: &str) -> Result<Self, WindowsError> {
        let name = windows::core::HSTRING::from(name);
        let sid = unsafe { CreateAppContainerProfile(&name, &name, &name, None)? };
        Ok(Self {
            name,
            sid: OwnedSid(sid),
        })
    }
}

impl Drop for TestAppContainerProfile {
    fn drop(&mut self) {
        let _ = unsafe { DeleteAppContainerProfile(&self.name) };
    }
}

fn derive_app_container_sid(name: &str) -> Result<OwnedSid, WindowsError> {
    let sid =
        unsafe { DeriveAppContainerSidFromAppContainerName(&windows::core::HSTRING::from(name))? };
    Ok(OwnedSid(sid))
}

fn launch_app_container(
    executable: &Path,
    arguments: &[String],
    app_container_sid: PSID,
) -> Result<ChildProcess, Box<dyn Error>> {
    if !executable.is_file() {
        return Err(format!("child executable does not exist: {}", executable.display()).into());
    }
    let mut bytes = 0_usize;
    let first = unsafe { InitializeProcThreadAttributeList(None, 1, None, &mut bytes) };
    if first.is_ok() || bytes == 0 {
        return Err("cannot size process attribute list".into());
    }
    let mut storage = vec![0_usize; bytes.div_ceil(size_of::<usize>())];
    let attributes = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast::<c_void>());
    unsafe { InitializeProcThreadAttributeList(Some(attributes), 1, None, &mut bytes)? };
    let capabilities = SECURITY_CAPABILITIES {
        AppContainerSid: app_container_sid,
        Capabilities: std::ptr::null_mut(),
        CapabilityCount: 0,
        Reserved: 0,
    };
    let update = unsafe {
        UpdateProcThreadAttribute(
            attributes,
            0,
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
            Some((&raw const capabilities).cast::<c_void>()),
            size_of::<SECURITY_CAPABILITIES>(),
            None,
            None,
        )
    };
    if let Err(error) = update {
        unsafe { DeleteProcThreadAttributeList(attributes) };
        return Err(error.into());
    }

    let application = wide_os(executable);
    let mut command_line = wide(&build_command_line(executable, arguments));
    let directory = wide_os(
        executable
            .parent()
            .ok_or("child executable has no parent")?,
    );
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = u32::try_from(size_of::<STARTUPINFOEXW>())?;
    startup.lpAttributeList = attributes;
    let mut information = PROCESS_INFORMATION::default();
    let created = unsafe {
        CreateProcessW(
            PCWSTR(application.as_ptr()),
            Some(PWSTR(command_line.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT,
            None,
            PCWSTR(directory.as_ptr()),
            (&raw const startup.StartupInfo).cast::<STARTUPINFOW>(),
            &mut information,
        )
    };
    unsafe { DeleteProcThreadAttributeList(attributes) };
    created?;
    Ok(child_from_information(information)?)
}

fn child_from_information(information: PROCESS_INFORMATION) -> Result<ChildProcess, WindowsError> {
    Ok(ChildProcess {
        process: OwnedHandle::new(information.hProcess)?,
        thread: OwnedHandle::new(information.hThread)?,
        process_id: information.dwProcessId,
        completed: false,
    })
}

fn resume_child(child: &mut ChildProcess) -> Result<(), Box<dyn Error>> {
    let previous = unsafe { ResumeThread(child.thread.0) };
    if previous == u32::MAX {
        return Err(WindowsError::from_thread().into());
    }
    Ok(())
}

fn report_child(
    mode: &str,
    mut child: ChildProcess,
    timeout: Duration,
    app_container: Option<(&str, &str)>,
) -> Result<(), Box<dyn Error>> {
    let context = inspect_process(child.process_id)?;
    resume_child(&mut child)?;
    let timeout_ms = u32::try_from(timeout.as_millis())?;
    let wait = unsafe { WaitForSingleObject(child.process.0, timeout_ms) };
    let timed_out = wait == WAIT_TIMEOUT;
    if timed_out {
        unsafe { TerminateProcess(child.process.0, 0xC000_013A)? };
        let _ = unsafe { WaitForSingleObject(child.process.0, 5_000) };
    } else if wait != WAIT_OBJECT_0 {
        return Err(format!("unexpected child wait result: {}", wait.0).into());
    }
    let mut exit_code = 0_u32;
    unsafe { GetExitCodeProcess(child.process.0, &mut exit_code)? };
    child.completed = true;
    let (profile_name, profile_sid) = app_container.unwrap_or(("", ""));
    println!(
        "{{\"status\":\"passed\",\"mode\":\"{}\",\"child_exit_code\":{},\"timed_out\":{},\"profile_name\":\"{}\",\"profile_sid\":\"{}\",\"child\":{}}}",
        json(mode),
        exit_code,
        timed_out,
        json(profile_name),
        json(profile_sid),
        context.to_json()
    );
    Ok(())
}

#[derive(Debug)]
struct SecurityContext {
    process_id: u32,
    session_id: u32,
    user_sid: String,
    integrity_rid: u32,
    integrity_name: &'static str,
    is_app_container: bool,
    app_container_sid: Option<String>,
    package_family_name: Option<String>,
}

impl SecurityContext {
    fn to_json(&self) -> String {
        format!(
            "{{\"process_id\":{},\"session_id\":{},\"user_sid\":\"{}\",\"integrity_rid\":{},\"integrity_name\":\"{}\",\"is_app_container\":{},\"app_container_sid\":{},\"package_family_name\":{}}}",
            self.process_id,
            self.session_id,
            json(&self.user_sid),
            self.integrity_rid,
            self.integrity_name,
            self.is_app_container,
            optional_json(self.app_container_sid.as_deref()),
            optional_json(self.package_family_name.as_deref())
        )
    }
}

fn inspect_process(process_id: u32) -> Result<SecurityContext, Box<dyn Error>> {
    let process = OwnedHandle::new(unsafe {
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id)?
    })?;
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(process.0, TOKEN_QUERY, &mut token)? };
    let token = OwnedHandle::new(token)?;

    let user = token_buffer(token.0, TokenUser)?;
    let user_info = unsafe { &*user.as_ptr().cast::<TOKEN_USER>() };
    let integrity = token_buffer(token.0, TokenIntegrityLevel)?;
    let mandatory = unsafe { &*integrity.as_ptr().cast::<TOKEN_MANDATORY_LABEL>() };
    let integrity_rid = sid_last_sub_authority(mandatory.Label.Sid)?;
    let is_app_container = token_u32(token.0, TokenIsAppContainer)? != 0;
    let app_container_sid = if is_app_container {
        let information = token_buffer(token.0, TokenAppContainerSid)?;
        let app_container = unsafe {
            &*information
                .as_ptr()
                .cast::<TOKEN_APPCONTAINER_INFORMATION>()
        };
        if app_container.TokenAppContainer.is_invalid() {
            None
        } else {
            Some(sid_to_string(app_container.TokenAppContainer)?)
        }
    } else {
        None
    };
    let mut session_id = 0;
    unsafe { ProcessIdToSessionId(process_id, &mut session_id)? };
    Ok(SecurityContext {
        process_id,
        session_id,
        user_sid: sid_to_string(user_info.User.Sid)?,
        integrity_rid,
        integrity_name: integrity_name(integrity_rid),
        is_app_container,
        app_container_sid,
        package_family_name: package_family_name(process.0)?,
    })
}

struct TokenBuffer {
    words: Vec<usize>,
}

impl TokenBuffer {
    fn as_ptr(&self) -> *const u8 {
        self.words.as_ptr().cast::<u8>()
    }
}

fn token_buffer(
    token: HANDLE,
    class: windows::Win32::Security::TOKEN_INFORMATION_CLASS,
) -> Result<TokenBuffer, WindowsError> {
    let mut bytes = 0_u32;
    let _ = unsafe { GetTokenInformation(token, class, None, 0, &mut bytes) };
    if bytes == 0 {
        return Err(WindowsError::from_thread());
    }
    let mut words = vec![0_usize; (bytes as usize).div_ceil(size_of::<usize>())];
    unsafe {
        GetTokenInformation(
            token,
            class,
            Some(words.as_mut_ptr().cast::<c_void>()),
            bytes,
            &mut bytes,
        )?
    };
    Ok(TokenBuffer { words })
}

fn token_u32(
    token: HANDLE,
    class: windows::Win32::Security::TOKEN_INFORMATION_CLASS,
) -> Result<u32, WindowsError> {
    let mut value = 0_u32;
    let mut bytes = 0_u32;
    unsafe {
        GetTokenInformation(
            token,
            class,
            Some((&raw mut value).cast::<c_void>()),
            u32::try_from(size_of::<u32>()).expect("u32 size is bounded"),
            &mut bytes,
        )?
    };
    Ok(value)
}

fn sid_last_sub_authority(sid: PSID) -> Result<u32, Box<dyn Error>> {
    if sid.is_invalid() {
        return Err("SID is null".into());
    }
    let count = unsafe { GetSidSubAuthorityCount(sid) };
    if count.is_null() || unsafe { *count } == 0 {
        return Err("SID has no sub-authority".into());
    }
    let value = unsafe { GetSidSubAuthority(sid, u32::from(*count - 1)) };
    if value.is_null() {
        return Err("cannot read SID sub-authority".into());
    }
    Ok(unsafe { *value })
}

fn sid_to_string(sid: PSID) -> Result<String, Box<dyn Error>> {
    let mut value = PWSTR::null();
    unsafe { ConvertSidToStringSidW(sid, &mut value)? };
    let result = unsafe { value.to_string() };
    unsafe {
        LocalFree(Some(HLOCAL(value.0.cast::<c_void>())));
    }
    Ok(result?)
}

fn package_family_name(process: HANDLE) -> Result<Option<String>, Box<dyn Error>> {
    let mut length = 0_u32;
    let status = unsafe { GetPackageFamilyName(process, &mut length, None) };
    if status == APPMODEL_ERROR_NO_PACKAGE {
        return Ok(None);
    }
    if status != ERROR_INSUFFICIENT_BUFFER {
        return Err(format!("GetPackageFamilyName sizing failed: {}", status.0).into());
    }
    let mut buffer = vec![0_u16; usize::try_from(length)?];
    let status =
        unsafe { GetPackageFamilyName(process, &mut length, Some(PWSTR(buffer.as_mut_ptr()))) };
    if status.0 != 0 {
        return Err(format!("GetPackageFamilyName failed: {}", status.0).into());
    }
    let used = buffer
        .iter()
        .position(|value| *value == 0)
        .unwrap_or(buffer.len());
    Ok(Some(String::from_utf16(&buffer[..used])?))
}

const fn integrity_name(rid: u32) -> &'static str {
    match rid {
        0..=4095 => "untrusted",
        4096..=8191 => "low",
        8192..=12287 => "medium",
        12288..=16383 => "high",
        16384..=20479 => "system",
        _ => "protected",
    }
}

fn build_command_line(executable: &Path, arguments: &[String]) -> String {
    std::iter::once(executable.as_os_str().to_string_lossy().into_owned())
        .chain(arguments.iter().cloned())
        .map(|argument| quote_argument(&argument))
        .collect::<Vec<_>>()
        .join(" ")
}

fn quote_argument(value: &str) -> String {
    if !value.is_empty()
        && !value
            .chars()
            .any(|character| character.is_whitespace() || character == '"')
    {
        return value.to_owned();
    }
    let mut quoted = String::from("\"");
    let mut backslashes = 0_usize;
    for character in value.chars() {
        match character {
            '\\' => backslashes += 1,
            '"' => {
                quoted.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                quoted.push('"');
                backslashes = 0;
            }
            _ => {
                quoted.extend(std::iter::repeat_n('\\', backslashes));
                backslashes = 0;
                quoted.push(character);
            }
        }
    }
    quoted.extend(std::iter::repeat_n('\\', backslashes * 2));
    quoted.push('"');
    quoted
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_os(value: &Path) -> Vec<u16> {
    wide(&value.as_os_str().to_string_lossy())
}

fn optional_json(value: Option<&str>) -> String {
    value.map_or_else(|| "null".to_owned(), |value| format!("\"{}\"", json(value)))
}

fn json(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            character if character.is_control() => {
                use std::fmt::Write;
                let _ = write!(escaped, "\\u{:04X}", u32::from(character));
            }
            character => escaped.push(character),
        }
    }
    escaped
}
