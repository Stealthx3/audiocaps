// SPDX-License-Identifier: LGPL-2.1-or-later
//! The HDMI/DP sink chain on Windows (WS3 11.5). Windows has no ELD. The sink record comes from a
//! monitor's EDID (SetupAPI, `Device Parameters\EDID`), joined to the endpoint by what the driver
//! says about the sink (`KSJACK_SINK_INFORMATION`: the EDID's manufacturer and product ID).
//!
//! The join is `measured` when the sink information matches exactly one monitor. Without sink
//! information, a single monitor whose EDID lists audio is taken as `inferred`. Anything else leaves
//! the layer `unknown` with the reason: nothing is guessed. Presence comes from the jack
//! (`KSJACK_DESCRIPTION.IsConnected`); ELD validity has no Windows source and is `unknown`.

use audiocaps_model::{
    AppliedQuirk, Availability, CapabilitySet, Codec, CodecCapability, Confidence, CorrelationId,
    CorrelationKey, FieldGroup, HdmiLink, LayerCapabilities, LayerKind, ProbeScope, Provenance,
    QuirkEffect, Range, RateSet, Sensitive, SensitiveKind, SinkIdentity, SinkPresence, SinkRecord,
    Source, UnknownReason, Value,
};
use audiocaps_parse::edid::{Edid, Latency, parse_edid};
use audiocaps_parse::eld::pnp_id;
use audiocaps_parse::{ids, sad::Sad};
use audiocaps_rules::quirks::{QuirkSet, SinkKey};

use super::dump::{EndpointDump, JackSinkDump, MonitorDump, WasapiDump};
use crate::assemble::sink::{edid_serial, speakers};

/// What the sink chain gives an HDMI/DP endpoint.
pub(crate) struct SinkView {
    pub record: Option<SinkRecord>,
    pub layer: LayerCapabilities,
    pub correlation: Vec<CorrelationKey>,
    pub presence: Option<SinkPresence>,
}

const LAYER: LayerKind = LayerKind::SinkChain;

fn prov(source: Source, at: u64) -> Provenance {
    Provenance {
        layer: LAYER,
        source,
        read_at_ms: at,
    }
}

fn fail(reason: UnknownReason, detail: &str, presence: Option<SinkPresence>) -> SinkView {
    SinkView {
        record: None,
        layer: LayerCapabilities {
            layer: LAYER,
            availability: Availability::Unknown {
                reason,
                detail: Some(detail.to_string()),
            },
            caps: CapabilitySet::default(),
            detail: None,
        },
        correlation: vec![],
        presence,
    }
}

/// Whether the sink information names this EDID (drivers differ on the byte order of the IDs).
fn names(sink: &JackSinkDump, e: &Edid) -> bool {
    let m = sink.manufacturer_id;
    let p = sink.product_id;
    (e.manufacturer_id == m || e.manufacturer_id == m.swap_bytes())
        && (e.product_code == p || e.product_code == p.swap_bytes())
}

/// The monitors with a readable EDID.
fn edids(dump: &WasapiDump) -> Vec<(&MonitorDump, Vec<u8>, Edid)> {
    dump.monitors
        .iter()
        .filter_map(|m| {
            let raw = hex(m.edid_hex.as_deref()?)?;
            let e = parse_edid(&raw).ok()?;
            Some((m, raw, e))
        })
        .collect()
}

