// SPDX-License-Identifier: LGPL-2.1-or-later
//! Phase 6: sink records, correlation, CEC (opt-in) and quirk data, on a hand-written fixture
//! modelled on the production rig (PC -> Hisense TV -> Denon AVR-S660H on eARC).

use std::path::Path;

use audiocaps_backends::{ProbeOptions, SystemRoot, probe_with};
use audiocaps_model::{
    Codec, CodecFlag, CorrelationId, LayerKind, ProbeScope, QuirkEffect, Snapshot, UnknownReason,
    Value,
};

fn snap(opts: ProbeOptions) -> Snapshot {
    let dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/synthetic-hdmi-earc-cec");
    probe_with(
        &SystemRoot::fixture(dir).unwrap(),
        &ProbeScope::everything(),
        &opts,
    )
}

#[test]
fn tv_identified_and_correlated() {
    let s = snap(ProbeOptions::unbounded());
    let e = s
        .endpoints
        .iter()
        .find(|e| e.id.0 == "alsa:card0/pcm3p")
        .unwrap();
    let sink = e.sink.as_ref().expect("sink record");
    assert_eq!(
        sink.identity.manufacturer_id.known().map(String::as_str),
        Some("HEC")
    );
    assert_eq!(
        sink.identity.manufacturer_name.known().map(String::as_str),
        Some("Hisense")
    );
    assert_eq!(sink.identity.product_code.known(), Some(&0xa030));
    assert_eq!(
        sink.identity.model_name.known().map(String::as_str),
        Some("HISENSE")
    );
    assert_eq!(
        sink.identity.sink_key.known().map(String::as_str),
        Some("HEC-a030")
    );
    // Raw ELD SADs from the ALSA control.
    let sads = sink.audio_descriptors.known().unwrap();
    assert_eq!(sads.len(), 5);
    assert!(
        !sads.iter().any(|c| c.codec == Codec::TrueHd),
        "the TV forwards no TrueHD"
    );
    let link = sink.link.as_ref().unwrap().known().unwrap();
    assert_eq!(link.physical_address, Some(0x2000));
    assert!(e.correlation.iter().any(|k| k.id
        == CorrelationId::DrmConnector {
            name: "card0-HDMI-A-1".into()
        }));
    // Without the opt-in, nothing behind the TV is claimed.
    assert!(matches!(
        sink.downstream,
        Value::Unknown {
            reason: UnknownReason::NotRequested,
            ..
        }
    ));
    assert!(sink.cec.is_none());
    let layer = e
        .layers
        .iter()
        .find(|l| l.layer == LayerKind::SinkChain)
        .unwrap();
    let pt = layer.caps.passthrough.as_ref().unwrap().known().unwrap();
    assert!(pt.iter().any(|c| c.codec == Codec::DtsHd));
    assert_eq!(
        layer.caps.channels.as_ref().unwrap().known().unwrap().max,
        8
    );
}

