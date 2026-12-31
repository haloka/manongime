// Native Win32 modals for LAN QR pairing (with 6-digit SAS confirmation and clipboard history
// exclusion), paired-phone management, Hub account center, and full-script Lua rule review.
// Included inside `settings_window.rs`.
use qrcode::{Color as QrColor, QrCode};
use std::cell::Cell;
use std::ptr;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW,
    SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

const CF_UNICODETEXT_ID: u32 = 13;
const STATIC_STYLE_LEFT: u32 = 0x0000;
const STATIC_STYLE_CENTER: u32 = 0x0001;
const EDIT_STYLE_MULTILINE_RO: u32 = 0x0004 | 0x0800 | 0x0040 | 0x0080; // ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL | ES_AUTOHSCROLL
const EM_SETLIMITTEXT_MSG: u32 = 0x00C5;

const QR_CLASS: PCWSTR = w!("MaNongIme.QrPairing.v1");
const PASTE_URI_CLASS: PCWSTR = w!("MaNongIme.PastePairingUri.v1");
const PHONES_CLASS: PCWSTR = w!("MaNongIme.PairedPhones.v1");
const HUB_CLASS: PCWSTR = w!("MaNongIme.HubCenter.v1");
const LUA_REVIEW_CLASS: PCWSTR = w!("MaNongIme.LuaReview.v1");
const MIN_ZH_FONT_PX: i32 = 9;

fn dialog_rect_for_parent(parent: HWND, logical_w: i32, logical_h: i32) -> (i32, i32, i32, i32, u32) {
    let dpi = crate::dpi_util::window_dpi(parent);
    let w = scale(logical_w, dpi);
    let h = scale(logical_h, dpi);
    let mut pr = RECT::default();
    unsafe {
        let _ = GetWindowRect(parent, &raw mut pr);
    }
    let monitor = unsafe { MonitorFromWindow(parent, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let (x, y) = if unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
        let work = info.rcWork;
        let max_x = work.right.saturating_sub(w).max(work.left);
        let max_y = work.bottom.saturating_sub(h).max(work.top);
        let raw_x = pr.left + ((pr.right - pr.left) - w) / 2;
        let raw_y = pr.top + ((pr.bottom - pr.top) - h) / 2;
        (raw_x.clamp(work.left, max_x), raw_y.clamp(work.top, max_y))
    } else {
        (
            pr.left + ((pr.right - pr.left) - w) / 2,
            pr.top + ((pr.bottom - pr.top) - h) / 2,
        )
    };
    (x, y, w, h, dpi)
}

fn replace_dialog_font(slot: &Cell<HFONT>, next: HFONT) -> HFONT {
    let old = slot.replace(next);
    if !old.is_invalid() {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(old.0));
        }
    }
    next
}

fn move_dialog_child(hwnd: HWND, id: u16, x: i32, y: i32, w: i32, h: i32, dpi: u32, font: HFONT) {
    if let Ok(child) = unsafe { GetDlgItem(Some(hwnd), id as i32) }
        && !child.is_invalid()
    {
        unsafe {
            let _ = SetWindowPos(
                child,
                None,
                scale(x, dpi),
                scale(y, dpi),
                scale(w, dpi),
                scale(h, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            SendMessageW(child, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
        }
    }
}

fn apply_dialog_dpi_rect(hwnd: HWND, lparam: LPARAM) {
    let suggested = lparam.0 as *const RECT;
    if !suggested.is_null() {
        let r = unsafe { *suggested };
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                None,
                r.left,
                r.top,
                r.right.saturating_sub(r.left),
                r.bottom.saturating_sub(r.top),
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            )
        };
    }
}

fn pairing_font(height_px: i32, bold: bool) -> HFONT {
    let clamped_px = height_px.max(MIN_ZH_FONT_PX);
    unsafe {
        CreateFontW(
            -clamped_px,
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
            FF_DONTCARE.0 as u32,
            w!("Microsoft YaHei UI"),
        )
    }
}

fn pairing_mono_font(height_px: i32) -> HFONT {
    let clamped_px = height_px.max(MIN_ZH_FONT_PX);
    unsafe {
        CreateFontW(
            -clamped_px,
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
            FF_MODERN.0 as u32,
            w!("Consolas"),
        )
    }
}

fn ensure_dialog_class(
    instance: HINSTANCE,
    class_name: PCWSTR,
    wnd_proc: WNDPROC,
) -> io::Result<()> {
    let mut existing = WNDCLASSW::default();
    if unsafe { GetClassInfoW(Some(instance), class_name, &raw mut existing) }.is_err() {
        let class = WNDCLASSW {
            lpfnWndProc: wnd_proc,
            hInstance: instance,
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.map_err(io::Error::other)?,
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&class);
        }
    }
    Ok(())
}

const IDC_QR_COPY: u16 = 3001;
const IDC_QR_REFRESH: u16 = 3002;
const IDC_QR_CLOSE: u16 = 3003;
const IDC_QR_ACCEPT: u16 = 3004;
const IDC_QR_REJECT: u16 = 3005;
const IDC_QR_CHECK_PASTE: u16 = 3006;
const IDC_QR_STATUS_LBL: u16 = 3010;
const IDC_QR_SAS_LBL: u16 = 3011;
const IDT_QR_POLL: usize = 4001;

const IDC_PASTE_HINT_LBL: u16 = 3401;
const IDC_PASTE_EDIT: u16 = 3402;
const IDC_PASTE_CHECK: u16 = 3403;
const IDC_PASTE_FROM_CLIP: u16 = 3404;
const IDC_PASTE_CLOSE: u16 = 3405;

const IDC_PHONES_LIST: u16 = 3101;
const IDC_PHONES_UNPAIR: u16 = 3102;
const IDC_PHONES_CLOSE: u16 = 3103;

const IDC_HUB_STATUS_LBL: u16 = 3201;
const IDC_HUB_PEERS_LIST: u16 = 3202;
const IDC_HUB_LINK_OR_UNLINK: u16 = 3203;
const IDC_HUB_OPEN_WEB: u16 = 3204;
const IDC_HUB_REVIEW_LUA: u16 = 3205;
const IDC_HUB_CLOSE: u16 = 3206;
const IDC_HUB_SYNC_DIR: u16 = 3207;
const IDT_HUB_POLL: usize = 4101;
const HUB_LINK_POLL_INTERVAL_MS: u32 = 1000;
const HUB_STATUS_POLL_INTERVAL_MS: u32 = 2000;

const IDC_LUA_HEADER_LBL: u16 = 3301;
const IDC_LUA_SCRIPT_EDIT: u16 = 3302;
const IDC_LUA_APPROVE: u16 = 3303;
const IDC_LUA_REJECT: u16 = 3304;
const IDC_LUA_CANCEL: u16 = 3305;

fn dispatch_action_json(service: &SettingsService, action: DataAction) -> io::Result<Value> {
    let handler = service
        .actions
        .as_ref()
        .ok_or_else(|| io::Error::other("设置预览模式不启动手机协同网络监听。"))?;
    let raw = handler(action)?;
    serde_json::from_str(&raw).map_err(|e| io::Error::other(e.to_string()))
}

fn alloc_clipboard_bytes(bytes: &[u8]) -> io::Result<HANDLE> {
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).map_err(io::Error::other)?;
        let ptr_dst = GlobalLock(mem) as *mut u8;
        if ptr_dst.is_null() {
            let _ = GlobalFree(Some(mem));
            return Err(io::Error::other("GlobalLock failed for clipboard data"));
        }
        ptr::copy_nonoverlapping(bytes.as_ptr(), ptr_dst, bytes.len());
        let _ = GlobalUnlock(mem);
        Ok(HANDLE(mem.0))
    }
}

fn set_clipboard_format_bytes(format: u32, bytes: &[u8], label: &str) -> io::Result<()> {
    let h = alloc_clipboard_bytes(bytes)?;
    if unsafe { SetClipboardData(format, Some(h)) }.is_err() {
        let _ = unsafe { GlobalFree(Some(HGLOBAL(h.0))) };
        return Err(io::Error::other(format!("SetClipboardData {label} failed")));
    }
    Ok(())
}

fn write_sensitive_clipboard_formats<FEmpty, FSet>(
    fmt_exclude: u32,
    fmt_history: u32,
    fmt_cloud: u32,
    utf16_bytes: &[u8],
    mut empty: FEmpty,
    mut set_format: FSet,
) -> io::Result<()>
where
    FEmpty: FnMut() -> io::Result<()>,
    FSet: FnMut(u32, &[u8], &str) -> io::Result<()>,
{
    if fmt_exclude == 0 || fmt_history == 0 || fmt_cloud == 0 {
        return Err(io::Error::other(
            "无法注册 Windows 剪贴板敏感排除格式，已取消复制配对链接",
        ));
    }
    empty()?;
    let zero_dword = 0_u32.to_le_bytes();
    let write_res = (|| -> io::Result<()> {
        set_format(
            fmt_exclude,
            &zero_dword,
            "ExcludeClipboardContentFromMonitorProcessing",
        )?;
        set_format(fmt_history, &zero_dword, "CanIncludeInClipboardHistory")?;
        set_format(fmt_cloud, &zero_dword, "CanUploadToCloudClipboard")?;
        set_format(CF_UNICODETEXT_ID, utf16_bytes, "CF_UNICODETEXT")?;
        Ok(())
    })();
    if write_res.is_err() {
        // Never leave an unprotected pairing URI or partial sensitive formats on the clipboard.
        let _ = empty();
    }
    write_res
}

