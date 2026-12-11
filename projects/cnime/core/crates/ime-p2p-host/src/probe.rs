use ime_p2p_quic::{PlatformKind, sanitize_device_name};

/// Platform-specific host telemetry & power/timezone probe used by `ime-p2p-host`.
pub trait HostSystemProbe: Send + Sync {
    /// Returns `false` only when the host is running explicitly on battery power.
    fn is_on_ac_power(&self) -> bool;

    /// Returns the local timezone offset from UTC in minutes (e.g. UTC+8 -> `+480`).
    fn local_utc_offset_minutes(&self) -> i32;

    /// Returns the host platform identity advertised during pairing & hub link.
    fn platform_kind(&self) -> PlatformKind;

    /// Returns a human-readable default device name when hostname lookup is unavailable.
    fn host_device_name(&self) -> String {
        for var in ["COMPUTERNAME", "HOSTNAME"] {
            if let Ok(raw) = std::env::var(var)
                && let Ok(clean) = sanitize_device_name(&raw)
            {
                return clean;
            }
        }
        match self.platform_kind() {
            PlatformKind::Windows => "Windows-PC".to_owned(),
            PlatformKind::MacOS => "Mac".to_owned(),
            PlatformKind::Android => "Android".to_owned(),
        }
    }
}

/// Fallback system probe assuming AC power and UTC+0 when OS probes are unavailable.
#[derive(Clone, Copy, Debug)]
pub struct DefaultSystemProbe {
    pub platform: PlatformKind,
    pub on_ac_power: bool,
    pub utc_offset_minutes: i32,
}

impl DefaultSystemProbe {
    pub const fn new(platform: PlatformKind) -> Self {
        Self {
            platform,
            on_ac_power: true,
            utc_offset_minutes: 0,
        }
    }
}

impl HostSystemProbe for DefaultSystemProbe {
    fn is_on_ac_power(&self) -> bool {
        self.on_ac_power
    }

    fn local_utc_offset_minutes(&self) -> i32 {
        self.utc_offset_minutes
    }

    fn platform_kind(&self) -> PlatformKind {
        self.platform
    }
}
