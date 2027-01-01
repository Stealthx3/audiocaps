// SPDX-License-Identifier: LGPL-2.1-or-later
//! Redaction of a WASAPI dump for `audiocaps capture` on Windows (PII Redaction Standard). Runs on
//! every OS, so the rules are tested on Linux too.
//!
//! - Monitor EDIDs: the serial number and serial descriptor are zeroed, as for Linux captures.
//! - Endpoint IDs: the per-install GUID becomes a fixed placeholder, the same one everywhere it
//!   appears (endpoints and defaults).
//! - PnP instance IDs (adapters and monitors): the instance part after the last `\` becomes a
//!   placeholder; it can hold a serial or a Bluetooth address. Hardware IDs (vendor, device,
//!   subsystem) are kept.
//! - Plug and Play container IDs: numbered (`redacted-container-1`). One stands for a physical unit,
//!   like a serial. The computer's own (the null container) is the same everywhere and stays.
//! - Sink port IDs: replaced by ordinals.
//! - Endpoint names: a name the user changed (not "<description> (<adapter>)") goes back to that
//!   form. On Bluetooth endpoints the adapter name is the device's name, often the owner's, so it is
//!   masked.

use std::collections::BTreeMap;

use super::dump::{WasapiDump, unit_container};

/// A numbered container in a capture starts with this.
pub(crate) const CONTAINER_PLACEHOLDER: &str = "redacted-container-";

/// The rules, for the capture manifest.
pub const RULES: [&str; 6] = [
    "Windows: monitor EDID serial numbers and serial descriptors zeroed",
    "Windows: endpoint GUIDs replaced with fixed placeholders",
    "Windows: PnP instance suffixes (after the last backslash) replaced with placeholders",
    "Windows: Plug and Play container IDs numbered per capture (redacted-container-N)",
    "Windows: sink port IDs replaced with ordinals",
    "Windows: renamed endpoint names restored to '<description> (<adapter>)'; Bluetooth device names masked",
];

