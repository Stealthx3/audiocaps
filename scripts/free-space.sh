# SPDX-License-Identifier: LGPL-2.1-or-later
# Sourced by the release build scripts. need_free_gb GB DIR... fails early, with a clear message,
# when a filesystem holding one of DIR has less than GB GiB free. A full disk otherwise shows up
# only as a terse dpkg or cargo error deep in the build. AUDIOCAPS_MIN_FREE_GB overrides GB.
need_free_gb() {
  local want="${AUDIOCAPS_MIN_FREE_GB:-$1}" dir avail_kb
  shift
  for dir in "$@"; do
    mkdir -p "$dir"
    avail_kb="$(df -Pk "$dir" | awk 'NR==2 {print $4}')"
    if [ "$avail_kb" -lt $((want * 1024 * 1024)) ]; then
      echo "not enough disk space: $dir has $((avail_kb / 1024 / 1024)) GiB free, $want GiB needed." >&2
      echo "Free space first (for example rm -rf target/debug, podman system prune), or set AUDIOCAPS_MIN_FREE_GB." >&2
      return 1
    fi
  done
}
