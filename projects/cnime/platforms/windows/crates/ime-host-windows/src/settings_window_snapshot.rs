// Included only by the isolated preview binary.
pub(crate) fn export_pages(
    service: Arc<SettingsService>,
    directory: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(directory)?;
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let hwnd = open_impl(service.clone(), false, false)?;
    let result = (|| {
        let owner = unsafe { model(hwnd) }.ok_or("settings model unavailable")?;
        let mut captures = Vec::new();
        {
            let state = owner.borrow();
            let dc = unsafe { GetDC(Some(hwnd)) };
            let old = unsafe { SelectObject(dc, HGDIOBJ(state.font.0)) };
            let mut face = [0_u16; 128];
            unsafe {
                GetTextFaceW(dc, Some(&mut face));
                SelectObject(dc, old);
                ReleaseDC(Some(hwnd), dc);
            }
            println!(
                "Native settings font: {}",
                String::from_utf16_lossy(
                    &face[..face.iter().position(|c| *c == 0).unwrap_or(face.len())]
                )
            );
        }
        let mut baseline = Configuration::default();
        baseline.revision = service.snapshot().revision;
        baseline.preferences.general.remember_app_mode = true;
        service.save(baseline)?;
        for (name, theme) in [("dark", 2), ("light", 1)] {
            service.change("preferences.appearance.theme", json!(theme))?;
            for page in 0..TABS.len() {
                {
                    let mut state = owner.borrow_mut();
                    state.config = service.snapshot();
                    state.page = page;
                    state.layout();
                }
                let state = owner.borrow();
                let path = directory.join(format!("{name}-{}.bmp", page + 1));
                capture_client(&state, &path)?;
                captures.push(json!({"theme":name,"page":TABS[page],"file":path.file_name().unwrap().to_string_lossy(),"logical_width":state.width,"logical_height":state.height,"dpi":state.dpi}));
            }
        }
        // The advanced input options (correction, fuzzy pinyin, enhanced model) unfold in place.
        {
            let mut state = owner.borrow_mut();
            state.config = service.snapshot();
            state.page = SettingsTab::General.index();
            state.advanced = true;
            state.layout();
        }
        {
            let state = owner.borrow();
            let path = directory.join("light-2-advanced.bmp");
            capture_client(&state, &path)?;
            captures.push(json!({"theme":"light","page":format!("{}（高级输入选项）", SettingsTab::General.title()),"file":path.file_name().unwrap().to_string_lossy(),"logical_width":state.width,"logical_height":state.height,"dpi":state.dpi}));
        }
        {
            let mut state = owner.borrow_mut();
            state.advanced = false;
            state.layout();
        }
        // Custom speed-panel colours on both toolbar themes add a swatch row each (docs/122).
        {
            let mut custom = service.snapshot();
            for (dark, panel) in [
                (false, &mut custom.preferences.appearance.speed_light),
                (true, &mut custom.preferences.appearance.speed_dark),
            ] {
                *panel = SpeedPanel {
                    style: SPEED_STYLE_CUSTOM,
                    base: panel.style,
                    colors: preset_colors(panel.style, dark),
                };
            }
            service.save(custom)?;
            let mut state = owner.borrow_mut();
            state.config = service.snapshot();
            state.page = SettingsTab::Appearance.index();
            state.layout();
        }
        {
            let state = owner.borrow();
            let path = directory.join("light-1-speed-custom.bmp");
            capture_client(&state, &path)?;
            captures.push(json!({"theme":"light","page":format!("{}（测速读数板自定义）", SettingsTab::Appearance.title()),"file":path.file_name().unwrap().to_string_lossy(),"logical_width":state.width,"logical_height":state.height,"dpi":state.dpi}));
        }
        {
            let mut restored = service.snapshot();
            restored.preferences.appearance.speed_light = SpeedPanel::preset(0);
            restored.preferences.appearance.speed_dark = SpeedPanel::preset(3);
            service.save(restored)?;
            let mut state = owner.borrow_mut();
            state.config = service.snapshot();
            state.layout();
        }
        verify_paint_lifecycle(hwnd, &owner)?;
        capture_switch_states(&owner, directory)?;
        snapshot_bitmap(&directory.join("scroll-transform.bmp"), 96, 96, |dc| {
            fill(dc, rect(0, 0, 96, 96), rgb(38, 38, 38));
            unsafe {
                let _ = SetViewportOrgEx(dc, 13, 11, None);
            }
            rounded(
                dc,
                rect(20, 20, 60, 60),
                8,
                rgb(255, 255, 255),
                rgb(255, 255, 255),
            );
            unsafe {
                let _ = SetViewportOrgEx(dc, 0, 0, None);
            }
            if unsafe { GetPixel(dc, 38, 45) } != rgb(255, 255, 255)
                || unsafe { GetPixel(dc, 78, 45) } != rgb(38, 38, 38)
            {
                return Err(
                    "antialiased shapes did not honor the scroll origin exactly once".into(),
                );
            }
            Ok(())
        })?;
        // Exercise the real command bindings using an isolated durable store.
        {
            let mut baseline = service.snapshot();
            baseline.traditional = false;
            baseline.preferences.general.remember_app_mode = false;
            service.save(baseline)?;
            let mut state = owner.borrow_mut();
            state.config = service.snapshot();
            state.page = SettingsTab::General.index();
            state.layout();
            let traditional = state
                .controls
                .iter()
                .find(|b| matches!(b.kind, BindingKind::Radio(true)))
                .unwrap()
                .clone();
            command(&mut state, traditional, BN_CLICKED as u16)?;
            if !service.snapshot().traditional {
                return Err("traditional radio did not persist".into());
            }
            let remember = state
                .controls
                .iter()
                .find(|b| {
                    matches!(
                        b.kind,
                        BindingKind::Toggle("preferences.general.remember_app_mode")
                    )
                })
                .unwrap()
                .clone();
            command(&mut state, remember, BN_CLICKED as u16)?;
            if !service.snapshot().preferences.general.remember_app_mode {
                return Err("remember mode switch did not persist".into());
            }
            state.page = SettingsTab::Appearance.index();
            state.layout();
            let page_size = state
                .controls
                .iter()
                .find(|b| {
                    matches!(
                        b.kind,
                        BindingKind::Choice("preferences.appearance.page_size", _)
                    )
                })
                .unwrap()
                .clone();
            if let BindingKind::Choice(key, values) = page_size.kind {
                choose_value(&mut state, key, &values, 3)?;
            }
            if service.snapshot().preferences.appearance.page_size != 9 {
                return Err("page size did not persist".into());
            }
        }
        // Resizing must keep the editor HWND (and any active IME composition), draft,
        // and the entire form reachable within its scrollable client area.
        {
            let mut state = owner.borrow_mut();
            state.page = 3;
            state.config = service.snapshot();
            state.layout();
            let edits: Vec<_> = state
                .controls
                .iter()
                .filter(|b| matches!(b.kind, BindingKind::Text))
                .map(|b| b.hwnd)
                .collect();
            unsafe {
                SetWindowTextW(edits[0], w!("draft"))?;
                SetWindowTextW(edits[1], w!("正在编辑的短语"))?;
            }
            unsafe {
                SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    scale(640, state.dpi),
                    scale(460, state.dpi),
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                )?;
            }
            state.layout();
            let after: Vec<_> = state
                .controls
                .iter()
                .filter(|b| matches!(b.kind, BindingKind::Text))
                .map(|b| b.hwnd)
                .collect();
            if edits != after || control_text(after[1]) != "正在编辑的短语" {
                return Err("resizing replaced an active edit control or draft".into());
            }
            if state.width <= state.visible_width || state.height <= state.visible_height {
                return Err("small window lost its scrollable area".into());
            }
            capture_client(&state, &directory.join("small-window-top.bmp"))?;
            state.scroll(i32::MAX, i32::MAX);
            capture_client(&state, &directory.join("small-window-bottom.bmp"))?;
            if state.scroll_x + state.visible_width != state.width
                || state.scroll_y + state.visible_height != state.height
            {
                return Err("small window cannot reach end of form".into());
            }
        }
        if unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return Err("snapshot window unexpectedly visible".into());
        }
        std::fs::write(
            directory.join("native-settings-manifest.json"),
            serde_json::to_vec_pretty(
                &json!({"captures":captures,"bindings":"passed","tab_switches":210,"stable_tab_handles":true,"stable_font":true,"toggles_without_layout":true,"vector_antialiasing":rendering::vector_available(),"capture":"native parent renderer plus real child controls; no desktop capture"}),
            )?,
        )?;
        println!(
            "Captured {} native settings pages; controls and persistence passed.",
            TABS.len() * 2
        );
        Ok(())
    })();
    let _ = unsafe { DestroyWindow(hwnd) };
    result
}

