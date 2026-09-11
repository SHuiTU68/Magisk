# Build the Magisk OverlayFS backend companion kernel module (overlay_hide.ko)
#
# For GKI devices, build against the matching GKI kernel tree (the KMI must
# match the device kernel, check with `uname -r`, e.g. android13-5.15):
#
#   KERNEL_DIR=/path/to/android-kernel-5.15 \
#   CROSS_COMPILE=aarch64-linux-gnu- \
#   ARCH=arm64 make
#
# Or use the Android kernel build system directly:
#
#   make -C <kernel-src> O=<kernel-out> ARCH=arm64 CROSS_COMPILE=aarch64-linux-gnu- \
#        M=$(PWD) modules
#
# Install on device (root required):
#
#   mkdir -p /data/adb/lkm
#   adb push overlay_hide.ko /data/adb/lkm/overlay_hide.ko
#   chown 0:0 /data/adb/lkm/overlay_hide.ko
#   chmod 600 /data/adb/lkm/overlay_hide.ko
#   chcon u:object_r:magisk_file:s0 /data/adb/lkm/overlay_hide.ko

KERNEL_DIR ?= /lib/modules/$(shell uname -r)/build
PWD := $(shell pwd)

obj-m += overlay_hide.o

all:
	$(MAKE) -C $(KERNEL_DIR) M=$(PWD) modules

clean:
	$(MAKE) -C $(KERNEL_DIR) M=$(PWD) clean

.PHONY: all clean
