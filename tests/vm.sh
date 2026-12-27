#!/bin/sh
# SPDX-License-Identifier: GPL-2.0
# Boots the running kernel in a virtual machine and runs tests/vm.rs in it.
# Needs no root and does not touch the host's kernel.
set -eu
cd "$(dirname "$0")/.."

kver=${KVER:-$(uname -r)}
root=build/vm
rm -rf "$root"
mkdir -p "$root/modules"

rustc --edition 2021 -D warnings -O -C target-feature=+crt-static -o "$root/init" tests/vm.rs
for module in hid/hid hid/hid-generic hid/uhid hid/hid-playstation \
	leds/led-class-multicolor input/evdev; do
	cp "/lib/modules/$kver/kernel/drivers/$module.ko" "$root/modules/"
done
cp src/hid_gamesir_g7_pro_8k.ko "$root/modules/"
(cd "$root" && find . | cpio --quiet -o -H newc) > build/initramfs

status=0
timeout 120 qemu-system-x86_64 -accel kvm -cpu host -smp 4 -m 512 \
	-nodefaults -no-reboot -display none -serial stdio \
	-device isa-debug-exit,iobase=0xf4,iosize=4 \
	-kernel "${KERNEL:-/boot/vmlinuz-$kver}" -initrd build/initramfs \
	-append "console=ttyS0 loglevel=3 panic=-1 oops=panic" || status=$?

# isa-debug-exit ends QEMU with (value << 1) | 1, so 1 means success.
[ "$status" -eq 1 ]
