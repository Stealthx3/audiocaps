// SPDX-License-Identifier: LGPL-2.1-or-later
//! The WASAPI reader (Windows only). Passive: it activates `IAudioClient` on active endpoints but
//! never calls `Initialize`, so no stream opens and no device is taken from another app. It reads
//! property stores, `IsFormatSupported` answers for the query matrix, jack descriptions through the
//! device topology, the adapter's PnP properties, and monitors' EDIDs through SetupAPI. Nothing is
//! written. Every failure is recorded in the dump, never raised.
//!
//! This module is the backend's Win32/COM boundary, so it allows `unsafe`; each block says why it
//! holds.

#![allow(unsafe_code)]

use std::ffi::c_void;

use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_PropertyW, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CR_SUCCESS,
    DICS_FLAG_GLOBAL, DIGCF_PRESENT, DIREG_DEV, GUID_DEVCLASS_MONITOR, SP_DEVINFO_DATA,
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
    SetupDiGetDeviceInstanceIdW, SetupDiOpenDevRegKey,
};
use windows::Win32::Devices::FunctionDiscovery::{
    PKEY_Device_DeviceDesc, PKEY_Device_FriendlyName, PKEY_DeviceInterface_FriendlyName,
};
use windows::Win32::Devices::Properties::{
    DEVPKEY_Device_ContainerId, DEVPKEY_Device_DriverInfPath, DEVPKEY_Device_DriverProvider,
    DEVPKEY_Device_DriverVersion, DEVPKEY_Device_EnumeratorName, DEVPKEY_Device_HardwareIds,
    DEVPROP_TYPE_GUID, DEVPROPTYPE,
};
use windows::Win32::Foundation::{
    CloseHandle, DEVPROPKEY, HANDLE, PROPERTYKEY, RPC_E_CHANGED_MODE, S_FALSE, S_OK,
};
use windows::Win32::Media::Audio::{
    AUDCLNT_E_UNSUPPORTED_FORMAT, AUDCLNT_SHAREMODE, AUDCLNT_SHAREMODE_EXCLUSIVE,
    AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE, DEVICE_STATE_ACTIVE, DEVICE_STATE_DISABLED,
    DEVICE_STATE_NOTPRESENT, DEVICE_STATEMASK_ALL, EDataFlow, ERole, IAudioClient, IConnector,
    IDeviceTopology, IMMDevice, IMMDeviceEnumerator, IMMEndpoint, IPart, MMDeviceEnumerator,
    PKEY_AudioEndpoint_Disable_SysFx, PKEY_AudioEndpoint_FormFactor,
    PKEY_AudioEndpoint_JackSubType, PKEY_AudioEngine_DeviceFormat, WAVEFORMATEX, eAll, eCapture,
    eCommunications, eConsole, eMultimedia, eRender,
};
use windows::Win32::Media::KernelStreaming::{
    IKsJackDescription, IKsJackSinkInformation, KSJACK_DESCRIPTION, KSJACK_SINK_INFORMATION,
};
use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TokenIsAppContainer};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PropVariantClear, PropVariantToStringAlloc, PropVariantToUInt32,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, STGM_READ,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegGetValueW, RegQueryValueExW,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::core::{Interface, PCWSTR, PWSTR, w};

use super::dump::{
    Answer, DefaultEndpoint, EndpointDump, EndpointState, Flow, FormatAnswer, JackDump,
    JackSinkDump, MonitorDump, PnpDevice, Role, WasapiDump, WaveFormat, WindowsVersion, hresult,
};
use super::matrix;

/// What to read. Everything outside it is left out of the dump (information on demand).
#[derive(Debug, Clone, Copy, Default)]
pub struct ReadOptions {
    /// Ask the format matrix in shared and exclusive mode (formats, rates or channels in scope).
    pub formats: bool,
    /// Read jack descriptions, sink information and monitors' EDIDs (sink chain in scope).
    pub sink_chain: bool,
    /// Read the adapter's PnP device (host hardware or kernel driver in scope).
    pub hardware: bool,
    /// With `formats`: take the matrix from the cache only, never asking the endpoint (the probe's
    /// fast first stage).
    pub cache_only: bool,
}

