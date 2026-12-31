pub mod diag_log;
pub mod keychain_store;
pub mod system_probe;
pub mod uds_server;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::fs;
use std::io;
use std::net::{Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ime_desktop_engine::{
    DesktopInputSession, DesktopKey, DesktopKeyEvent, DesktopKeyOutcome, DesktopRuntimeEngine,
    PersonalizationState,
};
use ime_ipc_protocol::TypingCounters;
use ime_p2p_host::{
    CallbackClipboardAdapter, DEFAULT_P2P_PORT, HostSystemProbe, P2pPlatformEnv, P2pSwitch,
    render_pairing_qr_rgba,
};
use ime_p2p_quic::{
    CNIME_NET_PROTOCOL_VERSION, PairingQrVersionCheck,
    inspect_pairing_qr_version as core_inspect_pairing_qr_version,
    local_net_protocol_version as core_local_net_protocol_version,
};
use ime_preferences::{Configuration, Phrase, ShiftSide};
use ime_ui_shared::candidate_skin::{CandidateSkinSpec, DecorationPreset};
use ime_ui_shared::speed_readout::{
    self, PanelLook, matrix_rows, render_matrix_dots_rgba, render_matrix_dots_rgba_transparent,
    render_readout_panel_rgba, render_readout_panel_rgba_transparent,
};
use ime_ui_shared::typing_speed::{SessionKey, SpeedPhase, TypingSpeed, utc_offset_day};
use ime_user_data::UserData;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::diag_log::MacOsP2pDiagLogger;
use crate::keychain_store::{
    CrdtSyncV3Bridge, CredentialsStoreStatus, DisabledCredentialsStore, KeychainCredentialsStore,
    KeychainUserDataStore, MasterKeyProvider, default_master_key_provider,
};
use crate::system_probe::MacOsSystemProbe;
use crate::uds_server::{ControlDispatcher, ControlRequest, ControlResponse, UdsControlServer};

uniffi::setup_scaffolding!();

/// Windows 96-DPI px -> macOS Cocoa pt scaling factor (`72 / 96` typographic + CJK balance).
pub const K_MAC_PT_SCALE: f64 = 0.82;
const PREFS_FILENAME: &str = "input-config.json";
const USER_DATA_FILENAME: &str = "user-data.cnimemc2";
const SPEED_STATS_FILENAME: &str = "typing-speed.json";
const BACKUP_MAGIC: &str = "CNIMEBK1";
const MAX_BACKUP_BYTES: u64 = 32 * 1024 * 1024;
const MAX_PENDING_REMOTE_CLIPBOARD: usize = 16;
static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);
static CONFIG_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BootMode {
    Production,
    PreviewOnly,
    DegradedFallback,
    TestInMemory,
}

#[derive(Debug, uniffi::Error)]
pub enum MacFfiError {
    Message { message: String },
}

impl fmt::Display for MacFfiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Message { message } => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for MacFfiError {}

impl From<io::Error> for MacFfiError {
    fn from(err: io::Error) -> Self {
        Self::Message {
            message: err.to_string(),
        }
    }
}

impl From<String> for MacFfiError {
    fn from(message: String) -> Self {
        Self::Message { message }
    }
}

