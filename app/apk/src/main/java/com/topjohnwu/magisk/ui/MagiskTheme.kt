package com.topjohnwu.magisk.ui

import android.content.res.Configuration
import android.content.res.Resources
import android.os.Build
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.LocalActivity
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.background
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.ripple.RippleAlpha
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.ExperimentalMaterial3ExpressiveApi
import androidx.compose.material3.LocalRippleConfiguration
import androidx.compose.material3.MaterialExpressiveTheme
import androidx.compose.material3.MotionScheme
import androidx.compose.material3.RippleConfiguration
import androidx.compose.material3.Shapes
import androidx.compose.material3.Typography
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.itos.coui.menu.ProvideCouiMenuBackdrop
import com.itos.coui.theme.CouiTheme
import com.materialkolor.PaletteStyle
import com.materialkolor.rememberDynamicColorScheme
import com.topjohnwu.magisk.core.Config
import com.topjohnwu.magisk.core.model.ColorMode
import com.topjohnwu.magisk.ui.coui.CouiShapes
import com.topjohnwu.magisk.ui.coui.nativeCouiColorScheme
import com.topjohnwu.magisk.ui.coui.supportsCouiSkin

/**
 * FinaSU-inspired Material 3 Expressive palette: seed-derived tonal colors,
 * expressive motion and layered surfaces adapted to Magisk.
 */
@Composable
fun dynamicColorScheme(
    seed: Color,
    isDark: Boolean,
    useMonet: Boolean = false,
    contrastLevel: Double = 0.0
): ColorScheme {
    val context = LocalContext.current
    val monet = if (useMonet && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
        if (isDark) dynamicDarkColorScheme(context) else dynamicLightColorScheme(context)
    } else null
    val generated = rememberDynamicColorScheme(
        seedColor = seed,
        isDark = isDark,
        isAmoled = false,
        style = PaletteStyle.TonalSpot,
        contrastLevel = contrastLevel,
    )
    return monet ?: generated
}

// Soft periwinkle accent tuned to match the FinaSU dark surface palette.
val MagiskAccentColor = Color(0xFF8BA3F0)

object ThemeState {
    var colorMode by mutableIntStateOf(Config.colorMode)
    var themeSkin by mutableStateOf(Config.themeSkin)
    var floatingBar by mutableStateOf(Config.floatingBar)
    var floatingBarCompact by mutableStateOf(Config.floatingBarCompact)
    var floatingBarAutoHide by mutableStateOf(Config.floatingBarAutoHide)
}

// Same values as androidx.activity's internal DefaultLightScrim / DefaultDarkScrim
private val LightScrim = android.graphics.Color.argb(0xe6, 0xFF, 0xFF, 0xFF)
private val DarkScrim = android.graphics.Color.argb(0x80, 0x1b, 0x1b, 0x1b)

// Boost ripple alpha on near-black surfaces so press feedback stays visible.
private val DarkRippleConfiguration = RippleConfiguration(
    color = Color.White,
    rippleAlpha = RippleAlpha(
        draggedAlpha = 0.32f,
        focusedAlpha = 0.24f,
        hoveredAlpha = 0.16f,
        pressedAlpha = 0.24f,
    ),
)

/**
 * Enable edge-to-edge with system bar appearance derived from the app's color mode
 * instead of the system's night mode.
 */
fun ComponentActivity.applySystemBarStyle() {
    val isDark = { res: Resources ->
        val nightMode = res.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK
        ColorMode.fromValue(ThemeState.colorMode).isDark(nightMode == Configuration.UI_MODE_NIGHT_YES)
    }
    enableEdgeToEdge(
        statusBarStyle = SystemBarStyle.auto(
            android.graphics.Color.TRANSPARENT, android.graphics.Color.TRANSPARENT, isDark
        ),
        navigationBarStyle = SystemBarStyle.auto(LightScrim, DarkScrim, isDark),
    )
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
        window.isNavigationBarContrastEnforced = false
    }
}

val MagiskShapes = Shapes(
    extraSmall = RoundedCornerShape(10.dp),
    small = RoundedCornerShape(14.dp),
    medium = RoundedCornerShape(20.dp),
    large = RoundedCornerShape(24.dp),
    extraLarge = RoundedCornerShape(32.dp),
)

