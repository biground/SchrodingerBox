package com.pocket4d.mobile

import android.app.Application
import android.content.Context
import android.content.SharedPreferences
import com.pocket4d.mobile.data.HostStore
import com.pocket4d.mobile.data.RemoteFileTransfer
import com.pocket4d.mobile.service.P4dNotificationHelper
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch

class P4dApplication : Application() {
    lateinit var hostStore: HostStore
        private set

    private val appScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    override fun onCreate() {
        super.onCreate()
        migrateLegacyPreferencesIfNeeded()
        hostStore = HostStore(this)
        P4dNotificationHelper.ensureChannels(this)
        appScope.launch {
            RemoteFileTransfer.cleanupStaleCaches(this@P4dApplication)
        }
    }

    /**
     * One-time idempotent SharedPreferences migration from legacy `sb_*` stores to `p4d_*`
     * so existing installs upgrading in-place under `com.schrodingerbox.mobile` preserve all
     * paired hosts, UI settings, search history, pinned threads, and pending downloads (`WO-155`).
     */
    private fun migrateLegacyPreferencesIfNeeded() {
        val ctx = applicationContext
        val newUi = ctx.getSharedPreferences(NEW_UI_PREFS, Context.MODE_PRIVATE)
        if (newUi.getBoolean(KEY_LEGACY_PREFS_MIGRATED, false)) return

        val hostsOk = copyPrefsEntriesIfMissing(
            src = ctx.getSharedPreferences(LEGACY_HOSTS_PREFS, Context.MODE_PRIVATE),
            dst = ctx.getSharedPreferences(NEW_HOSTS_PREFS, Context.MODE_PRIVATE),
            keyMap = emptyMap(),
        )
        val uiOk = copyPrefsEntriesIfMissing(
            src = ctx.getSharedPreferences(LEGACY_UI_PREFS, Context.MODE_PRIVATE),
            dst = newUi,
            keyMap = LEGACY_UI_KEY_MAP,
        )
        val pendingOk = mergeStringSetPref(
            src = ctx.getSharedPreferences(LEGACY_PENDING_DOWNLOADS_PREFS, Context.MODE_PRIVATE),
            dst = ctx.getSharedPreferences(NEW_PENDING_DOWNLOADS_PREFS, Context.MODE_PRIVATE),
            key = KEY_PENDING_MEDIASTORE_URIS,
        )

        if (hostsOk && uiOk && pendingOk) {
            newUi.edit().putBoolean(KEY_LEGACY_PREFS_MIGRATED, true).commit()
        }
    }

    private fun copyPrefsEntriesIfMissing(
        src: SharedPreferences,
        dst: SharedPreferences,
        keyMap: Map<String, String>,
    ): Boolean {
        val all = src.all
        if (all.isEmpty()) return true
        val editor = dst.edit()
        var wrote = false
        for ((oldKey, value) in all) {
            val newKey = keyMap[oldKey] ?: oldKey
            if (dst.contains(newKey) || value == null) continue
            when (value) {
                is String -> editor.putString(newKey, value)
                is Int -> editor.putInt(newKey, value)
                is Boolean -> editor.putBoolean(newKey, value)
                is Long -> editor.putLong(newKey, value)
                is Float -> editor.putFloat(newKey, value)
                is Set<*> -> editor.putStringSet(newKey, value.mapNotNull { it as? String }.toSet())
                else -> continue
            }
            wrote = true
        }
        return if (wrote) editor.commit() else true
    }

    private fun mergeStringSetPref(
        src: SharedPreferences,
        dst: SharedPreferences,
        key: String,
    ): Boolean {
        val legacy = src.getStringSet(key, null)
        if (legacy.isNullOrEmpty()) return true
        val merged = dst.getStringSet(key, emptySet()).orEmpty().toMutableSet()
        if (!merged.addAll(legacy)) return true
        return dst.edit().putStringSet(key, merged).commit()
    }

    companion object {
        private const val LEGACY_HOSTS_PREFS = "sb_paired_hosts"
        private const val NEW_HOSTS_PREFS = "p4d_paired_hosts"
        private const val LEGACY_UI_PREFS = "sb_ui_prefs"
        private const val NEW_UI_PREFS = "p4d_ui_prefs"
        private const val LEGACY_PENDING_DOWNLOADS_PREFS = "sb_pending_downloads"
        private const val NEW_PENDING_DOWNLOADS_PREFS = "p4d_pending_downloads"
        private const val KEY_PENDING_MEDIASTORE_URIS = "pending_mediastore_uris"
        private const val KEY_LEGACY_PREFS_MIGRATED = "p4d_legacy_prefs_migrated_v1"

        private val LEGACY_UI_KEY_MAP = mapOf(
            "sb_theme_preference" to "p4d_theme_preference",
            "sb_saved_downloads_count" to "p4d_saved_downloads_count",
            "sb_active_home_tab" to "p4d_active_home_tab",
            "sb_last_detail_host" to "p4d_last_detail_host",
            "sb_last_detail_thread" to "p4d_last_detail_thread",
            "sb_last_detail_ws" to "p4d_last_detail_ws",
            "sb_last_workspace_id" to "p4d_last_workspace_id",
            "sb_last_harness" to "p4d_last_harness",
            "sb_last_board_mode" to "p4d_last_board_mode",
            "sb_last_board_scope" to "p4d_last_board_scope",
            "sb_last_attn_all_ws" to "p4d_last_attn_all_ws",
            "sb_home_scroll_index" to "p4d_home_scroll_index",
            "sb_home_scroll_offset" to "p4d_home_scroll_offset",
            "sb_home_scroll_anchor_v2" to "p4d_home_scroll_anchor_v2",
            "sb_scroll_anchors_v1" to "p4d_scroll_anchors_v1",
        )
    }
}
