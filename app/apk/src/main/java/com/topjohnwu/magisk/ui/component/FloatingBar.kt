package com.topjohnwu.magisk.ui.component

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import kotlin.math.roundToInt

/**
 * FinaSU-inspired floating capsule navigation bar with a spring-animated
 * selection indicator that slides between destinations.
 */
@Composable
fun FloatingBar(
    tabs: List<FloatingTab>,
    selectedIndex: Int,
    onSelect: (Int) -> Unit,
    compact: Boolean = false,
    autoHide: Boolean = false,
    modifier: Modifier = Modifier,
) {
    if (tabs.isEmpty()) return
    var hidden by remember { mutableStateOf(false) }
    val itemSize = if (compact) 52.dp else 56.dp
    val itemSpacing = if (compact) 6.dp else 4.dp
    val containerPadding = if (compact) 8.dp else 7.dp
    val barHeight = if (compact) 68.dp else 72.dp
    val itemShape = if (compact) CircleShape else MaterialTheme.shapes.large
    val density = LocalDensity.current

    val animatedIndex by animateFloatAsState(
        targetValue = selectedIndex.toFloat(),
        animationSpec = spring(
            dampingRatio = Spring.DampingRatioMediumBouncy,
            stiffness = Spring.StiffnessLow,
        ),
        label = "floatingIndicatorIndex",
    )

    val navBarWidth = itemSize * tabs.size +
        itemSpacing * (tabs.size - 1) +
        containerPadding * 2

    AnimatedVisibility(
        visible = !hidden,
        enter = slideInVertically { it / 2 },
        exit = slideOutVertically { it / 2 },
        modifier = modifier,
    ) {
        Box(
            modifier = Modifier
                .width(navBarWidth)
                .height(barHeight)
                .clip(itemShape)
                .background(
                    MaterialTheme.colorScheme.surfaceContainerHigh.copy(alpha = 0.94f),
                    shape = itemShape,
                )
                .pointerInput(autoHide) {
                    if (!autoHide) return@pointerInput
                    detectVerticalDragGestures { _, dragAmount ->
                        if (dragAmount > 24f) hidden = true
                    }
                },
        ) {
            Box(Modifier.fillMaxSize().padding(horizontal = containerPadding)) {
                val itemSizePx = with(density) { itemSize.toPx() }
                val spacingPx = with(density) { itemSpacing.toPx() }
                Box(
                    modifier = Modifier
                        .fillMaxHeight()
                        .padding(vertical = 8.dp)
                        .offset {
                            IntOffset(
                                x = ((itemSizePx + spacingPx) * animatedIndex).roundToInt(),
                                y = 0,
                            )
                        }
                        .width(itemSize),
                    contentAlignment = Alignment.Center,
                ) {
                    Box(
                        modifier = Modifier
                            .fillMaxHeight()
                            .width(itemSize)
                            .background(
                                color = MaterialTheme.colorScheme.secondaryContainer,
                                shape = itemShape,
                            ),
                    )
                }
                Row(
                    modifier = Modifier.fillMaxSize(),
                    horizontalArrangement = Arrangement.spacedBy(itemSpacing),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    tabs.forEachIndexed { index, tab ->
                        val selected = index == selectedIndex
                        val tint = if (selected) {
                            MaterialTheme.colorScheme.onSecondaryContainer
                        } else {
                            MaterialTheme.colorScheme.onSurfaceVariant
                        }
                        Box(
                            modifier = Modifier
                                .size(itemSize)
                                .clip(itemShape)
                                .clickable(
                                    interactionSource = remember { MutableInteractionSource() },
                                    indication = null,
                                ) {
                                    hidden = false
                                    if (!selected) onSelect(index)
                                },
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(
                                imageVector = tab.icon,
                                contentDescription = stringResource(tab.titleRes),
                                tint = tint,
                                modifier = Modifier.size(24.dp),
                            )
                        }
                    }
                }
            }
        }
    }
}

data class FloatingTab(val titleRes: Int, val icon: ImageVector)
