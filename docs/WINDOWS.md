# AudioCaps for Windows (WS3, release 1.2)

Status: built; the Phase 11 gate is met (25 Dec 2026, [RELEASE-1.2.md](RELEASE-1.2.md)). Planned and approved 24 Dec 2026 as Windows stream WS3 (weeks 5–7, target 1.2.0 around 8 Jan 2027). The
release itself waits for the maintainer's yes. Tasks and the gate are in `docs/PLAN.md` (Phase 11). The design
calls below are reversible choices recorded in `docs/DECISIONS.md` with the maintainer's veto open.

## Goal

A WASAPI backend on the same core, C API (ABI 1) and snapshot model. It covers:

- endpoints (render and capture);
- formats, rates and channel layouts, in shared and in exclusive mode;
- the HDMI/DP sink chain.

Linux behaviour does not change.

## Compatibility rules

- **C ABI:** `AC_ABI_VERSION` stays 1. No function, constant or struct changes. On Windows the library is
  `audiocaps.dll` with its import library `audiocaps.lib`; the header is the same `audiocaps.h`.
- **`ac_watch_fd` on Windows:** thread mode works as on Linux. In dispatch mode the function returns a Win32
  auto-reset event handle as an `int`. Kernel handles are 32-bit-safe by Microsoft's interop rule, so the
  handle survives the cast; wait on it with `WaitForSingleObject((HANDLE)(intptr_t)fd, …)`. It is -1 in thread
  mode, as on Linux.
- **Snapshot schema:** additive, 1.8.0 → 1.9.0. The new enum values below only appear in snapshots taken on
  Windows, so a Linux consumer of 1.x sees exactly what it saw before.
  - `AccessPath`: `wasapi_shared` (through the audio engine) and `wasapi_exclusive` (straight to the driver).
  - `CorrelationId`: `mm_device` (the MMDevice endpoint ID) and `pnp_device` (the PnP instance ID of the
    adapter or the monitor). Schema 1.10.0 (1.3) adds `pnp_container`: the Plug and Play container of the
    endpoint, its adapter or its monitor, in the form InputCaps and DisplayCaps use (lower case, no braces, a
    sensitive value). Parts of one USB or Bluetooth unit share it. The computer's own container is never a key.
    Whether a monitor and its HDMI audio endpoint share one isn't confirmed on real hardware yet.
  - `SoundServer`: `windows_audio` (the Windows audio engine, `audiosrv`/`audiodg`).
  - `Sandbox`: `app_container` (MSIX/UWP packaged apps).
  - `OsInfo` on Windows: `id` = `windows`, `version_id` = the build (e.g. `26200`); `DistroFamily` gains
    `windows`.

## Principles on Windows

- **Passive by default.** The probe activates `IAudioClient` on each endpoint but never calls `Initialize`.
  `IsFormatSupported` (shared and exclusive), property-store reads, `IDeviceTopology` jack reads and SetupAPI
  registry reads don't open a stream and don't take a device from another app. The probe never changes the
  default device, a format, an enhancement setting or volume.
- **Information on demand.** Only the endpoints, layers and field groups in scope are read. The format
  matrix (below) runs only when `formats`, `rates` or `channels` are in scope.
- **The application decides.** Active probes and CEC stay opt-in. On Windows in 1.2, active probes report
  `unknown` (`not_implemented`), and CEC reports `unknown` (`not_exposed`: Windows has no CEC API).
- **No host service.** Everything runs in-process, as on Linux.

## Layers on Windows