fn hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// The sink chain of an HDMI/DP render endpoint.
pub(crate) fn view(
    dump: &WasapiDump,
    e: &EndpointDump,
    scope: &ProbeScope,
    quirks: Option<&QuirkSet>,
    cec: bool,
    now: u64,
) -> SinkView {
    let jack_src = Source::api("WASAPI", "IKsJackDescription");
    let connected = (!e.jacks.is_empty()).then(|| e.jacks.iter().any(|j| j.is_connected));
    let presence = connected.map(|c| SinkPresence {
        present: Value::measured(c, prov(jack_src.clone(), now)),
        eld_valid: Value::unknown(
            UnknownReason::NotExposed,
            Some("Windows has no ELD; the sink record comes from the monitor's EDID".into()),
        ),
        last_sink: None,
    });
    if !scope.fields.includes(&FieldGroup::Sink) {
        return fail(
            UnknownReason::NotRequested,
            "the sink field group is not in scope",
            None,
        );
    }
    if connected == Some(false) {
        return fail(
            UnknownReason::NotExposed,
            "nothing is connected to the output",
            presence,
        );
    }
    let all = edids(dump);
    let matched: Vec<_> = match &e.sink {
        Some(s) => all.iter().filter(|(_, _, x)| names(s, x)).collect(),
        None => vec![],
    };
    let (chosen, confidence) = match (matched.as_slice(), &e.sink) {
        ([one], _) => (Some(*one), Confidence::Measured),
        ([], None) => {
            let audio: Vec<_> = all
                .iter()
                .filter(|(_, _, x)| x.sads().next().is_some())
                .collect();
            match audio.as_slice() {
                [one] => (Some(*one), Confidence::Inferred),
                [] => {
                    return fail(
                        UnknownReason::NotExposed,
                        "no monitor EDID lists audio, and the driver states no sink information",
                        presence,
                    );
                }
                _ => {
                    return fail(
                        UnknownReason::NotExposed,
                        "several monitors list audio and the driver states no sink information to tell them apart",
                        presence,
                    );
                }
            }
        }
        ([], Some(_)) => (None, Confidence::Measured),
        (_, _) => {
            return fail(
                UnknownReason::NotExposed,
                "the sink information matches several monitors",
                presence,
            );
        }
    };
    let Some((monitor, raw, edid)) = chosen else {
        // Sink information but no matching EDID: the identity is known, the audio blocks aren't.
        let s = e.sink.as_ref().expect("checked above");
        return identity_only(s, scope, presence, now);
    };
    let src = Source::api("SetupAPI", "Device Parameters\\EDID");
    let p_edid = prov(src, now);
    let p_jack = prov(Source::api("WASAPI", "IKsJackSinkInformation"), now);

    // Identity.
    let pnp = edid
        .manufacturer
        .clone()
        .or_else(|| pnp_id(edid.manufacturer_id));
    let product = edid.product_code;
    let model = edid
        .name
        .clone()
        .or_else(|| e.sink.as_ref().map(|s| s.description.clone()));
    let serial = edid_serial(raw);
    let identity = identity(
        pnp.as_deref(),
        // The key's fallback uses the ELD's byte order, as on Linux; the parsed EDID has it swapped.
        edid.manufacturer_id.swap_bytes(),
        product,
        model.as_deref(),
        serial,
        &p_edid,
        now,
    );

    // Audio blocks.
    let sads: Vec<CodecCapability> = edid.sads().map(Sad::to_capability).collect();
    let spk = edid
        .speaker_allocation()
        .map(|b| u16::from(b[0]) | (u16::from(b[1]) << 8))
        .filter(|m| *m != 0);
    let hdmi = edid.hdmi();
    let lat = |l: Option<&Latency>| match l {
        Some(Latency::Ms(v)) => Some(*v),
        _ => None,
    };
    let connection = match e.sink.as_ref().map(|s| s.connection_type) {
        Some(1) => "displayport",
        _ => "hdmi",
    };
    let link = Value::measured(
        HdmiLink {
            connector: None,
            connection: Some(connection.into()),
            physical_address: hdmi.map(|h| h.physical_address),
            max_tmds_mhz: edid
                .hdmi_forum()
                .map(|f| u32::from(f.max_tmds_mhz))
                .filter(|v| *v > 0)
                .or_else(|| hdmi.and_then(|h| h.max_tmds_mhz).map(u32::from)),
            max_frl_gbps: edid.hdmi_forum().and_then(|f| f.max_frl_gbps()),
            audio_latency_ms: lat(hdmi.and_then(|h| h.audio_latency_ms.as_ref())),
            video_latency_ms: lat(hdmi.and_then(|h| h.video_latency_ms.as_ref())),
            supports_ai: hdmi.map(|h| h.supports_ai),
        },
        p_edid.clone(),
    );

    // Quirks for the sink itself (no CEC on Windows, so nothing behind it).
    let mut applied: Vec<AppliedQuirk> = vec![];
    if let Some(q) = quirks {
        let key = SinkKey {
            manufacturer: pnp.as_deref(),
            product_code: Some(product),
            model_names: model.iter().map(String::as_str).collect(),
            cec_vendor: None,
        };
        applied = q.matching(&key);
    }
    let mut accepted = sads.clone();
    for q in &applied {
        for eff in &q.effects {
            match eff {
                QuirkEffect::AddCodec { codec }
                    if !accepted.iter().any(|c| c.codec == codec.codec) =>
                {
                    accepted.push(codec.clone())
                }
                QuirkEffect::RemoveCodec { codec } => accepted.retain(|c| &c.codec != codec),
                _ => {}
            }
        }
    }
    let quirked = applied.iter().any(|q| {
        q.effects.iter().any(|x| {
            matches!(
                x,
                QuirkEffect::AddCodec { .. } | QuirkEffect::RemoveCodec { .. }
            )
        })
    });
    let caps = caps(
        &accepted,
        scope,
        &p_edid,
        quirked.then(|| quirk_prov(&applied, now)),
    );

    let record = SinkRecord {
        identity,
        audio_descriptors: Value::measured(sads, p_edid.clone()),
        speaker_allocation: match spk {
            Some(m) => Value::measured(speakers(m), p_edid.clone()),
            None => Value::unknown(
                UnknownReason::NotExposed,
                Some("the sink states no speaker allocation".into()),
            ),
        },
        sync_delay_ms: match e.sink.as_ref().map(|s| s.audio_latency).filter(|v| *v > 0) {
            Some(v) => Value::measured(v, p_jack.clone()),
            None => Value::unknown(
                UnknownReason::NotExposed,
                Some("the driver states no audio latency".into()),
            ),
        },
        downstream: Value::unknown(
            UnknownReason::NotExposed,
            Some("Windows has no CEC API, so devices behind the sink aren't visible".into()),
        ),
        link: Some(link),
        cec: cec.then(|| {
            Value::unknown(
                UnknownReason::NotExposed,
                Some("Windows has no CEC API".into()),
            )
        }),
        quirks: applied,
    };
    SinkView {
        record: Some(record),
        layer: LayerCapabilities {
            layer: LAYER,
            availability: Availability::Read,
            caps,
            detail: None,
        },
        // The monitor, with the confidence of its join to this endpoint.
        correlation: std::iter::once(CorrelationKey {
            id: CorrelationId::PnpDevice {
                instance_id: Sensitive::new(SensitiveKind::Serial, monitor.instance_id.clone()),
            },
            confidence,
        })
        .chain(super::assemble::container_key(
            monitor.container_id.as_deref(),
            confidence,
        ))
        .collect(),
        presence,
    }
}

