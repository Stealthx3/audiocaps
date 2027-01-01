// SPDX-License-Identifier: LGPL-2.1-or-later
//! A WASAPI dump → endpoints, system layers, the audio engine's server state and the environment
//! (WS3 11.4, `docs/WINDOWS.md`). Runs on every OS, so the Windows assembly is tested from fixtures
//! on Linux too.
//!
//! The layer map: `kernel_driver` holds what the driver accepts in exclusive mode, `sound_server`
//! what the Windows audio engine accepts in shared mode (and its mix format), `host_hardware` the
//! adapter's PnP identity. `alsa_userspace` doesn't exist on Windows. The HDMI/DP `sink_chain` is
//! [`super::sink`]. Nothing is guessed: a value the dump doesn't hold is `unknown`
//! with the reason.

use std::collections::BTreeSet;

use audiocaps_model::{
    Availability, CapabilitySet, ChannelMap, Codec, CodecCapability, CodecFlag, Confidence,
    CorrelationId, CorrelationKey, Direction, Endpoint, EndpointClass, EndpointId, EndpointName,
    EnvironmentInfo, FieldGroup, LayerCapabilities, LayerKind, OsInfo, ProbeScope, Provenance,
    Range, RateSet, SampleFormat, Sandbox, Sensitive, SensitiveKind, SensitiveValue, ServerInfo,
    ServerPresence, ServerState, SoundServer, Source, Speaker, SystemLayer, Transport,
    UnknownReason, Value,
};

use super::dump::{
    Answer, EndpointDump, EndpointState, Flow, FormatAnswer, Role, WasapiDump, WaveFormat,
};
use super::matrix;

/// What the WASAPI backend produced for a probe.
#[derive(Debug)]
pub(crate) enum Read {
    /// A dump, live or captured.
    Dump {
        /// The dump.
        dump: Box<WasapiDump>,
        /// Read from the running system.
        live: bool,
    },
    /// Not read, with the reason.
    Unknown {
        /// Why.
        reason: UnknownReason,
        /// Detail.
        detail: String,
    },
}

/// The parts of a snapshot the WASAPI backend fills.
#[derive(Debug, Default)]
pub(crate) struct Parts {
    pub layers: Vec<SystemLayer>,
    pub endpoints: Vec<Endpoint>,
    pub servers: Vec<ServerState>,
    pub environment: Option<EnvironmentInfo>,
}

/// The endpoint ID prefix; access paths and facts key on it.
pub const ID_PREFIX: &str = "wasapi:";

const API: &str = "WASAPI";

fn prov(layer: LayerKind, call: &str, at: u64) -> Provenance {
    Provenance {
        layer,
        source: Source::api(API, call),
        read_at_ms: at,
    }
}

fn plain(layer: LayerKind, availability: Availability) -> LayerCapabilities {
    LayerCapabilities {
        layer,
        availability,
        caps: CapabilitySet::default(),
        detail: None,
    }
}

fn unknown(reason: UnknownReason, detail: &str) -> Availability {
    Availability::Unknown {
        reason,
        detail: Some(detail.to_string()),
    }
}

/// Assembles the parts in `scope` from what the backend read.
/// What the sink chain needs besides the dump.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct SinkInputs<'a> {
    /// Quirk data, loaded when the sink chain is in scope.
    pub quirks: Option<&'a audiocaps_rules::quirks::QuirkSet>,
    /// The application asked for CEC (Windows has none; it says so).
    pub cec: bool,
}

pub(crate) fn assemble(read: &Read, scope: &ProbeScope, now: u64, sink: SinkInputs<'_>) -> Parts {
    let (dump, live) = match read {
        Read::Dump { dump, live } => (dump.as_ref(), *live),
        Read::Unknown { reason, detail } => {
            return Parts {
                layers: LayerKind::ALL
                    .iter()
                    .filter(|l| scope.layers.includes(l))
                    .map(|&layer| SystemLayer {
                        layer,
                        availability: unknown(*reason, detail),
                    })
                    .collect(),
                ..Parts::default()
            };
        }
    };
    let mut parts = Parts {
        layers: system_layers(dump, scope),
        ..Parts::default()
    };
    let mut endpoints: Vec<Endpoint> = dump
        .endpoints
        .iter()
        .filter_map(|e| endpoint(dump, e, scope, now, sink))
        .collect();
    endpoints.sort_by(|a, b| a.id.cmp(&b.id));
    parts.endpoints = endpoints;
    if scope.layers.includes(&LayerKind::SoundServer) {
        parts.servers.push(engine_state(dump, now));
    }
    if scope.layers.includes(&LayerKind::Environment) {
        parts.environment = Some(environment(dump, live, now));
    }
    parts
}

