// Theme-adaptive, searchable dropdown popover for picking the candidate font.
// Included inside `settings_window.rs`.
use std::collections::HashMap;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
    VIRTUAL_KEY, VK_DOWN, VK_END, VK_HOME, VK_NEXT, VK_PRIOR, VK_RETURN, VK_UP,
};
use windows::Win32::UI::Shell::RemoveWindowSubclass;

const FONT_PICKER_CLASS: PCWSTR = w!("MaNongIme.FontPicker.v1");
const IDC_FONT_SEARCH: u16 = 3401;
const SEARCH_SUBCLASS_ID: usize = 3402;
const FONT_PICKER_MIN_W: i32 = 308;
const FONT_PICKER_MIN_H: i32 = 148;
const FONT_PICKER_MAX_H: i32 = 348;
const FONT_PICKER_SEARCH_H: i32 = 46;
const FONT_PICKER_HEADER_H: i32 = 24;
const FONT_PICKER_ROW_H: i32 = 34;
const FONT_PICKER_EMPTY_H: i32 = 64;
const FONT_PICKER_LIST_PAD_Y: i32 = 4;
const FONT_PICKER_GAP: i32 = 4;

#[derive(Clone, Copy)]
struct PickerPalette {
    bg: COLORREF,
    recessed: COLORREF,
    hover: COLORREF,
    text: COLORREF,
    secondary: COLORREF,
    muted: COLORREF,
    border: COLORREF,
    border_strong: COLORREF,
    accent: COLORREF,
    accent_soft: COLORREF,
    accent_text: COLORREF,
    scroll_thumb: COLORREF,
    scroll_thumb_hot: COLORREF,
}

impl PickerPalette {
    fn new(dark: bool) -> Self {
        if dark {
            Self {
                bg: rgb(35, 35, 33),
                recessed: rgb(44, 44, 41),
                hover: rgb(52, 52, 48),
                text: rgb(242, 239, 234),
                secondary: rgb(166, 164, 157),
                muted: rgb(138, 136, 130),
                border: rgb(56, 56, 52),
                border_strong: rgb(84, 84, 79),
                accent: rgb(220, 84, 46),
                accent_soft: rgb(56, 34, 28),
                accent_text: rgb(246, 152, 128),
                scroll_thumb: rgb(88, 88, 82),
                scroll_thumb_hot: rgb(122, 122, 114),
            }
        } else {
            Self {
                bg: rgb(255, 255, 255),
                recessed: rgb(240, 238, 233),
                hover: rgb(240, 238, 233),
                text: rgb(24, 24, 23),
                secondary: rgb(100, 98, 92),
                muted: rgb(134, 131, 124),
                border: rgb(227, 224, 216),
                border_strong: rgb(198, 194, 184),
                accent: rgb(209, 71, 34),
                accent_soft: rgb(252, 236, 231),
                accent_text: rgb(168, 53, 22),
                scroll_thumb: rgb(194, 190, 180),
                scroll_thumb_hot: rgb(154, 150, 140),
            }
        }
    }
}

#[derive(Clone, Copy)]
enum PickerRow {
    Header(&'static str, bool),
    Font(usize),
    Empty,
}

struct FontPickerState {
    entries: Vec<crate::system_fonts::FontChoice>,
    current_font: String,
    dark: bool,
    dpi: u32,
    palette: PickerPalette,
    width: i32,
    height: i32,
    search_h: i32,
    search_box: RECT,
    clear_rect: RECT,
    search_edit: HWND,
    search_brush: HBRUSH,
    ui_font: HFONT,
    ui_font_bold: HFONT,
    small_font: HFONT,
    small_font_bold: HFONT,
    icon_font: HFONT,
    preview_fonts: HashMap<String, Option<HFONT>>,
    query: String,
    rows: Vec<PickerRow>,
    row_tops: Vec<i32>,
    row_heights: Vec<i32>,
    content_height: i32,
    scroll_y: i32,
    selected_row: Option<usize>,
    hovered_row: Option<usize>,
    hover_clear: bool,
    hover_scrollbar: bool,
    dragging_thumb: bool,
    drag_grab_offset: i32,
    tracking_mouse: bool,
    search_focused: bool,
    activated: bool,
    closed: bool,
    chosen: Option<String>,
}

impl Drop for FontPickerState {
    fn drop(&mut self) {
        unsafe {
            for font in [
                self.ui_font,
                self.ui_font_bold,
                self.small_font,
                self.small_font_bold,
                self.icon_font,
            ] {
                if !font.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(font.0));
                }
            }
            for (_, maybe_font) in self.preview_fonts.drain() {
                if let Some(font) = maybe_font
                    && !font.is_invalid()
                {
                    let _ = DeleteObject(HGDIOBJ(font.0));
                }
            }
            if !self.search_brush.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.search_brush.0));
            }
        }
    }
}

impl FontPickerState {
    fn list_rect(&self) -> RECT {
        rect(1, self.search_h + 1, self.width - 1, self.height - 1)
    }

    fn viewport_height(&self) -> i32 {
        (self.height - 1 - (self.search_h + 1)).max(1)
    }

    fn max_scroll(&self) -> i32 {
        (self.content_height - self.viewport_height()).max(0)
    }

