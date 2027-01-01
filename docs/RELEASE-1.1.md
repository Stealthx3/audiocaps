<!-- SPDX-License-Identifier: LGPL-2.1-or-later -->
# Release 1.1 plan (Linux)

Status: **1.1.0** released 17 Dec (`v1.1.0`); **1.1.1** and **1.1.2** released 18 Dec (`v1.1.1`: `sink_presence` in HDA
standby, #15; `v1.1.2`: `can_play` checks a carrier against all of the sink's audio blocks, #17). **1.1.3** (release PR
`chore/release-1.1.3`) ties cached PCM ranges to the HDMI sink (#19). IceFin Player's run against the
merged library passed (carrier branch, one long-running process: avsim-public 161/161, parity 306/306, 0 regressions);
the maintainer said yes on 24 Dec; proof as above. The coordinating session tags `v1.1.3` on the merge commit and publishes the GitHub release with
the tarball and checksum, built the same way as 1.1.0. **1.1.4** (31 Dec, tag `v1.1.4` on
`bd7270c`, from the patch line `release/1.1.x`) carries the review fixes C-01 to C-07, C-10 and C-11 and the zbus
update; its tarball is the one built and tested in the lab on that code. **1.1.5** (31 Dec, tag `v1.1.5` on
`fd33276`, same line) takes USB serials out of Linux captures (#57, #59, #61); the library is unchanged, and its tarball
is the CI build tested in the lab. **1.1.6** (1 Jan 2027, tag `v1.1.6` on `81881ff`, same line; #72, #73) closes a
PipeWire session without touching freed memory, a fault of every version since 1.0.0, and moves zbus to 6.12; its tarball
is the CI build of that commit. **1.1.7** (1 Jan 2027, tag `v1.1.7` on `ca23e8a`, same line; #78) reads the ALSA
configuration without touching the tree alsa-lib shares with the app, creates its PulseAudio context on a thread of its
own over SSH with X11 forwarding, and no longer calls passthrough known when PulseAudio lists no formats; its tarball is
the CI build of that commit. The tasks are tracked in `docs/PLAN.md` (Phase 10).

IceFin Player adopted 1.0.0 and found three gaps (icefin-player#283). It works around all three for now,
so none of them blocks it. 1.1 closes them without breaking 1.0 consumers. This ships as 1.1.0. The
EDID video back-port from IceCaps (decision of 29 Nov) becomes 1.2.0, under the same compatibility
rules, unless it is ready before 1.1.0 is tagged (decision of 17 Dec).

## Compatibility rules

- **C ABI:** `AC_ABI_VERSION` stays 1 and `libaudiocaps.so.1` keeps its soname. No function, constant or
  struct changes signature. The only new things are JSON fields and one new watch cause.
- **Snapshot schema:** additive within v1. `SCHEMA_VERSION` goes from 1.7.0 to 1.8.0. New fields are
  optional and left out when not known, so a 1.0 reader that ignores unknown keys sees the same snapshot
  as before.
- **Behaviour a 1.0 consumer relies on doesn't change:**
  - `endpoint.sink` is still present only when the ELD is valid.
  - `ac_can_play` answers every request without the new `carrier` field exactly as before.

## (a) A sink that is present but whose ELD isn't valid

Today a receiver in standby (monitor present, ELD invalid) shows the same as an unplugged cable: no
`sink`, and the sink layer is `unknown` with "nothing connected".

- **New `endpoint.sink_presence`** for HDMI/DP playback endpoints, when the `sink` field group is in
  scope:
  - `present` (`Value<bool>`): the kernel's jack control `HDMI/DP,pcm=<N> Jack`, else the ELD text's
    `monitor_present`;
  - `eld_valid` (`Value<bool>`): a non-zero ELD control, else the ELD text's `eld_valid`;
  - `last_sink` (optional `SinkRecord`): the sink record from the watch's or runtime's previous
    snapshot of the same endpoint, while `present && !eld_valid`. It is the "last descriptors"; its
    provenance keeps the time it was read.
- **The sink layer** stays `unknown` (`not_exposed`) in that state, with the detail "a sink is present,
  but its ELD isn't valid (standby, or still negotiating)" instead of "nothing connected".
- `sink` itself stays empty, so 1.0 consumers behave as before.

## (b) `ac_can_play` checks the carrier for passthrough

Today a compressed codec answers yes as soon as the path lists it (`query.rs`). Passthrough also needs
the IEC 61937 carrier to fit the path:

| Codec | Carrier |
| --- | --- |
| AC-3, DTS | 2 channels at 48 kHz |
| E-AC-3 | 2 channels at 192 kHz |
| TrueHD, DTS-HD MA | 8 channels at 192 kHz (HBR) |

- A new optional request field, `carrier` (`{"channels", "rate_hz"}`), asks for the check: they're
  checked against the path's channels and rates, as for LPCM. The answer is `no` with the carrier
  named, or `unknown` when the path's channels or rates aren't known.
- Without `carrier`, the answer is exactly 1.0's: for a compressed codec, the top-level `channels`,
  `rate_hz` and `bits` describe the content and are ignored. (Review of audiocaps#10: reading them
  as the carrier would have turned 1.0's yes for 5.1 AC-3 on a 2-channel S/PDIF path into a no.)
- `docs/consumers.md` gives the carrier table and the IceFin-style calls.

## (c) The watch hears ALSA control events

Today the watch listens to inotify on `/dev/snd`, PipeWire and PulseAudio. A receiver waking changes the
ELD through an ALSA control event only, so under plain ALSA the watch never fires.

- **New watch source:** per card, `snd_ctl_open(hw:N, nonblock)` plus `snd_ctl_subscribe_events`. Nothing
  else is opened, and opening the control interface doesn't touch any PCM a sound server holds.
  - It opens only when the scope includes playback endpoints and the sink chain or ALSA layer.
  - It reopens the card set after a kernel (`/dev/snd`) event.
- **An event counts** only when the element is `ELD`, or a jack control whose name starts with `HDMI` or
  `DP`, and its value, info or presence changed. Other control traffic, such as volume, is drained and
  ignored.
- **When one counts:** new cause `alsa_control`. The sysfs/procfs cache is dropped, so the ELD text is
  re-read, and the watched scope is re-probed. As before, an update is delivered only if something in
  scope changed.

## Tests

- **Unit:** the control-name filter; `can_play` with and without `carrier`, including 1.0-style calls
  with the content's 5.1/7.1 layout on a 2-channel path (still yes) and E-AC-3's carrier there (no).
- **Fixtures:** `synthetic-hdmi-earc-cec` with the ELD control zeroed and the jack control on (made in a
  temporary copy by the test):
  - `sink_presence` is `present: true, eld_valid: false`, `sink` is empty, and the layer detail names
    standby;
  - with the jack off: `present: false`;
  - probing over a previous snapshot fills `last_sink`.
- **Goldens:** snapshot goldens with HDMI endpoints gain `sink_presence`. Re-blessed in the lab, diffs
  reviewed so only that field changes.
- **Schema:** `schema/audiocaps-snapshot-v1.schema.json` regenerated; the existing schema test checks it.

## Lab checks

At most 3 guests on the host across all sessions; count before starting one.

- **`main`:** `scripts/gate.sh` (fmt, clippy `-D warnings`, test, deny), and the fuzz targets building.
- **`capture` (phase snapshots, standard kernel):** `snd-dummy` loaded.
  - A test helper adds a user control named `HDMI/DP,pcm=0 Jack` to the dummy card and toggles it: the
    watch must deliver an `alsa_control` update within a second, under plain ALSA with no server.
  - Toggling a dummy volume control must deliver nothing.
- **`main`:** `scripts/gate-examples.sh`, so the C, C++, Python and C# examples still pass against the
  1.1 library: the ABI 1 check.
