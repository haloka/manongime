use std::time::Instant;
#[cfg(test)]
use std::time::Duration;

#[allow(unused_imports)]
pub(crate) use ime_desktop_engine::shift_tap::{
    HeldKeys, SHIFT_TAP_MAX_HOLD, ShiftRelease, ShiftStroke,
};
use ime_types::{Key, KeyEvent, KeyIdentity, Modifiers};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, GetKeyboardState, VIRTUAL_KEY, VK_ADD, VK_BACK, VK_CAPITAL, VK_CONTROL, VK_DOWN,
    VK_ESCAPE, VK_LBUTTON, VK_LEFT, VK_LSHIFT, VK_LWIN, VK_MBUTTON, VK_MENU, VK_NEXT, VK_OEM_1,
    VK_OEM_2, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD,
    VK_OEM_PLUS, VK_PACKET, VK_PRIOR, VK_PROCESSKEY, VK_RBUTTON, VK_RETURN, VK_RIGHT, VK_RSHIFT,
    VK_RWIN, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP, VK_XBUTTON1, VK_XBUTTON2,
};

pub(crate) trait WinHeldKeysExt {
    fn now() -> HeldKeys;
    fn from_state(state: &[u8; 256]) -> HeldKeys;
}

impl WinHeldKeysExt for HeldKeys {
    fn now() -> HeldKeys {
        let mut state = [0_u8; 256];
        // SAFETY: the buffer is the 256 bytes the function writes.
        if unsafe { GetKeyboardState(&mut state) }.is_err() {
            return HeldKeys::default();
        }
        Self::from_state(&state)
    }

    fn from_state(state: &[u8; 256]) -> HeldKeys {
        let down = |virtual_key: usize| state[virtual_key] & 0x80 != 0;
        let mouse_buttons = [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2];
        let mouse_button = mouse_buttons
            .iter()
            .any(|button| down(usize::from(button.0)));
        let other_key = (0x08..0xff).any(|virtual_key: usize| {
            let code = virtual_key as u16;
            down(virtual_key)
                && !is_shift_key(code)
                && code != VK_PROCESSKEY.0
                && code != VK_PACKET.0
        });
        HeldKeys {
            other_key,
            mouse_button,
        }
    }
}

pub(crate) trait WinShiftStrokeExt {
    fn read(lparam: LPARAM) -> ShiftStroke;
    fn from_lparam(lparam: LPARAM, at: Instant, held: HeldKeys) -> ShiftStroke;
}

impl WinShiftStrokeExt for ShiftStroke {
    fn read(lparam: LPARAM) -> ShiftStroke {
        Self::from_lparam(lparam, Instant::now(), HeldKeys::now())
    }

    fn from_lparam(lparam: LPARAM, at: Instant, held: HeldKeys) -> ShiftStroke {
        ShiftStroke {
            repeat: (lparam.0 >> 30) & 1 == 1,
            scan: ((lparam.0 >> 16) & 0xff) as u16,
            at,
            held,
        }
    }
}

/// Win32 virtual-key wrapper around the shared `ime_desktop_engine::shift_tap::ShiftTapTracker`.
#[derive(Debug, Default)]
pub(crate) struct ShiftTapTracker(ime_desktop_engine::shift_tap::ShiftTapTracker);

impl ShiftTapTracker {
    pub(crate) fn observe_key_down(
        &mut self,
        virtual_key: u16,
        modifiers: Modifiers,
        enabled: bool,
        stroke: impl FnOnce() -> ShiftStroke,
    ) {
        self.0
            .observe_key_down(is_shift_key(virtual_key), modifiers, enabled, stroke);
    }

    pub(crate) fn selection_changed(&mut self) {
        self.0.selection_changed();
    }

    pub(crate) fn editing(&mut self) {
        self.0.editing();
    }

    pub(crate) fn complete_key_up(
        &mut self,
        virtual_key: u16,
        enabled: bool,
        release: impl FnOnce() -> ShiftStroke,
    ) -> ShiftRelease {
        self.0
            .complete_key_up(is_shift_key(virtual_key), enabled, release)
    }

    pub(crate) fn take_tally_line(&mut self, due_only: bool) -> Option<String> {
        self.0.take_tally_line(due_only)
    }