/// Copies the one-time pairing URI to the Windows clipboard while strictly requiring all 3
/// standard Win32 clipboard-history / cloud-clipboard / monitor-exclusion formats.
/// If any exclusion format fails to register or write, the clipboard is immediately emptied
/// and an error is returned.
pub(crate) fn copy_pairing_uri_excluding_history(hwnd: HWND, uri: &str) -> io::Result<()> {
    let utf16: Vec<u16> = uri.encode_utf16().chain([0]).collect();
    let utf16_bytes: &[u8] =
        unsafe { std::slice::from_raw_parts(utf16.as_ptr().cast::<u8>(), utf16.len() * 2) };

    let fmt_exclude =
        unsafe { RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")) };
    let fmt_history = unsafe { RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")) };
    let fmt_cloud = unsafe { RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")) };
    if fmt_exclude == 0 || fmt_history == 0 || fmt_cloud == 0 {
        return Err(io::Error::other(
            "无法注册 Windows 剪贴板敏感排除格式，已取消复制配对链接",
        ));
    }

    unsafe { OpenClipboard(Some(hwnd)) }.map_err(io::Error::other)?;
    let res = write_sensitive_clipboard_formats(
        fmt_exclude,
        fmt_history,
        fmt_cloud,
        utf16_bytes,
        || unsafe { EmptyClipboard() }.map_err(io::Error::other),
        set_clipboard_format_bytes,
    );
    let _ = unsafe { CloseClipboard() };
    res
}

pub(crate) fn clear_clipboard_if_matches(hwnd: HWND, expected_uri: &str) {
    if expected_uri.is_empty() {
        return;
    }
    if unsafe { OpenClipboard(Some(hwnd)) }.is_err() {
        return;
    }
    let matches = (|| -> Option<bool> {
        let handle = unsafe { GetClipboardData(CF_UNICODETEXT_ID) }.ok()?;
        let size_bytes = unsafe { GlobalSize(HGLOBAL(handle.0)) };
        let max_u16 = (size_bytes / 2).min(4096);
        if max_u16 == 0 {
            return None;
        }
        let ptr_src = unsafe { GlobalLock(HGLOBAL(handle.0)) } as *const u16;
        if ptr_src.is_null() {
            return None;
        }
        let mut len = 0usize;
        unsafe {
            while len < max_u16 && *ptr_src.add(len) != 0 {
                len += 1;
            }
        }
        let slice = unsafe { std::slice::from_raw_parts(ptr_src, len) };
        let text = String::from_utf16_lossy(slice);
        let _ = unsafe { GlobalUnlock(HGLOBAL(handle.0)) };
        Some(text == expected_uri)
    })()
    .unwrap_or(false);
    if matches {
        let _ = unsafe { EmptyClipboard() };
    }
    let _ = unsafe { CloseClipboard() };
}

fn normalize_crlf(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 32);
    let mut prev_cr = false;
    for ch in text.chars() {
        if ch == '\n' && !prev_cr {
            out.push('\r');
        }
        out.push(ch);
        prev_cr = ch == '\r';
    }
    out
}

pub(crate) fn local_net_protocol_badge() -> String {
    format!("v{}", ime_p2p_quic::local_net_protocol_version())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PastedPairingUriInspection {
    pub compatible: bool,
    pub title: &'static str,
    pub message: String,
}

/// Zero-packet pre-pairing QR/pasted URI inspection for Windows UI modals.
/// Explicitly states which side needs upgrading on version mismatch and never echoes raw secrets.
pub(crate) fn inspect_pasted_pairing_uri_for_ui(raw_uri: &str) -> PastedPairingUriInspection {
    let trimmed = raw_uri.trim();
    let local_pv = ime_p2p_quic::local_net_protocol_version();
    if trimmed.is_empty() {
        return PastedPairingUriInspection {
            compatible: false,
            title: "请输入配对链接",
            message: format!(
                "请先粘贴对端生成的 cnime://pair?v=3&pv={local_pv}&... 配对链接后再校验。"
            ),
        };
    }
    match ime_p2p_quic::inspect_pairing_qr_version(trimmed) {
        ime_p2p_quic::PairingQrVersionCheck::CompatibleV2 => PastedPairingUriInspection {
            compatible: true,
            title: "配对链接协议兼容",
            message: format!(
                "配对链接校验通过（协议 v{local_pv} 兼容，零网络发包）。\r\n当前电脑端作为算力宿主，请使用最新版手机端码农输入法扫描电脑端二维码，或直接将本机复制的链接粘贴到手机端完成配对。"
            ),
        },
        ime_p2p_quic::PairingQrVersionCheck::RemoteTooOld {
            local_pv,
            remote_pv,
        } => PastedPairingUriInspection {
            compatible: false,
            title: "对端协议版本过旧",
            message: match remote_pv {
                Some(r) => format!(
                    "对端二维码协议版本过旧（对端 v{r}，本机 v{local_pv}，已零发包拦截）。\r\n请先升级对端（手机/另一台设备）的码农输入法至最新版本后再重新生成二维码配对。"
                ),
                None => format!(
                    "对端二维码协议版本过旧（本机 v{local_pv}，已零发包拦截）。\r\n请先升级对端码农输入法至最新版本后再重新配对。"
                ),
            },
        },
        ime_p2p_quic::PairingQrVersionCheck::LocalTooOld {
            local_pv,
            remote_pv,
        } => PastedPairingUriInspection {
            compatible: false,
            title: "本机版本需要升级",
            message: format!(
                "本机协议版本过旧（本机 v{local_pv}，对端 v{remote_pv}，已零发包拦截）。\r\n请先将本机 Windows 码农输入法升级至最新版本后再进行配对。"
            ),
        },
        ime_p2p_quic::PairingQrVersionCheck::Malformed { .. } => PastedPairingUriInspection {
            compatible: false,
            title: "配对链接无效",
            message: format!(
                "配对链接格式无效或已损坏（已零发包拦截）。\r\n请确认粘贴的是完整的 cnime://pair?v=3&pv={local_pv}&... 链接且未包含多余字符。"
            ),
        },
    }
}

pub(crate) fn format_paired_phone_item_label(item: &Value) -> String {
    let name = item["device_name"].as_str().unwrap_or("手机");
    let plat = item["platform"].as_str().unwrap_or("Android");
    let fp = item["fingerprint_short"].as_str().unwrap_or_default();
    let pv = item["protocol_version"]
        .as_u64()
        .unwrap_or_else(|| u64::from(ime_p2p_quic::local_net_protocol_version()));
    format!("{name}  [v{pv}] ({plat} · {fp})")
}

pub(crate) fn format_hub_peer_item_label(item: &Value) -> String {
    let name = item["device_name"].as_str().unwrap_or("设备");
    let plat = item["platform"].as_str().unwrap_or("");
    let online = if item["online"].as_bool().unwrap_or(false) {
        "在线"
    } else {
        "离线"
    };
    let endpoint = item["stun_ipv4"].as_str().unwrap_or("");
    let pv = item["protocol_version"]
        .as_u64()
        .unwrap_or_else(|| u64::from(ime_p2p_quic::local_net_protocol_version()));
    if endpoint.is_empty() {
        format!("{name}  [v{pv}]（{plat} · {online}）")
    } else {
        format!("{name}  [v{pv}]（{plat} · {online} · {endpoint}）")
    }
}

pub(crate) fn format_hub_sync_time_at(sync_unix: i64, now_unix: i64) -> String {
    if sync_unix <= 0 {
        return "尚未同步".to_owned();
    }
    let diff = now_unix.saturating_sub(sync_unix);
    if diff < 5 {
        "刚刚".to_owned()
    } else if diff < 60 {
        format!("{diff} 秒前")
    } else if diff < 3600 {
        format!("{} 分钟前", diff / 60)
    } else if diff < 86400 {
        format!("{} 小时前", diff / 3600)
    } else {
        format!("{} 天前", diff / 86400)
    }
}

fn format_hub_sync_time(sync_unix: i64) -> String {
    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    format_hub_sync_time_at(sync_unix, now_unix)
}

pub(crate) fn format_hub_status_summary(v: &Value) -> String {
    let local_pv = ime_p2p_quic::local_net_protocol_version();
    let linked = v["linked"].as_bool().unwrap_or(false);
    let hub_url = v["hub_base_url"]
        .as_str()
        .unwrap_or("https://imehub.socie.link");
    let dev_id = v["device_id_hex"].as_str().unwrap_or("");
    let stun = v["stun_ipv4"].as_str().unwrap_or("未探测（仅局域网或离线）");
    let nat_suffix = match v["nat_type"].as_str().unwrap_or("") {
        "cone" => " · Cone",
        "symmetric" => " · Symmetric",
        "blocked" => " · 受限",
        _ => "",
    };
    let node_suffix = v["relay_node_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|id| format!(" · 节点 {id}"))
        .unwrap_or_default();
    let online_peers = v["online_peers"].as_u64().unwrap_or(0);
    let dir_seq = v["dir_seq"].as_u64().unwrap_or(0);
    let last_dir_sync_unix = v["last_dir_sync_unix"].as_i64().unwrap_or(0);
    let trusted_cloud_peers = v["trusted_cloud_peers"].as_u64().unwrap_or(0);
    let dir_sync_in_flight = v["dir_sync_in_flight"].as_bool().unwrap_or(false);
    let sync_time_str = if dir_sync_in_flight {
        "同步中…".to_owned()
    } else {
        format_hub_sync_time(last_dir_sync_unix)
    };
    let has_pending_lua = v.get("pending_lua").is_some_and(|x| !x.is_null());

    if linked {
        format!(
            "账号已绑定（{hub_url}{node_suffix} · 协议 v{local_pv}）\r\n本机 ID：{dev_id}\r\nSTUN 映射：{stun}{nat_suffix}\r\n设备目录：dir_seq={dir_seq} · 最近同步：{sync_time_str} · 已信任云端设备 {trusted_cloud_peers} 台 · 在线 {online_peers} 台{}",
            if has_pending_lua {
                "\r\n[待审核] 收到来自手机的 Lua 规则更新，请点击「审核 Lua 规则」确认。"
            } else {
                ""
            }
        )
    } else {
        format!(
            "尚未绑定 imehub 跨网账号（{hub_url} · 本机协议 v{local_pv}）\r\n绑定后可通过 IPv6 直连或 QUIC 同端口 STUN 打洞在手机移动网络下协同输入，并跨端收敛个人词频。\r\n本机 ID：{dev_id}"
        )
    }
}

pub(crate) fn format_hub_manual_sync_trigger_feedback(v: &Value) -> String {
    match v["status"].as_str() {
        Some("triggered") => "已发起云端设备目录同步，正在拉取最新列表…".to_owned(),
        Some("in_progress") => "正在同步云端设备目录，请稍候…".to_owned(),
        Some("cooldown") => {
            let rem = v["retry_after_secs"].as_u64().unwrap_or(15).max(1);
            format!("同步冷却中，请 {rem} 秒后再试。")
        }
        Some("not_linked") => "尚未绑定 imehub 账号，请先完成绑定。".to_owned(),
        Some("not_running") => "跨端协同服务未启动，请先在设置中开启「启用手机协同」。".to_owned(),
        _ => "无法触发目录同步，请稍后重试。".to_owned(),
    }
}

fn has_http_status_token(lower: &str, code: &str) -> bool {
    let patterns = [
        format!("http {code}"),
        format!("http/1.1 {code}"),
        format!("http/2 {code}"),
        format!("rejected: {code}"),
        format!("status {code}"),
        format!("status={code}"),
        format!("status: {code}"),
    ];
    patterns.iter().any(|p| lower.contains(p))
}

fn has_ws_close_token(lower: &str, code: &str) -> bool {
    let patterns = [
        format!("ws closed {code}"),
        format!("closed ({code})"),
        format!("closed {code}"),
        format!("close {code}"),
        format!("close={code}"),
        format!("code={code}"),
        format!("code {code}"),
        format!("ws {code}"),
    ];
    patterns.iter().any(|p| lower.contains(p))
}

/// Maps Hub/Relay/credential errors (including HTTP 426/429/503, WS 4004/4008/4009, and
/// Clean-Slate v2 legacy credential rejections) into readable Chinese UI messages.
pub(crate) fn format_hub_ui_error_message(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "未知网络错误，请稍后重试。".to_owned();
    }
    if trimmed.contains("检测到旧版") || trimmed.contains("检测到更高版本") {
        return trimmed.to_owned();
    }
    let lower = trimmed.to_ascii_lowercase();
    let local_pv = ime_p2p_quic::local_net_protocol_version();
    if lower.contains("unsupported credentials version")
        || lower.contains("unsupported trusted peer protocol_version")
    {
        return format!(
            "检测到旧版或非 v{local_pv} 协同凭据（不执行旧版静默迁移），请清理旧版凭据后重新扫码配对或重新绑定 imehub 账号。"
        );
    }
    if lower.contains("protocol_version_mismatch")
        || has_ws_close_token(&lower, "4004")
        || (has_http_status_token(&lower, "426") && !lower.contains("upgrade_required"))
    {
        return format!(
            "云端或节点协议版本不兼容（HTTP 426 / WS 4004，本机协议 v{local_pv}）：已停止自动重连，请升级本机码农输入法或等待云端节点升级完成。"
        );
    }
    if has_http_status_token(&lower, "426") && lower.contains("upgrade_required") {
        return "网络代理拦截了协议升级请求（HTTP 426 upgrade_required），请检查系统代理或防火墙设置。"
            .to_owned();
    }
    if lower.contains("daily_quota_exceeded")
        || has_ws_close_token(&lower, "4008")
        || has_http_status_token(&lower, "429")
    {
        return "当日中继流量配额已达上限（HTTP 429 / WS 4008），已暂停中继重试；局域网/IPv6/STUN 直连通道不受影响。"
            .to_owned();
    }
    if lower.contains("monthly_fuse_tripped")
        || lower.contains("quota_table_full")
        || has_ws_close_token(&lower, "4009")
        || (has_http_status_token(&lower, "503")
            && (lower.contains("fuse") || lower.contains("quota")))
    {
        return "中继节点已触发月度流量熔断或容量上限（HTTP 503 / WS 4009），已暂停中继重试；局域网/IPv6/STUN 直连通道不受影响。"
            .to_owned();
    }
    trimmed.to_owned()
}

fn read_clipboard_unicode_text(hwnd: HWND) -> Option<String> {
    if unsafe { OpenClipboard(Some(hwnd)) }.is_err() {
        return None;
    }
    let text = (|| -> Option<String> {
        let handle = unsafe { GetClipboardData(CF_UNICODETEXT_ID) }.ok()?;
        let size_bytes = unsafe { GlobalSize(HGLOBAL(handle.0)) };
        let max_u16 = (size_bytes / 2).min(4096);
        if max_u16 == 0 {
            return None;
        }
        let ptr_src = unsafe { GlobalLock(HGLOBAL(handle.0)) } as *const u16;
        if ptr_src.is_null() {
            return None;
        }
        let mut len = 0usize;
        unsafe {
            while len < max_u16 && *ptr_src.add(len) != 0 {
                len += 1;
            }
        }
        let slice = unsafe { std::slice::from_raw_parts(ptr_src, len) };
        let out = String::from_utf16_lossy(slice);
        let _ = unsafe { GlobalUnlock(HGLOBAL(handle.0)) };
        Some(out)
    })();
    let _ = unsafe { CloseClipboard() };
    text
}

// ---------------------------------------------------------------------------
// 1. QR LAN Pairing Dialog (re-entrancy safe: immutable GDI fields outside RefCell)
// ---------------------------------------------------------------------------

struct QrDialogMut {
    uri: String,
    copied_uri: Option<String>,
    qr_side: usize,
    qr_modules: Vec<bool>,
    pending_request_id: Option<u64>,
    completed: bool,
    status_lbl: HWND,
    sas_lbl: HWND,
    copy_btn: HWND,
    refresh_btn: HWND,
    accept_btn: HWND,
    reject_btn: HWND,
    close_btn: HWND,
}

struct QrDialog {
    hwnd: Cell<HWND>,
    parent: HWND,
    service: Arc<SettingsService>,
    dpi: Cell<u32>,
    dark: bool,
    bg_brush: HBRUSH,
    font_normal: Cell<HFONT>,
    font_sas: Cell<HFONT>,
    attached: Cell<bool>,
    closed: Cell<bool>,
    mut_state: RefCell<QrDialogMut>,
}

impl Drop for QrDialog {
    fn drop(&mut self) {
        if !self.bg_brush.0.is_null() {
            let _ = unsafe { DeleteObject(HGDIOBJ(self.bg_brush.0)) };
        }
        let fn_h = self.font_normal.get();
        if !fn_h.is_invalid() {
            let _ = unsafe { DeleteObject(HGDIOBJ(fn_h.0)) };
        }
        let fs_h = self.font_sas.get();
        if !fs_h.is_invalid() {
            let _ = unsafe { DeleteObject(HGDIOBJ(fs_h.0)) };
        }
    }
}

impl QrDialog {
    fn load_qr_matrix(&self, uri: &str) {
        let (side, modules) = if let Ok(code) = QrCode::new(uri.as_bytes()) {
            let side = code.width();
            let modules = code
                .to_colors()
                .into_iter()
                .map(|c| c == QrColor::Dark)
                .collect();
            (side, modules)
        } else {
            (0, Vec::new())
        };
        {
            let mut st = self.mut_state.borrow_mut();
            st.uri = uri.to_owned();
            st.qr_side = side;
            st.qr_modules = modules;
        }
        let hwnd = self.hwnd.get();
        if !hwnd.0.is_null() {
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
        }
    }

    fn set_controls_for_phase(&self, show_confirm: bool) {
        let (accept_btn, reject_btn, sas_lbl, copy_btn, has_uri) = {
            let st = self.mut_state.borrow();
            (
                st.accept_btn,
                st.reject_btn,
                st.sas_lbl,
                st.copy_btn,
                !st.uri.is_empty(),
            )
        };
        unsafe {
            let _ = ShowWindow(accept_btn, if show_confirm { SW_SHOW } else { SW_HIDE });
            let _ = ShowWindow(reject_btn, if show_confirm { SW_SHOW } else { SW_HIDE });
            let _ = ShowWindow(sas_lbl, if show_confirm { SW_SHOW } else { SW_HIDE });
            let _ = EnableWindow(accept_btn, show_confirm);
            let _ = EnableWindow(reject_btn, show_confirm);
            let _ = EnableWindow(copy_btn, has_uri && !show_confirm);
        }
    }

    fn set_status_text(&self, text: &str) {
        let lbl = self.mut_state.borrow().status_lbl;
        let w = wide(text);
        unsafe {
            let _ = SetWindowTextW(lbl, PCWSTR(w.as_ptr()));
        }
    }

    fn set_sas_text(&self, text: &str) {
        let lbl = self.mut_state.borrow().sas_lbl;
        let w = wide(text);
        unsafe {
            let _ = SetWindowTextW(lbl, PCWSTR(w.as_ptr()));
        }
    }

    fn start_or_refresh_window(&self) {
        let prev_copied = {
            let mut st = self.mut_state.borrow_mut();
            st.pending_request_id = None;
            st.completed = false;
            st.copied_uri.take()
        };
        if let Some(prev) = prev_copied {
            clear_clipboard_if_matches(self.hwnd.get(), &prev);
        }
        match dispatch_action_json(&self.service, DataAction::StartPhonePairing) {
            Ok(v) => {
                let uri = v["uri"].as_str().unwrap_or_default().to_owned();
                let addr = v["listen_addr"].as_str().unwrap_or_default();
                let fp = v["fingerprint_short"].as_str().unwrap_or_default();
                let secs = v["expires_in_secs"].as_u64().unwrap_or(120);
                let check = inspect_pasted_pairing_uri_for_ui(&uri);
                if !check.compatible {
                    self.load_qr_matrix("");
                    self.set_controls_for_phase(false);
                    self.set_sas_text("");
                    self.set_status_text(&check.message);
                    return;
                }
                let pv_badge = local_net_protocol_badge();
                self.load_qr_matrix(&uri);
                self.set_controls_for_phase(false);
                self.set_sas_text("");
                self.set_status_text(&format!(
                    "请用手机端「设置 → 扫码配对」扫描二维码（剩余 {secs} 秒 · 协议 {pv_badge}）\n监听地址：{addr}\n电脑指纹：{fp}"
                ));
            }
            Err(err) => {
                self.load_qr_matrix("");
                self.set_controls_for_phase(false);
                self.set_status_text(&format!(
                    "发起配对失败：{}",
                    format_hub_ui_error_message(&err.to_string())
                ));
            }
        }
    }

    fn poll_state(&self) {
        if self.closed.get() || self.mut_state.borrow().completed {
            return;
        }
        let Ok(v) = dispatch_action_json(&self.service, DataAction::PollPhonePairing) else {
            return;
        };
        match v["state"].as_str().unwrap_or("idle") {
            "waiting" => {
                let addr = v["listen_addr"].as_str().unwrap_or_default();
                let fp = v["fingerprint_short"].as_str().unwrap_or_default();
                let secs = v["expires_in_secs"].as_u64().unwrap_or(0);
                let pv_badge = local_net_protocol_badge();
                self.mut_state.borrow_mut().pending_request_id = None;
                self.set_controls_for_phase(false);
                self.set_status_text(&format!(
                    "请用手机端「设置 → 扫码配对」扫描二维码（剩余 {secs} 秒 · 协议 {pv_badge}）\n监听地址：{addr}\n电脑指纹：{fp}"
                ));
            }
            "confirm_sas" => {
                let req_id = v["request_id"].as_u64().unwrap_or(0);
                let name = v["device_name"].as_str().unwrap_or("未知设备");
                let platform = v["platform"].as_str().unwrap_or("Android");
                let fp = v["fingerprint_short"].as_str().unwrap_or_default();
                let sas = v["sas_code"].as_str().unwrap_or("000 000");
                let secs = v["expires_in_secs"].as_u64().unwrap_or(45);
                self.mut_state.borrow_mut().pending_request_id = Some(req_id);
                self.set_controls_for_phase(true);
                self.set_sas_text(&format!("安全比对码：{sas}"));
                self.set_status_text(&format!(
                    "收到来自「{name}」({platform} · {fp}) 的配对请求\n请核对手机屏幕上显示一致的 6 位数字后点击「确认配对」（剩余 {secs} 秒）"
                ));
            }
            "completed" => {
                let name = v["device_name"].as_str().unwrap_or("手机");
                let prev_copied = {
                    let mut st = self.mut_state.borrow_mut();
                    st.completed = true;
                    st.pending_request_id = None;
                    st.copied_uri.take()
                };
                if let Some(prev) = prev_copied {
                    clear_clipboard_if_matches(self.hwnd.get(), &prev);
                }
                self.set_controls_for_phase(false);
                self.set_sas_text(&format!("已配对：{name}"));
                self.set_status_text("配对完成并已加密保存信任公钥，本窗口可关闭。");
            }
            "burned" => {
                let reason = v["reason"].as_str().unwrap_or("配对口令已失效，请刷新二维码。");
                let prev_copied = {
                    let mut st = self.mut_state.borrow_mut();
                    st.pending_request_id = None;
                    st.copied_uri.take()
                };
                if let Some(prev) = prev_copied {
                    clear_clipboard_if_matches(self.hwnd.get(), &prev);
                }
                self.set_controls_for_phase(false);
                self.set_sas_text("");
                self.set_status_text(reason);
            }
            _ => {}
        }
    }

    fn cleanup_on_close(&self, hwnd: HWND) {
        let was_closed = self.closed.replace(true);
        let (prev_copied, should_cancel) = {
            let mut st = self.mut_state.borrow_mut();
            (st.copied_uri.take(), !was_closed && !st.completed)
        };
        if let Some(prev) = prev_copied {
            clear_clipboard_if_matches(hwnd, &prev);
        }
        if should_cancel {
            let _ = dispatch_action_json(&self.service, DataAction::CancelPhonePairing);
        }
        unsafe {
            let _ = KillTimer(Some(hwnd), IDT_QR_POLL);
        }
    }
}

pub(crate) fn show_qr_pairing_dialog(
    parent: HWND,
    service: Arc<SettingsService>,
    dark: bool,
) -> io::Result<()> {
    let instance = unsafe { GetModuleHandleW(None) }.map_err(io::Error::other)?;
    ensure_dialog_class(HINSTANCE(instance.0), QR_CLASS, Some(qr_dialog_proc))?;

    let (x, y, w, h, dpi) = dialog_rect_for_parent(parent, 500, 610);

    let bg_color = if dark { rgb(32, 32, 32) } else { rgb(249, 249, 248) };
    let bg_brush = unsafe { CreateSolidBrush(bg_color) };
    let font_normal = pairing_font(scale(14, dpi), false);
    let font_sas = pairing_font(scale(26, dpi), true);

    let dlg = Rc::new(QrDialog {
        hwnd: Cell::new(HWND::default()),
        parent,
        service,
        dpi: Cell::new(dpi),
        dark,
        bg_brush,
        font_normal: Cell::new(font_normal),
        font_sas: Cell::new(font_sas),
        attached: Cell::new(false),
        closed: Cell::new(false),
        mut_state: RefCell::new(QrDialogMut {
            uri: String::new(),
            copied_uri: None,
            qr_side: 0,
            qr_modules: Vec::new(),
            pending_request_id: None,
            completed: false,
            status_lbl: HWND::default(),
            sas_lbl: HWND::default(),
            copy_btn: HWND::default(),
            refresh_btn: HWND::default(),
            accept_btn: HWND::default(),
            reject_btn: HWND::default(),
            close_btn: HWND::default(),
        }),
    });
    let ptr_raw = Rc::into_raw(Rc::clone(&dlg));
    let w_title = wide(&format!(
        "配对新手机（后量子局域网握手 · 协议 {}）",
        local_net_protocol_badge()
    ));

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            QR_CLASS,
            PCWSTR(w_title.as_ptr()),
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_CLIPCHILDREN,
            x,
            y,
            w,
            h,
            Some(parent),
            None,
            Some(HINSTANCE(instance.0)),
            Some(ptr_raw.cast()),
        )
    }
    .map_err(|e| {
        if !dlg.attached.get() {
            unsafe { drop(Rc::from_raw(ptr_raw)) };
        }
        io::Error::other(e.to_string())
    })?;

    unsafe {
        let _ = EnableWindow(parent, false);
        let _ = SetTimer(Some(hwnd), IDT_QR_POLL, 250, None);
    }

    let mut msg = MSG::default();
    loop {
        if dlg.closed.get() || !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            break;
        }
        let ok = unsafe { GetMessageW(&raw mut msg, None, 0, 0) };
        if ok.0 <= 0 {
            if ok.0 == 0 {
                unsafe { PostQuitMessage(msg.wParam.0 as i32) };
            }
            break;
        }
        if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_ESCAPE.0 as usize {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        dlg.cleanup_on_close(hwnd);
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
    if unsafe { IsWindow(Some(parent)) }.as_bool() {
        unsafe {
            let _ = EnableWindow(parent, true);
            let _ = SetForegroundWindow(parent);
        }
    }
    Ok(())
}

unsafe extern "system" fn qr_dialog_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        qr_dialog_proc_inner(hwnd, message, wparam, lparam)
    }))
    .unwrap_or(LRESULT(0))
}

