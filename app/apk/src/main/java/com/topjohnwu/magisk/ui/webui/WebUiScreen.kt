package com.topjohnwu.magisk.ui.webui

import android.annotation.SuppressLint
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.drawable.BitmapDrawable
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
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.CircularProgressIndicator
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
import androidx.compose.ui.graphics.Color as ComposeColor
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.luminance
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
import java.io.ByteArrayOutputStream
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

private data class WebUiSource(
    val cacheKey: String,
    val moduleInfoJson: String,
    val moduleDir: String? = null,
    val assetRoot: String? = null,
)

@Composable
fun WebUiScreen(
    key: Route.WebUi,
    onBack: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val source = remember(key) {
        WebUiSource(
            cacheKey = key.dir,
            moduleInfoJson = buildModuleInfoJson(key),
            moduleDir = key.dir,
        )
    }
    WebUiView(source = source, onBack = onBack, modifier = modifier)
}

@Composable
fun KpatchWebUiScreen(
    onBack: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val context = LocalContext.current
    var state by remember { mutableStateOf(0) } // 0 = preparing, 1 = ready, 2 = failed
    LaunchedEffect(Unit) {
        state = if (KpatchRuntime.ensureExtracted(context)) 1 else 2
    }
    when (state) {
        1 -> {
            val source = remember {
                WebUiSource(
                    cacheKey = "kpatch",
                    moduleInfoJson = buildKpatchInfoJson(),
                    assetRoot = "kpatch/webroot",
                )
            }
            WebUiView(source = source, onBack = onBack, modifier = modifier)
        }
        2 -> Box(
            modifier = modifier.fillMaxSize(),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = stringResource(CoreR.string.settings_kpatch_gui_failed),
                style = MaterialTheme.typography.bodyLarge,
                color = MaterialTheme.colorScheme.error,
            )
        }
        else -> Box(
            modifier = modifier.fillMaxSize(),
            contentAlignment = Alignment.Center,
        ) {
            CircularProgressIndicator()
        }
    }
}

