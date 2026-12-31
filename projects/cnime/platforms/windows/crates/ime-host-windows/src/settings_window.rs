// Native, modeless settings window. Its controls edit the same revisioned store
// used by the host and asynchronously cached by TIP workers.
use crate::input_config_store::InputConfigStore;
use ime_preferences_windows::{
    Configuration, Phrase, Preferences, SKIN_NAMES, SPEED_COLORS, SPEED_PRESETS,
    SPEED_STYLE_CUSTOM, SPEED_STYLE_MATRIX, SPEED_STYLE_SKIN, SpeedPanel, format_color,
};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    io,
    mem::size_of,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicIsize, Ordering},
    },
};
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED,
    SetScrollInfo,
};
mod rendering {
    include!("settings_rendering.rs");
}
include!("settings_pairing_dialog.rs");
include!("settings_font_picker.rs");
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus};
use windows::core::BOOL;
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::LibraryLoader::GetModuleHandleW,
        UI::{Controls::Dialogs::*, HiDpi::*, Shell::ShellExecuteW, WindowsAndMessaging::*},
    },
    core::{PCWSTR, PWSTR, w},
};

const CLASS: PCWSTR = w!("MaNongIme.Settings.v1");
/// Initial window size; tall enough to show the appearance page without scrolling.
const DEFAULT_W: i32 = 1020;
const DEFAULT_H: i32 = 780;
const SIDEBAR_W: i32 = 226;
const SIDEBAR_MIN_H: i32 = 480;
const HEADER_H: i32 = 66;
/// Inner left/right padding of a card; fields, switches and buttons all end on this edge.
const CARD_PAD: i32 = 18;
/// Candidate and toolbar preview stages: top and bottom.
const APPEARANCE_STAGE: (i32, i32) = (80, 220);
const TOOLBAR_STAGE: (i32, i32) = (80, 174);
/// A switch sits at the left of its 56pt control, so the control overhangs the card padding by
/// this much to put the visible track flush with the fields and buttons in the same card.
const TOGGLE_W: i32 = 56;
const TOGGLE_OVERHANG: i32 = 11;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
enum SettingsTab {
    Appearance = 0,
    General = 1,
    Toolbar = 2,
    Phrases = 3,
    Privacy = 4,
    SyncAndBackup = 5,
}

impl SettingsTab {
    const ALL: [Self; 6] = [
        Self::Appearance,
        Self::General,
        Self::Toolbar,
        Self::Phrases,
        Self::Privacy,
        Self::SyncAndBackup,
    ];

    const fn from_index(index: usize) -> Self {
        match index {
            0 => Self::Appearance,
            1 => Self::General,
            2 => Self::Toolbar,
            3 => Self::Phrases,
            4 => Self::Privacy,
            _ => Self::SyncAndBackup,
        }
    }

    const fn index(self) -> usize {
        self as usize
    }

    const fn title(self) -> &'static str {
        match self {
            Self::Appearance => "外观与皮肤",
            Self::General => "常规与按键",
            Self::Toolbar => "浮动托盘与测速",
            Self::Phrases => "词库与短语",
            Self::Privacy => "学习与隐私",
            Self::SyncAndBackup => "多端协同与备份",
        }
    }

    const fn subtitle(self) -> &'static str {
        match self {
            Self::Appearance => "字号、四款皮肤、候选框排版与招牌 7 段测速读数板",
            Self::General => "输入习惯、简繁输出、快捷键与语言模型选项",
            Self::Toolbar => "浮动托盘三档胶囊形态、显示项、位置与测速统计",
            Self::Phrases => "管理自定义快捷短语与 /斜杠缩写，支持导入导出",
            Self::Privacy => "个性化词频学习与本地诊断观察记录均仅留存本机",
            Self::SyncAndBackup => "局域网手机协同、跨端剪贴板、配置备份恢复与服务诊断",
        }
    }

    /// Logical y-offset of this tab item in the 3-group sidebar.
    const fn sidebar_y(self) -> i32 {
        match self {
            // Group 1: 体验与外观 (header at y=78)
            Self::Appearance => 100,
            Self::General => 138,
            Self::Toolbar => 176,
            // Group 2: 词库与隐私 (header at y=224)
            Self::Phrases => 246,
            Self::Privacy => 284,
            // Group 3: 系统与协同 (header at y=332)
            Self::SyncAndBackup => 354,
        }
    }
}

const SIDEBAR_GROUPS: [(&str, i32); 3] = [
    ("体验与外观", 78),
    ("词库与隐私", 224),
    ("系统与协同", 332),
];

const TABS: [&str; 6] = [
    SettingsTab::Appearance.title(),
    SettingsTab::General.title(),
    SettingsTab::Toolbar.title(),
    SettingsTab::Phrases.title(),
    SettingsTab::Privacy.title(),
    SettingsTab::SyncAndBackup.title(),
];

fn select_settings_tab_message() -> u32 {
    static MESSAGE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MESSAGE.get_or_init(|| unsafe {
        RegisterWindowMessageW(w!("MaNongIme.SelectSettingsTab.v1"))
    })
}

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static UI_FAULTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[derive(Clone)]
pub(crate) enum DataAction {
    ClearLearning,
    UndoLearning,
    ClearObservations,
    ExportObservations(PathBuf),
    ClearTypingStats,
    /// Read-only: today's typing-speed totals for the toolbar page (docs/121).
    TypingStatsSummary,
    Diagnostics,
    /// Read-only: whether the phone-collaboration listener runs, for the 关于 page.
    PhoneLinkStatus,
    /// Read-only: Clean-Slate v2 DPAPI credentials status (detects legacy v1 needing reset).
    P2pCredentialsStatus,
    /// Explicitly deletes confirmed legacy (< v2) DPAPI credentials after user confirmation.
    ResetLegacyP2pCredentials,
    StartPhonePairing,
    PollPhonePairing,
    RespondPhonePairing { request_id: u64, accept: bool },
    CancelPhonePairing,
    ListPairedPhones,
    UnpairPhone(String),
    HubAccountStatus,
    StartHubAccountLink,
    PollHubAccountLink,
    UnlinkHubAccount,
    RefreshHubDirectory,
    RespondPendingLua {
        accept: bool,
        expected_sha384_hex: String,
    },
}
pub(crate) type ActionHandler = dyn Fn(DataAction) -> io::Result<String> + Send + Sync;
pub(crate) type ChangeHook = dyn Fn(&Configuration) + Send + Sync;
pub(crate) struct SettingsService {
    pub config: Arc<Mutex<InputConfigStore>>,
    pub actions: Option<Arc<ActionHandler>>,
    pub generation: String,
    pub directory: PathBuf,
    /// Told about every configuration saved from this window, after the store's lock is released
    /// (the host starts or stops the phone-collaboration listener here).
    pub on_change: Option<Arc<ChangeHook>>,
}
impl SettingsService {
    fn snapshot(&self) -> Configuration {
        self.config
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .document()
    }
    fn save(&self, value: Configuration) -> io::Result<()> {
        let saved = {
            let mut store = self
                .config
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if value.revision != store.document().revision {
                return Err(io::Error::other(
                    "设置已由其他操作更新，请重试；尚未覆盖任何内容。",
                ));
            }
            store.replace_document(value)?;
            store.document()
        };
        self.notify(&saved);
        Ok(())
    }
    fn import(&self, mut value: Configuration) -> io::Result<()> {
        // Security invariant: importing an external configuration or backup must never
        // silently enable LAN phone collaboration listening, cross-device clipboard sync,
        // or automatic router port mapping (PCP/NAT-PMP/UPnP).
        value.preferences.collaboration.listen = false;
        value.preferences.collaboration.clipboard_sync = false;
        value.preferences.collaboration.port_mapping = false;
        let saved = {
            let mut store = self
                .config
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.replace_document(value)?;
            store.document()
        };
        self.notify(&saved);
        Ok(())
    }
    fn change(&self, key: &str, value: Value) -> io::Result<()> {
        let saved = {
            let mut store = self
                .config
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let old = store.document();
            let candidate = if key == "shift_choice" {
                let choice = value
                    .as_u64()
                    .ok_or_else(|| io::Error::other("按键选项无效"))?;
                let mut next = old;
                next.shift_toggle = choice != 3;
                next.preferences.general.shift_keys = choice.min(2) as u8;
                next
            } else {
                old.changed(key, value)?
            };
            store.replace_document(candidate)?;
            store.document()
        };
        self.notify(&saved);
        Ok(())
    }
    fn notify(&self, saved: &Configuration) {
        if let Some(hook) = &self.on_change {
            hook(saved);
        }
    }
}

/// The 关于 page's switch for listening to paired phones (docs/mobile-p2p M3).
const PHONE_LINK_KEY: &str = "preferences.collaboration.listen";