fn qr_dialog_proc_inner(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        let ptr_raw = create.lpCreateParams as *const QrDialog;
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr_raw as isize) };
        let dlg = unsafe { &*ptr_raw };
        dlg.attached.set(true);
        dlg.hwnd.set(hwnd);
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }

    let ptr_raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const QrDialog;
    if ptr_raw.is_null() {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    let dlg = unsafe {
        Rc::increment_strong_count(ptr_raw);
        Rc::from_raw(ptr_raw)
    };

    match message {
        WM_CREATE => {
            let dpi = dlg.dpi.get();
            let inst = unsafe { GetModuleHandleW(None) }.unwrap_or_default();

            let make_ctrl = |class: PCWSTR,
                             text: &str,
                             style: u32,
                             x: i32,
                             y: i32,
                             cw: i32,
                             ch: i32,
                             id: u16,
                             font: HFONT|
             -> HWND {
                let w_text = wide(text);
                let h = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        class,
                        PCWSTR(w_text.as_ptr()),
                        WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | style),
                        scale(x, dpi),
                        scale(y, dpi),
                        scale(cw, dpi),
                        scale(ch, dpi),
                        Some(hwnd),
                        Some(HMENU(id as usize as *mut _)),
                        Some(HINSTANCE(inst.0)),
                        None,
                    )
                }
                .unwrap_or_default();
                unsafe {
                    SendMessageW(h, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
                }
                h
            };

            let sas_lbl = make_ctrl(w!("STATIC"), "", STATIC_STYLE_CENTER, 24, 286, 436, 38, IDC_QR_SAS_LBL, dlg.font_sas.get());
            let status_lbl = make_ctrl(w!("STATIC"), "", STATIC_STYLE_LEFT, 24, 330, 436, 100, IDC_QR_STATUS_LBL, dlg.font_normal.get());
            let accept_btn = make_ctrl(w!("BUTTON"), "确认配对", BS_PUSHBUTTON as u32, 118, 438, 115, 34, IDC_QR_ACCEPT, dlg.font_normal.get());
            let reject_btn = make_ctrl(w!("BUTTON"), "拒绝", BS_PUSHBUTTON as u32, 251, 438, 115, 34, IDC_QR_REJECT, dlg.font_normal.get());
            let copy_btn = make_ctrl(w!("BUTTON"), "复制配对链接", BS_PUSHBUTTON as u32, 20, 496, 116, 36, IDC_QR_COPY, dlg.font_normal.get());
            let _paste_btn = make_ctrl(w!("BUTTON"), "校验粘贴链接", BS_PUSHBUTTON as u32, 144, 496, 116, 36, IDC_QR_CHECK_PASTE, dlg.font_normal.get());
            let refresh_btn = make_ctrl(w!("BUTTON"), "刷新二维码", BS_PUSHBUTTON as u32, 268, 496, 104, 36, IDC_QR_REFRESH, dlg.font_normal.get());
            let close_btn = make_ctrl(w!("BUTTON"), "关闭", BS_PUSHBUTTON as u32, 380, 496, 84, 36, IDC_QR_CLOSE, dlg.font_normal.get());

            {
                let mut st = dlg.mut_state.borrow_mut();
                st.sas_lbl = sas_lbl;
                st.status_lbl = status_lbl;
                st.accept_btn = accept_btn;
                st.reject_btn = reject_btn;
                st.copy_btn = copy_btn;
                st.refresh_btn = refresh_btn;
                st.close_btn = close_btn;
            }
            dlg.start_or_refresh_window();
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            let ptr = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *const QrDialog;
            if !ptr.is_null() {
                unsafe { drop(Rc::from_raw(ptr)) };
            }
            return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
        }
        WM_CTLCOLORSTATIC => {
            let dc = HDC(wparam.0 as *mut _);
            let txt = if dlg.dark { rgb(242, 242, 242) } else { rgb(28, 28, 28) };
            let bg = if dlg.dark { rgb(32, 32, 32) } else { rgb(249, 249, 248) };
            unsafe {
                SetTextColor(dc, txt);
                SetBkColor(dc, bg);
            }
            return LRESULT(dlg.bg_brush.0 as isize);
        }
        WM_ERASEBKGND => {
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &raw mut rc);
                FillRect(HDC(wparam.0 as *mut _), &rc, dlg.bg_brush);
            }
            return LRESULT(1);
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = unsafe { BeginPaint(hwnd, &raw mut ps) };
            let (qr_side, qr_modules) = {
                let st = dlg.mut_state.borrow();
                (st.qr_side, st.qr_modules.clone())
            };
            let dpi = dlg.dpi.get();
            let area = RECT {
                left: scale(120, dpi),
                top: scale(18, dpi),
                right: scale(368, dpi),
                bottom: scale(266, dpi),
            };
            unsafe {
                let white_brush = CreateSolidBrush(rgb(255, 255, 255));
                FillRect(dc, &area, white_brush);
                let _ = DeleteObject(HGDIOBJ(white_brush.0));
            }
            if qr_side > 0 && qr_modules.len() == qr_side * qr_side {
                let quiet = 4usize;
                let total = qr_side + quiet * 2;
                let box_w = area.right - area.left;
                let cell = (box_w / total as i32).max(2);
                let drawn = cell * total as i32;
                let ox = area.left + (box_w - drawn) / 2;
                let oy = area.top + ((area.bottom - area.top) - drawn) / 2;
                let black_brush = unsafe { CreateSolidBrush(rgb(18, 18, 18)) };
                for row in 0..qr_side {
                    for col in 0..qr_side {
                        if qr_modules[row * qr_side + col] {
                            let mr = RECT {
                                left: ox + (col + quiet) as i32 * cell,
                                top: oy + (row + quiet) as i32 * cell,
                                right: ox + (col + quiet + 1) as i32 * cell,
                                bottom: oy + (row + quiet + 1) as i32 * cell,
                            };
                            unsafe {
                                FillRect(dc, &mr, black_brush);
                            }
                        }
                    }
                }
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(black_brush.0));
                }
            }
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            return LRESULT(0);
        }
        WM_DPICHANGED => {
            let new_dpi = crate::dpi_util::wparam_dpi(wparam, hwnd);
            dlg.dpi.set(new_dpi);
            let font_normal = replace_dialog_font(&dlg.font_normal, pairing_font(scale(14, new_dpi), false));
            let font_sas = replace_dialog_font(&dlg.font_sas, pairing_font(scale(26, new_dpi), true));
            apply_dialog_dpi_rect(hwnd, lparam);
            move_dialog_child(hwnd, IDC_QR_SAS_LBL, 24, 286, 436, 38, new_dpi, font_sas);
            move_dialog_child(hwnd, IDC_QR_STATUS_LBL, 24, 330, 436, 100, new_dpi, font_normal);
            move_dialog_child(hwnd, IDC_QR_ACCEPT, 118, 438, 115, 34, new_dpi, font_normal);
            move_dialog_child(hwnd, IDC_QR_REJECT, 251, 438, 115, 34, new_dpi, font_normal);
            move_dialog_child(hwnd, IDC_QR_COPY, 20, 496, 116, 36, new_dpi, font_normal);
            move_dialog_child(hwnd, IDC_QR_CHECK_PASTE, 144, 496, 116, 36, new_dpi, font_normal);
            move_dialog_child(hwnd, IDC_QR_REFRESH, 268, 496, 104, 36, new_dpi, font_normal);
            move_dialog_child(hwnd, IDC_QR_CLOSE, 380, 496, 84, 36, new_dpi, font_normal);
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == IDT_QR_POLL => {
            dlg.poll_state();
            return LRESULT(0);
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xffff) as u16;
            let code = (wparam.0 >> 16) as u16;
            if code == BN_CLICKED as u16 {
                match id {
                    IDC_QR_COPY => {
                        let uri = dlg.mut_state.borrow().uri.clone();
                        if !uri.is_empty() {
                            match copy_pairing_uri_excluding_history(hwnd, &uri) {
                                Ok(()) => {
                                    dlg.mut_state.borrow_mut().copied_uri = Some(uri);
                                    dlg.set_status_text("已复制一次性配对链接（已禁止写入剪贴板历史与云同步，关闭窗口自动清除）。");
                                }
                                Err(err) => dlg.set_status_text(&format!("复制失败：{err}")),
                            }
                        }
                    }
                    IDC_QR_CHECK_PASTE => {
                        let _ = show_paste_pairing_uri_dialog(hwnd, dlg.dark);
                    }
                    IDC_QR_REFRESH => {
                        dlg.start_or_refresh_window();
                    }
                    IDC_QR_ACCEPT | IDC_QR_REJECT => {
                        let accept = id == IDC_QR_ACCEPT;
                        let req_id = dlg.mut_state.borrow().pending_request_id;
                        if let Some(req_id) = req_id {
                            match dispatch_action_json(
                                &dlg.service,
                                DataAction::RespondPhonePairing {
                                    request_id: req_id,
                                    accept,
                                },
                            ) {
                                Ok(_) => {
                                    if accept {
                                        dlg.poll_state();
                                    } else {
                                        dlg.set_controls_for_phase(false);
                                        dlg.set_sas_text("");
                                        dlg.set_status_text("已拒绝该配对请求，请点击「刷新二维码」重新生成。");
                                    }
                                }
                                Err(err) => dlg.set_status_text(&format!("操作失败：{err}")),
                            }
                        }
                    }
                    IDC_QR_CLOSE => {
                        unsafe {
                            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                        }
                    }
                    _ => {}
                }
            }
            return LRESULT(0);
        }
        WM_CLOSE => {
            dlg.cleanup_on_close(hwnd);
            if unsafe { IsWindow(Some(dlg.parent)) }.as_bool() {
                unsafe {
                    let _ = EnableWindow(dlg.parent, true);
                }
            }
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

// ---------------------------------------------------------------------------
// 1b. Zero-Packet Paste Pairing URI Pre-Check Dialog
// ---------------------------------------------------------------------------

struct PasteUriDialog {
    hwnd: Cell<HWND>,
    parent: HWND,
    dpi: Cell<u32>,
    dark: bool,
    bg_brush: HBRUSH,
    edit_bg_brush: HBRUSH,
    font_ui: Cell<HFONT>,
    font_mono: Cell<HFONT>,
    edit_hwnd: Cell<HWND>,
    attached: Cell<bool>,
    closed: Cell<bool>,
}

impl Drop for PasteUriDialog {
    fn drop(&mut self) {
        if !self.bg_brush.0.is_null() {
            let _ = unsafe { DeleteObject(HGDIOBJ(self.bg_brush.0)) };
        }
        if !self.edit_bg_brush.0.is_null() {
            let _ = unsafe { DeleteObject(HGDIOBJ(self.edit_bg_brush.0)) };
        }
        let fu = self.font_ui.get();
        if !fu.is_invalid() {
            let _ = unsafe { DeleteObject(HGDIOBJ(fu.0)) };
        }
        let fm = self.font_mono.get();
        if !fm.is_invalid() {
            let _ = unsafe { DeleteObject(HGDIOBJ(fm.0)) };
        }
    }
}

pub(crate) fn show_paste_pairing_uri_dialog(parent: HWND, dark: bool) -> io::Result<()> {
    let instance = unsafe { GetModuleHandleW(None) }.map_err(io::Error::other)?;
    ensure_dialog_class(
        HINSTANCE(instance.0),
        PASTE_URI_CLASS,
        Some(paste_uri_dialog_proc),
    )?;

    let (x, y, w, h, dpi) = dialog_rect_for_parent(parent, 490, 210);
    let bg_color = if dark { rgb(32, 32, 32) } else { rgb(249, 249, 248) };
    let edit_bg_color = if dark { rgb(24, 24, 24) } else { rgb(255, 255, 255) };
    let bg_brush = unsafe { CreateSolidBrush(bg_color) };
    let edit_bg_brush = unsafe { CreateSolidBrush(edit_bg_color) };
    let font_ui = pairing_font(scale(14, dpi), false);
    let font_mono = pairing_mono_font(scale(13, dpi));

    let dlg = Rc::new(PasteUriDialog {
        hwnd: Cell::new(HWND::default()),
        parent,
        dpi: Cell::new(dpi),
        dark,
        bg_brush,
        edit_bg_brush,
        font_ui: Cell::new(font_ui),
        font_mono: Cell::new(font_mono),
        edit_hwnd: Cell::new(HWND::default()),
        attached: Cell::new(false),
        closed: Cell::new(false),
    });
    let ptr_raw = Rc::into_raw(Rc::clone(&dlg));
    let w_title = wide(&format!(
        "校验配对链接协议版本（本机 {} · 零发包前置拦截）",
        local_net_protocol_badge()
    ));

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            PASTE_URI_CLASS,
            PCWSTR(w_title.as_ptr()),
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_CLIPCHILDREN,
            x,
            y,
            w,
            h,
            Some(parent),
            None,
            Some(HINSTANCE(instance.0)),
            Some(ptr_raw.cast()),
        )
    }
    .map_err(|e| {
        if !dlg.attached.get() {
            unsafe { drop(Rc::from_raw(ptr_raw)) };
        }
        io::Error::other(e.to_string())
    })?;

    unsafe {
        let _ = EnableWindow(parent, false);
    }
    let mut msg = MSG::default();
    loop {
        if dlg.closed.get() || !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            break;
        }
        let ok = unsafe { GetMessageW(&raw mut msg, None, 0, 0) };
        if ok.0 <= 0 {
            if ok.0 == 0 {
                unsafe { PostQuitMessage(msg.wParam.0 as i32) };
            }
            break;
        }
        if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_ESCAPE.0 as usize {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        dlg.closed.set(true);
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
    if unsafe { IsWindow(Some(parent)) }.as_bool() {
        unsafe {
            let _ = EnableWindow(parent, true);
            let _ = SetForegroundWindow(parent);
        }
    }
    Ok(())
}

