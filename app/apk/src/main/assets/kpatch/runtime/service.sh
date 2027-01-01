#!/system/bin/sh
# Integrated KPatch-Next late_start service hook (ported from KPatch-Next-Module-EXP).
MODDIR=${0%/*}
KPNDIR="/data/adb/magisk/kp-next"
PATH="$MODDIR/bin:$PATH"
CONFIG="$KPNDIR/package_config"
REHOOK="$(cat "$KPNDIR/rehook" 2>/dev/null)"

if [ -z "$(kpatch hello 2>/dev/null)" ]; then
    touch "$MODDIR/unresolved"
    exit 0
fi

rm -f "$MODDIR/unresolved"

for kpm in "$KPNDIR"/kpm/*.kpm; do
    [ -s "$kpm" ] || continue
    kpatch kpm load "$kpm" >/dev/null 2>&1 || true
done

# KernelPatch's built-in autoload points at the old top-level directory; load
# installed KPMs from the migrated Magisk-internal location as well.
for dir in "$KPNDIR"/installed-kpm/*; do
    [ -d "$dir" ] || continue
    [ -e "$dir/disable" ] && continue
    name=${dir##*/}
    kpm="$dir/$name.kpm"
    [ -s "$kpm" ] || continue
    kpatch kpm load "$kpm" >/dev/null 2>&1 || true
done

if [ -n "$REHOOK" ]; then
    if [ "$REHOOK" = "enable" ] || [ "$REHOOK" = "disable" ]; then
        kpatch rehook "$REHOOK" >/dev/null 2>&1 || true
    else
        rm -f "$KPNDIR/rehook"
    fi
fi

until [ "$(getprop sys.boot_completed)" = "1" ]; do
    sleep 1
done

[ -f "$CONFIG" ] || exit 0

tail -n +2 "$CONFIG" | while IFS=, read -r pkg exclude allow uid; do
    if [ "$exclude" = "1" ]; then
        # prioritize uid if it exists
        UID=$(grep "^$pkg $uid" /data/system/packages.list | cut -d' ' -f2)
        # fallback to package name based lookup
        [ -z "$UID" ] && UID=$(grep "^$pkg " /data/system/packages.list | cut -d' ' -f2)
        [ -n "$UID" ] && kpatch exclude_set "$UID" 1 >/dev/null 2>&1
    fi
done
exit 0
