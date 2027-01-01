package com.topjohnwu.magisk.ui

import android.annotation.SuppressLint
import android.os.Build
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.spring
import androidx.compose.foundation.background
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.MaterialExpressiveTheme
import androidx.compose.material3.MotionScheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.movableContentOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import com.itos.coui.dialog.CouiDialogDefaults
import com.itos.coui.material3.CouiMaterial3Style
import com.itos.coui.menu.ProvideCouiMenuBackdrop
import com.itos.coui.theme.Coui
import com.itos.coui.theme.CouiPresets
import com.itos.coui.theme.CouiTheme
import com.topjohnwu.magisk.core.model.ColorMode

val CouiMagiskShapes = Shapes(
    extraSmall = RoundedCornerShape(8.dp),
    small = RoundedCornerShape(12.dp),
    medium = RoundedCornerShape(14.dp),
    large = RoundedCornerShape(20.dp),
    extraLarge = RoundedCornerShape(28.dp),
)

private var couiInitialized = false

@Composable
fun CouiMagiskTheme(content: @Composable () -> Unit) {
    val context = LocalContext.current
    val systemDark = isSystemInDarkTheme()
    val mode = ColorMode.fromValue(ThemeState.colorMode)
    val darkTheme = mode.isDark(systemDark)
    val useDynamicColor = mode.isMonet && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S

    LaunchedEffect(Unit) {
        if (!couiInitialized && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            Coui.initialize(defaultStyle = CouiMaterial3Style())
            couiInitialized = true
        }
    }

    val baseScheme = when {
        useDynamicColor && darkTheme -> dynamicColorScheme(androidx.compose.material3.dynamicDarkColorScheme(context).primary, isDark = true)
        useDynamicColor -> dynamicColorScheme(androidx.compose.material3.dynamicLightColorScheme(context).primary, isDark = false)
        else -> nativeCouiColorScheme(darkTheme)
    }
    val colorScheme = if (useDynamicColor) baseScheme.withCouiSurfaces(darkTheme) else baseScheme
    val animatedColorScheme = colorScheme.animateAsState()
    val currentContent by rememberUpdatedState(content)
    val themedContent = remember { movableContentOf { currentContent() } }

    MaterialExpressiveTheme(
        colorScheme = animatedColorScheme,
        motionScheme = MotionScheme.expressive(),
        shapes = CouiMagiskShapes,
        typography = MagiskTypography,
        content = {
            ProvideCouiMenuBackdrop { windowSource ->
                Box(
                    Modifier
                        .fillMaxSize()
                        .then(windowSource)
                        .background(animatedColorScheme.background)
                ) {
                    CouiTheme(darkTheme = darkTheme, content = themedContent)
                }
            }
        }
    )
}

@SuppressLint("RestrictedApi")
internal fun nativeCouiColorScheme(dark: Boolean): ColorScheme {
    val colors = if (dark) CouiPresets.Dark else CouiPresets.Light
    val inverse = if (dark) CouiPresets.Light else CouiPresets.Dark
    val card = colors.card.compositeOver(colors.background)
    val accentContainer = colors.accent.copy(alpha = 0.12f).compositeOver(card)
    val base = if (dark) darkColorScheme() else lightColorScheme()
    return base.withCouiSurfaces(dark).copy(
        primary = colors.accentOnSurface,
        onPrimary = colors.onAccent,
        primaryContainer = accentContainer,
        onPrimaryContainer = colors.onSurface,
        inversePrimary = inverse.accentOnSurface,
        secondary = colors.onSurfaceVariant,
        onSecondary = colors.surface,
        tertiary = colors.accentOnSurface,
        onTertiary = colors.onAccent,
        tertiaryContainer = accentContainer,
        onTertiaryContainer = colors.onSurface,
        primaryFixed = accentContainer,
        primaryFixedDim = colors.accent,
        onPrimaryFixed = colors.onSurface,
        onPrimaryFixedVariant = colors.onSurfaceVariant,
        secondaryFixed = colors.container,
        secondaryFixedDim = card,
        onSecondaryFixed = colors.onSurface,
        onSecondaryFixedVariant = colors.onSurfaceVariant,
        tertiaryFixed = accentContainer,
        tertiaryFixedDim = colors.accent,
        onTertiaryFixed = colors.onSurface,
        onTertiaryFixedVariant = colors.onSurfaceVariant,
    )
}

