// SPDX-License-Identifier: LGPL-2.1-or-later
//! Active ALSA probes off Linux: not implemented (Windows active probes are out of scope for 1.2).

use audiocaps_model::{ActiveProbe, ActiveProbeRequest, UnknownReason};

use crate::root::SystemRoot;

/// Says the probe isn't available on this system.
pub fn run(
    _root: &SystemRoot,
    _req: &ActiveProbeRequest,
) -> Result<ActiveProbe, (UnknownReason, String)> {
    Err((
        UnknownReason::NotImplemented,
        "active probes are implemented on Linux only".into(),
    ))
}
