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
 * Maintains live mTLS/relay connections to all paired desktop hosts in the background,
 * continuously consumes `poll_events(timeout_ms = 5000)`, broadcasts events to foreground UI
 * via [events], and posts high-priority system notifications with deep links for every
 * `notification` event.
 *
 * Background scanning uses `list_thread_index(view = attention)` (plus cursor rotation and a
 * `view = main` pass for `Running -> Completed` transitions) when the host advertises
 * `thread_index_v1`, falling back cleanly to `list_threads` for legacy hosts.
 */
class SbRelayForegroundService : Service() {

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var pollJob: Job? = null
    private var backgroundScanJob: Job? = null

    private val hostSupportsIndex = ConcurrentHashMap<String, Pair<Long, Boolean>>()
    private val attentionCursors = ConcurrentHashMap<String, String>()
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

        // Disconnect removed hosts
        val currentMap = _hostStatuses.value.toMutableMap()
        currentMap.keys.filterNot { it in pairedIds }.forEach { removedId ->
            runCatching { PeerClient.disconnectHost(removedId) }
            currentMap.remove(removedId)
            hostSupportsIndex.remove(removedId)
            attentionCursors.remove(removedId)
        }

        // Connect paired hosts that are not already connected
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
                                hostSupportsIndex.remove(event.hostId)
                                attentionCursors.remove(event.hostId)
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
                            hostSupportsIndex.remove(event.hostId)
                            attentionCursors.remove(event.hostId)
                        }
                        is MobileBridgeEvent.ThreadStreamEvent -> Unit
                    }
                    _events.tryEmit(event)
                }
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                delay(1_500L)
            }
        }
    }

    /**
     * Periodically scans connected hosts so Rust's `NotificationTracker` emits idempotent
     * approval/question and completion notifications even when no specific thread is open.
     */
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
            val supportsIndex = if (cached != null && cached.first == connectionEpoch) {
                cached.second
            } else {
                val probed = runCatching {
                    PeerClient.getCapabilities(hostId).supportsThreadIndex
                }.getOrDefault(false)
                hostSupportsIndex[hostId] = connectionEpoch to probed
                probed
            }

            if (supportsIndex) {
                val cursor = attentionCursors[hostId]
                val attnRes = runCatching {
                    PeerClient.listThreadIndex(
                        hostId = hostId,
                        view = ThreadIndexView.ATTENTION,
                        cursor = cursor,
                        limit = 40,
                    )
                }
                attnRes.onSuccess { page ->
                    val next = page.nextCursor
                    if (page.hasMore && !next.isNullOrBlank()) {
                        attentionCursors[hostId] = next
                    } else {
                        attentionCursors.remove(hostId)
                    }
                    // Also sample main threads so Running -> Completed transitions stay tracked
                    runCatching {
                        PeerClient.listThreadIndex(
                            hostId = hostId,
                            view = ThreadIndexView.MAIN,
                            limit = 25,
                        )
                    }
                }.onFailure { err ->
                    if (err is PeerBridgeException && err.code == "unknown_method") {
                        hostSupportsIndex[hostId] = connectionEpoch to false
                        attentionCursors.remove(hostId)
                        runCatching { PeerClient.listThreads(hostId = hostId, limit = 25) }
                    } else if (cursor != null) {
                        attentionCursors.remove(hostId)
                    }
                }
            } else {
                runCatching { PeerClient.listThreads(hostId = hostId, limit = 25) }
            }
        } finally {
            inFlightScanHosts.remove(hostId)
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

        private val _events = MutableSharedFlow<MobileBridgeEvent>(
            replay = 0,
            extraBufferCapacity = 256,
        )
        val events: SharedFlow<MobileBridgeEvent> = _events.asSharedFlow()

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
