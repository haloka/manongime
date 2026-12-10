//! What this input method itself has just typed, with a caret inside it (docs/140).
//!
//! Some applications never hand an input method the text around the caret. There the only text
//! the IME can know is what it put into the document itself, and what the few keys it lets
//! through and can follow did to that text afterwards. `CommitRecord` keeps exactly that, in
//! memory only, and drops all of it whenever anything happens that it cannot follow: ranking
//! with no context costs less than ranking with a wrong one.
//!
//! It also keeps one bit where it keeps no text: whether the character right before the caret
//! is an ASCII digit, typed through the IME or past it (docs/157). Punctuation keys read it to
//! stay half-width in 192.168.1.1, 1.2.3 and 12:30.

use ime_ipc_protocol::{MAX_CONTEXT_SNAPSHOT_CHARS, MAX_DECODE_DOCUMENT_RIGHT_CONTEXT_CHARS};

/// How many characters the record keeps on each side of its caret. A request that carried more
/// than a document snapshot may hold would be refused whole.
const RECORD_CHARS: usize = MAX_CONTEXT_SNAPSHOT_CHARS;
/// The record is dropped when nothing it follows has happened for this long.
const RECORD_IDLE_MILLIS: u64 = 60_000;

/// A key the IME did not take, as far as the record can follow it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PassedKey {
    /// A modifier on its own, which changes nothing in the document.
    Modifier,
    Left,
    Right,
    Backspace,
    Delete,
    /// A key that types exactly this character.
    Types(char),
    /// Anything else: the record cannot tell what it did.
    Unfollowed,
}

impl PassedKey {
    /// Reads a key by its virtual-key code. Anything held with it that changes what it does,
    /// and every key whose effect depends on the application, is `Unfollowed`.
    pub(crate) fn classify(virtual_key: u16, shift: bool, system_modifier: bool) -> Self {
        match virtual_key {
            _ if held_modifier(virtual_key) => Self::Modifier,
            _ if shift || system_modifier => Self::Unfollowed,
            0x25 => Self::Left,
            0x27 => Self::Right,
            0x08 => Self::Backspace,
            0x2e => Self::Delete,
            0x20 => Self::Types(' '),
            0x30..=0x39 => Self::digit(virtual_key - 0x30),
            0x60..=0x69 => Self::digit(virtual_key - 0x60),
            _ => Self::Unfollowed,
        }
    }

    fn digit(value: u16) -> Self {
        char::from_digit(u32::from(value), 10).map_or(Self::Unfollowed, Self::Types)
    }
}

/// One key-down message, so that a host asking about it twice has it counted once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KeyStamp {
    pub(crate) virtual_key: u16,
    pub(crate) lparam: isize,
    pub(crate) message_time: i32,
    /// The host was asking whether the key would be taken, not delivering it.
    pub(crate) from_test: bool,
}

impl KeyStamp {
    /// Whether `self` is the key-down that `earlier` already was: seen at the same moment, or
    /// delivered after having been asked about.
    fn repeats_the_message_of(self, earlier: Self) -> bool {
        self.virtual_key == earlier.virtual_key
            && self.lparam == earlier.lparam
            && (self.message_time == earlier.message_time || (earlier.from_test && !self.from_test))
    }

    /// A held key repeating, or several presses folded into one message. How many steps the
    /// application takes for those is not something to guess.
    fn repeats(self) -> bool {
        self.lparam & 0xffff != 1 || (self.lparam >> 30) & 1 == 1
    }
}

/// The name of one action asked of the document: its context epoch and its place in it.
pub(crate) type ActionId = (u64, u64);

/// How an action asked of the document ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Landed<'a> {
    /// Finished text went into a scope where it may be kept.
    Text(&'a str),
    /// The action applied, and put no finished text into the document.
    Nothing,
    /// It did not apply, or its text went where nothing may be kept.
    Lost,
}

/// Whether text the application handed over fits what the record holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Agreement {
    /// The two had no stretch of text in common.
    #[default]
    Untested,
    Agreed,
    Contradicted,
}

/// What happened when a composition started and its surrounding text was settled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct StartNote {
    pub(crate) agreement: Agreement,
    pub(crate) record_gave_left: bool,
    pub(crate) record_gave_right: bool,
}

