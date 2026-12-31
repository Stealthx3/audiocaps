# Vendored test data

## `icecaps-edid/`: IceCaps' shared EDID parity set, version 1.2

- **Source:** the `parity/` folder of IceCaps (`Stealthx3/icecaps`, LGPL-2.1-or-later), copied unchanged at commit
  `a421b820219204f90de1b09867a8bcbcae3dccee` (set 1.2: 23 vectors, 9 of them marked synthetic).
- **What it checks:** AudioCaps and DisplayCaps each carry their own copy of AudioCaps' EDID parser. These vectors keep
  the copies reading every EDID the same way. The folder's own `README.md` describes the set.
- **Runner:** `crates/audiocaps-backends/tests/icecaps_parity.rs`, adapted from IceCaps'
  `crates/icecaps-parity/src/{facts,audiocaps,lib}.rs` (unchanged since set 1.0). It:
  - checks every vector against `manifest.json`'s SHA-256 and length;
  - turns `parse_edid`'s answer, and the sink key from a replay, into the facts;
  - compares them with `expected/`, allowing only this library's lines in `known-differences.tsv`.
- **Updating:** copy the new `parity/` over this folder unchanged, then record the new commit here. Don't edit the
  files here: a fix to the set belongs in IceCaps.
