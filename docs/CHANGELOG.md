# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). The version covers the C ABI
(`libaudiocaps.so.1`, `AC_ABI_VERSION`) and the snapshot schema (`schema_version`, additive
within v1).

## [Unreleased]

Snapshot schema 1.10.0 (additive), C ABI 1.

### Added

- `library_version` at the top of every snapshot: the AudioCaps version that made it (refinement C-26). Optional in the
  schema; snapshots of older versions don't have it.
- `ac_snapshot_report_json(snap, max_bytes)`: an always redacted report for a bug report, `audiocaps-report-v1`, in the
  envelope InputCaps and DisplayCaps use (C-24). The examples print its size.
- Windows: the correlation key `pnp_container`, the Plug and Play container of one physical unit, as in InputCaps and
  DisplayCaps, so a headset's audio and its buttons can be joined across the libraries. It's redacted like a serial
  number. Captures number it (`redacted-container-1`), and such a number never looks like a real unit's hash.
- `scripts/gate-threads.sh`: several contexts make the process's first probe at once, with two sound cards, also while
  the app opens the cards itself. Release check, not part of the library.

### Changed

- A plain permission error is no longer reported as a sandbox problem (refinement C-18). The new reason
  `permission_denied` means the user's account may not open the device. `not_granted` stays for a sandbox: the file's
  permissions allow it and it is refused all the same. The same split applies to D-Bus, and a missing system bus outside
  a sandbox is now `service_not_running`.
- New findings `DEVICE_NO_ACCESS` and `CEC_NO_ACCESS` name the group to join (`audio`, `video`).

### Fixed

- Reading the ALSA configuration could crash the app on Linux when another thread opened a sound card at the same
  moment: a second AudioCaps context, or the app itself. AudioCaps saved the configuration tree that alsa-lib shares
  with the whole process while alsa-lib was still loading files into it. It now reads the files into a tree of its own.
  The fix is also in 1.1.7.
- Over SSH with X11 forwarding, several first probes at once could crash the app. libpulse connects to the X server
  there, and libXau, the library that finds the X11 password file, isn't thread-safe. AudioCaps now makes one such
  connection at a time, on a thread of its own. An X server that doesn't answer no longer holds up the whole probe
  (PulseAudio is then unknown, with the reason `timeout`), and one that hangs up no longer ends the app with `SIGPIPE`.
  The fix is also in 1.1.7.
- PulseAudio: passthrough is now unknown, with the reason, for an output or input whose formats the server doesn't list.
  It was reported as known to have none. The fix is also in 1.1.7.
- Closing a PipeWire session wrote to memory that was already freed, on every probe with PipeWire running and since
  1.0.0. In an app with several threads that could damage other data and crash the app. Each such probe also lost the
  memory of the objects it had read. The fix is also in 1.1.6.
- A hint never shows a raw `{placeholder}`: a fact the snapshot lacks reads as "unknown" (refinement C-19).
- A panic no longer ends a watch unseen. The app gets an update with the last snapshot, its layers `unknown` with the
  reason `internal`, and the next change probes again. If the watch can't go on, its last update's diff has
  `watch_ended` with the reason, and `audiocaps watch` ends with an error. Before, the app heard nothing more and one of
  the library's threads kept a processor core busy.
- A watch on Linux notices sound cards again after the last one was unplugged, and the first card of a PC that had none
  when the watch started. Both went unseen unless a sound server reported them.
- Inside Flatpak, the environment gives the host's distribution (`/run/host/os-release`), not the runtime's, so hints
  name the right commands (C-20). `audiocaps capture` takes that file too.
- Another sound card that comes back under the same number and name (two docks or external GPUs of one make) no longer
  gets the old card's codec data or PCM ranges, with or without a watch: the cache keys hold the device path and the
  PCI and USB ids (C-21).
- One panic or one call that never returns no longer disables a context for good (C-28). The next probe works again.
  A failure inside the library has its own reason, `internal`, so it can be told from a slow system (`timeout`).
  A request whose caller has stopped waiting is skipped.
- The HDMI Forum data is read from a sink capability data block (extended tag 0x79) too. Such a sink had no FRL rate
  (C-27).
