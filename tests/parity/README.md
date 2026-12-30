# Vendored test data

## `icecaps-edid/`: IceCaps' shared EDID parity set, version 1.1

- **Source:** the `parity/` folder of IceCaps (`Stealthx3/icecaps`, LGPL-2.1-or-later), copied unchanged at commit
  `3bca7745ec34cfee2839a795785a78bc911734c3` (set 1.1: 21 vectors, 7 of them synthetic). Until that repository is on GitHub, the copy here is the pinned one.
- **What it checks:** AudioCaps and DisplayCaps each carry their own copy of AudioCaps' EDID parser. These vectors keep
  the copies reading every EDID the same way. The folder's own `README.md` describes the set.
- **Runner:** `crates/audiocaps-backends/tests/icecaps_parity.rs`, adapted from IceCaps'
  `crates/icecaps-parity/src/{facts,audiocaps,lib}.rs` (unchanged between set 1.0 and 1.1). It:
  - checks every vector against `manifest.json`'s SHA-256 and length;
  - turns `parse_edid`'s answer, and the sink key from a replay, into the facts;
  - compares them with `expected/`, allowing only this library's lines in `known-differences.tsv`.
- **Updating:** copy the new `parity/` over this folder unchanged, then record the new commit here. Don't edit the
  files here: a fix to the set belongs in IceCaps.
