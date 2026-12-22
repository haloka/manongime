// Included only by the standalone preview binary. Both preview paths use the
// production state machine and paint_surface; no second drawing implementation.
pub(super) fn export_native_previews(
    directory: &std::path::Path,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    use windows::Win32::Graphics::Gdi::{GetDC, ReleaseDC};
    std::fs::create_dir_all(directory)?;
    let _previous =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let instance = module_instance()?;
    let screen = unsafe { GetDC(None) };
    if screen.is_invalid() {
        return Err("GetDC failed".into());
    }
    let result = (|| {
        let mut state = WindowState::new(instance, UiSource::Preview);
        // The long-standing captures stay on the plain skin, the toolbar's look before skins;
        // `export_skins` adds every skin (docs/154).
        state.skin = ime_preferences_windows::SKIN_PLAIN;
        let mut font_metrics = Vec::new();
        let mut manifest = Vec::new();
        for dpi in [96, 120, 144, 168, 192] {
            font_metrics.push(check_native_font(screen, dpi)?);
            state.prepare_dpi(dpi);
            for icon in [
                &state.icons.product,
                &state.icons.chinese,
                &state.icons.direct,
                &state.icons.chinese_small,
                &state.icons.direct_small,
            ] {
                if icon.0.is_invalid() {
                    return Err("Embedded icon failed to load".into());
                }
            }
            for (theme_name, theme) in [("light", Theme::Light), ("dark", Theme::Dark)] {
                state.theme = theme;
                for (variant, mode, expanded, hover, pressed) in [
                    ("chinese", PreviewMode::Chinese, true, None, false),
                    ("english", PreviewMode::Direct, true, None, false),
                    (
                        "hover-settings",
                        PreviewMode::Chinese,
                        true,
                        Some(HoverTarget::Settings),
                        false,
                    ),
                    (
                        "pressed-mode",
                        PreviewMode::Chinese,
                        true,
                        Some(HoverTarget::Mode),
                        true,
                    ),
                    (
                        "collapsed-chinese",
                        PreviewMode::Chinese,
                        false,
                        None,
                        false,
                    ),
                    ("collapsed-english", PreviewMode::Direct, false, None, false),
                ] {
                    state.mode = mode;
                    state.expanded = expanded;
                    state.full_width_punctuation = mode == PreviewMode::Chinese;
                    state.hovered = hover;
                    state.pressed_at = pressed.then_some(POINT::default());
                    let layout = state.layout();
                    let width = scale(layout.width, dpi);
                    let height = scale(layout.height, dpi);
                    let buffer = CompatibleBuffer::create(screen, width, height)
                        .ok_or("CreateCompatibleBitmap failed")?;
                    paint_surface(buffer.memory, &rect(0, 0, width, height), dpi, &state);
                    let file = format!("{theme_name}-{variant}-{dpi}dpi.bmp");
                    save_native_bitmap(&directory.join(&file), screen, &buffer, width, height)?;
                    manifest.push(serde_json::json!({
                        "file": file, "dpi": dpi, "scale_percent": dpi * 100 / 96,
                        "width": width, "height": height, "theme": theme_name,
                        "state": variant, "renderer": "production paint_surface / Win32 GDI"
                    }));
                }
                // Speed panel states beyond the default sample (docs/120).
                let sample = state.speed;
                state.mode = PreviewMode::Chinese;
                state.full_width_punctuation = true;
                state.hovered = None;
                state.pressed_at = None;
                for (variant, phase, value, today_best, expanded) in [
                    ("speed-idle", SpeedPhase::Off, 0.0, 0, true),
                    ("speed-slow", SpeedPhase::Running, 23.0, 132, true),
                    ("speed-summary", SpeedPhase::Summary, 64.0, 132, true),
                    ("speed-top", SpeedPhase::Running, 212.0, 212, true),
                    (
                        "collapsed-speed-top",
                        SpeedPhase::Running,
                        212.0,
                        212,
                        false,
                    ),
                ] {
                    state.expanded = expanded;
                    state.speed = SpeedView::sample(phase, value, today_best);
                    let layout = state.layout();
                    let width = scale(layout.width, dpi);
                    let height = scale(layout.height, dpi);
                    let buffer = CompatibleBuffer::create(screen, width, height)
                        .ok_or("CreateCompatibleBitmap failed")?;
                    paint_surface(buffer.memory, &rect(0, 0, width, height), dpi, &state);
                    let file = format!("{theme_name}-{variant}-{dpi}dpi.bmp");
                    save_native_bitmap(&directory.join(&file), screen, &buffer, width, height)?;
                    manifest.push(serde_json::json!({
                        "file": file, "dpi": dpi, "scale_percent": dpi * 100 / 96,
                        "width": width, "height": height, "theme": theme_name,
                        "state": variant, "renderer": "production paint_surface / Win32 GDI"
                    }));
                }
                state.speed = sample;
                // Toolbar items hidden from the menu (docs/121, docs/123).
                state.expanded = true;
                let all = ToolbarItems::ALL;
                let bare = ToolbarItems {
                    mode_icon: false,
                    mode_text: false,
                    speed: false,
                    punctuation: false,
                    settings: false,
                };
                for (variant, items, expanded) in [
                    (
                        "items-no-punctuation",
                        ToolbarItems {
                            punctuation: false,
                            ..all
                        },
                        true,
                    ),
                    (
                        "items-no-speed",
                        ToolbarItems {
                            speed: false,
                            ..all
                        },
                        true,
                    ),
                    (
                        "items-no-punctuation-speed",
                        ToolbarItems {
                            punctuation: false,
                            speed: false,
                            ..all
                        },
                        true,
                    ),
                    (
                        "items-no-mode-icon",
                        ToolbarItems {
                            mode_icon: false,
                            ..all
                        },
                        true,
                    ),
                    (
                        "items-no-mode-text",
                        ToolbarItems {
                            mode_text: false,
                            ..all
                        },
                        true,
                    ),
                    (
                        "items-no-settings",
                        ToolbarItems {
                            settings: false,
                            ..all
                        },
                        true,
                    ),
                    (
                        "items-mode-only",
                        ToolbarItems {
                            mode_icon: true,
                            mode_text: true,
                            ..bare
                        },
                        true,
                    ),
                    (
                        "items-speed-only",
                        ToolbarItems {
                            speed: true,
                            ..bare
                        },
                        true,
                    ),
                    ("items-bare", bare, true),
                    (
                        "items-collapsed-no-mode-icon",
                        ToolbarItems {
                            mode_icon: false,
                            ..all
                        },
                        false,
                    ),
                    ("items-collapsed-bare", bare, false),
                ] {
                    state.set_chosen_items(items);
                    state.expanded = expanded;
                    let layout = state.layout();
                    let width = scale(layout.width, dpi);
                    let height = scale(layout.height, dpi);
                    let buffer = CompatibleBuffer::create(screen, width, height)
                        .ok_or("CreateCompatibleBitmap failed")?;
                    paint_surface(buffer.memory, &rect(0, 0, width, height), dpi, &state);
                    let file = format!("{theme_name}-{variant}-{dpi}dpi.bmp");
                    save_native_bitmap(&directory.join(&file), screen, &buffer, width, height)?;
                    manifest.push(serde_json::json!({
                        "file": file, "dpi": dpi, "scale_percent": dpi * 100 / 96,
                        "width": width, "height": height, "theme": theme_name,
                        "state": variant, "renderer": "production paint_surface / Win32 GDI"
                    }));
                }
                state.set_chosen_items(ToolbarItems::ALL);
                state.expanded = true;
            }
        }
        export_speed_presets(directory, screen, &mut state, &mut manifest)?;
        export_skins(directory, screen, &mut state, &mut manifest)?;
        export_quick_menu_and_speed_card(directory, screen, &mut state, &mut manifest)?;
        native_interaction_check(instance)?;
        std::fs::write(
            directory.join("native-render-manifest.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "schema": "cnime-native-status-bar-visual-check-v1",
                "captures": manifest,
                "font_metrics": font_metrics,
                "interaction_check": "passed: mode, punctuation, collapse to 56x34 micro-bean, single-click CN/EN toggle, double-click expand, NOACTIVATE, DPI, hover reset, DIB quick menu actions, skin quick-switch, hover speed micro-card",
                "quick_menu_controls": ["中文/英文", "简体/繁體", "，。/, .", "4皮肤快切", "横/竖排候选", "极简微豆/展开", "自定义短语库", "打开设置中心…"],
                "capture_boundary": "Actual GDI/DIB client rendering; excludes compositor shadow, desktop and live TIP session"
            }))?,
        )?;
        println!(
            "Exported {} native client renders; interaction check passed.",
            manifest.len()
        );
        Ok(())
    })();
    unsafe { ReleaseDC(None, screen) };
    result
}