impl ReadOptions {
    /// What a probe scope needs.
    pub fn for_scope(scope: &audiocaps_model::ProbeScope) -> Self {
        use audiocaps_model::{FieldGroup as F, LayerKind as L};
        let caps_layer =
            scope.layers.includes(&L::KernelDriver) || scope.layers.includes(&L::SoundServer);
        let caps_field = [
            F::Formats,
            F::Rates,
            F::Channels,
            F::ChannelMaps,
            F::Passthrough,
            F::DirectAccess,
        ]
        .iter()
        .any(|f| scope.fields.includes(f));
        Self {
            formats: caps_layer && caps_field,
            sink_chain: scope.layers.includes(&L::SinkChain),
            hardware: scope.layers.includes(&L::HostHardware)
                || scope.layers.includes(&L::KernelDriver)
                || scope.fields.includes(&F::Identity),
            cache_only: false,
        }
    }

    /// Everything (the capture tool).
    pub fn all() -> Self {
        Self {
            formats: true,
            sink_chain: true,
            hardware: true,
            cache_only: false,
        }
    }
}

/// COM for this thread, undone on drop when this call started it.
pub(crate) struct Com(bool);

impl Com {
    pub(crate) fn init() -> Result<Self, String> {
        // SAFETY: plain COM initialization; RPC_E_CHANGED_MODE means the app already chose STA,
        // which works for these calls, and then COM stays the app's to undo.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self(true))
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self(false))
        } else {
            Err(format!("CoInitializeEx: {}", hresult(hr.0)))
        }
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful CoInitializeEx above, on the same thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// Reads the live system.
pub fn read_live(opts: &ReadOptions) -> WasapiDump {
    let mut dump = WasapiDump::new();
    dump.os = read_os();
    dump.app_container = app_container();
    let _com = match Com::init() {
        Ok(c) => c,
        Err(e) => {
            dump.errors.push(e);
            return dump;
        }
    };
    // SAFETY: COM is initialized on this thread.
    let enumerator: IMMDeviceEnumerator =
        match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
            Ok(e) => e,
            Err(e) => {
                dump.errors.push(format!(
                    "CoCreateInstance(MMDeviceEnumerator): {}",
                    hresult(e.code().0)
                ));
                return dump;
            }
        };
    read_endpoints(&enumerator, opts, &mut dump);
    read_defaults(&enumerator, &mut dump);
    if opts.sink_chain {
        dump.monitors = read_monitors();
    }
    dump
}

fn read_endpoints(enumerator: &IMMDeviceEnumerator, opts: &ReadOptions, dump: &mut WasapiDump) {
    // SAFETY: valid enumerator; the collection is a COM object released on drop.
    let collection =
        match unsafe { enumerator.EnumAudioEndpoints(eAll, DEVICE_STATE(DEVICE_STATEMASK_ALL)) } {
            Ok(c) => c,
            Err(e) => {
                dump.errors
                    .push(format!("EnumAudioEndpoints: {}", hresult(e.code().0)));
                return;
            }
        };
    // SAFETY: valid collection.
    let count = unsafe { collection.GetCount() }.unwrap_or(0);
    for i in 0..count {
        // SAFETY: i < count.
        match unsafe { collection.Item(i) } {
            Ok(device) => {
                if let Some(e) = read_endpoint(&device, opts) {
                    dump.endpoints.push(e);
                }
            }
            Err(e) => dump.errors.push(format!(
                "IMMDeviceCollection::Item({i}): {}",
                hresult(e.code().0)
            )),
        }
    }
}