#[derive(Clone)]
enum BindingKind {
    Toggle(&'static str),
    Choice(&'static str, Vec<(String, Value)>),
    Radio(bool),
    Tab(usize),
    Action(u16),
    Text,
    List,
    Skin(u8),
    /// A custom speed-panel colour (docs/122): dark toolbar or not, and the slot in
    /// `SPEED_SWATCHES` order.
    Color(bool, usize),
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum ControlSurface {
    Window,
    Sidebar,
    Card,
    Recessed,
}
#[derive(Clone)]
struct Binding {
    hwnd: HWND,
    id: u16,
    label: String,
    kind: BindingKind,
    area: RECT,
    pinned_y: bool,
    surface: ControlSurface,
}
#[derive(Clone, Copy)]
enum CardTone {
    Surface,
    Recessed,
    PreviewStage(bool),
    OkBanner,
}
#[derive(Clone, Copy)]
struct CardSpec {
    area: RECT,
    radius: i32,
    tone: CardTone,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum LabelTone {
    Primary,
    Secondary,
    Muted,
    Ok,
}
#[derive(Clone)]
struct LabelSpec {
    text: String,
    area: RECT,
    size: i32,
    bold: bool,
    tone: LabelTone,
}
struct FieldBrush(HBRUSH);
impl Drop for FieldBrush {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0.0));
            }
        }
    }
}
type SceneSlot = Rc<RefCell<Option<Rc<PaintSnapshot>>>>;
struct ModelCell {
    state: RefCell<Model>,
    scene: SceneSlot,
}
impl ModelCell {
    fn borrow(&self) -> std::cell::Ref<'_, Model> {
        self.state.borrow()
    }
    fn borrow_mut(&self) -> std::cell::RefMut<'_, Model> {
        self.state.borrow_mut()
    }
    fn try_borrow(&self) -> Result<std::cell::Ref<'_, Model>, std::cell::BorrowError> {
        self.state.try_borrow()
    }
    fn try_borrow_mut(&self) -> Result<std::cell::RefMut<'_, Model>, std::cell::BorrowMutError> {
        self.state.try_borrow_mut()
    }
    fn snapshot(&self) -> Option<Rc<PaintSnapshot>> {
        self.scene.borrow().clone()
    }
}
struct PaintSnapshot {
    config: Configuration,
    page: usize,
    controls: Vec<Binding>,
    cards: Vec<CardSpec>,
    labels: Vec<LabelSpec>,
    brush: Rc<FieldBrush>,
    list_brush: Rc<FieldBrush>,
    dark: bool,
    dpi: u32,
    width: i32,
    height: i32,
    visible_height: i32,
    footer: String,
    generation: String,
    scroll_x: i32,
    scroll_y: i32,
    observation_bytes: u64,
}
impl From<&Model> for PaintSnapshot {
    fn from(s: &Model) -> Self {
        Self {
            config: s.config.clone(),
            page: s.page,
            controls: s.controls.clone(),
            cards: s.cards.clone(),
            labels: s.labels.clone(),
            brush: Rc::clone(&s.brush),
            list_brush: Rc::clone(&s.list_brush),
            dark: s.dark,
            dpi: s.dpi,
            width: s.width,
            height: s.height,
            visible_height: s.visible_height,
            footer: s.footer.clone(),
            generation: s.service.generation.clone(),
            scroll_x: s.scroll_x,
            scroll_y: s.scroll_y,
            observation_bytes: s.observation_bytes,
        }
    }
}
impl PaintSnapshot {
    // §2.3 Paper & Ink (Light) / Linear Graphite (Dark) unified desktop palette.
    fn bg(&self) -> COLORREF {
        if self.dark {
            rgb(0x15, 0x18, 0x20)
        } else {
            rgb(0xFF, 0xFF, 0xFF)
        }
    }
    fn sidebar_bg(&self) -> COLORREF {
        if self.dark {
            rgb(0x0F, 0x12, 0x18)
        } else {
            rgb(0xF3, 0xF2, 0xED)
        }
    }
    fn card_bg(&self) -> COLORREF {
        if self.dark {
            rgb(0x1B, 0x1F, 0x2A)
        } else {
            rgb(0xF9, 0xF8, 0xF6)
        }
    }
    fn recessed_bg(&self) -> COLORREF {
        if self.dark {
            rgb(0x22, 0x27, 0x35)
        } else {
            rgb(0xF1, 0xEF, 0xEA)
        }
    }
    fn text(&self) -> COLORREF {
        if self.dark {
            rgb(0xF1, 0xF4, 0xF9)
        } else {
            rgb(0x18, 0x18, 0x1B)
        }
    }
    fn secondary(&self) -> COLORREF {
        if self.dark {
            rgb(0x98, 0xA2, 0xB6)
        } else {
            rgb(0x57, 0x53, 0x4E)
        }
    }
    fn muted(&self) -> COLORREF {
        if self.dark {
            rgb(0x84, 0x8F, 0xA6)
        } else {
            rgb(0x78, 0x71, 0x6C)
        }
    }
    fn border(&self) -> COLORREF {
        if self.dark {
            rgb(0x2A, 0x30, 0x3E)
        } else {
            rgb(0xE2, 0xDF, 0xD8)
        }
    }
    fn border_strong(&self) -> COLORREF {
        if self.dark {
            rgb(0x3F, 0x48, 0x5C)
        } else {
            rgb(0xC7, 0xC3, 0xBA)
        }
    }
    fn field(&self) -> COLORREF {
        self.recessed_bg()
    }
    fn accent(&self) -> COLORREF {
        // Light accent #B24320 keeps all 3 channels < 180 for native contrast probes (5.38:1 vs white).
        if self.dark {
            rgb(0xC4, 0x4B, 0x26)
        } else {
            rgb(0xB2, 0x43, 0x20)
        }
    }
    fn accent_soft(&self) -> COLORREF {
        if self.dark {
            rgb(0x2D, 0x1F, 0x1D)
        } else {
            rgb(0xFA, 0xF0, 0xEC)
        }
    }
    fn accent_text(&self) -> COLORREF {
        // Keep light text < 180 on every channel and dark text > 120 on every channel so
        // automated native-control contrast probes measure clear glyph ink in both themes.
        if self.dark {
            rgb(0xF0, 0x9A, 0x7E)
        } else {
            rgb(0x9E, 0x39, 0x19)
        }
    }
    fn ok_bg(&self) -> COLORREF {
        if self.dark {
            rgb(0x13, 0x2B, 0x1E)
        } else {
            rgb(0xEB, 0xF7, 0xEE)
        }
    }
    fn ok_text(&self) -> COLORREF {
        if self.dark {
            rgb(0x4A, 0xDE, 0x80)
        } else {
            rgb(0x15, 0x80, 0x3D)
        }
    }
    fn danger(&self) -> COLORREF {
        rgb(0xD6, 0x45, 0x3D)
    }
    fn danger_bg(&self) -> COLORREF {
        if self.dark {
            rgb(0x35, 0x1D, 0x20)
        } else {
            rgb(0xFD, 0xEC, 0xEB)
        }
    }
    fn danger_text(&self) -> COLORREF {
        if self.dark {
            rgb(0xF2, 0x8B, 0x82)
        } else {
            rgb(0xA6, 0x2A, 0x1D)
        }
    }
    fn backdrop_color(&self, surface: ControlSurface) -> COLORREF {
        match surface {
            ControlSurface::Window => self.bg(),
            ControlSurface::Sidebar => self.sidebar_bg(),
            ControlSurface::Card => self.card_bg(),
            ControlSurface::Recessed => self.recessed_bg(),
        }
    }
    fn sidebar_subtitle(&self) -> String {
        if self.generation.is_empty() {
            return format!("v{} · 本地引擎", env!("CARGO_PKG_VERSION"));
        }
        let trimmed = self.generation.trim();
        let ver = trimmed.split('-').next().unwrap_or(trimmed);
        if ver.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            format!("v{ver} · 本地引擎")
        } else if ver.starts_with('v') && ver.as_bytes().get(1).is_some_and(u8::is_ascii_digit) {
            format!("{ver} · 本地引擎")
        } else {
            format!("{trimmed} · 本地引擎")
        }
    }
    fn value(&self, key: &str) -> Value {
        if key == "shift_choice" {
            return json!(if self.config.shift_toggle {
                self.config.preferences.general.shift_keys
            } else {
                3
            });
        }
        let mut value = serde_json::to_value(&self.config).unwrap_or(Value::Null);
        for name in key.split('.') {
            value = value.get(name).cloned().unwrap_or(Value::Null);
        }
        value
    }
}
struct Model {
    hwnd: HWND,
    service: Arc<SettingsService>,
    config: Configuration,
    page: usize,
    controls: Vec<Binding>,
    reusable_controls: Vec<Binding>,
    phrase_draft: [String; 2],
    cards: Vec<CardSpec>,
    labels: Vec<LabelSpec>,
    font: HFONT,
    font_dpi: u32,
    pending_dpi: Option<u32>,
    layout_revision: u64,
    brush: Rc<FieldBrush>,
    list_brush: Rc<FieldBrush>,
    scene: SceneSlot,
    dark: bool,
    advanced: bool,
    dpi: u32,
    width: i32,
    height: i32,
    footer: String,
    quit: bool,
    selected_phrase: Option<usize>,
    attached: bool,
    visible_width: i32,
    visible_height: i32,
    scroll_x: i32,
    scroll_y: i32,
    next_surface: ControlSurface,
    observation_bytes: u64,
    typing_summary: String,
    phone_link_status: String,
    p2p_legacy_credentials_notice: Option<String>,
}
impl Drop for Model {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(self.font.0));
        }
    }
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | ((g as u32) << 8) | ((b as u32) << 16))
}
fn scale(n: i32, dpi: u32) -> i32 {
    ((i64::from(n) * i64::from(dpi) + 48) / 96) as i32
}
fn rect(l: i32, t: i32, r: i32, b: i32) -> RECT {
    RECT {
        left: l,
        top: t,
        right: r,
        bottom: b,
    }
}
fn theme_dark(config: &Configuration) -> bool {
    if config.preferences.appearance.theme == 1 {
        return false;
    }
    if config.preferences.appearance.theme == 2 {
        return true;
    }
    use windows::Win32::System::Registry::*;
    let mut light = 1_u32;
    let mut bytes = 4_u32;
    let _ = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut light).cast()),
            Some(&raw mut bytes),
        )
    };
    light == 0
}
fn sidebar_scroll_y(scroll_y: i32, visible_height: i32) -> i32 {
    scroll_y.min((SIDEBAR_MIN_H - visible_height).max(0))
}
fn active_screen_preset(app: &ime_preferences_windows::Appearance) -> Option<u16> {
    match (
        app.ui_scale,
        app.high_dpi_ui_scale,
        app.header_height,
        app.preedit_size,
        app.candidate_size,
        app.row_height,
    ) {
        (90, 0, 30, 13, 14, 28) | (90, 0, 38, 18, 16, 32) => Some(23),
        (100, 0, 34, 15, 16, 34) | (100, 0, 48, 20, 18, 38) => Some(24),
        (100, 125, 34, 15, 16, 34) | (100, 125, 48, 20, 18, 38) => Some(25),
        _ => None,
    }
}
fn active_toolbar_form_preset(tb: &ime_preferences_windows::Toolbar) -> Option<u16> {
    if tb.collapsed {
        Some(27)
    } else if !tb.speedometer {
        Some(28)
    } else {
        Some(29)
    }
}
impl Model {
    fn publish_scene(&self) {
        *self.scene.borrow_mut() = Some(Rc::new(PaintSnapshot::from(self)));
    }
    fn field(&self) -> COLORREF {
        if self.dark {
            rgb(0x22, 0x27, 0x35)
        } else {
            rgb(0xF1, 0xEF, 0xEA)
        }
    }
    fn card_bg(&self) -> COLORREF {
        if self.dark {
            rgb(0x1B, 0x1F, 0x2A)
        } else {
            rgb(0xF9, 0xF8, 0xF6)
        }
    }
    fn value(&self, key: &str) -> Value {
        if key == "shift_choice" {
            return json!(if self.config.shift_toggle {
                self.config.preferences.general.shift_keys
            } else {
                3
            });
        }
        let mut value = serde_json::to_value(&self.config).unwrap_or(Value::Null);
        for name in key.split('.') {
            value = value.get(name).cloned().unwrap_or(Value::Null);
        }
        value
    }
    fn card(&mut self, area: RECT, radius: i32, tone: CardTone) {
        self.cards.push(CardSpec { area, radius, tone });
    }
    fn label(&mut self, text: &str, area: RECT, size: i32, bold: bool) {
        let tone = if size <= 13 {
            LabelTone::Secondary
        } else {
            LabelTone::Primary
        };
        self.label_toned(text, area, size, bold, tone);
    }
    fn label_toned(&mut self, text: &str, area: RECT, size: i32, bold: bool, tone: LabelTone) {
        self.labels.push(LabelSpec {
            text: text.into(),
            area,
            size,
            bold,
            tone,
        });
    }
    fn child(
        &mut self,
        label: &str,
        class: PCWSTR,
        style: u32,
        area: RECT,
        kind: BindingKind,
    ) -> HWND {
        let id = 100 + self.controls.len() as u16;
        let pinned_y = matches!(kind, BindingKind::Tab(_));
        let surface = if pinned_y {
            ControlSurface::Sidebar
        } else {
            self.next_surface
        };
        let pos_y = if pinned_y {
            sidebar_scroll_y(self.scroll_y, self.visible_height)
        } else {
            self.scroll_y
        };
        let caption = match &kind {
            BindingKind::Toggle(key) => format!(
                "{label}：{}",
                if self.value(key).as_bool().unwrap_or(false) {
                    "启用"
                } else {
                    "关闭"
                }
            ),
            BindingKind::Choice(key, values) => format_choice_caption(label, values, &self.value(key)),
            BindingKind::Radio(value) => format!(
                "{label}：{}",
                if self.config.traditional == *value {
                    "已选"
                } else {
                    "未选"
                }
            ),
            BindingKind::Skin(skin_id) => format!(
                "{}{}",
                SKIN_NAMES.get(usize::from(*skin_id)).copied().unwrap_or("奶油宇宙"),
                if self.config.preferences.appearance.skin == *skin_id {
                    "（当前）"
                } else {
                    ""
                }
            ),
            BindingKind::Color(dark, slot) => format!(
                "{label}：{}",
                format_color(speed_color(&self.config, *dark, *slot))
            ),
            BindingKind::Text => self.phrase_draft[self
                .controls
                .iter()
                .filter(|b| matches!(b.kind, BindingKind::Text))
                .count()
                .min(1)]
            .clone(),
            _ => label.to_owned(),
        };
        let text = wide(&caption);
        let reused = self
            .reusable_controls
            .iter()
            .position(|old| same_binding(old, label, &kind));
        let hwnd = if let Some(index) = reused {
            let old = self.reusable_controls.swap_remove(index);
            unsafe {
                SetWindowLongPtrW(old.hwnd, GWLP_ID, id as isize);
                let _ = SetWindowPos(
                    old.hwnd,
                    None,
                    scale(area.left - self.scroll_x, self.dpi),
                    scale(area.top - pos_y, self.dpi),
                    scale(area.right - area.left, self.dpi),
                    scale(area.bottom - area.top, self.dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOREDRAW,
                );
                if !matches!(kind, BindingKind::Text) && control_text(old.hwnd) != caption {
                    let _ = SetWindowTextW(old.hwnd, PCWSTR(text.as_ptr()));
                }
            }
            old.hwnd
        } else {
            unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class,
                    PCWSTR(text.as_ptr()),
                    WINDOW_STYLE(WS_CHILD.0 | WS_TABSTOP.0 | style),
                    scale(area.left - self.scroll_x, self.dpi),
                    scale(area.top - pos_y, self.dpi),
                    scale(area.right - area.left, self.dpi),
                    scale(area.bottom - area.top, self.dpi),
                    Some(self.hwnd),
                    Some(HMENU(id as usize as *mut _)),
                    None,
                    None,
                )
            }
            .unwrap_or_default()
        };
        if !hwnd.is_invalid() {
            unsafe {
                SendMessageW(
                    hwnd,
                    WM_SETFONT,
                    Some(WPARAM(self.font.0 as usize)),
                    Some(LPARAM(0)),
                );
                if matches!(kind, BindingKind::List) {
                    SendMessageW(
                        hwnd,
                        LB_SETITEMHEIGHT,
                        Some(WPARAM(0)),
                        Some(LPARAM(scale(38, self.dpi) as isize)),
                    );
                }
            }
        }
        if !matches!(kind, BindingKind::Text | BindingKind::List) {
            rendering::install_button(hwnd);
        }
        self.controls.push(Binding {
            hwnd,
            id,
            label: label.into(),
            kind,
            area,
            pinned_y,
            surface,
        });
        hwnd
    }
    fn button(&mut self, label: &str, area: RECT, kind: BindingKind) -> HWND {
        self.child(label, w!("BUTTON"), BS_OWNERDRAW as u32, area, kind)
    }
    fn toggle_row(&mut self, label: &str, key: &'static str, x: i32, y: i32, width: i32) {
        // Silent high-contrast switch: 42pt track + >=12pt trailing backdrop margin for native probes.
        self.label(
            label,
            rect(x, y, x + width - TOGGLE_W - 8, y + 32),
            14,
            false,
        );
        self.toggle_at(label, key, x + width, y);
    }
    /// A switch whose visible track ends at `right`.
    fn toggle_at(&mut self, label: &str, key: &'static str, right: i32, y: i32) {
        let edge = right + TOGGLE_OVERHANG;
        self.button(
            label,
            rect(edge - TOGGLE_W, y, edge, y + 32),
            BindingKind::Toggle(key),
        );
    }
    fn labeled_choice<S: Into<String>>(
        &mut self,
        label: &str,
        key: &'static str,
        x: i32,
        y: i32,
        width: i32,
        options: Vec<(S, Value)>,
    ) {
        self.label_toned(label, rect(x, y, x + width, y + 18), 12, false, LabelTone::Secondary);
        let area = rect(x, y + 20, x + width, y + 50);
        self.button(
            label,
            area,
            BindingKind::Choice(
                key,
                options
                    .into_iter()
                    .map(|(s, v)| (s.into(), v))
                    .collect(),
            ),
        );
    }
    fn inline_choice(
        &mut self,
        label: &str,
        key: &'static str,
        x: i32,
        y: i32,
        label_w: i32,
        ctrl_w: i32,
        options: Vec<(&str, Value)>,
    ) {
        self.label(label, rect(x, y, x + label_w, y + 30), 14, false);
        let area = rect(x + label_w + 6, y, x + label_w + 6 + ctrl_w, y + 30);
        self.button(
            label,
            area,
            BindingKind::Choice(
                key,
                options
                    .into_iter()
                    .map(|(s, v)| (s.to_owned(), v))
                    .collect(),
            ),
        );
    }
    fn action(&mut self, text: &str, x: i32, y: i32, width: i32, height: i32, id: u16) {
        self.button(
            text,
            rect(x, y, x + width, y + height),
            BindingKind::Action(id),
        );
    }
    /// The appearance page grows by a row for each toolbar theme with custom speed-panel colours
    /// (docs/122).
    fn content_height(&self) -> i32 {
        let appearance = &self.config.preferences.appearance;
        let custom = [&appearance.speed_light, &appearance.speed_dark]
            .into_iter()
            .filter(|panel| panel.style == SPEED_STYLE_CUSTOM)
            .count() as i32;
        match SettingsTab::from_index(self.page) {
            SettingsTab::Appearance => 738 + 44 * custom,
            SettingsTab::General if self.advanced => 710,
            SettingsTab::Toolbar => 694,
            SettingsTab::SyncAndBackup => 804,
            _ => 640,
        }
    }
    fn choices(values: &[(&'static str, u8)]) -> Vec<(&'static str, Value)> {
        values.iter().map(|(s, v)| (*s, json!(v))).collect()
    }
    fn layout(&mut self) {
        self.layout_revision += 1;
        let redraw = rendering::RedrawBatch::begin(self.hwnd, self.controls.iter().map(|b| b.hwnd));
        let edits: Vec<_> = self
            .controls
            .iter()
            .filter(|c| matches!(c.kind, BindingKind::Text))
            .map(|c| control_text(c.hwnd))
            .collect();
        if edits.len() == 2 {
            self.phrase_draft = [edits[0].clone(), edits[1].clone()];
        }
        self.reusable_controls = std::mem::take(&mut self.controls);
        self.cards.clear();
        self.labels.clear();
        self.next_surface = ControlSurface::Card;
        let mut client = RECT::default();
        let _ = unsafe { GetClientRect(self.hwnd, &raw mut client) };
        self.dpi = self
            .pending_dpi
            .take()
            .unwrap_or_else(|| crate::dpi_util::window_dpi(self.hwnd));
        for _ in 0..3 {
            let _ = unsafe { GetClientRect(self.hwnd, &raw mut client) };
            self.visible_width = client.right * 96 / self.dpi as i32;
            self.visible_height = client.bottom * 96 / self.dpi as i32;
            self.width = self.visible_width.max(960);
            self.height = self.visible_height.max(self.content_height());
            self.scroll_x = self.scroll_x.clamp(0, self.width - self.visible_width);
            self.scroll_y = self.scroll_y.clamp(0, self.height - self.visible_height);
            for (bar, total, visible, pos) in [
                (SB_HORZ, self.width, self.visible_width, self.scroll_x),
                (SB_VERT, self.height, self.visible_height, self.scroll_y),
            ] {
                let info = SCROLLINFO {
                    cbSize: size_of::<SCROLLINFO>() as u32,
                    fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
                    nMin: 0,
                    nMax: total - 1,
                    nPage: visible as u32,
                    nPos: pos,
                    ..Default::default()
                };
                unsafe {
                    SetScrollInfo(self.hwnd, bar, &info, true);
                }
            }
        }
        let dark = theme_dark(&self.config);
        let changed_theme = self.layout_revision == 1
            || self.dark != dark
            || self.brush.0.is_invalid()
            || self.list_brush.0.is_invalid();
        self.dark = dark;
        let old_font = if self.font_dpi != self.dpi {
            self.font
        } else {
            HFONT::default()
        };
        unsafe {
            if changed_theme {
                self.brush = Rc::new(FieldBrush(CreateSolidBrush(self.field())));
                self.list_brush = Rc::new(FieldBrush(CreateSolidBrush(self.card_bg())));
            }
            if self.font.is_invalid() || self.font_dpi != self.dpi {
                self.font_dpi = self.dpi;
                self.font = CreateFontW(
                    -scale(14, self.dpi),
                    0,
                    0,
                    0,
                    400,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    0,
                    w!("Microsoft YaHei UI"),
                );
            }
            if changed_theme {
                let value = BOOL::from(dark);
                let _ = DwmSetWindowAttribute(
                    self.hwnd,
                    DWMWA_USE_IMMERSIVE_DARK_MODE,
                    (&raw const value).cast(),
                    size_of::<BOOL>() as u32,
                );
            }
        }
        self.observation_bytes =
            std::fs::metadata(self.service.directory.join("daily-use-observations.dpapi"))
                .map_or(0, |m| m.len());
        self.typing_summary = match &self.service.actions {
            Some(handler) => handler(DataAction::TypingStatsSummary)
                .unwrap_or_else(|_| "暂时读不到测速记录".into()),
            None => "预览模式：今日累计 0 字 · 实时统计在正常输入后显示".into(),
        };
        self.phone_link_status = match &self.service.actions {
            Some(handler) => handler(DataAction::PhoneLinkStatus)
                .unwrap_or_else(|error| format!("手机协同：状态读取失败（{error}）")),
            None => "手机协同：设置预览不启动监听".to_owned(),
        };
        self.p2p_legacy_credentials_notice = match &self.service.actions {
            Some(handler) => handler(DataAction::P2pCredentialsStatus)
                .ok()
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .and_then(|v| {
                    if v["needs_repairing"].as_bool() == Some(true) {
                        let msg = v["message"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .unwrap_or("检测到旧版协同凭据，请点击「重置旧版凭据」后重新扫码配对或绑定 imehub 账号。");
                        Some(msg.to_owned())
                    } else {
                        None
                    }
                }),
            None => None,
        };

        let w = self.width;
        let left = SIDEBAR_W + 26;
        let right_edge = w - 26;
        let inner_w = right_edge - left;
        for tab in SettingsTab::ALL {
            let y = tab.sidebar_y();
            self.button(
                tab.title(),
                rect(12, y, SIDEBAR_W - 12, y + 34),
                BindingKind::Tab(tab.index()),
            );
        }

        let current_tab = SettingsTab::from_index(self.page);
        self.label(
            current_tab.title(),
            rect(left, 12, right_edge - 230, 38),
            20,
            true,
        );
        self.label_toned(
            current_tab.subtitle(),
            rect(left, 39, right_edge - 230, 58),
            12,
            false,
            LabelTone::Secondary,
        );
        self.next_surface = ControlSurface::Window;
        if matches!(
            current_tab,
            SettingsTab::Appearance
                | SettingsTab::General
                | SettingsTab::Toolbar
                | SettingsTab::Privacy
        ) {
            self.action("恢复本页默认", right_edge - 126, 17, 126, 32, 15);
        } else if matches!(current_tab, SettingsTab::Phrases) {
            self.action("导入短语", right_edge - 224, 17, 108, 32, 5);
            self.action("导出短语", right_edge - 108, 17, 108, 32, 6);
        }

        self.next_surface = ControlSurface::Card;
        match current_tab {
            SettingsTab::Appearance => {
                let stage_dark = match self.config.preferences.appearance.theme {
                    1 => false,
                    2 => true,
                    _ => self.dark,
                };
                self.card(
                    rect(left, APPEARANCE_STAGE.0, right_edge, APPEARANCE_STAGE.1),
                    10,
                    CardTone::PreviewStage(stage_dark),
                );

                let g_gap = 12;
                let cell_w = (inner_w - CARD_PAD * 2 - g_gap * 2) / 3;
                let cx1 = left + CARD_PAD;
                let cx2 = cx1 + cell_w + g_gap;
                let cx3 = cx2 + cell_w + g_gap;
                self.card(rect(left, 232, right_edge, 386), 10, CardTone::Surface);
                self.labeled_choice(
                    "候选排列",
                    "preferences.appearance.orientation",
                    cx1,
                    242,
                    cell_w,
                    Self::choices(&[("竖排", 0), ("横排", 1)]),
                );
                self.labeled_choice(
                    "整体缩放",
                    "preferences.appearance.ui_scale",
                    cx2,
                    242,
                    cell_w,
                    Self::choices(&[
                        ("75%", 75),
                        ("85%", 85),
                        ("90%", 90),
                        ("100% (标准)", 100),
                        ("110%", 110),
                        ("125%", 125),
                        ("140%", 140),
                        ("150%", 150),
                        ("175%", 175),
                        ("200%", 200),
                    ]),
                );
                self.labeled_choice(
                    "高分屏缩放",
                    "preferences.appearance.high_dpi_ui_scale",
                    cx3,
                    242,
                    cell_w,
                    Self::choices(&[
                        ("跟随整体", 0),
                        ("100%", 100),
                        ("110%", 110),
                        ("115%", 115),
                        ("125% (推荐)", 125),
                        ("140%", 140),
                        ("150%", 150),
                        ("175%", 175),
                        ("200%", 200),
                    ]),
                );
                self.label(
                    "场景与双屏预设（高亮当前生效项）",
                    rect(cx1, 300, right_edge - CARD_PAD, 320),
                    13,
                    true,
                );
                self.action("紧凑 90%", cx1, 322, cell_w, 32, 23);
                self.action("标准 100%", cx2, 322, cell_w, 32, 24);
                self.action("双屏高分 125%", cx3, 322, cell_w, 32, 25);
                self.label_toned(
                    "高分屏缩放对系统 ≥150% 屏幕单独生效，外接 1080p 屏自动保持整体缩放",
                    rect(cx1, 358, right_edge - CARD_PAD, 380),
                    12,
                    false,
                    LabelTone::Secondary,
                );

                self.card(rect(left, 398, right_edge, 494), 10, CardTone::Surface);
                self.label(
                    "皮肤与明暗主题",
                    rect(left + 18, 408, right_edge - 230, 432),
                    14,
                    true,
                );
                self.inline_choice(
                    "明暗主题",
                    "preferences.appearance.theme",
                    right_edge - CARD_PAD - 128 - 6 - 64,
                    406,
                    64,
                    128,
                    Self::choices(&[("跟随系统", 0), ("浅色", 1), ("深色", 2)]),
                );
                let skin_gap = 10;
                let skin_w = (inner_w - 36 - skin_gap * 3) / 4;
                for skin_id in 0..ime_preferences_windows::SKINS {
                    let sx = left + 18 + i32::from(skin_id) * (skin_w + skin_gap);
                    self.button(
                        SKIN_NAMES.get(usize::from(skin_id)).copied().unwrap_or("奶油宇宙"),
                        rect(sx, 442, sx + skin_w, 482),
                        BindingKind::Skin(skin_id),
                    );
                }

                let app_cfg = &self.config.preferences.appearance;
                let custom_count = [&app_cfg.speed_light, &app_cfg.speed_dark]
                    .into_iter()
                    .filter(|p| p.style == SPEED_STYLE_CUSTOM)
                    .count() as i32;
                let font_choices = crate::system_fonts::installed_chinese_font_choices(&app_cfg.font);
                let card3_bottom = 724 + 44 * custom_count;
                self.card(rect(left, 506, right_edge, card3_bottom), 10, CardTone::Surface);
                self.label(
                    "候选框字体与测速读数板",
                    rect(left + 18, 516, right_edge - 200, 540),
                    14,
                    true,
                );
                self.toggle_row(
                    "候选注解",
                    "preferences.appearance.annotations",
                    right_edge - CARD_PAD - 126,
                    512,
                    126,
                );

                self.labeled_choice(
                    "候选框字体",
                    "preferences.appearance.font",
                    cx1,
                    546,
                    cell_w,
                    font_choices,
                );
                self.labeled_choice(
                    "拼音字号",
                    "preferences.appearance.preedit_size",
                    cx2,
                    546,
                    cell_w,
                    Self::choices(&[
                        ("11", 11),
                        ("12", 12),
                        ("13", 13),
                        ("14", 14),
                        ("15 (默认)", 15),
                        ("16", 16),
                        ("18", 18),
                        ("20", 20),
                        ("22", 22),
                        ("24", 24),
                        ("28", 28),
                        ("32", 32),
                    ]),
                );
                self.labeled_choice(
                    "候选字号",
                    "preferences.appearance.candidate_size",
                    cx3,
                    546,
                    cell_w,
                    Self::choices(&[
                        ("11", 11),
                        ("12", 12),
                        ("13", 13),
                        ("14", 14),
                        ("16 (默认)", 16),
                        ("18", 18),
                        ("20", 20),
                        ("22", 22),
                        ("24", 24),
                        ("28", 28),
                        ("32", 32),
                    ]),
                );
                self.labeled_choice(
                    "输入框高度",
                    "preferences.appearance.header_height",
                    cx1,
                    604,
                    cell_w,
                    Self::choices(&[
                        ("极紧凑 (26)", 26),
                        ("紧凑 (30)", 30),
                        ("标准 (34)", 34),
                        ("适中 (38)", 38),
                        ("舒展 (48)", 48),
                        ("宽松 (56)", 56),
                    ]),
                );
                self.labeled_choice(
                    "候选行高",
                    "preferences.appearance.row_height",
                    cx2,
                    604,
                    cell_w,
                    Self::choices(&[
                        ("极紧凑 (24)", 24),
                        ("紧凑 (28)", 28),
                        ("适中 (32)", 32),
                        ("标准 (34)", 34),
                        ("宽松 (38)", 38),
                        ("舒展 (44)", 44),
                        ("大号 (60)", 60),
                    ]),
                );
                self.labeled_choice(
                    "每页候选数",
                    "preferences.appearance.page_size",
                    cx3,
                    604,
                    cell_w,
                    Self::choices(&[("3 个", 3), ("5 个", 5), ("7 个", 7), ("9 个", 9)]),
                );

                let styles = Self::choices(&[
                    ("色调底板", 0),
                    ("灰色面板", 1),
                    ("细框", 2),
                    ("黑底霓虹", 3),
                    ("跟随皮肤", SPEED_STYLE_SKIN),
                    ("点阵", SPEED_STYLE_MATRIX),
                    ("自定义", SPEED_STYLE_CUSTOM),
                ]);
                self.labeled_choice(
                    "显示模式",
                    "preferences.appearance.diagnostics",
                    cx1,
                    662,
                    cell_w,
                    vec![("日常", json!(false)), ("调试对照", json!(true))],
                );
                self.labeled_choice(
                    "浅色测速读数板",
                    "preferences.appearance.speed_light.style",
                    cx2,
                    662,
                    cell_w,
                    styles.clone(),
                );
                self.labeled_choice(
                    "深色测速读数板",
                    "preferences.appearance.speed_dark.style",
                    cx3,
                    662,
                    cell_w,
                    styles,
                );

                let mut cy = 720;
                for (dark_mode, name, reset_id) in [(false, "浅色配色", 18), (true, "深色配色", 19)] {
                    let appearance = &self.config.preferences.appearance;
                    let panel = if dark_mode {
                        &appearance.speed_dark
                    } else {
                        &appearance.speed_light
                    };
                    if panel.style != SPEED_STYLE_CUSTOM {
                        continue;
                    }
                    self.label(name, rect(left + 18, cy, left + 92, cy + 32), 13, false);
                    let sw_w = ((inner_w - 36 - 80 - 94) / SPEED_COLORS as i32 - 4).clamp(48, 66);
                    for (slot, swatch) in SPEED_SWATCHES.iter().enumerate() {
                        let sx = left + 96 + slot as i32 * (sw_w + 4);
                        self.button(
                            swatch,
                            rect(sx, cy, sx + sw_w, cy + 32),
                            BindingKind::Color(dark_mode, slot),
                        );
                    }
                    self.action("恢复预设", right_edge - CARD_PAD - 86, cy, 86, 32, reset_id);
                    cy += 44;
                }
            }
            SettingsTab::General => {
                let col_gap = 28;
                let col_w = (inner_w - col_gap) / 2;
                let col2_x = left + col_w + col_gap;

                self.card(rect(left, 80, right_edge, 318), 10, CardTone::Surface);
                self.label(
                    "输入模式与简繁输出",
                    rect(left + 18, 92, right_edge - 18, 114),
                    14,
                    true,
                );
                self.toggle_row("默认中文输入", "chinese_mode", left + 18, 120, col_w - 18);
                self.toggle_row(
                    "中文全角标点",
                    "full_width_punctuation",
                    left + 18,
                    156,
                    col_w - 18,
                );
                self.toggle_row(
                    "符号与表情候选",
                    "preferences.general.symbol_candidates",
                    left + 18,
                    192,
                    col_w - 18,
                );
                self.toggle_row(
                    "诗词名著与民俗候选",
                    "preferences.general.classics_candidates",
                    left + 18,
                    228,
                    col_w - 18,
                );
                self.toggle_row(
                    "按应用记忆中英文",
                    "preferences.general.remember_app_mode",
                    col2_x,
                    120,
                    col_w - 18,
                );
                self.toggle_row(
                    "下一词联想",
                    "preferences.general.next_word_prediction",
                    col2_x,
                    156,
                    col_w - 18,
                );
                self.toggle_row(
                    "斜杠 / 快捷符号",
                    "preferences.general.slash_symbols",
                    col2_x,
                    192,
                    col_w - 18,
                );
                self.toggle_row(
                    "候选出处标注",
                    "preferences.appearance.classics_subtitle",
                    col2_x,
                    228,
                    col_w - 18,
                );
                self.label("输出文字", rect(left + 18, 274, left + 90, 304), 14, false);
                self.button(
                    "简体中文",
                    rect(left + 96, 274, left + 206, 306),
                    BindingKind::Radio(false),
                );
                self.button(
                    "繁體中文",
                    rect(left + 214, 274, left + 324, 306),
                    BindingKind::Radio(true),
                );
                let sample_box = rect(right_edge - 216, 276, right_edge - 18, 304);
                self.card(sample_box, 6, CardTone::Recessed);

                self.card(rect(left, 332, right_edge, 480), 10, CardTone::Surface);
                self.label(
                    "快捷键与翻页习惯",
                    rect(left + 18, 344, right_edge - 18, 366),
                    14,
                    true,
                );
                let key_w = (inner_w - 36 - 24) / 3;
                self.labeled_choice(
                    "Shift 切换",
                    "shift_choice",
                    left + 18,
                    374,
                    key_w,
                    Self::choices(&[
                        ("左右 Shift", 0),
                        ("左 Shift", 1),
                        ("右 Shift", 2),
                        ("关闭", 3),
                    ]),
                );
                self.labeled_choice(
                    "翻页方式",
                    "preferences.general.page_keys",
                    left + 18 + key_w + 12,
                    374,
                    key_w,
                    Self::choices(&[
                        ("- / = 与 PageUp / PageDown", 0),
                        ("仅 PageUp / PageDown", 1),
                        ("仅 - / =（含 +）", 2),
                    ]),
                );
                self.labeled_choice(
                    "输入中按 Shift",
                    "preferences.general.shift_raw",
                    left + 18 + (key_w + 12) * 2,
                    374,
                    key_w,
                    vec![
                        ("原样提交拼音", json!(true)),
                        ("提交当前候选", json!(false)),
                    ],
                );
                self.toggle_row(
                    "Ctrl+Shift+R 回退重选刚上屏词",
                    "preferences.general.reconvert_shortcut",
                    left + 18,
                    436,
                    inner_w - 36,
                );

                let adv_bottom = if self.advanced { 686 } else { 586 };
                self.card(rect(left, 494, right_edge, adv_bottom), 10, CardTone::Surface);
                self.label(
                    "高级输入选项：拼写纠错、模糊音、增强语言模型",
                    rect(left + 18, 506, right_edge - 150, 532),
                    14,
                    true,
                );
                self.action(
                    if self.advanced { "收起选项 ▲" } else { "展开选项 ▼" },
                    right_edge - 134,
                    505,
                    116,
                    28,
                    1,
                );
                if self.advanced {
                    self.toggle_row(
                        "错拼纠正",
                        "preferences.general.correction",
                        left + 18,
                        550,
                        col_w - 18,
                    );
                    self.toggle_row(
                        "模糊声母",
                        "preferences.general.fuzzy_initials",
                        col2_x,
                        550,
                        col_w - 18,
                    );
                    self.toggle_row(
                        "增强语言模型",
                        "preferences.general.enhanced_model",
                        left + 18,
                        592,
                        col_w - 18,
                    );
                    self.toggle_row(
                        "模糊韵母",
                        "preferences.general.fuzzy_finals",
                        col2_x,
                        592,
                        col_w - 18,
                    );
                    self.label_toned(
                        "增强语言模型：整句候选更准确，会稍增内存与首次启动耗时，可随时关闭。",
                        rect(left + 18, 640, right_edge - 18, 670),
                        12,
                        false,
                        LabelTone::Secondary,
                    );
                } else {
                    self.label_toned(
                        "当前配置包含拼音纠错、模糊音容错与整句增强模型，点击右上角即可展开调整。",
                        rect(left + 18, 544, right_edge - 18, 570),
                        12,
                        false,
                        LabelTone::Secondary,
                    );
                }
            }
            SettingsTab::Toolbar => {
                let stage_dark = match self.config.preferences.appearance.theme {
                    1 => false,
                    2 => true,
                    _ => self.dark,
                };
                self.card(
                    rect(left, TOOLBAR_STAGE.0, right_edge, TOOLBAR_STAGE.1),
                    10,
                    CardTone::PreviewStage(stage_dark),
                );

                self.card(rect(left, 186, right_edge, 268), 10, CardTone::Surface);
                self.label(
                    "托盘快捷形态预设（高亮当前生效形态）",
                    rect(left + 18, 196, right_edge - 18, 216),
                    13,
                    true,
                );
                let form_gap = 10;
                let form_w = (inner_w - 36 - form_gap * 2) / 3;
                self.action("极简微豆", left + 18, 222, form_w, 34, 27);
                self.action(
                    "日常精简胶囊",
                    left + 18 + form_w + form_gap,
                    222,
                    form_w,
                    34,
                    28,
                );
                self.action(
                    "特色测速胶囊",
                    left + 18 + (form_w + form_gap) * 2,
                    222,
                    right_edge - 18 - (left + 18 + (form_w + form_gap) * 2),
                    34,
                    29,
                );

                self.card(rect(left, 280, right_edge, 512), 10, CardTone::Surface);
                self.label(
                    "浮动托盘行为与显示项",
                    rect(left + 18, 292, right_edge - 18, 316),
                    14,
                    true,
                );
                let col_gap = 28;
                let col_w = (inner_w - 36 - col_gap) / 2;
                let col1_x = left + 18;
                let col2_x = col1_x + col_w + col_gap;
                for (idx, (label, key)) in [
                    ("显示浮动工具条", "preferences.toolbar.visible"),
                    ("仅在输入法活动时显示", "preferences.toolbar.auto_hide"),
                    ("记住工具条位置", "preferences.toolbar.remember_position"),
                    ("折叠为极简微豆", "preferences.toolbar.collapsed"),
                    ("显示中/英状态徽章", "preferences.toolbar.mode_icon"),
                    ("显示 简/繁 状态文字", "preferences.toolbar.mode_text"),
                    ("显示标点按钮", "preferences.toolbar.punctuation"),
                    ("显示 7 段测速读数板", "preferences.toolbar.speedometer"),
                    ("显示更多菜单按钮", "preferences.toolbar.settings_button"),
                ]
                .into_iter()
                .enumerate()
                {
                    let x = if idx % 2 == 0 { col1_x } else { col2_x };
                    let y = 324 + (idx as i32 / 2) * 36;
                    self.toggle_row(label, key, x, y, col_w);
                }
                self.label_toned(
                    "微豆保留迷你测速，双击展开，右键打开快捷菜单",
                    rect(col2_x, 468, right_edge - 18, 500),
                    12,
                    false,
                    LabelTone::Muted,
                );

                self.card(rect(left, 524, right_edge, 680), 10, CardTone::Surface);
                self.label(
                    "今日输入测速与窗口位置",
                    rect(left + 18, 536, right_edge - 320, 560),
                    14,
                    true,
                );
                self.label_toned(
                    "仅计上屏字数与时长，不记录正文且自动跳过密码框",
                    rect(right_edge - 310, 538, right_edge - 18, 558),
                    12,
                    false,
                    LabelTone::Muted,
                );
                let stats_box = rect(left + 18, 568, right_edge - 18, 612);
                self.card(stats_box, 8, CardTone::Recessed);
                let summary_copy = self.typing_summary.clone();
                self.label(
                    &summary_copy,
                    rect(
                        stats_box.left + 14,
                        stats_box.top,
                        stats_box.right - 14,
                        stats_box.bottom,
                    ),
                    14,
                    false,
                );

                self.action("恢复默认位置", left + 18, 628, 152, 34, 2);
                self.action("清空测速记录", left + 182, 628, 152, 34, 17);
                self.label_toned(
                    "悬停测速板显示今日趋势浮卡，拖出屏幕自动回弹",
                    rect(left + 348, 628, right_edge - 18, 662),
                    12,
                    false,
                    LabelTone::Secondary,
                );
                if self.service.actions.is_none() {
                    for c in self
                        .controls
                        .iter()
                        .filter(|c| matches!(c.kind, BindingKind::Action(17)))
                    {
                        unsafe {
                            let _ = EnableWindow(c.hwnd, false);
                        }
                    }
                }
            }
            SettingsTab::Phrases => {
                self.card(rect(left, 80, right_edge, 180), 10, CardTone::Surface);
                self.label("新增或编辑自定义短语", rect(left + 18, 92, right_edge - 18, 114), 14, true);
                self.label_toned(
                    "输入码（拼音或 /斜杠码）",
                    rect(left + 18, 116, left + 180, 134),
                    12,
                    false,
                    LabelTone::Secondary,
                );
                self.label_toned(
                    "展开短语文字",
                    rect(left + 184, 116, right_edge - 240, 134),
                    12,
                    false,
                    LabelTone::Secondary,
                );
                self.child(
                    "输入码",
                    w!("EDIT"),
                    ES_AUTOHSCROLL as u32,
                    rect(left + 26, 139, left + 166, 163),
                    BindingKind::Text,
                );
                self.child(
                    "短语文字",
                    w!("EDIT"),
                    ES_AUTOHSCROLL as u32,
                    rect(left + 192, 139, right_edge - 252, 163),
                    BindingKind::Text,
                );
                self.action("添加 / 保存", right_edge - 234, 134, 116, 34, 3);
                self.action("删除所选", right_edge - 110, 134, 92, 34, 4);

                let table_rect = rect(left, 194, right_edge, 608);
                self.card(table_rect, 10, CardTone::Surface);
                self.label_toned("输入码", rect(left + 20, 195, left + 132, 229), 12, true, LabelTone::Secondary);
                self.label_toned("展开短语内容", rect(left + 144, 195, right_edge - 108, 229), 12, true, LabelTone::Secondary);
                self.label_toned("状态", rect(right_edge - 92, 195, right_edge - 18, 229), 12, true, LabelTone::Secondary);

                let list = self.child(
                    "",
                    w!("LISTBOX"),
                    (LBS_NOTIFY as u32)
                        | (LBS_OWNERDRAWFIXED as u32)
                        | (LBS_HASSTRINGS as u32)
                        | WS_VSCROLL.0,
                    rect(left + 2, 232, right_edge - 2, 574),
                    BindingKind::List,
                );
                self.sync_phrase_actions();
                unsafe {
                    SendMessageW(list, LB_RESETCONTENT, None, None);
                }
                for phrase in &self.config.preferences.phrases {
                    let text = wide(&format!("{}    →    {}", phrase.code, phrase.text));
                    unsafe {
                        SendMessageW(
                            list,
                            LB_ADDSTRING,
                            None,
                            Some(LPARAM(text.as_ptr() as isize)),
                        );
                    }
                }
                if let Some(index) = self.selected_phrase {
                    unsafe {
                        SendMessageW(list, LB_SETCURSEL, Some(WPARAM(index)), None);
                    }
                }
                self.label_toned(
                    &format!(
                        "共 {} 条自定义短语 · 点击列表行可载入上方修改",
                        self.config.preferences.phrases.len()
                    ),
                    rect(left + 18, 575, right_edge - 18, 607),
                    12,
                    false,
                    LabelTone::Secondary,
                );
            }
            SettingsTab::Privacy => {
                self.card(rect(left, 80, right_edge, 228), 10, CardTone::Surface);
                self.label(
                    "个性化词频学习",
                    rect(left + 18, 96, right_edge - 96, 120),
                    15,
                    true,
                );
                self.button(
                    "个性化词频学习",
                    rect(
                        right_edge - CARD_PAD + TOGGLE_OVERHANG - TOGGLE_W,
                        94,
                        right_edge - CARD_PAD + TOGGLE_OVERHANG,
                        126,
                    ),
                    BindingKind::Toggle("preferences.privacy.learning"),
                );
                self.label_toned(
                    "记住你常用的词组与语境排序；清空学习记录不会删除手动添加的自定义短语。",
                    rect(left + 18, 126, right_edge - 18, 154),
                    13,
                    false,
                    LabelTone::Secondary,
                );
                self.action("撤销上次学习", left + 18, 174, 148, 34, 16);
                self.action("清空学习记录", left + 178, 174, 148, 34, 7);

                self.card(rect(left, 242, right_edge, 480), 10, CardTone::Surface);
                self.label(
                    "本地使用观察记录",
                    rect(left + 18, 256, right_edge - 96, 280),
                    15,
                    true,
                );
                self.button(
                    "本地使用观察记录",
                    rect(
                        right_edge - CARD_PAD + TOGGLE_OVERHANG - TOGGLE_W,
                        254,
                        right_edge - CARD_PAD + TOGGLE_OVERHANG,
                        286,
                    ),
                    BindingKind::Toggle("preferences.privacy.observations"),
                );
                self.label_toned(
                    "仅用于本地复现卡顿或候选误判问题；达到容量上限后自动停止追加。",
                    rect(left + 18, 286, right_edge - 18, 314),
                    13,
                    false,
                    LabelTone::Secondary,
                );
                let meter_box = rect(left + 18, 326, right_edge - 18, 396);
                self.card(meter_box, 8, CardTone::Recessed);
                self.next_surface = ControlSurface::Recessed;
                self.inline_choice(
                    "容量上限",
                    "preferences.privacy.observation_limit_mb",
                    meter_box.right - 196,
                    meter_box.top + 20,
                    62,
                    112,
                    Self::choices(&[
                        ("25 MB", 25),
                        ("50 MB", 50),
                        ("100 MB", 100),
                        ("200 MB", 200),
                    ]),
                );
                self.next_surface = ControlSurface::Card;
                self.action("导出加密观察记录", left + 18, 422, 174, 34, 9);
                self.action("清空观察记录", left + 204, 422, 148, 34, 8);

                self.card(rect(left, 496, right_edge, 544), 8, CardTone::OkBanner);
                self.label_toned(
                    "所有词频学习数据与诊断观察日志均只保存在本地磁盘，绝不上传至任何服务器。",
                    rect(left + 18, 496, right_edge - 18, 544),
                    13,
                    false,
                    LabelTone::Ok,
                );

                if self.service.actions.is_none() {
                    for c in self
                        .controls
                        .iter()
                        .filter(|c| matches!(c.kind, BindingKind::Action(7..=9 | 16)))
                    {
                        unsafe {
                            let _ = EnableWindow(c.hwnd, false);
                        }
                    }
                }
            }
            SettingsTab::SyncAndBackup => {
                self.card(rect(left, 80, right_edge, 364), 10, CardTone::Surface);
                self.label(
                    &format!(
                        "手机协同与跨端剪贴板 · 网络协议 {}",
                        local_net_protocol_badge()
                    ),
                    rect(left + 18, 94, right_edge - 18, 118),
                    15,
                    true,
                );
                let phone_copy = self
                    .p2p_legacy_credentials_notice
                    .clone()
                    .unwrap_or_else(|| self.phone_link_status.clone());
                self.label_toned(
                    &phone_copy,
                    rect(left + 18, 120, right_edge - 18, 142),
                    12,
                    false,
                    LabelTone::Secondary,
                );
                self.toggle_row(
                    "启用局域网手机协同",
                    PHONE_LINK_KEY,
                    left + 18,
                    152,
                    inner_w - 36,
                );
                self.toggle_row(
                    "跨端加密剪贴板同步（自动跳过密码管理器）",
                    PHONE_CLIPBOARD_KEY,
                    left + 18,
                    192,
                    inner_w - 36,
                );
                self.toggle_row(
                    "路由器自动端口映射（PCP/NAT-PMP/UPnP，默认关闭）",
                    PHONE_PORT_MAPPING_KEY,
                    left + 18,
                    232,
                    inner_w - 36,
                );
                self.sync_collaboration_controls();
                let collab_hint = if self.p2p_legacy_credentials_notice.is_some() {
                    "检测到旧版 v1 协同凭据与纯血 v2 不兼容；点击右侧「重置旧版凭据」清理后即可重新配对或绑定。"
                } else {
                    "配对二维码、已配对手机与跨网协同中心（含 Lua 同步审查）均在本机完成端到端握手。"
                };
                self.label_toned(
                    collab_hint,
                    rect(left + 18, 272, right_edge - 18, 294),
                    12,
                    false,
                    LabelTone::Muted,
                );
                self.action("配对新手机", left + 18, 308, 144, 34, 21);
                self.action("已配对手机", left + 176, 308, 144, 34, 22);
                self.action("多端协同中心", left + 332, 308, 152, 34, 20);
                if self.p2p_legacy_credentials_notice.is_some() {
                    self.action("重置旧版凭据", left + 496, 308, 132, 34, 30);
                }

                self.card(rect(left, 376, right_edge, 528), 10, CardTone::Surface);
                self.label(
                    "配置与自定义短语备份恢复",
                    rect(left + 18, 390, right_edge - 18, 414),
                    15,
                    true,
                );
                self.label_toned(
                    "导出文件包含外观皮肤、按键偏好、应用状态记忆和自定义短语；恢复全部默认不会删除自定义短语与个人学习数据。",
                    rect(left + 18, 420, right_edge - 18, 452),
                    12,
                    false,
                    LabelTone::Secondary,
                );
                self.action("导出配置文件…", left + 18, 468, 154, 36, 10);
                self.action("导入配置文件…", left + 186, 468, 154, 36, 11);
                self.action("恢复全部默认设置", right_edge - 188, 468, 168, 36, 12);

                self.card(rect(left, 540, right_edge, 778), 10, CardTone::Surface);
                self.label(
                    "当码农想要个输入法",
                    rect(left + 84, 560, right_edge - 246, 588),
                    18,
                    true,
                );
                self.label_toned(
                    "本地中文拼音输入法 · GPL-3.0-only · 零云端上传",
                    rect(left + 84, 590, right_edge - 246, 614),
                    13,
                    false,
                    LabelTone::Secondary,
                );
                let pill_rect = rect(right_edge - 220, 560, right_edge - 18, 586);
                self.card(pill_rect, 13, CardTone::OkBanner);
                self.label_toned(
                    if self.service.actions.is_some() {
                        "● 输入服务正在运行"
                    } else {
                        "● 独立设置预览（隔离配置）"
                    },
                    rect(
                        pill_rect.left + 12,
                        pill_rect.top,
                        pill_rect.right - 12,
                        pill_rect.bottom,
                    ),
                    12,
                    true,
                    LabelTone::Ok,
                );
                self.label_toned(
                    &format!("版本：{}", self.service.generation),
                    rect(right_edge - 240, 592, right_edge - 18, 614),
                    12,
                    false,
                    LabelTone::Muted,
                );
                self.action("打开配置目录", left + 18, 632, 140, 34, 13);
                self.action("打开日志目录", left + 170, 632, 140, 34, 26);
                self.action("导出诊断摘要", left + 320, 632, 140, 34, 14);
                self.toggle_row(
                    "启用本地故障诊断日志（默认关闭，不含输入内容）",
                    "preferences.privacy.diagnostic_log",
                    left + 18,
                    682,
                    inner_w - 36,
                );
                self.label_toned(
                    "诊断日志与摘要仅记录皮肤、渲染与连接状态，不包含短语文字或实际输入内容。",
                    rect(left + 18, 726, right_edge - 18, 752),
                    12,
                    false,
                    LabelTone::Muted,
                );
            }
        }
        for control in self.reusable_controls.drain(..) {
            if !control.hwnd.is_invalid() {
                let _ = unsafe { DestroyWindow(control.hwnd) };
            }
        }
        if !old_font.is_invalid() {
            let _ = unsafe { DeleteObject(HGDIOBJ(old_font.0)) };
        }
        self.publish_scene();
        redraw.finish(self.controls.iter().map(|b| b.hwnd));
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }
    /// 删除所选 only makes sense once a row is selected.
    fn sync_phrase_actions(&self) {
        for control in self
            .controls
            .iter()
            .filter(|c| matches!(c.kind, BindingKind::Action(4)))
        {
            unsafe {
                let _ = EnableWindow(control.hwnd, self.selected_phrase.is_some());
            }
        }
    }
    fn sync_collaboration_controls(&self) {
        let listen = self.config.preferences.collaboration.listen;
        for c in self.controls.iter().filter(|c| {
            matches!(
                c.kind,
                BindingKind::Toggle(key)
                    if key == PHONE_CLIPBOARD_KEY || key == PHONE_PORT_MAPPING_KEY
            )
        }) {
            unsafe {
                let _ = EnableWindow(c.hwnd, listen);
            }
        }
    }
    fn refresh_values(&mut self) {
        // Caption changes can synchronously ask BUTTON to owner-draw, too.
        // Keep them in the same redraw transaction as page changes.
        let redraw = rendering::RedrawBatch::begin(self.hwnd, self.controls.iter().map(|b| b.hwnd));
        for binding in &self.controls {
            let caption = match &binding.kind {
                BindingKind::Toggle(key) => format!(
                    "{}：{}",
                    binding.label,
                    if self.value(key).as_bool().unwrap_or(false) {
                        "启用"
                    } else {
                        "关闭"
                    }
                ),
                BindingKind::Radio(value) => format!(
                    "{}：{}",
                    binding.label,
                    if self.config.traditional == *value {
                        "已选"
                    } else {
                        "未选"
                    }
                ),
                BindingKind::Skin(skin_id) => format!(
                    "{}{}",
                    SKIN_NAMES.get(usize::from(*skin_id)).copied().unwrap_or("奶油宇宙"),
                    if self.config.preferences.appearance.skin == *skin_id {
                        "（当前）"
                    } else {
                        ""
                    }
                ),
                BindingKind::Choice(key, values) => {
                    format_choice_caption(&binding.label, values, &self.value(key))
                }
                BindingKind::Color(dark, slot) => format!(
                    "{}：{}",
                    binding.label,
                    format_color(speed_color(&self.config, *dark, *slot))
                ),
                _ => continue,
            };
            if control_text(binding.hwnd) != caption {
                let caption = wide(&caption);
                let _ = unsafe { SetWindowTextW(binding.hwnd, PCWSTR(caption.as_ptr())) };
            }
        }
        self.sync_collaboration_controls();
        self.publish_scene();
        redraw.finish(self.controls.iter().map(|b| b.hwnd));
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }
    fn scroll(&mut self, x: i32, y: i32) {
        let x = x.clamp(0, self.width - self.visible_width);
        let y = y.clamp(0, self.height - self.visible_height);
        if self.scroll_x == x && self.scroll_y == y {
            return;
        }
        let redraw = rendering::RedrawBatch::begin(self.hwnd, self.controls.iter().map(|b| b.hwnd));
        self.scroll_x = x;
        self.scroll_y = y;
        let sb_scroll_y = sidebar_scroll_y(self.scroll_y, self.visible_height);
        for b in &self.controls {
            let r = b.area;
            let sy = if b.pinned_y { sb_scroll_y } else { self.scroll_y };
            let _ = unsafe {
                SetWindowPos(
                    b.hwnd,
                    None,
                    scale(r.left - self.scroll_x, self.dpi),
                    scale(r.top - sy, self.dpi),
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
        }
        for (bar, pos) in [(SB_HORZ, self.scroll_x), (SB_VERT, self.scroll_y)] {
            let info = SCROLLINFO {
                cbSize: size_of::<SCROLLINFO>() as u32,
                fMask: SIF_POS,
                nPos: pos,
                ..Default::default()
            };
            unsafe {
                SetScrollInfo(self.hwnd, bar, &info, true);
            }
        }
        self.publish_scene();
        redraw.finish(self.controls.iter().map(|b| b.hwnd));
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }
}

fn same_binding(old: &Binding, label: &str, kind: &BindingKind) -> bool {
    match (&old.kind, kind) {
        (BindingKind::Tab(a), BindingKind::Tab(b)) => a == b,
        (BindingKind::Action(a), BindingKind::Action(b)) => a == b,
        (BindingKind::Toggle(a), BindingKind::Toggle(b)) => a == b,
        (BindingKind::Choice(a, _), BindingKind::Choice(b, _)) => a == b,
        (BindingKind::Radio(a), BindingKind::Radio(b)) => a == b,
        (BindingKind::Skin(a), BindingKind::Skin(b)) => a == b,
        (BindingKind::Color(a, x), BindingKind::Color(b, y)) => a == b && x == y,
        (BindingKind::Text, BindingKind::Text) | (BindingKind::List, BindingKind::List) => {
            old.label == label
        }
        _ => false,
    }
}

pub(crate) fn open(service: Arc<SettingsService>) -> isize {
    open_impl(service, false, true).map_or(0, |hwnd| hwnd.0 as isize)
}
pub(crate) fn close_owned() {
    let hwnd = HWND(WINDOW.load(Ordering::Acquire) as *mut _);
    if !hwnd.is_invalid() {
        let _ = unsafe { DestroyWindow(hwnd) };
    }
}
pub(crate) fn translate_message(message: &MSG) -> bool {
    let hwnd = HWND(WINDOW.load(Ordering::Acquire) as *mut _);
    if !hwnd.is_invalid()
        && message.message == WM_KEYDOWN
        && (message.hwnd == hwnd || unsafe { IsChild(hwnd, message.hwnd) }.as_bool())
    {
        rendering::focus_cues(hwnd, true);
    }
    let handled = !hwnd.is_invalid()
        && (message.hwnd == hwnd || unsafe { IsChild(hwnd, message.hwnd) }.as_bool())
        && unsafe { IsDialogMessageW(hwnd, message) }.as_bool();
    if handled
        && let Some(owner) = unsafe { model(hwnd) }
        && let Ok(mut state) = owner.try_borrow_mut()
    {
        let focus = unsafe { GetFocus() };
        if let Some(binding) = state.controls.iter().find(|b| b.hwnd == focus)
            && !binding.pinned_y
        {
            let r = binding.area;
            let x = if r.left < state.scroll_x {
                r.left
            } else if r.right > state.scroll_x + state.visible_width {
                r.right - state.visible_width
            } else {
                state.scroll_x
            };
            let y = if r.top < state.scroll_y {
                r.top
            } else if r.bottom > state.scroll_y + state.visible_height {
                r.bottom - state.visible_height
            } else {
                state.scroll_y
            };
            state.scroll(x, y);
        }
    }
    handled
}
fn open_impl(service: Arc<SettingsService>, quit: bool, show: bool) -> windows::core::Result<HWND> {
    let existing = HWND(WINDOW.load(Ordering::Acquire) as *mut _);
    if unsafe { IsWindow(Some(existing)) }.as_bool() {
        ensure_window_visible_on_monitor(existing, show);
        if show {
            unsafe {
                let _ = ShowWindow(existing, SW_RESTORE);
                let _ = SetForegroundWindow(existing);
            }
        }
        return Ok(existing);
    }
    let instance = unsafe { GetModuleHandleW(None) }?;
    let class = WNDCLASSW {
        lpfnWndProc: Some(wnd_proc),
        hInstance: HINSTANCE(instance.0),
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }?,
        hIcon: unsafe { LoadIconW(Some(HINSTANCE(instance.0)), PCWSTR(101 as *const u16)) }
            .unwrap_or_default(),
        lpszClassName: CLASS,
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&class);
    }
    crate::system_fonts::refresh_system_fonts();
    let config = service.snapshot();
    let scene = Rc::new(RefCell::new(None));
    let initial = Model {
        hwnd: HWND::default(),
        service,
        config,
        page: 0,
        controls: Vec::new(),
        reusable_controls: Vec::new(),
        phrase_draft: Default::default(),
        cards: Vec::new(),
        labels: Vec::new(),
        font: HFONT::default(),
        font_dpi: 0,
        pending_dpi: None,
        layout_revision: 0,
        brush: Rc::new(FieldBrush(unsafe { CreateSolidBrush(rgb(44, 44, 41)) })),
        list_brush: Rc::new(FieldBrush(unsafe { CreateSolidBrush(rgb(35, 35, 33)) })),
        scene: Rc::clone(&scene),
        dark: true,
        advanced: false,
        dpi: 96,
        width: 1004,
        height: 700,
        footer: "更改后自动保存".into(),
        quit,
        selected_phrase: None,
        attached: false,
        visible_width: 1004,
        visible_height: 700,
        scroll_x: 0,
        scroll_y: 0,
        next_surface: ControlSurface::Card,
        observation_bytes: 0,
        typing_summary: String::new(),
        phone_link_status: String::new(),
        p2p_legacy_credentials_notice: None,
    };
    initial.publish_scene();
    let state = Rc::new(ModelCell {
        state: RefCell::new(initial),
        scene,
    });
    let pointer = Rc::into_raw(Rc::clone(&state));
    let result = unsafe {
        CreateWindowExW(
            WS_EX_APPWINDOW | WS_EX_COMPOSITED,
            CLASS,
            w!("当码农想要个输入法 · 设置"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1020,
            740,
            None,
            None,
            Some(HINSTANCE(instance.0)),
            Some(pointer.cast()),
        )
    };
    match result {
        Ok(hwnd) => {
            WINDOW.store(hwnd.0 as isize, Ordering::Release);
            let monitor = if show {
                let mut cursor = POINT::default();
                if unsafe { GetCursorPos(&raw mut cursor) }.is_ok() {
                    unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) }
                } else {
                    unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) }
                }
            } else {
                unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) }
            };
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
                let dpi = crate::dpi_util::monitor_dpi(monitor);
                if let Ok(mut st) = state.try_borrow_mut() {
                    st.dpi = dpi;
                    st.pending_dpi = Some(dpi);
                }
                let margin = scale(24, dpi);
                let width = scale(DEFAULT_W, dpi).min((info.rcWork.right - info.rcWork.left - margin).max(scale(580, dpi)));
                let height = scale(DEFAULT_H, dpi).min((info.rcWork.bottom - info.rcWork.top - margin).max(scale(400, dpi)));
                let _ = unsafe {
                    SetWindowPos(
                        hwnd,
                        None,
                        info.rcWork.left + (info.rcWork.right - info.rcWork.left - width) / 2,
                        info.rcWork.top + (info.rcWork.bottom - info.rcWork.top - height) / 2,
                        width,
                        height,
                        SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    )
                };
            }
            rendering::focus_cues(hwnd, false);
            if show {
                unsafe {
                    let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
                    let _ = SetForegroundWindow(hwnd);
                }
            }
            Ok(hwnd)
        }
        Err(error) => {
            if !state.borrow().attached {
                unsafe {
                    drop(Rc::from_raw(pointer));
                }
            }
            Err(error)
        }
    }
}
unsafe fn model(hwnd: HWND) -> Option<Rc<ModelCell>> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const ModelCell;
    if ptr.is_null() {
        None
    } else {
        unsafe {
            Rc::increment_strong_count(ptr);
            Some(Rc::from_raw(ptr))
        }
    }
}
unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        dispatch(hwnd, message, wparam, lparam)
    }))
    .unwrap_or_else(|_| {
        UI_FAULTS.fetch_add(1, Ordering::Relaxed);
        rendering::request_frame(hwnd);
        LRESULT(0)
    })
}
unsafe fn dispatch(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
            (&*(create.lpCreateParams as *const ModelCell))
                .borrow_mut()
                .attached = true;
        }
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    if message == WM_NCDESTROY {
        let ptr = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *const ModelCell;
        if !ptr.is_null() {
            let state = unsafe { Rc::from_raw(ptr) };
            let quit = state.try_borrow().is_ok_and(|s| s.quit);
            WINDOW.store(0, Ordering::Release);
            if quit {
                unsafe {
                    PostQuitMessage(0);
                }
            }
        }
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    if message == WM_CLOSE {
        let _ = unsafe { DestroyWindow(hwnd) };
        return LRESULT(0);
    }
    let Some(owner) = (unsafe { model(hwnd) }) else {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    };
    if matches!(
        message,
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_CTLCOLORBTN
    ) {
        if let Some(state) = owner.snapshot() {
            let dc = HDC(wparam.0 as *mut _);
            let is_list = message == WM_CTLCOLORLISTBOX;
            unsafe {
                SetTextColor(dc, state.text());
                SetBkColor(dc, if is_list { state.card_bg() } else { state.field() });
            }
            let hbr = if is_list { state.list_brush.0.0 } else { state.brush.0.0 };
            return LRESULT(hbr as isize);
        }
    }
    if message == WM_MEASUREITEM {
        if let Some(state) = owner.snapshot() {
            let mis = unsafe { &mut *(lparam.0 as *mut MEASUREITEMSTRUCT) };
            mis.itemHeight = scale(38, state.dpi).max(20) as u32;
            return LRESULT(1);
        }
    }
    if message == select_settings_tab_message() {
        let target = wparam.0.min(TABS.len() - 1);
        if let Ok(mut state) = owner.try_borrow_mut() {
            if state.page != target {
                state.page = target;
                state.selected_phrase = None;
                state.scroll_x = 0;
                state.scroll_y = 0;
                state.layout();
            }
        }
        return LRESULT(0);
    }
    if message == rendering::PRESENT {
        unsafe {
            let _ = RedrawWindow(
                Some(hwnd),
                None,
                None,
                RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_FRAME | RDW_NOERASE,
            );
        }
        return LRESULT(0);
    }
    if message == WM_DRAWITEM {
        if let Some(state) = owner.snapshot() {
            draw_control(&state, unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) });
        } else {
            rendering::request_frame(hwnd);
        }
        return LRESULT(1);
    }
    if message == WM_PAINT {
        let mut ps = PAINTSTRUCT::default();
        let dc = unsafe { BeginPaint(hwnd, &raw mut ps) };
        if let Some(state) = owner.snapshot() {
            let mut area = RECT::default();
            let _ = unsafe { GetClientRect(hwnd, &raw mut area) };
            rendering::buffered(dc, area, |back| paint(back, &state));
        } else {
            rendering::request_frame(hwnd);
        }
        unsafe {
            let _ = EndPaint(hwnd, &ps);
        }
        return LRESULT(0);
    }
    if message == WM_PRINTCLIENT {
        if let Some(scene) = owner.snapshot() {
            let mut area = RECT::default();
            let _ = unsafe { GetClientRect(hwnd, &raw mut area) };
            rendering::buffered(HDC(wparam.0 as *mut _), area, |back| paint(back, &scene));
        }
        return LRESULT(0);
    }
    if message == WM_ERASEBKGND {
        return LRESULT(1);
    }
    if message == WM_COMMAND {
        let id = (wparam.0 & 0xffff) as u16;
        let notification = (wparam.0 >> 16) as u16;
        // EDIT sends EN_CHANGE/EN_UPDATE while text is being populated or printed.
        // They are not settings commands and must not borrow the controller again.
        if notification != BN_CLICKED as u16 && notification != LBN_SELCHANGE as u16 {
            return LRESULT(0);
        }
        let binding = match owner.try_borrow() {
            Ok(state) => state.controls.iter().find(|b| b.id == id).cloned(),
            Err(_) => {
                let _ = unsafe { PostMessageW(Some(hwnd), WM_COMMAND, wparam, lparam) };
                return LRESULT(0);
            }
        };
        if let Some(binding) = binding {
            if let Err(error) = execute_command(&owner, binding, notification) {
                show_error(hwnd, &error.to_string());
                if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                    let mut state = owner.borrow_mut();
                    state.config = state.service.snapshot();
                    if state.page != 3 {
                        state.layout();
                    }
                }
            }
        }
        return LRESULT(0);
    }
    if message == WM_GETMINMAXINFO {
        let dpi = owner
            .try_borrow()
            .map_or_else(|_| crate::dpi_util::window_dpi(hwnd), |state| state.dpi.max(96));
        let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
        info.ptMinTrackSize = POINT {
            x: scale(580, dpi),
            y: scale(400, dpi),
        };
        return LRESULT(0);
    }
    if message == WM_DPICHANGED {
        let new_dpi = crate::dpi_util::wparam_dpi(wparam, hwnd);
        if let Ok(mut state) = owner.try_borrow_mut() {
            state.dpi = new_dpi;
            state.pending_dpi = Some(new_dpi);
        }
        let suggested = lparam.0 as *const RECT;
        if !suggested.is_null() {
            let r = unsafe { *suggested };
            let mut w = r.right.saturating_sub(r.left);
            let mut h = r.bottom.saturating_sub(r.top);
            let mon = unsafe { MonitorFromRect(&raw const r, MONITOR_DEFAULTTONEAREST) };
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if crate::dpi_util::monitor_dpi(mon) == new_dpi
                && unsafe { GetMonitorInfoW(mon, &raw mut info) }.as_bool()
            {
                let work_w = (info.rcWork.right - info.rcWork.left).max(scale(580, new_dpi));
                let work_h = (info.rcWork.bottom - info.rcWork.top).max(scale(400, new_dpi));
                w = w.min(work_w);
                h = h.min(work_h);
            }
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    w,
                    h,
                    SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
        }
        let needs_layout = owner
            .try_borrow()
            .is_ok_and(|state| state.pending_dpi.is_some());
        if needs_layout && let Ok(mut state) = owner.try_borrow_mut() {
            state.layout();
        }
        unsafe {
            let _ = RedrawWindow(
                Some(hwnd),
                None,
                None,
                RDW_ERASE | RDW_INVALIDATE | RDW_FRAME | RDW_ALLCHILDREN,
            );
        }
        return LRESULT(0);
    }
    // DefWindowProc itself can run nested paint/print/focus processing. Delegate
    // unhandled messages without ever borrowing the mutable controller.
    if !matches!(
        message,
        WM_CREATE
            | WM_SIZE
            | WM_MOUSEWHEEL
            | WM_VSCROLL
            | WM_HSCROLL
            | WM_TIMER
            | WM_SETTINGCHANGE
            | WM_THEMECHANGED
            | WM_SYSCOLORCHANGE
            | WM_FONTCHANGE
    ) {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    let Ok(mut state) = owner.try_borrow_mut() else {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    };
    match message {
        WM_CREATE => {
            state.hwnd = hwnd;
            state.layout();
            unsafe {
                SetTimer(Some(hwnd), 71, 300, None);
            }
            LRESULT(0)
        }
        WM_SIZE => {
            state.layout();
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as u16 as i16) as i32;
            let x = state.scroll_x;
            let y = state.scroll_y - delta / 120 * 48;
            state.scroll(x, y);
            LRESULT(0)
        }
        WM_VSCROLL | WM_HSCROLL => {
            let horizontal = message == WM_HSCROLL;
            let code = (wparam.0 & 0xffff) as u32;
            let mut info = SCROLLINFO {
                cbSize: size_of::<SCROLLINFO>() as u32,
                fMask: SIF_TRACKPOS,
                ..Default::default()
            };
            unsafe {
                let _ = GetScrollInfo(
                    hwnd,
                    if horizontal { SB_HORZ } else { SB_VERT },
                    &raw mut info,
                );
            }
            let current = if horizontal {
                state.scroll_x
            } else {
                state.scroll_y
            };
            let page = if horizontal {
                state.visible_width
            } else {
                state.visible_height
            };
            let next = match code {
                0 => current - 24,
                1 => current + 24,
                2 => current - page,
                3 => current + page,
                4 | 5 => info.nTrackPos,
                6 => 0,
                7 => i32::MAX,
                _ => current,
            };
            let (x, y) = if horizontal {
                (next, state.scroll_y)
            } else {
                (state.scroll_x, next)
            };
            state.scroll(x, y);
            LRESULT(0)
        }
        WM_TIMER => {
            let latest = state.service.snapshot();
            if latest.revision != state.config.revision {
                let speed_custom_changed = (latest.preferences.appearance.speed_light.style
                    == SPEED_STYLE_CUSTOM)
                    != (state.config.preferences.appearance.speed_light.style == SPEED_STYLE_CUSTOM)
                    || (latest.preferences.appearance.speed_dark.style == SPEED_STYLE_CUSTOM)
                        != (state.config.preferences.appearance.speed_dark.style
                            == SPEED_STYLE_CUSTOM);
                let phrases_changed = state.page == 3
                    && latest.preferences.phrases != state.config.preferences.phrases;
                state.config = latest;
                if theme_dark(&state.config) != state.dark
                    || speed_custom_changed
                    || phrases_changed
                {
                    state.layout();
                } else {
                    state.refresh_values();
                }
            }
            LRESULT(0)
        }
        WM_FONTCHANGE => {
            crate::system_fonts::refresh_system_fonts();
            state.layout();
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED | WM_SYSCOLORCHANGE => {
            state.layout();
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

fn ensure_window_visible_on_monitor(hwnd: HWND, show: bool) {
    let mut win_rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &raw mut win_rect) }.is_err() {
        return;
    }
    let monitor = unsafe { MonitorFromRect(&raw const win_rect, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
        return;
    }
    let work = info.rcWork;
    let intersects = win_rect.right > work.left + 40
        && win_rect.left < work.right - 40
        && win_rect.bottom > work.top + 40
        && win_rect.top < work.bottom - 40;
    if intersects {
        return;
    }
    let target_monitor = if show {
        let mut cursor = POINT::default();
        if unsafe { GetCursorPos(&raw mut cursor) }.is_ok() {
            unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) }
        } else {
            monitor
        }
    } else {
        monitor
    };
    let mut target_info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(target_monitor, &raw mut target_info) }.as_bool() {
        return;
    }
    let twork = target_info.rcWork;
    let dpi = crate::dpi_util::monitor_dpi(target_monitor);
    let margin = scale(24, dpi);
    let width = scale(DEFAULT_W, dpi).min((twork.right - twork.left - margin).max(scale(580, dpi)));
    let height = scale(DEFAULT_H, dpi).min((twork.bottom - twork.top - margin).max(scale(400, dpi)));
    if let Ok(owner) = unsafe { model(hwnd) }.ok_or(())
        && let Ok(mut state) = owner.try_borrow_mut()
    {
        state.dpi = dpi;
        state.pending_dpi = Some(dpi);
    }
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            None,
            twork.left + (twork.right - twork.left - width) / 2,
            twork.top + (twork.bottom - twork.top - height) / 2,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        )
    };
}