    fn scrollbar_track_rect(&self) -> Option<RECT> {
        if self.max_scroll() <= 0 {
            return None;
        }
        let list = self.list_rect();
        let track_w = scale(12, self.dpi);
        let pad_y = scale(4, self.dpi);
        Some(rect(
            list.right - track_w,
            list.top + pad_y,
            list.right,
            list.bottom - pad_y,
        ))
    }

    fn scrollbar_thumb_rect(&self) -> Option<RECT> {
        let max_scroll = self.max_scroll();
        let track = self.scrollbar_track_rect()?;
        let track_h = (track.bottom - track.top).max(1);
        let view_h = self.viewport_height();
        let min_thumb = scale(24, self.dpi).min(track_h);
        let thumb_h = ((view_h as i64 * track_h as i64) / self.content_height.max(1) as i64)
            as i32;
        let thumb_h = thumb_h.clamp(min_thumb, track_h);
        let travel = (track_h - thumb_h).max(0);
        let thumb_top = if travel == 0 || max_scroll == 0 {
            track.top
        } else {
            track.top + ((self.scroll_y as i64 * travel as i64) / max_scroll as i64) as i32
        };
        let thumb_w = scale(6, self.dpi);
        let thumb_right = track.right - scale(4, self.dpi);
        Some(rect(
            thumb_right - thumb_w,
            thumb_top,
            thumb_right,
            thumb_top + thumb_h,
        ))
    }

    fn rebuild_rows(&mut self, query: &str) {
        self.query = query.to_owned();
        let indices = crate::system_fonts::filter_font_entries(&self.entries, query);
        self.rows.clear();
        if query.trim().is_empty() {
            let recommended: Vec<usize> = indices
                .iter()
                .copied()
                .filter(|&idx| self.entries[idx].section == crate::system_fonts::FontSection::Recommended)
                .collect();
            let common: Vec<usize> = indices
                .iter()
                .copied()
                .filter(|&idx| self.entries[idx].section == crate::system_fonts::FontSection::Common)
                .collect();
            if !recommended.is_empty() {
                self.rows.push(PickerRow::Header("推荐字体", false));
                for idx in recommended {
                    self.rows.push(PickerRow::Font(idx));
                }
            }
            if !common.is_empty() {
                self.rows
                    .push(PickerRow::Header("更多字体", !self.rows.is_empty()));
                for idx in common {
                    self.rows.push(PickerRow::Font(idx));
                }
            }
            if self.rows.is_empty() {
                self.rows.push(PickerRow::Empty);
            }
        } else if indices.is_empty() {
            self.rows.push(PickerRow::Empty);
        } else {
            for idx in indices {
                self.rows.push(PickerRow::Font(idx));
            }
        }

        self.row_tops.clear();
        self.row_heights.clear();
        let mut y = scale(FONT_PICKER_LIST_PAD_Y, self.dpi);
        for row in &self.rows {
            let h = match row {
                PickerRow::Header(_, _) => scale(FONT_PICKER_HEADER_H, self.dpi),
                PickerRow::Font(_) => scale(FONT_PICKER_ROW_H, self.dpi),
                PickerRow::Empty => scale(FONT_PICKER_EMPTY_H, self.dpi),
            };
            self.row_tops.push(y);
            self.row_heights.push(h);
            y += h;
        }
        self.content_height = y + scale(FONT_PICKER_LIST_PAD_Y, self.dpi);
        self.scroll_y = 0;
        self.hovered_row = None;

        self.selected_row = self
            .rows
            .iter()
            .position(|row| {
                matches!(
                    row,
                    PickerRow::Font(idx)
                        if self.entries[*idx]
                            .canonical
                            .eq_ignore_ascii_case(&self.current_font)
                )
            })
            .or_else(|| {
                self.rows
                    .iter()
                    .position(|row| matches!(row, PickerRow::Font(_)))
            });
        if let Some(row_idx) = self.selected_row {
            self.ensure_row_visible(row_idx);
        }
    }

    fn ensure_row_visible(&mut self, row_idx: usize) {
        let Some(&top) = self.row_tops.get(row_idx) else {
            return;
        };
        let Some(&h) = self.row_heights.get(row_idx) else {
            return;
        };
        let bottom = top + h;
        let view_h = self.viewport_height();
        let pad = scale(FONT_PICKER_LIST_PAD_Y, self.dpi);
        if top - pad < self.scroll_y {
            self.scroll_y = (top - pad).max(0);
        } else if bottom + pad > self.scroll_y + view_h {
            self.scroll_y = (bottom + pad - view_h).clamp(0, self.max_scroll());
        }
    }

    fn row_at_point(&self, pt: POINT) -> Option<usize> {
        let list = self.list_rect();
        if pt.x < list.left || pt.x >= list.right || pt.y < list.top || pt.y >= list.bottom {
            return None;
        }
        if let Some(track) = self.scrollbar_track_rect()
            && pt.x >= track.left
        {
            return None;
        }
        let content_y = pt.y - list.top + self.scroll_y;
        for (idx, (&top, &h)) in self.row_tops.iter().zip(&self.row_heights).enumerate() {
            if content_y >= top && content_y < top + h {
                return Some(idx);
            }
        }
        None
    }