fn read_endpoint(device: &IMMDevice, opts: &ReadOptions) -> Option<EndpointDump> {
    // SAFETY: valid device; the ID string is freed with CoTaskMemFree.
    let id = unsafe { device.GetId() }.ok().map(take_pwstr)?;
    // SAFETY: valid device.
    let state = match unsafe { device.GetState() } {
        Ok(s) if s == DEVICE_STATE_ACTIVE => EndpointState::Active,
        Ok(s) if s == DEVICE_STATE_DISABLED => EndpointState::Disabled,
        Ok(s) if s == DEVICE_STATE_NOTPRESENT => EndpointState::NotPresent,
        _ => EndpointState::Unplugged,
    };
    let flow = device
        .cast::<IMMEndpoint>()
        .ok()
        // SAFETY: valid endpoint interface.
        .and_then(|e| unsafe { e.GetDataFlow() }.ok())
        .map(|f| {
            if f == eCapture {
                Flow::Capture
            } else {
                Flow::Render
            }
        })?;
    // The endpoint is a device node of its own, under the software enumerator.
    let container_id = locate(&format!(r"SWD\MMDEVAPI\{id}")).and_then(container);
    let mut e = EndpointDump {
        id,
        flow,
        state,
        friendly_name: None,
        device_desc: None,
        adapter_name: None,
        form_factor: None,
        jack_subtype: None,
        device_format: None,
        mix_format: None,
        sysfx_disabled: None,
        adapter: None,
        container_id,
        jacks: vec![],
        sink: None,
        shared: vec![],
        exclusive: vec![],
        errors: vec![],
    };
    // SAFETY: valid device; read-only store.
    match unsafe { device.OpenPropertyStore(STGM_READ) } {
        Ok(store) => {
            e.friendly_name = prop_string(&store, &PKEY_Device_FriendlyName);
            e.device_desc = prop_string(&store, &PKEY_Device_DeviceDesc);
            e.adapter_name = prop_string(&store, &PKEY_DeviceInterface_FriendlyName);
            e.form_factor = prop_u32(&store, &PKEY_AudioEndpoint_FormFactor);
            e.jack_subtype = prop_string(&store, &PKEY_AudioEndpoint_JackSubType);
            e.device_format = prop_blob(&store, &PKEY_AudioEngine_DeviceFormat)
                .and_then(|b| parse_wave_format(&b));
            e.sysfx_disabled = prop_u32(&store, &PKEY_AudioEndpoint_Disable_SysFx).map(|v| v != 0);
        }
        Err(err) => e
            .errors
            .push(format!("OpenPropertyStore: {}", hresult(err.code().0))),
    }
    // The matrix cache key holds the jack and the sink (11.5): read the topology first whenever the
    // matrix is asked, and drop what the scope didn't ask for afterwards.
    let matrix = opts.formats && state == EndpointState::Active;
    if opts.sink_chain || opts.hardware || matrix {
        let topo = ReadOptions {
            sink_chain: opts.sink_chain || matrix,
            ..*opts
        };
        read_topology(device, &topo, &mut e);
    }
    if state == EndpointState::Active {
        read_client(device, opts, &mut e);
    }
    if !opts.sink_chain {
        e.jacks.clear();
        e.sink = None;
    }
    Some(e)
}

/// Mix format and the matrix, through `IAudioClient` (activated, never initialized).
fn read_client(device: &IMMDevice, opts: &ReadOptions, e: &mut EndpointDump) {
    // SAFETY: valid device; activation creates the client object without opening a stream.
    let client: IAudioClient = match unsafe { device.Activate(CLSCTX_ALL, None) } {
        Ok(c) => c,
        Err(err) => {
            e.errors
                .push(format!("Activate(IAudioClient): {}", hresult(err.code().0)));
            return;
        }
    };
    // SAFETY: valid client; the returned format is freed with CoTaskMemFree.
    match unsafe { client.GetMixFormat() } {
        Ok(p) => {
            e.mix_format = read_format_ptr(p);
            // SAFETY: allocated by the client with CoTaskMemAlloc.
            unsafe { CoTaskMemFree(Some(p as *const c_void)) };
        }
        Err(err) => e
            .errors
            .push(format!("GetMixFormat: {}", hresult(err.code().0))),
    }
    if !opts.formats {
        return;
    }
    // The matrix is about 840 queries per endpoint (seconds): keep its answers while the endpoint,
    // its formats, its jack and its sink stay the same (`wasapi::cache`).
    let key = super::cache::MatrixKey::of(e);
    if let Some((shared, exclusive)) = super::cache::MATRIX.get(&key) {
        e.shared = shared;
        e.exclusive = exclusive;
        return;
    }
    if opts.cache_only {
        return;
    }
    // Listen for changes before asking, with or without a watch: an app that only probes must not be
    // served answers from before a change.
    let watched = super::notify::keep_watching();
    // Taken before asking: a change event during the fill keeps its answers out of the cache.
    let since = super::cache::MATRIX.epoch(&key.id);
    let lpcm = matrix::lpcm();
    e.shared = lpcm
        .iter()
        .map(|f| ask(&client, AUDCLNT_SHAREMODE_SHARED, f))
        .collect();
    e.exclusive = lpcm
        .iter()
        .chain(matrix::passthrough().iter())
        .map(|f| ask(&client, AUDCLNT_SHAREMODE_EXCLUSIVE, f))
        .collect();
    // An exclusive answer of "in use" says nothing lasting about the device: don't keep it.
    let busy = e
        .exclusive
        .iter()
        .any(|a| matches!(&a.answer, Answer::Error { hresult } if hresult == BUSY));
    if !busy {
        super::cache::MATRIX.insert_since(
            key,
            (e.shared.clone(), e.exclusive.clone()),
            since,
            watched,
        );
    }
}

