#!/usr/bin/env bash
# SPDX-License-Identifier: LGPL-2.1-or-later
# gate-threads.sh — several threads probe at once, each with a context of its own, and it is the
# process's first probe. Runs in the build guest, which has two sound cards (scripts/provision.sh);
# no sound server is needed.
#
#   crash  many short processes, none may die: 8 probing threads, then 2 with 4 threads of the app
#          that open the cards themselves. glibc's per-thread cache is off, so that a damaged heap
#          shows. 300 processes: a fault that kills 1 in 100 is missed with a chance of 5 %.
#   races  one process under valgrind's helgrind: no race may involve snd_config_save, which walks
#          alsa-lib's configuration without a lock (AudioCaps 1.1.6 and earlier), while the app opens
#          PCMs whose definitions load on their first use
#   x11    over SSH with X11 forwarding libpulse connects to the X server (a socket of this script; no
#          X or PulseAudio server is needed). 1000 processes of 8 probing threads, none may die: with
#          AudioCaps 1.1.6, 16 of 1000 did. Then one process each, slowed down so that a fault shows
#          on every run: two threads in libXau at once, and an X server that hangs up. An X server
#          that never answers must not hold up the probe.
#
# Usage: bash scripts/gate-threads.sh [RUNS]     (default 300)
# AC_GATE_LIB=DIR checks the libaudiocaps.so in DIR instead of building one, for example an older release.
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

lib="${AC_GATE_LIB:-}"
if [ -z "$lib" ]; then
  cargo build --release -q -p audiocaps-ffi
  lib="$PWD/target/release"
fi
ln -sf libaudiocaps.so "$lib/libaudiocaps.so.1"
export LD_LIBRARY_PATH="$lib"
cat > "$work/threads.c" <<'C'
/* threads PROBING APP [DEADLINE_MS]: all start at the same moment; with a deadline, each prints its snapshot. */
#include <alsa/asoundlib.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include "audiocaps.h"
static pthread_barrier_t start;
static int print_snapshots;
static char options[64] = "{\"deadline_ms\":0}";
static void *probe(void *arg) {
    (void)arg;
    ac_context *c = ac_context_new();
    pthread_barrier_wait(&start);
    ac_snapshot *s = ac_probe(c, getenv("SCOPE"), options);
    if (!s) { fprintf(stderr, "probe: %s\n", ac_last_error()); exit(3); }
    if (print_snapshots) { char *j = ac_snapshot_json(s); if (j) puts(j); ac_string_free(j); }
    ac_snapshot_free(s);
    ac_context_free(c);
    return NULL;
}
/* The mistake of AudioCaps 1.1.6: writes out the configuration that alsa-lib shares. */
static void *save_shared(void) {
    for (int i = 0; i < 20; i++) {
        snd_config_t *c; snd_output_t *o;
        if (snd_config_update_ref(&c) < 0 || snd_output_buffer_open(&o) < 0) exit(5);
        snd_config_save(c, o);
        snd_output_close(o);
        snd_config_unref(c);
    }
    return NULL;
}
static void *app(void *arg) {
    static const char *names[] = {"default", "hw:0", "plughw:0", "sysdefault", "hw:1", "front"};
    const char *lazy = getenv("LAZY_PCMS");
    char name[32];
    pthread_barrier_wait(&start);
    if (getenv("SAVE_SHARED") && (size_t)arg == 0) return save_shared();
    for (size_t i = (size_t)arg; lazy && i < strtoul(lazy, NULL, 10); i += 4) {
        snd_pcm_t *p;
        snprintf(name, sizeof name, "lazy%zu.x", i);
        if (snd_pcm_open(&p, name, SND_PCM_STREAM_PLAYBACK, SND_PCM_NONBLOCK) < 0) exit(4);
        snd_pcm_close(p);
    }
    if (lazy) return NULL;
    for (size_t i = 0; i < 6; i++) {
        snd_pcm_t *p; snd_ctl_t *c;
        if (snd_pcm_open(&p, names[(i + (size_t)arg) % 6], SND_PCM_STREAM_PLAYBACK, SND_PCM_NONBLOCK) >= 0) snd_pcm_close(p);
        if (snd_ctl_open(&c, "hw:0", SND_CTL_NONBLOCK) >= 0) snd_ctl_close(c);
    }
    return NULL;
}
static void quiet(const char *f, int l, const char *fn, int e, const char *m, ...) { (void)f; (void)l; (void)fn; (void)e; (void)m; }
int main(int argc, char **argv) {
    if (argc != 3 && argc != 4) return 2;
    print_snapshots = argc == 4;
    if (argc == 4) snprintf(options, sizeof options, "{\"deadline_ms\":%lu}", strtoul(argv[3], NULL, 10));
    size_t n = strtoul(argv[1], NULL, 10), a = strtoul(argv[2], NULL, 10);
    pthread_t t[64];
    if (n + a == 0 || n + a > 64) return 2;
    snd_lib_error_set_handler(quiet);
    pthread_barrier_init(&start, NULL, (unsigned)(n + a));
    for (size_t i = 0; i < n + a; i++) pthread_create(&t[i], NULL, i < n ? probe : app, (void *)(i < n ? i : i - n));
    for (size_t i = 0; i < n + a; i++) pthread_join(t[i], NULL);
    return 0;
}
C
cc -std=gnu11 -O1 -g -Wall -Wextra -Werror -Iinclude "$work/threads.c" -L"$lib" -laudiocaps -lasound -pthread -o "$work/threads"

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

