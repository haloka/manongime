use std::sync::Weak;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ControlRequest {
    GetSnapshot,
    SaveConfig {
        config_json: String,
        #[serde(default)]
        expected_revision: Option<u64>,
    },
    ApplyDataAction {
        action_json: String,
    },
    GetSpeedSummary,
    GetP2pState,
    P2pAction {
        action_json: String,
    },
    SetStatusField {
        field: String,
        value: bool,
        int_value: Option<u8>,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ControlResponse {
    pub ok: bool,
    pub payload_json: String,
    pub error: Option<String>,
}

impl ControlResponse {
    pub fn success(payload_json: String) -> Self {
        Self {
            ok: true,
            payload_json,
            error: None,
        }
    }

    pub fn failure(err: impl ToString) -> Self {
        Self {
            ok: false,
            payload_json: "{}".to_owned(),
            error: Some(err.to_string()),
        }
    }
}

/// Dispatcher implemented by `MacImeEngine` so UDS requests and unit tests share one JSON contract.
pub trait ControlDispatcher: Send + Sync {
    fn handle_control(&self, req: ControlRequest) -> ControlResponse;
}

pub fn dispatch_control_line(dispatcher: &dyn ControlDispatcher, line: &str) -> String {
    let resp = match serde_json::from_str::<ControlRequest>(line.trim()) {
        Ok(req) => dispatcher.handle_control(req),
        Err(err) => ControlResponse::failure(format!("invalid control request JSON: {err}")),
    };
    serde_json::to_string(&resp).unwrap_or_else(|_| {
        r#"{"ok":false,"payload_json":"{}","error":"response serialize error"}"#.to_owned()
    })
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn is_valid_team_id(team_id: &str) -> bool {
    !team_id.is_empty()
        && team_id.len() <= 32
        && team_id.bytes().all(|b| b.is_ascii_alphanumeric())
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn is_allowed_macos_signing_identifier(id: &str) -> bool {
    matches!(
        id,
        "com.manongime.inputmethod.MaNongIme"
            | "com.manongime.inputmethod.MaNongIme.Settings"
    )
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn cdhash_constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() < 20 || a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn resolve_host_app_bundle_root(
    self_exe: &std::path::Path,
) -> Option<std::path::PathBuf> {
    use std::ffi::OsStr;
    if self_exe.file_name().and_then(OsStr::to_str) != Some("MaNongIme") {
        return None;
    }
    let macos_dir = self_exe.parent()?;
    if macos_dir.file_name().and_then(OsStr::to_str) != Some("MacOS") {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name().and_then(OsStr::to_str) != Some("Contents") {
        return None;
    }
    let bundle_root = contents_dir.parent()?;
    if bundle_root.file_name().and_then(OsStr::to_str) != Some("MaNongIme.app") {
        return None;
    }
    Some(bundle_root.to_path_buf())
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn match_same_bundle_sibling(
    bundle_root: &std::path::Path,
    peer_path: &std::path::Path,
) -> Option<(std::path::PathBuf, &'static str)> {
    let settings_bundle = bundle_root
        .join("Contents")
        .join("Helpers")
        .join("MaNongImeSettings.app");
    let settings_exe = settings_bundle
        .join("Contents")
        .join("MacOS")
        .join("MaNongImeSettings");
    if peer_path == settings_bundle || peer_path == settings_exe {
        return Some((
            settings_bundle,
            "com.manongime.inputmethod.MaNongIme.Settings",
        ));
    }
    let host_exe = bundle_root
        .join("Contents")
        .join("MacOS")
        .join("MaNongIme");
    if peer_path == bundle_root || peer_path == host_exe {
        return Some((
            bundle_root.to_path_buf(),
            "com.manongime.inputmethod.MaNongIme",
        ));
    }
    None
}

#[cfg(any(all(target_os = "macos", debug_assertions), test))]
pub(crate) fn is_allowed_debug_peer_path(
    self_exe: &std::path::Path,
    peer_exe: &std::path::Path,
    same_pid: bool,
) -> bool {
    use std::ffi::OsStr;

    if same_pid && self_exe == peer_exe {
        return true;
    }

    let allowed_bundle_leaf = |name: Option<&OsStr>| {
        matches!(
            name.and_then(OsStr::to_str),
            Some(
                "MaNongIme"
                    | "MaNongImeApp"
                    | "MaNongImeSettings"
                    | "MaNongIme.app"
                    | "MaNongImeSettings.app"
            )
        )
    };

    // Case 1: both executables live inside the same `MaNongIme.app` bundle.
    if let Some(bundle_root) = self_exe
        .ancestors()
        .find(|p| p.file_name().and_then(OsStr::to_str) == Some("MaNongIme.app"))
    {
        if peer_exe.starts_with(bundle_root) && allowed_bundle_leaf(peer_exe.file_name()) {
            return true;
        }
    }

    // Case 2: local `swift build` binaries sitting side-by-side in the same debug build directory.
    if let (Some(self_dir), Some(peer_dir)) = (self_exe.parent(), peer_exe.parent()) {
        if self_dir == peer_dir
            && matches!(
                peer_exe.file_name().and_then(OsStr::to_str),
                Some("MaNongIme" | "MaNongImeApp" | "MaNongImeSettings")
            )
        {
            return true;
        }
    }

    false
}

#[cfg(target_os = "macos")]
mod macos_peer_auth {
    use std::ffi::{CStr, c_char, c_void};
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::net::UnixStream;
    use std::path::Path;
    use std::ptr;
    use std::sync::OnceLock;

    use super::{
        cdhash_constant_time_eq, is_allowed_macos_signing_identifier, is_valid_team_id,
        match_same_bundle_sibling, resolve_host_app_bundle_root,
    };

    // Darwin <sys/un.h>: SOL_LOCAL = 0, LOCAL_PEERTOKEN = 0x006.
    const SOL_LOCAL: libc::c_int = 0;
    const LOCAL_PEERTOKEN: libc::c_int = 0x006;

    #[repr(C)]
    struct CfOpaque {
        _p: [u8; 0],
    }

    type OSStatus = i32;
    type CFTypeRef = *const c_void;
    type CFAllocatorRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFDataRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFMutableDictionaryRef = *mut c_void;
    type CFNumberRef = *const c_void;
    type CFURLRef = *const c_void;
    type SecCodeRef = *const c_void;
    type SecStaticCodeRef = *const c_void;
    type SecRequirementRef = *const c_void;
    type SecCSFlags = u32;

    const ERR_SEC_SUCCESS: OSStatus = 0;
    const K_SEC_CS_DEFAULT_FLAGS: SecCSFlags = 0;
    const K_SEC_CS_SIGNING_INFORMATION: SecCSFlags = 1 << 1;
    const K_SEC_CODE_SIGNATURE_ADHOC: u32 = 0x0002;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_CF_NUMBER_SINT64_TYPE: isize = 4;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct AuditToken {
        val: [u32; 8],
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFAllocatorDefault: CFAllocatorRef;
        static kCFTypeDictionaryKeyCallBacks: CfOpaque;
        static kCFTypeDictionaryValueCallBacks: CfOpaque;
        fn CFDictionaryCreateMutable(
            allocator: CFAllocatorRef,
            capacity: isize,
            key_callbacks: *const CfOpaque,
            value_callbacks: *const CfOpaque,
        ) -> CFMutableDictionaryRef;
        fn CFDictionarySetValue(dict: CFMutableDictionaryRef, key: CFTypeRef, value: CFTypeRef);
        fn CFDictionaryGetValue(dict: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef;
        fn CFDataCreate(alloc: CFAllocatorRef, bytes: *const u8, length: isize) -> CFDataRef;
        fn CFDataGetTypeID() -> usize;
        fn CFDataGetLength(the_data: CFDataRef) -> isize;
        fn CFDataGetBytePtr(the_data: CFDataRef) -> *const u8;
        fn CFStringCreateWithBytes(
            alloc: CFAllocatorRef,
            bytes: *const u8,
            num_bytes: isize,
            encoding: u32,
            is_external_representation: u8,
        ) -> CFStringRef;
        fn CFGetTypeID(cf: CFTypeRef) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFNumberGetTypeID() -> usize;
        fn CFStringGetCString(
            the_string: CFStringRef,
            buffer: *mut c_char,
            buffer_size: isize,
            encoding: u32,
        ) -> u8;
        fn CFNumberGetValue(
            number: CFNumberRef,
            the_type: isize,
            value_ptr: *mut c_void,
        ) -> u8;
        fn CFURLGetFileSystemRepresentation(
            url: CFURLRef,
            resolve_against_base: u8,
            buffer: *mut u8,
            max_buf_len: isize,
        ) -> u8;
        fn CFURLCreateFromFileSystemRepresentation(
            allocator: CFAllocatorRef,
            buffer: *const u8,
            buf_len: isize,
            is_directory: u8,
        ) -> CFURLRef;
        fn CFRelease(cf: CFTypeRef);
    }

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        static kSecGuestAttributeAudit: CFStringRef;
        static kSecCodeInfoIdentifier: CFStringRef;
        static kSecCodeInfoTeamIdentifier: CFStringRef;
        static kSecCodeInfoFlags: CFStringRef;
        static kSecCodeInfoUnique: CFStringRef;
        fn SecCodeCopySelf(flags: SecCSFlags, self_code: *mut SecCodeRef) -> OSStatus;
        fn SecCodeCopyGuestWithAttributes(
            host: SecCodeRef,
            attributes: CFDictionaryRef,
            flags: SecCSFlags,
            guest: *mut SecCodeRef,
        ) -> OSStatus;
        fn SecCodeCopyStaticCode(
            code: SecCodeRef,
            flags: SecCSFlags,
            static_code: *mut SecStaticCodeRef,
        ) -> OSStatus;
        fn SecStaticCodeCreateWithPath(
            path: CFURLRef,
            flags: SecCSFlags,
            static_code: *mut SecStaticCodeRef,
        ) -> OSStatus;
        fn SecCodeCopySigningInformation(
            code: SecStaticCodeRef,
            flags: SecCSFlags,
            information: *mut CFDictionaryRef,
        ) -> OSStatus;
        fn SecRequirementCreateWithString(
            text: CFStringRef,
            flags: SecCSFlags,
            requirement: *mut SecRequirementRef,
        ) -> OSStatus;
        fn SecCodeCheckValidity(
            code: SecCodeRef,
            flags: SecCSFlags,
            requirement: SecRequirementRef,
        ) -> OSStatus;
        fn SecStaticCodeCheckValidity(
            static_code: SecStaticCodeRef,
            flags: SecCSFlags,
            requirement: SecRequirementRef,
        ) -> OSStatus;
        fn SecCodeCopyPath(
            static_code: SecStaticCodeRef,
            flags: SecCSFlags,
            path: *mut CFURLRef,
        ) -> OSStatus;
    }

    #[cfg(debug_assertions)]
    extern "C" {
        fn proc_pidpath(pid: libc::c_int, buffer: *mut c_void, buffersize: u32) -> libc::c_int;
    }

    struct CfGuard(CFTypeRef);

    impl Drop for CfGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Every pointer wrapped in `CfGuard` follows the CF Create/Copy rule.
                unsafe { CFRelease(self.0) };
            }
        }
    }

    unsafe fn cf_string_from_str(s: &str) -> Option<CfGuard> {
        let cf = CFStringCreateWithBytes(
            kCFAllocatorDefault,
            s.as_ptr(),
            s.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
            0,
        );
        if cf.is_null() {
            None
        } else {
            Some(CfGuard(cf))
        }
    }

    unsafe fn cf_string_to_rust(cf: CFTypeRef) -> Option<String> {
        if cf.is_null() || CFGetTypeID(cf) != CFStringGetTypeID() {
            return None;
        }
        let mut buf = [0 as c_char; 512];
        if CFStringGetCString(
            cf as CFStringRef,
            buf.as_mut_ptr(),
            buf.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
        ) == 0
        {
            return None;
        }
        buf[buf.len() - 1] = 0;
        CStr::from_ptr(buf.as_ptr())
            .to_str()
            .ok()
            .map(str::to_owned)
    }

    unsafe fn cf_number_u32(cf: CFTypeRef) -> Option<u32> {
        if cf.is_null() || CFGetTypeID(cf) != CFNumberGetTypeID() {
            return None;
        }
        let mut val: i64 = 0;
        if CFNumberGetValue(
            cf as CFNumberRef,
            K_CF_NUMBER_SINT64_TYPE,
            (&raw mut val).cast(),
        ) == 0
        {
            return None;
        }
        u32::try_from(val).ok()
    }

    fn peer_audit_token(stream: &UnixStream) -> Option<AuditToken> {
        let mut token = AuditToken { val: [0_u32; 8] };
        let mut len = std::mem::size_of::<AuditToken>() as libc::socklen_t;
        // SAFETY: `getsockopt(SOL_LOCAL, LOCAL_PEERTOKEN)` fills `AuditToken` up to `len`.
        let rc = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                SOL_LOCAL,
                LOCAL_PEERTOKEN,
                (&raw mut token).cast(),
                &mut len,
            )
        };
        if rc == 0 && len as usize == std::mem::size_of::<AuditToken>() {
            Some(token)
        } else {
            None
        }
    }

    unsafe fn cf_data_to_vec(cf: CFTypeRef) -> Option<Vec<u8>> {
        if cf.is_null() || CFGetTypeID(cf) != CFDataGetTypeID() {
            return None;
        }
        let len = CFDataGetLength(cf as CFDataRef);
        if !(20..=128).contains(&len) {
            return None;
        }
        let ptr_bytes = CFDataGetBytePtr(cf as CFDataRef);
        if ptr_bytes.is_null() {
            return None;
        }
        Some(std::slice::from_raw_parts(ptr_bytes, len as usize).to_vec())
    }

    struct SigningInfo {
        identifier: Option<String>,
        team_id: Option<String>,
        flags: u32,
        cdhash: Option<Vec<u8>>,
    }

    unsafe fn copy_signing_info(static_code: SecStaticCodeRef) -> Option<SigningInfo> {
        let mut info_dict: CFDictionaryRef = ptr::null();
        if SecCodeCopySigningInformation(static_code, K_SEC_CS_SIGNING_INFORMATION, &mut info_dict)
            != ERR_SEC_SUCCESS
            || info_dict.is_null()
        {
            return None;
        }
        let info_guard = CfGuard(info_dict);
        let identifier = cf_string_to_rust(CFDictionaryGetValue(info_guard.0, kSecCodeInfoIdentifier));
        let team_id = cf_string_to_rust(CFDictionaryGetValue(info_guard.0, kSecCodeInfoTeamIdentifier));
        let flags = cf_number_u32(CFDictionaryGetValue(info_guard.0, kSecCodeInfoFlags)).unwrap_or(0);
        let cdhash = cf_data_to_vec(CFDictionaryGetValue(info_guard.0, kSecCodeInfoUnique));
        Some(SigningInfo {
            identifier,
            team_id,
            flags,
            cdhash,
        })
    }

    fn self_team_id() -> Option<&'static str> {
        static SELF_TEAM: OnceLock<Option<String>> = OnceLock::new();
        SELF_TEAM
            .get_or_init(|| unsafe {
                let mut self_code: SecCodeRef = ptr::null();
                if SecCodeCopySelf(K_SEC_CS_DEFAULT_FLAGS, &mut self_code) != ERR_SEC_SUCCESS
                    || self_code.is_null()
                {
                    return None;
                }
                let self_code_guard = CfGuard(self_code);
                let mut self_static: SecStaticCodeRef = ptr::null();
                if SecCodeCopyStaticCode(
                    self_code_guard.0,
                    K_SEC_CS_DEFAULT_FLAGS,
                    &mut self_static,
                ) != ERR_SEC_SUCCESS
                    || self_static.is_null()
                {
                    return None;
                }
                let self_static_guard = CfGuard(self_static);
                let info = copy_signing_info(self_static_guard.0)?;
                if (info.flags & K_SEC_CODE_SIGNATURE_ADHOC) != 0 {
                    return None;
                }
                info.team_id.filter(|t| is_valid_team_id(t))
            })
            .as_deref()
    }

    unsafe fn copy_guest_code_for_audit_token(token: &AuditToken) -> Option<CfGuard> {
        let dict = CFDictionaryCreateMutable(
            kCFAllocatorDefault,
            1,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        );
        if dict.is_null() {
            return None;
        }
        let dict_guard = CfGuard(dict as CFTypeRef);
        let token_bytes = std::slice::from_raw_parts(
            (token as *const AuditToken).cast::<u8>(),
            std::mem::size_of::<AuditToken>(),
        );
        let data = CFDataCreate(
            kCFAllocatorDefault,
            token_bytes.as_ptr(),
            token_bytes.len() as isize,
        );
        if data.is_null() {
            return None;
        }
        let data_guard = CfGuard(data);
        CFDictionarySetValue(dict, kSecGuestAttributeAudit, data_guard.0);

        let mut guest: SecCodeRef = ptr::null();
        let status = SecCodeCopyGuestWithAttributes(
            ptr::null(),
            dict_guard.0,
            K_SEC_CS_DEFAULT_FLAGS,
            &mut guest,
        );
        if status == ERR_SEC_SUCCESS && !guest.is_null() {
            Some(CfGuard(guest))
        } else {
            None
        }
    }

    unsafe fn static_code_path(static_code: SecStaticCodeRef) -> Option<std::path::PathBuf> {
        let mut url: CFURLRef = ptr::null();
        if SecCodeCopyPath(static_code, K_SEC_CS_DEFAULT_FLAGS, &mut url) != ERR_SEC_SUCCESS
            || url.is_null()
        {
            return None;
        }
        let url_guard = CfGuard(url);
        let mut buf = [0_u8; 4096];
        if CFURLGetFileSystemRepresentation(url_guard.0, 1, buf.as_mut_ptr(), buf.len() as isize)
            == 0
        {
            return None;
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let path_str = std::str::from_utf8(&buf[..end]).ok()?;
        Some(std::path::PathBuf::from(path_str))
    }

    fn verify_adhoc_same_bundle_peer(
        bundle_root: &Path,
        guest: &CfGuard,
    ) -> Result<(), &'static str> {
        // SAFETY: Every CoreFoundation/Security handle is null-checked and wrapped in `CfGuard`.
        unsafe {
            if SecCodeCheckValidity(guest.0, K_SEC_CS_DEFAULT_FLAGS, ptr::null()) != ERR_SEC_SUCCESS
            {
                return Err("ad-hoc peer failed dynamic code signature validity check");
            }
            let mut peer_static: SecStaticCodeRef = ptr::null();
            if SecCodeCopyStaticCode(guest.0, K_SEC_CS_DEFAULT_FLAGS, &mut peer_static)
                != ERR_SEC_SUCCESS
                || peer_static.is_null()
            {
                return Err("failed to inspect ad-hoc peer static code");
            }
            let peer_static_guard = CfGuard(peer_static);
            let raw_peer_path = static_code_path(peer_static_guard.0)
                .ok_or("failed to resolve ad-hoc peer code path")?;
            let peer_path = std::fs::canonicalize(&raw_peer_path)
                .map_err(|_| "failed to canonicalize ad-hoc peer path")?;
            let (disk_bundle, expected_id) = match_same_bundle_sibling(bundle_root, &peer_path)
                .ok_or("ad-hoc peer is not a sibling executable inside the same MaNongIme.app bundle")?;

            let runtime_info = copy_signing_info(peer_static_guard.0)
                .ok_or("failed to read ad-hoc peer runtime signing information")?;
            if runtime_info.identifier.as_deref() != Some(expected_id) {
                return Err("ad-hoc peer signing identifier mismatch");
            }
            let runtime_cdhash = runtime_info
                .cdhash
                .ok_or("ad-hoc peer missing runtime cdhash")?;

            let disk_bytes = disk_bundle.as_os_str().as_bytes();
            let disk_url = CFURLCreateFromFileSystemRepresentation(
                kCFAllocatorDefault,
                disk_bytes.as_ptr(),
                disk_bytes.len() as isize,
                1,
            );
            if disk_url.is_null() {
                return Err("failed to create CFURL for on-disk sibling bundle");
            }
            let disk_url_guard = CfGuard(disk_url);
            let mut disk_static: SecStaticCodeRef = ptr::null();
            if SecStaticCodeCreateWithPath(
                disk_url_guard.0,
                K_SEC_CS_DEFAULT_FLAGS,
                &mut disk_static,
            ) != ERR_SEC_SUCCESS
                || disk_static.is_null()
            {
                return Err("failed to load on-disk sibling bundle static code");
            }
            let disk_static_guard = CfGuard(disk_static);
            if SecStaticCodeCheckValidity(disk_static_guard.0, K_SEC_CS_DEFAULT_FLAGS, ptr::null())
                != ERR_SEC_SUCCESS
            {
                return Err("on-disk sibling bundle failed code signature validity check");
            }
            let disk_info = copy_signing_info(disk_static_guard.0)
                .ok_or("failed to read on-disk sibling bundle signing information")?;
            if disk_info.identifier.as_deref() != Some(expected_id) {
                return Err("on-disk sibling bundle signing identifier mismatch");
            }
            let disk_cdhash = disk_info
                .cdhash
                .ok_or("on-disk sibling bundle missing static cdhash")?;
            if !cdhash_constant_time_eq(&runtime_cdhash, &disk_cdhash) {
                return Err("ad-hoc peer runtime cdhash does not match on-disk sibling bundle");
            }
            Ok(())
        }
    }

    #[cfg(debug_assertions)]
    fn debug_peer_path_from_pid(pid: u32) -> Option<std::path::PathBuf> {
        let pid_i32 = libc::c_int::try_from(pid).ok()?;
        if pid_i32 <= 0 {
            return None;
        }
        let mut buf = [0_u8; 4096];
        // SAFETY: `proc_pidpath` writes a NUL-terminated path up to `buf.len()` bytes.
        let len = unsafe { proc_pidpath(pid_i32, buf.as_mut_ptr().cast(), buf.len() as u32) };
        if len <= 0 {
            return None;
        }
        let n = (len as usize).min(buf.len());
        let end = buf[..n].iter().position(|&b| b == 0).unwrap_or(n);
        let path_str = std::str::from_utf8(&buf[..end]).ok()?;
        Some(std::path::PathBuf::from(path_str))
    }

    #[cfg(debug_assertions)]
    fn verify_debug_peer_fallback(
        token: &AuditToken,
        guest_code: Option<&CfGuard>,
    ) -> Result<(), &'static str> {
        let self_exe = std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .map_err(|_| "failed to resolve current executable path")?;
        let raw_peer_path = guest_code
            .and_then(|gc| unsafe {
                let mut sc: SecStaticCodeRef = ptr::null();
                if SecCodeCopyStaticCode(gc.0, K_SEC_CS_DEFAULT_FLAGS, &mut sc) == ERR_SEC_SUCCESS
                    && !sc.is_null()
                {
                    let sc_guard = CfGuard(sc);
                    static_code_path(sc_guard.0)
                } else {
                    None
                }
            })
            .or_else(|| debug_peer_path_from_pid(token.val[5]))
            .ok_or("failed to resolve debug peer executable path")?;
        let peer_exe =
            std::fs::canonicalize(&raw_peer_path).unwrap_or(raw_peer_path);
        let same_pid = token.val[5] == std::process::id();
        if super::is_allowed_debug_peer_path(&self_exe, &peer_exe, same_pid) {
            Ok(())
        } else {
            Err("debug peer executable is outside bundle/local dev allowlist")
        }
    }

    pub(super) fn verify_peer(
        stream: &UnixStream,
        self_uid: libc::uid_t,
    ) -> Result<(), &'static str> {
        let token = peer_audit_token(stream).ok_or("failed to retrieve peer audit token")?;
        // audit_token_t.val[1] is the effective UID bound by the kernel.
        if token.val[1] != self_uid {
            return Err("peer audit token UID mismatch");
        }

        // SAFETY: All CF/Security pointers are wrapped in `CfGuard` and null-checked.
        let guest_guard = unsafe { copy_guest_code_for_audit_token(&token) };

        if let Some(expected_team) = self_team_id() {
            let guest = guest_guard.ok_or("peer has no verifiable code signature")?;
            let req_text = format!(
                r#"anchor apple generic and certificate leaf[subject.OU] = "{expected_team}""#
            );
            // SAFETY: `expected_team` is validated alphanumeric; all CF objects are guarded.
            unsafe {
                let req_cf = cf_string_from_str(&req_text)
                    .ok_or("failed to allocate code requirement string")?;
                let mut req: SecRequirementRef = ptr::null();
                if SecRequirementCreateWithString(req_cf.0, K_SEC_CS_DEFAULT_FLAGS, &mut req)
                    != ERR_SEC_SUCCESS
                    || req.is_null()
                {
                    return Err("failed to compile team code requirement");
                }
                let req_guard = CfGuard(req);
                if SecCodeCheckValidity(guest.0, K_SEC_CS_DEFAULT_FLAGS, req_guard.0)
                    != ERR_SEC_SUCCESS
                {
                    return Err("peer code signature failed Apple team validity check");
                }
                let mut peer_static: SecStaticCodeRef = ptr::null();
                if SecCodeCopyStaticCode(guest.0, K_SEC_CS_DEFAULT_FLAGS, &mut peer_static)
                    != ERR_SEC_SUCCESS
                    || peer_static.is_null()
                {
                    return Err("failed to inspect peer static code");
                }
                let peer_static_guard = CfGuard(peer_static);
                let info = copy_signing_info(peer_static_guard.0)
                    .ok_or("failed to read peer signing information")?;
                if (info.flags & K_SEC_CODE_SIGNATURE_ADHOC) != 0 {
                    return Err("ad-hoc signed peer rejected");
                }
                if info.team_id.as_deref() != Some(expected_team) {
                    return Err("peer signing team mismatch");
                }
                let signing_id = info
                    .identifier
                    .as_deref()
                    .ok_or("peer missing signing identifier")?;
                if !is_allowed_macos_signing_identifier(signing_id) {
                    return Err("peer signing identifier not permitted");
                }
                return Ok(());
            }
        }

        // Ad-hoc signed `MaNongIme.app` bundle (e.g., `dev-install.sh` / open-source `.pkg`):
        // require exact same-bundle sibling path, exact bundle ID, intact signature, and matching cdhash.
        if let Ok(self_exe) = std::env::current_exe().and_then(std::fs::canonicalize) {
            if let Some(bundle_root) = resolve_host_app_bundle_root(&self_exe) {
                let guest = guest_guard
                    .as_ref()
                    .ok_or("ad-hoc bundle peer has no verifiable code signature")?;
                return verify_adhoc_same_bundle_peer(&bundle_root, guest);
            }
        }

        // Standalone release binaries outside `MaNongIme.app` without a Developer Team signature
        // remain strictly fail-closed.
        #[cfg(debug_assertions)]
        {
            verify_debug_peer_fallback(&token, guest_guard.as_ref())
        }
        #[cfg(not(debug_assertions))]
        {
            let _ = guest_guard;
            Err("standalone release control server requires valid signed team identity or MaNongIme.app bundle")
        }
    }
}

