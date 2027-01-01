package com.topjohnwu.magisk.ui.webui

import android.content.Context
import com.topjohnwu.superuser.Shell
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.io.File

/**
 * Extracts the integrated KPatch-Next runtime (webui bridge helpers, kpatch /
 * kptools / kpimg / magiskboot binaries and boot patch scripts) from app assets
 * into /data/adb/magisk/kp-next/runtime, where the ported WebUI and native
 * boot hooks expect to find it. Any legacy /data/adb/kp-next data is migrated
 * and the old top-level directory is removed so the feature is stored inside
 * Magisk's own directory.
 */
object KpatchRuntime {
    private const val LEGACY_PERSIST_DIR = "/data/adb/kp-next"
    const val PERSIST_DIR = "/data/adb/magisk/kp-next"
    const val RUNTIME_DIR = "$PERSIST_DIR/runtime"
    private const val ASSET_ROOT = "kpatch/runtime"
    // Bump when the bundled payload changes so existing installs refresh.
    private const val PAYLOAD_VERSION = "v0.0.10-magisk-2"

    suspend fun ensureExtracted(context: Context): Boolean = withContext(Dispatchers.IO) {
        val markerScript = buildString {
            append("if [ -d '").append(LEGACY_PERSIST_DIR).append("' ] && ")
            append("{ [ ! -d '/data/adb/modules/KPatch-Next' ] || ")
            append("[ -e '/data/adb/modules/KPatch-Next/disable' ]; }; then ")
            append("mkdir -p '").append(PERSIST_DIR).append("'; ")
            append("cp -rf '").append(LEGACY_PERSIST_DIR).append("/.' '")
                .append(PERSIST_DIR).append("/' 2>/dev/null || true; ")
            append("rm -rf '").append(LEGACY_PERSIST_DIR).append("'; ")
            append("fi; ")
            append("cat '").append(RUNTIME_DIR).append("/.payload_version' 2>/dev/null")
        }
        val marker = runCatching {
            Shell.cmd(markerScript).exec().out.lastOrNull()?.trim()
        }.getOrNull()
        if (marker == PAYLOAD_VERSION) return@withContext true

        val localRuntime = File(context.filesDir, "kpatch_payload/runtime")
        val extracted = runCatching {
            if (localRuntime.exists()) localRuntime.deleteRecursively()
            copyAssetDir(context, ASSET_ROOT, localRuntime)
            true
        }.getOrDefault(false)
        if (!extracted) return@withContext false

        val busyboxFallback = File(
            context.applicationInfo.nativeLibraryDir,
            "libbusybox.so"
        ).absolutePath
        val script = buildString {
            append("set -e;")
            append("if [ -d '").append(LEGACY_PERSIST_DIR).append("' ] && ")
            append("{ [ ! -d '/data/adb/modules/KPatch-Next' ] || ")
            append("[ -e '/data/adb/modules/KPatch-Next/disable' ]; }; then ")
            append("mkdir -p '").append(PERSIST_DIR).append("'; ")
            append("cp -rf '").append(LEGACY_PERSIST_DIR).append("/.' '")
                .append(PERSIST_DIR).append("/' 2>/dev/null || true; ")
            append("rm -rf '").append(LEGACY_PERSIST_DIR).append("'; ")
            append("fi;")
            append("mkdir -p '").append(PERSIST_DIR).append("' ")
            append("'").append(PERSIST_DIR).append("/kpm' ")
            append("'").append(PERSIST_DIR).append("/installed-kpm' ")
            append("'").append(PERSIST_DIR).append("/kernel';")
            append("chmod 700 '").append(PERSIST_DIR).append("';")
            append("rm -rf '").append(RUNTIME_DIR).append("';")
            append("mkdir -p '").append(RUNTIME_DIR).append("';")
            append("cp -rf '").append(localRuntime.absolutePath).append("/.' ")
            append("'").append(RUNTIME_DIR).append("/';")
            append("chmod -R 755 '").append(RUNTIME_DIR).append("/bin' ")
            append("'").append(RUNTIME_DIR).append("/patch';")
            append("chmod 755 '").append(RUNTIME_DIR).append("'/*.sh;")
            append("BB='").append(busyboxFallback).append("';")
            append("[ -x /data/adb/magisk/busybox ] && BB=/data/adb/magisk/busybox;")
            append("ln -sf \"\$BB\" '").append(RUNTIME_DIR).append("/bin/busybox';")
            append("echo '").append(PAYLOAD_VERSION).append("' > '")
            append(RUNTIME_DIR).append("/.payload_version';")
        }
        val result = runCatching { Shell.cmd(script).exec() }.getOrNull()
        result?.isSuccess == true
    }

    private fun copyAssetDir(context: Context, assetPath: String, dest: File) {
        val entries = context.assets.list(assetPath).orEmpty()
        if (entries.isEmpty()) {
            dest.parentFile?.mkdirs()
            context.assets.open(assetPath).use { input ->
                dest.outputStream().use { output -> input.copyTo(output) }
            }
            return
        }
        dest.mkdirs()
        for (entry in entries) {
            copyAssetDir(context, "$assetPath/$entry", File(dest, entry))
        }
    }
}
