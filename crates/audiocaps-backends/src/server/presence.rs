// SPDX-License-Identifier: LGPL-2.1-or-later
//! Whether a sound-server client may connect. A socket alone is not enough outside a sandbox:
//! with systemd socket activation, connecting would start a server that isn't running. So the
//! server process must be visible. Inside Flatpak or Snap processes are hidden; there the client
//! connects when the socket is granted (decision 2026-11-11).

use audiocaps_model::UnknownReason;

use crate::root::SystemRoot;
use crate::servers::{process_running, sandboxed};

/// Why a client won't connect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skip {
    /// Reason.
    pub reason: UnknownReason,
    /// Detail.
    pub detail: String,
}

fn runtime_dir() -> Option<String> {
    std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|d| d.starts_with('/'))
}

/// Directories that may hold the user's sound-server sockets. Inside a snap `XDG_RUNTIME_DIR` is
/// the snap's private `/run/user/<uid>/snap.<name>`; the sockets the audio plugs grant are in its
/// parent.
pub(crate) fn socket_dirs() -> Vec<String> {
    let Some(d) = runtime_dir() else {
        return vec![];
    };
    let mut v = vec![d.clone()];
    if let Some((parent, last)) = d.rsplit_once('/')
        && last.starts_with("snap.")
        && !parent.is_empty()
    {
        v.push(parent.to_string());
    }
    v
}

/// The first `name` under [`socket_dirs`] that is a socket. (Flatpak leaves an empty placeholder
/// file at `pipewire-0` when the socket isn't granted, so existence isn't enough.)
pub(crate) fn find_socket(root: &SystemRoot, name: &str) -> Option<String> {
    socket_dirs()
        .into_iter()
        .map(|d| format!("{d}/{name}"))
        .find(|s| root.is_socket(s))
}

/// Why there is no socket. A Flatpak shows the socket only when `permission` is granted, so the
/// answer is in `/.flatpak-info`. In a snap the sockets are visible whatever the plugs, and outside
/// a sandbox nothing hides them: there a missing socket means no server.
fn no_socket_reason(root: &SystemRoot, permission: &str) -> UnknownReason {
    match root.read_string("/.flatpak-info") {
        Ok(info) => {
            let (_, missing) = crate::sandbox::flatpak(&info);
            if missing.iter().any(|g| g.permission == permission) {
                UnknownReason::NotGranted
            } else {
                UnknownReason::ServiceNotRunning
            }
        }
        // In a Flatpak, but what it was granted can't be read.
        Err(_) if root.exists("/.flatpak-info") => UnknownReason::NotExposed,
        Err(_) => UnknownReason::ServiceNotRunning,
    }
}

/// The PipeWire socket to connect to, if the passive rules allow it.
pub fn pipewire(root: &SystemRoot) -> Result<String, Skip> {
    let socket = match std::env::var("PIPEWIRE_REMOTE").ok() {
        Some(r) if r.starts_with('/') => root.is_socket(&r).then_some(r),
        Some(r) => find_socket(root, &r),
        None => find_socket(root, "pipewire-0"),
    };
    let Some(socket) = socket else {
        return Err(Skip {
            reason: no_socket_reason(root, "--filesystem=xdg-run/pipewire-0"),
            detail: "no PipeWire socket".into(),
        });
    };
    if sandboxed(root) || process_running(root, &["pipewire"]) {
        Ok(socket)
    } else {
        Err(Skip {
            reason: UnknownReason::ServiceNotRunning,
            detail: format!("{socket} exists but no pipewire process runs; not starting it"),
        })
    }
}

/// Whether the PulseAudio client may connect, and to which server (`None`: `PULSE_SERVER`).
pub fn pulse(root: &SystemRoot) -> Result<Option<String>, Skip> {
    if std::env::var_os("PULSE_SERVER").is_some() {
        return Ok(None);
    }
    let Some(socket) = find_socket(root, "pulse/native") else {
        return Err(Skip {
            reason: no_socket_reason(root, "--socket=pulseaudio"),
            detail: "no PulseAudio socket".into(),
        });
    };
    if sandboxed(root) || process_running(root, &["pulseaudio", "pipewire-pulse"]) {
        Ok(Some(format!("unix:{socket}")))
    } else {
        Err(Skip {
            reason: UnknownReason::ServiceNotRunning,
            detail: format!(
                "{socket} exists but no pulseaudio or pipewire-pulse process runs; not starting it"
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_socket_is_a_permission_problem_only_where_one_hides_it() {
        let reason = |fixture: &str, permission: &str| {
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures")
                .join(fixture);
            no_socket_reason(&SystemRoot::fixture(dir).unwrap(), permission)
        };
        let (pulse, pw) = ("--socket=pulseaudio", "--filesystem=xdg-run/pipewire-0");
        // Granted, and still no socket: the server isn't running.
        assert_eq!(
            reason("synthetic-flatpak-minimal", pulse),
            UnknownReason::ServiceNotRunning
        );
        assert_eq!(
            reason("synthetic-flatpak-minimal", pw),
            UnknownReason::NotGranted
        );
        assert_eq!(
            reason("synthetic-flatpak-no-audio", pulse),
            UnknownReason::NotGranted
        );
        // Snap sockets are visible whatever the plugs.
        assert_eq!(
            reason("synthetic-snap-jack", pulse),
            UnknownReason::ServiceNotRunning
        );
    }
}
