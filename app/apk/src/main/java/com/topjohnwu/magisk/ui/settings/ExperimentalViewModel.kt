package com.topjohnwu.magisk.ui.settings

import androidx.lifecycle.viewModelScope
import com.topjohnwu.magisk.arch.BaseViewModel
import com.topjohnwu.superuser.Shell
import timber.log.Timber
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
    val suHidden: Boolean = false,
    val hidePaths: List<String> = emptyList(),
)

class ExperimentalViewModel : BaseViewModel() {
    private val _uiState = MutableStateFlow(ExperimentalUiState())
    val uiState: StateFlow<ExperimentalUiState> = _uiState.asStateFlow()

    init {
        refresh()
    }

    fun refresh() {
        viewModelScope.launch {
            _uiState.value = queryStatus()
        }
    }

    private fun runMagisk(args: String): List<String> {
        val result = runCatching { Shell.cmd(args).exec() }.getOrNull() ?: return emptyList()
        if (!result.isSuccess) {
            Timber.tag("Experimental").w(
                "%s failed (code %d): %s",
                args,
                result.code,
                result.err.joinToString("\n").ifEmpty { "(no stderr)" },
            )
        }
        return result.out
    }

    private suspend fun queryStatus(): ExperimentalUiState {
        val avcOut = withContext(Dispatchers.IO) { runMagisk("magisk --avc-spoof status") }
        val avcLoaded = avcOut.any { it.contains("module: loaded") }
        val avcEnabled = if (avcLoaded) {
            avcOut.any { it.contains("module: loaded, enabled") }
        } else {
            avcOut.any { it.contains("boot setting: enabled") }
        }
        val suOut = withContext(Dispatchers.IO) { runMagisk("magisk --su-hidden status") }
        val suHidden = suOut.firstOrNull() == "enabled"
        val hideOut = withContext(Dispatchers.IO) { runMagisk("magisk --hide-path ls") }
        val hidePaths = hideOut
            .filter { it.startsWith("/") }
            .distinct()
            .sorted()
        return ExperimentalUiState(
            avcSpoofLoaded = avcLoaded,
            avcSpoofEnabled = avcEnabled,
            suHidden = suHidden,
            hidePaths = hidePaths,
        )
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
            } else {
                _uiState.update { it.copy(avcSpoofEnabled = enabled) }
                refresh()
            }
        }
    }

    fun toggleSuHidden(enabled: Boolean) {
        _uiState.update { it.copy(suHidden = enabled) }
        viewModelScope.launch {
            val cmd = if (enabled) "magisk --su-hidden on" else "magisk --su-hidden off"
            val result = withContext(Dispatchers.IO) {
                runCatching { Shell.cmd(cmd).exec() }.getOrNull()
            }
            if (result == null || !result.isSuccess) {
                _uiState.update { it.copy(suHidden = !enabled) }
                showToast(CoreR.string.settings_hide_paths_failed)
            } else {
                refresh()
            }
        }
    }

    fun addHidePath(path: String) {
        val trimmed = path.trim()
        if (!trimmed.startsWith("/")) {
            showToast(CoreR.string.settings_hide_paths_add_failed)
            return
        }
        viewModelScope.launch {
            val result = withContext(Dispatchers.IO) {
                runCatching { Shell.cmd("magisk --hide-path add \"$trimmed\"").exec() }.getOrNull()
            }
            if (result == null || !result.isSuccess) {
                showToast(CoreR.string.settings_hide_paths_failed)
            }
            refresh()
        }
    }

    fun removeHidePath(path: String) {
        viewModelScope.launch {
            val result = withContext(Dispatchers.IO) {
                runCatching { Shell.cmd("magisk --hide-path rm \"$path\"").exec() }.getOrNull()
            }
            if (result == null || !result.isSuccess) {
                showToast(CoreR.string.settings_hide_paths_failed)
            }
            refresh()
        }
    }
}
