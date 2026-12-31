// SPDX-License-Identifier: LGPL-2.1-or-later
//! IceCaps' shared EDID parity set (`tests/parity/icecaps-edid`, vendored at a pinned IceCaps commit, see
//! `tests/parity/README.md`): AudioCaps' answer for every vector must equal the expected one, or be a
//! line for `audiocaps` in `known-differences.tsv`. Adapted from IceCaps' `crates/icecaps-parity`.
//!
//! The sink key (`audiocaps_model::sink_key`) is checked where apps read it, in the snapshot: each
//! vector is replayed through the `synthetic-hdmi-earc-cec` fixture with its EDID replaced and the ELD's
//! manufacturer and product bytes set from the vector, as the kernel's `drm_edid_to_eld` copies them.
//! Unix only: the fixture's sysfs paths contain ':' and the Windows checkout leaves them out.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use audiocaps_backends::SystemRoot;
use audiocaps_model::ProbeScope;
use audiocaps_parse::edid::{Edid, EdidError, Latency, parse_edid};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const SCHEMA: &str = "icecaps-parity-edid-facts-v1";
const LIBRARY: &str = "audiocaps";
const EDID_REL: &str =
    "root/sys/devices/pci0000:00/0000:00:01.0/0000:01:00.0/drm/card0/card0-HDMI-A-1/edid";
const ENDPOINT: &str = "alsa:card0/pcm3p";

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn set_dir() -> PathBuf {
    repo().join("tests/parity/icecaps-edid")
}

