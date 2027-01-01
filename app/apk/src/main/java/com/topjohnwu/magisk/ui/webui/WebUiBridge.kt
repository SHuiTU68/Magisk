package com.topjohnwu.magisk.ui.webui

import android.annotation.SuppressLint
import android.content.Context
import android.content.pm.ApplicationInfo
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.webkit.JavascriptInterface
import android.webkit.WebView
import android.widget.Toast
import com.topjohnwu.magisk.core.Const
import com.topjohnwu.magisk.core.utils.RootUtils
import com.topjohnwu.superuser.CallbackList
import com.topjohnwu.superuser.Shell
import org.json.JSONArray
import org.json.JSONObject
import java.util.Locale

/**
 * JavaScript bridge exposed to module WebUI pages as `window.ksu` (and `window.magisk`).
 *
 * The API mirrors the KernelSU module WebUI bridge so existing module webroots work:
 * exec / spawn / toast / fullScreen / enableEdgeToEdge / moduleInfo / exit / listPackages /
 * getPackagesInfo. `listModules` is a Magisk extension that exposes metadata of every
 * installed module.
 */
class WebUiBridge(
    private val context: Context,
    private val webView: WebView,
    private val moduleInfoJson: String,
    private val onFullScreen: (Boolean) -> Unit,
    private val onExit: () -> Unit,
    private val onEdgeToEdgeChange: (Boolean) -> Unit,
) {
    private val mainHandler = Handler(Looper.getMainLooper())

    private data class ExecResult(
        val code: Int,
        val stdout: String,
        val stderr: String,
    )

    private fun evaluateJs(code: String) {
        webView.post { webView.evaluateJavascript(code, null) }
    }

    private fun runShell(command: String): ExecResult {
        return try {
            // Module WebUIs run through Magisk's root shell, whose inherited
            // PATH can be limited to Magisk's own busybox directory. Prepend
            // the system paths so tools like getprop resolve for every page.
            val wrapped = "export PATH=/system/bin:/system/xbin:/vendor/bin:" +
                "/product/bin:/system_ext/bin:/data/adb/magisk:\$PATH;" + command
            val result = Shell.cmd(wrapped).exec()
            ExecResult(
                code = result.code,
                stdout = result.out.joinToString("\n"),
                stderr = result.err.joinToString("\n"),
            )
        } catch (e: Exception) {
            ExecResult(1, "", e.message ?: e.toString())
        }
    }

    private fun shellQuote(value: String): String =
        "'" + value.replace("'", "'\\''") + "'"

    private fun buildCommand(command: String, options: String?): String {
        if (options.isNullOrBlank()) return command
        return try {
            val opts = JSONObject(options)
            val sb = StringBuilder()
            val cwd = opts.optString("cwd")
            if (cwd.isNotEmpty()) {
                sb.append("cd ").append(shellQuote(cwd)).append(';')
            }
            opts.optJSONObject("env")?.let { env ->
                val inheritedPath = System.getenv("PATH")
                    ?: "/system/bin:/system/xbin:/vendor/bin:/product/bin:/system_ext/bin"
                val keys = env.keys()
                while (keys.hasNext()) {
                    val key = keys.next()
                    if (Regex("[A-Za-z_][A-Za-z0-9_]*").matches(key)) {
                        var value = env.optString(key)
                        // Module WebUIs commonly pass PATH="${modDir}/bin:$PATH";
                        // expand it before quoting so single quotes do not freeze
                        // the literal "$PATH" token.
                        if (key == "PATH") {
                            value = value.replace("\${PATH}", inheritedPath)
                                .replace("\$PATH", inheritedPath)
                        }
                        sb.append("export ").append(key).append('=')
                            .append(shellQuote(value)).append(';')
                    }
                }
            }
            sb.append(command)
            sb.toString()
        } catch (e: Exception) {
            command
        }
    }

    private fun buildSpawnCommand(command: String, args: String?): String {
        if (args.isNullOrBlank()) return command
        return try {
            val array = JSONArray(args)
            val sb = StringBuilder(command)
            for (i in 0 until array.length()) {
                sb.append(' ').append(shellQuote(array.getString(i)))
            }
            sb.toString()
        } catch (e: Exception) {
            command
        }
    }

    // --- KernelSU-compatible bridge methods ---

    @JavascriptInterface
    fun exec(cmd: String): String = runShell(cmd).stdout

    @JavascriptInterface
    fun exec(cmd: String, callbackFunc: String) {
        exec(cmd, null, callbackFunc)
    }

    @JavascriptInterface
    fun exec(cmd: String, options: String?, callbackFunc: String) {
        // Run asynchronously so a slow root shell never blocks the WebView's
        // JS thread (which would leave the page stuck on a blank frame).
        Thread {
            val result = runShell(buildCommand(cmd, options))
            val js = "(function(){try{${callbackFunc}(${result.code}, ${
                JSONObject.quote(result.stdout)
            }, ${JSONObject.quote(result.stderr)});}catch(e){console.error(e);}})();"
            evaluateJs(js)
        }.start()
    }

    @JavascriptInterface
    fun spawn(command: String, args: String?, options: String?, callbackFunc: String) {
        val finalCommand = buildSpawnCommand(buildCommand(command, options), args)
        Thread {
            val emitData: (String, String) -> Unit = { name, data ->
                val js = "(function(){try{${callbackFunc}.${name}.emit('data', ${
                    JSONObject.quote(data)
                });}catch(e){console.error('emitData',e);}})();"
                evaluateJs(js)
            }
            val stdout = object : CallbackList<String>(Runnable::run) {
                override fun onAddElement(e: String) {
                    emitData("stdout", e)
                }
            }
            val stderr = object : CallbackList<String>(Runnable::run) {
                override fun onAddElement(e: String) {
                    emitData("stderr", e)
                }
            }
            var code = 1
            var errText = ""
            try {
                val result = Shell.cmd(finalCommand).to(stdout, stderr).exec()
                code = result.code
                errText = result.err.joinToString("\n")
            } catch (e: Exception) {
                errText = e.message ?: e.toString()
            }
            if (code != 0) {
                val js = "(function(){try{var err=new Error();err.exitCode=${code};err.message=${
                    JSONObject.quote(errText)
                };${callbackFunc}.emit('error',err);}catch(e){console.error('emitErr',e);}})();"
                evaluateJs(js)
            }
            val exitJs =
                "(function(){try{${callbackFunc}.emit('exit',${code});}catch(e){console.error('emitExit',e);}})();"
            evaluateJs(exitJs)
        }.start()
    }

    @JavascriptInterface
    fun toast(msg: String) {
        mainHandler.post {
            Toast.makeText(context, msg, Toast.LENGTH_SHORT).show()
        }
    }

    @JavascriptInterface
    fun fullScreen(enable: Boolean) {
        mainHandler.post { onFullScreen(enable) }
    }

    @JavascriptInterface
    fun enableEdgeToEdge(enable: Boolean) {
        mainHandler.post { onEdgeToEdgeChange(enable) }
    }

    @JavascriptInterface
    fun enableInsets(enable: Boolean) {
        mainHandler.post { onEdgeToEdgeChange(enable) }
    }

    @JavascriptInterface
    fun moduleInfo(): String = moduleInfoJson

    @JavascriptInterface
    fun getModuleInfo(): String = moduleInfoJson

    /** Magisk extension: metadata of all installed modules. */
    @JavascriptInterface
    fun listModules(): String {
        val result = JSONArray()
        try {
            val root = RootUtils.fs.getFile(Const.MODULE_PATH)
            root.listFiles()
                ?.filter { it.isDirectory && !it.isHidden }
                ?.sortedBy { it.name.lowercase(Locale.ROOT) }
                ?.forEach { dir ->
                    val base = "${Const.MODULE_PATH}/${dir.name}"
                    val props = readModuleProps(base)
                    val id = props["id"] ?: dir.name
                    result.put(JSONObject().apply {
                        put("moduleDir", base)
                        put("modulePath", base)
                        put("id", id)
                        put("moduleId", id)
                        put("name", props["name"] ?: id)
                        put("version", props["version"] ?: "")
                        put("versionCode", props["versionCode"]?.toIntOrNull() ?: -1)
                        put("author", props["author"] ?: "")
                        put("description", props["description"] ?: "")
                        put("enabled", !RootUtils.fs.getFile("$base/disable").exists())
                        put("hasWebUi", RootUtils.fs.getFile("$base/webroot/index.html").exists())
                    })
                }
        } catch (e: Exception) {
            // Return whatever was collected so far
        }
        return result.toString()
    }

    private fun readModuleProps(base: String): Map<String, String> {
        val map = mutableMapOf<String, String>()
        try {
            val file = RootUtils.fs.getFile("$base/module.prop")
            if (!file.exists()) return map
            file.newInputStream().bufferedReader().useLines { lines ->
                lines.forEach { raw ->
                    val line = raw.trim()
                    if (line.isEmpty() || line.startsWith("#")) return@forEach
                    val idx = line.indexOf('=')
                    if (idx > 0) {
                        map[line.substring(0, idx).trim()] = line.substring(idx + 1).trim()
                    }
                }
            }
        } catch (e: Exception) {
            // Ignore unreadable module.prop
        }
        return map
    }

    @SuppressLint("QueryPermissionsNeeded")
    @JavascriptInterface
    fun listPackages(type: String?): String {
        val pm = context.packageManager
        val want = (type ?: "").lowercase(Locale.ROOT)
        val names = pm.getInstalledApplications(0)
            .filter { app ->
                val system = (app.flags and ApplicationInfo.FLAG_SYSTEM) != 0
                when (want) {
                    "system" -> system
                    "user" -> !system
                    else -> true
                }
            }
            .map { it.packageName }
            .sorted()
        return JSONArray(names).toString()
    }

    @SuppressLint("QueryPermissionsNeeded")
    @JavascriptInterface
    fun getPackagesInfo(packageNamesJson: String): String {
        val pm = context.packageManager
        val names = JSONArray(packageNamesJson)
        val result = JSONArray()
        for (i in 0 until names.length()) {
            val pkgName = names.optString(i)
            try {
                val pkg = pm.getPackageInfo(pkgName, 0)
                val app = pkg.applicationInfo
                val versionCode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                    pkg.longVersionCode
                } else {
                    @Suppress("DEPRECATION")
                    pkg.versionCode.toLong()
                }
                result.put(JSONObject().apply {
                    put("packageName", pkg.packageName)
                    put("versionName", pkg.versionName ?: "")
                    put("versionCode", versionCode)
                    put("appLabel", app?.let { pm.getApplicationLabel(it).toString() } ?: "")
                    put(
                        "isSystem",
                        if (app != null) {
                            (app.flags and ApplicationInfo.FLAG_SYSTEM) != 0
                        } else {
                            JSONObject.NULL
                        },
                    )
                    put("uid", app?.uid ?: JSONObject.NULL)
                })
            } catch (e: Exception) {
                result.put(JSONObject().apply {
                    put("packageName", pkgName)
                    put("error", e.message ?: "Package not found or inaccessible")
                })
            }
        }
        return result.toString()
    }

    @JavascriptInterface
    fun exit() {
        mainHandler.post { onExit() }
    }
}
