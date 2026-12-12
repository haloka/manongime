use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use ime_ipc_protocol::{
    CandidateFeedbackRequestPayload, ContextSnapshotPayload, ContextSnapshotSource,
    DecodeCandidatePayload, DecodeCorrectionKind, DecodeRequestPayload, DecodeResolutionKind,
    DecodeResponsePayload, DecodeStatus, Frame, MAX_CONTEXT_SNAPSHOT_CHARS, MAX_DECODE_CANDIDATES,
    MAX_DECODE_CONTEXT_CHARS, MAX_DECODE_DEADLINE_MS, MAX_DECODE_DOCUMENT_RIGHT_CONTEXT_CHARS,
    MAX_DECODE_PINYIN_BYTES, MAX_DECODE_PREFIX_CHARS, MAX_DECODE_RIGHT_CONTEXT_BYTES, MessageKind,
    NEXT_WORD_FLAG_RECORD_PAIR, NextWordRequestPayload, PROTOCOL_MINOR,
};
use ime_lexicon::{IncrementalDecoder, Lexicon};
use ime_preferences::{Configuration, PagingKeyKind, ShiftSide};
use ime_types::Modifiers;

use crate::ascii_adjacency;
use crate::context_session::{ContextSessionStore, RecentDialogueMemory};
use crate::lua_ext::HostLuaExtension;
use crate::mixed_english;
use crate::pipeline::{
    DecodeModels, HOST_LUA_EXTENSION, LATTICE_LM, PersonalizationState,
    configured_phrase_candidates, process_candidate_feedback_request,
    process_context_snapshot_update, process_decode_request,
};
#[cfg(feature = "neural-ort")]
use crate::pipeline::{PRIMARY_NEURAL, PRIMARY_NEURAL_FORCED};
use crate::shift_tap::{HeldKeys, ShiftRelease, ShiftStroke, ShiftTapTracker};
use crate::standalone_characters;
#[cfg(feature = "neural-ort")]
use crate::telemetry::spawn_primary_neural_benchmark;
use crate::world_names;

