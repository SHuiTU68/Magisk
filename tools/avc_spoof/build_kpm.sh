#!/bin/sh
# Build the bundled KernelPatch-Next KPM `avc_spoof.kpm`.
#
# Usage: KP_DIR=/path/to/KPatch-Next-EXP ./build_kpm.sh
#
# The output is copied to avc_spoof.kpm next to this script and is embedded
# into the Magisk binary, so it can be loaded through KernelPatch-Next
# without compiling a matching kernel module against the device kernel.
set -e
cd "$(dirname "$0")"
KP_DIR="${KP_DIR:-/tmp/kpnext}"
CC="${CC:-clang}"
LD="${LD:-ld.lld}"

$CC --target=aarch64-linux-gnu -nostdinc -ffreestanding -fno-pic -fno-pie \
    -fno-stack-protector -mcmodel=small -O2 -fno-builtin \
    -I"$KP_DIR/kernel/include" \
    -I"$KP_DIR/kernel/patch/include" \
    -I"$KP_DIR/kernel/linux/include" \
    -I"$KP_DIR/kernel/linux/arch/arm64/include" \
    -I"$KP_DIR/kernel/linux/tools/arch/arm64/include" \
    -c kpm/avc_spoof.c -o avc_spoof.o
$LD -r -m aarch64elf -o avc_spoof.kpm avc_spoof.o
rm -f avc_spoof.o
echo "built $(pwd)/avc_spoof.kpm"
