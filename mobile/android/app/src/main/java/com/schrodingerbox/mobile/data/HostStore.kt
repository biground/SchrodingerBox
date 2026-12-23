package com.schrodingerbox.mobile.data

import android.content.Context
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import org.json.JSONArray
import org.json.JSONObject

/**
 * Local persistence for paired desktop hosts (`SharedPreferences` + JSON).
 * Supports multi-host switching and host unbinding.
 */
class HostStore(context: Context) {
    private val prefs = context.applicationContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    private val _hosts = MutableStateFlow(loadHosts())
    val hosts: StateFlow<List<PairedHostRecord>> = _hosts.asStateFlow()

    private val _selectedHostId = MutableStateFlow(loadSelectedHostId(_hosts.value))
    val selectedHostId: StateFlow<String?> = _selectedHostId.asStateFlow()

    fun currentHosts(): List<PairedHostRecord> = _hosts.value

    fun findHost(hostId: String): PairedHostRecord? = _hosts.value.firstOrNull { it.hostId == hostId }

    fun saveHost(record: PairedHostRecord, select: Boolean = true) {
        val updated = _hosts.value
            .filterNot { it.hostId == record.hostId } + record
        persistHosts(updated)
        _hosts.value = updated
        if (select || _selectedHostId.value == null) {
            selectHost(record.hostId)
        }
    }

    fun selectHost(hostId: String?) {
        val valid = hostId?.takeIf { id -> _hosts.value.any { it.hostId == id } }
            ?: _hosts.value.firstOrNull()?.hostId
        prefs.edit().putString(KEY_SELECTED_HOST_ID, valid).apply()
        _selectedHostId.value = valid
    }

    fun removeHost(hostId: String) {
        val updated = _hosts.value.filterNot { it.hostId == hostId }
        persistHosts(updated)
        _hosts.value = updated
        if (_selectedHostId.value == hostId) {
            selectHost(updated.firstOrNull()?.hostId)
        }
    }

    private fun loadHosts(): List<PairedHostRecord> {
        val raw = prefs.getString(KEY_HOSTS_JSON, null) ?: return emptyList()
        return runCatching {
            val arr = JSONArray(raw)
            List(arr.length()) { idx -> PairedHostRecord.fromJson(arr.getJSONObject(idx)) }
        }.getOrElse { emptyList() }
    }

    private fun loadSelectedHostId(hosts: List<PairedHostRecord>): String? {
        val saved = prefs.getString(KEY_SELECTED_HOST_ID, null)
        return saved?.takeIf { id -> hosts.any { it.hostId == id } } ?: hosts.firstOrNull()?.hostId
    }

    private fun persistHosts(list: List<PairedHostRecord>) {
        val arr = JSONArray()
        list.forEach { arr.put(it.toJson()) }
        prefs.edit().putString(KEY_HOSTS_JSON, arr.toString()).apply()
    }

    companion object {
        private const val PREFS_NAME = "sb_paired_hosts"
        private const val KEY_HOSTS_JSON = "hosts_json"
        private const val KEY_SELECTED_HOST_ID = "selected_host_id"
    }
}
