// SPDX-License-Identifier: LGPL-2.1-or-later
//! Why something was refused: the sandbox, or this account's permissions.
//!
//! The reason decides what the user is told to do, so the two must not be mixed up. For a file, the
//! permissions are evaluated the way the kernel does (mode bits and POSIX ACL): refused although they
//! allow it means a security module stands in the way, such as a strict snap's AppArmor profile, and
//! that is `not_granted`. Anything else is `permission_denied`. The check is InputCaps' (its `evdev.rs`,
//! LGPL-2.1-or-later). Nothing is opened for it.

use audiocaps_model::UnknownReason;

use crate::root::SystemRoot;

/// Read access.
pub(crate) const READ: u16 = 4;
/// Read and write access, as alsa-lib opens its device nodes.
pub(crate) const READ_WRITE: u16 = 6;

/// Why `path` was refused when it was opened for `want`. A capture doesn't hold the permissions, so
/// there the answer comes from whether it was made in a sandbox.
pub(crate) fn refused(root: &SystemRoot, path: &str, want: u16) -> UnknownReason {
    let sandbox = match root {
        SystemRoot::Live => permissions_allow(path, want),
        SystemRoot::Fixture(f) => f.manifest().sandbox.snap || root.exists("/.flatpak-info"),
    };
    if sandbox {
        UnknownReason::NotGranted
    } else {
        UnknownReason::PermissionDenied
    }
}

/// Why a D-Bus call failed: a refusal by the bus (or by the sandbox in front of it), or `other`.
#[cfg(target_os = "linux")]
pub(crate) fn bus_reason(message: &str, other: UnknownReason) -> UnknownReason {
    bus_reason_in(crate::servers::sandboxed(&SystemRoot::Live), message, other)
}