| Layer | Windows source |
| --- | --- |
| `sink_chain` | The monitor's EDID via SetupAPI (the monitor device's `Device Parameters\EDID`), joined to the endpoint by `KSJACK_SINK_INFORMATION` (manufacturer and product ID, latency, port ID) from the endpoint's device topology |
| `host_hardware` | PnP hardware IDs of the adapter via SetupAPI (`PCI\VEN_…&DEV_…`, `USB\VID_…&PID_…`, `HDAUDIO\FUNC_01&VEN_…&DEV_…`) |
| `kernel_driver` | Driver provider, version and INF (`DEVPKEY_Device_Driver*`); jack descriptions (`KSJACK_DESCRIPTION`: connection type, location, colour, `IsConnected`); the formats the driver accepts in exclusive mode (`IsFormatSupported`, `AUDCLNT_SHAREMODE_EXCLUSIVE`) |
| `alsa_userspace` | None. Reported `unknown` (`not_exposed`, "Windows has no ALSA layer") when in scope |
| `sound_server` | The Windows audio engine: the shared-mode mix format (`GetMixFormat`), the device format (`PKEY_AudioEngine_DeviceFormat`), the formats accepted in shared mode, enhancements (`PKEY_AudioEndpoint_Disable_SysFx`), spatial audio, and the default device per role |
| `wireless` | Bluetooth endpoints, recognised by enumerator (`BTHENUM`, `BTHLEDevice`); codecs `unknown` (`not_exposed`) |
| `environment` | Windows version and build, AppContainer (`TokenIsAppContainer`), MMCSS availability (realtime) |

Access paths: `wasapi_shared` crosses `sink_chain`, `host_hardware`, `kernel_driver` and `sound_server`.
`wasapi_exclusive` skips `sound_server`. The rules engine's path tables gain both.

## Formats: the query matrix

WASAPI states no ranges. The backend asks `IsFormatSupported` for a fixed matrix: the rates 8–768 kHz, the
depths 16, 24-in-32, 32 and float 32, and the channel layouts 1.0, 2.0, 2.1, 4.0, 5.1, 7.1, 5.1.2 and 7.1.4
(`WAVEFORMATEXTENSIBLE` channel masks). It asks once in shared mode and once in exclusive mode. Passthrough
formats are asked through `KSDATAFORMAT_SUBTYPE_IEC61937_*` in exclusive mode: AC-3, E-AC-3, DTS, DTS-HD,
TrueHD/MAT. Each answer is `measured`, with the query as its provenance. Formats outside the matrix are not
reported; the set is listed as partial when the driver may accept others.

The matrix is about 840 queries per endpoint: 0.6 s for the lab guest's two endpoints when cold. A probe
therefore reads in two stages. The first reads everything else and takes the matrix from a per-endpoint
cache (`wasapi::cache`). Its key holds the endpoint ID, the device and mix formats, whether the jack is
connected, and the sink the driver describes: manufacturer, product and port ID. That matters because, on
HDMI/DP, the exclusive and passthrough answers follow the attached sink, and swapping TVs or receivers
needn't change the formats. That was the shape of the 1.1.3 range-cache bug on Linux. A new key replaces
the endpoint's old entry. Change notifications drop it too, in any app: the first matrix read registers its
own `IMMNotificationClient` for the life of the process (`wasapi::notify::keep_watching`), apart from a
watch's, and pins the module. Without that registration nothing is cached. The second asks the matrix, but only
when the cache misses, and only one thread at a time. At a deadline, the probe returns the first stage:
endpoints, identity, hardware and the mix format, with the format layers `unknown` (`timeout`). The second
stage runs on and fills the cache. In the lab guest, 150 ms probes in one process return both endpoints at
once and take about 6 ms with the full matrix once it is cached. An "in use" answer from exclusive mode
isn't cached.

## Fields Windows can't fill, and how they report

None of these are guessed. Each is `unknown` with the reason given.

| Field | Reports | Why |
| --- | --- | --- |
| `sink_presence.eld_valid` | `unknown` (`not_exposed`) | Windows has no ELD. `present` comes from `KSJACK_DESCRIPTION.IsConnected` |
| `sink_presence.last_sink` | left out | Without an ELD state there is no standby to tell apart |
| `sink.cec`, CEC bus | `unknown` (`not_exposed`) | No CEC API |
| `sink.downstream` | `unknown` (`not_exposed`) unless the EDID states it | No topology of devices behind the sink |
| Kernel jack controls, module parameters, runtime PM | `unknown` (`not_exposed`) | Linux-only sources |
| HDA codec and pin details | `unknown` (`not_exposed`) | The HDA bus driver doesn't expose codec dumps |
| `alsa_userspace` layer | `unknown` (`not_exposed`) | No ALSA |
| Bluetooth codec (advertised and negotiated) | `unknown` (`not_exposed`) | No public API |
| Active probe | `unknown` (`not_implemented`) | Out of scope for 1.2 |
| Sandbox permissions | AppContainer yes/no only; capabilities `unknown` (`not_implemented`) | Out of scope for 1.2 |
| Sink link limits (HDMI/HF-VSDB) without an EDID match | `unknown` (`not_exposed`) | Only the EDID states them |

