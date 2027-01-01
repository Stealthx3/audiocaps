#!/usr/bin/env bash
# SPDX-License-Identifier: LGPL-2.1-or-later
# provision.sh — idempotent setup of the build guest (lab-audiocaps-main). Runs inside the guest only.
# Usage: scripts/lab.sh run 'bash scripts/provision.sh'
# The first run ends with "reboot needed": gate-threads.sh needs the kernel with sound drivers.
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
sudo apt-get update -qq
sudo apt-get install -y -qq build-essential pkg-config clang libclang-dev git curl strace \
  libasound2-dev libpipewire-0.3-dev libspa-0.2-dev libpulse-dev libjack-jackd2-dev libdbus-1-dev \
  mono-mcs mono-runtime valgrind >/dev/null
if ! command -v rustup >/dev/null && [ ! -x "$HOME/.cargo/bin/rustup" ]; then
  curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
fi
. "$HOME/.cargo/env"
# rust-toolchain.toml in the repo pins the version and components; this installs it.
rustup show active-toolchain >/dev/null 2>&1 || rustup toolchain install stable --profile minimal -c rustfmt,clippy
command -v cargo-deny >/dev/null || cargo install --locked cargo-deny --quiet
# Fuzzing (phase 2): fuzz/rust-toolchain.toml pins a nightly; cargo-fuzz drives libFuzzer.
(cd fuzz 2>/dev/null && rustup show active-toolchain >/dev/null 2>&1) || true
command -v cargo-fuzz >/dev/null || cargo install --locked cargo-fuzz --quiet
grep -q 'cargo/env' "$HOME/.bashrc" || echo '. "$HOME/.cargo/env"' >> "$HOME/.bashrc"
# Two sound cards for gate-threads.sh: the emulated HDA one and snd-dummy. Debian's cloud kernel has no
# sound drivers, so the standard kernel is installed and made the default.
sudo apt-get install -y -qq linux-image-amd64 alsa-utils kmod libasound2-plugins >/dev/null
echo snd-dummy | sudo tee /etc/modules-load.d/snd-dummy.conf >/dev/null
sudo usermod -aG audio "$(id -un)"
menu="$(grep -oE 'gnulinux-advanced-[0-9a-f-]+' /boot/grub/grub.cfg | head -n 1 || true)"
kernel="$(grep -oE 'gnulinux-[0-9.]+\+deb13-amd64-advanced-[0-9a-f-]+' /boot/grub/grub.cfg | head -n 1 || true)"
if [ -z "$menu" ] || [ -z "$kernel" ]; then echo "provision: no standard kernel in grub.cfg" >&2; exit 1; fi
echo "GRUB_DEFAULT=\"$menu>$kernel\"" | sudo tee /etc/default/grub.d/99-sound-kernel.cfg >/dev/null
sudo update-grub 2>/dev/null
if uname -r | grep -q cloud || ! grep -q Dummy /proc/asound/cards 2>/dev/null; then
  echo "provision: reboot needed (sound kernel and cards)"
fi
rustc --version; cargo deny --version
