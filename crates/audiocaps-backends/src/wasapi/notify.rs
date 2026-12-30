// SPDX-License-Identifier: LGPL-2.1-or-later
//! Change events on Windows (WS3 11.6): an `IMMNotificationClient` registered with the MMDevice
//! enumerator. Every callback marks a change for the watch to re-probe. A state change, a property
//! change, an added or a removed device drops that endpoint's cached format matrix
//! (`wasapi::cache`), so the next probe asks the endpoint again. Registering a client is read-only:
//! nothing about the device changes.
//!
//! There are two registrations. [`DeviceEvents`] belongs to a watch and wakes it. [`keep_watching`]
//! belongs to the process: the first format matrix read registers it, so cached answers are dropped
//! on a change even in an app that never starts a watch.
//!
//! The client is a COM object, so this module allows `unsafe` at its boundary, as `wasapi::live`
//! does.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{E_FAIL, HMODULE, PROPERTYKEY};
use windows::Win32::Media::Audio::{
    DEVICE_STATE, EDataFlow, ERole, IMMDeviceEnumerator, IMMNotificationClient,
    IMMNotificationClient_Impl, MMDeviceEnumerator,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoIncrementMTAUsage};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW,
};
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

/// Makes sure change events reach the matrix cache for the rest of the process, and says whether they
/// do. The first call registers the client; a failed call is tried again at the next one.
pub(crate) fn keep_watching() -> bool {
    static REGISTERED: Mutex<bool> = Mutex::new(false);
    let mut done = REGISTERED.lock().unwrap_or_else(|p| p.into_inner());
    if !*done {
        // On its own thread: the caller's may be a single-threaded apartment the app owns.
        *done = std::thread::Builder::new()
            .name("audiocaps-events".into())
            .spawn(|| register_for_process().is_ok())
            .ok()
            .and_then(|t| t.join().ok())
            .unwrap_or(false);
    }
    *done
}

/// Registers a client that is never unregistered. What it needs is kept for the life of the process:
/// this module stays loaded (a callback into an unloaded `audiocaps.dll` would crash the app), and so
/// does COM's multithreaded apartment.
fn register_for_process() -> Result<()> {
    let _com = Com::init().map_err(|_| windows::core::Error::from_hresult(E_FAIL))?;
    let here = keep_watching as fn() -> bool as *const u16;
    let mut module = HMODULE::default();
    // SAFETY: with FROM_ADDRESS the "name" is an address inside this module, never read as a string.
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
            PCWSTR(here),
            &mut module,
        )
    }?;
    // SAFETY: no arguments; the reference is deliberately never given back.
    unsafe { CoIncrementMTAUsage() }?;
    // SAFETY: COM is initialized on this thread.
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }?;
    let client: IMMNotificationClient = Client {
        fired: Arc::new(AtomicBool::new(false)),
    }
    .into();
    // SAFETY: a valid enumerator and client; both are leaked below, so they outlive the registration.
    unsafe { enumerator.RegisterEndpointNotificationCallback(&client) }?;
    std::mem::forget(client);
    std::mem::forget(enumerator);
    Ok(())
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
    fn the_process_listens_without_a_watch() {
        // Wherever a watch can register, a plain probe can too, and it stays registered.
        assert_eq!(keep_watching(), DeviceEvents::open().is_some());
        assert_eq!(keep_watching(), keep_watching());
    }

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
