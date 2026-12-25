# Windows hardware checklist (WS3)

The lab's Windows 11 guest has an emulated HDA codec and no HDMI receiver. The HDMI/DP sink chain on
Windows is covered by fixtures and unit tests only (`tests/fixtures/synthetic-win-hdmi-tv`,
`crates/audiocaps-backends/tests/windows.rs`), and no claim of real HDMI coverage is made until these
checks are run on real hardware. They are for the maintainer, on a Windows 11 PC with a real HDMI receiver
or TV. Each check says what to run and what to compare.

Run everything from the release tarball's `bin\audiocaps.exe` (or a CI artifact), in a normal user
session. Nothing here changes Windows' audio settings unless a step says so.

## Before you start

- Note the GPU, its driver version, the receiver or TV model and how they're connected: direct, through a
  receiver, or ARC/eARC.
- These notes, `dump.json` and `probe.json` stay on your machine. Don't commit them or attach them anywhere
  public: they identify your hardware (PII Redaction Standard). If an issue ever needs a dump, use
  `audiocaps capture`, which redacts by default, and check its report first.
- Have the receiver's spec sheet ready for its supported formats.
- Leave a long piece of music playing in any player for the passive checks.

## 1. Endpoints and identity

1. `audiocaps wasapi-dump > dump.json`
2. In `dump.json`, the HDMI output has `form_factor: 9`. Its `jacks` show `is_connected: true`.
3. Check the HDMI output's `sink` block. `manufacturer_id` and `product_id` should match the monitor's
   EDID, and `description` should be the receiver's or TV's name.
4. Check `monitors`. The receiver or TV is there with an `edid_hex`.
5. `audiocaps probe > probe.json`. On the HDMI endpoint, check the following.
   - `sink.identity` names the receiver or TV correctly (manufacturer, model).
   - The `pnp_device` correlation key for the monitor has `"confidence": "measured"`.

**Report:** whether the join was `measured`. If not, report what `sink` and `monitors` held. Driver byte
order for the IDs is the most likely difference.

## 2. What the sink accepts

1. In `probe.json`, compare `sink.audio_descriptors` with the receiver's spec sheet: LPCM channels and
   rates, AC-3, E-AC-3, DTS, DTS-HD, TrueHD/MAT.
2. Compare the endpoint's `kernel_driver` layer (exclusive mode) with Windows' own list. Open Sound settings
   → the HDMI device → Properties → Supported formats, and the Advanced tab's exclusive-mode format list.

**Report:** any codec or rate that differs, and in which direction.

## 3. Passthrough

1. Check the `wasapi_exclusive` effective set's `passthrough`. It should list what both the driver and the
   sink take.
2. If a player is available that bitstreams through WASAPI exclusive mode (for example IceFin Player or
   mpv with `--audio-spdif`), play an E-AC-3 and a TrueHD sample. The receiver's display should show the
   codec.

**Report:** each codec AudioCaps listed, and whether the receiver showed it.

## 4. Presence and standby

1. Put the receiver or TV in standby and run `audiocaps probe` again. `sink_presence.present` follows what
   the driver says. `eld_valid` is always `unknown` on Windows.
2. Unplug the HDMI cable, or switch the receiver to another input, and run it once more.

**Report:** the `present` value in each state, and whether the endpoint turned `unplugged`.

## 4b. The watch follows changes

1. Run `audiocaps watch` and leave it open.
2. Turn the receiver or TV off and on, unplug and replug HDMI, and change the default output in Sound
   settings, then change it back.
3. Each change should print an update with the cause `WindowsDevice` within about a second. After a TV or
   receiver swap, the HDMI endpoint's formats should follow the new sink.

## 5. Exclusive mode refused

1. Sound settings → the HDMI device → Properties → Advanced: turn off "Allow applications to take exclusive
   control". Run `audiocaps probe`. The endpoint's `kernel_driver` layer should be `unknown` with
   `not_granted` and the setting named.
2. Turn the setting back on.

## 6. Running audio is not disturbed

1. With music playing to the HDMI output, run `audiocaps probe` ten times. In PowerShell:
   `1..10 | % { .\audiocaps.exe probe --quiet }`
2. Listen for any dropout, click or pause.

**Report:** whether you heard anything. The probe never calls `IAudioClient::Initialize`, so there should
be nothing.

## 7. Captures for fixtures

Once `audiocaps capture` writes Windows captures (WS3 11.7), run it and attach the tarball. It is
redacted, but check the report it prints before sharing it.

## What to send back

The answers above, `dump.json` and `probe.json`. Both hold device names and IDs, so share them privately
or after `audiocaps capture`'s redaction, not in a public issue.
