// SPDX-License-Identifier: LGPL-2.1-or-later
//! Redaction of captured text and JSON before anything is written to disk.
//!
//! Rules (also recorded in each capture's manifest):
//! - MAC / Bluetooth addresses (`:`, `_` or `-` separated) → documentation addresses
//!   `00:00:5E:00:53:xx` (RFC 7042), numbered in order of first appearance within one capture
//! - IPv4 addresses other than loopback and 0.0.0.0 → `redacted-ipv4`; IPv6 with `::` → `redacted-ipv6`
//! - The host name and user name of the capturing machine → `redacted-host`, `redacted-user`
//! - JSON keys containing `serial` → `redacted-serial-N`, numbered in order of first appearance within
//!   one capture, so two captures can't be linked by it; machine and session ids (`machine-id`, `machine_id`, `session-id`, `session_id`) → `redacted`
//! - A USB device's serial inside a name (`alsa_card.usb-<maker>_<product>_<serial>-00`, and PipeWire's
//!   `device.serial`, which is that whole name) → the same `redacted-serial-N`; maker and product stay, and
//!   a device without a serial keeps its name. The capture reads the machine's USB serials first, only to
//!   find them ([`Redactor::learn_usb`])
//! - Bluetooth device names and aliases → `redacted-name`
//! - EDID serial number fields (see `audiocaps_parse::edid`)

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use regex::Regex;
use serde_json::Value as Json;

static MAC: LazyLock<Regex> = LazyLock::new(|| {
    // No \b: addresses often follow `_` (BlueZ `dev_AA_BB_…`), which is a word character.
    // Boundaries are checked by hand in `mac_spans`.
    // One kind of separator: in `Pad_AA:BB:…` the `ad_` isn't part of the address.
    Regex::new(r"(?i)[0-9a-f]{2}(?:(?::[0-9a-f]{2}){5}|(?:_[0-9a-f]{2}){5}|(?:-[0-9a-f]{2}){5})")
        .expect("regex")
});
/// What follows `usb-` in a name made by udev: `<maker>_<product>[_<serial>]-<interface>`.
static USB_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^([^\s"'/,;]+?)-[0-9]{2}(?:$|[^0-9A-Za-z])"#).expect("regex"));
/// PipeWire's `device.serial` of a device with a serial, redacted: what stands before the serial.
static NAMED_SERIAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#""device\.serial":\s*"([^"]+_)redacted-serial-[0-9]+""#).expect("regex")
});
/// A key that holds a serial, and its value, in JSON text: a string, or what pw-dump writes without quotes
/// because it looks like a number (`20080411`, but also `0001234567`, which no JSON parser takes).
static SERIAL_FIELD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)"([a-z0-9_.-]*serial[a-z0-9_.-]*)"\s*:\s*("(?:[^"\\]|\\.)*"|[0-9][0-9a-z.+-]*)"#,
    )
    .expect("regex")
});
/// A USB port as names hold it: `0000:07:00.1`, `0_2.1.4_1.0`.
static PORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:[0-9a-f]{4}[:_][0-9a-f]{2}[:_][0-9a-f]{2}\.[0-7]|[0-9]+[:_][0-9.]+[:_])")
        .expect("regex")
});
/// A PCI address: what a USB root hub gives as its serial.
static PCI: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^[0-9a-f]{4}:[0-9a-f]{2}:[0-9a-f]{2}\.[0-7]$").expect("regex")
});
static IPV4: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:25[0-5]|2[0-4]\d|1?\d?\d)(?:\.(?:25[0-5]|2[0-4]\d|1?\d?\d)){3}\b")
        .expect("regex")
});
static IPV6: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:[0-9a-f]{1,4}:){1,7}:(?:[0-9a-f]{1,4}(?::[0-9a-f]{1,4}){0,6})?\b|(?i)\b(?:[0-9a-f]{1,4}:){7}[0-9a-f]{1,4}\b")
        .expect("regex")
});

/// Byte spans of MAC-like addresses that are not part of a longer hex/colon run.
fn mac_spans(s: &str) -> Vec<(usize, usize)> {
    let b = s.as_bytes();
    let edge = |c: u8| c.is_ascii_hexdigit() || c == b':';
    let mut spans = vec![];
    let mut from = 0;
    while let Some(m) = MAC.find_at(s, from) {
        let before = m.start().checked_sub(1).map(|i| b[i]);
        let after = b.get(m.end()).copied();
        // In `Pad_AA_BB_…` the address starts one pair later than the first match.
        let later = before.is_some_and(|c| c.is_ascii_alphanumeric())
            && MAC
                .find_at(s, m.start() + 3)
                .is_some_and(|n| n.start() == m.start() + 3);
        if later || before.is_some_and(edge) || after.is_some_and(edge) {
            from = m.start() + 1;
        } else {
            spans.push((m.start(), m.end()));
            from = m.end();
        }
    }
    spans
}

