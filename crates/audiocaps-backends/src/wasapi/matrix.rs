// SPDX-License-Identifier: LGPL-2.1-or-later
//! The fixed set of formats asked of `IAudioClient::IsFormatSupported` (decision of 24 Dec).
//! WASAPI states no ranges, so the backend asks for each candidate and records the answer. The set
//! is built here, on every OS, so the assembly and the tests know exactly what was asked.

use super::dump::WaveFormat;

/// `WAVE_FORMAT_EXTENSIBLE`.
pub const TAG_EXTENSIBLE: u16 = 0xFFFE;
/// `WAVE_FORMAT_PCM`.
pub const TAG_PCM: u16 = 1;
/// `WAVE_FORMAT_IEEE_FLOAT`.
pub const TAG_FLOAT: u16 = 3;

/// `KSDATAFORMAT_SUBTYPE_PCM`.
pub const SUBTYPE_PCM: &str = "{00000001-0000-0010-8000-00AA00389B71}";
/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT`.
pub const SUBTYPE_FLOAT: &str = "{00000003-0000-0010-8000-00AA00389B71}";
/// `KSDATAFORMAT_SUBTYPE_IEC61937_DOLBY_DIGITAL` (AC-3).
pub const SUBTYPE_AC3: &str = "{00000092-0000-0010-8000-00AA00389B71}";
/// `KSDATAFORMAT_SUBTYPE_IEC61937_DOLBY_DIGITAL_PLUS` (E-AC-3).
pub const SUBTYPE_EAC3: &str = "{0000000A-0CEA-0010-8000-00AA00389B71}";
/// `KSDATAFORMAT_SUBTYPE_IEC61937_DTS`.
pub const SUBTYPE_DTS: &str = "{00000008-0000-0010-8000-00AA00389B71}";
/// `KSDATAFORMAT_SUBTYPE_IEC61937_DTS_HD`.
pub const SUBTYPE_DTS_HD: &str = "{0000000B-0CEA-0010-8000-00AA00389B71}";
/// `KSDATAFORMAT_SUBTYPE_IEC61937_DOLBY_MLP` (TrueHD, carried in MAT).
pub const SUBTYPE_TRUEHD: &str = "{0000000C-0CEA-0010-8000-00AA00389B71}";

/// Rates asked, in Hz.
pub const RATES: [u32; 13] = [
    8000, 11025, 16000, 22050, 32000, 44100, 48000, 88200, 96000, 176400, 192000, 384000, 768000,
];

/// One sample format: container bits, valid bits, float or integer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Depth {
    /// Container size.
    pub bits: u16,
    /// Valid bits.
    pub valid: u16,
    /// IEEE float rather than integer PCM.
    pub float: bool,
}

/// Depths asked: 16, 24 in 32, 32 and float 32.
pub const DEPTHS: [Depth; 4] = [
    Depth {
        bits: 16,
        valid: 16,
        float: false,
    },
    Depth {
        bits: 32,
        valid: 24,
        float: false,
    },
    Depth {
        bits: 32,
        valid: 32,
        float: false,
    },
    Depth {
        bits: 32,
        valid: 32,
        float: true,
    },
];

// Speaker bits (`SPEAKER_*` in ksmedia.h).
const FL: u32 = 0x1;
const FR: u32 = 0x2;
const FC: u32 = 0x4;
const LFE: u32 = 0x8;
const BL: u32 = 0x10;
const BR: u32 = 0x20;
const SL: u32 = 0x200;
const SR: u32 = 0x400;
const TFL: u32 = 0x1000;
const TFR: u32 = 0x4000;
const TBL: u32 = 0x8000;
const TBR: u32 = 0x20000;
const FC_ONLY: u32 = FC;

/// Channel layouts asked: (name, channel mask).
pub const LAYOUTS: [(&str, u32); 8] = [
    ("1.0", FC_ONLY),
    ("2.0", FL | FR),
    ("2.1", FL | FR | LFE),
    ("4.0", FL | FR | BL | BR),
    ("5.1", FL | FR | FC | LFE | SL | SR),
    ("7.1", FL | FR | FC | LFE | BL | BR | SL | SR),
    ("5.1.2", FL | FR | FC | LFE | SL | SR | TFL | TFR),
    (
        "7.1.4",
        FL | FR | FC | LFE | BL | BR | SL | SR | TFL | TFR | TBL | TBR,
    ),
];

/// Every LPCM format of the matrix: each layout × depth × rate, as `WAVEFORMATEXTENSIBLE`.
pub fn lpcm() -> Vec<WaveFormat> {
    let mut v = Vec::with_capacity(LAYOUTS.len() * DEPTHS.len() * RATES.len());
    for (_, mask) in LAYOUTS {
        for d in DEPTHS {
            for rate in RATES {
                v.push(WaveFormat {
                    tag: TAG_EXTENSIBLE,
                    subformat: Some(if d.float { SUBTYPE_FLOAT } else { SUBTYPE_PCM }.into()),
                    channels: mask.count_ones() as u16,
                    rate,
                    bits: d.bits,
                    valid_bits: Some(d.valid),
                    channel_mask: Some(mask),
                    encoded_rate: None,
                    encoded_channels: None,
                });
            }
        }
    }
    v
}

/// The IEC 61937 passthrough formats asked in exclusive mode, each in its usual carrier:
/// AC-3 and DTS in 2 × 48 kHz, E-AC-3 in 2 × 192 kHz, DTS-HD MA and TrueHD/MAT in 8 × 192 kHz.
pub fn passthrough() -> Vec<WaveFormat> {
    // (subtype, carrier channels, carrier rate, content channels, content rate)
    let items: [(&str, u16, u32, u32, u32); 5] = [
        (SUBTYPE_AC3, 2, 48_000, 6, 48_000),
        (SUBTYPE_DTS, 2, 48_000, 6, 48_000),
        (SUBTYPE_EAC3, 2, 192_000, 8, 48_000),
        (SUBTYPE_DTS_HD, 8, 192_000, 8, 96_000),
        (SUBTYPE_TRUEHD, 8, 192_000, 8, 48_000),
    ];
    items
        .into_iter()
        .map(|(sub, ch, rate, cc, cr)| WaveFormat {
            tag: TAG_EXTENSIBLE,
            subformat: Some(sub.into()),
            channels: ch,
            rate,
            bits: 16,
            valid_bits: Some(16),
            channel_mask: Some(if ch == 2 { FL | FR } else { LAYOUTS[5].1 }),
            encoded_rate: Some(cr),
            encoded_channels: Some(cc),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_matrix_has_every_combination_once() {
        let v = lpcm();
        assert_eq!(v.len(), 8 * 4 * 13);
        let set: std::collections::HashSet<_> = v.iter().collect();
        assert_eq!(set.len(), v.len());
        assert!(
            v.iter()
                .all(|f| u32::from(f.channels) == f.channel_mask.unwrap().count_ones())
        );
        assert_eq!(
            LAYOUTS.map(|(_, m)| m.count_ones()),
            [1, 2, 3, 4, 6, 8, 8, 12]
        );
    }

    #[test]
    fn passthrough_carriers_match_the_hdmi_rules() {
        let p = passthrough();
        assert_eq!(p.len(), 5);
        let hbr: Vec<_> = p.iter().filter(|f| f.channels == 8).collect();
        assert_eq!(hbr.len(), 2);
        assert!(hbr.iter().all(|f| f.rate == 192_000));
    }
}
