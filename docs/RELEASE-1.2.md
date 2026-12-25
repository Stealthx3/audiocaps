# AudioCaps 1.2 — Windows (WS3)

Status: **the Phase 11 gate is met** (25 Dec 2026). The release PR (`chore/release-1.2.0`: version 1.2.0, changelog `[1.2.0]`) is open and on hold. The release waits for the maintainer's yes. After it, the
coordinating session sets the version, tags `v1.2.0` and publishes the GitHub release with the Linux tarball
and the Windows zip and their checksums. The plan and design are in [WINDOWS.md](WINDOWS.md), and the tasks
in [PLAN.md](PLAN.md) (Phase 11).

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
- **Linux behaviour:** unchanged. The Linux readers are behind `cfg(target_os = "linux")`, and the lab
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

## What the lab does not cover

The lab guest has QEMU's HDA codec and no HDMI receiver. **The HDMI/DP sink chain on Windows is covered by
fixtures and unit tests only** (`synthetic-win-hdmi-tv`). Real hardware is the maintainer's
[checklist](WINDOWS-HARDWARE-CHECKLIST.md): a receiver or TV, passthrough with a bitstreaming player,
standby, exclusive mode refused, and the watch. No claim of real HDMI coverage is made until it is run.

Other limits, all stated in WINDOWS.md:
- `eld_valid` and devices behind the sink are `unknown` (no ELD, no CEC on Windows).
- Bluetooth codecs are `unknown`.
- Active probes and the software codec check are `not_implemented` on Windows.
- `audiocaps.dll` and `audiocaps.exe` need Microsoft's x64 Visual C++ runtime (`VCRUNTIME140.dll`). 1.2 documents
  it ([consumers.md](consumers.md#windows-12)) rather than rebuilding, so the released exe is the one the
  maintainer tests on hardware; a statically linked runtime is planned for 1.3.

## Release steps (after the maintainer's yes)

1. A release PR: workspace version 1.2.0, `Cargo.lock`, the CHANGELOG `[1.2.0]` section, and an approval
   line in DECISIONS.
2. After the merge, from the merge commit:
   - the Linux tarball in `lab-audiocaps-main` (`build-portable.sh`, `package-release.sh`);
   - the Windows zip in the Win11 guest from the **tested binaries**, not a rebuild (below);
   - both with their `.sha256`.

### The Windows zip: package the binaries the maintainer tested

MSVC builds aren't byte-for-byte reproducible, so a rebuild from the merge commit would not contain the
`audiocaps.exe` the maintainer ran the hardware checklist with. The release zip therefore repackages the
binaries from the CI run of the test build: run 51716275207 (commit `2231aac`), artifact
`audiocaps-windows-x86_64` (the coordinating session's call of 25 Dec, row 70; the maintainer's veto open).

1. Fetch the artifact into a new empty folder: `gh run download 51716275207 --repo Stealthx3/audiocaps -D tested`.
   Check the inner zip against its `.sha256`
   (`f109a4b5d9949f74f8d55d2be31fd47411ca51fccee9adaeba86b7c74eb8d208`), then extract it.
   GitHub keeps the artifact until 25 Mar 2027. If the run's artifact has expired, use the copy kept in the
   IceSuite folder at `testing/audiocaps-1.2/ci-artifact-51716275207/` (the zip and its `.sha256`, verified on
   25 Dec 2026) and check the same hashes.
2. Verify the three binaries' SHA-256 before using them; stop if any differs:

   | File in the tested zip | SHA-256 |
   | --- | --- |
   | `bin/audiocaps.exe` | `5e433c9882e373f1b586ea7dd2665e06aa93782db7598167c18f3b11570be9f8` |
   | `bin/audiocaps.dll` | `de766e7f6b525111b0b8a2d4d49e167e49ec1020de26bf25542db6b6b3ee8e1a` |
   | `lib/audiocaps.lib` | `9f0635093ec2c9b70f1d1685c2f6927d94306b80b26f9cb5248dd08015044fd9` |

3. In the Win11 guest, in a checkout of the merge commit, with no build: create `target\release` and copy
   `audiocaps.exe` and `audiocaps.dll` into it, and `audiocaps.lib` as `target\release\audiocaps.dll.lib` (the
   name `package-windows.ps1` reads).
4. Run `powershell -ExecutionPolicy Bypass -File scripts\package-windows.ps1`. It takes the header, schema,
   rule packs and docs from the merge commit and the binaries from `target\release`. It checks the CLI version
   (1.2.0), builds and runs the C example against the package on both Windows fixtures, writes the zip with `/`
   paths and checks them. It must print `package: PASS`.
5. Check that the packaged `bin\audiocaps.exe` and `bin\audiocaps.dll` still have the hashes above, and report
   the zip's name, size and SHA-256.
3. The coordinating session tags `v1.2.0` and publishes the release with both packages.