fn fill(dc: HDC, r: RECT, color: COLORREF) {
    let b = unsafe { CreateSolidBrush(color) };
    unsafe {
        FillRect(dc, &r, b);
        let _ = DeleteObject(HGDIOBJ(b.0));
    }
}
fn rounded(dc: HDC, r: RECT, radius: i32, color: COLORREF, border: COLORREF) {
    if rendering::shape(dc, r, radius, Some(color), Some((border, 1.0))) {
        return;
    }
    unsafe {
        let b = CreateSolidBrush(color);
        let p = CreatePen(PS_SOLID, 1, border);
        let ob = SelectObject(dc, HGDIOBJ(b.0));
        let op = SelectObject(dc, HGDIOBJ(p.0));
        let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, radius * 2, radius * 2);
        SelectObject(dc, op);
        SelectObject(dc, ob);
        let _ = DeleteObject(HGDIOBJ(p.0));
        let _ = DeleteObject(HGDIOBJ(b.0));
    }
}
fn text(dc: HDC, s: &str, r: RECT, color: COLORREF, size: i32, bold: bool, dpi: u32) {
    text_aligned(dc, s, r, color, size, bold, dpi, DT_LEFT);
}
fn text_aligned(
    dc: HDC,
    s: &str,
    mut r: RECT,
    color: COLORREF,
    size: i32,
    bold: bool,
    dpi: u32,
    alignment: DRAW_TEXT_FORMAT,
) {
    if s.is_empty() || r.right <= r.left || r.bottom <= r.top {
        return;
    }
    let f = unsafe {
        CreateFontW(
            -scale(size, dpi),
            0,
            0,
            0,
            if bold { 700 } else { 400 },
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Microsoft YaHei UI"),
        )
    };
    let mut s: Vec<u16> = s.encode_utf16().collect();
    unsafe {
        let old = SelectObject(dc, HGDIOBJ(f.0));
        SetTextColor(dc, color);
        SetBkMode(dc, TRANSPARENT);
        DrawTextW(
            dc,
            &mut s,
            &mut r,
            alignment | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(f.0));
    }
}
#[allow(clippy::too_many_arguments)]
fn preview_text_aligned(
    dc: HDC,
    family: &str,
    s: &str,
    mut r: RECT,
    color: COLORREF,
    size: i32,
    bold: bool,
    dpi: u32,
    alignment: DRAW_TEXT_FORMAT,
) {
    if s.is_empty() || r.right <= r.left || r.bottom <= r.top {
        return;
    }
    let px_size = scale(size, dpi).max(8) as f32;
    if rendering::draw_dwrite_text(dc, family, s, r, color, px_size, bold, alignment) {
        return;
    }
    let gdi_family = crate::system_fonts::resolve_gdi_face_name(family);
    let mut wide_family: Vec<u16> = gdi_family.encode_utf16().take(31).collect();
    wide_family.push(0);
    let height = -scale(size, dpi);
    // Avoid synthetic GDI bolding on single-weight calligraphic fonts like LXGW WenKai.
    let weight = if bold && family.eq_ignore_ascii_case("Microsoft YaHei UI") {
        700
    } else {
        400
    };
    let make_font = |face: PCWSTR| unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            face,
        )
    };
    let mut f = make_font(PCWSTR(wide_family.as_ptr()));
    if f.is_invalid() {
        return;
    }
    let mut wide_text: Vec<u16> = s.encode_utf16().collect();
    unsafe {
        let mut old = SelectObject(dc, HGDIOBJ(f.0));
        if !family.eq_ignore_ascii_case(ime_preferences_windows::LEGACY_DEFAULT_FONT_FAMILY) {
            let mut face_buf = [0_u16; 64];
            let face_len = GetTextFaceW(dc, Some(&mut face_buf));
            if face_len > 0 {
                let end = face_buf[..usize::try_from(face_len).unwrap_or(0)]
                    .iter()
                    .position(|ch| *ch == 0)
                    .unwrap_or(face_len as usize);
                let actual = String::from_utf16_lossy(&face_buf[..end]);
                if !actual.is_empty() && !crate::system_fonts::font_family_matches(family, &actual) {
                    let fallback = make_font(w!("Microsoft YaHei UI"));
                    if !fallback.is_invalid() {
                        SelectObject(dc, old);
                        let _ = DeleteObject(HGDIOBJ(f.0));
                        f = fallback;
                        old = SelectObject(dc, HGDIOBJ(f.0));
                    }
                }
            }
        }
        SetTextColor(dc, color);
        SetBkMode(dc, TRANSPARENT);
        DrawTextW(
            dc,
            &mut wide_text,
            &mut r,
            alignment | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(f.0));
    }
}
fn physical(r: RECT, dpi: u32) -> RECT {
    rect(
        scale(r.left, dpi),
        scale(r.top, dpi),
        scale(r.right, dpi),
        scale(r.bottom, dpi),
    )
}
fn draw_product_icon(dc: HDC, x: i32, y: i32, size: i32) {
    let drawn = unsafe {
        GetModuleHandleW(None).ok().and_then(|instance| {
            LoadImageW(
                Some(HINSTANCE(instance.0)),
                PCWSTR(101 as *const u16),
                IMAGE_ICON,
                size,
                size,
                LR_DEFAULTCOLOR,
            )
            .ok()
            .map(|icon| {
                let _ = DrawIconEx(
                    dc,
                    x,
                    y,
                    HICON(icon.0),
                    size,
                    size,
                    0,
                    None,
                    DI_NORMAL,
                );
                let _ = DestroyIcon(HICON(icon.0));
            })
        })
    };
    if drawn.is_none() {
        let r = rect(x, y, x + size, y + size);
        let pad = (size / 4).max(4);
        rounded(dc, r, (size / 4).max(4), rgb(223, 89, 46), rgb(223, 89, 46));
        rounded(
            dc,
            rect(x + pad / 2, y + pad, x + size - pad / 2, y + size - pad / 2),
            size / 3,
            rgb(247, 239, 225),
            rgb(247, 239, 225),
        );
    }
}