#[derive(Debug, Default)]
pub(crate) struct CommitRecord {
    /// Text before the caret, in reading order.
    left: Vec<char>,
    /// Text after the caret, nearest character last.
    right: Vec<char>,
    /// Actions asked of the document that have not reported back yet.
    pending: Vec<ActionId>,
    /// A key went past while an action was still on its way.
    disordered: bool,
    last_key: Option<KeyStamp>,
    /// The key that went down last, taken by the IME or not.
    last_down: Option<u16>,
    pointer: Option<(i32, i32)>,
    touched_ms: u64,
    /// The application has handed over text around the caret in this context.
    application_gave_text: bool,
    /// The record has stood in for the application's text in this context.
    stood_in: bool,
    dropped: u32,
    /// The character right before the caret is an ASCII digit (docs/157). Unlike the text, it
    /// is also known in a field where the record holds nothing: a digit was the last key typed.
    digit_before_caret: bool,
    /// The last key-down asked `follows_digit`, with its answer: a host that asks about one key
    /// twice, or asks and then delivers it, gets one answer, whatever the key did in between.
    answered: Option<(KeyStamp, bool)>,
}

impl CommitRecord {
    pub(crate) fn is_empty(&self) -> bool {
        self.left.is_empty() && self.right.is_empty()
    }

    /// Forgets the text. Outputs on their way stay counted: they will still report back.
    pub(crate) fn reset(&mut self) {
        if !self.is_empty() {
            self.dropped = self.dropped.saturating_add(1);
        }
        self.left.clear();
        self.right.clear();
        self.digit_before_caret = false;
    }

    /// Forgets everything that belongs to one document context.
    pub(crate) fn detach(&mut self) {
        self.reset();
        self.pending.clear();
        self.disordered = false;
        self.last_key = None;
        self.last_down = None;
        self.application_gave_text = false;
        self.stood_in = false;
        self.answered = None;
    }

    /// Whether the key-down `stamp` comes right after a digit (docs/157). Asked before the key
    /// is handled; the same key-down seen again gets the same answer.
    pub(crate) fn follows_digit(&mut self, stamp: KeyStamp) -> bool {
        if let Some((earlier, answer)) = self.answered
            && stamp.repeats_the_message_of(earlier)
        {
            return answer;
        }
        let answer = self.digit_before_caret;
        self.answered = Some((stamp, answer));
        answer
    }

    /// The text before the caret changed as far as the record follows it.
    fn refresh_digit(&mut self) {
        self.digit_before_caret = self.left.last().is_some_and(char::is_ascii_digit);
    }

    /// How many times text was dropped since this was last asked.
    pub(crate) fn take_dropped(&mut self) -> u32 {
        std::mem::take(&mut self.dropped)
    }

    /// Told before anything else at each event: a pointer that moved, or cannot be read, or a
    /// long silence all mean the caret may be somewhere else by now.
    pub(crate) fn observe(&mut self, now_ms: u64, pointer: Option<(i32, i32)>) {
        let moved = pointer.is_none() || pointer != self.pointer;
        let idle = now_ms.saturating_sub(self.touched_ms) > RECORD_IDLE_MILLIS;
        if moved || idle {
            self.reset();
        }
        self.pointer = pointer;
        self.touched_ms = now_ms;
    }

    /// An action is on its way to the document. Starting, changing and cancelling a
    /// composition count as much as output does: until any of them has landed, a key that
    /// goes past cannot be placed before or after it.
    pub(crate) fn action_requested(&mut self, id: ActionId) {
        self.pending.push(id);
    }

    /// How the action ended. Only text from an action the record was told of, with no key
    /// racing it, is taken in; an action it was never told of leaves nothing to trust.
    pub(crate) fn action_settled(&mut self, id: ActionId, landed: Landed<'_>) {
        let known = self.pending.iter().position(|pending| *pending == id);
        if let Some(index) = known {
            self.pending.swap_remove(index);
        }
        match landed {
            Landed::Text(text) if known.is_some() && !self.disordered => self.insert(text),
            Landed::Nothing if known.is_some() => {}
            _ => self.reset(),
        }
        if self.pending.is_empty() {
            self.disordered = false;
        }
    }

    /// Any key going down, whether the IME takes it or not.
    pub(crate) fn key_down(&mut self, virtual_key: u16) {
        self.last_down = Some(virtual_key);
    }

