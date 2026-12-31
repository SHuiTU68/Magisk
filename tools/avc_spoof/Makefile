# SPDX-License-Identifier: GPL-2.0-only
# Out-of-tree Kbuild makefile for avc_spoof.ko
#
# Typical usage:
#   make -C /path/to/kernel KDIR=/path/to/kernel M=$PWD ARCH=arm64 LLVM=1 modules
# or simply run ./build.sh with KDIR set.

obj-m += avc_spoof.o

KDIR ?= /lib/modules/$(shell uname -r)/build
ARCH ?= arm64
CROSS_COMPILE ?= aarch64-linux-android-
LLVM ?= 1

all:
	$(MAKE) -C $(KDIR) M=$(CURDIR) ARCH=$(ARCH) CROSS_COMPILE=$(CROSS_COMPILE) LLVM=$(LLVM) modules

clean:
	$(MAKE) -C $(KDIR) M=$(CURDIR) ARCH=$(ARCH) CROSS_COMPILE=$(CROSS_COMPILE) LLVM=$(LLVM) clean

.PHONY: all clean