struct PreviewCandidatePalette {
    surface: COLORREF,
    header_top: COLORREF,
    border: COLORREF,
    text: COLORREF,
    preedit: COLORREF,
    selected: COLORREF,
    selected_text: COLORREF,
    selection_indicator: COLORREF,
    selection_index: COLORREF,
    muted: COLORREF,
}

fn preview_palette(
    app: &ime_preferences_windows::Appearance,
    preview_dark: bool,
) -> PreviewCandidatePalette {
    let tone = ime_preferences_windows::skins::skin(app.skin).tone(preview_dark);
    let to_ref = |c: ime_preferences_windows::skins::Color| rgb(c[0], c[1], c[2]);
    if let Some(c) = tone.candidate {
        PreviewCandidatePalette {
            surface: to_ref(c.surface),
            header_top: to_ref(c.header_top),
            border: to_ref(c.border),
            text: to_ref(c.text),
            preedit: to_ref(c.preedit),
            selected: to_ref(c.selected),
            selected_text: to_ref(c.selected_text),
            selection_indicator: to_ref(c.selection_indicator),
            selection_index: to_ref(c.selection_index),
            muted: to_ref(c.muted),
        }
    } else if preview_dark {
        PreviewCandidatePalette {
            surface: rgb(0x18, 0x1D, 0x2A),
            header_top: rgb(0x21, 0x27, 0x3A),
            border: rgb(0x31, 0x39, 0x52),
            text: rgb(0xF3, 0xEC, 0xDF),
            preedit: rgb(0xC9, 0xBD, 0xA8),
            selected: rgb(0x2D, 0x35, 0x50),
            selected_text: rgb(0xFF, 0xF5, 0xDC),
            selection_indicator: rgb(0xF5, 0xCE, 0x7A),
            selection_index: rgb(0xF5, 0xCE, 0x7A),
            muted: rgb(0x8E, 0x97, 0xAE),
        }
    } else {
        PreviewCandidatePalette {
            surface: rgb(0xFF, 0xFA, 0xF2),
            header_top: rgb(0xFF, 0xF4, 0xDD),
            border: rgb(0xE8, 0xD9, 0xBC),
            text: rgb(0x28, 0x20, 0x18),
            preedit: rgb(0x74, 0x5B, 0x43),
            selected: rgb(0xFA, 0xEC, 0xCF),
            selected_text: rgb(0x22, 0x1A, 0x13),
            selection_indicator: rgb(0xC9, 0x7A, 0x2B),
            selection_index: rgb(0xA6, 0x5F, 0x1B),
            muted: rgb(0x96, 0x7A, 0x58),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_preview_speed_panel(
    dc: HDC,
    dpi: u32,
    skin_id: u8,
    dark: bool,
    sp_logical: RECT,
    panel_radius: i32,
    compact: bool,
    app: &ime_preferences_windows::Appearance,
) {
    let panel = if dark { &app.speed_dark } else { &app.speed_light };
    let look = crate::speed_readout::look_for(panel, dark, skin_id);
    let to_ref = |c: [u8; 3]| rgb(c[0], c[1], c[2]);
    let sp_phys = physical(sp_logical, dpi);
    let radius = if compact { panel_radius.min(4) } else { panel_radius };
    match look {
        crate::speed_readout::PanelLook::Readout(style) => {
            let cpm = 128_u32;
            let color = style.tier(cpm);
            let fill_rgb = style.fill(color);
            let border_rgb = style.outline(color);
            rounded(
                dc,
                sp_phys,
                scale(radius, dpi),
                to_ref(fill_rgb),
                to_ref(border_rgb),
            );
            let inner = physical(
                rect(
                    sp_logical.left + 2,
                    sp_logical.top + 2,
                    sp_logical.right - 2,
                    sp_logical.bottom - 2,
                ),
                dpi,
            );
            let inner_w = (inner.right - inner.left).max(1) as usize;
            let inner_h = (inner.bottom - inner.top).max(1) as usize;
            let scale_f = dpi.max(96) as f32 / 96.0;
            let mut pixels = crate::speed_readout::Pixels::new(
                inner_w,
                inner_h,
                scale_f,
                inner.left as f32,
                inner.top as f32,
                fill_rgb,
            );
            // Exact same ReadoutGeometry as `status_bar.rs::paint_speed` so preview == live bar 1:1.
            let geometry = if compact {
                crate::speed_readout::ReadoutGeometry {
                    digit_left: sp_logical.left as f32 + 4.0,
                    digit_top: sp_logical.top as f32 + 4.0,
                    digit_width: 8.0,
                    digit_height: 12.5,
                    stroke: 2.0,
                    digit_gap: 2.5,
                    bar: Some([sp_logical.left as f32 + 4.0, sp_logical.top as f32 + 19.5, 34.0, 1.8]),
                }
            } else {
                crate::speed_readout::ReadoutGeometry {
                    digit_left: sp_logical.left as f32 + 6.0,
                    digit_top: sp_logical.top as f32 + 3.5,
                    digit_width: 10.0,
                    digit_height: 16.0,
                    stroke: 2.4,
                    digit_gap: 2.0,
                    bar: Some([sp_logical.left as f32 + 6.0, sp_logical.top as f32 + 23.0, 72.0, 2.0]),
                }
            };
            crate::speed_readout::paint(
                &mut pixels,
                &geometry,
                ['1', '2', '8'],
                7,
                style.colors(color, false),
            );
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: inner_w as i32,
                    biHeight: -(inner_h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            unsafe {
                let _ = SetDIBitsToDevice(
                    dc,
                    inner.left,
                    inner.top,
                    inner_w as u32,
                    inner_h as u32,
                    0,
                    0,
                    0,
                    inner_h as u32,
                    pixels.data.as_ptr().cast(),
                    &info,
                    DIB_RGB_COLORS,
                );
            }
            if !compact {
                text_aligned(
                    dc,
                    "字/分",
                    physical(
                        rect(
                            sp_logical.left + 43,
                            sp_logical.top + 2,
                            sp_logical.right - 2,
                            sp_logical.top + 23,
                        ),
                        dpi,
                    ),
                    to_ref(style.label(color, false)),
                    11,
                    true,
                    dpi,
                    DT_CENTER,
                );
            }
        }
        crate::speed_readout::PanelLook::Matrix => {
            rounded(
                dc,
                sp_phys,
                scale(radius, dpi),
                to_ref(crate::speed_readout::MATRIX_PANEL),
                to_ref(crate::speed_readout::MATRIX_BORDER),
            );
            let sample = [1_u8, 2, 2, 3, 4, 4, 3, 2, 2, 3, 4, 4, 3, 3, 4];
            let (cell_right, size, columns) = if compact { (24, 11, 7) } else { (34, 14, 15) };
            text_aligned(
                dc,
                "128",
                physical(
                    rect(
                        sp_logical.left + 2,
                        sp_logical.top,
                        sp_logical.left + cell_right,
                        sp_logical.bottom,
                    ),
                    dpi,
                ),
                to_ref(crate::speed_readout::MATRIX_DIGITS),
                size,
                true,
                dpi,
                DT_RIGHT,
            );
            let frame = crate::speed_readout::render_matrix_dots_rgba(
                &sample[sample.len() - columns..],
                compact,
                dpi.max(96) as f32 / 96.0,
            );
            let mut bgra: Vec<u32> = Vec::with_capacity((frame.width * frame.height) as usize);
            for px in frame.rgba.chunks_exact(4) {
                bgra.push(((px[0] as u32) << 16) | ((px[1] as u32) << 8) | (px[2] as u32));
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: frame.width as i32,
                    biHeight: -(frame.height as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let dx = sp_phys.right - scale(if compact { 5 } else { 7 }, dpi) - frame.width as i32;
            let dy = sp_phys.top + ((sp_phys.bottom - sp_phys.top - frame.height as i32) / 2).max(1);
            unsafe {
                let _ = SetDIBitsToDevice(
                    dc,
                    dx.max(sp_phys.left + scale(cell_right + 2, dpi)),
                    dy,
                    frame.width,
                    frame.height,
                    0,
                    0,
                    0,
                    frame.height,
                    bgra.as_ptr().cast(),
                    &info,
                    DIB_RGB_COLORS,
                );
            }
        }
    }
}

fn paint_preview_badge_cn(
    dc: HDC,
    dpi: u32,
    badge: RECT,
    radius: i32,
    fill_col: COLORREF,
    text_col: COLORREF,
) {
    let phys = physical(badge, dpi);
    rounded(dc, phys, scale(radius.min(5), dpi), fill_col, fill_col);
    let font = unsafe {
        CreateFontW(
            -scale(12, dpi),
            0,
            0,
            0,
            700,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Microsoft YaHei UI"),
        )
    };
    if !font.is_invalid() {
        crate::system_fonts::draw_optically_centered_text(dc, "中", phys, text_col, font);
        let _ = unsafe { DeleteObject(HGDIOBJ(font.0)) };
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_mini_toolbar(
    dc: HDC,
    dpi: u32,
    skin_id: u8,
    dark: bool,
    cx: i32,
    cy: i32,
    toolbar: &ime_preferences_windows::Toolbar,
    app: &ime_preferences_windows::Appearance,
) {
    let tone = ime_preferences_windows::skins::skin(skin_id).tone(dark).toolbar;
    let shape = ime_preferences_windows::skins::skin(skin_id).shape;
    let to_ref = |c: ime_preferences_windows::skins::Color| rgb(c[0], c[1], c[2]);
    let surface = to_ref(tone.surface);
    let border = to_ref(tone.border);
    let text_col = to_ref(tone.text);
    let sep_col = to_ref(tone.separator);
    let tool_col = to_ref(tone.tools);
    let (b_fill, b_text) = match tone.badge {
        Some((bf, bt)) => (to_ref(bf), to_ref(bt)),
        None => (rgb(0xC9, 0x7A, 0x2B), rgb(0xFF, 0xFF, 0xFF)),
    };
    let radius = match shape.window {
        ime_preferences_windows::skins::WindowCorner::Round => 8,
        ime_preferences_windows::skins::WindowCorner::RoundSmall => 4,
        ime_preferences_windows::skins::WindowCorner::Square => 0,
    };
    let panel = if dark { &app.speed_dark } else { &app.speed_light };
    let look = crate::speed_readout::look_for(panel, dark, skin_id);

    if toolbar.collapsed {
        let h = 36;
        let compact_speed_w = look.width(true);
        let after = if toolbar.mode_icon { 51 } else { 27 };
        let total_w = if toolbar.speedometer {
            after + 5 + compact_speed_w + 7
        } else {
            after + 7
        };
        let bar = rect(cx - total_w / 2, cy - h / 2, cx + total_w / 2, cy + h / 2);
        rounded(dc, physical(bar, dpi), scale(radius, dpi), surface, border);
        draw_product_icon(
            dc,
            scale(bar.left + 7, dpi),
            scale(bar.top + 8, dpi),
            scale(20, dpi),
        );
        if toolbar.mode_icon {
            paint_preview_badge_cn(
                dc,
                dpi,
                rect(bar.left + 31, bar.top + 8, bar.left + 51, bar.top + 28),
                i32::from(shape.badge_radius),
                b_fill,
                b_text,
            );
        }
        if toolbar.speedometer {
            let sp_left = bar.left + after + 5;
            paint_preview_speed_panel(
                dc,
                dpi,
                skin_id,
                dark,
                rect(sp_left, bar.top + 6, sp_left + compact_speed_w, bar.top + 30),
                i32::from(shape.panel_radius),
                true,
                app,
            );
        }
        return;
    }

    let h = 36;
    let speed_w = look.width(false);
    let mut total_w = 34;
    if toolbar.mode_icon {
        total_w += 22;
    }
    if toolbar.mode_text {
        total_w += 38;
    }
    if toolbar.speedometer {
        total_w += speed_w + 14;
    }
    if toolbar.punctuation {
        total_w += 38;
    }
    if toolbar.settings_button {
        total_w += 28;
    }
    total_w = total_w.max(92);
    let bar = rect(cx - total_w / 2, cy - h / 2, cx + total_w / 2, cy + h / 2);
    rounded(dc, physical(bar, dpi), scale(radius, dpi), surface, border);

    draw_product_icon(
        dc,
        scale(bar.left + 8, dpi),
        scale(bar.top + 8, dpi),
        scale(20, dpi),
    );
    let mut x = bar.left + 34;
    if toolbar.mode_icon {
        paint_preview_badge_cn(
            dc,
            dpi,
            rect(x, bar.top + 8, x + 20, bar.top + 28),
            i32::from(shape.badge_radius),
            b_fill,
            b_text,
        );
        x += 22;
    }
    if toolbar.mode_text {
        text_aligned(
            dc,
            "拼音",
            physical(rect(x + 2, bar.top, x + 36, bar.bottom), dpi),
            text_col,
            13,
            false,
            dpi,
            DT_CENTER,
        );
        x += 38;
    }
    if toolbar.speedometer {
        fill(
            dc,
            physical(rect(x + 3, bar.top + 9, x + 4, bar.bottom - 9), dpi),
            sep_col,
        );
        x += 8;
        let sp = rect(x, bar.top + 4, (x + speed_w).min(bar.right - 6), bar.bottom - 4);
        paint_preview_speed_panel(
            dc,
            dpi,
            skin_id,
            dark,
            sp,
            i32::from(shape.panel_radius),
            false,
            app,
        );
        x += speed_w + 6;
    }
    if toolbar.punctuation {
        fill(
            dc,
            physical(rect(x, bar.top + 9, x + 1, bar.bottom - 9), dpi),
            sep_col,
        );
        crate::system_fonts::draw_fullwidth_punctuation(
            dc,
            physical(rect(x + 3, bar.top, x + 35, bar.bottom), dpi),
            dpi,
            tool_col,
        );
        x += 38;
    }
    if toolbar.settings_button && x + 18 <= bar.right {
        let dot_cy = scale(bar.top + h / 2, dpi);
        let dot_r = scale(2, dpi).max(2);
        let center_x = scale(x + 12, dpi);
        let step = scale(5, dpi).max(4);
        for offset in [-step, 0, step] {
            rounded(
                dc,
                rect(
                    center_x + offset - dot_r / 2,
                    dot_cy - dot_r / 2,
                    center_x + offset + dot_r / 2 + 1,
                    dot_cy + dot_r / 2 + 1,
                ),
                dot_r,
                tool_col,
                tool_col,
            );
        }
    }
}

fn paint_candidate_preview(dc: HDC, state: &PaintSnapshot) {
    let app = &state.config.preferences.appearance;
    let preview_dark = match app.theme {
        1 => false,
        2 => true,
        _ => state.dark,
    };
    let left = SIDEBAR_W + 26;
    let right_edge = state.width - 26;
    let box_rect = rect(left, APPEARANCE_STAGE.0, right_edge, APPEARANCE_STAGE.1);
    let stage_muted = if preview_dark {
        rgb(0x98, 0xA2, 0xB6)
    } else {
        rgb(0x57, 0x53, 0x4E)
    };
    let monitor_pct = ((i64::from(state.dpi.max(96)) * 100 + 48) / 96) as i32;
    let ui_pct = i32::from(app.effective_ui_scale_for_dpi(state.dpi));
    let horizontal = app.orientation == 1 && !app.diagnostics;
    let skin_name = SKIN_NAMES.get(usize::from(app.skin)).copied().unwrap_or("奶油宇宙");
    let mode_tag = format!(
        "双组件联动预览 · {} · {} · 当前屏 {}% · 生效 {}%",
        if horizontal { "横排" } else { "竖排" },
        skin_name,
        monitor_pct,
        ui_pct
    );
    text(
        dc,
        &mode_tag,
        physical(
            rect(
                box_rect.left + 16,
                box_rect.top + 8,
                box_rect.right - 236,
                box_rect.top + 26,
            ),
            state.dpi,
        ),
        stage_muted,
        12,
        false,
        state.dpi,
    );
    text_aligned(
        dc,
        "候选框 + 7 段测速浮动托盘实时联动",
        physical(
            rect(
                box_rect.right - 236,
                box_rect.top + 8,
                box_rect.right - 16,
                box_rect.top + 26,
            ),
            state.dpi,
        ),
        stage_muted,
        12,
        false,
        state.dpi,
        DT_RIGHT,
    );

    let pal = preview_palette(app, preview_dark);
    let shape = ime_preferences_windows::skins::skin(app.skin).shape;
    let card_radius = match shape.window {
        ime_preferences_windows::skins::WindowCorner::Round => 8,
        ime_preferences_windows::skins::WindowCorner::RoundSmall => 4,
        ime_preferences_windows::skins::WindowCorner::Square => 0,
    };
    let sel_radius = i32::from(shape.selection_radius.min(8));

    let win_w = if horizontal { 300 } else { 296 };
    let header_h = 30;
    let row_h = 30;
    let body_pad = 4;
    let card_h = if horizontal {
        header_h + body_pad * 2 + row_h
    } else {
        header_h + body_pad * 2 + row_h * 2
    };
    let card_top =
        box_rect.top + 28 + ((box_rect.bottom - box_rect.top - 32 - card_h).max(0) / 2);
    let card_rect = rect(
        box_rect.left + 16,
        card_top,
        box_rect.left + 16 + win_w,
        card_top + card_h,
    );

    rounded(
        dc,
        physical(card_rect, state.dpi),
        scale(card_radius, state.dpi),
        pal.surface,
        pal.border,
    );
    let hdr_rect = rect(
        card_rect.left + 1,
        card_rect.top + 1,
        card_rect.right - 1,
        card_rect.top + header_h,
    );
    if !rendering::top_rounded_fill(
        dc,
        physical(hdr_rect, state.dpi),
        scale((card_radius - 1).max(0), state.dpi),
        pal.header_top,
    ) {
        fill(dc, physical(hdr_rect, state.dpi), pal.header_top);
    }
    if app.skin == ime_preferences_windows::SKIN_COSMIC {
        rendering::draw_saturn_emblem(
            dc,
            scale(card_rect.right - 22, state.dpi) as f32,
            scale(card_rect.top + header_h / 2, state.dpi) as f32,
            scale(100, state.dpi) as f32 / 100.0,
            preview_dark,
        );
    }
    fill(
        dc,
        physical(
            rect(
                card_rect.left + 10,
                hdr_rect.bottom,
                card_rect.right - 10,
                hdr_rect.bottom + 1,
            ),
            state.dpi,
        ),
        pal.border,
    );

    let header_font = (i32::from(app.preedit_size.clamp(11, 32)) * ui_pct * 85 / 10_000).clamp(13, 16);
    let cand_font = (i32::from(app.candidate_size.clamp(11, 32)) * ui_pct * 88 / 10_000).clamp(14, 17);
    let preedit_x = hdr_rect.left + 14;
    preview_text_aligned(
        dc,
        &app.font,
        "luo'xia",
        physical(
            rect(preedit_x, hdr_rect.top + 1, hdr_rect.right - 40, hdr_rect.bottom),
            state.dpi,
        ),
        pal.preedit,
        header_font,
        false,
        state.dpi,
        DT_LEFT,
    );

    let row_top = hdr_rect.bottom + body_pad;
    if horizontal {
        let slot_w = ((card_rect.right - card_rect.left - 16) / 3).max(58);
        for (idx, (num, word)) in [("1", "落霞"), ("2", "落下"), ("3", "洛下")].iter().enumerate() {
            let x = card_rect.left + 8 + idx as i32 * slot_w;
            let r = rect(x, row_top, (x + slot_w - 4).min(card_rect.right - 8), row_top + row_h);
            if idx == 0 {
                rounded(
                    dc,
                    physical(r, state.dpi),
                    scale(sel_radius, state.dpi),
                    pal.selected,
                    pal.selected,
                );
                let bar = rect(r.left + 3, r.top + 6, r.left + 6, r.bottom - 6);
                rounded(
                    dc,
                    physical(bar, state.dpi),
                    scale(2, state.dpi),
                    pal.selection_indicator,
                    pal.selection_indicator,
                );
            }
            preview_text_aligned(
                dc,
                "Segoe UI",
                num,
                physical(rect(r.left + 10, r.top, r.left + 23, r.bottom), state.dpi),
                if idx == 0 { pal.selection_index } else { pal.muted },
                (cand_font - 2).max(11),
                idx == 0,
                state.dpi,
                DT_LEFT,
            );
            preview_text_aligned(
                dc,
                &app.font,
                word,
                physical(rect(r.left + 24, r.top, r.right - 4, r.bottom), state.dpi),
                if idx == 0 { pal.selected_text } else { pal.text },
                cand_font,
                idx == 0,
                state.dpi,
                DT_LEFT,
            );
        }
    } else {
        let rows: [(&str, &str, Option<&str>); 2] = [
            (
                "1",
                "落霞与孤鹜齐飞",
                app.classics_subtitle.then_some("王勃·滕王阁序"),
            ),
            ("2", "落下", None),
        ];
        for (idx, (num, word, subtitle)) in rows.iter().enumerate() {
            let y = row_top + idx as i32 * row_h;
            let r = rect(card_rect.left + 6, y, card_rect.right - 6, y + row_h - 1);
            if idx == 0 {
                rounded(
                    dc,
                    physical(r, state.dpi),
                    scale(sel_radius, state.dpi),
                    pal.selected,
                    pal.selected,
                );
                let bar = rect(r.left + 3, r.top + 6, r.left + 6, r.bottom - 6);
                rounded(
                    dc,
                    physical(bar, state.dpi),
                    scale(2, state.dpi),
                    pal.selection_indicator,
                    pal.selection_indicator,
                );
            }
            preview_text_aligned(
                dc,
                "Segoe UI",
                num,
                physical(rect(r.left + 11, r.top, r.left + 25, r.bottom), state.dpi),
                if idx == 0 { pal.selection_index } else { pal.muted },
                (cand_font - 2).max(11),
                idx == 0,
                state.dpi,
                DT_LEFT,
            );
            let word_right = if subtitle.is_some() {
                r.right - 96
            } else {
                r.right - 8
            };
            preview_text_aligned(
                dc,
                &app.font,
                word,
                physical(rect(r.left + 27, r.top, word_right, r.bottom), state.dpi),
                if idx == 0 { pal.selected_text } else { pal.text },
                cand_font,
                idx == 0,
                state.dpi,
                DT_LEFT,
            );
            if let Some(sub) = subtitle {
                preview_text_aligned(
                    dc,
                    &app.font,
                    sub,
                    physical(rect(word_right, r.top, r.right - 8, r.bottom), state.dpi),
                    pal.muted,
                    11,
                    false,
                    state.dpi,
                    DT_RIGHT,
                );
            }
        }
    }

    let tb_cx = (card_rect.right + box_rect.right) / 2;
    let tb_cy = (card_rect.top + card_rect.bottom) / 2;
    paint_mini_toolbar(
        dc,
        state.dpi,
        app.skin,
        preview_dark,
        tb_cx,
        tb_cy,
        &state.config.preferences.toolbar,
        app,
    );
}

fn paint_toolbar_preview(dc: HDC, state: &PaintSnapshot) {
    let app = &state.config.preferences.appearance;
    let preview_dark = match app.theme {
        1 => false,
        2 => true,
        _ => state.dark,
    };
    let left = SIDEBAR_W + 26;
    let right_edge = state.width - 26;
    let box_rect = rect(left, TOOLBAR_STAGE.0, right_edge, TOOLBAR_STAGE.1);
    let stage_muted = if preview_dark {
        rgb(0x98, 0xA2, 0xB6)
    } else {
        rgb(0x57, 0x53, 0x4E)
    };
    let skin_name = SKIN_NAMES.get(usize::from(app.skin)).copied().unwrap_or("奶油宇宙");
    let form_name = match active_toolbar_form_preset(&state.config.preferences.toolbar) {
        Some(27) => "极简微豆",
        Some(28) => "日常精简胶囊",
        _ => "特色测速胶囊",
    };
    text(
        dc,
        &format!("当前浮动托盘预览 · {skin_name} · {form_name}"),
        physical(
            rect(
                box_rect.left + 16,
                box_rect.top + 10,
                box_rect.left + 360,
                box_rect.top + 28,
            ),
            state.dpi,
        ),
        stage_muted,
        12,
        false,
        state.dpi,
    );
    text_aligned(
        dc,
        "拖动自由停靠 · 右键呼出自绘快捷菜单",
        physical(
            rect(
                box_rect.right - 280,
                box_rect.top + 10,
                box_rect.right - 16,
                box_rect.top + 28,
            ),
            state.dpi,
        ),
        stage_muted,
        12,
        false,
        state.dpi,
        DT_RIGHT,
    );
    paint_mini_toolbar(
        dc,
        state.dpi,
        app.skin,
        preview_dark,
        (box_rect.left + box_rect.right) / 2,
        box_rect.top + 58,
        &state.config.preferences.toolbar,
        app,
    );
}

fn paint_storage_meter(dc: HDC, state: &PaintSnapshot) {
    let left = SIDEBAR_W + 26;
    let right_edge = state.width - 26;
    let meter = rect(left + 18, 326, right_edge - 18, 396);
    let used_mb = state.observation_bytes as f64 / 1048576.0;
    let limit_mb = f64::from(state.config.preferences.privacy.observation_limit_mb.max(1));
    let ratio = (used_mb / limit_mb).clamp(0.0, 1.0);
    let track_r = meter.right - 220;
    text(
        dc,
        &format!("已占用空间：{used_mb:.1} MB / {limit_mb:.0} MB"),
        physical(rect(meter.left + 14, meter.top + 12, track_r - 64, meter.top + 32), state.dpi),
        state.text(),
        13,
        true,
        state.dpi,
    );
    text_aligned(
        dc,
        &format!("{:.1}%", ratio * 100.0),
        physical(rect(track_r - 60, meter.top + 12, track_r, meter.top + 32), state.dpi),
        state.muted(),
        12,
        false,
        state.dpi,
        DT_RIGHT,
    );
    let track = rect(meter.left + 14, meter.top + 42, track_r, meter.top + 50);
    let track_bg = if state.dark { rgb(0x32, 0x3A, 0x4C) } else { rgb(225, 222, 215) };
    rounded(dc, physical(track, state.dpi), scale(4, state.dpi), track_bg, track_bg);
    if state.observation_bytes == 0 {
        return;
    }
    let fill_w = ((track.right - track.left) as f64 * ratio).round() as i32;
    let fill_r = rect(track.left, track.top, (track.left + fill_w.max(8)).min(track.right), track.bottom);
    rounded(dc, physical(fill_r, state.dpi), scale(4, state.dpi), state.accent(), state.accent());
}

fn paint(dc: HDC, state: &PaintSnapshot) {
    let saved = unsafe { SaveDC(dc) };
    unsafe {
        let _ = SetViewportOrgEx(
            dc,
            -scale(state.scroll_x, state.dpi),
            -scale(state.scroll_y, state.dpi),
            None,
        );
    }
    fill(
        dc,
        physical(rect(0, 0, state.width, state.height), state.dpi),
        state.bg(),
    );
    fill(
        dc,
        physical(rect(SIDEBAR_W, HEADER_H - 1, state.width, HEADER_H), state.dpi),
        state.border(),
    );
    for card in &state.cards {
        let radius = scale(card.radius, state.dpi);
        let r = physical(card.area, state.dpi);
        match card.tone {
            CardTone::Surface => rounded(dc, r, radius, state.card_bg(), state.border()),
            CardTone::Recessed => rounded(dc, r, radius, state.recessed_bg(), state.border()),
            CardTone::PreviewStage(stage_dark) => {
                let stage_bg = if stage_dark {
                    rgb(0x13, 0x17, 0x22)
                } else {
                    rgb(0xEC, 0xE8, 0xDF)
                };
                rounded(dc, r, radius, stage_bg, state.border());
            }
            CardTone::OkBanner => rounded(dc, r, radius, state.ok_bg(), state.ok_bg()),
        }
    }
    let current_tab = SettingsTab::from_index(state.page);
    if matches!(current_tab, SettingsTab::Phrases) {
        let left = SIDEBAR_W + 26;
        let right_edge = state.width - 26;
        let hdr = rect(left + 1, 195, right_edge - 1, 229);
        if !rendering::top_rounded_fill(
            dc,
            physical(hdr, state.dpi),
            scale(9, state.dpi),
            state.recessed_bg(),
        ) {
            fill(dc, physical(hdr, state.dpi), state.recessed_bg());
        }
        fill(
            dc,
            physical(rect(left + 1, 229, right_edge - 1, 230), state.dpi),
            state.border(),
        );
        fill(
            dc,
            physical(rect(left + 1, 574, right_edge - 1, 575), state.dpi),
            state.border(),
        );
    }
    for edit in state
        .controls
        .iter()
        .filter(|c| matches!(c.kind, BindingKind::Text))
    {
        let r = edit.area;
        rounded(
            dc,
            physical(
                rect(r.left - 8, r.top - 5, r.right + 8, r.bottom + 5),
                state.dpi,
            ),
            scale(7, state.dpi),
            state.recessed_bg(),
            state.border(),
        );
    }
    if matches!(current_tab, SettingsTab::SyncAndBackup) {
        draw_product_icon(
            dc,
            scale(SIDEBAR_W + 26 + CARD_PAD, state.dpi),
            scale(560, state.dpi),
            scale(48, state.dpi),
        );
    }
    for label in &state.labels {
        let color = match label.tone {
            LabelTone::Primary => state.text(),
            LabelTone::Secondary => state.secondary(),
            LabelTone::Muted => state.muted(),
            LabelTone::Ok => state.ok_text(),
        };
        text(
            dc,
            &label.text,
            physical(label.area, state.dpi),
            color,
            label.size,
            label.bold,
            state.dpi,
        );
    }
    match current_tab {
        SettingsTab::Appearance => paint_candidate_preview(dc, state),
        SettingsTab::General => {
            let right_edge = state.width - 26;
            let sample_text = if state.config.traditional {
                "示例：繁體 · 輸入更從容"
            } else {
                "示例：简体 · 输入更从容"
            };
            text(
                dc,
                sample_text,
                physical(
                    rect(right_edge - 206, 276, right_edge - 28, 304),
                    state.dpi,
                ),
                state.secondary(),
                12,
                false,
                state.dpi,
            );
            let divider_x = SIDEBAR_W + 26 + (right_edge - (SIDEBAR_W + 26)) / 2;
            fill(
                dc,
                physical(rect(divider_x, 118, divider_x + 1, 260), state.dpi),
                state.border(),
            );
            fill(
                dc,
                physical(rect(SIDEBAR_W + 44, 266, state.width - 44, 267), state.dpi),
                state.border(),
            );
        }
        SettingsTab::Toolbar => paint_toolbar_preview(dc, state),
        SettingsTab::Privacy => paint_storage_meter(dc, state),
        SettingsTab::Phrases | SettingsTab::SyncAndBackup => {}
    }

    let sb_scroll_y = sidebar_scroll_y(state.scroll_y, state.visible_height);
    unsafe {
        let _ = SetViewportOrgEx(
            dc,
            -scale(state.scroll_x, state.dpi),
            -scale(sb_scroll_y, state.dpi),
            None,
        );
    }
    let sb_h = state.visible_height.max(SIDEBAR_MIN_H);
    fill(
        dc,
        physical(rect(0, 0, SIDEBAR_W, sb_h), state.dpi),
        state.sidebar_bg(),
    );
    fill(
        dc,
        physical(rect(SIDEBAR_W - 1, 0, SIDEBAR_W, sb_h), state.dpi),
        state.border(),
    );
    draw_product_icon(
        dc,
        scale(18, state.dpi),
        scale(20, state.dpi),
        scale(34, state.dpi),
    );
    text(
        dc,
        "当码农想要个输入法",
        physical(rect(60, 18, SIDEBAR_W - 10, 37), state.dpi),
        state.text(),
        13,
        true,
        state.dpi,
    );
    let sidebar_sub = state.sidebar_subtitle();
    text(
        dc,
        &sidebar_sub,
        physical(rect(60, 38, SIDEBAR_W - 10, 56), state.dpi),
        state.muted(),
        12,
        false,
        state.dpi,
    );
    for (group_title, gy) in SIDEBAR_GROUPS {
        text(
            dc,
            group_title,
            physical(rect(20, gy, SIDEBAR_W - 16, gy + 18), state.dpi),
            state.muted(),
            12,
            false,
            state.dpi,
        );
    }
    let foot_pill = rect(12, sb_h - 50, SIDEBAR_W - 12, sb_h - 14);
    rounded(
        dc,
        physical(rect(foot_pill.left + 12, foot_pill.top + 14, foot_pill.left + 20, foot_pill.top + 22), state.dpi),
        scale(4, state.dpi),
        state.ok_text(),
        state.ok_text(),
    );
    text(
        dc,
        &state.footer,
        physical(rect(foot_pill.left + 26, foot_pill.top, foot_pill.right - 10, foot_pill.bottom), state.dpi),
        state.secondary(),
        12,
        false,
        state.dpi,
    );

    unsafe {
        let _ = RestoreDC(dc, saved);
    }
}
fn draw_control(state: &PaintSnapshot, item: &DRAWITEMSTRUCT) {
    rendering::buffered(item.hDC, item.rcItem, |back| {
        let mut buffered = *item;
        buffered.hDC = back;
        buffered.rcItem = rect(
            0,
            0,
            item.rcItem.right - item.rcItem.left,
            item.rcItem.bottom - item.rcItem.top,
        );
        draw_control_content(state, &buffered);
    });
}
fn draw_nav_glyph(dc: HDC, area: RECT, page: usize, color: COLORREF, dpi: u32) {
    let glyph_code = match SettingsTab::from_index(page) {
        SettingsTab::Appearance => 0xe790_u16,
        SettingsTab::General => 0xe713_u16,
        SettingsTab::Toolbar => 0xec4a_u16,
        SettingsTab::Phrases => 0xe82d_u16,
        SettingsTab::Privacy => 0xea18_u16,
        SettingsTab::SyncAndBackup => 0xe895_u16,
    };
    draw_glyph(dc, area, glyph_code, 15, color, dpi);
}
fn draw_glyph(dc: HDC, area: RECT, code: u16, size: i32, color: COLORREF, dpi: u32) {
    let font = unsafe {
        CreateFontW(
            -scale(size, dpi),
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Segoe Fluent Icons"),
        )
    };
    let mut r = area;
    let mut glyph = [code];
    unsafe {
        let old = SelectObject(dc, HGDIOBJ(font.0));
        SetTextColor(dc, color);
        SetBkMode(dc, TRANSPARENT);
        DrawTextW(
            dc,
            &mut glyph,
            &mut r,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(font.0));
    }
}
fn draw_control_content(state: &PaintSnapshot, item: &DRAWITEMSTRUCT) {
    let Some(binding) = state.controls.iter().find(|b| b.hwnd == item.hwndItem) else {
        fill(item.hDC, item.rcItem, state.bg());
        return;
    };
    let dc = item.hDC;
    let r = item.rcItem;
    let dpi = state.dpi;
    let disabled = item.itemState.0 & ODS_DISABLED.0 != 0;
    let pressed = !disabled && item.itemState.0 & ODS_SELECTED.0 != 0;
    let hot = !disabled && rendering::hot(item.hwndItem);
    let focus = !disabled
        && item.itemState.0 & ODS_FOCUS.0 != 0
        && item.itemState.0 & ODS_NOFOCUSRECT.0 == 0;
    let backdrop = state.backdrop_color(binding.surface);
    let accent = state.accent();
    let ink = if disabled {
        state.muted()
    } else {
        state.text()
    };
    let stroke = if focus {
        accent
    } else if hot {
        state.border_strong()
    } else {
        state.border()
    };
    let surface = if pressed {
        if state.dark {
            rgb(0x33, 0x3B, 0x4E)
        } else {
            rgb(0xE0, 0xDC, 0xD3)
        }
    } else if hot {
        if state.dark {
            rgb(0x2B, 0x32, 0x43)
        } else {
            rgb(0xE9, 0xE6, 0xDF)
        }
    } else {
        state.recessed_bg()
    };
    fill(dc, r, backdrop);
    match &binding.kind {
        BindingKind::Tab(index) => {
            let active = *index == state.page;
            if active {
                rounded(
                    dc,
                    rect(r.left, r.top, r.right, r.bottom),
                    scale(8, dpi),
                    state.accent_soft(),
                    state.accent_soft(),
                );
                let pill_bar = rect(
                    r.left + scale(4, dpi),
                    r.top + scale(9, dpi),
                    r.left + scale(7, dpi),
                    r.bottom - scale(9, dpi),
                );
                rounded(dc, pill_bar, scale(2, dpi), accent, accent);
            } else if hot || pressed {
                rounded(
                    dc,
                    rect(r.left, r.top, r.right, r.bottom),
                    scale(8, dpi),
                    surface,
                    surface,
                );
            }
            let icon_color = if active { accent } else { state.muted() };
            draw_nav_glyph(
                dc,
                rect(r.left + scale(12, dpi), r.top, r.left + scale(32, dpi), r.bottom),
                *index,
                icon_color,
                dpi,
            );
            text(
                dc,
                &binding.label,
                rect(r.left + scale(38, dpi), r.top, r.right - scale(8, dpi), r.bottom),
                if active {
                    state.accent_text()
                } else if hot {
                    state.text()
                } else {
                    state.secondary()
                },
                14,
                active,
                dpi,
            );
            if focus {
                rendering::shape(
                    dc,
                    rect(r.left + 1, r.top + 1, r.right - 1, r.bottom - 1),
                    scale(8, dpi),
                    None,
                    Some((accent, 1.0)),
                );
            }
        }
        BindingKind::Toggle(key) => {
            // Silent high-contrast switch: no redundant "启用/关闭" text; leaves >= 10pt card backdrop
            // on the right so native control probes sample card_bg accurately, and keeps all Light
            // track channels < 180 for high-contrast legibility.
            let on = state.value(key).as_bool().unwrap_or(false);
            let track_h = scale(22, dpi);
            let top = r.top + (r.bottom - r.top - track_h) / 2;
            let track = rect(r.left + scale(2, dpi), top, r.left + scale(44, dpi), top + track_h);
            let track_color = if disabled {
                if state.dark {
                    rgb(0x45, 0x4C, 0x5E)
                } else {
                    rgb(176, 174, 168)
                }
            } else if on {
                accent
            } else if hot {
                if state.dark {
                    rgb(0x4A, 0x52, 0x66)
                } else {
                    rgb(154, 150, 143)
                }
            } else if state.dark {
                rgb(0x3D, 0x44, 0x56)
            } else {
                rgb(174, 171, 164)
            };
            rounded(dc, track, scale(11, dpi), track_color, track_color);
            let half = track_h / 2;
            let center = if on { track.right - half } else { track.left + half };
            let radius = scale(if pressed { 7 } else { 8 }, dpi);
            let cy = top + half;
            let thumb = rect(center - radius, cy - radius, center + radius, cy + radius);
            let white = if disabled {
                if state.dark { rgb(0x98, 0xA2, 0xB6) } else { rgb(238, 236, 231) }
            } else {
                rgb(255, 255, 255)
            };
            rounded(dc, thumb, radius, white, white);
            if focus {
                let pad = scale(2, dpi);
                rendering::shape(
                    dc,
                    rect(track.left - pad, track.top - pad, track.right + pad, track.bottom + pad),
                    scale(13, dpi),
                    None,
                    Some((accent, 1.0)),
                );
            }
        }
        BindingKind::Radio(value) => {
            let on = state.config.traditional == *value;
            let box_r = rect(r.left + 1, r.top + 1, r.right - 1, r.bottom - 1);
            let bg = if on { state.accent_soft() } else { surface };
            let bd = if on { accent } else { stroke };
            let fg = if on { state.accent_text() } else { state.secondary() };
            rounded(dc, box_r, scale(7, dpi), bg, bd);
            let label = if on {
                format!("✓ {}", binding.label)
            } else {
                binding.label.clone()
            };
            text_aligned(dc, &label, box_r, fg, 13, on, dpi, DT_CENTER);
        }
        BindingKind::Skin(skin_id) => {
            let on = state.config.preferences.appearance.skin == *skin_id;
            let box_r = rect(r.left + 1, r.top + 1, r.right - 1, r.bottom - 1);
            let bg = if on { state.accent_soft() } else { surface };
            let bd = if on { accent } else { stroke };
            let fg = if on { state.accent_text() } else { state.text() };
            rounded(dc, box_r, scale(8, dpi), bg, bd);
            let skin = ime_preferences_windows::skins::skin(*skin_id);
            let tone = skin.tone(state.dark);
            let to_ref = |c: ime_preferences_windows::skins::Color| rgb(c[0], c[1], c[2]);
            let (paper, edge, row, mark) = tone.candidate.map_or_else(
                || {
                    let t = tone.toolbar;
                    (to_ref(t.surface), to_ref(t.border), to_ref(t.hover), to_ref(t.tools))
                },
                |c| {
                    (
                        to_ref(c.surface),
                        to_ref(c.border),
                        to_ref(c.selected),
                        to_ref(c.selection_indicator),
                    )
                },
            );
            let corner = match skin.shape.window {
                ime_preferences_windows::skins::WindowCorner::Round => 5,
                ime_preferences_windows::skins::WindowCorner::RoundSmall => 3,
                ime_preferences_windows::skins::WindowCorner::Square => 0,
            };
            let chip = scale(34, dpi);
            let chip_h = scale(24, dpi);
            let top = r.top + (r.bottom - r.top - chip_h) / 2;
            let left = r.left + scale(9, dpi);
            rounded(
                dc,
                rect(left, top, left + chip, top + chip_h),
                scale(corner, dpi),
                paper,
                edge,
            );
            let inset = scale(4, dpi);
            let row_r = rect(
                left + inset,
                top + scale(7, dpi),
                left + chip - inset,
                top + chip_h - scale(7, dpi),
            );
            rounded(dc, row_r, scale(corner.min(2), dpi), row, row);
            fill(
                dc,
                rect(
                    row_r.left + scale(2, dpi),
                    row_r.top + scale(2, dpi),
                    row_r.left + scale(4, dpi),
                    row_r.bottom - scale(2, dpi),
                ),
                mark,
            );
            let name = SKIN_NAMES.get(usize::from(*skin_id)).copied().unwrap_or("奶油宇宙");
            text(
                dc,
                name,
                rect(left + chip + scale(10, dpi), r.top, r.right - scale(6, dpi), r.bottom),
                fg,
                13,
                on,
                dpi,
            );
        }
        BindingKind::List => {
            if item.itemID == u32::MAX {
                fill(dc, r, state.card_bg());
                return;
            }
            let index = item.itemID as usize;
            let selected = item.itemState.0 & ODS_SELECTED.0 != 0;
            fill(dc, r, if selected { state.accent_soft() } else { state.card_bg() });
            fill(
                dc,
                rect(r.left + scale(14, dpi), r.bottom - 1, r.right - scale(14, dpi), r.bottom),
                state.border(),
            );
            if let Some(phrase) = state.config.preferences.phrases.get(index) {
                let tag = rect(
                    r.left + scale(16, dpi),
                    r.top + scale(6, dpi),
                    r.left + scale(116, dpi),
                    r.bottom - scale(6, dpi),
                );
                rounded(dc, tag, scale(5, dpi), state.recessed_bg(), state.border());
                text_aligned(dc, &phrase.code, tag, state.text(), 12, true, dpi, DT_CENTER);
                text(
                    dc,
                    &phrase.text,
                    rect(r.left + scale(134, dpi), r.top, r.right - scale(96, dpi), r.bottom),
                    state.text(),
                    13,
                    false,
                    dpi,
                );
                text_aligned(
                    dc,
                    if selected { "已选中" } else { "第 1 位" },
                    rect(r.right - scale(88, dpi), r.top, r.right - scale(16, dpi), r.bottom),
                    if selected { state.accent_text() } else { state.muted() },
                    12,
                    selected,
                    dpi,
                    DT_RIGHT,
                );
            }
        }
        BindingKind::Color(dark, slot) => {
            rounded(
                dc,
                rect(r.left + 1, r.top + 1, r.right - 1, r.bottom - 1),
                scale(6, dpi),
                surface,
                stroke,
            );
            let [red, green, blue] = speed_color(&state.config, *dark, *slot);
            let chip = scale(14, dpi);
            let top = r.top + (r.bottom - r.top - chip) / 2;
            let left = r.left + scale(8, dpi);
            rounded(
                dc,
                rect(left, top, left + chip, top + chip),
                scale(3, dpi),
                rgb(red, green, blue),
                state.border(),
            );
            text(
                dc,
                &binding.label,
                rect(
                    left + chip + scale(5, dpi),
                    r.top,
                    r.right - scale(4, dpi),
                    r.bottom,
                ),
                ink,
                12,
                false,
                dpi,
            );
        }
        BindingKind::Choice(key, values) => {
            rounded(
                dc,
                rect(r.left + 1, r.top + 1, r.right - 1, r.bottom - 1),
                scale(7, dpi),
                surface,
                stroke,
            );
            let value = state.value(key);
            let label = values
                .iter()
                .find(|(_, v)| *v == value)
                .map(|(s, _)| s.clone())
                .unwrap_or_else(|| {
                    value
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| value.to_string())
                });
            text(
                dc,
                &label,
                rect(
                    r.left + scale(10, dpi),
                    r.top,
                    r.right - scale(24, dpi),
                    r.bottom,
                ),
                ink,
                13,
                false,
                dpi,
            );
            draw_chevron(
                dc,
                rect(
                    r.right - scale(22, dpi),
                    r.top,
                    r.right - scale(6, dpi),
                    r.bottom,
                ),
                if disabled { state.muted() } else { state.secondary() },
                dpi,
            );
        }
        BindingKind::Action(action_id) => {
            let current_tab = SettingsTab::from_index(state.page);
            let active_preset = (matches!(current_tab, SettingsTab::Appearance)
                && active_screen_preset(&state.config.preferences.appearance) == Some(*action_id))
                || (matches!(current_tab, SettingsTab::Toolbar)
                    && active_toolbar_form_preset(&state.config.preferences.toolbar)
                        == Some(*action_id));
            let is_primary = !disabled && (*action_id == 3 || *action_id == 10);
            let is_danger = !disabled && (*action_id == 4 || *action_id == 12 || *action_id == 30);
            let is_soft = !disabled && (*action_id == 21 || active_preset);
            let (bg, bd, fg, label) = if is_primary {
                (accent, accent, rgb(255, 255, 255), binding.label.clone())
            } else if is_danger {
                (state.danger_bg(), state.danger(), state.danger_text(), binding.label.clone())
            } else if is_soft {
                let text = if active_preset {
                    format!("✓ {}", binding.label)
                } else {
                    binding.label.clone()
                };
                (state.accent_soft(), accent, state.accent_text(), text)
            } else {
                (surface, stroke, ink, binding.label.clone())
            };
            rounded(
                dc,
                rect(r.left + 1, r.top + 1, r.right - 1, r.bottom - 1),
                scale(7, dpi),
                bg,
                bd,
            );
            text_aligned(
                dc,
                &label,
                rect(
                    r.left + scale(8, dpi),
                    r.top + if pressed { 1 } else { 0 },
                    r.right - scale(8, dpi),
                    r.bottom,
                ),
                fg,
                13,
                is_primary || is_soft,
                dpi,
                DT_CENTER,
            );
        }
        _ => {
            rounded(
                dc,
                rect(r.left + 1, r.top + 1, r.right - 1, r.bottom - 1),
                scale(7, dpi),
                surface,
                stroke,
            );
            text_aligned(
                dc,
                &binding.label,
                rect(
                    r.left + scale(10, dpi),
                    r.top + if pressed { 1 } else { 0 },
                    r.right - scale(10, dpi),
                    r.bottom,
                ),
                ink,
                13,
                false,
                dpi,
                DT_CENTER,
            );
        }
    }
}
fn show_error(hwnd: HWND, s: &str) {
    let message = wide(s);
    unsafe {
        MessageBoxW(
            Some(hwnd),
            PCWSTR(message.as_ptr()),
            w!("设置未保存"),
            MB_OK | MB_ICONWARNING,
        );
    }
}
fn draw_chevron(dc: HDC, area: RECT, color: COLORREF, dpi: u32) {
    draw_glyph(dc, area, 0xe70d, 10, color, dpi);
}
fn choose_value(
    state: &mut Model,
    key: &str,
    values: &[(String, Value)],
    index: usize,
) -> io::Result<()> {
    let value = values
        .get(index)
        .ok_or_else(|| io::Error::other("无效选项"))?;
    if let Some(dark) = speed_style_key(key) {
        let style = value
            .1
            .as_u64()
            .and_then(|style| u8::try_from(style).ok())
            .ok_or_else(|| io::Error::other("无效选项"))?;
        return choose_speed_style(state, dark, style);
    }
    if key == SKIN_KEY {
        let skin = value
            .1
            .as_u64()
            .and_then(|skin| u8::try_from(skin).ok())
            .ok_or_else(|| io::Error::other("无效选项"))?;
        // The skin brings its own speed panel unless the user picked one (docs/154).
        let mut config = state.service.snapshot();
        config.preferences.appearance.set_skin(skin);
        return state.service.save(config);
    }
    state.service.change(key, value.1.clone())
}

const SKIN_KEY: &str = "preferences.appearance.skin";
const FONT_KEY: &str = "preferences.appearance.font";
const PHONE_CLIPBOARD_KEY: &str = "preferences.collaboration.clipboard_sync";
const PHONE_PORT_MAPPING_KEY: &str = "preferences.collaboration.port_mapping";

/// Swatch labels: the five tiers by their lower bound in units per minute, then panel and border.
const SPEED_SWATCHES: [&str; SPEED_COLORS] = ["0+", "40+", "80+", "120+", "180+", "底板", "边框"];

/// Whether `key` picks the speed-panel style of the dark toolbar (`Some(true)`) or the light one.
fn speed_style_key(key: &str) -> Option<bool> {
    match key {
        "preferences.appearance.speed_light.style" => Some(false),
        "preferences.appearance.speed_dark.style" => Some(true),
        _ => None,
    }
}

fn speed_panel(config: &mut Configuration, dark: bool) -> &mut SpeedPanel {
    let appearance = &mut config.preferences.appearance;
    if dark {
        &mut appearance.speed_dark
    } else {
        &mut appearance.speed_light
    }
}

/// What a swatch shows: the colour the toolbar uses for that slot.
fn speed_color(config: &Configuration, dark: bool, slot: usize) -> [u8; 3] {
    let appearance = &config.preferences.appearance;
    let panel = if dark {
        &appearance.speed_dark
    } else {
        &appearance.speed_light
    };
    crate::speed_readout::style_for(panel, dark).editable_colors()[slot]
}

fn preset_colors(preset: u8, dark: bool) -> Vec<String> {
    crate::speed_readout::style_for(&SpeedPanel::preset(preset), dark)
        .editable_colors()
        .iter()
        .map(|color| format_color(*color))
        .collect()
}

/// Picking 自定义 builds on the preset in use and starts from its colours; the user's colours are
/// kept when switching back to a preset, so 自定义 later brings them back.
fn choose_speed_style(state: &mut Model, dark: bool, style: u8) -> io::Result<()> {
    let mut config = state.service.snapshot();
    let panel = speed_panel(&mut config, dark);
    if style == SPEED_STYLE_CUSTOM {
        // Coming from the skin or matrix style, the last preset stays the base.
        if panel.style < SPEED_PRESETS {
            panel.base = panel.style;
        }
        if panel.colors.len() != SPEED_COLORS {
            panel.colors = preset_colors(panel.base, dark);
        }
    } else if style < SPEED_PRESETS {
        panel.base = style;
    }
    panel.style = style;
    state.service.save(config)
}

fn edit_speed_panel(
    state: &mut Model,
    dark: bool,
    change: impl FnOnce(&mut SpeedPanel),
) -> io::Result<()> {
    let mut config = state.service.snapshot();
    let panel = speed_panel(&mut config, dark);
    if panel.style != SPEED_STYLE_CUSTOM {
        return Ok(());
    }
    if panel.colors.len() != SPEED_COLORS {
        panel.colors = preset_colors(panel.base, dark);
    }
    change(panel);
    state.service.save(config)
}

/// The system colour dialog; its custom-colour row offers every preset colour for that toolbar
/// theme, so a preset colour is one click away and any other colour can still be mixed.
fn choose_color(hwnd: HWND, current: [u8; 3], dark: bool) -> Option<[u8; 3]> {
    let presets = if dark {
        &crate::speed_readout::DARK_PRESETS
    } else {
        &crate::speed_readout::LIGHT_PRESETS
    };
    let mut offered: Vec<[u8; 3]> = Vec::new();
    for color in presets.iter().flat_map(|style| style.editable_colors()) {
        if !offered.contains(&color) {
            offered.push(color);
        }
    }
    let mut palette = [rgb(255, 255, 255); 16];
    for (slot, [red, green, blue]) in palette.iter_mut().zip(offered) {
        *slot = rgb(red, green, blue);
    }
    let [red, green, blue] = current;
    let mut dialog = CHOOSECOLORW {
        lStructSize: size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: hwnd,
        rgbResult: rgb(red, green, blue),
        lpCustColors: palette.as_mut_ptr(),
        Flags: CC_RGBINIT | CC_FULLOPEN | CC_ANYCOLOR,
        ..Default::default()
    };
    unsafe { ChooseColorW(&raw mut dialog) }.as_bool().then(|| {
        let value = dialog.rgbResult.0;
        [value as u8, (value >> 8) as u8, (value >> 16) as u8]
    })
}
fn confirm(hwnd: HWND, s: &str) -> bool {
    let message = wide(s);
    (unsafe {
        MessageBoxW(
            Some(hwnd),
            PCWSTR(message.as_ptr()),
            w!("确认操作"),
            MB_YESNO | MB_ICONQUESTION,
        )
    }) == IDYES
}
fn control_text(hwnd: HWND) -> String {
    let mut buffer = vec![0_u16; 4096];
    let size = unsafe { GetWindowTextW(hwnd, &mut buffer) };
    String::from_utf16_lossy(&buffer[..size.max(0) as usize])
}
fn file_dialog(hwnd: HWND, save: bool, extension: &str) -> Option<PathBuf> {
    let filter = wide("所有文件\0*.*\0\0");
    let ext = wide(extension);
    let mut buffer = vec![0_u16; 4096];
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buffer.as_mut_ptr()),
        nMaxFile: buffer.len() as u32,
        lpstrDefExt: PCWSTR(ext.as_ptr()),
        Flags: OFN_EXPLORER
            | OFN_NOCHANGEDIR
            | OFN_PATHMUSTEXIST
            | if save {
                OFN_OVERWRITEPROMPT
            } else {
                OFN_FILEMUSTEXIST
            },
        ..Default::default()
    };
    let accepted = unsafe {
        if save {
            GetSaveFileNameW(&raw mut dialog)
        } else {
            GetOpenFileNameW(&raw mut dialog)
        }
    };
    accepted.as_bool().then(|| {
        PathBuf::from(String::from_utf16_lossy(
            &buffer[..buffer.iter().position(|v| *v == 0).unwrap_or(buffer.len())],
        ))
    })
}
#[derive(Default)]
struct CommandInput {
    path: Option<PathBuf>,
    confirmed: bool,
    choice: Option<usize>,
    font_family: Option<String>,
    color: Option<[u8; 3]>,
}
fn format_choice_caption(label: &str, values: &[(String, Value)], current: &Value) -> String {
    let selected = values
        .iter()
        .find(|(_, v)| v == current)
        .map(|(text, _)| text.as_str())
        .or_else(|| current.as_str())
        .unwrap_or("");
    format!("{label}：{selected}")
}
fn popup_choice(
    hwnd: HWND,
    binding: &Binding,
    values: &[(String, Value)],
    current: Value,
) -> io::Result<Option<usize>> {
    let menu = unsafe { CreatePopupMenu() }.map_err(io::Error::other)?;
    let dpi = crate::dpi_util::window_dpi(hwnd);
    let menu_info = MENUINFO {
        cbSize: size_of::<MENUINFO>() as u32,
        fMask: MIM_MAXHEIGHT,
        cyMax: scale(360, dpi) as u32,
        ..Default::default()
    };
    let _ = unsafe { SetMenuInfo(menu, &raw const menu_info) };
    for (index, (label, value)) in values.iter().enumerate() {
        let label = wide(label);
        unsafe {
            let _ = AppendMenuW(
                menu,
                MF_STRING
                    | if *value == current {
                        MF_CHECKED
                    } else {
                        MF_STRING
                    },
                10000 + index,
                PCWSTR(label.as_ptr()),
            );
        }
    }
    let mut area = RECT::default();
    unsafe {
        let _ = GetWindowRect(binding.hwnd, &raw mut area);
    }
    let choice = unsafe {
        TrackPopupMenuEx(
            menu,
            (TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTALIGN | TPM_TOPALIGN).0,
            area.left,
            area.bottom,
            hwnd,
            None,
        )
    }
    .0 as usize;
    let _ = unsafe { DestroyMenu(menu) };
    Ok((choice >= 10000).then(|| choice - 10000))
}
fn maybe_offer_legacy_credentials_reset(
    hwnd: HWND,
    service: &SettingsService,
) -> io::Result<bool> {
    let Ok(v) = dispatch_action_json(service, DataAction::P2pCredentialsStatus) else {
        return Ok(true);
    };
    if v["needs_repairing"].as_bool() != Some(true) {
        return Ok(true);
    }
    if !confirm(
        hwnd,
        "检测到本机存在旧版（v1）协同凭据，与当前纯血 v2 协议不兼容且不执行静默迁移。\n\n是否立即清理旧版凭据文件（含备份）并继续？\n清理后可立即重新扫码配对或重新绑定 imehub 账号，本地词库与短语不受影响。",
    ) {
        return Ok(false);
    }
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return Ok(false);
    }
    dispatch_action_json(service, DataAction::ResetLegacyP2pCredentials)?;
    Ok(true)
}

fn execute_command(owner: &Rc<ModelCell>, binding: Binding, notification: u16) -> io::Result<()> {
    let (hwnd, page, service, selected) = {
        let state = owner.borrow();
        (
            state.hwnd,
            state.page,
            Arc::clone(&state.service),
            state.selected_phrase,
        )
    };
    let mut input = CommandInput::default();
    if notification == BN_CLICKED as u16 {
        match &binding.kind {
            BindingKind::Choice(key, _) if *key == FONT_KEY => {
                let (current_font, dark, dpi) = {
                    let state = owner.borrow();
                    (
                        state
                            .value(key)
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                        state.dark,
                        state.dpi,
                    )
                };
                let entries = crate::system_fonts::installed_chinese_font_entries(&current_font);
                input.font_family =
                    popup_font_picker(hwnd, binding.hwnd, &entries, &current_font, dark, dpi)?;
            }
            BindingKind::Choice(key, values) => {
                let current = { owner.borrow().value(key) };
                input.choice = popup_choice(hwnd, &binding, values, current)?;
            }
            BindingKind::Color(dark, slot) => {
                let current = speed_color(&owner.borrow().config, *dark, *slot);
                input.color = choose_color(hwnd, current, *dark);
            }
            BindingKind::Action(action) => match action {
                4 if selected.is_some() => {
                    input.confirmed = confirm(hwnd, "删除所选短语？此操作不会清空其他词语。")
                }
                5 => input.path = file_dialog(hwnd, false, "json"),
                6 | 10 => input.path = file_dialog(hwnd, true, "json"),
                7 => input.confirmed = confirm(hwnd, "清空学习记录？自定义短语会保留。"),
                8 => input.confirmed = confirm(hwnd, "清空本机观察记录？此操作不可撤销。"),
                17 => input.confirmed = confirm(hwnd, "清空测速记录？今日里程和最高纪录都会清零。"),
                18 | 19 => {
                    input.confirmed = confirm(hwnd, "恢复预设颜色？这个主题自定义的颜色会被替换。")
                }
                9 => input.path = file_dialog(hwnd, true, "dpapi"),
                11 => {
                    input.path = file_dialog(hwnd, false, "json");
                    if let Some(path) = &input.path {
                        ime_preferences_windows::read(path)?;
                        input.confirmed =
                            confirm(hwnd, "导入配置会替换当前设置和自定义短语，继续吗？");
                    }
                }
                12 => {
                    input.confirmed =
                        confirm(hwnd, "恢复全部默认设置？自定义短语与学习数据会保留。")
                }
                13 => {
                    let path = wide(&service.directory.to_string_lossy());
                    unsafe {
                        ShellExecuteW(
                            Some(hwnd),
                            w!("open"),
                            PCWSTR(path.as_ptr()),
                            None,
                            None,
                            SW_SHOWNORMAL,
                        );
                    }
                    return Ok(());
                }
                26 => {
                    let logs_dir = service.directory.join("logs");
                    let _ = std::fs::create_dir_all(&logs_dir);
                    let path = wide(&logs_dir.to_string_lossy());
                    unsafe {
                        ShellExecuteW(
                            Some(hwnd),
                            w!("open"),
                            PCWSTR(path.as_ptr()),
                            None,
                            None,
                            SW_SHOWNORMAL,
                        );
                    }
                    return Ok(());
                }
                20 => {
                    if service.actions.is_none() {
                        let url = wide("https://imehub.socie.link");
                        unsafe {
                            ShellExecuteW(
                                Some(hwnd),
                                w!("open"),
                                PCWSTR(url.as_ptr()),
                                None,
                                None,
                                SW_SHOWNORMAL,
                            );
                        }
                        return Ok(());
                    }
                    if !maybe_offer_legacy_credentials_reset(hwnd, &service)? {
                        return Ok(());
                    }
                    let mut cfg = service.snapshot();
                    if !cfg.preferences.collaboration.listen {
                        if !confirm(hwnd, "当前未开启「手机协同」，是否立即开启以使用跨网协同中心？") {
                            return Ok(());
                        }
                        if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                            return Ok(());
                        }
                        cfg.preferences.collaboration.listen = true;
                        service.save(cfg)?;
                    }
                    let dark = theme_dark(&service.snapshot());
                    show_hub_account_dialog(hwnd, Arc::clone(&service), dark)?;
                    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                        return Ok(());
                    }
                    let mut state = owner.borrow_mut();
                    state.config = service.snapshot();
                    state.layout();
                    return Ok(());
                }
                21 => {
                    if service.actions.is_none() {
                        confirm(hwnd, "设置预览模式不启动手机协同网络监听。请在正式运行输入法时打开「配对新手机」。");
                        return Ok(());
                    }
                    if !maybe_offer_legacy_credentials_reset(hwnd, &service)? {
                        return Ok(());
                    }
                    let mut cfg = service.snapshot();
                    if !cfg.preferences.collaboration.listen {
                        if !confirm(hwnd, "当前未开启「手机协同」，是否立即开启监听并生成配对二维码？") {
                            return Ok(());
                        }
                        if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                            return Ok(());
                        }
                        cfg.preferences.collaboration.listen = true;
                        service.save(cfg)?;
                    }
                    let dark = theme_dark(&service.snapshot());
                    show_qr_pairing_dialog(hwnd, Arc::clone(&service), dark)?;
                    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                        return Ok(());
                    }
                    let mut state = owner.borrow_mut();
                    state.config = service.snapshot();
                    state.layout();
                    return Ok(());
                }
                22 => {
                    if service.actions.is_none() {
                        confirm(hwnd, "设置预览模式不支持读取本机 DPAPI 配对记录。");
                        return Ok(());
                    }
                    if !maybe_offer_legacy_credentials_reset(hwnd, &service)? {
                        return Ok(());
                    }
                    let dark = theme_dark(&service.snapshot());
                    show_paired_phones_dialog(hwnd, Arc::clone(&service), dark)?;
                    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                        return Ok(());
                    }
                    let mut state = owner.borrow_mut();
                    state.config = service.snapshot();
                    state.layout();
                    return Ok(());
                }
                30 => {
                    input.confirmed = confirm(
                        hwnd,
                        "检测到旧版（v1）协同凭据，与当前纯血 v2 协议不兼容。\n\n确定清理旧版凭据文件（含备份）吗？\n清理后可立即重新扫码配对或重新绑定 imehub 账号，本地词库与短语不受影响。",
                    );
                }
                14 => input.path = file_dialog(hwnd, true, "txt"),
                15 => {
                    input.confirmed = confirm(hwnd, "恢复本页默认设置？词库和学习数据不会被删除。")
                }
                _ => {}
            },
            _ => {}
        }
    }
    // Native menus/dialogs run their own message loop. The owner may have closed
    // while one was open; never apply a result to a destroyed or different page.
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return Ok(());
    }
    let mut state = owner.borrow_mut();
    if state.page != page || !state.controls.iter().any(|c| c.hwnd == binding.hwnd) {
        return Ok(());
    }
    command_with_input(&mut state, binding, notification, &input)
}
#[allow(dead_code)]
fn command(state: &mut Model, binding: Binding, notification: u16) -> io::Result<()> {
    command_with_input(state, binding, notification, &CommandInput::default())
}
fn command_with_input(
    state: &mut Model,
    binding: Binding,
    notification: u16,
    input: &CommandInput,
) -> io::Result<()> {
    let reflow = matches!(
        binding.kind,
        BindingKind::Action(
            1 | 3 | 4 | 5 | 7 | 8 | 11 | 12 | 15 | 17 | 18 | 19 | 23 | 24 | 25 | 27 | 28 | 29 | 30
        ) | BindingKind::Skin(_)
    ) || matches!(
        &binding.kind,
        BindingKind::Choice(key, _) if speed_style_key(key).is_some() || *key == FONT_KEY
    )
        // The 关于 page's status line under the switch shows the listener's new state.
        || matches!(
            &binding.kind,
            BindingKind::Toggle(key)
                if *key == PHONE_LINK_KEY
                    || *key == PHONE_CLIPBOARD_KEY
                    || *key == PHONE_PORT_MAPPING_KEY
        );
    match binding.kind {
        BindingKind::Tab(page) if notification == BN_CLICKED as u16 => {
            if state.page == page {
                return Ok(());
            }
            state.page = page;
            state.selected_phrase = None;
            state.scroll_x = 0;
            state.scroll_y = 0;
            state.layout();
            return Ok(());
        }
        BindingKind::Toggle(key) if notification == BN_CLICKED as u16 => {
            if (key == PHONE_CLIPBOARD_KEY || key == PHONE_PORT_MAPPING_KEY)
                && !state.config.preferences.collaboration.listen
            {
                return Ok(());
            }
            state
                .service
                .change(key, json!(!state.value(key).as_bool().unwrap_or(false)))?;
        }
        BindingKind::Radio(value) if notification == BN_CLICKED as u16 => {
            state.service.change("traditional", json!(value))?
        }
        BindingKind::Skin(skin_id) if notification == BN_CLICKED as u16 => {
            let mut config = state.service.snapshot();
            config.preferences.appearance.set_skin(skin_id);
            state.service.save(config)?;
        }
        BindingKind::Choice(key, values) if notification == BN_CLICKED as u16 => {
            if key == FONT_KEY {
                if let Some(family) = &input.font_family {
                    state.service.change(FONT_KEY, json!(family))?;
                }
            } else if let Some(index) = input.choice {
                choose_value(state, key, &values, index)?;
            }
        }
        BindingKind::Action(action) if notification == BN_CLICKED as u16 => {
            action_command(state, action, input)?;
        }
        BindingKind::Color(dark, slot) if notification == BN_CLICKED as u16 => {
            if let Some(color) = input.color {
                edit_speed_panel(state, dark, |panel| {
                    panel.colors[slot] = format_color(color);
                })?;
            }
        }
        BindingKind::List if notification == LBN_SELCHANGE as u16 => {
            let raw_sel = unsafe { SendMessageW(binding.hwnd, LB_GETCURSEL, None, None) }.0;
            let selected = usize::try_from(raw_sel)
                .ok()
                .and_then(|index| state.config.preferences.phrases.get(index).map(|p| (index, p)));
            if let Some((index, p)) = selected {
                let edits: Vec<_> = state
                    .controls
                    .iter()
                    .filter(|c| matches!(c.kind, BindingKind::Text))
                    .collect();
                if edits.len() == 2 {
                    let code = wide(&p.code);
                    let value = wide(&p.text);
                    unsafe {
                        let _ = SetWindowTextW(edits[0].hwnd, PCWSTR(code.as_ptr()));
                        let _ = SetWindowTextW(edits[1].hwnd, PCWSTR(value.as_ptr()));
                    }
                    state.selected_phrase = Some(index);
                }
            } else {
                state.selected_phrase = None;
            }
            state.sync_phrase_actions();
            state.publish_scene();
            return Ok(());
        }
        _ => return Ok(()),
    }
    let latest = state.service.snapshot();
    if latest.revision != state.config.revision {
        state.footer = "已保存 · 更改后自动保存".into();
    }
    state.config = latest;
    if reflow || theme_dark(&state.config) != state.dark {
        state.layout();
    } else {
        state.refresh_values();
    }
    Ok(())
}
fn normalize_phrase_code(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('/') {
        trimmed.to_owned()
    } else {
        trimmed.to_lowercase()
    }
}