# 400 PCMs whose definitions alsa-lib loads on their first open, so that it changes its tree all through the probes.
mkdir "$work/alsa"
printf 'x {\n type null\n}\n' > "$work/alsa/lazy.conf"
for i in $(seq 0 399); do
  printf 'lazy%d.@hooks [ { func load files [ "%s" ] errors false } ]\n' "$i" "$work/alsa/lazy.conf"
done > "$work/alsa/alsa.conf"
# snd_config_save itself isn't named in a report: alsa-lib's inner functions have no names. These two are what it
# calls to walk the tree.
reader='snd_config_(iterator_first|is_array)'
# Only the ALSA layer, and no limit on reports: the others bring hundreds of harmless ones.
helgrind() { # [VAR=value...] PROBING APP
  local rc=0
  env ALSA_CONFIG_PATH="$work/alsa/alsa.conf" LAZY_PCMS=400 SCOPE='{"layers":["alsa_userspace"]}' "${@:1:$#-2}" timeout 600 \
    valgrind --tool=helgrind --fair-sched=yes --error-limit=no --num-callers=20 --log-file="$work/helgrind" \
    "$work/threads" "${@: -2}" || rc=$?
  [ "$rc" = 0 ] && grep -q 'ERROR SUMMARY' "$work/helgrind" && return 0
  say "races: helgrind did not finish (exit $rc)"; tail -n 5 "$work/helgrind"; fail=1; return 1
}
# The control: a thread that writes out the shared configuration itself must be caught, or the check proves nothing.
if helgrind SAVE_SHARED=1 0 4; then
  if grep -qE "$reader" "$work/helgrind"; then say "races: the control is caught"
  else say "races: FAILED, the control was not caught; the check proves nothing"; fail=1; fi
fi
if helgrind 2 4; then
  if grep -qE "$reader" "$work/helgrind"; then
    say "races: FAILED, another thread changes the configuration that AudioCaps writes out"
    grep -m1 -B12 -A12 -E "$reader" "$work/helgrind"; fail=1
  else say "races: none with snd_config_save"; fi
fi
cat > "$work/slow.c" <<'C'
/* LD_PRELOAD library that makes a fault show on every run.
 * SLOW=auth: takes the place of XauGetBestAuthByAddr, libxcb's way into libXau: 50 ms, and exit 66 if a second
 *   thread comes in meanwhile. (XauFileName itself can't be replaced: libXau calls it internally.)
 * SLOW=write: waits 50 ms before each write to an X server. libxcb looks for a hang-up just before it writes, so
 *   only a hang-up between the two raises SIGPIPE. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/uio.h>
#include <sys/un.h>
#include <unistd.h>
static int slow(const char *what) { const char *s = getenv("SLOW"); return s && !strcmp(s, what); }
void *XauGetBestAuthByAddr(void);
void *XauGetBestAuthByAddr(void) {
    static atomic_int inside;
    static const char seen[] = "libXau called\n";
    if (!slow("auth")) return NULL;
    (void)!write(2, seen, sizeof seen - 1);
    if (atomic_fetch_add(&inside, 1)) _exit(66);
    usleep(50000);
    atomic_fetch_sub(&inside, 1);
    return NULL; /* no login data */
}
static void wait_if_x(int s) {
    struct sockaddr_un a = {0};
    socklen_t n = sizeof a;
    static const char seen[] = "X11 write\n";
    if (!slow("write") || getpeername(s, (struct sockaddr *)&a, &n) || a.sun_family != AF_UNIX) return;
    if (!strstr(a.sun_path, ".X11-unix")) return;
    (void)!write(2, seen, sizeof seen - 1);
    usleep(50000);
}
ssize_t sendmsg(int s, const struct msghdr *m, int flags) {
    ssize_t (*next)(int, const struct msghdr *, int);
    *(void **)&next = dlsym(RTLD_NEXT, "sendmsg");
    wait_if_x(s);
    return next(s, m, flags);
}
ssize_t writev(int s, const struct iovec *v, int n) {
    ssize_t (*next)(int, const struct iovec *, int);
    *(void **)&next = dlsym(RTLD_NEXT, "writev");
    wait_if_x(s);
    return next(s, v, n);
}
C
cc -shared -fPIC -Wall -Wextra -Werror "$work/slow.c" -ldl -o "$work/slow.so"
cat > "$work/x-server.py" <<'PY'
"""x-server.py SOCKET refuse|hang-up|silent: answers the X11 setup with "no", closes after 20 ms, or never answers."""
import socket, sys, time
s = socket.socket(socket.AF_UNIX); s.bind(sys.argv[1]); s.listen(128)
print("ready", flush=True)
kept = []
while True:
    c = s.accept()[0]
    if sys.argv[2] == "silent": kept.append(c); continue
    if sys.argv[2] == "refuse":
        try: c.recv(4096); c.sendall(b"\0\4\13\0\0\0\1\0nope")
        except OSError: pass
    if sys.argv[2] == "hang-up": time.sleep(0.02)
    c.close()
