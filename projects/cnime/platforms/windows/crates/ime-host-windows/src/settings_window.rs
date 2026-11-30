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
    DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED, SetScrollInfo,
};
mod rendering {
    include!("settings_rendering.rs");
}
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
const TABS: [&str; 7] = [
    "常规",
    "外观与候选",
    "工具条",
    "词库与短语",
    "学习与记录",
    "备份恢复",
    "关于",
];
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
}
pub(crate) type ActionHandler = dyn Fn(DataAction) -> io::Result<String> + Send + Sync;
pub(crate) struct SettingsService {
    pub config: Arc<Mutex<InputConfigStore>>,
    pub actions: Option<Arc<ActionHandler>>,
    pub generation: String,
    pub directory: PathBuf,
}
impl SettingsService {
    fn snapshot(&self) -> Configuration {
        self.config
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .document()
    }
    fn save(&self, value: Configuration) -> io::Result<()> {
        let mut store = self
            .config
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if value.revision != store.document().revision {
            return Err(io::Error::other(
                "设置已由其他操作更新，请重试；尚未覆盖任何内容。",
            ));
        }
        store.replace_document(value)
    }
    fn import(&self, value: Configuration) -> io::Result<()> {
        self.config
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace_document(value)
    }
    fn change(&self, key: &str, value: Value) -> io::Result<()> {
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
        store.replace_document(candidate)
    }
}

