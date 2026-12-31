package com.topjohnwu.magisk.ui.webui

import android.annotation.SuppressLint
import android.content.Context
import android.content.Intent
import android.graphics.Color
import android.net.Uri
import android.view.ViewGroup
import android.webkit.ConsoleMessage
import android.webkit.WebChromeClient
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.FrameLayout
import androidx.activity.compose.LocalActivity
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.view.ViewCompat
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

// KernelSU uses the same virtual origin for module WebUIs. Using the same host
// keeps pages that hardcode origin checks or /internal/* resources compatible.
private const val WEBUI_HOST = "mui.kernelsu.org"
private const val WEBUI_START_URL = "https://$WEBUI_HOST/index.html"

/** Window safe area insets exposed to module pages through /internal/insets.css. */
private class WebUiState {
    @Volatile var top = 0
    @Volatile var bottom = 0
    @Volatile var left = 0
    @Volatile var right = 0
    @Volatile var insetsEnabled = false

    // Invoked when a page starts using /internal/insets.css so the native
    // container can stop padding itself and draw edge-to-edge.
    @Volatile var onInsetsEnabled: (() -> Unit)? = null

    fun enableInsets() {
        if (!insetsEnabled) {
            insetsEnabled = true
            onInsetsEnabled?.invoke()
        }
    }

    fun css(): String = buildString {
        appendLine(":root {")
        appendLine("\t--safe-area-inset-top: ${top}px;")
        appendLine("\t--safe-area-inset-right: ${right}px;")
        appendLine("\t--safe-area-inset-bottom: ${bottom}px;")
        appendLine("\t--safe-area-inset-left: ${left}px;")
        appendLine("\t--window-inset-top: var(--safe-area-inset-top, 0px);")
        appendLine("\t--window-inset-bottom: var(--safe-area-inset-bottom, 0px);")
        appendLine("\t--window-inset-left: var(--safe-area-inset-left, 0px);")
        appendLine("\t--window-inset-right: var(--safe-area-inset-right, 0px);")
        appendLine("\t--f7-safe-area-top: var(--window-inset-top, 0px) !important;")
        appendLine("\t--f7-safe-area-bottom: var(--window-inset-bottom, 0px) !important;")
        appendLine("\t--f7-safe-area-left: var(--window-inset-left, 0px) !important;")
        appendLine("\t--f7-safe-area-right: var(--window-inset-right, 0px) !important;")
        append("}")
    }
}

