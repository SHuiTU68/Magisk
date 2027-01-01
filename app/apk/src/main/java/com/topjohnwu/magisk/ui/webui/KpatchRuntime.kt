package com.topjohnwu.magisk.ui.webui

import android.content.Context
import com.topjohnwu.superuser.Shell
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.io.File

/**
 * Extracts the integrated KPatch-Next runtime (webui bridge helpers, kpatch /
 * kptools / kpimg / magiskboot binaries and boot patch scripts) from app assets
 * into /data/adb/kp-next/runtime, where the ported WebUI and native boot hooks
 * expect to find it.
 */
object KpatchRuntime {
    const val PERSIST_DIR = "/data/adb/kp-next"
    const val RUNTIME_DIR = "$PERSIST_DIR/runtime"
    private const val ASSET_ROOT = "kpatch/runtime"
    // Bump when the bundled payload changes so existing installs refresh.
    private const val PAYLOAD_VERSION = "v0.0.10-magisk-1"

    suspend fun ensureExtracted(context: Context): Boolean = withContext(Dispatchers.IO) {
        val marker = runCatching {
            Shell.cmd("cat '$RUNTIME_DIR/.payload_version' 2>/dev/null").exec()
                .out.firstOrNull()?.trim()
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
            append("mkdir -p '").append(PERSIST_DIR).append("' ")
            append("'").append(PERSIST_DIR).append("/kpm' ")
            append("'").append(PERSIST_DIR).append("/installed-kpm';")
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