unsafe extern "system" fn paste_uri_dialog_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        paste_uri_dialog_proc_inner(hwnd, message, wparam, lparam)
    }))
    .unwrap_or(LRESULT(0))
}

fn paste_uri_dialog_proc_inner(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        let ptr_raw = create.lpCreateParams as *const PasteUriDialog;
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr_raw as isize) };
        let dlg = unsafe { &*ptr_raw };
        dlg.attached.set(true);
        dlg.hwnd.set(hwnd);
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }

    let ptr_raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const PasteUriDialog;
    if ptr_raw.is_null() {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    let dlg = unsafe {
        Rc::increment_strong_count(ptr_raw);
        Rc::from_raw(ptr_raw)
    };

    match message {
        WM_CREATE => {
            let dpi = dlg.dpi.get();
            let inst = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
            let w_hint = wide(&format!(
                "请粘贴配对链接（cnime://pair?v=3&pv={}&...），将在不发送任何网络包的前提下校验双方协议版本：",
                ime_p2p_quic::local_net_protocol_version()
            ));
            let hint = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    PCWSTR(w_hint.as_ptr()),
                    WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | STATIC_STYLE_LEFT),
                    scale(20, dpi),
                    scale(16, dpi),
                    scale(434, dpi),
                    scale(40, dpi),
                    Some(hwnd),
                    Some(HMENU(IDC_PASTE_HINT_LBL as usize as *mut _)),
                    Some(HINSTANCE(inst.0)),
                    None,
                )
            }
            .unwrap_or_default();
            unsafe {
                SendMessageW(
                    hint,
                    WM_SETFONT,
                    Some(WPARAM(dlg.font_ui.get().0 as usize)),
                    Some(LPARAM(1)),
                );
            }

            let edit = unsafe {
                CreateWindowExW(
                    WS_EX_CLIENTEDGE,
                    w!("EDIT"),
                    w!(""),
                    WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32),
                    scale(20, dpi),
                    scale(64, dpi),
                    scale(434, dpi),
                    scale(30, dpi),
                    Some(hwnd),
                    Some(HMENU(IDC_PASTE_EDIT as usize as *mut _)),
                    Some(HINSTANCE(inst.0)),
                    None,
                )
            }
            .unwrap_or_default();
            unsafe {
                SendMessageW(
                    edit,
                    WM_SETFONT,
                    Some(WPARAM(dlg.font_mono.get().0 as usize)),
                    Some(LPARAM(1)),
                );
            }
            dlg.edit_hwnd.set(edit);

            for (id, title, x, w_dp) in [
                (IDC_PASTE_CHECK, "立即校验", 20, 118),
                (IDC_PASTE_FROM_CLIP, "从剪贴板粘贴", 148, 128),
                (IDC_PASTE_CLOSE, "关闭", 364, 90),
            ] {
                let w_title = wide(title);
                let btn = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("BUTTON"),
                        PCWSTR(w_title.as_ptr()),
                        WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | BS_PUSHBUTTON as u32),
                        scale(x, dpi),
                        scale(114, dpi),
                        scale(w_dp, dpi),
                        scale(34, dpi),
                        Some(hwnd),
                        Some(HMENU(id as usize as *mut _)),
                        Some(HINSTANCE(inst.0)),
                        None,
                    )
                }
                .unwrap_or_default();
                unsafe {
                    SendMessageW(
                        btn,
                        WM_SETFONT,
                        Some(WPARAM(dlg.font_ui.get().0 as usize)),
                        Some(LPARAM(1)),
                    );
                }
            }
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            let ptr = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *const PasteUriDialog;
            if !ptr.is_null() {
                unsafe { drop(Rc::from_raw(ptr)) };
            }
            return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
        }
        WM_CTLCOLORSTATIC => {
            let dc = HDC(wparam.0 as *mut _);
            let txt = if dlg.dark { rgb(242, 242, 242) } else { rgb(28, 28, 28) };
            let bg = if dlg.dark { rgb(32, 32, 32) } else { rgb(249, 249, 248) };
            unsafe {
                SetTextColor(dc, txt);
                SetBkColor(dc, bg);
            }
            return LRESULT(dlg.bg_brush.0 as isize);
        }
        WM_CTLCOLOREDIT => {
            let dc = HDC(wparam.0 as *mut _);
            let txt = if dlg.dark { rgb(232, 232, 232) } else { rgb(24, 24, 24) };
            let bg = if dlg.dark { rgb(24, 24, 24) } else { rgb(255, 255, 255) };
            unsafe {
                SetTextColor(dc, txt);
                SetBkColor(dc, bg);
            }
            return LRESULT(dlg.edit_bg_brush.0 as isize);
        }
        WM_ERASEBKGND => {
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &raw mut rc);
                FillRect(HDC(wparam.0 as *mut _), &rc, dlg.bg_brush);
            }
            return LRESULT(1);
        }
        WM_DPICHANGED => {
            let new_dpi = crate::dpi_util::wparam_dpi(wparam, hwnd);
            dlg.dpi.set(new_dpi);
            let font_ui = replace_dialog_font(&dlg.font_ui, pairing_font(scale(14, new_dpi), false));
            let font_mono =
                replace_dialog_font(&dlg.font_mono, pairing_mono_font(scale(13, new_dpi)));
            apply_dialog_dpi_rect(hwnd, lparam);
            move_dialog_child(hwnd, IDC_PASTE_HINT_LBL, 20, 16, 434, 40, new_dpi, font_ui);
            move_dialog_child(hwnd, IDC_PASTE_EDIT, 20, 64, 434, 30, new_dpi, font_mono);
            move_dialog_child(hwnd, IDC_PASTE_CHECK, 20, 114, 118, 34, new_dpi, font_ui);
            move_dialog_child(hwnd, IDC_PASTE_FROM_CLIP, 148, 114, 128, 34, new_dpi, font_ui);
            move_dialog_child(hwnd, IDC_PASTE_CLOSE, 364, 114, 90, 34, new_dpi, font_ui);
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            return LRESULT(0);
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xffff) as u16;
            let code = (wparam.0 >> 16) as u16;
            if code == BN_CLICKED as u16 {
                match id {
                    IDC_PASTE_FROM_CLIP => {
                        if let Some(clip) = read_clipboard_unicode_text(hwnd) {
                            let w_clip = wide(clip.trim());
                            unsafe {
                                let _ = SetWindowTextW(dlg.edit_hwnd.get(), PCWSTR(w_clip.as_ptr()));
                            }
                        }
                    }
                    IDC_PASTE_CHECK => {
                        let raw = control_text(dlg.edit_hwnd.get());
                        let result = inspect_pasted_pairing_uri_for_ui(&raw);
                        let w_msg = wide(&result.message);
                        let w_title = wide(result.title);
                        let icon = if result.compatible {
                            MB_OK | MB_ICONINFORMATION
                        } else {
                            MB_OK | MB_ICONWARNING
                        };
                        unsafe {
                            MessageBoxW(
                                Some(hwnd),
                                PCWSTR(w_msg.as_ptr()),
                                PCWSTR(w_title.as_ptr()),
                                icon,
                            );
                        }
                    }
                    IDC_PASTE_CLOSE => unsafe {
                        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    },
                    _ => {}
                }
            }
            return LRESULT(0);
        }
        WM_CLOSE => {
            dlg.closed.set(true);
            if unsafe { IsWindow(Some(dlg.parent)) }.as_bool() {
                unsafe {
                    let _ = EnableWindow(dlg.parent, true);
                }
            }
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

// ---------------------------------------------------------------------------
// 2. Paired Phones Dialog (re-entrancy safe)
// ---------------------------------------------------------------------------

struct PhonesDialogMut {
    list_hwnd: HWND,
    items: Vec<Value>,
}

struct PhonesDialog {
    hwnd: Cell<HWND>,
    parent: HWND,
    service: Arc<SettingsService>,
    dpi: Cell<u32>,
    dark: bool,
    bg_brush: HBRUSH,
    list_bg_brush: HBRUSH,
    font: Cell<HFONT>,
    attached: Cell<bool>,
    closed: Cell<bool>,
    mut_state: RefCell<PhonesDialogMut>,
}

impl Drop for PhonesDialog {
    fn drop(&mut self) {
        if !self.bg_brush.0.is_null() {
            let _ = unsafe { DeleteObject(HGDIOBJ(self.bg_brush.0)) };
        }
        if !self.list_bg_brush.0.is_null() {
            let _ = unsafe { DeleteObject(HGDIOBJ(self.list_bg_brush.0)) };
        }
        let fh = self.font.get();
        if !fh.is_invalid() {
            let _ = unsafe { DeleteObject(HGDIOBJ(fh.0)) };
        }
    }
}

impl PhonesDialog {
    fn reload(&self) {
        let list_hwnd = self.mut_state.borrow().list_hwnd;
        unsafe {
            SendMessageW(list_hwnd, LB_RESETCONTENT, None, None);
        }
        let mut new_items = Vec::new();
        let mut labels = Vec::new();
        match dispatch_action_json(&self.service, DataAction::ListPairedPhones) {
            Ok(Value::Array(arr)) if !arr.is_empty() => {
                for item in arr {
                    labels.push(format_paired_phone_item_label(&item));
                    new_items.push(item);
                }
            }
            Ok(_) => {
                labels.push("暂无已配对的手机".to_owned());
            }
            Err(err) => {
                labels.push(format_hub_ui_error_message(&err.to_string()));
            }
        }
        self.mut_state.borrow_mut().items = new_items;
        for label in labels {
            let w_label = wide(&label);
            unsafe {
                SendMessageW(
                    list_hwnd,
                    LB_ADDSTRING,
                    None,
                    Some(LPARAM(w_label.as_ptr() as isize)),
                );
            }
        }
    }
}

pub(crate) fn show_paired_phones_dialog(
    parent: HWND,
    service: Arc<SettingsService>,
    dark: bool,
) -> io::Result<()> {
    let instance = unsafe { GetModuleHandleW(None) }.map_err(io::Error::other)?;
    ensure_dialog_class(HINSTANCE(instance.0), PHONES_CLASS, Some(phones_dialog_proc))?;

    let (x, y, w, h, dpi) = dialog_rect_for_parent(parent, 460, 340);

    let bg_color = if dark { rgb(32, 32, 32) } else { rgb(249, 249, 248) };
    let list_bg_color = if dark { rgb(44, 44, 44) } else { rgb(255, 255, 255) };
    let bg_brush = unsafe { CreateSolidBrush(bg_color) };
    let list_bg_brush = unsafe { CreateSolidBrush(list_bg_color) };
    let font = pairing_font(scale(14, dpi), false);

    let dlg = Rc::new(PhonesDialog {
        hwnd: Cell::new(HWND::default()),
        parent,
        service,
        dpi: Cell::new(dpi),
        dark,
        bg_brush,
        list_bg_brush,
        font: Cell::new(font),
        attached: Cell::new(false),
        closed: Cell::new(false),
        mut_state: RefCell::new(PhonesDialogMut {
            list_hwnd: HWND::default(),
            items: Vec::new(),
        }),
    });
    let ptr_raw = Rc::into_raw(Rc::clone(&dlg));
    let w_title = wide(&format!(
        "已配对手机列表（协议 {}）",
        local_net_protocol_badge()
    ));
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            PHONES_CLASS,
            PCWSTR(w_title.as_ptr()),
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_CLIPCHILDREN,
            x,
            y,
            w,
            h,
            Some(parent),
            None,
            Some(HINSTANCE(instance.0)),
            Some(ptr_raw.cast()),
        )
    }
    .map_err(|e| {
        if !dlg.attached.get() {
            unsafe { drop(Rc::from_raw(ptr_raw)) };
        }
        io::Error::other(e.to_string())
    })?;

    unsafe {
        let _ = EnableWindow(parent, false);
    }
    let mut msg = MSG::default();
    loop {
        if dlg.closed.get() || !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            break;
        }
        let ok = unsafe { GetMessageW(&raw mut msg, None, 0, 0) };
        if ok.0 <= 0 {
            if ok.0 == 0 {
                unsafe { PostQuitMessage(msg.wParam.0 as i32) };
            }
            break;
        }
        if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_ESCAPE.0 as usize {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        dlg.closed.set(true);
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
    if unsafe { IsWindow(Some(parent)) }.as_bool() {
        unsafe {
            let _ = EnableWindow(parent, true);
            let _ = SetForegroundWindow(parent);
        }
    }
    Ok(())
}