- zbus is now 6.12, past RUSTSEC-2026-0752: a D-Bus service could deadlock. AudioCaps is only a client, so earlier
  releases aren't affected.

## [1.2.0]

AudioCaps for Windows (WS3). C ABI 1, snapshot schema 1.9.0 (additive). On Linux it has every fix of 1.1.4
to 1.1.7 (below).

### Added

- `const char *ac_version(void)` (also in 1.1.4): the library's own version string, for example `"1.2.0"`. It's static,
  so don't free it. It's a new symbol only, so ABI 1 stays and older callers are unaffected. Look it up
  optionally to tell apart releases that share ABI 1 and schema 1.8.0 (1.1.0–1.1.3). The C, C++, Python and
  .NET examples print it.

- The Windows zip, `audiocaps-1.2.0-windows-x86_64.zip`: `bin\audiocaps.dll`, `bin\audiocaps.exe`,
  `lib\audiocaps.lib`, the header, the schema, the rule packs and the docs. There is nothing to
  install: the Visual C++ runtime is built in, and `audiocaps.exe` runs by itself from Command Prompt or
  PowerShell.
- Groundwork for Windows (WS3, `docs/WINDOWS.md`). The core, the dumps and fixture replay build for
  Windows. The Linux readers (alsa-lib, PipeWire, PulseAudio, BlueZ, JACK, CEC, rtkit, inotify)
  are Linux-only and report `unknown` elsewhere. In dispatch mode on Windows, `ac_watch_fd` returns
  an auto-reset event handle cast to `int`. There is a CI job on Windows runners.
- Snapshot schema 1.9.0, additive. The new values appear only in snapshots taken on Windows:
  `AccessPath` `wasapi_shared` and `wasapi_exclusive`; `CorrelationId` `mm_device` and
  `pnp_device`; `SoundServer` `windows_audio`; `Sandbox` `app_container`; `DistroFamily`
  `windows`.
- Windows: the passive WASAPI reader and its dump (`audiocaps wasapi-dump`). It reads endpoints, mix and
  device formats, a fixed `IsFormatSupported` matrix in shared and exclusive mode (LPCM and IEC 61937
  passthrough), jack descriptions and HDMI/DP sink information, the adapter's PnP IDs and driver, the
  monitors' EDIDs and the default endpoints. It never calls `IAudioClient::Initialize`. Snapshots don't use
  it yet; the assembly comes next (WS3 11.4).
- Windows: snapshots from WASAPI. The live system on Windows, and any fixture holding
  `commands/wasapi.json`, give endpoints `wasapi:<MMDevice ID>`. In those endpoints, `kernel_driver` holds
  the exclusive-mode formats, `sound_server` the audio engine's shared-mode formats and mix format, and
  `host_hardware` the adapter's PnP identity. `alsa_userspace` is `unknown`, because Windows has none.
  Effective sets and path reports cover `wasapi_shared` and `wasapi_exclusive`. The audio engine is a
  `windows_audio` server, with its default endpoints. The environment gives the Windows build and
  AppContainer. Active probes and the software codec check report `not_implemented` on Windows.
- Windows: the HDMI/DP sink chain. The sink record comes from a monitor's EDID (SetupAPI), joined to the
  endpoint by the driver's `KSJACK_SINK_INFORMATION`. The join is `measured` on an exact match and
  `inferred` for a single audio EDID without sink information; anything else is `unknown` with the
  reason. `sink_presence.present` comes from the jack. `eld_valid` and devices behind the sink are
  `unknown` (no ELD, no CEC on Windows). Quirks apply as on Linux. There's a checklist for real hardware
  in `docs/WINDOWS-HARDWARE-CHECKLIST.md`.
- Windows: the format-matrix cache keys on the jack's connection state and the driver's sink information
  (manufacturer, product and port ID), as well as the endpoint and its formats. Another TV or receiver on
  the same output is never served the previous sink's answers. Changes drop
  the cached answers in any app, not only one that runs a watch: the first format read registers for
  Windows' device events for the life of the process, and without them nothing is cached.
- `audiocaps_model::sink_key()`: the one function both systems build the sink key with. A sink whose
  EDID has an invalid manufacturer ID now gets the same key on Windows as on Linux.