fn read(p: &Path) -> Vec<u8> {
    std::fs::read(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            std::os::unix::fs::symlink(std::fs::read_link(&src)?, &dst)?;
        } else if kind.is_dir() {
            copy_tree(&src, &dst)?;
        } else {
            std::fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}

/// A folder of its own per replay: the tests run in parallel over the same vectors.
fn work_dir(name: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    std::env::temp_dir().join(format!(
        "audiocaps-parity-{}-{}-{name}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ))
}

/// The sink key AudioCaps' snapshot reports for an HDMI sink with this EDID.
fn sink_key(name: &str, raw: &[u8]) -> Option<String> {
    let work = work_dir(name);
    copy_tree(
        &repo().join("tests/fixtures/synthetic-hdmi-earc-cec"),
        &work,
    )
    .expect("copy fixture");
    std::fs::write(work.join(EDID_REL), raw).expect("write edid");
    let alsa = work.join("commands/alsa.json");
    let mut doc: Value = serde_json::from_slice(&read(&alsa)).expect("alsa.json");
    let eld = doc["cards"][0]["controls"]
        .as_array_mut()
        .and_then(|c| c.iter_mut().find(|c| c["name"] == "ELD"))
        .expect("the fixture has an ELD control");
    for i in 0..4 {
        eld["values"][16 + i] = Value::from(raw[8 + i]);
    }
    std::fs::write(&alsa, serde_json::to_vec(&doc).unwrap()).unwrap();
    let root = SystemRoot::fixture(&work).expect("fixture root");
    let snap =
        serde_json::to_value(audiocaps_backends::probe(&root, &ProbeScope::everything())).unwrap();
    let _ = std::fs::remove_dir_all(&work);
    let ep = snap["endpoints"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| e["id"] == ENDPOINT)
        .unwrap_or_else(|| panic!("{name}: the replay has no endpoint {ENDPOINT}"));
    let key = &ep["sink"]["identity"]["sink_key"];
    (key["state"] == "known")
        .then(|| key["value"].as_str().map(str::to_string))
        .flatten()
}

/// The sink key the Windows assembly reports for the same EDID, as the attached monitor's.
fn windows_sink_key(name: &str, raw: &[u8]) -> Option<String> {
    let work = work_dir(name);
    copy_tree(&repo().join("tests/fixtures/synthetic-win-hdmi-tv"), &work).expect("copy fixture");
    let file = work.join("commands/wasapi.json");
    let mut doc: Value = serde_json::from_slice(&read(&file)).expect("wasapi.json");
    let hex: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    doc["monitors"] = json!([{ "instance_id": "DISPLAY\\TST0000\\0", "edid_hex": hex }]);
    let sink = &mut doc["endpoints"][0]["sink"];
    sink["manufacturer_id"] = json!(u16::from_le_bytes([raw[8], raw[9]]));
    sink["product_id"] = json!(u16::from_le_bytes([raw[10], raw[11]]));
    std::fs::write(&file, serde_json::to_vec(&doc).unwrap()).unwrap();
    let root = SystemRoot::fixture(&work).expect("fixture root");
    let snap =
        serde_json::to_value(audiocaps_backends::probe(&root, &ProbeScope::everything())).unwrap();
    let _ = std::fs::remove_dir_all(&work);
    snap["endpoints"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|e| e["sink"]["identity"]["sink_key"]["value"].as_str())
        .map(str::to_string)
}

fn hex16(v: u16) -> String {
    format!("0x{v:04x}")
}

fn latency(l: Option<Latency>) -> Value {
    match l {
        None => Value::Null,
        Some(Latency::NotSupported) => json!("not_supported"),
        Some(Latency::Ms(ms)) => json!({ "ms": ms }),
    }
}

/// The facts document (schema `icecaps-parity-edid-facts-v1`) for AudioCaps' parse of a vector.
fn edid_facts(name: &str, raw: &[u8], e: &Edid, key: Option<String>) -> Value {
    // AudioCaps decodes CTA blocks and lists every other extension block's tag.
    let mut tags: Vec<String> = std::iter::repeat_n(0x02u8, e.cta.len())
        .chain(e.other_extensions.iter().copied())
        .map(|t| format!("0x{t:02x}"))
        .collect();
    tags.sort();
    let ctas: Vec<Value> = e
        .cta
        .iter()
        .map(|c| {
            json!({
                "block": c.block,
                "revision": c.revision,
                "checksum_ok": c.checksum_ok,
                "basic_audio": c.basic_audio,
                "truncated": c.truncated,
                "vendor_ouis": c.vendor_ouis.iter().map(|o| format!("0x{o:06x}")).collect::<Vec<_>>(),
                "extended_tags": c.extended_tags,
            })
        })
        .collect();
    let sads: Vec<Value> = e
        .sads()
        .map(|s| {
            json!({
                "raw": s.raw.iter().map(|b| format!("{b:02x}")).collect::<String>(),
                "format_code": s.format_code(),
                "channels": s.channels(),
                "rates_hz": s.rates_hz(),
                "lpcm_bit_depths": s.lpcm_bit_depths(),
                "max_bitrate_kbps": s.max_bitrate_kbps(),
            })
        })
        .collect();
    let hdmi = e.hdmi().map(|h| {
        json!({
            "physical_address": hex16(h.physical_address),
            "supports_ai": h.supports_ai,
            "max_tmds_mhz": h.max_tmds_mhz,
            "video_latency": latency(h.video_latency_ms),
            "audio_latency": latency(h.audio_latency_ms),
        })
    });
    let hf = e.hdmi_forum().map(|f| {
        json!({
            "version": f.version,
            "max_tmds_mhz": f.max_tmds_mhz,
            "scdc": f.scdc,
            "max_frl_rate": f.max_frl_rate,
        })
    });
    json!({
        "schema": SCHEMA,
        "vector": name,
        "result": "ok",
        "identity": {
            "edid_version": format!("{}.{}", e.version.0, e.version.1),
            "manufacturer_id": hex16(e.manufacturer_id),
            "manufacturer_pnp": e.manufacturer,
            "product_code": e.product_code,
            "week": e.week,
            "year": e.year,
            "name": e.name,
            "sink_key": key,
        },
        "structure": {
            "length": raw.len(),
            "extension_count": e.extension_count,
            "missing_extensions": e.missing_extensions,
            "base_checksum_ok": e.checksum_ok,
            "extension_tags": tags,
            "cta_blocks": ctas,
        },
        "audio": {
            "sads": sads,
            "speaker_allocation": e.speaker_allocation()
                .map(|s| s.iter().map(|b| format!("{b:02x}")).collect::<String>()),
        },
        "hdmi": hdmi,
        "hdmi_forum": hf,
    })
}

/// AudioCaps' facts for one vector.
fn facts(name: &str, raw: &[u8]) -> Value {
    let refused = |result: &str| json!({ "schema": SCHEMA, "vector": name, "result": result });
    match parse_edid(raw) {
        Ok(e) => edid_facts(name, raw, &e, sink_key(name, raw)),
        Err(EdidError::Empty) => refused("empty"),
        Err(EdidError::TooShort(_)) => refused("too_short"),
        Err(EdidError::BadHeader) => refused("bad_header"),
    }
}

/// Appends (path, expected, got) for every differing leaf.
fn diff(
    path: &str,
    expected: Option<&Value>,
    got: Option<&Value>,
    out: &mut Vec<(String, String, String)>,
) {
    match (expected, got) {
        (Some(Value::Object(e)), Some(Value::Object(g))) => {
            let mut keys: Vec<&String> = e.keys().chain(g.keys()).collect();
            keys.sort();
            keys.dedup();
            for k in keys {
                diff(&format!("{path}/{k}"), e.get(k), g.get(k), out);
            }
        }
        (Some(Value::Array(e)), Some(Value::Array(g))) if e.len() == g.len() => {
            for (i, (a, b)) in e.iter().zip(g).enumerate() {
                diff(&format!("{path}/{i}"), Some(a), Some(b), out);
            }
        }
        (e, g) if e != g => {
            let show = |v: Option<&Value>| v.map_or("(absent)".to_string(), Value::to_string);
            out.push((path.to_string(), show(e), show(g)));
        }
        _ => {}
    }
}

/// `known-differences.tsv` lines for this library: (vector, field) → bug.
fn known(dir: &Path) -> BTreeMap<(String, String), String> {
    let text = String::from_utf8(read(&dir.join("known-differences.tsv"))).expect("utf-8");
    let mut map = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        assert!(
            cols.len() >= 4 && !cols[3].trim().is_empty(),
            "known-differences.tsv line {}: want vector, library, field, bug[, note]",
            n + 1
        );
        if cols[1] == LIBRARY {
            map.insert(
                (cols[0].to_string(), cols[2].to_string()),
                cols[3].trim().to_string(),
            );
        }
    }
    map
}

fn manifest(dir: &Path) -> Value {
    let m: Value =
        serde_json::from_slice(&read(&dir.join("manifest.json"))).expect("manifest.json");
    assert_eq!(m["set"], "icecaps-parity-edid");
    // Versions 1 to 1.2 share the facts schema; 1.1 adds synthetic vectors (latency, malformed blocks) and
    // 1.2 the edges of the latency range.
    assert!(
        m["version"] == 1 || m["version"] == "1.1" || m["version"] == "1.2",
        "this runner reads set versions 1, 1.1 and 1.2, got {}",
        m["version"]
    );
    assert_eq!(m["schema"], SCHEMA);
    m
}

#[test]
fn vectors_match_the_manifest() {
    let dir = set_dir();
    let m = manifest(&dir);
    let vectors = m["vectors"].as_array().expect("vectors");
    assert!(vectors.len() >= 23, "set 1.2 has 23 vectors");
    for v in vectors {
        let name = v["name"].as_str().expect("name");
        let raw = read(&dir.join(v["edid"].as_str().expect("edid")));
        let sha: String = Sha256::digest(&raw)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(v["sha256"], sha, "{name}: SHA-256");
        assert_eq!(v["length"], raw.len(), "{name}: length");
        let expected: Value =
            serde_json::from_slice(&read(&dir.join(v["expected"].as_str().expect("expected"))))
                .unwrap();
        assert_eq!(expected["schema"], SCHEMA, "{name}");
        assert_eq!(expected["vector"], name, "{name}");
        assert_eq!(expected["result"], v["result"], "{name}: result");
    }
}

#[test]
fn every_vector_matches_or_is_a_listed_difference() {
    let dir = set_dir();
    let m = manifest(&dir);
    let mut known = known(&dir);
    let mut unexplained = vec![];
    for v in m["vectors"].as_array().expect("vectors") {
        let name = v["name"].as_str().expect("name");
        let raw = read(&dir.join(v["edid"].as_str().expect("edid")));
        let expected: Value =
            serde_json::from_slice(&read(&dir.join(v["expected"].as_str().expect("expected"))))
                .unwrap();
        let mut out = vec![];
        diff("", Some(&expected), Some(&facts(name, &raw)), &mut out);
        for (field, e, g) in out {
            if known.remove(&(name.to_string(), field.clone())).is_none() {
                unexplained.push(format!("{name} {field}: expected {e}, got {g}"));
            }
        }
    }
    assert!(
        unexplained.is_empty(),
        "differences not in known-differences.tsv:\n{}",
        unexplained.join("\n")
    );
    assert!(
        known.is_empty(),
        "fixed, remove from known-differences.tsv: {:?}",
        known.keys().collect::<Vec<_>>()
    );
}

/// Apps store settings under the sink key, so a TV must have the same one on both systems.
#[test]
fn windows_and_linux_give_every_vector_the_same_sink_key() {
    let dir = set_dir();
    let m = manifest(&dir);
    let mut checked = 0;
    let mut different = vec![];
    let mut check = |name: &str, raw: &[u8]| {
        let (linux, windows) = (sink_key(name, raw), windows_sink_key(name, raw));
        if linux != windows || linux.is_none() {
            different.push(format!("{name}: Linux {linux:?}, Windows {windows:?}"));
        }
        checked += 1;
        linux
    };
    for v in m["vectors"].as_array().expect("vectors") {
        let raw = read(&dir.join(v["edid"].as_str().expect("edid")));
        if parse_edid(&raw).is_ok() {
            check(v["name"].as_str().expect("name"), &raw);
        }
    }
    // The set's invalid manufacturer id is 0x0000, the same in both byte orders. This one isn't.
    let mut raw = read(&dir.join("edid/synthetic-invalid-pnp.bin"));
    (raw[8], raw[9]) = (0x00, 0x21);
    raw[127] = raw[..127].iter().fold(0u8, |s, b| s.wrapping_sub(*b));
    assert_eq!(
        check("invalid-pnp-asymmetric", &raw).as_deref(),
        Some("2100-a030")
    );
    assert!(checked > 15, "only {checked} vectors were compared");
    assert!(different.is_empty(), "{}", different.join("\n"));
}