    /// A key-up ends the key-down it belongs to, so the next press of that key counts again.
    /// Shift or Control pressed and released with nothing in between is a command in some
    /// applications (two taps open a search box), and what it did cannot be followed.
    pub(crate) fn key_released(&mut self, virtual_key: u16) {
        if self
            .last_key
            .is_some_and(|stamp| stamp.virtual_key == virtual_key)
        {
            self.last_key = None;
        }
        if self
            .answered
            .is_some_and(|(stamp, _)| stamp.virtual_key == virtual_key)
        {
            self.answered = None;
        }
        let tapped_alone = held_modifier(virtual_key)
            && self
                .last_down
                .is_some_and(|down| same_modifier(down, virtual_key));
        if tapped_alone {
            self.reset();
        }
        self.last_down = None;
    }

    /// A key the IME let through. `at_rest` says no composition is open and no key waits.
    pub(crate) fn passed_key(&mut self, key: PassedKey, stamp: KeyStamp, at_rest: bool) {
        if key == PassedKey::Modifier {
            return;
        }
        let seen_before = self
            .last_key
            .is_some_and(|earlier| stamp.repeats_the_message_of(earlier));
        self.last_key = Some(stamp);
        if seen_before {
            return;
        }
        if !self.pending.is_empty() {
            // The key and the action race to the document; neither order can be assumed.
            self.disordered = true;
            self.reset();
            return;
        }
        if !at_rest || stamp.repeats() {
            self.reset();
            // A digit key held down types more digits; the last one is a digit all the same.
            if at_rest && let PassedKey::Types(character) = key {
                self.digit_before_caret = character.is_ascii_digit();
            }
            return;
        }
        match key {
            PassedKey::Modifier => {}
            PassedKey::Left => match self.left.pop() {
                Some(character) if steps_as_one(character) => {
                    self.right.push(character);
                    if self.right.len() > RECORD_CHARS {
                        // The far end goes; stepping back that far will find the edge.
                        let excess = self.right.len() - RECORD_CHARS;
                        self.right.drain(..excess);
                    }
                    self.refresh_digit();
                }
                _ => self.reset(),
            },
            PassedKey::Right => match self.right.pop() {
                Some(character) if steps_as_one(character) => self.push(character),
                _ => self.reset(),
            },
            // At an edge the key removes text the record never knew; what it holds still stands.
            PassedKey::Backspace => {
                if self
                    .left
                    .pop()
                    .is_some_and(|character| !steps_as_one(character))
                {
                    self.reset();
                } else {
                    self.refresh_digit();
                }
            }
            PassedKey::Delete => {
                if self
                    .right
                    .pop()
                    .is_some_and(|character| !steps_as_one(character))
                {
                    self.reset();
                }
            }
            // Only next to text of the IME's own: digits typed into a fresh field stay unknown,
            // except for the one bit that the last of them is a digit.
            PassedKey::Types(character) => {
                if self.is_empty() {
                    self.digit_before_caret = character.is_ascii_digit();
                } else {
                    self.push(character);
                }
            }
            PassedKey::Unfollowed => self.reset(),
        }
    }

    pub(crate) fn left(&self) -> String {
        self.left.iter().collect()
    }

    pub(crate) fn right_head(&self, chars: usize) -> String {
        self.right.iter().rev().take(chars).collect()
    }

    /// Compares over the stretch both sides cover; an application may hand over less.
    pub(crate) fn compare(&self, app_left: Option<&str>, app_right: &str) -> Agreement {
        let app_left: Vec<char> = app_left.unwrap_or_default().chars().collect();
        let app_right: Vec<char> = app_right.chars().collect();
        if app_left.len().min(self.left.len()) + app_right.len().min(self.right.len()) == 0 {
            return Agreement::Untested;
        }
        let left_fits = app_left
            .iter()
            .rev()
            .zip(self.left.iter().rev())
            .all(same_character);
        let right_fits = app_right
            .iter()
            .zip(self.right.iter().rev())
            .all(same_character);
        if left_fits && right_fits {
            Agreement::Agreed
        } else {
            Agreement::Contradicted
        }
    }

