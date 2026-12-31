// SPDX-License-Identifier: LGPL-2.1-or-later
//! Sandbox permissions: what a Flatpak or Snap app was granted, and which permissions it lacks,
//! with the layers each one hides and the exact fix.
//!
//! - Flatpak: read from `/.flatpak-info` (`[Context]` sockets, devices, filesystems and the
//!   `[System Bus Policy]`).
//! - Snap: a library can't run `snapctl`, so connected plugs are inferred from what the snap can
//!   reach (the PulseAudio and PipeWire sockets, `/proc/asound`, EDID files, `/sys/module`). They are
//!   reported with inferred confidence. A plug counts as missing only when something was refused:
//!   "permission denied" on a file here, or a refused connection, which the server backends report.
//!   A source that isn't there (no server, no sound card) says nothing about the plug. The `bluez`
//!   plug is judged from the BlueZ backend's result.

use std::io;

use audiocaps_model::{LayerKind, PermissionGap};

use crate::root::SystemRoot;

/// Granted permission lines and missing permissions of a Flatpak app.
pub(crate) fn flatpak(info: &str) -> (Vec<String>, Vec<PermissionGap>) {
    let mut section = "";
    let mut app = "<app-id>".to_string();
    let mut sockets: Vec<String> = vec![];
    let mut filesystems: Vec<String> = vec![];
    let mut system_bus: Vec<String> = vec![];
    let mut granted = vec![];
    for line in info.lines() {
        let t = line.trim();
        if let Some(s) = t.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = match s {
                "Application" => "app",
                "Context" => "context",
                "System Bus Policy" => "system-bus",
                _ => "",
            };
            continue;
        }
        let Some((k, v)) = t.split_once('=') else {
            continue;
        };
        let list = || -> Vec<String> {
            v.split(';')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(String::from)
                .collect()
        };
        match (section, k.trim()) {
            ("app", "name") => app = v.trim().to_string(),
            ("context", "sockets") => {
                sockets = list();
                granted.push(t.to_string());
            }
            ("context", "devices") => granted.push(t.to_string()),
            ("context", "filesystems") => {
                filesystems = list();
                granted.push(t.to_string());
            }
            ("system-bus", name) => {
                system_bus.push(name.to_string());
                granted.push(format!("system-talk-name={name}"));
            }
            _ => {}
        }
    }
    let has = |l: &[String], x: &str| l.iter().any(|y| y == x || y.starts_with(&format!("{x}:")));
    let fix =
        |arg: &str| format!("flatpak override --user {arg} {app} (packagers: finish-args {arg})");
    let mut missing = vec![];
    if !has(&sockets, "pulseaudio") {
        missing.push(PermissionGap {
            permission: "--socket=pulseaudio".into(),
            layers: vec![LayerKind::SoundServer, LayerKind::AlsaUserspace],
            fix: fix("--socket=pulseaudio"),
            required: true,
        });
    }
    if !filesystems
        .iter()
        .any(|f| f.starts_with("xdg-run/pipewire-0"))
    {
        missing.push(PermissionGap {
            permission: "--filesystem=xdg-run/pipewire-0".into(),
            layers: vec![LayerKind::SoundServer],
            fix: fix("--filesystem=xdg-run/pipewire-0"),
            required: false,
        });
    }
    if !system_bus.iter().any(|n| n == "org.bluez") {
        missing.push(PermissionGap {
            permission: "--system-talk-name=org.bluez".into(),
            layers: vec![LayerKind::Wireless],
            fix: fix("--system-talk-name=org.bluez"),
            required: false,
        });
    }
    (granted, missing)
}

/// The snap's name as `snap connect` wants it, or `None` outside a snap: `SNAP_INSTANCE_NAME`
/// first, so a parallel install (`player_beta`) is named correctly, then `SNAP_NAME`.
pub(crate) fn snap_name() -> Option<String> {
    pick_snap_name(|k| std::env::var(k).ok())
}

fn pick_snap_name(get: impl Fn(&str) -> Option<String>) -> Option<String> {
    get("SNAP_INSTANCE_NAME").or_else(|| get("SNAP_NAME"))
}

/// What reading a file says about the plug that opens it: read means connected, "permission
/// denied" means missing, and anything else (such as "not found") says nothing.
fn plug_from<T>(read: &io::Result<T>) -> Option<bool> {
    match read {
        Ok(_) => Some(true),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Some(false),
        Err(_) => None,
    }
}