The join, as built (11.5, `wasapi::sink`):

| Situation | Sink record | Join |
| --- | --- | --- |
| The jack's sink information (manufacturer and product ID, either byte order) matches exactly one monitor EDID | from that EDID | `measured` |
| No sink information, and exactly one monitor EDID lists audio | from that EDID | `inferred` |
| Sink information that matches no EDID | identity from the sink information only; audio blocks `unknown`; layer `partial` | none |
| Sink information matching several EDIDs, or several audio EDIDs and no sink information | none; layer `unknown` (`not_exposed`) with the reason | none |
| The jack says nothing is connected | none; `sink_presence.present` false | none |

`sync_delay_ms` comes from the jack's `AudioLatency` when the driver states it. Speaker allocation, the
link (HDMI and HDMI Forum VSDB) and quirks come from the EDID, as on Linux.

## Code layout

- `audiocaps-backends` builds on both systems. The Linux backends (`alsa`, `pipewire`, `libpulse-binding`,
  `zbus`, `jack`, `cec_linux`, `nix`) move under `cfg(target_os = "linux")` and become target-specific
  dependencies.
- New module `wasapi`:
  - `wasapi::live`, `cfg(windows)`: the reader, built on the `windows` crate (Microsoft, MIT OR Apache-2.0,
    taken under MIT). It writes a serializable dump.
  - `wasapi::dump`, every target: the dump format. It is also the fixture format: `audiocaps capture` on
    Windows writes it.
  - `wasapi::assemble`, every target: dump → endpoints, layers, sink records, effective sets.
  - Because only the reader is Windows-only, the whole Windows assembly is tested on Linux from fixtures.
- EDID bytes go through the existing `audiocaps-parse` EDID/CTA-861 parser, so a TV reads the same on both
  systems.
- Watch (11.6, `wasapi::notify`): an `IMMNotificationClient` on the watch thread. A device added or removed,
  a state, default or property change all re-probe the watched scope, with the cause `WindowsDevice`.
  - State, property, add and remove events drop that endpoint's cached matrix.
  - A finished background matrix read also re-probes, so a watch whose first snapshot had the formats
    pending catches up by itself. In the lab guest, generation 2 arrived about 100 ms after the initial
    snapshot.
  - Registering the client changes nothing about the devices.
  - `ac_watch_fd` in dispatch mode is an auto-reset event handle; a test on Windows waits on it and
    dispatches.
- CLI and C API: unchanged; `ac_context_new_fixture` accepts a Windows dump directory.

## Testing

- **Linux CI:** `cargo check --target x86_64-pc-windows-gnu` and fixture tests for the assembly, including
  HDMI fixtures (captured property sets and EDIDs).
- **CI on GitHub's Windows runners:** build, clippy and tests on `x86_64-pc-windows-msvc`. Runners have no
  audio device, so the live probe there must report every layer as `unknown` without failing.
- **The lab's Windows 11 guest** (`lab-icesuite-lab-win11dev`, 25H2, emulated HDA, no HDMI receiver):
  - the CLI and the C example built with MSVC;
  - endpoints and formats checked against the Sound control panel and the exclusive-mode format list;
  - the passive check: audio keeps playing, uninterrupted, while the probe runs.
- **HDMI sink chain:** fixtures and unit tests only. The lab can't give real HDMI coverage, and no claim of
  it is made. [`docs/WINDOWS-HARDWARE-CHECKLIST.md`](WINDOWS-HARDWARE-CHECKLIST.md) lists the checks for the maintainer to run on a real
  receiver and TV.