/// Redacts `d` in place. Returns notes for the manifest (what was changed, never the values).
pub fn redact(d: &mut WasapiDump) -> Vec<String> {
    let mut notes = vec![];
    let mut guids: BTreeMap<String, String> = BTreeMap::new();
    let mut instances: BTreeMap<String, String> = BTreeMap::new();
    let mut ports: BTreeMap<String, String> = BTreeMap::new();
    let map_id = |id: &str, guids: &mut BTreeMap<String, String>| -> String {
        // `{0.0.0.00000000}.{GUID}`: keep the flow/prefix part, replace the GUID.
        match id.rsplit_once(".{") {
            Some((head, tail)) => {
                let guid = tail.trim_end_matches('}').to_string();
                let n = guids.len() + 1;
                let p = guids
                    .entry(guid)
                    .or_insert_with(|| format!("00000000-0000-4000-8000-{n:012}"))
                    .clone();
                format!("{head}.{{{p}}}")
            }
            None => "{redacted-endpoint}".into(),
        }
    };
    let map_instance = |id: &str, instances: &mut BTreeMap<String, String>| -> String {
        let (head, tail) = id.rsplit_once('\\').unwrap_or(("", id));
        let n = instances.len() + 1;
        let p = instances
            .entry(tail.to_ascii_uppercase())
            .or_insert_with(|| format!("REDACTED{n}"))
            .clone();
        if head.is_empty() {
            p
        } else {
            format!("{head}\\{p}")
        }
    };
    let mut containers: BTreeMap<String, String> = BTreeMap::new();
    let mut map_container = |id: &mut Option<String>| {
        if let Some(c) = unit_container(id.as_deref()) {
            let n = containers.len() + 1;
            let p = containers
                .entry(c.to_string())
                .or_insert_with(|| format!("{CONTAINER_PLACEHOLDER}{n}"))
                .clone();
            *id = Some(p);
        }
    };
    let mut renamed = 0;
    let mut bluetooth = 0;
    for e in &mut d.endpoints {
        e.id = map_id(&e.id, &mut guids);
        let bt = e
            .adapter
            .as_ref()
            .and_then(|a| a.enumerator.as_deref())
            .is_some_and(|x| x.to_ascii_uppercase().starts_with("BTH"));
        if let Some(a) = &mut e.adapter {
            a.instance_id = map_instance(&a.instance_id, &mut instances);
            map_container(&mut a.container_id);
        }
        map_container(&mut e.container_id);
        if bt {
            e.adapter_name = Some("Bluetooth device".into());
            e.friendly_name = e
                .device_desc
                .as_ref()
                .map(|desc| format!("{desc} (Bluetooth device)"));
            bluetooth += 1;
        } else if let (Some(desc), Some(adapter), Some(name)) =
            (&e.device_desc, &e.adapter_name, &e.friendly_name)
        {
            let default = format!("{desc} ({adapter})");
            if *name != default {
                e.friendly_name = Some(default);
                renamed += 1;
            }
        }
        if let Some(s) = &mut e.sink {
            let n = ports.len() + 1;
            s.port_id = ports
                .entry(s.port_id.clone())
                .or_insert_with(|| format!("{n:016X}"))
                .clone();
        }
    }
    for def in &mut d.defaults {
        def.id = map_id(&def.id, &mut guids);
    }
    let mut edids = 0;
    for m in &mut d.monitors {
        m.instance_id = map_instance(&m.instance_id, &mut instances);
        map_container(&mut m.container_id);
        if let Some(hex) = &m.edid_hex
            && let Some(mut raw) = unhex(hex)
        {
            audiocaps_parse::edid::redact_serials(&mut raw);
            m.edid_hex = Some(raw.iter().map(|b| format!("{b:02x}")).collect());
            edids += 1;
        }
    }
    notes.push(format!(
        "wasapi: {} endpoint GUIDs, {} instance IDs, {} container IDs and {} port IDs replaced; {edids} EDIDs' serials zeroed",
        guids.len(),
        instances.len(),
        containers.len(),
        ports.len()
    ));
    if renamed > 0 {
        notes.push(format!(
            "wasapi: {renamed} renamed endpoint names restored to the driver's"
        ));
    }
    if bluetooth > 0 {
        notes.push(format!("wasapi: {bluetooth} Bluetooth device names masked"));
    }
    notes
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wasapi::dump::{EndpointDump, PnpDevice};

    fn fixture() -> WasapiDump {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/synthetic-win-hdmi-tv/commands/wasapi.json"
        );
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn ids_are_replaced_consistently_and_serials_zeroed() {
        let mut d = fixture();
        // A real-looking EDID serial and IDs.
        let mut raw = unhex(d.monitors[0].edid_hex.as_ref().unwrap()).unwrap();
        raw[12..16].copy_from_slice(&0x0102_0304u32.to_le_bytes());
        d.monitors[0].edid_hex = Some(raw.iter().map(|b| format!("{b:02x}")).collect());
        d.monitors[0].instance_id = r"DISPLAY\HEC0000\5&1A2B3C4D&0&UID4352".into();
        let real = "{0.0.0.00000000}.{9F1C2D3E-1111-2222-3333-444455556666}";
        d.endpoints[0].id = real.into();
        d.defaults[0].id = real.into();
        d.endpoints[0].adapter.as_mut().unwrap().instance_id =
            r"HDAUDIO\FUNC_01&VEN_10DE&DEV_009A&SUBSYS_10DE0000&REV_1001\5&2F00B1&0&0001".into();
        let notes = redact(&mut d);
        let json = serde_json::to_string(&d).unwrap();
        for leak in ["9F1C2D3E", "1A2B3C4D", "UID4352", "2F00B1"] {
            assert!(!json.contains(leak), "{leak} left in the dump");
        }
        assert_eq!(
            d.endpoints[0].id, d.defaults[0].id,
            "the same placeholder everywhere"
        );
        assert!(
            d.endpoints[0]
                .id
                .starts_with("{0.0.0.00000000}.{00000000-0000-4000-8000-")
        );
        assert!(
            d.endpoints[0]
                .adapter
                .as_ref()
                .unwrap()
                .instance_id
                .starts_with(
                    r"HDAUDIO\FUNC_01&VEN_10DE&DEV_009A&SUBSYS_10DE0000&REV_1001\REDACTED"
                )
        );
        let raw = unhex(d.monitors[0].edid_hex.as_ref().unwrap()).unwrap();
        assert_eq!(&raw[12..16], &[0, 0, 0, 0], "EDID serial zeroed");
        // The EDID still parses and names the TV.
        let e = audiocaps_parse::edid::parse_edid(&raw).unwrap();
        assert_eq!(e.name.as_deref(), Some("HISENSE"));
        assert!(notes[0].contains("EDIDs' serials zeroed"));
    }

    #[test]
    fn containers_are_numbered_and_the_computers_own_stays() {
        use crate::wasapi::dump::NULL_CONTAINER;
        let mut d = fixture();
        let unit = "6f5c3a2e-1b4d-4c8e-9a7f-2d3e4f5a6b7c";
        d.endpoints[0].container_id = Some(unit.into());
        d.endpoints[0].adapter.as_mut().unwrap().container_id = Some(NULL_CONTAINER.into());
        d.monitors[0].container_id = Some(unit.into());
        d.endpoints[1].container_id = Some("0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d".into());
        redact(&mut d);
        assert_eq!(d.endpoints[0].container_id, d.monitors[0].container_id);
        assert_eq!(
            d.endpoints[0].container_id.as_deref(),
            Some("redacted-container-1")
        );
        assert_eq!(
            d.endpoints[1].container_id.as_deref(),
            Some("redacted-container-2")
        );
        let adapter = d.endpoints[0].adapter.as_ref().unwrap();
        assert_eq!(adapter.container_id.as_deref(), Some(NULL_CONTAINER));
    }

    #[test]
    fn renamed_and_bluetooth_names_are_not_kept() {
        let mut d = fixture();
        d.endpoints[0].friendly_name = Some("Alex's living room TV".into());
        let mut bt: EndpointDump = d.endpoints[1].clone();
        bt.id = "{0.0.0.00000000}.{AAAAAAAA-0000-0000-0000-000000000000}".into();
        bt.device_desc = Some("Headphones".into());
        bt.adapter_name = Some("Alex's AirPods".into());
        bt.friendly_name = Some("Headphones (Alex's AirPods)".into());
        bt.adapter = Some(PnpDevice {
            instance_id: r"BTHENUM\{0000110B-0000-1000-8000-00805F9B34FB}_LOCALMFG&004C\7&1&0&001122334455_C00000000".into(),
            enumerator: Some("BTHENUM".into()),
            ..PnpDevice::default()
        });
        d.endpoints.push(bt);
        let notes = redact(&mut d);
        let json = serde_json::to_string(&d).unwrap();
        assert!(!json.contains("Alex"), "{json}");
        assert!(
            !json.contains("001122334455"),
            "Bluetooth address in the instance ID"
        );
        assert_eq!(
            d.endpoints[0].friendly_name.as_deref(),
            Some("HISENSE (NVIDIA High Definition Audio)")
        );
        assert_eq!(
            d.endpoints[2].friendly_name.as_deref(),
            Some("Headphones (Bluetooth device)")
        );
        assert!(notes.iter().any(|n| n.contains("renamed")));
        assert!(notes.iter().any(|n| n.contains("Bluetooth")));
    }
}