fn capture_client(state: &Model, path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    snapshot_bitmap(
        path,
        scale(state.visible_width, state.dpi),
        scale(state.visible_height, state.dpi),
        |dc| {
            paint(dc, &PaintSnapshot::from(state));
            for control in &state.controls {
                if control.hwnd.is_invalid() {
                    return Err("native control creation failed".into());
                }
                let mut point = POINT::default();
                let mut bounds = RECT::default();
                unsafe {
                    let _ = ClientToScreen(control.hwnd, &raw mut point);
                    let _ = ScreenToClient(state.hwnd, &raw mut point);
                    let _ = GetClientRect(control.hwnd, &raw mut bounds);
                }
                if control.area.left < 0
                    || control.area.top < 0
                    || control.area.right > state.width
                    || control.area.bottom > state.height
                {
                    return Err(
                        format!("control outside scrollable area: {}", control.label).into(),
                    );
                }
                let saved = unsafe { SaveDC(dc) };
                unsafe {
                    let _ = SetViewportOrgEx(dc, point.x, point.y, None);
                }
                if matches!(
                    control.kind,
                    BindingKind::Toggle(_)
                        | BindingKind::Radio(_)
                        | BindingKind::Tab(_)
                        | BindingKind::Action(_)
                        | BindingKind::Choice(_, _)
                        | BindingKind::Skin(_)
                        | BindingKind::Color(_, _)
                ) {
                    let item = DRAWITEMSTRUCT {
                        CtlID: control.id as u32,
                        hwndItem: control.hwnd,
                        hDC: dc,
                        rcItem: bounds,
                        itemState: if unsafe {
                            windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(control.hwnd)
                        }
                        .as_bool()
                        {
                            Default::default()
                        } else {
                            ODS_DISABLED
                        },
                        ..Default::default()
                    };
                    draw_control(&PaintSnapshot::from(state), &item);
                } else {
                    unsafe {
                        SendMessageW(
                            control.hwnd,
                            WM_PRINT,
                            Some(WPARAM(dc.0 as usize)),
                            Some(LPARAM(
                                (PRF_CLIENT | PRF_CHILDREN | PRF_ERASEBKGND | PRF_NONCLIENT)
                                    as isize,
                            )),
                        );
                    }
                }
                unsafe {
                    let _ = RestoreDC(dc, saved);
                }
            }
            Ok(())
        },
    )
}
fn snapshot_bitmap(
    path: &std::path::Path,
    width: i32,
    height: i32,
    draw: impl FnOnce(HDC) -> Result<(), Box<dyn std::error::Error>>,
) -> Result<(), Box<dyn std::error::Error>> {
    let screen = unsafe { GetDC(None) };
    let dc = unsafe { CreateCompatibleDC(Some(screen)) };
    let bitmap = unsafe { CreateCompatibleBitmap(screen, width, height) };
    if screen.is_invalid() || dc.is_invalid() || bitmap.is_invalid() {
        return Err("native snapshot allocation failed".into());
    }
    let old = unsafe { SelectObject(dc, HGDIOBJ(bitmap.0)) };
    let drawn = draw(dc);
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
    unsafe {
        SelectObject(dc, old);
        GetDIBits(
            screen,
            bitmap,
            0,
            height as u32,
            Some(pixels.as_mut_ptr().cast()),
            &raw mut info,
            DIB_RGB_COLORS,
        );
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
    }
    drawn?;
    let mut bmp = Vec::with_capacity(54 + pixels.len());
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(54 + pixels.len() as u32).to_le_bytes());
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

