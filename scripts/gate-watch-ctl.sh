#!/usr/bin/env bash
# SPDX-License-Identifier: LGPL-2.1-or-later
# gate-watch-ctl.sh — release 1.1 check (docs/RELEASE-1.1.md, gap c), in the capture VM with no
# sound server running: under plain ALSA, `audiocaps watch` must re-probe when an HDMI/DP jack
# control changes, and ignore other control traffic (a volume change).
#
# snd-dummy has no HDMI controls, so the check adds a user control named `HDMI/DP,pcm=0 Jack` to the
# dummy card (snd_ctl_elem_add_boolean), toggles it, and removes it afterwards. Nothing on the host is
# touched. AUDIOCAPS=path/to/audiocaps picks the CLI (default: the one on PATH).
set -euo pipefail
bin=${AUDIOCAPS:-audiocaps}
work=$(mktemp -d)
say() { printf '%-44s %s\n' "$1" "$2"; }

sudo modprobe snd-dummy pcm_devs=1 pcm_substreams=1
trap 'kill "${pid:-0}" 2>/dev/null || true; sudo modprobe -r snd-dummy 2>/dev/null || true' EXIT
sleep 1
card=$(awk '/Dummy/ {print $1; exit}' /proc/asound/cards)
[ -n "$card" ] || { echo "no snd-dummy card"; exit 2; }
# The control devices are root:audio; the watch and the helper run as root here (VM only).
sudo env AUDIOCAPS_WATCH_TRACE=1 "$bin" watch >"$work/updates" 2>"$work/trace" &
pid=$!
sleep 3

rc=0
sudo python3 - "$card" "$work/trace" <<'PY' || rc=$?
import ctypes as C, subprocess, sys, time
card, trace = int(sys.argv[1]), sys.argv[2]
a = C.CDLL("libasound.so.2")
ctl = C.c_void_p()
assert a.snd_ctl_open(C.byref(ctl), f"hw:{card}".encode(), 0) == 0
eid = C.c_void_p(); a.snd_ctl_elem_id_malloc(C.byref(eid))
a.snd_ctl_elem_id_set_interface(eid, 0)                      # SND_CTL_ELEM_IFACE_CARD
a.snd_ctl_elem_id_set_name(eid, b"HDMI/DP,pcm=0 Jack")
assert a.snd_ctl_elem_add_boolean(ctl, eid, 1) == 0
val = C.c_void_p(); a.snd_ctl_elem_value_malloc(C.byref(val)); a.snd_ctl_elem_value_set_id(val, eid)

def causes():
    return [l for l in open(trace) if "AlsaControl" in l]

time.sleep(1.5)
base = len(causes())                                          # adding the control may count once
subprocess.run(["amixer", "-q", "-c", str(card), "sset", "Master", "40%"], check=True)
subprocess.run(["amixer", "-q", "-c", str(card), "sset", "Master", "60%"], check=True)
time.sleep(1.5)
volume = len(causes()) - base
results = []
for state in (1, 0, 1):
    before = len(causes())
    a.snd_ctl_elem_value_set_boolean(val, 0, state)
    assert a.snd_ctl_elem_write(ctl, val) >= 0
    t0 = time.monotonic(); hit = None
    while time.monotonic() - t0 < 1.0:
        if len(causes()) > before: hit = time.monotonic() - t0; break
        time.sleep(0.01)
    results.append(hit)
a.snd_ctl_elem_remove(ctl, eid)
a.snd_ctl_close(ctl)
print(f"volume changes that re-probed: {volume}")
for s, h in zip((1, 0, 1), results):
    print(f"jack -> {s}: " + (f"re-probe after {h*1000:.0f} ms" if h is not None else "NO re-probe within 1 s"))
ok = volume == 0 and all(h is not None for h in results)
print("RESULT", "PASS" if ok else "FAIL")
sys.exit(0 if ok else 1)
PY
echo "trace lines:"; sed -n '1,20p' "$work/trace"
exit $rc
