//! The switches outside the IME that turn it off (docs/157).
//!
//! A game, or an editor plugin such as im-select, closes the IME with `ImmSetOpenStatus(FALSE)`.
//! A text service sees that as the thread manager's GUID_COMPARTMENT_KEYBOARD_OPENCLOSE turning
//! zero. A context can also say that it takes no keyboard input (GUID_COMPARTMENT_KEYBOARD_
//! DISABLED) or that it only stands in for a window without a text store (GUID_COMPARTMENT_
//! EMPTYCONTEXT); both are context compartments. While any of the three says so, every key goes
//! to the application as if no IME were there. The mode the user chose is kept for when the
//! application opens the IME again.
//!
//! Two things open it from this side (docs/160): the close IMM32 makes while a thread that
//! started its text services first creates its first window is undone at the thread's first
//! focus, and a lone Shift tap opens a closed IME in Chinese, as clicking 中 on the status bar
//! does.

use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_I2, VT_I4, VT_UI4};
use windows::Win32::UI::TextServices::{
    GUID_COMPARTMENT_EMPTYCONTEXT, GUID_COMPARTMENT_KEYBOARD_DISABLED,
    GUID_COMPARTMENT_KEYBOARD_OPENCLOSE, ITfCompartment, ITfCompartmentEventSink,
    ITfCompartmentMgr, ITfContext, ITfSource, ITfThreadMgr,
};
use windows::core::{GUID, IUnknown, Interface, Result};

/// What the three compartments say, as last read.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct KeyboardSwitches {
    /// The application closed the IME.
    pub(crate) closed: bool,
    /// The focused context takes no keyboard input.
    pub(crate) disabled: bool,
    /// The focused context is an empty stand-in.
    pub(crate) empty: bool,
}

impl KeyboardSwitches {
    /// Reads the flags as TSF defines them: open unless set to zero, disabled or empty only when
    /// set to something else. A compartment that was never set reads as `None`.
    pub(crate) fn from_flags(
        open: Option<bool>,
        disabled: Option<bool>,
        empty: Option<bool>,
    ) -> Self {
        Self {
            closed: open == Some(false),
            disabled: disabled == Some(true),
            empty: empty == Some(true),
        }
    }

    /// Every key goes to the application.
    pub(crate) fn off(self) -> bool {
        self.closed || self.disabled || self.empty
    }

    /// What a lone Shift tap does under these switches (docs/160).
    pub(crate) fn shift_tap_effect(self) -> ShiftTapEffect {
        if self.disabled || self.empty {
            ShiftTapEffect::Nothing
        } else if self.closed {
            ShiftTapEffect::Reopen
        } else {
            ShiftTapEffect::Toggle
        }
    }
}

/// What a lone Shift tap does (docs/157, docs/160).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ShiftTapEffect {
    /// The IME is on: Chinese and English swap.
    Toggle,
    /// Only the open/close switch keeps the IME off, and the status bar says 英: the tap opens
    /// it again, in Chinese, as clicking 中 there does.
    Reopen,
    /// The context takes no keyboard input: the tap is the application's alone.
    Nothing,
}

/// Whether a thread's first focused document opens the IME again (docs/160). A thread that
/// starts its text services before its first window (Chromium, Electron, WinUI) has that
/// window's new default input context, which IMM32 creates closed, copied onto the open/close
/// compartment while the window is created: after the context is pushed, before its document is
/// focused. That close is no application's wish; a close that comes after the first focus is
/// followed as before.
pub(crate) fn reopens_at_first_focus(first_focus: bool, open: Option<bool>) -> bool {
    first_focus && open == Some(false)
}

/// A compartment this IME reads, and watches when its source accepts the sink.
pub(crate) struct WatchedCompartment {
    compartment: ITfCompartment,
    cookie: Option<u32>,
}

impl WatchedCompartment {
    fn new(manager: &ITfCompartmentMgr, guid: &GUID, sink: &IUnknown) -> Option<Self> {
        // SAFETY: the manager and the GUID are valid for the call.
        let compartment = unsafe { manager.GetCompartment(guid) }.ok()?;
        let cookie = compartment.cast::<ITfSource>().ok().and_then(|source| {
            // SAFETY: the sink implements ITfCompartmentEventSink and is unadvised before the
            // service lets go of the compartment.
            unsafe { source.AdviseSink(&ITfCompartmentEventSink::IID, sink) }.ok()
        });
        Some(Self {
            compartment,
            cookie,
        })
    }

    /// The thread manager's open/close compartment.
    pub(crate) fn open_close(thread_mgr: &ITfThreadMgr, sink: &IUnknown) -> Option<Self> {
        let manager = thread_mgr.cast::<ITfCompartmentMgr>().ok()?;
        Self::new(&manager, &GUID_COMPARTMENT_KEYBOARD_OPENCLOSE, sink)
    }

    /// The context's keyboard-disabled and empty-context compartments. They are read at every
    /// key and not watched, as SampleIME and Weasel read them: a context is empty from the start
    /// or never, and one that stops taking keyboard input is noticed at the next key.
    pub(crate) fn of_context(context: &ITfContext) -> (Option<Self>, Option<Self>) {
        let Ok(manager) = context.cast::<ITfCompartmentMgr>() else {
            return (None, None);
        };
        let read_only = |guid: &GUID| {
            // SAFETY: the manager and the GUID are valid for the call.
            let compartment = unsafe { manager.GetCompartment(guid) }.ok()?;
            Some(Self {
                compartment,
                cookie: None,
            })
        };
        (
            read_only(&GUID_COMPARTMENT_KEYBOARD_DISABLED),
            read_only(&GUID_COMPARTMENT_EMPTYCONTEXT),
        )
    }