- Windows: the watch. An `IMMNotificationClient` re-probes the watched scope when a device is added or
  removed, or when its state, the default or a property changes. The new cause is `WindowsDevice`.
  Changes drop that endpoint's cached format matrix. A finished background matrix read also triggers an
  update, so a watch's pending formats fill in by themselves. In dispatch mode, `ac_watch_fd` gives an
  event handle to wait on.
- Windows: `audiocaps capture` writes the WASAPI dump, redacted, as `commands/wasapi.json`. It zeroes
  EDID serials, replaces endpoint GUIDs, PnP instance suffixes and port IDs with placeholders, restores
  renamed endpoint names to the driver's, and masks Bluetooth device names. Captures import and replay
  on any OS.
- Windows release package (`scripts/package-windows.ps1`): `audiocaps.exe`, `audiocaps.dll`,
  `audiocaps.lib`, `audiocaps.h`, the schema, packs, docs and examples, in a zip with its SHA-256. The C
  example builds with MSVC (`/W4 /WX`) and runs on the Windows fixtures from a clean folder. On Windows it
  waits on the watch's event handle and asks the WASAPI paths. `docs/consumers.md` gains a Windows
  section.
- The library's soname is set on Linux targets only. MSVC used to warn about the flag.
- Two connected displays of one model: nothing changes on Windows, where AudioCaps already left such a display
  unidentified. The Linux fix is in 1.1.4.

### Changed

The four changes to `audiocaps capture` are also in 1.1.5.

- `audiocaps capture` numbers serials per capture (`redacted-serial-1`, `-2` …) instead of hashing them. The hash was
  the same in every capture, so two captures of one person could be linked. Live snapshots keep the hash, which joins
  a device across apps and libraries. Old captures still import.
- **`audiocaps capture` no longer leaves a USB device's serial in its name (Linux).** PipeWire and PulseAudio name a
  device `alsa_card.usb-<maker>_<product>_<serial>-00`, and captures of 1.0.0 to 1.1.4 kept that name, although their
  manifest says serials are gone. The serial's part is now `redacted-serial-N`, the same number everywhere in one
  capture; maker and product stay readable. A capture that would still hold a serial isn't written. If you have posted
  a capture with a USB sound device, check it for the serial in those names, and as `device.serial`.
- `audiocaps capture` (Linux): a USB serial of digits only is redacted also where `pw-dump` writes it as a number, and
  in output that isn't valid JSON. Captures of 1.0.0 to 1.1.4 can hold it there. Equal numbers elsewhere, such as a
  sample rate, stay.
- An address right after a word that ends in hex digits (`Pad_AA:BB:…`) is now masked too.
- The Windows files hold no path of the machine that built them, and CI checks every release file with
  `icesuite pii archive`.
- `scripts/gate-sandbox.sh check` fails when a run is missing; before, it passed with whatever runs existed.
- `scripts/check-passive.sh` fails with a message when its command is missing, fails or opens no file. A missing
  command already stopped it, but silently.

## [1.1.7] - 2027-01-01

Three fixes for Linux. C ABI 1 and snapshot schema 1.8.0 are unchanged.

### Fixed

- **Reading the ALSA configuration could crash the app** on Linux when another thread opened a sound card at the same
  moment: a second AudioCaps context, or the app itself. AudioCaps saved the configuration tree that alsa-lib shares
  with the whole process while alsa-lib was still loading files into it. It now reads the files into a tree of its own.
- **Over SSH with X11 forwarding, several first probes at once could crash the app.** libpulse connects to the X server
  there, and libXau, the library that finds the X11 password file, isn't thread-safe. AudioCaps now makes one such
  connection at a time, on a thread of its own. An X server that doesn't answer no longer holds up the whole probe
  (PulseAudio is then unknown, with the reason `timeout`), and one that hangs up no longer ends the app with `SIGPIPE`.
- PulseAudio: passthrough is now unknown, with the reason, for an output or input whose formats the server doesn't list.
  It was reported as known to have none.

### Added

- `scripts/gate-threads.sh`: several contexts make the process's first probe at once, with two sound cards, also while
  the app opens the cards itself. Release check, not part of the library.

## [1.1.6] - 2027-01-01