/// `AUDCLNT_E_DEVICE_IN_USE`.
const BUSY: &str = "0x8889000A";

fn ask(client: &IAudioClient, mode: AUDCLNT_SHAREMODE, f: &WaveFormat) -> FormatAnswer {
    let buf = build_wave_format(f);
    let mut closest: *mut WAVEFORMATEX = std::ptr::null_mut();
    let shared = mode == AUDCLNT_SHAREMODE_SHARED;
    // SAFETY: `buf` holds a complete WAVEFORMATEXTENSIBLE(-IEC61937), 4-byte aligned; the closest
    // match, if any, is freed below.
    let hr = unsafe {
        client.IsFormatSupported(
            mode,
            buf.as_ptr().cast::<WAVEFORMATEX>(),
            if shared { Some(&mut closest) } else { None },
        )
    };
    let answer = if hr == S_OK {
        Answer::Supported
    } else if hr == S_FALSE && !closest.is_null() {
        match read_format_ptr(closest) {
            Some(format) => Answer::Closest { format },
            None => Answer::Unsupported,
        }
    } else if hr == AUDCLNT_E_UNSUPPORTED_FORMAT {
        Answer::Unsupported
    } else {
        Answer::Error {
            hresult: hresult(hr.0),
        }
    };
    if !closest.is_null() {
        // SAFETY: allocated by the engine with CoTaskMemAlloc.
        unsafe { CoTaskMemFree(Some(closest as *const c_void)) };
    }
    FormatAnswer {
        format: f.clone(),
        answer,
    }
}

/// Jacks, sink information and the adapter, through the endpoint's device topology.
fn read_topology(device: &IMMDevice, opts: &ReadOptions, e: &mut EndpointDump) {
    // SAFETY: valid device; read-only topology objects.
    let connected = unsafe {
        device
            .Activate::<IDeviceTopology>(CLSCTX_ALL, None)
            .and_then(|t| t.GetConnector(0))
            .and_then(|c: IConnector| c.GetConnectedTo())
    };
    let connected = match connected {
        Ok(c) => c,
        Err(err) => {
            e.errors
                .push(format!("device topology: {}", hresult(err.code().0)));
            return;
        }
    };
    let Ok(part) = connected.cast::<IPart>() else {
        e.errors
            .push("device topology: connector has no IPart".into());
        return;
    };
    if opts.sink_chain {
        // SAFETY: valid part; the jack interfaces are read-only.
        if let Some(jd) = activate_part::<IKsJackDescription>(&part) {
            // SAFETY: valid interface.
            let n = unsafe { jd.GetJackCount() }.unwrap_or(0);
            for i in 0..n {
                let mut d = KSJACK_DESCRIPTION::default();
                // SAFETY: i < n; `d` is a valid out-pointer.
                if unsafe { jd.GetJackDescription(i, &mut d) }.is_ok() {
                    e.jacks.push(JackDump {
                        channel_mapping: d.ChannelMapping,
                        color: d.Color,
                        connection_type: d.ConnectionType.0 as u32,
                        geo_location: d.GeoLocation.0 as u32,
                        gen_location: d.GenLocation.0 as u32,
                        port_connection: d.PortConnection.0 as u32,
                        is_connected: d.IsConnected.as_bool(),
                    });
                }
            }
        }
        // SAFETY: as above.
        if let Some(si) = activate_part::<IKsJackSinkInformation>(&part) {
            let mut s = KSJACK_SINK_INFORMATION::default();
            // SAFETY: valid out-pointer.
            if unsafe { si.GetJackSinkInformation(&mut s) }.is_ok() {
                let len = usize::from(s.SinkDescriptionLength).min(s.SinkDescription.len());
                e.sink = Some(JackSinkDump {
                    connection_type: s.ConnType.0 as u32,
                    manufacturer_id: s.ManufacturerId,
                    product_id: s.ProductId,
                    audio_latency: s.AudioLatency,
                    hdcp_capable: s.HDCPCapable.as_bool(),
                    ai_capable: s.AICapable.as_bool(),
                    description: String::from_utf16_lossy(&s.SinkDescription[..len])
                        .trim_end_matches('\0')
                        .to_string(),
                    port_id: format!("{:08X}{:08X}", s.PortId.HighPart as u32, s.PortId.LowPart),
                });
            }
        }
    }
    if opts.hardware {
        // SAFETY: valid part; the device ID string is freed with CoTaskMemFree.
        let path = unsafe { part.GetTopologyObject().and_then(|t| t.GetDeviceId()) }
            .ok()
            .map(take_pwstr);
        if let Some(instance) = path.as_deref().and_then(super::interface_to_instance) {
            e.adapter = Some(pnp_device(&instance));
        }
    }
}

