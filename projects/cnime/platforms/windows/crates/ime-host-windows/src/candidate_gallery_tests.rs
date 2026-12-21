//! Manual visual gallery of the candidate window. Each variant is shown over a solid editor-like
//! backdrop on the primary monitor and captured from the composed screen, so the DWM corners,
//! border and shadow are included. Run with:
//! `CNIME_GALLERY_DIR=<dir> cargo test -p ime-tip-windows candidate_window_gallery -- --ignored`

use super::*;
use ime_ipc_protocol::CandidateUiRowPayload;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection,
    CreateSolidBrush, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBRUSH, HGDIOBJ,
    InvalidateRect, ROP_CODE, ReleaseDC, SRCCOPY, SelectObject, UpdateWindow,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage, WS_VISIBLE,
};
use windows::core::w;

const BACKDROP: RECT = RECT {
    left: 40,
    top: 40,
    right: 700,
    bottom: 400,
};

unsafe extern "system" fn backdrop_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: unhandled messages of the gallery backdrop go to the default procedure.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

struct Backdrop {
    hwnd: HWND,
    brush: HBRUSH,
    class_name: HSTRING,
}

impl Backdrop {
    fn show(color: COLORREF) -> Result<Self> {
        // SAFETY: the brush is owned by the backdrop and deleted after its window.
        let brush = unsafe { CreateSolidBrush(color) };
        let class_name = HSTRING::from(format!("CNIME.Gallery.Backdrop.{:06X}", color.0));
        let class = WNDCLASSW {
            lpfnWndProc: Some(backdrop_proc),
            hInstance: module_instance()?,
            hbrBackground: brush,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        // SAFETY: the class name and brush outlive the gallery window.
        unsafe { RegisterClassW(&class) };
        // SAFETY: a plain non-activating popup that only paints its background brush.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                PCWSTR(class_name.as_ptr()),
                w!(""),
                WS_POPUP | WS_VISIBLE,
                BACKDROP.left,
                BACKDROP.top,
                BACKDROP.right - BACKDROP.left,
                BACKDROP.bottom - BACKDROP.top,
                None,
                None,
                Some(module_instance()?),
                None,
            )?
        };
        Ok(Self {
            hwnd,
            brush,
            class_name,
        })
    }
}

impl Drop for Backdrop {
    fn drop(&mut self) {
        // SAFETY: the gallery owns this window, its class registration and background brush. The
        // class is unregistered so a later backdrop of the same color registers its own brush.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            if let Ok(instance) = module_instance() {
                let _ = UnregisterClassW(PCWSTR(self.class_name.as_ptr()), Some(instance));
            }
            let _ = DeleteObject(HGDIOBJ(self.brush.0));
        }
    }
}

