// SPDX-License-Identifier: LGPL-2.1-or-later
//! WASAPI backend (Windows; WS3, `docs/WINDOWS.md`).
//!
//! - [`dump`]: what the backend reads, as a serializable record; also the Windows fixture format
//!   (`commands/wasapi.json`).
//! - [`matrix`]: the formats asked of `IsFormatSupported`.
//! - [`wave`]: `WAVEFORMATEX(TENSIBLE)` bytes, built and parsed the same on every OS.
//! - `live` (Windows only): the passive reader.

pub(crate) mod assemble;
pub mod cache;
pub mod dump;
#[cfg(windows)]
pub mod live;
pub mod matrix;
#[cfg(windows)]
pub(crate) mod notify;
pub mod redact;
pub(crate) mod sink;
pub mod wave;

/// MMDevice change notifications for the watch (Windows); off Windows there are none.
#[cfg(windows)]
pub(crate) use notify::DeviceEvents;

/// No MMDevice off Windows.
#[cfg(not(windows))]
pub(crate) enum DeviceEvents {}

#[cfg(not(windows))]
impl DeviceEvents {
    pub(crate) fn open() -> Option<Self> {
        None
    }

    pub(crate) fn fired(&self) -> bool {
        match *self {}
    }
}

/// Whether a probe of `root` goes through this backend: the live system on Windows, or a fixture
/// captured on Windows (it holds `commands/wasapi.json`).
pub fn source(root: &crate::SystemRoot) -> bool {
    match root {
        crate::SystemRoot::Live => cfg!(windows),
        crate::SystemRoot::Fixture(_) => root.captured_command(dump::CAPTURE_NAME).is_some(),
    }
}

/// Whether a live read for `scope` asks the format matrix (seconds on a cold cache), so the probe
/// reads in two stages: everything else first, then the matrix.
pub(crate) fn wants_matrix(root: &crate::SystemRoot, scope: &audiocaps_model::ProbeScope) -> bool {
    #[cfg(windows)]
    {
        matches!(root, crate::SystemRoot::Live) && live::ReadOptions::for_scope(scope).formats
    }
    #[cfg(not(windows))]
    {
        let _ = (root, scope);
        false
    }
}

/// Set while a thread asks the format matrix, so concurrent probes don't each start one.
pub(crate) static MATRIX_FILL: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Whether every active endpoint of a read has its matrix answers (cache hits, or a fixture).
pub(crate) fn matrix_complete(read: &assemble::Read) -> bool {
    match read {
        assemble::Read::Dump { dump, .. } => dump
            .endpoints
            .iter()
            .filter(|e| e.state == dump::EndpointState::Active)
            .all(|e| !e.exclusive.is_empty()),
        assemble::Read::Unknown { .. } => true,
    }
}

/// Reads what `scope` needs: live on Windows, from the capture in a fixture. Without `matrix`, a
/// live read takes the format matrix from the cache only.
pub(crate) fn read(
    root: &crate::SystemRoot,
    scope: &audiocaps_model::ProbeScope,
    matrix: bool,
) -> assemble::Read {
    use audiocaps_model::UnknownReason;
    match root {
        #[cfg(windows)]
        crate::SystemRoot::Live => {
            let mut opts = live::ReadOptions::for_scope(scope);
            opts.cache_only = !matrix;
            assemble::Read::Dump {
                dump: Box::new(live::read_live(&opts)),
                live: true,
            }
        }
        #[cfg(not(windows))]
        crate::SystemRoot::Live => {
            let _ = (scope, matrix);
            assemble::Read::Unknown {
                reason: UnknownReason::NotExposed,
                detail: "WASAPI exists only on Windows".into(),
            }
        }
        crate::SystemRoot::Fixture(_) => match root.captured_command(dump::CAPTURE_NAME) {
            Some((_, Some(bytes))) => match serde_json::from_slice::<dump::WasapiDump>(&bytes) {
                Ok(d) => assemble::Read::Dump {
                    dump: Box::new(d),
                    live: false,
                },
                Err(e) => assemble::Read::Unknown {
                    reason: UnknownReason::ParseError,
                    detail: format!("wasapi.json: {e}"),
                },
            },
            Some((c, None)) => assemble::Read::Unknown {
                reason: UnknownReason::ReadError,
                detail: c.skipped.unwrap_or_else(|| "wasapi gave no output".into()),
            },
            None => assemble::Read::Unknown {
                reason: UnknownReason::NotExposed,
                detail: "wasapi not captured".into(),
            },
        },
    }
}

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
