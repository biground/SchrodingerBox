package com.schrodingerbox.mobile.service

import android.app.NotificationManager
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import androidx.core.content.ContextCompat
import com.schrodingerbox.mobile.SbApplication
import com.schrodingerbox.mobile.data.HostConnectionStatus
import com.schrodingerbox.mobile.data.MobileBridgeEvent
import com.schrodingerbox.mobile.data.PeerBridgeException
import com.schrodingerbox.mobile.data.PeerClient
import com.schrodingerbox.mobile.data.ThreadIndexView
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import java.util.concurrent.ConcurrentHashMap

/**
 * Foreground keep-alive service (`FOREGROUND_SERVICE_DATA_SYNC`).
 *
 * - Consumes `poll_events(timeout_ms = 5000)` and forwards events via [events], tracking any
 *   buffer overflow via [droppedEventCount] so foreground UI can trigger resync (`P1-R1-08`).
 * - Background scanning (`P1-R1-12` / `P1-R1-13`):
 *   - Caches `thread_index_v1` ONLY on confirmed capability response or `unknown_method` (never
 *     caching transient timeouts as legacy).
 *   - Rotates `view = attention` row cursor AND follows per-thread `pending_more` / `pending_cursor`
 *     continuation pages so multi-page pending interactions are never dropped.
 *   - Samples `view = all` (rotating cursor) so hidden sub-sessions transitioning `Running -> Completed`
 *     still emit `TaskCompleted` notifications.
 *   - Legacy hosts rotate `list_threads` pagination cursor across cycles.
 */
class SbRelayForegroundService : Service() {

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var pollJob: Job? = null
    private var backgroundScanJob: Job? = null