#[test]
fn receiver_behind_the_tv_matches_its_spec_sheet() {
    let s = snap(ProbeOptions::unbounded().with_cec());
    let e = s
        .endpoints
        .iter()
        .find(|e| e.id.0 == "alsa:card0/pcm3p")
        .unwrap();
    let sink = e.sink.as_ref().unwrap();
    let down = sink.downstream.known().expect("downstream over CEC");
    assert_eq!(down.len(), 1);
    assert_eq!(
        down[0].model_name.known().map(String::as_str),
        Some("AVR-S660H")
    );
    assert_eq!(
        down[0].manufacturer_name.known().map(String::as_str),
        Some("Denon")
    );
    let bus = sink.cec.as_ref().unwrap().known().unwrap();
    let avr = bus.devices.iter().find(|d| d.logical_address == 5).unwrap();
    // Spec sheet: DD, DD+, TrueHD, DTS, DTS 96/24, DTS-HD MA/HR; PCM 2-8 ch, 32-192 kHz,
    // 16/20/24-bit; no Atmos, no DTS:X.
    let get = |c: Codec| {
        avr.audio_descriptors
            .iter()
            .find(|x| x.codec == c)
            .unwrap_or_else(|| panic!("{c:?}"))
    };
    for c in [
        Codec::Ac3,
        Codec::Eac3,
        Codec::TrueHd,
        Codec::Dts,
        Codec::DtsHd,
    ] {
        get(c);
    }
    assert!(get(Codec::Dts).rates_hz.contains(&96000));
    let pcm = get(Codec::Lpcm);
    assert_eq!(pcm.max_channels, Some(8));
    assert_eq!(
        (pcm.rates_hz.first(), pcm.rates_hz.last()),
        (Some(&32000), Some(&192000))
    );
    assert_eq!(pcm.bit_depths, vec![16, 20, 24]);
    assert!(
        avr.audio_descriptors
            .iter()
            .all(|c| !c.flags.contains(&CodecFlag::Atmos) && !c.flags.contains(&CodecFlag::DtsX))
    );
    // Quirk data adds what no EDID or CEC field carries.
    let q = sink
        .quirks
        .iter()
        .find(|q| q.id == "denon-avr-s660h")
        .expect("Denon quirk");
    assert_eq!(q.origin, "bundled");
    assert!(q.effects.contains(&QuirkEffect::Feature {
        name: "dolby_pro_logic_ii".into()
    }));
    assert!(
        q.effects
            .contains(&QuirkEffect::ProcessingChannels { max: 6 })
    );
}

#[test]
fn app_quirk_dir_overrides_bundled() {
    let dir = std::env::temp_dir().join(format!("audiocaps-quirks-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("app.json"),
        r#"{"format":1,"entries":[{"id":"denon-avr-s660h","description":"app override",
           "match":{"cec_vendor":"0005cd","model_names":["AVR-S660H"]},"effects":[]}]}"#,
    )
    .unwrap();
    let s = snap(ProbeOptions::unbounded().with_cec().with_quirk_dir(&dir));
    std::fs::remove_dir_all(&dir).ok();
    let sink = s.endpoints.iter().find_map(|e| e.sink.as_ref()).unwrap();
    let q = &sink.quirks[0];
    assert_eq!(q.description, "app override");
    assert!(q.origin.ends_with("app.json"));
}

/// Gate 6.5 on the production rig capture (HTPC, PC -> Hisense TV -> Denon AVR-S660H on eARC).
#[test]
fn production_rig_identified() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/htpc");
    let s = probe_with(
        &SystemRoot::fixture(dir).unwrap(),
        &ProbeScope::everything(),
        &ProbeOptions::unbounded().with_cec(),
    );
    let e = s
        .endpoints
        .iter()
        .find(|e| e.sink.is_some())
        .expect("an HDMI sink");
    assert_eq!(e.id.0, "alsa:card1/pcm9p");
    let sink = e.sink.as_ref().unwrap();
    // The TV: identified from the ELD control (bound to PCM 9) and its EDID on the same GPU.
    assert_eq!(
        sink.identity.manufacturer_name.known().map(String::as_str),
        Some("Hisense")
    );
    assert_eq!(sink.identity.product_code.known(), Some(&0xa030));
    assert!(matches!(
        &sink.audio_descriptors,
        Value::Known { provenance, .. } if matches!(&provenance.source, audiocaps_model::Source::Command { name } if name == "alsa")
    ));
    assert!(e.correlation.iter().any(
        |k| matches!(&k.id, CorrelationId::DrmConnector { name } if name == "card1-HDMI-A-2")
    ));
    assert!(
        e.correlation
            .iter()
            .any(|k| matches!(&k.id, CorrelationId::PipewireNode { .. }))
    );
    // No CEC adapter on this GPU: what sits behind the TV is unknown, not absent.
    assert!(matches!(
        sink.downstream,
        Value::Unknown {
            reason: UnknownReason::NotExposed,
            ..
        }
    ));
    // What the TV forwards over eARC vs the receiver's spec sheet: everything but TrueHD.
    let sads = sink.audio_descriptors.known().unwrap();
    let has = |c: Codec| sads.iter().any(|x| x.codec == c);
    for c in [
        Codec::Ac3,
        Codec::Eac3,
        Codec::Dts,
        Codec::DtsHd,
        Codec::Lpcm,
    ] {
        assert!(has(c.clone()), "{c:?}");
    }
    assert!(!has(Codec::TrueHd), "the TV does not forward TrueHD");
    let pcm = sads.iter().find(|c| c.codec == Codec::Lpcm).unwrap();
    assert_eq!(pcm.max_channels, Some(8));
    assert_eq!(pcm.bit_depths, vec![16, 20, 24]);
    assert!(
        sads.iter()
            .find(|c| c.codec == Codec::Dts)
            .unwrap()
            .rates_hz
            .contains(&96000)
    );
    assert!(sads.iter().all(|c| !c.flags.contains(&CodecFlag::Atmos)));
}

