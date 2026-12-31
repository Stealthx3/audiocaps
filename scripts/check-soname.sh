#!/usr/bin/env bash
# SPDX-License-Identifier: LGPL-2.1-or-later
# The soname, three ways (refinement C-01): a normal build of audiocaps-ffi has libaudiocaps.so.1; a cdylib
# that links the crate with default features off gets no soname from it; with the `soname` feature on,
# Cargo passes it on (the reason for the feature). Used by gate-examples.sh and CI. Prints one line per
# check; exits 1 if any fails.
set -euo pipefail
cd "$(dirname "$0")/.."
. ~/.cargo/env 2>/dev/null || true
fail=0; say() { printf '%-44s %s\n' "$1" "$2"; }
so() { readelf -d "$1" | sed -n 's/.*SONAME.*\[\(.*\)\]/\1/p'; }

cargo build --release -q --locked -p audiocaps-ffi
got="$(so target/release/libaudiocaps.so)"
[ "$got" = libaudiocaps.so.1 ] && say "soname" "ok ($got)" || { say soname "FAIL (${got:-none})"; fail=1; }

dep="$PWD/target/soname-probe/src-crate"; rm -rf "$dep"; mkdir -p "$dep/src"
cp Cargo.lock "$dep/"
echo 'pub use audiocaps::ac_version;' > "$dep/src/lib.rs"
for feat in off on; do
  f='default-features = false'; [ "$feat" = on ] && f='default-features = false, features = ["soname"]'
  cat > "$dep/Cargo.toml" <<TOML
[package]
name = "soname-probe"
version = "0.0.0"
edition = "2021"
[lib]
crate-type = ["cdylib"]
[dependencies]
audiocaps-ffi = { path = "$PWD/crates/audiocaps-ffi", $f }
[workspace]
TOML
  if CARGO_TARGET_DIR="$PWD/target/soname-probe" cargo build -q --offline --release \
       --manifest-path "$dep/Cargo.toml" 2>"$dep/build.err"; then
    got="$(so target/soname-probe/release/libsoname_probe.so)"
    want=""; [ "$feat" = on ] && want=libaudiocaps.so.1
    [ "$got" = "$want" ] && say "soname in a dependent cdylib, feature $feat" "ok (${got:-none})" \
      || { say "soname in a dependent cdylib, feature $feat" "FAIL (${got:-none})"; fail=1; }
  else
    say "soname in a dependent cdylib, feature $feat" "FAIL: build: $(tail -c 300 "$dep/build.err")"; fail=1
  fi
done
exit "$fail"