fn read_defaults(enumerator: &IMMDeviceEnumerator, dump: &mut WasapiDump) {
    let flows: [(EDataFlow, Flow); 2] = [(eRender, Flow::Render), (eCapture, Flow::Capture)];
    let roles: [(ERole, Role); 3] = [
        (eConsole, Role::Console),
        (eMultimedia, Role::Multimedia),
        (eCommunications, Role::Communications),
    ];
    for (f, flow) in flows {
        for (r, role) in roles {
            // SAFETY: valid enumerator; reading the default doesn't change it.
            if let Ok(d) = unsafe { enumerator.GetDefaultAudioEndpoint(f, r) }
                // SAFETY: valid device.
                && let Ok(p) = unsafe { d.GetId() }
            {
                dump.defaults.push(DefaultEndpoint {
                    flow,
                    role,
                    id: take_pwstr(p),
                });
            }
        }
    }
}

fn pnp_device(instance: &str) -> PnpDevice {
    let mut d = PnpDevice {
        instance_id: instance.to_string(),
        ..PnpDevice::default()
    };
    let Some(node) = locate(instance) else {
        return d;
    };
    d.hardware_ids = devnode_strings(node, &DEVPKEY_Device_HardwareIds);
    d.enumerator = devnode_strings(node, &DEVPKEY_Device_EnumeratorName)
        .into_iter()
        .next();
    d.driver_provider = devnode_strings(node, &DEVPKEY_Device_DriverProvider)
        .into_iter()
        .next();
    d.driver_version = devnode_strings(node, &DEVPKEY_Device_DriverVersion)
        .into_iter()
        .next();
    d.driver_inf = devnode_strings(node, &DEVPKEY_Device_DriverInfPath)
        .into_iter()
        .next();
    d.container_id = container(node);
    d
}