/// Every speed-panel preset on both toolbar themes (docs/122), plus one custom set, painted by the
/// production `paint_surface` at 144 dpi.
fn export_speed_presets(
    directory: &std::path::Path,
    screen: HDC,
    state: &mut WindowState,
    manifest: &mut Vec<serde_json::Value>,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    use ime_preferences_windows::{SPEED_STYLE_CUSTOM, SpeedPanel, format_color};
    let dpi = 144;
    let saved = (state.theme, state.expanded, state.speed, state.speed_looks);
    state.prepare_dpi(dpi);
    state.mode = PreviewMode::Chinese;
    state.full_width_punctuation = true;
    state.hovered = None;
    state.pressed_at = None;
    // A user palette on the 色调底板 base: warmer slow tiers and a cream panel.
    let mut custom = speed_readout::LIGHT.editable_colors();
    custom[0] = [120, 72, 200];
    custom[1] = [0, 128, 128];
    custom[5] = [255, 250, 236];
    let custom = SpeedPanel {
        style: SPEED_STYLE_CUSTOM,
        base: 0,
        colors: custom.iter().map(|color| format_color(*color)).collect(),
    };
    for (theme_name, theme) in [("light", Theme::Light), ("dark", Theme::Dark)] {
        state.theme = theme;
        let dark = theme == Theme::Dark;
        let mut panels: Vec<(String, SpeedPanel)> = (0..ime_preferences_windows::SPEED_PRESETS)
            .map(|preset| (format!("preset{preset}"), SpeedPanel::preset(preset)))
            .collect();
        if !dark {
            panels.push(("custom".into(), custom.clone()));
        }
        for (name, panel) in panels {
            state.speed_looks[usize::from(dark)] =
                speed_readout::look_for(&panel, dark, state.skin);
            for (variant, phase, value, today_best, expanded) in [
                ("idle", SpeedPhase::Off, 0.0, 0, true),
                ("23", SpeedPhase::Running, 23.0, 132, true),
                ("64-summary", SpeedPhase::Summary, 64.0, 132, true),
                ("86", SpeedPhase::Running, 86.0, 132, true),
                ("132", SpeedPhase::Running, 132.0, 132, true),
                ("212", SpeedPhase::Running, 212.0, 212, true),
                ("collapsed-86", SpeedPhase::Running, 86.0, 132, false),
            ] {
                state.expanded = expanded;
                state.speed = SpeedView::sample(phase, value, today_best);
                let layout = state.layout();
                let width = scale(layout.width, dpi);
                let height = scale(layout.height, dpi);
                let buffer = CompatibleBuffer::create(screen, width, height)
                    .ok_or("CreateCompatibleBitmap failed")?;
                paint_surface(buffer.memory, &rect(0, 0, width, height), dpi, state);
                let file = format!("{theme_name}-speed-{name}-{variant}-{dpi}dpi.bmp");
                save_native_bitmap(&directory.join(&file), screen, &buffer, width, height)?;
                manifest.push(serde_json::json!({
                    "file": file, "dpi": dpi, "width": width, "height": height,
                    "theme": theme_name, "state": format!("speed {name} {variant}"),
                    "renderer": "production paint_surface / Win32 GDI"
                }));
            }
        }
    }
    (state.theme, state.expanded, state.speed, state.speed_looks) = saved;
    Ok(())
}