#[cfg(unix)]
struct OwnedFd(std::os::fd::RawFd);

#[cfg(unix)]
impl Drop for OwnedFd {
    fn drop(&mut self) {
        if self.0 >= 0 {
            // SAFETY: `OwnedFd` exclusively owns this open file descriptor.
            unsafe {
                libc::close(self.0);
            }
        }
    }
}

#[cfg(unix)]
fn create_wake_pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1_i32; 2];
    // SAFETY: `fds` is a valid 2-int array passed to POSIX `pipe`.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let read_fd = OwnedFd(fds[0]);
    let write_fd = OwnedFd(fds[1]);
    for fd in [read_fd.0, write_fd.0] {
        // SAFETY: `fd` is a valid open descriptor from `pipe`.
        unsafe {
            let cur_fd = libc::fcntl(fd, libc::F_GETFD);
            if cur_fd >= 0 {
                libc::fcntl(fd, libc::F_SETFD, cur_fd | libc::FD_CLOEXEC);
            }
            let cur_fl = libc::fcntl(fd, libc::F_GETFL);
            if cur_fl >= 0 {
                libc::fcntl(fd, libc::F_SETFL, cur_fl | libc::O_NONBLOCK);
            }
        }
    }
    Ok((read_fd, write_fd))
}

#[cfg(unix)]
const MAX_CONCURRENT_CONNECTIONS: usize = 8;
#[cfg(unix)]
const MAX_CONTROL_LINE_BYTES: usize = 4 * 1024 * 1024;
#[cfg(unix)]
const CLIENT_IO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