#[derive(Clone, Copy, Debug, uniffi::Record)]
pub struct MacRgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl From<[u8; 3]> for MacRgb {
    fn from(c: [u8; 3]) -> Self {
        Self {
            r: c[0],
            g: c[1],
            b: c[2],
        }
    }
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct MacSkinTokens {
    pub skin_id: u8,
    pub dark: bool,
    pub orientation: u8,
    pub ui_scale_pct: u8,
    pub window_corner: u8,
    pub corner_radius_pt: f64,
    pub selection_radius_pt: f64,
    pub selection_inset_pt: f64,
    pub padding_pt: f64,
    pub gap_pt: f64,
    pub border_width_pt: f64,
    pub separator_width_pt: f64,
    pub header_height_pt: f64,
    pub row_height_pt: f64,
    pub text_left_pt: f64,
    pub width_pt: f64,
    pub max_width_pt: f64,
    pub font_family: String,
    pub candidate_font_pt: f64,
    pub annotation_font_pt: f64,
    pub preedit_font_pt: f64,
    pub preview_font_pt: f64,
    pub planet_scale: f64,
    pub planet_reserve_pt: f64,
    pub decoration: String,
    pub show_header: bool,
    pub show_diagnostics: bool,
    pub show_annotations: bool,
    pub show_classics_subtitle: bool,
    pub show_separators: bool,
    pub selection_gradient: bool,
    pub surface: MacRgb,
    pub header_surface: MacRgb,
    pub header_end: MacRgb,
    pub header_card: MacRgb,
    pub header_wave: MacRgb,
    pub border: MacRgb,
    pub separator: MacRgb,
    pub row_separator: MacRgb,
    pub text: MacRgb,
    pub muted_text: MacRgb,
    pub preedit_text: MacRgb,
    pub selected_start: MacRgb,
    pub selected_end: MacRgb,
    pub selected_text: MacRgb,
    pub selection_indicator: MacRgb,
    pub selection_index: MacRgb,
    pub selection_bar_width_pt: f64,
    pub selection_bar_height_pt: f64,
    pub toolbar_badge_fill: MacRgb,
    pub toolbar_badge_text: MacRgb,
    pub toolbar_badge_en_fill: MacRgb,
    pub toolbar_badge_en_text: MacRgb,
    pub decoration_color: MacRgb,
    pub planet: MacRgb,
    pub planet_shadow: MacRgb,
    pub planet_ring: MacRgb,
}

/// The text beside the speed digits (字/分, or 区间 for a summary) and its colour, as the Windows
/// status bar draws it.
#[derive(Clone, Debug, uniffi::Record)]
pub struct MacSpeedLabel {
    pub text: String,
    pub color: MacRgb,
    pub alpha: f32,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct MacRgbaFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct MacPairingQrFrame {
    pub uri: String,
    pub fingerprint_short: String,
    pub listen_addr: String,
    pub protocol_version: u16,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Zero-packet pre-pairing QR/URI protocol version check outcome exposed via UniFFI.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum MacPairingQrVersionStatus {
    CompatibleV2,
    RemoteTooOld {
        local_pv: u16,
        remote_pv: Option<u16>,
    },
    LocalTooOld {
        local_pv: u16,
        remote_pv: u16,
    },
    Malformed {
        reason: String,
    },
}

/// Returns the local binary's authoritative network protocol version (`2`).
#[uniffi::export]
pub fn local_net_protocol_version() -> u16 {
    core_local_net_protocol_version()
}

/// Performs zero-packet two-stage version and closed-set validation on a pairing QR or pasted URI.
#[uniffi::export]
pub fn inspect_pairing_qr_version(uri: String) -> MacPairingQrVersionStatus {
    match core_inspect_pairing_qr_version(&uri) {
        PairingQrVersionCheck::CompatibleV2 => MacPairingQrVersionStatus::CompatibleV2,
        PairingQrVersionCheck::RemoteTooOld {
            local_pv,
            remote_pv,
        } => MacPairingQrVersionStatus::RemoteTooOld {
            local_pv,
            remote_pv,
        },
        PairingQrVersionCheck::LocalTooOld {
            local_pv,
            remote_pv,
        } => MacPairingQrVersionStatus::LocalTooOld {
            local_pv,
            remote_pv,
        },
        PairingQrVersionCheck::Malformed { reason } => {
            MacPairingQrVersionStatus::Malformed { reason }
        }
    }
}

#[derive(Clone, Copy, Debug, uniffi::Enum)]
pub enum MacKeyKind {
    Char,
    KeypadChar,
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

#[derive(Clone, Debug, uniffi::Record)]
pub struct MacKeyEvent {
    pub kind: MacKeyKind,
    pub character: String,
    pub shift: bool,
    pub control: bool,
    pub option: bool,
    pub command: bool,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct MacKeyOutcome {
    pub handled: bool,
    pub commit_text: Option<String>,
    pub delete_backward_chars: u32,
    pub preedit_text: Option<String>,
    pub show_candidates: bool,
    pub chinese_mode_toggled: bool,
    pub status_changed: bool,
    pub config_persisted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct MacReconvertPreview {
    pub committed_text: String,
    pub delete_utf16_len: u32,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct MacCandidateRow {
    pub stable_id: u64,
    pub display_text: String,
    pub raw_text: String,
    pub annotation: Option<String>,
    pub subtitle: Option<String>,
    pub index_in_page: u32,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct MacCandidateViewModel {
    pub visible: bool,
    pub next_word_active: bool,
    pub preedit_display: String,
    pub raw_pinyin: String,
    pub page_index: u32,
    pub total_pages: u32,
    pub selected_in_page: u32,
    pub has_prev_page: bool,
    pub has_next_page: bool,
    pub rows: Vec<MacCandidateRow>,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct MacStatusBarSnapshot {
    pub chinese_mode: bool,
    pub full_width: bool,
    pub chinese_punctuation: bool,
    pub traditional: bool,
    pub skin_id: u8,
    pub theme_mode: u8,
    pub visible: bool,
    pub collapsed: bool,
    pub remember_position: bool,
    pub speedometer: bool,
    pub show_punctuation: bool,
    pub show_mode_icon: bool,
    pub show_mode_text: bool,
    pub show_settings_button: bool,
    pub position_x: i32,
    pub position_y: i32,
    pub has_saved_position: bool,
    pub has_saved_work_area: bool,
    pub saved_work_left: i32,
    pub saved_work_bottom: i32,
    pub saved_work_right: i32,
    pub saved_work_top: i32,
    pub cpm: u32,
    pub today_units: u64,
    pub today_best_cpm: u32,
    pub speed_is_matrix: bool,
    pub speed_off: bool,
    pub horizontal_candidates: bool,
    pub today_active_ms: u64,
    pub all_time_best_cpm: u32,
    pub recent_cpm_samples: Vec<u32>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum DataActionPayload {
    AddPhrase { code: String, text: String },
    RemovePhrase { index: usize },
    ImportPhrasesJson { phrases: Vec<Phrase> },
    ClearLearning,
    UndoLearning,
    ClearTypingSpeed,
    ExportBackup { path: String },
    ImportBackup { path: String },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum P2pActionPayload {
    StartPairing { ttl_secs: u64, module_px: u32 },
    PollPairing,
    RespondPairing { request_id: u64, accept: bool },
    CancelPairing,
    UnpairDevice { device_id_hex: String },
    StartHubLink,
    PollHubLink,
    UnlinkHub,
    RefreshHubDirectory,
    RespondLua { accept: bool, expected_sha384_hex: String },
    ResetLegacyCredentials,
    InspectPairingQr { uri: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct BackupEnvelope {
    schema: String,
    created_unix_ms: u64,
    configuration: Configuration,
    user_data_b64: String,
}

fn macos_utc_day_clock() -> u32 {
    let probe = MacOsSystemProbe;
    utc_offset_day(probe.local_utc_offset_minutes())
}

fn resolve_control_socket_path(data_dir: &Path) -> PathBuf {
    let default_path = data_dir.join("run").join("control.sock");
    #[cfg(unix)]
    {
        if default_path.to_string_lossy().len() >= 100 {
            // macOS `sockaddr_un.sun_path` is 104 bytes; fall back to a per-UID short directory.
            use std::os::unix::fs::MetadataExt;
            // SAFETY: `libc::geteuid()` is always safe to call.
            let euid = unsafe { libc::geteuid() };
            let short_dir = PathBuf::from(format!("/tmp/cnime-{euid}"));
            match fs::symlink_metadata(&short_dir) {
                Ok(meta) => {
                    if !meta.file_type().is_symlink() && meta.is_dir() && meta.uid() == euid {
                        return short_dir.join("c.sock");
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    return short_dir.join("c.sock");
                }
                Err(_) => {}
            }
        }
    }
    default_path
}

fn save_configuration_atomic(path: &Path, config: &Configuration) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_vec_pretty(config)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let seq = CONFIG_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.tmp-{}-{seq}", std::process::id()));
    let write_res = (|| -> io::Result<()> {
        use std::io::Write;
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(&json)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

fn is_speed_recording_enabled(cfg: &Configuration) -> bool {
    cfg.preferences.toolbar.speedometer && cfg.preferences.privacy.observations
}

fn apply_macos_font_fallback(cfg: &mut Configuration, is_new: bool) {
    let font = cfg.preferences.appearance.font.trim();
    if font.is_empty()
        || font == ime_preferences::LEGACY_DEFAULT_FONT_FAMILY
        || (is_new && font == ime_preferences::DEFAULT_FONT_FAMILY)
        || cfg.preferences.appearance.font.encode_utf16().count() > 128
        || cfg.preferences.appearance.font.chars().any(char::is_control)
    {
        cfg.preferences.appearance.font = ime_preferences::MACOS_FALLBACK_FONT_FAMILY.to_owned();
    }
}

fn load_configuration_or_default(path: &Path) -> Configuration {
    if path.as_os_str().is_empty() || !path.exists() {
        let mut cfg = Configuration::default();
        apply_macos_font_fallback(&mut cfg, true);
        return cfg;
    }
    if let Ok(mut cfg) = ime_preferences::read_tolerant(path) {
        apply_macos_font_fallback(&mut cfg, false);
        return cfg;
    }
    if let Ok(meta) = fs::metadata(path) {
        if meta.len() <= ime_preferences::MAX_CONFIG_BYTES {
            if let Ok(bytes) = fs::read(path) {
                if let Ok(mut cfg) = serde_json::from_slice::<Configuration>(&bytes) {
                    cfg.revision = cfg.revision.max(1);
                    cfg.preferences.appearance.ui_scale = cfg.preferences.appearance.ui_scale.clamp(
                        ime_preferences::UI_SCALE_MIN,
                        ime_preferences::UI_SCALE_MAX,
                    );
                    if cfg.preferences.appearance.high_dpi_ui_scale != 0 {
                        cfg.preferences.appearance.high_dpi_ui_scale =
                            cfg.preferences.appearance.high_dpi_ui_scale.clamp(
                                ime_preferences::UI_SCALE_MIN,
                                ime_preferences::UI_SCALE_MAX,
                            );
                    }
                    cfg.preferences.appearance.page_size =
                        cfg.preferences.appearance.page_size.clamp(3, 9);
                    cfg.preferences.appearance.candidate_size =
                        cfg.preferences.appearance.candidate_size.clamp(11, 32);
                    cfg.preferences.appearance.preedit_size =
                        cfg.preferences.appearance.preedit_size.clamp(11, 32);
                    cfg.preferences.appearance.header_height =
                        cfg.preferences.appearance.header_height.clamp(24, 64);
                    cfg.preferences.appearance.row_height =
                        cfg.preferences.appearance.row_height.clamp(22, 64);
                    cfg.preferences.appearance.font_generation =
                        ime_preferences::CURRENT_FONT_GENERATION;
                    cfg.preferences.appearance.layout_generation =
                        ime_preferences::CURRENT_LAYOUT_GENERATION;
                    cfg.preferences.privacy.observation_limit_mb =
                        cfg.preferences.privacy.observation_limit_mb.clamp(10, 500);
                    let mut seen_phrases = BTreeSet::new();
                    cfg.preferences.phrases.retain(|p| {
                        let valid = ime_preferences::is_valid_phrase_code(&p.code)
                            && !p.text.is_empty()
                            && p.text.chars().count() <= 64
                            && !p.text.chars().any(char::is_control);
                        valid && seen_phrases.insert((p.code.clone(), p.text.clone()))
                    });
                    cfg.preferences.phrases.truncate(ime_preferences::MAX_PHRASES);
                    cfg.preferences.app_modes.retain(|k, _| {
                        !k.is_empty() && k.len() <= 256 && !k.chars().any(char::is_control)
                    });
                    while cfg.preferences.app_modes.len() > 256 {
                        if let Some(last) = cfg.preferences.app_modes.keys().next_back().cloned() {
                            cfg.preferences.app_modes.remove(&last);
                        } else {
                            break;
                        }
                    }
                    apply_macos_font_fallback(&mut cfg, false);
                    if cfg.validate().is_ok() {
                        return cfg;
                    }
                }
            }
        }
    }
    let mut cfg = Configuration::default();
    apply_macos_font_fallback(&mut cfg, true);
    cfg
}

enum PersistJob {
    Config(Configuration),
    TypingSpeed,
}

struct TypingCounterState {
    counters: TypingCounters,
    revision: u64,
    last_seen: Instant,
}

/// Top-level singleton host engine shared between macOS IMK controller and UDS settings IPC.
#[derive(uniffi::Object)]
pub struct MacImeEngine {
    boot_mode: BootMode,
    data_dir: PathBuf,
    prefs_path: PathBuf,
    user_data_path: PathBuf,
    base_skin: CandidateSkinSpec,
    runtime: Arc<DesktopRuntimeEngine>,
    personalization: Arc<PersonalizationState>,
    config: RwLock<Configuration>,
    config_write_lock: Mutex<()>,
    typing_speed: Arc<TypingSpeed>,
    p2p_switch: Arc<P2pSwitch>,
    p2p_diag_logger: Arc<MacOsP2pDiagLogger>,
    keychain_creds_store: Option<Arc<KeychainCredentialsStore>>,
    sensitive_input_active: Arc<AtomicBool>,
    pending_remote_clipboard: Arc<Mutex<VecDeque<Zeroizing<String>>>>,
    uds_server: Mutex<Option<UdsControlServer>>,
    status_full_width: Mutex<bool>,
    live_session_mode: Mutex<(bool, bool, bool, bool)>,
    total_counters: Mutex<TypingCounterState>,
    persist_tx: Mutex<Option<mpsc::SyncSender<PersistJob>>>,
    persist_join: Mutex<Option<JoinHandle<()>>>,
}

impl MacImeEngine {
    /// The meter's speed: the live reading, or for a settings preview a fixed sample.
    /// `shown_cpm` (an animation frame rolling toward the live reading) replaces only the speed:
    /// today's best and the phase stay live.
    fn speed_for_panel(&self, preview_cpm: Option<u32>, shown_cpm: Option<u32>) -> (u32, u32, SpeedPhase) {
        match preview_cpm {
            Some(cpm) => (cpm, cpm.max(132), SpeedPhase::Running),
            None => {
                let reading = self.typing_speed.reading();
                (shown_cpm.unwrap_or(reading.cpm), reading.today_best, reading.phase)
            }
        }
    }

    fn boot(
        boot_mode: BootMode,
        data_dir: PathBuf,
        bundle_dir: Option<PathBuf>,
        ort_dylib_path: Option<PathBuf>,
        key_provider: Arc<dyn MasterKeyProvider>,
        start_uds_server: bool,
    ) -> Result<Arc<Self>, MacFfiError> {
        let prefs_path = data_dir.join(PREFS_FILENAME);
        let config = match boot_mode {
            BootMode::PreviewOnly => load_configuration_or_default(Path::new("")),
            BootMode::DegradedFallback => {
                if start_uds_server {
                    let _ = fs::create_dir_all(&data_dir);
                }
                load_configuration_or_default(&prefs_path)
            }
            BootMode::Production | BootMode::TestInMemory => {
                fs::create_dir_all(&data_dir)?;
                load_configuration_or_default(&prefs_path)
            }
        };
        if !matches!(boot_mode, BootMode::PreviewOnly) {
            ime_preferences::publish(config.clone());
        }

        let user_data_path = data_dir.join(USER_DATA_FILENAME);
        let (personalization, crdt_v3_bridge) = match boot_mode {
            BootMode::PreviewOnly | BootMode::DegradedFallback => (
                Arc::new(PersonalizationState::open_in_memory(false)?),
                None,
            ),
            BootMode::Production | BootMode::TestInMemory => {
                let open_path = user_data_path.clone();
                let open_keys = Arc::clone(&key_provider);
                let bridge = Arc::new(CrdtSyncV3Bridge::new());
                let open_bridge = Arc::clone(&bridge);
                let state = Arc::new(PersonalizationState::open_with_backend(
                    move || {
                        let store = KeychainUserDataStore::open_with_crdt_v3_bridge(
                            &open_path,
                            open_keys.as_ref(),
                            Arc::clone(&open_bridge),
                        )?;
                        Ok(Box::new(store))
                    },
                    config.preferences.privacy.learning,
                    None,
                )?);
                let p_reader = Arc::clone(&state);
                let _ = ime_desktop_engine::HOST_USER_DATA_READER
                    .set(Arc::new(move || p_reader.snapshot()));
                (state, Some(bridge))
            }
        };

        let base_skin = bundle_dir
            .as_deref()
            .map(|dir| dir.join("candidate-skin.json"))
            .and_then(|skin_path| CandidateSkinSpec::load_skin_json(&skin_path).ok())
            .unwrap_or_default();

        let runtime = if let Some(ref bdir) = bundle_dir {
            DesktopRuntimeEngine::open_bundle_dir(
                bdir,
                ort_dylib_path.as_deref(),
                Some(Arc::clone(&personalization)),
                Some(&data_dir),
            )
            .map_err(MacFfiError::from)?
        } else {
            DesktopRuntimeEngine::new_for_tests(None, None, Some(Arc::clone(&personalization)))
        };

        let speed_path = match boot_mode {
            BootMode::Production | BootMode::TestInMemory => Some(data_dir.join(SPEED_STATS_FILENAME)),
            BootMode::PreviewOnly | BootMode::DegradedFallback => None,
        };
        let typing_speed = Arc::new(TypingSpeed::open_with_clock(
            speed_path,
            macos_utc_day_clock,
        ));
        let seed_key = SessionKey {
            process_id: std::process::id(),
            thread_id: 1,
            session_id: 1,
        };
        typing_speed.apply_with_enabled(
            seed_key,
            0,
            TypingCounters {
                units: 0,
                composing_ms: 0,
            },
            is_speed_recording_enabled(&config),
        );

        let sensitive_input_active = Arc::new(AtomicBool::new(false));
        let pending_remote_clipboard: Arc<Mutex<VecDeque<Zeroizing<String>>>> =
            Arc::new(Mutex::new(VecDeque::new()));
        let remote_queue = Arc::clone(&pending_remote_clipboard);
        let sensitive_for_cb = Arc::clone(&sensitive_input_active);
        let clipboard_adapter = Arc::new(CallbackClipboardAdapter::new(Arc::new(move |text| {
            if sensitive_for_cb.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "busy_retry_later",
                ));
            }
            let mut q = remote_queue.lock().unwrap_or_else(PoisonError::into_inner);
            while q.len() >= MAX_PENDING_REMOTE_CLIPBOARD {
                q.pop_front();
            }
            q.push_back(Zeroizing::new(text.to_owned()));
            Ok(())
        })));
        ime_desktop_engine::dynamic_companions::set_local_utc_offset_minutes(
            MacOsSystemProbe.local_utc_offset_minutes(),
        );
        let (keychain_creds_store, credentials_store): (
            Option<Arc<KeychainCredentialsStore>>,
            Arc<dyn ime_p2p_host::CredentialsStore>,
        ) = match boot_mode {
            BootMode::Production | BootMode::TestInMemory => {
                let store = Arc::new(KeychainCredentialsStore::new(Arc::clone(&key_provider)));
                (Some(Arc::clone(&store)), store)
            }
            BootMode::DegradedFallback | BootMode::PreviewOnly => {
                (None, Arc::new(DisabledCredentialsStore))
            }
        };
        let p2p_env = P2pPlatformEnv {
            probe: Arc::new(MacOsSystemProbe),
            credentials: credentials_store,
            clipboard: clipboard_adapter,
        };

        let diag_log_dir = match boot_mode {
            BootMode::PreviewOnly => None,
            BootMode::Production | BootMode::TestInMemory | BootMode::DegradedFallback => {
                Some(data_dir.as_path())
            }
        };
        let p2p_diag_logger = Arc::new(MacOsP2pDiagLogger::new(
            diag_log_dir,
            !matches!(boot_mode, BootMode::PreviewOnly) && config.preferences.privacy.diagnostic_log,
        ));

        let crdt_sync_handler: Option<ime_p2p_host::CrdtSyncHandler> =
            crdt_v3_bridge.map(|bridge| {
                let p_sync = Arc::clone(&personalization);
                Arc::new(move |req| bridge.execute(p_sync.as_ref(), req))
                    as ime_p2p_host::CrdtSyncHandler
            });
        let p_node = Arc::clone(&personalization);
        let p2p_switch = Arc::new(
            P2pSwitch::new_with_all_hooks(
                data_dir.clone(),
                SocketAddr::from((Ipv6Addr::UNSPECIFIED, DEFAULT_P2P_PORT)),
                p2p_env,
                crdt_sync_handler,
                Some(Arc::new(|script| {
                    ime_desktop_engine::install_host_lua_extension(script)
                })),
                Some(Arc::new(move |node_id| p_node.set_node_id(node_id))),
            )
            .with_diag_logger(
                Arc::clone(&p2p_diag_logger) as Arc<dyn ime_p2p_host::P2pDiagLogger>
            ),
        );
        if matches!(boot_mode, BootMode::Production | BootMode::TestInMemory)
            && config.preferences.collaboration.listen
        {
            p2p_switch.apply_collaboration_config(
                true,
                config.preferences.collaboration.clipboard_sync,
                config.preferences.collaboration.port_mapping,
            );
        }

        let initial_modes = (
            config.chinese_mode,
            false,
            config.full_width_punctuation,
            config.traditional,
        );

        let (persist_tx, persist_join) = if !matches!(boot_mode, BootMode::PreviewOnly) {
            let (tx, rx) = mpsc::sync_channel::<PersistJob>(64);
            let bg_prefs = prefs_path.clone();
            let bg_speed = Arc::clone(&typing_speed);
            let bg_degraded = matches!(boot_mode, BootMode::DegradedFallback);
            let join = thread::Builder::new()
                .name("cnime-macos-persist".to_owned())
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        let mut latest_cfg = None;
                        let mut save_speed = false;
                        match job {
                            PersistJob::Config(cfg) => latest_cfg = Some(cfg),
                            PersistJob::TypingSpeed => save_speed = true,
                        }
                        while let Ok(next_job) = rx.try_recv() {
                            match next_job {
                                PersistJob::Config(cfg) => latest_cfg = Some(cfg),
                                PersistJob::TypingSpeed => save_speed = true,
                            }
                        }
                        if let Some(cfg) = latest_cfg {
                            if bg_degraded {
                                let _ = save_configuration_atomic(&bg_prefs, &cfg);
                            } else if let Err(err) = save_configuration_atomic(&bg_prefs, &cfg) {
                                eprintln!("async config persistence failed: {err}");
                            }
                        }
                        if save_speed {
                            bg_speed.save(false);
                        }
                    }
                })
                .ok();
            if join.is_some() {
                (Some(tx), join)
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };

        let engine = Arc::new(Self {
            boot_mode,
            data_dir: data_dir.clone(),
            prefs_path,
            user_data_path,
            base_skin,
            runtime,
            personalization,
            config: RwLock::new(config),
            config_write_lock: Mutex::new(()),
            typing_speed,
            p2p_switch,
            p2p_diag_logger,
            keychain_creds_store,
            sensitive_input_active,
            pending_remote_clipboard,
            uds_server: Mutex::new(None),
            status_full_width: Mutex::new(false),
            live_session_mode: Mutex::new(initial_modes),
            total_counters: Mutex::new(TypingCounterState {
                counters: TypingCounters {
                    units: 0,
                    composing_ms: 0,
                },
                revision: 0,
                last_seen: Instant::now(),
            }),
            persist_tx: Mutex::new(persist_tx),
            persist_join: Mutex::new(persist_join),
        });

        if start_uds_server
            && matches!(
                boot_mode,
                BootMode::Production | BootMode::TestInMemory | BootMode::DegradedFallback
            )
        {
            let sock_path = resolve_control_socket_path(&data_dir);
            let dispatcher: Weak<dyn ControlDispatcher> =
                Arc::downgrade(&engine) as Weak<dyn ControlDispatcher>;
            match UdsControlServer::start(sock_path, dispatcher) {
                Ok(server) => {
                    *engine
                        .uds_server
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = Some(server);
                }
                Err(err) => {
                    eprintln!("MaNongIme UDS control server failed to start: {err}");
                }
            }
        }

        Ok(engine)
    }

    fn mutate_config<F>(&self, mutator: F) -> Result<(), MacFfiError>
    where
        F: FnOnce(&mut Configuration) -> Result<bool, MacFfiError>,
    {
        self.mutate_config_checked(None, mutator, false)
    }

    fn mutate_config_with_persist<F>(&self, mutator: F, persist_async: bool) -> Result<(), MacFfiError>
    where
        F: FnOnce(&mut Configuration) -> Result<bool, MacFfiError>,
    {
        self.mutate_config_checked(None, mutator, persist_async)
    }

    fn mutate_config_checked<F>(
        &self,
        expected_revision: Option<u64>,
        mutator: F,
        persist_async: bool,
    ) -> Result<(), MacFfiError>
    where
        F: FnOnce(&mut Configuration) -> Result<bool, MacFfiError>,
    {
        let _write_guard = self
            .config_write_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let current = self
            .config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(expected) = expected_revision {
            if current.revision != expected {
                return Err(MacFfiError::from(format!(
                    "配置已被其他窗口更新（当前版本 {}，期望版本 {}），请刷新后重试",
                    current.revision, expected
                )));
            }
        }
        let mut next = current.clone();
        if !mutator(&mut next)? {
            return Ok(());
        }
        next.validate()
            .map_err(|e| MacFfiError::from(format!("配置校验失败：{e}")))?;
        if next.revision <= current.revision {
            next.revision = current.revision.saturating_add(1);
        }
        if !matches!(self.boot_mode, BootMode::PreviewOnly) {
            if persist_async {
                let queued = self
                    .persist_tx
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .as_ref()
                    .is_some_and(|tx| tx.try_send(PersistJob::Config(next.clone())).is_ok());
                if !queued && !matches!(self.boot_mode, BootMode::DegradedFallback) {
                    save_configuration_atomic(&self.prefs_path, &next)?;
                }
            } else if matches!(self.boot_mode, BootMode::DegradedFallback) {
                let _ = save_configuration_atomic(&self.prefs_path, &next);
            } else {
                save_configuration_atomic(&self.prefs_path, &next)?;
            }
            ime_preferences::publish(next.clone());
        }
        *self
            .config
            .write()
            .unwrap_or_else(PoisonError::into_inner) = next.clone();
        let full_width = *self
            .status_full_width
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut live = self
            .live_session_mode
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if next.chinese_mode != current.chinese_mode {
            live.0 = next.chinese_mode;
        }
        live.1 = full_width;
        live.2 = next.full_width_punctuation;
        live.3 = next.traditional;
        drop(live);
        if !matches!(self.boot_mode, BootMode::PreviewOnly) {
            self.p2p_diag_logger
                .set_config_enabled(next.preferences.privacy.diagnostic_log);
        }
        if matches!(self.boot_mode, BootMode::Production | BootMode::TestInMemory) {
            self.p2p_switch.apply_collaboration_config(
                next.preferences.collaboration.listen,
                next.preferences.collaboration.clipboard_sync,
                next.preferences.collaboration.port_mapping,
            );
            if self.sensitive_input_active.load(Ordering::Acquire) {
                self.p2p_switch.set_sensitive_input_active(true);
            }
        }
        if !next.preferences.collaboration.listen || !next.preferences.collaboration.clipboard_sync {
            self.pending_remote_clipboard
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
        }
        Ok(())
    }

    fn apply_config_internal(&self, next: Configuration) -> Result<(), MacFfiError> {
        self.apply_config_with_expected_revision(next, None)
    }

    fn apply_config_with_expected_revision(
        &self,
        next: Configuration,
        expected_revision: Option<u64>,
    ) -> Result<(), MacFfiError> {
        self.mutate_config_checked(
            expected_revision,
            move |cfg| {
                *cfg = next;
                Ok(true)
            },
            false,
        )
    }

    fn update_config_json_checked(
        &self,
        json: String,
        expected_revision: Option<u64>,
    ) -> Result<(), MacFfiError> {
        let cfg: Configuration = serde_json::from_str(&json)
            .map_err(|e| MacFfiError::from(format!("配置解析失败：{e}")))?;
        self.apply_config_with_expected_revision(cfg, expected_revision)
    }

    fn ensure_collaboration_available(&self) -> Result<(), MacFfiError> {
        match self.boot_mode {
            BootMode::Production | BootMode::TestInMemory => Ok(()),
            BootMode::DegradedFallback => Err(MacFfiError::from(
                "系统钥匙串当前不可用（安全降级模式），已禁止写入协同凭据或发起 imehub 同步请求，请恢复钥匙串访问后重试。".to_owned(),
            )),
            BootMode::PreviewOnly => Err(MacFfiError::from(
                "预览模式不支持多端协同与 imehub 同步。".to_owned(),
            )),
        }
    }

    fn record_app_mode(&self, bundle_id: &str, chinese: bool) -> bool {
        if !matches!(self.boot_mode, BootMode::Production | BootMode::TestInMemory) {
            return false;
        }
        let trimmed = bundle_id.trim();
        if trimmed.is_empty() || trimmed.len() > 256 || trimmed.chars().any(char::is_control) {
            return false;
        }
        let mut saved = false;
        let _ = self.mutate_config_with_persist(|cfg| {
            if !cfg.preferences.general.remember_app_mode {
                return Ok(false);
            }
            if cfg.preferences.app_modes.get(trimmed) == Some(&chinese) {
                return Ok(false);
            }
            if !cfg.preferences.app_modes.contains_key(trimmed)
                && cfg.preferences.app_modes.len() >= 256
            {
                if let Some(evict) = cfg.preferences.app_modes.keys().next().cloned() {
                    cfg.preferences.app_modes.remove(&evict);
                }
            }
            cfg.preferences
                .app_modes
                .insert(trimmed.to_owned(), chinese);
            saved = true;
            Ok(true)
        }, true);
        saved
    }

    fn add_typing_units(&self, units: u32, elapsed_ms: u32) {
        if units == 0 {
            return;
        }
        let enabled = {
            let cfg = self
                .config
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            is_speed_recording_enabled(&cfg)
        };
        let key = SessionKey {
            process_id: std::process::id(),
            thread_id: 1,
            session_id: 1,
        };
        let now = Instant::now();
        let mut state = self
            .total_counters
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if state.revision > 0
            && now.saturating_duration_since(state.last_seen) >= Duration::from_secs(29 * 60)
        {
            state.revision = state.revision.saturating_add(1);
            self.typing_speed
                .apply_with_enabled(key, state.revision, state.counters, enabled);
        }
        state.revision = state.revision.saturating_add(1);
        state.counters.units = state.counters.units.saturating_add(units);
        state.counters.composing_ms = state.counters.composing_ms.saturating_add(elapsed_ms.max(80));
        state.last_seen = now;
        self.typing_speed
            .apply_with_enabled(key, state.revision, state.counters, enabled);
    }

    fn build_tokens(cfg: &Configuration, base: &CandidateSkinSpec, system_dark: bool) -> MacSkinTokens {
        let resolved = CandidateSkinSpec::resolve_from_base(base, Some(cfg), system_dark);
        let dark = is_effective_dark(cfg.preferences.appearance.theme, system_dark);
        let scale = K_MAC_PT_SCALE
            * (f64::from(resolved.ui_scale.clamp(
                ime_preferences::UI_SCALE_MIN,
                ime_preferences::UI_SCALE_MAX,
            )) / 100.0);
        let window_corner = resolved.window_corner;
        let corner_radius_pt = (resolved.corner_radius as f64) * scale;
        let tone = ime_preferences::skins::skin(cfg.preferences.appearance.skin).tone(dark);
        let (toolbar_badge_fill, toolbar_badge_text) = tone
            .toolbar
            .badge
            .unwrap_or((resolved.selected_start, resolved.selected_text));
        let (toolbar_badge_en_fill, toolbar_badge_en_text) =
            tone.toolbar.badge_en.unwrap_or(if dark {
                ([0xCB, 0xD5, 0xE1], [0x11, 0x18, 0x27])
            } else {
                ([0x3F, 0x3F, 0x46], [0xFF, 0xFF, 0xFF])
            });
        let font_family = if resolved.font_family.trim().is_empty()
            || resolved.font_family == ime_preferences::LEGACY_DEFAULT_FONT_FAMILY
        {
            ime_preferences::MACOS_FALLBACK_FONT_FAMILY.to_owned()
        } else {
            resolved.font_family.clone()
        };
        MacSkinTokens {
            skin_id: cfg.preferences.appearance.skin,
            dark,
            orientation: u8::from(resolved.horizontal),
            ui_scale_pct: resolved.ui_scale,
            window_corner: window_corner as u8,
            corner_radius_pt,
            selection_radius_pt: (resolved.selection_radius as f64) * scale,
            selection_inset_pt: (resolved.selection_inset as f64) * scale,
            padding_pt: (resolved.padding as f64) * scale,
            gap_pt: (resolved.gap as f64) * scale,
            border_width_pt: (resolved.border_width as f64).max(1.0) * K_MAC_PT_SCALE,
            separator_width_pt: (resolved.separator_width as f64) * K_MAC_PT_SCALE,
            header_height_pt: (resolved.logical_header_height() as f64) * scale,
            row_height_pt: (resolved.logical_row_height() as f64) * scale,
            text_left_pt: (resolved.header_text_left() as f64) * scale,
            width_pt: (resolved.width as f64) * scale,
            max_width_pt: (resolved.max_width as f64) * scale,
            font_family,
            candidate_font_pt: (resolved.candidate_font_size as f64) * scale,
            annotation_font_pt: (resolved.annotation_font_size as f64) * scale,
            preedit_font_pt: (resolved.effective_preedit_font_size() as f64) * scale,
            preview_font_pt: (resolved.preview_font_size as f64) * scale,
            planet_scale: f64::from(resolved.planet_scale()) * (scale / K_MAC_PT_SCALE),
            planet_reserve_pt: (resolved.planet_reserve() as f64) * scale,
            decoration: match resolved.decoration {
                DecorationPreset::Cosmic => "cosmic".to_owned(),
                DecorationPreset::None => "none".to_owned(),
            },
            show_header: resolved.show_header,
            show_diagnostics: resolved.show_diagnostics,
            show_annotations: resolved.show_annotations,
            show_classics_subtitle: resolved.show_classics_subtitle,
            show_separators: resolved.show_separators,
            selection_gradient: resolved.selection_gradient,
            surface: resolved.surface.into(),
            header_surface: resolved.header_surface.into(),
            header_end: resolved.header_end.into(),
            header_card: resolved.header_card.into(),
            header_wave: resolved.header_wave.into(),
            border: resolved.border.into(),
            separator: resolved.separator.into(),
            row_separator: resolved.row_separator.into(),
            text: resolved.text.into(),
            muted_text: resolved.muted_text.into(),
            preedit_text: resolved.preedit_text.into(),
            selected_start: resolved.selected_start.into(),
            selected_end: resolved.selected_end.into(),
            selected_text: resolved.selected_text.into(),
            selection_indicator: resolved.selection_indicator.into(),
            selection_index: resolved.selection_index.into(),
            selection_bar_width_pt: (resolved.selection_bar_width as f64) * scale,
            selection_bar_height_pt: (resolved.selection_bar_height as f64) * scale,
            toolbar_badge_fill: toolbar_badge_fill.into(),
            toolbar_badge_text: toolbar_badge_text.into(),
            toolbar_badge_en_fill: toolbar_badge_en_fill.into(),
            toolbar_badge_en_text: toolbar_badge_en_text.into(),
            decoration_color: resolved.decoration_color.into(),
            planet: resolved.planet.into(),
            planet_shadow: resolved.planet_shadow.into(),
            planet_ring: resolved.planet_ring.into(),
        }
    }
}

fn is_effective_dark(theme_mode: u8, system_dark: bool) -> bool {
    match theme_mode {
        1 => false,
        2 => true,
        _ => system_dark,
    }
}

#[uniffi::export]
impl MacImeEngine {
    #[uniffi::constructor]
    pub fn open_bundle(
        data_dir: String,
        bundle_dir: String,
        ort_dylib_path: Option<String>,
        start_uds_server: bool,
    ) -> Result<Arc<Self>, MacFfiError> {
        Self::boot(
            BootMode::Production,
            PathBuf::from(data_dir),
            Some(PathBuf::from(bundle_dir)),
            ort_dylib_path.map(PathBuf::from),
            default_master_key_provider(),
            start_uds_server,
        )
    }

    #[uniffi::constructor]
    pub fn new_preview_only() -> Result<Arc<Self>, MacFfiError> {
        Self::boot(
            BootMode::PreviewOnly,
            std::env::temp_dir().join("cnime-preview-only"),
            None,
            None,
            Arc::new(keychain_store::MemoryMasterKeyProvider::default()),
            false,
        )
    }

    #[uniffi::constructor]
    pub fn new_degraded_fallback(data_dir: String) -> Result<Arc<Self>, MacFfiError> {
        Self::boot(
            BootMode::DegradedFallback,
            PathBuf::from(data_dir),
            None,
            None,
            Arc::new(keychain_store::MemoryMasterKeyProvider::default()),
            true,
        )
    }

    #[uniffi::constructor]
    pub fn new_in_memory_for_tests(data_dir: String) -> Result<Arc<Self>, MacFfiError> {
        Self::boot(
            BootMode::TestInMemory,
            PathBuf::from(data_dir),
            None,
            None,
            Arc::new(keychain_store::MemoryMasterKeyProvider::default()),
            false,
        )
    }

    pub fn shutdown(&self) {
        let _ = self
            .uds_server
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        drop(
            self.persist_tx
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take(),
        );
        if let Some(join) = self
            .persist_join
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            let _ = join.join();
        }
        self.sensitive_input_active.store(false, Ordering::Release);
        self.p2p_switch.set_sensitive_input_active(false);
        self.p2p_switch.apply_collaboration_config(false, false, false);
        self.pending_remote_clipboard
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let _ = self.personalization.flush();
        self.typing_speed.save(true);
    }

    pub fn save_typing_speed_if_due(&self) {
        if matches!(self.boot_mode, BootMode::Production | BootMode::TestInMemory) {
            let queued = self
                .persist_tx
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .is_some_and(|tx| tx.try_send(PersistJob::TypingSpeed).is_ok());
            if !queued {
                self.typing_speed.save(false);
            }
        }
    }

    pub fn new_session(self: &Arc<Self>) -> Arc<MacImeSession> {
        let cfg = self
            .config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut inner = DesktopInputSession::new(Arc::clone(&self.runtime), cfg);
        let full_width = *self
            .status_full_width
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        inner.set_full_width_mode(full_width);
        let _id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
        Arc::new(MacImeSession {
            engine: Arc::clone(self),
            inner: Mutex::new(inner),
            composition_started_at: Mutex::new(None),
        })
    }

    pub fn skin_tokens(&self, system_dark: bool) -> MacSkinTokens {
        let cfg = self
            .config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        Self::build_tokens(&cfg, &self.base_skin, system_dark)
    }

    pub fn skin_tokens_for(
        &self,
        skin_id: u8,
        theme_mode: u8,
        orientation: u8,
        ui_scale: u8,
        show_header_diagnostics: bool,
        system_dark: bool,
    ) -> MacSkinTokens {
        let mut cfg = self
            .config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        cfg.preferences.appearance.set_skin(skin_id);
        cfg.preferences.appearance.theme = theme_mode;
        cfg.preferences.appearance.orientation = orientation;
        cfg.preferences.appearance.ui_scale = ui_scale.clamp(
            ime_preferences::UI_SCALE_MIN,
            ime_preferences::UI_SCALE_MAX,
        );
        cfg.preferences.appearance.diagnostics = show_header_diagnostics;
        Self::build_tokens(&cfg, &self.base_skin, system_dark)
    }

    /// The label drawn beside the digits of the full (not compact) seven-segment readout; none for
    /// the dot matrix. `glass`, `preview_cpm` and `shown_cpm` match `render_speed_panel_rgba`'s.
    pub fn speed_panel_label(
        &self,
        system_dark: bool,
        glass: bool,
        preview_cpm: Option<u32>,
        shown_cpm: Option<u32>,
    ) -> Option<MacSpeedLabel> {
        let cfg = self
            .config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let dark = is_effective_dark(cfg.preferences.appearance.theme, system_dark);
        let panel = if dark {
            &cfg.preferences.appearance.speed_dark
        } else {
            &cfg.preferences.appearance.speed_light
        };
        let (cpm, _, phase) = self.speed_for_panel(preview_cpm, shown_cpm);
        let off = phase == SpeedPhase::Off || !is_speed_recording_enabled(&cfg);
        let PanelLook::Readout(style) = speed_readout::look_for(panel, dark, cfg.preferences.appearance.skin)
        else {
            return None;
        };
        let color = style.tier(cpm);
        let (rgb, alpha) = if glass {
            style.glass_label(color, off)
        } else {
            (style.label(color, off), 1.0)
        };
        let text = if phase == SpeedPhase::Summary { "区间" } else { "字/分" };
        Some(MacSpeedLabel {
            text: text.to_owned(),
            color: MacRgb { r: rgb[0], g: rgb[1], b: rgb[2] },
            alpha,
        })
    }

    /// `glass`: for the status bar's glass chrome (macOS 26+): no panel background, the readout
    /// in the speed tier colour. `preview_cpm`: draw this speed instead of the live reading (the
    /// settings preview). `narrow`: the readout without room for the 字/分 label (the host hides
    /// it); ignored for the dot matrix and when `compact`. `shown_cpm`: an animation frame of the
    /// live meter, the digits rolling toward the reading (today's best and the phase stay live).
    pub fn render_speed_panel_rgba(
        &self,
        system_dark: bool,
        compact: bool,
        scale_factor: f32,
        glass: bool,
        narrow: bool,
        preview_cpm: Option<u32>,
        shown_cpm: Option<u32>,
    ) -> MacRgbaFrame {
        let cfg = self
            .config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let dark = is_effective_dark(cfg.preferences.appearance.theme, system_dark);
        let panel = if dark {
            &cfg.preferences.appearance.speed_dark
        } else {
            &cfg.preferences.appearance.speed_light
        };
        let reading = self.typing_speed.reading();
        let (cpm, today_best, phase) = self.speed_for_panel(preview_cpm, shown_cpm);
        let off = phase == SpeedPhase::Off || !is_speed_recording_enabled(&cfg);
        let frame = match speed_readout::look_for(panel, dark, cfg.preferences.appearance.skin) {
            PanelLook::Readout(style) if glass => render_readout_panel_rgba_transparent(
                style,
                cpm,
                today_best,
                off,
                compact,
                narrow,
                scale_factor,
            ),
            PanelLook::Readout(style) => render_readout_panel_rgba(
                style,
                cpm,
                today_best,
                off,
                compact,
                narrow,
                scale_factor,
            ),
            PanelLook::Matrix => {
                let (history, best): ([u32; 15], u32) = match preview_cpm {
                    Some(sample) => (
                        [0, 24, 38, 52, 66, 74, 62, 80, 96, 112, 132, 118, 94, 82, sample],
                        sample.max(132),
                    ),
                    None => (reading.history, reading.today_best),
                };
                let rows: Vec<u8> = history
                    .iter()
                    .map(|&v| matrix_rows(v as f32, best))
                    .collect();
                if glass {
                    render_matrix_dots_rgba_transparent(&rows, compact, scale_factor)
                } else {
                    render_matrix_dots_rgba(&rows, compact, scale_factor)
                }
            }
        };
        MacRgbaFrame {
            width: frame.width,
            height: frame.height,
            rgba: frame.rgba,
        }
    }

    pub fn render_speed_matrix_rgba(&self, compact: bool, scale_factor: f32) -> MacRgbaFrame {
        let reading = self.typing_speed.reading();
        let rows: Vec<u8> = reading
            .history
            .iter()
            .map(|&v| matrix_rows(v as f32, reading.today_best))
            .collect();
        let frame = render_matrix_dots_rgba(&rows, compact, scale_factor);
        MacRgbaFrame {
            width: frame.width,
            height: frame.height,
            rgba: frame.rgba,
        }
    }

    pub fn config_json(&self) -> String {
        let cfg = self
            .config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        serde_json::to_string_pretty(&cfg).unwrap_or_else(|_| "{}".to_owned())
    }

    pub fn update_config_json(&self, json: String) -> Result<(), MacFfiError> {
        self.update_config_json_checked(json, None)
    }

    pub fn status_bar_snapshot(&self, system_dark: bool) -> MacStatusBarSnapshot {
        let cfg = self
            .config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let (chinese_mode, full_width, chinese_punctuation, traditional) = *self
            .live_session_mode
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dark = is_effective_dark(cfg.preferences.appearance.theme, system_dark);
        let speed_panel = if dark {
            &cfg.preferences.appearance.speed_dark
        } else {
            &cfg.preferences.appearance.speed_light
        };
        let speed_is_matrix = matches!(
            speed_readout::look_for(speed_panel, dark, cfg.preferences.appearance.skin),
            PanelLook::Matrix
        );
        let reading = self.typing_speed.reading();
        let summary = self.typing_speed.summary();
        let speed_off = reading.phase == SpeedPhase::Off || !is_speed_recording_enabled(&cfg);
        let pos = cfg.preferences.toolbar.position.unwrap_or([0, 0]);
        let work = cfg.preferences.toolbar.position_work_area.unwrap_or([0, 0, 0, 0]);
        MacStatusBarSnapshot {
            chinese_mode,
            full_width,
            chinese_punctuation,
            traditional,
            skin_id: cfg.preferences.appearance.skin,
            theme_mode: cfg.preferences.appearance.theme,
            visible: cfg.preferences.toolbar.visible,
            collapsed: cfg.preferences.toolbar.collapsed,
            remember_position: cfg.preferences.toolbar.remember_position,
            speedometer: cfg.preferences.toolbar.speedometer,
            show_punctuation: cfg.preferences.toolbar.punctuation,
            show_mode_icon: cfg.preferences.toolbar.mode_icon,
            show_mode_text: cfg.preferences.toolbar.mode_text,
            show_settings_button: cfg.preferences.toolbar.settings_button,
            position_x: pos[0],
            position_y: pos[1],
            has_saved_position: cfg.preferences.toolbar.position.is_some(),
            has_saved_work_area: cfg.preferences.toolbar.position_work_area.is_some(),
            saved_work_left: work[0],
            saved_work_bottom: work[1],
            saved_work_right: work[2],
            saved_work_top: work[3],
            cpm: reading.cpm,
            today_units: reading.today_units,
            today_best_cpm: reading.today_best,
            speed_is_matrix,
            speed_off,
            horizontal_candidates: cfg.preferences.appearance.orientation == 1
                && !cfg.preferences.appearance.diagnostics,
            today_active_ms: summary.today.active_ms,
            all_time_best_cpm: summary.best_cpm,
            recent_cpm_samples: reading.history.to_vec(),
        }
    }

    pub fn set_status_field(
        &self,
        field: String,
        value: bool,
        int_value: Option<u8>,
    ) -> Result<(), MacFfiError> {
        if field == "full_width" {
            *self
                .status_full_width
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = value;
            self.live_session_mode
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .1 = value;
            return Ok(());
        }
        self.mutate_config(|cfg| {
            match field.as_str() {
                "chinese_mode" => {
                    cfg.chinese_mode = value;
                    self.live_session_mode
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .0 = value;
                }
                "chinese_punctuation" => {
                    cfg.full_width_punctuation = value;
                    self.live_session_mode
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .2 = value;
                }
                "traditional" => {
                    cfg.traditional = value;
                    self.live_session_mode
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .3 = value;
                }
                "skin" => {
                    if let Some(s) = int_value {
                        cfg.preferences.appearance.set_skin(s);
                    }
                }
                "toolbar_visible" => {
                    cfg.preferences.toolbar.visible = value;
                }
                "toolbar_collapsed" => {
                    cfg.preferences.toolbar.collapsed = value;
                }
                "orientation" => {
                    let horiz = int_value.map_or(value, |v| v != 0);
                    cfg.preferences.appearance.orientation = u8::from(horiz);
                    if horiz {
                        cfg.preferences.appearance.diagnostics = false;
                    }
                }
                _ => return Ok(false),
            }
            Ok(true)
        })
    }

    pub fn save_toolbar_position(&self, x: i32, y: i32) -> Result<(), MacFfiError> {
        self.mutate_config(|cfg| {
            cfg.preferences.toolbar.position = Some([x, y]);
            Ok(true)
        })
    }

    pub fn save_toolbar_position_in_work_area(
        &self,
        x: i32,
        y: i32,
        work_left: i32,
        work_bottom: i32,
        work_right: i32,
        work_top: i32,
        dpi: u16,
    ) -> Result<(), MacFfiError> {
        self.mutate_config(|cfg| {
            cfg.preferences.toolbar.position = Some([x, y]);
            cfg.preferences.toolbar.position_work_area =
                if work_right > work_left && work_top > work_bottom {
                    Some([work_left, work_bottom, work_right, work_top])
                } else {
                    None
                };
            cfg.preferences.toolbar.position_dpi = (48..=960).contains(&dpi).then_some(dpi);
            Ok(true)
        })
    }

    /// Whether local clipboard changes would be sent anywhere: the phone listener runs and
    /// clipboard sync is on. The host reads the pasteboard only while this is true.
    pub fn clipboard_sync_active(&self) -> bool {
        self.p2p_switch.listen_addr().is_some() && self.p2p_switch.clipboard_sync_enabled()
    }

    /// Synchronizes macOS `SecureEventInput` sensitive-field state with the P2P bridge so
    /// clipboard sync and background CRDT mutations are suspended during password entry.
    pub fn set_sensitive_input_context(&self, active: bool) {
        self.sensitive_input_active.store(active, Ordering::Release);
        self.p2p_switch.set_sensitive_input_active(active);
        if active {
            self.pending_remote_clipboard
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
        }
    }

    /// Records a local sensitive clipboard item into the in-memory SHA-384 tombstone guard with
    /// zero network broadcast so exiting a password field never retroactively syncs it.
    pub fn tombstone_local_sensitive_clipboard_text(&self, text: String) {
        let text = Zeroizing::new(text);
        if text.is_empty() {
            return;
        }
        self.p2p_switch
            .tombstone_local_sensitive_clipboard_text(text.as_str());
    }

    pub fn push_local_clipboard_text(&self, text: String) {
        let text = Zeroizing::new(text);
        if self.sensitive_input_active.load(Ordering::Acquire) {
            if !text.is_empty() {
                self.p2p_switch
                    .tombstone_local_sensitive_clipboard_text(text.as_str());
            }
            return;
        }
        self.p2p_switch.push_local_clipboard_text(text.as_str());
    }

    pub fn take_pending_remote_clipboard(&self) -> Option<String> {
        if self.sensitive_input_active.load(Ordering::Acquire) {
            return None;
        }
        self.pending_remote_clipboard
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .map(|s| (*s).clone())
    }

    pub fn begin_pairing(&self, ttl_secs: u64, module_px: u32) -> Result<MacPairingQrFrame, MacFfiError> {
        self.ensure_collaboration_available()?;
        let ticket = self
            .p2p_switch
            .begin_pairing_window(Duration::from_secs(ttl_secs.clamp(30, 300)))?;
        let qr = render_pairing_qr_rgba(&ticket.uri, module_px.clamp(2, 16), 3)?;
        Ok(MacPairingQrFrame {
            uri: ticket.uri,
            fingerprint_short: ticket.fingerprint_short,
            listen_addr: ticket.listen_addr,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            width: qr.width,
            height: qr.height,
            rgba: qr.rgba,
        })
    }

    pub fn poll_pairing_json(&self) -> String {
        if !matches!(self.boot_mode, BootMode::Production | BootMode::TestInMemory) {
            return r#"{"state":"idle"}"#.to_owned();
        }
        let view = self.p2p_switch.poll_pairing_state();
        serde_json::to_string(&view).unwrap_or_else(|_| r#"{"state":"idle"}"#.to_owned())
    }

    pub fn respond_pairing(&self, request_id: u64, accept: bool) -> Result<(), MacFfiError> {
        self.ensure_collaboration_available()?;
        self.p2p_switch.respond_pairing(request_id, accept)?;
        Ok(())
    }

    pub fn cancel_pairing(&self) {
        self.p2p_switch.cancel_pairing();
    }

    pub fn p2p_state_json(&self) -> String {
        let local_pv = core_local_net_protocol_version();
        if matches!(self.boot_mode, BootMode::DegradedFallback) {
            return serde_json::json!({
                "net_protocol_version": local_pv,
                "status_line": "钥匙串不可用（安全降级模式）：已禁用多端协同与凭据写入。",
                "listen_addr": serde_json::Value::Null,
                "devices": [],
                "hub": serde_json::Value::Null,
                "degraded": true,
                "credentials_status": {
                    "state": "unavailable",
                    "found_version": serde_json::Value::Null,
                    "expected_version": local_pv,
                    "needs_repairing": false,
                    "needs_local_upgrade": false,
                    "message": "系统钥匙串不可用，安全降级模式下已禁止访问协同凭据。"
                },
            })
            .to_string();
        }
        if matches!(self.boot_mode, BootMode::PreviewOnly) {
            return serde_json::json!({
                "net_protocol_version": local_pv,
                "status_line": "预览模式：多端协同未启用。",
                "listen_addr": serde_json::Value::Null,
                "devices": [],
                "hub": serde_json::Value::Null,
                "degraded": false,
                "credentials_status": {
                    "state": "not_initialized",
                    "found_version": serde_json::Value::Null,
                    "expected_version": local_pv,
                    "needs_repairing": false,
                    "needs_local_upgrade": false,
                    "message": ""
                },
            })
            .to_string();
        }
        let creds_path = self.data_dir.join("p2p-credentials.cnimemc2");
        let creds_bak = self.data_dir.join("p2p-credentials.cnimemc2.bak");
        let creds_status = self
            .keychain_creds_store
            .as_ref()
            .map_or(CredentialsStoreStatus::NotInitialized, |store| {
                store.inspect_credentials_status(&creds_path)
            });
        let (creds_status_json, override_status_line) = match &creds_status {
            CredentialsStoreStatus::NotInitialized => (
                serde_json::json!({
                    "state": "not_initialized",
                    "found_version": serde_json::Value::Null,
                    "expected_version": local_pv,
                    "needs_repairing": false,
                    "needs_local_upgrade": false,
                    "message": ""
                }),
                None,
            ),
            CredentialsStoreStatus::CompatibleV2 => (
                serde_json::json!({
                    "state": "ok",
                    "found_version": local_pv,
                    "expected_version": local_pv,
                    "needs_repairing": false,
                    "needs_local_upgrade": false,
                    "message": ""
                }),
                None,
            ),
            CredentialsStoreStatus::LegacyNeedsRepairing {
                found_version,
                expected_version,
                reason,
            } => (
                serde_json::json!({
                    "state": "legacy_needs_repairing",
                    "found_version": found_version,
                    "expected_version": expected_version,
                    "needs_repairing": true,
                    "needs_local_upgrade": false,
                    "message": reason
                }),
                Some(reason.clone()),
            ),
            CredentialsStoreStatus::IncompatibleFuture {
                found_version,
                expected_version,
                reason,
            } => (
                serde_json::json!({
                    "state": "incompatible_future",
                    "found_version": found_version,
                    "expected_version": expected_version,
                    "needs_repairing": false,
                    "needs_local_upgrade": true,
                    "message": reason
                }),
                Some(reason.clone()),
            ),
            CredentialsStoreStatus::Corrupted { reason } => (
                serde_json::json!({
                    "state": "corrupted",
                    "found_version": serde_json::Value::Null,
                    "expected_version": local_pv,
                    "needs_repairing": false,
                    "needs_local_upgrade": false,
                    "message": reason
                }),
                None,
            ),
            CredentialsStoreStatus::Unavailable { reason } => (
                serde_json::json!({
                    "state": "unavailable",
                    "found_version": serde_json::Value::Null,
                    "expected_version": local_pv,
                    "needs_repairing": false,
                    "needs_local_upgrade": false,
                    "message": reason
                }),
                None,
            ),
        };
        let has_creds_or_listening =
            self.p2p_switch.listen_addr().is_some() || creds_path.exists() || creds_bak.exists();
        let is_version_incompatible = matches!(
            creds_status,
            CredentialsStoreStatus::LegacyNeedsRepairing { .. }
                | CredentialsStoreStatus::IncompatibleFuture { .. }
        );
        let devices: Vec<serde_json::Value> = if has_creds_or_listening && !is_version_incompatible {
            self.p2p_switch
                .list_paired_phones()
                .unwrap_or_default()
                .into_iter()
                .map(|d| {
                    serde_json::json!({
                        "device_id_hex": d.device_id_hex,
                        "device_name": d.device_name,
                        "platform": d.platform,
                        "fingerprint_short": d.fingerprint_short,
                        "protocol_version": CNIME_NET_PROTOCOL_VERSION,
                    })
                })
                .collect()
        } else {
            Vec::new()
        };
        let hub = if has_creds_or_listening && !is_version_incompatible {
            self.p2p_switch.hub_account_status().ok()
        } else {
            None
        };
        let listen_addr = self.p2p_switch.listen_addr().map(|a| a.to_string());
        let status_line = override_status_line.unwrap_or_else(|| self.p2p_switch.status_line());
        serde_json::json!({
            "net_protocol_version": local_pv,
            "status_line": status_line,
            "listen_addr": listen_addr,
            "devices": devices,
            "hub": hub,
            "degraded": false,
            "credentials_status": creds_status_json,
        })
        .to_string()
    }

    pub fn reset_legacy_credentials(&self) -> Result<bool, MacFfiError> {
        self.ensure_collaboration_available()?;
        let Some(ref store) = self.keychain_creds_store else {
            return Ok(false);
        };
        let creds_path = self.data_dir.join("p2p-credentials.cnimemc2");
        self.sensitive_input_active.store(false, Ordering::Release);
        self.p2p_switch.set_sensitive_input_active(false);
        self.p2p_switch.apply_collaboration_config(false, false, false);
        let reset_res = store.reset_legacy_credentials(&creds_path);
        let (listen, clip, port_mapping) = {
            let cfg = self.config.read().unwrap_or_else(PoisonError::into_inner);
            (
                cfg.preferences.collaboration.listen,
                cfg.preferences.collaboration.clipboard_sync,
                cfg.preferences.collaboration.port_mapping,
            )
        };
        if listen {
            self.p2p_switch
                .apply_collaboration_config(true, clip, port_mapping);
            if self.sensitive_input_active.load(Ordering::Acquire) {
                self.p2p_switch.set_sensitive_input_active(true);
            }
        }
        Ok(reset_res?)
    }

    pub fn unpair_phone(&self, device_id_hex: String) -> Result<bool, MacFfiError> {
        self.ensure_collaboration_available()?;
        Ok(self.p2p_switch.unpair_phone(&device_id_hex)?)
    }

    pub fn hub_start_link(&self) -> Result<String, MacFfiError> {
        self.ensure_collaboration_available()?;
        let listening = self
            .config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .preferences
            .collaboration
            .listen;
        if !listening {
            return Err(MacFfiError::from(
                "请先开启「允许已配对的手机连接」（局域网协同监听）后再登录 imehub 账号同步。".to_owned(),
            ));
        }
        let view = self.p2p_switch.start_hub_account_link()?;
        Ok(serde_json::to_string(&view).unwrap_or_else(|_| "{}".to_owned()))
    }

    pub fn hub_poll_link(&self) -> Result<String, MacFfiError> {
        self.ensure_collaboration_available()?;
        let view = self.p2p_switch.poll_hub_account_link()?;
        Ok(serde_json::to_string(&view).unwrap_or_else(|_| "{}".to_owned()))
    }

    pub fn hub_unlink(&self) -> Result<bool, MacFfiError> {
        self.ensure_collaboration_available()?;
        Ok(self.p2p_switch.unlink_hub_account()?)
    }

    pub fn hub_refresh_directory(&self) -> Result<String, MacFfiError> {
        self.ensure_collaboration_available()?;
        let res = self.p2p_switch.request_hub_directory_refresh()?;
        Ok(serde_json::to_string(&res)
            .unwrap_or_else(|_| r#"{"status":"not_running"}"#.to_owned()))
    }

    pub fn respond_pending_lua(
        &self,
        accept: bool,
        expected_sha384_hex: String,
    ) -> Result<bool, MacFfiError> {
        self.ensure_collaboration_available()?;
        let applied = self
            .p2p_switch
            .respond_pending_lua(accept, &expected_sha384_hex)?;
        Ok(applied)
    }

    pub fn speed_summary_json(&self) -> String {
        let summary = self.typing_speed.summary();
        let reading = self.typing_speed.reading();
        serde_json::json!({
            "menu_line": summary.menu_line(),
            "settings_line": summary.settings_line(),
            "cpm": reading.cpm,
            "today_units": summary.today.units,
            "today_active_ms": summary.today.active_ms,
            "today_best_cpm": summary.today.best_cpm,
            "best_cpm": summary.best_cpm,
            "recorded": summary.recorded,
        })
        .to_string()
    }

    pub fn control_socket_path(&self) -> String {
        resolve_control_socket_path(&self.data_dir)
            .to_string_lossy()
            .into_owned()
    }

    pub fn apply_data_action_json(&self, action_json: String) -> Result<String, MacFfiError> {
        let action: DataActionPayload = serde_json::from_str(&action_json)
            .map_err(|e| MacFfiError::from(format!("无效的数据操作：{e}")))?;
        match action {
            DataActionPayload::AddPhrase { code, text } => {
                let code = code.trim().to_owned();
                let text = text.trim().to_owned();
                if !ime_preferences::is_valid_phrase_code(&code)
                    || text.is_empty()
                    || text.chars().count() > 64
                    || text.chars().any(char::is_control)
                {
                    return Err(MacFfiError::from(
                        "短语输入码须为小写字母或以 / 开头的字母数字编码，文字须为1至64字".to_owned(),
                    ));
                }
                self.mutate_config(|cfg| {
                    if cfg
                        .preferences
                        .phrases
                        .iter()
                        .any(|p| p.code == code && p.text == text)
                    {
                        return Err(MacFfiError::from("该短语已存在".to_owned()));
                    }
                    if cfg.preferences.phrases.len() >= ime_preferences::MAX_PHRASES {
                        return Err(MacFfiError::from(format!(
                            "自定义短语数量已达上限（最多 {} 条）",
                            ime_preferences::MAX_PHRASES
                        )));
                    }
                    cfg.preferences.phrases.push(Phrase { code, text });
                    Ok(true)
                })?;
                Ok(r#"{"status":"added"}"#.to_owned())
            }
            DataActionPayload::RemovePhrase { index } => {
                self.mutate_config(|cfg| {
                    if index >= cfg.preferences.phrases.len() {
                        return Err(MacFfiError::from("短语索引超出范围".to_owned()));
                    }
                    cfg.preferences.phrases.remove(index);
                    Ok(true)
                })?;
                Ok(r#"{"status":"removed"}"#.to_owned())
            }
            DataActionPayload::ImportPhrasesJson { phrases } => {
                let mut added = 0_usize;
                self.mutate_config(|cfg| {
                    let mut existing: BTreeMap<(String, String), ()> = cfg
                        .preferences
                        .phrases
                        .iter()
                        .map(|p| ((p.code.clone(), p.text.clone()), ()))
                        .collect();
                    for raw in phrases {
                        if cfg.preferences.phrases.len() >= ime_preferences::MAX_PHRASES {
                            break;
                        }
                        let code = raw.code.trim().to_owned();
                        let text = raw.text.trim().to_owned();
                        if !ime_preferences::is_valid_phrase_code(&code)
                            || text.is_empty()
                            || text.chars().count() > 64
                            || text.chars().any(char::is_control)
                        {
                            continue;
                        }
                        let p = Phrase { code, text };
                        if existing.insert((p.code.clone(), p.text.clone()), ()).is_none() {
                            cfg.preferences.phrases.push(p);
                            added += 1;
                        }
                    }
                    Ok(added > 0)
                })?;
                Ok(serde_json::json!({ "status": "imported", "added": added }).to_string())
            }
            DataActionPayload::ClearLearning => {
                self.personalization.clear_learning()?;
                Ok(r#"{"status":"cleared"}"#.to_owned())
            }
            DataActionPayload::UndoLearning => {
                let undone = self.personalization.undo_learning()?;
                Ok(serde_json::json!({ "status": "ok", "undone": undone }).to_string())
            }
            DataActionPayload::ClearTypingSpeed => {
                self.typing_speed.clear()?;
                Ok(r#"{"status":"cleared"}"#.to_owned())
            }
            DataActionPayload::ExportBackup { path } => {
                let cfg = self
                    .config
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                let _ = self.personalization.flush();
                let snap = self.personalization.full_snapshot();
                let raw = snap.encode_snapshot()?;
                let env = BackupEnvelope {
                    schema: BACKUP_MAGIC.to_owned(),
                    created_unix_ms: SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0),
                    configuration: cfg,
                    user_data_b64: encode_base64(&raw),
                };
                let bytes = serde_json::to_vec_pretty(&env)
                    .map_err(|e| MacFfiError::from(e.to_string()))?;
                let target = Path::new(&path);
                if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
                    fs::create_dir_all(parent)?;
                }
                let seq = CONFIG_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
                let tmp = target.with_extension(format!("cnimebak.tmp-{}-{seq}", std::process::id()));
                let write_res = (|| -> io::Result<()> {
                    use std::io::Write;
                    let mut opts = fs::OpenOptions::new();
                    opts.write(true).create_new(true);
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::OpenOptionsExt;
                        opts.mode(0o600);
                    }
                    let mut f = opts.open(&tmp)?;
                    f.write_all(&bytes)?;
                    f.sync_all()?;
                    Ok(())
                })();
                if let Err(err) = write_res {
                    let _ = fs::remove_file(&tmp);
                    return Err(err.into());
                }
                if let Err(err) = fs::rename(&tmp, target) {
                    let _ = fs::remove_file(&tmp);
                    return Err(err.into());
                }
                Ok(r#"{"status":"exported"}"#.to_owned())
            }
            DataActionPayload::ImportBackup { path } => {
                use std::io::Read;
                let target = Path::new(&path);
                let file = fs::File::open(target)?;
                let mut bytes = Vec::new();
                file.take(MAX_BACKUP_BYTES.saturating_add(1))
                    .read_to_end(&mut bytes)?;
                if bytes.len() as u64 > MAX_BACKUP_BYTES {
                    return Err(MacFfiError::from("备份文件过大（超过 32 MB 限制）".to_owned()));
                }
                let env: BackupEnvelope = serde_json::from_slice(&bytes)
                    .map_err(|e| MacFfiError::from(format!("备份格式无效：{e}")))?;
                if env.schema != BACKUP_MAGIC {
                    return Err(MacFfiError::from("不支持的备份文件版本".to_owned()));
                }
                // Never allow imported external backups to silently activate network listening,
                // clipboard sync, or router port mapping.
                let mut imported_cfg = env.configuration;
                imported_cfg.preferences.collaboration.listen = false;
                imported_cfg.preferences.collaboration.clipboard_sync = false;
                imported_cfg.preferences.collaboration.port_mapping = false;
                imported_cfg
                    .validate()
                    .map_err(|e| MacFfiError::from(format!("备份配置无效：{e}")))?;
                let raw = decode_base64(&env.user_data_b64)?;
                let mut restored = UserData::decode_snapshot(&raw)?;
                // Rotate store_id across all backend modes (including in-memory/degraded) so
                // backup restore can never roll back causal sync watermarks.
                restored.rotate_store_id();
                let previous_cfg = self
                    .config
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                self.apply_config_internal(imported_cfg)?;
                if let Err(err) = self.personalization.replace_snapshot(restored) {
                    let _ = self.apply_config_internal(previous_cfg);
                    return Err(err.into());
                }
                Ok(r#"{"status":"imported"}"#.to_owned())
            }
        }
    }
}

impl ControlDispatcher for MacImeEngine {
    fn handle_control(&self, req: ControlRequest) -> ControlResponse {
        match req {
            ControlRequest::GetSnapshot => {
                let snap = serde_json::json!({
                    "config": serde_json::from_str::<serde_json::Value>(&self.config_json()).unwrap_or_default(),
                    "speed": serde_json::from_str::<serde_json::Value>(&self.speed_summary_json()).unwrap_or_default(),
                    "p2p": serde_json::from_str::<serde_json::Value>(&self.p2p_state_json()).unwrap_or_default(),
                    "status": {
                        "user_data_path": self.user_data_path.to_string_lossy(),
                        "prefs_path": self.prefs_path.to_string_lossy(),
                        "control_socket": self.control_socket_path(),
                    }
                });
                ControlResponse::success(snap.to_string())
            }
            ControlRequest::SaveConfig {
                config_json,
                expected_revision,
            } => match self.update_config_json_checked(config_json, expected_revision) {
                Ok(()) => ControlResponse::success(self.config_json()),
                Err(e) => ControlResponse::failure(e),
            },
            ControlRequest::ApplyDataAction { action_json } => {
                match self.apply_data_action_json(action_json) {
                    Ok(res) => ControlResponse::success(res),
                    Err(e) => ControlResponse::failure(e),
                }
            }
            ControlRequest::GetSpeedSummary => ControlResponse::success(self.speed_summary_json()),
            ControlRequest::GetP2pState => ControlResponse::success(self.p2p_state_json()),
            ControlRequest::P2pAction { action_json } => {
                match serde_json::from_str::<P2pActionPayload>(&action_json) {
                    Ok(P2pActionPayload::StartPairing {
                        ttl_secs,
                        module_px,
                    }) => match self.begin_pairing(ttl_secs, module_px) {
                        Ok(qr) => ControlResponse::success(
                            serde_json::json!({
                                "uri": qr.uri,
                                "fingerprint_short": qr.fingerprint_short,
                                "listen_addr": qr.listen_addr,
                                "protocol_version": qr.protocol_version,
                                "width": qr.width,
                                "height": qr.height,
                                "rgba_b64": encode_base64(&qr.rgba),
                            })
                            .to_string(),
                        ),
                        Err(e) => ControlResponse::failure(e),
                    },
                    Ok(P2pActionPayload::PollPairing) => {
                        ControlResponse::success(self.poll_pairing_json())
                    }
                    Ok(P2pActionPayload::RespondPairing { request_id, accept }) => {
                        match self.respond_pairing(request_id, accept) {
                            Ok(()) => ControlResponse::success(r#"{"ok":true}"#.to_owned()),
                            Err(e) => ControlResponse::failure(e),
                        }
                    }
                    Ok(P2pActionPayload::CancelPairing) => {
                        self.cancel_pairing();
                        ControlResponse::success(r#"{"ok":true}"#.to_owned())
                    }
                    Ok(P2pActionPayload::UnpairDevice { device_id_hex }) => {
                        match self.unpair_phone(device_id_hex) {
                            Ok(removed) => {
                                ControlResponse::success(serde_json::json!({"removed": removed}).to_string())
                            }
                            Err(e) => ControlResponse::failure(e),
                        }
                    }
                    Ok(P2pActionPayload::StartHubLink) => match self.hub_start_link() {
                        Ok(s) => ControlResponse::success(s),
                        Err(e) => ControlResponse::failure(e),
                    },
                    Ok(P2pActionPayload::PollHubLink) => match self.hub_poll_link() {
                        Ok(s) => ControlResponse::success(s),
                        Err(e) => ControlResponse::failure(e),
                    },
                    Ok(P2pActionPayload::UnlinkHub) => match self.hub_unlink() {
                        Ok(b) => ControlResponse::success(serde_json::json!({"unlinked": b}).to_string()),
                        Err(e) => ControlResponse::failure(e),
                    },
                    Ok(P2pActionPayload::RefreshHubDirectory) => {
                        match self.hub_refresh_directory() {
                            Ok(s) => ControlResponse::success(s),
                            Err(e) => ControlResponse::failure(e),
                        }
                    }
                    Ok(P2pActionPayload::RespondLua {
                        accept,
                        expected_sha384_hex,
                    }) => match self.respond_pending_lua(accept, expected_sha384_hex) {
                        Ok(applied) => ControlResponse::success(
                            serde_json::json!({ "ok": true, "applied": applied }).to_string(),
                        ),
                        Err(e) => ControlResponse::failure(e),
                    },
                    Ok(P2pActionPayload::ResetLegacyCredentials) => {
                        match self.reset_legacy_credentials() {
                            Ok(reset) => ControlResponse::success(
                                serde_json::json!({ "ok": true, "reset": reset }).to_string(),
                            ),
                            Err(e) => ControlResponse::failure(e),
                        }
                    }
                    Ok(P2pActionPayload::InspectPairingQr { uri }) => {
                        let payload = match inspect_pairing_qr_version(uri) {
                            MacPairingQrVersionStatus::CompatibleV2 => serde_json::json!({
                                "status": "compatible_v2",
                                "local_pv": core_local_net_protocol_version(),
                            }),
                            MacPairingQrVersionStatus::RemoteTooOld {
                                local_pv,
                                remote_pv,
                            } => serde_json::json!({
                                "status": "remote_too_old",
                                "local_pv": local_pv,
                                "remote_pv": remote_pv,
                            }),
                            MacPairingQrVersionStatus::LocalTooOld {
                                local_pv,
                                remote_pv,
                            } => serde_json::json!({
                                "status": "local_too_old",
                                "local_pv": local_pv,
                                "remote_pv": remote_pv,
                            }),
                            MacPairingQrVersionStatus::Malformed { reason } => serde_json::json!({
                                "status": "malformed",
                                "local_pv": core_local_net_protocol_version(),
                                "reason": reason,
                            }),
                        };
                        ControlResponse::success(payload.to_string())
                    }
                    Err(e) => ControlResponse::failure(format!("无效的协同操作：{e}")),
                }
            }
            ControlRequest::SetStatusField {
                field,
                value,
                int_value,
            } => match self.set_status_field(field, value, int_value) {
                Ok(()) => ControlResponse::success(self.config_json()),
                Err(e) => ControlResponse::failure(e),
            },
        }
    }
}

/// Stateful per-IMK-controller input session backed by [`DesktopInputSession`].
#[derive(uniffi::Object)]
pub struct MacImeSession {
    engine: Arc<MacImeEngine>,
    inner: Mutex<DesktopInputSession>,
    composition_started_at: Mutex<Option<Instant>>,
}

impl MacImeSession {
    fn convert_outcome(&self, o: DesktopKeyOutcome, session: &DesktopInputSession) -> MacKeyOutcome {
        let mut comp_start = self
            .composition_started_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if session.is_composing() && comp_start.is_none() {
            *comp_start = Some(Instant::now());
        } else if !session.is_composing() && comp_start.is_some() {
            let ms = comp_start
                .take()
                .map(|t| u32::try_from(t.elapsed().as_millis()).unwrap_or(1000))
                .unwrap_or(100);
            self.engine.add_typing_units(o.committed_units, ms);
        } else if o.committed_units > 0 {
            self.engine.add_typing_units(o.committed_units, 120);
        }

        let v = session.view_state();
        let active_bundle = session.active_bundle_id().to_owned();
        *self
            .engine
            .live_session_mode
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = (
            v.chinese_mode,
            v.full_width_mode,
            v.chinese_punctuation,
            v.traditional,
        );

        let mut config_persisted = false;
        if o.chinese_mode_toggled {
            config_persisted = self.engine.record_app_mode(&active_bundle, v.chinese_mode);
        }
        if o.status_changed {
            *self
                .engine
                .status_full_width
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = v.full_width_mode;
            if !o.chinese_mode_toggled
                && !matches!(
                    self.engine.boot_mode,
                    BootMode::PreviewOnly | BootMode::DegradedFallback
                )
            {
                let mut mutated = false;
                let _ = self.engine.mutate_config_with_persist(
                    |cfg| {
                        let changed = cfg.full_width_punctuation != v.chinese_punctuation
                            || cfg.traditional != v.traditional;
                        cfg.full_width_punctuation = v.chinese_punctuation;
                        cfg.traditional = v.traditional;
                        mutated = changed;
                        Ok(changed)
                    },
                    true,
                );
                if mutated {
                    config_persisted = true;
                }
            }
        }
        MacKeyOutcome {
            handled: o.handled,
            commit_text: o.commit_text,
            delete_backward_chars: u32::try_from(o.delete_backward_chars).unwrap_or(u32::MAX),
            preedit_text: o.preedit_text,
            show_candidates: o.show_candidates,
            chinese_mode_toggled: o.chinese_mode_toggled,
            status_changed: o.status_changed || o.chinese_mode_toggled,
            config_persisted,
        }
    }
}

#[uniffi::export]
impl MacImeSession {
    pub fn activate_app(&self, bundle_id: String, system_dark: bool) -> MacStatusBarSnapshot {
        {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            inner.activate_app(&bundle_id);
            let v = inner.view_state();
            *self
                .engine
                .live_session_mode
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = (
                v.chinese_mode,
                v.full_width_mode,
                v.chinese_punctuation,
                v.traditional,
            );
        }
        self.engine.status_bar_snapshot(system_dark)
    }

    pub fn update_context(&self, left_context: String, right_context: String) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.update_context(&left_context, &right_context);
    }

    pub fn on_shift_flags(
        &self,
        shift_down: bool,
        other_modifiers: bool,
        is_right: bool,
    ) -> MacKeyOutcome {
        let side = if is_right {
            ShiftSide::Right
        } else {
            ShiftSide::Left
        };
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let out = inner.on_shift_flags(shift_down, other_modifiers, side, Instant::now());
        let outcome = self.convert_outcome(out, &inner);
        if outcome.chinese_mode_toggled {
            let v = inner.view_state();
            let bundle_id = inner.active_bundle_id().to_owned();
            inner.set_app_mode(&bundle_id, v.chinese_mode);
        }
        outcome
    }

    pub fn handle_key_event(&self, event: MacKeyEvent) -> MacKeyOutcome {
        let key = match event.kind {
            MacKeyKind::Char => {
                let ch = event.character.chars().next().unwrap_or('\0');
                DesktopKey::Char(ch)
            }
            MacKeyKind::KeypadChar => {
                let ch = event.character.chars().next().unwrap_or('\0');
                DesktopKey::KeypadChar(ch)
            }
            MacKeyKind::Space => DesktopKey::Space,
            MacKeyKind::Return => DesktopKey::Return,
            MacKeyKind::Backspace => DesktopKey::Backspace,
            MacKeyKind::Escape => DesktopKey::Escape,
            MacKeyKind::Tab => DesktopKey::Tab,
            MacKeyKind::Up => DesktopKey::Up,
            MacKeyKind::Down => DesktopKey::Down,
            MacKeyKind::Left => DesktopKey::Left,
            MacKeyKind::Right => DesktopKey::Right,
            MacKeyKind::PageUp => DesktopKey::PageUp,
            MacKeyKind::PageDown => DesktopKey::PageDown,
        };
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let out = inner.handle_key(DesktopKeyEvent {
            key,
            shift: event.shift,
            control: event.control,
            option: event.option,
            command: event.command,
        });
        let outcome = self.convert_outcome(out, &inner);
        if outcome.chinese_mode_toggled {
            let v = inner.view_state();
            let bundle_id = inner.active_bundle_id().to_owned();
            inner.set_app_mode(&bundle_id, v.chinese_mode);
        }
        outcome
    }

    pub fn candidate_view_model(&self) -> MacCandidateViewModel {
        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let view = inner.view_state();
        let visible = view.composing || view.next_word_active;
        let rows = view
            .page_rows
            .into_iter()
            .map(|r| MacCandidateRow {
                stable_id: r.stable_id,
                display_text: r.display_text,
                raw_text: r.raw_text,
                annotation: r.annotation,
                subtitle: r.subtitle,
                index_in_page: r.index_in_page as u32,
            })
            .collect();
        MacCandidateViewModel {
            visible,
            next_word_active: view.next_word_active,
            preedit_display: view.preedit_display,
            raw_pinyin: view.raw_pinyin,
            page_index: view.page_index as u32,
            total_pages: view.total_pages as u32,
            selected_in_page: view.selected_in_page as u32,
            has_prev_page: view.has_prev_page,
            has_next_page: view.has_next_page,
            rows,
        }
    }

    pub fn select_candidate(&self, index_in_page: u32) -> MacKeyOutcome {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let out = inner.select_candidate_at_page_index(index_in_page as usize);
        self.convert_outcome(out, &inner)
    }

    pub fn turn_page(&self, delta: i32) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.turn_page(delta as isize)
    }

    pub fn cancel_composition(&self) {
        *self
            .composition_started_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .cancel_composition();
    }

    pub fn status_bar_snapshot(&self, system_dark: bool) -> MacStatusBarSnapshot {
        self.engine.status_bar_snapshot(system_dark)
    }

    pub fn cancel_shift_tap(&self) {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .cancel_shift_tap();
    }

    pub fn clear_last_commit_snapshot(&self) {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear_last_commit_snapshot();
    }

    pub fn peek_reconvert_last_commit(&self) -> Option<MacReconvertPreview> {
        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner
            .peek_reconvert_last_commit()
            .and_then(|(committed_text, delete_utf16_len)| {
                let delete_utf16_len = u32::try_from(delete_utf16_len).ok()?;
                Some(MacReconvertPreview {
                    committed_text,
                    delete_utf16_len,
                })
            })
    }

    pub fn reconvert_last_commit(&self) -> MacKeyOutcome {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let out = inner.reconvert_last_commit();
        self.convert_outcome(out, &inner)
    }

    pub fn apply_status_field_sync(&self, field: String, value: bool) {
        let (active_bundle, chinese_mode) = {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            match field.as_str() {
                "chinese_mode" => inner.set_chinese_mode(value),
                "full_width" => inner.set_full_width_mode(value),
                "chinese_punctuation" => inner.set_chinese_punctuation(value),
                "traditional" => inner.set_traditional(value),
                _ => {}
            }
            let v = inner.view_state();
            *self
                .engine
                .live_session_mode
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = (
                v.chinese_mode,
                v.full_width_mode,
                v.chinese_punctuation,
                v.traditional,
            );
            let bundle = inner.active_bundle_id().to_owned();
            if field == "chinese_mode" {
                inner.set_app_mode(&bundle, value);
            }
            (bundle, v.chinese_mode)
        };
        if field == "chinese_mode" {
            self.engine.record_app_mode(&active_bundle, chinese_mode);
        }
    }

    pub fn set_chinese_mode(&self, enabled: bool) {
        self.apply_status_field_sync("chinese_mode".to_owned(), enabled);
        let _ = self
            .engine
            .set_status_field("chinese_mode".to_owned(), enabled, None);
    }

    pub fn set_full_width_mode(&self, enabled: bool) {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .set_full_width_mode(enabled);
        let _ = self
            .engine
            .set_status_field("full_width".to_owned(), enabled, None);
    }

    pub fn set_chinese_punctuation(&self, enabled: bool) {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .set_chinese_punctuation(enabled);
        let _ = self
            .engine
            .set_status_field("chinese_punctuation".to_owned(), enabled, None);
    }

    pub fn set_traditional(&self, enabled: bool) {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .set_traditional(enabled);
        let _ = self
            .engine
            .set_status_field("traditional".to_owned(), enabled, None);
    }

    pub fn reload_config(&self) {
        let cfg = self
            .engine
            .config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let full_width = *self
            .engine
            .status_full_width
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.apply_preferences(cfg);
        inner.set_full_width_mode(full_width);
        let v = inner.view_state();
        *self
            .engine
            .live_session_mode
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = (
            v.chinese_mode,
            v.full_width_mode,
            v.chinese_punctuation,
            v.traditional,
        );
    }
}

impl Drop for MacImeEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map_or(0_u32, u32::from);
        let b2 = chunk.get(2).copied().map_or(0_u32, u32::from);
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn decode_base64(input: &str) -> io::Result<Vec<u8>> {
    fn val(b: u8) -> Option<u32> {
        match b {
            b'A'..=b'Z' => Some(u32::from(b - b'A')),
            b'a'..=b'z' => Some(u32::from(b - b'a') + 26),
            b'0'..=b'9' => Some(u32::from(b - b'0') + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if !clean.len().is_multiple_of(4) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid base64 length",
        ));
    }
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for chunk in clean.chunks_exact(4) {
        let a = val(chunk[0])
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid base64"))?;
        let b = val(chunk[1])
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid base64"))?;
        let c = if chunk[2] == b'=' {
            None
        } else {
            Some(
                val(chunk[2])
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid base64"))?,
            )
        };
        let d = if chunk[3] == b'=' {
            None
        } else {
            Some(
                val(chunk[3])
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid base64"))?,
            )
        };
        let triple = (a << 18) | (b << 12) | (c.unwrap_or(0) << 6) | d.unwrap_or(0);
        out.push(((triple >> 16) & 0xFF) as u8);
        if c.is_some() {
            out.push(((triple >> 8) & 0xFF) as u8);
        }
        if d.is_some() {
            out.push((triple & 0xFF) as u8);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::uds_server::dispatch_control_line;

    fn temp_test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cnime-macos-ffi-{tag}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn engine_session_phrases_skin_tokens_speed_and_uds_dispatch() {
        let dir = temp_test_dir("e2e");
        let engine = MacImeEngine::new_in_memory_for_tests(dir.to_string_lossy().into_owned())
            .expect("boot engine");
        assert!(engine.status_bar_snapshot(false).speed_off);
        assert!(!engine.status_bar_snapshot(false).speed_is_matrix);

        // Add phrase via UDS dispatcher JSON
        let add_line = serde_json::json!({
            "op": "apply_data_action",
            "action_json": r#"{"action":"add_phrase","code":"cnpm","text":"码农输入法"}"#
        })
        .to_string();
        let reply = dispatch_control_line(engine.as_ref(), &add_line);
        let resp: ControlResponse = serde_json::from_str(&reply).unwrap();
        assert!(resp.ok);

        // Session composes custom phrase and converts to Traditional
        let session = engine.new_session();
        session.reload_config();
        session.set_traditional(true);
        for ch in ["c", "n", "p", "m"] {
            let out = session.handle_key_event(MacKeyEvent {
                kind: MacKeyKind::Char,
                character: ch.to_owned(),
                shift: false,
                control: false,
                option: false,
                command: false,
            });
            assert!(out.handled);
        }
        let vm = session.candidate_view_model();
        assert!(vm.visible);
        assert_eq!(vm.rows[0].display_text, "碼農輸入法");

        let commit = session.handle_key_event(MacKeyEvent {
            kind: MacKeyKind::Space,
            character: " ".to_owned(),
            shift: false,
            control: false,
            option: false,
            command: false,
        });
        assert_eq!(commit.commit_text.as_deref(), Some("碼農輸入法"));

        let snap = engine.status_bar_snapshot(false);
        assert!(snap.today_units > 0, "typing speed meter must count committed units");

        // Verify all 4 skins resolve cleanly with k_mac = 0.82 scaling and diagnostics forces vertical
        for skin in 0..=3 {
            let light = engine.skin_tokens_for(skin, 1, 0, 100, false, false);
            let dark_horiz = engine.skin_tokens_for(skin, 2, 1, 100, false, true);
            let dark_diag = engine.skin_tokens_for(skin, 2, 1, 100, true, true);
            assert!(
                (light.candidate_font_pt
                    - f64::from(ime_preferences::DEFAULT_CANDIDATE_SIZE) * K_MAC_PT_SCALE)
                    .abs()
                    < 0.5
            );
            assert!((light.text_left_pt - 14.0 * K_MAC_PT_SCALE).abs() < 0.01);
            assert!((light.selection_bar_width_pt - 3.0 * K_MAC_PT_SCALE).abs() < 0.01);
            assert!((light.selection_bar_height_pt - 16.0 * K_MAC_PT_SCALE).abs() < 0.01);
            let tone_light = ime_preferences::skins::skin(skin).tone(false);
            let cand_light = tone_light.candidate.expect("candidate colors");
            assert_eq!(
                (
                    light.selection_indicator.r,
                    light.selection_indicator.g,
                    light.selection_indicator.b,
                ),
                (
                    cand_light.selection_indicator[0],
                    cand_light.selection_indicator[1],
                    cand_light.selection_indicator[2],
                )
            );
            assert_eq!(
                (
                    light.selection_index.r,
                    light.selection_index.g,
                    light.selection_index.b,
                ),
                (
                    cand_light.selection_index[0],
                    cand_light.selection_index[1],
                    cand_light.selection_index[2],
                )
            );
            let (bf, bt) = tone_light.toolbar.badge.expect("badge");
            assert_eq!(
                (light.toolbar_badge_fill.r, light.toolbar_badge_fill.g, light.toolbar_badge_fill.b),
                (bf[0], bf[1], bf[2])
            );
            assert_eq!(
                (light.toolbar_badge_text.r, light.toolbar_badge_text.g, light.toolbar_badge_text.b),
                (bt[0], bt[1], bt[2])
            );
            let (ef, et) = tone_light.toolbar.badge_en.expect("badge_en");
            assert_eq!(
                (light.toolbar_badge_en_fill.r, light.toolbar_badge_en_fill.g, light.toolbar_badge_en_fill.b),
                (ef[0], ef[1], ef[2])
            );
            assert_eq!(
                (light.toolbar_badge_en_text.r, light.toolbar_badge_en_text.g, light.toolbar_badge_en_text.b),
                (et[0], et[1], et[2])
            );
            if skin == ime_preferences::SKIN_COSMIC {
                assert_eq!(light.decoration, "cosmic");
                assert_eq!(dark_horiz.decoration, "cosmic");
            } else {
                assert_eq!(light.decoration, "none");
            }
            assert_eq!(light.orientation, 0);
            assert_eq!(dark_horiz.orientation, 1);
            assert_eq!(dark_diag.orientation, 0);
        }

        // Verify ui_scale actually scales MacSkinTokens up to 200%
        let scale_100 = engine.skin_tokens_for(0, 1, 0, 100, false, false);
        let scale_150 = engine.skin_tokens_for(0, 1, 0, 150, false, false);
        let scale_200 = engine.skin_tokens_for(0, 1, 0, 200, false, false);
        assert_eq!(scale_200.ui_scale_pct, 200);
        assert!((scale_150.candidate_font_pt - scale_100.candidate_font_pt * 1.5).abs() < 0.01);
        assert!((scale_150.row_height_pt - scale_100.row_height_pt * 1.5).abs() < 0.01);
        assert!((scale_150.width_pt - scale_100.width_pt * 1.5).abs() < 0.01);

        // Terminal auto-English mode must survive unrelated config writes (drag position, skin switch)
        let term_snap = session.activate_app("com.apple.Terminal".to_owned(), false);
        assert!(!term_snap.chinese_mode);

        // Verify save_toolbar_position_in_work_area persists edge-docking metadata
        engine
            .save_toolbar_position_in_work_area(1600, 42, 0, 25, 1920, 1080, 192)
            .unwrap();
        let saved_snap = engine.status_bar_snapshot(false);
        assert!(saved_snap.has_saved_position);
        assert!(saved_snap.has_saved_work_area);
        assert!(!saved_snap.chinese_mode, "saving toolbar position must preserve session English mode");
        assert_eq!(
            (
                saved_snap.saved_work_left,
                saved_snap.saved_work_bottom,
                saved_snap.saved_work_right,
                saved_snap.saved_work_top
            ),
            (0, 25, 1920, 1080)
        );

        // Verify Frost/Ink SPEED_STYLE_SKIN and RGBA speed panel / matrix
        engine
            .set_status_field("skin".to_owned(), true, Some(2))
            .unwrap();
        session.reload_config();
        assert!(!engine.status_bar_snapshot(false).chinese_mode, "changing skin must preserve session English mode");
        let panel = engine.render_speed_panel_rgba(false, false, 2.0, false, false, None, None);
        assert_eq!(panel.rgba.len(), (panel.width * panel.height * 4) as usize);
        let matrix = engine.render_speed_matrix_rgba(false, 2.0);
        assert_eq!(matrix.rgba.len(), (matrix.width * matrix.height * 4) as usize);

        // Verify speed_off is false after typing, speed_is_matrix, and Dot Matrix preview_cpm rendering
        assert!(!engine.status_bar_snapshot(false).speed_off);
        assert!(!engine.status_bar_snapshot(false).speed_is_matrix);
        let mut cfg_json: serde_json::Value = serde_json::from_str(&engine.config_json()).unwrap();
        cfg_json["preferences"]["appearance"]["speed_light"]["style"] =
            serde_json::json!(ime_preferences::SPEED_STYLE_MATRIX);
        engine.update_config_json(cfg_json.to_string()).unwrap();
        assert!(engine.status_bar_snapshot(false).speed_is_matrix);
        let matrix_preview =
            engine.render_speed_panel_rgba(false, false, 2.0, true, true, Some(86), None);
        assert_eq!(
            matrix_preview.rgba.len(),
            (matrix_preview.width * matrix_preview.height * 4) as usize
        );
        assert!(
            matrix_preview
                .rgba
                .chunks_exact(4)
                .any(|px| px[3] == 255 && px[..3] == speed_readout::MATRIX_ROWS[0]),
            "dot matrix preview should render lit sample dots"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn backup_export_and_import_roundtrip() {
        let dir1 = temp_test_dir("bak1");
        let dir2 = temp_test_dir("bak2");
        let bak = dir1.join("export.cnimebak");

        let e1 = MacImeEngine::new_in_memory_for_tests(dir1.to_string_lossy().into_owned()).unwrap();
        let add = serde_json::json!({
            "action": "add_phrase",
            "code": "mac",
            "text": "苹果电脑"
        })
        .to_string();
        e1.apply_data_action_json(add).unwrap();
        let export = serde_json::json!({
            "action": "export_backup",
            "path": bak.to_string_lossy()
        })
        .to_string();
        e1.apply_data_action_json(export).unwrap();

        let e2 = MacImeEngine::new_in_memory_for_tests(dir2.to_string_lossy().into_owned()).unwrap();
        let e1_store_id = e1.personalization.full_snapshot().store_id_hex();
        let e2_store_id_before = e2.personalization.full_snapshot().store_id_hex();
        let import = serde_json::json!({
            "action": "import_backup",
            "path": bak.to_string_lossy()
        })
        .to_string();
        e2.apply_data_action_json(import).unwrap();
        assert!(e2.config_json().contains("苹果电脑"));
        let e2_store_id_after = e2.personalization.full_snapshot().store_id_hex();
        assert_ne!(
            e2_store_id_after, e1_store_id,
            "import_backup must rotate store_id away from exported source backup"
        );
        assert_ne!(
            e2_store_id_after, e2_store_id_before,
            "import_backup must rotate store_id away from prior local store_id"
        );

        let _ = fs::remove_dir_all(&dir1);
        let _ = fs::remove_dir_all(&dir2);
    }

    #[test]
    fn preview_only_has_zero_p2p_or_disk_side_effects() {
        let preview = MacImeEngine::new_preview_only().unwrap();
        let mut cfg: serde_json::Value = serde_json::from_str(&preview.config_json()).unwrap();
        cfg["preferences"]["collaboration"]["listen"] = serde_json::json!(true);
        cfg["preferences"]["collaboration"]["clipboard_sync"] = serde_json::json!(true);
        cfg["preferences"]["collaboration"]["port_mapping"] = serde_json::json!(true);
        preview.update_config_json(cfg.to_string()).unwrap();
        assert!(
            preview.p2p_switch.listen_addr().is_none(),
            "preview_only engine must never start P2P listener"
        );
        assert!(!preview.clipboard_sync_active());
    }

    #[test]
    fn degraded_fallback_never_touches_existing_user_data_file() {
        let dir = temp_test_dir("degraded");
        let ud_path = dir.join(USER_DATA_FILENAME);
        let sentinel = b"REAL-ENCRYPTED-USER-DATA-MUST-STAY-INTACT";
        fs::write(&ud_path, sentinel).unwrap();

        let fallback = MacImeEngine::new_degraded_fallback(dir.to_string_lossy().into_owned()).unwrap();
        let session = fallback.new_session();
        let _ = session.handle_key_event(MacKeyEvent {
            kind: MacKeyKind::Char,
            character: "a".to_owned(),
            shift: false,
            control: false,
            option: false,
            command: false,
        });
        fallback.shutdown();

        assert_eq!(fs::read(&ud_path).unwrap(), sentinel);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remember_app_mode_persists_per_app_and_engine_breaks_uds_cycle() {
        let dir = temp_test_dir("appmode");
        let engine = MacImeEngine::new_in_memory_for_tests(dir.to_string_lossy().into_owned()).unwrap();
        let s0 = engine.new_session();
        s0.activate_app("com.apple.TextEdit".to_owned(), false);
        let _ = s0.on_shift_flags(true, false, false);
        let unpersisted_tap = s0.on_shift_flags(false, false, false);
        assert!(unpersisted_tap.chinese_mode_toggled);
        assert!(unpersisted_tap.status_changed);
        assert!(
            !unpersisted_tap.config_persisted,
            "Shift-tap without remember_app_mode should not broadcast host config change"
        );
        drop(s0);

        let mut cfg: serde_json::Value = serde_json::from_str(&engine.config_json()).unwrap();
        cfg["preferences"]["general"]["remember_app_mode"] = serde_json::json!(true);
        engine.update_config_json(cfg.to_string()).unwrap();

        let session = engine.new_session();
        session.activate_app("com.apple.TextEdit".to_owned(), false);
        let _ = session.on_shift_flags(true, false, false);
        let tap = session.on_shift_flags(false, false, false);
        assert!(tap.chinese_mode_toggled);
        assert!(tap.config_persisted);

        let parsed_cfg: serde_json::Value = serde_json::from_str(&engine.config_json()).unwrap();
        assert_eq!(
            parsed_cfg["preferences"]["app_modes"]["com.apple.TextEdit"],
            serde_json::json!(false)
        );

        let s2 = engine.new_session();
        let snap_notes = s2.activate_app("com.apple.Notes".to_owned(), false);
        assert!(snap_notes.chinese_mode, "other apps keep default Chinese mode");
        let snap_te = s2.activate_app("com.apple.TextEdit".to_owned(), false);
        assert!(!snap_te.chinese_mode, "remembered English mode should be restored per bundle id");

        let weak = Arc::downgrade(&engine);
        engine.shutdown();
        drop(session);
        drop(s2);
        drop(engine);
        assert!(weak.upgrade().is_none(), "MacImeEngine should not leak via UdsControlServer Arc cycle");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn backup_restore_recovers_learning_after_clear_and_privacy_gates_speed() {
        let dir1 = temp_test_dir("restore1");
        let dir2 = temp_test_dir("restore2");
        let bak = dir1.join("full.cnimebak");

        let e1 = MacImeEngine::new_in_memory_for_tests(dir1.to_string_lossy().into_owned()).unwrap();
        e1.personalization.record_next_word_pair("码农", "编程");
        let _ = e1.personalization.flush();
        assert_eq!(e1.personalization.full_snapshot().next_word_pair_count(), 1);

        // Temporarily disabling privacy.learning must not hide learned data during backup export.
        let mut cfg1: serde_json::Value = serde_json::from_str(&e1.config_json()).unwrap();
        cfg1["preferences"]["privacy"]["learning"] = serde_json::json!(false);
        e1.update_config_json(cfg1.to_string()).unwrap();

        let export = serde_json::json!({
            "action": "export_backup",
            "path": bak.to_string_lossy()
        })
        .to_string();
        e1.apply_data_action_json(export).unwrap();

        let e2 = MacImeEngine::new_in_memory_for_tests(dir2.to_string_lossy().into_owned()).unwrap();
        e2.personalization.record_next_word_pair("临时", "数据");
        e2.apply_data_action_json(r#"{"action":"clear_learning"}"#.to_owned())
            .unwrap();
        assert_eq!(e2.personalization.full_snapshot().next_word_pair_count(), 0);
        assert!(e2.personalization.full_snapshot().clear_epoch() > 0);

        let import = serde_json::json!({
            "action": "import_backup",
            "path": bak.to_string_lossy()
        })
        .to_string();
        e2.apply_data_action_json(import).unwrap();
        assert_eq!(
            e2.personalization.full_snapshot().next_word_pair_count(),
            1,
            "snapshot restore must recover learned data even after local clear_learning"
        );
        let preds = e2.personalization.full_snapshot().predict_next_word_pairs(
            "码农",
            ime_desktop_engine::pipeline::current_learning_time_bucket(),
            5,
        );
        assert_eq!(preds.first().map(|(w, _)| w.as_str()), Some("编程"));

        // Privacy observations toggle gates typing speed counting & display.
        let mut cfg2: serde_json::Value = serde_json::from_str(&e2.config_json()).unwrap();
        cfg2["preferences"]["privacy"]["observations"] = serde_json::json!(false);
        cfg2["preferences"]["phrases"] = serde_json::json!([{"code": "mac", "text": "苹果电脑"}]);
        e2.update_config_json(cfg2.to_string()).unwrap();
        assert!(e2.status_bar_snapshot(false).speed_off);

        let units_before = e2.status_bar_snapshot(false).today_units;
        let s = e2.new_session();
        for ch in ["m", "a", "c"] {
            let _ = s.handle_key_event(MacKeyEvent {
                kind: MacKeyKind::Char,
                character: ch.to_owned(),
                shift: false,
                control: false,
                option: false,
                command: false,
            });
        }
        let _ = s.handle_key_event(MacKeyEvent {
            kind: MacKeyKind::Space,
            character: " ".to_owned(),
            shift: false,
            control: false,
            option: false,
            command: false,
        });
        assert_eq!(
            e2.status_bar_snapshot(false).today_units,
            units_before,
            "observations=false must stop recording typing speed units"
        );
        e2.save_typing_speed_if_due();

        // Sanitize invalid offline phrase instead of deadlocking future mutate_config writes.
        let dirty_dir = temp_test_dir("sanitize");
        let dirty_prefs = dirty_dir.join(PREFS_FILENAME);
        let mut dirty_cfg = Configuration::default();
        dirty_cfg.preferences.phrases.push(Phrase {
            code: "123".to_owned(),
            text: "坏词".to_owned(),
        });
        dirty_cfg.preferences.phrases.push(Phrase {
            code: "good".to_owned(),
            text: "好词".to_owned(),
        });
        save_configuration_atomic(&dirty_prefs, &dirty_cfg).unwrap();
        let cleaned = load_configuration_or_default(&dirty_prefs);
        cleaned.validate().unwrap();
        assert_eq!(cleaned.preferences.phrases.len(), 1);
        assert_eq!(cleaned.preferences.phrases[0].code, "good");

        let _ = fs::remove_dir_all(&dir1);
        let _ = fs::remove_dir_all(&dir2);
        let _ = fs::remove_dir_all(&dirty_dir);
    }

    #[test]
    fn slash_phrases_survive_reload_cap_enforced_and_full_width_preserved() {
        let dir = temp_test_dir("stage4-checks");
        let engine =
            MacImeEngine::new_in_memory_for_tests(dir.to_string_lossy().into_owned()).unwrap();

        let err = engine
            .apply_data_action_json(r#"{"action":"add_phrase","code":"bad 123","text":"无效"}"#.to_owned())
            .unwrap_err();
        assert!(err.to_string().contains("短语"));

        engine
            .apply_data_action_json(r#"{"action":"add_phrase","code":"/mail","text":"dev@example.com"}"#.to_owned())
            .unwrap();
        let reloaded_cfg = load_configuration_or_default(&dir.join(PREFS_FILENAME));
        assert!(
            reloaded_cfg
                .preferences
                .phrases
                .iter()
                .any(|p| p.code == "/mail" && p.text == "dev@example.com"),
            "valid /slash phrase code must survive load_configuration_or_default"
        );

        let batch: Vec<Phrase> = (0..(ime_preferences::MAX_PHRASES + 50))
            .map(|i| Phrase {
                code: format!("/k{i}"),
                text: format!("词条{i}"),
            })
            .collect();
        let import_payload = serde_json::json!({
            "action": "import_phrases_json",
            "phrases": batch,
        });
        engine
            .apply_data_action_json(import_payload.to_string())
            .unwrap();
        let after_import: Configuration = serde_json::from_str(&engine.config_json()).unwrap();
        assert_eq!(after_import.preferences.phrases.len(), ime_preferences::MAX_PHRASES);

        let session = engine.new_session();
        engine
            .set_status_field("full_width".to_owned(), true, None)
            .unwrap();
        session.reload_config();
        assert!(engine.status_bar_snapshot(false).full_width);
        assert!(session.status_bar_snapshot(false).full_width);

        engine.add_typing_units(3, 500);
        assert_eq!(engine.status_bar_snapshot(false).today_units, 3);

        engine.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reconvert_two_phase_peek_surrogate_utf16_clear_and_toggle_gate() {
        let dir = temp_test_dir("reconvert");
        let engine =
            MacImeEngine::new_in_memory_for_tests(dir.to_string_lossy().into_owned()).unwrap();

        // Two phrases on the same code, first containing a non-BMP emoji (UTF-16 surrogate pair:
        // "码农😀" has 3 Unicode scalars but 4 UTF-16 code units).
        engine
            .apply_data_action_json(
                r#"{"action":"add_phrase","code":"mns","text":"码农😀"}"#.to_owned(),
            )
            .unwrap();
        engine
            .apply_data_action_json(
                r#"{"action":"add_phrase","code":"mns","text":"码农输入法"}"#.to_owned(),
            )
            .unwrap();

        let session = engine.new_session();
        let type_mns_and_commit = |s: &MacImeSession| -> MacKeyOutcome {
            for ch in ["m", "n", "s"] {
                let out = s.handle_key_event(MacKeyEvent {
                    kind: MacKeyKind::Char,
                    character: ch.to_owned(),
                    shift: false,
                    control: false,
                    option: false,
                    command: false,
                });
                assert!(out.handled);
            }
            s.handle_key_event(MacKeyEvent {
                kind: MacKeyKind::Space,
                character: " ".to_owned(),
                shift: false,
                control: false,
                option: false,
                command: false,
            })
        };

        // 1. No prior commit: peek is None and reconvert is a no-op.
        assert!(session.peek_reconvert_last_commit().is_none());
        assert!(!session.reconvert_last_commit().handled);

        // 2. Commit "码农😀": peek reports UTF-16 length 4 (surrogate pair) without mutating state.
        let committed = type_mns_and_commit(&session);
        assert_eq!(committed.commit_text.as_deref(), Some("码农😀"));
        assert_eq!("码农😀".chars().count(), 3);
        assert_eq!("码农😀".encode_utf16().count(), 4);

        let expected_preview = Some(MacReconvertPreview {
            committed_text: "码农😀".to_owned(),
            delete_utf16_len: 4,
        });
        assert_eq!(session.peek_reconvert_last_commit(), expected_preview);
        // Repeated peek is idempotent and does not reopen composition or consume the snapshot.
        assert_eq!(session.peek_reconvert_last_commit(), expected_preview);
        let vm_after_peek = session.candidate_view_model();
        assert!(!vm_after_peek.visible || vm_after_peek.next_word_active);

        // 3. Phase 2 reconvert consumes snapshot, returns UTF-16 delete length 4, and selects alt.
        let reconverted = session.reconvert_last_commit();
        assert!(reconverted.handled);
        assert_eq!(reconverted.delete_backward_chars, 4);
        assert!(reconverted.preedit_text.is_some());
        assert!(reconverted.show_candidates);
        assert!(session.peek_reconvert_last_commit().is_none());
        let vm = session.candidate_view_model();
        assert!(vm.visible);
        assert!(!vm.next_word_active);
        assert_eq!(vm.selected_in_page, 1);

        // 4. clear_last_commit_snapshot clears a fresh snapshot (e.g. on SecureEventInput or click).
        session.cancel_composition();
        let committed2 = type_mns_and_commit(&session);
        assert_eq!(committed2.commit_text.as_deref(), Some("码农😀"));
        assert_eq!(session.peek_reconvert_last_commit(), expected_preview);
        session.clear_last_commit_snapshot();
        assert!(session.peek_reconvert_last_commit().is_none());
        assert!(!session.reconvert_last_commit().handled);

        // 5. Disabling `reconvert_shortcut` short-circuits peek, reconvert, and Ctrl+Shift+R.
        let mut cfg_json: serde_json::Value = serde_json::from_str(&engine.config_json()).unwrap();
        cfg_json["preferences"]["general"]["reconvert_shortcut"] = serde_json::json!(false);
        engine.update_config_json(cfg_json.to_string()).unwrap();
        session.reload_config();

        let committed3 = type_mns_and_commit(&session);
        assert_eq!(committed3.commit_text.as_deref(), Some("码农😀"));
        assert!(
            session.peek_reconvert_last_commit().is_none(),
            "reconvert_shortcut=false must short-circuit peek_reconvert_last_commit"
        );
        let ignored = session.reconvert_last_commit();
        assert!(
            !ignored.handled,
            "reconvert_shortcut=false must short-circuit reconvert_last_commit"
        );
        assert_eq!(ignored.delete_backward_chars, 0);
        let key_ignored = session.handle_key_event(MacKeyEvent {
            kind: MacKeyKind::Char,
            character: "R".to_owned(),
            shift: true,
            control: true,
            option: false,
            command: false,
        });
        assert!(
            !key_ignored.handled,
            "reconvert_shortcut=false must let Ctrl+Shift+R pass through"
        );

        engine.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_field_orientation_and_snapshot_speed_metrics_sync() {
        let dir = temp_test_dir("orientation-speed");
        let engine =
            MacImeEngine::new_in_memory_for_tests(dir.to_string_lossy().into_owned()).unwrap();

        // Enable diagnostics first, then verify setting orientation=horizontal clears diagnostics.
        let mut cfg_json: serde_json::Value = serde_json::from_str(&engine.config_json()).unwrap();
        cfg_json["preferences"]["appearance"]["diagnostics"] = serde_json::json!(true);
        engine.update_config_json(cfg_json.to_string()).unwrap();
        assert!(!engine.status_bar_snapshot(false).horizontal_candidates);

        engine
            .set_status_field("orientation".to_owned(), true, Some(1))
            .unwrap();
        let snap_horiz = engine.status_bar_snapshot(false);
        assert!(snap_horiz.horizontal_candidates);
        assert_eq!(
            snap_horiz.recent_cpm_samples.len(),
            ime_ui_shared::typing_speed::HISTORY_COLUMNS
        );
        let parsed: Configuration = serde_json::from_str(&engine.config_json()).unwrap();
        assert_eq!(parsed.preferences.appearance.orientation, 1);
        assert!(!parsed.preferences.appearance.diagnostics);

        // Toggle back to vertical via bool value with int_value = None.
        engine
            .set_status_field("orientation".to_owned(), false, None)
            .unwrap();
        assert!(!engine.status_bar_snapshot(false).horizontal_candidates);

        // Typing units update today_active_ms and keep recent_cpm_samples at 15 entries.
        engine.add_typing_units(5, 1200);
        let snap_after = engine.status_bar_snapshot(false);
        assert!(snap_after.today_active_ms > 0);
        assert_eq!(snap_after.all_time_best_cpm, engine.typing_speed.summary().best_cpm);
        assert_eq!(snap_after.recent_cpm_samples.len(), 15);

        // Verify load_configuration_or_default restores layout_generation on degraded sanitization.
        let dirty_path = dir.join("dirty-layout.json");
        let mut dirty_cfg = Configuration::default();
        dirty_cfg.preferences.appearance.layout_generation = 0;
        dirty_cfg.preferences.phrases.push(Phrase {
            code: "123".to_owned(),
            text: "坏词".to_owned(),
        });
        save_configuration_atomic(&dirty_path, &dirty_cfg).unwrap();
        let cleaned = load_configuration_or_default(&dirty_path);
        cleaned.validate().unwrap();
        assert_eq!(
            cleaned.preferences.appearance.layout_generation,
            ime_preferences::CURRENT_LAYOUT_GENERATION
        );

        engine.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn uds_save_config_enforces_expected_revision() {
        let dir = temp_test_dir("opt-rev");
        let engine =
            MacImeEngine::new_in_memory_for_tests(dir.to_string_lossy().into_owned()).unwrap();
        let initial: Configuration = serde_json::from_str(&engine.config_json()).unwrap();
        let rev0 = initial.revision;

        // Matching expected_revision succeeds and bumps revision.
        let mut cfg1 = initial.clone();
        cfg1.chinese_mode = false;
        let req1 = serde_json::json!({
            "op": "save_config",
            "config_json": serde_json::to_string(&cfg1).unwrap(),
            "expected_revision": rev0,
        })
        .to_string();
        let resp1: ControlResponse =
            serde_json::from_str(&dispatch_control_line(engine.as_ref(), &req1)).unwrap();
        assert!(resp1.ok, "matching expected_revision must succeed");
        let after1: Configuration = serde_json::from_str(&engine.config_json()).unwrap();
        assert!(!after1.chinese_mode);
        assert!(after1.revision > rev0);

        // Stale expected_revision (rev0) must be rejected without clobbering latest config.
        let mut stale_cfg = initial.clone();
        stale_cfg.chinese_mode = true;
        stale_cfg.preferences.collaboration.listen = true;
        let stale_req = serde_json::json!({
            "op": "save_config",
            "config_json": serde_json::to_string(&stale_cfg).unwrap(),
            "expected_revision": rev0,
        })
        .to_string();
        let stale_resp: ControlResponse =
            serde_json::from_str(&dispatch_control_line(engine.as_ref(), &stale_req)).unwrap();
        assert!(!stale_resp.ok, "stale expected_revision must be rejected");
        let after_stale: Configuration = serde_json::from_str(&engine.config_json()).unwrap();
        assert!(!after_stale.chinese_mode);
        assert!(!after_stale.preferences.collaboration.listen);
        assert_eq!(after_stale.revision, after1.revision);

        // Current expected_revision succeeds.
        let mut cfg2 = after1.clone();
        cfg2.traditional = true;
        let req2 = serde_json::json!({
            "op": "save_config",
            "config_json": serde_json::to_string(&cfg2).unwrap(),
            "expected_revision": after1.revision,
        })
        .to_string();
        let resp2: ControlResponse =
            serde_json::from_str(&dispatch_control_line(engine.as_ref(), &req2)).unwrap();
        assert!(resp2.ok);
        let after2: Configuration = serde_json::from_str(&engine.config_json()).unwrap();
        assert!(after2.traditional);

        engine.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn degraded_fallback_blocks_credentials_write_and_hub_link() {
        let dir_empty = temp_test_dir("degraded-p2p-empty");
        let creds_empty = dir_empty.join("p2p-credentials.cnimemc2");
        let fallback_empty =
            MacImeEngine::new_degraded_fallback(dir_empty.to_string_lossy().into_owned()).unwrap();

        let state: serde_json::Value =
            serde_json::from_str(&fallback_empty.p2p_state_json()).unwrap();
        assert_eq!(state["degraded"], serde_json::json!(true));
        assert!(state["hub"].is_null());
        assert!(!creds_empty.exists(), "DegradedFallback must never initialize credentials");

        let hub_err = fallback_empty.hub_start_link().unwrap_err();
        assert!(
            hub_err.to_string().contains("钥匙串"),
            "hub_start_link in degraded mode must explain Keychain unavailability: {hub_err}"
        );
        assert!(fallback_empty.hub_poll_link().is_err());
        assert!(fallback_empty.hub_unlink().is_err());
        assert!(fallback_empty.begin_pairing(60, 4).is_err());
        assert!(fallback_empty.unpair_phone("00".repeat(16)).is_err());
        assert!(fallback_empty.respond_pending_lua(true, "00".repeat(48)).is_err());

        let uds_hub = serde_json::json!({
            "op": "p2p_action",
            "action_json": r#"{"action":"start_hub_link"}"#
        })
        .to_string();
        let uds_resp: ControlResponse =
            serde_json::from_str(&dispatch_control_line(fallback_empty.as_ref(), &uds_hub))
                .unwrap();
        assert!(!uds_resp.ok);
        assert!(
            uds_resp.error.as_deref().unwrap_or("").contains("钥匙串"),
            "UDS start_hub_link must fail with Keychain error in degraded mode"
        );
        assert!(!creds_empty.exists(), "credentials file must still not exist");
        fallback_empty.shutdown();

        // Also verify an existing encrypted credentials file is never touched or overwritten.
        let dir_existing = temp_test_dir("degraded-p2p-existing");
        let creds_existing = dir_existing.join("p2p-credentials.cnimemc2");
        let sentinel = b"REAL-KEYCHAIN-SEALED-CREDENTIALS-DO-NOT-OVERWRITE";
        fs::write(&creds_existing, sentinel).unwrap();
        let fallback_existing =
            MacImeEngine::new_degraded_fallback(dir_existing.to_string_lossy().into_owned())
                .unwrap();
        let _ = fallback_existing.p2p_state_json();
        let _ = fallback_existing.hub_start_link();
        fallback_existing.shutdown();
        assert_eq!(fs::read(&creds_existing).unwrap(), sentinel);

        let _ = fs::remove_dir_all(&dir_empty);
        let _ = fs::remove_dir_all(&dir_existing);
    }

    #[test]
    fn import_backup_resets_collaboration_listen_and_clipboard_sync() {
        let dir1 = temp_test_dir("imp-collab-1");
        let dir2 = temp_test_dir("imp-collab-2");
        let bak = dir1.join("crafted.cnimebak");

        let e1 =
            MacImeEngine::new_in_memory_for_tests(dir1.to_string_lossy().into_owned()).unwrap();
        let export = serde_json::json!({
            "action": "export_backup",
            "path": bak.to_string_lossy()
        })
        .to_string();
        e1.apply_data_action_json(export).unwrap();

        // Simulate an external backup file that attempts to silently enable P2P listening,
        // clipboard sync, and router port mapping.
        let mut raw_env: serde_json::Value =
            serde_json::from_slice(&fs::read(&bak).unwrap()).unwrap();
        raw_env["configuration"]["preferences"]["collaboration"]["listen"] =
            serde_json::json!(true);
        raw_env["configuration"]["preferences"]["collaboration"]["clipboard_sync"] =
            serde_json::json!(true);
        raw_env["configuration"]["preferences"]["collaboration"]["port_mapping"] =
            serde_json::json!(true);
        fs::write(&bak, serde_json::to_vec_pretty(&raw_env).unwrap()).unwrap();

        let e2 =
            MacImeEngine::new_in_memory_for_tests(dir2.to_string_lossy().into_owned()).unwrap();
        let import = serde_json::json!({
            "action": "import_backup",
            "path": bak.to_string_lossy()
        })
        .to_string();
        e2.apply_data_action_json(import).unwrap();

        let imported: Configuration = serde_json::from_str(&e2.config_json()).unwrap();
        assert!(
            !imported.preferences.collaboration.listen,
            "import_backup must reset collaboration.listen to false"
        );
        assert!(
            !imported.preferences.collaboration.clipboard_sync,
            "import_backup must reset collaboration.clipboard_sync to false"
        );
        assert!(
            !imported.preferences.collaboration.port_mapping,
            "import_backup must reset collaboration.port_mapping to false"
        );
        assert!(e2.p2p_switch.listen_addr().is_none());
        assert!(!e2.clipboard_sync_active());

        e1.shutdown();
        e2.shutdown();
        let _ = fs::remove_dir_all(&dir1);
        let _ = fs::remove_dir_all(&dir2);
    }

    #[test]
    fn pending_remote_clipboard_is_bounded_fifo_and_cleared_on_shutdown() {
        let dir = temp_test_dir("clip-queue");
        let engine =
            MacImeEngine::new_in_memory_for_tests(dir.to_string_lossy().into_owned()).unwrap();

        {
            let mut q = engine
                .pending_remote_clipboard
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for i in 0..20 {
                while q.len() >= MAX_PENDING_REMOTE_CLIPBOARD {
                    q.pop_front();
                }
                q.push_back(Zeroizing::new(format!("clip-{i}")));
            }
            assert_eq!(q.len(), MAX_PENDING_REMOTE_CLIPBOARD);
        }

        // Oldest 4 items (0..4) dropped; items 4..20 drained in FIFO order.
        for i in 4..20 {
            assert_eq!(
                engine.take_pending_remote_clipboard(),
                Some(format!("clip-{i}"))
            );
        }
        assert!(engine.take_pending_remote_clipboard().is_none());

        // Residual queued items must be cleared on shutdown().
        {
            let mut q = engine
                .pending_remote_clipboard
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            q.push_back(Zeroizing::new("secret-pending".to_owned()));
        }
        engine.shutdown();
        assert!(engine.take_pending_remote_clipboard().is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn respond_pending_lua_returns_applied_bool_and_hub_link_requires_listen() {
        let dir = temp_test_dir("lua-applied");
        let engine =
            MacImeEngine::new_in_memory_for_tests(dir.to_string_lossy().into_owned()).unwrap();

        // With collaboration.listen == false, hub_start_link must be refused cleanly.
        let hub_err = engine.hub_start_link().unwrap_err();
        assert!(hub_err.to_string().contains("允许已配对的手机连接"));

        // With no pending proposal, respond_pending_lua returns Ok(false) over FFI and UDS.
        assert!(!engine.respond_pending_lua(true, "00".repeat(48)).unwrap());
        let uds_lua = serde_json::json!({
            "op": "p2p_action",
            "action_json": serde_json::json!({
                "action": "respond_lua",
                "accept": true,
                "expected_sha384_hex": "00".repeat(48),
            }).to_string()
        })
        .to_string();
        let resp: ControlResponse =
            serde_json::from_str(&dispatch_control_line(engine.as_ref(), &uds_lua)).unwrap();
        assert!(resp.ok);
        let payload: serde_json::Value = serde_json::from_str(&resp.payload_json).unwrap();
        assert_eq!(payload["applied"], serde_json::json!(false));

        engine.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn net_protocol_v2_exports_qr_inspection_and_diag_logger_wiring() {
        use std::net::Ipv4Addr;
        use ime_p2p_host::P2pDiagLogger;
        use ime_p2p_quic::{MlDsa87Identity, PAIRING_NONCE_BYTES, QrPairingTicket};

        assert_eq!(local_net_protocol_version(), 2);

        let id = MlDsa87Identity::generate().unwrap();
        let valid_uri = QrPairingTicket {
            fingerprint_sha384: id.fingerprint_sha384(),
            addr: SocketAddr::from((Ipv4Addr::new(192, 168, 1, 20), 41890)),
            nonce: [0x5A; PAIRING_NONCE_BYTES],
        }
        .to_uri();
        assert_eq!(
            inspect_pairing_qr_version(valid_uri.clone()),
            MacPairingQrVersionStatus::CompatibleV2
        );
        // Same synthetic vector used by macOS XCTest `testNetProtocolV2ExportsAndQrVersionInspection`.
        let swift_test_uri = format!(
            "cnime://pair?v=3&pv=2&fp={}&addr=192.168.1.2:41890&nonce={}",
            "A".repeat(64),
            "A".repeat(43)
        );
        assert_eq!(
            inspect_pairing_qr_version(swift_test_uri),
            MacPairingQrVersionStatus::CompatibleV2
        );
        assert_eq!(
            inspect_pairing_qr_version("cnime://pair?v=2&fp=abc&addr=192.168.1.2:41890&nonce=xyz".to_owned()),
            MacPairingQrVersionStatus::RemoteTooOld {
                local_pv: 2,
                remote_pv: Some(1),
            }
        );
        assert_eq!(
            inspect_pairing_qr_version("cnime://pair?v=4&pv=3&future_key=1".to_owned()),
            MacPairingQrVersionStatus::LocalTooOld {
                local_pv: 2,
                remote_pv: 3,
            }
        );
        assert!(matches!(
            inspect_pairing_qr_version("https://example.com/not-cnime".to_owned()),
            MacPairingQrVersionStatus::Malformed { .. }
        ));

        // Verify P2pSwitch has MacOsP2pDiagLogger wired and respects privacy.diagnostic_log.
        let dir = temp_test_dir("diag-wire");
        let engine =
            MacImeEngine::new_in_memory_for_tests(dir.to_string_lossy().into_owned()).unwrap();
        let state: serde_json::Value = serde_json::from_str(&engine.p2p_state_json()).unwrap();
        assert_eq!(state["net_protocol_version"], serde_json::json!(2));
        assert_eq!(
            state["credentials_status"]["state"],
            serde_json::json!("not_initialized")
        );

        let mut cfg_json: serde_json::Value = serde_json::from_str(&engine.config_json()).unwrap();
        cfg_json["preferences"]["privacy"]["diagnostic_log"] = serde_json::json!(true);
        cfg_json["preferences"]["collaboration"]["listen"] = serde_json::json!(true);
        engine.update_config_json(cfg_json.to_string()).unwrap();
        assert!(engine.p2p_diag_logger.is_enabled());

        // UDS inspect_pairing_qr returns structured status.
        let uds_inspect = serde_json::json!({
            "op": "p2p_action",
            "action_json": serde_json::json!({
                "action": "inspect_pairing_qr",
                "uri": valid_uri,
            }).to_string()
        })
        .to_string();
        let resp: ControlResponse =
            serde_json::from_str(&dispatch_control_line(engine.as_ref(), &uds_inspect)).unwrap();
        assert!(resp.ok);
        let parsed: serde_json::Value = serde_json::from_str(&resp.payload_json).unwrap();
        assert_eq!(parsed["status"], serde_json::json!("compatible_v2"));
        assert_eq!(parsed["local_pv"], serde_json::json!(2));

        engine.shutdown();

        let diag_file = dir.join("logs").join(crate::diag_log::HOST_LOG_FILE);
        let log_text = fs::read_to_string(&diag_file).expect("runtime-diag.log should be written when diagnostic_log=true");
        assert!(
            log_text.contains("cat=p2p event=listen_started"),
            "missing listen_started in macOS runtime-diag.log:\n{log_text}"
        );
        assert!(
            log_text.contains("cat=p2p event=listen_stopped"),
            "missing listen_stopped in macOS runtime-diag.log:\n{log_text}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn engine_p2p_state_reports_legacy_v1_credentials_and_resets_cleanly() {
        let dir = temp_test_dir("legacy-v1-engine");
        let fixed_key = [0x66_u8; 32];
        let keys = Arc::new(keychain_store::MemoryMasterKeyProvider::with_fixed_key(
            "p2p-credentials-v1",
            fixed_key,
        ));

        // Seed a legacy v1 sealed credentials file before booting MacImeEngine.
        let id = ime_p2p_quic::MlDsa87Identity::generate().unwrap();
        let mut legacy_val =
            serde_json::to_value(ime_p2p_quic::DeviceCredentialsBlob::new_unlinked([0x99; 16], &id))
                .unwrap();
        legacy_val["version"] = serde_json::json!(1);
        let sealed = keychain_store::seal_cnimemc2(
            &fixed_key,
            &serde_json::to_vec(&legacy_val).unwrap(),
        )
        .unwrap();
        let creds_path = dir.join("p2p-credentials.cnimemc2");
        fs::write(&creds_path, &sealed).unwrap();

        let engine = MacImeEngine::boot(
            BootMode::TestInMemory,
            dir.clone(),
            None,
            None,
            keys,
            false,
        )
        .unwrap();

        let state: serde_json::Value = serde_json::from_str(&engine.p2p_state_json()).unwrap();
        assert_eq!(
            state["credentials_status"]["state"],
            serde_json::json!("legacy_needs_repairing")
        );
        assert_eq!(
            state["credentials_status"]["needs_repairing"],
            serde_json::json!(true)
        );
        assert_eq!(
            state["credentials_status"]["found_version"],
            serde_json::json!(1)
        );
        assert_eq!(state["devices"], serde_json::json!([]));
        assert!(state["hub"].is_null());
        assert!(
            state["status_line"]
                .as_str()
                .unwrap_or("")
                .contains("重新配对")
        );

        // Reset via UDS p2p_action cleans the legacy file and clears needs_repairing.
        let reset_req = serde_json::json!({
            "op": "p2p_action",
            "action_json": r#"{"action":"reset_legacy_credentials"}"#
        })
        .to_string();
        let reset_resp: ControlResponse =
            serde_json::from_str(&dispatch_control_line(engine.as_ref(), &reset_req)).unwrap();
        assert!(reset_resp.ok);
        let reset_payload: serde_json::Value =
            serde_json::from_str(&reset_resp.payload_json).unwrap();
        assert_eq!(reset_payload["reset"], serde_json::json!(true));

        let after_state: serde_json::Value = serde_json::from_str(&engine.p2p_state_json()).unwrap();
        assert_eq!(
            after_state["credentials_status"]["needs_repairing"],
            serde_json::json!(false)
        );

        // Future v3 credentials must be reported as incompatible_future and protected from reset.
        let mut future_val =
            serde_json::to_value(ime_p2p_quic::DeviceCredentialsBlob::new_unlinked([0x88; 16], &id))
                .unwrap();
        future_val["version"] = serde_json::json!(3);
        let sealed_v3 = keychain_store::seal_cnimemc2(
            &fixed_key,
            &serde_json::to_vec(&future_val).unwrap(),
        )
        .unwrap();
        fs::write(&creds_path, &sealed_v3).unwrap();

        let future_state: serde_json::Value =
            serde_json::from_str(&engine.p2p_state_json()).unwrap();
        assert_eq!(
            future_state["credentials_status"]["state"],
            serde_json::json!("incompatible_future")
        );
        assert_eq!(
            future_state["credentials_status"]["needs_repairing"],
            serde_json::json!(false)
        );
        assert_eq!(
            future_state["credentials_status"]["needs_local_upgrade"],
            serde_json::json!(true)
        );
        assert_eq!(
            future_state["credentials_status"]["found_version"],
            serde_json::json!(3)
        );
        assert_eq!(future_state["devices"], serde_json::json!([]));
        assert!(future_state["hub"].is_null());

        let reject_resp: ControlResponse =
            serde_json::from_str(&dispatch_control_line(engine.as_ref(), &reset_req)).unwrap();
        assert!(!reject_resp.ok, "UDS reset_legacy_credentials must refuse to delete v3 credentials");
        assert_eq!(fs::read(&creds_path).unwrap(), sealed_v3);

        engine.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sensitive_input_context_blocks_remote_queue_and_tombstones_local_clipboard_zero_broadcast() {
        let dir = temp_test_dir("sensitive-tombstone");
        let engine =
            MacImeEngine::new_in_memory_for_tests(dir.to_string_lossy().into_owned()).unwrap();

        // Enable collaboration listener + clipboard sync so P2pHostBridge is live.
        let mut cfg_json: serde_json::Value = serde_json::from_str(&engine.config_json()).unwrap();
        cfg_json["preferences"]["collaboration"]["listen"] = serde_json::json!(true);
        cfg_json["preferences"]["collaboration"]["clipboard_sync"] = serde_json::json!(true);
        engine.update_config_json(cfg_json.to_string()).unwrap();
        assert!(engine.clipboard_sync_active());

        // Seed a pending inbound remote clipboard item, then enter sensitive input context:
        // queued remote items must be cleared and further pops blocked while sensitive is active.
        {
            let mut q = engine
                .pending_remote_clipboard
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            q.push_back(Zeroizing::new("synth-remote-before-sensitive".to_owned()));
        }
        engine.set_sensitive_input_context(true);
        assert!(engine.sensitive_input_active.load(Ordering::Acquire));
        assert!(
            engine.take_pending_remote_clipboard().is_none(),
            "entering sensitive context must clear pending remote clipboard items"
        );
        {
            let mut q = engine
                .pending_remote_clipboard
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            q.push_back(Zeroizing::new("synth-remote-during-sensitive".to_owned()));
        }
        assert!(
            engine.take_pending_remote_clipboard().is_none(),
            "take_pending_remote_clipboard must refuse to deliver while sensitive context is active"
        );

        // Tombstone sensitive text directly (zero broadcast) and verify push_local_clipboard_text
        // while sensitive also tombstones without broadcasting.
        engine.tombstone_local_sensitive_clipboard_text("synth-secret-alpha\r\n".to_owned());
        engine.tombstone_local_sensitive_clipboard_text(String::new());
        engine.push_local_clipboard_text("synth-secret-beta".to_owned());

        // Exit sensitive context: flag clears and normal remote queue draining resumes.
        engine.set_sensitive_input_context(false);
        assert!(!engine.sensitive_input_active.load(Ordering::Acquire));
        assert_eq!(
            engine.take_pending_remote_clipboard().as_deref(),
            Some("synth-remote-during-sensitive")
        );

        // Re-pushing previously tombstoned text (including CRLF->LF normalized form) after leaving
        // the password field must be cleanly dropped by the tombstone guard with zero broadcast.
        engine.push_local_clipboard_text("synth-secret-alpha\n".to_owned());
        engine.push_local_clipboard_text("synth-secret-beta".to_owned());

        // Verify sensitive state persists across config reloads that toggle collaboration flags.
        engine.set_sensitive_input_context(true);
        let mut cfg_off: serde_json::Value = serde_json::from_str(&engine.config_json()).unwrap();
        cfg_off["preferences"]["collaboration"]["clipboard_sync"] = serde_json::json!(false);
        engine.update_config_json(cfg_off.to_string()).unwrap();
        assert!(engine.sensitive_input_active.load(Ordering::Acquire));

        engine.shutdown();
        assert!(!engine.sensitive_input_active.load(Ordering::Acquire));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hub_refresh_directory_action_and_p2p_state_expose_sync_metadata() {
        let dir = temp_test_dir("hub-dir-refresh");
        let engine =
            MacImeEngine::new_in_memory_for_tests(dir.to_string_lossy().into_owned()).unwrap();

        // 1. Listener off -> refresh_hub_directory returns not_running.
        let resp_off = engine.handle_control(ControlRequest::P2pAction {
            action_json: r#"{"action":"refresh_hub_directory"}"#.to_owned(),
        });
        assert!(resp_off.ok, "unexpected error: {:?}", resp_off.error);
        let parsed_off: serde_json::Value =
            serde_json::from_str(&resp_off.payload_json).unwrap();
        assert_eq!(parsed_off["status"], "not_running");

        // 2. Listener on (but unlinked) -> returns not_linked, and p2p_state_json exposes dir metadata.
        let mut cfg_json: serde_json::Value = serde_json::from_str(&engine.config_json()).unwrap();
        cfg_json["preferences"]["collaboration"]["listen"] = serde_json::json!(true);
        engine.update_config_json(cfg_json.to_string()).unwrap();

        let resp_on = engine.handle_control(ControlRequest::P2pAction {
            action_json: r#"{"action":"refresh_hub_directory"}"#.to_owned(),
        });
        assert!(resp_on.ok, "unexpected error: {:?}", resp_on.error);
        let parsed_on: serde_json::Value =
            serde_json::from_str(&resp_on.payload_json).unwrap();
        assert_eq!(parsed_on["status"], "not_linked");

        let state: serde_json::Value = serde_json::from_str(&engine.p2p_state_json()).unwrap();
        let hub = &state["hub"];
        assert!(hub.get("dir_seq").is_some(), "missing hub.dir_seq: {hub}");
        assert!(
            hub.get("last_dir_sync_unix").is_some(),
            "missing hub.last_dir_sync_unix: {hub}"
        );
        assert!(
            hub.get("trusted_cloud_peers").is_some(),
            "missing hub.trusted_cloud_peers: {hub}"
        );
        assert!(
            hub.get("dir_sync_in_flight").is_some(),
            "missing hub.dir_sync_in_flight: {hub}"
        );
        assert!(
            hub.get("dir_sync_cooldown_remaining_secs").is_some(),
            "missing hub.dir_sync_cooldown_remaining_secs: {hub}"
        );

        engine.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }
}