/// A USB string as udev writes it into names: runs of spaces and everything but its safe characters
/// become `_`.
fn in_names(s: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join("_");
    s.chars()
        .map(|c| match c {
            c if c.is_alphanumeric() || "#+-.:=@_".contains(c) => c,
            _ => '_',
        })
        .collect()
}

/// The same name as WirePlumber writes it into node and device names, with fewer safe characters.
fn in_node_names(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            c if c.is_ascii_alphanumeric() || "-._".contains(c) => c,
            _ => '_',
        })
        .collect()
}

/// Replaces `what` by `with` where no letter or digit touches it.
fn replace_whole(s: &str, what: &str, with: &str) -> String {
    let touches = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    for (at, m) in s.match_indices(what) {
        if touches(s[..at].chars().next_back()) || touches(s[at + m.len()..].chars().next()) {
            continue;
        }
        out.push_str(&s[last..at]);
        out.push_str(with);
        last = at + m.len();
    }
    out.push_str(&s[last..]);
    out
}

/// Whether an unquoted value under a serial's key is one: not PipeWire's own counter, and 0 is none.
fn is_serial_number(key: &str, value: &str) -> bool {
    !key.eq_ignore_ascii_case("object.serial") && !value.chars().all(|c| c == '0' || c == '.')
}

/// Whether a serial can be nothing else, wherever it stands. Not a short one, one without a digit, one
/// character repeated, or one of digits only that could be any number (`20180512`); those are replaced
/// only at the serial's place in a name and under keys that hold serials.
fn distinctive(v: &str) -> bool {
    let first = v.chars().next();
    v.len() > 5
        && v.bytes().any(|b| b.is_ascii_digit())
        && (v.len() >= 12 || !v.bytes().all(|b| b.is_ascii_digit()))
        && !v.chars().all(|c| Some(c) == first || c == '0')
        && !PCI.is_match(v)
}

/// The USB devices of the machine, as names hold them.
#[derive(Debug, Clone, Default)]
struct UsbNames {
    /// (`<maker>_<product>_`, serial) of each device with a serial, in both spellings.
    serials: Vec<(String, String)>,
    /// `<maker>_<product>` of each device without one, in both spellings: these names stay.
    plain: Vec<String>,
    /// Serials replaced wherever they stand, the longest first.
    anywhere: Vec<String>,
}

/// Whether a MAC-like match is in the documentation range `00:00:5E:00:53:xx` (any separator).
fn is_doc_mac(m: &str) -> bool {
    m.len() == 17
        && m[..15]
            .replace(['_', '-'], ":")
            .eq_ignore_ascii_case("00:00:5e:00:53:")
}

/// Identity of the capturing machine, replaced wherever it appears.
#[derive(Debug, Clone, Default)]
pub struct Redactor {
    host: Option<Regex>,
    user: Option<Regex>,
    /// Leave documentation addresses alone (when re-redacting an already redacted fixture).
    keep_pseudo: bool,
    /// Addresses seen so far, in order: each gets the next documentation address. Numbering
    /// instead of hashing keeps one device stable within a capture without making it linkable
    /// across captures.
    seen: Arc<Mutex<HashMap<String, u8>>>,
    /// Serials seen so far, numbered the same way.
    serials: Arc<Mutex<HashMap<String, usize>>>,
    /// The machine's USB devices, read before the capture starts.
    usb: UsbNames,
    /// Whether `usb` was read: only then a USB name that isn't in it is a stranger's.
    usb_known: bool,
}

fn word(s: &str) -> Option<Regex> {
    let s = s.trim();
    (s.len() >= 2).then(|| Regex::new(&format!(r"\b{}\b", regex::escape(s))).expect("regex"))
}

/// The rules, one line each, for the manifest.
pub const RULES: &[&str] = &[
    "MAC and Bluetooth addresses replaced by documentation addresses (00:00:5E:00:53:xx), numbered per capture",
    "IPv4 (except loopback) and IPv6 addresses replaced",
    "host name and user name of the capturing machine replaced",
    "JSON values under keys containing 'serial' replaced by redacted-serial-N, numbered per capture; machine and session ids removed",
    "USB serials inside device names and PipeWire's device.serial replaced by the same redacted-serial-N; maker and product stay, and a device without a serial keeps its name",
    "Bluetooth device names and aliases replaced",
    "EDID numeric serial and serial descriptor cleared, checksum fixed",
    "DMI serials, product UUID and USB serial attributes are never stored; USB serials are read only to find them in names",
];

impl Redactor {
    /// A redactor for this host and user.
    pub fn new(host: Option<&str>, user: Option<&str>) -> Self {
        Self {
            host: host.and_then(word),
            user: user.and_then(word),
            ..Self::default()
        }
    }

    /// A redactor for fixtures that were already redacted: pseudo addresses stay as they are.
    pub fn for_redacted_fixture() -> Self {
        Self {
            keep_pseudo: true,
            ..Self::default()
        }
    }