A memory fix for Linux. C ABI 1 and snapshot schema 1.8.0 are unchanged.

### Fixed

- **Closing a PipeWire session wrote to memory that was already freed**, on every probe on Linux with PipeWire running and
  since 1.0.0. In an app with several threads that could damage other data and crash the app. Each such probe also lost
  the memory of the objects it had read.

### Changed

- zbus is now 6.12, past RUSTSEC-2026-0752: a D-Bus service could deadlock. AudioCaps is only a client, so earlier
  releases aren't affected.

## [1.1.5] - 2026-12-31

A privacy fix for `audiocaps capture` on Linux. The library, C ABI 1 and snapshot schema 1.8.0 are unchanged; only
the command-line tool's captures differ.

### Security

- **A USB device's serial no longer stays in its name.** PipeWire and PulseAudio name a device
  `alsa_card.usb-<maker>_<product>_<serial>-00`, and captures of 1.0.0 to 1.1.4 kept that name, although their
  manifest says serials are gone. The serial's part is now `redacted-serial-N`, the same number everywhere in one
  capture; maker and product stay readable. A capture that would still hold a serial isn't written. **If you have
  posted a capture with a USB sound device, check it for the serial in those names** (`commands/pw-dump.json`,
  `commands/pactl-list.json`).
- Serials are numbered per capture instead of hashed. The hash was the same in every capture, so two captures of one
  person could be linked. Old captures still import.
- A serial of digits only is redacted too where `pw-dump` writes it as a number, and in output that isn't valid JSON.
  Equal numbers elsewhere, such as a sample rate, stay.
- An address right after a word that ends in hex digits (`Pad_AA:BB:…`) is now masked too.

## [1.1.4] - 2026-12-31

Fixes from the review of the three Caps libraries, within C ABI 1 and snapshot schema 1.8.0. Two of them change
answers an app may rely on: the sink key when two displays of one model are connected, and when
`SANDBOX_PERMISSION_MISSING` fires.

### Security

- zbus is now 6.10 or later (locked at 6.11.1), past RUSTSEC-2026-0740. AudioCaps declares zruntime's `helper`
  feature, which it used to get only through older zbus releases. The crates shared with IceCaps are locked at
  the versions IceCaps uses (refinement C-11). The library still needs glibc 2.39 and Rust 1.99.

### Added

- `ac_version()`: the library's own version as a static string (refinement C-02, as DisplayCaps'
  `dc_version()` and InputCaps' `inc_version()`). Additive; look it up optionally.
- A default `soname` feature on `audiocaps-ffi`. The soname `libaudiocaps.so.1` is set only with it, and
  only for Linux targets, so a library that links the crate into its own cdylib (IceCaps) can turn it off
  with `default-features = false` instead of stripping the link argument (refinement C-01). A normal build
  keeps the same soname.

### Fixed

- Two connected displays of the same model no longer share the first one's identity (refinement C-05). The
  audio device names only the model, so both outputs used to report the first display's serial, connector and
  sink key. Now both report the model without a serial or connector, and the sink key's provenance says why.
  **Settings stored under the old key won't be found in this setup:** the key changes from, for example,
  `HEC-a030-<serial hash>` to `HEC-a030`. With one display of a model, nothing changes. When both displays
  carry the common filler serial `01 01 01 01`, the key stays as it was and only the connector is left out.
- `SANDBOX_PERMISSION_MISSING` fires only when a *required* permission or plug is missing, as in
  DisplayCaps and InputCaps, and names only those (refinement C-03). A Flatpak with
  `--socket=pulseaudio` no longer gets the warning for the optional PipeWire socket and BlueZ name;
  optional ones stay listed in `environment.sandbox`. New rule facts: `g.sandbox.required_missing` and
  `g.sandbox.required_fixes`; `g.sandbox.missing` and `g.sandbox.fixes` are unchanged.
- In a snap, a plug is listed as missing only when something was refused: a refused connection to a socket
  that exists, or "permission denied" on a file. Before, a machine with no sound server or no sound card was
  told to connect plugs that were already connected (refinement C-04).
- A missing sound-server socket in a sandbox no longer always means `not_granted`. In a snap it is
  `service_not_running`; in a Flatpak it is `not_granted` only when `/.flatpak-info` doesn't grant the socket.
