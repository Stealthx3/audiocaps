// SPDX-License-Identifier: LGPL-2.1-or-later
//! Change events on Windows (WS3 11.6): an `IMMNotificationClient` registered with the MMDevice
//! enumerator. Every callback marks a change for the watch to re-probe. A state change, a property
//! change, an added or a removed device drops that endpoint's cached format matrix
//! (`wasapi::cache`), so the next probe asks the endpoint again. Registering a client is read-only:
//! nothing about the device changes.
//!
//! The client is a COM object, so this module allows `unsafe` at its boundary, as `wasapi::live`
//! does.

#![allow(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    DEVICE_STATE, EDataFlow, ERole, IMMDeviceEnumerator, IMMNotificationClient,
    IMMNotificationClient_Impl, MMDeviceEnumerator,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::core::{PCWSTR, Result, implement};

use super::cache::MATRIX;
use super::live::Com;

#[implement(IMMNotificationClient)]
struct Client {
    fired: Arc<AtomicBool>,
}

impl Client {
    fn changed(&self, id: Option<&PCWSTR>) {
        if let Some(id) = id
            // SAFETY: a NUL-terminated ID string COM passes for the duration of the call.
            && let Ok(s) = unsafe { id.to_string() }
        {
            MATRIX.forget(&s);
        }
        self.fired.store(true, Ordering::SeqCst);
    }
}

impl IMMNotificationClient_Impl for Client_Impl {
    fn OnDeviceStateChanged(&self, id: &PCWSTR, _state: DEVICE_STATE) -> Result<()> {
        self.changed(Some(id));
        Ok(())
    }

    fn OnDeviceAdded(&self, id: &PCWSTR) -> Result<()> {
        self.changed(Some(id));
        Ok(())
    }

    fn OnDeviceRemoved(&self, id: &PCWSTR) -> Result<()> {
        self.changed(Some(id));
        Ok(())
    }

    fn OnDefaultDeviceChanged(&self, _flow: EDataFlow, _role: ERole, _id: &PCWSTR) -> Result<()> {
        // Defaults don't decide an endpoint's formats: nothing to drop.
        self.changed(None);
        Ok(())
    }

    fn OnPropertyValueChanged(&self, id: &PCWSTR, _key: &PROPERTYKEY) -> Result<()> {
        self.changed(Some(id));
        Ok(())
    }
}

/// MMDevice change notifications for the watch thread. Unregistered on drop.
pub(crate) struct DeviceEvents {
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
    fired: Arc<AtomicBool>,
    /// `cache::FILLS` at the last poll: a finished matrix read also counts as a change.
    fills: std::sync::atomic::AtomicU64,
    // Dropped last: COM stays initialized until the client is unregistered.
    _com: Com,
}

impl DeviceEvents {
    /// Registers a client on this thread's COM apartment; `None` if COM or the enumerator fails.
    pub(crate) fn open() -> Option<Self> {
        let com = Com::init().ok()?;
        // SAFETY: COM is initialized on this thread.
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok()?;
        let fired = Arc::new(AtomicBool::new(false));
        let client: IMMNotificationClient = Client {
            fired: fired.clone(),
        }
        .into();
        // SAFETY: a valid enumerator and client; unregistered in Drop.
        unsafe { enumerator.RegisterEndpointNotificationCallback(&client) }.ok()?;
        Some(Self {
            enumerator,
            client,
            fired,
            fills: std::sync::atomic::AtomicU64::new(super::cache::FILLS.load(Ordering::SeqCst)),
            _com: com,
        })
    }

    /// Whether anything changed since the last call: a notification, or the format matrix finished
    /// reading (the snapshot before had it pending).
    pub(crate) fn fired(&self) -> bool {
        let now = super::cache::FILLS.load(Ordering::SeqCst);
        let filled = self.fills.swap(now, Ordering::SeqCst) != now;
        self.fired.swap(false, Ordering::SeqCst) | filled
    }
}

impl Drop for DeviceEvents {
    fn drop(&mut self) {
        // SAFETY: the client registered in open().
        let _ = unsafe {
            self.enumerator
                .UnregisterEndpointNotificationCallback(&self.client)
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wasapi::cache::{MATRIX, MatrixKey};

    #[test]
    fn callbacks_mark_a_change_and_drop_the_endpoints_cache() {
        let fired = Arc::new(AtomicBool::new(false));
        let client: IMMNotificationClient = Client {
            fired: fired.clone(),
        }
        .into();
        let key = MatrixKey {
            id: "{0.0.0.00000000}.{test-notify}".into(),
            device_format: None,
            mix_format: None,
            connected: Some(true),
            sink: None,
        };
        MATRIX.insert(key.clone(), (vec![], vec![]));
        let id: Vec<u16> = key.id.encode_utf16().chain(Some(0)).collect();
        // SAFETY: calling the client's own vtable with a valid NUL-terminated ID.
        unsafe { client.OnDeviceStateChanged(PCWSTR(id.as_ptr()), DEVICE_STATE(4)) }.unwrap();
        assert!(fired.swap(false, Ordering::SeqCst));
        assert!(
            MATRIX.get(&key).is_none(),
            "the endpoint's matrix was dropped"
        );
        // SAFETY: as above.
        unsafe { client.OnDefaultDeviceChanged(EDataFlow(0), ERole(1), PCWSTR(id.as_ptr())) }
            .unwrap();
        assert!(fired.load(Ordering::SeqCst));
    }
}
