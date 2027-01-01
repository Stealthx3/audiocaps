# AudioCaps 1.2 — Windows (WS3)

Status: **on hold, not tagged** (1 Jan 2027), until the maintainer's test on a Windows PC and their own yes after it. The
approval of 30 Dec this page once named no longer counts, and no tag or release was made on it. 1.2.0 now also carries
the fixes of 1.1.4, 1.1.6 and 1.1.7, the two Windows fixes of the release review and the Visual C++ runtime built in. It is
released from `release/1.2.x`, as described under [How it is released](#how-it-is-released). The plan and design are in
[WINDOWS.md](WINDOWS.md), and the tasks in [PLAN.md](PLAN.md) (Phase 11).

## What 1.2 adds

- A WASAPI backend on the same core, C API and snapshot model. It covers:
  - render and capture endpoints;
  - shared- and exclusive-mode formats, rates, channel layouts and IEC 61937 passthrough;
  - the adapter's PnP identity;
  - the Windows audio engine and its defaults;
  - the Windows build and AppContainer.
- The HDMI/DP sink chain on Windows: the monitor's EDID, joined to the endpoint by the driver's sink
  information.
- The watch on Windows (`IMMNotificationClient`). In dispatch mode, `ac_watch_fd` is an event handle.
- Capture on Windows, with redaction. A Windows release zip.
- `ac_version()`: the library's own version string, for consumers that must tell 1.1.x builds apart.

## Compatibility

- **C ABI:** `AC_ABI_VERSION` stays 1. The only new symbol is `ac_version`. `libaudiocaps.so.1` keeps its
  soname. On Windows the library is `audiocaps.dll`, with `audiocaps.lib` and the same header.
- **Snapshot schema:** 1.9.0, additive. The new enum values appear only in snapshots taken on Windows.
  Linux goldens differ from v1.1.3 only in `schema_version`: 13 files, one line each.
- **Linux behaviour:** as 1.1.4, with the fixes of 1.1.6 and 1.1.7. The Linux readers are behind `cfg(target_os = "linux")`, and the lab
  gate and examples gate pass.

## The gate (11.9), as run on 25 Dec 2026

| Check | Where | Result |
| --- | --- | --- |
| fmt, clippy `-D warnings`, tests, cargo-deny, fuzz targets, SPDX headers | `lab-audiocaps-main` (`scripts/gate.sh`) | PASS |
| Examples (C, C++, Python, .NET identical on three fixtures; valgrind) | `lab-audiocaps-main` (`scripts/gate-examples.sh`) | PASS |
| Clippy `-D warnings` for `x86_64-pc-windows-gnu` | `lab-audiocaps-main` | clean |
| Linux release tarball | `lab-audiocaps-main` (`build-portable.sh`, `package-release.sh`) | PASS |
| CI: Linux without servers, Windows MSVC (fmt, clippy, tests, release build), Windows cross-check | GitHub Actions, every PR of Phase 11 | green |
| Windows tests: `windows` (6 fixture replays), `wasapi_live`, `gaps`, every unit test | `lab-icesuite-lab-win11dev` (25H2, MSVC) | pass |
| **Passive check**: a shared-mode stream plays while 5 full probes run, each with a cold matrix cache (`tests/wasapi_passive.rs`, `--ignored`) | Win11 guest | 5 probes in 2.83 s; device clock advanced 2.84 s; **0 underruns** |
| Endpoints match Windows' list (`Get-PnpDevice -Class AudioEndpoint`) | Win11 guest | both endpoints, same names |
| Device formats match the registry's `PKEY_AudioEngine_DeviceFormat` | Win11 guest | 2 ch 48 kHz 16-bit (out), 2 ch 44.1 kHz 16-bit (in): match |
| CLI and C example: `package-windows.ps1` (version check; C example with MSVC `/W4 /WX` against the package, run on both Windows fixtures) | Win11 guest | PASS |
| Capture → import (redaction check) → replay, no real IDs left | Win11 guest | pass |
| Watch: a pending first snapshot fills in by itself; dispatch-mode event handle | Win11 guest | gen 2 about 100 ms after the initial snapshot; the handle is signalled |

## Changes after that gate (30 Dec 2026)

The binaries of 25 Dec are not the ones to release. After them:

- Cached format answers are dropped on a device change in every app, not only one running a watch.
- The sink key comes from one function on both systems; every vector of the shared EDID parity set gives the
  same key through the Linux and the Windows assembly (`tests/icecaps_parity.rs`).
- The Visual C++ runtime is linked in. `package-windows.ps1` checks that neither binary imports it, and runs
  the CLI alone from Command Prompt and PowerShell.

These were tested on GitHub's Windows and Linux runners (fmt, clippy, tests, both packages), not in the
Win11 lab guest: the guest's passive check and watch check above were run on the build of 25 Dec.

31 Dec: main also has the fixes of 1.1.4, with zbus past RUSTSEC-2026-0740 (Linux only) and the shared crates at
IceCaps' versions. The Linux gates in the table ran before that.

## What the lab does not cover

The lab guest has QEMU's HDA codec and no HDMI receiver. **The HDMI/DP sink chain on Windows is covered by
fixtures and unit tests only** (`synthetic-win-hdmi-tv`). Real hardware is the maintainer's
[checklist](WINDOWS-HARDWARE-CHECKLIST.md): a receiver or TV, passthrough with a bitstreaming player,
standby, exclusive mode refused, and the watch. No claim of real HDMI coverage is made until it is run.

Other limits, all stated in WINDOWS.md:
- `eld_valid` and devices behind the sink are `unknown` (no ELD, no CEC on Windows).
- Bluetooth codecs are `unknown`.
- Active probes and the software codec check are `not_implemented` on Windows.
- The binaries aren't code-signed.

## How it is released

Set on 1 Jan 2027, replacing the plan of 31 Dec to tag 4852f76 on `main`: that commit has the PipeWire memory fault
that 1.1.6 fixes, and `main` has moved on to 1.3.

1. The tag goes on the last commit of `release/1.2.x`. That is 4852f76 with the PipeWire fix and zbus 6.12
   (eb70afc) and the three Linux fixes of 1.1.7 (616b067, #79). The lab gates ran on both commits. After 616b067 come
   only documents. Pull requests into the branch are merged without a squash, so both stay in its history.
2. Both packages are the artifacts of that commit's own CI run on `release/1.2.x`, built and checked by
   `package-windows.ps1` (Windows, MSVC) and `build-portable.sh` with `package-release.sh` (Linux, Ubuntu 24.04
   container). `release.yml` takes them from a passed run of a push to `main` or a `release/*` branch, and only from the
   run of exactly the tagged commit. Nothing is rebuilt: MSVC builds aren't byte-for-byte reproducible. The run's last job
   reads everything in both files with `icesuite pii archive` and fails on personal data, a home directory or a file
   it can't read.
3. The maintainer's hardware test runs on the Windows files of c4b72e7. It covers devices, formats and HDMI, and
   the Windows device readers (`wasapi`) are the same in the released commit. Two things differ: how PulseAudio data in a
   Linux capture is read (1.1.7's passthrough fix, which no Windows PC's own sound goes through), and in `audiocaps.exe`
   the redaction of captures (`capture.rs`, `redact.rs`: serials of digits only). The redaction was tested in the
   Windows 11 guest on 4852f76 on 31 Dec (capture, import and replay). The files that ship come from a later build, and the notes
   must say so (step 5).
4. Before the tag: the maintainer's test and their own yes, then the release date in the changelog, as a pull request to
   `release/1.2.x`. A fix found by the test goes into the same branch, and the gates it touches run again.
5. Pushing the tag publishes the release with `docs/release-notes/v1.2.0.md`. If the test covered real HDMI
   equipment, the "Not tested yet" section is corrected on the release page, and names the build the test ran on (c4b72e7).