fn action_command(state: &mut Model, action: u16, input: &CommandInput) -> io::Result<()> {
    match action {
        1 => {
            state.advanced = !state.advanced;
        }
        2 => {
            state
                .service
                .change("preferences.toolbar.position", Value::Null)?;
            // Reset is an immediate command even when remembering position is off,
            // or the stored position was already empty before this click.
            if state.service.actions.is_some() {
                if let Ok(toolbar) =
                    unsafe { FindWindowW(w!("MaNongIme.HostedStatusBar.v1"), None) }
                {
                    let message =
                        unsafe { RegisterWindowMessageW(w!("MaNongIme.ResetPosition.v1")) };
                    unsafe { PostMessageW(Some(toolbar), message, WPARAM(0), LPARAM(0)) }
                        .map_err(io::Error::other)?;
                }
            }
        }
        3 => {
            let edits: Vec<_> = state
                .controls
                .iter()
                .filter(|c| matches!(c.kind, BindingKind::Text))
                .collect();
            if edits.len() == 2 {
                let phrase = Phrase {
                    code: normalize_phrase_code(&control_text(edits[0].hwnd)),
                    text: control_text(edits[1].hwnd).trim().into(),
                };
                let mut config = state.service.snapshot();
                if let Some(index) = state
                    .selected_phrase
                    .filter(|&i| i < config.preferences.phrases.len())
                {
                    config.preferences.phrases[index] = phrase;
                } else {
                    config.preferences.phrases.push(phrase);
                }
                state.service.save(config)?;
                for edit in edits {
                    unsafe {
                        let _ = SetWindowTextW(edit.hwnd, w!(""));
                    }
                }
                state.phrase_draft = Default::default();
                state.selected_phrase = None;
            }
        }
        4 => {
            if let Some(index) = state.selected_phrase {
                if input.confirmed {
                    let mut config = state.service.snapshot();
                    if index < config.preferences.phrases.len() {
                        config.preferences.phrases.remove(index);
                        state.service.save(config)?;
                    }
                    state.selected_phrase = None;
                }
            }
        }
        5 => {
            if let Some(path) = input.path.clone() {
                let bytes = std::fs::read(path)?;
                if bytes.len() > ime_preferences_windows::MAX_CONFIG_BYTES as usize {
                    return Err(io::Error::other("短语文件过大"));
                }
                let phrases: Vec<Phrase> =
                    serde_json::from_slice(&bytes).map_err(io::Error::other)?;
                let mut config = state.service.snapshot();
                for p in phrases {
                    let normalized = Phrase {
                        code: normalize_phrase_code(&p.code),
                        text: p.text.trim().to_owned(),
                    };
                    if !config.preferences.phrases.contains(&normalized) {
                        config.preferences.phrases.push(normalized);
                    }
                }
                state.service.save(config)?;
            }
        }
        6 => {
            if let Some(path) = input.path.clone() {
                std::fs::write(
                    path,
                    serde_json::to_vec_pretty(&state.config.preferences.phrases)
                        .map_err(io::Error::other)?,
                )?;
            }
        }
        16 => {
            if let Some(handler) = &state.service.actions {
                state.footer = handler(DataAction::UndoLearning)?;
            }
        }
        7 | 8 => {
            if input.confirmed {
                if let Some(handler) = &state.service.actions {
                    state.footer = handler(if action == 7 {
                        DataAction::ClearLearning
                    } else {
                        DataAction::ClearObservations
                    })?;
                }
            }
        }
        9 => {
            if let Some(path) = input.path.clone() {
                if let Some(handler) = &state.service.actions {
                    state.footer = handler(DataAction::ExportObservations(path))?;
                }
            }
        }
        17 => {
            if input.confirmed {
                if let Some(handler) = &state.service.actions {
                    state.footer = handler(DataAction::ClearTypingStats)?;
                }
            }
        }
        10 => {
            if let Some(path) = input.path.clone() {
                std::fs::write(
                    path,
                    serde_json::to_vec_pretty(&state.config).map_err(io::Error::other)?,
                )?;
            }
        }
        11 => {
            if let Some(path) = input.path.clone() {
                let config = ime_preferences_windows::read(&path)?;
                if input.confirmed {
                    state.service.import(config)?;
                }
            }
        }
        12 => {
            if input.confirmed {
                let previous = state.service.snapshot();
                let mut config = Configuration::default();
                config.revision = previous.revision;
                config.preferences.phrases = previous.preferences.phrases;
                state.service.save(config)?;
            }
        }
        13 | 20 | 21 | 22 | 26 => {} // Opened outside the controller borrow by execute_command.
        14 => {
            if let Some(path) = input.path.clone() {
                let summary = if let Some(handler) = &state.service.actions {
                    handler(DataAction::Diagnostics)?
                } else {
                    "独立设置预览".into()
                };
                std::fs::write(
                    path,
                    format!(
                        "当码农想要个输入法\n版本：{}\n{}\n主题：{}\n每页候选：{}\n",
                        state.service.generation,
                        summary,
                        state.config.preferences.appearance.theme,
                        state.config.preferences.appearance.page_size
                    ),
                )?;
            }
        }
        18 | 19 => {
            if input.confirmed {
                let dark = action == 19;
                let mut config = state.service.snapshot();
                let panel = speed_panel(&mut config, dark);
                panel.colors = preset_colors(panel.base, dark);
                state.service.save(config)?;
            }
        }
        15 => {
            if input.confirmed {
                let mut config = state.service.snapshot();
                let defaults = Preferences::default();
                match SettingsTab::from_index(state.page) {
                    SettingsTab::Appearance => {
                        let classics_subtitle = config.preferences.appearance.classics_subtitle;
                        config.preferences.appearance = defaults.appearance;
                        config.preferences.appearance.classics_subtitle = classics_subtitle;
                    }
                    SettingsTab::General => {
                        config.chinese_mode = true;
                        config.full_width_punctuation = true;
                        config.shift_toggle = true;
                        config.traditional = false;
                        config.preferences.general = defaults.general;
                        config.preferences.appearance.classics_subtitle =
                            defaults.appearance.classics_subtitle;
                    }
                    SettingsTab::Toolbar => config.preferences.toolbar = defaults.toolbar,
                    SettingsTab::Privacy => {
                        let diag_log = config.preferences.privacy.diagnostic_log;
                        config.preferences.privacy = defaults.privacy;
                        config.preferences.privacy.diagnostic_log = diag_log;
                    }
                    SettingsTab::Phrases | SettingsTab::SyncAndBackup => {}
                }
                state.service.save(config)?;
            }
        }
        23 | 24 | 25 => {
            let mut config = state.service.snapshot();
            let app = &mut config.preferences.appearance;
            match action {
                23 => {
                    app.ui_scale = 90;
                    app.high_dpi_ui_scale = 0;
                    app.header_height = 30;
                    app.preedit_size = 13;
                    app.candidate_size = 14;
                    app.row_height = 28;
                    app.page_size = 5;
                    state.footer = "已应用「紧凑 90%」预设 · 自动保存".into();
                }
                24 => {
                    app.ui_scale = 100;
                    app.high_dpi_ui_scale = 0;
                    app.header_height = 34;
                    app.preedit_size = 15;
                    app.candidate_size = 16;
                    app.row_height = 34;
                    app.page_size = 5;
                    state.footer = "已应用「标准 100%」默认预设 · 自动保存".into();
                }
                _ => {
                    app.ui_scale = 100;
                    app.high_dpi_ui_scale = 125;
                    app.header_height = 34;
                    app.preedit_size = 15;
                    app.candidate_size = 16;
                    app.row_height = 34;
                    app.page_size = 5;
                    state.footer = "已应用「双屏高分 125%」预设 · 自动保存".into();
                }
            }
            state.service.save(config)?;
        }
        27 | 28 | 29 => {
            let mut config = state.service.snapshot();
            let tb = &mut config.preferences.toolbar;
            tb.visible = true;
            match action {
                27 => {
                    tb.collapsed = true;
                    tb.mode_icon = true;
                    state.footer = "已切换为「极简微豆」托盘 · 自动保存".into();
                }
                28 => {
                    tb.collapsed = false;
                    tb.mode_icon = true;
                    tb.mode_text = false;
                    tb.punctuation = true;
                    tb.speedometer = false;
                    tb.settings_button = true;
                    state.footer = "已切换为「日常精简胶囊」托盘 · 自动保存".into();
                }
                _ => {
                    tb.collapsed = false;
                    tb.mode_icon = true;
                    tb.mode_text = false;
                    tb.punctuation = true;
                    tb.speedometer = true;
                    tb.settings_button = true;
                    state.footer = "已切换为「特色测速胶囊」托盘 · 自动保存".into();
                }
            }
            state.service.save(config)?;
        }
        30 => {
            if input.confirmed {
                dispatch_action_json(&state.service, DataAction::ResetLegacyP2pCredentials)?;
                state.footer = "旧版协同凭据已清理，请重新扫码配对或绑定 imehub 账号".into();
            }
        }
        _ => {}
    }
    Ok(())
}

