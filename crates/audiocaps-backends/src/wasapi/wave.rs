// SPDX-License-Identifier: LGPL-2.1-or-later
//! `WAVEFORMATEX`, `WAVEFORMATEXTENSIBLE` and `WAVEFORMATEXTENSIBLE_IEC61937` as little-endian
//! bytes, on every OS. The reader builds and parses formats through these, so struct packing never
//! matters and the layout is tested on Linux too.
//!
//! Layout: `WAVEFORMATEX` is 18 bytes (tag, channels, rate, avg bytes/s, block align, bits, cbSize).
//! The extensible tail is 22 bytes (valid bits, channel mask, SubFormat GUID), so
//! `WAVEFORMATEXTENSIBLE` is 40 bytes with cbSize 22. The IEC 61937 form adds encoded rate,
//! encoded channels and encoded bytes/s: 52 bytes with cbSize 34.

use super::dump::WaveFormat;
use super::matrix::TAG_EXTENSIBLE;

/// Parses format bytes; `None` when too short for what they claim.
pub fn parse(b: &[u8]) -> Option<WaveFormat> {
    let u16_at = |o: usize| b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]]));
    let u32_at = |o: usize| {
        b.get(o..o + 4)
            .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    };
    let tag = u16_at(0)?;
    let mut f = WaveFormat {
        tag,
        subformat: None,
        channels: u16_at(2)?,
        rate: u32_at(4)?,
        bits: u16_at(14)?,
        valid_bits: None,
        channel_mask: None,
        encoded_rate: None,
        encoded_channels: None,
    };
    let cb = usize::from(u16_at(16)?);
    if tag == TAG_EXTENSIBLE && cb >= 22 {
        f.valid_bits = Some(u16_at(18)?);
        f.channel_mask = Some(u32_at(20)?);
        f.subformat = Some(guid_string(b.get(24..40)?));
        if cb >= 34 {
            f.encoded_rate = Some(u32_at(40)?);
            f.encoded_channels = Some(u32_at(44)?);
        }
    }
    Some(f)
}

/// Builds the bytes for a format. Extensible formats with an encoded rate get the IEC 61937 tail.
pub fn build(f: &WaveFormat) -> Vec<u8> {
    let align = f.channels * (f.bits / 8);
    let iec = f.encoded_rate.is_some();
    let ext = f.tag == TAG_EXTENSIBLE;
    let cb: u16 = match (ext, iec) {
        (true, true) => 34,
        (true, false) => 22,
        _ => 0,
    };
    let mut b = Vec::with_capacity(18 + usize::from(cb));
    b.extend(f.tag.to_le_bytes());
    b.extend(f.channels.to_le_bytes());
    b.extend(f.rate.to_le_bytes());
    b.extend((f.rate * u32::from(align)).to_le_bytes());
    b.extend(align.to_le_bytes());
    b.extend(f.bits.to_le_bytes());
    b.extend(cb.to_le_bytes());
    if ext {
        b.extend(f.valid_bits.unwrap_or(f.bits).to_le_bytes());
        b.extend(f.channel_mask.unwrap_or(0).to_le_bytes());
        b.extend(guid_bytes(f.subformat.as_deref().unwrap_or("")));
        if iec {
            let rate = f.encoded_rate.unwrap_or(0);
            let ch = f.encoded_channels.unwrap_or(0);
            b.extend(rate.to_le_bytes());
            b.extend(ch.to_le_bytes());
            // dwAverageBytesPerSec of the content: unknown to the caller, 0 is allowed.
            b.extend(0u32.to_le_bytes());
        }
    }
    b
}

/// A GUID's 16 bytes (mixed-endian, as in memory) → `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`.
pub fn guid_string(g: &[u8]) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        u32::from_le_bytes([g[0], g[1], g[2], g[3]]),
        u16::from_le_bytes([g[4], g[5]]),
        u16::from_le_bytes([g[6], g[7]]),
        g[8],
        g[9],
        g[10],
        g[11],
        g[12],
        g[13],
        g[14],
        g[15]
    )
}

/// The reverse of [`guid_string`]; zeros for a malformed string.
pub fn guid_bytes(s: &str) -> [u8; 16] {
    let hex: String = s.chars().filter(char::is_ascii_hexdigit).collect();
    let mut out = [0u8; 16];
    if hex.len() != 32 {
        return out;
    }
    let byte = |i: usize| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap_or(0);
    let raw: Vec<u8> = (0..16).map(byte).collect();
    // data1 (4 bytes), data2 and data3 (2 each) are little-endian in memory; data4 is as written.
    out[..4].copy_from_slice(&[raw[3], raw[2], raw[1], raw[0]]);
    out[4..6].copy_from_slice(&[raw[5], raw[4]]);
    out[6..8].copy_from_slice(&[raw[7], raw[6]]);
    out[8..].copy_from_slice(&raw[8..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wasapi::matrix;

    #[test]
    fn every_matrix_format_round_trips() {
        for f in matrix::lpcm().iter().chain(matrix::passthrough().iter()) {
            let b = build(f);
            assert_eq!(b.len(), if f.encoded_rate.is_some() { 52 } else { 40 });
            assert_eq!(&parse(&b).unwrap(), f);
        }
    }

    #[test]
    fn a_plain_waveformatex_parses() {
        // 2 ch, 48 kHz, 16-bit PCM, cbSize 0.
        let b = [
            1, 0, 2, 0, 0x80, 0xBB, 0, 0, 0, 0xEE, 2, 0, 4, 0, 16, 0, 0, 0,
        ];
        let f = parse(&b).unwrap();
        assert_eq!((f.tag, f.channels, f.rate, f.bits), (1, 2, 48_000, 16));
        assert_eq!(f.subformat, None);
        assert!(parse(&b[..10]).is_none());
    }

    #[test]
    fn guids_keep_their_text() {
        for g in [
            matrix::SUBTYPE_PCM,
            matrix::SUBTYPE_EAC3,
            matrix::SUBTYPE_TRUEHD,
        ] {
            assert_eq!(guid_string(&guid_bytes(g)), g);
        }
        // KSDATAFORMAT_SUBTYPE_PCM starts 01 00 00 00 in memory.
        assert_eq!(&guid_bytes(matrix::SUBTYPE_PCM)[..4], &[1, 0, 0, 0]);
    }
}