fn system_layers(dump: &WasapiDump, scope: &ProbeScope) -> Vec<SystemLayer> {
    let failed = !dump.errors.is_empty() && dump.endpoints.is_empty();
    LayerKind::ALL
        .iter()
        .filter(|l| scope.layers.includes(l))
        .map(|&layer| SystemLayer {
            layer,
            availability: match layer {
                LayerKind::AlsaUserspace => {
                    unknown(UnknownReason::NotExposed, "Windows has no ALSA layer")
                }
                LayerKind::Environment => Availability::Read,
                LayerKind::SinkChain
                    if dump.monitors.iter().all(|m| m.edid_hex.is_none())
                        && dump.endpoints.iter().all(|e| e.sink.is_none()) =>
                {
                    unknown(
                        UnknownReason::NotExposed,
                        "no monitor EDID and no sink information from any driver",
                    )
                }
                _ if failed => unknown(UnknownReason::ReadError, &dump.errors.join("; ")),
                _ => Availability::Read,
            },
        })
        .collect()
}

/// The endpoint's class and transport, from its adapter's enumerator and its form factor.
fn class_and_transport(e: &EndpointDump) -> (EndpointClass, Transport) {
    let enumerator = e
        .adapter
        .as_ref()
        .and_then(|a| a.enumerator.as_deref())
        .unwrap_or("")
        .to_ascii_uppercase();
    if enumerator.starts_with("BTH") {
        return (EndpointClass::Bluetooth, Transport::Bluetooth);
    }
    let transport = match e.form_factor {
        // DigitalAudioDisplayDevice.
        Some(9) => Transport::HdmiDp,
        // SPDIF.
        Some(8) => Transport::Spdif,
        _ if enumerator == "USB" => Transport::Usb,
        // RemoteNetworkDevice.
        Some(0) => Transport::Network("remote".into()),
        _ => Transport::Analog,
    };
    let class = match transport {
        Transport::Network(_) => EndpointClass::Network,
        _ => EndpointClass::Hardware,
    };
    (class, transport)
}

fn endpoint(
    dump: &WasapiDump,
    e: &EndpointDump,
    scope: &ProbeScope,
    now: u64,
    sink_in: SinkInputs<'_>,
) -> Option<Endpoint> {
    let id = EndpointId(format!("{ID_PREFIX}{}", e.id));
    let direction = match e.flow {
        Flow::Render => Direction::Playback,
        Flow::Capture => Direction::Capture,
    };
    let (class, transport) = class_and_transport(e);
    if !scope.endpoint_classes.includes(&class)
        || !scope.directions.includes(&direction)
        || !scope.endpoints.includes(&id)
    {
        return None;
    }
    let p_props = prov(
        LayerKind::KernelDriver,
        "IPropertyStore (PKEY_AudioEndpoint_FormFactor)",
        now,
    );
    let transport = if e.form_factor.is_some() || e.adapter.is_some() {
        Value::measured(transport, p_props)
    } else {
        Value::inferred(transport, p_props)
    };
    let identity = scope.fields.includes(&FieldGroup::Identity);
    let mut correlation = vec![];
    if identity {
        correlation.push(CorrelationKey {
            id: CorrelationId::MmDevice { id: e.id.clone() },
            confidence: Confidence::Measured,
        });
        if let Some(a) = &e.adapter {
            correlation.push(CorrelationKey {
                id: CorrelationId::PnpDevice {
                    instance_id: Sensitive::new(SensitiveKind::Serial, a.instance_id.clone()),
                },
                confidence: Confidence::Measured,
            });
        }
        // The endpoint's own container; a USB or Bluetooth device's also through the adapter.
        for c in [
            e.container_id.as_deref(),
            e.adapter.as_ref().and_then(|a| a.container_id.as_deref()),
        ] {
            push_new(&mut correlation, container_key(c, Confidence::Measured));
        }
    }
    let name = identity
        .then(|| e.friendly_name.clone())
        .flatten()
        .map(|n| {
            Value::measured(
                EndpointName::Plain(n),
                prov(
                    LayerKind::SoundServer,
                    "IPropertyStore (PKEY_Device_FriendlyName)",
                    now,
                ),
            )
        });
    let hdmi_out =
        direction == Direction::Playback && matches!(transport.known(), Some(Transport::HdmiDp));
    let mut sink_view = (hdmi_out && scope.layers.includes(&LayerKind::SinkChain))
        .then(|| super::sink::view(dump, e, scope, sink_in.quirks, sink_in.cec, now));
    let mut sink_record = None;
    let mut sink_presence = None;
    if let Some(v) = sink_view.as_mut() {
        if scope.fields.includes(&FieldGroup::Sink) {
            sink_record = v.record.take();
            sink_presence = v.presence.take();
        }
        if identity {
            for c in v.correlation.drain(..) {
                push_new(&mut correlation, Some(c));
            }
        }
    }
    let mut layers = vec![];
    for &layer in LayerKind::ALL
        .iter()
        .filter(|l| scope.layers.includes(l) && **l != LayerKind::Environment)
    {
        layers.push(match layer {
            LayerKind::SinkChain => match sink_view.take() {
                Some(v) => v.layer,
                None => plain(
                    layer,
                    unknown(
                        UnknownReason::NotExposed,
                        "only HDMI/DP outputs have a sink chain",
                    ),
                ),
            },
            LayerKind::HostHardware => host_layer(e),
            LayerKind::KernelDriver => driver_layer(e, scope, now),
            LayerKind::AlsaUserspace => plain(
                layer,
                unknown(UnknownReason::NotExposed, "Windows has no ALSA layer"),
            ),
            LayerKind::SoundServer => engine_layer(e, scope, now),
            LayerKind::Wireless => plain(
                layer,
                if class == EndpointClass::Bluetooth {
                    unknown(
                        UnknownReason::NotExposed,
                        "Windows has no public API for the Bluetooth codec in use",
                    )
                } else {
                    unknown(UnknownReason::NotExposed, "not a wireless endpoint")
                },
            ),
            LayerKind::Environment => unreachable!("filtered above"),
        });
    }
    Some(Endpoint {
        id,
        class,
        direction,
        transport,
        name,
        correlation,
        sink: sink_record,
        sink_presence,
        active_probe: None,
        midi: None,
        layers,
        effective: vec![],
        paths: vec![],
    })
}

