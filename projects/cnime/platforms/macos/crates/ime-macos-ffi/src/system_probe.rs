use ime_p2p_host::HostSystemProbe;
use ime_p2p_quic::PlatformKind;

#[cfg(target_os = "macos")]
mod macos_power {
    use std::ffi::{CStr, c_char, c_void};

    type CFTypeRef = *const c_void;
    type CFStringRef = *const c_void;

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOPSCopyPowerSourcesInfo() -> CFTypeRef;
        fn IOPSGetProvidingPowerSourceType(snapshot: CFTypeRef) -> CFStringRef;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(cf: CFTypeRef);
        fn CFStringGetCStringPtr(the_string: CFStringRef, encoding: u32) -> *const c_char;
        fn CFStringGetCString(
            the_string: CFStringRef,
            buffer: *mut c_char,
            buffer_size: isize,
            encoding: u32,
        ) -> u8;
    }

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    pub(crate) fn is_on_ac_power() -> bool {
        // SAFETY: CoreFoundation & IOKit power-source snapshot APIs follow Create/Copy rule;
        // `IOPSCopyPowerSourcesInfo` returns a retained CFTypeRef that we release unconditionally.
        unsafe {
            let info = IOPSCopyPowerSourcesInfo();
            if info.is_null() {
                return true;
            }
            let src = IOPSGetProvidingPowerSourceType(info);
            let mut is_battery = false;
            if !src.is_null() {
                let direct = CFStringGetCStringPtr(src, K_CF_STRING_ENCODING_UTF8);
                if !direct.is_null() {
                    if let Ok(s) = CStr::from_ptr(direct).to_str() {
                        is_battery = s.eq_ignore_ascii_case("Battery Power");
                    }
                } else {
                    let mut buf = [0 as c_char; 64];
                    if CFStringGetCString(src, buf.as_mut_ptr(), 64, K_CF_STRING_ENCODING_UTF8) != 0 {
                        if let Ok(s) = CStr::from_ptr(buf.as_ptr()).to_str() {
                            is_battery = s.eq_ignore_ascii_case("Battery Power");
                        }
                    }
                }
            }
            CFRelease(info);
            !is_battery
        }
    }
}

/// System probe for macOS (`IOKit` AC power + `localtime_r` UTC offset + `PlatformKind::MacOS`).
pub struct MacOsSystemProbe;

impl HostSystemProbe for MacOsSystemProbe {
    fn is_on_ac_power(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            macos_power::is_on_ac_power()
        }
        #[cfg(not(target_os = "macos"))]
        {
            true
        }
    }

    fn local_utc_offset_minutes(&self) -> i32 {
        #[cfg(unix)]
        {
            // SAFETY: `libc::time` and `libc::localtime_r` write to stack-allocated structs.
            unsafe {
                let mut t: libc::time_t = 0;
                libc::time(&mut t);
                let mut tm: libc::tm = std::mem::zeroed();
                if !libc::localtime_r(&t, &mut tm).is_null() {
                    return (tm.tm_gmtoff / 60) as i32;
                }
            }
            0
        }
        #[cfg(not(unix))]
        {
            0
        }
    }

    fn platform_kind(&self) -> PlatformKind {
        PlatformKind::MacOS
    }

    fn host_device_name(&self) -> String {
        #[cfg(unix)]
        {
            let mut buf = [0 as std::ffi::c_char; 256];
            // SAFETY: `gethostname` writes within `buf.len()`; force trailing NUL before `CStr::from_ptr`.
            let rc = unsafe { libc::gethostname(buf.as_mut_ptr(), buf.len()) };
            buf[buf.len() - 1] = 0;
            if rc == 0 {
                // SAFETY: `gethostname` succeeds with a valid buffer inside `buf`.
                let raw = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
                    .to_string_lossy()
                    .into_owned();
                let trimmed = raw
                    .trim()
                    .trim_end_matches(".local")
                    .trim();
                if let Ok(clean) = ime_p2p_quic::sanitize_device_name(trimmed) {
                    if !clean.is_empty() {
                        return clean;
                    }
                }
            }
        }
        for key in ["COMPUTERNAME", "HOSTNAME"] {
            if let Ok(v) = std::env::var(key) {
                if let Ok(clean) = ime_p2p_quic::sanitize_device_name(v.trim()) {
                    if !clean.is_empty() {
                        return clean;
                    }
                }
            }
        }
        "Mac".to_owned()
    }
}