unsafe extern "system" fn phones_dialog_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        phones_dialog_proc_inner(hwnd, message, wparam, lparam)
    }))
    .unwrap_or(LRESULT(0))
}

fn phones_dialog_proc_inner(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        let ptr_raw = create.lpCreateParams as *const PhonesDialog;
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr_raw as isize) };
        let dlg = unsafe { &*ptr_raw };
        dlg.attached.set(true);
        dlg.hwnd.set(hwnd);
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }

    let ptr_raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const PhonesDialog;
    if ptr_raw.is_null() {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    let dlg = unsafe {
        Rc::increment_strong_count(ptr_raw);
        Rc::from_raw(ptr_raw)
    };

    match message {
        WM_CREATE => {
            let dpi = dlg.dpi.get();
            let inst = unsafe { GetModuleHandleW(None) }.unwrap_or_default();

            let list = unsafe {
                CreateWindowExW(
                    WS_EX_CLIENTEDGE,
                    w!("LISTBOX"),
                    w!(""),
                    WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_VSCROLL.0 | LBS_NOTIFY as u32),
                    scale(20, dpi),
                    scale(18, dpi),
                    scale(404, dpi),
                    scale(210, dpi),
                    Some(hwnd),
                    Some(HMENU(IDC_PHONES_LIST as usize as *mut _)),
                    Some(HINSTANCE(inst.0)),
                    None,
                )
            }
            .unwrap_or_default();
            unsafe {
                SendMessageW(list, WM_SETFONT, Some(WPARAM(dlg.font.get().0 as usize)), Some(LPARAM(1)));
            }
            dlg.mut_state.borrow_mut().list_hwnd = list;

            for (id, title, x) in [(IDC_PHONES_UNPAIR, "移除本地配对", 20), (IDC_PHONES_CLOSE, "关闭", 314)] {
                let w_title = wide(title);
                let btn = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("BUTTON"),
                        PCWSTR(w_title.as_ptr()),
                        WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | BS_PUSHBUTTON as u32),
                        scale(x, dpi),
                        scale(246, dpi),
                        scale(110, dpi),
                        scale(34, dpi),
                        Some(hwnd),
                        Some(HMENU(id as usize as *mut _)),
                        Some(HINSTANCE(inst.0)),
                        None,
                    )
                }
                .unwrap_or_default();
                unsafe {
                    SendMessageW(btn, WM_SETFONT, Some(WPARAM(dlg.font.get().0 as usize)), Some(LPARAM(1)));
                }
            }
            dlg.reload();
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            let ptr = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *const PhonesDialog;
            if !ptr.is_null() {
                unsafe { drop(Rc::from_raw(ptr)) };
            }
            return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
        }
        WM_CTLCOLORLISTBOX => {
            let dc = HDC(wparam.0 as *mut _);
            let txt = if dlg.dark { rgb(242, 242, 242) } else { rgb(28, 28, 28) };
            let bg = if dlg.dark { rgb(44, 44, 44) } else { rgb(255, 255, 255) };
            unsafe {
                SetTextColor(dc, txt);
                SetBkColor(dc, bg);
            }
            return LRESULT(dlg.list_bg_brush.0 as isize);
        }
        WM_ERASEBKGND => {
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &raw mut rc);
                FillRect(HDC(wparam.0 as *mut _), &rc, dlg.bg_brush);
            }
            return LRESULT(1);
        }
        WM_DPICHANGED => {
            let new_dpi = crate::dpi_util::wparam_dpi(wparam, hwnd);
            dlg.dpi.set(new_dpi);
            let font = replace_dialog_font(&dlg.font, pairing_font(scale(14, new_dpi), false));
            apply_dialog_dpi_rect(hwnd, lparam);
            move_dialog_child(hwnd, IDC_PHONES_LIST, 20, 18, 404, 210, new_dpi, font);
            move_dialog_child(hwnd, IDC_PHONES_UNPAIR, 20, 246, 110, 34, new_dpi, font);
            move_dialog_child(hwnd, IDC_PHONES_CLOSE, 314, 246, 110, 34, new_dpi, font);
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            return LRESULT(0);
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xffff) as u16;
            let code = (wparam.0 >> 16) as u16;
            if code == BN_CLICKED as u16 {
                match id {
                    IDC_PHONES_UNPAIR => {
                        let list_hwnd = dlg.mut_state.borrow().list_hwnd;
                        let sel = unsafe { SendMessageW(list_hwnd, LB_GETCURSEL, None, None) }.0;
                        let selected = if sel >= 0 {
                            dlg.mut_state.borrow().items.get(sel as usize).cloned()
                        } else {
                            None
                        };
                        if let Some(item) = selected {
                            let name = item["device_name"].as_str().unwrap_or("手机");
                            let dev_id = item["device_id_hex"].as_str().unwrap_or_default().to_owned();
                            if confirm(
                                hwnd,
                                &format!("确定移除本地配对「{name}」吗？\r\n移除后该设备将被本机拒绝直连；若该设备仍绑定在 imehub 云账号下，请前往网页控制台管理或撤销云端设备。"),
                            ) {
                                let _ = dispatch_action_json(&dlg.service, DataAction::UnpairPhone(dev_id));
                                if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                                    dlg.reload();
                                }
                            }
                        }
                    }
                    IDC_PHONES_CLOSE => {
                        unsafe {
                            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                        }
                    }
                    _ => {}
                }
            }
            return LRESULT(0);
        }
        WM_CLOSE => {
            dlg.closed.set(true);
            if unsafe { IsWindow(Some(dlg.parent)) }.as_bool() {
                unsafe {
                    let _ = EnableWindow(dlg.parent, true);
                }
            }
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

// ---------------------------------------------------------------------------
// 3. Full-script Lua Proposal Review Dialog (P0-9)
// ---------------------------------------------------------------------------

struct LuaReviewDialog {
    hwnd: Cell<HWND>,
    parent: HWND,
    dpi: Cell<u32>,
    dark: bool,
    bg_brush: HBRUSH,
    edit_bg_brush: HBRUSH,
    font_ui: Cell<HFONT>,
    font_mono: Cell<HFONT>,
    header_text: String,
    script_crlf: String,
    attached: Cell<bool>,
    closed: Cell<bool>,
    decision: Cell<Option<bool>>,
}

impl Drop for LuaReviewDialog {
    fn drop(&mut self) {
        if !self.bg_brush.0.is_null() {
            let _ = unsafe { DeleteObject(HGDIOBJ(self.bg_brush.0)) };
        }
        if !self.edit_bg_brush.0.is_null() {
            let _ = unsafe { DeleteObject(HGDIOBJ(self.edit_bg_brush.0)) };
        }
        let fu = self.font_ui.get();
        if !fu.is_invalid() {
            let _ = unsafe { DeleteObject(HGDIOBJ(fu.0)) };
        }
        let fm = self.font_mono.get();
        if !fm.is_invalid() {
            let _ = unsafe { DeleteObject(HGDIOBJ(fm.0)) };
        }
    }
}

pub(crate) fn show_lua_review_dialog(
    parent: HWND,
    from_dev: &str,
    sha384_hex: &str,
    script: &str,
    dark: bool,
) -> io::Result<Option<bool>> {
    let instance = unsafe { GetModuleHandleW(None) }.map_err(io::Error::other)?;
    ensure_dialog_class(
        HINSTANCE(instance.0),
        LUA_REVIEW_CLASS,
        Some(lua_review_dialog_proc),
    )?;

    let (x, y, w, h, dpi) = dialog_rect_for_parent(parent, 640, 540);

    let bg_color = if dark { rgb(32, 32, 32) } else { rgb(249, 249, 248) };
    let edit_bg_color = if dark { rgb(24, 24, 24) } else { rgb(255, 255, 255) };
    let bg_brush = unsafe { CreateSolidBrush(bg_color) };
    let edit_bg_brush = unsafe { CreateSolidBrush(edit_bg_color) };
    let font_ui = pairing_font(scale(14, dpi), false);
    let font_mono = pairing_mono_font(scale(13, dpi));

    let lines = script.lines().count();
    let header_text = format!(
        "来自「{from_dev}」的 Lua 扩展规则提案（{} 字节 / {} 行）\r\nSHA-384：{sha384_hex}\r\n请完整审阅下方全部脚本内容后再决定是否保存并加载：",
        script.len(),
        lines
    );
    let script_crlf = normalize_crlf(script);

    let dlg = Rc::new(LuaReviewDialog {
        hwnd: Cell::new(HWND::default()),
        parent,
        dpi: Cell::new(dpi),
        dark,
        bg_brush,
        edit_bg_brush,
        font_ui: Cell::new(font_ui),
        font_mono: Cell::new(font_mono),
        header_text,
        script_crlf,
        attached: Cell::new(false),
        closed: Cell::new(false),
        decision: Cell::new(None),
    });
    let ptr_raw = Rc::into_raw(Rc::clone(&dlg));
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            LUA_REVIEW_CLASS,
            w!("审核来自手机的 Lua 扩展规则"),
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_CLIPCHILDREN,
            x,
            y,
            w,
            h,
            Some(parent),
            None,
            Some(HINSTANCE(instance.0)),
            Some(ptr_raw.cast()),
        )
    }
    .map_err(|e| {
        if !dlg.attached.get() {
            unsafe { drop(Rc::from_raw(ptr_raw)) };
        }
        io::Error::other(e.to_string())
    })?;

    unsafe {
        let _ = EnableWindow(parent, false);
    }
    let mut msg = MSG::default();
    loop {
        if dlg.closed.get() || !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            break;
        }
        let ok = unsafe { GetMessageW(&raw mut msg, None, 0, 0) };
        if ok.0 <= 0 {
            if ok.0 == 0 {
                unsafe { PostQuitMessage(msg.wParam.0 as i32) };
            }
            break;
        }
        if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_ESCAPE.0 as usize {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        dlg.closed.set(true);
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
    if unsafe { IsWindow(Some(parent)) }.as_bool() {
        unsafe {
            let _ = EnableWindow(parent, true);
            let _ = SetForegroundWindow(parent);
        }
    }
    Ok(dlg.decision.get())
}

