use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};

use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_POINTER, S_FALSE};
use windows::Win32::UI::TextServices::{
    IEnumTfDisplayAttributeInfo, IEnumTfDisplayAttributeInfo_Impl, ITfDisplayAttributeInfo,
    ITfDisplayAttributeInfo_Impl, TF_ATTR_INPUT, TF_CT_NONE, TF_DA_COLOR, TF_DISPLAYATTRIBUTE,
    TF_LS_SOLID,
};
use windows::core::{BOOL, BSTR, Error, GUID, Result, implement};

use crate::counter::ObjectCounter;
use crate::identity::{DISPLAY_ATTRIBUTE_GUID, ENGINEERING_DISPLAY_NAME};

fn default_attribute() -> TF_DISPLAYATTRIBUTE {
    TF_DISPLAYATTRIBUTE {
        crText: TF_DA_COLOR {
            r#type: TF_CT_NONE,
            ..Default::default()
        },
        crBk: TF_DA_COLOR {
            r#type: TF_CT_NONE,
            ..Default::default()
        },
        lsStyle: TF_LS_SOLID,
        fBoldLine: BOOL(0),
        crLine: TF_DA_COLOR {
            r#type: TF_CT_NONE,
            ..Default::default()
        },
        bAttr: TF_ATTR_INPUT,
    }
}

#[implement(ITfDisplayAttributeInfo)]
struct DisplayAttributeInfo {
    _counter: ObjectCounter,
    value: Cell<TF_DISPLAYATTRIBUTE>,
}

impl DisplayAttributeInfo {
    fn new() -> Self {
        Self {
            _counter: ObjectCounter::new(),
            value: Cell::new(default_attribute()),
        }
    }
}

impl ITfDisplayAttributeInfo_Impl for DisplayAttributeInfo_Impl {
    fn GetGUID(&self) -> Result<GUID> {
        ffi_boundary(|| Ok(DISPLAY_ATTRIBUTE_GUID))
    }

    fn GetDescription(&self) -> Result<BSTR> {
        ffi_boundary(|| {
            Ok(BSTR::from(format!(
                "{ENGINEERING_DISPLAY_NAME} composition"
            )))
        })
    }

    fn GetAttributeInfo(&self, pda: *mut TF_DISPLAYATTRIBUTE) -> Result<()> {
        if pda.is_null() {
            return Err(Error::from_hresult(E_POINTER));
        }
        // SAFETY: the out pointer was checked and is supplied by COM.
        unsafe { pda.write(default_attribute()) };
        ffi_boundary(|| {
            // SAFETY: the out pointer was checked and initialized above.
            unsafe { pda.write(self.value.get()) };
            Ok(())
        })
    }

    fn SetAttributeInfo(&self, pda: *const TF_DISPLAYATTRIBUTE) -> Result<()> {
        if pda.is_null() {
            return Err(Error::from_hresult(E_POINTER));
        }
        ffi_boundary(|| {
            // SAFETY: the input pointer was checked and is supplied by COM for this call.
            self.value.set(unsafe { pda.read() });
            Ok(())
        })
    }

    fn Reset(&self) -> Result<()> {
        ffi_boundary(|| {
            self.value.set(default_attribute());
            Ok(())
        })
    }
}

#[implement(IEnumTfDisplayAttributeInfo)]
struct DisplayAttributeEnumerator {
    _counter: ObjectCounter,
    yielded: Cell<bool>,
}

impl DisplayAttributeEnumerator {
    fn new(yielded: bool) -> Self {
        Self {
            _counter: ObjectCounter::new(),
            yielded: Cell::new(yielded),
        }
    }
}

impl IEnumTfDisplayAttributeInfo_Impl for DisplayAttributeEnumerator_Impl {
    fn Clone(&self) -> Result<IEnumTfDisplayAttributeInfo> {
        ffi_boundary(|| Ok(DisplayAttributeEnumerator::new(self.yielded.get()).into()))
    }

    fn Next(
        &self,
        count: u32,
        info: *mut Option<ITfDisplayAttributeInfo>,
        fetched: *mut u32,
    ) -> Result<()> {
        if count > 0 && info.is_null() {
            return Err(Error::from_hresult(E_POINTER));
        }
        if count != 1 && fetched.is_null() {
            return Err(Error::from_hresult(E_POINTER));
        }
        if !fetched.is_null() {
            // SAFETY: the optional out pointer was checked before use.
            unsafe { fetched.write(0) };
        }
        if count > 0 {
            // SAFETY: count is non-zero and the output pointer was checked above.
            unsafe { info.write(None) };
        }
        ffi_boundary(|| {
            if count == 0 {
                return Ok(());
            }
            if self.yielded.replace(true) {
                return Err(Error::from_hresult(S_FALSE));
            }

            // SAFETY: count is non-zero and the output pointer was checked above.
            unsafe { info.write(Some(DisplayAttributeInfo::new().into())) };
            if !fetched.is_null() {
                // SAFETY: the optional out pointer was checked before use.
                unsafe { fetched.write(1) };
            }
            if count == 1 {
                Ok(())
            } else {
                Err(Error::from_hresult(S_FALSE))
            }
        })
    }

    fn Reset(&self) -> Result<()> {
        ffi_boundary(|| {
            self.yielded.set(false);
            Ok(())
        })
    }

    fn Skip(&self, count: u32) -> Result<()> {
        ffi_boundary(|| {
            if count == 0 {
                return Ok(());
            }
            let had_value = !self.yielded.replace(true);
            if had_value && count == 1 {
                Ok(())
            } else {
                Err(Error::from_hresult(S_FALSE))
            }
        })
    }
}

pub fn enumerate() -> IEnumTfDisplayAttributeInfo {
    DisplayAttributeEnumerator::new(false).into()
}

fn ffi_boundary<T>(call: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(call)).unwrap_or_else(|_| Err(Error::from_hresult(E_FAIL)))
}

pub fn get(guid: *const GUID) -> Result<ITfDisplayAttributeInfo> {
    if guid.is_null() {
        return Err(Error::from_hresult(E_POINTER));
    }
    // SAFETY: the GUID pointer was checked and is supplied by COM for this call.
    if unsafe { guid.read() } != DISPLAY_ATTRIBUTE_GUID {
        return Err(Error::from_hresult(E_INVALIDARG));
    }
    Ok(DisplayAttributeInfo::new().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumerates_exactly_one_attribute() -> Result<()> {
        let _counter_guard = crate::counter::test_counter_guard();
        let enumerator = enumerate();
        let mut result = [None];
        let mut fetched = 0;
        // SAFETY: all output storage remains valid for each call.
        unsafe { enumerator.Next(&mut result, &mut fetched)? };
        assert_eq!(fetched, 1);
        let info = result[0].as_ref().expect("one attribute");
        // SAFETY: the generated wrapper owns a valid COM interface.
        assert_eq!(unsafe { info.GetGUID()? }, DISPLAY_ATTRIBUTE_GUID);

        result[0] = None;
        // SAFETY: all output storage remains valid for each call.
        unsafe { enumerator.Next(&mut result, &mut fetched)? };
        assert_eq!(fetched, 0);
        assert!(result[0].is_none());
        Ok(())
    }

    #[test]
    fn rejects_unknown_attribute_guid() {
        let _counter_guard = crate::counter::test_counter_guard();
        assert!(get(&GUID::from_u128(1)).is_err());
    }
}