#[allow(dead_code)]
pub(crate) fn run_preview(service: Arc<SettingsService>) -> Result<(), Box<dyn std::error::Error>> {
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let _ = open_impl(service, true, true)?;
    let mut message = MSG::default();
    while unsafe { GetMessageW(&raw mut message, None, 0, 0) }.as_bool() {
        if unsafe { IsDialogMessageW(HWND(WINDOW.load(Ordering::Acquire) as *mut _), &message) }
            .as_bool()
        {
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;

    static SETTINGS_TEST_SEQ: AtomicU64 = AtomicU64::new(1);
    static SETTINGS_WINDOW_TEST_LOCK: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();

    fn lock_settings_window_test() -> std::sync::MutexGuard<'static, ()> {
        SETTINGS_WINDOW_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    struct DestroyWindowGuard(HWND);
    impl Drop for DestroyWindowGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() && unsafe { IsWindow(Some(self.0)) }.as_bool() {
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
    }

    #[test]
    fn settings_window_wm_dpichanged_updates_minmax_and_controls_cleanly() {
        let _window_guard = lock_settings_window_test();
        crate::dpi_util::enable_per_monitor_v2();
        let root = std::env::temp_dir().join(format!(
            "cnime-settings-dpi-test-{}-{}",
            std::process::id(),
            SETTINGS_TEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        let store = InputConfigStore::open(root.join("input-config.json")).unwrap();
        let service = Arc::new(SettingsService {
            config: Arc::new(Mutex::new(store)),
            actions: None,
            generation: "dpi-test".into(),
            directory: root.clone(),
            on_change: None,
        });
        let faults_before = UI_FAULTS.load(Ordering::Relaxed);
        let hwnd = open_impl(Arc::clone(&service), false, false).expect("open hidden settings window");
        let _destroy_guard = DestroyWindowGuard(hwnd);
        let owner = unsafe { model(hwnd) }.expect("model");

        // Page 0 is now 外观与皮肤 (with high_dpi_ui_scale); also verify SelectSettingsTab message.
        assert_eq!(owner.borrow().page, SettingsTab::Appearance.index());
        unsafe {
            SendMessageW(
                hwnd,
                select_settings_tab_message(),
                Some(WPARAM(SettingsTab::Phrases.index())),
                None,
            );
        }
        assert_eq!(owner.borrow().page, SettingsTab::Phrases.index());
        unsafe {
            SendMessageW(
                hwnd,
                WM_COMMAND,
                Some(WPARAM(100 + SettingsTab::Appearance.index())),
                None,
            );
        }
        assert_eq!(owner.borrow().page, SettingsTab::Appearance.index());

        // Simulate moving from a 200% (192 DPI) display to a 100% (96 DPI) display.
        let suggested_192 = RECT {
            left: 0,
            top: 0,
            right: scale(1020, 192),
            bottom: scale(720, 192),
        };
        unsafe {
            SendMessageW(
                hwnd,
                WM_DPICHANGED,
                Some(WPARAM((192 << 16) | 192)),
                Some(LPARAM((&raw const suggested_192) as isize)),
            );
        }
        assert_eq!(owner.borrow().dpi, 192);
        let mut mmi_192 = MINMAXINFO::default();
        unsafe {
            SendMessageW(
                hwnd,
                WM_GETMINMAXINFO,
                None,
                Some(LPARAM((&raw mut mmi_192) as isize)),
            );
        }
        assert_eq!(mmi_192.ptMinTrackSize.x, scale(580, 192));
        assert_eq!(mmi_192.ptMinTrackSize.y, scale(400, 192));
        let tab_w_192 = {
            let st = owner.borrow();
            let tab = st.controls.iter().find(|b| matches!(b.kind, BindingKind::Tab(0))).unwrap();
            let mut r = RECT::default();
            unsafe { GetWindowRect(tab.hwnd, &raw mut r) }.unwrap();
            r.right - r.left
        };

        let suggested_96 = RECT {
            left: 0,
            top: 0,
            right: scale(1020, 96),
            bottom: scale(720, 96),
        };
        unsafe {
            SendMessageW(
                hwnd,
                WM_DPICHANGED,
                Some(WPARAM((96 << 16) | 96)),
                Some(LPARAM((&raw const suggested_96) as isize)),
            );
        }
        assert_eq!(owner.borrow().dpi, 96);
        let mut mmi_96 = MINMAXINFO::default();
        unsafe {
            SendMessageW(
                hwnd,
                WM_GETMINMAXINFO,
                None,
                Some(LPARAM((&raw mut mmi_96) as isize)),
            );
        }
        assert_eq!(mmi_96.ptMinTrackSize.x, scale(580, 96));
        assert_eq!(mmi_96.ptMinTrackSize.y, scale(400, 96));

        let mut actual_96 = RECT::default();
        unsafe { GetWindowRect(hwnd, &raw mut actual_96) }.unwrap();
        assert_eq!(actual_96.right - actual_96.left, 1020);
        assert_eq!(actual_96.bottom - actual_96.top, 720);

        let tab_w_96 = {
            let st = owner.borrow();
            let tab = st.controls.iter().find(|b| matches!(b.kind, BindingKind::Tab(0))).unwrap();
            let mut r = RECT::default();
            unsafe { GetWindowRect(tab.hwnd, &raw mut r) }.unwrap();
            r.right - r.left
        };
        assert_eq!(tab_w_192, tab_w_96 * 2);

        // Apply the dual-monitor 125% preset and verify persistence.
        {
            let mut st = owner.borrow_mut();
            command(
                &mut st,
                Binding {
                    hwnd: HWND::default(),
                    id: 999,
                    label: "双屏高分 125%".into(),
                    kind: BindingKind::Action(25),
                    area: RECT::default(),
                    pinned_y: false,
                    surface: ControlSurface::Card,
                },
                BN_CLICKED as u16,
            )
            .unwrap();
        }
        let saved = service.snapshot();
        assert_eq!(saved.preferences.appearance.ui_scale, 100);
        assert_eq!(saved.preferences.appearance.high_dpi_ui_scale, 125);
        assert_eq!(
            active_screen_preset(&saved.preferences.appearance),
            Some(25)
        );

        // Apply toolbar form presets (27=极简微豆, 28=日常精简胶囊, 29=特色测速胶囊) and verify persistence.
        for (action_id, expect_collapsed, expect_speed) in [
            (27_u16, true, true),
            (28_u16, false, false),
            (29_u16, false, true),
        ] {
            let mut st = owner.borrow_mut();
            st.page = SettingsTab::Toolbar.index();
            st.config = service.snapshot();
            command(
                &mut st,
                Binding {
                    hwnd: HWND::default(),
                    id: 998,
                    label: "形态预设".into(),
                    kind: BindingKind::Action(action_id),
                    area: RECT::default(),
                    pinned_y: false,
                    surface: ControlSurface::Card,
                },
                BN_CLICKED as u16,
            )
            .unwrap();
            let snap = service.snapshot();
            assert_eq!(snap.preferences.toolbar.collapsed, expect_collapsed);
            assert_eq!(snap.preferences.toolbar.speedometer, expect_speed);
            assert_eq!(
                active_toolbar_form_preset(&snap.preferences.toolbar),
                Some(action_id)
            );
        }

        // Verify SyncAndBackup tab retains every phone-collaboration, backup, and diagnostic action,
        // disables clipboard_sync whenever collaboration.listen is false, and resets both on import.
        {
            let mut st = owner.borrow_mut();
            st.page = SettingsTab::SyncAndBackup.index();
            st.layout();
            for required_action in [10_u16, 11, 12, 13, 14, 20, 21, 22, 26] {
                assert!(
                    st.controls
                        .iter()
                        .any(|b| matches!(b.kind, BindingKind::Action(id) if id == required_action)),
                    "SyncAndBackup tab must preserve action {required_action}"
                );
            }
            let clip_binding = st
                .controls
                .iter()
                .find(|b| matches!(b.kind, BindingKind::Toggle(key) if key == PHONE_CLIPBOARD_KEY))
                .expect("clipboard_sync toggle binding")
                .clone();
            let port_map_binding = st
                .controls
                .iter()
                .find(|b| {
                    matches!(b.kind, BindingKind::Toggle(key) if key == PHONE_PORT_MAPPING_KEY)
                })
                .expect("port_mapping toggle binding")
                .clone();
            let listen_binding = st
                .controls
                .iter()
                .find(|b| matches!(b.kind, BindingKind::Toggle(key) if key == PHONE_LINK_KEY))
                .expect("listen toggle binding")
                .clone();

            // Initially listen == false -> clipboard_sync and port_mapping toggles must be disabled and ignore clicks.
            assert!(!service.snapshot().preferences.collaboration.listen);
            assert!(!service.snapshot().preferences.collaboration.port_mapping);
            assert!(!unsafe { IsWindowEnabled(clip_binding.hwnd) }.as_bool());
            assert!(!unsafe { IsWindowEnabled(port_map_binding.hwnd) }.as_bool());
            command(&mut st, clip_binding.clone(), BN_CLICKED as u16).unwrap();
            command(&mut st, port_map_binding.clone(), BN_CLICKED as u16).unwrap();
            assert!(!service.snapshot().preferences.collaboration.clipboard_sync);
            assert!(!service.snapshot().preferences.collaboration.port_mapping);

            // Turning listen ON must immediately enable clipboard_sync and port_mapping toggles.
            command(&mut st, listen_binding.clone(), BN_CLICKED as u16).unwrap();
            assert!(service.snapshot().preferences.collaboration.listen);
            let clip_hwnd_on = st
                .controls
                .iter()
                .find(|b| matches!(b.kind, BindingKind::Toggle(key) if key == PHONE_CLIPBOARD_KEY))
                .unwrap()
                .hwnd;
            let port_map_hwnd_on = st
                .controls
                .iter()
                .find(|b| {
                    matches!(b.kind, BindingKind::Toggle(key) if key == PHONE_PORT_MAPPING_KEY)
                })
                .unwrap()
                .hwnd;
            assert!(unsafe { IsWindowEnabled(clip_hwnd_on) }.as_bool());
            assert!(unsafe { IsWindowEnabled(port_map_hwnd_on) }.as_bool());

            // While listen == true, both clipboard_sync and port_mapping can be toggled ON.
            command(&mut st, clip_binding.clone(), BN_CLICKED as u16).unwrap();
            assert!(service.snapshot().preferences.collaboration.clipboard_sync);
            command(&mut st, port_map_binding.clone(), BN_CLICKED as u16).unwrap();
            assert!(service.snapshot().preferences.collaboration.port_mapping);

            // Turning listen OFF must disable clipboard_sync and port_mapping toggles again.
            command(&mut st, listen_binding, BN_CLICKED as u16).unwrap();
            assert!(!service.snapshot().preferences.collaboration.listen);
            let clip_hwnd_off = st
                .controls
                .iter()
                .find(|b| matches!(b.kind, BindingKind::Toggle(key) if key == PHONE_CLIPBOARD_KEY))
                .unwrap()
                .hwnd;
            let port_map_hwnd_off = st
                .controls
                .iter()
                .find(|b| {
                    matches!(b.kind, BindingKind::Toggle(key) if key == PHONE_PORT_MAPPING_KEY)
                })
                .unwrap()
                .hwnd;
            assert!(!unsafe { IsWindowEnabled(clip_hwnd_off) }.as_bool());
            assert!(!unsafe { IsWindowEnabled(port_map_hwnd_off) }.as_bool());

            // Importing a backup JSON with listen=true, clipboard_sync=true, and port_mapping=true
            // must force all three switches to false and leave sub-toggles disabled.
            let mut imported_doc = Configuration::default();
            imported_doc.preferences.collaboration.listen = true;
            imported_doc.preferences.collaboration.clipboard_sync = true;
            imported_doc.preferences.collaboration.port_mapping = true;
            let import_path = root.join("imported-collab-on.json");
            std::fs::write(
                &import_path,
                serde_json::to_vec_pretty(&imported_doc).unwrap(),
            )
            .unwrap();
            let import_binding = st
                .controls
                .iter()
                .find(|b| matches!(b.kind, BindingKind::Action(11)))
                .expect("import action binding")
                .clone();
            command_with_input(
                &mut st,
                import_binding,
                BN_CLICKED as u16,
                &CommandInput {
                    path: Some(import_path),
                    confirmed: true,
                    ..CommandInput::default()
                },
            )
            .unwrap();
            let after_import = service.snapshot();
            assert!(!after_import.preferences.collaboration.listen);
            assert!(!after_import.preferences.collaboration.clipboard_sync);
            assert!(!after_import.preferences.collaboration.port_mapping);
            let clip_hwnd_after_import = st
                .controls
                .iter()
                .find(|b| matches!(b.kind, BindingKind::Toggle(key) if key == PHONE_CLIPBOARD_KEY))
                .unwrap()
                .hwnd;
            let port_map_hwnd_after_import = st
                .controls
                .iter()
                .find(|b| {
                    matches!(b.kind, BindingKind::Toggle(key) if key == PHONE_PORT_MAPPING_KEY)
                })
                .unwrap()
                .hwnd;
            assert!(!unsafe { IsWindowEnabled(clip_hwnd_after_import) }.as_bool());
            assert!(!unsafe { IsWindowEnabled(port_map_hwnd_after_import) }.as_bool());
        }

        // Verify Appearance "恢复本页默认" (Action(15)) reflows and removes custom speed color swatches.
        {
            let mut cfg = service.snapshot();
            cfg.preferences.appearance.speed_light.style = SPEED_STYLE_CUSTOM;
            cfg.preferences.appearance.speed_light.colors = preset_colors(0, false);
            service.save(cfg).unwrap();
            let mut st = owner.borrow_mut();
            st.page = SettingsTab::Appearance.index();
            st.config = service.snapshot();
            st.layout();
            assert_eq!(
                st.controls
                    .iter()
                    .filter(|b| matches!(b.kind, BindingKind::Color(false, _)))
                    .count(),
                SPEED_COLORS
            );
            command_with_input(
                &mut st,
                Binding {
                    hwnd: HWND::default(),
                    id: 997,
                    label: "恢复本页默认".into(),
                    kind: BindingKind::Action(15),
                    area: RECT::default(),
                    pinned_y: false,
                    surface: ControlSurface::Window,
                },
                BN_CLICKED as u16,
                &CommandInput {
                    confirmed: true,
                    ..CommandInput::default()
                },
            )
            .unwrap();
            assert_eq!(
                st.controls
                    .iter()
                    .filter(|b| matches!(b.kind, BindingKind::Color(false, _)))
                    .count(),
                0,
                "Action(15) on Appearance must reflow and remove stale custom speed swatches"
            );
        }

        // Verify Privacy "恢复本页默认" preserves diagnostic_log (which lives on SyncAndBackup).
        {
            service
                .change("preferences.privacy.diagnostic_log", json!(true))
                .unwrap();
            service
                .change("preferences.privacy.learning", json!(false))
                .unwrap();
            let mut st = owner.borrow_mut();
            st.page = SettingsTab::Privacy.index();
            st.config = service.snapshot();
            action_command(
                &mut st,
                15,
                &CommandInput {
                    confirmed: true,
                    ..CommandInput::default()
                },
            )
            .unwrap();
            let snap = service.snapshot();
            assert!(snap.preferences.privacy.learning);
            assert!(
                snap.preferences.privacy.diagnostic_log,
                "Privacy page reset must not silently clear SyncAndBackup diagnostic_log"
            );
        }

        // Verify General reconvert_shortcut toggle persists and resets with General defaults.
        assert!(service.snapshot().preferences.general.reconvert_shortcut);
        service
            .change("preferences.general.reconvert_shortcut", json!(false))
            .unwrap();
        assert!(!service.snapshot().preferences.general.reconvert_shortcut);
        {
            let mut st = owner.borrow_mut();
            st.page = SettingsTab::General.index();
            st.config = service.snapshot();
            assert_eq!(
                st.value("preferences.general.reconvert_shortcut"),
                json!(false)
            );
            action_command(
                &mut st,
                15,
                &CommandInput {
                    confirmed: true,
                    ..CommandInput::default()
                },
            )
            .unwrap();
        }
        assert!(service.snapshot().preferences.general.reconvert_shortcut);
        assert_eq!(UI_FAULTS.load(Ordering::Relaxed), faults_before);

        drop(_destroy_guard);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pairing_uri_clipboard_requires_all_exclusion_formats_and_empties_on_failure() {
        let utf16_bytes = b"m\0a\0n\0o\0n\0g\0\0\0";

        // 1. Missing registration for any of the 3 formats must fail before touching clipboard.
        for (e, h, c) in [(0, 1002, 1003), (1001, 0, 1003), (1001, 1002, 0)] {
            let mut empty_calls = 0usize;
            let mut set_calls = 0usize;
            let res = write_sensitive_clipboard_formats(
                e,
                h,
                c,
                utf16_bytes,
                || {
                    empty_calls += 1;
                    Ok(())
                },
                |_, _, _| {
                    set_calls += 1;
                    Ok(())
                },
            );
            assert!(res.is_err());
            assert_eq!(empty_calls, 0);
            assert_eq!(set_calls, 0);
        }

        // 2. Failure writing any exclusion format or CF_UNICODETEXT must empty clipboard and fail.
        for fail_fmt in [1001_u32, 1002, 1003, CF_UNICODETEXT_ID] {
            let mut empty_calls = 0usize;
            let res = write_sensitive_clipboard_formats(
                1001,
                1002,
                1003,
                utf16_bytes,
                || {
                    empty_calls += 1;
                    Ok(())
                },
                |fmt, _, _| {
                    if fmt == fail_fmt {
                        Err(io::Error::other("simulated SetClipboardData failure"))
                    } else {
                        Ok(())
                    }
                },
            );
            assert!(res.is_err(), "format {fail_fmt} failure must return Err");
            assert_eq!(
                empty_calls, 2,
                "initial EmptyClipboard + rollback EmptyClipboard must both run on format {fail_fmt} failure"
            );
        }

        // 3. All 4 writes succeeding publishes all 3 exclusion markers + CF_UNICODETEXT once.
        let mut empty_calls = 0usize;
        let mut written: Vec<(u32, Vec<u8>)> = Vec::new();
        write_sensitive_clipboard_formats(
            1001,
            1002,
            1003,
            utf16_bytes,
            || {
                empty_calls += 1;
                Ok(())
            },
            |fmt, bytes, _| {
                written.push((fmt, bytes.to_vec()));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(empty_calls, 1);
        assert_eq!(written.len(), 4);
        assert_eq!(written[0], (1001, 0_u32.to_le_bytes().to_vec()));
        assert_eq!(written[1], (1002, 0_u32.to_le_bytes().to_vec()));
        assert_eq!(written[2], (1003, 0_u32.to_le_bytes().to_vec()));
        assert_eq!(written[3], (CF_UNICODETEXT_ID, utf16_bytes.to_vec()));
    }

    #[test]
    fn hub_dialog_poll_interval_refreshes_when_open_and_stops_when_closed() {
        assert_eq!(
            desired_hub_poll_interval_ms(false, true),
            Some(HUB_LINK_POLL_INTERVAL_MS)
        );
        assert_eq!(
            desired_hub_poll_interval_ms(false, false),
            Some(HUB_STATUS_POLL_INTERVAL_MS)
        );
        assert_eq!(desired_hub_poll_interval_ms(true, true), None);
        assert_eq!(desired_hub_poll_interval_ms(true, false), None);
    }

    #[test]
    fn config_import_forces_collaboration_switches_off() {
        let root = std::env::temp_dir().join(format!(
            "cnime-settings-import-collab-test-{}-{}",
            std::process::id(),
            SETTINGS_TEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        let store = InputConfigStore::open(root.join("input-config.json")).unwrap();
        let service = SettingsService {
            config: Arc::new(Mutex::new(store)),
            actions: None,
            generation: "import-test".into(),
            directory: root.clone(),
            on_change: None,
        };

        let mut external = Configuration::default();
        external.preferences.collaboration.listen = true;
        external.preferences.collaboration.clipboard_sync = true;
        external.preferences.collaboration.port_mapping = true;
        external.preferences.appearance.page_size = 7;

        service.import(external).unwrap();
        let saved = service.snapshot();
        assert_eq!(saved.preferences.appearance.page_size, 7);
        assert!(!saved.preferences.collaboration.listen);
        assert!(!saved.preferences.collaboration.clipboard_sync);
        assert!(!saved.preferences.collaboration.port_mapping);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pairing_qr_precheck_and_protocol_badges_and_hub_errors_map_cleanly() {
        use base64::Engine as _;
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;

        assert_eq!(local_net_protocol_badge(), "v2");

        let fp = URL_SAFE_NO_PAD.encode([0x11_u8; 48]);
        let nonce = URL_SAFE_NO_PAD.encode([0x22_u8; 32]);

        // 1. Compatible v=3&pv=2 URI -> zero-packet compatible.
        let ok_uri = format!("cnime://pair?v=3&pv=2&fp={fp}&addr=192.168.1.20:41890&nonce={nonce}");
        let ok_res = inspect_pasted_pairing_uri_for_ui(&ok_uri);
        assert!(ok_res.compatible);
        assert!(ok_res.message.contains("v2"));

        // 2. Legacy v=2 QR -> must identify remote/phone side as needing upgrade.
        let legacy_uri = format!("cnime://pair?v=2&fp={fp}&addr=192.168.1.20:41890&nonce={nonce}");
        let old_res = inspect_pasted_pairing_uri_for_ui(&legacy_uri);
        assert!(!old_res.compatible);
        assert_eq!(old_res.title, "对端协议版本过旧");
        assert!(
            old_res.message.contains("对端")
                && old_res.message.contains("v1")
                && old_res.message.contains("v2")
                && old_res.message.contains("升级"),
            "unexpected legacy QR message: {}",
            old_res.message
        );

        // 3. Future v=4&pv=3 QR -> must identify local Windows PC as needing upgrade.
        let future_uri = format!(
            "cnime://pair?v=4&pv=3&extra_field=1&fp={fp}&addr=192.168.1.20:41890&nonce={nonce}"
        );
        let future_res = inspect_pasted_pairing_uri_for_ui(&future_uri);
        assert!(!future_res.compatible);
        assert_eq!(future_res.title, "本机版本需要升级");
        assert!(
            future_res.message.contains("本机")
                && future_res.message.contains("v2")
                && future_res.message.contains("v3")
                && future_res.message.contains("Windows"),
            "unexpected future QR message: {}",
            future_res.message
        );

        // 4. Malformed URI -> rejected without echoing raw URI/nonce.
        let bad_res = inspect_pasted_pairing_uri_for_ui("cnime://pair?v=3&pv=2&evil=secret-token");
        assert!(!bad_res.compatible);
        assert!(!bad_res.message.contains("secret-token"));

        // 5. Paired phone list & Hub peer list badges show [v2].
        let phone_label = format_paired_phone_item_label(&json!({
            "device_name": "Test-Phone",
            "platform": "Android",
            "fingerprint_short": "0123456789abcdef"
        }));
        assert!(phone_label.contains("[v2]"), "phone label missing v2 badge: {phone_label}");

        let hub_peer_label = format_hub_peer_item_label(&json!({
            "device_name": "Test-Phone",
            "platform": "Android",
            "online": true,
            "stun_ipv4": "198.51.100.2:41890"
        }));
        assert!(
            hub_peer_label.contains("[v2]") && hub_peer_label.contains("在线"),
            "hub peer label missing v2 badge: {hub_peer_label}"
        );

        // 6. Hub status summary displays local protocol v2 in both linked and unlinked states.
        let linked_summary = format_hub_status_summary(&json!({
            "linked": true,
            "hub_base_url": "https://imehub.socie.link",
            "device_id_hex": "018f0000-1111-7222-8333-444455556666",
            "online_peers": 1
        }));
        assert!(linked_summary.contains("协议 v2"));
        let unlinked_summary = format_hub_status_summary(&json!({
            "linked": false,
            "hub_base_url": "https://imehub.socie.link",
            "device_id_hex": ""
        }));
        assert!(unlinked_summary.contains("协议 v2"));

        // 7. Hub/Relay error mapping covers 426 mismatch, 426 proxy, 429/4008, 503/4009, and v1 creds,
        //    and MUST NOT false-match port numbers or arbitrary IDs (P2-2).
        assert!(format_hub_ui_error_message("hub HTTP 426 (protocol_version_mismatch): require v2").contains("426"));
        assert!(format_hub_ui_error_message("ws closed 4004").contains("协议版本不兼容"));
        assert!(format_hub_ui_error_message("closed (4004): mismatch").contains("协议版本不兼容"));
        assert!(format_hub_ui_error_message("hub HTTP 426 (upgrade_required): proxy").contains("代理"));
        assert!(format_hub_ui_error_message("hub HTTP 429 (daily_quota_exceeded): limit").contains("配额"));
        assert!(format_hub_ui_error_message("ws closed 4008").contains("4008"));
        assert!(format_hub_ui_error_message("hub HTTP 503 (monthly_fuse_tripped): fuse").contains("熔断"));
        assert!(format_hub_ui_error_message("ws closed 4009").contains("4009"));
        assert!(format_hub_ui_error_message("unsupported credentials version 1").contains("重新扫码配对"));

        for raw_non_status in [
            "dial tcp 198.51.100.1:4004: i/o timeout",
            "proxy connect failed on port :4008",
            "request id=4009 connection reset by peer",
            "bind local socket port 42600 refused",
        ] {
            assert_eq!(
                format_hub_ui_error_message(raw_non_status),
                raw_non_status,
                "port/id string must not false-match status codes: {raw_non_status}"
            );
        }

        // 8. Minimum Chinese rendering font size invariant (>= 9px at every standard Windows DPI).
        for dpi in [96_u32, 120, 144, 192] {
            assert!(scale(14, dpi).max(MIN_ZH_FONT_PX) >= 9);
            assert!(scale(13, dpi).max(MIN_ZH_FONT_PX) >= 9);
            assert!(scale(12, dpi).max(MIN_ZH_FONT_PX) >= 9);
        }
    }

    #[test]
    fn settings_window_shows_legacy_credentials_reset_button_and_dispatches_reset_on_confirm() {
        use std::sync::atomic::AtomicBool;
        let _window_guard = lock_settings_window_test();
        crate::dpi_util::enable_per_monitor_v2();
        let root = std::env::temp_dir().join(format!(
            "cnime-settings-legacy-reset-{}-{}",
            std::process::id(),
            SETTINGS_TEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        let store = InputConfigStore::open(root.join("input-config.json")).unwrap();
        let is_legacy = Arc::new(AtomicBool::new(true));
        let reset_called = Arc::new(AtomicBool::new(false));
        let is_legacy_cb = Arc::clone(&is_legacy);
        let reset_called_cb = Arc::clone(&reset_called);
        let service = Arc::new(SettingsService {
            config: Arc::new(Mutex::new(store)),
            actions: Some(Arc::new(move |action| match action {
                DataAction::P2pCredentialsStatus => {
                    if is_legacy_cb.load(Ordering::Acquire) {
                        Ok(r#"{"needs_repairing":true,"status":"legacy","message":"检测到旧版 v1 协同凭据，请清理后重配。"}"#.to_owned())
                    } else {
                        Ok(r#"{"needs_repairing":false,"status":"missing","message":""}"#.to_owned())
                    }
                }
                DataAction::ResetLegacyP2pCredentials => {
                    reset_called_cb.store(true, Ordering::Release);
                    is_legacy_cb.store(false, Ordering::Release);
                    Ok(r#"{"reset":true}"#.to_owned())
                }
                DataAction::PhoneLinkStatus => Ok("手机协同：已关闭".to_owned()),
                DataAction::TypingStatsSummary => Ok("今日 0 字".to_owned()),
                _ => Ok("{}".to_owned()),
            })),
            generation: "legacy-reset-test".into(),
            directory: root.clone(),
            on_change: None,
        });

        let hwnd = open_impl(Arc::clone(&service), false, false).expect("open hidden window");
        let _destroy_guard = DestroyWindowGuard(hwnd);
        let owner = unsafe { model(hwnd) }.expect("model");
        {
            let mut st = owner.borrow_mut();
            st.page = SettingsTab::SyncAndBackup.index();
            st.layout();
            let reset_btn = st
                .controls
                .iter()
                .find(|b| matches!(b.kind, BindingKind::Action(30)))
                .expect("Action(30) reset legacy credentials button must appear when legacy v1 detected")
                .clone();

            // Unconfirmed click MUST NOT reset.
            command_with_input(
                &mut st,
                reset_btn.clone(),
                BN_CLICKED as u16,
                &CommandInput {
                    confirmed: false,
                    ..CommandInput::default()
                },
            )
            .unwrap();
            assert!(!reset_called.load(Ordering::Acquire));

            // Confirmed click MUST dispatch ResetLegacyP2pCredentials and hide Action(30) after reflow.
            command_with_input(
                &mut st,
                reset_btn,
                BN_CLICKED as u16,
                &CommandInput {
                    confirmed: true,
                    ..CommandInput::default()
                },
            )
            .unwrap();
            assert!(reset_called.load(Ordering::Acquire));
            assert!(
                !st.controls
                    .iter()
                    .any(|b| matches!(b.kind, BindingKind::Action(30))),
                "Action(30) must disappear after legacy credentials are cleared"
            );
        }

        drop(_destroy_guard);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn hub_status_summary_and_manual_sync_feedback_display_dir_metadata() {
        assert_eq!(format_hub_sync_time_at(0, 1_700_000_000), "尚未同步");
        assert_eq!(format_hub_sync_time_at(1_700_000_000, 1_700_000_003), "刚刚");
        assert_eq!(
            format_hub_sync_time_at(1_700_000_000, 1_700_000_025),
            "25 秒前"
        );
        assert_eq!(
            format_hub_sync_time_at(1_700_000_000, 1_700_000_180),
            "3 分钟前"
        );
        assert_eq!(
            format_hub_sync_time_at(1_700_000_000, 1_700_007_200),
            "2 小时前"
        );

        let synced = format_hub_status_summary(&json!({
            "linked": true,
            "hub_base_url": "https://imehub.socie.link",
            "device_id_hex": "018f0000-1111-7222-8333-444455556666",
            "dir_seq": 7,
            "last_dir_sync_unix": 0,
            "trusted_cloud_peers": 3,
            "online_peers": 2,
            "dir_sync_in_flight": false
        }));
        assert!(synced.contains("dir_seq=7"), "missing dir_seq: {synced}");
        assert!(synced.contains("最近同步：尚未同步"), "missing sync time: {synced}");
        assert!(
            synced.contains("已信任云端设备 3 台"),
            "missing trusted cloud peers: {synced}"
        );
        assert!(synced.contains("在线 2 台"), "missing online peers: {synced}");

        let in_flight = format_hub_status_summary(&json!({
            "linked": true,
            "hub_base_url": "https://imehub.socie.link",
            "device_id_hex": "018f0000-1111-7222-8333-444455556666",
            "dir_seq": 8,
            "trusted_cloud_peers": 4,
            "dir_sync_in_flight": true
        }));
        assert!(
            in_flight.contains("最近同步：同步中…"),
            "missing in-flight sync marker: {in_flight}"
        );

        assert!(
            format_hub_manual_sync_trigger_feedback(&json!({"status": "triggered", "prev_sync_seq": 2}))
                .contains("已发起")
        );
        assert!(
            format_hub_manual_sync_trigger_feedback(&json!({"status": "in_progress", "prev_sync_seq": 2}))
                .contains("正在同步")
        );
        assert!(
            format_hub_manual_sync_trigger_feedback(&json!({"status": "cooldown", "retry_after_secs": 11}))
                .contains("11 秒")
        );
        assert!(
            format_hub_manual_sync_trigger_feedback(&json!({"status": "not_linked"}))
                .contains("尚未绑定")
        );
        assert!(
            format_hub_manual_sync_trigger_feedback(&json!({"status": "not_running"}))
                .contains("未启动")
        );

        assert_eq!(
            desired_hub_poll_interval_ms_for_sync(false, false, true),
            Some(HUB_LINK_POLL_INTERVAL_MS),
            "in-flight directory sync or active cooldown must poll every 1000ms"
        );
        assert_eq!(
            desired_hub_poll_interval_ms_for_sync(false, false, false),
            Some(HUB_STATUS_POLL_INTERVAL_MS)
        );
        assert_eq!(
            desired_hub_poll_interval_ms_for_sync(true, false, true),
            None
        );
    }
}