/// Every skin in both tones (docs/154), with the skin's own speed panel and with the dot matrix:
/// both modes, idle, and collapsed, at 100% and 150%, painted by the production `paint_surface`.
fn export_skins(
    directory: &std::path::Path,
    screen: HDC,
    state: &mut WindowState,
    manifest: &mut Vec<serde_json::Value>,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    use ime_preferences_windows::{SKINS, SPEED_STYLE_MATRIX, SpeedPanel, default_speed_style};
    const NAMES: [&str; SKINS as usize] = ["cosmic", "plain", "frost", "ink"];
    let saved = (
        state.theme,
        state.skin,
        state.expanded,
        state.mode,
        state.speed,
        state.speed_looks,
    );
    state.hovered = None;
    state.pressed_at = None;
    for dpi in [96, 144] {
        state.prepare_dpi(dpi);
        for skin in 0..SKINS {
            state.skin = skin;
            for (theme_name, theme) in [("light", Theme::Light), ("dark", Theme::Dark)] {
                state.theme = theme;
                let dark = theme == Theme::Dark;
                for (panel_name, style) in [
                    ("own", default_speed_style(skin, dark)),
                    ("matrix", SPEED_STYLE_MATRIX),
                ] {
                    let panel = SpeedPanel {
                        style,
                        ..SpeedPanel::default()
                    };
                    state.speed_looks[usize::from(dark)] =
                        speed_readout::look_for(&panel, dark, skin);
                    for (variant, mode, expanded, phase, value, today_best) in [
                        (
                            "chinese-86",
                            PreviewMode::Chinese,
                            true,
                            SpeedPhase::Running,
                            86.0,
                            132,
                        ),
                        (
                            "english-168",
                            PreviewMode::Direct,
                            true,
                            SpeedPhase::Running,
                            168.0,
                            168,
                        ),
                        ("idle", PreviewMode::Chinese, true, SpeedPhase::Off, 0.0, 0),
                        (
                            "collapsed-86",
                            PreviewMode::Chinese,
                            false,
                            SpeedPhase::Running,
                            86.0,
                            132,
                        ),
                        (
                            "collapsed-english-212",
                            PreviewMode::Direct,
                            false,
                            SpeedPhase::Running,
                            212.0,
                            212,
                        ),
                    ] {
                        state.mode = mode;
                        state.full_width_punctuation = mode == PreviewMode::Chinese;
                        state.expanded = expanded;
                        state.speed = SpeedView::sample(phase, value, today_best);
                        let layout = state.layout();
                        let width = scale(layout.width, dpi);
                        let height = scale(layout.height, dpi);
                        let buffer = CompatibleBuffer::create(screen, width, height)
                            .ok_or("CreateCompatibleBitmap failed")?;
                        paint_surface(buffer.memory, &rect(0, 0, width, height), dpi, state);
                        let name = NAMES[usize::from(skin)];
                        let file =
                            format!("skin-{name}-{theme_name}-{panel_name}-{variant}-{dpi}dpi.bmp");
                        save_native_bitmap(&directory.join(&file), screen, &buffer, width, height)?;
                        manifest.push(serde_json::json!({
                            "file": file, "dpi": dpi, "width": width, "height": height,
                            "theme": theme_name, "skin": name,
                            "state": format!("skin {name} {panel_name} {variant}"),
                            "renderer": "production paint_surface / Win32 GDI"
                        }));
                    }
                }
            }
        }
    }
    (
        state.theme,
        state.skin,
        state.expanded,
        state.mode,
        state.speed,
        state.speed_looks,
    ) = saved;
    Ok(())
}

