//! Platform-neutral lone-Shift tap detector (300 ms max hold, docs/157).
//!
//! Distinguishes an intentional lone Shift tap (mode switch) from held Shift combinations
//! (Shift+key, Shift+click, Shift+drag, or auto-repeat). Release is decided once per press.

use std::time::{Duration, Instant};

use ime_types::Modifiers;

/// Maximum hold duration for a lone Shift press to count as a mode-switching tap (docs/157).
pub const SHIFT_TAP_MAX_HOLD: Duration = Duration::from_millis(300);

/// Upper bounds of duration bands in milliseconds for anonymous `shift_tap_tally` logs.
const SHIFT_TALLY_BANDS_MS: [u64; 7] = [100, 200, 300, 400, 500, 750, 1_000];
const SHIFT_TALLY_EVERY: u32 = 100;

/// What else is held at the moment Shift goes down or comes up.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HeldKeys {
    /// Some key other than Shift and the mouse buttons.
    pub other_key: bool,
    pub mouse_button: bool,
}

/// One Shift key event, normalized by the platform frontend.
#[derive(Clone, Copy, Debug)]
pub struct ShiftStroke {
    /// Auto-repeat key message: still the same physical press.
    pub repeat: bool,
    /// Platform-neutral side/scan identifier (`0` when unknown; e.g. `0x2A`/`0x36` on Win32,
    /// `56`/`60` on macOS). Any distinct non-zero value represents the opposite Shift key.
    pub scan: u16,
    /// Monotonic receipt timestamp.
    pub at: Instant,
    pub held: HeldKeys,
}

impl ShiftStroke {
    fn is_other_shift_than(self, scan: u16) -> bool {
        self.scan != 0 && scan != 0 && self.scan != scan
    }
}

/// How a Shift release ended the press watched for a tap (docs/157).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShiftRelease {
    Unwatched,
    Tap(Duration),
    TooLong(Duration),
    Combined,
}

impl ShiftRelease {
    pub fn switches(self) -> bool {
        matches!(self, Self::Tap(_))
    }
}

#[derive(Debug, Default)]
pub struct ShiftTapTally {
    held: [u32; SHIFT_TALLY_BANDS_MS.len() + 1],
    taps: u32,
    too_long: u32,
    combined: u32,
    written_at: u32,
}

impl ShiftTapTally {
    fn record(&mut self, release: ShiftRelease) {
        let held = match release {
            ShiftRelease::Unwatched => return,
            ShiftRelease::Combined => {
                self.combined = self.combined.saturating_add(1);
                return;
            }
            ShiftRelease::Tap(held) => {
                self.taps = self.taps.saturating_add(1);
                held
            }
            ShiftRelease::TooLong(held) => {
                self.too_long = self.too_long.saturating_add(1);
                held
            }
        };
        let millis = u64::try_from(held.as_millis()).unwrap_or(u64::MAX);
        let band = SHIFT_TALLY_BANDS_MS
            .iter()
            .take_while(|bound| millis >= **bound)
            .count();
        self.held[band] = self.held[band].saturating_add(1);
    }

    fn ended(&self) -> u32 {
        self.taps
            .saturating_add(self.too_long)
            .saturating_add(self.combined)
    }

    fn take_line(&mut self, due_only: bool) -> Option<String> {
        let ended = self.ended();
        let unwritten = ended.saturating_sub(self.written_at);
        if unwritten == 0 || (due_only && unwritten < SHIFT_TALLY_EVERY) {
            return None;
        }
        self.written_at = ended;
        let mut line = format!(
            "max_hold_ms={} taps={} too_long={} combined={}",
            SHIFT_TAP_MAX_HOLD.as_millis(),
            self.taps,
            self.too_long,
            self.combined
        );
        for (band, count) in self.held.iter().enumerate() {
            let name = SHIFT_TALLY_BANDS_MS.get(band).map_or_else(
                || format!("ge{}", SHIFT_TALLY_BANDS_MS[SHIFT_TALLY_BANDS_MS.len() - 1]),
                |bound| format!("lt{bound}"),
            );
            line.push_str(&format!(" held_{name}={count}"));
        }
        Some(line)
    }
}

#[derive(Clone, Copy, Debug)]
struct WatchedPress {
    at: Instant,
    scan: u16,
}