    fn macs(&self, s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        let mut last = 0;
        for (a, z) in mac_spans(s) {
            let m = &s[a..z];
            out.push_str(&s[last..a]);
            if self.keep_pseudo && is_doc_mac(m) {
                out.push_str(m);
            } else {
                let sep = &m[2..3];
                let key = m.replace(['_', '-'], ":").to_ascii_lowercase();
                let n = {
                    let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
                    let next = seen.len() as u8; // wraps after 256 devices; never reached in practice
                    *seen.entry(key).or_insert(next)
                };
                out.push_str(&["00", "00", "5E", "00", "53", &format!("{n:02X}")].join(sep));
            }
            last = z;
        }
        out.push_str(&s[last..]);
        out
    }

    /// The placeholder for one serial: the same number for the same serial within one capture. A
    /// hash would be the same in every capture and link them.
    fn serial(&self, s: &str) -> String {
        if s.trim().is_empty() || s.contains("redacted-serial-") {
            return s.to_string();
        }
        let mut seen = self.serials.lock().unwrap_or_else(|e| e.into_inner());
        let next = seen.len() + 1;
        // Both spellings of a serial are one serial.
        let key = in_node_names(&in_names(s)).to_ascii_lowercase();
        let n = *seen.entry(key).or_insert(next);
        format!("redacted-serial-{n}")
    }

    /// Tells the redactor every USB device of this machine: maker, product and serial as sysfs gives them
    /// (the vendor and product ids where a string is missing, as udev does).
    pub fn learn_usb(&mut self, devices: &[(String, String, String)]) {
        self.usb_known = true;
        for (maker, product, serial) in devices {
            let name = format!("{}_{}", in_names(maker), in_names(product));
            let raw = serial.trim();
            // udev leaves a serial with odd characters out of the name.
            let named =
                !raw.is_empty() && raw.bytes().all(|b| (0x20..=0x7f).contains(&b) && b != b',');
            let spellings: [fn(&str) -> String; 2] = [|s| s.to_string(), in_node_names];
            for spell in spellings {
                if named {
                    let entry = (spell(&format!("{name}_")), spell(&in_names(raw)));
                    if !self.usb.serials.contains(&entry) {
                        self.usb.serials.push(entry);
                    }
                } else {
                    self.usb.plain.push(spell(&name));
                }
            }
            // An address has its own rule.
            if distinctive(raw) && mac_spans(raw) != [(0, raw.len())] {
                for form in [
                    raw.to_string(),
                    in_names(raw),
                    in_node_names(&in_names(raw)),
                ] {
                    if !self.usb.anywhere.contains(&form) {
                        self.usb.anywhere.push(form);
                    }
                }
            }
        }
        // The longest first: one name can be the start of another.
        self.usb
            .serials
            .sort_by_key(|(n, s)| std::cmp::Reverse(n.len() + s.len()));
        self.usb
            .anywhere
            .sort_by_key(|s| std::cmp::Reverse(s.len()));
    }

    /// The device a text starts with: its name there, and that name without its serial. The name must end
    /// there, so `Maker_Pad` isn't found in `Maker_Pad_2`.
    fn usb_device(&self, text: &str) -> Option<(usize, String)> {
        let ends = |n: usize| !text[n..].starts_with(|c: char| c.is_alphanumeric() || c == '_');
        for (name, serial) in &self.usb.serials {
            let len = name.len() + serial.len();
            if text.starts_with(name.as_str())
                && text[name.len()..].starts_with(serial.as_str())
                && ends(len)
            {
                // The address rule numbers an address.
                let clean = if mac_spans(serial) == [(0, serial.len())] {
                    text[..len].to_string()
                } else {
                    format!("{name}{}", self.serial(serial))
                };
                return Some((len, clean));
            }
        }
        let plain = self.usb.plain.iter();
        plain
            .filter(|p| text.starts_with(p.as_str()) && ends(p.len()))
            .map(|p| (p.len(), p.clone()))
            .max()
    }

    /// Redacts USB serials in names, then the distinctive ones wherever they stand.
    fn usb_serials(&self, s: &str) -> String {
        if !self.usb_known {
            return s.to_string();
        }
        let mut out = String::with_capacity(s.len());
        let mut last = 0;
        for (at, m) in s.match_indices("usb-") {
            let from = at + m.len();
            if from < last {
                continue;
            }
            let rest = &s[from..];
            let (len, clean) = if let Some(known) = self.usb_device(rest) {
                known
            } else if let Some(name) = USB_NAME.captures(rest).map(|c| c.extract::<1>().1[0])
                && name.bytes().any(|b| b.is_ascii_alphabetic())
                && !PORT.is_match(name)
                && !name.contains("redacted-serial")
                && !mac_spans(name)
                    .iter()
                    .any(|(a, z)| is_doc_mac(&name[*a..*z]))
            {
                // Not a device of this machine (a remote sound server's): which part is its serial can't be
                // told, so the whole name goes.
                (name.len(), self.serial(name))
            } else {
                continue;
            };
            out.push_str(&s[last..from]);
            out.push_str(&clean);
            last = from + len;
        }
        out.push_str(&s[last..]);
        for k in &self.usb.anywhere {
            if out.contains(k.as_str()) {
                out = replace_whole(&out, k, &self.serial(k));
            }
        }
        out
    }

