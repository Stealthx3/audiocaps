// SPDX-License-Identifier: LGPL-2.1-or-later
//! Sink chain assembly: the sink record for an HDMI/DP PCM, built from its ELD (the ALSA `ELD`
//! control's raw bytes, or the kernel's ELD text when its converter is bound to the PCM), the DRM
//! connector's EDID with the same identity, the CEC bus when the app opted in, and quirk data.
//!
//! Sources in order of preference: raw ELD (keeps every SAD flag), the full EDID (CTA-861 blocks),
//! the kernel's ELD text. Downstream devices (a receiver on ARC/eARC) come only from CEC.

use audiocaps_model::{
    AppliedQuirk, Availability, CapabilitySet, CecBus, Codec, CodecCapability, Confidence,
    CorrelationId, CorrelationKey, FieldGroup, HdmiLink, LayerCapabilities, LayerKind, QuirkEffect,
    Range, RateSet, Sensitive, SensitiveKind, SinkIdentity, SinkPresence, SinkRecord, Source,
    Speaker, UnknownReason, Value,
};
use audiocaps_parse::edid::{Edid, Latency, parse_edid};
use audiocaps_parse::eld::{Eld, EldText, parse_eld, pnp_id};
use audiocaps_parse::{ids, sad::Sad};
use audiocaps_rules::quirks::SinkKey;

use super::{Ctx, prov, unknown_layer};
use crate::probe::Outcome;
use crate::sysfs::{CardData, DrmConnector, same_slot};

/// The ELD that belongs to one PCM.
enum EldSrc {
    /// Raw bytes from the ALSA `ELD` control.
    Raw(Eld),
    /// Kernel ELD text.
    Text(EldText),
}

impl EldSrc {
    /// (manufacturer id as the kernel prints it, product code, monitor name)
    fn ids(&self) -> (u16, u16, Option<String>) {
        match self {
            EldSrc::Raw(e) => (
                e.manufacturer_id,
                e.product_code,
                Some(e.monitor_name.clone()).filter(|n| !n.is_empty()),
            ),
            EldSrc::Text(t) => (
                t.manufacture_id.unwrap_or(0),
                t.product_id.unwrap_or(0),
                t.monitor_name.clone(),
            ),
        }
    }
}

/// The EDIDs that may be the sink's. An ELD names a model, not a unit: with two displays of one
/// model connected, nothing tells which one a PCM plays on. (The ELD's port id doesn't either:
/// drivers leave it zero or fill it with values that name no connector.) Then only what all of them
/// state counts, and what names one display (serial, connector, CEC bus) is left out.
struct SinkEdids<'a>(Vec<(&'a DrmConnector, Edid)>);

/// The EDID serial number `01 01 01 01`: a filler many displays carry instead of a real serial.
const FILLER_SERIAL: &str = "16843009";