fn export_quick_menu_and_speed_card(
    directory: &std::path::Path,
    screen: HDC,
    state: &mut WindowState,
    manifest: &mut Vec<serde_json::Value>,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    use ime_preferences_windows::SKINS;
    const NAMES: [&str; SKINS as usize] = ["cosmic", "plain", "frost", "ink"];
    let saved = (
        state.skin,
        state.theme,
        state.mode,
        state.full_width_punctuation,
    );
    state.mode = PreviewMode::Chinese;
    state.full_width_punctuation = true;
    for dpi in [96, 144] {
        for skin_id in 0..SKINS {
            state.skin = skin_id;
            for (theme_name, theme) in [("light", Theme::Light), ("dark", Theme::Dark)] {
                state.theme = theme;
                let model = build_quick_menu_model(state);
                let mw = scale(status_bar_menu::QUICK_MENU_WIDTH, dpi);
                let mh = scale(status_bar_menu::quick_menu_height(model.preview_mode), dpi);
                let mbuf = CompatibleBuffer::create(screen, mw, mh)
                    .ok_or("CreateCompatibleBitmap failed for quick menu")?;
                status_bar_menu::paint_quick_menu_surface(
                    mbuf.memory,
                    rect(0, 0, mw, mh),
                    dpi,
                    &model,
                    Some(QuickMenuAction::OpenSettings),
                );
                let mfile = format!("quick-menu-{}-{theme_name}-{dpi}dpi.bmp", NAMES[usize::from(skin_id)]);
                save_native_bitmap(&directory.join(&mfile), screen, &mbuf, mw, mh)?;
                manifest.push(serde_json::json!({
                    "file": mfile, "dpi": dpi, "width": mw, "height": mh,
                    "theme": theme_name, "skin": NAMES[usize::from(skin_id)],
                    "state": "quick-menu", "renderer": "DIB anti-aliased quick menu"
                }));

                let card = build_speed_card_model(state);
                let cw = scale(status_bar_menu::SPEED_CARD_WIDTH, dpi);
                let ch = scale(status_bar_menu::SPEED_CARD_HEIGHT, dpi);
                let cbuf = CompatibleBuffer::create(screen, cw, ch)
                    .ok_or("CreateCompatibleBitmap failed for speed card")?;
                status_bar_menu::paint_speed_card_surface(
                    cbuf.memory,
                    rect(0, 0, cw, ch),
                    dpi,
                    &card,
                );
                let cfile = format!("speed-card-{}-{theme_name}-{dpi}dpi.bmp", NAMES[usize::from(skin_id)]);
                save_native_bitmap(&directory.join(&cfile), screen, &cbuf, cw, ch)?;
                manifest.push(serde_json::json!({
                    "file": cfile, "dpi": dpi, "width": cw, "height": ch,
                    "theme": theme_name, "skin": NAMES[usize::from(skin_id)],
                    "state": "speed-card", "renderer": "DIB anti-aliased hover speed card"
                }));
            }
        }
    }
    (
        state.skin,
        state.theme,
        state.mode,
        state.full_width_punctuation,
    ) = saved;
    Ok(())
}

