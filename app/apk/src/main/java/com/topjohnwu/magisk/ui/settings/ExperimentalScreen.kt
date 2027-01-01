package com.topjohnwu.magisk.ui.settings

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.topjohnwu.magisk.ui.component.SettingsArrow
import com.topjohnwu.magisk.ui.component.SettingsSwitch
import com.topjohnwu.magisk.ui.component.SmallTitle
import com.topjohnwu.magisk.core.R as CoreR

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ExperimentalScreen(
    viewModel: ExperimentalViewModel,
    onBack: () -> Unit,
    onOpenKpatch: () -> Unit = {},
    modifier: Modifier = Modifier,
) {
    val uiState by viewModel.uiState.collectAsStateWithLifecycle()

    LifecycleResumeEffect(viewModel) {
        viewModel.refresh()
        onPauseOrDispose {}
    }

    Scaffold(
        modifier = modifier,
        topBar = {
            TopAppBar(
                title = { Text(stringResource(CoreR.string.settings_experimental_title)) },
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
    ) { padding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(padding)
                .verticalScroll(rememberScrollState())
                .padding(16.dp),
        ) {
            SmallTitle(text = stringResource(CoreR.string.settings_experimental_title))
            Card(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(20.dp),
                colors = CardDefaults.cardColors(
                    containerColor = MaterialTheme.colorScheme.surfaceContainerLow
                ),
            ) {
                val summary = buildString {
                    append(stringResource(CoreR.string.settings_avc_spoof_summary))
                    if (!uiState.avcSpoofLoaded) {
                        append('\n')
                        append(stringResource(CoreR.string.settings_avc_spoof_not_loaded))
                    }
                }
                SettingsSwitch(
                    title = stringResource(CoreR.string.settings_avc_spoof),
                    summary = summary,
                    checked = uiState.avcSpoofEnabled,
                    onCheckedChange = viewModel::toggleAvcSpoof,
                )
            }
            Card(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(top = 12.dp),
                shape = RoundedCornerShape(20.dp),
                colors = CardDefaults.cardColors(
                    containerColor = MaterialTheme.colorScheme.surfaceContainerLow
                ),
            ) {
                val kpatchSummary = buildString {
                    append(stringResource(CoreR.string.settings_kpatch_lkm_summary))
                    append('\n')
                    if (uiState.kpatchLoaded) {
                        val version = uiState.kpatchVersion
                        append(
                            if (version != null) {
                                stringResource(CoreR.string.settings_kpatch_lkm_loaded, version)
                            } else {
                                stringResource(CoreR.string.settings_kpatch_lkm_loaded_unknown)
                            }
                        )
                    } else {
                        append(stringResource(CoreR.string.settings_kpatch_lkm_not_loaded))
                    }
                    uiState.kpatchKpmCount?.let {
                        append('\n')
                        append(stringResource(CoreR.string.settings_kpatch_lkm_kpm, it))
                    }
                    uiState.kpatchKernel?.let {
                        append('\n')
                        append(stringResource(CoreR.string.settings_kpatch_lkm_kernel, it))
                    }
                    append('\n')
                    val candidate = uiState.kpatchCandidate
                    if (candidate != null) {
                        append(stringResource(CoreR.string.settings_kpatch_lkm_candidate, candidate))
                    } else {
                        append(stringResource(CoreR.string.settings_kpatch_lkm_no_candidate))
                    }
                }
                SettingsSwitch(
                    title = stringResource(CoreR.string.settings_kpatch_lkm),
                    summary = kpatchSummary,
                    checked = uiState.kpatchEnabled,
                    onCheckedChange = viewModel::toggleKpatch,
                )
            }
            Card(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(top = 12.dp),
                shape = RoundedCornerShape(20.dp),
                colors = CardDefaults.cardColors(
                    containerColor = MaterialTheme.colorScheme.surfaceContainerLow
                ),
            ) {
                SettingsArrow(
                    title = stringResource(CoreR.string.settings_kpatch_gui),
                    summary = stringResource(CoreR.string.settings_kpatch_gui_summary),
                    onClick = onOpenKpatch,
                )
            }
        }
    }
}