    pub(crate) fn cancel(&mut self) {
        self.0.cancel();
    }
}

pub(crate) fn is_shift_key(virtual_key: u16) -> bool {
    virtual_key == VK_SHIFT.0 || virtual_key == VK_LSHIFT.0 || virtual_key == VK_RSHIFT.0
}

/// The half-width mark a punctuation key keeps right after a digit (docs/157): `.` and `:`, as
/// in Rime's default digit separators, for addresses, versions, times and ports, and `/` for
/// dates and fractions. `\` still gives 、 there, for lists such as 1、2、3.
pub(crate) fn digit_separator(virtual_key: u16, shift: bool) -> Option<&'static str> {
    match (virtual_key, shift) {
        (value, false) if value == VK_OEM_PERIOD.0 => Some("."),
        (value, true) if value == VK_OEM_1.0 => Some(":"),
        (value, false) if value == VK_OEM_2.0 => Some("/"),
        _ => None,
    }
}

pub fn decode_key_event(wparam: WPARAM, lparam: LPARAM, full_width_punctuation: bool) -> KeyEvent {
    let virtual_key = wparam.0 as u16;
    let modifiers = Modifiers {
        control: is_down(VK_CONTROL),
        alt: is_down(VK_MENU),
        windows: is_down(VK_LWIN) || is_down(VK_RWIN),
        shift: is_down(VK_SHIFT),
    };

    let key = classify_virtual_key(
        virtual_key,
        modifiers,
        full_width_punctuation,
        is_toggled(VK_CAPITAL),
    );

    KeyEvent {
        key,
        modifiers,
        identity: KeyIdentity {
            virtual_key,
            scan_code: ((lparam.0 as usize >> 16) & 0xff) as u16,
        },
    }
}

fn classify_virtual_key(
    virtual_key: u16,
    modifiers: Modifiers,
    full_width_punctuation: bool,
    caps_lock: bool,
) -> Key {
    if full_width_punctuation
        && let Some(literal) = classify_full_width_punctuation(virtual_key, modifiers.shift)
    {
        return Key::Literal(literal);
    }
    match virtual_key {
        value if value == VK_BACK.0 => Key::Backspace,
        value if value == VK_ESCAPE.0 => Key::Escape,
        value if value == VK_SPACE.0 => Key::Space,
        value if value == VK_RETURN.0 => Key::Enter,
        value if value == VK_TAB.0 && !modifiers.shift => Key::Tab,
        value if value == VK_UP.0 => Key::ArrowUp,
        value if value == VK_DOWN.0 => Key::ArrowDown,
        value if value == VK_LEFT.0 => Key::ArrowLeft,
        value if value == VK_RIGHT.0 => Key::ArrowRight,
        value if value == VK_PRIOR.0 => Key::PageUp,
        value if value == VK_NEXT.0 => Key::PageDown,
        value if value == VK_OEM_MINUS.0 && !modifiers.shift => Key::PageUp,
        // `VK_OEM_PLUS` is the shared =/+ key. Treat both the unshifted = spelling and the
        // shifted, literal + spelling as candidate PageDown; while idle the core does not consume
        // PageDown, so applications still receive + normally. The numeric keypad + reports
        // `VK_ADD` and follows the same rule.
        value if value == VK_OEM_PLUS.0 || value == VK_ADD.0 => Key::PageDown,
        0x30..=0x39 if !modifiers.shift => Key::Digit((virtual_key - 0x30) as u8),
        // VK_NUMPAD0..=VK_NUMPAD9, reported only while Num Lock is on.
        0x60..=0x69 => Key::KeypadDigit((virtual_key - 0x60) as u8),
        0x41..=0x5a => Key::Letter(ascii_letter(virtual_key, modifiers.shift, caps_lock)),
        _ => Key::Other,
    }
}

fn ascii_letter(virtual_key: u16, shift: bool, caps_lock: bool) -> char {
    let uppercase = shift ^ caps_lock;
    let codepoint = if uppercase {
        u32::from(virtual_key)
    } else {
        u32::from(virtual_key) + 0x20
    };
    char::from_u32(codepoint).unwrap_or(' ')
}