fn check_native_font(
    dc: HDC,
    dpi: u32,
) -> std::result::Result<serde_json::Value, Box<dyn std::error::Error>> {
    use windows::Win32::Graphics::Gdi::{
        GGI_MARK_NONEXISTING_GLYPHS, GetGlyphIndicesW, GetTextFaceW, GetTextMetricsW, TEXTMETRICW,
    };
    let font = create_label_font(dpi, 16, FW_NORMAL.0 as i32, w!("Microsoft YaHei UI"));
    if font.is_invalid() {
        return Err("Native label font failed to load".into());
    }
    let mut face = [0_u16; 128];
    let mut metrics = TEXTMETRICW::default();
    let mut glyphs = [0_u16; 2];
    let valid_metrics = unsafe {
        let old = SelectObject(dc, HGDIOBJ(font.0));
        GetTextFaceW(dc, Some(&mut face));
        let valid_metrics = GetTextMetricsW(dc, &raw mut metrics).as_bool();
        GetGlyphIndicesW(
            dc,
            w!("拼音"),
            2,
            glyphs.as_mut_ptr(),
            GGI_MARK_NONEXISTING_GLYPHS,
        );
        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(font.0));
        valid_metrics
    };
    let character_height = metrics.tmHeight - metrics.tmInternalLeading;
    if !valid_metrics || character_height != scale(16, dpi) || glyphs.contains(&u16::MAX) {
        return Err(format!(
            "Native font/DPI mismatch at {dpi}: height={character_height}, glyphs={glyphs:?}"
        )
        .into());
    }
    Ok(
        serde_json::json!({"dpi": dpi, "face": String::from_utf16_lossy(&face[..face.iter().position(|ch| *ch == 0).unwrap_or(face.len())]), "character_height": character_height, "glyphs": glyphs}),
    )
}

