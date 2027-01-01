// SPDX-License-Identifier: LGPL-2.1-or-later
//! Reading the ALSA configuration while other code in the process uses ALSA. alsa-lib shares one
//! configuration tree per process and loads parts of it on the first open. AudioCaps 1.1.6 saved
//! that tree while the app, or another AudioCaps context, could be changing it.
//!
//! Needs no sound card: the PCMs are of type `null`, and their definitions load lazily, as those
//! of `cards` do. Each case runs in processes of its own, because the tree is shared by a process
//! and `ALSA_CONFIG_PATH` must be set before it starts.
#![cfg(target_os = "linux")]

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Barrier};

use alsa::{Direction, PCM};
use audiocaps_backends::alsa::live::read_config;

const ROLE: &str = "AUDIOCAPS_TEST_ALSA_CONFIG";
const LAZY: usize = 300;
const LOADED: &str = "loaded_on_first_open";

struct Config(PathBuf);

impl Config {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("audiocaps-alsa-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fields: String = (0..40)
            .map(|i| format!("hint.{LOADED}_{i} \"text {i}\"\n"))
            .collect();
        std::fs::write(
            dir.join("lazy.conf"),
            format!("x {{\n type null\n {fields} }}\n"),
        )
        .unwrap();
        let main: String = (0..LAZY)
            .map(|i| {
                format!(
                    "lazy{i}.@hooks [ {{ func load files [ \"{}\" ] errors false }} ]\n",
                    dir.join("lazy.conf").display()
                )
            })
            .collect();
        std::fs::write(dir.join("alsa.conf"), main).unwrap();
        Self(dir)
    }

    /// Runs the ignored test `role` of this file in a process of its own.
    fn run(&self, role: &str) -> Result<(), String> {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", role, "--ignored", "--nocapture"])
            .env("ALSA_CONFIG_PATH", self.0.join("alsa.conf"))
            .env(ROLE, "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        if out.status.success() && text.contains("1 passed") {
            return Ok(());
        }
        Err(format!(
            "{role}: {}\n{text}\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        ))
    }
}

impl Drop for Config {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An open by name, as an app does it.
fn open(i: usize) {
    PCM::new(&format!("lazy{i}.x"), Direction::Playback, true).expect("a null PCM opens");
}

/// Every definition is still pending, and none was lost or cut short.
fn assert_as_loaded(text: &str) {
    assert!(!text.contains(LOADED), "lazily loaded parts in the text");
    assert_eq!(text.matches("@hooks").count(), LAZY);
    audiocaps_parse::alsa_conf::parse(text).expect("the saved text parses");
}

#[test]
fn an_open_before_the_read_leaves_the_text_alone() {
    Config::new("order").run("child_open_first").unwrap();
}

#[test]
#[ignore = "run by an_open_before_the_read_leaves_the_text_alone"]
fn child_open_first() {
    if std::env::var_os(ROLE).is_none() {
        return;
    }
    open(0);
    assert_as_loaded(&read_config().unwrap());
    open(1);
    assert_as_loaded(&read_config().unwrap());
}

#[test]
fn other_threads_may_open_alsa_during_the_read() {
    let config = Config::new("threads");
    let failed: Vec<String> = (0..40)
        .filter_map(|_| config.run("child_threads").err())
        .collect();
    assert!(
        failed.is_empty(),
        "{} of 40 processes failed; the first:\n{}",
        failed.len(),
        failed[0]
    );
}

#[test]
#[ignore = "run by other_threads_may_open_alsa_during_the_read"]
fn child_threads() {
    if std::env::var_os(ROLE).is_none() {
        return;
    }
    let start = Arc::new(Barrier::new(8));
    let threads: Vec<_> = (0..8)
        .map(|t| {
            let start = start.clone();
            std::thread::spawn(move || {
                start.wait();
                // Two threads probe, six are the app's.
                if t < 2 {
                    assert_as_loaded(&read_config().unwrap());
                } else {
                    (0..LAZY).filter(|i| i % 6 == t - 2).for_each(open);
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
}
