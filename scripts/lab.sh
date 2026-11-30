#!/usr/bin/env bash
# icesuite-devkit shim: moved to icesuite-devkit as `icesuite lab` (version pinned in .icesuite.json). Removed in the cleanup.
ICESUITE_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"; export ICESUITE_ROOT
if command -v icesuite >/dev/null 2>&1; then exec icesuite lab "$@"; fi
v="$(sed -n 's/.*"devkit": *"\([^"]*\)".*/\1/p' "$ICESUITE_ROOT/.icesuite.json")"
exec npx -y --package="https://github.com/Stealthx3/icesuite-devkit/releases/download/v$v/icesuite-devkit-$v.tgz" icesuite lab "$@"