fn save_native_bitmap(
    path: &std::path::Path,
    dc: HDC,
    buffer: &CompatibleBuffer,
    width: i32,
    height: i32,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GetDIBits,
    };
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pixels = vec![0_u8; width as usize * height as usize * 4];
    // GetDIBits requires the bitmap to be unselected from its memory DC.
    let lines = unsafe {
        SelectObject(buffer.memory, buffer.old_bitmap);
        let lines = GetDIBits(
            dc,
            buffer.bitmap,
            0,
            height as u32,
            Some(pixels.as_mut_ptr().cast()),
            &raw mut info,
            DIB_RGB_COLORS,
        );
        SelectObject(buffer.memory, HGDIOBJ(buffer.bitmap.0));
        lines
    };
    if lines != height {
        return Err("GetDIBits failed".into());
    }
    let mut bmp = Vec::with_capacity(54 + pixels.len());
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(54_u32 + pixels.len() as u32).to_le_bytes());
    bmp.extend_from_slice(&[0; 4]);
    bmp.extend_from_slice(&54_u32.to_le_bytes());
    bmp.extend_from_slice(&40_u32.to_le_bytes());
    bmp.extend_from_slice(&width.to_le_bytes());
    bmp.extend_from_slice(&(-height).to_le_bytes());
    bmp.extend_from_slice(&1_u16.to_le_bytes());
    bmp.extend_from_slice(&32_u16.to_le_bytes());
    bmp.extend_from_slice(&[0; 24]);
    bmp.extend_from_slice(&pixels);
    std::fs::write(path, bmp)?;
    Ok(())
}