fn pump_preview_messages() {
    let mut msg = MSG::default();
    while unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
fn verify_paint_lifecycle(
    hwnd: HWND,
    owner: &Rc<ModelCell>,
) -> Result<(), Box<dyn std::error::Error>> {
    if unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32 & WS_EX_COMPOSITED.0 == 0 {
        return Err("descendants are not composited".into());
    }
    if !rendering::vector_available() {
        return Err("antialiased vector renderer is unavailable".into());
    }
    let (font, tabs) = {
        let state = owner.borrow();
        (
            state.font,
            state
                .controls
                .iter()
                .filter(|b| matches!(b.kind, BindingKind::Tab(_)))
                .map(|b| b.hwnd)
                .collect::<Vec<_>>(),
        )
    };
    let handles_before = unsafe {
        windows::Win32::System::Threading::GetGuiResources(
            windows::Win32::System::Threading::GetCurrentProcess(),
            windows::Win32::System::Threading::GR_GDIOBJECTS,
        )
    };
    for index in 0..210 {
        let page = index % TABS.len();
        unsafe {
            SendMessageW(hwnd, WM_COMMAND, Some(WPARAM(100 + page)), None);
        }
        pump_preview_messages();
        let state = owner.borrow();
        if state.page != page || state.font != font {
            return Err("tab switch failed or recreated its font".into());
        }
        for (index, tab) in tabs.iter().enumerate() {
            if state
                .controls
                .iter()
                .find(|b| matches!(b.kind,BindingKind::Tab(i) if i==index))
                .map(|b| b.hwnd)
                != Some(*tab)
            {
                return Err("tab switch replaced persistent tab controls".into());
            }
        }
        if unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return Err("redraw transaction exposed hidden preview".into());
        }
        if state
            .controls
            .iter()
            .any(|b| unsafe { GetWindowLongW(b.hwnd, GWL_STYLE) } as u32 & WS_VISIBLE.0 == 0)
        {
            return Err("a control remained frozen after layout".into());
        }
    }
    let handles_after = unsafe {
        windows::Win32::System::Threading::GetGuiResources(
            windows::Win32::System::Threading::GetCurrentProcess(),
            windows::Win32::System::Threading::GR_GDIOBJECTS,
        )
    };
    if handles_after > handles_before + 2 {
        return Err("GDI resources accumulated across tab switches".into());
    }
    println!("Tab stress: 210 switches, GDI handles {handles_before} -> {handles_after}");
    unsafe {
        SendMessageW(
            hwnd,
            WM_COMMAND,
            Some(WPARAM(100 + SettingsTab::General.index())),
            None,
        );
    }
    pump_preview_messages();
    let (revision, id) = {
        let state = owner.borrow();
        (
            state.layout_revision,
            state
                .controls
                .iter()
                .find(|b| {
                    matches!(
                        b.kind,
                        BindingKind::Toggle("preferences.general.remember_app_mode")
                    )
                })
                .unwrap()
                .id,
        )
    };
    for _ in 0..2 {
        unsafe {
            SendMessageW(hwnd, WM_COMMAND, Some(WPARAM(id as usize)), None);
        }
        pump_preview_messages();
    }
    if owner.borrow().layout_revision != revision {
        return Err("a boolean change rebuilt the form".into());
    }
    rendering::focus_cues(hwnd, false);
    if unsafe { SendMessageW(hwnd, WM_QUERYUISTATE, None, None) }.0 as u32 & UISF_HIDEFOCUS == 0 {
        return Err("mouse focus was not hidden".into());
    }
    rendering::focus_cues(hwnd, true);
    if unsafe { SendMessageW(hwnd, WM_QUERYUISTATE, None, None) }.0 as u32 & UISF_HIDEFOCUS != 0 {
        return Err("keyboard focus cues were lost".into());
    }
    rendering::focus_cues(hwnd, false);
    Ok(())
}
fn capture_switch_states(
    owner: &Rc<ModelCell>,
    directory: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut state = owner.borrow_mut();
    let original = state.config.clone();
    let original_dpi = state.dpi;
    state.page = SettingsTab::General.index();
    state.layout();
    let binding = state
        .controls
        .iter()
        .find(|b| {
            matches!(
                b.kind,
                BindingKind::Toggle("preferences.general.remember_app_mode")
            )
        })
        .unwrap()
        .clone();
    for dpi in [96, 120, 144, 192] {
        state.dpi = dpi;
        for (theme, dark) in [("dark", true), ("light", false)] {
            state.dark = dark;
            for (name, on, flags, hover) in [
                (
                    "on",
                    true,
                    windows::Win32::UI::Controls::ODS_FLAGS(ODS_FOCUS.0 | ODS_NOFOCUSRECT.0),
                    false,
                ),
                ("off", false, ODS_NOFOCUSRECT, false),
                ("hover", true, ODS_NOFOCUSRECT, true),
                (
                    "pressed",
                    true,
                    windows::Win32::UI::Controls::ODS_FLAGS(ODS_SELECTED.0 | ODS_NOFOCUSRECT.0),
                    true,
                ),
                ("keyboard", true, ODS_FOCUS, false),
                ("disabled", false, ODS_DISABLED, false),
            ] {
                state.config.preferences.general.remember_app_mode = on;
                unsafe {
                    SendMessageW(
                        binding.hwnd,
                        if hover {
                            WM_MOUSEMOVE
                        } else {
                            windows::Win32::UI::Controls::WM_MOUSELEAVE
                        },
                        Some(WPARAM(0)),
                        Some(LPARAM(0)),
                    );
                }
                snapshot_bitmap(
                    &directory.join(format!("switch-{theme}-{name}-{dpi}.bmp")),
                    scale(140, dpi),
                    scale(36, dpi),
                    |dc| {
                        let item = DRAWITEMSTRUCT {
                            CtlID: binding.id as u32,
                            hwndItem: binding.hwnd,
                            hDC: dc,
                            rcItem: rect(0, 0, scale(140, dpi), scale(36, dpi)),
                            itemState: flags,
                            ..Default::default()
                        };
                        draw_control(&PaintSnapshot::from(&*state), &item);
                        Ok(())
                    },
                )?;
            }
        }
    }
    state.config = original;
    state.dpi = original_dpi;
    state.dark = theme_dark(&state.config);
    Ok(())
}