@SuppressLint("RestrictedApi")
private fun ColorScheme.withCouiSurfaces(dark: Boolean): ColorScheme {
    val colors = if (dark) CouiPresets.Dark else CouiPresets.Light
    val inverse = if (dark) CouiPresets.Light else CouiPresets.Dark
    val card = colors.card.compositeOver(colors.background)
    val errorColor = CouiDialogDefaults.colors(dark).destructive
    return copy(
        secondaryContainer = colors.container,
        onSecondaryContainer = colors.onSurface,
        background = colors.background,
        onBackground = colors.onSurface,
        surface = colors.surface,
        onSurface = colors.onSurface,
        surfaceVariant = colors.container,
        onSurfaceVariant = colors.onSurfaceVariant,
        surfaceTint = Color.Transparent,
        inverseSurface = inverse.surface,
        inverseOnSurface = inverse.onSurface,
        error = errorColor,
        onError = Color.White,
        errorContainer = errorColor.copy(alpha = 0.12f).compositeOver(card),
        onErrorContainer = errorColor,
        outline = colors.onSurfaceVariant,
        outlineVariant = colors.outlineVariant,
        surfaceDim = colors.background,
        surfaceBright = card,
        surfaceContainerLowest = colors.background,
        surfaceContainerLow = card,
        surfaceContainer = card,
        surfaceContainerHigh = colors.surface,
        surfaceContainerHighest = colors.container,
    )
}

@Composable
private fun ColorScheme.animateAsState(): ColorScheme {
    @Composable
    fun animateColor(color: Color): Color = animateColorAsState(
        targetValue = color,
        animationSpec = spring(),
        label = "coui_theme_color"
    ).value

    return ColorScheme(
        primary = animateColor(primary),
        onPrimary = animateColor(onPrimary),
        primaryContainer = animateColor(primaryContainer),
        onPrimaryContainer = animateColor(onPrimaryContainer),
        inversePrimary = animateColor(inversePrimary),
        secondary = animateColor(secondary),
        onSecondary = animateColor(onSecondary),
        secondaryContainer = animateColor(secondaryContainer),
        onSecondaryContainer = animateColor(onSecondaryContainer),
        tertiary = animateColor(tertiary),
        onTertiary = animateColor(onTertiary),
        tertiaryContainer = animateColor(tertiaryContainer),
        onTertiaryContainer = animateColor(onTertiaryContainer),
        background = animateColor(background),
        onBackground = animateColor(onBackground),
        surface = animateColor(surface),
        onSurface = animateColor(onSurface),
        surfaceVariant = animateColor(surfaceVariant),
        onSurfaceVariant = animateColor(onSurfaceVariant),
        surfaceTint = animateColor(surfaceTint),
        inverseSurface = animateColor(inverseSurface),
        inverseOnSurface = animateColor(inverseOnSurface),
        error = animateColor(error),
        onError = animateColor(onError),
        errorContainer = animateColor(errorContainer),
        onErrorContainer = animateColor(onErrorContainer),
        outline = animateColor(outline),
        outlineVariant = animateColor(outlineVariant),
        scrim = animateColor(scrim),
        surfaceBright = animateColor(surfaceBright),
        surfaceDim = animateColor(surfaceDim),
        surfaceContainer = animateColor(surfaceContainer),
        surfaceContainerHigh = animateColor(surfaceContainerHigh),
        surfaceContainerHighest = animateColor(surfaceContainerHighest),
        surfaceContainerLow = animateColor(surfaceContainerLow),
        surfaceContainerLowest = animateColor(surfaceContainerLowest),
        primaryFixed = animateColor(primaryFixed),
        primaryFixedDim = animateColor(primaryFixedDim),
        onPrimaryFixed = animateColor(onPrimaryFixed),
        onPrimaryFixedVariant = animateColor(onPrimaryFixedVariant),
        secondaryFixed = animateColor(secondaryFixed),
        secondaryFixedDim = animateColor(secondaryFixedDim),
        onSecondaryFixed = animateColor(onSecondaryFixed),
        onSecondaryFixedVariant = animateColor(onSecondaryFixedVariant),
        tertiaryFixed = animateColor(tertiaryFixed),
        tertiaryFixedDim = animateColor(tertiaryFixedDim),
        onTertiaryFixed = animateColor(onTertiaryFixed),
        onTertiaryFixedVariant = animateColor(onTertiaryFixedVariant),
    )
}