    /// Settles the text around a composition that is starting. The application's own text
    /// always wins; the record stands in only where the application has never given any.
    pub(crate) fn surroundings_at_start(
        &mut self,
        left: Option<String>,
        right: String,
    ) -> (Option<String>, String, StartNote) {
        let mut note = StartNote::default();
        if left.as_deref().is_some_and(|text| !text.is_empty()) || !right.is_empty() {
            self.application_gave_text = true;
            note.agreement = self.compare(left.as_deref(), &right);
            if note.agreement == Agreement::Contradicted {
                self.reset();
            }
            return (left, right, note);
        }
        if self.application_gave_text {
            return (left, right, note);
        }
        let record_left = self.left();
        let record_right = self.right_head(MAX_DECODE_DOCUMENT_RIGHT_CONTEXT_CHARS);
        note.record_gave_left = !record_left.is_empty();
        note.record_gave_right = !record_right.is_empty();
        let left = if note.record_gave_left {
            Some(record_left)
        } else if self.stood_in && left.is_none() {
            // An unreadable document leaves the Host with what it was told last, and that was
            // this record before it was dropped. An empty document makes the Host let go of it.
            Some(String::new())
        } else {
            left
        };
        let right = if note.record_gave_right {
            record_right
        } else {
            right
        };
        self.stood_in |= note.record_gave_left || note.record_gave_right;
        (left, right, note)
    }

    fn insert(&mut self, text: &str) {
        for character in text.chars() {
            self.push(character);
        }
    }

    fn push(&mut self, character: char) {
        if opens_a_pair(character) {
            // The editor may have added the closing half right after the caret.
            self.right.clear();
        }
        self.left.push(character);
        if self.left.len() > RECORD_CHARS {
            let excess = self.left.len() - RECORD_CHARS;
            self.left.drain(..excess);
        }
        self.digit_before_caret = character.is_ascii_digit();
    }
}

/// Shift and Control, with their left and right forms: keys held to change other keys.
fn held_modifier(virtual_key: u16) -> bool {
    matches!(virtual_key, 0x10 | 0x11 | 0xa0..=0xa3)
}

/// Whether two modifier key codes name the same kind of key, whichever side it is on.
fn same_modifier(left: u16, right: u16) -> bool {
    let is_shift = |virtual_key: u16| matches!(virtual_key, 0x10 | 0xa0 | 0xa1);
    held_modifier(left) && held_modifier(right) && is_shift(left) == is_shift(right)
}

/// Characters one arrow key or one Backspace is sure to cover in a single step.
fn steps_as_one(character: char) -> bool {
    character.is_ascii_alphanumeric()
        || character == ' '
        || matches!(character, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}')
        || "，。！？、；：".contains(character)
}

/// Characters after which an editor may add the closing half on its own.
fn opens_a_pair(character: char) -> bool {
    "（【《〈「『［｛“‘([{<\"'".contains(character)
}