- In a parallel-installed snap, the `snap connect` fix names the instance (`SNAP_INSTANCE_NAME`, then
  `SNAP_NAME`) (refinement C-07).
- A `/.flatpak-info` that exists but can't be read makes the sandbox unknown (`read_error`) instead of
  "not sandboxed" (refinement C-07).
- HDMI VSDB latency: the reserved raw values 252 to 254 read as "not given" instead of 502 to 506 ms
  (refinement C-06, as DisplayCaps 1.1.0; edid-decode flags them invalid). 0 to 500 ms and "not supported"
  are unchanged.

### Changed

- The examples gate (`scripts/gate-examples.sh`) fails when the .NET compiler (mcs/mono) or valgrind is
  missing, or when the C# example doesn't compile (refinement C-10). `AC_GATE_SKIP="dotnet valgrind"` skips a
  missing tool on purpose, and the last line counts the skips. `scripts/provision.sh` installs both.
- The sandbox gate (`scripts/gate-sandbox.sh`) covers a snap with nothing to reach, one without
  `audio-playback` and the cold first launch, and `check` fails on a wrong result.

### Known limits

- On the first start of a freshly installed snap the sound server can read as `unknown` with the reason
  `timeout`, because a cold start can use up its 150 ms deadline. Ask again; later starts read it.
- A snap refused by a running BlueZ is untested.

## [1.1.3] - 2026-12-24

A fix for IceFin Player, within C ABI 1 and snapshot schema 1.8.0. Nothing else changes.

### Fixed
- `alsa_userspace` ranges in a process that probes more than once (IceFin Player). Each PCM's ranges were read once
  per process and reused, but an HDMI/DP PCM's ranges follow the attached sink: the kernel constrains an open stream
  by the sink's ELD. A later sink was given the first sink's ranges, so a TrueHD TV that replaced a 2-channel 48 kHz
  receiver read "the path carries 2–2 (limited by alsa_userspace)", and `can_play` refused its carriers. The cached
  ranges are now tied to the card's ELD texts and ELD/jack controls, and read again when the sink changes. While the
  PCM is in use, ranges read earlier from the free device with the same sink are reported; with none, the layer
  stays unknown (busy), never narrowed.

## [1.1.2] - 2026-12-18

A fix for IceFin Player, within C ABI 1 and snapshot schema 1.8.0. Nothing else changes.

### Fixed
- `can_play` with a `carrier` (opt-in since 1.1.0) checked the IEC 61937 carrier against the path's LPCM caps, which
  are cut to the sink's LPCM block. A TV with 2-channel 48 kHz LPCM that also lists E-AC-3 or TrueHD up to 192 kHz
  got "192000 Hz carrier" or "8 channels carrier" refusals, though it takes those streams (IceFin Player's lab: 12
  public sinks bitstreamed with 1.0). The carrier is now checked against what the kernel's HDMI constraint allows
  for the stream: the union over all of the sink's audio blocks plus basic audio, together with the rest of the
  path. LPCM answers, and calls without a `carrier`, are unchanged.

## [1.1.1] - 2026-12-18

A fix for IceFin Player, within C ABI 1 and snapshot schema 1.8.0. Nothing else changes.

### Fixed
- `sink_presence` for a sink in standby behind an HDA HDMI codec. The kernel turns the `HDMI/DP,pcm=N Jack`
  control off in standby while the ELD text still says `monitor_present 1`, so 1.1.0 read the sink as unplugged
  and never filled `last_sink`. When the jack reads off, presence now comes from the ELD text for that PCM
  (bound through its converter, or by pin order when no stream is open), and `eld_valid` follows the text when
  there is no ELD control. Found by IceFin Player in the lab.

## [1.1.0] - 2026-12-17

