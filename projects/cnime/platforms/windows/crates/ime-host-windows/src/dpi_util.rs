//! Shared Per-Monitor v2 DPI query and coordinate-scaling helpers for Windows UI surfaces.

use windows::Win32::Foundation::{HWND, WPARAM};
use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, GetDpiForWindow,
    MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext, SetThreadDpiAwarenessContext,
};

pub(crate) fn enable_per_monitor_v2() {
    // SAFETY: Process/thread DPI awareness is configured at entry; failures when a manifest or
    // parent runtime already locked the process mode are intentionally ignored.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub(crate) fn monitor_dpi(monitor: HMONITOR) -> u32 {
    if monitor.is_invalid() {
        return 96;
    }
    let mut dpi_x = 0_u32;
    let mut dpi_y = 0_u32;
    // SAFETY: `monitor` was checked non-null and output pointers are writable stack locals.
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_ok()
        && dpi_x > 0
    {
        dpi_x.max(96)
    } else {
        96
    }
}

pub(crate) fn window_dpi(hwnd: HWND) -> u32 {
    if !hwnd.is_invalid() {
        // SAFETY: `hwnd` is non-null; `GetDpiForWindow` returns 0 if invalid.
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        if dpi > 0 {
            return dpi.max(96);
        }
        // SAFETY: `MONITOR_DEFAULTTONEAREST` always yields a valid or primary monitor.
        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        return monitor_dpi(monitor);
    }
    96
}

pub(crate) fn wparam_dpi(wparam: WPARAM, hwnd: HWND) -> u32 {
    let hi = ((wparam.0 >> 16) & 0xffff) as u32;
    let lo = (wparam.0 & 0xffff) as u32;
    let raw = if hi > 0 { hi } else { lo };
    if raw >= 48 {
        raw.max(96)
    } else {
        window_dpi(hwnd)
    }
}

pub(crate) fn scale_dip(value: i32, dpi: u32) -> i32 {
    let scaled = i64::from(value)
        .saturating_mul(i64::from(dpi.max(1)))
        .saturating_add(48)
        / 96;
    i32::try_from(scaled).unwrap_or(if scaled < 0 { i32::MIN } else { i32::MAX })
}

pub(crate) fn unscale_px(value: i32, dpi: u32) -> i32 {
    let dpi = i64::from(dpi.max(1));
    let unscaled = if value >= 0 {
        (i64::from(value).saturating_mul(96) + dpi / 2) / dpi
    } else {
        (i64::from(value).saturating_mul(96) - dpi / 2) / dpi
    };
    i32::try_from(unscaled).unwrap_or(if unscaled < 0 { i32::MIN } else { i32::MAX })
}

pub(crate) fn effective_dpi(base_dpi: u32, ui_scale: u8, high_dpi_ui_scale: u8) -> u32 {
    let pct = if base_dpi >= ime_preferences_windows::HIGH_DPI_THRESHOLD && high_dpi_ui_scale != 0
    {
        high_dpi_ui_scale.clamp(
            ime_preferences_windows::UI_SCALE_MIN,
            ime_preferences_windows::UI_SCALE_MAX,
        )
    } else {
        ui_scale.clamp(
            ime_preferences_windows::UI_SCALE_MIN,
            ime_preferences_windows::UI_SCALE_MAX,
        )
    };
    ((base_dpi.max(1).saturating_mul(u32::from(pct))).saturating_add(50) / 100).max(48)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_and_unscale_roundtrip_handles_signed_coordinates() {
        for dpi in [96_u32, 120, 144, 192] {
            for value in [-120, -26, 0, 26, 304, 1020] {
                let px = scale_dip(value, dpi);
                let back = unscale_px(px, dpi);
                assert!((back - value).abs() <= 1, "value={value} dpi={dpi} px={px} back={back}");
            }
        }
    }

    #[test]
    fn effective_dpi_selects_high_dpi_override_only_above_threshold() {
        assert_eq!(effective_dpi(96, 100, 125), 96);
        assert_eq!(effective_dpi(120, 100, 125), 120);
        assert_eq!(effective_dpi(144, 100, 125), 180);
        assert_eq!(effective_dpi(192, 100, 125), 240);
        assert_eq!(effective_dpi(192, 110, 0), 211);
    }
}