impl<'a> SinkEdids<'a> {
    /// One display on two connectors (a tiled monitor) states one serial on both, and then either
    /// connector will do. A bare filler number is no proof of that: every unit has it.
    fn new(mut found: Vec<(&'a DrmConnector, Edid)>) -> Self {
        let same_unit = {
            let mut serials = found.iter().map(|(c, _)| edid_serial(&c.edid));
            serials
                .next()
                .flatten()
                .filter(|s| s != FILLER_SERIAL)
                .is_some_and(|first| serials.all(|s| s.as_ref() == Some(&first)))
        };
        if same_unit {
            found.truncate(1);
        }
        Self(found)
    }

    /// The connector, when only one display can be the sink.
    fn only(&self) -> Option<&DrmConnector> {
        match self.0.as_slice() {
            [(c, _)] => Some(c),
            _ => None,
        }
    }

    /// A value every candidate gives.
    fn agreed<T: PartialEq>(&self, f: impl Fn(&DrmConnector, &Edid) -> T) -> Option<T> {
        let mut values = self.0.iter().map(|(c, e)| f(c, e));
        let first = values.next()?;
        values.all(|v| v == first).then_some(first)
    }

    /// Why the display can't be told, when several are the same model.
    fn ambiguous(&self) -> Option<String> {
        (self.0.len() > 1).then(|| {
            let names: Vec<&str> = self.0.iter().map(|(c, _)| c.name.as_str()).collect();
            format!(
                "{} connected displays are this model ({}) and the audio device doesn't say which one it plays on",
                names.len(),
                names.join(", ")
            )
        })
    }

    /// Where the values come from: the EDID, or all of them.
    fn source(&self) -> Option<Source> {
        match self.0.as_slice() {
            [] => None,
            [(c, _)] => Some(Source::file(format!("/sys/class/drm/{}/edid", c.name))),
            all => {
                let names: Vec<&str> = all.iter().map(|(c, _)| c.name.as_str()).collect();
                Some(Source::derived(format!(
                    "what the EDIDs of {} agree on",
                    names.join(", ")
                )))
            }
        }
    }
}

/// What the sink chain contributes to an endpoint.
pub(crate) struct SinkView {
    pub record: Option<SinkRecord>,
    pub layer: LayerCapabilities,
    pub correlation: Option<CorrelationKey>,
    pub presence: Option<SinkPresence>,
}

const NO_SINK: &str = "nothing connected (the ELD is empty)";
const STANDBY: &str = "a sink is present, but its ELD isn't valid (standby, or still negotiating)";

/// The PCM device an HDMI/DP jack control names: `HDMI/DP,pcm=3 Jack` is device 3.
pub(crate) fn jack_pcm(name: &str) -> Option<u32> {
    let rest = name.strip_suffix(" Jack")?;
    let (_, n) = rest.rsplit_once("pcm=")?;
    n.parse().ok()
}

/// Speaker positions per CTA-861 speaker allocation bit.
fn speakers(mask: u16) -> Vec<Speaker> {
    use Speaker::*;
    let table: [&[Speaker]; 11] = [
        &[Fl, Fr],
        &[Lfe],
        &[Fc],
        &[Rl, Rr],
        &[Rc],
        &[Flc, Frc],
        &[Rlc, Rrc],
        &[Other("flw".into()), Other("frw".into())],
        &[Other("flh".into()), Other("frh".into())],
        &[Tc],
        &[Other("fch".into())],
    ];
    table
        .iter()
        .enumerate()
        .filter(|(i, _)| mask & (1 << i) != 0)
        .flat_map(|(_, s)| s.iter().cloned())
        .collect()
}

/// A kernel ELD text SAD as a capability (the text has lost the extra flag bits).
fn text_capability(s: &audiocaps_parse::eld::EldTextSad) -> CodecCapability {
    let probe = Sad::from_bytes([(s.coding_type & 0x0f) << 3, 0, 0]);
    CodecCapability {
        codec: probe.codec(),
        max_channels: Some(s.channels),
        rates_hz: s.rates_hz.clone(),
        bit_depths: s.bits.clone(),
        max_bitrate_kbps: s.max_bitrate_bps.map(|b| b / 1000),
        flags: probe.flags(),
    }
}

/// The 32-bit numeric serial and the serial descriptor of an EDID, when not zeroed or redacted.
fn edid_serial(raw: &[u8]) -> Option<String> {
    let mut parts = vec![];
    if raw.len() >= 16 {
        let n = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]);
        if n != 0 {
            parts.push(n.to_string());
        }
    }
    for off in [54usize, 72, 90, 108] {
        let Some(d) = raw.get(off..off + 18) else {
            continue;
        };
        if d[..4] == [0, 0, 0, 0xff] {
            let s: String = d[5..]
                .iter()
                .take_while(|b| **b != b'\n')
                .map(|b| *b as char)
                .collect();
            let s = s.trim().to_string();
            if !s.is_empty() && s != "REDACTED" {
                parts.push(s);
            }
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

impl Ctx<'_> {
    fn eld_for(
        &self,
        data: Option<&CardData>,
        card: u32,
        device: u32,
    ) -> Result<(EldSrc, Source), (UnknownReason, String)> {
        // 1. The ALSA `ELD` control names its PCM.
        if let Some(c) = self.res.alsa.as_ref().and_then(|d| d.card(card))
            && let Some(ctl) = c
                .controls
                .iter()
                .flatten()
                .find(|x| x.name == "ELD" && x.device == device && x.kind == "bytes")
        {
            let bytes: Vec<u8> = ctl.values.iter().map(|v| *v as u8).collect();
            if bytes.iter().all(|b| *b == 0) {
                return Err((UnknownReason::NotExposed, NO_SINK.into()));
            }
            return match parse_eld(&bytes) {
                Ok(e) => Ok((
                    EldSrc::Raw(e),
                    self.alsa_source(format!(
                        "snd_hctl_elem_read(hw:{card}, ELD device {device})"
                    )),
                )),
                Err(e) => Err((UnknownReason::ParseError, format!("ELD control: {e:?}"))),
            };
        }
        // 2. The kernel's ELD text, when its converter is bound to this PCM in the codec dump.
        let Some(d) = data else {
            return Err((UnknownReason::NotExposed, "card not readable".into()));
        };
        for (file, t) in &d.elds {
            if !(t.eld_valid && t.monitor_present) {
                continue;
            }
            let Some(cvt) = t.codec_cvt_nid else { continue };
            let bound = d.codecs.iter().any(|(_, c)| {
                c.node(cvt)
                    .is_some_and(|n| n.pcm_devices.iter().any(|p| p.device == device))
            });
            if bound {
                return Ok((
                    EldSrc::Text(t.clone()),
                    Source::file(format!("/proc/asound/card{card}/{file}")),
                ));
            }
        }
        if d.elds.iter().any(|(_, t)| t.eld_valid) {
            Err((
                UnknownReason::NotExposed,
                "a sink is connected to this card, but nothing binds its ELD to this PCM (no ELD control in the data and no stream open)".into(),
            ))
        } else {
            Err((UnknownReason::NotExposed, NO_SINK.into()))
        }
    }

    /// The kernel's ELD text for this PCM, whatever it says (unlike `eld_for`, which wants a valid
    /// one): the text whose converter the codec dump binds to the PCM, else, with no stream open
    /// (standby), the one at the same position among the codec's ELD texts as this PCM's jack among
    /// the card's HDMI/DP jacks. The kernel numbers both in pin order; used only when the counts
    /// match.
    fn eld_text_for_pcm<'d>(
        &self,
        data: Option<&'d CardData>,
        card: u32,
        device: u32,
    ) -> Option<(&'d str, &'d EldText)> {
        let d = data?;
        let bound = d.elds.iter().find(|(_, t)| {
            t.codec_cvt_nid.is_some_and(|cvt| {
                d.codecs.iter().any(|(_, c)| {
                    c.node(cvt)
                        .is_some_and(|n| n.pcm_devices.iter().any(|p| p.device == device))
                })
            })
        });
        if let Some((f, t)) = bound {
            return Some((f.as_str(), t));
        }
        let mut jacks: Vec<u32> = self
            .res
            .alsa
            .as_ref()
            .and_then(|a| a.card(card))
            .map(|c| {
                c.controls
                    .iter()
                    .flatten()
                    .filter(|x| x.kind == "boolean")
                    .filter_map(|x| jack_pcm(&x.name))
                    .collect()
            })
            .unwrap_or_default();
        jacks.sort_unstable();
        jacks.dedup();
        // `eld#C.P`: one codec only, ordered by pin index P.
        let mut texts: Vec<(u32, u32, &'d str, &'d EldText)> = d
            .elds
            .iter()
            .filter_map(|(f, t)| {
                let (c, p) = f.strip_prefix("eld#")?.split_once('.')?;
                Some((c.parse().ok()?, p.parse().ok()?, f.as_str(), t))
            })
            .collect();
        texts.sort_unstable_by_key(|(c, p, ..)| (*c, *p));
        let one_codec = texts.windows(2).all(|w| w[0].0 == w[1].0);
        let pos = jacks.iter().position(|j| *j == device)?;
        (one_codec && texts.len() == jacks.len()).then(|| (texts[pos].2, texts[pos].3))
    }

    /// Whether a sink is attached to this PCM and whether its ELD is valid. Presence is the
    /// HDMI/DP jack control; when that reads off but the kernel's ELD text for the PCM says
    /// `monitor_present 1`, the sink is present (the HDA HDMI codec turns the jack off while a sink
    /// is in standby). The ELD is valid when the ELD control is non-empty, or else as the ELD text
    /// says. None when neither is known.
    fn presence_for(
        &self,
        data: Option<&CardData>,
        card: u32,
        device: u32,
    ) -> Option<SinkPresence> {
        let controls: Vec<&crate::alsa::dump::ControlDump> = self
            .res
            .alsa
            .as_ref()
            .and_then(|d| d.card(card))
            .map(|c| c.controls.iter().flatten().collect())
            .unwrap_or_default();
        let jack = controls
            .iter()
            .find(|x| x.kind == "boolean" && jack_pcm(&x.name) == Some(device));
        let eld = controls
            .iter()
            .find(|x| x.name == "ELD" && x.device == device && x.kind == "bytes");
        let src = |what: String| prov(LayerKind::SinkChain, self.alsa_source(what), self.now);
        let text = self.eld_text_for_pcm(data, card, device);
        let text_src = |file: &str| {
            prov(
                LayerKind::SinkChain,
                Source::file(format!("/proc/asound/card{card}/{file}")),
                self.now,
            )
        };
        let jack_on = jack.map(|j| j.values.first().is_some_and(|v| *v != 0));
        let present = match (jack, jack_on, text) {
            (Some(j), Some(true), _) => Value::measured(
                true,
                src(format!("snd_hctl_elem_read(hw:{card}, {})", j.name)),
            ),
            (_, _, Some((file, t))) if t.monitor_present => Value::measured(true, text_src(file)),
            (Some(j), _, _) => Value::measured(
                false,
                src(format!("snd_hctl_elem_read(hw:{card}, {})", j.name)),
            ),
            (None, _, Some((file, _))) => Value::measured(false, text_src(file)),
            (None, _, None) => Value::unknown(
                UnknownReason::NotExposed,
                Some("no HDMI/DP jack control for this PCM".into()),
            ),
        };
        let eld_valid = match eld {
            Some(e) => Value::measured(
                e.values.iter().any(|v| *v != 0),
                src(format!(
                    "snd_hctl_elem_read(hw:{card}, ELD device {device})"
                )),
            ),
            None => match (self.eld_for(data, card, device), text) {
                (Ok((EldSrc::Text(_), source)), _) => {
                    Value::measured(true, prov(LayerKind::SinkChain, source, self.now))
                }
                (_, Some((file, t))) => Value::measured(t.eld_valid, text_src(file)),
                _ => Value::unknown(
                    UnknownReason::NotExposed,
                    Some("no ELD control for this PCM".into()),
                ),
            },
        };
        (present.known().is_some() || eld_valid.known().is_some()).then_some(SinkPresence {
            present,
            eld_valid,
            last_sink: None,
        })
    }

    /// The connected DRM connectors whose EDID has the ELD's identity (on the same GPU when any is).
    fn edids_for(&self, data: Option<&CardData>, ids: (u16, u16)) -> SinkEdids<'_> {
        let bus = data.and_then(|d| d.bus_path.as_deref());
        let same_gpu = |c: &DrmConnector| matches!((bus, c.bus_path.as_deref()), (Some(a), Some(b)) if same_slot(a, b));
        let mut found: Vec<(&DrmConnector, Edid)> = self
            .res
            .drm
            .iter()
            .filter(|c| c.status.as_deref() == Some("connected") && !c.edid.is_empty())
            .filter_map(|c| Some((c, parse_edid(&c.edid).ok()?)))
            .filter(|(_, e)| (e.manufacturer_id.swap_bytes(), e.product_code) == ids)
            .collect();
        if found.iter().any(|(c, _)| same_gpu(c)) {
            found.retain(|(c, _)| same_gpu(c));
        }
        SinkEdids::new(found)
    }

    /// The sink chain of an HDMI/DP PCM.
    pub(crate) fn sink_view(&self, data: Option<&CardData>, card: u32, device: u32) -> SinkView {
        let layer = LayerKind::SinkChain;
        let fail = |reason: UnknownReason, detail: String| SinkView {
            record: None,
            layer: LayerCapabilities {
                layer,
                availability: unknown_layer(reason, detail),
                caps: CapabilitySet::default(),
                detail: None,
            },
            correlation: None,
            presence: None,
        };
        if !self.field(FieldGroup::Sink) {
            return fail(
                UnknownReason::NotRequested,
                "the sink field group is not in scope".into(),
            );
        }
        let presence = self.presence_for(data, card, device);
        let (eld, eld_src) = match self.eld_for(data, card, device) {
            Ok(x) => x,
            Err((r, d)) => {
                if self.res.sysfs_timed_out || self.res.alsa_timed_out {
                    return fail(UnknownReason::Timeout, "backend deadline".into());
                }
                let d = if presence.as_ref().is_some_and(SinkPresence::standby) {
                    STANDBY.into()
                } else {
                    d
                };
                return SinkView {
                    presence,
                    ..fail(r, d)
                };
            }
        };
        let (mfg, product, eld_name) = eld.ids();
        let edids = self.edids_for(data, (mfg, product));
        let p_eld = prov(layer, eld_src.clone(), self.now);
        let ambiguous = edids.ambiguous();
        let p_edid = edids.source().map(|s| prov(layer, s, self.now));

        // Identity.
        let pnp = pnp_id(mfg.swap_bytes());
        let model = edids
            .agreed(|_, e| e.name.clone())
            .flatten()
            .or(eld_name.clone());
        // The filler number stays in the serial and the key: DisplayCaps builds its key that way too.
        let serial = edids.agreed(|c, _| edid_serial(&c.edid)).flatten();
        let id_src = p_edid.clone().unwrap_or_else(|| p_eld.clone());
        let sink_key = match (&pnp, &serial) {
            (Some(m), Some(s)) => format!(
                "{m}-{product:04x}-{}",
                audiocaps_model::redact::stable_hash(s).trim_start_matches("sha256:")
            ),
            (Some(m), None) => format!("{m}-{product:04x}"),
            (None, _) => format!("{mfg:04x}-{product:04x}"),
        };
        let has_serial = serial.is_some();
        let identity = SinkIdentity {
            manufacturer_id: match &pnp {
                Some(m) => Value::measured(m.clone(), id_src.clone()),
                None => Value::unknown(UnknownReason::ParseError, Some("invalid PNP id".into())),
            },
            manufacturer_name: match pnp.as_deref().and_then(ids::pnp_manufacturer) {
                Some(n) => Value::inferred(
                    n.to_string(),
                    prov(layer, Source::Table { name: "pnp".into() }, self.now),
                ),
                None => Value::unknown(
                    UnknownReason::NotExposed,
                    Some("manufacturer id not in the name table".into()),
                ),
            },
            product_code: Value::measured(product, id_src.clone()),
            model_name: match &model {
                Some(m) => Value::measured(m.clone(), id_src.clone()),
                None => Value::unknown(UnknownReason::NotExposed, None),
            },
            serial: serial.map(|s| Sensitive::new(SensitiveKind::Serial, s)),
            sink_key: Value::inferred(
                sink_key,
                prov(
                    layer,
                    match &ambiguous {
                        Some(why) if has_serial => Source::derived(format!(
                            "manufacturer, product and a filler serial that names no unit: {why}"
                        )),
                        Some(why) => {
                            Source::derived(format!("manufacturer and product, no serial: {why}"))
                        }
                        None => Source::derived("manufacturer, product and serial"),
                    },
                    self.now,
                ),
            ),
        };

        // Audio descriptors: raw ELD, else EDID, else ELD text.
        let edid_sads = edids.agreed(|_, e| {
            e.sads()
                .map(Sad::to_capability)
                .collect::<Vec<CodecCapability>>()
        });
        let (sads, sads_src): (Vec<CodecCapability>, _) = match (&eld, edid_sads) {
            (EldSrc::Raw(e), _) => (
                e.sads.iter().map(Sad::to_capability).collect(),
                p_eld.clone(),
            ),
            (EldSrc::Text(_), Some(sads)) => {
                (sads, p_edid.clone().unwrap_or_else(|| p_eld.clone()))
            }
            (EldSrc::Text(t), None) => {
                (t.sads.iter().map(text_capability).collect(), p_eld.clone())
            }
        };
        let spk_mask: Option<u16> = match &eld {
            EldSrc::Raw(e) => Some(u16::from(e.speaker_allocation)),
            EldSrc::Text(t) => edids
                .agreed(|_, e| e.speaker_allocation())
                .flatten()
                .map(|b| u16::from(b[0]) | (u16::from(b[1]) << 8))
                .or(t.speakers),
        };
        let sync = match &eld {
            EldSrc::Raw(e) => e.audio_sync_delay_ms,
            EldSrc::Text(t) => t.audio_sync_delay_ms,
        };
        let conn = match &eld {
            EldSrc::Raw(e) => match e.connection {
                audiocaps_parse::eld::ConnectionType::DisplayPort => "displayport".to_string(),
                _ => "hdmi".to_string(),
            },
            EldSrc::Text(t) => t
                .connection_type
                .clone()
                .unwrap_or_default()
                .to_ascii_lowercase()
                .replace("dp", "displayport"),
        };
        let lat = |l: Option<&Latency>| match l {
            Some(Latency::Ms(v)) => Some(*v),
            _ => None,
        };
        let link = p_edid.clone().map(|p| {
            Value::measured(
                HdmiLink {
                    connector: edids.only().map(|c| c.name.clone()),
                    connection: Some(conn.clone()),
                    physical_address: edids
                        .agreed(|_, e| e.hdmi().map(|h| h.physical_address))
                        .flatten(),
                    max_tmds_mhz: edids
                        .agreed(|_, e| {
                            e.hdmi_forum()
                                .map(|f| u32::from(f.max_tmds_mhz))
                                .filter(|v| *v > 0)
                                .or_else(|| e.hdmi().and_then(|h| h.max_tmds_mhz).map(u32::from))
                        })
                        .flatten(),
                    max_frl_gbps: edids
                        .agreed(|_, e| e.hdmi_forum().and_then(|f| f.max_frl_gbps()))
                        .flatten(),
                    audio_latency_ms: edids
                        .agreed(|_, e| lat(e.hdmi().and_then(|h| h.audio_latency_ms.as_ref())))
                        .flatten(),
                    video_latency_ms: edids
                        .agreed(|_, e| lat(e.hdmi().and_then(|h| h.video_latency_ms.as_ref())))
                        .flatten(),
                    supports_ai: edids
                        .agreed(|_, e| e.hdmi().map(|h| h.supports_ai))
                        .flatten(),
                },
                p,
            )
        });

        // CEC. Two displays of one model usually share a physical address, so it can't pick the bus.
        let phys = link
            .as_ref()
            .and_then(|l| l.known())
            .and_then(|l| l.physical_address);
        let (cec, downstream) = match &ambiguous {
            Some(why) if self.res.cec.is_some() => (
                Some(Value::unknown(UnknownReason::NotExposed, Some(why.clone()))),
                Value::unknown(UnknownReason::NotExposed, Some(why.clone())),
            ),
            _ => self.cec_for(phys),
        };

        // Quirks: the sink itself and whatever CEC found behind it.
        let mut quirks: Vec<AppliedQuirk> = vec![];
        if let Some(q) = &self.res.quirks {
            let mut keys = vec![SinkKey {
                manufacturer: pnp.as_deref(),
                product_code: Some(product),
                model_names: model.iter().map(String::as_str).collect(),
                cec_vendor: None,
            }];
            if let Some(Value::Known { value: bus, .. }) = &cec {
                for d in &bus.devices {
                    keys.push(SinkKey {
                        manufacturer: None,
                        product_code: None,
                        model_names: d.osd_name.iter().map(String::as_str).collect(),
                        cec_vendor: d.vendor_id.as_deref(),
                    });
                }
            }
            for k in keys {
                for a in q.matching(&k) {
                    if !quirks.iter().any(|x| x.id == a.id) {
                        quirks.push(a);
                    }
                }
            }
        }

        // The sink layer: what the sink accepts, with quirk corrections.
        let mut accepted = sads.clone();
        for q in &quirks {
            for e in &q.effects {
                match e {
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
        let quirked = quirks.iter().any(|q| {
            q.effects.iter().any(|e| {
                matches!(
                    e,
                    QuirkEffect::AddCodec { .. } | QuirkEffect::RemoveCodec { .. }
                )
            })
        });
        let caps_value = |v| {
            if quirked {
                Value::inferred(
                    v,
                    prov(
                        layer,
                        Source::Quirk {
                            id: quirks
                                .iter()
                                .map(|q| q.id.as_str())
                                .collect::<Vec<_>>()
                                .join(","),
                        },
                        self.now,
                    ),
                )
            } else {
                Value::measured(v, sads_src.clone())
            }
        };
        let lpcm: Vec<&CodecCapability> =
            accepted.iter().filter(|c| c.codec == Codec::Lpcm).collect();
        let mut caps = CapabilitySet::default();
        if self.field(FieldGroup::Passthrough) {
            caps.passthrough = Some(caps_value(
                accepted
                    .iter()
                    .filter(|c| c.codec != Codec::Lpcm)
                    .cloned()
                    .collect(),
            ));
        }
        if self.field(FieldGroup::Channels)
            && let Some(max) = lpcm.iter().filter_map(|c| c.max_channels).max()
        {
            caps.channels = Some(Value::measured(
                Range {
                    min: 2,
                    max: u32::from(max),
                },
                sads_src.clone(),
            ));
        }
        if self.field(FieldGroup::Rates) && !lpcm.is_empty() {
            let mut r: Vec<u32> = lpcm.iter().flat_map(|c| c.rates_hz.clone()).collect();
            r.sort_unstable();
            r.dedup();
            caps.rates = Some(Value::measured(
                RateSet::Discrete { rates_hz: r },
                sads_src.clone(),
            ));
        }

        let record = SinkRecord {
            identity,
            audio_descriptors: Value::measured(sads, sads_src.clone()),
            // 0: the sink states none. 0xffff in the kernel's text is its stand-in for "none".
            speaker_allocation: match spk_mask.filter(|m| *m != 0 && *m != 0xffff) {
                Some(m) => Value::measured(speakers(m), sads_src.clone()),
                None => Value::unknown(
                    UnknownReason::NotExposed,
                    Some("the sink states no speaker allocation".into()),
                ),
            },
            sync_delay_ms: match sync {
                Some(v) => Value::measured(v, p_eld.clone()),
                None => Value::unknown(
                    UnknownReason::NotExposed,
                    Some("the sink states no audio sync delay".into()),
                ),
            },
            downstream,
            link: link.or_else(|| {
                Some(Value::measured(
                    HdmiLink {
                        connection: Some(conn.clone()),
                        ..HdmiLink::default()
                    },
                    p_eld.clone(),
                ))
            }),
            cec,
            quirks,
        };
        let correlation = edids.only().map(|c| CorrelationKey {
            id: CorrelationId::DrmConnector {
                name: c.name.clone(),
            },
            confidence: Confidence::Inferred,
        });
        SinkView {
            record: Some(record),
            layer: LayerCapabilities {
                layer,
                availability: Availability::Read,
                caps,
                detail: None,
            },
            correlation,
            presence,
        }
    }

    /// The CEC bus whose adapter sits at `phys`, and the devices behind the sink.
    fn cec_for(&self, phys: Option<u16>) -> (Option<Value<CecBus>>, Value<Vec<SinkIdentity>>) {
        let not_requested = || {
            Value::unknown(
                UnknownReason::NotRequested,
                Some("devices behind the sink are read over CEC, which the application did not request".into()),
            )
        };
        let Some(outcome) = &self.res.cec else {
            return (None, not_requested());
        };
        let (dump, live) = match outcome {
            Outcome::Read { value, live } => (value, *live),
            Outcome::Unknown { reason, detail } => {
                return (
                    Some(Value::unknown(*reason, Some(detail.clone()))),
                    Value::unknown(*reason, Some(detail.clone())),
                );
            }
        };
        let adapter = dump
            .adapters
            .iter()
            .find(|a| a.skipped.is_none() && phys.is_some() && a.physical_address == phys)
            .or_else(|| {
                let ok: Vec<_> = dump
                    .adapters
                    .iter()
                    .filter(|a| a.skipped.is_none())
                    .collect();
                (ok.len() == 1).then(|| ok[0])
            });
        let Some(a) = adapter else {
            let why = dump
                .adapters
                .iter()
                .find_map(|a| a.skipped.clone())
                .unwrap_or_else(|| "no CEC adapter on this connector".into());
            // A node that exists but can't be opened is a permission matter (a strict snap has
            // no interface for /dev/cec*; Flatpak needs --device=all).
            let reason = if why.contains("os error 1)") || why.contains("os error 13)") {
                UnknownReason::NotGranted
            } else {
                UnknownReason::NotExposed
            };
            return (
                Some(Value::unknown(reason, Some(why.clone()))),
                Value::unknown(reason, Some(why)),
            );
        };
        let src = if live {
            Source::api("linux-cec", format!("/dev/{}", a.node))
        } else {
            Source::command(crate::cec::CAPTURE_NAME)
        };
        let p = prov(LayerKind::SinkChain, src, self.now);
        let bus = CecBus {
            adapter: a.driver.clone(),
            physical_address: a.physical_address,
            own_logical_addresses: a.logical_addresses.clone(),
            devices: a.devices.clone(),
        };
        // Behind a TV: audio systems (ARC/eARC receivers, soundbars).
        let downstream: Vec<SinkIdentity> = a
            .devices
            .iter()
            .filter(|d| d.device_type == "audio_system")
            .map(|d| SinkIdentity {
                manufacturer_id: Value::unknown(
                    UnknownReason::NotExposed,
                    Some("CEC carries a vendor OUI, not a PNP id".into()),
                ),
                manufacturer_name: match &d.vendor {
                    Some(v) => Value::inferred(
                        v.clone(),
                        prov(
                            LayerKind::SinkChain,
                            Source::Table {
                                name: "cec-vendor".into(),
                            },
                            self.now,
                        ),
                    ),
                    None => Value::unknown(UnknownReason::NotExposed, d.vendor_id.clone()),
                },
                product_code: Value::unknown(UnknownReason::NotExposed, None),
                model_name: match &d.osd_name {
                    Some(n) => Value::measured(n.clone(), p.clone()),
                    None => Value::unknown(UnknownReason::NotExposed, None),
                },
                serial: None,
                sink_key: Value::inferred(
                    format!(
                        "cec-{}-{}",
                        d.vendor_id.as_deref().unwrap_or("unknown"),
                        d.osd_name.as_deref().unwrap_or("unnamed").replace(' ', "_")
                    ),
                    prov(
                        LayerKind::SinkChain,
                        Source::derived("CEC vendor and OSD name"),
                        self.now,
                    ),
                ),
            })
            .collect();
        (
            Some(Value::measured(bus, p.clone())),
            Value::measured(downstream, p),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaker_mask() {
        assert_eq!(
            speakers(0x0b),
            vec![
                Speaker::Fl,
                Speaker::Fr,
                Speaker::Lfe,
                Speaker::Rl,
                Speaker::Rr
            ]
        );
    }

    /// A connector whose EDID has this serial number and, if given, serial text.
    fn connector(name: &str, number: u32, text: Option<&str>) -> DrmConnector {
        let mut e = vec![0u8; 128];
        e[..8].copy_from_slice(&[0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0]);
        e[8..12].copy_from_slice(&[0x20, 0xa3, 0x30, 0xa0]);
        e[12..16].copy_from_slice(&number.to_le_bytes());
        e[18..20].copy_from_slice(&[1, 4]);
        if let Some(t) = text {
            e[54..72].copy_from_slice(b"\0\0\0\xff\0\n            ");
            e[59..59 + t.len()].copy_from_slice(t.as_bytes());
            e[59 + t.len()] = b'\n';
        }
        e[127] = e.iter().fold(0u8, |a, b| a.wrapping_sub(*b));
        DrmConnector {
            name: name.into(),
            status: Some("connected".into()),
            edid: e,
            bus_path: None,
        }
    }

    fn candidates(cs: &[DrmConnector]) -> SinkEdids<'_> {
        SinkEdids::new(
            cs.iter()
                .map(|c| (c, parse_edid(&c.edid).expect("a valid EDID")))
                .collect(),
        )
    }

    #[test]
    fn only_a_real_serial_proves_one_display_on_two_connectors() {
        let two = |number: u32, text: Option<&str>| {
            [
                connector("card0-DP-1", number, text),
                connector("card0-DP-2", number, text),
            ]
        };
        // A tiled display: the same real serial on both connectors.
        for tiled in [two(1234, None), two(0x0101_0101, Some("ABC123"))] {
            let e = candidates(&tiled);
            assert_eq!(e.only().map(|c| c.name.as_str()), Some("card0-DP-1"));
            assert_eq!(e.ambiguous(), None);
        }
        // The filler number, or no serial at all: two units look just like this.
        for unproven in [two(0x0101_0101, None), two(0, None)] {
            let e = candidates(&unproven);
            assert!(e.only().is_none());
            assert!(e.ambiguous().is_some());
        }
        // One display is never ambiguous, whatever its serial.
        assert!(candidates(&two(0x0101_0101, None)[..1]).only().is_some());
    }

    #[test]
    fn serial_from_edid() {
        let mut e = vec![0u8; 128];
        e[12..16].copy_from_slice(&1234u32.to_le_bytes());
        assert_eq!(edid_serial(&e).as_deref(), Some("1234"));
        e[12..16].fill(0);
        assert_eq!(edid_serial(&e), None);
    }

    #[test]
    fn jack_names_give_the_pcm() {
        assert_eq!(super::jack_pcm("HDMI/DP,pcm=3 Jack"), Some(3));
        assert_eq!(super::jack_pcm("HDMI/DP,pcm=10 Jack"), Some(10));
        assert_eq!(super::jack_pcm("HDMI Jack"), None);
        assert_eq!(super::jack_pcm("HDMI/DP,pcm=3 Phantom"), None);
    }
}