    fn move_selection(&mut self, delta: isize) -> bool {
        let font_rows: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(idx, row)| matches!(row, PickerRow::Font(_)).then_some(idx))
            .collect();
        if font_rows.is_empty() {
            return false;
        }
        let next_pos = match self
            .selected_row
            .and_then(|sel| font_rows.iter().position(|&r| r == sel))
        {
            Some(pos) => {
                let target = (pos as isize + delta).clamp(0, font_rows.len() as isize - 1);
                target as usize
            }
            None => 0,
        };
        let target_row = font_rows[next_pos];
        let changed = self.selected_row != Some(target_row);
        let had_hover = self.hovered_row.take().is_some();
        self.selected_row = Some(target_row);
        self.ensure_row_visible(target_row);
        changed || had_hover || self.max_scroll() > 0
    }

    fn jump_edge(&mut self, last: bool) -> bool {
        let target = if last {
            self.rows
                .iter()
                .rposition(|row| matches!(row, PickerRow::Font(_)))
        } else {
            self.rows
                .iter()
                .position(|row| matches!(row, PickerRow::Font(_)))
        };
        if let Some(row_idx) = target {
            let changed = self.selected_row != Some(row_idx);
            let had_hover = self.hovered_row.take().is_some();
            self.selected_row = Some(row_idx);
            self.ensure_row_visible(row_idx);
            return changed || had_hover || self.max_scroll() > 0;
        }
        false
    }

    fn preview_font_for(&mut self, canonical: &str) -> HFONT {
        let key = canonical.to_ascii_lowercase();
        if let Some(cached) = self.preview_fonts.get(&key) {
            return cached.unwrap_or(self.small_font);
        }
        let gdi_family = crate::system_fonts::resolve_gdi_face_name(canonical);
        let created = create_verified_gdi_font(&gdi_family, canonical, scale(12, self.dpi), 400);
        let result = created.unwrap_or(self.small_font);
        self.preview_fonts.insert(key, created);
        result
    }
}

fn create_picker_ui_font(height_px: i32, bold: bool) -> HFONT {
    unsafe {
        CreateFontW(
            -height_px.max(1),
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
    }
}

fn create_picker_icon_font(height_px: i32) -> HFONT {
    unsafe {
        CreateFontW(
            -height_px.max(1),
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
    }
}

fn create_verified_gdi_font(
    gdi_family: &str,
    canonical: &str,
    height_px: i32,
    weight: i32,
) -> Option<HFONT> {
    let mut wide_name: Vec<u16> = gdi_family.encode_utf16().take(31).collect();
    if wide_name.is_empty() {
        return None;
    }
    wide_name.push(0);
    let font = unsafe {
        CreateFontW(
            -height_px.max(1),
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
            PCWSTR(wide_name.as_ptr()),
        )
    };
    if font.is_invalid() {
        return None;
    }
    let matches = unsafe {
        let dc = GetDC(None);
        let old = SelectObject(dc, HGDIOBJ(font.0));
        let mut face_buf = [0_u16; 64];
        let len = GetTextFaceW(dc, Some(&mut face_buf));
        SelectObject(dc, old);
        let _ = ReleaseDC(None, dc);
        if len > 0 {
            let end = face_buf[..len as usize]
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(len as usize);
            let actual = String::from_utf16_lossy(&face_buf[..end]);
            crate::system_fonts::font_family_matches(canonical, &actual)
                || crate::system_fonts::font_family_matches(gdi_family, &actual)
        } else {
            false
        }
    };
    if matches {
        Some(font)
    } else {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(font.0));
        }
        None
    }
}