Fixes the three gaps IceFin Player found adopting 1.0 (icefin-player#283). Additive within C ABI 1
(`libaudiocaps.so.1`, `AC_ABI_VERSION` 1, header unchanged) and snapshot schema v1 (1.8.0): every 1.0
call answers as before.

### Added

- `endpoint.sink_presence` (schema 1.8.0) on HDMI/DP playback endpoints: `present` (hot-plug detect,
  from the `HDMI/DP,pcm=N Jack` control), `eld_valid`, and, while a sink is present without a valid
  ELD (a receiver in standby), `last_sink`, the record from the previous snapshot of a context or
  watch. The sink layer's reason now names standby, not "nothing connected". `sink` itself is
  unchanged.
- The watch re-probes on ALSA control events: a sink's `ELD` or HDMI/DP jack control changing (a
  receiver waking or going to standby). These were missed under plain ALSA. New watch cause
  `alsa_control`.

- `ac_can_play` can check the IEC 61937 carrier for passthrough: a request's new `carrier`
  (`{"channels":8,"rate_hz":192000}` for TrueHD and DTS-HD MA, `{"channels":2,"rate_hz":192000}` for
  E-AC-3) must also fit the path. Requests without `carrier` answer exactly as in 1.0, so content
  `channels`, `rate_hz` and `bits` are still ignored for compressed codecs.

### Fixed

- `audiocaps capture` redaction missed PipeWire's `application.process.machine_id` and
  `session_id` properties (underscore spelling), so the machine id reached the capture. Both are
  now replaced with `redacted`.

### Changed

- Capture redaction replaces MAC and Bluetooth addresses with documentation addresses
  (`00:00:5E:00:53:xx`, RFC 7042), numbered in order of appearance within each capture, instead
  of `02:…` addresses hashed from the real ones. A device keeps one address within a capture,
  and nothing links it across captures. The bundled fixtures use the new scheme.

## [1.0.0] - 2026-11-14

First release for Linux. AudioCaps reports what audio the system can really deliver, from the
TV or receiver back through the host hardware, drivers, ALSA, the sound server and the sandbox
to the application, and where anything is lost on the way. It runs fully in-process inside
Flatpak and Snap, is passive by default, and probes only what the application asks for.

Ships as `libaudiocaps.so.1` with the C header `audiocaps.h` (C ABI 1), the `audiocaps`
command-line tool and snapshot schema 1.7.0.

### Added

- Repository scaffold: README, LGPL-2.1-or-later license, notice, editor and git
  settings, and the decision and action log.
- Public progress page on GitHub Pages, generated from `docs/PLAN.md`, with a
  progress block at the top of the README.
- Project tooling from the shared standards: repo check, lab VMs, phone alerts.

- Cargo workspace with the six crates (`audiocaps-model`, `-parse`, `-backends`,
  `-rules`, `-ffi`, `-cli`), pinned toolchain and a cargo-deny license gate.
- Data model and JSON schema v1 (`schema/audiocaps-snapshot-v1.schema.json`) with
  scoped probing, explicit unknowns, provenance, confidence and redaction.
- `audiocaps capture`, `import`, `check-redaction`, `replay`, `probe` and `schema`
  commands.
- Fixture replay with golden snapshots; five captured fixtures (workstation, HTPC,
  and PipeWire, PulseAudio and ALSA-only lab VMs) plus a synthetic one.
- `audiocaps redact-fixture` to re-apply redaction rules to an existing fixture.
- Parsers for raw ELD bytes and the kernel's ELD text (extra SAD flags such as
  E-AC-3 JOC and MAT Atmos kept), EDID with CTA-861 extensions (SADs, speaker
  allocation, HDMI and HDMI Forum blocks with latency and TMDS/FRL limits), HDA
  codec dumps (pins, HDMI/DP/HBR caps, pin defaults, DP-MST devices), USB Audio
  Class 1/2 descriptors (clocks, terminals, alternate settings, endpoint sync), USB
  `stream#` files and PCM `hw_params`.
- Fuzz targets for every parser (cargo-fuzz, separate `fuzz/` workspace) and
  `scripts/fuzz.sh` to seed, run and summarise them.
- `audiocaps capture` now saves the raw USB `descriptors` of audio devices; new
  `lab-usb-uac1` fixture from an emulated USB Audio device.

- Runtime: a probe thread with per-backend deadlines (150 ms default), round-robin backend tasks,
  snapshot generations, `latest()` and `Snapshot::diff`.
