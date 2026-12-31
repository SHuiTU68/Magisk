#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only
# Build avc_spoof.ko out-of-tree against an Android kernel source tree.
set -euo pipefail

usage() {
  cat <<'EOF'
Usage:
  KDIR=/path/to/kernel-source ./build.sh

Environment variables:
  KDIR           Path to the target kernel source tree (required). It must
                 already contain a .config and Module.symvers from a full
                 kernel build of the exact device kernel / KMI.
  ARCH           Target architecture (default: arm64)
  CROSS_COMPILE  Cross compiler prefix (default: aarch64-linux-android-)
  LLVM           Set to 1 to build with clang/LLD (default: 1), empty for GCC

The result is ./avc_spoof.ko. Copy it into a Magisk module's kernel/ directory
(or any path and use `magisk --load-ko`), then run `magisk --avc-spoof on`.
EOF
  exit 1
}

KDIR="${KDIR:-}"
if [ -z "$KDIR" ]; then
  usage
fi
if [ ! -f "$KDIR/Makefile" ]; then
  echo "error: KDIR=$KDIR does not look like a kernel source tree" >&2
  exit 1
fi

ARCH="${ARCH:-arm64}"
CROSS_COMPILE="${CROSS_COMPILE:-aarch64-linux-android-}"
LLVM="${LLVM-1}"

make -C "$KDIR" M="$PWD" ARCH="$ARCH" CROSS_COMPILE="$CROSS_COMPILE" LLVM="$LLVM" modules

echo
echo "Built: $PWD/avc_spoof.ko"