    /// The value of a serial's key: PipeWire's `device.serial` is udev's whole name for the device, or just
    /// the serial.
    fn serial_value(&self, s: &str) -> String {
        match self.usb_device(s) {
            Some((n, clean)) if n == s.len() => self.macs(&clean),
            _ => self.serial(s),
        }
    }

    /// Redacts the values of serials' keys in JSON text that no parser took.
    fn serial_fields(&self, s: &str) -> String {
        SERIAL_FIELD
            .replace_all(s, |c: &regex::Captures<'_>| {
                let (all, key, value) = (&c[0], &c[1], &c[2]);
                let head = &all[..all.len() - value.len()];
                match value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
                    Some(v) => format!("{head}\"{}\"", self.serial_value(v)),
                    None if is_serial_number(key, value) => {
                        format!("{head}\"{}\"", self.serial(value))
                    }
                    None => all.to_string(),
                }
            })
            .into_owned()
    }

    /// What a finished text still holds that must not leave this machine: the kinds, never the things.
    pub fn left(&self, text: &str) -> Vec<String> {
        let mut kinds: Vec<String> = leaks(text)
            .iter()
            .map(|l| l.split(' ').next().unwrap_or("something").to_string())
            .collect();
        if self.usb_serials(text) != text || self.serial_fields(text) != text {
            kinds.push("serial".into());
        }
        kinds.sort();
        kinds.dedup();
        kinds
    }

    /// Redacts free text.
    pub fn text(&self, s: &str) -> String {
        let mut out = self.macs(&self.usb_serials(&self.serial_fields(s)));
        out = IPV4
            .replace_all(&out, |c: &regex::Captures<'_>| match &c[0] {
                "127.0.0.1" | "0.0.0.0" => c[0].to_string(),
                _ => "redacted-ipv4".to_string(),
            })
            .into_owned();
        out = IPV6
            .replace_all(&out, |c: &regex::Captures<'_>| match &c[0] {
                "::1" | "::" => c[0].to_string(),
                _ => "redacted-ipv6".to_string(),
            })
            .into_owned();
        if let Some(h) = &self.host {
            out = h.replace_all(&out, "redacted-host").into_owned();
        }
        if let Some(u) = &self.user {
            out = u.replace_all(&out, "redacted-user").into_owned();
        }
        out
    }

    /// Redacts a JSON document in place.
    pub fn json(&self, v: &mut Json) {
        self.walk(v, false);
    }

    fn walk(&self, v: &mut Json, bluetooth: bool) {
        match v {
            Json::String(s) => *s = self.text(s),
            Json::Array(a) => a.iter_mut().for_each(|x| self.walk(x, bluetooth)),
            Json::Object(map) => {
                let bt = bluetooth
                    || map
                        .keys()
                        .any(|k| k.starts_with("api.bluez5.") || k == "org.bluez.Device1");
                // Keys can carry addresses too (BlueZ object paths), so the map is rebuilt.
                let entries = std::mem::take(map);
                for (k, mut val) in entries {
                    self.entry(&k, &mut val, bt);
                    map.insert(self.text(&k), val);
                }
            }
            _ => {}
        }
    }

    fn entry(&self, k: &str, val: &mut Json, bt: bool) {
        let kl = k.to_ascii_lowercase();
        if kl.contains("serial")
            && let Json::String(s) = val
        {
            *s = self.serial_value(s);
            return;
        }
        // pw-dump writes a value that looks like a number without quotes.
        if kl.contains("serial")
            && let Json::Number(n) = val
        {
            let n = n.to_string();
            if is_serial_number(k, &n) {
                *val = Json::String(self.serial(&n));
            }
            return;
        }
        if kl.contains("machine-id")
            || kl.contains("machine_id")
            || kl.contains("session-id")
            || kl.contains("session_id")
            || kl == "host_name"
            || kl == "user_name"
        {
            *val = Json::String("redacted".into());
            return;
        }
        let name_key = matches!(
            k,
            "Name"
                | "Alias"
                | "device.description"
                | "device.alias"
                | "device.nick"
                | "node.description"
                | "node.nick"
                | "media.name"
                | "description"
        );
        if bt && name_key {
            match val {
                Json::String(_) => {
                    *val = Json::String("redacted-name".into());
                    return;
                }
                // busctl --json: {"type":"s","data":"..."}
                Json::Object(o) if o.contains_key("data") => {
                    o.insert("data".into(), Json::String("redacted-name".into()));
                    return;
                }
                _ => {}
            }
        }
        self.walk(val, bt);
    }
}