fn host_layer(e: &EndpointDump) -> LayerCapabilities {
    plain(
        LayerKind::HostHardware,
        match &e.adapter {
            // The adapter's identity is in the correlation keys; there are no capabilities to state.
            Some(a) if !a.hardware_ids.is_empty() => Availability::Read,
            Some(_) => Availability::Partial,
            None => unknown(
                UnknownReason::NotExposed,
                "the endpoint's device topology doesn't lead to a PnP device",
            ),
        },
    )
}

fn inactive(e: &EndpointDump) -> Option<Availability> {
    let why = match e.state {
        EndpointState::Active => return None,
        EndpointState::Disabled => "the endpoint is disabled in Windows",
        EndpointState::NotPresent => "the endpoint's device isn't present",
        EndpointState::Unplugged => "nothing is plugged into the endpoint's jack",
    };
    Some(unknown(UnknownReason::NotExposed, why))
}

fn formats_wanted(scope: &ProbeScope) -> bool {
    [
        FieldGroup::Formats,
        FieldGroup::Rates,
        FieldGroup::Channels,
        FieldGroup::ChannelMaps,
        FieldGroup::Passthrough,
        FieldGroup::DirectAccess,
    ]
    .iter()
    .any(|f| scope.fields.includes(f))
}

/// Exclusive mode: what the driver accepts.
fn driver_layer(e: &EndpointDump, scope: &ProbeScope, now: u64) -> LayerCapabilities {
    let layer = LayerKind::KernelDriver;
    if let Some(a) = inactive(e) {
        return plain(layer, a);
    }
    if !formats_wanted(scope) {
        return plain(layer, Availability::Read);
    }
    if e.exclusive.is_empty() {
        return plain(
            layer,
            unknown(
                UnknownReason::Timeout,
                "the format matrix wasn't read (deadline or not asked)",
            ),
        );
    }
    let p = prov(layer, "IAudioClient::IsFormatSupported (exclusive)", now);
    let mut caps = caps_from(&e.exclusive, scope, &p, true);
    let denied = e
        .exclusive
        .iter()
        .all(|a| matches!(a.answer, Answer::Error { .. }));
    if scope.fields.includes(&FieldGroup::DirectAccess) {
        caps.direct_access = Some(Value::measured(!denied, p.clone()));
    }
    LayerCapabilities {
        layer,
        availability: if denied {
            unknown(
                UnknownReason::NotGranted,
                "exclusive mode refused (\"Allow applications to take exclusive control\" is off, or the device is in use)",
            )
        } else {
            Availability::Read
        },
        caps,
        detail: None,
    }
}

