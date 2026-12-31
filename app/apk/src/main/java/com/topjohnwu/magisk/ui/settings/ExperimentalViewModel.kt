package com.topjohnwu.magisk.ui.settings

import androidx.lifecycle.viewModelScope
import com.topjohnwu.magisk.arch.BaseViewModel
import com.topjohnwu.superuser.Shell
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import com.topjohnwu.magisk.core.R as CoreR

data class ExperimentalUiState(
    val avcSpoofLoaded: Boolean = false,
    val avcSpoofEnabled: Boolean = false,
)

class ExperimentalViewModel : BaseViewModel() {
    private val _uiState = MutableStateFlow(ExperimentalUiState())
    val uiState: StateFlow<ExperimentalUiState> = _uiState.asStateFlow()

    init {
        refresh()
    }

    fun refresh() {
        viewModelScope.launch {
            val uiState = queryStatus()
            _uiState.value = uiState
        }
    }

    private suspend fun queryStatus(): ExperimentalUiState {
        val output = withContext(Dispatchers.IO) {
            runCatching {
                Shell.cmd("magisk --avc-spoof status").exec().out.joinToString("\n")
            }.getOrDefault("")
        }
        val loaded = output.contains("module: loaded")
        val enabled = if (loaded) {
            output.contains("module: loaded, enabled")
        } else {
            output.contains("boot setting: enabled")
        }
        return ExperimentalUiState(avcSpoofLoaded = loaded, avcSpoofEnabled = enabled)
    }

    fun toggleAvcSpoof(enabled: Boolean) {
        _uiState.update { it.copy(avcSpoofEnabled = enabled) }
        viewModelScope.launch {
            val cmd = if (enabled) "magisk --avc-spoof on" else "magisk --avc-spoof off"
            val result = withContext(Dispatchers.IO) {
                runCatching { Shell.cmd(cmd).exec() }.getOrNull()
            }
            if (result == null || !result.isSuccess) {
                _uiState.update { it.copy(avcSpoofEnabled = !enabled) }
                showToast(CoreR.string.settings_avc_spoof_failed)
            }
            _uiState.value = queryStatus()
        }
    }
}