    /// Whether a change notification is on its way for this compartment.
    pub(crate) fn watched(&self) -> bool {
        self.cookie.is_some()
    }

    /// The flag; `None` when it was never set or cannot be read.
    pub(crate) fn flag(&self) -> Option<bool> {
        // SAFETY: the compartment is a live COM object owned by this value.
        let value = unsafe { self.compartment.GetValue() }.ok()?;
        variant_flag(&value)
    }

    /// Sets the flag, as this TIP's client. The compartment's sinks, this TIP's among them, hear
    /// of the change before the call returns.
    pub(crate) fn set(&self, client_id: u32, on: bool) -> Result<()> {
        set_flag(&self.compartment, client_id, on)
    }

    /// The compartment itself, to set it while the service's state is not borrowed.
    pub(crate) fn handle(&self) -> ITfCompartment {
        self.compartment.clone()
    }

    /// Stops watching. Says whether a sink was unadvised.
    pub(crate) fn release(self) -> bool {
        let Some(cookie) = self.cookie else {
            return false;
        };
        self.compartment
            .cast::<ITfSource>()
            // SAFETY: the cookie came from this compartment's source when the sink was advised.
            .is_ok_and(|source| unsafe { source.UnadviseSink(cookie) }.is_ok())
    }
}

pub(crate) fn set_flag(compartment: &ITfCompartment, client_id: u32, on: bool) -> Result<()> {
    let value = VARIANT::from(i32::from(on));
    // SAFETY: the value lives for the call and the client id belongs to this TIP.
    unsafe { compartment.SetValue(client_id, &value) }
}

/// The three compartments are VT_I4; the other integer and boolean types are read the same way
/// in case a client stores one of those.
fn variant_flag(value: &VARIANT) -> Option<bool> {
    // SAFETY: the union member read is the one the type tag names; integers and VARIANT_BOOL
    // have no invalid bit patterns.
    unsafe {
        let inner = &value.Anonymous.Anonymous;
        match inner.vt {
            VT_I4 => Some(inner.Anonymous.lVal != 0),
            VT_UI4 => Some(inner.Anonymous.ulVal != 0),
            VT_I2 => Some(inner.Anonymous.iVal != 0),
            VT_BOOL => Some(inner.Anonymous.boolVal.0 != 0),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ime_is_off_only_when_a_switch_says_so() {
        assert!(!KeyboardSwitches::from_flags(None, None, None).off());
        assert!(!KeyboardSwitches::from_flags(Some(true), Some(false), Some(false)).off());
        let closed = KeyboardSwitches::from_flags(Some(false), None, None);
        assert!(closed.closed && closed.off());
        let disabled = KeyboardSwitches::from_flags(Some(true), Some(true), None);
        assert!(disabled.disabled && !disabled.closed && disabled.off());
        let empty = KeyboardSwitches::from_flags(None, None, Some(true));
        assert!(empty.empty && empty.off());
    }

    #[test]
    fn a_shift_tap_reopens_only_what_the_open_close_switch_alone_closed() {
        let on = KeyboardSwitches::default();
        assert_eq!(on.shift_tap_effect(), ShiftTapEffect::Toggle);
        let closed = KeyboardSwitches::from_flags(Some(false), None, None);
        assert_eq!(closed.shift_tap_effect(), ShiftTapEffect::Reopen);
        // A context that takes no keyboard input keeps the tap, closed or not: Chromium's page
        // background, a read-only view.
        for (disabled, empty) in [(Some(true), None), (None, Some(true))] {
            for open in [Some(false), Some(true), None] {
                let switches = KeyboardSwitches::from_flags(open, disabled, empty);
                assert_eq!(switches.shift_tap_effect(), ShiftTapEffect::Nothing);
            }
        }
    }

    #[test]
    fn only_a_close_found_at_the_first_focus_is_undone() {
        assert!(reopens_at_first_focus(true, Some(false)));
        assert!(!reopens_at_first_focus(true, Some(true)));
        // Never set: the IME is open already.
        assert!(!reopens_at_first_focus(true, None));
        // After the first focus, a close is the application's or the user's.
        assert!(!reopens_at_first_focus(false, Some(false)));
    }

    #[test]
    fn flags_read_integers_and_booleans_and_nothing_else() {
        assert_eq!(variant_flag(&VARIANT::from(0_i32)), Some(false));
        assert_eq!(variant_flag(&VARIANT::from(1_i32)), Some(true));
        assert_eq!(variant_flag(&VARIANT::from(-1_i32)), Some(true));
        assert_eq!(variant_flag(&VARIANT::from(7_u32)), Some(true));
        assert_eq!(variant_flag(&VARIANT::from(true)), Some(true));
        assert_eq!(variant_flag(&VARIANT::from(false)), Some(false));
        assert_eq!(variant_flag(&VARIANT::default()), None);
        assert_eq!(variant_flag(&VARIANT::from(2.0_f64)), None);
    }
}