val MagiskTypography = Typography(
    headlineLarge = TextStyle(
        fontWeight = FontWeight.SemiBold,
        fontSize = 32.sp,
        lineHeight = 40.sp,
        letterSpacing = (-0.25).sp,
    ),
    headlineMedium = TextStyle(
        fontWeight = FontWeight.SemiBold,
        fontSize = 28.sp,
        lineHeight = 36.sp,
    ),
    headlineSmall = TextStyle(
        fontWeight = FontWeight.SemiBold,
        fontSize = 24.sp,
        lineHeight = 32.sp,
    ),
    titleLarge = TextStyle(
        fontWeight = FontWeight.SemiBold,
        fontSize = 20.sp,
        lineHeight = 26.sp,
    ),
    titleMedium = TextStyle(
        fontWeight = FontWeight.SemiBold,
        fontSize = 16.sp,
        lineHeight = 24.sp,
        letterSpacing = 0.15.sp,
    ),
    titleSmall = TextStyle(
        fontWeight = FontWeight.Medium,
        fontSize = 14.sp,
        lineHeight = 20.sp,
        letterSpacing = 0.1.sp,
    ),
    bodyLarge = TextStyle(
        fontWeight = FontWeight.Normal,
        fontSize = 16.sp,
        lineHeight = 24.sp,
        letterSpacing = 0.5.sp,
    ),
    bodyMedium = TextStyle(
        fontWeight = FontWeight.Normal,
        fontSize = 14.sp,
        lineHeight = 20.sp,
        letterSpacing = 0.25.sp,
    ),
    bodySmall = TextStyle(
        fontWeight = FontWeight.Normal,
        fontSize = 12.sp,
        lineHeight = 16.sp,
        letterSpacing = 0.4.sp,
    ),
    labelLarge = TextStyle(
        fontWeight = FontWeight.SemiBold,
        fontSize = 14.sp,
        lineHeight = 20.sp,
        letterSpacing = 0.1.sp,
    ),
    labelMedium = TextStyle(
        fontWeight = FontWeight.Medium,
        fontSize = 12.sp,
        lineHeight = 16.sp,
        letterSpacing = 0.5.sp,
    ),
    labelSmall = TextStyle(
        fontWeight = FontWeight.Medium,
        fontSize = 11.sp,
        lineHeight = 16.sp,
        letterSpacing = 0.5.sp,
    ),
)

@OptIn(ExperimentalMaterial3ExpressiveApi::class)
@Composable
fun MagiskTheme(
    content: @Composable () -> Unit
) {
    val isDark = isSystemInDarkTheme()
    val mode = ColorMode.fromValue(ThemeState.colorMode)

    val isDarkTheme = mode.isDark(isDark)
    val useDynamicColor = mode.isMonet

    val useCoui = ThemeState.themeSkin == "coui" && supportsCouiSkin
    val colorScheme = if (useCoui) {
        nativeCouiColorScheme(isDarkTheme)
    } else {
        dynamicColorScheme(
            seed = MagiskAccentColor,
            isDark = isDarkTheme,
            useMonet = useDynamicColor,
        )
    }

    val activity = LocalActivity.current as? ComponentActivity
    if (activity != null) {
        LaunchedEffect(activity, isDarkTheme) {
            activity.applySystemBarStyle()
        }
    }

    val themedContent = @Composable {
        MaterialExpressiveTheme(
            colorScheme = colorScheme,
            shapes = if (useCoui) CouiShapes else MagiskShapes,
            typography = MagiskTypography,
            motionScheme = MotionScheme.expressive(),
        ) {
            CompositionLocalProvider(
                LocalRippleConfiguration provides if (isDarkTheme) DarkRippleConfiguration else null
            ) {
                if (useCoui) {
                    ProvideCouiMenuBackdrop { windowSource ->
                        Box(
                            Modifier
                                .fillMaxSize()
                                .then(windowSource)
                                .background(colorScheme.background)
                        ) {
                            CouiTheme(darkTheme = isDarkTheme) {
                                content()
                            }
                        }
                    }
                } else {
                    content()
                }
            }
        }
    }
    themedContent()
}