fn native_interaction_check(
    instance: HINSTANCE,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    // A hidden window exercises actual window messages without taking focus or
    // sending keys/mouse input to any user application or installed IME session.
    let class = WNDCLASSW {
        style: CS_DBLCLKS,
        lpfnWndProc: Some(status_bar_wnd_proc),
        hInstance: instance,
        lpszClassName: CLASS_NAME,
        ..Default::default()
    };
    if unsafe { RegisterClassW(&class) } == 0 {
        return Err(Box::new(Error::from_thread()));
    }
    let window = ToolbarWindow::new(WindowState::new(instance, UiSource::Preview));
    let create = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0),
            CLASS_NAME,
            w!("Native status bar check"),
            WS_POPUP,
            0,
            0,
            248,
            40,
            None,
            None,
            Some(instance),
            Some(window.create_param()),
        )
    };
    let hwnd = match create {
        Ok(hwnd) => hwnd,
        Err(error) => {
            let _ = unsafe { UnregisterClassW(CLASS_NAME, Some(instance)) };
            return Err(Box::new(error));
        }
    };
    // Each look at the state is a short borrow: a held one would have the window note the
    // messages below instead of acting on them.
    let state = || window.state.borrow();
    let result = (|| {
        use windows::Win32::UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GetWindowLongPtrW, SendMessageW,
        };
        let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        if style & WS_EX_NOACTIVATE.0 == 0 {
            return Err("NOACTIVATE missing".into());
        }
        let activation = unsafe { SendMessageW(hwnd, WM_MOUSEACTIVATE, None, None) };
        if activation.0 != MA_NOACTIVATE as isize {
            return Err("Window can steal input focus".into());
        }
        let dpi = dpi(hwnd);
        let click = |x, y| {
            let point = LPARAM(((scale(y, dpi) as u32) << 16 | scale(x, dpi) as u32) as isize);
            unsafe {
                SendMessageW(hwnd, WM_MOUSEMOVE, None, Some(point));
                SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(point));
                SendMessageW(hwnd, WM_LBUTTONUP, None, Some(point));
            }
        };
        click(44, 18);
        if state().mode != PreviewMode::Direct {
            return Err("Mode click failed".into());
        }
        click(80, 18);
        if state().mode != PreviewMode::Chinese {
            return Err("Mode label click failed".into());
        }
        let layout = state().layout();
        let center = |area: RECT| ((area.left + area.right) / 2, 18);
        let (x, y) = center(layout.speed);
        click(x, y);
        let unchanged = {
            let state = state();
            state.expanded && state.mode == PreviewMode::Chinese && state.full_width_punctuation
        };
        if !unchanged {
            return Err("Speed panel click changed the toolbar".into());
        }
        let (x, y) = center(layout.punctuation);
        click(x, y);
        if state().full_width_punctuation {
            return Err("Punctuation click failed".into());
        }
        if hover_target(
            &layout,
            true,
            POINT {
                x: layout.width - 4,
                y: 18,
            },
        )
        .is_some()
        {
            return Err("Something still answers past the settings button".into());
        }
        apply_quick_menu_action(hwnd, &window, QuickMenuAction::ToggleCollapse, HWND::default());
        if state().expanded {
            return Err("Collapse failed".into());
        }
        // Micro-bean single-click arms debounce timer -> timer toggles CN/EN; double-click expands.
        click(38, 18);
        unsafe {
            SendMessageW(hwnd, WM_TIMER, Some(WPARAM(BEAN_CLICK_TIMER_ID)), None);
        }
        if state().expanded || state().mode != PreviewMode::Direct {
            return Err("Micro-bean single-click CN/EN toggle failed".into());
        }
        click(38, 18);
        let dbl_pt = LPARAM(((scale(18, dpi) as u32) << 16 | scale(38, dpi) as u32) as isize);
        unsafe {
            SendMessageW(hwnd, WM_LBUTTONDBLCLK, None, Some(dbl_pt));
        }
        if !state().expanded || state().mode != PreviewMode::Direct {
            return Err("Micro-bean double-click expand failed".into());
        }
        check_toolbar_items(hwnd, &window, dpi)?;
        if unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return Err("Resizing unexpectedly showed the hidden window".into());
        }
        // A click with no authenticated frontend target must not claim success.
        window.state.borrow_mut().source = UiSource::Live(FrontendRegistry::default());
        let original_mode = state().mode;
        click(44, 18);
        if state().mode != original_mode {
            return Err("Rejected mouse command changed the displayed mode".into());
        }
        window.state.borrow_mut().source = UiSource::Preview;
        for expected in [true, false] {
            apply_quick_menu_action(
                hwnd,
                &window,
                QuickMenuAction::ToggleTraditional,
                HWND::default(),
            );
            if state().traditional != expected {
                return Err("Traditional output quick menu action did not toggle".into());
            }
        }
        for skin_id in 0..ime_preferences_windows::SKINS {
            apply_quick_menu_action(
                hwnd,
                &window,
                QuickMenuAction::SelectSkin(skin_id),
                HWND::default(),
            );
            if state().skin != skin_id {
                return Err("Quick menu skin switch failed".into());
            }
        }
        unsafe {
            SendMessageW(hwnd, WM_MOUSELEAVE, None, None);
        }
        if state().hovered.is_some() {
            return Err("Hover reset failed".into());
        }
        for target_dpi in [96, 120, 144, 168, 192] {
            window.state.borrow_mut().prepare_dpi(target_dpi);
            if state().icons.dpi != target_dpi {
                return Err("DPI refresh failed".into());
            }
        }
        Ok(())
    })();
    unsafe {
        let _ = DestroyWindow(hwnd);
        let _ = UnregisterClassW(CLASS_NAME, Some(instance));
    }
    result
}

