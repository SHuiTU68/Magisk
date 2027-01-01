package com.topjohnwu.magisk.ui.webui

import android.annotation.SuppressLint
import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.drawable.BitmapDrawable
import android.net.Uri
import android.view.ViewGroup
import android.webkit.ConsoleMessage
import android.webkit.JsPromptResult
import android.webkit.JsResult
import android.webkit.ValueCallback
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
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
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
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.platform.LocalConfiguration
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
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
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

// KernelSU/APatch use the same virtual origin for module WebUIs. Keeping the
// same host makes origin checks and /internal/* resources work unchanged.
private const val WEBUI_HOST = "mui.kernelsu.org"
private const val WEBUI_START_URL = "https://$WEBUI_HOST/index.html"

/** Ported from KernelSU/APatch: window insets exposed through /internal/insets.css. */
private data class Insets(
    val top: Int,
    val bottom: Int,
    val left: Int,
    val right: Int,
) {
    val css: String
        get() = buildString {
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

    val js: String
        get() = buildString {
            append("(function apply() {")
            append(" if (!document.documentElement) {")
            append(" new MutationObserver(function(_, o) { o.disconnect(); apply(); }).observe(document, { childList: true });")
            append(" return;")
            append(" }")
            append(" var s = document.documentElement.style;")
            append(" s.setProperty('--safe-area-inset-top', '${top}px');")
            append(" s.setProperty('--safe-area-inset-right', '${right}px');")
            append(" s.setProperty('--safe-area-inset-bottom', '${bottom}px');")
            append(" s.setProperty('--safe-area-inset-left', '${left}px');")
            append("})();")
        }
}

private data class WebUiSource(
    val cacheKey: String,
    val moduleInfoJson: String,
    val moduleDir: String? = null,
    val assetRoot: String? = null,
)

private class WebUiState {
    var webView: WebView? = null
    @Volatile var currentInsets: Insets = Insets(0, 0, 0, 0)
    @Volatile var isInsetsEnabled = false
    @Volatile var onInsetsChanged: (() -> Unit)? = null
    var webCanGoBack by mutableStateOf(false)
    var filePathCallback: ValueCallback<Array<Uri>>? = null

    fun updateInsetsEnabled(enable: Boolean) {
        if (isInsetsEnabled != enable) {
            isInsetsEnabled = enable
            onInsetsChanged?.invoke()
        }
    }

    fun requestInsets() = updateInsetsEnabled(true)
}

private sealed interface WebUiJsDialog {
    val message: String

    data class Alert(override val message: String, val result: JsResult) : WebUiJsDialog
    data class Confirm(override val message: String, val result: JsResult) : WebUiJsDialog
    data class Prompt(
        override val message: String,
        val defaultValue: String,
        val result: JsPromptResult,
    ) : WebUiJsDialog
}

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
    val lifecycleOwner = LocalLifecycleOwner.current
    val configuration = LocalConfiguration.current
    val density = LocalDensity.current.density
    val colorScheme = MaterialTheme.colorScheme
    val surfaceColor = colorScheme.surface
    val surfaceArgb = surfaceColor.toArgb()
    val isDark = remember(colorScheme) { surfaceColor.luminance() < 0.5f }
    val colorsCssState = rememberUpdatedState(remember(colorScheme) { buildColorsCss(colorScheme) })
    val currentOnBack by rememberUpdatedState(onBack)
    val moduleInfoJson = remember(source) { source.moduleInfoJson }

    var fullScreen by remember { mutableStateOf(false) }
    var loadError by remember { mutableStateOf<String?>(null) }
    var jsDialog by remember { mutableStateOf<WebUiJsDialog?>(null) }
    val state = remember(source) { WebUiState() }
    val fileChooserLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.StartActivityForResult()
    ) { result ->
        val uris: Array<Uri>? = if (result.resultCode == android.app.Activity.RESULT_OK) {
            result.data?.let { data ->
                data.clipData?.let { clipData ->
                    Array(clipData.itemCount) { i -> clipData.getItemAt(i).uri }
                } ?: data.data?.let { arrayOf(it) }
            }
        } else null
        state.filePathCallback?.onReceiveValue(uris)
        state.filePathCallback = null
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
        // Force WebView's prefers-color-scheme to follow the in-app theme
        // instead of the system night mode, without touching the page content.
        val webViewContext = try {
            val config = Configuration(context.resources.configuration)
            val nightMask = Configuration.UI_MODE_NIGHT_MASK
            config.uiMode = (config.uiMode and nightMask.inv()) or
                (if (isDark) Configuration.UI_MODE_NIGHT_YES else Configuration.UI_MODE_NIGHT_NO)
            context.createConfigurationContext(config)
        } catch (e: Exception) {
            context
        }
        fun create(ctx: Context) = WebView(ctx).apply {
            setBackgroundColor(Color.TRANSPARENT)
            settings.javaScriptEnabled = true
            settings.domStorageEnabled = true
            settings.allowFileAccess = false
        }
        try {
            create(webViewContext)
        } catch (e: Exception) {
            create(context)
        }
    }
    val bridge = remember(webView, moduleInfoJson) {
        WebUiBridge(
            context = context,
            webView = webView,
            moduleInfoJson = moduleInfoJson,
            onFullScreen = { fullScreen = it },
            onExit = { currentOnBack() },
            onEdgeToEdgeChange = { enable ->
                state.updateInsetsEnabled(enable)
            },
        )
    }

    DisposableEffect(webView, source.cacheKey) {
        state.webView = webView
        state.onInsetsChanged = {
            container.post {
                container.requestApplyInsets()
                if (state.isInsetsEnabled) {
                    webView.evaluateJavascript(state.currentInsets.js, null)
                }
            }
        }
        ViewCompat.setOnApplyWindowInsetsListener(container) { view, windowInsets ->
            val inset = windowInsets.getInsets(
                WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout()
            )
            val ime = windowInsets.getInsets(WindowInsetsCompat.Type.ime())
            val newInsets = Insets(
                top = (inset.top / density).toInt(),
                bottom = (inset.bottom / density).toInt(),
                left = (inset.left / density).toInt(),
                right = (inset.right / density).toInt(),
            )
            state.currentInsets = newInsets
            if (state.isInsetsEnabled) {
                view.setPadding(0, 0, 0, ime.bottom)
                webView.evaluateJavascript(newInsets.js, null)
            } else {
                view.setPadding(inset.left, inset.top, inset.right, maxOf(inset.bottom, ime.bottom))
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
        webView.settings.textZoom = (configuration.fontScale * 100).toInt()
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
                    colorsCss = colorsCssState.value,
                )
            }

            override fun shouldOverrideUrlLoading(
                view: WebView?,
                request: WebResourceRequest?,
            ): Boolean {
                val url = request?.url ?: return false
                if (url.host.equals(WEBUI_HOST, ignoreCase = true)) return false
                if (!url.scheme.equals("http", ignoreCase = true) &&
                    !url.scheme.equals("https", ignoreCase = true)
                ) {
                    return false
                }
                return try {
                    context.startActivity(Intent(Intent.ACTION_VIEW, url))
                    true
                } catch (e: Exception) {
                    Timber.w(e)
                    true
                }
            }

            override fun onPageStarted(view: WebView?, url: String?, favicon: Bitmap?) {
                loadError = null
            }

            override fun onPageFinished(view: WebView?, url: String?) {
                Timber.tag("WebUI").d("page finished: %s", url ?: "")
            }

            override fun doUpdateVisitedHistory(view: WebView?, url: String?, isReload: Boolean) {
                state.webCanGoBack = view?.canGoBack() ?: false
                if (state.isInsetsEnabled) {
                    view?.evaluateJavascript(state.currentInsets.js, null)
                }
                super.doUpdateVisitedHistory(view, url, isReload)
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

            override fun onJsAlert(
                view: WebView?,
                url: String?,
                message: String?,
                result: JsResult?,
            ): Boolean {
                if (result == null) return false
                jsDialog = WebUiJsDialog.Alert(message.orEmpty(), result)
                return true
            }

            override fun onJsConfirm(
                view: WebView?,
                url: String?,
                message: String?,
                result: JsResult?,
            ): Boolean {
                if (result == null) return false
                jsDialog = WebUiJsDialog.Confirm(message.orEmpty(), result)
                return true
            }

            override fun onJsPrompt(
                view: WebView?,
                url: String?,
                message: String?,
                defaultValue: String?,
                result: JsPromptResult?,
            ): Boolean {
                if (result == null) return false
                jsDialog = WebUiJsDialog.Prompt(
                    message.orEmpty(),
                    defaultValue.orEmpty(),
                    result,
                )
                return true
            }

            override fun onShowFileChooser(
                view: WebView?,
                filePathCallback: ValueCallback<Array<Uri>>?,
                fileChooserParams: FileChooserParams?,
            ): Boolean {
                state.filePathCallback?.onReceiveValue(null)
                state.filePathCallback = filePathCallback
                val intent = fileChooserParams?.createIntent()
                    ?: Intent(Intent.ACTION_GET_CONTENT).apply { type = "*/*" }
                if (fileChooserParams?.mode == FileChooserParams.MODE_OPEN_MULTIPLE) {
                    intent.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
                }
                return try {
                    fileChooserLauncher.launch(intent)
                    true
                } catch (e: Exception) {
                    Timber.tag("WebUI").w(e)
                    state.filePathCallback = null
                    filePathCallback?.onReceiveValue(null)
                    false
                }
            }
        }
        webView.loadUrl(WEBUI_START_URL)
        container.post { container.requestApplyInsets() }
        onDispose {
            state.webView = null
            state.onInsetsChanged = null
            state.filePathCallback?.onReceiveValue(null)
            state.filePathCallback = null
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

    LaunchedEffect(configuration.fontScale, webView) {
        webView.settings.textZoom = (configuration.fontScale * 100).toInt()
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

    DisposableEffect(lifecycleOwner, webView) {
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_RESUME -> webView.onResume()
                Lifecycle.Event.ON_PAUSE -> webView.onPause()
                else -> {}
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose { lifecycleOwner.lifecycle.removeObserver(observer) }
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

    WebUiJsDialogHost(dialog = jsDialog, onClear = { jsDialog = null })
}

@Composable
private fun WebUiJsDialogHost(
    dialog: WebUiJsDialog?,
    onClear: () -> Unit,
) {
    when (dialog) {
        null -> {}
        is WebUiJsDialog.Alert -> AlertDialog(
            onDismissRequest = {
                dialog.result.confirm()
                onClear()
            },
            confirmButton = {
                TextButton(onClick = {
                    dialog.result.confirm()
                    onClear()
                }) {
                    Text(stringResource(android.R.string.ok))
                }
            },
            text = { Text(dialog.message) },
        )
        is WebUiJsDialog.Confirm -> AlertDialog(
            onDismissRequest = {
                dialog.result.cancel()
                onClear()
            },
            confirmButton = {
                TextButton(onClick = {
                    dialog.result.confirm()
                    onClear()
                }) {
                    Text(stringResource(android.R.string.ok))
                }
            },
            dismissButton = {
                TextButton(onClick = {
                    dialog.result.cancel()
                    onClear()
                }) {
                    Text(stringResource(android.R.string.cancel))
                }
            },
            text = { Text(dialog.message) },
        )
        is WebUiJsDialog.Prompt -> {
            var value by remember(dialog) { mutableStateOf(dialog.defaultValue) }
            AlertDialog(
                onDismissRequest = {
                    dialog.result.cancel()
                    onClear()
                },
                confirmButton = {
                    TextButton(onClick = {
                        dialog.result.confirm(value)
                        onClear()
                    }) {
                        Text(stringResource(android.R.string.ok))
                    }
                },
                dismissButton = {
                    TextButton(onClick = {
                        dialog.result.cancel()
                        onClear()
                    }) {
                        Text(stringResource(android.R.string.cancel))
                    }
                },
                text = {
                    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text(dialog.message)
                        OutlinedTextField(
                            value = value,
                            onValueChange = { value = it },
                            singleLine = true,
                        )
                    }
                },
            )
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
): WebResourceResponse {
    val decoded = Uri.decode(path).ifEmpty { "/" }
    val rel = decoded.removePrefix("/").ifEmpty { "index.html" }
    if (rel.indexOf('\u0000') >= 0 || rel.split('/').any { it == ".." }) {
        return notFound()
    }

    // KernelSU/APatch internal virtual resources used by module WebUIs.
    when (rel) {
        "internal/insets.css" -> {
            state.requestInsets()
            return textResponse("text/css", state.currentInsets.css)
        }
        "internal/colors.css" -> {
            return textResponse("text/css", colorsCss)
        }
        "internal/insets.js" -> {
            state.requestInsets()
            return textResponse("application/javascript", state.currentInsets.js)
        }
    }

    return try {
        val mime = mimeTypeFor(rel)
        val headers = corsHeaders()
        if (source.assetRoot != null) {
            val data = context.assets.open("${source.assetRoot}/$rel").use { it.readBytes() }
            headers["Content-Length"] = data.size.toString()
            return WebResourceResponse(mime, null, 200, "OK", headers, ByteArrayInputStream(data))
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
            val data = file.newInputStream().use { it.readBytes() }
            headers["Content-Length"] = data.size.toString()
            WebResourceResponse(mime, null, 200, "OK", headers, ByteArrayInputStream(data))
        } else {
            WebResourceResponse(mime, null, 200, "OK", headers, file.newInputStream())
        }
    } catch (e: Exception) {
        Timber.tag("WebUI").w(e)
        notFound()
    }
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

private fun buildColorsCss(scheme: ColorScheme): String {
    fun ComposeColor.hex(): String =
        String.format("#%06X", 0xFFFFFF and toArgb())

    return buildString {
        append(":root {\n")
        for ((name, color) in themeColors(scheme)) {
            append("  --").append(name).append(": ").append(color.hex()).append(";\n")
        }
        append("}\n")
    }
}
