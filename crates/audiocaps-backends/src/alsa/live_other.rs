// SPDX-License-Identifier: LGPL-2.1-or-later
//! The alsa-lib reader off Linux: there is no ALSA, so nothing is opened and every read says so.
//! Fixtures still replay through the dump, as on Linux.

use super::dump::{AlsaDump, ControlDump, PcmResult, StreamDir};
use crate::root::SystemRoot;

/// The rates asked of a PCM (kept so callers build on every system).
pub const STANDARD_RATES: [u32; 17] = [
    5512, 8000, 11025, 16000, 22050, 32000, 44100, 48000, 64000, 88200, 96000, 176400, 192000,
    352800, 384000, 705600, 768000,
];

const NO_ALSA: &str = "ALSA exists only on Linux";

/// Whether a control is one the backend reads: jacks, IEC958 switches/status, ELD.
pub fn wanted_control(name: &str) -> bool {
    name.ends_with(" Jack") || name.starts_with("IEC958") || name == "ELD"
}

/// No alsa-lib configuration off Linux.
pub fn read_config() -> Result<std::sync::Arc<String>, String> {
    Err(NO_ALSA.into())
}

/// No control devices off Linux.
pub fn read_controls(_card: u32) -> Result<Vec<ControlDump>, String> {
    Err(NO_ALSA.into())
}

/// No `/proc/asound` off Linux.
pub fn busy(
    _root: &SystemRoot,
    _card: u32,
    _device: u32,
    _stream: StreamDir,
) -> Option<Option<u32>> {
    None
}

/// Nothing is cached off Linux.
pub(crate) fn invalidate_cache() {}

/// No PCM is opened off Linux.
pub fn read_pcm(
    _root: &SystemRoot,
    _card: u32,
    _device: u32,
    _stream: StreamDir,
    _managing_server: Option<&str>,
) -> PcmResult {
    PcmResult::Error {
        errno: None,
        message: NO_ALSA.into(),
    }
}

/// An empty dump, with the reason in place of the configuration.
pub fn dump_all(_root: &SystemRoot) -> AlsaDump {
    AlsaDump {
        config_error: Some(NO_ALSA.into()),
        ..AlsaDump::default()
    }
}