/// Known macOS terminal emulator bundle identifiers where auto-English switch applies by default.
const DEFAULT_TERMINAL_BUNDLE_IDS: &[&str] = &[
    "com.apple.Terminal",
    "com.googlecode.iterm2",
    "dev.warp.Warp-Stable",
    "net.kovidgoyal.kitty",
    "com.mitchellh.ghostty",
    "org.alacritty",
    "com.github.wez.wezterm",
    "co.zeit.hyper",
    "org.tabby",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesktopKey {
    Char(char),
    KeypadChar(char),
    Space,
    Return,
    Backspace,
    Escape,
    Tab,
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
}

#[derive(Clone, Debug)]
pub struct DesktopKeyEvent {
    pub key: DesktopKey,
    pub shift: bool,
    pub control: bool,
    pub option: bool,
    pub command: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DesktopKeyOutcome {
    pub handled: bool,
    pub commit_text: Option<String>,
    pub preedit_text: Option<String>,
    pub show_candidates: bool,
    pub chinese_mode_toggled: bool,
    pub status_changed: bool,
    pub committed_units: u32,
}

#[derive(Clone, Debug)]
pub struct DesktopCandidateRow {
    pub stable_id: u64,
    pub display_text: String,
    pub raw_text: String,
    pub annotation: Option<String>,
    pub consumed_input_bytes: usize,
    pub index_in_page: usize,
}

#[derive(Clone, Debug)]
pub struct DesktopSessionView {
    pub composing: bool,
    pub next_word_active: bool,
    pub raw_pinyin: String,
    pub converted_prefix: String,
    pub preedit_display: String,
    pub total_candidates: usize,
    pub page_index: usize,
    pub total_pages: usize,
    pub selected_in_page: usize,
    pub has_prev_page: bool,
    pub has_next_page: bool,
    pub page_rows: Vec<DesktopCandidateRow>,
    pub chinese_mode: bool,
    pub full_width_mode: bool,
    pub chinese_punctuation: bool,
    pub traditional: bool,
}

/// Process-wide loaded runtime assets shared across input sessions in a single desktop host.
pub struct DesktopRuntimeEngine {
    pub generation_id_bytes: [u8; 32],
    pub lexicon: Option<Arc<Lexicon>>,
    pub abbreviation_lexicon: Option<Arc<Lexicon>>,
    pub personalization: Option<Arc<PersonalizationState>>,
    pub dialogue_memory: Mutex<RecentDialogueMemory>,
}

impl DesktopRuntimeEngine {
    /// Opens an unpacked `Engine` asset bundle directory (e.g. `Contents/Resources/Engine` in
    /// `MaNongIme.app`) plus optional `libonnxruntime.dylib` path and `<config_dir>/rules.lua`.
    pub fn open_bundle_dir(
        bundle_dir: &Path,
        ort_dylib_path: Option<&Path>,
        personalization: Option<Arc<PersonalizationState>>,
        config_dir: Option<&Path>,
    ) -> Result<Arc<Self>, String> {
        let model_dir = bundle_dir.join("model-runtime");
        let eng_tokens = model_dir.join("cnime-english-tokens.tsv");
        let eng_assoc = model_dir.join("cnime-english-token-associations.tsv");
        if eng_tokens.is_file() && eng_assoc.is_file() {
            mixed_english::initialize_from_paths(&eng_tokens, &eng_assoc)
                .map_err(|e| format!("failed to load mixed english assets: {e}"))?;
        }
        let ascii_adj = model_dir.join("cnime-ascii-adjacency.tsv");
        if ascii_adj.is_file() {
            ascii_adjacency::initialize_from_path(&ascii_adj)
                .map_err(|e| format!("failed to load ascii adjacency: {e}"))?;
        }
        let world_names_path = model_dir.join("cnime-world-names.bin");
        if world_names_path.is_file() {
            world_names::initialize_from_path(&world_names_path)
                .map_err(|e| format!("failed to load world names: {e}"))?;
        }

        let lattice_lm_path = model_dir.join("lattice-lm.bin");
        if lattice_lm_path.is_file() && LATTICE_LM.get().is_none() {
            let lm = Arc::new(
                ime_lexicon::hybrid_lm::HybridLanguageModel::open(&lattice_lm_path)
                    .map_err(|e| format!("failed to open lattice-lm.bin: {e}"))?,
            );
            let _ = LATTICE_LM.set(lm);
        }

        #[cfg(feature = "neural-ort")]
        {
            let neural_model = model_dir.join("primary-neural.onnx");
            let neural_vocab = model_dir.join("primary-neural-vocab.json");
            let env_ort = std::env::var_os("ORT_DYLIB_PATH").map(std::path::PathBuf::from);
            let fw_ort = bundle_dir
                .parent()
                .map(|p| p.join("Frameworks").join("libonnxruntime.dylib"));
            let local_ort = bundle_dir.join("libonnxruntime.dylib");
            let resolved_dylib = ort_dylib_path
                .map(Path::to_path_buf)
                .filter(|p| p.is_file())
                .or_else(|| env_ort.filter(|p| p.is_file()))
                .or_else(|| fw_ort.filter(|p| p.is_file()))
                .or_else(|| local_ort.is_file().then_some(local_ort));
            if let Some(dylib) = resolved_dylib
                && neural_model.is_file()
                && neural_vocab.is_file()
                && PRIMARY_NEURAL.get().is_none()
            {
                match ime_model_ort::NeuralLanguageModel::load(
                    &dylib,
                    &neural_model,
                    &neural_vocab,
                    1,
                ) {
                    Ok(model) => {
                        if PRIMARY_NEURAL.set(Mutex::new(model)).is_ok() {
                            PRIMARY_NEURAL_FORCED.store(false, std::sync::atomic::Ordering::Relaxed);
                            spawn_primary_neural_benchmark();
                        }
                    }
                    Err(err) => {
                        eprintln!(
                            "primary_neural_error=failed to load {} (falling back to lattice-lm): {err}",
                            dylib.display()
                        );
                    }
                }
            }
        }
        #[cfg(not(feature = "neural-ort"))]
        let _ = ort_dylib_path;

        let system_lex_path = bundle_dir.join("system.lexicon");
        let mut lexicon = if system_lex_path.is_file() {
            let mut lex = Lexicon::open(&system_lex_path)
                .map_err(|e| format!("failed to open system.lexicon: {e}"))?;
            let rule = standalone_characters::DEFAULT_STANDALONE_TERMS;
            let reach = standalone_characters::STANDALONE_REACH;
            let characters = standalone_characters::characters(&rule);
            lex.set_standalone_extension(Some(ime_lexicon::StandaloneExtension {
                characters,
                reach,
                edges: rule.edges,
                results: rule.results,
            }));
            if let Some(lm) = LATTICE_LM.get() {
                lex.set_word_transition_model(
                    Arc::clone(lm) as Arc<dyn ime_lexicon::WordTransitionModel>
                );
            }
            Some(Arc::new(lex))
        } else {
            None
        };
        let _ = &mut lexicon;

        let abbr_path = bundle_dir.join("abbreviation.lexicon");
        let abbreviation_lexicon = if abbr_path.is_file() {
            Some(Arc::new(
                Lexicon::open(&abbr_path)
                    .map_err(|e| format!("failed to open abbreviation.lexicon: {e}"))?,
            ))
        } else {
            None
        };

        if let Some(dir) = config_dir
            && let Some(ext) = HostLuaExtension::load_if_present(dir)
        {
            *HOST_LUA_EXTENSION
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ext);
        }

        let mut gen_bytes = [0_u8; 32];
        let gen_file = bundle_dir.join("engine-generation.id");
        if gen_file.is_file()
            && let Ok(text) = std::fs::read_to_string(&gen_file)
        {
            let trimmed = text.trim();
            if trimmed.len() == 64 {
                for (i, byte) in gen_bytes.iter_mut().enumerate() {
                    if let Ok(v) = u8::from_str_radix(&trimmed[i * 2..i * 2 + 2], 16) {
                        *byte = v;
                    }
                }
            }
        } else {
            gen_bytes[..16].copy_from_slice(b"CNIME-MAC-BUNDLE");
        }

        Ok(Arc::new(Self {
            generation_id_bytes: gen_bytes,
            lexicon,
            abbreviation_lexicon,
            personalization,
            dialogue_memory: Mutex::new(RecentDialogueMemory::default()),
        }))
    }

    pub fn new_for_tests(
        lexicon: Option<Arc<Lexicon>>,
        abbreviation_lexicon: Option<Arc<Lexicon>>,
        personalization: Option<Arc<PersonalizationState>>,
    ) -> Arc<Self> {
        #[cfg(any(test, feature = "test-fixtures"))]
        {
            mixed_english::initialize_test_fixture();
            ascii_adjacency::initialize_test_fixture();
            world_names::initialize_test_fixture();
        }
        Arc::new(Self {
            generation_id_bytes: [7_u8; 32],
            lexicon,
            abbreviation_lexicon,
            personalization,
            dialogue_memory: Mutex::new(RecentDialogueMemory::default()),
        })
    }
}

/// Stateful per-client desktop input session driven directly in-process (macOS IMK / tests).
pub struct DesktopInputSession {
    engine: Arc<DesktopRuntimeEngine>,
    session_nonce: u64,
    context_id: u64,
    context_epoch: u64,
    context_revision: u64,
    composition_generation: u64,
    request_sequence: u64,
    decoder: IncrementalDecoder,
    context_sessions: ContextSessionStore,
    raw_pinyin: String,
    converted_prefix: String,
    trailing_ascii: String,
    remaining_bytes_consumed_stack: Vec<(String, String, String)>,
    candidates: Vec<DecodeCandidatePayload>,
    decode_resolution: DecodeResolutionKind,
    decode_correction: DecodeCorrectionKind,
    decode_correction_start: u16,
    decode_correction_end: u16,
    decode_corrected_syllable: String,
    decode_consumed_input_bytes: u16,
    selected_index: usize,
    page_index: usize,
    next_word_suggestions: Vec<(u64, String)>,
    chinese_mode: bool,
    full_width_mode: bool,
    chinese_punctuation: bool,
    traditional: bool,
    config: Configuration,
    shift_tracker: ShiftTapTracker,
    last_committed_digit: bool,
    quote_double_open: bool,
    quote_single_open: bool,
    left_context: String,
    document_right_context: String,
    active_bundle_id: String,
    saved_mode_before_terminal: Option<bool>,
    previous_committed_word: String,
    last_committed_char_count: usize,
    last_committed_was_chinese: bool,
}

impl DesktopInputSession {
    pub fn new(engine: Arc<DesktopRuntimeEngine>, config: Configuration) -> Self {
        let now_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1);
        let chinese_mode = config.chinese_mode;
        let chinese_punctuation = config.full_width_punctuation;
        let traditional = config.traditional;
        Self {
            engine,
            session_nonce: (now_nanos ^ 0xA5A5_5A5A_1234_5678).max(1),
            context_id: 1,
            context_epoch: 1,
            context_revision: 0,
            composition_generation: 1,
            request_sequence: 1,
            decoder: IncrementalDecoder::default(),
            context_sessions: ContextSessionStore::default(),
            raw_pinyin: String::new(),
            converted_prefix: String::new(),
            trailing_ascii: String::new(),
            remaining_bytes_consumed_stack: Vec::new(),
            candidates: Vec::new(),
            decode_resolution: DecodeResolutionKind::None,
            decode_correction: DecodeCorrectionKind::None,
            decode_correction_start: 0,
            decode_correction_end: 0,
            decode_corrected_syllable: String::new(),
            decode_consumed_input_bytes: 0,
            selected_index: 0,
            page_index: 0,
            next_word_suggestions: Vec::new(),
            chinese_mode,
            full_width_mode: false,
            chinese_punctuation,
            traditional,
            config,
            shift_tracker: ShiftTapTracker::default(),
            last_committed_digit: false,
            quote_double_open: false,
            quote_single_open: false,
            left_context: String::new(),
            document_right_context: String::new(),
            active_bundle_id: String::new(),
            saved_mode_before_terminal: None,
            previous_committed_word: String::new(),
            last_committed_char_count: 0,
            last_committed_was_chinese: false,
        }
    }

    pub fn apply_preferences(&mut self, config: Configuration) {
        self.traditional = config.traditional;
        self.chinese_punctuation = config.full_width_punctuation;
        if config.chinese_mode != self.config.chinese_mode {
            self.chinese_mode = config.chinese_mode;
        }
        self.config = config;
        self.clamp_selection();
    }

    pub fn set_chinese_mode(&mut self, enabled: bool) {
        if self.chinese_mode != enabled {
            self.chinese_mode = enabled;
            self.cancel_composition();
        }
    }

    pub fn set_full_width_mode(&mut self, enabled: bool) {
        self.full_width_mode = enabled;
    }

    pub fn set_chinese_punctuation(&mut self, enabled: bool) {
        self.chinese_punctuation = enabled;
    }

    pub fn set_traditional(&mut self, enabled: bool) {
        self.traditional = enabled;
    }

    pub fn cancel_shift_tap(&mut self) {
        self.shift_tracker.cancel();
    }

    pub fn active_bundle_id(&self) -> &str {
        &self.active_bundle_id
    }

    pub fn set_app_mode(&mut self, bundle_id: &str, chinese: bool) {
        let trimmed = bundle_id.trim();
        if trimmed.is_empty() || trimmed.len() > 256 || trimmed.chars().any(char::is_control) {
            return;
        }
        if !self.config.preferences.app_modes.contains_key(trimmed)
            && self.config.preferences.app_modes.len() >= 256
            && let Some(evict) = self.config.preferences.app_modes.keys().next().cloned()
        {
            self.config.preferences.app_modes.remove(&evict);
        }
        self.config
            .preferences
            .app_modes
            .insert(trimmed.to_owned(), chinese);
    }

    /// Switches focus to `bundle_id`: handles terminal auto-English mode and remembered app modes.
    pub fn activate_app(&mut self, bundle_id: &str) -> bool {
        let prev_bundle = std::mem::replace(&mut self.active_bundle_id, bundle_id.to_owned());
        if prev_bundle == bundle_id {
            return false;
        }
        self.context_id = self.context_id.saturating_add(1).max(1);
        self.context_epoch = self.context_epoch.saturating_add(1).max(1);
        self.cancel_composition();

        let before = self.chinese_mode;
        let is_terminal = is_terminal_bundle_id(bundle_id);
        let was_terminal = !prev_bundle.is_empty() && is_terminal_bundle_id(&prev_bundle);

        if is_terminal {
            if let Some(&explicit) = self.config.preferences.app_modes.get(bundle_id) {
                self.chinese_mode = explicit;
            } else {
                if self.saved_mode_before_terminal.is_none() {
                    self.saved_mode_before_terminal = Some(self.chinese_mode);
                }
                self.chinese_mode = false;
            }
        } else {
            if was_terminal && let Some(saved) = self.saved_mode_before_terminal.take() {
                self.chinese_mode = saved;
            }
            if self.config.preferences.general.remember_app_mode
                && let Some(&remembered) = self.config.preferences.app_modes.get(bundle_id)
            {
                self.chinese_mode = remembered;
            }
        }
        self.chinese_mode != before
    }

    pub fn update_context(&mut self, left_context: &str, right_context: &str) {
        self.left_context = tail_chars(
            &ime_script_convert::model_context(left_context),
            MAX_CONTEXT_SNAPSHOT_CHARS,
        );
        self.document_right_context =
            head_chars(right_context, MAX_DECODE_DOCUMENT_RIGHT_CONTEXT_CHARS);
        self.last_committed_digit = self
            .left_context
            .chars()
            .last()
            .is_some_and(|c| c.is_ascii_digit());

        self.context_revision = self.context_revision.saturating_add(1);
        let payload = ContextSnapshotPayload {
            context_epoch: self.context_epoch,
            revision: self.context_revision,
            source: ContextSnapshotSource::DocumentSnapshot,
            text: self.left_context.clone(),
        };
        if let Ok(encoded) = payload.encode()
            && let Ok(frame) = Frame::new_with_minor(
                PROTOCOL_MINOR,
                MessageKind::ContextSnapshotUpdate,
                encoded,
                self.session_nonce,
                self.next_request_id(),
                self.context_id,
                self.composition_generation,
            )
        {
            let _ = process_context_snapshot_update(
                &frame,
                &mut self.context_sessions,
                Some(&self.engine.dialogue_memory),
            );
        }
    }

    /// Processes modifier-only `flagsChanged` events for the 300ms Shift-tap English toggle.
    pub fn on_shift_flags(
        &mut self,
        shift_down: bool,
        other_modifiers_down: bool,
        side: ShiftSide,
        now: Instant,
    ) -> DesktopKeyOutcome {
        let enabled = self.config.shift_toggle
            && self.config.preferences.general.shift_side_allowed(side);
        if other_modifiers_down {
            self.shift_tracker.cancel();
            return DesktopKeyOutcome::default();
        }
        if shift_down {
            let stroke = ShiftStroke {
                repeat: false,
                scan: match side {
                    ShiftSide::Left => 56,
                    ShiftSide::Right => 60,
                    ShiftSide::Any => 0,
                },
                at: now,
                held: HeldKeys::default(),
            };
            self.shift_tracker
                .observe_key_down(true, Modifiers::default(), enabled, || stroke);
            DesktopKeyOutcome::default()
        } else {
            let release = self.shift_tracker.complete_key_up(true, enabled, || ShiftStroke {
                repeat: false,
                scan: match side {
                    ShiftSide::Left => 56,
                    ShiftSide::Right => 60,
                    ShiftSide::Any => 0,
                },
                at: now,
                held: HeldKeys::default(),
            });
            if matches!(release, ShiftRelease::Tap(_)) {
                let mut outcome = if self.is_composing() {
                    if !self.config.preferences.general.shift_raw && !self.candidates.is_empty() {
                        let out = self.commit_candidate_at(self.selected_index);
                        if self.is_composing() {
                            let converted = self.raw_composition_text();
                            self.clear_composition_state();
                            DesktopKeyOutcome {
                                handled: true,
                                commit_text: Some(converted),
                                preedit_text: None,
                                show_candidates: false,
                                chinese_mode_toggled: true,
                                status_changed: false,
                                committed_units: out.committed_units.max(1),
                            }
                        } else {
                            out
                        }
                    } else {
                        let raw = self.raw_composition_text();
                        self.clear_composition_state();
                        self.note_committed_ascii(&raw);
                        DesktopKeyOutcome {
                            handled: true,
                            commit_text: Some(raw),
                            preedit_text: None,
                            show_candidates: false,
                            chinese_mode_toggled: true,
                            status_changed: false,
                            committed_units: 1,
                        }
                    }
                } else {
                    DesktopKeyOutcome::default()
                };
                self.chinese_mode = !self.chinese_mode;
                self.next_word_suggestions.clear();
                outcome.chinese_mode_toggled = true;
                outcome.status_changed = false;
                return outcome;
            }
            DesktopKeyOutcome::default()
        }
    }

    pub fn handle_key(&mut self, event: DesktopKeyEvent) -> DesktopKeyOutcome {
        // Standard IME mode shortcuts (handled both at idle and while composing).
        if event.control && !event.command && !event.option && !event.shift
            && matches!(event.key, DesktopKey::Char('.'))
        {
            self.shift_tracker.cancel();
            self.chinese_punctuation = !self.chinese_punctuation;
            return self.mode_toggle_outcome();
        }
        if event.control && event.shift && !event.command && !event.option
            && matches!(event.key, DesktopKey::Char('f' | 'F'))
        {
            self.shift_tracker.cancel();
            self.traditional = !self.traditional;
            return self.mode_toggle_outcome();
        }
        if event.shift && !event.control && !event.option && !event.command
            && matches!(event.key, DesktopKey::Space)
        {
            self.shift_tracker.cancel();
            self.full_width_mode = !self.full_width_mode;
            return self.mode_toggle_outcome();
        }
        if event.control || event.option || event.command {
            self.shift_tracker.cancel();
            self.next_word_suggestions.clear();
            self.previous_committed_word.clear();
            return DesktopKeyOutcome::default();
        }
        // Any non-Shift keydown interrupts a pending Shift-tap.
        self.shift_tracker.selection_changed();

        if !self.chinese_mode {
            return self.handle_english_mode_key(event);
        }

        if self.is_composing() {
            return self.handle_composing_key(event);
        }

        // Next-word predictions active: main-row digits 1..=N commit directly; Escape consumes; anything else clears.
        if !self.next_word_suggestions.is_empty() {
            if matches!(event.key, DesktopKey::Escape) {
                self.next_word_suggestions.clear();
                self.previous_committed_word.clear();
                return DesktopKeyOutcome {
                    handled: true,
                    ..Default::default()
                };
            }
            if let DesktopKey::Char(ch @ '1'..='9') = event.key
                && !event.shift
            {
                let idx = (ch as usize) - ('1' as usize);
                if let Some((_id, text)) = self.next_word_suggestions.get(idx).cloned() {
                    self.next_word_suggestions.clear();
                    return self.finalize_direct_commit(text, true);
                }
            }
            self.next_word_suggestions.clear();
            if !matches!(event.key, DesktopKey::Char(ch) if ch.is_ascii_lowercase() && !event.shift) {
                self.previous_committed_word.clear();
            }
        }

        match event.key {
            DesktopKey::Char(ch) if ch.is_ascii_lowercase() && !event.shift => {
                self.raw_pinyin.push(ch);
                self.redecode();
                let view = self.view_state();
                DesktopKeyOutcome {
                    handled: true,
                    preedit_text: Some(view.preedit_display),
                    show_candidates: !self.candidates.is_empty() || !self.raw_pinyin.is_empty(),
                    ..Default::default()
                }
            }
            DesktopKey::Char(ch) if event.shift && ch.is_ascii_alphabetic() => {
                let ch = ch.to_ascii_uppercase();
                let out = if self.full_width_mode {
                    to_full_width(ch).to_string()
                } else {
                    ch.to_string()
                };
                self.note_committed_ascii(&out);
                DesktopKeyOutcome {
                    handled: true,
                    commit_text: Some(out),
                    committed_units: 1,
                    ..Default::default()
                }
            }
            DesktopKey::Char(ch) => self.handle_idle_char(ch),
            DesktopKey::KeypadChar(ch) => {
                if ch.is_ascii_digit() {
                    self.last_committed_digit = true;
                    self.push_left_context_char(ch);
                    if self.full_width_mode {
                        return DesktopKeyOutcome {
                            handled: true,
                            commit_text: Some(to_full_width(ch).to_string()),
                            ..Default::default()
                        };
                    }
                    return DesktopKeyOutcome::default();
                }
                self.last_committed_digit = false;
                self.push_left_context_char(ch);
                if self.full_width_mode && ch.is_ascii() {
                    DesktopKeyOutcome {
                        handled: true,
                        commit_text: Some(to_full_width(ch).to_string()),
                        ..Default::default()
                    }
                } else {
                    DesktopKeyOutcome::default()
                }
            }
            DesktopKey::Space => {
                let text = if self.full_width_mode { "\u{3000}" } else { " " };
                self.last_committed_digit = false;
                if self.full_width_mode {
                    DesktopKeyOutcome {
                        handled: true,
                        commit_text: Some(text.to_owned()),
                        ..Default::default()
                    }
                } else {
                    DesktopKeyOutcome::default()
                }
            }
            DesktopKey::Backspace => {
                if self.last_committed_char_count > 0 {
                    self.last_committed_char_count = self.last_committed_char_count.saturating_sub(1);
                }
                DesktopKeyOutcome::default()
            }
            _ => DesktopKeyOutcome::default(),
        }
    }

    pub fn select_candidate_at_page_index(&mut self, index_in_page: usize) -> DesktopKeyOutcome {
        if self.candidates.is_empty() && !self.next_word_suggestions.is_empty() {
            if let Some((_id, text)) = self.next_word_suggestions.get(index_in_page).cloned() {
                self.next_word_suggestions.clear();
                return self.finalize_direct_commit(text, true);
            }
            return DesktopKeyOutcome::default();
        }
        let abs_index = self
            .page_index
            .saturating_mul(self.page_size())
            .saturating_add(index_in_page);
        if abs_index >= self.candidates.len() {
            return DesktopKeyOutcome::default();
        }
        self.commit_candidate_at(abs_index)
    }

    pub fn turn_page(&mut self, delta: isize) -> bool {
        let page_size = self.page_size();
        let total_pages = self.candidates.len().div_ceil(page_size).max(1);
        let new_page = if delta < 0 {
            self.page_index.saturating_sub(delta.unsigned_abs())
        } else {
            self.page_index
                .saturating_add(delta as usize)
                .min(total_pages.saturating_sub(1))
        };
        if new_page == self.page_index {
            return false;
        }
        self.page_index = new_page;
        self.selected_index = new_page * page_size;
        true
    }

    pub fn cancel_composition(&mut self) {
        self.clear_composition_state();
        self.next_word_suggestions.clear();
    }

    pub fn view_state(&self) -> DesktopSessionView {
        let page_size = self.page_size();
        let total = self.candidates.len();
        if total == 0 && !self.next_word_suggestions.is_empty() {
            let page_rows = self
                .next_word_suggestions
                .iter()
                .take(page_size)
                .enumerate()
                .map(|(i, (id, text))| DesktopCandidateRow {
                    stable_id: *id,
                    display_text: ime_script_convert::display(text, self.traditional),
                    raw_text: text.clone(),
                    annotation: None,
                    consumed_input_bytes: 0,
                    index_in_page: i,
                })
                .collect::<Vec<_>>();
            return DesktopSessionView {
                composing: false,
                next_word_active: !page_rows.is_empty(),
                raw_pinyin: String::new(),
                converted_prefix: String::new(),
                preedit_display: String::new(),
                total_candidates: page_rows.len(),
                page_index: 0,
                total_pages: 1,
                selected_in_page: 0,
                has_prev_page: false,
                has_next_page: false,
                page_rows,
                chinese_mode: self.chinese_mode,
                full_width_mode: self.full_width_mode,
                chinese_punctuation: self.chinese_punctuation,
                traditional: self.traditional,
            };
        }

        let total_pages = total.div_ceil(page_size).max(1);
        let page_index = self.page_index.min(total_pages.saturating_sub(1));
        let start = page_index * page_size;
        let end = (start + page_size).min(total);
        let page_rows = self.candidates[start..end]
            .iter()
            .enumerate()
            .map(|(i, cand)| DesktopCandidateRow {
                stable_id: cand.stable_id,
                display_text: ime_script_convert::candidate_text(
                    &self.converted_prefix,
                    &cand.text,
                    false,
                    self.traditional,
                ),
                raw_text: cand.text.clone(),
                annotation: self.candidate_annotation(cand),
                consumed_input_bytes: cand.consumed_input_bytes as usize,
                index_in_page: i,
            })
            .collect();

        let preedit_display = self.raw_composition_text();

        DesktopSessionView {
            composing: self.is_composing(),
            next_word_active: false,
            raw_pinyin: self.raw_pinyin.clone(),
            converted_prefix: ime_script_convert::display(
                &self.converted_prefix,
                self.traditional,
            ),
            preedit_display,
            total_candidates: total,
            page_index,
            total_pages,
            selected_in_page: self.selected_index.saturating_sub(start).min(page_size - 1),
            has_prev_page: page_index > 0,
            has_next_page: page_index + 1 < total_pages,
            page_rows,
            chinese_mode: self.chinese_mode,
            full_width_mode: self.full_width_mode,
            chinese_punctuation: self.chinese_punctuation,
            traditional: self.traditional,
        }
    }

    pub const fn is_composing(&self) -> bool {
        !self.raw_pinyin.is_empty()
            || !self.converted_prefix.is_empty()
            || !self.trailing_ascii.is_empty()
    }

    fn page_size(&self) -> usize {
        usize::from(self.config.preferences.appearance.page_size).clamp(3, 9)
    }

    fn handle_english_mode_key(&mut self, event: DesktopKeyEvent) -> DesktopKeyOutcome {
        if self.full_width_mode {
            match event.key {
                DesktopKey::Char(ch) | DesktopKey::KeypadChar(ch) if ch.is_ascii() => {
                    let s = to_full_width(ch).to_string();
                    self.last_committed_digit = ch.is_ascii_digit();
                    return DesktopKeyOutcome {
                        handled: true,
                        commit_text: Some(s),
                        ..Default::default()
                    };
                }
                DesktopKey::Space => {
                    self.last_committed_digit = false;
                    return DesktopKeyOutcome {
                        handled: true,
                        commit_text: Some("\u{3000}".to_owned()),
                        ..Default::default()
                    };
                }
                _ => {}
            }
        }
        DesktopKeyOutcome::default()
    }

    fn handle_idle_char(&mut self, ch: char) -> DesktopKeyOutcome {
        if ch.is_ascii_digit() {
            let out = if self.full_width_mode {
                to_full_width(ch).to_string()
            } else {
                ch.to_string()
            };
            self.last_committed_digit = true;
            self.push_left_context_char(ch);
            if self.full_width_mode {
                return DesktopKeyOutcome {
                    handled: true,
                    commit_text: Some(out),
                    ..Default::default()
                };
            }
            return DesktopKeyOutcome::default();
        }

        if self.chinese_punctuation && !ch.is_ascii_alphanumeric() {
            // Preserve ASCII '.', ':', '/' immediately following a digit (e.g. "3.14", "12:30", "1/2").
            if self.last_committed_digit && matches!(ch, '.' | ':' | '/') {
                self.last_committed_digit = false;
                self.push_left_context_char(ch);
                return DesktopKeyOutcome {
                    handled: true,
                    commit_text: Some(ch.to_string()),
                    ..Default::default()
                };
            }
            if let Some(punct) = self.map_chinese_punctuation(ch) {
                self.last_committed_digit = false;
                self.push_left_context_str(punct);
                return DesktopKeyOutcome {
                    handled: true,
                    commit_text: Some(punct.to_owned()),
                    committed_units: 1,
                    ..Default::default()
                };
            }
        }

        if self.full_width_mode && ch.is_ascii() {
            self.last_committed_digit = false;
            let s = to_full_width(ch).to_string();
            return DesktopKeyOutcome {
                handled: true,
                commit_text: Some(s),
                ..Default::default()
            };
        }

        self.last_committed_digit = false;
        DesktopKeyOutcome::default()
    }

    fn handle_composing_key(&mut self, event: DesktopKeyEvent) -> DesktopKeyOutcome {
        match event.key {
            DesktopKey::Char(ch) if ch.is_ascii_lowercase() && !event.shift => {
                if !self.trailing_ascii.is_empty() {
                    let chosen = self
                        .candidates
                        .get(self.selected_index)
                        .filter(|cand| (cand.consumed_input_bytes as usize) >= self.raw_pinyin.len())
                        .map(|cand| cand.text.as_str())
                        .unwrap_or(self.raw_pinyin.as_str());
                    let next_chars = self.converted_prefix.chars().count()
                        + chosen.chars().count()
                        + self.trailing_ascii.len();
                    if next_chars > MAX_DECODE_PREFIX_CHARS {
                        return DesktopKeyOutcome {
                            handled: true,
                            preedit_text: Some(self.view_state().preedit_display),
                            show_candidates: !self.candidates.is_empty() || self.is_composing(),
                            ..Default::default()
                        };
                    }
                    let chosen_owned = chosen.to_owned();
                    self.remaining_bytes_consumed_stack.push((
                        self.converted_prefix.clone(),
                        self.raw_pinyin.clone(),
                        self.trailing_ascii.clone(),
                    ));
                    self.converted_prefix.push_str(&chosen_owned);
                    self.converted_prefix.push_str(&self.trailing_ascii);
                    self.raw_pinyin.clear();
                    self.trailing_ascii.clear();
                }
                if self.raw_pinyin.len() < MAX_DECODE_PINYIN_BYTES {
                    self.raw_pinyin.push(ch);
                    self.redecode();
                }
                let view = self.view_state();
                DesktopKeyOutcome {
                    handled: true,
                    preedit_text: Some(view.preedit_display),
                    show_candidates: !self.candidates.is_empty() || self.is_composing(),
                    ..Default::default()
                }
            }
            DesktopKey::Char('\'')
                if !event.shift && !self.raw_pinyin.is_empty() && self.trailing_ascii.is_empty() =>
            {
                if !self.raw_pinyin.ends_with('\'') && self.raw_pinyin.len() < MAX_DECODE_PINYIN_BYTES
                {
                    self.raw_pinyin.push('\'');
                    self.redecode();
                }
                DesktopKeyOutcome {
                    handled: true,
                    preedit_text: Some(self.view_state().preedit_display),
                    show_candidates: true,
                    ..Default::default()
                }
            }
            DesktopKey::Char(ch)
                if ch.is_ascii_uppercase() || (event.shift && ch.is_ascii_alphabetic()) =>
            {
                let inline_ch = ch.to_ascii_uppercase();
                if !self.raw_pinyin.is_empty() {
                    if self.trailing_ascii.len() < MAX_DECODE_RIGHT_CONTEXT_BYTES {
                        self.trailing_ascii.push(inline_ch);
                        self.redecode();
                    }
                } else if self.converted_prefix.chars().count() < MAX_DECODE_PREFIX_CHARS {
                    self.converted_prefix.push(inline_ch);
                }
                DesktopKeyOutcome {
                    handled: true,
                    preedit_text: Some(self.view_state().preedit_display),
                    show_candidates: !self.candidates.is_empty() || self.is_composing(),
                    ..Default::default()
                }
            }
            DesktopKey::KeypadChar(ch) if ch.is_ascii_digit() => {
                if !self.raw_pinyin.is_empty() {
                    if self.trailing_ascii.len() < MAX_DECODE_RIGHT_CONTEXT_BYTES {
                        self.trailing_ascii.push(ch);
                        self.redecode();
                    }
                } else if self.converted_prefix.chars().count() < MAX_DECODE_PREFIX_CHARS {
                    self.converted_prefix.push(ch);
                }
                DesktopKeyOutcome {
                    handled: true,
                    preedit_text: Some(self.view_state().preedit_display),
                    show_candidates: !self.candidates.is_empty() || self.is_composing(),
                    ..Default::default()
                }
            }
            DesktopKey::KeypadChar(ch) if !ch.is_control() => {
                let mut first = if !self.candidates.is_empty() {
                    self.commit_candidate_at(self.selected_index)
                } else {
                    let raw = self.raw_composition_text();
                    self.clear_composition_state();
                    self.finalize_direct_commit(raw, false)
                };
                if first.commit_text.is_some()
                    && self.raw_pinyin.is_empty()
                    && self.converted_prefix.is_empty()
                    && self.trailing_ascii.is_empty()
                {
                    let s = if self.full_width_mode && ch.is_ascii() {
                        to_full_width(ch).to_string()
                    } else {
                        ch.to_string()
                    };
                    if let Some(text) = first.commit_text.as_mut() {
                        text.push_str(&s);
                    }
                    self.push_left_context_str(&s);
                    first.committed_units = first.committed_units.saturating_add(1);
                }
                first
            }
            DesktopKey::Char(ch @ '1'..='9') if !event.shift => {
                let page_idx = (ch as usize) - ('1' as usize);
                if page_idx < self.page_size() {
                    let abs = self.page_index * self.page_size() + page_idx;
                    if abs < self.candidates.len() {
                        return self.commit_candidate_at(abs);
                    }
                }
                DesktopKeyOutcome {
                    handled: true,
                    preedit_text: Some(self.view_state().preedit_display),
                    show_candidates: !self.candidates.is_empty() || self.is_composing(),
                    ..Default::default()
                }
            }
            DesktopKey::Space => {
                if !self.candidates.is_empty() {
                    self.commit_candidate_at(self.selected_index)
                } else {
                    let raw = format!("{} ", self.raw_composition_text());
                    self.clear_composition_state();
                    DesktopKeyOutcome {
                        handled: true,
                        commit_text: Some(raw),
                        preedit_text: None,
                        show_candidates: false,
                        ..Default::default()
                    }
                }
            }
            DesktopKey::Return => {
                let raw = self.raw_composition_text();
                self.clear_composition_state();
                self.note_committed_ascii(&raw);
                DesktopKeyOutcome {
                    handled: true,
                    commit_text: Some(raw),
                    preedit_text: None,
                    show_candidates: false,
                    committed_units: 1,
                    ..Default::default()
                }
            }
            DesktopKey::Escape => {
                self.clear_composition_state();
                DesktopKeyOutcome {
                    handled: true,
                    preedit_text: None,
                    show_candidates: false,
                    ..Default::default()
                }
            }
            DesktopKey::Backspace => {
                if !self.trailing_ascii.is_empty() {
                    self.trailing_ascii.pop();
                } else if !self.raw_pinyin.is_empty() {
                    self.raw_pinyin.pop();
                    if self.raw_pinyin.is_empty()
                        && let Some((prev_prefix, prev_raw, prev_trailing)) =
                            self.remaining_bytes_consumed_stack.pop()
                    {
                        self.converted_prefix = prev_prefix;
                        self.raw_pinyin = prev_raw;
                        self.trailing_ascii = prev_trailing;
                    }
                } else if let Some((prev_prefix, prev_raw, prev_trailing)) =
                    self.remaining_bytes_consumed_stack.pop()
                {
                    self.converted_prefix = prev_prefix;
                    self.raw_pinyin = prev_raw;
                    self.trailing_ascii = prev_trailing;
                } else {
                    self.converted_prefix.pop();
                }

                if self.is_composing() {
                    self.redecode();
                    let view = self.view_state();
                    DesktopKeyOutcome {
                        handled: true,
                        preedit_text: Some(view.preedit_display),
                        show_candidates: !self.candidates.is_empty() || self.is_composing(),
                        ..Default::default()
                    }
                } else {
                    self.clear_composition_state();
                    DesktopKeyOutcome {
                        handled: true,
                        preedit_text: None,
                        show_candidates: false,
                        ..Default::default()
                    }
                }
            }
            DesktopKey::Char('-')
                if self
                    .config
                    .preferences
                    .general
                    .paging_kind_allowed(PagingKeyKind::MinusEquals) =>
            {
                self.turn_page(-1);
                DesktopKeyOutcome {
                    handled: true,
                    preedit_text: Some(self.view_state().preedit_display),
                    show_candidates: !self.candidates.is_empty(),
                    ..Default::default()
                }
            }
            DesktopKey::Char('=')
                if self
                    .config
                    .preferences
                    .general
                    .paging_kind_allowed(PagingKeyKind::MinusEquals) =>
            {
                self.turn_page(1);
                DesktopKeyOutcome {
                    handled: true,
                    preedit_text: Some(self.view_state().preedit_display),
                    show_candidates: !self.candidates.is_empty(),
                    ..Default::default()
                }
            }
            DesktopKey::PageUp
                if self
                    .config
                    .preferences
                    .general
                    .paging_kind_allowed(PagingKeyKind::PageUpDown) =>
            {
                self.turn_page(-1);
                DesktopKeyOutcome {
                    handled: true,
                    preedit_text: Some(self.view_state().preedit_display),
                    show_candidates: !self.candidates.is_empty(),
                    ..Default::default()
                }
            }
            DesktopKey::PageDown
                if self
                    .config
                    .preferences
                    .general
                    .paging_kind_allowed(PagingKeyKind::PageUpDown) =>
            {
                self.turn_page(1);
                DesktopKeyOutcome {
                    handled: true,
                    preedit_text: Some(self.view_state().preedit_display),
                    show_candidates: !self.candidates.is_empty(),
                    ..Default::default()
                }
            }
            DesktopKey::Up | DesktopKey::Left => {
                if self.selected_index > 0 {
                    self.selected_index -= 1;
                    self.page_index = self.selected_index / self.page_size();
                }
                DesktopKeyOutcome {
                    handled: true,
                    preedit_text: Some(self.view_state().preedit_display),
                    show_candidates: !self.candidates.is_empty(),
                    ..Default::default()
                }
            }
            DesktopKey::Down | DesktopKey::Right | DesktopKey::Tab => {
                if self.selected_index + 1 < self.candidates.len() {
                    self.selected_index += 1;
                    self.page_index = self.selected_index / self.page_size();
                }
                DesktopKeyOutcome {
                    handled: true,
                    preedit_text: Some(self.view_state().preedit_display),
                    show_candidates: !self.candidates.is_empty(),
                    ..Default::default()
                }
            }
            // Committing punctuation while composing commits top-1 + maps/appends the punctuation!
            DesktopKey::Char(ch) if !ch.is_ascii_alphanumeric() && !ch.is_control() => {
                let mut first = if !self.candidates.is_empty() {
                    self.commit_candidate_at(self.selected_index)
                } else {
                    let raw = self.raw_composition_text();
                    self.clear_composition_state();
                    self.finalize_direct_commit(raw, false)
                };
                if first.commit_text.is_some()
                    && self.raw_pinyin.is_empty()
                    && self.converted_prefix.is_empty()
                    && self.trailing_ascii.is_empty()
                {
                    if self.chinese_punctuation {
                        if let Some(punct) = self.map_chinese_punctuation(ch) {
                            if let Some(text) = first.commit_text.as_mut() {
                                text.push_str(punct);
                            }
                            self.push_left_context_str(punct);
                            first.committed_units = first.committed_units.saturating_add(1);
                        } else {
                            let s = if self.full_width_mode && ch.is_ascii() {
                                to_full_width(ch).to_string()
                            } else {
                                ch.to_string()
                            };
                            if let Some(text) = first.commit_text.as_mut() {
                                text.push_str(&s);
                            }
                            self.push_left_context_str(&s);
                            first.committed_units = first.committed_units.saturating_add(1);
                        }
                    } else {
                        let s = if self.full_width_mode && ch.is_ascii() {
                            to_full_width(ch).to_string()
                        } else {
                            ch.to_string()
                        };
                        if let Some(text) = first.commit_text.as_mut() {
                            text.push_str(&s);
                        }
                        self.push_left_context_str(&s);
                        first.committed_units = first.committed_units.saturating_add(1);
                    }
                }
                first
            }
            _ => DesktopKeyOutcome {
                handled: true,
                preedit_text: Some(self.view_state().preedit_display),
                show_candidates: !self.candidates.is_empty(),
                ..Default::default()
            },
        }
    }

    fn commit_candidate_at(&mut self, abs_index: usize) -> DesktopKeyOutcome {
        let Some(cand) = self.candidates.get(abs_index).cloned() else {
            return DesktopKeyOutcome::default();
        };
        let consumed = (cand.consumed_input_bytes as usize).min(self.raw_pinyin.len());
        let remaining = if consumed > 0 && consumed < self.raw_pinyin.len() {
            self.raw_pinyin[consumed..].trim_start_matches('\'').to_owned()
        } else {
            String::new()
        };

        if !remaining.is_empty() {
            self.remaining_bytes_consumed_stack.push((
                self.converted_prefix.clone(),
                self.raw_pinyin.clone(),
                self.trailing_ascii.clone(),
            ));
            self.converted_prefix.push_str(&cand.text);
            self.raw_pinyin = remaining;
            self.record_feedback_step(cand.stable_id);
            self.redecode();
            let view = self.view_state();
            return DesktopKeyOutcome {
                handled: true,
                preedit_text: Some(view.preedit_display),
                show_candidates: !self.candidates.is_empty() || self.is_composing(),
                ..Default::default()
            };
        }

        let had_trailing = !self.trailing_ascii.is_empty();
        let simplified_full = format!(
            "{}{}{}",
            self.converted_prefix, cand.text, self.trailing_ascii
        );
        self.record_feedback_step(cand.stable_id);
        self.clear_composition_state();
        self.finalize_direct_commit(simplified_full, !had_trailing)
    }

    fn finalize_direct_commit(
        &mut self,
        simplified_text: String,
        chinese_commit: bool,
    ) -> DesktopKeyOutcome {
        let converted = ime_script_convert::display(&simplified_text, self.traditional);
        let units = count_output_units(&converted);
        self.push_left_context_str(&simplified_text);
        if chinese_commit {
            self.refresh_next_word_predictions(&simplified_text);
            self.previous_committed_word = simplified_text;
        } else {
            self.previous_committed_word.clear();
            self.next_word_suggestions.clear();
        }
        self.last_committed_digit = converted.chars().last().is_some_and(|c| c.is_ascii_digit());
        self.last_committed_char_count = converted.chars().count();
        self.last_committed_was_chinese = chinese_commit;

        DesktopKeyOutcome {
            handled: true,
            commit_text: Some(converted),
            preedit_text: None,
            show_candidates: false,
            committed_units: units,
            ..Default::default()
        }
    }

    fn refresh_next_word_predictions(&mut self, committed_word: &str) {
        self.next_word_suggestions.clear();
        if !self.config.preferences.general.next_word_prediction {
            return;
        }
        let req = NextWordRequestPayload {
            context_epoch: self.context_epoch,
            pool_revision: 1,
            deadline_ms: 40,
            max_candidates: self.page_size().min(16) as u8,
            flags: NEXT_WORD_FLAG_RECORD_PAIR,
            prev2: self.previous_committed_word.clone(),
            prev1: committed_word.to_owned(),
            left_context: self.left_context.clone(),
            candidates: Vec::new(),
        };
        let resp = crate::pipeline::compute_next_word_response(
            &req,
            self.engine.personalization.as_deref(),
        );
        self.next_word_suggestions = resp
            .entries
            .into_iter()
            .map(|e| (e.stable_id, e.text))
            .collect();
    }

    fn record_feedback_step(&mut self, stable_id: u64) {
        self.composition_generation = self.composition_generation.saturating_add(1);
        if stable_id == 0 {
            return;
        }
        let req_id = self.next_request_id();
        let Some(personalization) = self.engine.personalization.as_deref() else {
            return;
        };
        let encoded = match (CandidateFeedbackRequestPayload { stable_id }).encode() {
            Ok(bytes) => bytes,
            Err(_) => return,
        };
        if let Ok(frame) = Frame::new_with_minor(
            PROTOCOL_MINOR,
            MessageKind::CandidateFeedbackRequest,
            encoded.to_vec(),
            self.session_nonce,
            req_id,
            self.context_id,
            self.composition_generation,
        ) {
            let _ = process_candidate_feedback_request(
                &frame,
                self.session_nonce,
                PROTOCOL_MINOR,
                personalization,
            );
        }
    }

    fn redecode(&mut self) {
        self.candidates.clear();
        self.decode_resolution = DecodeResolutionKind::None;
        self.decode_correction = DecodeCorrectionKind::None;
        self.decode_correction_start = 0;
        self.decode_correction_end = 0;
        self.decode_corrected_syllable.clear();
        self.decode_consumed_input_bytes = 0;
        self.selected_index = 0;
        self.page_index = 0;

        if self.raw_pinyin.is_empty() {
            return;
        }
        self.composition_generation = self.composition_generation.saturating_add(1);
        let request = DecodeRequestPayload {
            context_epoch: self.context_epoch,
            deadline_ms: MAX_DECODE_DEADLINE_MS,
            max_candidates: MAX_DECODE_CANDIDATES as u8,
            raw_pinyin: self.raw_pinyin.clone(),
            left_context: tail_chars(&self.left_context, MAX_DECODE_CONTEXT_CHARS),
            converted_prefix: tail_chars(&self.converted_prefix, MAX_DECODE_PREFIX_CHARS),
            right_context: self.trailing_ascii.clone(),
            document_right_context: head_chars(
                &self.document_right_context,
                MAX_DECODE_DOCUMENT_RIGHT_CONTEXT_CHARS,
            ),
            expected_engine_generation_id: None,
        };

        let req_id = self.next_request_id();
        if let Some(lexicon) = self.engine.lexicon.as_deref() {
            match request.encode() {
                Ok(payload) => {
                    if let Ok(frame) = Frame::new_with_minor(
                        PROTOCOL_MINOR,
                        MessageKind::DecodeRequest,
                        payload,
                        self.session_nonce,
                        req_id,
                        self.context_id,
                        self.composition_generation,
                    ) {
                        let context_view = self.context_sessions.view(self.context_id);
                        let models = DecodeModels {
                            engine_generation_id: self.engine.generation_id_bytes,
                            personalization: self.engine.personalization.as_deref(),
                            context_session: context_view.as_ref(),
                            dialogue_memory: Some(&self.engine.dialogue_memory),
                        };
                        if let Ok(reply) = process_decode_request(
                            &frame,
                            self.session_nonce,
                            PROTOCOL_MINOR,
                            lexicon,
                            self.engine.abbreviation_lexicon.as_deref(),
                            &mut self.decoder,
                            models,
                        ) && let Ok(resp) = DecodeResponsePayload::decode(&reply.payload)
                            && resp.status == DecodeStatus::Ready
                        {
                            self.candidates = resp.candidates;
                            self.decode_resolution = resp.resolution;
                            self.decode_correction = resp.correction;
                            self.decode_correction_start = resp.correction_start;
                            self.decode_correction_end = resp.correction_end;
                            self.decode_corrected_syllable = resp.corrected_syllable;
                            self.decode_consumed_input_bytes = resp.consumed_input_bytes;
                            return;
                        }
                    }
                }
                Err(err) => {
                    eprintln!("desktop session decode encode failed: {err}");
                }
            }
        }

        // Custom-phrase-only fallback when no binary system.lexicon is mounted (e.g. unit tests).
        self.candidates = configured_phrase_candidates(
            &self.raw_pinyin,
            self.raw_pinyin.len().clamp(1, MAX_DECODE_PINYIN_BYTES),
            &self.config,
        );
    }

    fn clear_composition_state(&mut self) {
        self.raw_pinyin.clear();
        self.converted_prefix.clear();
        self.trailing_ascii.clear();
        self.remaining_bytes_consumed_stack.clear();
        self.candidates.clear();
        self.decode_resolution = DecodeResolutionKind::None;
        self.decode_correction = DecodeCorrectionKind::None;
        self.decode_correction_start = 0;
        self.decode_correction_end = 0;
        self.decode_corrected_syllable.clear();
        self.decode_consumed_input_bytes = 0;
        self.selected_index = 0;
        self.page_index = 0;
    }

    fn raw_composition_text(&self) -> String {
        let prefix = if self.converted_prefix.is_empty() {
            String::new()
        } else {
            ime_script_convert::display(&self.converted_prefix, self.traditional)
        };
        format!("{prefix}{}{}", self.raw_pinyin, self.trailing_ascii)
    }

    fn mode_toggle_outcome(&self) -> DesktopKeyOutcome {
        if self.is_composing() {
            DesktopKeyOutcome {
                handled: true,
                preedit_text: Some(self.view_state().preedit_display),
                show_candidates: !self.candidates.is_empty() || self.is_composing(),
                status_changed: true,
                ..Default::default()
            }
        } else {
            DesktopKeyOutcome {
                handled: true,
                show_candidates: !self.next_word_suggestions.is_empty(),
                status_changed: true,
                ..Default::default()
            }
        }
    }

    fn candidate_annotation(&self, cand: &DecodeCandidatePayload) -> Option<String> {
        let candidate_consumed = usize::from(cand.consumed_input_bytes);
        let whole_consumed = usize::from(self.decode_consumed_input_bytes);
        let rank = usize::from(cand.base_rank).saturating_add(1);
        let weight = format!("{:.2}", f64::from(cand.score));
        if whole_consumed > 0 && candidate_consumed < whole_consumed {
            let route = if cand.text.chars().count() == 1 {
                "单字"
            } else {
                "前缀"
            };
            return Some(format!("{route} {candidate_consumed}/{whole_consumed} #{rank} w{weight}"));
        }
        if self.decode_correction != DecodeCorrectionKind::None {
            let start = usize::from(self.decode_correction_start);
            let end = usize::from(self.decode_correction_end);
            let typed = self
                .raw_pinyin
                .get(start..end)
                .filter(|v| !v.is_empty())
                .unwrap_or("?");
            let corrected = self.decode_corrected_syllable.as_str();
            let route = match self.decode_correction {
                DecodeCorrectionKind::KeyboardNeighbor => "键位",
                DecodeCorrectionKind::MissingLetter if corrected.len() > typed.len() => "漏键",
                DecodeCorrectionKind::MissingLetter if corrected.len() < typed.len() => "多键",
                DecodeCorrectionKind::MissingLetter => "增删",
                DecodeCorrectionKind::FuzzyInitial => "模糊声",
                DecodeCorrectionKind::FuzzyFinal => "模糊韵",
                DecodeCorrectionKind::None => "纠错",
            };
            return Some(format!("{route} {typed}→{corrected} #{rank} w{weight}"));
        }
        let route = match self.decode_resolution {
            DecodeResolutionKind::Exact => "精确",
            DecodeResolutionKind::Decoded => "组合",
            DecodeResolutionKind::Completion => "补全",
            DecodeResolutionKind::None => "候选",
        };
        Some(format!("{route} #{rank} w{weight}"))
    }

    fn clamp_selection(&mut self) {
        if self.candidates.is_empty() {
            self.selected_index = 0;
            self.page_index = 0;
        } else {
            self.selected_index = self.selected_index.min(self.candidates.len() - 1);
            self.page_index = self.selected_index / self.page_size();
        }
    }

    fn next_request_id(&mut self) -> u64 {
        let id = self.request_sequence;
        self.request_sequence = self.request_sequence.saturating_add(1);
        id
    }

    fn map_chinese_punctuation(&mut self, ch: char) -> Option<&'static str> {
        Some(match ch {
            ',' => "，",
            '.' => "。",
            '<' => "《",
            '>' => "》",
            ';' => "；",
            ':' => "：",
            '?' => "？",
            '!' => "！",
            '(' => "（",
            ')' => "）",
            '[' => "【",
            ']' => "】",
            '{' => "「",
            '}' => "」",
            '\\' | '/' => "、",
            '^' => "……",
            '_' => "——",
            '$' => "￥",
            '`' => "·",
            '~' => "～",
            '"' => {
                self.quote_double_open = !self.quote_double_open;
                if self.quote_double_open { "“" } else { "”" }
            }
            '\'' => {
                self.quote_single_open = !self.quote_single_open;
                if self.quote_single_open { "‘" } else { "’" }
            }
            _ => return None,
        })
    }

    fn note_committed_ascii(&mut self, text: &str) {
        self.push_left_context_str(text);
        self.last_committed_digit = text.chars().last().is_some_and(|c| c.is_ascii_digit());
        self.previous_committed_word.clear();
        self.next_word_suggestions.clear();
    }

    fn push_left_context_char(&mut self, ch: char) {
        self.left_context.push(ch);
        self.trim_left_context();
    }

    fn push_left_context_str(&mut self, s: &str) {
        self.left_context.push_str(s);
        self.trim_left_context();
    }

    fn trim_left_context(&mut self) {
        if self.left_context.chars().count() > MAX_CONTEXT_SNAPSHOT_CHARS {
            self.left_context = tail_chars(&self.left_context, MAX_CONTEXT_SNAPSHOT_CHARS);
        }
    }
}