/// Inferred connected plugs and missing plugs of a Snap app.
pub(crate) fn snap(root: &SystemRoot) -> (Vec<String>, Vec<PermissionGap>) {
    let name = snap_name().unwrap_or_else(|| "<snap>".into());
    // Sockets are visible whatever the plugs: a missing one means no server runs, and a refused
    // connection (assemble's `live_presence`) is what shows a missing plug.
    let sock = |p: &str| crate::server::presence::find_socket(root, p).map(|_| true);
    let fix = |plug: &str| format!("snap connect {name}:{plug}");
    let mut connected = vec![];
    let mut missing = vec![];
    let mut check = |ok: Option<bool>, plug: &str, layers: Vec<LayerKind>, required: bool| match ok
    {
        Some(true) => connected.push(plug.to_string()),
        Some(false) => missing.push(PermissionGap {
            permission: plug.into(),
            layers,
            fix: fix(plug),
            required,
        }),
        None => {}
    };
    let live = matches!(root, SystemRoot::Live);
    check(
        live.then(|| sock("pulse/native")).flatten(),
        "audio-playback",
        vec![LayerKind::SoundServer],
        true,
    );
    check(
        live.then(|| sock("pipewire-0")).flatten(),
        "pipewire",
        vec![LayerKind::SoundServer],
        false,
    );
    // /dev/snd is visible in every snap (the device cgroup blocks it); the alsa plug's AppArmor
    // rules are what open /proc/asound.
    check(
        live.then(|| plug_from(&root.read("/proc/asound/cards")))
            .flatten(),
        "alsa",
        vec![LayerKind::AlsaUserspace],
        false,
    );
    // /sys/class/sound lists without any plug; hardware-observe is what opens device attributes
    // such as the DRM connectors' EDID (the sink chain). Unknown when there is no connector.
    let edid = root.read_dir("/sys/class/drm").ok().and_then(|es| {
        es.iter()
            .filter(|e| e.name.starts_with("card") && e.name.contains('-'))
            .map(|e| format!("/sys/class/drm/{}/edid", e.name))
            .find(|p| root.exists(p))
    });
    check(
        live.then_some(edid)
            .flatten()
            .and_then(|p| plug_from(&root.read(&p))),
        "hardware-observe",
        vec![LayerKind::HostHardware, LayerKind::SinkChain],
        false,
    );
    // Driver parameters (power saving, model quirks) under /sys/module.
    check(
        live.then(|| plug_from(&root.read_dir("/sys/module")))
            .flatten(),
        "kernel-module-observe",
        vec![LayerKind::KernelDriver],
        false,
    );
    (connected, missing)
}

/// The gap for the `bluez` plug, when the BlueZ backend was refused inside a snap.
pub(crate) fn snap_bluez_gap() -> PermissionGap {
    snap_gap("bluez", vec![LayerKind::Wireless], false)
}

/// The gap for a snap plug a backend was refused for.
pub(crate) fn snap_gap(plug: &str, layers: Vec<LayerKind>, required: bool) -> PermissionGap {
    let name = snap_name().unwrap_or_else(|| "<snap>".into());
    PermissionGap {
        permission: plug.into(),
        layers,
        fix: format!("snap connect {name}:{plug}"),
        required,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_refusal_means_a_missing_plug() {
        let err = |k: io::ErrorKind| plug_from::<()>(&Err(k.into()));
        assert_eq!(plug_from(&Ok(())), Some(true));
        assert_eq!(err(io::ErrorKind::PermissionDenied), Some(false));
        // No sound card, no server: nothing to reach, so no claim about the plug.
        assert_eq!(err(io::ErrorKind::NotFound), None);
        assert_eq!(err(io::ErrorKind::InvalidData), None);
    }

    #[test]
    fn a_parallel_install_is_named_by_its_instance() {
        let pick = |vars: &[(&str, &str)]| {
            pick_snap_name(|k| {
                vars.iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| (*v).to_string())
            })
        };
        let both = [
            ("SNAP_NAME", "player"),
            ("SNAP_INSTANCE_NAME", "player_beta"),
        ];
        assert_eq!(pick(&both).as_deref(), Some("player_beta"));
        assert_eq!(pick(&both[..1]).as_deref(), Some("player"));
        assert_eq!(pick(&[]), None);
    }

    #[test]
    fn flatpak_minimal_and_full() {
        let minimal = "[Application]\nname=org.example.Player\n\n[Context]\nshared=network;ipc;\nsockets=x11;wayland;pulseaudio;\n";
        let (g, m) = flatpak(minimal);
        assert!(g.iter().any(|x| x.contains("pulseaudio")));
        let perms: Vec<_> = m.iter().map(|x| x.permission.as_str()).collect();
        assert_eq!(
            perms,
            [
                "--filesystem=xdg-run/pipewire-0",
                "--system-talk-name=org.bluez"
            ]
        );
        assert!(m.iter().all(|x| !x.required));
        assert!(m[0].fix.contains("org.example.Player"));
        let full = "[Application]\nname=a.b\n[Context]\nsockets=pulseaudio;\nfilesystems=xdg-run/pipewire-0:ro;\n[System Bus Policy]\norg.bluez=talk\n";
        assert!(flatpak(full).1.is_empty());
        let none = "[Application]\nname=a.b\n[Context]\nsockets=wayland;\n";
        let m = flatpak(none).1;
        assert!(m[0].required && m[0].permission == "--socket=pulseaudio");
        assert!(m[0].layers.contains(&LayerKind::AlsaUserspace));
    }
}