/// Hides and restores each of the five items through the menu, with the window parked against the
/// right edge of its work area: the width follows docs/121 and docs/123, the right edge stays put,
/// and every shown item still answers at its centre.
fn check_toolbar_items(
    hwnd: HWND,
    toolbar: &ToolbarWindow,
    dpi: u32,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(40),
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return Err("GetMonitorInfoW failed".into());
    }
    let window = || {
        let mut window = RECT::default();
        let _ = unsafe { GetWindowRect(hwnd, &mut window) };
        window
    };
    let start = window();
    let punctuation_mode = toolbar.state.borrow().full_width_punctuation;
    let right = info.rcWork.right - 24;
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            None,
            right - (start.right - start.left),
            info.rcWork.bottom - 88,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOZORDER | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE,
        )
    };
    for (items, width) in [
        (
            ToolbarItems {
                punctuation: false,
                ..ToolbarItems::ALL
            },
            242,
        ),
        (
            ToolbarItems {
                speed: false,
                punctuation: false,
                ..ToolbarItems::ALL
            },
            147,
        ),
        (
            ToolbarItems {
                speed: false,
                ..ToolbarItems::ALL
            },
            185,
        ),
        (ToolbarItems::ALL, 280),
        (
            ToolbarItems {
                mode_icon: false,
                ..ToolbarItems::ALL
            },
            254,
        ),
        (
            ToolbarItems {
                mode_icon: false,
                mode_text: false,
                ..ToolbarItems::ALL
            },
            203,
        ),
        (
            ToolbarItems {
                mode_icon: false,
                mode_text: false,
                settings: false,
                ..ToolbarItems::ALL
            },
            171,
        ),
        (
            ToolbarItems {
                mode_text: false,
                settings: false,
                ..ToolbarItems::ALL
            },
            202,
        ),
        (
            ToolbarItems {
                settings: false,
                ..ToolbarItems::ALL
            },
            248,
        ),
        (ToolbarItems::ALL, 280),
    ] {
        set_toolbar_items(hwnd, toolbar, items);
        let state = toolbar.state.borrow();
        let now = window();
        if state.chosen_items() != items
            || state.full_width_punctuation != punctuation_mode
            || now.right - now.left != scale(width, dpi)
            || now.right != right
        {
            return Err(format!(
                "Toolbar-items {:?} gave width {} (expected {})",
                state.chosen_items(),
                now.right - now.left,
                scale(width, dpi)
            )
            .into());
        }
        let layout = state.layout();
        let centre = |area: RECT| POINT {
            x: (area.left + area.right) / 2,
            y: 18,
        };
        for (area, target) in [
            (layout.mode, HoverTarget::Mode),
            (layout.label, HoverTarget::Mode),
            (layout.punctuation, HoverTarget::Punctuation),
            (layout.settings, HoverTarget::Settings),
        ] {
            if shown(area) && hover_target(&layout, true, centre(area)) != Some(target) {
                return Err(format!("{target:?} did not follow the toolbar items").into());
            }
        }
    }
    Ok(())
}
