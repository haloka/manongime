#![windows_subsystem = "windows"]
use windows::{
    Win32::{
        Foundation::{LPARAM, WPARAM},
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
                SetThreadDpiAwarenessContext,
            },
            WindowsAndMessaging::*,
        },
    },
    core::w,
};
fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let result = (|| -> windows::core::Result<()> {
        let hwnd = unsafe { FindWindowW(w!("MaNongIme.HostedStatusBar.v1"), None) }?;
        let mut process = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut process));
            let _ = AllowSetForegroundWindow(process);
        }
        let message = unsafe { RegisterWindowMessageW(w!("MaNongIme.OpenSettings.v1")) };
        unsafe { PostMessageW(Some(hwnd), message, WPARAM(0), LPARAM(0)) }
    })();
    if result.is_err() {
        unsafe {
            MessageBoxW(
                None,
                w!("输入服务尚未运行，请先切换到本输入法，再打开设置。"),
                w!("当码农想要个输入法"),
                MB_OK | MB_ICONINFORMATION,
            );
        }
    }
}