- ALSA backend: hardware parameter ranges, channel maps, jack and IEC958 controls and the
  `default` plugin chain, under strict passive rules (a PCM is opened non-blocking only when no
  sound server runs and the device is free; nothing is ever configured or written).
- Host hardware and driver detail: transport measured from HDA codec pins or USB, converter and
  USB alt-setting capabilities, pins, bus IDs, module, parameters, power state and jack state.
- Capture endpoints get the same detail; MIDI endpoints for raw MIDI devices and sequencer ports.
- Schema 1.1.0 (additive): per-layer `detail`, `routing`, `midi`, new correlation keys, field
  groups `routing`, `driver` and `hardware`, reason `managed_by_server`, provenance source `api`.
- `audiocaps probe` runs through the runtime (`--endpoint`, `--repeat`, `--quiet`); new
  `audiocaps alsa-dump`.
- Capture format 2: the ALSA dump (`commands/alsa.json`) and alsa-lib's card and PCM definition
  files; the three lab fixtures were recaptured with a USB Audio device and virtual MIDI.
- Parsers for alsa-lib configuration, PCM `info`/`status`, raw MIDI and sequencer clients, and
  HDA converter-to-PCM bindings; fuzz target `alsa_conf`.

- PipeWire backend (native client): audio nodes with their formats, negotiated format, IEC958
  passthrough codecs, state and volume; devices with profiles and routes; graph clock; defaults;
  WirePlumber policy (`sm-settings`); Bluetooth codecs from per-codec profiles.
- PulseAudio backend (libpulse, autospawn off): sinks, sources, cards, profiles, ports,
  passthrough formats; works against native PulseAudio and pipewire-pulse.
- Server views on every endpoint, snapshot-level server state, and endpoints that exist only in
  a server (Bluetooth, virtual, network); Bluetooth addresses in names are hashed.
- `Runtime::watch` and `audiocaps watch`: hotplug (inotify on `/dev/snd`) and server change events,
  with the new snapshot and its diff.
- `audiocaps server-dump` (live, or parsed from `pw-dump` / `pactl -f json`).
- Schema 1.2.0 (additive): `sound_server` layer detail, `Snapshot.servers`.

- BlueZ backend over D-Bus (zbus): devices, the codecs their stream endpoints advertise, and the
  negotiated transport codec; never activates bluetoothd. The wireless layer merges advertised,
  host-supported and negotiated codecs, so gaps (e.g. LDAC advertised but missing on the host)
  show directly. Bluetooth-only endpoints when no server exposes a device.
- JACK backend: libjack loaded at run time, `JackNoStartServer`, never activated; rate, buffer
  size and physical ports with latency. The capture tool saves it (`commands/jack.json`).
- Sandbox detection: Flatpak permissions from `/.flatpak-info`, Snap plugs inferred from what the
  snap can reach; each missing permission names the layers it hides and the exact fix, and
  unreadable layers say which permission is missing.
- Schema 1.3.0 (additive): wireless layer detail, permission gaps, JACK ports.

- Sink records for HDMI/DP outputs: identity (PNP id and name, product, model, hashed serial,
  stable sink key), short audio descriptors, speaker allocation, sync delay and HDMI link limits
  (TMDS/FRL, latency, physical address), from the ALSA ELD control, the kernel's ELD text and the
  DRM connector's EDID.
- Correlation of ALSA PCM, DRM connector and sound-server node.
- CEC, opt-in (`ProbeOptions::with_cec`, `--cec`): devices on the bus, an audio system's
  descriptors behind the TV; configured adapters only, query messages only. `audiocaps cec-dump`.
- Quirk packs: bundled, `/usr/share/audiocaps/quirks.d`, `/etc/audiocaps/quirks.d` and the
  application's directories, later ones overriding by id; first entry: Denon AVR-S660H.
- New HTPC fixture (capture format 2) and a synthetic eARC + CEC fixture.
- Schema 1.4.0 (additive): sink link, CEC bus, applied quirks.

- Effective sets per access path and path reports (per-hop format, bit rate, ceiling, latency,
  losses, bottleneck, end-to-end latency).
- Declarative rule engine with the 29-rule starter pack (codes from the plan), distro-keyed
  hints, overrides from `/usr/share/audiocaps/rules.d`, `/etc/audiocaps/rules.d` and the app
  (`--rule-dir`); findings in the snapshot. `docs/rules.md` lists every rule and fact.