fn draw_glyph_with_font(dc: HDC, font: HFONT, glyph: u16, mut area: RECT, color: COLORREF) {
    let mut chars = [glyph];
    unsafe {
        let old = SelectObject(dc, HGDIOBJ(font.0));
        SetTextColor(dc, color);
        SetBkMode(dc, TRANSPARENT);
        DrawTextW(
            dc,
            &mut chars,
            &mut area,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        SelectObject(dc, old);
    }
}

fn draw_text_with_font(
    dc: HDC,
    font: HFONT,
    s: &str,
    mut area: RECT,
    color: COLORREF,
    align: DRAW_TEXT_FORMAT,
) {
    if s.is_empty() || area.right <= area.left || area.bottom <= area.top {
        return;
    }
    let mut wide_text: Vec<u16> = s.encode_utf16().collect();
    unsafe {
        let old = SelectObject(dc, HGDIOBJ(font.0));
        SetTextColor(dc, color);
        SetBkMode(dc, TRANSPARENT);
        DrawTextW(
            dc,
            &mut wide_text,
            &mut area,
            align | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        SelectObject(dc, old);
    }
}

fn initial_picker_height(
    entries: &[crate::system_fonts::FontChoice],
    dpi: u32,
) -> i32 {
    let has_rec = entries
        .iter()
        .any(|e| e.section == crate::system_fonts::FontSection::Recommended);
    let has_com = entries
        .iter()
        .any(|e| e.section == crate::system_fonts::FontSection::Common);
    let headers = i32::from(has_rec) + i32::from(has_com);
    let rows = entries.len() as i32;
    let body_h = headers * scale(FONT_PICKER_HEADER_H, dpi)
        + rows * scale(FONT_PICKER_ROW_H, dpi)
        + scale(FONT_PICKER_LIST_PAD_Y * 2, dpi);
    let total = scale(FONT_PICKER_SEARCH_H, dpi) + 1 + body_h + 2;
    total.clamp(scale(FONT_PICKER_MIN_H, dpi), scale(FONT_PICKER_MAX_H, dpi))
}

fn popup_font_picker(
    parent: HWND,
    anchor_hwnd: HWND,
    entries: &[crate::system_fonts::FontChoice],
    current_font: &str,
    dark: bool,
    _dpi: u32,
) -> io::Result<Option<String>> {
    let dpi = crate::dpi_util::window_dpi(anchor_hwnd);
    let instance = unsafe { GetModuleHandleW(None) }.map_err(io::Error::other)?;
    let mut existing = WNDCLASSW::default();
    if unsafe { GetClassInfoW(Some(HINSTANCE(instance.0)), FONT_PICKER_CLASS, &raw mut existing) }
        .is_err()
    {
        let class = WNDCLASSW {
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(font_picker_proc),
            hInstance: HINSTANCE(instance.0),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.map_err(io::Error::other)?,
            lpszClassName: FONT_PICKER_CLASS,
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&class);
        }
    }

    let mut anchor = RECT::default();
    unsafe {
        let _ = GetWindowRect(anchor_hwnd, &raw mut anchor);
    }
    let width = (anchor.right - anchor.left).max(scale(FONT_PICKER_MIN_W, dpi));
    let height = initial_picker_height(entries, dpi);
    let gap = scale(FONT_PICKER_GAP, dpi);
    let margin = scale(8, dpi);

    let monitor = unsafe { MonitorFromRect(&raw const anchor, MONITOR_DEFAULTTONEAREST) };
    let mut mon_info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let work = if unsafe { GetMonitorInfoW(monitor, &raw mut mon_info) }.as_bool() {
        mon_info.rcWork
    } else {
        RECT {
            left: 0,
            top: 0,
            right: anchor.right + width,
            bottom: anchor.bottom + height + 100,
        }
    };
    let space_below = work.bottom - margin - (anchor.bottom + gap);
    let space_above = (anchor.top - gap) - (work.top + margin);
    let raw_y = if space_below >= height || space_below >= space_above {
        anchor.bottom + gap
    } else {
        anchor.top - gap - height
    };
    let max_x = (work.right - margin - width).max(work.left + margin);
    let max_y = (work.bottom - margin - height).max(work.top + margin);
    let x = anchor.left.clamp(work.left + margin, max_x);
    let y = raw_y.clamp(work.top + margin, max_y);

    let palette = PickerPalette::new(dark);
    let search_h = scale(FONT_PICKER_SEARCH_H, dpi);
    let pad = scale(8, dpi);
    let search_box = rect(pad, pad, width - pad, search_h - pad);
    let clear_size = scale(20, dpi);
    let clear_x = search_box.right - scale(6, dpi) - clear_size;
    let clear_y = search_box.top + ((search_box.bottom - search_box.top) - clear_size) / 2;
    let clear_rect = rect(clear_x, clear_y, clear_x + clear_size, clear_y + clear_size);

    let mut state = FontPickerState {
        entries: entries.to_vec(),
        current_font: current_font.trim().to_owned(),
        dark,
        dpi,
        palette,
        width,
        height,
        search_h,
        search_box,
        clear_rect,
        search_edit: HWND::default(),
        search_brush: unsafe { CreateSolidBrush(palette.recessed) },
        ui_font: create_picker_ui_font(scale(13, dpi), false),
        ui_font_bold: create_picker_ui_font(scale(13, dpi), true),
        small_font: create_picker_ui_font(scale(12, dpi), false),
        small_font_bold: create_picker_ui_font(scale(11, dpi), true),
        icon_font: create_picker_icon_font(scale(13, dpi)),
        preview_fonts: HashMap::new(),
        query: String::new(),
        rows: Vec::new(),
        row_tops: Vec::new(),
        row_heights: Vec::new(),
        content_height: 0,
        scroll_y: 0,
        selected_row: None,
        hovered_row: None,
        hover_clear: false,
        hover_scrollbar: false,
        dragging_thumb: false,
        drag_grab_offset: 0,
        tracking_mouse: false,
        search_focused: true,
        activated: false,
        closed: false,
        chosen: None,
    };
    state.rebuild_rows("");

    let shared = Rc::new(RefCell::new(state));
    let ptr_raw = Rc::into_raw(Rc::clone(&shared));

    let popup = match unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            FONT_PICKER_CLASS,
            w!("选择字体"),
            WS_POPUP | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
            x,
            y,
            width,
            height,
            Some(parent),
            None,
            Some(HINSTANCE(instance.0)),
            Some(ptr_raw.cast()),
        )
    } {
        Ok(hwnd) => hwnd,
        Err(err) => {
            unsafe {
                drop(Rc::from_raw(ptr_raw));
            }
            return Err(io::Error::other(err.to_string()));
        }
    };

    unsafe {
        let _ = ShowWindow(popup, SW_SHOW);
        let search_edit = shared.borrow().search_edit;
        if !search_edit.is_invalid() {
            let _ = SetFocus(Some(search_edit));
        }
    }

    let mut msg = MSG::default();
    loop {
        if shared.borrow().closed
            || !unsafe { IsWindow(Some(popup)) }.as_bool()
            || !unsafe { IsWindow(Some(parent)) }.as_bool()
        {
            break;
        }
        let ok = unsafe { GetMessageW(&raw mut msg, None, 0, 0) };
        if ok.0 <= 0 {
            if ok.0 == 0 {
                unsafe { PostQuitMessage(msg.wParam.0 as i32) };
            }
            break;
        }
        let is_outside_click = matches!(
            msg.message,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_NCLBUTTONDOWN | WM_NCRBUTTONDOWN
        ) && msg.hwnd != popup
            && !unsafe { IsChild(popup, msg.hwnd) }.as_bool();
        if is_outside_click {
            shared.borrow_mut().closed = true;
            // Swallow the dismissing click so clicking the anchor button closes cleanly instead of
            // immediately re-opening the font picker.
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    if unsafe { IsWindow(Some(popup)) }.as_bool() {
        unsafe {
            let _ = DestroyWindow(popup);
        }
    }
    let chosen = shared.borrow().chosen.clone();
    Ok(chosen)
}

unsafe fn font_picker_state(hwnd: HWND) -> Option<Rc<RefCell<FontPickerState>>> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<FontPickerState>;
    if ptr.is_null() {
        None
    } else {
        unsafe {
            Rc::increment_strong_count(ptr);
            Some(Rc::from_raw(ptr))
        }
    }
}

