// SPDX-License-Identifier: LGPL-2.1-or-later
//! The Windows assembly (WS3 11.4), replayed from a fixture captured on Windows, on every OS.

use std::path::{Path, PathBuf};

use audiocaps_backends::{SystemRoot, probe};
use audiocaps_model::{
    AccessPath, Availability, Direction, EndpointClass, FieldGroup, LayerKind, ProbeScope, RateSet,
    SampleFormat, Sandbox, SoundServer, Transport, UnknownReason,
};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/win11-qemu-hda")
}

fn rates(v: &audiocaps_model::Value<RateSet>) -> Vec<u32> {
    match v.known() {
        Some(RateSet::Discrete { rates_hz }) => rates_hz.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_windows_fixture_replays_into_endpoints_and_layers() {
    let root = SystemRoot::fixture(fixture()).unwrap();
    let s = probe(&root, &ProbeScope::everything());
    assert_eq!(s.endpoints.len(), 2);
    let out = s
        .endpoints
        .iter()
        .find(|e| e.direction == Direction::Playback)
        .unwrap();
    assert!(out.id.0.starts_with("wasapi:{0.0.0.00000000}."));
    assert_eq!(out.class, EndpointClass::Hardware);
    assert_eq!(out.transport.known(), Some(&Transport::Analog));
    let layer = |k| out.layers.iter().find(|l| l.layer == k).unwrap();
    // Exclusive mode: QEMU's HDA codec takes 16-bit stereo at 16–96 kHz.
    let drv = layer(LayerKind::KernelDriver);
    assert_eq!(drv.availability, Availability::Read);
    assert_eq!(
        rates(drv.caps.rates.as_ref().unwrap()),
        [16000, 22050, 32000, 44100, 48000, 88200, 96000]
    );
    assert_eq!(
        drv.caps.sample_formats.as_ref().unwrap().known(),
        Some(&vec![SampleFormat::S16Le])
    );
    let ch = drv.caps.channels.as_ref().unwrap().known().unwrap();
    assert_eq!((ch.min, ch.max), (2, 2));
    assert_eq!(
        drv.caps.passthrough.as_ref().unwrap().known(),
        Some(&vec![])
    );
    // Shared mode: the engine runs at its mix rate.
    let eng = layer(LayerKind::SoundServer);
    assert_eq!(rates(eng.caps.rates.as_ref().unwrap()), [48000]);
    // No ALSA on Windows, and no sink chain on an analog output: unknown, with the reason.
    assert!(matches!(
        layer(LayerKind::AlsaUserspace).availability,
        Availability::Unknown {
            reason: UnknownReason::NotExposed,
            ..
        }
    ));
    assert!(matches!(
        layer(LayerKind::SinkChain).availability,
        Availability::Unknown {
            reason: UnknownReason::NotExposed,
            ..
        }
    ));
    assert_eq!(
        layer(LayerKind::HostHardware).availability,
        Availability::Read
    );
    // Both WASAPI paths, and nothing from Linux.
    let paths: Vec<_> = out.effective.iter().map(|e| e.access_path).collect();
    assert_eq!(
        paths,
        [AccessPath::WasapiShared, AccessPath::WasapiExclusive]
    );
    let excl = out
        .effective
        .iter()
        .find(|e| e.access_path == AccessPath::WasapiExclusive)
        .unwrap();
    assert_eq!(rates(excl.caps.rates.as_ref().unwrap()).len(), 7);
    let shared = out
        .effective
        .iter()
        .find(|e| e.access_path == AccessPath::WasapiShared)
        .unwrap();
    assert_eq!(rates(shared.caps.rates.as_ref().unwrap()), [48000]);
    assert_eq!(out.paths.len(), 2);
    for p in &out.paths {
        assert!(
            p.hops
                .iter()
                .all(|h| h.kind != audiocaps_model::HopKind::Alsa),
            "no ALSA hop on Windows: {:?}",
            p.access_path
        );
    }
    // The engine as a server, with its defaults; Windows in the environment.
    let eng = s
        .servers
        .iter()
        .find(|x| x.server == SoundServer::WindowsAudio)
        .unwrap();
    assert_eq!(
        eng.default_sink.as_ref().and_then(|v| v.known()),
        Some(&out.id.0)
    );
    let env = s.environment.as_ref().unwrap();
    let os = env.os.known().unwrap();
    assert_eq!(
        (os.id.as_str(), os.version_id.as_deref()),
        ("windows", Some("26200"))
    );
    assert_eq!(env.sandbox.known(), Some(&Sandbox::None));
}

#[test]
fn the_scope_limits_what_a_windows_fixture_reports() {
    let root = SystemRoot::fixture(fixture()).unwrap();
    let scope = ProbeScope::nothing()
        .with_class(EndpointClass::Hardware)
        .with_direction(Direction::Capture)
        .with_layer(LayerKind::KernelDriver)
        .with_field(FieldGroup::Rates);
    let s = probe(&root, &scope);
    assert_eq!(s.endpoints.len(), 1);
    let e = &s.endpoints[0];
    assert_eq!(e.direction, Direction::Capture);
    assert_eq!(e.layers.len(), 1);
    let caps = &e.layers[0].caps;
    assert!(caps.rates.is_some() && caps.sample_formats.is_none() && caps.channels.is_none());
    assert!(e.name.is_none() && e.correlation.is_empty());
    assert!(s.servers.is_empty() && s.environment.is_none());
}

#[test]
fn identity_keys_are_redacted_by_default() {
    let root = SystemRoot::fixture(fixture()).unwrap();
    let s = probe(&root, &ProbeScope::everything());
    let json = serde_json::to_string(&s).unwrap();
    // The PnP instance ID is hashed like a serial; the MMDevice ID stays (it's the endpoint's id).
    assert!(
        !json.contains("4&0000000&0&0001"),
        "instance ID in the clear"
    );
    assert!(json.contains("\"kind\":\"pnp_device\""));
}

fn hdmi_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/synthetic-win-hdmi-tv")
}

#[test]
fn an_hdmi_sink_is_read_from_the_monitor_edid_named_by_the_jack() {
    use audiocaps_model::{Codec, Confidence, CorrelationId};
    let root = SystemRoot::fixture(hdmi_fixture()).unwrap();
    let s = probe(&root, &ProbeScope::everything());
    let tv = s
        .endpoints
        .iter()
        .find(|e| e.id.0.ends_with("000000000011}"))
        .unwrap();
    assert_eq!(tv.transport.known(), Some(&Transport::HdmiDp));
    let sink = tv.sink.as_ref().expect("a sink record");
    assert_eq!(
        sink.identity.manufacturer_id.known().map(String::as_str),
        Some("HEC")
    );
    assert_eq!(sink.identity.product_code.known(), Some(&0xA030));
    assert_eq!(
        sink.identity.model_name.known().map(String::as_str),
        Some("HISENSE")
    );
    let codecs: Vec<Codec> = sink
        .audio_descriptors
        .known()
        .unwrap()
        .iter()
        .map(|c| c.codec.clone())
        .collect();
    assert_eq!(
        codecs,
        [
            Codec::Eac3,
            Codec::Ac3,
            Codec::Dts,
            Codec::DtsHd,
            Codec::Lpcm
        ]
    );
    // No CEC on Windows: devices behind the sink are unknown, with the reason.
    assert!(sink.downstream.known().is_none());
    assert_eq!(
        sink.link
            .as_ref()
            .unwrap()
            .known()
            .unwrap()
            .connection
            .as_deref(),
        Some("hdmi")
    );
    // Presence from the jack; ELD validity has no Windows source.
    let pres = tv.sink_presence.as_ref().unwrap();
    assert_eq!(pres.present.known(), Some(&true));
    assert!(pres.eld_valid.known().is_none());
    // The join is measured: the jack's sink information names exactly this EDID.
    let join = tv
        .correlation
        .iter()
        .filter(|k| matches!(k.id, CorrelationId::PnpDevice { .. }))
        .collect::<Vec<_>>();
    assert_eq!(join.len(), 2, "adapter and monitor");
    assert!(join.iter().all(|k| k.confidence == Confidence::Measured));
    // The endpoint and the TV's monitor share one container: one key. The adapter's is the computer's.
    let unit = tv
        .correlation
        .iter()
        .filter(|k| matches!(k.id, CorrelationId::PnpContainer { .. }))
        .count();
    assert_eq!(unit, 1);
    let layer = tv
        .layers
        .iter()
        .find(|l| l.layer == LayerKind::SinkChain)
        .unwrap();
    assert_eq!(layer.availability, Availability::Read);
    // Exclusive: the driver passes AC-3, DTS, E-AC-3 and DTS-HD; the sink has no TrueHD.
    let excl = tv
        .effective
        .iter()
        .find(|e| e.access_path == AccessPath::WasapiExclusive)
        .unwrap();
    let pt: Vec<Codec> = excl
        .caps
        .passthrough
        .as_ref()
        .unwrap()
        .known()
        .unwrap()
        .iter()
        .map(|c| c.codec.clone())
        .collect();
    assert!(
        pt.contains(&Codec::Eac3) && pt.contains(&Codec::DtsHd) && !pt.contains(&Codec::TrueHd),
        "{pt:?}"
    );
    let excl_rates = rates(excl.caps.rates.as_ref().unwrap());
    assert_eq!(
        excl_rates,
        [32000, 44100, 48000, 88200, 96000, 176400, 192000]
    );
}

#[test]
fn an_unplugged_hdmi_output_is_present_false_without_a_record() {
    let root = SystemRoot::fixture(hdmi_fixture()).unwrap();
    let s = probe(&root, &ProbeScope::everything());
    let dp = s
        .endpoints
        .iter()
        .find(|e| e.id.0.ends_with("000000000012}"))
        .unwrap();
    assert!(dp.sink.is_none());
    assert_eq!(
        dp.sink_presence.as_ref().unwrap().present.known(),
        Some(&false)
    );
    let layer = dp
        .layers
        .iter()
        .find(|l| l.layer == LayerKind::SinkChain)
        .unwrap();
    assert!(matches!(
        layer.availability,
        Availability::Unknown {
            reason: UnknownReason::NotExposed,
            ..
        }
    ));
    // Unplugged: the driver's formats aren't read.
    let drv = dp
        .layers
        .iter()
        .find(|l| l.layer == LayerKind::KernelDriver)
        .unwrap();
    assert!(matches!(drv.availability, Availability::Unknown { .. }));
}

#[test]
fn without_a_sink_field_no_record_is_built() {
    let root = SystemRoot::fixture(hdmi_fixture()).unwrap();
    let scope = ProbeScope::nothing()
        .with_class(EndpointClass::Hardware)
        .with_direction(Direction::Playback)
        .with_layer(LayerKind::SinkChain)
        .with_field(FieldGroup::Rates);
    let s = probe(&root, &scope);
    for e in &s.endpoints {
        assert!(e.sink.is_none() && e.sink_presence.is_none());
        let l = &e.layers[0];
        assert_eq!(l.layer, LayerKind::SinkChain);
        assert!(matches!(l.availability, Availability::Unknown { .. }));
    }
}