unsafe extern "system" fn lua_review_dialog_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        lua_review_dialog_proc_inner(hwnd, message, wparam, lparam)
    }))
    .unwrap_or(LRESULT(0))
}

fn lua_review_dialog_proc_inner(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        let ptr_raw = create.lpCreateParams as *const LuaReviewDialog;
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr_raw as isize) };
        let dlg = unsafe { &*ptr_raw };
        dlg.attached.set(true);
        dlg.hwnd.set(hwnd);
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }

    let ptr_raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const LuaReviewDialog;
    if ptr_raw.is_null() {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    let dlg = unsafe {
        Rc::increment_strong_count(ptr_raw);
        Rc::from_raw(ptr_raw)
    };

    match message {
        WM_CREATE => {
            let dpi = dlg.dpi.get();
            let inst = unsafe { GetModuleHandleW(None) }.unwrap_or_default();

            let w_hdr = wide(&dlg.header_text);
            let hdr = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    PCWSTR(w_hdr.as_ptr()),
                    WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | STATIC_STYLE_LEFT),
                    scale(20, dpi),
                    scale(14, dpi),
                    scale(584, dpi),
                    scale(68, dpi),
                    Some(hwnd),
                    Some(HMENU(IDC_LUA_HEADER_LBL as usize as *mut _)),
                    Some(HINSTANCE(inst.0)),
                    None,
                )
            }
            .unwrap_or_default();
            unsafe {
                SendMessageW(hdr, WM_SETFONT, Some(WPARAM(dlg.font_ui.get().0 as usize)), Some(LPARAM(1)));
            }

            let edit = unsafe {
                CreateWindowExW(
                    WS_EX_CLIENTEDGE,
                    w!("EDIT"),
                    w!(""),
                    WINDOW_STYLE(
                        WS_CHILD.0
                            | WS_VISIBLE.0
                            | WS_VSCROLL.0
                            | WS_HSCROLL.0
                            | WS_BORDER.0
                            | EDIT_STYLE_MULTILINE_RO,
                    ),
                    scale(20, dpi),
                    scale(88, dpi),
                    scale(584, dpi),
                    scale(342, dpi),
                    Some(hwnd),
                    Some(HMENU(IDC_LUA_SCRIPT_EDIT as usize as *mut _)),
                    Some(HINSTANCE(inst.0)),
                    None,
                )
            }
            .unwrap_or_default();
            let w_script = wide(&dlg.script_crlf);
            unsafe {
                SendMessageW(edit, WM_SETFONT, Some(WPARAM(dlg.font_mono.get().0 as usize)), Some(LPARAM(1)));
                // Allow full script lengths well beyond the 32 KiB default EDIT buffer limit.
                SendMessageW(edit, EM_SETLIMITTEXT_MSG, Some(WPARAM(0)), Some(LPARAM(0)));
                let _ = SetWindowTextW(edit, PCWSTR(w_script.as_ptr()));
            }

            for (id, title, x, w_dp) in [
                (IDC_LUA_APPROVE, "批准并加载", 20, 136),
                (IDC_LUA_REJECT, "拒绝并丢弃", 168, 136),
                (IDC_LUA_CANCEL, "暂不处理", 494, 110),
            ] {
                let w_title = wide(title);
                let btn = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("BUTTON"),
                        PCWSTR(w_title.as_ptr()),
                        WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | BS_PUSHBUTTON as u32),
                        scale(x, dpi),
                        scale(446, dpi),
                        scale(w_dp, dpi),
                        scale(36, dpi),
                        Some(hwnd),
                        Some(HMENU(id as usize as *mut _)),
                        Some(HINSTANCE(inst.0)),
                        None,
                    )
                }
                .unwrap_or_default();
                unsafe {
                    SendMessageW(btn, WM_SETFONT, Some(WPARAM(dlg.font_ui.get().0 as usize)), Some(LPARAM(1)));
                }
            }
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            let ptr = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *const LuaReviewDialog;
            if !ptr.is_null() {
                unsafe { drop(Rc::from_raw(ptr)) };
            }
            return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
        }
        WM_CTLCOLORSTATIC => {
            let ctrl = HWND(lparam.0 as *mut _);
            let ctrl_id = unsafe { GetDlgCtrlID(ctrl) } as u16;
            let dc = HDC(wparam.0 as *mut _);
            if ctrl_id == IDC_LUA_SCRIPT_EDIT {
                let txt = if dlg.dark { rgb(232, 232, 232) } else { rgb(24, 24, 24) };
                let bg = if dlg.dark { rgb(24, 24, 24) } else { rgb(255, 255, 255) };
                unsafe {
                    SetTextColor(dc, txt);
                    SetBkColor(dc, bg);
                }
                return LRESULT(dlg.edit_bg_brush.0 as isize);
            }
            let txt = if dlg.dark { rgb(242, 242, 242) } else { rgb(28, 28, 28) };
            let bg = if dlg.dark { rgb(32, 32, 32) } else { rgb(249, 249, 248) };
            unsafe {
                SetTextColor(dc, txt);
                SetBkColor(dc, bg);
            }
            return LRESULT(dlg.bg_brush.0 as isize);
        }
        WM_CTLCOLOREDIT => {
            let dc = HDC(wparam.0 as *mut _);
            let txt = if dlg.dark { rgb(232, 232, 232) } else { rgb(24, 24, 24) };
            let bg = if dlg.dark { rgb(24, 24, 24) } else { rgb(255, 255, 255) };
            unsafe {
                SetTextColor(dc, txt);
                SetBkColor(dc, bg);
            }
            return LRESULT(dlg.edit_bg_brush.0 as isize);
        }
        WM_DPICHANGED => {
            let new_dpi = crate::dpi_util::wparam_dpi(wparam, hwnd);
            dlg.dpi.set(new_dpi);
            let font_ui = replace_dialog_font(&dlg.font_ui, pairing_font(scale(14, new_dpi), false));
            let font_mono = replace_dialog_font(&dlg.font_mono, pairing_mono_font(scale(13, new_dpi)));
            apply_dialog_dpi_rect(hwnd, lparam);
            move_dialog_child(hwnd, IDC_LUA_HEADER_LBL, 20, 14, 584, 68, new_dpi, font_ui);
            move_dialog_child(hwnd, IDC_LUA_SCRIPT_EDIT, 20, 88, 584, 342, new_dpi, font_mono);
            move_dialog_child(hwnd, IDC_LUA_APPROVE, 20, 446, 136, 36, new_dpi, font_ui);
            move_dialog_child(hwnd, IDC_LUA_REJECT, 168, 446, 136, 36, new_dpi, font_ui);
            move_dialog_child(hwnd, IDC_LUA_CANCEL, 494, 446, 110, 36, new_dpi, font_ui);
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            return LRESULT(0);
        }
        WM_ERASEBKGND => {
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &raw mut rc);
                FillRect(HDC(wparam.0 as *mut _), &rc, dlg.bg_brush);
            }
            return LRESULT(1);
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xffff) as u16;
            let code = (wparam.0 >> 16) as u16;
            if code == BN_CLICKED as u16 {
                match id {
                    IDC_LUA_APPROVE => {
                        dlg.decision.set(Some(true));
                        unsafe {
                            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                        }
                    }
                    IDC_LUA_REJECT => {
                        dlg.decision.set(Some(false));
                        unsafe {
                            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                        }
                    }
                    IDC_LUA_CANCEL => {
                        dlg.decision.set(None);
                        unsafe {
                            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                        }
                    }
                    _ => {}
                }
            }
            return LRESULT(0);
        }
        WM_CLOSE => {
            dlg.closed.set(true);
            if unsafe { IsWindow(Some(dlg.parent)) }.as_bool() {
                unsafe {
                    let _ = EnableWindow(dlg.parent, true);
                }
            }
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

// ---------------------------------------------------------------------------
// 4. Hub Account Center Dialog (re-entrancy safe + non-blocking linking + URL validation)
// ---------------------------------------------------------------------------

struct HubDialogMut {
    status_hwnd: HWND,
    list_hwnd: HWND,
    link_btn_hwnd: HWND,
    sync_btn_hwnd: HWND,
    lua_btn_hwnd: HWND,
    linked: bool,
    polling: bool,
    fast_status_poll: bool,
    browser_opened: bool,
    active_timer_ms: Option<u32>,
    last_status_text: String,
    last_peer_lines: Vec<String>,
    hub_base_url: String,
    pending_lua: Option<(String, String, String)>,
    last_dir_sync_seq: u64,
    awaiting_sync_seq: Option<u64>,
    sync_feedback: Option<String>,
}

fn desired_hub_poll_interval_ms_for_sync(
    closed: bool,
    polling_link: bool,
    sync_active_or_cooldown: bool,
) -> Option<u32> {
    if closed {
        None
    } else if polling_link || sync_active_or_cooldown {
        Some(HUB_LINK_POLL_INTERVAL_MS)
    } else {
        Some(HUB_STATUS_POLL_INTERVAL_MS)
    }
}

#[cfg(test)]
fn desired_hub_poll_interval_ms(closed: bool, polling_link: bool) -> Option<u32> {
    desired_hub_poll_interval_ms_for_sync(closed, polling_link, false)
}

struct HubDialog {
    hwnd: Cell<HWND>,
    parent: HWND,
    service: Arc<SettingsService>,
    dpi: Cell<u32>,
    dark: bool,
    bg_brush: HBRUSH,
    list_bg_brush: HBRUSH,
    font: Cell<HFONT>,
    attached: Cell<bool>,
    closed: Cell<bool>,
    mut_state: RefCell<HubDialogMut>,
}

impl Drop for HubDialog {
    fn drop(&mut self) {
        if !self.bg_brush.is_invalid() {
            let _ = unsafe { DeleteObject(HGDIOBJ(self.bg_brush.0)) };
        }
        if !self.list_bg_brush.is_invalid() {
            let _ = unsafe { DeleteObject(HGDIOBJ(self.list_bg_brush.0)) };
        }
        let fh = self.font.get();
        if !fh.is_invalid() {
            let _ = unsafe { DeleteObject(HGDIOBJ(fh.0)) };
        }
    }
}

impl HubDialog {
    fn refresh(&self) {
        let v = match dispatch_action_json(&self.service, DataAction::HubAccountStatus) {
            Ok(v) => v,
            Err(err) => {
                self.set_status_text(&format_hub_ui_error_message(&err.to_string()));
                return;
            }
        };
        let linked = v["linked"].as_bool().unwrap_or(false);
        let hub_url = v["hub_base_url"]
            .as_str()
            .unwrap_or("https://imehub.socie.link")
            .to_owned();
        let pending_lua = v.get("pending_lua").filter(|x| !x.is_null()).map(|p| {
            (
                p["from_device_name"].as_str().unwrap_or("手机").to_owned(),
                p["sha384_hex"].as_str().unwrap_or("").to_owned(),
                p["script"].as_str().unwrap_or("").to_owned(),
            )
        });
        let peer_lines: Vec<String> = v["peers"]
            .as_array()
            .map(|arr| arr.iter().map(format_hub_peer_item_label).collect())
            .unwrap_or_default();
        let dir_seq = v["dir_seq"].as_u64().unwrap_or(0);
        let trusted_cloud_peers = v["trusted_cloud_peers"].as_u64().unwrap_or(0);
        let dir_sync_in_flight = v["dir_sync_in_flight"].as_bool().unwrap_or(false);
        let dir_sync_seq = v["dir_sync_seq"].as_u64().unwrap_or(0);
        let dir_sync_last_ok = v["dir_sync_last_ok"].as_bool();
        let dir_sync_last_error = v["dir_sync_last_error"].as_str();
        let cooldown_remaining = v["dir_sync_cooldown_remaining_secs"]
            .as_u64()
            .unwrap_or(0);

        let (
            list_hwnd,
            link_btn_hwnd,
            sync_btn_hwnd,
            lua_btn_hwnd,
            is_polling,
            peers_changed,
            sync_feedback,
        ) = {
            let mut st = self.mut_state.borrow_mut();
            st.linked = linked;
            st.hub_base_url = hub_url.clone();
            st.pending_lua = pending_lua.clone();
            st.last_dir_sync_seq = dir_sync_seq;
            if !linked {
                st.awaiting_sync_seq = None;
                st.sync_feedback = None;
            } else if let Some(prev_seq) = st.awaiting_sync_seq
                && dir_sync_seq > prev_seq
                && !dir_sync_in_flight
            {
                st.awaiting_sync_seq = None;
                st.sync_feedback = Some(if dir_sync_last_ok == Some(true) {
                    format!(
                        "目录同步成功：dir_seq={dir_seq}，已信任云端设备 {trusted_cloud_peers} 台。"
                    )
                } else {
                    let err_msg = format_hub_ui_error_message(
                        dir_sync_last_error.unwrap_or("网络或服务端暂不可用"),
                    );
                    format!("目录同步失败：{err_msg}")
                });
            }
            st.fast_status_poll =
                linked && (dir_sync_in_flight || cooldown_remaining > 0 || st.awaiting_sync_seq.is_some());
            let peers_changed = st.last_peer_lines != peer_lines;
            if peers_changed {
                st.last_peer_lines = peer_lines.clone();
            }
            (
                st.list_hwnd,
                st.link_btn_hwnd,
                st.sync_btn_hwnd,
                st.lua_btn_hwnd,
                st.polling,
                peers_changed,
                st.sync_feedback.clone(),
            )
        };

        let mut status_text = format_hub_status_summary(&v);
        if let Some(fb) = sync_feedback.as_deref() {
            status_text.push_str("\r\n");
            status_text.push_str(fb);
        }
        if !is_polling {
            self.set_status_text(&status_text);
        }
        let link_title = wide(if linked {
            "解绑本机账号"
        } else if is_polling {
            "正在绑定…"
        } else {
            "绑定 imehub 账号"
        });
        let sync_title_str = if dir_sync_in_flight {
            "同步中…".to_owned()
        } else if linked && cooldown_remaining > 0 {
            format!("冷却 {cooldown_remaining}s")
        } else {
            "同步云端设备".to_owned()
        };
        let sync_title = wide(&sync_title_str);
        unsafe {
            let _ = EnableWindow(lua_btn_hwnd, pending_lua.is_some());
            let _ = EnableWindow(link_btn_hwnd, !is_polling || linked);
            let _ = SetWindowTextW(link_btn_hwnd, PCWSTR(link_title.as_ptr()));
            let _ = EnableWindow(
                sync_btn_hwnd,
                linked && !is_polling && !dir_sync_in_flight && cooldown_remaining == 0,
            );
            let _ = SetWindowTextW(sync_btn_hwnd, PCWSTR(sync_title.as_ptr()));
        }
        if peers_changed {
            unsafe {
                SendMessageW(list_hwnd, LB_RESETCONTENT, None, None);
            }
            for line in peer_lines {
                let w_line = wide(&line);
                unsafe {
                    SendMessageW(
                        list_hwnd,
                        LB_ADDSTRING,
                        None,
                        Some(LPARAM(w_line.as_ptr() as isize)),
                    );
                }
            }
        }
        self.sync_poll_timer(self.hwnd.get());
    }

    fn set_status_text(&self, text: &str) {
        let status_hwnd = {
            let mut st = self.mut_state.borrow_mut();
            if st.last_status_text == text {
                return;
            }
            st.last_status_text.clear();
            st.last_status_text.push_str(text);
            st.status_hwnd
        };
        let w_status = wide(text);
        unsafe {
            let _ = SetWindowTextW(status_hwnd, PCWSTR(w_status.as_ptr()));
        }
    }

    fn sync_poll_timer(&self, hwnd: HWND) {
        if hwnd.0.is_null() {
            return;
        }
        let (desired, current) = {
            let st = self.mut_state.borrow();
            (
                desired_hub_poll_interval_ms_for_sync(
                    self.closed.get(),
                    st.polling,
                    st.fast_status_poll,
                ),
                st.active_timer_ms,
            )
        };
        if current == desired {
            return;
        }
        match desired {
            Some(ms) => {
                let ok = unsafe { SetTimer(Some(hwnd), IDT_HUB_POLL, ms, None) } != 0;
                self.mut_state.borrow_mut().active_timer_ms = if ok { Some(ms) } else { None };
            }
            None => {
                unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_HUB_POLL);
                }
                self.mut_state.borrow_mut().active_timer_ms = None;
            }
        }
    }

    fn stop_link_polling(&self, hwnd: HWND) {
        {
            let mut st = self.mut_state.borrow_mut();
            st.polling = false;
            st.browser_opened = false;
        }
        self.sync_poll_timer(hwnd);
    }

    fn stop_all_polling(&self, hwnd: HWND) {
        {
            let mut st = self.mut_state.borrow_mut();
            st.polling = false;
            st.fast_status_poll = false;
            st.browser_opened = false;
            st.active_timer_ms = None;
        }
        if !hwnd.0.is_null() {
            unsafe {
                let _ = KillTimer(Some(hwnd), IDT_HUB_POLL);
            }
        }
    }
}

