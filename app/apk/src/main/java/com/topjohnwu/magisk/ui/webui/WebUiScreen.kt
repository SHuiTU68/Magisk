package com.topjohnwu.magisk.ui.webui

import android.annotation.SuppressLint
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.webkit.JavascriptInterface
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.Toast
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.activity.compose.LocalActivity
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.navigationevent.NavigationEventInfo
import androidx.navigationevent.compose.NavigationBackHandler
import androidx.navigationevent.compose.rememberNavigationEventState
import com.topjohnwu.magisk.core.Const
import com.topjohnwu.magisk.core.utils.RootUtils
import com.topjohnwu.magisk.ui.navigation.Route
import timber.log.Timber
import java.io.ByteArrayInputStream
import java.util.Locale
import com.topjohnwu.magisk.core.R as CoreR

private const val WEBUI_HOST = "magisk.local"
private const val WEBUI_START_URL = "https://$WEBUI_HOST/index.html"

@SuppressLint("SetJavaScriptEnabled")
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun WebUiScreen(
    key: Route.WebUi,
    onBack: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val context = LocalContext.current
    val activity = LocalActivity.current
    val currentOnBack by rememberUpdatedState(onBack)
    var fullScreen by remember { mutableStateOf(false) }

    val webView = remember {
        WebView(context).apply {
            settings.javaScriptEnabled = true
            settings.domStorageEnabled = true
            settings.allowFileAccess = false
            settings.allowContentAccess = false
            settings.javaScriptCanOpenWindowsAutomatically = true
        }
    }
    val moduleInfoJson = remember(key) { buildModuleInfoJson(key) }
    val bridge = remember(webView, moduleInfoJson) {
        WebUiBridge(
            context = context,
            webView = webView,
            moduleInfoJson = moduleInfoJson,
            onFullScreen = { fullScreen = it },
            onExit = { currentOnBack() },
        )
    }

    DisposableEffect(webView, key.dir) {
        webView.addJavascriptInterface(bridge, "ksu")
        webView.addJavascriptInterface(bridge, "magisk")
        webView.webViewClient = object : WebViewClient() {
            override fun shouldInterceptRequest(
                view: WebView?,
                request: WebResourceRequest?,
            ): WebResourceResponse? {
                val url = request?.url ?: return null
                if (!url.host.equals(WEBUI_HOST, ignoreCase = true)) return null
                return serveWebroot(key.dir, url.path ?: "/")
            }

            override fun shouldOverrideUrlLoading(
                view: WebView?,
                request: WebResourceRequest?,
            ): Boolean {
                val url = request?.url ?: return false
                if (url.host.equals(WEBUI_HOST, ignoreCase = true)) return false
                return try {
                    context.startActivity(Intent(Intent.ACTION_VIEW, url))
                    true
                } catch (e: Exception) {
                    Timber.w(e)
                    true
                }
            }

        }
        webView.webChromeClient = object : WebChromeClient() {
            override fun onConsoleMessage(msg: android.webkit.ConsoleMessage?): Boolean {
                Timber.tag("WebUI").d("%s", msg?.message() ?: "")
                return true
            }
        }
        webView.loadUrl(WEBUI_START_URL)
        onDispose {
            webView.removeJavascriptInterface("ksu")
            webView.removeJavascriptInterface("magisk")
            webView.stopLoading()
            webView.destroy()
        }
    }

    val backState = rememberNavigationEventState(currentInfo = NavigationEventInfo.None)
    NavigationBackHandler(
        state = backState,
        isBackEnabled = true,
        onBackCompleted = {
            if (webView.canGoBack()) {
                webView.goBack()
            } else {
                onBack()
            }
        }
    )

    LaunchedEffect(fullScreen) {
        val window = activity?.window ?: return@LaunchedEffect
        val controller = WindowCompat.getInsetsController(window, window.decorView)
        if (fullScreen) {
            controller.hide(WindowInsetsCompat.Type.systemBars())
            controller.systemBarsBehavior =
                WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        } else {
            controller.show(WindowInsetsCompat.Type.systemBars())
        }
    }
    DisposableEffect(Unit) {
        onDispose {
            activity?.window?.let { window ->
                WindowCompat.getInsetsController(window, window.decorView)
                    .show(WindowInsetsCompat.Type.systemBars())
            }
        }
    }

    Scaffold(
        modifier = modifier,
        topBar = {
            if (!fullScreen) {
                TopAppBar(
                    title = {
                        Text(
                            text = key.name,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    },
                    navigationIcon = {
                        IconButton(onClick = onBack) {
                            Icon(
                                imageVector = Icons.AutoMirrored.Filled.ArrowBack,
                                contentDescription = stringResource(CoreR.string.back),
                            )
                        }
                    },
                )
            }
        }
    ) { padding ->
        AndroidView(
            factory = { webView },
            modifier = Modifier
                .fillMaxSize()
                .padding(padding),
        )
    }
}

private fun buildModuleInfoJson(key: Route.WebUi): String {
    val moduleDir = "${Const.MODULE_PATH}/${key.dir}"
    return org.json.JSONObject().apply {
        put("moduleDir", moduleDir)
        put("modulePath", moduleDir)
        put("webroot", "$moduleDir/webroot")
        put("id", key.id)
        put("moduleId", key.id)
        put("name", key.name)
        put("version", key.version)
        put("versionCode", key.versionCode)
        put("author", key.author)
        put("description", key.description)
        put("hasWebUi", true)
        put("manager", "magisk")
        put("managerName", "Magisk")
        put("managerVersion", com.topjohnwu.magisk.core.Info.env.versionString)
        put("managerVersionCode", com.topjohnwu.magisk.core.Info.env.versionCode)
    }.toString()
}

private fun serveWebroot(moduleDir: String, path: String): WebResourceResponse {
    val rel = path.removePrefix("/").ifEmpty { "index.html" }
    if (rel.indexOf('\u0000') >= 0 || rel.split('/').any { it == ".." }) {
        return notFound()
    }
    return try {
        val base = "${Const.MODULE_PATH}/$moduleDir/webroot"
        var file = RootUtils.fs.getFile("$base/$rel")
        if (file.isDirectory) {
            file = RootUtils.fs.getFile("$base/$rel/index.html")
        }
        if (!file.isFile) return notFound()
        val mime = mimeTypeFor(rel)
        val encoding = if (isTextMime(mime)) "utf-8" else null
        WebResourceResponse(mime, encoding, file.newInputStream())
    } catch (e: Exception) {
        Timber.w(e)
        notFound()
    }
}

private fun notFound(): WebResourceResponse = WebResourceResponse(
    "text/plain",
    "utf-8",
    404,
    "Not Found",
    mapOf("Cache-Control" to "no-store"),
    ByteArrayInputStream("Not Found".toByteArray()),
)

private fun isTextMime(mime: String): Boolean =
    mime.startsWith("text/") ||
        mime == "application/javascript" ||
        mime == "application/json" ||
        mime == "image/svg+xml" ||
        mime == "application/xml"

private fun mimeTypeFor(path: String): String {
    val ext = path.substringAfterLast('.', "").lowercase(Locale.ROOT)
    return when (ext) {
        "html", "htm" -> "text/html"
        "js", "mjs" -> "application/javascript"
        "css" -> "text/css"
        "json" -> "application/json"
        "svg" -> "image/svg+xml"
        "png" -> "image/png"
        "jpg", "jpeg" -> "image/jpeg"
        "gif" -> "image/gif"
        "webp" -> "image/webp"
        "ico" -> "image/x-icon"
        "woff" -> "font/woff"
        "woff2" -> "font/woff2"
        "ttf" -> "font/ttf"
        "otf" -> "font/otf"
        "wasm" -> "application/wasm"
        "xml" -> "application/xml"
        "txt", "md" -> "text/plain"
        "mp3" -> "audio/mpeg"
        "mp4" -> "video/mp4"
        "webm" -> "video/webm"
        else -> java.net.URLConnection.guessContentTypeFromName(path) ?: "application/octet-stream"
    }
}
