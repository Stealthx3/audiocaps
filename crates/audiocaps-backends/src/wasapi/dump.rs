// SPDX-License-Identifier: LGPL-2.1-or-later
//! What the WASAPI backend reads, as a serializable record. The live reader (`wasapi::live`,
//! Windows only) produces it; `audiocaps capture` on Windows saves it as `commands/wasapi.json`, so
//! fixtures replay the same path on every OS.
//!
//! Everything here is a plain value the reader saw. Nothing is interpreted: the assembly turns it
//! into endpoints, layers and sink records.

use serde::{Deserialize, Serialize};

/// Dump format version.
pub const FORMAT: u32 = 1;

/// Name of the captured command entry and output file.
pub const CAPTURE_NAME: &str = "wasapi";

/// What the WASAPI backend read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasapiDump {
    /// Dump format.
    pub format: u32,
    /// The Windows version, when read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<WindowsVersion>,
    /// Whether the process runs in an AppContainer (MSIX or UWP package), when read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_container: Option<bool>,
    /// Endpoints, in the order the MMDevice enumerator gave them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub endpoints: Vec<EndpointDump>,
    /// The default endpoint per flow and role.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub defaults: Vec<DefaultEndpoint>,
    /// Monitors (`GUID_DEVCLASS_MONITOR`, present ones) with their EDID, when the sink chain was
    /// read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub monitors: Vec<MonitorDump>,
    /// What couldn't be read at all, e.g. the enumerator failing (`HRESULT` and call).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

/// The Windows version.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowsVersion {
    /// Build number, e.g. `26200`.
    pub build: String,
    /// Display version, e.g. `25H2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_version: Option<String>,
    /// Product name, e.g. `Windows 11 Pro` (the registry still says 10 on 11; kept as read).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product_name: Option<String>,
}

/// Render or capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Flow {
    /// `eRender`.
    Render,
    /// `eCapture`.
    Capture,
}

/// `DEVICE_STATE_*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointState {
    /// `DEVICE_STATE_ACTIVE`.
    Active,
    /// `DEVICE_STATE_DISABLED`.
    Disabled,
    /// `DEVICE_STATE_NOTPRESENT`.
    NotPresent,
    /// `DEVICE_STATE_UNPLUGGED`.
    Unplugged,
}

/// `ERole`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// `eConsole`.
    Console,
    /// `eMultimedia`.
    Multimedia,
    /// `eCommunications`.
    Communications,
}

/// The default endpoint of one flow and role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefaultEndpoint {
    /// Flow.
    pub flow: Flow,
    /// Role.
    pub role: Role,
    /// Endpoint ID.
    pub id: String,
}

/// One MMDevice endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointDump {
    /// Endpoint ID, e.g. `{0.0.0.00000000}.{GUID}`.
    pub id: String,
    /// Flow.
    pub flow: Flow,
    /// State.
    pub state: EndpointState,
    /// `PKEY_Device_FriendlyName`, e.g. `Speakers (Realtek(R) Audio)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub friendly_name: Option<String>,
    /// `PKEY_Device_DeviceDesc`, e.g. `Speakers`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_desc: Option<String>,
    /// `PKEY_DeviceInterface_FriendlyName`: the adapter, e.g. `Realtek(R) Audio`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_name: Option<String>,
    /// `PKEY_AudioEndpoint_FormFactor` (`EndpointFormFactor`: 0 remote network device, 1
    /// speakers, 2 line level, 3 headphones, 4 microphone, 5 headset, 6 handset, 7 unknown
    /// digital passthrough, 8 S/PDIF, 9 digital audio display device (HDMI/DP), 10 unknown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form_factor: Option<u32>,
    /// `PKEY_AudioEndpoint_JackSubType`: the KS node type GUID of the jack, when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jack_subtype: Option<String>,
    /// `PKEY_AudioEngine_DeviceFormat`: the format the engine runs the device at in shared mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_format: Option<WaveFormat>,
    /// `IAudioClient::GetMixFormat`: the engine's mix format.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mix_format: Option<WaveFormat>,
    /// `PKEY_AudioEndpoint_Disable_SysFx`: enhancements (APOs) turned off for this endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sysfx_disabled: Option<bool>,
    /// The PnP device of the adapter, reached through the endpoint's device topology.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<PnpDevice>,
    /// `DEVPKEY_Device_ContainerId` of the endpoint's own device node, as read: lower case without
    /// braces, the null container included (see [`unit_container`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_id: Option<String>,
    /// Jack descriptions (`IKsJackDescription`) of the connector the endpoint uses.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jacks: Vec<JackDump>,
    /// `IKsJackSinkInformation`: what an HDMI/DP sink told the driver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sink: Option<JackSinkDump>,
    /// Shared-mode answers for the query matrix, when formats were in scope.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared: Vec<FormatAnswer>,
    /// Exclusive-mode answers for the query matrix, when formats were in scope.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclusive: Vec<FormatAnswer>,
    /// Reads that failed for this endpoint (call and `HRESULT`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

/// A `WAVEFORMATEX` or `WAVEFORMATEXTENSIBLE`, as plain values.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WaveFormat {
    /// `wFormatTag`: 1 PCM, 3 IEEE float, 0x92 Dolby AC-3 S/PDIF, 0xFFFE extensible.
    pub tag: u16,
    /// `SubFormat` GUID for extensible formats, upper-case with braces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subformat: Option<String>,
    /// `nChannels`.
    pub channels: u16,
    /// `nSamplesPerSec`.
    pub rate: u32,
    /// `wBitsPerSample` (the container size).
    pub bits: u16,
    /// `Samples.wValidBitsPerSample` for extensible formats.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_bits: Option<u16>,
    /// `dwChannelMask` for extensible formats.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_mask: Option<u32>,
    /// `dwEncodedSamplesPerSec` of `WAVEFORMATEXTENSIBLE_IEC61937` (the content's rate).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoded_rate: Option<u32>,
    /// `dwEncodedChannelCount` of `WAVEFORMATEXTENSIBLE_IEC61937` (the content's channels).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoded_channels: Option<u32>,
}