PY
display=":$((70 + $$ % 20))"
mkdir -p /tmp/.X11-unix
xsock="/tmp/.X11-unix/X${display#:}"
[ ! -e "$xsock" ] || { say "x11: FAILED, $xsock exists"; exit 1; }
server=""
stop_x() { [ -z "$server" ] || { kill "$server" 2>/dev/null || true; wait "$server" 2>/dev/null || true; }; server=""; rm -f "$xsock"; }
start_x() { # refuse|hang-up|silent
  stop_x
  : > "$work/x.log"
  python3 "$work/x-server.py" "$xsock" "$1" > "$work/x.log" & server=$!
  for _ in $(seq 50); do ! grep -q ready "$work/x.log" || return 0; sleep 0.1; done
  say "x11: FAILED, the X socket did not start"; exit 1
}
trap 'stop_x; rm -rf "$work"' EXIT
over_ssh() { # [VAR=value...] DEADLINE_MS
  local vars=("${@:1:$#-1}") rc=0
  { env -u XAUTHORITY SSH_CONNECTION=gate DISPLAY="$display" PULSE_SERVER="unix:$work/no-server" "${vars[@]}" \
      timeout 60 "$work/threads" 8 0 "${@: -1}" > "$work/out" 2> "$work/err"; } 2>/dev/null || rc=$?
  return "$rc"
}
one_over_ssh() { # NAME SLOW MARK: one process with the library above; MARK must show up 8 times
  local rc=0 seen
  over_ssh LD_PRELOAD="$work/slow.so" SLOW="$2" 0 || rc=$?
  seen="$(grep -c "$3" "$work/err" || true)"
  if [ "$rc" != 0 ]; then say "x11: $1: FAILED, exit $rc"; fail=1
  elif [ "$seen" -lt 8 ]; then say "x11: $1: FAILED, '$3' $seen times instead of 8; the check proves nothing"; fail=1
  else say "x11: $1: ok"; fi
}
start_x refuse
bad=0; last=""
for _ in $(seq 1000); do
  rc=0; over_ssh GLIBC_TUNABLES=glibc.malloc.tcache_count=0 0 || rc=$?
  [ "$rc" = 0 ] || { bad=$((bad + 1)); last=" (last exit $rc)"; }
done
say "x11: $bad of 1000 processes failed$last"
[ "$bad" = 0 ] || fail=1
one_over_ssh "one thread at a time in libXau (else exit 66)" auth "libXau called"
start_x hang-up
one_over_ssh "the X server hangs up (SIGPIPE: exit 141)" write "X11 write"
start_x silent
rc=0; began="$(date +%s%N)"; over_ssh 150 || rc=$?
took=$((($(date +%s%N) - began) / 1000000))
timeouts="$(grep -c 'server backend deadline' "$work/out" || true)"
say "x11: server that never answers: exit $rc after $took ms, $timeouts of 8 probes say timeout for PulseAudio (150 ms deadline)"
if [ "$rc" != 0 ] || [ "$took" -gt 2000 ] || [ "$timeouts" != 8 ]; then fail=1; fi
[ "$fail" = 0 ] && echo "gate-threads: PASS" || { echo "gate-threads: FAIL"; exit 1; }
