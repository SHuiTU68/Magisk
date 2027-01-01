package com.topjohnwu.magisk.ui.settings

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.res.stringArrayResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.topjohnwu.magisk.core.Config
import com.topjohnwu.magisk.ui.ThemeState
import com.topjohnwu.magisk.ui.component.SettingsDropdown
import com.topjohnwu.magisk.ui.component.SettingsSwitch
import com.topjohnwu.magisk.ui.component.SmallTitle
import com.topjohnwu.magisk.ui.coui.supportsCouiSkin
import com.topjohnwu.magisk.core.R as CoreR

@Composable
fun ThemeSettingsScreen(
    viewModel: SettingsViewModel,
    onBack: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val uiState by viewModel.uiState.collectAsStateWithLifecycle()
    ThemeSettingsContent(
        uiState = uiState,
        onBack = onBack,
        onSkinSelected = viewModel::setThemeSkin,
        onColorModeSelected = viewModel::setColorMode,
        onToggleFloatingBar = viewModel::setFloatingBar,
        onToggleCompact = viewModel::setFloatingBarCompact,
        onToggleAutoHide = viewModel::setFloatingBarAutoHide,
        modifier = modifier,
    )
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ThemeSettingsContent(
    uiState: SettingsUiState,
    onBack: () -> Unit,
    onSkinSelected: (String) -> Unit,
    onColorModeSelected: (Int) -> Unit,
    onToggleFloatingBar: (Boolean) -> Unit,
    onToggleCompact: (Boolean) -> Unit,
    onToggleAutoHide: (Boolean) -> Unit,
    modifier: Modifier = Modifier,
) {
    val scrollBehavior = TopAppBarDefaults.pinnedScrollBehavior()
    Scaffold(
        modifier = modifier.nestedScroll(scrollBehavior.nestedScrollConnection),
        topBar = {
            TopAppBar(
                title = { Text(stringResource(CoreR.string.settings_theme)) },
                navigationIcon = {
                    IconButton(onClick = onBack) {
                        Icon(
                            imageVector = Icons.AutoMirrored.Filled.ArrowBack,
                            contentDescription = stringResource(CoreR.string.back),
                        )
                    }
                },
                scrollBehavior = scrollBehavior,
            )
        },
    ) { padding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(padding)
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp, vertical = 8.dp),
        ) {
            SmallTitle(text = stringResource(CoreR.string.settings_theme_skin))
            Card(
                modifier = Modifier.fillMaxWidth(),
                shape = MaterialTheme.shapes.large,
                colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainerLow),
            ) {
                val skins = if (supportsCouiSkin) {
                    listOf(
                        stringResource(CoreR.string.settings_theme_skin_coui),
                        stringResource(CoreR.string.settings_theme_skin_material),
                    )
                } else {
                    listOf(stringResource(CoreR.string.settings_theme_skin_material))
                }
                SettingsDropdown(
                    title = stringResource(CoreR.string.settings_theme_skin),
                    items = skins,
                    selectedIndex = if (uiState.themeSkin == "coui" && supportsCouiSkin) 0 else skins.lastIndex,
                    onSelectedIndexChange = { index ->
                        onSkinSelected(if (supportsCouiSkin && index == 0) "coui" else "material")
                    },
                )
                HorizontalDivider(
                    modifier = Modifier.padding(horizontal = 16.dp),
                    color = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f),
                )
                val colorModes = stringArrayResource(CoreR.array.color_mode).asList()
                SettingsDropdown(
                    title = stringResource(CoreR.string.settings_color_mode),
                    items = if (uiState.isDynamicColorSupported) colorModes else colorModes.drop(3),
                    selectedIndex = uiState.selectedColorModeIndex,
                    onSelectedIndexChange = onColorModeSelected,
                )
            }

            SmallTitle(text = stringResource(CoreR.string.settings_navigation_bar))
            Card(
                modifier = Modifier.fillMaxWidth(),
                shape = MaterialTheme.shapes.large,
                colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainerLow),
            ) {
                SettingsSwitch(
                    title = stringResource(CoreR.string.settings_floating_bar),
                    summary = stringResource(CoreR.string.settings_floating_bar_summary),
                    checked = uiState.floatingBarEnabled,
                    onCheckedChange = onToggleFloatingBar,
                )
                HorizontalDivider(
                    modifier = Modifier.padding(horizontal = 16.dp),
                    color = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f),
                )
                SettingsSwitch(
                    title = stringResource(CoreR.string.settings_floating_bar_compact),
                    checked = uiState.floatingBarCompact,
                    enabled = uiState.floatingBarEnabled,
                    onCheckedChange = onToggleCompact,
                )
                HorizontalDivider(
                    modifier = Modifier.padding(horizontal = 16.dp),
                    color = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f),
                )
                SettingsSwitch(
                    title = stringResource(CoreR.string.settings_floating_bar_auto_hide),
                    checked = uiState.floatingBarAutoHide,
                    enabled = uiState.floatingBarEnabled,
                    onCheckedChange = onToggleAutoHide,
                )
            }
            if (uiState.themeSkin == "coui" && !supportsCouiSkin) {
                Text(
                    text = stringResource(CoreR.string.settings_theme_coui_unavailable),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 8.dp),
                )
            }
        }
    }
}