- App request inputs (`--app-endpoint`, `--app-channels`, `--app-rate`, `--app-bits`,
  `--latency-target-us`); fuzz target `rule_pack`; `scripts/gate-rules.sh`.
- Schema 1.5.0 (additive): route `detected_passthrough`, link `connector`/`connection`,
  `Snapshot.app_request`.

- Software codec check (opt-in, `--software-codecs`): codec providers the app could load
  (FFmpeg, ALSA's a52 AC-3 encoder plugin, liba52, libdca, GStreamer libav, PipeWire Bluetooth
  codec plugins), found on disk and never loaded; codec lists marked inferred.
- Active probe (opt-in, `--active-probe`): about 100 ms of silence per requested format on one
  idle device (silent PCM, or IEC 61937 pause bursts through `hdmi:`/`iec958:`, whose hooks
  restore the IEC 958 status); refused on busy or server-managed devices.
- Schema 1.6.0 (additive): `Snapshot.software_codecs`, `Endpoint.active_probe`.
- C API: `libaudiocaps.so.1` and the generated header `include/audiocaps.h`. Opaque context,
  snapshot and watch handles; JSON scope and options; `ac_can_play` (yes, no or unknown with the
  reason); watches by callback thread or pollable fd plus dispatch.
- Probe option `redaction`: redaction stays on by default; apps can opt out (`"redact": false`).
- Consumer guide (`docs/consumers.md`) with C, C++, Python (ctypes) and .NET (P/Invoke) examples
  that print identical output, and an mpv option mapping.
- Realtime availability in the environment layer (`RLIMIT_RTPRIO`, rtkit, the Realtime portal),
  read passively; the `NO_REALTIME` finding now fires.
- Schema 1.7.0 (additive): `EnvironmentInfo.realtime`.
- Flatpak `finish-args` and Snap plug templates (`packaging/`), with what each permission
  unlocks and the sandbox release gate results; `scripts/build-portable.sh` builds binaries that
  run on the freedesktop 24.08 runtime and core24.

### Fixed

- Inside a snap, sound-server sockets are found next to the snap's private runtime directory, so
  PulseAudio and PipeWire are read from strict snaps; a connection the confinement refuses is
  reported `not_granted` with the plug to connect.
- Flatpak's placeholder `pipewire-0` file is no longer mistaken for the PipeWire socket.
- A CEC adapter that can't be opened for lack of permission is reported `not_granted`.
- Snap plug inference: `alsa` is judged by `/proc/asound`, `hardware-observe` by the DRM EDID,
  and `/sys/module` needs `kernel-module-observe`; a capture claims no plug state.
- The realtime read runs on its own helper thread, so a slow bus can't delay other backends.
- Watches in a snap stop retrying a server the confinement refused.

### Changed

- Documentation follows the repository structure standard: decision log in
  `docs/DECISIONS.md`, changelog in `docs/CHANGELOG.md`.
- Hardware ranges and HDA codec dumps are cached per process and cleared on hotplug, so a free
  PCM is opened at most once and codecs aren't queried on every probe.
- HDMI/DP converters no longer report host channel and rate limits (they don't limit the link).
- ALSA routing evaluates configuration hooks (`load`, `pulse_load_if_running`), so the default
  device on a PulseAudio system resolves to the pulse plugin; the capture tool saves
  `/usr/share/alsa/*.conf`. The lab-pulseaudio fixture was recaptured.
- BlueZ, JACK and CEC reads run on helper threads, so a blocking call (e.g. opening a
  pipewire-jack client) can't push another backend past its deadline.
- The `pw-dump` parser keeps audio devices only, as the live client does.
- The native PipeWire client no longer fails when PipeWire 1.6 reports an error for one object
  (e.g. no Format on a suspended node); only core errors end the session.
- Bluetooth node names from a sound server are treated as personal (masked on export).
- ALSA routing resolution handles definitions that are `@func` calls (USB-Audio) and `card_name`.
- `scripts/check-passive.sh` allows control-device reads and non-blocking PCM opens when no
  sound server runs; it fails on any PCM opened while a server runs.
