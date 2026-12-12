pub mod keychain_store;
pub mod system_probe;
pub mod uds_server;

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::net::{Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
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
use ime_preferences::{Configuration, Phrase, ShiftSide};
use ime_ui_shared::candidate_skin::{CandidateSkinSpec, DecorationPreset};
use ime_ui_shared::speed_readout::{
    self, PanelLook, matrix_rows, render_matrix_dots_rgba, render_matrix_dots_rgba_transparent,
    render_readout_panel_rgba, render_readout_panel_rgba_transparent,
};
use ime_ui_shared::typing_speed::{SessionKey, SpeedPhase, TypingSpeed, utc_offset_day};
use ime_user_data::UserData;
use serde::{Deserialize, Serialize};

use crate::keychain_store::{
    KeychainCredentialsStore, KeychainUserDataStore, MasterKeyProvider,
    default_master_key_provider,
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
static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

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
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Clone, Copy, Debug, uniffi::Enum)]
pub enum MacKeyKind {
    Char,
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
    pub preedit_text: Option<String>,
    pub show_candidates: bool,
    pub chinese_mode_toggled: bool,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct MacCandidateRow {
    pub stable_id: u64,
    pub display_text: String,
    pub raw_text: String,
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
    RespondLua { accept: bool, expected_sha384_hex: String },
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

fn save_configuration_atomic(path: &Path, config: &Configuration) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_vec_pretty(config)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let tmp = path.with_extension("json.tmp");
    {
        use std::io::Write;
        let mut f = fs::File::create(&tmp)?;
        f.write_all(&json)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

fn load_configuration_or_default(path: &Path) -> Configuration {
    let Ok(bytes) = fs::read(path) else {
        let mut cfg = Configuration::default();
        if cfg.preferences.appearance.font == ime_preferences::DEFAULT_FONT_FAMILY
            || cfg.preferences.appearance.font.trim().is_empty()
        {
            cfg.preferences.appearance.font = ime_preferences::MACOS_FALLBACK_FONT_FAMILY.to_owned();
        }
        return cfg;
    };
    let mut cfg = serde_json::from_slice::<Configuration>(&bytes).unwrap_or_default();
    if cfg.preferences.appearance.font == ime_preferences::LEGACY_DEFAULT_FONT_FAMILY
        || cfg.preferences.appearance.font.trim().is_empty()
    {
        cfg.preferences.appearance.font = ime_preferences::MACOS_FALLBACK_FONT_FAMILY.to_owned();
    }
    cfg
}

/// Top-level singleton host engine shared between macOS IMK controller and UDS settings IPC.
#[derive(uniffi::Object)]
pub struct MacImeEngine {
    data_dir: PathBuf,
    prefs_path: PathBuf,
    user_data_path: PathBuf,
    base_skin: CandidateSkinSpec,
    runtime: Arc<DesktopRuntimeEngine>,
    personalization: Arc<PersonalizationState>,
    config: RwLock<Configuration>,
    typing_speed: Arc<TypingSpeed>,
    typing_revision: AtomicU64,
    p2p_switch: Arc<P2pSwitch>,
    pending_remote_clipboard: Arc<Mutex<Option<String>>>,
    uds_server: Mutex<Option<UdsControlServer>>,
    status_full_width: Mutex<bool>,
    live_session_mode: Mutex<(bool, bool, bool, bool)>,
    total_counters: Mutex<TypingCounters>,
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
        data_dir: PathBuf,
        bundle_dir: Option<PathBuf>,
        ort_dylib_path: Option<PathBuf>,
        key_provider: Arc<dyn MasterKeyProvider>,
        start_uds_server: bool,
    ) -> Result<Arc<Self>, MacFfiError> {
        fs::create_dir_all(&data_dir)?;
        let prefs_path = data_dir.join(PREFS_FILENAME);
        let config = load_configuration_or_default(&prefs_path);
        ime_preferences::publish(config.clone());

        let user_data_path = data_dir.join(USER_DATA_FILENAME);
        let open_path = user_data_path.clone();
        let open_keys = Arc::clone(&key_provider);
        let personalization = Arc::new(PersonalizationState::open_with_backend(
            move || {
                let store = KeychainUserDataStore::open(&open_path, open_keys.as_ref())?;
                Ok(Box::new(store))
            },
            config.preferences.privacy.learning,
            None,
        )?);
        let p_reader = Arc::clone(&personalization);
        let _ = ime_desktop_engine::HOST_USER_DATA_READER.set(Arc::new(move || p_reader.snapshot()));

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

        let speed_path = data_dir.join(SPEED_STATS_FILENAME);
        let typing_speed = Arc::new(TypingSpeed::open_with_clock(
            Some(speed_path),
            macos_utc_day_clock,
        ));
        let seed_key = SessionKey {
            process_id: std::process::id(),
            thread_id: 1,
            session_id: 1,
        };
        typing_speed.apply(
            seed_key,
            0,
            TypingCounters {
                units: 0,
                composing_ms: 0,
            },
        );

        let pending_remote_clipboard: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let remote_slot = Arc::clone(&pending_remote_clipboard);
        let clipboard_adapter = Arc::new(CallbackClipboardAdapter::new(Arc::new(move |text| {
            *remote_slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(text.to_owned());
            Ok(())
        })));
        let p2p_env = P2pPlatformEnv {
            probe: Arc::new(MacOsSystemProbe),
            credentials: Arc::new(KeychainCredentialsStore::new(Arc::clone(&key_provider))),
            clipboard: clipboard_adapter,
        };

        let p_sync = Arc::clone(&personalization);
        let p_node = Arc::clone(&personalization);
        let p2p_switch = Arc::new(P2pSwitch::new_with_all_hooks(
            data_dir.clone(),
            SocketAddr::from((Ipv6Addr::UNSPECIFIED, DEFAULT_P2P_PORT)),
            p2p_env,
            Some(Arc::new(move |chunks, since_bucket| {
                p_sync.sync_crdt_chunks(chunks, since_bucket)
            })),
            Some(Arc::new(|script| {
                ime_desktop_engine::install_host_lua_extension(script)
            })),
            Some(Arc::new(move |node_id| p_node.set_node_id(node_id))),
        ));
        if config.preferences.collaboration.listen {
            p2p_switch.apply_collaboration_config(
                true,
                config.preferences.collaboration.clipboard_sync,
            );
        }

        let initial_modes = (
            config.chinese_mode,
            false,
            config.full_width_punctuation,
            config.traditional,
        );

        let engine = Arc::new(Self {
            data_dir: data_dir.clone(),
            prefs_path,
            user_data_path,
            base_skin,
            runtime,
            personalization,
            config: RwLock::new(config),
            typing_speed,
            typing_revision: AtomicU64::new(0),
            p2p_switch,
            pending_remote_clipboard,
            uds_server: Mutex::new(None),
            status_full_width: Mutex::new(false),
            live_session_mode: Mutex::new(initial_modes),
            total_counters: Mutex::new(TypingCounters {
                units: 0,
                composing_ms: 0,
            }),
        });

        if start_uds_server {
            let sock_path = data_dir.join("run").join("control.sock");
            let dispatcher: Arc<dyn ControlDispatcher> = Arc::clone(&engine) as Arc<dyn ControlDispatcher>;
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

    fn apply_config_internal(&self, mut next: Configuration) -> Result<(), MacFfiError> {
        next.validate()
            .map_err(|e| MacFfiError::from(format!("配置校验失败：{e}")))?;
        let current = self
            .config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if next.revision <= current.revision {
            next.revision = current.revision.saturating_add(1);
        }
        save_configuration_atomic(&self.prefs_path, &next)?;
        ime_preferences::publish(next.clone());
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
        self.p2p_switch.apply_collaboration_config(
            next.preferences.collaboration.listen,
            next.preferences.collaboration.clipboard_sync,
        );
        Ok(())
    }

    fn add_typing_units(&self, units: u32, elapsed_ms: u32) {
        if units == 0 {
            return;
        }
        let revision = self.typing_revision.fetch_add(1, Ordering::Relaxed) + 1;
        let updated = {
            let mut total = self
                .total_counters
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            total.units = total.units.saturating_add(units);
            total.composing_ms = total.composing_ms.saturating_add(elapsed_ms.max(80));
            *total
        };
        let key = SessionKey {
            process_id: std::process::id(),
            thread_id: 1,
            session_id: 1,
        };
        self.typing_speed.apply(key, revision, updated);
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
        let corner_radius_pt = match window_corner {
            ime_preferences::skins::WindowCorner::Round => (resolved.corner_radius as f64) * scale,
            ime_preferences::skins::WindowCorner::RoundSmall => 5.0 * scale,
            ime_preferences::skins::WindowCorner::Square => 0.0,
        };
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
            text_left_pt: (resolved.text_left() as f64) * scale,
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
            PathBuf::from(data_dir),
            Some(PathBuf::from(bundle_dir)),
            ort_dylib_path.map(PathBuf::from),
            default_master_key_provider(),
            start_uds_server,
        )
    }

    #[uniffi::constructor]
    pub fn new_in_memory_for_tests(data_dir: String) -> Result<Arc<Self>, MacFfiError> {
        Self::boot(
            PathBuf::from(data_dir),
            None,
            None,
            Arc::new(keychain_store::MemoryMasterKeyProvider::default()),
            false,
        )
    }

    pub fn new_session(self: &Arc<Self>) -> Arc<MacImeSession> {
        let cfg = self
            .config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let inner = DesktopInputSession::new(Arc::clone(&self.runtime), cfg);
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
        let off = phase == SpeedPhase::Off || !cfg.preferences.toolbar.speedometer;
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
        let off = phase == SpeedPhase::Off || !cfg.preferences.toolbar.speedometer;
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
        let cfg: Configuration = serde_json::from_str(&json)
            .map_err(|e| MacFfiError::from(format!("配置解析失败：{e}")))?;
        self.apply_config_internal(cfg)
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
        let speed_off = reading.phase == SpeedPhase::Off || !cfg.preferences.toolbar.speedometer;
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
        }
    }

    pub fn set_status_field(
        &self,
        field: String,
        value: bool,
        int_value: Option<u8>,
    ) -> Result<(), MacFfiError> {
        let mut cfg = self
            .config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        match field.as_str() {
            "chinese_mode" => {
                cfg.chinese_mode = value;
                self.live_session_mode
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .0 = value;
            }
            "full_width" => {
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
            _ => {}
        }
        self.apply_config_internal(cfg)
    }

    pub fn save_toolbar_position(&self, x: i32, y: i32) -> Result<(), MacFfiError> {
        let mut cfg = self
            .config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        cfg.preferences.toolbar.position = Some([x, y]);
        self.apply_config_internal(cfg)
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
        let mut cfg = self
            .config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        cfg.preferences.toolbar.position = Some([x, y]);
        cfg.preferences.toolbar.position_work_area =
            if work_right > work_left && work_top > work_bottom {
                Some([work_left, work_bottom, work_right, work_top])
            } else {
                None
            };
        cfg.preferences.toolbar.position_dpi = (48..=960).contains(&dpi).then_some(dpi);
        self.apply_config_internal(cfg)
    }

    /// Whether local clipboard changes would be sent anywhere: the phone listener runs and
    /// clipboard sync is on. The host reads the pasteboard only while this is true.
    pub fn clipboard_sync_active(&self) -> bool {
        self.p2p_switch.listen_addr().is_some() && self.p2p_switch.clipboard_sync_enabled()
    }

    pub fn push_local_clipboard_text(&self, text: String) {
        self.p2p_switch.push_local_clipboard_text(&text);
    }

    pub fn take_pending_remote_clipboard(&self) -> Option<String> {
        self.pending_remote_clipboard
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    pub fn begin_pairing(&self, ttl_secs: u64, module_px: u32) -> Result<MacPairingQrFrame, MacFfiError> {
        let ticket = self
            .p2p_switch
            .begin_pairing_window(Duration::from_secs(ttl_secs.clamp(30, 300)))?;
        let qr = render_pairing_qr_rgba(&ticket.uri, module_px.clamp(2, 16), 3)?;
        Ok(MacPairingQrFrame {
            uri: ticket.uri,
            fingerprint_short: ticket.fingerprint_short,
            listen_addr: ticket.listen_addr,
            width: qr.width,
            height: qr.height,
            rgba: qr.rgba,
        })
    }

    pub fn poll_pairing_json(&self) -> String {
        let view = self.p2p_switch.poll_pairing_state();
        serde_json::to_string(&view).unwrap_or_else(|_| r#"{"state":"idle"}"#.to_owned())
    }

    pub fn respond_pairing(&self, request_id: u64, accept: bool) -> Result<(), MacFfiError> {
        self.p2p_switch.respond_pairing(request_id, accept)?;
        Ok(())
    }

    pub fn cancel_pairing(&self) {
        self.p2p_switch.cancel_pairing();
    }

    pub fn p2p_state_json(&self) -> String {
        let devices = self.p2p_switch.list_paired_phones().unwrap_or_default();
        let hub = self.p2p_switch.hub_account_status().ok();
        let listen_addr = self.p2p_switch.listen_addr().map(|a| a.to_string());
        serde_json::json!({
            "status_line": self.p2p_switch.status_line(),
            "listen_addr": listen_addr,
            "devices": devices,
            "hub": hub,
        })
        .to_string()
    }

    pub fn unpair_phone(&self, device_id_hex: String) -> Result<bool, MacFfiError> {
        Ok(self.p2p_switch.unpair_phone(&device_id_hex)?)
    }

    pub fn hub_start_link(&self) -> Result<String, MacFfiError> {
        let view = self.p2p_switch.start_hub_account_link()?;
        Ok(serde_json::to_string(&view).unwrap_or_else(|_| "{}".to_owned()))
    }

    pub fn hub_poll_link(&self) -> Result<String, MacFfiError> {
        let view = self.p2p_switch.poll_hub_account_link()?;
        Ok(serde_json::to_string(&view).unwrap_or_else(|_| "{}".to_owned()))
    }

    pub fn hub_unlink(&self) -> Result<bool, MacFfiError> {
        Ok(self.p2p_switch.unlink_hub_account()?)
    }

    pub fn respond_pending_lua(
        &self,
        accept: bool,
        expected_sha384_hex: String,
    ) -> Result<(), MacFfiError> {
        self.p2p_switch
            .respond_pending_lua(accept, &expected_sha384_hex)?;
        Ok(())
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
        self.data_dir
            .join("run")
            .join("control.sock")
            .to_string_lossy()
            .into_owned()
    }

    pub fn apply_data_action_json(&self, action_json: String) -> Result<String, MacFfiError> {
        let action: DataActionPayload = serde_json::from_str(&action_json)
            .map_err(|e| MacFfiError::from(format!("无效的数据操作：{e}")))?;
        match action {
            DataActionPayload::AddPhrase { code, text } => {
                let mut cfg = self
                    .config
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                cfg.preferences.phrases.push(Phrase { code, text });
                self.apply_config_internal(cfg)?;
                Ok(r#"{"status":"added"}"#.to_owned())
            }
            DataActionPayload::RemovePhrase { index } => {
                let mut cfg = self
                    .config
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                if index >= cfg.preferences.phrases.len() {
                    return Err(MacFfiError::from("短语索引超出范围".to_owned()));
                }
                cfg.preferences.phrases.remove(index);
                self.apply_config_internal(cfg)?;
                Ok(r#"{"status":"removed"}"#.to_owned())
            }
            DataActionPayload::ImportPhrasesJson { phrases } => {
                let mut cfg = self
                    .config
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                let mut existing: BTreeMap<(String, String), ()> = cfg
                    .preferences
                    .phrases
                    .iter()
                    .map(|p| ((p.code.clone(), p.text.clone()), ()))
                    .collect();
                let mut added = 0_usize;
                for p in phrases {
                    if existing.insert((p.code.clone(), p.text.clone()), ()).is_none() {
                        cfg.preferences.phrases.push(p);
                        added += 1;
                    }
                }
                self.apply_config_internal(cfg)?;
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
                let snap = self.personalization.snapshot();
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
                fs::write(Path::new(&path), bytes)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(Path::new(&path), fs::Permissions::from_mode(0o600));
                }
                Ok(r#"{"status":"exported"}"#.to_owned())
            }
            DataActionPayload::ImportBackup { path } => {
                let bytes = fs::read(Path::new(&path))?;
                let env: BackupEnvelope = serde_json::from_slice(&bytes)
                    .map_err(|e| MacFfiError::from(format!("备份格式无效：{e}")))?;
                if env.schema != BACKUP_MAGIC {
                    return Err(MacFfiError::from("不支持的备份文件版本".to_owned()));
                }
                let raw = decode_base64(&env.user_data_b64)?;
                let restored = UserData::decode_snapshot(&raw)?;
                self.apply_config_internal(env.configuration)?;
                let (_changed, chunks) = {
                    // Merge CRDT state cleanly into active personalization snapshot.
                    let chunks = restored.export_sync_chunks(0, 4 * 1024 * 1024)?;
                    self.personalization.sync_crdt_chunks(&chunks, 0)?
                };
                let _ = chunks;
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
            ControlRequest::SaveConfig { config_json } => match self.update_config_json(config_json) {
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
                    Ok(P2pActionPayload::RespondLua {
                        accept,
                        expected_sha384_hex,
                    }) => {
                        match self.respond_pending_lua(accept, expected_sha384_hex) {
                            Ok(()) => ControlResponse::success(r#"{"ok":true}"#.to_owned()),
                            Err(e) => ControlResponse::failure(e),
                        }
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

        MacKeyOutcome {
            handled: o.handled,
            commit_text: o.commit_text,
            preedit_text: o.preedit_text,
            show_candidates: o.show_candidates,
            chinese_mode_toggled: o.chinese_mode_toggled,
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
        self.convert_outcome(out, &inner)
    }

    pub fn handle_key_event(&self, event: MacKeyEvent) -> MacKeyOutcome {
        let key = match event.kind {
            MacKeyKind::Char => {
                let ch = event.character.chars().next().unwrap_or('\0');
                DesktopKey::Char(ch)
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
        self.convert_outcome(out, &inner)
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

    pub fn set_chinese_mode(&self, enabled: bool) {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .set_chinese_mode(enabled);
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
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.apply_preferences(cfg);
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
            assert!((light.candidate_font_pt - 18.0 * K_MAC_PT_SCALE).abs() < 0.5);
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
        let import = serde_json::json!({
            "action": "import_backup",
            "path": bak.to_string_lossy()
        })
        .to_string();
        e2.apply_data_action_json(import).unwrap();
        assert!(e2.config_json().contains("苹果电脑"));

        let _ = fs::remove_dir_all(&dir1);
        let _ = fs::remove_dir_all(&dir2);
    }
}