fn classify_full_width_punctuation(virtual_key: u16, shift: bool) -> Option<&'static str> {
    match (virtual_key, shift) {
        (0x31, true) => Some("！"),
        (0x34, true) => Some("￥"),
        (0x35, true) => Some("％"),
        (0x36, true) => Some("……"),
        (0x37, true) => Some("＆"),
        (0x38, true) => Some("＊"),
        (0x39, true) => Some("（"),
        (0x30, true) => Some("）"),
        (value, false) if value == VK_OEM_COMMA.0 => Some("，"),
        (value, true) if value == VK_OEM_COMMA.0 => Some("《"),
        (value, false) if value == VK_OEM_PERIOD.0 => Some("。"),
        (value, true) if value == VK_OEM_PERIOD.0 => Some("》"),
        (value, false) if value == VK_OEM_1.0 => Some("；"),
        (value, true) if value == VK_OEM_1.0 => Some("："),
        (value, false) if value == VK_OEM_2.0 => Some("、"),
        (value, true) if value == VK_OEM_2.0 => Some("？"),
        (value, false) if value == VK_OEM_4.0 => Some("【"),
        (value, true) if value == VK_OEM_4.0 => Some("｛"),
        (value, false) if value == VK_OEM_6.0 => Some("】"),
        (value, true) if value == VK_OEM_6.0 => Some("｝"),
        (value, false) if value == VK_OEM_5.0 => Some("、"),
        (value, true) if value == VK_OEM_5.0 => Some("｜"),
        (value, false) if value == VK_OEM_7.0 => Some("'"),
        (value, true) if value == VK_OEM_7.0 => Some("\""),
        _ => None,
    }
}

fn is_down(key: VIRTUAL_KEY) -> bool {
    // SAFETY: GetKeyState accepts any virtual-key code and has no pointer preconditions.
    unsafe { GetKeyState(i32::from(key.0)) < 0 }
}

