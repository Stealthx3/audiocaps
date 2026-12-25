// SPDX-License-Identifier: LGPL-2.1-or-later
//! The passive check on Windows (WS3 gate 11.9): running audio is never disturbed by a probe.
//!
//! The test plays silence through a shared-mode render stream on the default endpoint, the way a
//! media player does, and meanwhile runs full probes with the format-matrix cache cleared, so every
//! probe asks all ~840 formats. It asserts that the stream never runs dry (an underrun is a gap the
//! listener hears), that no stream call fails, and that the device clock kept advancing.
//!
//! It needs a real audio endpoint, so it is ignored by default; the lab runs it in the Windows dev
//! guest with `cargo test -p audiocaps-backends --test wasapi_passive -- --ignored`. The test opens
//! its own stream: that is the harness standing in for the user's player, not the library.
#![cfg(windows)]
#![allow(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, IAudioClient, IAudioClock,
    IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};

use audiocaps_backends::{SystemRoot, probe};
use audiocaps_model::ProbeScope;

#[test]
#[ignore = "needs a real audio endpoint; run in the Windows dev guest with --ignored"]
fn probes_never_disturb_a_playing_stream() {
    // SAFETY: COM calls on this thread with valid arguments; the stream is stopped and released at
    // the end, the mix format freed once.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let en: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
        let device = en.GetDefaultAudioEndpoint(eRender, eConsole).unwrap();
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).unwrap();
        let mix = client.GetMixFormat().unwrap();
        // 200 ms buffer, refilled every 10 ms: a gap means the engine found it empty.
        client
            .Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 2_000_000, 0, mix, None)
            .unwrap();
        CoTaskMemFree(Some(mix as *const _));
        let render: IAudioRenderClient = client.GetService().unwrap();
        let clock: IAudioClock = client.GetService().unwrap();
        let size = client.GetBufferSize().unwrap();
        let fill = |frames: u32| {
            if frames > 0 {
                render.GetBuffer(frames).unwrap();
                render
                    .ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)
                    .unwrap();
            }
        };
        fill(size);
        client.Start().unwrap();
        let freq = clock.GetFrequency().unwrap();

        // Probes on another thread, each with a cold matrix cache.
        let done = Arc::new(AtomicBool::new(false));
        let probes = Arc::new(AtomicUsize::new(0));
        let worker = {
            let (done, probes) = (done.clone(), probes.clone());
            std::thread::spawn(move || {
                for _ in 0..5 {
                    audiocaps_backends::wasapi::cache::MATRIX.clear();
                    let s = probe(&SystemRoot::Live, &ProbeScope::everything());
                    assert!(!s.endpoints.is_empty(), "the probe saw no endpoint");
                    probes.fetch_add(1, Ordering::SeqCst);
                }
                done.store(true, Ordering::SeqCst);
            })
        };

        let start = Instant::now();
        let mut underruns = 0;
        let mut pos0 = 0u64;
        clock.GetPosition(&mut pos0, None).unwrap();
        while !done.load(Ordering::SeqCst) || start.elapsed() < Duration::from_secs(2) {
            let padding = client.GetCurrentPadding().unwrap();
            if padding == 0 {
                underruns += 1;
            }
            fill(size - padding);
            std::thread::sleep(Duration::from_millis(10));
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "probes took over a minute"
            );
        }
        let elapsed = start.elapsed();
        let mut pos1 = 0u64;
        clock.GetPosition(&mut pos1, None).unwrap();
        client.Stop().unwrap();
        worker.join().unwrap();

        let played = (pos1 - pos0) as f64 / freq as f64;
        eprintln!(
            "passive: {} probes in {:.2} s while playing; device clock advanced {:.2} s; underruns {underruns}",
            probes.load(Ordering::SeqCst),
            elapsed.as_secs_f64(),
            played
        );
        assert_eq!(probes.load(Ordering::SeqCst), 5);
        assert_eq!(underruns, 0, "the stream ran dry while probes ran");
        assert!(
            played > elapsed.as_secs_f64() * 0.9,
            "the device clock stalled: {played:.2} s in {:.2} s",
            elapsed.as_secs_f64()
        );
    }
}
