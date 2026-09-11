package com.topjohnwu.magisk.ui.sulist

import android.content.pm.PackageManager.MATCH_UNINSTALLED_PACKAGES
import androidx.lifecycle.viewModelScope
import com.topjohnwu.magisk.arch.AsyncLoadViewModel
import com.topjohnwu.magisk.core.AppContext
import com.topjohnwu.magisk.core.ktx.concurrentMap
import com.topjohnwu.magisk.ui.deny.AppProcessInfo
import com.topjohnwu.superuser.Shell
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.toCollection
import kotlinx.coroutines.withContext

enum class SuListTab { SULIST, EXCLUDE }

data class SuListAppState(
    val info: AppProcessInfo,
    val isChecked: Boolean,
) : Comparable<SuListAppState> {
    override fun compareTo(other: SuListAppState) = compareBy<SuListAppState>(
        { !it.isChecked },
        { it.info }
    ).compareTo(this, other)
}

private data class SuListLoadResult(
    val apps: List<AppProcessInfo>,
    val sulist: Set<String>,
    val exclude: Set<String>,
    val mode: Boolean,
)

class SuListViewModel : AsyncLoadViewModel() {

    private val _loading = MutableStateFlow(true)
    val loading: StateFlow<Boolean> = _loading.asStateFlow()

    private val _allApps = MutableStateFlow<List<AppProcessInfo>>(emptyList())

    private val _sulistSet = MutableStateFlow<Set<String>>(emptySet())
    private val _excludeSet = MutableStateFlow<Set<String>>(emptySet())

    private val _mode = MutableStateFlow(false)
    val mode: StateFlow<Boolean> = _mode.asStateFlow()

    private val _tab = MutableStateFlow(SuListTab.SULIST)
    val tab: StateFlow<SuListTab> = _tab.asStateFlow()

    private val _query = MutableStateFlow("")
    val query: StateFlow<String> = _query.asStateFlow()

    private val _showSystem = MutableStateFlow(false)
    val showSystem: StateFlow<Boolean> = _showSystem.asStateFlow()

    val filteredApps: StateFlow<List<SuListAppState>> = combine(
        _allApps, _tab, _sulistSet, _excludeSet, _query, _showSystem
    ) { args ->
        @Suppress("UNCHECKED_CAST")
        val apps = args[0] as List<AppProcessInfo>
        val activeTab = args[1] as SuListTab
        val sulist = args[2] as Set<String>
        val exclude = args[3] as Set<String>
        val q = args[4] as String
        val showSys = args[5] as Boolean

        val activeSet = if (activeTab == SuListTab.SULIST) sulist else exclude
        apps.filter { app ->
            val passFilter = showSys || !app.isSystemApp()
            val passQuery = q.isBlank() ||
                app.label.contains(q, true) ||
                app.packageName.contains(q, true)
            passFilter && passQuery
        }.map { app ->
            SuListAppState(app, activeSet.contains(app.packageName))
        }
    }.stateIn(viewModelScope, SharingStarted.WhileSubscribed(5000), emptyList())

    fun setTab(t: SuListTab) { _tab.value = t }
    fun setQuery(q: String) { _query.value = q }
    fun setShowSystem(v: Boolean) { _showSystem.value = v }

    fun toggleMode(enabled: Boolean) {
        _mode.value = enabled
        Shell.cmd("magisk --sulist mode ${if (enabled) "1" else "0"}").submit()
    }

    fun toggleApp(app: SuListAppState) {
        val activeTab = _tab.value
        val pkg = app.info.packageName
        val willCheck = !app.isChecked
        if (activeTab == SuListTab.SULIST) {
            if (willCheck) {
                _sulistSet.value = _sulistSet.value + pkg
                Shell.cmd("magisk --sulist add $pkg").submit()
            } else {
                _sulistSet.value = _sulistSet.value - pkg
                Shell.cmd("magisk --sulist rm $pkg").submit()
            }
        } else {
            if (willCheck) {
                _excludeSet.value = _excludeSet.value + pkg
                Shell.cmd("magisk --sulist exclude add $pkg").submit()
            } else {
                _excludeSet.value = _excludeSet.value - pkg
                Shell.cmd("magisk --sulist exclude rm $pkg").submit()
            }
        }
    }

    override suspend fun doLoadWork() {
        _loading.value = true
        val result = withContext(Dispatchers.Default) {
            val pm = AppContext.packageManager
            val sulistOut = Shell.cmd("magisk --sulist ls").exec().out
            val excludeOut = Shell.cmd("magisk --sulist exclude ls").exec().out
            val modeOut = Shell.cmd("cat /data/adb/sulist_mode 2>/dev/null").exec().out
                .firstOrNull()?.trim()
            val sulistSet = sulistOut.map { it.trim() }.filter { it.isNotEmpty() }.toSet()
            val excludeSet = excludeOut.map { it.trim() }.filter { it.isNotEmpty() }.toSet()
            val apps = pm.getInstalledApplications(MATCH_UNINSTALLED_PACKAGES).asFlow()
                .filter { AppContext.packageName != it.packageName }
                .concurrentMap { AppProcessInfo(it, pm, emptyList()) }
                .filter { it.processes.isNotEmpty() }
                .toCollection(ArrayList())
            apps.sortWith(compareBy({ !sulistSet.contains(it.packageName) }, { it }))
            SuListLoadResult(apps, sulistSet, excludeSet, modeOut == "1")
        }
        _allApps.value = result.apps
        _sulistSet.value = result.sulist
        _excludeSet.value = result.exclude
        _mode.value = result.mode
        _loading.value = false
    }
}
