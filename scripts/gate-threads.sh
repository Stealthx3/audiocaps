#!/usr/bin/env bash
# SPDX-License-Identifier: LGPL-2.1-or-later
# gate-threads.sh — several threads probe at once, each with a context of its own, and it is the
# process's first probe. Runs in the build guest, which has two sound cards (scripts/provision.sh);
# no sound server is needed.
#
#   crash  many short processes, none may die: 8 probing threads, then 2 with 4 threads of the app
#          that open the cards themselves. glibc's per-thread cache is off, so that a damaged heap
#          shows. 300 processes: a fault that kills 1 in 100 is missed with a chance of 5 %.
#   races  one process under valgrind's helgrind: no race may involve snd_config_save, which reads
#          alsa-lib's configuration without a lock (AudioCaps 1.1.6 and earlier)
#
# Usage: bash scripts/gate-threads.sh [RUNS]     (default 300)
set -euo pipefail
cd "$(dirname "$0")/.."
. ~/.cargo/env 2>/dev/null || true
runs="${1:-300}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fail=0
say() { printf '%s\n' "$*"; }

cards="$(grep -cE '^ *[0-9]+ \[' /proc/asound/cards 2>/dev/null || true)"
[ "${cards:-0}" -ge 2 ] || { say "gate-threads: FAIL (${cards:-0} sound cards, needs 2; see scripts/provision.sh)"; exit 1; }
[ -r /dev/snd/controlC0 ] || { say "gate-threads: FAIL (no access to /dev/snd; is the user in the group audio?)"; exit 1; }
command -v valgrind >/dev/null || { say "gate-threads: FAIL (valgrind not installed)"; exit 1; }

cargo build --release -q -p audiocaps-ffi
ln -sf libaudiocaps.so target/release/libaudiocaps.so.1
export LD_LIBRARY_PATH="$PWD/target/release"
cat > "$work/threads.c" <<'C'
/* threads PROBING APP: all start at the same moment. */
#include <alsa/asoundlib.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include "audiocaps.h"
static pthread_barrier_t start;
static void *probe(void *arg) {
    (void)arg;
    ac_context *c = ac_context_new();
    pthread_barrier_wait(&start);
    ac_snapshot *s = ac_probe(c, NULL, "{\"deadline_ms\":0}");
    if (!s) { fprintf(stderr, "probe: %s\n", ac_last_error()); exit(3); }
    ac_snapshot_free(s);
    ac_context_free(c);
    return NULL;
}
static void *app(void *arg) {
    static const char *names[] = {"default", "hw:0", "plughw:0", "sysdefault", "hw:1", "front"};
    pthread_barrier_wait(&start);
    for (size_t i = 0; i < 6; i++) {
        snd_pcm_t *p; snd_ctl_t *c;
        if (snd_pcm_open(&p, names[(i + (size_t)arg) % 6], SND_PCM_STREAM_PLAYBACK, SND_PCM_NONBLOCK) >= 0) snd_pcm_close(p);
        if (snd_ctl_open(&c, "hw:0", SND_CTL_NONBLOCK) >= 0) snd_ctl_close(c);
    }
    return NULL;
}
static void quiet(const char *f, int l, const char *fn, int e, const char *m, ...) { (void)f; (void)l; (void)fn; (void)e; (void)m; }
int main(int argc, char **argv) {
    if (argc != 3) return 2;
    size_t n = strtoul(argv[1], NULL, 10), a = strtoul(argv[2], NULL, 10);
    pthread_t t[64];
    if (n + a == 0 || n + a > 64) return 2;
    snd_lib_error_set_handler(quiet);
    pthread_barrier_init(&start, NULL, (unsigned)(n + a));
    for (size_t i = 0; i < n + a; i++) pthread_create(&t[i], NULL, i < n ? probe : app, (void *)i);
    for (size_t i = 0; i < n + a; i++) pthread_join(t[i], NULL);
    return 0;
}
C
cc -std=gnu11 -O1 -g -Wall -Wextra -Werror -Iinclude "$work/threads.c" -Ltarget/release -laudiocaps -lasound -pthread -o "$work/threads"

crash() { # PROBING APP
  local bad=0 rc
  : > "$work/log"
  for _ in $(seq "$runs"); do
    rc=0
    { GLIBC_TUNABLES=glibc.malloc.tcache_count=0 timeout 60 "$work/threads" "$1" "$2" > /dev/null 2> "$work/err"; } 2>/dev/null || rc=$?
    [ "$rc" = 0 ] || { bad=$((bad + 1)); echo "exit $rc: $(tail -n 1 "$work/err" | cut -c1-120)" >> "$work/log"; }
  done
  say "crash: $1 probing threads, $2 of the app: $bad of $runs processes failed"
  [ "$bad" = 0 ] || { sort "$work/log" | uniq -c | sort -rn | head -5; fail=1; }
}
crash 8 0
crash 2 4

rc=0
timeout 600 valgrind --tool=helgrind --num-callers=20 --log-file="$work/helgrind" "$work/threads" 2 4 || rc=$?
if [ "$rc" != 0 ] || ! grep -q 'ERROR SUMMARY' "$work/helgrind"; then
  say "races: helgrind did not finish (exit $rc)"; tail -n 5 "$work/helgrind"; fail=1
elif grep -q 'snd_config_save' "$work/helgrind"; then
  say "races: FAILED, snd_config_save races with another thread"; grep -m1 -B12 -A12 'snd_config_save' "$work/helgrind"; fail=1
else
  say "races: none in snd_config_save"
fi
[ "$fail" = 0 ] && echo "gate-threads: PASS" || { echo "gate-threads: FAIL"; exit 1; }