/// Shared mode: what the audio engine accepts.
fn engine_layer(e: &EndpointDump, scope: &ProbeScope, now: u64) -> LayerCapabilities {
    let layer = LayerKind::SoundServer;
    if let Some(a) = inactive(e) {
        return plain(layer, a);
    }
    if !formats_wanted(scope) {
        return plain(layer, Availability::Read);
    }
    if e.shared.is_empty() {
        // Without the matrix, the mix format still states what the engine runs at.
        return match &e.mix_format {
            Some(m) => LayerCapabilities {
                layer,
                availability: Availability::Partial,
                caps: caps_from(
                    &[FormatAnswer {
                        format: m.clone(),
                        answer: Answer::Supported,
                    }],
                    scope,
                    &prov(layer, "IAudioClient::GetMixFormat", now),
                    false,
                ),
                detail: None,
            },
            None => plain(
                layer,
                unknown(
                    UnknownReason::Timeout,
                    "the format matrix wasn't read (deadline or not asked)",
                ),
            ),
        };
    }
    let p = prov(layer, "IAudioClient::IsFormatSupported (shared)", now);
    let mut caps = caps_from(&e.shared, scope, &p, false);
    if scope.fields.includes(&FieldGroup::DirectAccess) {
        caps.direct_access = Some(Value::measured(false, p));
    }
    LayerCapabilities {
        layer,
        availability: Availability::Read,
        caps,
        detail: None,
    }
}

fn sample_format(f: &WaveFormat) -> Option<SampleFormat> {
    let float = f.tag == matrix::TAG_FLOAT || f.subformat.as_deref() == Some(matrix::SUBTYPE_FLOAT);
    let pcm = f.tag == matrix::TAG_PCM || f.subformat.as_deref() == Some(matrix::SUBTYPE_PCM);
    let valid = f.valid_bits.unwrap_or(f.bits);
    match (float, pcm, f.bits, valid) {
        (true, _, 32, _) => Some(SampleFormat::F32Le),
        (true, _, 64, _) => Some(SampleFormat::F64Le),
        (_, true, 8, _) => Some(SampleFormat::U8),
        (_, true, 16, _) => Some(SampleFormat::S16Le),
        (_, true, 24, _) => Some(SampleFormat::S24_3Le),
        (_, true, 32, 24) => Some(SampleFormat::S24Le),
        (_, true, 32, 32) => Some(SampleFormat::S32Le),
        _ => None,
    }
}

fn passthrough_codec(sub: &str) -> Option<(Codec, Vec<CodecFlag>)> {
    Some(match sub {
        matrix::SUBTYPE_AC3 => (Codec::Ac3, vec![]),
        matrix::SUBTYPE_EAC3 => (Codec::Eac3, vec![]),
        matrix::SUBTYPE_DTS => (Codec::Dts, vec![]),
        matrix::SUBTYPE_DTS_HD => (Codec::DtsHd, vec![CodecFlag::NeedsHbr]),
        matrix::SUBTYPE_TRUEHD => (Codec::TrueHd, vec![CodecFlag::NeedsHbr]),
        _ => return None,
    })
}

fn speakers(mask: u32) -> Vec<Speaker> {
    // SPEAKER_* bits in channel order (ksmedia.h).
    const BITS: [(u32, Speaker); 12] = [
        (0x1, Speaker::Fl),
        (0x2, Speaker::Fr),
        (0x4, Speaker::Fc),
        (0x8, Speaker::Lfe),
        (0x10, Speaker::Rl),
        (0x20, Speaker::Rr),
        (0x100, Speaker::Rc),
        (0x200, Speaker::Sl),
        (0x400, Speaker::Sr),
        (0x1000, Speaker::Tfl),
        (0x4000, Speaker::Tfr),
        (0x2000, Speaker::Tfc),
    ];
    let mut v: Vec<Speaker> = BITS
        .iter()
        .filter(|(b, _)| mask & b != 0)
        .map(|(_, s)| s.clone())
        .collect();
    for (bit, name) in [
        (0x8000, "trl"),
        (0x20000, "trr"),
        (0x10000, "trc"),
        (0x800, "tc"),
    ] {
        if mask & bit != 0 {
            v.push(Speaker::Other(name.into()));
        }
    }
    v
}

