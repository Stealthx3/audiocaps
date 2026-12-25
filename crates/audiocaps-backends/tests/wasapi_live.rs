// SPDX-License-Identifier: LGPL-2.1-or-later
//! The live WASAPI reader on the machine running the tests. CI's Windows runners have no audio
//! device, so this checks that a read always finishes with a well-formed dump, whatever exists.
#![cfg(windows)]

use audiocaps_backends::wasapi::dump::{Answer, EndpointState, FORMAT, WasapiDump};
use audiocaps_backends::wasapi::live::{ReadOptions, read_live};
use audiocaps_backends::wasapi::matrix;

#[test]
fn a_live_read_finishes_and_serializes() {
    let d = read_live(&ReadOptions::all());
    assert_eq!(d.format, FORMAT);
    assert!(d.os.as_ref().is_some_and(|o| !o.build.is_empty()), "{d:?}");
    assert!(d.app_container.is_some());
    let json = serde_json::to_string(&d).unwrap();
    let back: WasapiDump = serde_json::from_str(&json).unwrap();
    assert_eq!(back, d);
    for e in &d.endpoints {
        assert!(!e.id.is_empty());
        if e.state == EndpointState::Active && !e.shared.is_empty() {
            assert_eq!(e.shared.len(), matrix::lpcm().len());
            assert_eq!(
                e.exclusive.len(),
                matrix::lpcm().len() + matrix::passthrough().len()
            );
        } else {
            // Inactive endpoints are never activated, so no format was asked.
            assert!(e.shared.is_empty() && e.exclusive.is_empty());
        }
        assert!(
            e.exclusive
                .iter()
                .all(|a| !matches!(a.answer, Answer::Closest { .. }))
        );
    }
}

#[test]
fn a_narrow_read_leaves_out_what_was_not_asked() {
    let d = read_live(&ReadOptions::default());
    assert!(d.monitors.is_empty());
    for e in &d.endpoints {
        assert!(e.shared.is_empty() && e.exclusive.is_empty() && e.jacks.is_empty());
        assert!(e.sink.is_none() && e.adapter.is_none());
    }
}
