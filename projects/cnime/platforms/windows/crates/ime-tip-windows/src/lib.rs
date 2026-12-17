#![allow(unsafe_code)]

mod candidate_ui;
mod commit_record;
mod counter;
mod diag_log;
mod diagnostics;
mod display;
mod edit_session;
mod emergency_candidate_strip;
mod factory;
mod identity;
mod input_settings;
mod ipc_bridge;
pub mod ipc_worker;
mod key;
mod keyboard_switch;
mod output_script;
mod service;
mod typing_stats;

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};

use counter::{attach_diagnostics, can_unload_now, publish_snapshot};
use factory::ClassFactory;
pub use identity::{
    CANDIDATE_UI_GUID, CHINESE_MODE_ICON_RESOURCE_ID, DIRECT_MODE_ICON_RESOURCE_ID,
    DISPLAY_ATTRIBUTE_GUID, ENGINEERING_DISPLAY_NAME, LANGUAGE_PROFILE_GUID,
    PRODUCT_ICON_RESOURCE_ID, PRODUCT_ICON_RESOURCE_INDEX, SIMPLIFIED_CHINESE_LANGID, TIP_CLSID,
};
use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, E_FAIL, E_POINTER, S_FALSE, S_OK};
use windows::core::{ComObject, GUID, HRESULT, IUnknown, Interface};

/// Returns the only class factory exposed by this engineering TIP.
///
/// # Safety
/// `rclsid` and `riid` must be readable GUID pointers and `ppv` must be a writable
/// COM out pointer when non-null, as required by the COM ABI.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    // SAFETY: `ppv` was checked for null and COM requires it to be writable.
    unsafe { ppv.write(std::ptr::null_mut()) };

    match catch_unwind(AssertUnwindSafe(|| {
        attach_diagnostics();
        if rclsid.is_null() || riid.is_null() {
            return E_POINTER;
        }
        // SAFETY: pointers were checked above; COM supplies readable GUID values.
        if unsafe { *rclsid } != TIP_CLSID {
            return CLASS_E_CLASSNOTAVAILABLE;
        }

        let factory = ComObject::new(ClassFactory::new());
        let unknown: IUnknown = factory.to_interface();
        // SAFETY: COM validated `ppv`; QueryInterface validates `riid`.
        unsafe { unknown.query(riid, ppv) }
    })) {
        Ok(hr) => hr,
        Err(_) => E_FAIL,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    let can_unload = can_unload_now();
    publish_snapshot();
    if can_unload {
        diag_log::shutdown();
        diagnostics::detach();
        S_OK
    } else {
        S_FALSE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::IClassFactory;
    use windows::Win32::UI::TextServices::{ITfDisplayAttributeProvider, ITfTextInputProcessorEx};

    #[test]
    fn rejects_unknown_class_without_writing_an_interface() {
        let _counter_guard = crate::counter::test_counter_guard();
        let unknown_class = GUID::from_u128(1);
        let mut out = std::ptr::dangling_mut::<c_void>();
        // SAFETY: all pointers refer to live local values for the duration of the call.
        let hr = unsafe {
            DllGetClassObject(
                &unknown_class,
                &IClassFactory::IID,
                std::ptr::addr_of_mut!(out),
            )
        };
        assert_eq!(hr, CLASS_E_CLASSNOTAVAILABLE);
        assert!(out.is_null());
    }

    #[test]
    fn factory_creates_the_text_service_and_display_provider() -> windows::core::Result<()> {
        let _counter_guard = crate::counter::test_counter_guard();
        let mut out = std::ptr::null_mut();
        // SAFETY: all pointers refer to live local values for the duration of the call.
        let hr = unsafe {
            DllGetClassObject(&TIP_CLSID, &IClassFactory::IID, std::ptr::addr_of_mut!(out))
        };
        hr.ok()?;
        assert!(!out.is_null());
        // SAFETY: DllGetClassObject returned an owned IClassFactory reference.
        let factory = unsafe { IClassFactory::from_raw(out) };
        // SAFETY: aggregation is not requested and the generated object exposes both interfaces.
        let processor: ITfTextInputProcessorEx =
            unsafe { factory.CreateInstance(None::<&IUnknown>)? };
        // SAFETY: aggregation is not requested and the generated object exposes both interfaces.
        let provider: ITfDisplayAttributeProvider =
            unsafe { factory.CreateInstance(None::<&IUnknown>)? };
        assert_eq!(DllCanUnloadNow(), S_FALSE);
        drop(provider);
        drop(processor);
        drop(factory);
        Ok(())
    }
}