@SuppressLint("SetJavaScriptEnabled")
@Composable
private fun WebUiView(
    source: WebUiSource,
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
    val isDark = remember(colorScheme) { colorScheme.surface.luminance() < 0.5f }
    val colorsCss = remember(colorScheme) { buildColorsCss(colorScheme) }
    val themeOverrideCss = remember(colorScheme) { buildThemeOverrideCss(colorScheme) }
    val currentThemeCss by rememberUpdatedState(themeOverrideCss)
    val currentIsDark by rememberUpdatedState(isDark)
    val moduleInfoJson = remember(source) { source.moduleInfoJson }

    var fullScreen by remember { mutableStateOf(false) }
    var loadError by remember { mutableStateOf<String?>(null) }
    val state = remember(source) { WebUiState() }
    var fileChooserCallback by remember { mutableStateOf<android.webkit.ValueCallback<Array<Uri>>?>(null) }
    val fileChooserLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.OpenDocument()
    ) { uri ->
        val callback = fileChooserCallback
        fileChooserCallback = null
        callback?.onReceiveValue(if (uri != null) arrayOf(uri) else null)
    }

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
            settings.allowContentAccess = true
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

    DisposableEffect(webView, source.cacheKey) {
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
                if (url.scheme.equals("ksu", ignoreCase = true) &&
                    url.host.equals("icon", ignoreCase = true)
                ) {
                    return servePackageIcon(context, url.path?.removePrefix("/") ?: "")
                }
                if (!url.scheme.equals("https", ignoreCase = true) ||
                    !url.host.equals(WEBUI_HOST, ignoreCase = true)
                ) {
                    return null
                }
                return serveWebroot(
                    source = source,
                    context = context,
                    path = url.path ?: "/",
                    state = state,
                    colorsCss = colorsCss,
                    themeCss = currentThemeCss,
                    dark = currentIsDark,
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
                view?.animate()?.cancel()
                view?.alpha = 0f
            }

            override fun onPageFinished(view: WebView?, url: String?) {
                Timber.tag("WebUI").d("page finished: %s", url ?: "")
                // Keep the theme in sync for pages that were already loaded
                // before the Compose color scheme changed, and fade the page in
                // instead of popping from a blank WebView.
                view?.evaluateJavascript(themeInjectScript(currentThemeCss, currentIsDark), null)
                view?.animate()?.alpha(1f)?.setDuration(240L)?.start()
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

            override fun onShowFileChooser(
                view: WebView?,
                filePathCallback: android.webkit.ValueCallback<Array<Uri>>?,
                fileChooserParams: WebChromeClient.FileChooserParams?,
            ): Boolean {
                fileChooserCallback?.onReceiveValue(null)
                fileChooserCallback = filePathCallback
                return try {
                    fileChooserLauncher.launch(arrayOf("*/*"))
                    true
                } catch (e: Exception) {
                    Timber.tag("WebUI").w(e)
                    fileChooserCallback = null
                    filePathCallback?.onReceiveValue(null)
                    false
                }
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

    LaunchedEffect(themeOverrideCss) {
        webView.evaluateJavascript(themeInjectScript(themeOverrideCss, isDark), null)
    }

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

    var entered by remember { mutableStateOf(false) }
    LaunchedEffect(Unit) { entered = true }
    val enterScale by animateFloatAsState(
        targetValue = if (entered) 1f else 0.94f,
        animationSpec = tween(360, easing = FastOutSlowInEasing),
        label = "webuiEnterScale",
    )
    val enterAlpha by animateFloatAsState(
        targetValue = if (entered) 1f else 0f,
        animationSpec = tween(280),
        label = "webuiEnterAlpha",
    )

    Box(
        modifier = modifier
            .fillMaxSize()
            .background(surfaceColor)
            .graphicsLayer {
                scaleX = enterScale
                scaleY = enterScale
                alpha = enterAlpha
            },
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

private fun buildKpatchInfoJson(): String = org.json.JSONObject().apply {
    put("moduleDir", KpatchRuntime.RUNTIME_DIR)
    put("modulePath", KpatchRuntime.RUNTIME_DIR)
    put("webroot", "${KpatchRuntime.RUNTIME_DIR}/webroot")
    put("id", "KPatch-Next")
    put("moduleId", "KPatch-Next")
    put("name", "KPatch-Next")
    put("version", "0.0.10")
    put("versionCode", 10)
    put("author", "KOWX712")
    put("description", "KPatch-Next integrated GUI")
    put("hasWebUi", true)
    put("manager", "magisk")
    put("managerName", "Magisk")
    put("managerVersion", com.topjohnwu.magisk.core.Info.env.versionString)
    put("managerVersionCode", com.topjohnwu.magisk.core.Info.env.versionCode)
}.toString()

private fun corsHeaders(): MutableMap<String, String> = mutableMapOf(
    "Access-Control-Allow-Origin" to "*",
    "Cache-Control" to "no-store",
)

private fun servePackageIcon(context: Context, packageName: String): WebResourceResponse {
    if (packageName.isEmpty()) return notFound()
    return try {
        val drawable = context.packageManager.getApplicationIcon(packageName)
        val bitmap = when (drawable) {
            is BitmapDrawable -> drawable.bitmap
            else -> {
                val width = drawable.intrinsicWidth.coerceAtLeast(1)
                val height = drawable.intrinsicHeight.coerceAtLeast(1)
                val bmp = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888)
                val canvas = Canvas(bmp)
                drawable.setBounds(0, 0, width, height)
                drawable.draw(canvas)
                bmp
            }
        }
        val out = ByteArrayOutputStream()
        bitmap.compress(Bitmap.CompressFormat.PNG, 100, out)
        val data = out.toByteArray()
        val headers = corsHeaders().apply { put("Content-Length", data.size.toString()) }
        WebResourceResponse(
            "image/png",
            null,
            200,
            "OK",
            headers,
            ByteArrayInputStream(data),
        )
    } catch (e: Exception) {
        notFound()
    }
}

private fun serveWebroot(
    source: WebUiSource,
    context: Context,
    path: String,
    state: WebUiState,
    colorsCss: String,
    themeCss: String,
    dark: Boolean,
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
        val mime = mimeTypeFor(rel)
        val headers = corsHeaders()
        val encoding = if (isTextMime(mime)) "utf-8" else null
        if (source.assetRoot != null) {
            var data = context.assets.open("${source.assetRoot}/$rel").use { it.readBytes() }
            if (mime == "text/html") {
                val html = injectThemeIntoHtml(String(data, Charsets.UTF_8), themeCss, dark)
                data = html.toByteArray(Charsets.UTF_8)
            } else if (mime == "text/css") {
                val css = rewriteColorSchemeMediaCss(String(data, Charsets.UTF_8), dark)
                data = css.toByteArray(Charsets.UTF_8)
            }
            headers["Content-Length"] = data.size.toString()
            return WebResourceResponse(mime, encoding, 200, "OK", headers, ByteArrayInputStream(data))
        }
        val base = "${Const.MODULE_PATH}/${source.moduleDir}/webroot"
        var file = RootUtils.fs.getFile("$base/$rel")
        if (file.isDirectory) {
            file = RootUtils.fs.getFile("$base/$rel/index.html")
        }
        if (!file.isFile) return notFound()
        val len = file.length()
        if (len in 1..(32L * 1024 * 1024)) {
            // Buffer small assets so the WebView never depends on the root
            // service pipe stream staying alive while it parses the response.
            var data = file.newInputStream().use { it.readBytes() }
            if (mime == "text/html") {
                val html = injectThemeIntoHtml(String(data, Charsets.UTF_8), themeCss, dark)
                data = html.toByteArray(Charsets.UTF_8)
            } else if (mime == "text/css") {
                val css = rewriteColorSchemeMediaCss(String(data, Charsets.UTF_8), dark)
                data = css.toByteArray(Charsets.UTF_8)
            }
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

private const val THEME_STYLE_ID = "magisk-webui-theme"

private fun themeInjectScript(css: String, dark: Boolean): String = buildString {
    append("(function(){")
    append("try{if(typeof window.__magiskSetTheme==='function')window.__magiskSetTheme(")
        .append(if (dark) "true" else "false").append(");}catch(e){};")
    append("var id='").append(THEME_STYLE_ID).append("';")
    append("var e=document.getElementById(id);")
    append("if(!e){e=document.createElement('style');e.id=id;(document.head||document.documentElement).appendChild(e);}")
    append("e.textContent=").append(org.json.JSONObject.quote(css)).append(";")
    append("})();")
}

// Force prefers-color-scheme media queries to follow the Magisk app theme
// instead of the system night mode, so module UIs using Material tokens or
// matchMedia never render light content inside a dark app (or vice versa).
private fun themeSchemeScript(dark: Boolean): String = buildString {
    append("(function(){")
    append("var dark=").append(if (dark) "true" else "false").append(";")
    append("var orig=window.matchMedia?window.matchMedia.bind(window):null;")
    append("var list=[];")
    append("if(orig){window.matchMedia=function(q){")
    append("var m=orig(q);var mode=0;")
    append("if(/prefers-color-scheme\\s*:\\s*dark/i.test(q))mode=1;")
    append("else if(/prefers-color-scheme\\s*:\\s*light/i.test(q))mode=2;")
    append("if(mode){try{Object.defineProperty(m,'matches',{configurable:true,get:function(){")
    append("return mode===1?dark:!dark;}});}catch(e){}list.push({m:m,mode:mode});}")
    append("return m;};}")
    append("window.__magiskSetTheme=function(v){dark=!!v;")
    append("for(var i=0;i<list.length;i++){try{list[i].m.dispatchEvent(new Event('change'));}catch(e){}}};")
    append("})();")
}

// WebView's prefers-color-scheme follows the system night mode, which can
// disagree with the in-app theme setting. Rewrite those media features in
// served CSS so module pages always match the Magisk app.
private fun rewriteColorSchemeMediaCss(css: String, dark: Boolean): String {
    if (!css.contains("prefers-color-scheme", ignoreCase = true)) return css
    val darkRe = Regex("""\(\s*prefers-color-scheme\s*:\s*dark\s*\)""", RegexOption.IGNORE_CASE)
    val lightRe = Regex("""\(\s*prefers-color-scheme\s*:\s*light\s*\)""", RegexOption.IGNORE_CASE)
    var out = darkRe.replace(css) { if (dark) "(min-width: 0px)" else "(max-width: 0px)" }
    out = lightRe.replace(out) { if (dark) "(max-width: 0px)" else "(min-width: 0px)" }
    return out
}

private fun injectThemeIntoHtml(html: String, css: String, dark: Boolean): String {
    if (css.isEmpty()) return html
    val headContent = buildString {
        append("<meta name=\"color-scheme\" content=\"")
            .append(if (dark) "dark" else "light").append("\">\n")
        append("<script id=\"magisk-webui-scheme\">")
            .append(themeSchemeScript(dark)).append("</script>\n")
        append("<style id=\"$THEME_STYLE_ID\">\n").append(css).append("\n</style>")
    }
    val head = Regex("(?i)<head(\\s[^>]*)?>").find(html)
    val anchor = head ?: Regex("(?i)<html(\\s[^>]*)?>").find(html) ?: return headContent + html
    val insertAt = anchor.range.last + 1
    return html.substring(0, insertAt) + "\n" + headContent + html.substring(insertAt)
}

private fun buildThemeOverrideCss(scheme: ColorScheme): String {
    fun ComposeColor.hex(): String = String.format("#%06X", 0xFFFFFF and toArgb())
    fun ComposeColor.rgba(alpha: Float): String {
        val argb = toArgb()
        val r = (argb shr 16) and 0xFF
        val g = (argb shr 8) and 0xFF
        val b = argb and 0xFF
        return String.format(Locale.ROOT, "rgba(%d,%d,%d,%.2f)", r, g, b, alpha)
    }

    // Standard Material tokens are safe to force: module pages either rely on
    // them for Material Web components or use their own custom variables.
    val forced = linkedMapOf<String, String>()
    val colors = linkedMapOf<String, String>()
    for ((name, color) in themeColors(scheme)) {
        colors[name] = color.hex()
    }
    // Material 3 / Material Web tokens used by many module WebUIs. Forcing
    // these prevents pages from falling back to a hardcoded light palette
    // when WebView's prefers-color-scheme disagrees with the app theme.
    for ((name, color) in materialColorTokens(scheme)) {
        forced["md-sys-color-$name"] = color.hex()
    }
    forced["mdc-theme-primary"] = scheme.primary.hex()
    forced["mdc-theme-on-primary"] = scheme.onPrimary.hex()
    forced["mdc-theme-secondary"] = scheme.secondary.hex()
    forced["mdc-theme-on-secondary"] = scheme.onSecondary.hex()
    forced["mdc-theme-surface"] = scheme.surface.hex()
    forced["mdc-theme-on-surface"] = scheme.onSurface.hex()
    forced["mdc-theme-background"] = scheme.background.hex()
    forced["mdc-theme-error"] = scheme.error.hex()
    forced["mdc-theme-on-error"] = scheme.onError.hex()
    forced["mdc-theme-text-primary-on-background"] = scheme.onSurface.hex()
    forced["mdc-theme-text-secondary-on-background"] = scheme.onSurfaceVariant.hex()
    forced["mdc-theme-text-hint-on-background"] = scheme.outline.hex()
    // Common aliases used by module WebUIs that do not import
    // /internal/colors.css (e.g. the PUI theme page). These must stay
    // non-important: module pages such as ReZygisk define their own
    // --background/--dim/--icon-bc variables via CSS or inline JS theme
    // switching, and forcing ours would produce mismatched cards/text.
    val aliases = linkedMapOf(
        "bg" to scheme.surface.hex(),
        "background" to scheme.surface.hex(),
        "card" to scheme.surfaceContainerLow.hex(),
        "card-bg" to scheme.surfaceContainerLow.hex(),
        "surface-container" to scheme.surfaceContainer.hex(),
        "surface-container-low" to scheme.surfaceContainerLow.hex(),
        "surface-container-high" to scheme.surfaceContainerHigh.hex(),
        "surface-container-highest" to scheme.surfaceContainerHighest.hex(),
        "surface-container-lowest" to scheme.surfaceContainerLowest.hex(),
        "surface-variant" to scheme.surfaceVariant.hex(),
        "line" to scheme.outlineVariant.hex(),
        "border" to scheme.outlineVariant.hex(),
        "divider" to scheme.outlineVariant.hex(),
        "txt" to scheme.onSurface.hex(),
        "text" to scheme.onSurface.hex(),
        "on-background" to scheme.onSurface.hex(),
        "on-surface" to scheme.onSurface.hex(),
        "dim" to scheme.onSurfaceVariant.hex(),
        "dim2" to scheme.outline.hex(),
        "muted" to scheme.onSurfaceVariant.hex(),
        "accent" to scheme.primary.hex(),
        "ok" to scheme.primary.hex(),
        "okbg" to scheme.primary.rgba(0.12f),
        "warn" to scheme.tertiary.hex(),
        "warnbg" to scheme.tertiary.rgba(0.12f),
        "bad" to scheme.error.hex(),
        "badbg" to scheme.error.rgba(0.12f),
        "error-bg" to scheme.error.rgba(0.12f),
        "info" to scheme.primary.hex(),
        "bar" to scheme.surface.rgba(0.58f),
    )
    for ((name, value) in aliases) {
        if (name !in colors) colors[name] = value
    }
    val dark = scheme.surface.luminance() < 0.5f
    return buildString {
        append(":root {\n")
        append("  color-scheme: ").append(if (dark) "dark" else "light").append(" !important;\n")
        for ((name, value) in forced) {
            append("  --").append(name).append(": ").append(value).append(" !important;\n")
        }
        for ((name, value) in colors) {
            append("  --").append(name).append(": ").append(value).append(";\n")
        }
        append("}\n")
    }
}

private fun themeColors(scheme: ColorScheme): Map<String, ComposeColor> = linkedMapOf(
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

private fun materialColorTokens(scheme: ColorScheme): Map<String, ComposeColor> = linkedMapOf(
    "primary" to scheme.primary,
    "on-primary" to scheme.onPrimary,
    "primary-container" to scheme.primaryContainer,
    "on-primary-container" to scheme.onPrimaryContainer,
    "secondary" to scheme.secondary,
    "on-secondary" to scheme.onSecondary,
    "secondary-container" to scheme.secondaryContainer,
    "on-secondary-container" to scheme.onSecondaryContainer,
    "tertiary" to scheme.tertiary,
    "on-tertiary" to scheme.onTertiary,
    "tertiary-container" to scheme.tertiaryContainer,
    "on-tertiary-container" to scheme.onTertiaryContainer,
    "error" to scheme.error,
    "on-error" to scheme.onError,
    "error-container" to scheme.errorContainer,
    "on-error-container" to scheme.onErrorContainer,
    "background" to scheme.background,
    "on-background" to scheme.onBackground,
    "surface" to scheme.surface,
    "on-surface" to scheme.onSurface,
    "surface-variant" to scheme.surfaceVariant,
    "on-surface-variant" to scheme.onSurfaceVariant,
    "surface-dim" to scheme.surfaceDim,
    "surface-bright" to scheme.surfaceBright,
    "surface-container-lowest" to scheme.surfaceContainerLowest,
    "surface-container-low" to scheme.surfaceContainerLow,
    "surface-container" to scheme.surfaceContainer,
    "surface-container-high" to scheme.surfaceContainerHigh,
    "surface-container-highest" to scheme.surfaceContainerHighest,
    "inverse-surface" to scheme.inverseSurface,
    "inverse-on-surface" to scheme.inverseOnSurface,
    "inverse-primary" to scheme.inversePrimary,
    "outline" to scheme.outline,
    "outline-variant" to scheme.outlineVariant,
    "scrim" to scheme.scrim,
    "surface-tint" to scheme.surfaceTint,
)

private fun buildColorsCss(scheme: ColorScheme): String {
    fun ComposeColor.hex(): String =
        String.format("#%06X", 0xFFFFFF and toArgb())

    return buildString {
        append(":root {\n")
        for ((name, color) in themeColors(scheme)) {
            append("  --").append(name).append(": ").append(color.hex()).append(";\n")
        }
        for ((name, color) in materialColorTokens(scheme)) {
            append("  --md-sys-color-").append(name).append(": ")
                .append(color.hex()).append(";\n")
        }
        append("}\n")
    }
}
