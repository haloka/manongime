// Actual visible native windows on an isolated, non-input desktop. No manual
// call to paint()/draw_control(): captures go through Windows HWND messages.
use std::sync::atomic::{AtomicBool, AtomicUsize};
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
const AUDIT_FRAME: u32 = WM_APP + 301;
thread_local! {static MODAL_AUDIT:RefCell<Option<ModalAudit>>=const{RefCell::new(None)};}
#[derive(Clone, Copy)]
enum AuditModal {
    Menu,
    FontPicker,
    Dialog(u16),
}
struct ModalAudit {
    directory: PathBuf,
    controls: Vec<HWND>,
    kind: AuditModal,
    select: Option<usize>,
    result: Option<Result<Value, String>>,
}

pub(crate) fn audit_window(
    service: Arc<SettingsService>,
    directory: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let faults_before = UI_FAULTS.load(Ordering::Relaxed);
    std::fs::create_dir_all(directory)?;
    let directory = directory.canonicalize()?;
    let original_directory = std::env::current_dir()?;
    let dialog_fixture = service.directory.join("dialog-fixture");
    std::fs::create_dir_all(&dialog_fixture)?;
    if !dialog_fixture.join("sample.json").exists() {
        std::fs::write(dialog_fixture.join("sample.json"), b"{}")?;
    }
    std::env::set_current_dir(dialog_fixture)?;
    let original = unsafe { GetThreadDesktop(GetCurrentThreadId()) }?;
    let name = wide(&format!(
        "CNIME-SettingsAudit-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    let desktop = unsafe {
        CreateDesktopW(
            PCWSTR(name.as_ptr()),
            None,
            None,
            DESKTOP_CONTROL_FLAGS(0),
            DESKTOP_CREATEWINDOW.0
                | DESKTOP_CREATEMENU.0
                | DESKTOP_READOBJECTS.0
                | DESKTOP_WRITEOBJECTS.0,
            None,
        )
    }?;
    unsafe {
        SetThreadDesktop(desktop)?;
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let recorded = Arc::clone(&calls);
    let undo_calls = Arc::new(AtomicUsize::new(0));
    let recorded_undo = Arc::clone(&undo_calls);
    let service = Arc::new(SettingsService {
        config: Arc::clone(&service.config),
        directory: service.directory.clone(),
        generation: "隔离窗口审计".into(),
        on_change: None,
        actions: Some(Arc::new(move |action| {
            if matches!(action,DataAction::UndoLearning) {recorded_undo.fetch_add(1,Ordering::SeqCst);}
            // The toolbar page reads today's totals on every layout; reading is not a data action.
            else if matches!(action,DataAction::TypingStatsSummary) {return Ok("今日 1,284 字，有效用时 21 分钟；今日最高 96 字/分；历史最高 132 字/分".into());}
            // So does the 关于 page with the phone-collaboration status.
            else if matches!(action,DataAction::PhoneLinkStatus) {return Ok("手机协同：已关闭，本机不开任何网络端口。".into());}
            else if matches!(action,DataAction::P2pCredentialsStatus) {return Ok("{\"needs_repairing\":false,\"status\":\"missing\",\"message\":\"\"}".into());}
            else if matches!(action,DataAction::PollPhonePairing) {return Ok("{\"state\":\"idle\"}".into());}
            else if matches!(action,DataAction::ListPairedPhones) {return Ok("[]".into());}
            else if matches!(action,DataAction::HubAccountStatus) {return Ok("{\"linked\":false,\"device_id_hex\":\"\",\"self_device_name\":\"PC\",\"hub_base_url\":\"https://imehub.socie.link\",\"stun_ipv4\":null,\"online_peers\":0,\"peers\":[],\"pending_lua\":null}".into());}
            else if matches!(action,DataAction::PollHubAccountLink) {return Ok("{\"state\":\"idle\"}".into());}
            else if matches!(action,DataAction::RefreshHubDirectory) {return Ok("{\"status\":\"not_linked\"}".into());}
            else {recorded.fetch_add(1, Ordering::SeqCst);}
            Ok("隔离测试".into())
        })),
    });
    let result = (|| {
        let mut cfg = service.snapshot();
        cfg.preferences.appearance.page_size = 5;
        // Custom speed-panel colours on the light toolbar show the swatch row (docs/122).
        cfg.preferences.appearance.speed_light = SpeedPanel {
            style: SPEED_STYLE_CUSTOM,
            base: 0,
            colors: preset_colors(0, false),
        };
        cfg.preferences.phrases = vec![Phrase {
            code: "test".into(),
            text: "隔离测试短语".into(),
        }];
        service.save(cfg)?;
        let hwnd = open_impl(Arc::clone(&service), false, false)?;
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            let _ = SetWindowSubclass(hwnd, Some(audit_subclass), 301, 0);
        }
        pump_preview_messages();
        let owner = unsafe { model(hwnd) }.ok_or("missing settings state")?;
        let mut reports = Vec::new();
        let mut pages = 0;
        for (theme, value) in [("dark", 2), ("light", 1)]
            .into_iter()
            .filter(|_| std::env::var_os("CNIME_AUDIT_SELECTION_ONLY").is_none())
        {
            service.change("preferences.appearance.theme", json!(value))?;
            {
                let mut state = owner.borrow_mut();
                state.config = service.snapshot();
                state.layout();
            }
            pump_preview_messages();
            for page in 0..TABS.len() {
                unsafe {
                    SendMessageW(hwnd, WM_COMMAND, Some(WPARAM(100 + page)), None);
                }
                pump_preview_messages();
                let controls = owner
                    .borrow()
                    .controls
                    .iter()
                    .filter(|b| !matches!(b.kind, BindingKind::Text | BindingKind::List))
                    .map(|b| b.hwnd)
                    .collect::<Vec<_>>();
                let before = probe_native_controls(
                    &controls,
                    &directory.join(format!("{theme}-page-{page}")),
                )?;
                if before["blank_controls"] != 0 {
                    return Err(format!("blank controls when opening page {page}").into());
                }
                capture_native_window(hwnd, &directory.join(format!("{theme}-page-{page}.bmp")))?;
                {
                    let _mutation = owner.borrow_mut();
                    let busy = probe_native_controls(
                        &controls,
                        &directory.join(format!("{theme}-busy-{page}")),
                    )?;
                    if busy["blank_controls"] != 0 {
                        return Err("painting still depends on mutable controller access".into());
                    }
                }
                pages += 1;
                if page==4 {
                    let id=owner.borrow().controls.iter().find(|b|matches!(b.kind,BindingKind::Action(16))).ok_or("undo learning control missing")?.id;
                    let before=undo_calls.load(Ordering::SeqCst);
                    unsafe {SendMessageW(hwnd,WM_COMMAND,Some(WPARAM(id as usize)),None);}
                    pump_preview_messages();
                    if undo_calls.load(Ordering::SeqCst)!=before+1 {return Err("undo learning command was not dispatched".into());}
                }
                let choices = owner
                    .borrow()
                    .controls
                    .iter()
                    .filter_map(|b| {
                        matches!(b.kind, BindingKind::Choice(_, _)).then_some((
                            b.id,
                            if matches!(&b.kind, BindingKind::Choice(k, _) if *k == FONT_KEY) {
                                AuditModal::FontPicker
                            } else {
                                AuditModal::Menu
                            },
                        ))
                    })
                    .collect::<Vec<_>>();
                for (id, modal_kind) in choices {
                    reports.push(run_native_modal(
                        hwnd,
                        id,
                        modal_kind,
                        None,
                        &directory.join(format!("{theme}-page-{page}-choice-{id}")),
                    )?);
                }
                let toggles = owner
                    .borrow()
                    .controls
                    .iter()
                    .filter(|b| matches!(b.kind, BindingKind::Toggle(_)))
                    .map(|b| b.id)
                    .collect::<Vec<_>>();
                for id in toggles {
                    for _ in 0..2 {
                        unsafe {
                            SendMessageW(hwnd, WM_COMMAND, Some(WPARAM(id as usize)), None);
                        }
                        pump_preview_messages();
                    }
                }
                let colors = owner
                    .borrow()
                    .controls
                    .iter()
                    .filter(|b| matches!(b.kind, BindingKind::Color(_, _)))
                    .map(|b| b.id)
                    .collect::<Vec<_>>();
                if page == SettingsTab::Appearance.index() && colors.len() != SPEED_COLORS {
                    return Err("custom speed-panel swatches missing".into());
                }
                let palette = service.snapshot().preferences.appearance.speed_light;
                for id in colors {
                    reports.push(run_native_modal(
                        hwnd,
                        id,
                        AuditModal::Dialog(2),
                        None,
                        &directory.join(format!("{theme}-page-{page}-color-{id}")),
                    )?);
                }
                if service.snapshot().preferences.appearance.speed_light != palette {
                    return Err("cancelled colour dialog changed the speed panel".into());
                }
                let actions = match SettingsTab::from_index(page) {
                    SettingsTab::Appearance => vec![(18, 7), (15, 7)],
                    SettingsTab::General | SettingsTab::Toolbar => vec![(15, 7)],
                    SettingsTab::Phrases => vec![(5, 2), (6, 2), (3, 1)],
                    SettingsTab::Privacy => vec![(7, 7), (8, 7), (9, 2), (15, 7)],
                    SettingsTab::SyncAndBackup => vec![(10, 2), (11, 2), (12, 7), (14, 2)],
                };
                for (action, close) in actions {
                    let id = owner
                        .borrow()
                        .controls
                        .iter()
                        .find(|b| matches!(b.kind,BindingKind::Action(a) if a==action))
                        .ok_or("audit action missing")?
                        .id;
                    reports.push(run_native_modal(
                        hwnd,
                        id,
                        AuditModal::Dialog(close),
                        None,
                        &directory.join(format!("{theme}-page-{page}-action-{action}")),
                    )?);
                }
                if page == 3 {
                    let (list, edits, save, delete) = {
                        let state = owner.borrow();
                        (
                            state
                                .controls
                                .iter()
                                .find(|b| matches!(b.kind, BindingKind::List))
                                .unwrap()
                                .clone(),
                            state
                                .controls
                                .iter()
                                .filter(|b| matches!(b.kind, BindingKind::Text))
                                .map(|b| b.hwnd)
                                .collect::<Vec<_>>(),
                            state
                                .controls
                                .iter()
                                .find(|b| matches!(b.kind, BindingKind::Action(3)))
                                .unwrap()
                                .id,
                            state
                                .controls
                                .iter()
                                .find(|b| matches!(b.kind, BindingKind::Action(4)))
                                .unwrap()
                                .id,
                        )
                    };
                    unsafe {
                        SendMessageW(list.hwnd, LB_SETCURSEL, Some(WPARAM(0)), None);
                        SendMessageW(
                            hwnd,
                            WM_COMMAND,
                            Some(WPARAM(list.id as usize | ((LBN_SELCHANGE as usize) << 16))),
                            Some(LPARAM(list.hwnd.0 as isize)),
                        );
                    }
                    pump_preview_messages();
                    if control_text(edits[0]) != "test" {
                        return Err("phrase selection did not populate the editor".into());
                    }
                    {
                        let _busy = owner.borrow_mut();
                        let fields = probe_native_controls(
                            &edits,
                            &directory.join(format!("{theme}-editors-busy")),
                        )?;
                        if fields["blank_controls"] != 0 {
                            return Err(
                                "native edit controls lost their themed brush during updates"
                                    .into(),
                            );
                        }
                    }
                    reports.push(run_native_modal(
                        hwnd,
                        delete,
                        AuditModal::Dialog(7),
                        None,
                        &directory.join(format!("{theme}-delete-cancel")),
                    )?);
                    unsafe {
                        SetWindowTextW(edits[1], w!("隔离测试短语修改"))?;
                        SendMessageW(hwnd, WM_COMMAND, Some(WPARAM(save as usize)), None);
                    }
                    pump_preview_messages();
                    if service.snapshot().preferences.phrases[0].text != "隔离测试短语修改"
                    {
                        return Err("native phrase editor did not save".into());
                    }
                    capture_native_window(
                        hwnd,
                        &directory.join(format!("{theme}-phrase-saved.bmp")),
                    )?;
                }
            }
        }
        // Real popup keyboard selection must update the durable form, not only close it.
        unsafe {
            SendMessageW(
                hwnd,
                WM_COMMAND,
                Some(WPARAM(100 + SettingsTab::Appearance.index())),
                None,
            );
        }
        pump_preview_messages();
        let id = owner
            .borrow()
            .controls
            .iter()
            .find(|b| {
                matches!(
                    b.kind,
                    BindingKind::Choice("preferences.appearance.page_size", _)
                )
            })
            .unwrap()
            .id;
        reports.push(run_native_modal(
            hwnd,
            id,
            AuditModal::Menu,
            Some(3),
            &directory.join("select-nine"),
        )?);
        if service.snapshot().preferences.appearance.page_size != 9 {
            return Err("real menu did not select nine candidates".into());
        }
        capture_native_window(hwnd, &directory.join("selected-nine.bmp"))?;
        let theme = owner
            .borrow()
            .controls
            .iter()
            .find(|b| {
                matches!(
                    b.kind,
                    BindingKind::Choice("preferences.appearance.theme", _)
                )
            })
            .unwrap()
            .id;
        reports.push(run_native_modal(
            hwnd,
            theme,
            AuditModal::Menu,
            Some(2),
            &directory.join("select-dark"),
        )?);
        if service.snapshot().preferences.appearance.theme != 2 {
            return Err("real theme menu did not save dark mode".into());
        }
        capture_native_window(hwnd, &directory.join("selected-dark.bmp"))?;
        reports.push(run_native_modal(
            hwnd,
            theme,
            AuditModal::Menu,
            Some(0),
            &directory.join("select-system"),
        )?);
        if service.snapshot().preferences.appearance.theme != 0 {
            return Err("real theme menu did not save system mode".into());
        }
        unsafe {
            SendMessageW(hwnd, WM_SETTINGCHANGE, None, None);
        }
        pump_preview_messages();
        capture_native_window(hwnd, &directory.join("selected-system.bmp"))?;
        let persisted =
            ime_preferences_windows::read(&service.directory.join("input-config.json"))?;
        if persisted.preferences.appearance.page_size != 9 {
            return Err("menu selection was not durable".into());
        }
        let initial_font = service.snapshot().preferences.appearance.font;
        let font_entries = crate::system_fonts::installed_chinese_font_entries(&initial_font);
        if font_entries.len() >= 2 {
            let font_id = owner
                .borrow()
                .controls
                .iter()
                .find(|b| matches!(b.kind, BindingKind::Choice(FONT_KEY, _)))
                .ok_or("font picker control missing")?
                .id;
            reports.push(run_native_modal(
                hwnd,
                font_id,
                AuditModal::FontPicker,
                Some(1),
                &directory.join("select-font"),
            )?);
            let updated_font = service.snapshot().preferences.appearance.font;
            if updated_font == initial_font {
                return Err("real font picker did not select next font".into());
            }
            let persisted_font =
                ime_preferences_windows::read(&service.directory.join("input-config.json"))?;
            if persisted_font.preferences.appearance.font != updated_font {
                return Err("font picker selection was not durable".into());
            }
            service.change(FONT_KEY, json!(initial_font))?;
            {
                let mut state = owner.borrow_mut();
                state.config = service.snapshot();
                state.layout();
            }
            pump_preview_messages();
        }
        // Minimize/restore, resize/scroll, and close/reopen use real native messages.
        unsafe {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                650,
                470,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        pump_preview_messages();
        unsafe {
            SendMessageW(hwnd, WM_VSCROLL, Some(WPARAM(7)), None);
        }
        pump_preview_messages();
        capture_native_window(hwnd, &directory.join("small-scrolled.bmp"))?;
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        drop(owner);
        let hwnd = open_impl(Arc::clone(&service), false, false)?;
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        }
        pump_preview_messages();
        capture_native_window(hwnd, &directory.join("reopened.bmp"))?;
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        if calls.load(Ordering::SeqCst) != 0 {
            return Err("cancelled dialogs invoked a data action".into());
        }
        if UI_FAULTS.load(Ordering::Relaxed) != faults_before {
            return Err("a native window callback panicked during the audit".into());
        }
        std::fs::write(
            directory.join("audit.json"),
            serde_json::to_vec_pretty(
                &json!({"status":"passed","private_desktop":true,"input_desktop_switched":false,"ui_faults":UI_FAULTS.load(Ordering::Relaxed)-faults_before,"page_checks":pages,"modal_checks":reports.len(),"data_actions":0,"undo_learning_checks":undo_calls.load(Ordering::SeqCst),"selection_persisted":true,"reports":reports}),
            )?,
        )?;
        println!(
            "Native audit passed: {pages} pages, {} real modal windows, persisted menu selection, resize and reopen.",
            reports.len()
        );
        Ok(())
    })();
    close_owned();
    let _ = std::env::set_current_dir(original_directory);
    unsafe {
        let _ = SetThreadDesktop(original);
        let _ = CloseDesktop(desktop);
    }
    result
}
fn run_native_modal(
    hwnd: HWND,
    id: u16,
    kind: AuditModal,
    select: Option<usize>,
    directory: &std::path::Path,
) -> Result<Value, Box<dyn std::error::Error>> {
    let owner = unsafe { model(hwnd) }.ok_or("missing audit owner")?;
    let controls = owner
        .borrow()
        .controls
        .iter()
        .filter(|b| !matches!(b.kind, BindingKind::Text | BindingKind::List))
        .map(|b| b.hwnd)
        .collect();
    MODAL_AUDIT.with(|slot| {
        *slot.borrow_mut() = Some(ModalAudit {
            directory: directory.to_path_buf(),
            controls,
            kind,
            select,
            result: None,
        })
    });
    let done = Arc::new(AtomicBool::new(false));
    let finished = Arc::clone(&done);
    let target = hwnd.0 as usize;
    let tid = unsafe { GetCurrentThreadId() };
    let worker = std::thread::spawn(move || {
        for _ in 0..80 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if finished.load(Ordering::Acquire) {
                return;
            }
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(target as *mut _)),
                    AUDIT_FRAME,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        }
        let _ = unsafe {
            PostMessageW(
                Some(HWND(target as *mut _)),
                AUDIT_FRAME,
                WPARAM(1),
                LPARAM(0),
            )
        };
        std::thread::sleep(std::time::Duration::from_millis(300));
        if !finished.load(Ordering::Acquire) {
            let _ = unsafe { PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0)) };
        }
    });
    unsafe {
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetActiveWindow(hwnd);
        let button = GetDlgItem(Some(hwnd), id as i32)?;
        SendMessageW(button, BM_CLICK, None, None);
    }
    done.store(true, Ordering::Release);
    worker.join().map_err(|_| "audit watchdog failed")?;
    pump_preview_messages();
    let audit = MODAL_AUDIT
        .with(|slot| slot.borrow_mut().take())
        .ok_or("missing modal audit")?;
    let report = audit
        .result
        .ok_or_else(|| format!("native modal did not open: {}", directory.display()))?
        .map_err(io::Error::other)?;
    std::fs::write(
        directory.join("result.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    if report["blank_controls"] != 0 || report["controller_available"] != true {
        return Err(format!("modal painting/controller failure: {}", directory.display()).into());
    }
    println!(
        "Passed {}",
        directory.file_name().unwrap().to_string_lossy()
    );
    Ok(report)
}
unsafe extern "system" fn audit_subclass(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    if message == AUDIT_FRAME {
        let args = MODAL_AUDIT.with(|slot| {
            slot.borrow().as_ref().map(|a| {
                (
                    a.controls.clone(),
                    a.directory.clone(),
                    a.kind,
                    a.select,
                    a.result.is_some(),
                )
            })
        });
        if let Some((controls, directory, kind, select, captured)) = args {
            let mut gui = GUITHREADINFO {
                cbSize: size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            let menu = unsafe { GetGUIThreadInfo(GetCurrentThreadId(), &raw mut gui) }.is_ok()
                && gui.flags.0 & (GUI_INMENUMODE.0 | GUI_POPUPMENUMODE.0) != 0;
            let windows = modal_windows();
            let dialog = windows
                .iter()
                .find(|(_, class)| class == "#32770")
                .map(|(h, _)| *h);
            let font_picker = windows
                .iter()
                .find(|(_, class)| class == "MaNongIme.FontPicker.v1")
                .map(|(h, _)| *h);
            let entered = match kind {
                AuditModal::Menu => menu,
                AuditModal::FontPicker => font_picker.is_some(),
                AuditModal::Dialog(_) => dialog.is_some(),
            };
            if entered && !captured {
                if let (AuditModal::FontPicker, Some(fp)) = (kind, font_picker) {
                    let mut fp_rect = RECT::default();
                    let _ = unsafe { GetWindowRect(fp, &raw mut fp_rect) };
                    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
                    if fp_rect.bottom - fp_rect.top > scale(400, dpi) {
                        MODAL_AUDIT.with(|slot| {
                            if let Some(a) = slot.borrow_mut().as_mut() {
                                a.result = Some(Err("font picker height exceeded bounded cap".into()));
                            }
                        });
                        let _ = unsafe { PostMessageW(Some(fp), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                        return LRESULT(0);
                    }
                }
                let available =
                    unsafe { model(hwnd) }.is_some_and(|owner| owner.try_borrow_mut().is_ok());
                let result=probe_native_controls(&controls,&directory).and_then(|mut report|{
                    unsafe{let _=RedrawWindow(Some(hwnd),None,None,RDW_INVALIDATE|RDW_ALLCHILDREN|RDW_UPDATENOW);}
                    capture_native_window(hwnd,&directory.join("window.bmp"))?;
                    for (index,(window,class)) in windows.iter().enumerate() {
                        let capture = !matches!(kind, AuditModal::Dialog(2));
                        if capture { capture_native_outer(*window,&directory.join(format!("modal-{index}.bmp")))?; }
                        let mut area=RECT::default(); unsafe { GetWindowRect(*window,&raw mut area) }?;
                        let mut point=POINT{x:area.left,y:area.top}; unsafe { let _=ScreenToClient(hwnd,&raw mut point); }
                        if report.get("modal_windows").is_none() { report["modal_windows"]=json!([]); }
                        report["modal_windows"].as_array_mut().unwrap().push(json!({"class":class,"x":point.x,"y":point.y,"width":area.right-area.left,"height":area.bottom-area.top,"file":capture.then(||format!("modal-{index}.bmp"))}));
                    }
                    report["controller_available"]=json!(available);report["native_modal_entered"]=json!(true);report["scenario"]=json!(directory.file_name().unwrap().to_string_lossy());Ok(report)
                }).map_err(|e|e.to_string());
                MODAL_AUDIT.with(|slot| {
                    if let Some(a) = slot.borrow_mut().as_mut() {
                        a.result = Some(result);
                    }
                });
                match kind {
                    AuditModal::Menu if select.is_some() => {
                        let target = hwnd;
                        unsafe {
                            for _ in 0..=select.unwrap() {
                                let _ =
                                    PostMessageW(Some(target), WM_KEYDOWN, WPARAM(0x28), LPARAM(1));
                            }
                            let _ = PostMessageW(Some(target), WM_KEYDOWN, WPARAM(0x0D), LPARAM(0));
                        }
                    }
                    AuditModal::Menu => unsafe {
                        let _ = EndMenu();
                    },
                    AuditModal::FontPicker if select.is_some() => {
                        if let Some(fp) = font_picker {
                            let target = unsafe { GetDlgItem(Some(fp), IDC_FONT_SEARCH as i32) }
                                .unwrap_or(fp);
                            unsafe {
                                for _ in 0..select.unwrap() {
                                    let _ = PostMessageW(
                                        Some(target),
                                        WM_KEYDOWN,
                                        WPARAM(0x28),
                                        LPARAM(1),
                                    );
                                }
                                let _ = PostMessageW(
                                    Some(target),
                                    WM_KEYDOWN,
                                    WPARAM(0x0D),
                                    LPARAM(0),
                                );
                            }
                        }
                    }
                    AuditModal::FontPicker => {
                        if let Some(fp) = font_picker {
                            let _ = unsafe {
                                PostMessageW(Some(fp), WM_CLOSE, WPARAM(0), LPARAM(0))
                            };
                        }
                    }
                    AuditModal::Dialog(button) => {
                        if let Some(dialog) = dialog {
                            unsafe {
                                let _ = PostMessageW(
                                    Some(dialog),
                                    WM_COMMAND,
                                    WPARAM(button as usize),
                                    LPARAM(0),
                                );
                            }
                        }
                    }
                }
            }
            if wparam.0 == 1 {
                unsafe {
                    let _ = EndMenu();
                }
                if let Some(fp) = font_picker {
                    unsafe {
                        let _ = PostMessageW(Some(fp), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                }
                if let Some(dialog) = dialog {
                    unsafe {
                        let _ = PostMessageW(Some(dialog), WM_COMMAND, WPARAM(2), LPARAM(0));
                    }
                }
            }
        }
        return LRESULT(0);
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}
fn modal_windows() -> Vec<(HWND, String)> {
    unsafe extern "system" fn collect(hwnd: HWND, param: LPARAM) -> BOOL {
        let mut buffer = [0u16; 128];
        let n = unsafe { GetClassNameW(hwnd, &mut buffer) };
        let class = String::from_utf16_lossy(&buffer[..n.max(0) as usize]);
        if matches!(
            class.as_str(),
            "#32770" | "#32768" | "MaNongIme.FontPicker.v1"
        ) && unsafe { IsWindowVisible(hwnd) }.as_bool()
        {
            unsafe {
                (&mut *(param.0 as *mut Vec<(HWND, String)>)).push((hwnd, class));
            }
        }
        BOOL(1)
    }
    let mut windows = Vec::new();
    unsafe {
        let _ = EnumThreadWindows(
            GetCurrentThreadId(),
            Some(collect),
            LPARAM((&raw mut windows) as isize),
        );
    }
    windows
}
fn capture_native_outer(
    hwnd: HWND,
    path: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd, &raw mut r) }?;
    snapshot_bitmap(path, r.right - r.left, r.bottom - r.top, |dc| {
        if !unsafe {
            windows::Win32::Storage::Xps::PrintWindow(
                hwnd,
                dc,
                windows::Win32::Storage::Xps::PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT),
            )
        }
        .as_bool()
        {
            return Err("native modal PrintWindow failed".into());
        }
        Ok(())
    })
}
fn probe_native_controls(
    controls: &[HWND],
    directory: &std::path::Path,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    std::fs::create_dir_all(directory)?;
    let mut rows = Vec::new();
    for (index, hwnd) in controls.iter().copied().enumerate() {
        let mut r = RECT::default();
        unsafe { GetClientRect(hwnd, &raw mut r) }?;
        let mut dark = 0_usize;
        let mut bright = 0_usize;
        let mut dark_surface = false;
        let mut samples = 0_usize;
        snapshot_bitmap(
            &directory.join(format!("control-{index}.bmp")),
            r.right,
            r.bottom,
            |dc| {
                fill(dc, r, rgb(240, 240, 240));
                unsafe {
                    SendMessageW(
                        hwnd,
                        WM_PRINT,
                        Some(WPARAM(dc.0 as usize)),
                        Some(LPARAM((PRF_CLIENT | PRF_ERASEBKGND) as isize)),
                    );
                }
                let background = unsafe { GetPixel(dc, r.right - 5, r.bottom / 2) }.0;
                dark_surface =
                    ((background & 255) + ((background >> 8) & 255) + ((background >> 16) & 255))
                        < 384;
                for y in (4..r.bottom - 4).step_by(2) {
                    for x in (4..r.right - 4).step_by(2) {
                        let color = unsafe { GetPixel(dc, x, y) };
                        samples += 1;
                        if color.0 & 255 > 120
                            && (color.0 >> 8) & 255 > 120
                            && (color.0 >> 16) & 255 > 120
                        {
                            bright += 1;
                        }
                        if color.0 & 255 < 180
                            && (color.0 >> 8) & 255 < 180
                            && (color.0 >> 16) & 255 < 180
                        {
                            dark += 1;
                        }
                    }
                }
                Ok(())
            },
        )?;
        let ink = if dark_surface { bright } else { dark };
        rows.push(json!({"id":unsafe{GetDlgCtrlID(hwnd)},"caption":control_text(hwnd),"samples":samples,"ink_pixels":ink,"dark_surface":dark_surface,"blank":ink<3}));
    }
    Ok(
        json!({"blank_controls":rows.iter().filter(|row|row["blank"]==true).count(),"controls":rows}),
    )
}

fn capture_native_window(
    hwnd: HWND,
    path: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut r = RECT::default();
    unsafe { GetClientRect(hwnd, &raw mut r) }?;
    snapshot_bitmap(path, r.right, r.bottom, |dc| {
        fill(dc, r, rgb(240, 240, 240));
        if !unsafe {
            windows::Win32::Storage::Xps::PrintWindow(
                hwnd,
                dc,
                windows::Win32::Storage::Xps::PRINT_WINDOW_FLAGS(1 | PW_RENDERFULLCONTENT),
            )
        }
        .as_bool()
        {
            return Err("PrintWindow failed".into());
        }
        Ok(())
    })
}