/// The capability set the supported answers state. Closest matches (shared mode) aren't
/// supported formats and don't count.
fn caps_from(
    answers: &[FormatAnswer],
    scope: &ProbeScope,
    p: &Provenance,
    exclusive: bool,
) -> CapabilitySet {
    let f = &scope.fields;
    let ok: Vec<&WaveFormat> = answers
        .iter()
        .filter(|a| matches!(a.answer, Answer::Supported))
        .map(|a| &a.format)
        .collect();
    let lpcm: Vec<&&WaveFormat> = ok.iter().filter(|w| w.encoded_rate.is_none()).collect();
    let mut formats: Vec<SampleFormat> = vec![];
    for w in &lpcm {
        if let Some(s) = sample_format(w)
            && !formats.contains(&s)
        {
            formats.push(s);
        }
    }
    let rates: BTreeSet<u32> = lpcm.iter().map(|w| w.rate).collect();
    let chans: BTreeSet<u16> = lpcm.iter().map(|w| w.channels).collect();
    let mut maps: Vec<ChannelMap> = vec![];
    for w in &lpcm {
        if let Some(m) = w.channel_mask {
            let cm = ChannelMap {
                positions: speakers(m),
            };
            if !maps.contains(&cm) {
                maps.push(cm);
            }
        }
    }
    let mut caps = CapabilitySet::default();
    let v = |x| Value::measured(x, p.clone());
    if f.includes(&FieldGroup::Formats) {
        caps.sample_formats = Some(v_formats(formats, p));
    }
    if f.includes(&FieldGroup::Rates) {
        caps.rates = Some(Value::measured(
            RateSet::Discrete {
                rates_hz: rates.into_iter().collect(),
            },
            p.clone(),
        ));
    }
    if f.includes(&FieldGroup::Channels) {
        caps.channels = Some(match (chans.first(), chans.last()) {
            (Some(&lo), Some(&hi)) => v(Range {
                min: u32::from(lo),
                max: u32::from(hi),
            }),
            _ => Value::measured(Range { min: 0, max: 0 }, p.clone()),
        });
    }
    if f.includes(&FieldGroup::ChannelMaps) {
        caps.channel_maps = Some(Value::measured(maps, p.clone()));
    }
    if exclusive && f.includes(&FieldGroup::Passthrough) {
        let mut pt: Vec<CodecCapability> = vec![];
        for w in ok.iter().filter(|w| w.encoded_rate.is_some()) {
            if let Some((codec, flags)) = w.subformat.as_deref().and_then(passthrough_codec) {
                pt.push(CodecCapability {
                    codec,
                    max_channels: w.encoded_channels.and_then(|c| u8::try_from(c).ok()),
                    rates_hz: w.encoded_rate.into_iter().collect(),
                    bit_depths: vec![],
                    max_bitrate_kbps: None,
                    flags,
                });
            }
        }
        caps.passthrough = Some(Value::measured(pt, p.clone()));
    }
    caps
}

fn v_formats(formats: Vec<SampleFormat>, p: &Provenance) -> Value<Vec<SampleFormat>> {
    Value::measured(formats, p.clone())
}

/// The audio engine as a server: its presence and the default endpoints.
fn engine_state(dump: &WasapiDump, now: u64) -> ServerState {
    let default = |flow: Flow| {
        dump.defaults
            .iter()
            .find(|d| d.flow == flow && d.role == Role::Multimedia)
            .map(|d| {
                Value::measured(
                    format!("{ID_PREFIX}{}", d.id),
                    prov(
                        LayerKind::SoundServer,
                        "IMMDeviceEnumerator::GetDefaultAudioEndpoint (eMultimedia)",
                        now,
                    ),
                )
            })
    };
    let failed = !dump.errors.is_empty() && dump.endpoints.is_empty();
    ServerState {
        server: SoundServer::WindowsAudio,
        availability: if failed {
            unknown(UnknownReason::ServiceNotRunning, &dump.errors.join("; "))
        } else {
            Availability::Read
        },
        info: (!failed).then(|| {
            Value::measured(
                ServerInfo {
                    name: "Windows audio engine".into(),
                    version: dump.os.as_ref().map(|o| o.build.clone()),
                },
                prov(LayerKind::SoundServer, "MMDevice API", now),
            )
        }),
        clock: None,
        default_sink: default(Flow::Render),
        default_source: default(Flow::Capture),
        policy: None,
        ports: None,
    }
}

