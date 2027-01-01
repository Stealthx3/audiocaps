// SPDX-License-Identifier: LGPL-2.1-or-later
//! Over SSH with X11 forwarding, libpulse connects to the X server while it creates a context. The X
//! server here is a socket of the test; neither X11 nor PulseAudio has to run. Each case runs in a
//! process of its own, because it needs environment variables and, in one, the default `SIGPIPE`.
//! That libXau is never entered twice is checked by `scripts/gate-threads.sh`.
#![cfg(target_os = "linux")]
#![allow(unsafe_code)]

use std::os::unix::net::UnixListener;
use std::process::Command;
use std::time::{Duration, Instant};

use audiocaps_backends::server::pulse_live::PulseSession;

const SOCKET: &str = "AUDIOCAPS_TEST_X11_SOCKET";
const SLICE: Duration = Duration::from_millis(2);

/// Runs the ignored test `role` of this file in a process of its own, for 30 s at most.
fn run(role: &str, display: u32) {
    let dir = "/tmp/.X11-unix";
    std::fs::create_dir_all(dir).unwrap();
    // Displays no real server uses.
    let display = 10_000 + display * 100_000 + std::process::id() % 100_000;
    let socket = format!("{dir}/X{display}");
    let out = Command::new("timeout")
        .args(["-s", "KILL", "30"])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", role, "--ignored", "--nocapture"])
        .env("SSH_CONNECTION", "test")
        .env("DISPLAY", format!(":{display}"))
        .env("PULSE_SERVER", "unix:/nonexistent/pulse")
        .env_remove("XAUTHORITY")
        .env(SOCKET, &socket)
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&socket);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && text.contains("1 passed"),
        "{role}: {}\n{text}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn listen() -> Option<UnixListener> {
    Some(UnixListener::bind(std::env::var_os(SOCKET)?).unwrap())
}

/// Steps `session` until it ends or `limit` is over. No step may take much longer than its slice.
fn steps(session: &mut PulseSession, limit: Duration) -> Option<Result<bool, String>> {
    let start = Instant::now();
    while start.elapsed() < limit {
        let step = Instant::now();
        let r = session.step(SLICE);
        assert!(
            step.elapsed() < Duration::from_millis(500),
            "a step blocked"
        );
        if r != Ok(false) {
            return Some(r);
        }
    }
    None
}

#[test]
fn a_silent_x_server_does_not_hold_up_the_probe() {
    run("child_silent", 1);
}

#[test]
#[ignore = "run by a_silent_x_server_does_not_hold_up_the_probe"]
fn child_silent() {
    let Some(x) = listen() else { return };
    let connect = || PulseSession::connect(None).unwrap();
    let mut first = connect();
    assert_eq!(steps(&mut first, Duration::from_millis(200)), None);
    // The next one waits for the first one's turn, and keeps its deadline too.
    let mut second = connect();
    assert_eq!(steps(&mut second, Duration::from_millis(200)), None);
    drop(first);
    assert_eq!(steps(&mut second, Duration::from_millis(50)), None);
    // Exactly one connection was made; when it ends, the second session gets its turn.
    x.set_nonblocking(true).unwrap();
    let held = x.accept().expect("libpulse connected to the X server");
    assert!(x.accept().is_err(), "two connections at once");
    drop(held);
    drop(x);
    let end = steps(&mut second, Duration::from_secs(10)).expect("the turn was given back");
    assert!(end.is_err(), "no PulseAudio server runs: {end:?}");
}

#[test]
fn an_x_server_that_hangs_up_does_not_end_the_app() {
    run("child_hang_up", 2);
}

#[test]
#[ignore = "run by an_x_server_that_hangs_up_does_not_end_the_app"]
fn child_hang_up() {
    use nix::sys::signal::{SigHandler, SigSet, Signal, signal};
    let Some(x) = listen() else { return };
    // Rust programs ignore SIGPIPE; most apps don't.
    // SAFETY: the default action runs no code of ours.
    unsafe { signal(Signal::SIGPIPE, SigHandler::SigDfl) }.unwrap();
    std::thread::spawn(move || {
        for connection in x.incoming() {
            drop(connection);
        }
    });
    for _ in 0..200 {
        let mut s = PulseSession::connect(None).unwrap();
        let end = steps(&mut s, Duration::from_secs(10)).expect("it ends");
        assert!(end.is_err(), "no PulseAudio server runs: {end:?}");
    }
    let mask = SigSet::thread_get_mask().unwrap();
    assert!(!mask.contains(Signal::SIGPIPE), "the app's mask changed");
}