#[cfg(unix)]
struct ConnectionTracker {
    state: std::sync::Mutex<usize>,
    cvar: std::sync::Condvar,
}

#[cfg(unix)]
impl ConnectionTracker {
    fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(0),
            cvar: std::sync::Condvar::new(),
        }
    }

    fn try_acquire(self: &std::sync::Arc<Self>) -> Option<ConnectionPermit> {
        let mut active = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *active >= MAX_CONCURRENT_CONNECTIONS {
            return None;
        }
        *active += 1;
        Some(ConnectionPermit {
            tracker: std::sync::Arc::clone(self),
        })
    }

    fn wait_all_idle(&self, timeout: std::time::Duration) {
        let deadline = std::time::Instant::now() + timeout;
        let mut active = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *active > 0 {
            let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
                break;
            };
            let (guard, res) = self
                .cvar
                .wait_timeout(active, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            active = guard;
            if res.timed_out() {
                break;
            }
        }
    }
}

#[cfg(unix)]
struct ConnectionPermit {
    tracker: std::sync::Arc<ConnectionTracker>,
}

#[cfg(unix)]
impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        let mut active = self
            .tracker
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *active = active.saturating_sub(1);
        self.tracker.cvar.notify_all();
    }
}

#[cfg(unix)]
pub struct UdsControlServer {
    socket_path: std::path::PathBuf,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    tracker: std::sync::Arc<ConnectionTracker>,
    wake_write: OwnedFd,
    join: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
fn peer_uid_matches(stream: &std::os::unix::net::UnixStream, self_uid: libc::uid_t) -> bool {
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "ios"
    ))]
    {
        use std::os::fd::AsRawFd;
        let mut peer_uid: libc::uid_t = u32::MAX;
        let mut peer_gid: libc::gid_t = u32::MAX;
        // SAFETY: `getpeereid` writes two integer stack locals for a connected AF_UNIX fd.
        let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut peer_uid, &mut peer_gid) };
        rc == 0 && peer_uid == self_uid
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: `getsockopt(SO_PEERCRED)` writes `ucred` sized by `len`.
        let rc = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&raw mut cred).cast(),
                &mut len,
            )
        };
        rc == 0 && cred.uid == self_uid
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "ios",
        target_os = "linux"
    )))]
    {
        let _ = (stream, self_uid);
        false
    }
}