pub(crate) fn show_hub_account_dialog(
    parent: HWND,
    service: Arc<SettingsService>,
    dark: bool,
) -> io::Result<()> {
    let instance = unsafe { GetModuleHandleW(None) }.map_err(io::Error::other)?;
    ensure_dialog_class(HINSTANCE(instance.0), HUB_CLASS, Some(hub_dialog_proc))?;

    let (x, y, w, h, dpi) = dialog_rect_for_parent(parent, 616, 490);
    let bg_color = if dark { rgb(32, 32, 32) } else { rgb(249, 249, 248) };
    let list_bg_color = if dark { rgb(44, 44, 44) } else { rgb(255, 255, 255) };
    let bg_brush = unsafe { CreateSolidBrush(bg_color) };
    let list_bg_brush = unsafe { CreateSolidBrush(list_bg_color) };
    let font = pairing_font(scale(14, dpi), false);

    let dlg = Rc::new(HubDialog {
        hwnd: Cell::new(HWND::default()),
        parent,
        service,
        dpi: Cell::new(dpi),
        dark,
        bg_brush,
        list_bg_brush,
        font: Cell::new(font),
        attached: Cell::new(false),
        closed: Cell::new(false),
        mut_state: RefCell::new(HubDialogMut {
            status_hwnd: HWND::default(),
            list_hwnd: HWND::default(),
            link_btn_hwnd: HWND::default(),
            sync_btn_hwnd: HWND::default(),
            lua_btn_hwnd: HWND::default(),
            linked: false,
            polling: false,
            fast_status_poll: false,
            browser_opened: false,
            active_timer_ms: None,
            last_status_text: String::new(),
            last_peer_lines: Vec::new(),
            hub_base_url: "https://imehub.socie.link".to_owned(),
            pending_lua: None,
            last_dir_sync_seq: 0,
            awaiting_sync_seq: None,
            sync_feedback: None,
        }),
    });
    let ptr_raw = Rc::into_raw(Rc::clone(&dlg));
    let w_title = wide(&format!(
        "多端协同中心（imehub.socie.link · 协议 {}）",
        local_net_protocol_badge()
    ));
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            HUB_CLASS,
            PCWSTR(w_title.as_ptr()),
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_CLIPCHILDREN,
            x,
            y,
            w,
            h,
            Some(parent),
            None,
            Some(HINSTANCE(instance.0)),
            Some(ptr_raw.cast()),
        )
    }
    .map_err(|e| {
        if !dlg.attached.get() {
            unsafe { drop(Rc::from_raw(ptr_raw)) };
        }
        io::Error::other(e.to_string())
    })?;

    unsafe {
        let _ = EnableWindow(parent, false);
    }
    let mut msg = MSG::default();
    loop {
        if dlg.closed.get() || !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            break;
        }
        let ok = unsafe { GetMessageW(&raw mut msg, None, 0, 0) };
        if ok.0 <= 0 {
            if ok.0 == 0 {
                unsafe { PostQuitMessage(msg.wParam.0 as i32) };
            }
            break;
        }
        if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_ESCAPE.0 as usize {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        dlg.closed.set(true);
        dlg.stop_all_polling(hwnd);
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
    if unsafe { IsWindow(Some(parent)) }.as_bool() {
        unsafe {
            let _ = EnableWindow(parent, true);
            let _ = SetForegroundWindow(parent);
        }
    }
    Ok(())
}

unsafe extern "system" fn hub_dialog_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        hub_dialog_proc_inner(hwnd, message, wparam, lparam)
    }))
    .unwrap_or(LRESULT(0))
}

