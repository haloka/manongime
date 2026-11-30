use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};

use windows::Win32::Foundation::{CLASS_E_NOAGGREGATION, E_FAIL, E_POINTER, E_UNEXPECTED};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::core::{ComObject, Error, GUID, IUnknown, Interface, Ref, Result, implement};

use crate::counter::{ObjectCounter, lock_server, unlock_server};
use crate::service::TextService;

#[implement(IClassFactory)]
pub struct ClassFactory {
    _counter: ObjectCounter,
}

impl ClassFactory {
    pub fn new() -> Self {
        Self {
            _counter: ObjectCounter::new(),
        }
    }
}

impl IClassFactory_Impl for ClassFactory_Impl {
    fn CreateInstance(
        &self,
        punkouter: Ref<IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut c_void,
    ) -> Result<()> {
        if ppvobject.is_null() || riid.is_null() {
            return Err(Error::from_hresult(E_POINTER));
        }
        // SAFETY: the pointer was checked and COM requires a writable out pointer.
        unsafe { ppvobject.write(std::ptr::null_mut()) };
        ffi_boundary(|| {
            if !punkouter.is_null() {
                return Err(Error::from_hresult(CLASS_E_NOAGGREGATION));
            }

            let object = ComObject::new(TextService::new());
            let unknown = object.to_interface::<IUnknown>();
            // SAFETY: pointers were checked above; QueryInterface owns the returned reference.
            unsafe { unknown.query(riid, ppvobject).ok() }
        })
    }

    fn LockServer(&self, flock: windows::core::BOOL) -> Result<()> {
        ffi_boundary(|| {
            if flock.as_bool() {
                lock_server();
                Ok(())
            } else if unlock_server() {
                Ok(())
            } else {
                Err(Error::from_hresult(E_UNEXPECTED))
            }
        })
    }
}

fn ffi_boundary<T>(call: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(call)).unwrap_or_else(|_| Err(Error::from_hresult(E_FAIL)))
}