/// What `IsFormatSupported` said about one format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormatAnswer {
    /// The format asked.
    pub format: WaveFormat,
    /// The answer.
    pub answer: Answer,
}

/// `IsFormatSupported` results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Answer {
    /// `S_OK`.
    Supported,
    /// `S_FALSE` with the closest match (shared mode only).
    Closest {
        /// The closest format the engine offered.
        format: WaveFormat,
    },
    /// `AUDCLNT_E_UNSUPPORTED_FORMAT`.
    Unsupported,
    /// Another `HRESULT`, e.g. `AUDCLNT_E_DEVICE_IN_USE` or `AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED`.
    Error {
        /// The `HRESULT`, as an unsigned hex string (`0x88890004`).
        hresult: String,
    },
}

/// A PnP device: instance ID, hardware IDs and driver.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PnpDevice {
    /// Device instance ID, e.g. `HDAUDIO\FUNC_01&VEN_10EC&DEV_0897&SUBSYS_…\4&…&0&0001`.
    pub instance_id: String,
    /// `DEVPKEY_Device_HardwareIds`, most specific first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hardware_ids: Vec<String>,
    /// `DEVPKEY_Device_EnumeratorName`, e.g. `HDAUDIO`, `USB`, `BTHENUM`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enumerator: Option<String>,
    /// `DEVPKEY_Device_DriverProvider`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver_provider: Option<String>,
    /// `DEVPKEY_Device_DriverVersion`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver_version: Option<String>,
    /// `DEVPKEY_Device_DriverInfPath`, e.g. `hdaudio.inf`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver_inf: Option<String>,
    /// `DEVPKEY_Device_ContainerId`, as in [`EndpointDump::container_id`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_id: Option<String>,
}

/// One `KSJACK_DESCRIPTION`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JackDump {
    /// `ChannelMapping` (speaker mask).
    pub channel_mapping: u32,
    /// `Color` (0x00RRGGBB).
    pub color: u32,
    /// `ConnectionType` (`EPcxConnectionType`: 6 is `eConnTypeOtherDigital`, used for HDMI/DP).
    pub connection_type: u32,
    /// `GeoLocation` (`EPcxGeoLocation`).
    pub geo_location: u32,
    /// `GenLocation` (`EPcxGenLocation`).
    pub gen_location: u32,
    /// `PortConnection` (`EPxcPortConnection`).
    pub port_connection: u32,
    /// `IsConnected`.
    pub is_connected: bool,
}

/// One `KSJACK_SINK_INFORMATION`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JackSinkDump {
    /// `ConnType` (`KSJACK_SINK_CONNECTIONTYPE`: 0 HDMI, 1 DisplayPort).
    pub connection_type: u32,
    /// `ManufacturerId`: the EDID's manufacturer ID, as the EDID stores it (big-endian PNP code).
    pub manufacturer_id: u16,
    /// `ProductId`: the EDID's product code.
    pub product_id: u16,
    /// `AudioLatency`, in milliseconds.
    pub audio_latency: u16,
    /// `HDCPCapable`.
    pub hdcp_capable: bool,
    /// `AICapable` (the sink takes ACP/ISRC packets).
    pub ai_capable: bool,
    /// `SinkDescription`: the monitor name the driver read from the EDID.
    pub description: String,
    /// `PortId` (a LUID), as hex.
    pub port_id: String,
}

/// A present monitor and its EDID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorDump {
    /// Device instance ID, e.g. `DISPLAY\DON0074\5&…&UID…`.
    pub instance_id: String,
    /// The EDID from the device's `Device Parameters\EDID` value, as lower-case hex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edid_hex: Option<String>,
    /// `DEVPKEY_Device_ContainerId`, as in [`EndpointDump::container_id`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_id: Option<String>,
    /// Why the EDID couldn't be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The container Windows gives devices that are part of the computer itself.
pub const NULL_CONTAINER: &str = "00000000-0000-0000-ffff-ffffffffffff";

/// The container id that stands for one physical unit: not the computer's own (the null container)
/// and not an all-zero GUID, which join nothing.
pub fn unit_container(id: Option<&str>) -> Option<&str> {
    id.filter(|c| *c != NULL_CONTAINER && c.contains(|x: char| x != '0' && x != '-'))
}

/// A GUID as Windows stores it (a little-endian u32, two little-endian u16 and eight bytes), in
/// lower case without braces. Adapted from DisplayCaps (`windows/facts.rs`, LGPL-2.1-or-later).
pub fn guid_text(b: &[u8]) -> Option<String> {
    let b: &[u8; 16] = b.try_into().ok()?;
    let d1 = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let d2 = u16::from_le_bytes([b[4], b[5]]);
    let d3 = u16::from_le_bytes([b[6], b[7]]);
    let tail: String = b[10..].iter().map(|x| format!("{x:02x}")).collect();
    Some(format!(
        "{d1:08x}-{d2:04x}-{d3:04x}-{:02x}{:02x}-{tail}",
        b[8], b[9]
    ))
}

impl WasapiDump {
    /// An empty dump of the current format.
    pub fn new() -> Self {
        Self {
            format: FORMAT,
            ..Self::default()
        }
    }
}

/// An `HRESULT` as the dump writes it.
pub fn hresult(code: i32) -> String {
    format!("0x{:08X}", code as u32)
}
