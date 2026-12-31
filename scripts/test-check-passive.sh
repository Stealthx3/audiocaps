#!/usr/bin/env bash
# SPDX-License-Identifier: LGPL-2.1-or-later
# Tests scripts/check-passive.sh: a check that ran nothing, or whose command failed, must not say ok. Needs
# strace and cc; touches no sound device. Run in a guest or in CI.
set -uo pipefail
cd "$(dirname "$0")/.."
t="$(mktemp -d)"; trap 'rm -rf "$t"' EXIT
export CAPTURE_OUT="$t/captures"
bad=0
want() { # name, pass|fail, text the output must hold, command
  local out rc=0; out="$(PASSIVE_CMD="$4" bash scripts/check-passive.sh 2>&1)" || rc=$?
  if { [ "$2" = pass ] && [ $rc = 0 ]; } || { [ "$2" = fail ] && [ $rc != 0 ]; } && grep -q "$3" <<< "$out"; then
    echo "ok   $1"
  else echo "FAIL $1: exit $rc"; echo "$out" | tail -4; bad=1; fi
}
printf 'int main(void) { return 0; }\n' | cc -static -x c -o "$t/opens-nothing" -
printf '#!/bin/sh\ncat /etc/hostname >/dev/null; exit 3\n' > "$t/exits-3"; chmod +x "$t/exits-3"
want "a passive command passes" pass "passive check: ok" "cat /etc/hostname"
want "a missing command fails" fail "PASSIVE CHECK FAILED: the traced command exited" "audiocaps-that-does-not-exist probe"
want "a failing command fails" fail "exited 3" "$t/exits-3"
want "a trace without an opened file fails" fail "holds no opened file" "$t/opens-nothing"
exit $bad
