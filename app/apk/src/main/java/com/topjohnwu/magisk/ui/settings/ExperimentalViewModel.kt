package com.topjohnwu.magisk.ui.settings

import androidx.lifecycle.viewModelScope
import com.topjohnwu.magisk.arch.BaseViewModel
import com.topjohnwu.magisk.core.AppContext
import com.topjohnwu.magisk.ui.webui.KpatchRuntime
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
    val kpatchLoaded: Boolean = false,
    val kpatchEnabled: Boolean = false,
    val kpatchVersion: String? = null,
    val kpatchKpmCount: Int? = null,
    val kpatchCandidate: String? = null,
    val kpatchKernel: String? = null,
    val kpatchError: String? = null,
)

class ExperimentalViewModel : BaseViewModel() {
    private val _uiState = MutableStateFlow(ExperimentalUiState())
    val uiState: StateFlow<ExperimentalUiState> = _uiState.asStateFlow()

    init {
        refresh()
    }

    fun refresh() {
        viewModelScope.launch {
            runCatching { KpatchRuntime.ensureExtracted(AppContext) }
            val uiState = queryStatus()
            _uiState.value = uiState
        }
    }

    private data class StatusQuery(
        val state: ExperimentalUiState,
        val statusKnown: Boolean,
    )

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

    private suspend fun queryStatus(): ExperimentalUiState = queryStatusFull().state

    private suspend fun queryStatusFull(): StatusQuery {
        val (avcOut, kpatchOut) = withContext(Dispatchers.IO) {
            runMagisk("magisk --avc-spoof status") to
                runMagisk("magisk --kp-lkm status")
        }

        // If the CLI produced no recognizable output, the query result is not
        // trustworthy and toggles should keep their optimistic state.
        val avcKnown = avcOut.any { it.startsWith("module:") }
        val kpatchKnown = kpatchOut.any { it.startsWith("module:") }

        val avcLoaded = avcOut.any { it.contains("module: loaded") }
        val avcEnabled = if (avcLoaded) {
            avcOut.any { it.contains("module: loaded, enabled") }
        } else {
            avcOut.any { it.contains("boot setting: enabled") }
        }

        fun kpatchField(prefix: String): String? =
            kpatchOut.firstOrNull { it.startsWith(prefix) }?.removePrefix(prefix)?.trim()

        val moduleLine = kpatchField("module: ")
        val kpatchLoaded = moduleLine?.startsWith("loaded") == true
        val kpatchVersion = if (kpatchLoaded) {
            Regex("version\\s+([^)]+)").find(moduleLine.orEmpty())?.groupValues?.getOrNull(1)
        } else {
            null
        }
        val candidateLine = kpatchField("candidate: ")
        val candidate = candidateLine?.takeIf { it.isNotEmpty() && !it.startsWith("none") }
        val bootSetting = kpatchField("boot setting: ") ?: ""
        val kpatchEnabled = bootSetting.startsWith("enabled")

        val state = ExperimentalUiState(
            avcSpoofLoaded = avcLoaded,
            avcSpoofEnabled = avcEnabled,
            kpatchLoaded = kpatchLoaded,
            kpatchEnabled = kpatchEnabled,
            kpatchVersion = kpatchVersion,
            kpatchKpmCount = kpatchField("kpm: ")?.toIntOrNull(),
            kpatchCandidate = candidate,
            kpatchKernel = kpatchField("kernel: "),
            kpatchError = kpatchField("error: "),
        )
        return StatusQuery(state, avcKnown && kpatchKnown)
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
                mergeStatus { it.copy(avcSpoofEnabled = enabled) }
            }
        }
    }

    fun toggleKpatch(enabled: Boolean) {
        _uiState.update { it.copy(kpatchEnabled = enabled) }
        viewModelScope.launch {
            val cmd = if (enabled) "magisk --kp-lkm on" else "magisk --kp-lkm off"
            val result = withContext(Dispatchers.IO) {
                runCatching { Shell.cmd(cmd).exec() }.getOrNull()
            }
            if (result == null || !result.isSuccess) {
                _uiState.update { it.copy(kpatchEnabled = !enabled) }
                showToast(CoreR.string.settings_kpatch_lkm_failed)
            } else {
                mergeStatus { it.copy(kpatchEnabled = enabled) }
            }
        }
    }

    /**
     * Refresh the status after a successful toggle. When the status query
     * could not be read, keep the optimistic toggle state instead of letting
     * the switch bounce back.
     */
    private suspend fun mergeStatus(optimistic: (ExperimentalUiState) -> ExperimentalUiState) {
        val query = queryStatusFull()
        _uiState.value = if (query.statusKnown) {
            query.state
        } else {
            optimistic(query.state)
        }
    }
}