#[derive(Debug, Default)]
pub struct ShiftTapTracker {
    pressed: Option<WatchedPress>,
    used_with_other_key: bool,
    edited_during_press: bool,
    tally: ShiftTapTally,
}

impl ShiftTapTracker {
    pub fn observe_key_down(
        &mut self,
        is_shift: bool,
        modifiers: Modifiers,
        enabled: bool,
        stroke: impl FnOnce() -> ShiftStroke,
    ) {
        if !is_shift {
            if self.pressed.is_some() {
                self.used_with_other_key = true;
            }
            return;
        }
        let stroke = stroke();
        if let Some(pressed) = self.pressed
            && stroke.is_other_shift_than(pressed.scan)
        {
            self.used_with_other_key = true;
            return;
        }
        if stroke.repeat {
            return;
        }
        if enabled
            && !modifiers.has_system_modifier()
            && !stroke.held.other_key
            && !stroke.held.mouse_button
        {
            self.pressed = Some(WatchedPress {
                at: stroke.at,
                scan: stroke.scan,
            });
            self.used_with_other_key = false;
            self.edited_during_press = false;
        } else {
            self.cancel();
        }
    }

    pub fn selection_changed(&mut self) {
        if self.pressed.is_some() && !self.edited_during_press {
            self.used_with_other_key = true;
        }
    }

    pub fn editing(&mut self) {
        if self.pressed.is_some() {
            self.edited_during_press = true;
        }
    }

    pub fn complete_key_up(
        &mut self,
        is_shift: bool,
        enabled: bool,
        release: impl FnOnce() -> ShiftStroke,
    ) -> ShiftRelease {
        if !is_shift {
            return ShiftRelease::Unwatched;
        }
        let Some(pressed) = self.pressed else {
            return ShiftRelease::Unwatched;
        };
        if !enabled {
            self.cancel();
            return ShiftRelease::Unwatched;
        }
        let release = release();
        if release.is_other_shift_than(pressed.scan) {
            self.used_with_other_key = true;
            return ShiftRelease::Unwatched;
        }
        let held = release.at.saturating_duration_since(pressed.at);
        let ended =
            if self.used_with_other_key || release.held.other_key || release.held.mouse_button {
                ShiftRelease::Combined
            } else if held <= SHIFT_TAP_MAX_HOLD {
                ShiftRelease::Tap(held)
            } else {
                ShiftRelease::TooLong(held)
            };
        self.cancel();
        self.tally.record(ended);
        ended
    }

    pub fn take_tally_line(&mut self, due_only: bool) -> Option<String> {
        self.tally.take_line(due_only)
    }

    pub fn cancel(&mut self) {
        self.pressed = None;
        self.used_with_other_key = false;
        self.edited_during_press = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lone_shift_tap_switches_while_long_hold_and_combo_do_not() {
        let mut tracker = ShiftTapTracker::default();
        let t0 = Instant::now();
        tracker.observe_key_down(
            true,
            Modifiers::default(),
            true,
            || ShiftStroke {
                repeat: false,
                scan: 56,
                at: t0,
                held: HeldKeys::default(),
            },
        );
        let rel = tracker.complete_key_up(true, true, || ShiftStroke {
            repeat: false,
            scan: 56,
            at: t0 + Duration::from_millis(120),
            held: HeldKeys::default(),
        });
        assert!(rel.switches());

        tracker.observe_key_down(
            true,
            Modifiers::default(),
            true,
            || ShiftStroke {
                repeat: false,
                scan: 56,
                at: t0,
                held: HeldKeys::default(),
            },
        );
        let long_rel = tracker.complete_key_up(true, true, || ShiftStroke {
            repeat: false,
            scan: 56,
            at: t0 + Duration::from_millis(350),
            held: HeldKeys::default(),
        });
        assert!(!long_rel.switches());
        assert!(matches!(long_rel, ShiftRelease::TooLong(_)));

        tracker.observe_key_down(
            true,
            Modifiers::default(),
            true,
            || ShiftStroke {
                repeat: false,
                scan: 56,
                at: t0,
                held: HeldKeys::default(),
            },
        );
        tracker.observe_key_down(false, Modifiers::default(), true, || unreachable!());
        let combo_rel = tracker.complete_key_up(true, true, || ShiftStroke {
            repeat: false,
            scan: 56,
            at: t0 + Duration::from_millis(80),
            held: HeldKeys::default(),
        });
        assert_eq!(combo_rel, ShiftRelease::Combined);
    }
}
