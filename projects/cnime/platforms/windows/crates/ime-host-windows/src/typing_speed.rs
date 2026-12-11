//! Windows wrapper supplying `GetLocalTime` to the shared `ime-ui-shared::typing_speed` meter.
use std::io;
use std::path::PathBuf;

use ime_ipc_protocol::TypingCounters;
#[allow(unused_imports)]
pub(crate) use ime_ui_shared::typing_speed::{
    DayStats, HISTORY_COLUMNS, SessionKey, SpeedPhase, SpeedReading, SpeedSummary,
};
use windows::Win32::System::SystemInformation::GetLocalTime;

#[derive(Clone)]
pub(crate) struct TypingSpeed(ime_ui_shared::typing_speed::TypingSpeed);

impl Default for TypingSpeed {
    fn default() -> Self {
        Self::open(None)
    }
}

impl TypingSpeed {
    #[allow(dead_code)]
    pub(crate) fn open(path: Option<PathBuf>) -> Self {
        Self(ime_ui_shared::typing_speed::TypingSpeed::open_with_clock(
            path,
            local_day,
        ))
    }

    pub(crate) fn apply(&self, key: SessionKey, revision: u64, counters: TypingCounters) {
        self.0.apply(key, revision, counters);
    }

    pub(crate) fn reading(&self) -> SpeedReading {
        self.0.reading()
    }

    pub(crate) fn summary(&self) -> SpeedSummary {
        self.0.summary()
    }

    pub(crate) fn save(&self, force: bool) {
        self.0.save(force);
    }

    pub(crate) fn clear(&self) -> io::Result<()> {
        self.0.clear()
    }
}

fn local_day() -> u32 {
    // SAFETY: GetLocalTime only writes the returned structure.
    let time = unsafe { GetLocalTime() };
    u32::from(time.wYear) * 10_000 + u32::from(time.wMonth) * 100 + u32::from(time.wDay)
}