/// The device node of an instance ID, when the device is present.
fn locate(instance: &str) -> Option<u32> {
    let wide: Vec<u16> = instance.encode_utf16().chain(Some(0)).collect();
    let mut node = 0u32;
    // SAFETY: NUL-terminated instance ID; `node` is a valid out-pointer.
    let r =
        unsafe { CM_Locate_DevNodeW(&mut node, PCWSTR(wide.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) };
    (r == CR_SUCCESS).then_some(node)
}

/// A device's Plug and Play container id, lower case without braces.
fn container(node: u32) -> Option<String> {
    let mut ty = DEVPROPTYPE::default();
    let mut buf = [0u8; 16];
    let mut size = buf.len() as u32;
    // SAFETY: `buf` has room for `size` bytes; a container id is a 16-byte GUID.
    let r = unsafe {
        CM_Get_DevNode_PropertyW(
            node,
            &DEVPKEY_Device_ContainerId,
            &mut ty,
            Some(buf.as_mut_ptr()),
            &mut size,
            0,
        )
    };
    (r == CR_SUCCESS && ty == DEVPROP_TYPE_GUID)
        .then(|| buf.get(..size as usize).and_then(super::dump::guid_text))
        .flatten()
}

/// A string or string-list device property, as strings.
fn devnode_strings(node: u32, key: &DEVPROPKEY) -> Vec<String> {
    let mut ty = DEVPROPTYPE::default();
    let mut size = 0u32;
    // SAFETY: size query with no buffer.
    let _ = unsafe { CM_Get_DevNode_PropertyW(node, key, &mut ty, None, &mut size, 0) };
    if size == 0 {
        return vec![];
    }
    let mut buf = vec![0u16; (size as usize).div_ceil(2)];
    // SAFETY: `buf` holds `size` bytes.
    let r = unsafe {
        CM_Get_DevNode_PropertyW(
            node,
            key,
            &mut ty,
            Some(buf.as_mut_ptr().cast()),
            &mut size,
            0,
        )
    };
    if r != CR_SUCCESS {
        return vec![];
    }
    String::from_utf16_lossy(&buf)
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn read_monitors() -> Vec<MonitorDump> {
    let mut out = vec![];
    // SAFETY: lists present monitors; the list is destroyed below.
    let Ok(set) = (unsafe {
        SetupDiGetClassDevsW(
            Some(&GUID_DEVCLASS_MONITOR),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT,
        )
    }) else {
        return out;
    };
    let mut i = 0;
    loop {
        let mut data = SP_DEVINFO_DATA {
            cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
            ..SP_DEVINFO_DATA::default()
        };
        // SAFETY: valid set and out-structure.
        if unsafe { SetupDiEnumDeviceInfo(set, i, &mut data) }.is_err() {
            break;
        }
        i += 1;
        let mut id = [0u16; 512];
        let mut needed = 0u32;
        // SAFETY: `id` has room for 512 characters.
        let instance_id =
            if unsafe { SetupDiGetDeviceInstanceIdW(set, &data, Some(&mut id), Some(&mut needed)) }
                .is_ok()
            {
                let n = id.iter().position(|&c| c == 0).unwrap_or(id.len());
                String::from_utf16_lossy(&id[..n])
            } else {
                continue;
            };
        let mut m = MonitorDump {
            instance_id,
            edid_hex: None,
            container_id: container(data.DevInst),
            error: None,
        };
        // SAFETY: opens the device's hardware key read-only; closed below.
        match unsafe {
            SetupDiOpenDevRegKey(set, &data, DICS_FLAG_GLOBAL.0, 0, DIREG_DEV, KEY_READ.0)
        } {
            Ok(key) => {
                match reg_binary(key, w!("EDID")) {
                    Ok(b) => m.edid_hex = Some(b.iter().map(|x| format!("{x:02x}")).collect()),
                    Err(e) => m.error = Some(e),
                }
                // SAFETY: the key came from SetupDiOpenDevRegKey.
                let _ = unsafe { RegCloseKey(key) };
            }
            Err(e) => m.error = Some(format!("SetupDiOpenDevRegKey: {}", hresult(e.code().0))),
        }
        out.push(m);
    }
    // SAFETY: the set came from SetupDiGetClassDevsW.
    let _ = unsafe { SetupDiDestroyDeviceInfoList(set) };
    out
}

fn reg_binary(key: HKEY, name: PCWSTR) -> Result<Vec<u8>, String> {
    let mut len = 0u32;
    // SAFETY: size query.
    let r = unsafe { RegQueryValueExW(key, name, None, None, None, Some(&mut len)) };
    if r.is_err() {
        return Err(format!("RegQueryValueEx(EDID): {}", r.0));
    }
    let mut buf = vec![0u8; len as usize];
    // SAFETY: `buf` holds `len` bytes.
    let r = unsafe {
        RegQueryValueExW(
            key,
            name,
            None,
            None,
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
    };
    if r.is_err() {
        return Err(format!("RegQueryValueEx(EDID): {}", r.0));
    }
    buf.truncate(len as usize);
    Ok(buf)
}

fn reg_string(name: PCWSTR) -> Option<String> {
    let mut buf = [0u16; 256];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: `buf` holds `len` bytes; a NUL-terminated string comes back.
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
            name,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    if r.is_err() {
        return None;
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]))
}

fn read_os() -> Option<WindowsVersion> {
    Some(WindowsVersion {
        build: reg_string(w!("CurrentBuildNumber"))?,
        display_version: reg_string(w!("DisplayVersion")),
        product_name: reg_string(w!("ProductName")),
    })
}

fn app_container() -> Option<bool> {
    let mut token = HANDLE::default();
    // SAFETY: the pseudo-handle of this process; the token is closed below.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.ok()?;
    let mut value = 0u32;
    let mut ret = 0u32;
    // SAFETY: `value` holds the 4-byte answer.
    let r = unsafe {
        GetTokenInformation(
            token,
            TokenIsAppContainer,
            Some((&mut value as *mut u32).cast()),
            4,
            &mut ret,
        )
    };
    // SAFETY: the token came from OpenProcessToken.
    let _ = unsafe { CloseHandle(token) };
    r.ok().map(|()| value != 0)
}

fn take_pwstr(p: PWSTR) -> String {
    // SAFETY: a NUL-terminated string from COM, freed after copying.
    let s = unsafe { p.to_string() }.unwrap_or_default();
    // SAFETY: allocated with CoTaskMemAlloc by the callee.
    unsafe { CoTaskMemFree(Some(p.0 as *const c_void)) };
    s
}

/// A property value, cleared on drop.
struct PropVar(PROPVARIANT);

impl Drop for PropVar {
    fn drop(&mut self) {
        // SAFETY: a value GetValue filled in; cleared once.
        let _ = unsafe { PropVariantClear(&mut self.0) };
    }
}

fn prop(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<PropVar> {
    // SAFETY: valid store; the value is cleared when the wrapper drops.
    let v = PropVar(unsafe { store.GetValue(key) }.ok()?);
    // VT_EMPTY: the property isn't set.
    // SAFETY: reading the type tag of an initialized PROPVARIANT.
    (unsafe { v.0.Anonymous.Anonymous.vt.0 } != 0).then_some(v)
}

fn prop_string(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
    let v = prop(store, key)?;
    // SAFETY: an initialized PROPVARIANT; the returned string is freed by take_pwstr.
    let s = take_pwstr(unsafe { PropVariantToStringAlloc(&v.0) }.ok()?);
    (!s.is_empty()).then_some(s)
}

fn prop_u32(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<u32> {
    let v = prop(store, key)?;
    // SAFETY: an initialized PROPVARIANT.
    unsafe { PropVariantToUInt32(&v.0) }.ok()
}

fn prop_blob(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<Vec<u8>> {
    let v = prop(store, key)?;
    // VT_BLOB = 65.
    // SAFETY: reading the tag and, for VT_BLOB, the blob it describes.
    unsafe {
        let inner = &v.0.Anonymous.Anonymous;
        if inner.vt.0 != 65 {
            return None;
        }
        let b = inner.Anonymous.blob;
        if b.pBlobData.is_null() {
            return None;
        }
        Some(std::slice::from_raw_parts(b.pBlobData, b.cbSize as usize).to_vec())
    }
}

/// Activates an interface on a topology part (`IPart::Activate` is untyped here).
fn activate_part<T: Interface>(part: &IPart) -> Option<T> {
    let mut raw: *mut c_void = std::ptr::null_mut();
    // SAFETY: asks for T's IID; on success `raw` holds a counted reference that from_raw takes over.
    unsafe {
        part.Activate(CLSCTX_INPROC_SERVER.0, &T::IID, Some(&mut raw))
            .ok()?;
        (!raw.is_null()).then(|| T::from_raw(raw))
    }
}

/// Reads a `WAVEFORMATEX` (or extensible) the engine returned.
fn read_format_ptr(p: *const WAVEFORMATEX) -> Option<WaveFormat> {
    if p.is_null() {
        return None;
    }
    // SAFETY: the engine returned a valid WAVEFORMATEX; cbSize says how much follows it.
    unsafe {
        let head = std::slice::from_raw_parts(p.cast::<u8>(), 18);
        let cb = usize::from(u16::from_le_bytes([head[16], head[17]]));
        parse_wave_format(std::slice::from_raw_parts(p.cast::<u8>(), 18 + cb))
    }
}

/// Parses `WAVEFORMATEX` bytes, with the extensible and IEC 61937 tails when present.
pub(crate) fn parse_wave_format(b: &[u8]) -> Option<WaveFormat> {
    super::wave::parse(b)
}

/// Builds `WAVEFORMATEXTENSIBLE` (or `_IEC61937`) bytes in a 4-byte aligned buffer.
fn build_wave_format(f: &WaveFormat) -> Vec<u32> {
    let bytes = super::wave::build(f);
    let mut out = vec![0u32; bytes.len().div_ceil(4)];
    // SAFETY: `out` has at least `bytes.len()` bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out.as_mut_ptr().cast::<u8>(), bytes.len())
    };
    out
}