fn quirk_prov(applied: &[AppliedQuirk], now: u64) -> Provenance {
    prov(
        Source::Quirk {
            id: applied
                .iter()
                .map(|q| q.id.as_str())
                .collect::<Vec<_>>()
                .join(","),
        },
        now,
    )
}

fn identity(
    pnp: Option<&str>,
    raw_manufacturer: u16,
    product: u16,
    model: Option<&str>,
    serial: Option<String>,
    p: &Provenance,
    now: u64,
) -> SinkIdentity {
    let sink_key = audiocaps_model::sink_key(pnp, raw_manufacturer, product, serial.as_deref());
    SinkIdentity {
        manufacturer_id: match pnp {
            Some(m) => Value::measured(m.to_string(), p.clone()),
            None => Value::unknown(UnknownReason::ParseError, Some("invalid PNP id".into())),
        },
        manufacturer_name: match pnp.and_then(ids::pnp_manufacturer) {
            Some(n) => Value::inferred(
                n.to_string(),
                prov(Source::Table { name: "pnp".into() }, now),
            ),
            None => Value::unknown(
                UnknownReason::NotExposed,
                Some("manufacturer id not in the name table".into()),
            ),
        },
        product_code: Value::measured(product, p.clone()),
        model_name: match model.filter(|m| !m.is_empty()) {
            Some(m) => Value::measured(m.to_string(), p.clone()),
            None => Value::unknown(UnknownReason::NotExposed, None),
        },
        serial: serial.map(|s| Sensitive::new(SensitiveKind::Serial, s)),
        sink_key: Value::inferred(
            sink_key,
            prov(Source::derived("manufacturer, product and serial"), now),
        ),
    }
}