#[cfg(unix)]
fn verify_peer_identity(
    stream: &std::os::unix::net::UnixStream,
    self_uid: libc::uid_t,
) -> Result<(), &'static str> {
    #[cfg(target_os = "macos")]
    {
        macos_peer_auth::verify_peer(stream, self_uid)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (stream, self_uid);
        Ok(())
    }
}

#[cfg(unix)]
fn write_response_line(
    stream: &mut std::os::unix::net::UnixStream,
    reply_json: &str,
    timeout: std::time::Duration,
) {
    use std::io::Write;
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(timeout));
    let _ = stream.write_all(reply_json.as_bytes());
    let _ = stream.write_all(b"\n");
    let _ = stream.flush();
}

#[cfg(unix)]
fn read_line_bounded_with_stop(
    stream: &mut std::os::unix::net::UnixStream,
    stop: &std::sync::atomic::AtomicBool,
    max_bytes: usize,
    timeout: std::time::Duration,
) -> std::io::Result<Option<String>> {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    let _ = stream.set_nonblocking(true);
    let deadline = Instant::now() + timeout;
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 4096];

    loop {
        if stop.load(Ordering::Acquire) {
            return Ok(None);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "control request timed out",
            ));
        }
        let slice_ms = deadline
            .saturating_duration_since(now)
            .min(Duration::from_millis(50))
            .as_millis()
            .clamp(1, 50) as libc::c_int;
        let mut pfd = libc::pollfd {
            fd: stream.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` references an open descriptor owned by `stream`.
        let rc = unsafe { libc::poll(&mut pfd, 1, slice_ms) };
        if rc < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(std::io::Error::last_os_error());
        }
        if rc == 0 {
            continue;
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let data = &chunk[..n];
                if let Some(pos) = data.iter().position(|&b| b == b'\n') {
                    if buf.len().saturating_add(pos + 1) > max_bytes {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "control request line too large",
                        ));
                    }
                    buf.extend_from_slice(&data[..=pos]);
                    break;
                }
                if buf.len().saturating_add(n) > max_bytes {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "control request line too large",
                    ));
                }
                buf.extend_from_slice(data);
            }
            Err(err)
                if err.kind() == std::io::ErrorKind::WouldBlock
                    || err.kind() == std::io::ErrorKind::Interrupted =>
            {
                continue;
            }
            Err(err) => return Err(err),
        }
    }

    if buf.is_empty() {
        return Ok(None);
    }
    let line = String::from_utf8(buf)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid UTF-8"))?;
    Ok(Some(line))
}

#[cfg(unix)]
fn handle_client_connection(
    mut stream: std::os::unix::net::UnixStream,
    self_uid: libc::uid_t,
    disp: std::sync::Arc<dyn ControlDispatcher>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    _permit: ConnectionPermit,
) {
    if let Err(reason) = verify_peer_identity(&stream, self_uid) {
        let reply = serde_json::to_string(&ControlResponse::failure(format!(
            "unauthorized control client: {reason}"
        )))
        .unwrap_or_else(|_| {
            r#"{"ok":false,"payload_json":"{}","error":"unauthorized control client"}"#.to_owned()
        });
        write_response_line(&mut stream, &reply, std::time::Duration::from_millis(200));
        return;
    }

    if let Ok(Some(line)) = read_line_bounded_with_stop(
        &mut stream,
        stop.as_ref(),
        MAX_CONTROL_LINE_BYTES,
        CLIENT_IO_TIMEOUT,
    ) {
        if !line.trim().is_empty() {
            let reply = dispatch_control_line(disp.as_ref(), &line);
            write_response_line(&mut stream, &reply, CLIENT_IO_TIMEOUT);
        }
    }
}

#[cfg(unix)]
impl UdsControlServer {
    pub fn start(
        socket_path: std::path::PathBuf,
        dispatcher: Weak<dyn ControlDispatcher>,
    ) -> std::io::Result<Self> {
        use std::io::Write;
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
        use std::os::unix::net::UnixListener;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        // SAFETY: `libc::geteuid()` is always safe to call.
        let self_uid = unsafe { libc::geteuid() };
        if let Some(parent) = socket_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
            let parent_meta = std::fs::symlink_metadata(parent)?;
            if parent_meta.file_type().is_symlink() || !parent_meta.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "control socket parent must be a real directory",
                ));
            }
            if parent_meta.uid() != self_uid {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "control socket parent directory not owned by current user",
                ));
            }
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
        }
        match std::fs::symlink_metadata(&socket_path) {
            Ok(meta) => {
                if meta.uid() != self_uid || !meta.file_type().is_socket() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "refusing to remove non-socket or foreign control socket path",
                    ));
                }
                std::fs::remove_file(&socket_path)?;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        let listener = UnixListener::bind(&socket_path)?;
        std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;

        let (wake_read, wake_write) = create_wake_pipe()?;
        let stop = Arc::new(AtomicBool::new(false));
        let tracker = Arc::new(ConnectionTracker::new());
        let stop_bg = Arc::clone(&stop);
        let tracker_bg = Arc::clone(&tracker);
        let sock_bg = socket_path.clone();

        let join = std::thread::Builder::new()
            .name("cnime-macos-uds".to_owned())
            .spawn(move || {
                'outer: while !stop_bg.load(Ordering::Acquire) {
                    let mut pfds = [
                        libc::pollfd {
                            fd: listener.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        },
                        libc::pollfd {
                            fd: wake_read.0,
                            events: libc::POLLIN,
                            revents: 0,
                        },
                    ];
                    // SAFETY: `pfds` contains two valid open fds (`listener` and `wake_read`) for this call.
                    let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
                    if rc < 0 {
                        if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                        {
                            continue;
                        }
                        std::thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                    if (pfds[1].revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP)) != 0
                        || stop_bg.load(Ordering::Acquire)
                    {
                        break;
                    }
                    if (pfds[0].revents & libc::POLLIN) == 0 {
                        continue;
                    }
                    loop {
                        if stop_bg.load(Ordering::Acquire) {
                            break 'outer;
                        }
                        match listener.accept() {
                            Ok((mut stream, _)) => {
                                let Some(disp) = dispatcher.upgrade() else {
                                    break 'outer;
                                };
                                if !peer_uid_matches(&stream, self_uid) {
                                    continue;
                                }
                                let Some(permit) = tracker_bg.try_acquire() else {
                                    // Best-effort non-blocking busy reply so accept thread never stalls.
                                    let _ = stream.set_nonblocking(true);
                                    let busy = r#"{"ok":false,"payload_json":"{}","error":"control server busy"}"#;
                                    let _ = stream.write_all(busy.as_bytes());
                                    let _ = stream.write_all(b"\n");
                                    continue;
                                };
                                let stop_worker = Arc::clone(&stop_bg);
                                let _ = std::thread::Builder::new()
                                    .name("cnime-macos-uds-worker".to_owned())
                                    .spawn(move || {
                                        handle_client_connection(
                                            stream,
                                            self_uid,
                                            disp,
                                            stop_worker,
                                            permit,
                                        );
                                    });
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                            Err(_) => {
                                std::thread::sleep(Duration::from_millis(50));
                                break;
                            }
                        }
                    }
                }
                let _ = std::fs::remove_file(sock_bg);
            })?;

        Ok(Self {
            socket_path,
            stop,
            tracker,
            wake_write,
            join: Some(join),
        })
    }

    pub fn socket_path(&self) -> &std::path::Path {
        &self.socket_path
    }
}

#[cfg(unix)]
impl Drop for UdsControlServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        let byte: u8 = 1;
        // SAFETY: `wake_write.0` is an open non-blocking pipe write fd owned by `self`.
        unsafe {
            libc::write(self.wake_write.0, (&raw const byte).cast(), 1);
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        self.tracker
            .wait_all_idle(std::time::Duration::from_secs(1));
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

#[cfg(not(unix))]
pub struct UdsControlServer;

#[cfg(not(unix))]
impl UdsControlServer {
    pub fn start(
        _socket_path: std::path::PathBuf,
        _dispatcher: Weak<dyn ControlDispatcher>,
    ) -> std::io::Result<Self> {
        Ok(Self)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn save_config_request_supports_optional_expected_revision() {
        let without_rev: ControlRequest =
            serde_json::from_str(r#"{"op":"save_config","config_json":"{}"}"#).unwrap();
        match without_rev {
            ControlRequest::SaveConfig {
                config_json,
                expected_revision,
            } => {
                assert_eq!(config_json, "{}");
                assert_eq!(expected_revision, None);
            }
            _ => panic!("expected SaveConfig"),
        }

        let with_rev: ControlRequest = serde_json::from_str(
            r#"{"op":"save_config","config_json":"{}","expected_revision":42}"#,
        )
        .unwrap();
        match with_rev {
            ControlRequest::SaveConfig {
                config_json,
                expected_revision,
            } => {
                assert_eq!(config_json, "{}");
                assert_eq!(expected_revision, Some(42));
            }
            _ => panic!("expected SaveConfig"),
        }
    }

    #[test]
    fn macos_signing_identifier_and_team_id_validation() {
        assert!(is_valid_team_id("A1B2C3D4E5"));
        assert!(!is_valid_team_id(""));
        assert!(!is_valid_team_id("A1B2\" or true"));
        assert!(!is_valid_team_id("TEAM-123"));

        assert!(is_allowed_macos_signing_identifier(
            "com.manongime.inputmethod.MaNongIme"
        ));
        assert!(is_allowed_macos_signing_identifier(
            "com.manongime.inputmethod.MaNongIme.Settings"
        ));
        // Bare names and arbitrary prefix suffixes are rejected.
        assert!(!is_allowed_macos_signing_identifier("MaNongIme"));
        assert!(!is_allowed_macos_signing_identifier("MaNongImeSettings"));
        assert!(!is_allowed_macos_signing_identifier(
            "com.manongime.inputmethod.MaNongIme.Helper"
        ));
        assert!(!is_allowed_macos_signing_identifier(
            "com.manongime.inputmethod.MaNongIme."
        ));
        assert!(!is_allowed_macos_signing_identifier(
            "com.manongime.inputmethod.MaNongImeEvil"
        ));
        assert!(!is_allowed_macos_signing_identifier("com.apple.Terminal"));
        assert!(!is_allowed_macos_signing_identifier("python3"));
    }

    #[test]
    fn adhoc_same_bundle_resolution_and_cdhash_constant_time_match() {
        let bundle_root = Path::new("/Library/Input Methods/MaNongIme.app");
        let host_exe = bundle_root
            .join("Contents")
            .join("MacOS")
            .join("MaNongIme");
        assert_eq!(
            resolve_host_app_bundle_root(&host_exe).as_deref(),
            Some(bundle_root)
        );
        // Standalone binaries and misplaced binaries inside a fake folder must not resolve as a bundle.
        assert!(resolve_host_app_bundle_root(Path::new("/tmp/MaNongIme")).is_none());
        assert!(resolve_host_app_bundle_root(Path::new("/usr/local/bin/MaNongImeApp")).is_none());
        assert!(
            resolve_host_app_bundle_root(
                &bundle_root.join("Contents").join("Resources").join("MaNongIme")
            )
            .is_none()
        );

        let settings_bundle = bundle_root
            .join("Contents")
            .join("Helpers")
            .join("MaNongImeSettings.app");
        let settings_exe = settings_bundle
            .join("Contents")
            .join("MacOS")
            .join("MaNongImeSettings");
        assert_eq!(
            match_same_bundle_sibling(bundle_root, &settings_bundle),
            Some((
                settings_bundle.clone(),
                "com.manongime.inputmethod.MaNongIme.Settings"
            ))
        );
        assert_eq!(
            match_same_bundle_sibling(bundle_root, &settings_exe),
            Some((
                settings_bundle.clone(),
                "com.manongime.inputmethod.MaNongIme.Settings"
            ))
        );
        assert_eq!(
            match_same_bundle_sibling(bundle_root, bundle_root),
            Some((
                bundle_root.to_path_buf(),
                "com.manongime.inputmethod.MaNongIme"
            ))
        );
        assert_eq!(
            match_same_bundle_sibling(bundle_root, &host_exe),
            Some((
                bundle_root.to_path_buf(),
                "com.manongime.inputmethod.MaNongIme"
            ))
        );

        // Foreign bundle copies and arbitrary files inside the bundle are rejected.
        assert!(
            match_same_bundle_sibling(
                bundle_root,
                Path::new("/tmp/MaNongIme.app/Contents/Helpers/MaNongImeSettings.app")
            )
            .is_none()
        );
        assert!(
            match_same_bundle_sibling(
                bundle_root,
                &bundle_root.join("Contents").join("Resources").join("evil")
            )
            .is_none()
        );
        assert!(match_same_bundle_sibling(bundle_root, Path::new("/usr/bin/python3")).is_none());

        // Constant-time CDHash comparison enforces minimum length and exact byte equality.
        let h20 = [0xAB_u8; 20];
        let mut h20_diff = h20;
        h20_diff[19] ^= 0x01;
        let h32 = [0xCD_u8; 32];
        assert!(cdhash_constant_time_eq(&h20, &h20));
        assert!(cdhash_constant_time_eq(&h32, &h32));
        assert!(!cdhash_constant_time_eq(&h20, &h20_diff));
        assert!(!cdhash_constant_time_eq(&h20, &h32));
        assert!(!cdhash_constant_time_eq(&[], &[]));
        assert!(!cdhash_constant_time_eq(&[0x11_u8; 19], &[0x11_u8; 19]));
    }

    #[test]
    fn debug_peer_path_allowlist_restricts_to_bundle_or_local_dev_binaries() {
        let app_host = Path::new("/Library/Input Methods/MaNongIme.app/Contents/MacOS/MaNongIme");
        let app_settings = Path::new(
            "/Library/Input Methods/MaNongIme.app/Contents/Helpers/MaNongImeSettings.app/Contents/MacOS/MaNongImeSettings",
        );
        let app_settings_bundle = Path::new(
            "/Library/Input Methods/MaNongIme.app/Contents/Helpers/MaNongImeSettings.app",
        );
        assert!(is_allowed_debug_peer_path(app_host, app_settings, false));
        assert!(is_allowed_debug_peer_path(
            app_host,
            app_settings_bundle,
            false
        ));
        assert!(!is_allowed_debug_peer_path(
            app_host,
            Path::new("/usr/bin/python3"),
            false
        ));
        assert!(!is_allowed_debug_peer_path(
            app_host,
            Path::new("/tmp/MaNongImeSettings"),
            false
        ));

        let dev_host = Path::new("/Users/dev/cnime/.build/debug/MaNongImeApp");
        let dev_settings = Path::new("/Users/dev/cnime/.build/debug/MaNongImeSettings");
        let dev_other = Path::new("/Users/dev/cnime/.build/debug/evil");
        assert!(is_allowed_debug_peer_path(dev_host, dev_settings, false));
        assert!(!is_allowed_debug_peer_path(dev_host, dev_other, false));

        // Same-process self connection (cargo test) is allowed only when PID and exe match.
        let test_bin = Path::new("/Users/dev/cnime/target/debug/deps/cnime_macos_ffi-1234");
        assert!(is_allowed_debug_peer_path(test_bin, test_bin, true));
        assert!(!is_allowed_debug_peer_path(test_bin, test_bin, false));
    }

    #[cfg(unix)]
    #[test]
    fn uds_server_handles_concurrent_requests_without_stalling_on_hung_client() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixStream;
        use std::sync::Arc;
        use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

        struct EchoDispatcher;
        impl ControlDispatcher for EchoDispatcher {
            fn handle_control(&self, _req: ControlRequest) -> ControlResponse {
                ControlResponse::success(r#"{"pong":true}"#.to_owned())
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "cnime-uds-conc-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let sock = dir.join("c.sock");
        let disp: Arc<dyn ControlDispatcher> = Arc::new(EchoDispatcher);
        let server = UdsControlServer::start(sock.clone(), Arc::downgrade(&disp)).unwrap();

        // Open a hung client that never writes a newline.
        let _hung = UnixStream::connect(&sock).unwrap();

        // A second client must still be served immediately by another worker thread.
        let start = Instant::now();
        let mut client = UnixStream::connect(&sock).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        client
            .write_all(b"{\"op\":\"get_speed_summary\"}\n")
            .unwrap();
        client.flush().unwrap();
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line).unwrap();
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "hung client must not stall accept loop"
        );
        let resp: ControlResponse = serde_json::from_str(line.trim()).unwrap();
        if cfg!(all(target_os = "macos", not(debug_assertions))) {
            assert!(
                !resp.ok,
                "unsigned release test client must be rejected fail-closed on macOS"
            );
        } else {
            assert!(resp.ok);
            assert_eq!(resp.payload_json, r#"{"pong":true}"#);
        }

        // Server drop must wake workers and finish well before CLIENT_IO_TIMEOUT (5s).
        let drop_start = Instant::now();
        drop(server);
        assert!(
            drop_start.elapsed() < Duration::from_secs(2),
            "server shutdown must not block on hung client"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