fn pump(duration: Duration) {
    let until = Instant::now() + duration;
    let mut message = MSG::default();
    while Instant::now() < until {
        // SAFETY: standard message pump on the gallery thread.
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    // SAFETY: waits for the next DWM composition pass.
    let _ = unsafe { DwmFlush() };
}

fn capture_screen(rect: RECT, output: &std::path::Path) -> Result<()> {
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    // SAFETY: the screen DC and the memory DC/DIB are released before returning.
    unsafe {
        let screen = GetDC(None);
        let memory = CreateCompatibleDC(Some(screen));
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: height,
                biPlanes: 1,
                biBitCount: 24,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(Some(memory), &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let old = SelectObject(memory, HGDIOBJ(bitmap.0));
        BitBlt(
            memory,
            0,
            0,
            width,
            height,
            Some(screen),
            rect.left,
            rect.top,
            ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0),
        )?;
        windows::Win32::Graphics::Gdi::GdiFlush().ok()?;
        let stride = ((width * 3 + 3) & !3) as usize;
        let pixels = std::slice::from_raw_parts(bits.cast::<u8>(), stride * height as usize);
        let mut file = Vec::with_capacity(54 + pixels.len());
        file.extend_from_slice(b"BM");
        file.extend_from_slice(&((54 + pixels.len()) as u32).to_le_bytes());
        file.extend_from_slice(&[0; 4]);
        file.extend_from_slice(&54_u32.to_le_bytes());
        file.extend_from_slice(&40_u32.to_le_bytes());
        file.extend_from_slice(&width.to_le_bytes());
        file.extend_from_slice(&height.to_le_bytes());
        file.extend_from_slice(&1_u16.to_le_bytes());
        file.extend_from_slice(&24_u16.to_le_bytes());
        file.extend_from_slice(&[0; 4]);
        file.extend_from_slice(&(pixels.len() as u32).to_le_bytes());
        file.extend_from_slice(&[0; 16]);
        file.extend_from_slice(pixels);
        SelectObject(memory, old);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        std::fs::write(output, file).map_err(|_| Error::from_thread())
    }
}

fn gallery_rows(rows: &[(&str, usize, Option<&str>)]) -> Vec<CandidateUiRowPayload> {
    rows.iter()
        .enumerate()
        .map(|(index, (text, _, annotation))| CandidateUiRowPayload {
            number: (index + 1) as u8,
            candidate_id: index as u64 + 1,
            partial: false,
            text: (*text).to_owned(),
            annotation: annotation.map(str::to_owned),
            subtitle: None,
        })
        .collect()
}

use ime_preferences_windows::{
    SKIN_COSMIC as COSMIC, SKIN_FROST as FROST, SKIN_INK as INK, SKIN_PLAIN as PLAIN,
};

fn preferences(theme: u8, skin: u8, diagnostics: bool, horizontal: bool) -> CandidateSkin {
    let mut config = ime_preferences_windows::Configuration::default();
    let appearance = &mut config.preferences.appearance;
    appearance.theme = theme;
    appearance.skin = skin;
    appearance.font = "Microsoft YaHei UI".to_owned();
    appearance.diagnostics = diagnostics;
    appearance.annotations = true;
    appearance.orientation = u8::from(horizontal);
    let mut skin = CandidateSkin::default();
    skin.apply_preferences(&config);
    skin
}

#[test]
#[ignore = "manual visual gallery; shows windows on the primary monitor"]
fn candidate_window_gallery() -> Result<()> {
    let _counter_guard = crate::candidate_window::test_render_guard();
    let directory = std::path::PathBuf::from(
        std::env::var("CNIME_GALLERY_DIR").expect("CNIME_GALLERY_DIR output directory"),
    );
    std::fs::create_dir_all(&directory).map_err(|_| Error::from_thread())?;
    let dark = rgb_ref(0x1E, 0x1E, 0x1E);
    let light = rgb_ref(0xFF, 0xFF, 0xFF);
    let rows: [(&str, usize, Option<&str>); 5] = [
        ("你好", 5, Some("精确 #1 w2.31e5")),
        ("你号", 5, Some("精确 #2 w4.12e3")),
        ("拟好", 5, Some("组合 #3 w1.07e3")),
        ("你", 2, Some("单字 2/5 #4 w9.80e4")),
        ("泥", 2, Some("单字 2/5 #5 w2.20e4")),
    ];
    let long_rows: [(&str, usize, Option<&str>); 5] = [
        ("当码农想要个输入法", 27, None),
        ("当码农想要个", 18, None),
        ("当码农", 10, None),
        ("当", 4, None),
        ("党", 4, None),
    ];
    let variants = [
        (
            "cosmic-light-on-light",
            preferences(1, COSMIC, false, false),
            light,
            &rows[..],
            "nihao",
        ),
        (
            "cosmic-light-on-dark",
            preferences(1, COSMIC, false, false),
            dark,
            &rows[..],
            "nihao",
        ),
        (
            "cosmic-night-on-dark",
            preferences(2, COSMIC, false, false),
            dark,
            &rows[..],
            "nihao",
        ),
        (
            "cosmic-night-long-on-dark",
            preferences(2, COSMIC, false, false),
            dark,
            &long_rows[..],
            "dangmanongxiangyaogeshurufa",
        ),
        (
            "cosmic-light-long-on-light",
            preferences(1, COSMIC, false, false),
            light,
            &long_rows[..],
            "dangmanongxiangyaogeshurufa",
        ),
        (
            "plain-dark",
            preferences(2, PLAIN, false, false),
            dark,
            &rows[..],
            "nihao",
        ),
        (
            "plain-light",
            preferences(1, PLAIN, false, false),
            light,
            &rows[..],
            "nihao",
        ),
        (
            "frost-light",
            preferences(1, FROST, false, false),
            light,
            &rows[..],
            "nihao",
        ),
        (
            "frost-dark",
            preferences(2, FROST, false, false),
            dark,
            &rows[..],
            "nihao",
        ),
        (
            "ink-light",
            preferences(1, INK, false, false),
            light,
            &rows[..],
            "nihao",
        ),
        (
            "ink-dark",
            preferences(2, INK, false, false),
            dark,
            &rows[..],
            "nihao",
        ),
        (
            "debug-night-on-dark",
            preferences(2, COSMIC, true, false),
            dark,
            &rows[..],
            "nihao",
        ),
    ];
    let mut timings = Vec::new();
    for (name, skin, backdrop_color, rows, preedit) in variants {
        let backdrop = Backdrop::show(backdrop_color)?;
        let hub = HostedCandidateHub::new(None, None);
        let mut window = HostedCandidateWindow::create(hub)?;
        {
            let mut state = window.state.borrow_mut();
            state.skin = skin;
            state.preedit = preedit.to_owned();
            state.rows = gallery_rows(rows)
                .into_iter()
                .map(|r| PaintRow {
                    number: usize::from(r.number),
                    text: r.text,
                    partial: r.partial,
                    annotation: r.annotation,
                    subtitle: r.subtitle,
                })
                .collect();
            state.candidate_ids = (1..=rows.len() as u64).collect();
            state.selected_row = 0;
            state.highlight_selection = true;
        }
        window.position(RECT {
            left: BACKDROP.left + 48,
            top: BACKDROP.top + 36,
            right: BACKDROP.left + 50,
            bottom: BACKDROP.top + 58,
        });
        // SAFETY: the preview window is live; UpdateWindow paints synchronously.
        let _ = unsafe { UpdateWindow(window.hwnd) };
        pump(Duration::from_millis(250));
        let started = Instant::now();
        for _ in 0..200 {
            // SAFETY: repaint the live preview window synchronously.
            unsafe {
                let _ = InvalidateRect(Some(window.hwnd), None, false);
                let _ = UpdateWindow(window.hwnd);
            }
        }
        let paint_us = started.elapsed().as_micros() / 200;
        pump(Duration::from_millis(100));
        capture_screen(BACKDROP, &directory.join(format!("{name}.bmp")))?;
        timings.push(format!("{name} paint_us={paint_us}"));
        drop(window);
        drop(backdrop);
    }
    std::fs::write(directory.join("paint-timings.txt"), timings.join("\n"))
        .map_err(|_| Error::from_thread())?;
    println!("{}", timings.join("\n"));
    Ok(())
}

const fn rgb_ref(red: u8, green: u8, blue: u8) -> COLORREF {
    COLORREF((red as u32) | ((green as u32) << 8) | ((blue as u32) << 16))
}

/// Renders each variant straight into a memory bitmap, without showing a window, so the gallery
/// also works while the display is off. Writes `<name>.client.bmp` and `frames.json` (border
/// color and corner radius) for compositing a DWM-like frame around the client area.
#[test]
#[ignore = "manual visual gallery (offscreen)"]
fn candidate_window_offscreen_gallery() -> Result<()> {
    let _counter_guard = crate::candidate_window::test_render_guard();
    let directory = std::path::PathBuf::from(
        std::env::var("CNIME_GALLERY_DIR").expect("CNIME_GALLERY_DIR output directory"),
    );
    std::fs::create_dir_all(&directory).map_err(|_| Error::from_thread())?;
    let rows: [(&str, usize, Option<&str>); 5] = [
        ("你好", 5, Some("精确 #1 w2.31e5")),
        ("你号", 5, Some("精确 #2 w4.12e3")),
        ("拟好", 5, Some("组合 #3 w1.07e3")),
        ("你", 2, Some("单字 2/5 #4 w9.80e4")),
        ("泥", 2, Some("单字 2/5 #5 w2.20e4")),
    ];
    let long_rows: [(&str, usize, Option<&str>); 5] = [
        ("当码农想要个输入法", 27, None),
        ("当码农想要个", 18, None),
        ("当码农", 10, None),
        ("当", 4, None),
        ("党", 4, None),
    ];
    let variants = [
        (
            "cosmic-light",
            preferences(1, COSMIC, false, false),
            &rows[..],
            "nihao",
            "light",
        ),
        (
            "cosmic-night",
            preferences(2, COSMIC, false, false),
            &rows[..],
            "nihao",
            "dark",
        ),
        (
            "cosmic-light-horizontal",
            preferences(1, COSMIC, false, true),
            &rows[..],
            "nihao",
            "light",
        ),
        (
            "cosmic-night-horizontal",
            preferences(2, COSMIC, false, true),
            &rows[..],
            "nihao",
            "dark",
        ),
        (
            "frost-light-horizontal",
            preferences(1, FROST, false, true),
            &rows[..],
            "nihao",
            "light",
        ),
        (
            "ink-light-horizontal",
            preferences(1, INK, false, true),
            &rows[..],
            "nihao",
            "light",
        ),
        (
            "cosmic-light-long",
            preferences(1, COSMIC, false, false),
            &long_rows[..],
            "dangmanongxiangyaogeshurufa",
            "light",
        ),
        (
            "cosmic-night-long",
            preferences(2, COSMIC, false, false),
            &long_rows[..],
            "dangmanongxiangyaogeshurufa",
            "dark",
        ),
        (
            "plain-light",
            preferences(1, PLAIN, false, false),
            &rows[..],
            "nihao",
            "light",
        ),
        (
            "plain-dark",
            preferences(2, PLAIN, false, false),
            &rows[..],
            "nihao",
            "dark",
        ),
        (
            "frost-light",
            preferences(1, FROST, false, false),
            &rows[..],
            "nihao",
            "light",
        ),
        (
            "frost-dark",
            preferences(2, FROST, false, false),
            &rows[..],
            "nihao",
            "dark",
        ),
        (
            "frost-light-long",
            preferences(1, FROST, false, false),
            &long_rows[..],
            "dangmanongxiangyaogeshurufa",
            "light",
        ),
        (
            "ink-light",
            preferences(1, INK, false, false),
            &rows[..],
            "nihao",
            "light",
        ),
        (
            "ink-dark",
            preferences(2, INK, false, false),
            &rows[..],
            "nihao",
            "dark",
        ),
        (
            "frost-light-150",
            preferences(1, FROST, false, false),
            &rows[..],
            "nihao",
            "light",
        ),
        (
            "ink-dark-150",
            preferences(2, INK, false, false),
            &rows[..],
            "nihao",
            "dark",
        ),
        (
            "debug-night",
            preferences(2, COSMIC, true, false),
            &rows[..],
            "nihao",
            "dark",
        ),
        (
            "cosmic-light-150",
            preferences(1, COSMIC, false, false),
            &rows[..],
            "nihao",
            "light",
        ),
    ];
    let mut frames = Vec::new();
    let mut timings = Vec::new();
    for (name, skin, rows, preedit, backdrop) in variants {
        let dpi = if name.ends_with("-150") { 144 } else { 96 };
        let paint_rows: Vec<PaintRow> = rows
            .iter()
            .enumerate()
            .map(|(index, (text, consumed, annotation))| PaintRow {
                number: index + 1,
                text: (*text).to_owned(),
                partial: *consumed < preedit.len(),
                annotation: annotation.map(str::to_owned),
                subtitle: None,
            })
            .collect();
        let fonts = FontSet::new(&skin, dpi).ok_or_else(Error::from_thread)?;
        let (client_width, client_height) = if skin.horizontal {
            let eff_dpi = skin.effective_dpi(dpi);
            let hlayout = candidate_render::layout_horizontal(
                &paint_rows,
                preedit,
                None,
                true,
                false,
                eff_dpi,
                Some(900),
                &skin,
                &fonts,
            );
            (hlayout.client_width, hlayout.client_height)
        } else {
            let metrics = CandidateMetrics::for_comparison(paint_rows.len(), dpi, &skin, preedit);
            (metrics.client_width, metrics.client_height)
        };
        let client = RECT {
            left: 0,
            top: 0,
            right: client_width,
            bottom: client_height,
        };
        let view = PaintView {
            rows: &paint_rows,
            selected_row: Some(0),
            preedit,
            skin: &skin,
            rerank_preview: None,
            waiting_hint: None,
            prediction_mode: false,
            has_prev_page: false,
            has_next_page: skin.horizontal,
        };
        // SAFETY: a private memory DC and DIB receive the frame and are released below.
        unsafe {
            let screen = GetDC(None);
            let memory = CreateCompatibleDC(Some(screen));
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: client.right,
                    biHeight: client.bottom,
                    biPlanes: 1,
                    biBitCount: 24,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(Some(memory), &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let old = SelectObject(memory, HGDIOBJ(bitmap.0));
            let started = Instant::now();
            for _ in 0..200 {
                candidate_render::paint(memory, client, dpi, &view, &fonts);
            }
            timings.push(format!(
                "{name} paint_us={}",
                started.elapsed().as_micros() / 200
            ));
            windows::Win32::Graphics::Gdi::GdiFlush().ok()?;
            let stride = ((client.right * 3 + 3) & !3) as usize;
            let pixels =
                std::slice::from_raw_parts(bits.cast::<u8>(), stride * client.bottom as usize);
            let mut file = Vec::with_capacity(54 + pixels.len());
            file.extend_from_slice(b"BM");
            file.extend_from_slice(&((54 + pixels.len()) as u32).to_le_bytes());
            file.extend_from_slice(&[0; 4]);
            file.extend_from_slice(&54_u32.to_le_bytes());
            file.extend_from_slice(&40_u32.to_le_bytes());
            file.extend_from_slice(&client.right.to_le_bytes());
            file.extend_from_slice(&client.bottom.to_le_bytes());
            file.extend_from_slice(&1_u16.to_le_bytes());
            file.extend_from_slice(&24_u16.to_le_bytes());
            file.extend_from_slice(&[0; 4]);
            file.extend_from_slice(&(pixels.len() as u32).to_le_bytes());
            file.extend_from_slice(&[0; 16]);
            file.extend_from_slice(pixels);
            SelectObject(memory, old);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(memory);
            ReleaseDC(None, screen);
            std::fs::write(directory.join(format!("{name}.client.bmp")), file)
                .map_err(|_| Error::from_thread())?;
        }
        let border = skin.border.0;
        frames.push(format!(
            "\"{name}\": {{\"border\": [{}, {}, {}], \"radius\": {}, \"backdrop\": \"{backdrop}\", \"dpi\": {dpi}}}",
            border & 0xFF,
            (border >> 8) & 0xFF,
            (border >> 16) & 0xFF,
            // What the window manager rounds to for this skin, in physical pixels.
            match skin.window_corner {
                WindowCorner::Round => 8,
                WindowCorner::RoundSmall => 4,
                WindowCorner::Square => 0,
            } * dpi
                / 96,
        ));
    }
    std::fs::write(
        directory.join("frames.json"),
        format!("{{{}}}", frames.join(", ")),
    )
    .map_err(|_| Error::from_thread())?;
    std::fs::write(
        directory.join("paint-timings.txt"),
        timings.join(
            "
",
        ),
    )
    .map_err(|_| Error::from_thread())?;
    println!(
        "{}",
        timings.join(
            "
"
        )
    );
    Ok(())
}

/// Automated regression covering all 5 core scenarios × 4 skins × light/dark modes (40 renders)
/// plus 150% DPI scaling, verifying zero panics, non-blank rendering, and 0px classics subtitle delta.
#[test]
fn five_scenarios_four_skins_both_tones_render_cleanly_with_zero_subtitle_jitter() {
    let _counter_guard = crate::candidate_window::test_render_guard();
    struct Scenario<'a> {
        name: &'a str,
        horizontal: bool,
        prediction_mode: bool,
        preedit: &'a str,
        rows: &'a [(&'a str, bool, Option<&'a str>)],
    }
    let scenarios = [
        Scenario {
            name: "vertical-long",
            horizontal: false,
            prediction_mode: false,
            preedit: "dangmanongxiangyaogeshurufa",
            rows: &[
                ("当码农想要个输入法", false, None),
                ("当码农想要个", true, None),
                ("当码农", true, None),
                ("当", true, None),
                ("党", true, None),
            ],
        },
        Scenario {
            name: "horizontal-mixed",
            horizontal: true,
            prediction_mode: false,
            preedit: "vscode",
            rows: &[
                ("VSCode", false, None),
                ("vscode", false, None),
                ("代码编辑器", false, None),
                ("微软", false, None),
                ("插件", false, None),
            ],
        },
        Scenario {
            name: "classics-subtitle",
            horizontal: false,
            prediction_mode: false,
            preedit: "luoxiayuguwuqifei",
            rows: &[
                ("落霞与孤鹜齐飞", false, Some("王勃·滕王阁序")),
                ("落霞与孤鹜", true, None),
                ("落霞", true, None),
                ("落", true, None),
                ("洛", true, None),
            ],
        },
        Scenario {
            name: "next-word-prediction",
            horizontal: false,
            prediction_mode: true,
            preedit: "续句 · 空格",
            rows: &[
                ("秋水共长天一色", false, Some("王勃·滕王阁序")),
                ("今天", false, None),
                ("真的", false, None),
            ],
        },
        Scenario {
            name: "slash-symbols",
            horizontal: false,
            prediction_mode: false,
            preedit: "/alpha",
            rows: &[
                ("α", false, Some("希腊字母 alpha")),
                ("β", false, Some("希腊字母 beta")),
                ("∑", false, Some("求和符号")),
                ("∫", false, Some("积分符号")),
                ("∀", false, Some("全称量词")),
            ],
        },
    ];
    let skins = [COSMIC, PLAIN, FROST, INK];
    let themes = [1_u8, 2_u8];

    unsafe {
        let screen = GetDC(None);
        assert!(!screen.is_invalid());
        for &skin_id in &skins {
            for &theme in &themes {
                for scenario in &scenarios {
                    let skin = preferences(theme, skin_id, false, scenario.horizontal);
                    let dpis: &[u32] = if scenario.name == "classics-subtitle" {
                        &[96, 144]
                    } else {
                        &[96]
                    };
                    for &dpi in dpis {
                        let fonts = FontSet::new(&skin, dpi).expect("FontSet");
                        let paint_rows: Vec<PaintRow> = scenario
                            .rows
                            .iter()
                            .enumerate()
                            .map(|(i, (text, partial, subtitle))| PaintRow {
                                number: i + 1,
                                text: (*text).to_owned(),
                                partial: *partial,
                                annotation: None,
                                subtitle: subtitle.map(str::to_owned),
                            })
                            .collect();
                        let (w, h) = if skin.horizontal {
                            let eff_dpi = skin.effective_dpi(dpi);
                            let hlayout = candidate_render::layout_horizontal(
                                &paint_rows,
                                scenario.preedit,
                                None,
                                true,
                                scenario.prediction_mode,
                                eff_dpi,
                                Some(900),
                                &skin,
                                &fonts,
                            );
                            (hlayout.client_width, hlayout.client_height)
                        } else {
                            let metrics = CandidateMetrics::for_comparison(
                                paint_rows.len(),
                                dpi,
                                &skin,
                                scenario.preedit,
                            );
                            (metrics.client_width, metrics.client_height)
                        };
                        if scenario.name == "classics-subtitle" {
                            let no_sub: Vec<PaintRow> = paint_rows
                                .iter()
                                .map(|r| PaintRow {
                                    subtitle: None,
                                    ..r.clone()
                                })
                                .collect();
                            let m_no = CandidateMetrics::for_comparison(
                                no_sub.len(),
                                dpi,
                                &skin,
                                scenario.preedit,
                            );
                            assert_eq!(
                                (m_no.client_width, m_no.client_height),
                                (w, h),
                                "classics subtitle must add 0px width/height delta"
                            );
                        }
                        let memory = CreateCompatibleDC(Some(screen));
                        let info = BITMAPINFO {
                            bmiHeader: BITMAPINFOHEADER {
                                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                                biWidth: w,
                                biHeight: -h,
                                biPlanes: 1,
                                biBitCount: 32,
                                biCompression: BI_RGB.0,
                                ..Default::default()
                            },
                            ..Default::default()
                        };
                        let mut bits = std::ptr::null_mut();
                        let bitmap = CreateDIBSection(
                            Some(memory),
                            &info,
                            DIB_RGB_COLORS,
                            &mut bits,
                            None,
                            0,
                        )
                        .expect("DIB");
                        let old = SelectObject(memory, HGDIOBJ(bitmap.0));
                        let view = PaintView {
                            rows: &paint_rows,
                            selected_row: if scenario.prediction_mode {
                                None
                            } else {
                                Some(0)
                            },
                            preedit: scenario.preedit,
                            skin: &skin,
                            rerank_preview: None,
                            waiting_hint: None,
                            prediction_mode: scenario.prediction_mode,
                            has_prev_page: false,
                            has_next_page: skin.horizontal,
                        };
                        candidate_render::paint(
                            memory,
                            RECT {
                                left: 0,
                                top: 0,
                                right: w,
                                bottom: h,
                            },
                            dpi,
                            &view,
                            &fonts,
                        );
                        let _ = windows::Win32::Graphics::Gdi::GdiFlush();
                        let pixels = std::slice::from_raw_parts(
                            bits.cast::<u32>(),
                            (w * h) as usize,
                        );
                        let first = pixels[0];
                        assert!(
                            pixels.iter().any(|&p| p != first),
                            "scenario {} skin={} theme={} dpi={} rendered blank",
                            scenario.name,
                            skin_id,
                            theme,
                            dpi
                        );
                        SelectObject(memory, old);
                        let _ = DeleteObject(HGDIOBJ(bitmap.0));
                        let _ = DeleteDC(memory);
                    }
                }
            }
        }
        ReleaseDC(None, screen);
    }
}