/// Editors turn a space at the end of a line into a no-break space.
fn same_character((left, right): (&char, &char)) -> bool {
    let plain = |character: &char| {
        if *character == '\u{a0}' {
            ' '
        } else {
            *character
        }
    };
    plain(left) == plain(right)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HERE: Option<(i32, i32)> = Some((10, 10));
    const LEFT: u16 = 0x25;
    const RIGHT: u16 = 0x27;

    /// A fresh press; `time` tells one key-down message from the next.
    fn press(virtual_key: u16, time: i32) -> KeyStamp {
        KeyStamp {
            virtual_key,
            lparam: 1,
            message_time: time,
            from_test: true,
        }
    }

    fn typed(record: &mut CommitRecord, id: u64, text: &str) {
        record.action_requested((0, id));
        record.action_settled((0, id), Landed::Text(text));
    }

    fn record_with(text: &str) -> CommitRecord {
        let mut record = CommitRecord::default();
        record.observe(0, HERE);
        typed(&mut record, 1, text);
        record
    }

    /// Presses and releases plain keys one after another.
    fn tap(record: &mut CommitRecord, keys: &[(PassedKey, u16)]) {
        for (index, (key, virtual_key)) in keys.iter().enumerate() {
            let time = i32::try_from(index).unwrap_or(0) * 100;
            record.passed_key(*key, press(*virtual_key, time), true);
            record.key_released(*virtual_key);
        }
    }

    fn sides(record: &CommitRecord) -> (String, String) {
        (record.left(), record.right_head(8))
    }

    #[test]
    fn moving_back_with_the_arrow_keys_needs_nothing_from_the_application() {
        let mut record = record_with("我整个文档");
        tap(
            &mut record,
            &[(PassedKey::Left, LEFT), (PassedKey::Left, LEFT)],
        );

        let (left, right, note) = record.surroundings_at_start(None, String::new());

        assert_eq!(left.as_deref(), Some("我整个"));
        assert_eq!(right, "文档");
        assert!(note.record_gave_left && note.record_gave_right);
        assert_eq!(note.agreement, Agreement::Untested);
    }

    #[test]
    fn a_host_that_asks_twice_about_one_key_moves_once() {
        let mut record = record_with("我整个文档");
        record.passed_key(PassedKey::Left, press(LEFT, 7), true);
        record.passed_key(PassedKey::Left, press(LEFT, 7), true);
        assert_eq!(sides(&record), ("我整个文".to_owned(), "档".to_owned()));

        // The same key pressed again counts, even if the host's clock did not move.
        record.key_released(LEFT);
        record.passed_key(PassedKey::Left, press(LEFT, 7), true);
        assert_eq!(sides(&record), ("我整个".to_owned(), "文档".to_owned()));
    }

    #[test]
    fn a_key_asked_about_and_then_delivered_moves_once() {
        let mut record = record_with("我整个文档");
        record.passed_key(PassedKey::Left, press(LEFT, 7), true);
        let delivered = KeyStamp {
            message_time: 9,
            from_test: false,
            ..press(LEFT, 7)
        };
        record.passed_key(PassedKey::Left, delivered, true);
        assert_eq!(sides(&record), ("我整个文".to_owned(), "档".to_owned()));

        // Asked about again at another moment, it is another press.
        record.passed_key(PassedKey::Left, press(LEFT, 30), true);
        assert_eq!(sides(&record), ("我整个".to_owned(), "文档".to_owned()));
    }

    #[test]
    fn shift_tapped_alone_forgets_but_shift_held_for_a_key_does_not() {
        let mut record = record_with("我整个");
        record.key_down(0x10);
        record.key_down(0x31);
        record.key_released(0x31);
        record.key_released(0x10);
        assert_eq!(record.left(), "我整个");

        record.key_down(0xa0);
        record.key_released(0x10);
        assert!(record.is_empty());
    }

    #[test]
    fn stepping_past_what_was_typed_forgets_it() {
        let mut record = record_with("文档");
        tap(&mut record, &[(PassedKey::Left, LEFT); 3]);
        assert!(record.is_empty());

        let mut record = record_with("文档");
        tap(&mut record, &[(PassedKey::Right, RIGHT)]);
        assert!(record.is_empty());
    }

    #[test]
    fn backspace_and_delete_take_what_is_next_to_the_caret() {
        let mut record = record_with("我整个文档");
        tap(
            &mut record,
            &[
                (PassedKey::Left, LEFT),
                (PassedKey::Left, LEFT),
                (PassedKey::Backspace, 0x08),
                (PassedKey::Delete, 0x2e),
            ],
        );
        assert_eq!(sides(&record), ("我整".to_owned(), "档".to_owned()));
    }

    #[test]
    fn at_an_edge_backspace_removes_text_the_record_never_knew() {
        let mut record = record_with("文档");
        tap(
            &mut record,
            &[
                (PassedKey::Left, LEFT),
                (PassedKey::Left, LEFT),
                (PassedKey::Backspace, 0x08),
            ],
        );
        assert_eq!(sides(&record), (String::new(), "文档".to_owned()));
    }

    #[test]
    fn a_key_it_cannot_follow_forgets_everything() {
        let mut record = record_with("我整个");
        tap(&mut record, &[(PassedKey::Unfollowed, 0x0d)]);
        assert!(record.is_empty());

        // A held key repeating.
        let mut record = record_with("我整个");
        let held = KeyStamp {
            lparam: 1 | (1 << 30),
            ..press(0x08, 3)
        };
        record.passed_key(PassedKey::Backspace, held, true);
        assert!(record.is_empty());

        // A key that went past an open composition.
        let mut record = record_with("我整个");
        record.passed_key(PassedKey::Left, press(LEFT, 3), false);
        assert!(record.is_empty());
    }

    #[test]
    fn a_modifier_on_its_own_changes_nothing() {
        let mut record = record_with("我整个");
        record.passed_key(PassedKey::Modifier, press(0x10, 3), false);
        assert_eq!(record.left(), "我整个");
    }

    #[test]
    fn digits_and_spaces_are_kept_only_next_to_own_text() {
        let mut record = CommitRecord::default();
        record.observe(0, HERE);
        tap(
            &mut record,
            &[(PassedKey::Types('1'), 0x31), (PassedKey::Types('2'), 0x32)],
        );
        assert!(record.is_empty());

        let mut record = record_with("第");
        tap(
            &mut record,
            &[(PassedKey::Types('1'), 0x31), (PassedKey::Types(' '), 0x20)],
        );
        assert_eq!(record.left(), "第1 ");
    }

    #[test]
    fn a_moved_pointer_or_a_long_silence_forgets() {
        let mut record = record_with("我整个");
        record.observe(1_000, HERE);
        assert_eq!(record.left(), "我整个");

        record.observe(2_000, Some((11, 10)));
        assert!(record.is_empty());

        let mut record = record_with("我整个");
        record.observe(RECORD_IDLE_MILLIS + 1, HERE);
        assert!(record.is_empty());

        let mut record = record_with("我整个");
        record.observe(1_000, None);
        assert!(record.is_empty());
    }

    #[test]
    fn an_output_that_did_not_land_forgets() {
        let mut record = record_with("我整个");
        record.action_requested((0, 2));
        record.action_settled((0, 2), Landed::Lost);
        assert!(record.is_empty());

        // An action it was never told of: what that did to the document is unknown.
        let mut record = record_with("我整个");
        record.action_settled((0, 9), Landed::Text("文档"));
        assert!(record.is_empty());

        // The same place in another epoch is another action.
        let mut record = record_with("我整个");
        record.action_requested((1, 2));
        record.action_settled((0, 2), Landed::Nothing);
        assert!(record.is_empty());
    }

    #[test]
    fn a_composition_that_starts_and_is_cancelled_leaves_the_record_alone() {
        let mut record = record_with("我整个");
        for id in [2, 3, 4] {
            record.action_requested((0, id));
            record.action_settled((0, id), Landed::Nothing);
        }
        assert_eq!(record.left(), "我整个");
    }

    #[test]
    fn a_key_that_races_a_cancel_forgets() {
        // The IME is already at rest, but the document has not let go of the preedit yet.
        let mut record = record_with("我整个");
        record.action_requested((0, 2));
        record.passed_key(PassedKey::Left, press(LEFT, 3), true);
        record.action_settled((0, 2), Landed::Nothing);
        assert!(record.is_empty());

        record.key_released(LEFT);
        typed(&mut record, 3, "文档");
        assert_eq!(record.left(), "文档");
    }

    #[test]
    fn a_key_that_races_an_output_leaves_nothing_to_trust() {
        let mut record = record_with("我整个");
        record.action_requested((0, 2));
        record.passed_key(PassedKey::Left, press(LEFT, 3), true);
        record.action_settled((0, 2), Landed::Text("文档"));
        assert!(record.is_empty());

        record.key_released(LEFT);
        typed(&mut record, 3, "接口");
        assert_eq!(record.left(), "接口");
    }

    #[test]
    fn the_applications_text_always_wins() {
        let mut record = record_with("我整个");

        let (left, right, note) =
            record.surroundings_at_start(Some("前面的话我整个".to_owned()), String::new());
        assert_eq!(left.as_deref(), Some("前面的话我整个"));
        assert_eq!(right, "");
        assert_eq!(
            note,
            StartNote {
                agreement: Agreement::Agreed,
                ..StartNote::default()
            }
        );

        // A context that has shown its text is never second-guessed afterwards.
        let (left, right, note) = record.surroundings_at_start(None, String::new());
        assert_eq!((left, right.as_str()), (None, ""));
        assert_eq!(note, StartNote::default());
    }

    #[test]
    fn text_that_contradicts_the_record_drops_it() {
        let mut record = record_with("我整个");
        let (_, _, note) = record.surroundings_at_start(Some("别的话".to_owned()), String::new());
        assert_eq!(note.agreement, Agreement::Contradicted);
        assert!(record.is_empty());
        assert_eq!(record.take_dropped(), 1);
    }

    #[test]
    fn a_no_break_space_is_a_space() {
        let mut record = record_with("你好");
        tap(&mut record, &[(PassedKey::Types(' '), 0x20)]);
        assert_eq!(record.compare(Some("你好\u{a0}"), ""), Agreement::Agreed);
        assert_eq!(record.compare(Some(""), ""), Agreement::Untested);
    }

    #[test]
    fn a_dropped_record_makes_the_host_let_go_of_it() {
        let mut record = record_with("我整个");
        let (left, _, _) = record.surroundings_at_start(None, String::new());
        assert_eq!(left.as_deref(), Some("我整个"));

        tap(&mut record, &[(PassedKey::Unfollowed, 0x0d)]);
        let (left, right, note) = record.surroundings_at_start(None, String::new());
        assert_eq!((left.as_deref(), right.as_str()), (Some(""), ""));
        assert_eq!(note, StartNote::default());

        // Where the record never stood in, an unreadable document stays unreadable.
        let mut record = CommitRecord::default();
        record.observe(0, HERE);
        assert_eq!(record.surroundings_at_start(None, String::new()).0, None);
    }

    #[test]
    fn an_opening_bracket_hides_what_follows() {
        let mut record = record_with("我整个文档");
        tap(
            &mut record,
            &[(PassedKey::Left, LEFT), (PassedKey::Left, LEFT)],
        );
        typed(&mut record, 2, "（");
        assert_eq!(sides(&record), ("我整个（".to_owned(), String::new()));
    }

    #[test]
    fn only_the_last_characters_are_kept() {
        let mut record = record_with(&"字".repeat(RECORD_CHARS + 88));
        assert_eq!(record.left().chars().count(), RECORD_CHARS);
        typed(&mut record, 2, "尾");
        assert!(record.left().ends_with("字尾"));
        assert_eq!(record.left().chars().count(), RECORD_CHARS);
    }

    #[test]
    fn walking_back_and_forth_never_holds_more_than_the_limit() {
        let mut record = record_with(&"字".repeat(RECORD_CHARS));
        tap(&mut record, &[(PassedKey::Left, LEFT); 40]);
        typed(&mut record, 2, &"新".repeat(40));
        tap(&mut record, &[(PassedKey::Right, RIGHT); 40]);
        assert_eq!(record.left().chars().count(), RECORD_CHARS);
        assert!(record.left().ends_with(&format!("新{}", "字".repeat(40))));
        assert_eq!(record.right_head(8), "");
    }

    #[test]
    fn a_new_context_starts_with_nothing_assumed() {
        let mut record = record_with("我整个");
        let _ = record.surroundings_at_start(Some("我整个".to_owned()), String::new());
        record.detach();
        assert!(record.is_empty());

        typed(&mut record, 2, "文档");
        let (left, _, note) = record.surroundings_at_start(None, String::new());
        assert_eq!(left.as_deref(), Some("文档"));
        assert!(note.record_gave_left);
    }

    const PERIOD: u16 = 0xbe;

    #[test]
    fn a_digit_typed_into_a_fresh_field_is_known_to_be_before_the_caret() {
        let mut record = CommitRecord::default();
        record.observe(0, HERE);
        assert!(!record.follows_digit(press(PERIOD, 1)));
        tap(
            &mut record,
            &[(PassedKey::Types('1'), 0x31), (PassedKey::Types('9'), 0x39)],
        );
        assert!(record.is_empty(), "the digits themselves stay unknown");
        assert!(record.follows_digit(press(PERIOD, 2)));

        tap(&mut record, &[(PassedKey::Types(' '), 0x20)]);
        assert!(!record.follows_digit(press(PERIOD, 3)));
        tap(
            &mut record,
            &[(PassedKey::Types('7'), 0x37), (PassedKey::Unfollowed, 0x41)],
        );
        assert!(!record.follows_digit(press(PERIOD, 4)));
        tap(&mut record, &[(PassedKey::Types('7'), 0x37)]);
        record.observe(500, Some((50, 10)));
        assert!(!record.follows_digit(press(PERIOD, 5)), "the pointer moved");

        // A digit key held down still leaves a digit before the caret.
        let held = KeyStamp {
            lparam: 1 | (1 << 30),
            ..press(0x38, 6)
        };
        record.passed_key(PassedKey::Types('8'), held, true);
        assert!(record.follows_digit(press(PERIOD, 7)));
        // Backspace or an arrow key at the edge of what is known: the caret's neighbour is
        // unknown.
        record.passed_key(PassedKey::Backspace, press(0x08, 8), true);
        assert!(!record.follows_digit(press(PERIOD, 9)));
    }

    #[test]
    fn own_text_ending_in_a_digit_counts_and_backspace_finds_the_digit_again() {
        let mut record = record_with("版本2");
        assert!(record.follows_digit(press(PERIOD, 1)));
        typed(&mut record, 2, "。");
        assert!(!record.follows_digit(press(PERIOD, 2)));
        tap(&mut record, &[(PassedKey::Backspace, 0x08)]);
        assert!(
            record.follows_digit(press(PERIOD, 3)),
            "the 。 was taken back"
        );
        tap(&mut record, &[(PassedKey::Left, LEFT)]);
        assert!(!record.follows_digit(press(PERIOD, 4)));
        tap(&mut record, &[(PassedKey::Right, RIGHT)]);
        assert!(record.follows_digit(press(PERIOD, 5)));
        // A composition that starts and is cancelled leaves the digit where it was.
        record.action_requested((0, 3));
        record.action_settled((0, 3), Landed::Nothing);
        assert!(record.follows_digit(press(PERIOD, 6)));
        typed(&mut record, 4, ".1");
        assert!(record.follows_digit(press(PERIOD, 7)));
        record.action_requested((0, 5));
        record.action_settled((0, 5), Landed::Lost);
        assert!(!record.follows_digit(press(PERIOD, 8)));
    }

    #[test]
    fn one_key_down_gets_one_answer() {
        let mut record = CommitRecord::default();
        record.observe(0, HERE);
        tap(&mut record, &[(PassedKey::Types('1'), 0x31)]);
        assert!(record.follows_digit(press(PERIOD, 40)));
        // The key goes past and the record forgets; asked again about the same key-down, or the
        // key delivered after having been asked about, the answer stays.
        record.passed_key(PassedKey::Unfollowed, press(PERIOD, 40), true);
        assert!(record.follows_digit(press(PERIOD, 40)));
        let delivered = KeyStamp {
            message_time: 41,
            from_test: false,
            ..press(PERIOD, 40)
        };
        assert!(record.follows_digit(delivered));
        // Released and pressed again, it is another key-down.
        record.key_released(PERIOD);
        assert!(!record.follows_digit(press(PERIOD, 40)));
        record.detach();
        assert!(!record.follows_digit(press(PERIOD, 50)));
    }

    #[test]
    fn keys_are_read_by_what_they_do_to_text() {
        assert_eq!(PassedKey::classify(LEFT, false, false), PassedKey::Left);
        assert_eq!(PassedKey::classify(RIGHT, false, false), PassedKey::Right);
        assert_eq!(
            PassedKey::classify(0x08, false, false),
            PassedKey::Backspace
        );
        assert_eq!(PassedKey::classify(0x2e, false, false), PassedKey::Delete);
        assert_eq!(
            PassedKey::classify(0x20, false, false),
            PassedKey::Types(' ')
        );
        assert_eq!(
            PassedKey::classify(0x37, false, false),
            PassedKey::Types('7')
        );
        assert_eq!(
            PassedKey::classify(0x69, false, false),
            PassedKey::Types('9')
        );
        // Shift alone, Control alone.
        assert_eq!(PassedKey::classify(0x10, true, false), PassedKey::Modifier);
        assert_eq!(PassedKey::classify(0xa2, false, true), PassedKey::Modifier);
        // Selecting, pasting, opening a menu, a new line, a letter typed in English mode.
        assert_eq!(
            PassedKey::classify(0x14, false, false),
            PassedKey::Unfollowed
        );
        assert_eq!(
            PassedKey::classify(LEFT, true, false),
            PassedKey::Unfollowed
        );
        assert_eq!(
            PassedKey::classify(0x56, false, true),
            PassedKey::Unfollowed
        );
        assert_eq!(
            PassedKey::classify(0x12, false, true),
            PassedKey::Unfollowed
        );
        assert_eq!(
            PassedKey::classify(0x0d, false, false),
            PassedKey::Unfollowed
        );
        assert_eq!(
            PassedKey::classify(0x41, false, false),
            PassedKey::Unfollowed
        );
    }
}