    private val hostSupportsIndex = ConcurrentHashMap<String, Pair<Long, Boolean>>()
    private val attentionRowCursors = ConcurrentHashMap<String, String>()
    // P1-R2-06: Persist unfinished per-thread pending_cursor across scan cycles keyed by (hostId, epoch)
    private val threadPendingCursors = ConcurrentHashMap<String, Pair<Long, ConcurrentHashMap<String, String>>>()
    private val allSampleCursors = ConcurrentHashMap<String, String>()
    private val legacyCursors = ConcurrentHashMap<String, String>()
    private val inFlightScanHosts = ConcurrentHashMap.newKeySet<String>()

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        SbNotificationHelper.ensureChannels(this)
        val app = application as SbApplication
        val total = app.hostStore.currentHosts().size
        val connected = _hostStatuses.value.values.count { it.connected }
        val ongoing = SbNotificationHelper.buildKeepaliveNotification(this, connected, total)

        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                startForeground(
                    SbNotificationHelper.KEEPALIVE_NOTIFICATION_ID,
                    ongoing,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC,
                )
            } else {
                startForeground(SbNotificationHelper.KEEPALIVE_NOTIFICATION_ID, ongoing)
            }
        } catch (_: Exception) {
            stopSelf()
            return START_NOT_STICKY
        }

        scope.launch { syncPairedHosts() }

        if (pollJob?.isActive != true) {
            pollJob = scope.launch { runEventLoop() }
        }
        if (backgroundScanJob?.isActive != true) {
            backgroundScanJob = scope.launch { runBackgroundPendingScan() }
        }
        return START_STICKY
    }

    override fun onDestroy() {
        scope.cancel()
        super.onDestroy()
    }

    private suspend fun syncPairedHosts() {
        val app = application as SbApplication
        runCatching { PeerClient.ensureInitialized(applicationContext) }
            .onFailure { return }

        val pairedHosts = app.hostStore.currentHosts()
        val pairedIds = pairedHosts.map { it.hostId }.toSet()

        val currentMap = _hostStatuses.value.toMutableMap()
        currentMap.keys.filterNot { it in pairedIds }.forEach { removedId ->
            runCatching { PeerClient.disconnectHost(removedId) }
            currentMap.remove(removedId)
            clearHostScanState(removedId)
        }

        for (host in pairedHosts) {
            val existing = runCatching { PeerClient.hostConnectionStatus(host.hostId) }.getOrNull()
            val status = if (existing?.connected == true) {
                existing
            } else {
                runCatching { PeerClient.connectHost(host) }.getOrElse { err ->
                    HostConnectionStatus(
                        hostId = host.hostId,
                        displayName = host.displayName,
                        connected = false,
                        transport = null,
                        reconnectAttempts = 1,
                        lastError = err.message,
                        connectionEpoch = existing?.connectionEpoch ?: 0L,
                    )
                }
            }
            currentMap[host.hostId] = status
            if (status.connected) {
                scope.launch { scanSingleHost(host.hostId, status.connectionEpoch) }
            }
        }
        _hostStatuses.value = currentMap
        updateKeepaliveNotification()
    }

    private fun clearHostScanState(hostId: String) {
        hostSupportsIndex.remove(hostId)
        attentionRowCursors.remove(hostId)
        threadPendingCursors.remove(hostId)
        allSampleCursors.remove(hostId)
        legacyCursors.remove(hostId)
    }

    private fun pendingCursorsFor(hostId: String, connectionEpoch: Long): ConcurrentHashMap<String, String> {
        val existing = threadPendingCursors[hostId]
        if (existing != null && existing.first == connectionEpoch) {
            return existing.second
        }
        val fresh = ConcurrentHashMap<String, String>()
        threadPendingCursors[hostId] = connectionEpoch to fresh
        return fresh
    }

    private suspend fun runEventLoop() {
        runCatching { PeerClient.ensureInitialized(applicationContext) }
        while (scope.isActive) {
            try {
                val batch = PeerClient.pollEvents(timeoutMs = 5_000L)
                for (event in batch) {
                    when (event) {
                        is MobileBridgeEvent.HostStateChanged -> {
                            applyHostStateChanged(event)
                            if (event.connected) {
                                clearHostScanState(event.hostId)
                                scope.launch { scanSingleHost(event.hostId, event.connectionEpoch) }
                            }
                        }
                        is MobileBridgeEvent.Notification -> {
                            SbNotificationHelper.showEventNotification(applicationContext, event.payload)
                        }
                        is MobileBridgeEvent.ThreadIndexInvalidated -> {
                            scope.launch { scanSingleHost(event.hostId, event.connectionEpoch) }
                        }
                        is MobileBridgeEvent.ThreadIndexClosed -> {
                            clearHostScanState(event.hostId)
                        }
                        is MobileBridgeEvent.ThreadStreamEvent -> Unit
                    }
                    if (!_events.tryEmit(event)) {
                        _droppedEventCount.value = _droppedEventCount.value + 1L
                    }
                }
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                delay(1_500L)
            }
        }
    }

    private suspend fun runBackgroundPendingScan() {
        while (scope.isActive) {
            delay(20_000L)
            val connectedStatuses = _hostStatuses.value.values.filter { it.connected }
            for (status in connectedStatuses) {
                scanSingleHost(status.hostId, status.connectionEpoch)
            }
        }
    }

    private suspend fun scanSingleHost(hostId: String, connectionEpoch: Long) {
        if (!inFlightScanHosts.add(hostId)) return
        try {
            val cached = hostSupportsIndex[hostId]
            val supportsIndex: Boolean = if (cached != null && cached.first == connectionEpoch) {
                cached.second
            } else {
                // P1-R1-13: Only cache confirmed capability probe results; NEVER cache transient failures!
                val probe = runCatching { PeerClient.getCapabilities(hostId) }
                if (probe.isFailure) {
                    return
                }
                val supported = probe.getOrThrow().supportsThreadIndex
                hostSupportsIndex[hostId] = connectionEpoch to supported
                supported
            }

            if (supportsIndex) {
                val rowCursor = attentionRowCursors[hostId]
                val attnRes = runCatching {
                    PeerClient.listThreadIndex(
                        hostId = hostId,
                        view = ThreadIndexView.ATTENTION,
                        cursor = rowCursor,
                        limit = 40,
                    )
                }
                attnRes.onSuccess { page ->
                    val next = page.nextCursor
                    if (page.hasMore && !next.isNullOrBlank()) {
                        attentionRowCursors[hostId] = next
                    } else {
                        attentionRowCursors.remove(hostId)
                    }

                    // P1-R2-06: Resume unfinished per-thread `pending_cursor` entries from prior cycles first
                    // so threads with > 384 interactions NEVER starve across scan cycles!
                    val savedPendingMap = pendingCursorsFor(hostId, connectionEpoch)
                    val newlyQueued = LinkedHashMap<String, String>()
                    for ((tid, savedCursor) in savedPendingMap.entries.toList()) {
                        newlyQueued[tid] = savedCursor
                    }
                    for (row in page.rows) {
                        if (row.pendingMore && !row.pendingCursor.isNullOrBlank()) {
                            newlyQueued.putIfAbsent(row.summary.threadId, row.pendingCursor)
                        }
                    }

                    for ((tid, initialPendingCursor) in newlyQueued) {
                        var pCursor: String? = initialPendingCursor
                        var hop = 0
                        while (!pCursor.isNullOrBlank() && hop < MAX_PENDING_CONTINUATION_PAGES) {
                            hop++
                            val contRes = runCatching {
                                PeerClient.listThreadIndex(
                                    hostId = hostId,
                                    view = ThreadIndexView.ATTENTION,
                                    pendingCursor = pCursor,
                                )
                            }
                            if (contRes.isFailure) {
                                // Clear expired/invalid cursor on error so next cycle starts cleanly
                                val err = contRes.exceptionOrNull()
                                if (err is PeerBridgeException && err.code in setOf("invalid_cursor", "invalid_payload", "not_found")) {
                                    pCursor = null
                                }
                                break
                            }
                            val cont = contRes.getOrThrow()
                            val nextRow = cont.rows.firstOrNull { it.summary.threadId == tid }
                            val nextCursor = if (nextRow?.pendingMore == true) nextRow.pendingCursor else null
                            if (nextCursor.isNullOrBlank() || nextCursor == pCursor) {
                                pCursor = null
                                break
                            }
                            pCursor = nextCursor
                        }
                        if (!pCursor.isNullOrBlank()) {
                            savedPendingMap[tid] = pCursor
                        } else {
                            savedPendingMap.remove(tid)
                        }
                    }

                    // P1-R1-12: Sample `view = ALL` with rotating cursor so hidden sub-sessions
                    // transitioning Running -> Completed also trigger TaskCompleted notifications.
                    val sampleCursor = allSampleCursors[hostId]
                    runCatching {
                        PeerClient.listThreadIndex(
                            hostId = hostId,
                            view = ThreadIndexView.ALL,
                            cursor = sampleCursor,
                            limit = 30,
                        )
                    }.onSuccess { sample ->
                        val nextSample = sample.nextCursor
                        if (sample.hasMore && !nextSample.isNullOrBlank()) {
                            allSampleCursors[hostId] = nextSample
                        } else {
                            allSampleCursors.remove(hostId)
                        }
                    }.onFailure {
                        allSampleCursors.remove(hostId)
                    }
                }.onFailure { err ->
                    if (err is PeerBridgeException && err.code == "unknown_method") {
                        hostSupportsIndex[hostId] = connectionEpoch to false
                        attentionRowCursors.remove(hostId)
                        scanLegacyHostPage(hostId)
                    } else if (rowCursor != null) {
                        attentionRowCursors.remove(hostId)
                    }
                }
            } else {
                scanLegacyHostPage(hostId)
            }
        } finally {
            inFlightScanHosts.remove(hostId)
        }
    }

    private suspend fun scanLegacyHostPage(hostId: String) {
        val cursor = legacyCursors[hostId]
        runCatching {
            PeerClient.listThreads(
                hostId = hostId,
                cursor = cursor,
                limit = 25,
            )
        }.onSuccess { res ->
            val next = res.nextCursor
            if (res.hasMore && !next.isNullOrBlank() && next != cursor) {
                legacyCursors[hostId] = next
            } else {
                legacyCursors.remove(hostId)
            }
        }.onFailure {
            legacyCursors.remove(hostId)
        }
    }

    private fun applyHostStateChanged(event: MobileBridgeEvent.HostStateChanged) {
        val app = application as SbApplication
        val hostName = app.hostStore.findHost(event.hostId)?.displayName ?: event.hostId
        val updated = _hostStatuses.value.toMutableMap()
        val prev = updated[event.hostId]
        updated[event.hostId] = HostConnectionStatus(
            hostId = event.hostId,
            displayName = prev?.displayName ?: hostName,
            connected = event.connected,
            transport = if (event.connected) {
                event.detail
                    .removePrefix("reconnected via ")
                    .removePrefix("connected via ")
                    .ifBlank { prev?.transport }
            } else {
                null
            },
            reconnectAttempts = if (event.connected) 0 else (prev?.reconnectAttempts ?: 0) + 1,
            lastError = if (event.connected) null else event.detail.ifBlank { prev?.lastError },
            connectionEpoch = if (event.connectionEpoch > 0L) event.connectionEpoch else (prev?.connectionEpoch ?: 0L),
        )
        _hostStatuses.value = updated
        updateKeepaliveNotification()
    }

    private fun updateKeepaliveNotification() {
        val app = application as SbApplication
        val total = app.hostStore.currentHosts().size
        val connected = _hostStatuses.value.values.count { it.connected }
        val notification = SbNotificationHelper.buildKeepaliveNotification(this, connected, total)
        val manager = getSystemService(NotificationManager::class.java) ?: return
        runCatching {
            manager.notify(SbNotificationHelper.KEEPALIVE_NOTIFICATION_ID, notification)
        }
    }

    companion object {
        private const val ACTION_SYNC_HOSTS = "com.schrodingerbox.mobile.ACTION_SYNC_HOSTS"
        private const val MAX_PENDING_CONTINUATION_PAGES = 5

        private val _events = MutableSharedFlow<MobileBridgeEvent>(
            replay = 0,
            extraBufferCapacity = 256,
        )
        val events: SharedFlow<MobileBridgeEvent> = _events.asSharedFlow()

        private val _droppedEventCount = MutableStateFlow(0L)
        val droppedEventCount: StateFlow<Long> = _droppedEventCount.asStateFlow()

        private val _hostStatuses = MutableStateFlow<Map<String, HostConnectionStatus>>(emptyMap())
        val hostStatuses: StateFlow<Map<String, HostConnectionStatus>> = _hostStatuses.asStateFlow()

        fun startOrSync(context: Context) {
            val intent = Intent(context, SbRelayForegroundService::class.java).apply {
                action = ACTION_SYNC_HOSTS
            }
            runCatching {
                ContextCompat.startForegroundService(context, intent)
            }
        }

        fun stop(context: Context) {
            context.stopService(Intent(context, SbRelayForegroundService::class.java))
        }
    }
}

class SbBootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action == Intent.ACTION_BOOT_COMPLETED) {
            val app = context.applicationContext as? SbApplication ?: return
            if (app.hostStore.currentHosts().isNotEmpty()) {
                SbRelayForegroundService.startOrSync(context)
            }
        }
    }
}