/// The eARC fixture copied to a temporary folder with the ELD control zeroed (a receiver in
/// standby) and the HDMI/DP jack control set to `jack`.
fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let t = to.join(e.file_name());
        let ft = e.file_type().unwrap();
        if ft.is_symlink() {
            let target = std::fs::read_link(e.path()).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, t).unwrap();
            #[cfg(windows)]
            if e.path().is_dir() {
                std::os::windows::fs::symlink_dir(target, t).unwrap();
            } else {
                std::os::windows::fs::symlink_file(target, t).unwrap();
            }
        } else if ft.is_dir() {
            copy(&e.path(), &t);
        } else {
            std::fs::copy(e.path(), t).unwrap();
        }
    }
}

fn standby_fixture(jack: bool) -> std::path::PathBuf {
    let src =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/synthetic-hdmi-earc-cec");
    let dir = std::env::temp_dir().join(format!(
        "audiocaps-standby-{}-{jack}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    copy(&src, &dir);
    let file = dir.join("commands/alsa.json");
    let mut j: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    for c in j["cards"][0]["controls"].as_array_mut().unwrap() {
        match c["name"].as_str() {
            Some("ELD") => {
                let n = c["values"].as_array().unwrap().len();
                c["values"] = serde_json::json!(vec![0; n]);
            }
            Some("HDMI/DP,pcm=3 Jack") => c["values"] = serde_json::json!([u8::from(jack)]),
            _ => {}
        }
    }
    std::fs::write(&file, serde_json::to_string(&j).unwrap()).unwrap();
    dir
}

fn hdmi(s: &Snapshot) -> &audiocaps_model::Endpoint {
    s.endpoints
        .iter()
        .find(|e| e.id.0 == "alsa:card0/pcm3p")
        .unwrap()
}

#[test]
fn connected_sink_is_present_and_valid() {
    let s = snap(ProbeOptions::unbounded());
    let p = hdmi(&s).sink_presence.as_ref().expect("sink_presence");
    assert_eq!(p.present.known(), Some(&true));
    assert_eq!(p.eld_valid.known(), Some(&true));
    assert!(!p.standby() && p.last_sink.is_none());
}

#[test]
fn standby_receiver_is_present_without_a_valid_eld() {
    let dir = standby_fixture(true);
    let root = SystemRoot::fixture(&dir).unwrap();
    let s = probe_with(&root, &ProbeScope::everything(), &ProbeOptions::unbounded());
    let e = hdmi(&s);
    assert!(
        e.sink.is_none(),
        "no sink record without a valid ELD (as in 1.0)"
    );
    let p = e.sink_presence.as_ref().unwrap();
    assert!(p.standby());
    let layer = e
        .layers
        .iter()
        .find(|l| l.layer == LayerKind::SinkChain)
        .unwrap();
    let text = serde_json::to_string(&layer.availability).unwrap();
    assert!(text.contains("standby"), "{text}");
    // Probing over a snapshot that had the sink keeps its record as the last one read.
    let before = snap(ProbeOptions::unbounded());
    let after = audiocaps_backends::probe_after(
        &root,
        &ProbeScope::everything(),
        &ProbeOptions::unbounded(),
        &before,
    );
    let last = hdmi(&after)
        .sink_presence
        .as_ref()
        .and_then(|p| p.last_sink.as_deref())
        .expect("last_sink");
    assert_eq!(Some(last), hdmi(&before).sink.as_ref());
    // And once more: the last record is kept while the sink stays in standby.
    let again = audiocaps_backends::probe_after(
        &root,
        &ProbeScope::everything(),
        &ProbeOptions::unbounded(),
        &after,
    );
    assert!(
        hdmi(&again)
            .sink_presence
            .as_ref()
            .unwrap()
            .last_sink
            .is_some()
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn unplugged_sink_is_not_present() {
    let dir = standby_fixture(false);
    let root = SystemRoot::fixture(&dir).unwrap();
    let before = snap(ProbeOptions::unbounded());
    let s = audiocaps_backends::probe_after(
        &root,
        &ProbeScope::everything(),
        &ProbeOptions::unbounded(),
        &before,
    );
    let p = hdmi(&s).sink_presence.as_ref().unwrap();
    assert_eq!(p.present.known(), Some(&false));
    assert_eq!(p.eld_valid.known(), Some(&false));
    assert!(p.last_sink.is_none(), "an unplugged sink keeps no record");
    let _ = std::fs::remove_dir_all(dir);
}

/// The HDMI endpoint's first effective set that passes DTS-HD through, and its path.
fn dts_hd_path(s: &Snapshot) -> audiocaps_model::AccessPath {
    hdmi(s)
        .effective
        .iter()
        .find(|x| {
            x.caps
                .passthrough
                .as_ref()
                .and_then(|v| v.known())
                .is_some_and(|l| l.iter().any(|c| c.codec == Codec::DtsHd))
        })
        .expect("a path that passes DTS-HD through")
        .access_path
}

fn content(codec: Codec, channels: u8, rate_hz: u32) -> audiocaps_model::AppRequest {
    audiocaps_model::AppRequest {
        codec: Some(codec),
        channels: Some(channels),
        rate_hz: Some(rate_hz),
        bits: Some(24),
        ..Default::default()
    }
}

fn carried(codec: Codec, channels: u8, rate_hz: u32) -> audiocaps_model::AppRequest {
    audiocaps_model::AppRequest {
        codec: Some(codec),
        carrier: Some(audiocaps_model::Carrier {
            channels: Some(channels),
            rate_hz: Some(rate_hz),
        }),
        ..Default::default()
    }
}

#[test]
fn can_play_checks_the_passthrough_carrier_only_when_asked() {
    use audiocaps_model::RateSet;
    use audiocaps_rules::query::{Answer, can_play};
    let s = snap(ProbeOptions::unbounded());
    let path = dts_hd_path(&s);
    // The carrier's bounds: the path's set for IEC 61937 frames.
    let eff = audiocaps_rules::paths::carrier_set(hdmi(&s), path, &s);
    let max = u8::try_from(eff.caps.channels.as_ref().unwrap().known().unwrap().max).unwrap();
    let rate = match eff.caps.rates.as_ref().unwrap().known().unwrap() {
        RateSet::Discrete { rates_hz } => *rates_hz.iter().max().unwrap(),
        RateSet::Continuous { max_hz, .. } => *max_hz,
    };
    let id = hdmi(&s).id.clone();
    let ask = |req| can_play(&s, &id, path, &req);
    // A 1.0 call: the content's layout is ignored for a compressed codec, however wide.
    assert_eq!(ask(content(Codec::DtsHd, max + 1, 12_345)), Answer::Yes);
    // The carrier is checked only when given.
    assert_eq!(ask(carried(Codec::DtsHd, max, rate)), Answer::Yes);
    for a in [
        ask(carried(Codec::DtsHd, max + 1, rate)),
        ask(carried(Codec::DtsHd, 2, 12_345)),
    ] {
        match a {
            Answer::No(r) => assert!(r.contains("carrier"), "{r}"),
            other => panic!("{other:?}"),
        }
    }
    // A codec the path doesn't list is still no.
    assert!(matches!(
        ask(carried(Codec::TrueHd, 8, rate)),
        Answer::No(_)
    ));
    // LPCM answers and reasons are unchanged.
    match ask(content(Codec::Lpcm, max + 1, rate)) {
        Answer::No(r) => assert!(!r.contains("carrier"), "{r}"),
        other => panic!("{other:?}"),
    }
}

/// The review case: on a 2-channel 48 kHz path (S/PDIF-like: the ALSA device carries 2 channels at
/// 44.1 and 48 kHz) that lists AC-3 and E-AC-3, 1.0-style calls with the content's 5.1 and 7.1
/// layouts still answer yes; E-AC-3 with its 2 x 192 kHz carrier answers no, and AC-3 with its
/// 2 x 48 kHz carrier yes.
#[test]
fn can_play_on_a_two_channel_path_keeps_1_0_answers() {
    use audiocaps_model::{CodecCapability, Range, RateSet, Value};
    use audiocaps_rules::query::{Answer, can_play};
    let mut s = snap(ProbeOptions::unbounded());
    let path = dts_hd_path(&s);
    let e = s
        .endpoints
        .iter_mut()
        .find(|e| e.id.0 == "alsa:card0/pcm3p")
        .unwrap();
    let id = e.id.clone();
    let eff = e
        .effective
        .iter_mut()
        .find(|x| x.access_path == path)
        .unwrap();
    let Some(Value::Known { provenance, .. }) = eff.caps.channels.clone() else {
        panic!("channels known")
    };
    let cap = |codec, max_channels| CodecCapability {
        codec,
        max_channels: Some(max_channels),
        rates_hz: vec![48_000],
        bit_depths: vec![],
        max_bitrate_kbps: None,
        flags: vec![],
    };
    eff.caps.channels = Some(Value::measured(
        Range { min: 2, max: 2 },
        provenance.clone(),
    ));
    eff.caps.rates = Some(Value::measured(
        RateSet::Discrete {
            rates_hz: vec![44_100, 48_000],
        },
        provenance.clone(),
    ));
    eff.caps.passthrough = Some(Value::measured(
        vec![cap(Codec::Ac3, 6), cap(Codec::Eac3, 8)],
        provenance.clone(),
    ));
    // The carrier is bounded by the layers: the 2-channel 48 kHz limit is the ALSA device's.
    let alsa = e
        .layers
        .iter_mut()
        .find(|l| l.layer == LayerKind::AlsaUserspace)
        .unwrap();
    alsa.caps.channels = Some(Value::measured(
        Range { min: 2, max: 2 },
        provenance.clone(),
    ));
    alsa.caps.rates = Some(Value::measured(
        RateSet::Discrete {
            rates_hz: vec![44_100, 48_000],
        },
        provenance,
    ));
    let ask = |req| can_play(&s, &id, path, &req);
    assert_eq!(ask(content(Codec::Ac3, 6, 48_000)), Answer::Yes);
    assert_eq!(ask(content(Codec::Eac3, 8, 48_000)), Answer::Yes);
    assert_eq!(ask(carried(Codec::Ac3, 2, 48_000)), Answer::Yes);
    match ask(carried(Codec::Eac3, 2, 192_000)) {
        Answer::No(r) => assert!(r.contains("192000 Hz carrier"), "{r}"),
        other => panic!("{other:?}"),
    }
}

/// The production rig capture (HDA HDMI codec) put in the shape the kernel gives a sink in
/// standby: the `HDMI/DP,pcm=9 Jack` control off and the ELD control empty, while the ELD text
/// still says `monitor_present 1` with `eld_valid 0`. With `stream` false the converter's
/// `Device:` line is gone too (no stream open), so the text is bound to the PCM by pin order.
fn hda_standby_fixture(stream: bool) -> std::path::PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/htpc");
    let dir = std::env::temp_dir().join(format!(
        "audiocaps-hda-standby-{}-{stream}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    copy(&src, &dir);
    let file = dir.join("commands/alsa.json");
    let mut j: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    for card in j["cards"].as_array_mut().unwrap() {
        for c in card["controls"].as_array_mut().unwrap() {
            match (c["name"].as_str(), c["device"].as_u64()) {
                (Some("ELD"), Some(9)) => {
                    let n = c["values"].as_array().unwrap().len();
                    c["values"] = serde_json::json!(vec![0; n]);
                }
                (Some("HDMI/DP,pcm=9 Jack"), _) => c["values"] = serde_json::json!([0]),
                _ => {}
            }
        }
    }
    std::fs::write(&file, serde_json::to_string(&j).unwrap()).unwrap();
    let card = dir.join("root/proc/asound/card1");
    let eld = card.join("eld#0.3");
    let text = std::fs::read_to_string(&eld).unwrap();
    assert!(text.contains("eld_valid\t\t1"));
    std::fs::write(&eld, text.replace("eld_valid\t\t1", "eld_valid\t\t0")).unwrap();
    if !stream {
        let codec = card.join("codec#0");
        let text = std::fs::read_to_string(&codec).unwrap();
        let text: String = text
            .lines()
            .filter(|l| !l.trim_start().starts_with("Device: name=\"HDMI 3\""))
            .map(|l| format!("{l}\n"))
            .collect();
        std::fs::write(&codec, text).unwrap();
    }
    dir
}

/// 1.1.1: the HDA HDMI codec turns the jack control off while a sink is in standby, but the ELD
/// text still says `monitor_present 1`. That reads as present (standby), not as unplugged, so
/// `last_sink` is kept.
#[test]
fn hda_standby_reads_present_from_the_eld_text() {
    let rig = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/htpc");
    let before = probe_with(
        &SystemRoot::fixture(&rig).unwrap(),
        &ProbeScope::everything(),
        &ProbeOptions::unbounded(),
    );
    let pcm9 = |s: &Snapshot| {
        s.endpoints
            .iter()
            .find(|e| e.id.0 == "alsa:card1/pcm9p")
            .cloned()
            .unwrap()
    };
    assert!(
        pcm9(&before).sink.is_some(),
        "the rig's sink is read while it's on"
    );
    for stream in [true, false] {
        let dir = hda_standby_fixture(stream);
        let root = SystemRoot::fixture(&dir).unwrap();
        let after = audiocaps_backends::probe_after(
            &root,
            &ProbeScope::everything(),
            &ProbeOptions::unbounded(),
            &before,
        );
        let e = pcm9(&after);
        let p = e.sink_presence.as_ref().expect("sink_presence");
        assert_eq!(p.present.known(), Some(&true), "stream={stream}");
        assert_eq!(p.eld_valid.known(), Some(&false), "stream={stream}");
        assert!(p.standby(), "stream={stream}");
        let src = serde_json::to_string(&p.present).unwrap();
        assert!(
            src.contains("eld#0.3"),
            "present comes from the ELD text: {src}"
        );
        assert_eq!(
            p.last_sink.as_deref(),
            pcm9(&before).sink.as_ref(),
            "stream={stream}"
        );
        // The other HDMI PCMs stay unplugged: their jacks are off and their texts say so.
        for id in ["alsa:card1/pcm3p", "alsa:card1/pcm7p", "alsa:card1/pcm8p"] {
            let e = after.endpoints.iter().find(|e| e.id.0 == id).unwrap();
            let p = e.sink_presence.as_ref().unwrap();
            assert_eq!(p.present.known(), Some(&false), "{id} stream={stream}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// 1.1.2: a TV whose LPCM block is 2 channels at 32/44.1/48 kHz but which lists E-AC-3 and TrueHD
/// up to 192 kHz. The kernel's HDMI constraint for the stream is the union over all of the sink's
/// audio blocks, so the IEC 61937 carriers (E-AC-3: 2 x 192 kHz; TrueHD: 8 x 192 kHz HBR) pass,
/// although LPCM stays at 2 channels and 48 kHz. 1.1.0 and 1.1.1 answered no from the LPCM block.
#[test]
fn can_play_checks_a_carrier_against_all_the_sinks_audio_blocks() {
    use audiocaps_model::{CodecCapability, Range, RateSet, Value};
    use audiocaps_rules::query::{Answer, can_play};
    let mut s = snap(ProbeOptions::unbounded());
    let path = dts_hd_path(&s);
    let block = |codec, max_channels, rates_hz: &[u32]| CodecCapability {
        codec,
        max_channels: Some(max_channels),
        rates_hz: rates_hz.to_vec(),
        bit_depths: vec![],
        max_bitrate_kbps: None,
        flags: vec![],
    };
    let tv = |s: &mut Snapshot, blocks: Vec<CodecCapability>| {
        let e = s
            .endpoints
            .iter_mut()
            .find(|e| e.id.0 == "alsa:card0/pcm3p")
            .unwrap();
        let sink = e
            .layers
            .iter_mut()
            .find(|l| l.layer == LayerKind::SinkChain)
            .unwrap();
        let Some(Value::Known { provenance, .. }) = sink.caps.channels.clone() else {
            panic!("sink channels known")
        };
        sink.caps.channels = Some(Value::measured(
            Range { min: 2, max: 2 },
            provenance.clone(),
        ));
        sink.caps.rates = Some(Value::measured(
            RateSet::Discrete {
                rates_hz: vec![32_000, 44_100, 48_000],
            },
            provenance.clone(),
        ));
        sink.caps.passthrough = Some(Value::measured(blocks, provenance));
        audiocaps_rules::paths::compute(s);
    };
    tv(
        &mut s,
        vec![
            block(Codec::Ac3, 6, &[32_000, 44_100, 48_000]),
            block(Codec::Eac3, 8, &[32_000, 44_100, 48_000]),
            block(Codec::TrueHd, 8, &[48_000, 96_000, 192_000]),
        ],
    );
    let id = hdmi(&s).id.clone();
    let ask = |s: &Snapshot, req| can_play(s, &id, path, &req);
    // The effective (LPCM) set is cut to the TV's LPCM block, as before.
    match ask(&s, content(Codec::Lpcm, 8, 48_000)) {
        Answer::No(r) => assert!(r.contains("8 channels"), "{r}"),
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        ask(&s, content(Codec::Lpcm, 2, 192_000)),
        Answer::No(_)
    ));
    // The carriers pass.
    assert_eq!(ask(&s, carried(Codec::Eac3, 2, 192_000)), Answer::Yes);
    assert_eq!(ask(&s, carried(Codec::TrueHd, 8, 192_000)), Answer::Yes);
    assert_eq!(ask(&s, carried(Codec::Ac3, 2, 48_000)), Answer::Yes);
    // Beyond every block the sink lists, a carrier is still no.
    match ask(&s, carried(Codec::TrueHd, 8, 384_000)) {
        Answer::No(r) => assert!(r.contains("384000 Hz carrier"), "{r}"),
        other => panic!("{other:?}"),
    }
    // A TV whose blocks all stop at 48 kHz takes no 192 kHz carrier, as the kernel refuses it.
    tv(
        &mut s,
        vec![
            block(Codec::Ac3, 6, &[32_000, 44_100, 48_000]),
            block(Codec::Eac3, 8, &[32_000, 44_100, 48_000]),
        ],
    );
    match ask(&s, carried(Codec::Eac3, 2, 192_000)) {
        Answer::No(r) => assert!(r.contains("192000 Hz carrier"), "{r}"),
        other => panic!("{other:?}"),
    }
}

/// Two displays of one model on one GPU: the ELD can't tell them apart, so neither endpoint may
/// claim one display's serial, connector or key (refinement C-05).
#[test]
fn two_displays_of_one_model_are_not_mixed_up() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/synthetic-hdmi-two-same-model");
    let s = probe_with(
        &SystemRoot::fixture(dir).unwrap(),
        &ProbeScope::everything(),
        &ProbeOptions::unbounded(),
    );
    for id in ["alsa:card0/pcm3p", "alsa:card0/pcm7p"] {
        let e = s.endpoints.iter().find(|e| e.id.0 == id).unwrap();
        let sink = e.sink.as_ref().expect("sink record");
        assert!(sink.identity.serial.is_none(), "{id}");
        assert_eq!(
            sink.identity.sink_key.known().map(String::as_str),
            Some("HEC-a030"),
            "{id}: the model-level key"
        );
        let why = serde_json::to_string(&sink.identity.sink_key).unwrap();
        assert!(
            why.contains("card0-HDMI-A-1, card0-HDMI-A-2"),
            "{id}: {why}"
        );
        let link = sink.link.as_ref().unwrap().known().unwrap();
        assert_eq!(link.connector, None, "{id}");
        // Both TVs state it, so it holds whichever one this is.
        assert_eq!(link.physical_address, Some(0x2000), "{id}");
        assert!(
            !e.correlation
                .iter()
                .any(|k| matches!(k.id, CorrelationId::DrmConnector { .. })),
            "{id}"
        );
        // What the model accepts is still known.
        assert_eq!(sink.audio_descriptors.known().unwrap().len(), 5, "{id}");
    }
}

/// The same two TVs with the filler serial `01 01 01 01` on both: still two displays, so no
/// connector is claimed. The key keeps the form DisplayCaps gives each of them.
#[test]
fn a_filler_serial_does_not_make_two_displays_one() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/synthetic-hdmi-two-same-model");
    let dir = std::env::temp_dir().join(format!("audiocaps-filler-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let copied = std::process::Command::new("cp")
        .arg("-a")
        .args([&src, &dir])
        .status()
        .unwrap();
    assert!(copied.success());
    for c in ["card0-HDMI-A-1", "card0-HDMI-A-2"] {
        let p = dir.join(format!("root/sys/class/drm/{c}/edid"));
        let mut e = std::fs::read(&p).unwrap();
        e[12..16].fill(1);
        e[127] = 0;
        e[127] = e[..128].iter().fold(0u8, |a, b| a.wrapping_sub(*b));
        std::fs::write(&p, e).unwrap();
    }
    let s = probe_with(
        &SystemRoot::fixture(&dir).unwrap(),
        &ProbeScope::everything(),
        &ProbeOptions::unbounded(),
    );
    let _ = std::fs::remove_dir_all(&dir);
    for id in ["alsa:card0/pcm3p", "alsa:card0/pcm7p"] {
        let e = s.endpoints.iter().find(|e| e.id.0 == id).unwrap();
        let sink = e.sink.as_ref().expect("sink record");
        let link = sink.link.as_ref().unwrap().known().unwrap();
        assert_eq!(link.connector, None, "{id}");
        assert!(
            !e.correlation
                .iter()
                .any(|k| matches!(k.id, CorrelationId::DrmConnector { .. })),
            "{id}"
        );
        let hash = audiocaps_model::redact::stable_hash("16843009");
        assert_eq!(
            sink.identity.sink_key.known(),
            Some(&format!("HEC-a030-{}", hash.trim_start_matches("sha256:"))),
            "{id}"
        );
    }
}