#[derive(Clone)]
enum BindingKind {
    Toggle(&'static str),
    Choice(&'static str, Vec<(String, Value)>),
    Radio(bool),
    Tab(usize),
    Action(u16),
    Text,
    List,
    /// A custom speed-panel colour (docs/122): dark toolbar or not, and the slot in
    /// `SPEED_SWATCHES` order.
    Color(bool, usize),
}
#[derive(Clone)]
struct Binding {
    hwnd: HWND,
    id: u16,
    label: String,
    kind: BindingKind,
    area: RECT,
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
    labels: Vec<(String, RECT, i32, bool)>,
    brush: Rc<FieldBrush>,
    dark: bool,
    advanced: bool,
    dpi: u32,
    width: i32,
    height: i32,
    footer: String,
    scroll_x: i32,
    scroll_y: i32,
}
impl From<&Model> for PaintSnapshot {
    fn from(s: &Model) -> Self {
        Self {
            config: s.config.clone(),
            page: s.page,
            controls: s.controls.clone(),
            labels: s.labels.clone(),
            brush: Rc::clone(&s.brush),
            dark: s.dark,
            advanced: s.advanced,
            dpi: s.dpi,
            width: s.width,
            height: s.height,
            footer: s.footer.clone(),
            scroll_x: s.scroll_x,
            scroll_y: s.scroll_y,
        }
    }
}
impl PaintSnapshot {
    fn bg(&self) -> COLORREF {
        if self.dark {
            rgb(38, 38, 38)
        } else {
            rgb(255, 255, 255)
        }
    }
    fn text(&self) -> COLORREF {
        if self.dark {
            rgb(242, 239, 234)
        } else {
            rgb(40, 40, 39)
        }
    }
    fn muted(&self) -> COLORREF {
        if self.dark {
            rgb(173, 171, 166)
        } else {
            rgb(122, 120, 115)
        }
    }
    fn border(&self) -> COLORREF {
        if self.dark {
            rgb(71, 71, 69)
        } else {
            rgb(223, 220, 216)
        }
    }
    fn field(&self) -> COLORREF {
        if self.dark {
            rgb(48, 48, 47)
        } else {
            rgb(249, 248, 246)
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
    labels: Vec<(String, RECT, i32, bool)>,
    font: HFONT,
    font_dpi: u32,
    layout_revision: u64,
    brush: Rc<FieldBrush>,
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
    let mut light = 0_u32;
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
impl Model {
    fn publish_scene(&self) {
        *self.scene.borrow_mut() = Some(Rc::new(PaintSnapshot::from(self)));
    }
    fn field(&self) -> COLORREF {
        if self.dark {
            rgb(48, 48, 47)
        } else {
            rgb(249, 248, 246)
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
    fn label(&mut self, text: &str, area: RECT, size: i32, bold: bool) {
        self.labels.push((text.into(), area, size, bold));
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
        let caption = match &kind {
            BindingKind::Toggle(key) => format!(
                "{label}：{}",
                if self.value(key).as_bool().unwrap_or(false) {
                    "启用"
                } else {
                    "关闭"
                }
            ),
            BindingKind::Choice(key, values) => format!(
                "{label}：{}",
                values
                    .iter()
                    .find(|(_, v)| *v == self.value(key))
                    .map_or("", |(label, _)| label.as_str())
            ),
            BindingKind::Radio(value) => format!(
                "{label}：{}",
                if self.config.traditional == *value {
                    "已选"
                } else {
                    "未选"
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
                    scale(area.top - self.scroll_y, self.dpi),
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
                    scale(area.top - self.scroll_y, self.dpi),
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
        });
        hwnd
    }
    fn button(&mut self, label: &str, area: RECT, kind: BindingKind) -> HWND {
        self.child(label, w!("BUTTON"), BS_OWNERDRAW as u32, area, kind)
    }
    fn row(
        &mut self,
        label: &str,
        key: &'static str,
        x: i32,
        y: i32,
        width: i32,
        options: Option<Vec<(&str, Value)>>,
    ) {
        let label_width = if self.page == 0 && x > self.width / 2 {
            150
        } else if width < 430 {
            170
        } else {
            190
        };
        self.label(label, rect(x, y, x + label_width - 8, y + 36), 16, false);
        let area = rect(x + label_width, y, x + width, y + 36);
        if let Some(options) = options {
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
        } else {
            self.button(label, area, BindingKind::Toggle(key));
        }
    }
    fn action(&mut self, text: &str, x: i32, y: i32, width: i32, id: u16) {
        self.button(
            text,
            rect(x, y, x + width, y + if id == 1 { 46 } else { 36 }),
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
        match self.page {
            1 => 660.max(608 + 48 * custom),
            // Five toolbar items take three rows (docs/123).
            2 => 784,
            _ => 660,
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
        self.labels.clear();
        let mut client = RECT::default();
        let _ = unsafe { GetClientRect(self.hwnd, &raw mut client) };
        self.dpi = unsafe { GetDpiForWindow(self.hwnd) }.max(96);
        for _ in 0..3 {
            let _ = unsafe { GetClientRect(self.hwnd, &raw mut client) };
            self.visible_width = client.right * 96 / self.dpi as i32;
            self.visible_height = client.bottom * 96 / self.dpi as i32;
            self.width = self.visible_width.max(900);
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
        let changed_theme =
            self.layout_revision == 1 || self.dark != dark || self.brush.0.is_invalid();
        self.dark = dark;
        let old_font = if self.font_dpi != self.dpi {
            self.font
        } else {
            HFONT::default()
        };
        unsafe {
            if changed_theme {
                self.brush = Rc::new(FieldBrush(CreateSolidBrush(self.field())));
            }
            if self.font.is_invalid() || self.font_dpi != self.dpi {
                self.font_dpi = self.dpi;
                self.font = CreateFontW(
                    -scale(15, self.dpi),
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
        let w = self.width;
        let h = self.height;
        let left = 30;
        let right = w / 2 + 26;
        let col = w / 2 - 58;
        for (index, tab) in TABS.iter().enumerate() {
            let x = 12 + index as i32 * (w - 24) / 7;
            self.button(
                tab,
                rect(x, 4, x + (w - 24) / 7, 48),
                BindingKind::Tab(index),
            );
        }
        self.label(TABS[self.page], rect(left, 68, w - 30, 101), 26, true);
        let subtitle = match self.page {
            0 => "常用输入偏好",
            1 => "字号与候选外观在下一次输入时应用",
            2 => "设置悬浮工具条的显示与位置",
            3 => "管理你自己的词语和输入缩写",
            4 => "个性化学习和使用记录分别控制",
            5 => "备份设置和自定义短语，随时恢复",
            _ => "本机输入服务与配置状态",
        };
        self.label(subtitle, rect(left, 107, w - 30, 130), 13, false);
        match self.page {
            0 => {
                self.label("输入方式", rect(left, 169, left + col, 198), 18, true);
                self.label("常用按键", rect(right, 169, w - 30, 198), 18, true);
                self.label("输出文字", rect(left, 211, left + 155, 246), 16, false);
                self.button(
                    "简体中文",
                    rect(left + 170, 211, left + 285, 247),
                    BindingKind::Radio(false),
                );
                self.button(
                    "繁體中文",
                    rect(left + 286, 211, left + col, 247),
                    BindingKind::Radio(true),
                );
                self.row(
                    "默认输入模式",
                    "chinese_mode",
                    left,
                    259,
                    col,
                    Some(vec![("中文", json!(true)), ("英文", json!(false))]),
                );
                self.row(
                    "按应用记忆中英文",
                    "preferences.general.remember_app_mode",
                    left,
                    307,
                    col,
                    None,
                );
                self.row("中文标点", "full_width_punctuation", left, 355, col, None);
                self.row(
                    "Shift 切换",
                    "shift_choice",
                    right,
                    211,
                    col,
                    Some(Self::choices(&[
                        ("左右 Shift", 0),
                        ("左 Shift", 1),
                        ("右 Shift", 2),
                        ("关闭", 3),
                    ])),
                );
                self.row(
                    "翻页方式",
                    "preferences.general.page_keys",
                    right,
                    259,
                    col,
                    Some(Self::choices(&[
                        ("- / = 和 PageUp / PageDown", 0),
                        ("PageUp / PageDown", 1),
                        ("- / =（含 +）", 2),
                    ])),
                );
                self.row(
                    "输入中按 Shift",
                    "preferences.general.shift_raw",
                    right,
                    307,
                    col,
                    Some(vec![
                        ("原样提交拼音", json!(true)),
                        ("提交当前候选", json!(false)),
                    ]),
                );
                self.action(
                    if self.advanced {
                        "收起高级输入选项"
                    } else {
                        "高级输入选项：纠错、模糊音、增强语言模型"
                    },
                    left,
                    429,
                    w - 60,
                    1,
                );
                if self.advanced {
                    self.row(
                        "错拼纠正",
                        "preferences.general.correction",
                        left,
                        479,
                        col,
                        None,
                    );
                    self.row(
                        "模糊声母",
                        "preferences.general.fuzzy_initials",
                        right,
                        479,
                        col,
                        None,
                    );
                    self.row(
                        "模糊韵母",
                        "preferences.general.fuzzy_finals",
                        right,
                        527,
                        col,
                        None,
                    );
                    self.row(
                        "增强语言模型",
                        "preferences.general.enhanced_model",
                        left,
                        527,
                        col,
                        None,
                    );
                    self.label(
                        "增强语言模型：整句候选更准确，打字会稍慢，可随时关闭。",
                        rect(left + 16, 579, w - 30, 607),
                        14,
                        false,
                    );
                } else {
                    self.label("输出预览", rect(left + 16, 510, w - 30, 540), 17, true);
                    self.label(
                        "简体：输入更从容",
                        rect(left + 76, 552, w / 2 - 10, 590),
                        18,
                        false,
                    );
                    self.label(
                        "繁体：輸入更從容",
                        rect(right + 24, 552, w - 40, 590),
                        18,
                        false,
                    );
                }
            }
            1 => {
                self.row(
                    "主题",
                    "preferences.appearance.theme",
                    left,
                    163,
                    col,
                    Some(Self::choices(&[("跟随系统", 0), ("浅色", 1), ("深色", 2)])),
                );
                // One skin for the candidate window and the toolbar (docs/154).
                self.row(
                    "皮肤",
                    SKIN_KEY,
                    right,
                    163,
                    col,
                    Some(
                        SKIN_NAMES
                            .iter()
                            .zip(0_u8..)
                            .map(|(name, skin)| (*name, json!(skin)))
                            .collect(),
                    ),
                );
                self.row(
                    "字体",
                    "preferences.appearance.font",
                    left,
                    221,
                    col,
                    Some(vec![
                        ("微软雅黑", json!("Microsoft YaHei UI")),
                        ("微软正黑体", json!("Microsoft JhengHei UI")),
                        ("Segoe UI", json!("Segoe UI")),
                    ]),
                );
                self.row(
                    "候选字号",
                    "preferences.appearance.candidate_size",
                    right,
                    221,
                    col,
                    Some(Self::choices(&[
                        ("14", 14),
                        ("16", 16),
                        ("18", 18),
                        ("20", 20),
                        ("24", 24),
                        ("28", 28),
                        ("32", 32),
                    ])),
                );
                self.row(
                    "拼音字号",
                    "preferences.appearance.preedit_size",
                    left,
                    279,
                    col,
                    Some(Self::choices(&[
                        ("14", 14),
                        ("16", 16),
                        ("18", 18),
                        ("20", 20),
                        ("24", 24),
                        ("28", 28),
                        ("32", 32),
                    ])),
                );
                self.row(
                    "行距",
                    "preferences.appearance.row_height",
                    right,
                    279,
                    col,
                    Some(Self::choices(&[
                        ("紧凑", 32),
                        ("标准", 38),
                        ("宽松", 48),
                        ("大号", 60),
                    ])),
                );
                self.row(
                    "每页候选",
                    "preferences.appearance.page_size",
                    left,
                    337,
                    col,
                    Some(Self::choices(&[("5 个", 5), ("7 个", 7), ("9 个", 9)])),
                );
                self.row(
                    "显示模式",
                    "preferences.appearance.diagnostics",
                    right,
                    337,
                    col,
                    Some(vec![("日常", json!(false)), ("调试对照", json!(true))]),
                );
                self.row(
                    "候选注解",
                    "preferences.appearance.annotations",
                    right,
                    395,
                    col,
                    None,
                );
                self.label(
                    "日常模式隐藏分数和对照列；候选数量在下一段输入生效。",
                    rect(left, 395, left + col, 431),
                    14,
                    false,
                );
                // The toolbar speed panel, per toolbar theme (docs/122).
                self.label("测速读数板", rect(left, 452, left + 104, 481), 18, true);
                self.label(
                    "“跟随皮肤”用皮肤自己的颜色，“点阵”画最近一分钟的起伏；选“自定义”可以逐个改颜色。",
                    rect(left + 108, 452, w - 30, 481),
                    13,
                    false,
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
                self.row(
                    "浅色工具条",
                    "preferences.appearance.speed_light.style",
                    left,
                    492,
                    col,
                    Some(styles.clone()),
                );
                self.row(
                    "深色工具条",
                    "preferences.appearance.speed_dark.style",
                    right,
                    492,
                    col,
                    Some(styles),
                );
                let mut y = 540;
                for (dark, name, reset) in [(false, "浅色配色", 18), (true, "深色配色", 19)]
                {
                    let appearance = &self.config.preferences.appearance;
                    let panel = if dark {
                        &appearance.speed_dark
                    } else {
                        &appearance.speed_light
                    };
                    if panel.style != SPEED_STYLE_CUSTOM {
                        continue;
                    }
                    self.label(name, rect(left, y, left + 110, y + 36), 16, false);
                    for (slot, swatch) in SPEED_SWATCHES.iter().enumerate() {
                        let x = left + 120 + slot as i32 * 76;
                        self.button(
                            swatch,
                            rect(x, y, x + 70, y + 36),
                            BindingKind::Color(dark, slot),
                        );
                    }
                    self.action("恢复预设颜色", left + 652, y, 130, reset);
                    y += 48;
                }
            }
            2 => {
                self.row(
                    "显示工具条",
                    "preferences.toolbar.visible",
                    left,
                    172,
                    col,
                    None,
                );
                self.row(
                    "仅在输入法活动时显示",
                    "preferences.toolbar.auto_hide",
                    right,
                    172,
                    col,
                    None,
                );
                self.row(
                    "记住工具条位置",
                    "preferences.toolbar.remember_position",
                    left,
                    234,
                    col,
                    None,
                );
                self.row(
                    "收起工具条",
                    "preferences.toolbar.collapsed",
                    right,
                    234,
                    col,
                    None,
                );
                // Which items the toolbar shows, in toolbar order (docs/121, docs/123); the
                // toolbar menu writes the same keys.
                self.label("工具条上显示", rect(left, 290, left + col, 319), 18, true);
                for (index, (label, key)) in [
                    ("中/英图标", "preferences.toolbar.mode_icon"),
                    ("模式文字", "preferences.toolbar.mode_text"),
                    ("输入测速", "preferences.toolbar.speedometer"),
                    ("标点按钮", "preferences.toolbar.punctuation"),
                    ("齿轮按钮", "preferences.toolbar.settings_button"),
                ]
                .into_iter()
                .enumerate()
                {
                    let x = if index % 2 == 0 { left } else { right };
                    self.row(label, key, x, 330 + 62 * (index as i32 / 2), col, None);
                }
                self.label(
                    "隐藏齿轮后，在工具条上右键打开菜单。",
                    rect(right, 454, w - 30, 490),
                    14,
                    false,
                );
                let y = 516;
                self.label("输入测速", rect(left, y, left + 84, y + 29), 18, true);
                self.label(
                    "只记上屏字数和时长，不记文字；密码框不计。",
                    rect(left + 88, y, w - 30, y + 29),
                    13,
                    false,
                );
                let summary = match &self.service.actions {
                    Some(handler) => handler(DataAction::TypingStatsSummary)
                        .unwrap_or_else(|_| "暂时读不到测速记录".into()),
                    None => "预览模式无测速记录".into(),
                };
                self.label(&summary, rect(left, y + 36, w - 30, y + 64), 15, false);
                self.action("清空测速记录", left, y + 72, 210, 17);
                self.action("恢复默认位置", left, y + 140, 220, 2);
                self.label(
                    "工具条始终可以拖动；超出屏幕的位置会自动移回可见范围。",
                    rect(left + 236, y + 140, w - 30, y + 176),
                    14,
                    false,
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
            3 => {
                self.label("输入码（拼音或缩写）", rect(left, 148, 330, 171), 13, false);
                self.label("短语文字", rect(290, 148, w - 240, 171), 13, false);
                self.child(
                    "输入码",
                    w!("EDIT"),
                    ES_AUTOHSCROLL as u32,
                    rect(left + 8, 182, 262, 208),
                    BindingKind::Text,
                );
                self.child(
                    "短语文字",
                    w!("EDIT"),
                    ES_AUTOHSCROLL as u32,
                    rect(298, 182, w - 214, 208),
                    BindingKind::Text,
                );
                self.action("添加 / 保存", w - 186, 178, 156, 3);
                let list = self.child(
                    "",
                    w!("LISTBOX"),
                    (LBS_NOTIFY as u32) | WS_VSCROLL.0 | WS_BORDER.0,
                    rect(left, 236, w - 30, h - 153),
                    BindingKind::List,
                );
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
                self.action("删除所选", left, h - 132, 130, 4);
                self.action("导入短语", left + 146, h - 132, 130, 5);
                self.action("导出短语", left + 292, h - 132, 130, 6);
            }
            4 => {
                self.row(
                    "个性化学习",
                    "preferences.privacy.learning",
                    left,
                    167,
                    col,
                    None,
                );
                self.row(
                    "使用观察记录",
                    "preferences.privacy.observations",
                    right,
                    167,
                    col,
                    None,
                );
                self.label(
                    "学习影响个性化排序；观察记录用于复现输入问题，两者互不代替。",
                    rect(left, 222, w - 30, 258),
                    14,
                    false,
                );
                self.row(
                    "记录容量上限",
                    "preferences.privacy.observation_limit_mb",
                    left,
                    282,
                    col,
                    Some(Self::choices(&[
                        ("25 MB", 25),
                        ("50 MB", 50),
                        ("100 MB", 100),
                        ("200 MB", 200),
                    ])),
                );
                let bytes =
                    std::fs::metadata(self.service.directory.join("daily-use-observations.dpapi"))
                        .map_or(0, |m| m.len());
                self.label(
                    &format!(
                        "观察记录占用：{:.1} MB（达到上限后停止追加）",
                        bytes as f64 / 1048576.0
                    ),
                    rect(left, 337, w - 30, 375),
                    14,
                    false,
                );
                self.action("撤销上次学习", left, 411, 210, 16);
                self.action("清空学习记录", left + 230, 411, 210, 7);
                self.action("清空观察记录", left, 465, 210, 8);
                self.action("导出加密观察记录", left + 230, 465, 230, 9);
                self.label(
                    "撤销本次启动后的最近一次学习；清空学习会保留手动词条。数据只保存在本机。",
                    rect(left, 530, w - 30, 576),
                    14,
                    false,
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
            5 => {
                self.label("设置备份", rect(left, 163, w - 30, 193), 18, true);
                self.label(
                    "包含设置、应用模式记忆和自定义短语，不包含观察记录与学习历史。",
                    rect(left, 205, w - 30, 246),
                    14,
                    false,
                );
                self.action("导出配置", left, 272, 210, 10);
                self.action("导入配置", left + 235, 272, 210, 11);
                self.label("恢复默认", rect(left, 371, w - 30, 404), 18, true);
                self.label(
                    "重置偏好和应用模式记忆，保留自定义短语与学习数据。",
                    rect(left, 417, w - 30, 450),
                    14,
                    false,
                );
                self.action("恢复全部默认设置", left, 475, 250, 12);
            }
            _ => {
                self.label("当码农想要个输入法", rect(left, 171, w - 30, 207), 22, true);
                self.label(
                    "本地中文拼音输入法 · 原生 Windows 设置",
                    rect(left, 218, w - 30, 253),
                    15,
                    false,
                );
                self.label(
                    &format!(
                        "版本：{}",
                        self.service.generation.chars().take(16).collect::<String>()
                    ),
                    rect(left, 285, w - 30, 317),
                    15,
                    false,
                );
                self.label(
                    if self.service.actions.is_some() {
                        "输入服务：正在运行"
                    } else {
                        "独立设置预览（使用隔离配置）"
                    },
                    rect(left, 330, w - 30, 363),
                    15,
                    false,
                );
                self.action("打开配置目录", left, 411, 210, 13);
                self.action("导出诊断摘要", left + 235, 411, 210, 14);
                self.label(
                    "诊断摘要包含版本与设置状态，不包含短语文字或实际输入内容。",
                    rect(left, 472, w - 30, 518),
                    14,
                    false,
                );
            }
        }
        if matches!(self.page, 0 | 1 | 2 | 4) {
            self.action("恢复本页默认", w - 185, h - 53, 155, 15);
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
                BindingKind::Choice(key, values) => format!(
                    "{}：{}",
                    binding.label,
                    values
                        .iter()
                        .find(|(_, v)| *v == self.value(key))
                        .map_or("", |(label, _)| label.as_str())
                ),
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
        self.publish_scene();
        redraw.finish(self.controls.iter().map(|b| b.hwnd));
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
        for b in &self.controls {
            let r = b.area;
            let _ = unsafe {
                SetWindowPos(
                    b.hwnd,
                    None,
                    scale(r.left - self.scroll_x, self.dpi),
                    scale(r.top - self.scroll_y, self.dpi),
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
    }
}

fn same_binding(old: &Binding, label: &str, kind: &BindingKind) -> bool {
    match (&old.kind, kind) {
        (BindingKind::Tab(a), BindingKind::Tab(b)) => a == b,
        (BindingKind::Action(a), BindingKind::Action(b)) => a == b,
        (BindingKind::Toggle(a), BindingKind::Toggle(b)) => a == b,
        (BindingKind::Choice(a, _), BindingKind::Choice(b, _)) => a == b,
        (BindingKind::Radio(a), BindingKind::Radio(b)) => a == b,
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
        if let Some(control) = state.controls.iter().find(|b| b.hwnd == focus) {
            let r = control.area;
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
        unsafe {
            let _ = ShowWindow(existing, SW_RESTORE);
            let _ = SetForegroundWindow(existing);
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
        labels: Vec::new(),
        font: HFONT::default(),
        font_dpi: 0,
        layout_revision: 0,
        brush: Rc::new(FieldBrush(unsafe { CreateSolidBrush(rgb(48, 48, 47)) })),
        scene: Rc::clone(&scene),
        dark: true,
        advanced: false,
        dpi: 96,
        width: 1000,
        height: 680,
        footer: "更改后自动保存".into(),
        quit,
        selected_phrase: None,
        attached: false,
        visible_width: 1000,
        visible_height: 680,
        scroll_x: 0,
        scroll_y: 0,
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
            1040,
            720,
            None,
            None,
            Some(HINSTANCE(instance.0)),
            Some(pointer.cast()),
        )
    };
    match result {
        Ok(hwnd) => {
            WINDOW.store(hwnd.0 as isize, Ordering::Release);
            let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
                let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
                let width = scale(1040, dpi).min(info.rcWork.right - info.rcWork.left - 24);
                let height = scale(720, dpi).min(info.rcWork.bottom - info.rcWork.top - 24);
                let _ = unsafe {
                    SetWindowPos(
                        hwnd,
                        None,
                        info.rcWork.left + (info.rcWork.right - info.rcWork.left - width) / 2,
                        info.rcWork.top + (info.rcWork.bottom - info.rcWork.top - height) / 2,
                        width,
                        height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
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
        return LRESULT(1);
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
            unsafe {
                SetTextColor(dc, state.text());
                SetBkColor(dc, state.field());
            }
            return LRESULT(state.brush.0.0 as isize);
        }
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
    // DefWindowProc itself can run nested paint/print/focus processing. Delegate
    // unhandled messages without ever borrowing the mutable controller.
    if !matches!(
        message,
        WM_CREATE
            | WM_SIZE
            | WM_GETMINMAXINFO
            | WM_MOUSEWHEEL
            | WM_VSCROLL
            | WM_HSCROLL
            | WM_DPICHANGED
            | WM_TIMER
            | WM_SETTINGCHANGE
            | WM_THEMECHANGED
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
        WM_GETMINMAXINFO => {
            let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
            info.ptMinTrackSize = POINT {
                x: scale(580, state.dpi),
                y: scale(400, state.dpi),
            };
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
        WM_DPICHANGED => {
            let r = unsafe { &*(lparam.0 as *const RECT) };
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            state.layout();
            LRESULT(0)
        }
        WM_TIMER => {
            let latest = state.service.snapshot();
            if latest.revision != state.config.revision {
                state.config = latest;
                if theme_dark(&state.config) != state.dark {
                    state.layout();
                } else {
                    state.refresh_values();
                }
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED => {
            state.layout();
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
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
    let f = unsafe {
        CreateFontW(
            -scale(size, dpi),
            0,
            0,
            0,
            if bold { 600 } else { 400 },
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
fn physical(r: RECT, dpi: u32) -> RECT {
    rect(
        scale(r.left, dpi),
        scale(r.top, dpi),
        scale(r.right, dpi),
        scale(r.bottom, dpi),
    )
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
        physical(rect(0, 0, state.width, 53), state.dpi),
        state.field(),
    );
    fill(
        dc,
        physical(rect(0, 53, state.width, 54), state.dpi),
        state.border(),
    );
    for edit in state
        .controls
        .iter()
        .filter(|c| matches!(c.kind, BindingKind::Text))
    {
        let r = edit.area;
        rounded(
            dc,
            physical(
                rect(r.left - 8, r.top - 4, r.right + 8, r.bottom + 4),
                state.dpi,
            ),
            scale(5, state.dpi),
            state.field(),
            state.border(),
        );
    }
    if state.page == 0 && !state.advanced {
        rounded(
            dc,
            physical(rect(30, 499, state.width - 30, 602), state.dpi),
            scale(6, state.dpi),
            state.field(),
            state.border(),
        );
        let instance = unsafe { GetModuleHandleW(None) }.ok();
        if let Some(instance) = instance {
            if let Ok(icon) = unsafe {
                LoadImageW(
                    Some(HINSTANCE(instance.0)),
                    PCWSTR(101 as *const u16),
                    IMAGE_ICON,
                    scale(32, state.dpi),
                    scale(32, state.dpi),
                    LR_DEFAULTCOLOR,
                )
            } {
                unsafe {
                    let _ = DrawIconEx(
                        dc,
                        scale(46, state.dpi),
                        scale(552, state.dpi),
                        HICON(icon.0),
                        scale(32, state.dpi),
                        scale(32, state.dpi),
                        0,
                        None,
                        DI_NORMAL,
                    );
                    let _ = DestroyIcon(HICON(icon.0));
                }
            }
        }
    }
    for (s, r, size, bold) in &state.labels {
        text(
            dc,
            s,
            physical(*r, state.dpi),
            if *size <= 13 {
                state.muted()
            } else {
                state.text()
            },
            *size,
            *bold,
            state.dpi,
        );
    }
    if state.page == 0 {
        fill(
            dc,
            physical(
                rect(state.width / 2, 174, state.width / 2 + 1, 402),
                state.dpi,
            ),
            state.border(),
        );
    }
    fill(
        dc,
        physical(
            rect(30, state.height - 66, state.width - 30, state.height - 65),
            state.dpi,
        ),
        state.border(),
    );
    text(
        dc,
        &state.footer,
        physical(
            rect(30, state.height - 55, state.width - 204, state.height - 18),
            state.dpi,
        ),
        state.muted(),
        13,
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
    let accent = rgb(239, 99, 60);
    let ink = if disabled {
        state.muted()
    } else {
        state.text()
    };
    let stroke = if focus {
        accent
    } else if hot {
        if state.dark {
            rgb(116, 116, 118)
        } else {
            rgb(173, 169, 164)
        }
    } else {
        state.border()
    };
    let surface = if pressed {
        if state.dark {
            rgb(43, 43, 44)
        } else {
            rgb(238, 235, 231)
        }
    } else if hot {
        if state.dark {
            rgb(58, 58, 59)
        } else {
            rgb(245, 243, 240)
        }
    } else {
        state.field()
    };
    fill(dc, r, state.bg());
    match &binding.kind {
        BindingKind::Tab(index) => {
            fill(dc, r, state.field());
            if hot || pressed {
                rounded(
                    dc,
                    rect(
                        r.left + scale(8, dpi),
                        r.top + scale(5, dpi),
                        r.right - scale(8, dpi),
                        r.bottom - scale(7, dpi),
                    ),
                    scale(6, dpi),
                    surface,
                    surface,
                );
            }
            text_aligned(
                dc,
                &binding.label,
                rect(r.left, r.top, r.right, r.bottom - scale(3, dpi)),
                if *index == state.page {
                    state.text()
                } else {
                    state.muted()
                },
                16,
                *index == state.page,
                dpi,
                DT_CENTER,
            );
            if *index == state.page {
                let width = scale(36, dpi);
                let center = (r.left + r.right) / 2;
                rounded(
                    dc,
                    rect(
                        center - width / 2,
                        r.bottom - scale(4, dpi),
                        center + width / 2,
                        r.bottom,
                    ),
                    scale(2, dpi),
                    accent,
                    accent,
                );
            }
            if focus {
                rendering::shape(
                    dc,
                    rect(
                        r.left + scale(8, dpi),
                        r.top + scale(4, dpi),
                        r.right - scale(8, dpi),
                        r.bottom - scale(6, dpi),
                    ),
                    scale(6, dpi),
                    None,
                    Some((accent, 1.0)),
                );
            }
        }
        BindingKind::Toggle(key) => {
            let on = state.value(key).as_bool().unwrap_or(false);
            let top = r.top + (r.bottom - r.top - scale(26, dpi)) / 2;
            let track = rect(
                r.left + scale(4, dpi),
                top,
                r.left + scale(52, dpi),
                top + scale(26, dpi),
            );
            let track_color = if disabled {
                state.border()
            } else if on {
                if pressed {
                    rgb(218, 80, 45)
                } else if hot {
                    rgb(250, 116, 78)
                } else {
                    accent
                }
            } else if hot {
                if state.dark {
                    rgb(91, 92, 94)
                } else {
                    rgb(207, 204, 200)
                }
            } else if state.dark {
                rgb(67, 69, 72)
            } else {
                rgb(222, 219, 215)
            };
            rounded(dc, track, scale(13, dpi), track_color, track_color);
            let center = if on {
                track.right - scale(13, dpi)
            } else {
                track.left + scale(13, dpi)
            };
            let radius = scale(if pressed { 9 } else { 10 }, dpi);
            let cy = top + scale(13, dpi);
            let thumb = rect(center - radius, cy - radius, center + radius, cy + radius);
            let shadow = rect(
                thumb.left,
                thumb.top + scale(1, dpi),
                thumb.right,
                thumb.bottom + scale(1, dpi),
            );
            let shade = if on {
                rgb(200, 74, 41)
            } else if state.dark {
                rgb(41, 42, 44)
            } else {
                rgb(191, 187, 182)
            };
            rounded(dc, shadow, radius, shade, shade);
            let white = if disabled {
                if state.dark {
                    rgb(168, 168, 170)
                } else {
                    rgb(245, 244, 243)
                }
            } else {
                rgb(255, 255, 255)
            };
            rounded(dc, thumb, radius, white, white);
            text(
                dc,
                if on { "启用" } else { "关闭" },
                rect(track.right + scale(12, dpi), r.top, r.right, r.bottom),
                ink,
                15,
                false,
                dpi,
            );
            if focus {
                let pad = scale(3, dpi);
                rendering::shape(
                    dc,
                    rect(
                        track.left - pad,
                        track.top - pad,
                        track.right + pad,
                        track.bottom + pad,
                    ),
                    scale(16, dpi),
                    None,
                    Some((accent, 1.0)),
                );
            }
        }
        BindingKind::Radio(value) => {
            let on = state.config.traditional == *value;
            let top = r.top + (r.bottom - r.top - scale(20, dpi)) / 2;
            let circle = rect(
                r.left + scale(3, dpi),
                top,
                r.left + scale(23, dpi),
                top + scale(20, dpi),
            );
            let color = if disabled {
                state.border()
            } else if on || hot {
                accent
            } else {
                state.muted()
            };
            rounded(dc, circle, scale(10, dpi), state.bg(), color);
            if on {
                rounded(
                    dc,
                    rect(
                        circle.left + scale(5, dpi),
                        top + scale(5, dpi),
                        circle.right - scale(5, dpi),
                        circle.bottom - scale(5, dpi),
                    ),
                    scale(5, dpi),
                    color,
                    color,
                );
            }
            text(
                dc,
                &binding.label,
                rect(circle.right + scale(9, dpi), r.top, r.right, r.bottom),
                ink,
                15,
                false,
                dpi,
            );
            if focus {
                rendering::shape(
                    dc,
                    rect(r.left + 1, r.top + 1, r.right - 1, r.bottom - 1),
                    scale(6, dpi),
                    None,
                    Some((accent, 1.0)),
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
            let chip = scale(16, dpi);
            let top = r.top + (r.bottom - r.top - chip) / 2;
            let left = r.left + scale(9, dpi);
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
                    left + chip + scale(6, dpi),
                    r.top,
                    r.right - scale(4, dpi),
                    r.bottom,
                ),
                ink,
                14,
                false,
                dpi,
            );
        }
        BindingKind::Choice(key, values) => {
            rounded(
                dc,
                rect(r.left + 1, r.top + 1, r.right - 1, r.bottom - 1),
                scale(6, dpi),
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
                    r.left + scale(12, dpi),
                    r.top,
                    r.right - scale(30, dpi),
                    r.bottom,
                ),
                ink,
                15,
                false,
                dpi,
            );
            draw_chevron(
                dc,
                rect(
                    r.right - scale(24, dpi),
                    r.top,
                    r.right - scale(8, dpi),
                    r.bottom,
                ),
                if disabled { state.muted() } else { ink },
                dpi,
            );
        }
        _ => {
            rounded(
                dc,
                rect(r.left + 1, r.top + 1, r.right - 1, r.bottom - 1),
                scale(6, dpi),
                surface,
                stroke,
            );
            text(
                dc,
                &binding.label,
                rect(
                    r.left + scale(12, dpi),
                    r.top + if pressed { 1 } else { 0 },
                    r.right - scale(8, dpi),
                    r.bottom,
                ),
                ink,
                15,
                false,
                dpi,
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
fn draw_chevron(dc: HDC, mut area: RECT, color: COLORREF, dpi: u32) {
    let font = unsafe {
        CreateFontW(
            -scale(12, dpi),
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
    let mut glyph = [0xe70d_u16];
    unsafe {
        let old = SelectObject(dc, HGDIOBJ(font.0));
        SetTextColor(dc, color);
        SetBkMode(dc, TRANSPARENT);
        DrawTextW(
            dc,
            &mut glyph,
            &mut area,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(font.0));
    }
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
    color: Option<[u8; 3]>,
}
fn popup_choice(
    hwnd: HWND,
    binding: &Binding,
    values: &[(String, Value)],
    current: Value,
) -> io::Result<Option<usize>> {
    let menu = unsafe { CreatePopupMenu() }.map_err(io::Error::other)?;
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
        BindingKind::Action(1 | 3 | 4 | 5 | 7 | 8 | 17 | 18 | 19)
    ) || matches!(&binding.kind, BindingKind::Choice(key, _) if speed_style_key(key).is_some());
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
        BindingKind::Toggle(key) if notification == BN_CLICKED as u16 => state
            .service
            .change(key, json!(!state.value(key).as_bool().unwrap_or(false)))?,
        BindingKind::Radio(value) if notification == BN_CLICKED as u16 => {
            state.service.change("traditional", json!(value))?
        }
        BindingKind::Choice(key, values) if notification == BN_CLICKED as u16 => {
            if let Some(index) = input.choice {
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
            let index = unsafe { SendMessageW(binding.hwnd, LB_GETCURSEL, None, None) }.0 as usize;
            if let Some(p) = state.config.preferences.phrases.get(index) {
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
            }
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
                    code: control_text(edits[0].hwnd).trim().to_lowercase(),
                    text: control_text(edits[1].hwnd).trim().into(),
                };
                let mut config = state.service.snapshot();
                if let Some(index) = state.selected_phrase {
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
                    config.preferences.phrases.remove(index);
                    state.service.save(config)?;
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
                    if !config.preferences.phrases.contains(&p) {
                        config.preferences.phrases.push(p);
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
        13 => {} // Opened outside the controller borrow by execute_command.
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
                match state.page {
                    0 => {
                        config.chinese_mode = true;
                        config.full_width_punctuation = true;
                        config.shift_toggle = true;
                        config.traditional = false;
                        config.preferences.general = defaults.general;
                    }
                    1 => config.preferences.appearance = defaults.appearance,
                    2 => config.preferences.toolbar = defaults.toolbar,
                    4 => config.preferences.privacy = defaults.privacy,
                    _ => {}
                }
                state.service.save(config)?;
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