unsafe extern "system" fn font_picker_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        font_picker_proc_inner(hwnd, message, wparam, lparam)
    }))
    .unwrap_or(LRESULT(0))
}

unsafe fn font_picker_proc_inner(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        return LRESULT(1);
    }
    if message == WM_NCDESTROY {
        let ptr =
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *const RefCell<FontPickerState>;
        if !ptr.is_null() {
            unsafe {
                drop(Rc::from_raw(ptr));
            }
        }
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }

    let Some(shared) = (unsafe { font_picker_state(hwnd) }) else {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    };

    match message {
        WM_CREATE => {
            let (dark, palette, dpi, search_box, ui_font) = {
                let s = shared.borrow();
                (s.dark, s.palette, s.dpi, s.search_box, s.ui_font)
            };
            unsafe {
                let dark_val = BOOL::from(dark);
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_USE_IMMERSIVE_DARK_MODE,
                    (&raw const dark_val).cast(),
                    size_of::<BOOL>() as u32,
                );
                let corner = DWMWCP_ROUND;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    (&raw const corner).cast(),
                    size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
                );
                let border_color = palette.border_strong.0;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_BORDER_COLOR,
                    (&raw const border_color).cast(),
                    size_of::<u32>() as u32,
                );
            }
            let edit_h = scale(18, dpi);
            let edit_left = search_box.left + scale(28, dpi);
            let edit_right = search_box.right - scale(48, dpi);
            let edit_top = search_box.top + ((search_box.bottom - search_box.top) - edit_h) / 2;
            let search_edit = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("EDIT"),
                    w!(""),
                    WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32),
                    edit_left,
                    edit_top,
                    (edit_right - edit_left).max(40),
                    edit_h,
                    Some(hwnd),
                    Some(HMENU(IDC_FONT_SEARCH as usize as *mut _)),
                    None,
                    None,
                )
            }
            .unwrap_or_default();
            if !search_edit.is_invalid() {
                unsafe {
                    SendMessageW(
                        search_edit,
                        WM_SETFONT,
                        Some(WPARAM(ui_font.0 as usize)),
                        Some(LPARAM(0)),
                    );
                    let _ = windows::Win32::UI::Shell::SetWindowSubclass(
                        search_edit,
                        Some(search_edit_proc),
                        SEARCH_SUBCLASS_ID,
                        hwnd.0 as usize,
                    );
                }
            }
            shared.borrow_mut().search_edit = search_edit;
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_CTLCOLOREDIT => {
            let s = shared.borrow();
            let dc = HDC(wparam.0 as *mut _);
            unsafe {
                SetTextColor(dc, s.palette.text);
                SetBkColor(dc, s.palette.recessed);
            }
            LRESULT(s.search_brush.0 as isize)
        }
        WM_ACTIVATE => {
            let mode = (wparam.0 & 0xffff) as u32;
            let mut s = shared.borrow_mut();
            if mode == WA_INACTIVE {
                let next = HWND(lparam.0 as *mut _);
                let inside = next == hwnd || unsafe { IsChild(hwnd, next) }.as_bool();
                if s.activated && !inside {
                    s.closed = true;
                }
            } else {
                s.activated = true;
            }
            LRESULT(0)
        }
        WM_CANCELMODE | WM_CLOSE | WM_DPICHANGED => {
            shared.borrow_mut().closed = true;
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xffff) as u16;
            let notif = (wparam.0 >> 16) as u16;
            if id == IDC_FONT_SEARCH {
                if notif == EN_CHANGE as u16 {
                    let edit = shared.borrow().search_edit;
                    let text = control_text(edit);
                    let was_empty = shared.borrow().query.is_empty();
                    {
                        let mut s = shared.borrow_mut();
                        s.rebuild_rows(&text);
                    }
                    unsafe {
                        if was_empty != text.is_empty() {
                            let _ = InvalidateRect(Some(edit), None, true);
                        }
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                } else if notif == EN_SETFOCUS as u16 || notif == EN_KILLFOCUS as u16 {
                    shared.borrow_mut().search_focused = notif == EN_SETFOCUS as u16;
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = VIRTUAL_KEY(wparam.0 as u16);
            let mut dirty = false;
            {
                let mut s = shared.borrow_mut();
                match vk {
                    VK_ESCAPE => {
                        s.closed = true;
                    }
                    VK_RETURN => {
                        if let Some(row_idx) = s.selected_row
                            && let Some(PickerRow::Font(entry_idx)) = s.rows.get(row_idx).copied()
                        {
                            s.chosen = Some(s.entries[entry_idx].canonical.clone());
                            s.closed = true;
                        }
                    }
                    VK_DOWN => dirty = s.move_selection(1),
                    VK_UP => dirty = s.move_selection(-1),
                    VK_NEXT => dirty = s.move_selection(6),
                    VK_PRIOR => dirty = s.move_selection(-6),
                    VK_HOME => dirty = s.jump_edge(false),
                    VK_END => dirty = s.jump_edge(true),
                    _ => {}
                }
            }
            if dirty {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as u16) as i16 as i32;
            let mut s = shared.borrow_mut();
            let step = scale(FONT_PICKER_ROW_H, s.dpi) * 3;
            let offset = -(delta * step) / 120;
            let max_s = s.max_scroll();
            let next = (s.scroll_y + offset).clamp(0, max_s);
            if next != s.scroll_y {
                s.scroll_y = next;
                let mut pt = POINT {
                    x: (lparam.0 & 0xffff) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xffff) as i16 as i32,
                };
                unsafe {
                    let _ = ScreenToClient(hwnd, &raw mut pt);
                }
                s.hovered_row = s.row_at_point(pt);
                drop(s);
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let pt = POINT {
                x: (lparam.0 & 0xffff) as i16 as i32,
                y: ((lparam.0 >> 16) & 0xffff) as i16 as i32,
            };
            let mut dirty = false;
            {
                let mut s = shared.borrow_mut();
                if !s.tracking_mouse {
                    let mut tracking = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&raw mut tracking);
                    }
                    s.tracking_mouse = true;
                }
                if s.dragging_thumb {
                    if let (Some(track), Some(thumb)) =
                        (s.scrollbar_track_rect(), s.scrollbar_thumb_rect())
                    {
                        let thumb_h = thumb.bottom - thumb.top;
                        let travel = ((track.bottom - track.top) - thumb_h).max(1);
                        let thumb_top = (pt.y - s.drag_grab_offset)
                            .clamp(track.top, track.bottom - thumb_h);
                        let rel = thumb_top - track.top;
                        let next_scroll = ((rel as i64 * s.max_scroll() as i64) / travel as i64)
                            as i32;
                        if next_scroll != s.scroll_y {
                            s.scroll_y = next_scroll;
                            dirty = true;
                        }
                    }
                } else {
                    let next_clear = !s.query.is_empty() && pt_in_rect(s.clear_rect, pt);
                    let next_sb = s
                        .scrollbar_track_rect()
                        .is_some_and(|r| pt_in_rect(r, pt));
                    let next_row = s.row_at_point(pt);
                    if next_clear != s.hover_clear
                        || next_sb != s.hover_scrollbar
                        || next_row != s.hovered_row
                    {
                        s.hover_clear = next_clear;
                        s.hover_scrollbar = next_sb;
                        s.hovered_row = next_row;
                        if let Some(row_idx) = next_row
                            && matches!(s.rows.get(row_idx), Some(PickerRow::Font(_)))
                        {
                            s.selected_row = Some(row_idx);
                        }
                        dirty = true;
                    }
                }
            }
            if dirty {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let mut s = shared.borrow_mut();
            s.tracking_mouse = false;
            if s.hovered_row.is_some() || s.hover_clear || s.hover_scrollbar {
                s.hovered_row = None;
                s.hover_clear = false;
                s.hover_scrollbar = false;
                drop(s);
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let pt = POINT {
                x: (lparam.0 & 0xffff) as i16 as i32,
                y: ((lparam.0 >> 16) & 0xffff) as i16 as i32,
            };
            let mut action_clear = false;
            let mut focus_search = false;
            let mut start_drag = false;
            let mut dirty = false;
            {
                let mut s = shared.borrow_mut();
                if !s.query.is_empty() && pt_in_rect(s.clear_rect, pt) {
                    action_clear = true;
                } else if pt_in_rect(s.search_box, pt) {
                    focus_search = true;
                } else if let Some(track) = s.scrollbar_track_rect()
                    && pt_in_rect(track, pt)
                {
                    if let Some(thumb) = s.scrollbar_thumb_rect() {
                        if pt_in_rect(thumb, pt) {
                            s.dragging_thumb = true;
                            s.drag_grab_offset = pt.y - thumb.top;
                            start_drag = true;
                        } else {
                            let thumb_h = thumb.bottom - thumb.top;
                            let travel = ((track.bottom - track.top) - thumb_h).max(1);
                            let target_top = (pt.y - thumb_h / 2)
                                .clamp(track.top, track.bottom - thumb_h);
                            s.scroll_y = (((target_top - track.top) as i64
                                * s.max_scroll() as i64)
                                / travel as i64) as i32;
                            s.dragging_thumb = true;
                            s.drag_grab_offset = thumb_h / 2;
                            start_drag = true;
                            dirty = true;
                        }
                    }
                } else if let Some(row_idx) = s.row_at_point(pt)
                    && let Some(PickerRow::Font(entry_idx)) = s.rows.get(row_idx).copied()
                {
                    s.chosen = Some(s.entries[entry_idx].canonical.clone());
                    s.closed = true;
                }
            }
            if action_clear {
                let edit = shared.borrow().search_edit;
                unsafe {
                    let _ = SetWindowTextW(edit, w!(""));
                    let _ = SetFocus(Some(edit));
                }
            } else if focus_search {
                let edit = shared.borrow().search_edit;
                unsafe {
                    let _ = SetFocus(Some(edit));
                }
            } else if start_drag {
                unsafe {
                    SetCapture(hwnd);
                }
            }
            if dirty {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_CAPTURECHANGED => {
            let mut s = shared.borrow_mut();
            if s.dragging_thumb {
                s.dragging_thumb = false;
                drop(s);
                if message == WM_LBUTTONUP {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = unsafe { BeginPaint(hwnd, &raw mut ps) };
            let mut area = RECT::default();
            let _ = unsafe { GetClientRect(hwnd, &raw mut area) };
            {
                let mut s = shared.borrow_mut();
                rendering::buffered(dc, area, |back| paint_font_picker(back, &mut s));
            }
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_PRINTCLIENT => {
            let mut area = RECT::default();
            let _ = unsafe { GetClientRect(hwnd, &raw mut area) };
            let mut s = shared.borrow_mut();
            rendering::buffered(HDC(wparam.0 as *mut _), area, |back| {
                paint_font_picker(back, &mut s);
            });
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

fn pt_in_rect(r: RECT, pt: POINT) -> bool {
    pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom
}

fn paint_font_picker(dc: HDC, s: &mut FontPickerState) {
    let p = s.palette;
    let dpi = s.dpi;
    let full = rect(0, 0, s.width, s.height);
    fill(dc, full, p.border_strong);
    fill(dc, rect(1, 1, s.width - 1, s.height - 1), p.bg);

    // Search header
    let box_stroke = if s.search_focused { p.accent } else { p.border };
    rendering::shape(
        dc,
        s.search_box,
        scale(6, dpi),
        Some(p.recessed),
        Some((box_stroke, 1.0)),
    );
    draw_glyph_with_font(
        dc,
        s.icon_font,
        0xE721,
        rect(
            s.search_box.left + scale(6, dpi),
            s.search_box.top,
            s.search_box.left + scale(24, dpi),
            s.search_box.bottom,
        ),
        p.muted,
    );
    if !s.query.is_empty() {
        if s.hover_clear {
            rendering::shape(
                dc,
                s.clear_rect,
                scale(4, dpi),
                Some(p.hover),
                None,
            );
        }
        draw_glyph_with_font(
            dc,
            s.icon_font,
            0xE711,
            s.clear_rect,
            if s.hover_clear { p.text } else { p.muted },
        );
    } else {
        let count_label = format!("{} 项", s.entries.len());
        draw_text_with_font(
            dc,
            s.small_font_bold,
            &count_label,
            rect(
                s.search_box.right - scale(50, dpi),
                s.search_box.top,
                s.search_box.right - scale(8, dpi),
                s.search_box.bottom,
            ),
            p.muted,
            DT_RIGHT,
        );
    }
    fill(dc, rect(1, s.search_h, s.width - 1, s.search_h + 1), p.border);

    // List viewport
    let list = s.list_rect();
    let saved = unsafe { SaveDC(dc) };
    unsafe {
        let _ = IntersectClipRect(dc, list.left, list.top, list.right, list.bottom);
    }
    let sb_gutter = if s.max_scroll() > 0 {
        scale(12, dpi)
    } else {
        0
    };
    let content_right = list.right - sb_gutter;
    let view_h = s.viewport_height();
    let row_count = s.rows.len();

    for row_idx in 0..row_count {
        let top = s.row_tops[row_idx];
        let h = s.row_heights[row_idx];
        let bottom = top + h;
        if bottom <= s.scroll_y || top >= s.scroll_y + view_h {
            continue;
        }
        let y0 = list.top + top - s.scroll_y;
        let y1 = y0 + h;
        match s.rows[row_idx] {
            PickerRow::Header(title, top_divider) => {
                if top_divider {
                    fill(
                        dc,
                        rect(list.left + scale(10, dpi), y0, content_right - scale(10, dpi), y0 + 1),
                        p.border,
                    );
                }
                draw_text_with_font(
                    dc,
                    s.small_font_bold,
                    title,
                    rect(
                        list.left + scale(12, dpi),
                        y0 + scale(3, dpi),
                        content_right - scale(10, dpi),
                        y1,
                    ),
                    p.muted,
                    DT_LEFT,
                );
            }
            PickerRow::Empty => {
                draw_text_with_font(
                    dc,
                    s.small_font,
                    "没有找到匹配的字体",
                    rect(list.left + scale(12, dpi), y0, content_right - scale(12, dpi), y1),
                    p.muted,
                    DT_CENTER,
                );
            }
            PickerRow::Font(entry_idx) => {
                let (label, canonical, installed) = {
                    let e = &s.entries[entry_idx];
                    (e.label.clone(), e.canonical.clone(), e.installed)
                };
                let is_current = canonical.eq_ignore_ascii_case(&s.current_font);
                let is_active =
                    s.selected_row == Some(row_idx) || s.hovered_row == Some(row_idx);
                let pill = rect(
                    list.left + scale(6, dpi),
                    y0 + scale(2, dpi),
                    content_right - scale(4, dpi),
                    y1 - scale(2, dpi),
                );
                if is_current && is_active {
                    rendering::shape(
                        dc,
                        pill,
                        scale(6, dpi),
                        Some(p.accent_soft),
                        Some((p.accent, 1.0)),
                    );
                } else if is_current {
                    rendering::shape(dc, pill, scale(6, dpi), Some(p.accent_soft), None);
                } else if is_active {
                    rendering::shape(dc, pill, scale(6, dpi), Some(p.hover), None);
                }

                if is_current {
                    draw_glyph_with_font(
                        dc,
                        s.icon_font,
                        0xE73E,
                        rect(
                            pill.left + scale(6, dpi),
                            pill.top,
                            pill.left + scale(22, dpi),
                            pill.bottom,
                        ),
                        p.accent,
                    );
                }

                let preview_w = scale(76, dpi);
                let label_rect = rect(
                    pill.left + scale(26, dpi),
                    pill.top,
                    (pill.right - preview_w - scale(8, dpi)).max(pill.left + scale(40, dpi)),
                    pill.bottom,
                );
                draw_text_with_font(
                    dc,
                    if is_current { s.ui_font_bold } else { s.ui_font },
                    &label,
                    label_rect,
                    if is_current { p.accent_text } else { p.text },
                    DT_LEFT,
                );

                let sample_rect = rect(
                    pill.right - preview_w - scale(6, dpi),
                    pill.top,
                    pill.right - scale(8, dpi),
                    pill.bottom,
                );
                if installed {
                    let preview_font = s.preview_font_for(&canonical);
                    draw_text_with_font(
                        dc,
                        preview_font,
                        "汉字 Aa",
                        sample_rect,
                        p.secondary,
                        DT_RIGHT,
                    );
                } else {
                    draw_text_with_font(
                        dc,
                        s.small_font,
                        "未安装",
                        sample_rect,
                        p.muted,
                        DT_RIGHT,
                    );
                }
            }
        }
    }

    if let Some(thumb) = s.scrollbar_thumb_rect() {
        let color = if s.dragging_thumb || s.hover_scrollbar {
            p.scroll_thumb_hot
        } else {
            p.scroll_thumb
        };
        rendering::shape(dc, thumb, scale(3, dpi), Some(color), None);
    }

    unsafe {
        let _ = RestoreDC(dc, saved);
    }
}

unsafe extern "system" fn search_edit_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    popup_ptr: usize,
) -> LRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        search_edit_proc_inner(hwnd, message, wparam, lparam, id, popup_ptr)
    }))
    .unwrap_or(LRESULT(0))
}

unsafe fn search_edit_proc_inner(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    popup_ptr: usize,
) -> LRESULT {
    let popup = HWND(popup_ptr as *mut _);
    unsafe {
        match message {
            WM_KEYDOWN => {
                let vk = VIRTUAL_KEY(wparam.0 as u16);
                let is_empty = GetWindowTextLengthW(hwnd) == 0;
                if matches!(
                    vk,
                    VK_DOWN | VK_UP | VK_PRIOR | VK_NEXT | VK_RETURN | VK_ESCAPE
                ) || (is_empty && matches!(vk, VK_HOME | VK_END))
                {
                    SendMessageW(popup, WM_KEYDOWN, Some(wparam), Some(lparam));
                    return LRESULT(0);
                }
            }
            WM_MOUSEWHEEL => {
                SendMessageW(popup, WM_MOUSEWHEEL, Some(wparam), Some(lparam));
                return LRESULT(0);
            }
            WM_PAINT | WM_PRINTCLIENT => {
                let res = windows::Win32::UI::Shell::DefSubclassProc(hwnd, message, wparam, lparam);
                if GetWindowTextLengthW(hwnd) == 0
                    && let Some(shared) = font_picker_state(popup)
                    && let Ok(s) = shared.try_borrow()
                {
                    let dc = if message == WM_PAINT {
                        GetDC(Some(hwnd))
                    } else {
                        HDC(wparam.0 as *mut _)
                    };
                    if !dc.is_invalid() {
                        let mut r = RECT::default();
                        let _ = GetClientRect(hwnd, &raw mut r);
                        r.left += scale(2, s.dpi);
                        draw_text_with_font(
                            dc,
                            s.ui_font,
                            "搜索字体名或拼音...",
                            r,
                            s.palette.muted,
                            DT_LEFT,
                        );
                        if message == WM_PAINT {
                            let _ = ReleaseDC(Some(hwnd), dc);
                        }
                    }
                }
                return res;
            }
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(hwnd, Some(search_edit_proc), SEARCH_SUBCLASS_ID);
            }
            _ => {}
        }
        windows::Win32::UI::Shell::DefSubclassProc(hwnd, message, wparam, lparam)
    }
}