fn tail_chars(s: &str, max_chars: usize) -> String {
    let total = s.chars().count();
    if total <= max_chars {
        return s.to_owned();
    }
    s.chars().skip(total - max_chars).collect()
}

fn head_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

pub fn is_terminal_bundle_id(bundle_id: &str) -> bool {
    let trimmed = bundle_id.trim();
    if trimmed.is_empty() {
        return false;
    }
    DEFAULT_TERMINAL_BUNDLE_IDS
        .iter()
        .any(|known| known.eq_ignore_ascii_case(trimmed))
}

fn to_full_width(ch: char) -> char {
    match ch {
        ' ' => '\u{3000}',
        '!'..='~' => char::from_u32(ch as u32 - 0x20 + 0xFF00).unwrap_or(ch),
        _ => ch,
    }
}

fn count_output_units(text: &str) -> u32 {
    let mut units = 0_u32;
    let mut in_ascii = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            if !in_ascii {
                units = units.saturating_add(1);
                in_ascii = true;
            }
        } else {
            in_ascii = false;
            if !ch.is_whitespace() {
                units = units.saturating_add(1);
            }
        }
    }
    units
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_preferences::Phrase;
    use std::time::Duration;

    fn test_session_with_phrases() -> DesktopInputSession {
        let mut cfg = Configuration::default();
        cfg.preferences.phrases.push(Phrase {
            code: "cnpm".to_owned(),
            text: "码农输入法".to_owned(),
        });
        let engine = DesktopRuntimeEngine::new_for_tests(None, None, None);
        DesktopInputSession::new(engine, cfg)
    }

    #[test]
    fn custom_phrase_and_traditional_conversion_work_end_to_end() {
        let mut session = test_session_with_phrases();
        for ch in ['c', 'n', 'p', 'm'] {
            let res = session.handle_key(DesktopKeyEvent {
                key: DesktopKey::Char(ch),
                shift: false,
                control: false,
                option: false,
                command: false,
            });
            assert!(res.handled);
        }
        assert!(session.is_composing());
        assert_eq!(session.view_state().page_rows[0].display_text, "码农输入法");

        session.set_traditional(true);
        let commit = session.handle_key(DesktopKeyEvent {
            key: DesktopKey::Space,
            shift: false,
            control: false,
            option: false,
            command: false,
        });
        assert!(commit.handled);
        assert_eq!(commit.commit_text.as_deref(), Some("碼農輸入法"));
        assert!(!session.is_composing());
    }

    #[test]
    fn digit_separator_preserves_dot_colon_slash_after_number() {
        let mut session = test_session_with_phrases();
        let _ = session.handle_key(DesktopKeyEvent {
            key: DesktopKey::Char('3'),
            shift: false,
            control: false,
            option: false,
            command: false,
        });
        let dot = session.handle_key(DesktopKeyEvent {
            key: DesktopKey::Char('.'),
            shift: false,
            control: false,
            option: false,
            command: false,
        });
        assert_eq!(dot.commit_text.as_deref(), Some("."));

        // Next period after Han/non-digit reverts to '。'
        let period = session.handle_key(DesktopKeyEvent {
            key: DesktopKey::Char('.'),
            shift: false,
            control: false,
            option: false,
            command: false,
        });
        assert_eq!(period.commit_text.as_deref(), Some("。"));
    }

    #[test]
    fn shift_tap_toggles_chinese_mode_and_chord_cancels_toggle() {
        let mut session = test_session_with_phrases();
        let t0 = Instant::now();
        let _ = session.on_shift_flags(true, false, ShiftSide::Left, t0);
        let tap = session.on_shift_flags(
            false,
            false,
            ShiftSide::Left,
            t0 + Duration::from_millis(80),
        );
        assert!(tap.chinese_mode_toggled);
        assert!(!session.view_state().chinese_mode);

        // Shift + 'A' suppresses Shift tap toggle.
        let _ = session.on_shift_flags(true, false, ShiftSide::Left, t0 + Duration::from_secs(1));
        let _ = session.handle_key(DesktopKeyEvent {
            key: DesktopKey::Char('A'),
            shift: true,
            control: false,
            option: false,
            command: false,
        });
        let after_chord = session.on_shift_flags(
            false,
            false,
            ShiftSide::Left,
            t0 + Duration::from_secs(1) + Duration::from_millis(40),
        );
        assert!(!after_chord.chinese_mode_toggled);
    }

    #[test]
    fn terminal_bundle_id_switches_to_english_and_restores_on_leave() {
        let mut session = test_session_with_phrases();
        assert!(session.view_state().chinese_mode);

        assert!(session.activate_app("com.apple.Terminal"));
        assert!(!session.view_state().chinese_mode);

        assert!(session.activate_app("com.apple.Notes"));
        assert!(session.view_state().chinese_mode);
    }

    #[test]
    fn personalization_in_memory_and_smart_quotes_alternate() {
        let state = PersonalizationState::open_in_memory(true).expect("in-memory store");
        let engine = DesktopRuntimeEngine::new_for_tests(None, None, Some(Arc::new(state)));
        let mut session = DesktopInputSession::new(engine, Configuration::default());

        let q1 = session.handle_key(DesktopKeyEvent {
            key: DesktopKey::Char('"'),
            shift: true,
            control: false,
            option: false,
            command: false,
        });
        let q2 = session.handle_key(DesktopKeyEvent {
            key: DesktopKey::Char('"'),
            shift: true,
            control: false,
            option: false,
            command: false,
        });
        assert_eq!(q1.commit_text.as_deref(), Some("“"));
        assert_eq!(q2.commit_text.as_deref(), Some("”"));
    }

    #[test]
    fn lexicon_redecode_succeeds_with_unbounded_left_context_and_page_size_nine() {
        let mut entries = Vec::new();
        for (i, word) in ["你", "好", "吗", "呢", "啊", "吧", "呀", "啦", "哦", "哇"]
            .iter()
            .enumerate()
        {
            entries.push(ime_lexicon::SourceEntry {
                term: (*word).to_owned(),
                pinyin: "ni".to_owned(),
                weight: 100.0 - (i as f32),
            });
        }
        let bytes = ime_lexicon::encode(&entries).expect("encode test lexicon");
        let lex = Arc::new(Lexicon::from_bytes(bytes).expect("open test lexicon"));
        let engine = DesktopRuntimeEngine::new_for_tests(Some(lex), None, None);

        let mut cfg = Configuration::default();
        cfg.preferences.appearance.page_size = 9;
        let mut session = DesktopInputSession::new(engine, cfg);

        // Long left/right context must be bounded cleanly and never fail DecodeRequestPayload::encode().
        let long_left = "啊".repeat(220);
        let long_right = "吧".repeat(40);
        session.update_context(&long_left, &long_right);

        for ch in ['n', 'i'] {
            let out = session.handle_key(DesktopKeyEvent {
                key: DesktopKey::Char(ch),
                shift: false,
                control: false,
                option: false,
                command: false,
            });
            assert!(out.handled);
        }
        let view = session.view_state();
        assert!(view.composing);
        assert!(
            view.page_rows.len() >= 6,
            "expected >5 candidates on page 0 when page_size=9, got {}",
            view.page_rows.len()
        );
    }

    #[test]
    fn next_word_mouse_click_and_escape_work_cleanly() {
        let state = PersonalizationState::open_in_memory(true).expect("in-memory store");
        let engine = DesktopRuntimeEngine::new_for_tests(None, None, Some(Arc::new(state)));
        let mut session = DesktopInputSession::new(engine, Configuration::default());
        session.next_word_suggestions = vec![(1, "程序员".to_owned()), (2, "世界".to_owned())];
        assert!(session.view_state().next_word_active);

        let esc = session.handle_key(DesktopKeyEvent {
            key: DesktopKey::Escape,
            shift: false,
            control: false,
            option: false,
            command: false,
        });
        assert!(esc.handled);
        assert!(!session.view_state().next_word_active);

        session.next_word_suggestions = vec![(1, "程序员".to_owned()), (2, "世界".to_owned())];
        let click = session.select_candidate_at_page_index(1);
        assert_eq!(click.commit_text.as_deref(), Some("世界"));
        assert!(!session.view_state().next_word_active);
    }

    #[test]
    fn unmapped_symbol_while_composing_commits_candidate_and_symbol() {
        let mut session = test_session_with_phrases();
        for ch in ['c', 'n', 'p', 'm'] {
            assert!(
                session
                    .handle_key(DesktopKeyEvent {
                        key: DesktopKey::Char(ch),
                        shift: false,
                        control: false,
                        option: false,
                        command: false,
                    })
                    .handled
            );
        }
        let res = session.handle_key(DesktopKeyEvent {
            key: DesktopKey::Char('@'),
            shift: true,
            control: false,
            option: false,
            command: false,
        });
        assert!(res.handled);
        assert_eq!(res.commit_text.as_deref(), Some("码农输入法@"));
        assert!(!session.is_composing());
    }

    #[test]
    fn shortcuts_toggle_punctuation_full_width_traditional_and_cancel_shift_tap() {
        let mut session = test_session_with_phrases();
        let ctrl_dot = session.handle_key(DesktopKeyEvent {
            key: DesktopKey::Char('.'),
            shift: false,
            control: true,
            option: false,
            command: false,
        });
        assert!(ctrl_dot.handled && ctrl_dot.status_changed);
        assert!(!session.view_state().chinese_punctuation);

        let shift_space = session.handle_key(DesktopKeyEvent {
            key: DesktopKey::Space,
            shift: true,
            control: false,
            option: false,
            command: false,
        });
        assert!(shift_space.handled && shift_space.status_changed);
        assert!(session.view_state().full_width_mode);

        let ctrl_shift_f = session.handle_key(DesktopKeyEvent {
            key: DesktopKey::Char('F'),
            shift: true,
            control: true,
            option: false,
            command: false,
        });
        assert!(ctrl_shift_f.handled && ctrl_shift_f.status_changed);
        assert!(session.view_state().traditional);

        let t0 = Instant::now();
        let _ = session.on_shift_flags(true, false, ShiftSide::Left, t0);
        session.cancel_shift_tap();
        let rel = session.on_shift_flags(
            false,
            false,
            ShiftSide::Left,
            t0 + Duration::from_millis(50),
        );
        assert!(!rel.chinese_mode_toggled);
        assert!(session.view_state().chinese_mode);
    }

    #[test]
    fn uppercase_trailing_ascii_and_keypad_digits_compose_without_dropping_candidates() {
        let bytes = ime_lexicon::encode(&[
            ime_lexicon::SourceEntry {
                term: "你".to_owned(),
                pinyin: "ni".to_owned(),
                weight: 90.0,
            },
            ime_lexicon::SourceEntry {
                term: "码农输入法".to_owned(),
                pinyin: "ma nong".to_owned(),
                weight: 100.0,
            },
        ])
        .expect("encode lexicon");
        let lex = Arc::new(Lexicon::from_bytes(bytes).expect("open lexicon"));
        let engine = DesktopRuntimeEngine::new_for_tests(Some(lex), None, None);
        let mut session = DesktopInputSession::new(engine, Configuration::default());

        for ch in ['m', 'a', 'n', 'o', 'n', 'g'] {
            assert!(
                session
                    .handle_key(DesktopKeyEvent {
                        key: DesktopKey::Char(ch),
                        shift: false,
                        control: false,
                        option: false,
                        command: false,
                    })
                    .handled
            );
        }
        assert_eq!(session.view_state().page_rows[0].display_text, "码农输入法");

        // Shift+A, Shift+I appends to trailing_ascii without failing DecodeRequestPayload validation.
        for ch in ['A', 'I'] {
            let out = session.handle_key(DesktopKeyEvent {
                key: DesktopKey::Char(ch),
                shift: true,
                control: false,
                option: false,
                command: false,
            });
            assert!(out.handled);
        }
        let vm = session.view_state();
        assert_eq!(vm.preedit_display, "manongAI");
        assert!(
            !vm.page_rows.is_empty(),
            "candidates must stay populated with trailing_ascii"
        );
        assert_eq!(vm.page_rows[0].display_text, "码农输入法");

        // Backspace removes 'I' then 'A', then Return commits cleanly; test full mixed commit on Space.
        let space = session.handle_key(DesktopKeyEvent {
            key: DesktopKey::Space,
            shift: false,
            control: false,
            option: false,
            command: false,
        });
        assert_eq!(space.commit_text.as_deref(), Some("码农输入法AI"));
        assert!(!session.is_composing());

        // Typing lowercase pinyin after trailing_ascii locks the previous island and starts next.
        for (ch, shift) in [('m', false), ('a', false), ('n', false), ('o', false), ('n', false), ('g', false), ('A', true), ('I', true), ('n', false), ('i', false)] {
            let _ = session.handle_key(DesktopKeyEvent {
                key: DesktopKey::Char(ch),
                shift,
                control: false,
                option: false,
                command: false,
            });
        }
        assert_eq!(session.view_state().preedit_display, "码农输入法AIni");
        let commit2 = session.handle_key(DesktopKeyEvent {
            key: DesktopKey::Space,
            shift: false,
            control: false,
            option: false,
            command: false,
        });
        assert_eq!(commit2.commit_text.as_deref(), Some("码农输入法AI你"));

        // Backspace across trailing_ascii -> raw_pinyin without breaking state.
        for (ch, shift) in [('n', false), ('i', false), ('X', true)] {
            let _ = session.handle_key(DesktopKeyEvent {
                key: DesktopKey::Char(ch),
                shift,
                control: false,
                option: false,
                command: false,
            });
        }
        assert_eq!(session.view_state().preedit_display, "niX");
        let _ = session.handle_key(DesktopKeyEvent {
            key: DesktopKey::Backspace,
            shift: false,
            control: false,
            option: false,
            command: false,
        });
        assert_eq!(session.view_state().preedit_display, "ni");
        assert!(!session.view_state().page_rows.is_empty());
        let _ = session.handle_key(DesktopKeyEvent {
            key: DesktopKey::Escape,
            shift: false,
            control: false,
            option: false,
            command: false,
        });

        // Keypad '1' during next-word predictions must dismiss popup and pass through rather than commit suggestion #1.
        session.next_word_suggestions = vec![(1, "程序员".to_owned()), (2, "世界".to_owned())];
        let keypad_one = session.handle_key(DesktopKeyEvent {
            key: DesktopKey::KeypadChar('1'),
            shift: false,
            control: false,
            option: false,
            command: false,
        });
        assert!(!keypad_one.handled);
        assert!(keypad_one.commit_text.is_none());
        assert!(!session.view_state().next_word_active);

        // Keypad '/' at idle must pass through without mapping to Chinese '、'.
        let keypad_slash = session.handle_key(DesktopKeyEvent {
            key: DesktopKey::KeypadChar('/'),
            shift: false,
            control: false,
            option: false,
            command: false,
        });
        assert!(!keypad_slash.handled);

        // Command/Control shortcut while next-word popup is active clears suggestions cleanly.
        session.next_word_suggestions = vec![(1, "程序员".to_owned())];
        let cmd_v = session.handle_key(DesktopKeyEvent {
            key: DesktopKey::Char('v'),
            shift: false,
            control: false,
            option: false,
            command: true,
        });
        assert!(!cmd_v.handled);
        assert!(!session.view_state().next_word_active);
    }

    #[test]
    fn redecode_assigns_unique_generations_and_learns_selected_candidates() {
        let entries = vec![
            ime_lexicon::SourceEntry {
                term: "割".to_owned(),
                pinyin: "ge".to_owned(),
                weight: 90.0,
            },
            ime_lexicon::SourceEntry {
                term: "歌".to_owned(),
                pinyin: "ge".to_owned(),
                weight: 100.0,
            },
            ime_lexicon::SourceEntry {
                term: "引".to_owned(),
                pinyin: "yin".to_owned(),
                weight: 100.0,
            },
            ime_lexicon::SourceEntry {
                term: "音".to_owned(),
                pinyin: "yin".to_owned(),
                weight: 90.0,
            },
        ];
        let bytes = ime_lexicon::encode(&entries).expect("encode test lexicon");
        let lex = Arc::new(Lexicon::from_bytes(bytes).expect("open test lexicon"));
        let personalization = Arc::new(
            crate::pipeline::PersonalizationState::open_in_memory(true)
                .expect("open in-memory personalization"),
        );
        let engine =
            DesktopRuntimeEngine::new_for_tests(Some(lex), None, Some(Arc::clone(&personalization)));
        let mut session = DesktopInputSession::new(engine, Configuration::default());

        // Type "ge", select rank-2 "割" -> updates choice counts against its unique decode generation.
        for ch in ['g', 'e'] {
            let out = session.handle_key(DesktopKeyEvent {
                key: DesktopKey::Char(ch),
                shift: false,
                control: false,
                option: false,
                command: false,
            });
            assert!(out.handled);
        }
        let gen_after_ge = session.composition_generation;
        assert!(gen_after_ge >= 3);
        let pick = session.handle_key(DesktopKeyEvent {
            key: DesktopKey::Char('2'),
            shift: false,
            control: false,
            option: false,
            command: false,
        });
        assert_eq!(pick.commit_text.as_deref(), Some("割"));
        assert!(personalization.full_snapshot().learned_candidate_count() >= 1);

        // Two-part partial selection ("geyin": pick partial "割", then "引") learns composed word "割引".
        for ch in ['g', 'e', 'y', 'i', 'n'] {
            let _ = session.handle_key(DesktopKeyEvent {
                key: DesktopKey::Char(ch),
                shift: false,
                control: false,
                option: false,
                command: false,
            });
        }
        let ge_idx = session
            .candidates
            .iter()
            .position(|c| c.text == "割")
            .expect("partial candidate 割 present");
        let step1 = session.commit_candidate_at(ge_idx);
        assert!(step1.commit_text.is_none());
        assert!(session.is_composing());
        let yin_idx = session
            .candidates
            .iter()
            .position(|c| c.text == "引")
            .expect("remaining candidate 引 present");
        let step2 = session.commit_candidate_at(yin_idx);
        assert_eq!(step2.commit_text.as_deref(), Some("割引"));
        let learned = personalization
            .full_snapshot()
            .query("ge yin", 8, false)
            .expect("query learned ge yin");
        assert!(
            learned.iter().any(|term| term.entry.text == "割引"),
            "expected multi-step DesktopInputSession selection to learn 割引, got {learned:?}"
        );
    }
}