/// Patterns that must never appear in a redacted capture. Returns the offending matches.
pub fn leaks(text: &str) -> Vec<String> {
    let mut out: Vec<String> = mac_spans(text)
        .into_iter()
        .map(|(a, z)| &text[a..z])
        .filter(|m| !is_doc_mac(m))
        .map(|m| format!("mac {m}"))
        .collect();
    out.extend(
        IPV4.find_iter(text)
            .map(|m| m.as_str())
            .filter(|m| *m != "127.0.0.1" && *m != "0.0.0.0")
            .map(|m| format!("ipv4 {m}")),
    );
    out.extend(
        SERIAL_FIELD
            .captures_iter(text)
            .filter(|c| !c[2].starts_with('"') && is_serial_number(&c[1], &c[2]))
            .map(|c| format!("serial in {}", &c[1])),
    );
    // Where `device.serial` was redacted, every name of that device must be.
    for c in NAMED_SERIAL.captures_iter(text) {
        let named = format!("usb-{}", &c[1]);
        out.extend(
            text.match_indices(&named)
                .filter(|(at, m)| {
                    let rest = &text[at + m.len()..];
                    !rest.starts_with("redacted-serial-")
                        && mac_spans(rest).first().is_none_or(|x| x.0 != 0)
                })
                .map(|_| format!("serial after {named}")),
        );
    }
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macs_are_stable_pseudo_addresses() {
        let r = Redactor::default();
        let a = r.text("dev AA:BB:CC:00:00:01 and bluez_card.AA_BB_CC_00_00_01");
        assert!(!a.contains("AA:BB:CC"));
        assert!(!a.contains("AA_BB_CC"));
        let colon = a.split_whitespace().nth(1).unwrap();
        assert_eq!(colon, "00:00:5E:00:53:00");
        // Same address, different separators, same pseudo address.
        assert!(a.contains(&colon.replace(':', "_")));
        assert!(leaks(&a).is_empty());
    }

    #[test]
    fn addresses_after_underscores_and_in_keys() {
        let r = Redactor::default();
        let mut v: Json = serde_json::json!({"/org/bluez/hci0/dev_AA_BB_CC_00_00_01": {"x": "dev_AA_BB_CC_00_00_01"}});
        r.json(&mut v);
        let s = v.to_string();
        assert!(!s.contains("AA_BB_CC"), "{s}");
        assert!(leaks(&s).is_empty());
        assert_eq!(leaks("path dev_AA_BB_CC_00_00_01").len(), 1);
        // Not an address: part of a longer hex/colon run.
        assert!(leaks("aa:bb:cc:00:00:01:77").is_empty());
    }

    #[test]
    fn addresses_are_numbered_per_capture() {
        let r = Redactor::default();
        let t = r.text("AA:BB:CC:00:00:02 AA:BB:CC:00:00:03 aa-bb-cc-00-00-02");
        assert_eq!(t, "00:00:5E:00:53:00 00:00:5E:00:53:01 00-00-5E-00-53-00");
        // A new capture starts again: nothing links devices across captures.
        assert_eq!(
            Redactor::default().text("AA:BB:CC:00:00:03"),
            "00:00:5E:00:53:00"
        );
    }

    #[test]
    fn re_redaction_keeps_pseudo_addresses() {
        let once = Redactor::default().text("a AA:BB:CC:00:00:01");
        let twice = Redactor::for_redacted_fixture().text(&once);
        assert_eq!(once, twice);
    }

    #[test]
    fn ips_host_user() {
        let r = Redactor::new(Some("studio-desk"), Some("alex"));
        let t = r
            .text("raop 192.0.2.12 on studio-desk by alex; lo 127.0.0.1; fe80::200:5eff:fe00:5300"); // pii-scan: allow (test input)
        assert_eq!(
            t,
            "raop redacted-ipv4 on redacted-host by redacted-user; lo 127.0.0.1; redacted-ipv6"
        );
    }

    #[test]
    fn serials_are_numbered_per_capture() {
        let doc = |a: &str, b: &str| serde_json::json!([{"device.serial": a}, {"x.Serial": b}, {"device.serial": a.to_lowercase()}]);
        let run = |r: &Redactor, mut v: Json| {
            r.json(&mut v);
            v
        };
        let first = run(&Redactor::default(), doc("ABC123", "XYZ789"));
        assert_eq!(
            first,
            doc("redacted-serial-1", "redacted-serial-2"),
            "one device keeps its number within a capture"
        );
        // Another capture of the same device, seen second this time: nothing in common to link.
        let second = run(&Redactor::default(), doc("XYZ789", "ABC123"));
        assert_eq!(first, second);
        // Importing a capture leaves its placeholders alone, older hashed ones too.
        let old = doc("redacted-serial-333bef4f", "redacted-serial-2");
        assert_eq!(run(&Redactor::for_redacted_fixture(), old.clone()), old);
    }

    /// Three devices: one with a distinctive serial, one with a generic one, one with none.
    fn desk() -> Redactor {
        let d = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
        let mut r = Redactor::default();
        r.learn_usb(&[
            d("Demo Audio, Inc.", "Studio DAC", "DA:C4 7Q19-55"),
            d("Demo Audio, Inc.", "Mic 1", "1"),
            d("Plain", "Speaker 1", ""),
            d(
                "Linux 6.12 xhci-hcd",
                "xHCI Host Controller",
                "0000:07:00.1",
            ),
        ]);
        r
    }

    #[test]
    fn a_usb_serial_goes_from_every_name_and_maker_and_product_stay() {
        let r = desk();
        // The name comes before the key that says what a serial is, and WirePlumber spells it its own way.
        let mut v = serde_json::json!([
            {"node.name": "alsa_output.usb-Demo_Audio__Inc._Studio_DAC_DA_C4_7Q19-55-00.analog-stereo.monitor"},
            {"device.bus-id": "usb-Demo_Audio__Inc._Studio_DAC_DA:C4_7Q19-55-00",
             "device.serial": "Demo_Audio__Inc._Studio_DAC_DA:C4_7Q19-55",
             "device.product.name": "Studio DAC"},
            {"udev.id_serial_short": "DA:C4_7Q19-55", "note": "unit DA:C4 7Q19-55 by /dev/snd/by-id/usb-Demo_Audio__Inc._Studio_DAC_DA:C4_7Q19-55-00"}
        ]);
        r.json(&mut v);
        assert_eq!(
            v,
            serde_json::json!([
                {"node.name": "alsa_output.usb-Demo_Audio__Inc._Studio_DAC_redacted-serial-1-00.analog-stereo.monitor"},
                {"device.bus-id": "usb-Demo_Audio__Inc._Studio_DAC_redacted-serial-1-00",
                 "device.serial": "Demo_Audio__Inc._Studio_DAC_redacted-serial-1",
                 "device.product.name": "Studio DAC"},
                {"udev.id_serial_short": "redacted-serial-1", "note": "unit redacted-serial-1 by /dev/snd/by-id/usb-Demo_Audio__Inc._Studio_DAC_redacted-serial-1-00"}
            ])
        );
        let text = v.to_string();
        assert!(r.left(&text).is_empty(), "{:?}", r.left(&text));
        assert!(leaks(&text).is_empty(), "{:?}", leaks(&text));
    }

    #[test]
    fn a_short_serial_goes_only_at_its_place_and_none_leaves_the_name() {
        let r = desk();
        let ports = "HP Mic at usb-0000:07:00.1-2.1.4, pci-0000:07:00.1-usb-0:2.1.4:1.2 v4l2_device.pci-0000_07_00.1-usb-0_2.1.4_1.0 card 1";
        assert_eq!(r.text(ports), ports);
        assert_eq!(
            r.text("alsa_input.usb-Demo_Audio__Inc._Mic_1_1-01.mono hw:1 1"),
            "alsa_input.usb-Demo_Audio__Inc._Mic_1_redacted-serial-1-01.mono hw:1 1"
        );
        // No serial: PipeWire gives maker and product, and that is no serial.
        let none = serde_json::json!({"device.serial": "Plain_Speaker_1", "device.name": "alsa_card.usb-Plain_Speaker_1-00"});
        let mut v = none.clone();
        r.json(&mut v);
        assert_eq!(v, none);
        assert!(r.left(&v.to_string()).is_empty());
    }

    #[test]
    fn a_strangers_usb_name_goes_whole() {
        // A remote sound server's device: nothing here says where its serial starts.
        let r = desk();
        let t = r.text("tunnel.box.alsa_output.usb-Other_Maker_Amp_X9-00.analog-stereo");
        assert_eq!(
            t,
            "tunnel.box.alsa_output.usb-redacted-serial-1-00.analog-stereo"
        );
        assert!(r.left(&t).is_empty());
    }

    #[test]
    fn a_name_with_a_serial_left_in_it_is_a_leak() {
        let r = desk();
        let bad = r#"{"device.serial": "Demo_Audio__Inc._Studio_DAC_redacted-serial-1", "a": "usb-Demo_Audio__Inc._Studio_DAC_DA:C4_7Q19-55-00"}"#;
        assert_eq!(leaks(bad).len(), 1, "{:?}", leaks(bad)); // without knowing the machine
        assert_eq!(r.left(bad), ["serial"]);
        assert!(!r.left("x DA:C4_7Q19-55 y").is_empty());
    }

    #[test]
    fn a_usb_serial_that_is_an_address_follows_the_address_rule() {
        let mut r = Redactor::default();
        r.learn_usb(&[("Demo".into(), "Dock".into(), "AA:BB:CC:00:00:01".into())]);
        let t = r.text("alsa_card.usb-Demo_Dock_AA:BB:CC:00:00:01-00 bluez_card.AA_BB_CC_00_00_01");
        assert_eq!(
            t,
            "alsa_card.usb-Demo_Dock_00:00:5E:00:53:00-00 bluez_card.00_00_5E_00_53_00"
        );
        assert!(r.left(&t).is_empty(), "{:?}", r.left(&t));
    }

    /// A capture is refused when something is left, so nothing harmless may count as left.
    #[test]
    fn harmless_text_never_refuses_a_capture() {
        let mut r = desk();
        r.learn_usb(&[("Cheap".into(), "Webcam".into(), "192000".into())]);
        let mut v = serde_json::json!({
            "driver.version": "198.51.100.1", "fw": "192.0.2.4", "audio.rate": 192000, "latency": 192000.5,
            "clock": [48000, 192000], "device.serial": "Cheap_Webcam_192000", "x.serial": "192000",
            "device.name": "alsa_card.usb-Cheap_Webcam_192000-02", "path": "pci-0000:07:00.1-usb-0:4:1.0"
        });
        r.json(&mut v);
        let text = serde_json::to_string_pretty(&v).unwrap();
        assert!(r.left(&text).is_empty(), "{:?}\n{text}", r.left(&text));
        assert_eq!(v["audio.rate"], 192000);
        assert_eq!(v["x.serial"], "redacted-serial-1");
        assert_eq!(
            v["device.name"],
            "alsa_card.usb-Cheap_Webcam_redacted-serial-1-02"
        );
        let plain = r.text("rates: 44100 192000, version 198.51.100.1, ver 192.0.2.4\n");
        assert!(plain.contains(" 192000,"));
        assert!(r.left(&plain).is_empty());
    }

    /// pw-dump writes a serial of digits as a number.
    #[test]
    fn a_serial_written_as_a_number_is_redacted() {
        for serial in [
            "7",
            "48000",
            "20080411",
            "200901010001",
            "12345678901234567890123",
        ] {
            let mut r = Redactor::default();
            r.learn_usb(&[("Demo".into(), "Cam".into(), serial.into())]);
            let raw = format!(
                r#"{{"device.serial": {serial}, "object.serial": 291, "usb.Serial_Number": 0, "rate": 48000, "device.name": "alsa_card.usb-Demo_Cam_{serial}-02"}}"#
            );
            assert_eq!(leaks(&raw), ["serial in device.serial"], "{raw}");
            assert!(!r.left(&raw).is_empty());
            let mut v: Json = serde_json::from_str(&raw).unwrap();
            r.json(&mut v);
            assert!(
                v["device.serial"]
                    .as_str()
                    .unwrap()
                    .starts_with("redacted-serial-"),
                "{v}"
            );
            assert_eq!(v["object.serial"], 291);
            assert_eq!(v["usb.Serial_Number"], 0);
            assert_eq!(v["rate"], 48000);
            let done = serde_json::to_string_pretty(&v).unwrap();
            assert!(r.left(&done).is_empty(), "{:?}\n{done}", r.left(&done));
            assert!(!done.contains(&format!("_{serial}-")), "{done}");
        }
    }

    /// Leading zeros, or an exponent too large, make pw-dump's output something no parser takes: the
    /// capture keeps it as text, with the same rules.
    #[test]
    fn serials_in_output_that_is_not_json_are_redacted() {
        for serial in ["0001234567", "12E4567", "00"] {
            let mut r = Redactor::default();
            r.learn_usb(&[("Demo".into(), "Cam".into(), serial.into())]);
            let raw = format!(
                "\"device.serial\": {serial},\n\"object.serial\": 58,\n\"x.serial\": \"AB-1\",\n\"device.name\": \"alsa_card.usb-Demo_Cam_{serial}-02\"\n"
            );
            assert!(serde_json::from_str::<Json>(&format!("{{{raw}}}")).is_err());
            let done = r.text(&raw);
            assert!(done.contains("\"object.serial\": 58,"), "{done}");
            assert!(
                !done.contains("AB-1") && !done.contains(&format!("_{serial}-")),
                "{done}"
            );
            assert!(serial == "00" || !done.contains(serial), "{done}");
            assert!(r.left(&done).is_empty(), "{:?}\n{done}", r.left(&done));
        }
        // A device without a serial keeps its name there too.
        let r = desk();
        let plain = r#""device.serial": "Plain_Speaker_1","#;
        assert_eq!(r.text(plain), plain);
    }

    /// Every recorded machine, redacted as a capture is, passes the last check.
    #[cfg(unix)]
    #[test]
    fn recorded_desktops_are_not_refused() {
        fn files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                match e.file_type().unwrap() {
                    t if t.is_dir() => files(&e.path(), out),
                    t if t.is_file() => out.push(e.path()),
                    _ => {}
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        let mut checked = 0;
        for machine in [
            "workstation",
            "htpc",
            "lab-pipewire",
            "lab-pulseaudio",
            "lab-usb-uac1",
        ] {
            let mut r = desk();
            r.keep_pseudo = true;
            let mut all = vec![];
            files(&root.join(machine), &mut all);
            for p in all {
                let name = p.file_name().unwrap().to_str().unwrap().to_string();
                if name == "edid" || name == "descriptors" {
                    continue;
                }
                let Ok(t) = std::fs::read_to_string(&p) else {
                    continue;
                };
                let done = match serde_json::from_str::<Json>(&t) {
                    Ok(mut v) if name.ends_with(".json") => {
                        r.json(&mut v);
                        serde_json::to_string_pretty(&v).unwrap()
                    }
                    _ => r.text(&t),
                };
                assert!(
                    r.left(&done).is_empty(),
                    "{}: {:?}",
                    p.display(),
                    r.left(&done)
                );
                checked += 1;
            }
        }
        assert!(checked > 200, "{checked} files");
    }

    /// The recorded desk with the serials it had: the redacted capture replays into the same devices.
    #[cfg(unix)]
    #[test]
    fn a_redacted_capture_replays_into_the_same_devices() {
        use audiocaps_backends::{SystemRoot, probe};
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/workstation");
        let tmp = std::env::temp_dir().join(format!("audiocaps-replay-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let copy = |to: &str, edit: &dyn Fn(&str, String) -> String| {
            let dir = tmp.join(to).join("workstation");
            std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
            assert!(
                std::process::Command::new("cp")
                    .arg("-a")
                    .args([&src, &dir])
                    .status()
                    .unwrap()
                    .success()
            );
            for f in ["pw-dump.json", "pactl-list.json"] {
                let p = dir.join("commands").join(f);
                let t = std::fs::read_to_string(&p).unwrap();
                std::fs::write(&p, edit(f, t)).unwrap();
            }
            let snap = probe(
                &SystemRoot::fixture(&dir).unwrap(),
                &audiocaps_model::ProbeScope::everything(),
            );
            serde_json::to_string_pretty(&snap).unwrap()
        };
        let mut r = Redactor::for_redacted_fixture();
        r.learn_usb(&[
            (
                "Sonix Technology Co., Ltd.".into(),
                "Adesso CyberTrack H4".into(),
                "SN0001".into(),
            ),
            ("HP, Inc".into(), "HyperX SoloCast".into(), String::new()),
            (
                "USB Composite Device".into(),
                "USB Composite Device".into(),
                "0001".into(),
            ),
        ]);
        let before = copy("before", &|_, t| t);
        assert!(before.contains("Adesso_CyberTrack_H4_SN0001-02"));
        let after = copy("after", &|_, t| {
            let mut v: Json = serde_json::from_str(&t).unwrap();
            r.json(&mut v);
            v.to_string()
        });
        let _ = std::fs::remove_dir_all(&tmp);
        assert!(!after.contains("SN0001"));
        assert!(
            after.contains("usb-Sonix_Technology_Co.__Ltd._Adesso_CyberTrack_H4_redacted-serial-")
        );
        assert!(after.contains("usb-HP__Inc_HyperX_SoloCast-00"));
        // The same snapshot, but for the names.
        let names = |s: &str| r.usb_serials(s);
        assert_eq!(names(&before), names(&after));
    }

    #[test]
    fn an_address_after_a_word_that_ends_in_hex_digits() {
        for sep in [":", "_", "-"] {
            let name = format!(
                "Vendor_Pad_{}-event",
                ["AA", "BB", "CC", "00", "00", "01"].join(sep)
            );
            assert_eq!(leaks(&name).len(), 1, "{name}");
            let doc = ["00", "00", "5E", "00", "53", "00"].join(sep);
            assert_eq!(
                Redactor::default().text(&name),
                format!("Vendor_Pad_{doc}-event")
            );
        }
        assert!(leaks("aa:bb:cc:00:00:01:77").is_empty());
    }

    #[test]
    fn json_serials_and_bt_names() {
        let r = Redactor::default();
        let mut v: Json = serde_json::json!([
            {"info": {"props": {"device.serial": "ABC123", "device.name": "alsa_card.pci"}}},
            {"info": {"props": {"api.bluez5.address": "AA:BB:CC:00:00:01", "device.description": "Alex's WH-1000XM4"}}},
            {"/org/bluez/hci0/dev_AA_BB_CC_00_00_01": {"org.bluez.Device1": {"Name": {"type": "s", "data": "Alex phone"}}}}
        ]);
        r.json(&mut v);
        let s = v.to_string();
        assert!(!s.contains("ABC123"));
        assert!(s.contains("redacted-serial-"));
        assert!(!s.contains("Alex"));
        assert!(s.contains("alsa_card.pci"));
        assert!(leaks(&s).is_empty());
    }

    #[test]
    fn machine_and_session_ids_removed() {
        let r = Redactor::default();
        let mut v: Json = serde_json::json!({
            "application.process.machine_id": "0123456789abcdef0123456789abcdef",
            "application.process.session_id": "4",
            "machine-id": "fedcba9876543210fedcba9876543210"
        });
        r.json(&mut v);
        let s = v.to_string();
        assert!(!s.contains("0123456789abcdef"), "{s}");
        assert!(!s.contains("fedcba98"), "{s}");
        assert!(!s.contains(r#""4""#), "{s}");
    }

    #[test]
    fn leak_scan_flags_real_addresses() {
        assert_eq!(leaks("x AA:BB:CC:00:00:01 y 198.51.100.4").len(), 2);
        assert!(leaks("x 00:00:5E:00:53:07").is_empty());
        assert!(leaks("version 0000:00:1f.3 1.4.2").is_empty());
    }
}
