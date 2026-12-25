// SPDX-License-Identifier: LGPL-2.1-or-later
//! The PulseAudio client off Linux: there is no PulseAudio, so a session can't exist.

use std::time::Duration;

use super::ServerDump;

/// A live connection; it can't be made off Linux, so the type has no values.
pub enum PulseSession {}

impl PulseSession {
    /// Always fails off Linux.
    pub fn connect(_server: Option<&str>) -> Result<Self, String> {
        Err("PulseAudio exists only on Linux".into())
    }

    /// Never called: no session exists.
    pub fn step(&mut self, _slice: Duration) -> Result<bool, String> {
        match *self {}
    }

    /// Never called: no session exists.
    pub fn dump(&self) -> ServerDump {
        match *self {}
    }

    /// Never called: no session exists.
    pub fn subscribe(&mut self) {
        match *self {}
    }

    /// Never called: no session exists.
    pub fn pump(&mut self) -> Result<(), String> {
        match *self {}
    }

    /// Never called: no session exists.
    pub fn refresh(&mut self) {
        match *self {}
    }

    /// Never called: no session exists.
    pub fn take_changed(&self) -> bool {
        match *self {}
    }
}
