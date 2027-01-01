#!/system/bin/sh
# Integrated KPatch-Next post-fs-data hook (ported from KPatch-Next-Module-EXP).
MODDIR=${0%/*}
KPNDIR="/data/adb/magisk/kp-next"
PATH="$MODDIR/bin:$PATH"

mkdir -p "$KPNDIR"
kpatch event post-fs-data before >/dev/null 2>&1 || true
exit 0