/// Why the system bus can't be reached: hidden by a sandbox, or not running.
#[cfg(target_os = "linux")]
pub(crate) fn no_bus(message: &str) -> UnknownReason {
    let other = if crate::servers::sandboxed(&SystemRoot::Live) {
        UnknownReason::NotGranted
    } else {
        UnknownReason::ServiceNotRunning
    };
    bus_reason(message, other)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn bus_reason_in(sandboxed: bool, message: &str, other: UnknownReason) -> UnknownReason {
    let refused = ["AccessDenied", "Permission denied"]
        .iter()
        .any(|m| message.contains(m));
    match (refused, sandboxed) {
        (true, true) => UnknownReason::NotGranted,
        (true, false) => UnknownReason::PermissionDenied,
        (false, _) => other,
    }
}

#[cfg(not(target_os = "linux"))]
fn permissions_allow(_: &str, _: u16) -> bool {
    false
}

/// Whether the file permissions let this process open `path` for `want`.
#[cfg(target_os = "linux")]
fn permissions_allow(path: &str, want: u16) -> bool {
    use nix::unistd::{getegid, geteuid, getgroups};
    use std::os::unix::fs::MetadataExt;
    let Ok(st) = std::fs::metadata(path) else {
        return false;
    };
    let mut groups: Vec<u32> = getgroups()
        .unwrap_or_default()
        .iter()
        .map(|g| g.as_raw())
        .collect();
    groups.push(getegid().as_raw());
    let overflow = std::fs::read_to_string("/proc/sys/kernel/overflowgid")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(65534);
    mapped(&mut groups, overflow);
    allows(
        want,
        (st.mode(), st.uid(), st.gid()),
        geteuid().as_raw(),
        &groups,
        read_acl(path).as_deref(),
    )
}

/// `system.posix_acl_access` as (tag, permissions, id) entries, when the file has one.
#[cfg(target_os = "linux")]
fn read_acl(path: &str) -> Option<Vec<(u16, u16, u32)>> {
    let c = std::ffi::CString::new(path).ok()?;
    let mut buf = [0u8; 512];
    // SAFETY: `c` and the name are NUL-terminated; `buf` is writable for its full length.
    #[allow(unsafe_code)]
    let n = unsafe {
        nix::libc::getxattr(
            c.as_ptr(),
            c"system.posix_acl_access".as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    parse_acl(buf.get(..usize::try_from(n).ok()?)?)
}

/// Drops the overflow id. In a user namespace (Flatpak's bubblewrap) every group that isn't mapped
/// shows as that id, the account's and the file's alike, so a match on it says nothing. Such a
/// refusal is then the account's: a Flatpak without the device doesn't have the node at all.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn mapped(groups: &mut Vec<u32>, overflow: u32) {
    groups.retain(|g| *g != overflow);
}

/// Version 2 header, then 8-byte entries: tag u16, permissions u16, id u32 (little-endian).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_acl(b: &[u8]) -> Option<Vec<(u16, u16, u32)>> {
    let (head, rest) = b.split_first_chunk::<4>()?;
    if u32::from_le_bytes(*head) != 2 {
        return None;
    }
    Some(
        rest.as_chunks::<8>()
            .0
            .iter()
            .map(|e| {
                (
                    u16::from_le_bytes([e[0], e[1]]),
                    u16::from_le_bytes([e[2], e[3]]),
                    u32::from_le_bytes([e[4], e[5], e[6], e[7]]),
                )
            })
            .collect(),
    )
}

/// The kernel's permission check: owner, named users, groups, other; the ACL mask limits named users
/// and every group. `file` is (mode, owner, group).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn allows(
    want: u16,
    file: (u32, u32, u32),
    uid: u32,
    groups: &[u32],
    acl: Option<&[(u16, u16, u32)]>,
) -> bool {
    const USER: u16 = 0x02;
    const GROUP_OBJ: u16 = 0x04;
    const GROUP: u16 = 0x08;
    const MASK: u16 = 0x10;
    let (mode, owner, group) = file;
    let bits = |shift: u32| ((mode >> shift) & 0o7) as u16;
    let ok = |perm: u16| perm & want == want;
    if uid == 0 {
        return true;
    }
    if uid == owner {
        return ok(bits(6));
    }
    let Some(acl) = acl else {
        return ok(bits(if groups.contains(&group) { 3 } else { 0 }));
    };
    let mask = acl.iter().find(|e| e.0 == MASK).map_or(0o7, |e| e.1);
    if let Some(e) = acl.iter().find(|e| e.0 == USER && e.2 == uid) {
        return ok(e.1 & mask);
    }
    // With an ACL the mode's group bits show the mask; the group's own are the GROUP_OBJ entry.
    let group_obj = acl
        .iter()
        .find(|e| e.0 == GROUP_OBJ)
        .map_or(bits(3), |e| e.1);
    let mut mine = acl
        .iter()
        .filter(|e| e.0 == GROUP && groups.contains(&e.2))
        .map(|e| e.1)
        .chain(groups.contains(&group).then_some(group_obj))
        .peekable();
    if mine.peek().is_some() {
        return mine.any(|p| ok(p & mask));
    }
    ok(bits(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_check_follows_the_kernel() {
        // A sound node: root:audio (29), rw for both, nothing for others.
        let node = (0o20660, 0, 29);
        assert!(allows(READ_WRITE, node, 1000, &[1000, 29], None));
        assert!(!allows(READ, node, 1000, &[1000], None));
        assert!(allows(READ_WRITE, node, 0, &[0], None), "root");
        // The seat's ACL: user 1000 rw, the group rw, mask rw.
        let acl = [
            (0x01, 6, u32::MAX),
            (0x02, 6, 1000),
            (0x04, 6, u32::MAX),
            (0x10, 6, u32::MAX),
            (0x20, 0, u32::MAX),
        ];
        assert!(allows(READ_WRITE, node, 1000, &[1000], Some(&acl)));
        assert!(!allows(READ, node, 1001, &[1001], Some(&acl)));
        // The mask limits a named user; write is refused, read isn't.
        let masked = [(0x02, 6, 1000), (0x04, 6, u32::MAX), (0x10, 4, u32::MAX)];
        assert!(allows(READ, node, 1000, &[1000], Some(&masked)));
        assert!(!allows(READ_WRITE, node, 1000, &[1000], Some(&masked)));
        // A group that matches but doesn't allow never falls through to "other".
        let world = (0o20606, 0, 29);
        assert!(!allows(READ, world, 1000, &[29], None));
        assert!(allows(READ, world, 1000, &[1000], None));
        // World-readable files (`/proc`, `/sys`): a refusal there is the sandbox's.
        assert!(allows(READ, (0o100444, 0, 0), 1000, &[1000], None));
    }

    #[test]
    fn an_unmapped_group_is_no_match() {
        // As seen in a Flatpak: the node belongs to an unmapped owner and group, and so do all of
        // the account's groups but its own.
        const OVERFLOW: u32 = 65534;
        let node = (0o20660, OVERFLOW, OVERFLOW);
        let acl = [
            (0x04, 6, u32::MAX),
            (0x08, 6, OVERFLOW),
            (0x10, 6, u32::MAX),
        ];
        let mut groups = vec![OVERFLOW, OVERFLOW, 1000];
        assert!(allows(READ, node, 1000, &groups, None), "the wrong match");
        mapped(&mut groups, OVERFLOW);
        assert_eq!(groups, [1000]);
        assert!(!allows(READ, node, 1000, &groups, None));
        assert!(!allows(READ, node, 1000, &groups, Some(&acl)));
        // The seat's ACL names the account itself, which is mapped.
        let seat = [(0x02, 6, 1000), (0x04, 6, u32::MAX), (0x10, 6, u32::MAX)];
        assert!(allows(READ_WRITE, node, 1000, &groups, Some(&seat)));
    }

    #[test]
    fn acls_parse() {
        let mut b = 2u32.to_le_bytes().to_vec();
        b.extend([2, 0, 6, 0]);
        b.extend(1000u32.to_le_bytes());
        assert_eq!(parse_acl(&b), Some(vec![(2, 6, 1000)]));
        assert_eq!(parse_acl(&[3, 0, 0, 0]), None);
        assert_eq!(parse_acl(&[2, 0]), None);
    }

    #[test]
    fn a_bus_refusal_is_the_sandbox_only_inside_one() {
        let e = "org.freedesktop.DBus.Error.AccessDenied: rule";
        let r = |sandboxed, m| bus_reason_in(sandboxed, m, UnknownReason::ServiceNotRunning);
        assert_eq!(r(true, e), UnknownReason::NotGranted);
        assert_eq!(r(false, e), UnknownReason::PermissionDenied);
        assert_eq!(
            r(false, "No such file or directory"),
            UnknownReason::ServiceNotRunning
        );
    }
}