/// A sink the driver describes but whose EDID isn't readable: identity without audio blocks.
fn identity_only(
    s: &JackSinkDump,
    scope: &ProbeScope,
    presence: Option<SinkPresence>,
    now: u64,
) -> SinkView {
    let p = prov(Source::api("WASAPI", "IKsJackSinkInformation"), now);
    let ids_be = [s.manufacturer_id, s.manufacturer_id.swap_bytes()];
    let pnp = ids_be.iter().find_map(|m| pnp_id(*m));
    fn no_edid<T>() -> Value<T> {
        Value::unknown(
            UnknownReason::NotExposed,
            Some("no monitor EDID matches the driver's sink information".to_string()),
        )
    }
    let record = SinkRecord {
        identity: identity(
            pnp.as_deref(),
            s.manufacturer_id,
            s.product_id,
            Some(&s.description),
            None,
            &p,
            now,
        ),
        audio_descriptors: no_edid(),
        speaker_allocation: no_edid(),
        sync_delay_ms: match s.audio_latency {
            0 => Value::unknown(
                UnknownReason::NotExposed,
                Some("the driver states no audio latency".into()),
            ),
            v => Value::measured(v, p.clone()),
        },
        downstream: Value::unknown(
            UnknownReason::NotExposed,
            Some("Windows has no CEC API, so devices behind the sink aren't visible".into()),
        ),
        link: None,
        cec: None,
        quirks: vec![],
    };
    let _ = scope;
    SinkView {
        record: Some(record),
        layer: LayerCapabilities {
            layer: LAYER,
            availability: Availability::Partial,
            caps: CapabilitySet::default(),
            detail: None,
        },
        correlation: vec![],
        presence,
    }
}

/// What the sink accepts, as the sink layer's capabilities (as on Linux).
fn caps(
    accepted: &[CodecCapability],
    scope: &ProbeScope,
    p: &Provenance,
    quirk: Option<Provenance>,
) -> CapabilitySet {
    let f = &scope.fields;
    let lpcm: Vec<&CodecCapability> = accepted.iter().filter(|c| c.codec == Codec::Lpcm).collect();
    let mut caps = CapabilitySet::default();
    if f.includes(&FieldGroup::Passthrough) {
        let v: Vec<CodecCapability> = accepted
            .iter()
            .filter(|c| c.codec != Codec::Lpcm)
            .cloned()
            .collect();
        caps.passthrough = Some(match &quirk {
            Some(q) => Value::inferred(v, q.clone()),
            None => Value::measured(v, p.clone()),
        });
    }
    if f.includes(&FieldGroup::Channels)
        && let Some(max) = lpcm.iter().filter_map(|c| c.max_channels).max()
    {
        caps.channels = Some(Value::measured(
            Range {
                min: 2,
                max: u32::from(max),
            },
            p.clone(),
        ));
    }
    if f.includes(&FieldGroup::Rates) && !lpcm.is_empty() {
        let mut r: Vec<u32> = lpcm.iter().flat_map(|c| c.rates_hz.clone()).collect();
        r.sort_unstable();
        r.dedup();
        caps.rates = Some(Value::measured(
            RateSet::Discrete { rates_hz: r },
            p.clone(),
        ));
    }
    caps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_decodes_and_rejects_odd_input() {
        assert_eq!(hex("00ff10"), Some(vec![0, 255, 16]));
        assert_eq!(hex("0"), None);
        assert_eq!(hex("zz"), None);
    }
}
