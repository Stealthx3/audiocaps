// SPDX-License-Identifier: LGPL-2.1-or-later
//! The PipeWire client off Linux: there is no PipeWire, so a session can't exist.

use std::time::Duration;

use super::ServerDump;

/// A live connection; it can't be made off Linux, so the type has no values.
pub enum PwSession {}

impl PwSession {
    /// Always fails off Linux.
    pub fn connect(_socket: &str) -> Result<Self, String> {
        Err("PipeWire exists only on Linux".into())
    }

    /// Never called: no session exists.
    pub fn step(&mut self, _slice: Duration) -> Result<bool, String> {
        match *self {}
    }

    /// Never called: no session exists.
    pub fn take_changed(&self) -> bool {
        match *self {}
    }

    /// Never called: no session exists.
    pub fn dump(&self) -> ServerDump {
        match *self {}
    }
}