fn is_toggled(key: VIRTUAL_KEY) -> bool {
    // SAFETY: GetKeyState accepts any virtual-key code and has no pointer preconditions. The low
    // bit reports the toggle state for keys such as Caps Lock.
    unsafe { GetKeyState(i32::from(key.0)) & 1 != 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unshifted_minus_and_equal_map_to_candidate_pages() {
        assert_eq!(
            classify_virtual_key(VK_OEM_MINUS.0, Modifiers::default(), true, false),
            Key::PageUp
        );
        assert_eq!(
            classify_virtual_key(VK_OEM_PLUS.0, Modifiers::default(), true, false),
            Key::PageDown
        );
    }

    #[test]
    fn literal_plus_and_numeric_add_map_to_candidate_page_down() {
        let shifted = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        assert_eq!(
            classify_virtual_key(VK_OEM_PLUS.0, shifted, true, false),
            Key::PageDown
        );
        assert_eq!(
            classify_virtual_key(VK_ADD.0, Modifiers::default(), true, false),
            Key::PageDown
        );
    }

    #[test]
    fn shifted_minus_remains_an_application_key() {
        let shifted = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        assert_eq!(
            classify_virtual_key(VK_OEM_MINUS.0, shifted, true, false),
            Key::Other
        );
    }

    #[test]
    fn row_and_keypad_digits_include_zero() {
        assert_eq!(
            classify_virtual_key(0x30, Modifiers::default(), true, false),
            Key::Digit(0)
        );
        assert_eq!(
            classify_virtual_key(0x39, Modifiers::default(), true, false),
            Key::Digit(9)
        );
        assert_eq!(
            classify_virtual_key(0x60, Modifiers::default(), true, false),
            Key::KeypadDigit(0)
        );
        assert_eq!(
            classify_virtual_key(0x69, Modifiers::default(), true, false),
            Key::KeypadDigit(9)
        );
        let shifted = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        assert_eq!(
            classify_virtual_key(0x30, shifted, true, false),
            Key::Literal("）")
        );
        assert_eq!(
            classify_virtual_key(0x30, shifted, false, false),
            Key::Other
        );
    }

    #[test]
    fn shift_and_caps_lock_preserve_explicit_uppercase_ascii() {
        let shifted = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        assert_eq!(
            classify_virtual_key(b'A'.into(), shifted, true, false),
            Key::Letter('A')
        );
        assert_eq!(
            classify_virtual_key(b'I'.into(), Modifiers::default(), true, true),
            Key::Letter('I')
        );
        assert_eq!(
            classify_virtual_key(b'S'.into(), shifted, true, true),
            Key::Letter('s'),
            "Shift reverses Caps Lock and returns to pinyin input"
        );
    }

    #[test]
    fn chinese_punctuation_maps_common_unshifted_and_shifted_keys() {
        assert_eq!(
            classify_virtual_key(VK_OEM_COMMA.0, Modifiers::default(), true, false),
            Key::Literal("，")
        );
        let shifted = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        assert_eq!(
            classify_virtual_key(VK_OEM_2.0, shifted, true, false),
            Key::Literal("？")
        );
        assert_eq!(
            classify_virtual_key(VK_OEM_7.0, shifted, true, false),
            Key::Literal("\"")
        );
    }

    #[test]
    fn punctuation_mapping_can_be_disabled() {
        assert_eq!(
            classify_virtual_key(VK_OEM_COMMA.0, Modifiers::default(), false, false),
            Key::Other
        );
    }

    const SHIFTED: Modifiers = Modifiers {
        control: false,
        alt: false,
        windows: false,
        shift: true,
    };

    const LEFT_SHIFT_SCAN: u16 = 0x2a;
    const RIGHT_SHIFT_SCAN: u16 = 0x36;

    /// A left Shift message `ms` milliseconds into the test.
    fn stroke_at(start: Instant, ms: u32) -> ShiftStroke {
        ShiftStroke {
            repeat: false,
            scan: LEFT_SHIFT_SCAN,
            at: start + Duration::from_millis(u64::from(ms)),
            held: HeldKeys::default(),
        }
    }

    fn press(tracker: &mut ShiftTapTracker, stroke: ShiftStroke) {
        tracker.observe_key_down(VK_SHIFT.0, SHIFTED, true, || stroke);
    }

    fn release(tracker: &mut ShiftTapTracker, stroke: ShiftStroke) -> bool {
        tracker
            .complete_key_up(VK_SHIFT.0, true, || stroke)
            .switches()
    }

    #[test]
    fn shift_tap_toggles_but_shift_combination_does_not() {
        let start = Instant::now();
        let mut tracker = ShiftTapTracker::default();
        press(&mut tracker, stroke_at(start, 0));
        assert!(release(&mut tracker, stroke_at(start, 120)));

        press(&mut tracker, stroke_at(start, 1_000));
        tracker.observe_key_down(b'A'.into(), SHIFTED, true, || unreachable!());
        assert!(!release(&mut tracker, stroke_at(start, 1_100)));

        // A release with no press watched, and a key-up that is not Shift.
        assert!(!release(&mut tracker, stroke_at(start, 1_200)));
        assert_eq!(
            tracker.complete_key_up(b'A'.into(), true, || unreachable!()),
            ShiftRelease::Unwatched
        );
    }

    #[test]
    fn disabled_shift_toggle_never_consumes_shift() {
        let start = Instant::now();
        let mut tracker = ShiftTapTracker::default();
        tracker.observe_key_down(VK_SHIFT.0, Modifiers::default(), false, || {
            stroke_at(start, 0)
        });
        assert_eq!(
            tracker.complete_key_up(VK_SHIFT.0, false, || stroke_at(start, 50)),
            ShiftRelease::Unwatched
        );

        // Turned off between press and release.
        press(&mut tracker, stroke_at(start, 100));
        assert_eq!(
            tracker.complete_key_up(VK_SHIFT.0, false, || stroke_at(start, 150)),
            ShiftRelease::Unwatched
        );

        // Control or Alt with Shift is a shortcut.
        let control = Modifiers {
            control: true,
            ..SHIFTED
        };
        tracker.observe_key_down(VK_SHIFT.0, control, true, || stroke_at(start, 200));
        assert!(!release(&mut tracker, stroke_at(start, 250)));
    }

    #[test]
    fn a_held_shift_repeats_as_one_press_and_too_long_is_no_tap() {
        let start = Instant::now();
        let mut tracker = ShiftTapTracker::default();
        press(&mut tracker, stroke_at(start, 0));
        for ms in (500..=1_500).step_by(33) {
            press(
                &mut tracker,
                ShiftStroke {
                    repeat: true,
                    ..stroke_at(start, ms)
                },
            );
        }
        assert!(
            !release(&mut tracker, stroke_at(start, 1_520)),
            "holding Shift to run"
        );

        press(&mut tracker, stroke_at(start, 2_000));
        assert!(release(
            &mut tracker,
            stroke_at(start, 2_000 + SHIFT_TAP_MAX_HOLD.as_millis() as u32)
        ));
        press(&mut tracker, stroke_at(start, 3_000));
        assert!(!release(
            &mut tracker,
            stroke_at(start, 3_001 + SHIFT_TAP_MAX_HOLD.as_millis() as u32)
        ));

        // A press whose first message was never seen (the IME came in while Shift was held).
        press(
            &mut tracker,
            ShiftStroke {
                repeat: true,
                ..stroke_at(start, 5_000)
            },
        );
        assert!(!release(&mut tracker, stroke_at(start, 5_050)));
    }

    #[test]
    fn shift_with_a_held_key_or_mouse_button_is_no_tap() {
        let start = Instant::now();
        let mut tracker = ShiftTapTracker::default();
        let holding = |other_key, mouse_button, ms| ShiftStroke {
            held: HeldKeys {
                other_key,
                mouse_button,
            },
            ..stroke_at(start, ms)
        };

        // W held while moving, then Shift pressed and let go.
        press(&mut tracker, holding(true, false, 0));
        assert!(!release(&mut tracker, holding(true, false, 100)));
        // Shift pressed during a drag.
        press(&mut tracker, holding(false, true, 200));
        assert!(!release(&mut tracker, stroke_at(start, 300)));
        // A mouse button still down when Shift comes up: Shift+click.
        press(&mut tracker, stroke_at(start, 400));
        assert!(!release(&mut tracker, holding(false, true, 500)));
        // A key pressed during the press and still down when Shift comes up.
        press(&mut tracker, stroke_at(start, 600));
        assert!(!release(&mut tracker, holding(true, false, 700)));
        // Nothing else held: a tap.
        press(&mut tracker, stroke_at(start, 800));
        assert!(release(&mut tracker, stroke_at(start, 900)));
    }

    #[test]
    fn a_release_switches_once_however_often_it_is_reported() {
        let start = Instant::now();
        let mut tracker = ShiftTapTracker::default();
        press(&mut tracker, stroke_at(start, 0));
        // A host asking about the release, then delivering it, or asking twice.
        assert!(release(&mut tracker, stroke_at(start, 80)));
        assert!(!release(&mut tracker, stroke_at(start, 81)));
        assert_eq!(
            tracker.complete_key_up(VK_SHIFT.0, true, || unreachable!()),
            ShiftRelease::Unwatched
        );
        // The press seen twice (asked about, then delivered) is still one press.
        press(&mut tracker, stroke_at(start, 1_000));
        press(&mut tracker, stroke_at(start, 1_001));
        assert!(release(&mut tracker, stroke_at(start, 1_100)));
    }

    #[test]
    fn a_selection_change_during_the_press_is_a_shift_click() {
        let start = Instant::now();
        let mut tracker = ShiftTapTracker::default();
        tracker.selection_changed();
        press(&mut tracker, stroke_at(start, 0));
        tracker.selection_changed();
        assert!(!release(&mut tracker, stroke_at(start, 150)));

        // A selection change this IME's own edit made does not count.
        press(&mut tracker, stroke_at(start, 1_000));
        tracker.editing();
        tracker.selection_changed();
        assert!(release(&mut tracker, stroke_at(start, 1_150)));
    }

    #[test]
    fn left_and_right_shift_are_told_apart_by_scan_code() {
        let start = Instant::now();
        let mut tracker = ShiftTapTracker::default();
        let right = |ms, repeat| ShiftStroke {
            repeat,
            scan: RIGHT_SHIFT_SCAN,
            ..stroke_at(start, ms)
        };

        // Left held, right tapped: both together, neither is a tap.
        press(&mut tracker, stroke_at(start, 0));
        for repeat in [false, true] {
            tracker.observe_key_down(VK_SHIFT.0, SHIFTED, true, || right(50, repeat));
            assert_eq!(
                tracker.complete_key_up(VK_SHIFT.0, true, || right(90, false)),
                ShiftRelease::Unwatched,
                "the other Shift coming up leaves the watched one down"
            );
        }
        assert_eq!(
            tracker.complete_key_up(VK_SHIFT.0, true, || stroke_at(start, 150)),
            ShiftRelease::Combined
        );

        // A right Shift tap on its own still switches.
        tracker.observe_key_down(VK_SHIFT.0, SHIFTED, true, || right(1_000, false));
        assert!(
            tracker
                .complete_key_up(VK_SHIFT.0, true, || right(1_080, false))
                .switches()
        );

        // A host that gives no scan codes: one Shift, as before.
        let unknown = |ms| ShiftStroke {
            scan: 0,
            ..stroke_at(start, ms)
        };
        press(&mut tracker, unknown(2_000));
        assert!(release(&mut tracker, stroke_at(start, 2_090)));
    }

    #[test]
    fn the_tally_counts_lone_presses_by_how_long_they_lasted() {
        let start = Instant::now();
        let mut tracker = ShiftTapTracker::default();
        assert_eq!(tracker.take_tally_line(false), None);
        let mut at = 0;
        for held in [60, 150, 150, 420, 600, 2_500] {
            press(&mut tracker, stroke_at(start, at));
            release(&mut tracker, stroke_at(start, at + held));
            at += 5_000;
        }
        press(&mut tracker, stroke_at(start, at));
        tracker.observe_key_down(b'A'.into(), SHIFTED, true, || unreachable!());
        release(&mut tracker, stroke_at(start, at + 100));
        // A release with no press watched adds nothing.
        release(&mut tracker, stroke_at(start, at + 200));

        assert_eq!(tracker.take_tally_line(true), None, "not a full batch yet");
        let line = tracker.take_tally_line(false).expect("presses ended");
        assert_eq!(
            line,
            "max_hold_ms=300 taps=3 too_long=3 combined=1 held_lt100=1 held_lt200=2 \
             held_lt300=0 held_lt400=0 held_lt500=1 held_lt750=1 held_lt1000=0 held_ge1000=1"
        );
        assert_eq!(tracker.take_tally_line(false), None, "nothing new since");
    }

    #[test]
    fn held_keys_read_other_keys_and_mouse_buttons_apart_from_shift() {
        let mut state = [0_u8; 256];
        for shift in [VK_SHIFT, VK_LSHIFT, VK_RSHIFT, VK_PROCESSKEY, VK_PACKET] {
            state[usize::from(shift.0)] = 0x80;
        }
        state[usize::from(VK_CAPITAL.0)] = 0x01;
        assert_eq!(HeldKeys::from_state(&state), HeldKeys::default());

        state[usize::from(b'W')] = 0x81;
        assert!(HeldKeys::from_state(&state).other_key);
        state[usize::from(b'W')] = 0;
        state[usize::from(VK_XBUTTON1.0)] = 0x80;
        assert_eq!(
            HeldKeys::from_state(&state),
            HeldKeys {
                other_key: false,
                mouse_button: true
            }
        );
    }

    #[test]
    fn only_three_keys_have_a_half_width_form_after_digits() {
        assert_eq!(digit_separator(VK_OEM_PERIOD.0, false), Some("."));
        assert_eq!(digit_separator(VK_OEM_1.0, true), Some(":"));
        assert_eq!(digit_separator(VK_OEM_2.0, false), Some("/"));
        assert_eq!(digit_separator(VK_OEM_PERIOD.0, true), None, "》");
        assert_eq!(digit_separator(VK_OEM_1.0, false), None, "；");
        assert_eq!(digit_separator(VK_OEM_2.0, true), None, "？");
        assert_eq!(digit_separator(VK_OEM_COMMA.0, false), None, "，");
        assert_eq!(digit_separator(VK_OEM_5.0, false), None, "、 stays on \\");
    }
}
