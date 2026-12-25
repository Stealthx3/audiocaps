// SPDX-License-Identifier: LGPL-2.1-or-later
//! WASAPI backend (Windows; WS3, `docs/WINDOWS.md`).
//!
//! - [`dump`]: what the backend reads, as a serializable record; also the Windows fixture format
//!   (`commands/wasapi.json`).
//! - [`matrix`]: the formats asked of `IsFormatSupported`.
//! - [`wave`]: `WAVEFORMATEX(TENSIBLE)` bytes, built and parsed the same on every OS.
//! - `live` (Windows only): the passive reader.

pub mod dump;
#[cfg(windows)]
pub mod live;
pub mod matrix;
pub mod wave;

/// Maps a device interface path to its instance ID (used by the reader; kept testable here).
/// Topology device IDs carry a `{N}.` prefix before the path, e.g. `{2}.\\?\hdaudio#…`.
pub fn interface_to_instance(path: &str) -> Option<String> {
    let rest = &path[path.find(r"\\?\")? + 4..];
    let end = rest.find("#{")?;
    Some(rest[..end].replace('#', r"\"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn interface_paths_map_to_instance_ids() {
        assert_eq!(
            super::interface_to_instance(
                r"\\?\HDAUDIO#FUNC_01&VEN_10EC&DEV_0897&SUBSYS_00000000&REV_1000#4&1&0&0001#{6994ad04-93ef-11d0-a3cc-00a0c9223196}\eTopo"
            )
            .as_deref(),
            Some(r"HDAUDIO\FUNC_01&VEN_10EC&DEV_0897&SUBSYS_00000000&REV_1000\4&1&0&0001")
        );
        assert_eq!(
            super::interface_to_instance(
                r"{2}.\\?\hdaudio#func_01&ven_1af4&dev_0022&subsys_1af40022&rev_1001#4&c5e0874&0&0001#{6994ad04-93ef-11d0-a3cc-00a0c9223196}\etopo"
            )
            .as_deref(),
            Some(r"hdaudio\func_01&ven_1af4&dev_0022&subsys_1af40022&rev_1001\4&c5e0874&0&0001")
        );
        assert_eq!(super::interface_to_instance("HDAUDIO#x"), None);
    }
}
