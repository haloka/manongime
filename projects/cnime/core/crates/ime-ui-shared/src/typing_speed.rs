//! Toolbar typing-speed readout (docs/120). Each TIP session reports cumulative committed units
//! and composing time; this module turns their differences into a 15-second speed, segment
//! averages and daily totals. It never sees text, and the file keeps only per-day totals.

use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ime_ipc_protocol::TypingCounters;
use serde::{Deserialize, Serialize};

const WINDOW: Duration = Duration::from_secs(15);
const MIN_SPAN: Duration = Duration::from_secs(3);
const SEGMENT_GAP: Duration = Duration::from_secs(20);
const SUMMARY_FOR: Duration = Duration::from_secs(4);
const PAUSE_CAP: Duration = Duration::from_secs(5);
const RECORD_WINDOW: Duration = Duration::from_secs(60);
const RECORD_AFTER: Duration = Duration::from_secs(20);
/// Columns of the dot-matrix panel (docs/154) and the time between two of them: the speed as it
/// was every four seconds over the last minute.
pub const HISTORY_COLUMNS: usize = 15;
const HISTORY_STEP: Duration = Duration::from_secs(4);
/// Bursts are kept this long, so the oldest history column still has its whole speed window.
const KEEP_BURSTS: Duration = Duration::from_secs(75);
const MIN_SPREAD: Duration = Duration::from_millis(300);
const MAX_SPREAD: Duration = Duration::from_secs(8);
/// One report above this comes from a misbehaving session, not from typing.
const MAX_UNITS_PER_REPORT: u32 = 2_000;
const BASELINE_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_BASELINES: usize = 512;
const SAVE_EVERY: Duration = Duration::from_secs(60);
const KEEP_DAYS: usize = 400;
const STORE_SCHEMA: u16 = 1;
const MAX_STORE_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SessionKey {
    pub process_id: u32,
    pub thread_id: u32,
    pub session_id: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpeedPhase {
    /// No segment: the readout shows dim dashes.
    Off,
    Running,
    /// A segment just ended; `cpm` is its average for a few seconds.
    Summary,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpeedReading {
    pub phase: SpeedPhase,
    /// Units per minute: the 15-second speed while running, the segment average in summary.
    pub cpm: u32,
    pub today_units: u64,
    pub today_best: u32,
    /// The speed at each history column, oldest first; the last one is the speed now.
    pub history: [u32; HISTORY_COLUMNS],
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct DayStats {
    pub units: u64,
    pub active_ms: u64,
    /// Best one-minute average of the day.
    pub best_cpm: u32,
    pub segments: u32,
}

/// Totals for the toolbar menu and the settings window (docs/121).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SpeedSummary {
    pub today: DayStats,
    /// Best one-minute average ever kept.
    pub best_cpm: u32,
    /// Whether anything at all is kept, so clearing has something to clear.
    pub recorded: bool,
}

impl SpeedSummary {
    /// One menu row: today's units and best.
    pub fn menu_line(&self) -> String {
        match (self.today.units, self.today.best_cpm) {
            (0, _) => "今日还没有测速记录".into(),
            (units, 0) => format!("今日 {} 字", grouped(units)),
            (units, best) => format!("今日 {} 字 · 最高 {best} 字/分", grouped(units)),
        }
    }

    /// The settings window line, with active time and the all-time best.
    pub fn settings_line(&self) -> String {
        let mut parts = vec![if self.today.units == 0 {
            "今日还没有测速记录".to_owned()
        } else {
            let minutes = (self.today.active_ms + 30_000) / 60_000;
            let time = if minutes == 0 {
                "不到 1 分钟".to_owned()
            } else {
                format!("{minutes} 分钟")
            };
            format!("今日 {} 字，有效用时 {time}", grouped(self.today.units))
        }];
        if self.today.best_cpm > 0 {
            parts.push(format!("今日最高 {} 字/分", self.today.best_cpm));
        }
        if self.best_cpm > 0 {
            parts.push(format!("历史最高 {} 字/分", self.best_cpm));
        }
        parts.join("；")
    }
}

fn grouped(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[derive(Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredStats {
    schema: u16,
    best_cpm: u32,
    /// Local calendar day as `yyyymmdd`.
    days: BTreeMap<u32, DayStats>,
}

struct Burst {
    start: Instant,
    end: Instant,
    units: u32,
}

struct Segment {
    start: Instant,
    last: Instant,
    units: u64,
    active: Duration,
}

struct Baseline {
    revision: u64,
    counters: TypingCounters,
    seen: Instant,
}

#[derive(Default)]
pub(crate) struct SpeedMeter {
    bursts: VecDeque<Burst>,
    /// When typing was first seen; the history columns tick every `HISTORY_STEP` from here.
    origin: Option<Instant>,
    segment: Option<Segment>,
    summary: Option<(Instant, u32)>,
    best_cpm: u32,
    days: BTreeMap<u32, DayStats>,
    baselines: BTreeMap<SessionKey, Baseline>,
    dirty: bool,
    segment_ended: bool,
    saved_at: Option<Instant>,
}

impl SpeedMeter {
    fn from_store(bytes: &[u8]) -> Option<Self> {
        let stored: StoredStats = serde_json::from_slice(bytes).ok()?;
        (stored.schema == STORE_SCHEMA).then(|| Self {
            best_cpm: stored.best_cpm,
            days: stored.days,
            ..Self::default()
        })
    }

    /// Turns a session's cumulative counters into new typing. The first report of a session (and
    /// every report while `enabled` is false) only moves the baseline, so a restarted host or a
    /// re-enabled readout never replays earlier typing as one burst.
    pub(crate) fn apply_counters(
        &mut self,
        key: SessionKey,
        revision: u64,
        counters: TypingCounters,
        now: Instant,
        day: u32,
        enabled: bool,
    ) {
        self.baselines
            .retain(|_, baseline| now.saturating_duration_since(baseline.seen) < BASELINE_TTL);
        let Some(baseline) = self.baselines.get_mut(&key) else {
            if self.baselines.len() >= MAX_BASELINES
                && let Some(oldest) = self
                    .baselines
                    .iter()
                    .min_by_key(|(_, baseline)| baseline.seen)
                    .map(|(key, _)| *key)
            {
                self.baselines.remove(&oldest);
            }
            self.baselines.insert(
                key,
                Baseline {
                    revision,
                    counters,
                    seen: now,
                },
            );
            return;
        };
        if revision <= baseline.revision {
            return;
        }
        let units = counters.units.wrapping_sub(baseline.counters.units);
        let composing = counters
            .composing_ms
            .wrapping_sub(baseline.counters.composing_ms);
        *baseline = Baseline {
            revision,
            counters,
            seen: now,
        };
        if enabled && units > 0 && units <= MAX_UNITS_PER_REPORT {
            self.record(now, day, units, Duration::from_millis(u64::from(composing)));
        }
    }

    fn record(&mut self, now: Instant, day: u32, units: u32, composing: Duration) {
        self.finish_idle_segment(now, day, false);
        let spread = composing.clamp(MIN_SPREAD, MAX_SPREAD);
        let start = now.checked_sub(spread).unwrap_or(now);
        let (burst_start, active) = match &mut self.segment {
            Some(segment) => {
                // Composing time is typing; the idle time before it counts at most PAUSE_CAP.
                let gap = now.saturating_duration_since(segment.last);
                let typing = spread.min(gap);
                let active = typing + (gap - typing).min(PAUSE_CAP);
                segment.last = now;
                segment.units += u64::from(units);
                segment.active += active;
                (start.max(segment.start), active)
            }
            None => {
                self.summary = None;
                self.segment = Some(Segment {
                    start,
                    last: now,
                    units: u64::from(units),
                    active: spread,
                });
                (start, spread)
            }
        };
        self.origin.get_or_insert(burst_start);
        self.bursts.push_back(Burst {
            start: burst_start,
            end: now,
            units,
        });
        while self
            .bursts
            .front()
            .is_some_and(|burst| now.saturating_duration_since(burst.end) > KEEP_BURSTS)
        {
            self.bursts.pop_front();
        }
        let today = self.days.entry(day).or_default();
        today.units = today.units.saturating_add(u64::from(units));
        today.active_ms = today
            .active_ms
            .saturating_add(u64::try_from(active.as_millis()).unwrap_or(u64::MAX));
        self.dirty = true;
    }

    /// Advances the segment state to `now` and returns what the toolbar shows.
    pub(crate) fn reading(&mut self, now: Instant, day: u32) -> SpeedReading {
        self.finish_idle_segment(now, day, true);
        if self.summary.is_some_and(|(until, _)| now >= until) {
            self.summary = None;
        }
        let (phase, cpm) = if let Some(segment) = &self.segment {
            let age = now.saturating_duration_since(segment.start);
            let speed =
                self.units_within(now, WINDOW) * 60.0 / age.clamp(MIN_SPAN, WINDOW).as_secs_f64();
            if age >= RECORD_AFTER {
                let minute = self.units_within(now, RECORD_WINDOW) * 60.0
                    / age.min(RECORD_WINDOW).as_secs_f64();
                let minute = minute.round() as u32;
                let today = self.days.entry(day).or_default();
                if minute > today.best_cpm {
                    today.best_cpm = minute;
                    self.dirty = true;
                }
                self.best_cpm = self.best_cpm.max(minute);
            }
            (SpeedPhase::Running, speed.round() as u32)
        } else if let Some((_, average)) = self.summary {
            (SpeedPhase::Summary, average)
        } else {
            (SpeedPhase::Off, 0)
        };
        let today = self.days.get(&day).copied().unwrap_or_default();
        let mut history = self.history(now);
        if phase == SpeedPhase::Running {
            // The newest column is the number the panel shows.
            history[HISTORY_COLUMNS - 1] = cpm;
        }
        SpeedReading {
            phase,
            cpm,
            today_units: today.units,
            today_best: today.best_cpm,
            history,
        }
    }

    /// The 15-second speed at each column's moment. All columns but the newest hold still between
    /// ticks and move one place left on a tick, like a strip chart.
    fn history(&self, now: Instant) -> [u32; HISTORY_COLUMNS] {
        let mut history = [0; HISTORY_COLUMNS];
        let Some(origin) = self.origin else {
            return history;
        };
        let step = HISTORY_STEP.as_millis();
        let ticks = now.saturating_duration_since(origin).as_millis() / step;
        let last_tick = origin + HISTORY_STEP * u32::try_from(ticks).unwrap_or(u32::MAX);
        for (index, slot) in history.iter_mut().enumerate() {
            let age = u32::try_from(HISTORY_COLUMNS - 1 - index).unwrap_or(0);
            let at = if age == 0 {
                Some(now)
            } else {
                last_tick.checked_sub(HISTORY_STEP * (age - 1))
            };
            if let Some(at) = at {
                let speed = self.units_within(at, WINDOW) * 60.0 / WINDOW.as_secs_f64();
                *slot = speed.round() as u32;
            }
        }
        history
    }

    pub(crate) fn summary(&self, day: u32) -> SpeedSummary {
        SpeedSummary {
            today: self.days.get(&day).copied().unwrap_or_default(),
            best_cpm: self.best_cpm,
            recorded: self.best_cpm > 0 || !self.days.is_empty(),
        }
    }

    fn finish_idle_segment(&mut self, now: Instant, day: u32, show_summary: bool) {
        let Some(segment) = &self.segment else {
            return;
        };
        if now.saturating_duration_since(segment.last) <= SEGMENT_GAP {
            return;
        }
        let average = segment.units as f64 * 60.0 / segment.active.max(MIN_SPAN).as_secs_f64();
        self.segment = None;
        self.summary = show_summary.then(|| (now + SUMMARY_FOR, average.round() as u32));
        let today = self.days.entry(day).or_default();
        today.segments = today.segments.saturating_add(1);
        self.dirty = true;
        self.segment_ended = true;
    }

    fn units_within(&self, now: Instant, window: Duration) -> f64 {
        let from = now.checked_sub(window);
        self.bursts
            .iter()
            .map(|burst| {
                let low = from.map_or(burst.start, |from| burst.start.max(from));
                let high = burst.end.min(now);
                let span = burst.end.saturating_duration_since(burst.start);
                if span.is_zero() {
                    return if low <= burst.end && burst.end <= now {
                        f64::from(burst.units)
                    } else {
                        0.0
                    };
                }
                f64::from(burst.units) * high.saturating_duration_since(low).as_secs_f64()
                    / span.as_secs_f64()
            })
            .sum()
    }

    /// The file contents when a save is due: after a segment ends, once a minute while typing, or
    /// when forced at shutdown.
    fn take_save(&mut self, now: Instant, force: bool) -> Option<Vec<u8>> {
        if !self.dirty
            || (!force
                && !self.segment_ended
                && self
                    .saved_at
                    .is_some_and(|saved| now.saturating_duration_since(saved) < SAVE_EVERY))
        {
            return None;
        }
        while self.days.len() > KEEP_DAYS {
            self.days.pop_first();
        }
        let stored = StoredStats {
            schema: STORE_SCHEMA,
            best_cpm: self.best_cpm,
            days: std::mem::take(&mut self.days),
        };
        let bytes = serde_json::to_vec_pretty(&stored).ok();
        self.days = stored.days;
        self.dirty = false;
        self.segment_ended = false;
        self.saved_at = Some(now);
        bytes
    }

    fn clear(&mut self) {
        let baselines = std::mem::take(&mut self.baselines);
        *self = Self {
            baselines,
            ..Self::default()
        };
    }
}

/// Shared between the control pipe / frontend and the toolbar saver.
#[derive(Clone)]
pub struct TypingSpeed {
    meter: Arc<Mutex<SpeedMeter>>,
    /// Orders file writes against clearing, so a save already under way cannot bring back
    /// cleared totals.
    file: Arc<Mutex<()>>,
    path: Option<PathBuf>,
    clock_day: fn() -> u32,
}

impl Default for TypingSpeed {
    fn default() -> Self {
        Self {
            meter: Arc::default(),
            file: Arc::default(),
            path: None,
            clock_day: default_utc_day,
        }
    }
}

impl TypingSpeed {
    /// Without a path the readout still works but nothing is saved.
    pub fn open(path: Option<PathBuf>) -> Self {
        Self::open_with_clock(path, default_utc_day)
    }

    pub fn open_with_clock(path: Option<PathBuf>, clock_day: fn() -> u32) -> Self {
        let meter = path
            .as_deref()
            .and_then(|path| {
                let metadata = fs::metadata(path).ok()?;
                (metadata.len() <= MAX_STORE_BYTES).then_some(())?;
                SpeedMeter::from_store(&fs::read(path).ok()?)
            })
            .unwrap_or_default();
        Self {
            meter: Arc::new(Mutex::new(meter)),
            file: Arc::default(),
            path,
            clock_day,
        }
    }

    pub fn apply(&self, key: SessionKey, revision: u64, counters: TypingCounters) {
        let enabled = ime_preferences::current()
            .preferences
            .toolbar
            .speedometer;
        self.apply_with_enabled(key, revision, counters, enabled);
    }

    pub fn apply_with_enabled(
        &self,
        key: SessionKey,
        revision: u64,
        counters: TypingCounters,
        enabled: bool,
    ) {
        let day = (self.clock_day)();
        self.lock().apply_counters(
            key,
            revision,
            counters,
            Instant::now(),
            day,
            enabled,
        );
    }

    pub fn reading(&self) -> SpeedReading {
        let day = (self.clock_day)();
        self.lock().reading(Instant::now(), day)
    }

    pub fn summary(&self) -> SpeedSummary {
        let day = (self.clock_day)();
        self.lock().summary(day)
    }

    /// Writes outside the lock so the control pipe never waits on the disk.
    pub fn save(&self, force: bool) {
        let Some(path) = &self.path else {
            return;
        };
        let _file = self
            .file
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let bytes = self.lock().take_save(Instant::now(), force);
        if let Some(bytes) = bytes
            && let Err(error) = write_store(path, &bytes)
        {
            eprintln!("typing speed save failed: {error}");
        }
    }

    pub fn clear(&self) -> io::Result<()> {
        let _file = self
            .file
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.lock().clear();
        match self.path.as_deref().map(fs::remove_file) {
            Some(Err(error)) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SpeedMeter> {
        self.meter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn write_store(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension(format!("new-{}.tmp", std::process::id()));
    let written = (|| {
        let mut opts = OpenOptions::new();
        opts.create(true).truncate(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

fn default_utc_day() -> u32 {
    utc_offset_day(0)
}

/// Converts the current UTC timestamp shifted by `offset_minutes` into `yyyymmdd`.
pub fn utc_offset_day(offset_minutes: i32) -> u32 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0_i64, |d| i64::try_from(d.as_secs()).unwrap_or(0));
    let local_secs = secs.saturating_add(i64::from(offset_minutes) * 60);
    let days = local_secs.div_euclid(86_400);
    // Howard Hinnant's civil_from_days algorithm (safe for all u32 calendar dates).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y.max(0) as u32) * 10_000 + (m as u32) * 100 + (d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u32 = 20_261_029;
    const KEY: SessionKey = SessionKey {
        process_id: 41,
        thread_id: 7,
        session_id: 9,
    };

    fn counters(units: u32, composing_ms: u32) -> TypingCounters {
        TypingCounters {
            units,
            composing_ms,
        }
    }

    /// Commits `units` every `every` for `count` times, as the TIP reports them.
    fn type_steadily(
        meter: &mut SpeedMeter,
        start: Instant,
        every: Duration,
        units: u32,
        count: u32,
    ) -> Instant {
        meter.apply_counters(KEY, 1, counters(0, 0), start, DAY, true);
        let composing = u32::try_from((every * 9 / 10).as_millis()).unwrap();
        let mut now = start;
        for index in 1..=count {
            now = start + every * index;
            meter.apply_counters(
                KEY,
                u64::from(index) + 1,
                counters(units * index, composing * index),
                now,
                DAY,
                true,
            );
        }
        now
    }

    #[test]
    fn history_holds_the_last_minute_in_steps_and_follows_a_pause() {
        let mut meter = SpeedMeter::default();
        let start = Instant::now();
        assert_eq!(meter.reading(start, DAY).history, [0; HISTORY_COLUMNS]);
        // Two units a second for eighty seconds: about 120 a minute in every column.
        let end = type_steadily(&mut meter, start, Duration::from_secs(1), 2, 80);
        let typing = meter.reading(end, DAY);
        assert_eq!(typing.history[HISTORY_COLUMNS - 1], typing.cpm);
        assert!(
            typing.history.iter().all(|speed| (110..=130).contains(speed)),
            "{:?}",
            typing.history
        );
        // Ten seconds without typing: the newest column falls with the number, the minute
        // before it is still there.
        let later = end + Duration::from_secs(10);
        let paused = meter.reading(later, DAY);
        assert_eq!(paused.phase, SpeedPhase::Running);
        assert_eq!(paused.history[HISTORY_COLUMNS - 1], paused.cpm);
        assert!(paused.cpm < 60, "{paused:?}");
        assert!(
            (110..=130).contains(&paused.history[HISTORY_COLUMNS - 5]),
            "{:?}",
            paused.history
        );
        // Between ticks only the newest column may move.
        let soon = meter.reading(later + Duration::from_millis(50), DAY);
        assert_eq!(
            soon.history[..HISTORY_COLUMNS - 1],
            paused.history[..HISTORY_COLUMNS - 1]
        );
        // After a tick every held column has moved one place left.
        let next = meter.reading(later + Duration::from_millis(2_200), DAY);
        assert_eq!(
            next.history[..HISTORY_COLUMNS - 2],
            paused.history[1..HISTORY_COLUMNS - 1]
        );
        // Once the segment has ended and the minute has passed, nothing is left to show.
        let ended = meter.reading(later + Duration::from_secs(120), DAY);
        assert_eq!(ended.phase, SpeedPhase::Summary);
        assert_eq!(ended.history, [0; HISTORY_COLUMNS]);
        let idle = meter.reading(later + Duration::from_secs(130), DAY);
        assert_eq!(idle.phase, SpeedPhase::Off);
        assert_eq!(idle.history, [0; HISTORY_COLUMNS]);
    }

    #[test]
    fn first_report_stale_revisions_and_disabled_reports_only_move_the_baseline() {
        let mut meter = SpeedMeter::default();
        let now = Instant::now();
        meter.apply_counters(KEY, 5, counters(5_000, 90_000), now, DAY, true);
        assert_eq!(meter.reading(now, DAY).today_units, 0);
        meter.apply_counters(KEY, 6, counters(5_004, 91_000), now, DAY, true);
        assert_eq!(meter.reading(now, DAY).today_units, 4);
        meter.apply_counters(KEY, 6, counters(5_009, 92_000), now, DAY, true);
        meter.apply_counters(KEY, 4, counters(5_009, 92_000), now, DAY, true);
        assert_eq!(meter.reading(now, DAY).today_units, 4);
        meter.apply_counters(KEY, 7, counters(5_012, 93_000), now, DAY, false);
        meter.apply_counters(KEY, 8, counters(5_014, 94_000), now, DAY, true);
        assert_eq!(meter.reading(now, DAY).today_units, 6);
        meter.apply_counters(KEY, 9, counters(9_000, 95_000), now, DAY, true);
        assert_eq!(meter.reading(now, DAY).today_units, 6);
        meter.apply_counters(KEY, 10, counters(1, 96_000), now, DAY, true);
        assert_eq!(
            meter.reading(now, DAY).today_units,
            6,
            "a counter that went backwards wraps far beyond one report"
        );
    }

    #[test]
    fn steady_typing_reads_its_own_rate() {
        let mut meter = SpeedMeter::default();
        let start = Instant::now();
        let now = type_steadily(&mut meter, start, Duration::from_secs(1), 2, 30);
        let reading = meter.reading(now, DAY);
        assert_eq!(reading.phase, SpeedPhase::Running);
        assert!((115..=125).contains(&reading.cpm), "{reading:?}");
        assert_eq!(reading.today_units, 60);
        assert!((115..=125).contains(&reading.today_best), "{reading:?}");
    }

    #[test]
    fn a_whole_sentence_is_spread_over_its_composing_time() {
        let mut meter = SpeedMeter::default();
        let start = Instant::now();
        meter.apply_counters(KEY, 1, counters(0, 0), start, DAY, true);
        let now = start + Duration::from_secs(6);
        meter.apply_counters(KEY, 2, counters(12, 6_000), now, DAY, true);
        assert_eq!(meter.reading(now, DAY).cpm, 120);
    }

    #[test]
    fn idle_segments_end_with_their_average_then_go_dark() {
        let mut meter = SpeedMeter::default();
        let start = Instant::now();
        let last = type_steadily(&mut meter, start, Duration::from_secs(1), 1, 30);
        assert_eq!(meter.reading(last + Duration::from_secs(16), DAY).cpm, 0);
        let ended = last + Duration::from_secs(21);
        let summary = meter.reading(ended, DAY);
        assert_eq!(summary.phase, SpeedPhase::Summary);
        assert!((55..=65).contains(&summary.cpm), "{summary:?}");
        assert_eq!(
            meter.reading(ended + SUMMARY_FOR, DAY).phase,
            SpeedPhase::Off
        );
        assert_eq!(meter.days[&DAY].segments, 1);
    }

    #[test]
    fn short_pauses_count_fully_and_long_ones_at_most_five_seconds() {
        let mut meter = SpeedMeter::default();
        let start = Instant::now();
        meter.apply_counters(KEY, 1, counters(0, 0), start, DAY, true);
        meter.apply_counters(
            KEY,
            2,
            counters(2, 1_000),
            start + Duration::from_secs(1),
            DAY,
            true,
        );
        meter.apply_counters(
            KEY,
            3,
            counters(4, 2_000),
            start + Duration::from_secs(4),
            DAY,
            true,
        );
        meter.apply_counters(
            KEY,
            4,
            counters(6, 3_000),
            start + Duration::from_secs(16),
            DAY,
            true,
        );
        // 1 s first composition, then 1 s + 2 s idle, then 1 s + 5 s of an 11 s pause.
        assert_eq!(meter.days[&DAY].active_ms, 10_000);
    }

    #[test]
    fn days_are_kept_apart_and_survive_a_save_and_reload() {
        let mut meter = SpeedMeter::default();
        let start = Instant::now();
        let now = type_steadily(&mut meter, start, Duration::from_secs(1), 2, 30);
        meter.reading(now, DAY);
        meter.apply_counters(
            KEY,
            100,
            counters(70, 40_000),
            now + Duration::from_secs(1),
            DAY + 1,
            true,
        );
        let bytes = meter.take_save(now, false).expect("first change is saved");
        assert!(meter.take_save(now, false).is_none());
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert!(
            text.contains("\"20261029\"") && text.contains("\"20261030\""),
            "{text}"
        );
        let reloaded = SpeedMeter::from_store(&bytes).expect("reload");
        assert_eq!(reloaded.days[&DAY].units, 60);
        assert_eq!(reloaded.days[&(DAY + 1)].units, 10);
        assert!(reloaded.best_cpm >= 115);
        assert!(SpeedMeter::from_store(br#"{"schema":2,"best_cpm":0,"days":{}}"#).is_none());
    }

    #[test]
    fn summaries_read_today_and_the_best_without_moving_the_segment() {
        let mut meter = SpeedMeter::default();
        assert_eq!(meter.summary(DAY), SpeedSummary::default());
        assert_eq!(meter.summary(DAY).menu_line(), "今日还没有测速记录");
        assert_eq!(meter.summary(DAY).settings_line(), "今日还没有测速记录");
        let start = Instant::now();
        type_steadily(&mut meter, start, Duration::from_millis(500), 1, 4);
        let short = meter.summary(DAY);
        assert_eq!(short.today.units, 4);
        assert!(short.recorded);
        assert_eq!(short.menu_line(), "今日 4 字");
        assert_eq!(short.settings_line(), "今日 4 字，有效用时 不到 1 分钟");
        // Reading the summary leaves the running segment alone.
        let _ = meter.summary(DAY);
        assert!(meter.segment.is_some());

        let day = DayStats {
            units: 1_284,
            active_ms: 21 * 60_000 + 10_000,
            best_cpm: 96,
            segments: 5,
        };
        let full = SpeedSummary {
            today: day,
            best_cpm: 132,
            recorded: true,
        };
        assert_eq!(full.menu_line(), "今日 1,284 字 · 最高 96 字/分");
        assert_eq!(
            full.settings_line(),
            "今日 1,284 字，有效用时 21 分钟；今日最高 96 字/分；历史最高 132 字/分"
        );
        assert_eq!(grouped(1_234_567), "1,234,567");
        assert_eq!(grouped(999), "999");
    }

    #[test]
    fn clearing_forgets_totals_but_not_session_baselines() {
        let mut meter = SpeedMeter::default();
        let start = Instant::now();
        let now = type_steadily(&mut meter, start, Duration::from_secs(1), 2, 5);
        meter.clear();
        assert_eq!(meter.reading(now, DAY).today_units, 0);
        meter.apply_counters(KEY, 50, counters(12, 6_000), now, DAY, true);
        assert_eq!(meter.reading(now, DAY).today_units, 2);
    }
}