fn hub_dialog_proc_inner(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        let ptr_raw = create.lpCreateParams as *const HubDialog;
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr_raw as isize) };
        let dlg = unsafe { &*ptr_raw };
        dlg.attached.set(true);
        dlg.hwnd.set(hwnd);
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }

    let ptr_raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const HubDialog;
    if ptr_raw.is_null() {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    let dlg = unsafe {
        Rc::increment_strong_count(ptr_raw);
        Rc::from_raw(ptr_raw)
    };

    match message {
        WM_CREATE => {
            let dpi = dlg.dpi.get();
            let inst = unsafe { GetModuleHandleW(None) }.unwrap_or_default();

            let status = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!(""),
                    WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | STATIC_STYLE_LEFT),
                    scale(20, dpi),
                    scale(16, dpi),
                    scale(560, dpi),
                    scale(138, dpi),
                    Some(hwnd),
                    Some(HMENU(IDC_HUB_STATUS_LBL as usize as *mut _)),
                    Some(HINSTANCE(inst.0)),
                    None,
                )
            }
            .unwrap_or_default();
            unsafe {
                SendMessageW(status, WM_SETFONT, Some(WPARAM(dlg.font.get().0 as usize)), Some(LPARAM(1)));
            }

            let list = unsafe {
                CreateWindowExW(
                    WS_EX_CLIENTEDGE,
                    w!("LISTBOX"),
                    w!(""),
                    WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_VSCROLL.0 | LBS_NOTIFY as u32),
                    scale(20, dpi),
                    scale(162, dpi),
                    scale(560, dpi),
                    scale(190, dpi),
                    Some(hwnd),
                    Some(HMENU(IDC_HUB_PEERS_LIST as usize as *mut _)),
                    Some(HINSTANCE(inst.0)),
                    None,
                )
            }
            .unwrap_or_default();
            unsafe {
                SendMessageW(list, WM_SETFONT, Some(WPARAM(dlg.font.get().0 as usize)), Some(LPARAM(1)));
            }

            let mut link_btn = HWND::default();
            let mut sync_btn = HWND::default();
            let mut lua_btn = HWND::default();
            for (id, title, x, w_dp) in [
                (IDC_HUB_LINK_OR_UNLINK, "绑定 imehub 账号", 20, 136),
                (IDC_HUB_SYNC_DIR, "同步云端设备", 164, 108),
                (IDC_HUB_OPEN_WEB, "网页控制台", 280, 94),
                (IDC_HUB_REVIEW_LUA, "审核 Lua 规则", 382, 114),
                (IDC_HUB_CLOSE, "关闭", 504, 76),
            ] {
                let w_title = wide(title);
                let btn = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("BUTTON"),
                        PCWSTR(w_title.as_ptr()),
                        WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | BS_PUSHBUTTON as u32),
                        scale(x, dpi),
                        scale(368, dpi),
                        scale(w_dp, dpi),
                        scale(36, dpi),
                        Some(hwnd),
                        Some(HMENU(id as usize as *mut _)),
                        Some(HINSTANCE(inst.0)),
                        None,
                    )
                }
                .unwrap_or_default();
                unsafe {
                    SendMessageW(btn, WM_SETFONT, Some(WPARAM(dlg.font.get().0 as usize)), Some(LPARAM(1)));
                }
                if id == IDC_HUB_LINK_OR_UNLINK {
                    link_btn = btn;
                } else if id == IDC_HUB_SYNC_DIR {
                    sync_btn = btn;
                } else if id == IDC_HUB_REVIEW_LUA {
                    lua_btn = btn;
                }
            }
            {
                let mut st = dlg.mut_state.borrow_mut();
                st.status_hwnd = status;
                st.list_hwnd = list;
                st.link_btn_hwnd = link_btn;
                st.sync_btn_hwnd = sync_btn;
                st.lua_btn_hwnd = lua_btn;
            }
            dlg.refresh();
            dlg.sync_poll_timer(hwnd);
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            dlg.closed.set(true);
            dlg.stop_all_polling(hwnd);
            let ptr = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *const HubDialog;
            if !ptr.is_null() {
                unsafe { drop(Rc::from_raw(ptr)) };
            }
            return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
        }
        WM_CTLCOLORSTATIC => {
            let dc = HDC(wparam.0 as *mut _);
            let txt = if dlg.dark { rgb(242, 242, 242) } else { rgb(28, 28, 28) };
            let bg = if dlg.dark { rgb(32, 32, 32) } else { rgb(249, 249, 248) };
            unsafe {
                SetTextColor(dc, txt);
                SetBkColor(dc, bg);
            }
            return LRESULT(dlg.bg_brush.0 as isize);
        }
        WM_CTLCOLORLISTBOX => {
            let dc = HDC(wparam.0 as *mut _);
            let txt = if dlg.dark { rgb(242, 242, 242) } else { rgb(28, 28, 28) };
            let bg = if dlg.dark { rgb(44, 44, 44) } else { rgb(255, 255, 255) };
            unsafe {
                SetTextColor(dc, txt);
                SetBkColor(dc, bg);
            }
            return LRESULT(dlg.list_bg_brush.0 as isize);
        }
        WM_ERASEBKGND => {
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &raw mut rc);
                FillRect(HDC(wparam.0 as *mut _), &rc, dlg.bg_brush);
            }
            return LRESULT(1);
        }
        WM_DPICHANGED => {
            let new_dpi = crate::dpi_util::wparam_dpi(wparam, hwnd);
            dlg.dpi.set(new_dpi);
            let font = replace_dialog_font(&dlg.font, pairing_font(scale(14, new_dpi), false));
            apply_dialog_dpi_rect(hwnd, lparam);
            move_dialog_child(hwnd, IDC_HUB_STATUS_LBL, 20, 16, 560, 138, new_dpi, font);
            move_dialog_child(hwnd, IDC_HUB_PEERS_LIST, 20, 162, 560, 190, new_dpi, font);
            move_dialog_child(hwnd, IDC_HUB_LINK_OR_UNLINK, 20, 368, 136, 36, new_dpi, font);
            move_dialog_child(hwnd, IDC_HUB_SYNC_DIR, 164, 368, 108, 36, new_dpi, font);
            move_dialog_child(hwnd, IDC_HUB_OPEN_WEB, 280, 368, 94, 36, new_dpi, font);
            move_dialog_child(hwnd, IDC_HUB_REVIEW_LUA, 382, 368, 114, 36, new_dpi, font);
            move_dialog_child(hwnd, IDC_HUB_CLOSE, 504, 368, 76, 36, new_dpi, font);
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == IDT_HUB_POLL => {
            if dlg.closed.get() {
                return LRESULT(0);
            }
            let should_poll = dlg.mut_state.borrow().polling;
            if should_poll {
                if let Ok(v) = dispatch_action_json(&dlg.service, DataAction::PollHubAccountLink) {
                    match v["state"].as_str() {
                        Some("starting") => {
                            dlg.set_status_text("正在向 imehub 申请一次性设备授权码，请稍候…");
                        }
                        Some("waiting") => {
                            let user_code = v["user_code"].as_str().unwrap_or("");
                            let verify_url = v["verify_url"].as_str().unwrap_or("");
                            let hub_base_url = v["hub_base_url"]
                                .as_str()
                                .unwrap_or("https://imehub.socie.link");
                            if let Err(err) =
                                ime_p2p_quic::validate_hub_verify_url(verify_url, hub_base_url)
                            {
                                dlg.stop_link_polling(hwnd);
                                dlg.refresh();
                                show_error(
                                    hwnd,
                                    &format!("服务端返回的授权验证链接未通过安全校验：{err}"),
                                );
                                return LRESULT(0);
                            }
                            let open_now = {
                                let mut st = dlg.mut_state.borrow_mut();
                                let open = !st.browser_opened;
                                st.browser_opened = true;
                                open
                            };
                            let msg = format!(
                                "授权码：{user_code}\r\n请在浏览器登录并确认（地址：{verify_url}）…"
                            );
                            dlg.set_status_text(&msg);
                            if open_now {
                                let w_url = wide(verify_url);
                                unsafe {
                                    ShellExecuteW(
                                        Some(hwnd),
                                        w!("open"),
                                        PCWSTR(w_url.as_ptr()),
                                        None,
                                        None,
                                        SW_SHOWNORMAL,
                                    );
                                }
                            }
                        }
                        Some("linked") => {
                            dlg.stop_link_polling(hwnd);
                            dlg.refresh();
                            if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                                confirm(hwnd, "imehub 账号绑定成功！本机已进入跨网协同网络。");
                            }
                        }
                        Some("expired") => {
                            dlg.stop_link_polling(hwnd);
                            dlg.refresh();
                            if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                                show_error(hwnd, "授权码已过期，请重新点击「绑定 imehub 账号」。");
                            }
                        }
                        Some("error") => {
                            let raw_msg = v["message"].as_str().unwrap_or("未知网络错误");
                            let msg = format_hub_ui_error_message(raw_msg);
                            dlg.stop_link_polling(hwnd);
                            dlg.refresh();
                            dlg.set_status_text(&msg);
                            if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                                show_error(hwnd, &format!("imehub 绑定失败：{msg}"));
                            }
                        }
                        Some("idle") => {
                            dlg.stop_link_polling(hwnd);
                            dlg.refresh();
                        }
                        _ => {}
                    }
                }
            } else {
                dlg.refresh();
            }
            return LRESULT(0);
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xffff) as u16;
            let code = (wparam.0 >> 16) as u16;
            if code == BN_CLICKED as u16 {
                match id {
                    IDC_HUB_LINK_OR_UNLINK => {
                        let (linked, polling, link_btn_hwnd) = {
                            let st = dlg.mut_state.borrow();
                            (st.linked, st.polling, st.link_btn_hwnd)
                        };
                        if linked {
                            if confirm(
                                hwnd,
                                "确定解除本机的 imehub 云账号绑定吗？\r\n解绑后将退出跨网云端协同，但已通过扫码建立的局域网本地配对会继续保留。",
                            ) {
                                let _ = dispatch_action_json(&dlg.service, DataAction::UnlinkHubAccount);
                                if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                                    dlg.refresh();
                                }
                            }
                        } else if !polling {
                            match dispatch_action_json(&dlg.service, DataAction::StartHubAccountLink) {
                                Ok(_) => {
                                    {
                                        let mut st = dlg.mut_state.borrow_mut();
                                        st.polling = true;
                                        st.browser_opened = false;
                                    }
                                    dlg.set_status_text(
                                        "正在向 imehub 申请一次性设备授权码，请稍候…",
                                    );
                                    let w_btn = wide("正在绑定…");
                                    unsafe {
                                        let _ = SetWindowTextW(link_btn_hwnd, PCWSTR(w_btn.as_ptr()));
                                        let _ = EnableWindow(link_btn_hwnd, false);
                                    }
                                    dlg.sync_poll_timer(hwnd);
                                }
                                Err(err) => {
                                    let msg = format_hub_ui_error_message(&err.to_string());
                                    dlg.set_status_text(&msg);
                                    show_error(hwnd, &format!("发起 imehub 绑定失败：{msg}"));
                                }
                            }
                        }
                    }
                    IDC_HUB_SYNC_DIR => {
                        match dispatch_action_json(&dlg.service, DataAction::RefreshHubDirectory) {
                            Ok(v) => {
                                let fb = format_hub_manual_sync_trigger_feedback(&v);
                                {
                                    let mut st = dlg.mut_state.borrow_mut();
                                    match v["status"].as_str() {
                                        Some("triggered") | Some("in_progress") => {
                                            let prev = v["prev_sync_seq"]
                                                .as_u64()
                                                .unwrap_or(st.last_dir_sync_seq);
                                            st.awaiting_sync_seq = Some(prev);
                                        }
                                        _ => {}
                                    }
                                    st.sync_feedback = Some(fb);
                                }
                                if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                                    dlg.refresh();
                                }
                            }
                            Err(err) => {
                                let msg = format_hub_ui_error_message(&err.to_string());
                                dlg.mut_state.borrow_mut().sync_feedback =
                                    Some(format!("目录同步触发失败：{msg}"));
                                if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                                    dlg.refresh();
                                    show_error(hwnd, &format!("同步云端设备失败：{msg}"));
                                }
                            }
                        }
                    }
                    IDC_HUB_OPEN_WEB => {
                        let hub_base = dlg.mut_state.borrow().hub_base_url.clone();
                        let url = format!("{}/devices", hub_base.trim_end_matches('/'));
                        if let Err(err) = ime_p2p_quic::validate_hub_verify_url(&url, &hub_base) {
                            show_error(hwnd, &format!("控制台链接校验失败：{err}"));
                        } else {
                            let w_url = wide(&url);
                            unsafe {
                                ShellExecuteW(
                                    Some(hwnd),
                                    w!("open"),
                                    PCWSTR(w_url.as_ptr()),
                                    None,
                                    None,
                                    SW_SHOWNORMAL,
                                );
                            }
                        }
                    }
                    IDC_HUB_REVIEW_LUA => {
                        let pending = dlg.mut_state.borrow().pending_lua.clone();
                        if let Some((from_dev, sha, script)) = pending {
                            match show_lua_review_dialog(hwnd, &from_dev, &sha, &script, dlg.dark) {
                                Ok(Some(accept)) => {
                                    match dispatch_action_json(
                                        &dlg.service,
                                        DataAction::RespondPendingLua {
                                            accept,
                                            expected_sha384_hex: sha,
                                        },
                                    ) {
                                        Ok(v) => {
                                            if accept && v["applied"].as_bool() == Some(false) {
                                                show_error(
                                                    hwnd,
                                                    "待审核的 Lua 提案内容已变化或过期，未应用。",
                                                );
                                            }
                                        }
                                        Err(err) => {
                                            show_error(hwnd, &format!("处理 Lua 规则失败：{err}"));
                                        }
                                    }
                                    if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                                        dlg.refresh();
                                    }
                                }
                                Ok(None) => {}
                                Err(err) => {
                                    show_error(hwnd, &format!("无法打开 Lua 审核窗口：{err}"));
                                }
                            }
                        }
                    }
                    IDC_HUB_CLOSE => {
                        unsafe {
                            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                        }
                    }
                    _ => {}
                }
            }
            return LRESULT(0);
        }
        WM_CLOSE => {
            dlg.closed.set(true);
            dlg.stop_all_polling(hwnd);
            if unsafe { IsWindow(Some(dlg.parent)) }.as_bool() {
                unsafe {
                    let _ = EnableWindow(dlg.parent, true);
                }
            }
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}
