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
        native_interaction_check(instance)?;
        std::fs::write(
            directory.join("native-render-manifest.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "schema": "cnime-native-status-bar-visual-check-v1",
                "captures": manifest,
                "font_metrics": font_metrics,
                "interaction_check": "passed: mode, punctuation, collapse from the menu, expand, NOACTIVATE, DPI, hover reset, toolbar-items menu (hide each of the five items, right edge kept, targets follow), appearance menu choices and system override",
                "appearance_menu": ["跟随系统", "浅色模式", "深色模式"],
                "toolbar_items_menu": ["中/英图标", "模式文字（拼音/英文）", "输入测速", "标点按钮", "齿轮按钮", "今日 1,284 字 · 最高 96 字/分", "清空测速记录…"],
                "capture_boundary": "Actual GDI client rendering; excludes compositor shadow, desktop and live TIP session"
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

fn check_native_font(
    dc: HDC,
    dpi: u32,
) -> std::result::Result<serde_json::Value, Box<dyn std::error::Error>> {
    use windows::Win32::Graphics::Gdi::{
        GGI_MARK_NONEXISTING_GLYPHS, GetGlyphIndicesW, GetTextFaceW, GetTextMetricsW, TEXTMETRICW,
    };
    let font = create_user_label_font(
        dc,
        dpi,
        16,
        FW_SEMIBOLD.0 as i32,
        ime_preferences_windows::DEFAULT_FONT_FAMILY,
    );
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
        click(52, 20);
        if state().mode != PreviewMode::Direct {
            return Err("Mode click failed".into());
        }
        click(94, 20);
        if state().mode != PreviewMode::Chinese {
            return Err("Mode label click failed".into());
        }
        let layout = state().layout();
        let center = |area: RECT| ((area.left + area.right) / 2, 20);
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
        // docs/123: no collapse arrow; the menu collapses and nothing past the gear answers.
        if hover_target(
            &layout,
            true,
            POINT {
                x: layout.width - 4,
                y: 20,
            },
        )
        .is_some()
        {
            return Err("Something still answers past the settings button".into());
        }
        apply_menu_selection(hwnd, &window, MENU_COLLAPSE, HWND::default());
        if state().expanded {
            return Err("Collapse failed".into());
        }
        click(20, 20);
        if !state().expanded {
            return Err("Expand failed".into());
        }
        check_toolbar_items(hwnd, &window, dpi)?;
        if unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return Err("Resizing unexpectedly showed the hidden window".into());
        }
        // A click with no authenticated frontend target must not claim success.
        window.state.borrow_mut().source = UiSource::Live(FrontendRegistry::default());
        let original_mode = state().mode;
        click(52, 20);
        if state().mode != original_mode {
            return Err("Rejected mouse command changed the displayed mode".into());
        }
        window.state.borrow_mut().source = UiSource::Preview;
        for expected in [true, false] {
            apply_menu_selection(hwnd, &window, MENU_TRADITIONAL, HWND::default());
            let state = state();
            if state.traditional != expected {
                return Err("Traditional output menu did not toggle".into());
            }
            check_native_appearance_menu(&state)?;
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
        let user_preference_before = ThemePreference::load_from(APPEARANCE_KEY);
        for preference in [
            ThemePreference::Dark,
            ThemePreference::Light,
            ThemePreference::System,
        ] {
            apply_menu_selection(hwnd, &window, preference.menu_id(), HWND::default());
            unsafe {
                SendMessageW(hwnd, WM_SETTINGCHANGE, None, None);
            }
            let state = state();
            if state.theme_preference != preference
                || state.theme != preference.resolve(Theme::system())
            {
                return Err("Appearance menu did not apply/preserve the selected theme".into());
            }
            check_native_appearance_menu(&state)?;
        }
        if ThemePreference::load_from(APPEARANCE_KEY) != user_preference_before {
            return Err("Preview unexpectedly changed the user's appearance setting".into());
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
    // (menu entry, mode icon, mode text, speed, punctuation, gear, width)
    for (selection, icon, text, speed, punctuation, gear, width) in [
        (MENU_SHOW_PUNCTUATION, true, true, true, false, true, 264),
        (MENU_SHOW_SPEED, true, true, false, false, true, 168),
        (MENU_SHOW_PUNCTUATION, true, true, false, true, true, 216),
        (MENU_SHOW_SPEED, true, true, true, true, true, 312),
        (MENU_SHOW_MODE_ICON, false, true, true, true, true, 280),
        (MENU_SHOW_MODE_TEXT, false, false, true, true, true, 224),
        (MENU_SHOW_SETTINGS, false, false, true, true, false, 188),
        (MENU_SHOW_MODE_ICON, true, false, true, true, false, 224),
        (MENU_SHOW_MODE_TEXT, true, true, true, true, false, 276),
        (MENU_SHOW_SETTINGS, true, true, true, true, true, 312),
    ] {
        apply_menu_selection(hwnd, toolbar, selection, HWND::default());
        let state = toolbar.state.borrow();
        let now = window();
        let expected = ToolbarItems {
            mode_icon: icon,
            mode_text: text,
            speed,
            punctuation,
            settings: gear,
        };
        if state.chosen_items() != expected
            || state.full_width_punctuation != punctuation_mode
            || now.right - now.left != scale(width, dpi)
            || now.right != right
        {
            return Err(format!(
                "Toolbar-items menu {selection} gave {:?} at width {}",
                state.chosen_items(),
                now.right - now.left
            )
            .into());
        }
        check_native_appearance_menu(&state)?;
        let layout = state.layout();
        let centre = |area: RECT| POINT {
            x: (area.left + area.right) / 2,
            y: 20,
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

fn check_native_appearance_menu(
    state: &WindowState,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetMenuItemCount, GetMenuState, GetMenuStringW, GetSubMenu, MF_BYPOSITION, MF_GRAYED,
    };
    let menu = create_settings_menu(state)?;
    let result = (|| {
        let mut title = [0_u16; 32];
        let count =
            unsafe { GetMenuStringW(menu, MENU_TRADITIONAL, Some(&mut title), MF_BYCOMMAND) };
        let flags = unsafe { GetMenuState(menu, MENU_TRADITIONAL, MF_BYCOMMAND) };
        if String::from_utf16_lossy(&title[..count.max(0) as usize]) != "繁体输出"
            || flags == u32::MAX
            || (flags & MF_CHECKED.0 != 0) != state.traditional
        {
            return Err("Traditional output menu text/check state mismatch".into());
        }
        let count = unsafe { GetMenuStringW(menu, 6, Some(&mut title), MF_BYPOSITION) };
        if String::from_utf16_lossy(&title[..count.max(0) as usize]) != "工具条显示" {
            return Err("Settings menu has no toolbar-items submenu".into());
        }
        let items = unsafe { GetSubMenu(menu, 6) };
        if items.is_invalid() || unsafe { GetMenuItemCount(Some(items)) } != 8 {
            return Err("Toolbar-items submenu must have eight entries".into());
        }
        let summary = state.speed_summary().menu_line();
        for (id, expected, checked, enabled) in [
            (
                MENU_SHOW_MODE_ICON,
                "中/英图标",
                Some(state.mode_icon),
                true,
            ),
            (
                MENU_SHOW_MODE_TEXT,
                "模式文字（拼音/英文）",
                Some(state.mode_text),
                true,
            ),
            (MENU_SHOW_SPEED, "输入测速", Some(state.speedometer), true),
            (
                MENU_SHOW_PUNCTUATION,
                "标点按钮",
                Some(state.punctuation_button),
                true,
            ),
            (
                MENU_SHOW_SETTINGS,
                "齿轮按钮",
                Some(state.settings_button),
                true,
            ),
            (MENU_SPEED_SUMMARY, summary.as_str(), None, false),
            (MENU_CLEAR_SPEED, "清空测速记录…", None, true),
        ] {
            let mut text = [0_u16; 64];
            let flags = unsafe { GetMenuState(items, id, MF_BYCOMMAND) };
            let count = unsafe { GetMenuStringW(items, id, Some(&mut text), MF_BYCOMMAND) };
            if flags == u32::MAX
                || String::from_utf16_lossy(&text[..count.max(0) as usize]) != expected
                || checked.is_some_and(|on| (flags & MF_CHECKED.0 != 0) != on)
                || (flags & MF_GRAYED.0 == 0) != enabled
            {
                return Err(format!("Toolbar-items entry {id} text/check/enable mismatch").into());
            }
        }
        let count = unsafe { GetMenuStringW(menu, 7, Some(&mut title), MF_BYPOSITION) };
        if String::from_utf16_lossy(&title[..count.max(0) as usize]) != "外观" {
            return Err("Settings menu has no appearance submenu".into());
        }
        let appearance = unsafe { GetSubMenu(menu, 7) };
        if appearance.is_invalid() || unsafe { GetMenuItemCount(Some(appearance)) } != 3 {
            return Err("Appearance submenu must have three choices".into());
        }
        for (preference, expected) in [
            (ThemePreference::System, "跟随系统"),
            (ThemePreference::Light, "浅色模式"),
            (ThemePreference::Dark, "深色模式"),
        ] {
            let flags = unsafe { GetMenuState(appearance, preference.menu_id(), MF_BYCOMMAND) };
            let count = unsafe {
                GetMenuStringW(
                    appearance,
                    preference.menu_id(),
                    Some(&mut title),
                    MF_BYCOMMAND,
                )
            };
            if flags == u32::MAX
                || (flags & MF_CHECKED.0 != 0) != (preference == state.theme_preference)
                || String::from_utf16_lossy(&title[..count.max(0) as usize]) != expected
            {
                return Err("Appearance menu text/radio selection mismatch".into());
            }
        }
        Ok(())
    })();
    let _ = unsafe { DestroyMenu(menu) };
    result
}