@SuppressLint("SetJavaScriptEnabled")
@Composable
fun WebUiScreen(
    key: Route.WebUi,
    onBack: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val context = LocalContext.current
    val activity = LocalActivity.current
    val currentOnBack by rememberUpdatedState(onBack)
    val density = LocalDensity.current.density
    val colorScheme = MaterialTheme.colorScheme
    val surfaceColor = colorScheme.surface
    val surfaceArgb = surfaceColor.toArgb()
    val colorsCss = remember(colorScheme) { buildColorsCss(colorScheme) }
    val moduleInfoJson = remember(key) { buildModuleInfoJson(key) }

    var fullScreen by remember { mutableStateOf(false) }
    var loadError by remember { mutableStateOf<String?>(null) }
    val state = remember(key) { WebUiState() }

    val container = remember {
        FrameLayout(context).apply {
            setBackgroundColor(surfaceArgb)
            layoutParams = ViewGroup.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            )
        }
    }
    val webView = remember {
        WebView(context).apply {
            setBackgroundColor(Color.TRANSPARENT)
            settings.javaScriptEnabled = true
            settings.domStorageEnabled = true
            settings.allowFileAccess = false
            settings.allowContentAccess = false
            settings.javaScriptCanOpenWindowsAutomatically = true
            settings.useWideViewPort = true
            settings.loadWithOverviewMode = true
            settings.setSupportZoom(false)
            settings.builtInZoomControls = false
            settings.displayZoomControls = false
            settings.mixedContentMode = android.webkit.WebSettings.MIXED_CONTENT_COMPATIBILITY_MODE
        }
    }
    val bridge = remember(webView, moduleInfoJson) {
        WebUiBridge(
            context = context,
            webView = webView,
            moduleInfoJson = moduleInfoJson,
            onFullScreen = { fullScreen = it },
            onExit = { currentOnBack() },
            onRequestInsets = { state.enableInsets() },
        )
    }

    DisposableEffect(webView, key.dir) {
        state.onInsetsEnabled = {
            container.post {
                if (state.insetsEnabled) container.setPadding(0, 0, 0, 0)
                container.requestApplyInsets()
            }
        }
        ViewCompat.setOnApplyWindowInsetsListener(container) { view, windowInsets ->
            val bars = windowInsets.getInsets(WindowInsetsCompat.Type.systemBars())
            state.top = (bars.top / density).toInt()
            state.right = (bars.right / density).toInt()
            state.bottom = (bars.bottom / density).toInt()
            state.left = (bars.left / density).toInt()
            if (state.insetsEnabled) {
                view.setPadding(0, 0, 0, 0)
            } else {
                view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
            }
            WindowInsetsCompat.CONSUMED
        }
        if (webView.parent == null) {
            container.addView(
                webView,
                FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT,
                ),
            )
        }
        webView.removeJavascriptInterface("ksu")
        webView.removeJavascriptInterface("magisk")
        webView.addJavascriptInterface(bridge, "ksu")
        webView.addJavascriptInterface(bridge, "magisk")
        webView.webViewClient = object : WebViewClient() {
            override fun shouldInterceptRequest(
                view: WebView?,
                request: WebResourceRequest?,
            ): WebResourceResponse? {
                val url = request?.url ?: return null
                if (!url.scheme.equals("https", ignoreCase = true) ||
                    !url.host.equals(WEBUI_HOST, ignoreCase = true)
                ) {
                    return null
                }
                return serveWebroot(
                    moduleDir = key.dir,
                    path = url.path ?: "/",
                    state = state,
                    colorsCss = colorsCss,
                )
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

            override fun onPageStarted(view: WebView?, url: String?, favicon: android.graphics.Bitmap?) {
                loadError = null
            }

            override fun onPageFinished(view: WebView?, url: String?) {
                Timber.tag("WebUI").d("page finished: %s", url ?: "")
            }

            override fun onReceivedError(
                view: WebView?,
                request: WebResourceRequest?,
                error: WebResourceError?,
            ) {
                if (request?.isForMainFrame == true) {
                    val desc = error?.description?.toString() ?: "unknown error"
                    Timber.tag("WebUI").w("page error: %s", desc)
                    loadError = desc
                }
            }
        }
        webView.webChromeClient = object : WebChromeClient() {
            override fun onConsoleMessage(msg: ConsoleMessage?): Boolean {
                Timber.tag("WebUI").d("%s", msg?.message() ?: "")
                return true
            }
        }
        webView.loadUrl(WEBUI_START_URL)
        container.post { container.requestApplyInsets() }
        onDispose {
            state.onInsetsEnabled = null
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
        container.requestApplyInsets()
    }
    DisposableEffect(Unit) {
        onDispose {
            activity?.window?.let { window ->
                WindowCompat.getInsetsController(window, window.decorView)
                    .show(WindowInsetsCompat.Type.systemBars())
            }
        }
    }

    Box(
        modifier = modifier
            .fillMaxSize()
            .background(surfaceColor),
    ) {
        AndroidView(
            factory = { container },
            modifier = Modifier.fillMaxSize(),
        )
        val error = loadError
        if (error != null) {
            Column(
                modifier = Modifier
                    .align(Alignment.Center)
                    .padding(24.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text(
                    text = stringResource(CoreR.string.webui_load_failed),
                    style = MaterialTheme.typography.titleMedium,
                )
                Text(
                    text = error,
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    textAlign = TextAlign.Center,
                )
            }
        }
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

private fun corsHeaders(): MutableMap<String, String> = mutableMapOf(
    "Access-Control-Allow-Origin" to "*",
    "Cache-Control" to "no-store",
)

private fun serveWebroot(
    moduleDir: String,
    path: String,
    state: WebUiState,
    colorsCss: String,
): WebResourceResponse {
    val decoded = Uri.decode(path).ifEmpty { "/" }
    val rel = decoded.removePrefix("/").ifEmpty { "index.html" }
    if (rel.indexOf('\u0000') >= 0 || rel.split('/').any { it == ".." }) {
        return notFound()
    }

    // KernelSU/APatch internal virtual resources used by module WebUIs.
    when (rel) {
        "internal/insets.css" -> {
            state.enableInsets()
            return textResponse("text/css", state.css())
        }
        "internal/colors.css" -> {
            return textResponse("text/css", colorsCss)
        }
        "internal/insets.js" -> {
            state.enableInsets()
            return textResponse("application/javascript", internalInsetsJs(state))
        }
    }

    return try {
        val base = "${Const.MODULE_PATH}/$moduleDir/webroot"
        var file = RootUtils.fs.getFile("$base/$rel")
        if (file.isDirectory) {
            file = RootUtils.fs.getFile("$base/$rel/index.html")
        }
        if (!file.isFile) return notFound()
        val mime = mimeTypeFor(rel)
        val headers = corsHeaders()
        val encoding = if (isTextMime(mime)) "utf-8" else null
        val len = file.length()
        if (len in 1..(32L * 1024 * 1024)) {
            // Buffer small assets so the WebView never depends on the root
            // service pipe stream staying alive while it parses the response.
            val data = file.newInputStream().use { it.readBytes() }
            headers["Content-Length"] = data.size.toString()
            WebResourceResponse(mime, encoding, 200, "OK", headers, ByteArrayInputStream(data))
        } else {
            WebResourceResponse(mime, encoding, 200, "OK", headers, file.newInputStream())
        }
    } catch (e: Exception) {
        Timber.tag("WebUI").w(e)
        notFound()
    }
}

private fun internalInsetsJs(state: WebUiState): String = buildString {
    append("(function(){var s=document.documentElement.style;")
    append("s.setProperty('--safe-area-inset-top','${state.top}px');")
    append("s.setProperty('--safe-area-inset-right','${state.right}px');")
    append("s.setProperty('--safe-area-inset-bottom','${state.bottom}px');")
    append("s.setProperty('--safe-area-inset-left','${state.left}px');")
    append("s.setProperty('--window-inset-top','${state.top}px');")
    append("s.setProperty('--window-inset-right','${state.right}px');")
    append("s.setProperty('--window-inset-bottom','${state.bottom}px');")
    append("s.setProperty('--window-inset-left','${state.left}px');")
    append("})();")
}

private fun textResponse(mime: String, body: String): WebResourceResponse =
    WebResourceResponse(
        mime,
        "utf-8",
        200,
        "OK",
        corsHeaders(),
        ByteArrayInputStream(body.toByteArray(Charsets.UTF_8)),
    )

private fun notFound(): WebResourceResponse = WebResourceResponse(
    "text/plain",
    "utf-8",
    404,
    "Not Found",
    corsHeaders(),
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

private fun buildColorsCss(scheme: ColorScheme): String {
    fun androidx.compose.ui.graphics.Color.hex(): String =
        String.format("#%06X", 0xFFFFFF and toArgb())

    val colors = linkedMapOf(
        "primary" to scheme.primary,
        "onPrimary" to scheme.onPrimary,
        "primaryContainer" to scheme.primaryContainer,
        "onPrimaryContainer" to scheme.onPrimaryContainer,
        "inversePrimary" to scheme.inversePrimary,
        "secondary" to scheme.secondary,
        "onSecondary" to scheme.onSecondary,
        "secondaryContainer" to scheme.secondaryContainer,
        "onSecondaryContainer" to scheme.onSecondaryContainer,
        "tertiary" to scheme.tertiary,
        "onTertiary" to scheme.onTertiary,
        "tertiaryContainer" to scheme.tertiaryContainer,
        "onTertiaryContainer" to scheme.onTertiaryContainer,
        "background" to scheme.background,
        "onBackground" to scheme.onBackground,
        "surface" to scheme.surface,
        "tonalSurface" to scheme.surfaceContainerLow,
        "onSurface" to scheme.onSurface,
        "surfaceVariant" to scheme.surfaceVariant,
        "onSurfaceVariant" to scheme.onSurfaceVariant,
        "surfaceTint" to scheme.surfaceTint,
        "inverseSurface" to scheme.inverseSurface,
        "inverseOnSurface" to scheme.inverseOnSurface,
        "error" to scheme.error,
        "onError" to scheme.onError,
        "errorContainer" to scheme.errorContainer,
        "onErrorContainer" to scheme.onErrorContainer,
        "outline" to scheme.outline,
        "outlineVariant" to scheme.outlineVariant,
        "scrim" to scheme.scrim,
        "surfaceBright" to scheme.surfaceBright,
        "surfaceDim" to scheme.surfaceDim,
        "surfaceContainer" to scheme.surfaceContainer,
        "surfaceContainerHigh" to scheme.surfaceContainerHigh,
        "surfaceContainerHighest" to scheme.surfaceContainerHighest,
        "surfaceContainerLow" to scheme.surfaceContainerLow,
        "surfaceContainerLowest" to scheme.surfaceContainerLowest,
        "filledTonalButtonContentColor" to scheme.onPrimaryContainer,
        "filledTonalButtonContainerColor" to scheme.secondaryContainer,
        "filledTonalButtonDisabledContentColor" to scheme.onSurfaceVariant,
        "filledTonalButtonDisabledContainerColor" to scheme.surfaceVariant,
        "filledCardContentColor" to scheme.onPrimaryContainer,
        "filledCardContainerColor" to scheme.primaryContainer,
        "filledCardDisabledContentColor" to scheme.onSurfaceVariant,
        "filledCardDisabledContainerColor" to scheme.surfaceVariant,
    )
    return buildString {
        append(":root {\n")
        for ((name, color) in colors) {
            append("  --").append(name).append(": ").append(color.hex()).append(";\n")
        }
        append("}\n")
    }
}