fn environment(dump: &WasapiDump, live: bool, now: u64) -> EnvironmentInfo {
    let p = |call: &str| Provenance {
        layer: LayerKind::Environment,
        source: Source::api("Win32", call),
        read_at_ms: now,
    };
    let os = match &dump.os {
        Some(o) => Value::measured(
            OsInfo {
                id: "windows".into(),
                version_id: Some(o.build.clone()),
                family: audiocaps_model::DistroFamily::Windows,
            },
            p("HKLM\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
        ),
        None => Value::unknown(
            UnknownReason::ReadError,
            Some("the Windows version wasn't readable".into()),
        ),
    };
    let sandbox = match dump.app_container {
        Some(true) => Value::measured(
            Sandbox::AppContainer,
            p("GetTokenInformation (TokenIsAppContainer)"),
        ),
        Some(false) => Value::measured(
            Sandbox::None,
            p("GetTokenInformation (TokenIsAppContainer)"),
        ),
        None if live => Value::unknown(
            UnknownReason::ReadError,
            Some("the process token wasn't readable".into()),
        ),
        None => Value::unknown(UnknownReason::NotExposed, Some("not captured".into())),
    };
    let failed = !dump.errors.is_empty() && dump.endpoints.is_empty();
    EnvironmentInfo {
        os,
        kernel: Value::unknown(
            UnknownReason::NotExposed,
            Some("Windows: the build is in os.version_id".into()),
        ),
        sandbox,
        servers: vec![ServerPresence {
            server: SoundServer::WindowsAudio,
            info: if failed {
                Value::unknown(
                    UnknownReason::ServiceNotRunning,
                    Some(dump.errors.join("; ")),
                )
            } else {
                Value::measured(
                    ServerInfo {
                        name: "Windows audio engine".into(),
                        version: dump.os.as_ref().map(|o| o.build.clone()),
                    },
                    p("MMDevice API"),
                )
            },
        }],
        realtime: None,
    }
}

/// The correlation key of a Plug and Play container, or none for the computer's own. A placeholder a
/// capture wrote stays as it is: hashed, it would look like a real unit's hash.
pub(crate) fn container_key(id: Option<&str>, confidence: Confidence) -> Option<CorrelationKey> {
    let id = super::dump::unit_container(id)?;
    let id = if id.starts_with(super::redact::CONTAINER_PLACEHOLDER) {
        Sensitive {
            kind: SensitiveKind::Serial,
            value: SensitiveValue::Redacted(id.to_string()),
        }
    } else {
        Sensitive::new(SensitiveKind::Serial, id)
    };
    Some(CorrelationKey {
        id: CorrelationId::PnpContainer { id },
        confidence,
    })
}

/// Adds `key` unless its id is there already.
fn push_new(keys: &mut Vec<CorrelationKey>, key: Option<CorrelationKey>) {
    if let Some(k) = key
        && !keys.iter().any(|x| x.id == k.id)
    {
        keys.push(k);
    }
}

#[cfg(test)]
mod container_tests {
    use super::*;
    use audiocaps_model::RedactionPolicy;
    use audiocaps_model::redact::Redact;

    const GUID: &str = "6f5c3a2e-1b4d-4c8e-9a7f-2d3e4f5a6b7c";

    #[test]
    fn a_container_is_a_sensitive_key_and_the_computers_own_is_none() {
        let key = |id| container_key(Some(id), Confidence::Measured);
        assert!(key(super::super::dump::NULL_CONTAINER).is_none());
        assert!(key("00000000-0000-0000-0000-000000000000").is_none());
        let mut k = key(GUID).unwrap();
        assert_eq!(
            serde_json::to_value(&k.id).unwrap(),
            serde_json::json!({"kind": "pnp_container", "id": {"kind": "serial", "clear": GUID}})
        );
        k.redact(&RedactionPolicy::default());
        let json = serde_json::to_string(&k).unwrap();
        assert!(
            json.contains("\"redacted\":\"sha256:") && !json.contains(GUID),
            "{json}"
        );
        // A capture's number is no unit's hash, so it can't join two captures.
        let mut k = key("redacted-container-1").unwrap();
        k.redact(&RedactionPolicy::default());
        let json = serde_json::to_string(&k).unwrap();
        assert!(
            json.contains("\"redacted\":\"redacted-container-1\""),
            "{json}"
        );
    }

    #[test]
    fn one_container_is_one_key() {
        let mut keys = vec![];
        push_new(&mut keys, container_key(Some(GUID), Confidence::Measured));
        push_new(&mut keys, container_key(Some(GUID), Confidence::Inferred));
        push_new(&mut keys, None);
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].confidence, Confidence::Measured);
    }
}
