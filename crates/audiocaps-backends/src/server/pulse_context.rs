// SPDX-License-Identifier: LGPL-2.1-or-later
//! Creates the PulseAudio context without letting X11 hurt the app.
//!
//! In a session over SSH with X11 forwarding (`SSH_CONNECTION` and `DISPLAY` both set),
//! `pa_context_new` connects to the X server to read the PulseAudio server's address and cookie.
//! libpulse has no setting against it. Three things can go wrong there:
//!
//! - The X server doesn't answer, and the call blocks. So it runs on a thread of its own, and the
//!   session asks for the result in steps, like for anything else.
//! - libXau keeps the path of `.Xauthority` in one buffer and replaces it without a lock: two first
//!   connections at once write to freed memory. So only one such thread runs at a time; a session
//!   that has to wait for it keeps its own deadline. X11 connections the app makes itself can't be
//!   covered from here.
//! - The X server hangs up, and libxcb, which writes without `MSG_NOSIGNAL`, raises `SIGPIPE`. So the
//!   thread blocks that signal. It is sent to the thread that wrote, and is gone when the thread ends;
//!   the app's threads and handlers are left alone.
#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::Duration;

use libpulse_binding as pa;
use nix::sys::signal::{SigSet, Signal};
use pa::context::Context;
use pa::mainloop::standard::Mainloop;
use pa::proplist::Proplist;

/// A main loop and the one context on it, not connected yet.
pub(super) struct Created {
    pub(super) mainloop: Mainloop,
    pub(super) context: Context,
}

/// Whether `pa_context_new` will connect to the X server (`pa_client_conf_from_x11`).
fn asks_x11() -> bool {
    std::env::var_os("SSH_CONNECTION").is_some()
        && std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty())
}

fn create() -> Result<Created, String> {
    let mainloop = Mainloop::new().ok_or("pa_mainloop_new failed")?;
    let mut props = Proplist::new().ok_or("pa_proplist_new failed")?;
    let _ = props.set_str(pa::proplist::properties::APPLICATION_NAME, "audiocaps");
    let context = Context::new_with_proplist(&mainloop, "audiocaps", &props)
        .ok_or("pa_context_new failed")?;
    Ok(Created { mainloop, context })
}

/// [`Created`] on its way from the thread that made it.
pub(super) struct Handover(Created);

// SAFETY: a standard main loop and its context have no thread affinity; they must only not be used by
// two threads at once. Every reference to them, the bindings' own `Rc`s included, is inside `Created`,
// and the thread that made it keeps none.
unsafe impl Send for Handover {}

/// Set while a thread of ours may be connected to X11.
static BUSY: AtomicBool = AtomicBool::new(false);

/// Owns [`BUSY`]; also gives it back when the thread panics or never starts.
struct Turn;

impl Turn {
    fn take() -> Option<Self> {
        // Not `then_some`: that would make a `Self` in any case, and dropping it ends the other's turn.
        (!BUSY.swap(true, Ordering::Acquire)).then(|| Self)
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

/// A context being created. Dropping it leaves a running thread to finish by itself.
pub(super) enum Creation {
    /// No X11 involved: created by the first [`Creation::poll`].
    Direct,
    /// Waits for another thread's turn to end.
    Waiting,
    Running(Receiver<Result<Handover, String>>),
}

impl Creation {
    pub(super) fn new() -> Self {
        if asks_x11() {
            Self::Waiting
        } else {
            Self::Direct
        }
    }

    /// Waits up to `slice`; `None` while the context isn't there yet.
    pub(super) fn poll(&mut self, slice: Duration) -> Result<Option<Created>, String> {
        if matches!(self, Self::Direct) {
            return create().map(Some);
        }
        if matches!(self, Self::Waiting) {
            let Some(turn) = Turn::take() else {
                std::thread::sleep(slice);
                return Ok(None);
            };
            let (tx, rx) = channel();
            std::thread::Builder::new()
                .name("audiocaps-pulse".into())
                .spawn(move || {
                    let mut pipe = SigSet::empty();
                    pipe.add(Signal::SIGPIPE);
                    let created = pipe
                        .thread_block()
                        .map_err(|e| e.to_string())
                        .and_then(|()| create());
                    drop(turn);
                    let _ = tx.send(created.map(Handover));
                })
                .map_err(|e| e.to_string())?;
            *self = Self::Running(rx);
        }
        let Self::Running(rx) = self else {
            return Ok(None);
        };
        match rx.recv_timeout(slice) {
            Ok(created) => created.map(|h| Some(h.0)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err("pa_context_new failed".into()),
        }
    }
}
