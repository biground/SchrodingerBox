package com.schrodingerbox.mobile

import android.app.Application
import android.content.Context
import android.net.Uri
import android.os.Build
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import com.schrodingerbox.mobile.data.CachedRemoteFile
import com.schrodingerbox.mobile.data.HostConnectionStatus
import com.schrodingerbox.mobile.data.InvitePreview
import com.schrodingerbox.mobile.data.MobileBridgeEvent
import com.schrodingerbox.mobile.data.ModelParsers
import com.schrodingerbox.mobile.data.PairedHostRecord
import com.schrodingerbox.mobile.data.PeerBridgeException
import com.schrodingerbox.mobile.data.PeerClient
import com.schrodingerbox.mobile.data.PendingInteractionRef
import com.schrodingerbox.mobile.data.RemoteCapabilities
import com.schrodingerbox.mobile.data.RemoteChangeSummary
import com.schrodingerbox.mobile.data.RemoteDirEntry
import com.schrodingerbox.mobile.data.RemoteFileErrorKind
import com.schrodingerbox.mobile.data.RemoteFileException
import com.schrodingerbox.mobile.data.RemoteFileFormat
import com.schrodingerbox.mobile.data.RemoteFileTransfer
import com.schrodingerbox.mobile.data.RemoteReadFileResult
import com.schrodingerbox.mobile.data.RemoteSharedWorkspaceInfo
import com.schrodingerbox.mobile.data.RemoteThreadIndexRow
import com.schrodingerbox.mobile.data.RemoteThreadSummary
import com.schrodingerbox.mobile.data.SavedDownloadResult
import com.schrodingerbox.mobile.data.SbThemePreference
import com.schrodingerbox.mobile.data.SequencedTranscriptItem
import com.schrodingerbox.mobile.data.ThreadIndexView
import com.schrodingerbox.mobile.data.ThreadOriginGroup
import com.schrodingerbox.mobile.data.ThreadRef
import com.schrodingerbox.mobile.data.ThreadRunState
import com.schrodingerbox.mobile.data.ThreadStatusFilter
import com.schrodingerbox.mobile.data.ToolPayload
import com.schrodingerbox.mobile.data.TranscriptItem
import com.schrodingerbox.mobile.service.SbNotificationHelper
import com.schrodingerbox.mobile.service.SbRelayForegroundService
import com.schrodingerbox.mobile.ui.SbToast
import com.schrodingerbox.mobile.ui.SbToastKind
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import java.util.TreeMap
import java.util.concurrent.atomic.AtomicLong

sealed class SbRoute {
    data object Home : SbRoute()
    data object Pairing : SbRoute()
    data class ThreadDetail(
        val hostId: String,
        val threadId: String,
        val sharedWorkspaceId: String? = null,
    ) : SbRoute()
}

enum class HomeBoardMode(val label: String) {
    MAIN("主会话"),
    ALL("全部会话"),
    AUTOMATION("定时自动"),
    UNCLASSIFIED("来源未确认"),
    DELEGATED("其他委派"),
}

data class HomeUiState(
    val selectedWorkspaceId: String? = null,
    val selectedHarness: String? = null,
    val boardMode: HomeBoardMode = HomeBoardMode.MAIN,
    val workspaces: List<RemoteSharedWorkspaceInfo> = emptyList(),
    val capabilities: RemoteCapabilities? = null,
    val indexRows: List<RemoteThreadIndexRow> = emptyList(),
    val attentionRows: List<RemoteThreadIndexRow> = emptyList(),
    val attentionThreadCount: Int = 0,
    val unclassifiedCount: Int = 0,
    val automationCount: Int = 0,
    val nextCursor: String? = null,
    val hasMore: Boolean = false,
    val isLegacyHost: Boolean = false,
    val isRefreshing: Boolean = false,
    val isLoadingMore: Boolean = false,
    val isCreatingThread: Boolean = false,
    val errorMessage: String? = null,
) {
    val threads: List<RemoteThreadSummary> get() = indexRows.map { it.summary }
}

data class SearchUiState(
    val query: String = "",
    val selectedHarness: String? = null,
    val selectedWorkspaceId: String? = null,
    val results: List<RemoteThreadIndexRow> = emptyList(),
    val isSearching: Boolean = false,
    val errorMessage: String? = null,
)

data class PairingUiState(
    val codeInput: String = "",
    val isPreviewLoading: Boolean = false,
    val isEnrolling: Boolean = false,
    val preview: InvitePreview? = null,
    val errorMessage: String? = null,
)

data class SubSessionChildrenPage(
    val rows: List<RemoteThreadIndexRow> = emptyList(),
    val nextCursor: String? = null,
    val hasMore: Boolean = false,
    val isLoading: Boolean = false,
    val errorMessage: String? = null,
)

enum class SubSessionFilterMode(val label: String) {
    ALL("全部子会话"),
    ATTENTION("待处理"),
    AUTOMATION("定时与自动"),
}

data class SubSessionsState(
    val isOpen: Boolean = false,
    val rootHostId: String = "",
    val rootThreadId: String = "",
    val rootTitle: String = "",
    val rootWorkspaceId: String? = null,
    val filterMode: SubSessionFilterMode = SubSessionFilterMode.ALL,
    val childrenByParent: Map<String, SubSessionChildrenPage> = emptyMap(),
    val expandedParents: Set<String> = emptySet(),
    val automationRows: List<RemoteThreadIndexRow> = emptyList(),
    val isLoadingAutomation: Boolean = false,
    val automationError: String? = null,
)

data class FilesDrawerState(
    val currentPath: String = "",
    val entries: List<RemoteDirEntry> = emptyList(),
    val isLoadingDir: Boolean = false,
    val changes: List<RemoteChangeSummary> = emptyList(),
    val isLoadingChanges: Boolean = false,
    val errorMessage: String? = null,
)

data class FileViewerUiState(
    val isOpen: Boolean = false,
    val hostId: String = "",
    val sharedWorkspaceId: String = "",
    val relativePath: String = "",
    val isLoading: Boolean = false,
    val receivedBytes: Long = 0L,
    val totalBytes: Long = 0L,
    val cachedFile: CachedRemoteFile? = null,
    val legacyPreview: RemoteReadFileResult? = null,
    val legacyFormat: RemoteFileFormat? = null,
    val error: RemoteFileException? = null,
    val isSavingDownload: Boolean = false,
    val savedResult: SavedDownloadResult? = null,
)

data class ThreadDetailUiState(
    val hostId: String = "",
    val threadId: String = "",
    val sharedWorkspaceId: String? = null,
    val subscriptionId: Long? = null,
    val connectionEpoch: Long = 0L,
    val summary: RemoteThreadSummary? = null,
    val detailStack: List<ThreadRef> = emptyList(),
    val pathComplete: Boolean = true,
    val isLoadingPath: Boolean = false,
    val rootRollup: RemoteThreadIndexRow? = null,
    val items: List<SequencedTranscriptItem> = emptyList(),
    val pendingInteractions: List<PendingInteractionRef> = emptyList(),
    val hasMoreHistory: Boolean = false,
    val isLoading: Boolean = false,
    val isLoadingOlder: Boolean = false,
    val isSending: Boolean = false,
    val isResolvingInteractionId: String? = null,
    val errorMessage: String? = null,
    val capabilities: RemoteCapabilities? = null,
) {
    val isSubSession: Boolean
        get() = detailStack.size > 1 || (!pathComplete) || (summary?.isMarkedDelegated == true)

    val depth: Int
        get() = (detailStack.size - 1).coerceAtLeast(if (isSubSession) 1 else 0)
}

class SbViewModel(application: Application) : AndroidViewModel(application) {
    private val app = application as SbApplication
    val hostStore = app.hostStore

    val hosts: StateFlow<List<PairedHostRecord>> = hostStore.hosts
    val selectedHostId: StateFlow<String?> = hostStore.selectedHostId
    val hostStatuses: StateFlow<Map<String, HostConnectionStatus>> = SbRelayForegroundService.hostStatuses

    private val uiPrefs = application.applicationContext.getSharedPreferences("sb_ui_prefs", Context.MODE_PRIVATE)

    private val _themePreference = MutableStateFlow(
        SbThemePreference.fromWire(uiPrefs.getString(KEY_THEME_PREF, null))
    )
    val themePreference: StateFlow<SbThemePreference> = _themePreference.asStateFlow()

    private val _savedDownloadsCount = MutableStateFlow(uiPrefs.getInt(KEY_SAVED_DOWNLOADS_COUNT, 0))
    val savedDownloadsCount: StateFlow<Int> = _savedDownloadsCount.asStateFlow()

    private val _route = MutableStateFlow<SbRoute>(
        if (hostStore.currentHosts().isEmpty()) SbRoute.Pairing else SbRoute.Home
    )
    val route: StateFlow<SbRoute> = _route.asStateFlow()

    private val _homeState = MutableStateFlow(HomeUiState())
    val homeState: StateFlow<HomeUiState> = _homeState.asStateFlow()

    private val _searchState = MutableStateFlow(SearchUiState())
    val searchState: StateFlow<SearchUiState> = _searchState.asStateFlow()

    private val _pairingState = MutableStateFlow(PairingUiState())
    val pairingState: StateFlow<PairingUiState> = _pairingState.asStateFlow()

    private val _threadState = MutableStateFlow(ThreadDetailUiState())
    val threadState: StateFlow<ThreadDetailUiState> = _threadState.asStateFlow()

    private val _subSessionsState = MutableStateFlow(SubSessionsState())
    val subSessionsState: StateFlow<SubSessionsState> = _subSessionsState.asStateFlow()

    private val _filesState = MutableStateFlow(FilesDrawerState())
    val filesState: StateFlow<FilesDrawerState> = _filesState.asStateFlow()

    private val _fileViewerState = MutableStateFlow(FileViewerUiState())
    val fileViewerState: StateFlow<FileViewerUiState> = _fileViewerState.asStateFlow()

    private val _pinnedThreadIds = MutableStateFlow(
        uiPrefs.getStringSet("pinned_threads", emptySet()).orEmpty().toSet()
    )
    val pinnedThreadIds: StateFlow<Set<String>> = _pinnedThreadIds.asStateFlow()

    private val _searchHistory = MutableStateFlow(
        uiPrefs.getString("search_history", "").orEmpty()
            .split('\n')
            .map { it.trim() }
            .filter { it.isNotEmpty() }
    )
    val searchHistory: StateFlow<List<String>> = _searchHistory.asStateFlow()

    private val _toast = MutableStateFlow<SbToast?>(null)
    val toast: StateFlow<SbToast?> = _toast.asStateFlow()

    private val transcriptBySeq = TreeMap<Long, SequencedTranscriptItem>()
    private val openGenerationCounter = AtomicLong(0L)
    private val homeRefreshCounter = AtomicLong(0L)
    private val searchRefreshCounter = AtomicLong(0L)

    private var searchDebounceJob: Job? = null
    private var indexInvalidationDebounceJob: Job? = null
    private var fileTransferJob: Job? = null

    private data class ActiveIndexSub(
        val hostId: String,
        val subscriptionId: Long,
        val connectionEpoch: Long,
    )

    private var activeIndexSub: ActiveIndexSub? = null

    init {
        viewModelScope.launch {
            runCatching { PeerClient.ensureInitialized(app) }
            if (hostStore.currentHosts().isNotEmpty()) {
                SbRelayForegroundService.startOrSync(app)
                refreshHome()
            }
        }
        observeServiceEvents()
    }

    // -----------------------------------------------------------------------
    // Theme & UI Preferences
    // -----------------------------------------------------------------------

    fun setThemePreference(pref: SbThemePreference) {
        _themePreference.value = pref
        uiPrefs.edit().putString(KEY_THEME_PREF, pref.wire).apply()
        showToast("已切换主题：${pref.label}", SbToastKind.Information)
    }

    fun isThreadPinned(hostId: String, threadId: String): Boolean {
        val pins = _pinnedThreadIds.value
        return "$hostId:$threadId" in pins || threadId in pins
    }

    fun togglePinThread(hostId: String, threadId: String) {
        val scopedKey = "$hostId:$threadId"
        val current = _pinnedThreadIds.value
        val alreadyPinned = scopedKey in current || threadId in current
        val next = if (alreadyPinned) {
            current - scopedKey - threadId
        } else {
            current + scopedKey
        }
        _pinnedThreadIds.value = next
        uiPrefs.edit().putStringSet("pinned_threads", next).apply()
        showToast(if (!alreadyPinned) "已置顶会话" else "已取消置顶", SbToastKind.Success)
    }

    // -----------------------------------------------------------------------
    // Service Push Event Loop & Epoch-Safe Subscriptions
    // -----------------------------------------------------------------------

    private fun observeServiceEvents() {
        viewModelScope.launch {
            SbRelayForegroundService.events.collect { event ->
                when (event) {
                    is MobileBridgeEvent.HostStateChanged -> handleHostStateChanged(event)
                    is MobileBridgeEvent.ThreadStreamEvent -> handleThreadStreamEvent(event)
                    is MobileBridgeEvent.ThreadIndexInvalidated -> handleThreadIndexInvalidated(event)
                    is MobileBridgeEvent.ThreadIndexClosed -> handleThreadIndexClosed(event)
                    is MobileBridgeEvent.Notification -> {
                        if (_route.value is SbRoute.Home && event.payload.hostId == selectedHostId.value) {
                            scheduleCoalescedIndexRefresh(event.payload.hostId)
                        }
                    }
                }
            }
        }
    }

    private fun handleHostStateChanged(event: MobileBridgeEvent.HostStateChanged) {
        if (!event.connected) {
            if (activeIndexSub?.hostId == event.hostId) {
                activeIndexSub = null
            }
            return
        }

        val currentRoute = _route.value
        if (currentRoute is SbRoute.ThreadDetail && currentRoute.hostId == event.hostId) {
            val afterSeq = transcriptBySeq.lastKeyOrNull()
            resubscribeActiveThread(
                hostId = currentRoute.hostId,
                threadId = currentRoute.threadId,
                sharedWorkspaceId = _threadState.value.sharedWorkspaceId ?: currentRoute.sharedWorkspaceId,
                afterSeq = afterSeq,
            )
            if (selectedHostId.value == event.hostId) {
                viewModelScope.launch {
                    val caps = runCatching { PeerClient.getCapabilities(event.hostId) }.getOrNull()
                    if (caps != null) {
                        ensureThreadIndexSubscription(event.hostId, caps)
                    }
                }
            }
        } else if (currentRoute is SbRoute.Home && selectedHostId.value == event.hostId) {
            refreshHome()
        }
    }

    private fun handleThreadIndexInvalidated(event: MobileBridgeEvent.ThreadIndexInvalidated) {
        val activeSub = activeIndexSub
        if (activeSub != null &&
            activeSub.hostId == event.hostId &&
            event.connectionEpoch > 0L &&
            activeSub.connectionEpoch > 0L &&
            event.connectionEpoch != activeSub.connectionEpoch
        ) {
            // Stale epoch event from prior connection — safely ignore.
            return
        }
        scheduleCoalescedIndexRefresh(event.hostId)
    }

    private fun handleThreadIndexClosed(event: MobileBridgeEvent.ThreadIndexClosed) {
        val current = activeIndexSub
        if (current != null && current.hostId == event.hostId && current.subscriptionId == event.subscriptionId) {
            activeIndexSub = null
        }
        if (event.reason == "grant_expired" || event.reason == "unauthorized") {
            RemoteFileTransfer.clearHostCache(event.hostId)
            showToast("主机授权已变更或过期，正在重新同步权限", SbToastKind.Warning)
        }
        if (selectedHostId.value == event.hostId) {
            refreshHome()
        }
    }

    private fun scheduleCoalescedIndexRefresh(hostId: String) {
        indexInvalidationDebounceJob?.cancel()
        indexInvalidationDebounceJob = viewModelScope.launch {
            delay(250L)
            if (selectedHostId.value == hostId && _route.value is SbRoute.Home) {
                refreshThreadsOnly()
            }
            val subState = _subSessionsState.value
            if (subState.isOpen && subState.rootHostId == hostId) {
                refreshOpenSubSessions()
            }
            val detail = _threadState.value
            if (_route.value is SbRoute.ThreadDetail && detail.hostId == hostId) {
                refreshDetailRootRollup(detail.hostId, detail.detailStack.firstOrNull()?.threadId ?: detail.threadId)
            }
        }
    }

    private suspend fun ensureThreadIndexSubscription(hostId: String, caps: RemoteCapabilities?) {
        if (caps?.supportsThreadIndexEvents != true) {
            unsubscribeIndexIfAny()
            return
        }
        val currentStatusEpoch = hostStatuses.value[hostId]?.connectionEpoch ?: 0L
        val existing = activeIndexSub
        if (existing != null &&
            existing.hostId == hostId &&
            (currentStatusEpoch == 0L || existing.connectionEpoch == currentStatusEpoch)
        ) {
            return
        }
        unsubscribeIndexIfAny()
        runCatching { PeerClient.subscribeThreadIndex(hostId) }
            .onSuccess { sub ->
                activeIndexSub = ActiveIndexSub(
                    hostId = sub.hostId.ifBlank { hostId },
                    subscriptionId = sub.subscriptionId,
                    connectionEpoch = sub.connectionEpoch,
                )
            }
    }

    private fun unsubscribeIndexIfAny() {
        val current = activeIndexSub ?: return
        activeIndexSub = null
        viewModelScope.launch {
            runCatching {
                PeerClient.unsubscribeThreadIndex(
                    hostId = current.hostId,
                    subscriptionId = current.subscriptionId,
                    connectionEpoch = current.connectionEpoch.takeIf { it > 0L },
                )
            }
        }
    }

    private fun handleThreadStreamEvent(event: MobileBridgeEvent.ThreadStreamEvent) {
        val active = _threadState.value
        if (active.hostId != event.hostId || active.threadId != event.threadId) return
        if (active.connectionEpoch > 0L && event.connectionEpoch > 0L && active.connectionEpoch != event.connectionEpoch) {
            return
        }
        if (active.subscriptionId != null && event.subscriptionId != 0L && active.subscriptionId != event.subscriptionId) {
            return
        }

        val payload = event.eventJson
        when (payload.optString("update_type")) {
            "transcript_item_appended", "transcript_item_upserted" -> {
                val itemObj = payload.optJSONObject("item") ?: return
                val parsed = ModelParsers.parseSequencedTranscriptItem(itemObj)
                transcriptBySeq[parsed.itemSeq] = parsed
                publishTranscript()
            }
            "stream_text_delta" -> {
                val itemId = payload.optString("item_id")
                val delta = payload.optString("delta")
                if (itemId.isNotEmpty() && delta.isNotEmpty()) {
                    val key = transcriptBySeq.entries.lastOrNull {
                        val itItem = it.value.item
                        itItem is TranscriptItem.AssistantMessage && itItem.id == itemId
                    }?.key
                    if (key != null) {
                        val existing = transcriptBySeq[key]!!
                        val msg = existing.item as TranscriptItem.AssistantMessage
                        transcriptBySeq[key] = existing.copy(
                            item = msg.copy(content = msg.content + delta, isStreaming = true)
                        )
                        publishTranscript()
                    }
                }
            }
            "reasoning_delta" -> {
                val itemId = payload.optString("item_id")
                val delta = payload.optString("delta")
                val isSummary = payload.optBoolean("is_summary", false)
                updateToolItem(itemId) { record ->
                    if (isSummary) {
                        record.copy(summary = record.summary + delta)
                    } else if (record.payload is ToolPayload.Text) {
                        record.copy(payload = ToolPayload.Text(record.payload.detail + delta))
                    } else {
                        record
                    }
                }
            }
            "tool_output_delta" -> {
                val itemId = payload.optString("item_id")
                val delta = payload.optString("delta")
                updateToolItem(itemId) { record ->
                    when (val p = record.payload) {
                        is ToolPayload.Command -> record.copy(payload = p.copy(output = p.output + delta))
                        is ToolPayload.Text -> record.copy(payload = p.copy(detail = p.detail + delta))
                        is ToolPayload.ReadResult -> record.copy(payload = p.copy(preview = p.preview + delta))
                        is ToolPayload.Diff -> record
                    }
                }
            }
            "thread_state_updated" -> {
                val nextState = ModelParsers.parseThreadRunState(payload.opt("state"))
                _threadState.update { st ->
                    st.copy(summary = st.summary?.copy(state = nextState))
                }
            }
            "thread_title_updated" -> {
                val title = payload.optString("title")
                if (title.isNotBlank()) {
                    _threadState.update { st ->
                        val updatedStack = st.detailStack.map { ref ->
                            if (ref.hostId == active.hostId && ref.threadId == active.threadId) {
                                ref.copy(title = title)
                            } else ref
                        }
                        st.copy(
                            summary = st.summary?.copy(title = title),
                            detailStack = updatedStack,
                        )
                    }
                }
            }
            "interaction_requested" -> {
                payload.optJSONObject("item")?.let { itemObj ->
                    val parsed = ModelParsers.parseSequencedTranscriptItem(itemObj)
                    transcriptBySeq[parsed.itemSeq] = parsed
                }
                val nextState = ModelParsers.parseThreadRunState(payload.opt("state"))
                val pendingArr = payload.optJSONArray("pending_interactions")
                val pending = if (pendingArr != null) {
                    List(pendingArr.length()) { ModelParsers.parsePendingInteractionRef(pendingArr.getJSONObject(it)) }
                } else {
                    _threadState.value.pendingInteractions
                }
                _threadState.update { st ->
                    st.copy(
                        summary = st.summary?.copy(state = nextState, pendingInteractionCount = pending.size),
                        items = transcriptBySeq.values.toList(),
                        pendingInteractions = pending,
                    )
                }
            }
            "interaction_resolved" -> {
                val interactionId = payload.optString("interaction_id")
                val label = ModelParsers.parseResolutionLabelFromEvent(payload.opt("resolution")) ?: "已处理"
                val nextState = ModelParsers.parseThreadRunState(payload.opt("state"))
                val pendingArr = payload.optJSONArray("pending_interactions")
                val pending = if (pendingArr != null) {
                    List(pendingArr.length()) { ModelParsers.parsePendingInteractionRef(pendingArr.getJSONObject(it)) }
                } else {
                    _threadState.value.pendingInteractions.filterNot { it.id == interactionId }
                }
                val key = transcriptBySeq.entries.lastOrNull {
                    val item = it.value.item
                    item is TranscriptItem.Interaction && item.card.id == interactionId
                }?.key
                if (key != null) {
                    val existing = transcriptBySeq[key]!!
                    val inter = existing.item as TranscriptItem.Interaction
                    transcriptBySeq[key] = existing.copy(
                        item = inter.copy(card = inter.card.copy(resolutionLabel = label))
                    )
                }
                _threadState.update { st ->
                    st.copy(
                        summary = st.summary?.copy(state = nextState, pendingInteractionCount = pending.size),
                        items = transcriptBySeq.values.toList(),
                        pendingInteractions = pending,
                    )
                }
            }
            "thread_view_lagged" -> {
                val afterSeq = transcriptBySeq.lastKeyOrNull()
                val gen = openGenerationCounter.get()
                viewModelScope.launch {
                    runCatching {
                        PeerClient.loadTranscriptSnapshot(
                            hostId = active.hostId,
                            threadId = active.threadId,
                            sharedWorkspaceId = active.sharedWorkspaceId,
                            afterSeq = afterSeq,
                            limit = 80,
                            ackSubscriptionId = active.subscriptionId,
                            connectionEpoch = active.connectionEpoch.takeIf { it > 0L },
                        )
                    }.onSuccess { page ->
                        if (openGenerationCounter.get() != gen) return@onSuccess
                        page.items.forEach { transcriptBySeq[it.itemSeq] = it }
                        publishTranscript()
                    }.onFailure {
                        if (openGenerationCounter.get() == gen) {
                            resubscribeActiveThread(
                                hostId = active.hostId,
                                threadId = active.threadId,
                                sharedWorkspaceId = active.sharedWorkspaceId,
                                afterSeq = null,
                            )
                        }
                    }
                }
            }
        }
    }

    private fun updateToolItem(
        itemId: String,
        transform: (com.schrodingerbox.mobile.data.ToolCallRecord) -> com.schrodingerbox.mobile.data.ToolCallRecord,
    ) {
        if (itemId.isEmpty()) return
        val key = transcriptBySeq.entries.lastOrNull {
            val item = it.value.item
            item is TranscriptItem.ToolCall && item.record.id == itemId
        }?.key ?: return
        val existing = transcriptBySeq[key] ?: return
        val tool = existing.item as TranscriptItem.ToolCall
        transcriptBySeq[key] = existing.copy(item = TranscriptItem.ToolCall(transform(tool.record)))
        publishTranscript()
    }

    private fun publishTranscript() {
        _threadState.update { it.copy(items = transcriptBySeq.values.toList()) }
    }

    // -----------------------------------------------------------------------
    // Navigation, Ancestry Stack & Deep Link
    // -----------------------------------------------------------------------

    fun openPairing() {
        _pairingState.value = PairingUiState()
        _route.value = SbRoute.Pairing
    }

    fun navigateHome() {
        closeFileViewer()
        closeSubSessionsSheet()
        unsubscribeActiveIfAny()
        openGenerationCounter.incrementAndGet()
        _route.value = SbRoute.Home
        refreshHome()
    }

    fun navigateBackInDetail() {
        if (_fileViewerState.value.isOpen) {
            closeFileViewer()
            return
        }
        if (_subSessionsState.value.isOpen) {
            closeSubSessionsSheet()
            return
        }
        val stack = _threadState.value.detailStack
        if (stack.size > 1) {
            val parentStack = stack.dropLast(1)
            val parent = parentStack.last()
            openThreadInternal(
                hostId = parent.hostId,
                threadId = parent.threadId,
                sharedWorkspaceId = parent.sharedWorkspaceId,
                knownStack = parentStack,
                knownTitle = parent.title,
            )
        } else {
            navigateHome()
        }
    }

    fun popToRootThread() {
        val stack = _threadState.value.detailStack
        val root = stack.firstOrNull()
        if (root == null || stack.size <= 1) {
            navigateHome()
            return
        }
        openThreadInternal(
            hostId = root.hostId,
            threadId = root.threadId,
            sharedWorkspaceId = root.sharedWorkspaceId,
            knownStack = listOf(root),
            knownTitle = root.title,
        )
    }

    fun navigateToAncestor(index: Int) {
        val stack = _threadState.value.detailStack
        if (index !in stack.indices) return
        if (index == stack.lastIndex) return
        val trimmed = stack.subList(0, index + 1)
        val target = trimmed.last()
        openThreadInternal(
            hostId = target.hostId,
            threadId = target.threadId,
            sharedWorkspaceId = target.sharedWorkspaceId,
            knownStack = trimmed,
            knownTitle = target.title,
        )
    }

    fun openDeepLink(hostId: String, threadId: String) {
        val cleanHost = hostId.trim()
        val cleanThread = threadId.trim()
        if (cleanHost.isEmpty() || cleanThread.isEmpty()) return
        // Security invariant: only navigate to an already paired host; never auto-pair from external URI.
        if (hostStore.findHost(cleanHost) == null) {
            showToast("未找到已配对主机，无法打开该会话链接", SbToastKind.Warning)
            return
        }
        hostStore.selectHost(cleanHost)
        SbRelayForegroundService.startOrSync(app)
        SbNotificationHelper.cancelThreadActionNotifications(app, cleanHost, cleanThread)
        openThreadInternal(
            hostId = cleanHost,
            threadId = cleanThread,
            sharedWorkspaceId = null,
            knownStack = null,
            knownTitle = null,
        )
    }

    // -----------------------------------------------------------------------
    // Pairing
    // -----------------------------------------------------------------------

    fun updatePairingCode(code: String) {
        _pairingState.update { it.copy(codeInput = code, errorMessage = null) }
    }

    fun previewInvite(rawCode: String = _pairingState.value.codeInput) {
        val code = rawCode.trim()
        if (code.isEmpty()) {
            _pairingState.update { it.copy(errorMessage = "请输入或扫描配对码") }
            return
        }
        _pairingState.update {
            it.copy(codeInput = code, isPreviewLoading = true, errorMessage = null, preview = null)
        }
        viewModelScope.launch {
            runCatching {
                PeerClient.ensureInitialized(app)
                PeerClient.previewInvite(code)
            }.onSuccess { preview ->
                _pairingState.update { it.copy(isPreviewLoading = false, preview = preview) }
            }.onFailure { err ->
                _pairingState.update {
                    it.copy(isPreviewLoading = false, errorMessage = err.message ?: "解析配对码失败")
                }
            }
        }
    }

    fun confirmEnrollInvite() {
        val code = _pairingState.value.codeInput.trim()
        if (code.isEmpty()) return
        _pairingState.update { it.copy(isEnrolling = true, errorMessage = null) }
        viewModelScope.launch {
            runCatching {
                PeerClient.ensureInitialized(app)
                val host = PeerClient.enrollInvite(code)
                hostStore.saveHost(host, select = true)
                PeerClient.connectHost(host)
                SbRelayForegroundService.startOrSync(app)
                host
            }.onSuccess {
                _pairingState.value = PairingUiState()
                _route.value = SbRoute.Home
                refreshHome()
            }.onFailure { err ->
                _pairingState.update {
                    it.copy(isEnrolling = false, errorMessage = err.message ?: "配对握手失败")
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Hosts & Home (v2 Denoised Thread Index + Legacy Fallback)
    // -----------------------------------------------------------------------

    fun selectHost(hostId: String) {
        unsubscribeIndexIfAny()
        hostStore.selectHost(hostId)
        _homeState.update {
            it.copy(
                selectedWorkspaceId = null,
                selectedHarness = null,
                boardMode = HomeBoardMode.MAIN,
                workspaces = emptyList(),
                indexRows = emptyList(),
                attentionRows = emptyList(),
                attentionThreadCount = 0,
                unclassifiedCount = 0,
                automationCount = 0,
                nextCursor = null,
                hasMore = false,
                capabilities = null,
                isLegacyHost = false,
                errorMessage = null,
            )
        }
        _searchState.value = SearchUiState()
        refreshHome()
    }

    fun showToast(text: String, kind: SbToastKind = SbToastKind.Information) {
        _toast.value = SbToast(text = text, kind = kind)
    }

    fun dismissToast(id: Long) {
        if (_toast.value?.id == id) _toast.value = null
    }

    fun rememberSearch(term: String) {
        val clean = term.trim()
        if (clean.isEmpty()) return
        val next = (listOf(clean) + _searchHistory.value.filterNot { it == clean }).take(12)
        _searchHistory.value = next
        uiPrefs.edit().putString("search_history", next.joinToString("\n")).apply()
    }

    fun clearSearchHistory() {
        _searchHistory.value = emptyList()
        uiPrefs.edit().remove("search_history").apply()
    }

    fun reconnectHost(hostId: String) {
        val host = hostStore.findHost(hostId) ?: return
        viewModelScope.launch {
            runCatching {
                PeerClient.ensureInitialized(app)
                PeerClient.connectHost(host)
                SbRelayForegroundService.startOrSync(app)
            }.onSuccess {
                showToast("已重新连接 ${host.displayName}", SbToastKind.Success)
                if (selectedHostId.value == hostId) refreshHome()
            }.onFailure { err ->
                showToast(err.message ?: "重连失败", SbToastKind.Error)
            }
        }
    }

    fun stopThreadById(hostId: String, threadId: String, sharedWorkspaceId: String?) {
        viewModelScope.launch {
            runCatching {
                PeerClient.stopThread(
                    hostId = hostId,
                    threadId = threadId,
                    sharedWorkspaceId = sharedWorkspaceId,
                )
            }.onSuccess {
                showToast("已发送停止指令", SbToastKind.Information)
                refreshThreadsOnly()
            }.onFailure { err ->
                showToast(err.message ?: "停止失败", SbToastKind.Error)
            }
        }
    }

    fun removeHost(hostId: String) {
        viewModelScope.launch {
            if (activeIndexSub?.hostId == hostId) {
                unsubscribeIndexIfAny()
            }
            RemoteFileTransfer.clearHostCache(hostId)
            runCatching { PeerClient.disconnectHost(hostId) }
            hostStore.removeHost(hostId)
            if (hostStore.currentHosts().isEmpty()) {
                SbRelayForegroundService.stop(app)
                _route.value = SbRoute.Pairing
            } else {
                SbRelayForegroundService.startOrSync(app)
                refreshHome()
            }
        }
    }

    fun selectWorkspace(workspaceId: String?) {
        _homeState.update { it.copy(selectedWorkspaceId = workspaceId, nextCursor = null, hasMore = false) }
        refreshThreadsOnly()
    }

    fun selectHarnessFilter(harness: String?) {
        _homeState.update { it.copy(selectedHarness = harness, nextCursor = null, hasMore = false) }
        refreshThreadsOnly()
    }

    fun selectHomeBoardMode(mode: HomeBoardMode) {
        if (_homeState.value.boardMode == mode) return
        _homeState.update { it.copy(boardMode = mode, nextCursor = null, hasMore = false) }
        refreshThreadsOnly()
    }

    fun resetHomeFilters() {
        _homeState.update {
            it.copy(
                selectedWorkspaceId = null,
                selectedHarness = null,
                boardMode = HomeBoardMode.MAIN,
                nextCursor = null,
                hasMore = false,
            )
        }
        refreshThreadsOnly()
    }

    fun refreshHome() {
        val hostId = selectedHostId.value ?: return
        val host = hostStore.findHost(hostId)
        val gen = homeRefreshCounter.incrementAndGet()
        _homeState.update { it.copy(isRefreshing = true, errorMessage = null) }

        viewModelScope.launch {
            runCatching {
                PeerClient.ensureInitialized(app)
                val status = runCatching { PeerClient.hostConnectionStatus(hostId) }.getOrNull()
                if (status?.connected != true && host != null) {
                    PeerClient.connectHost(host)
                }
                val workspaces = PeerClient.listSharedWorkspaces(hostId)
                val selectedWs = _homeState.value.selectedWorkspaceId
                    ?.takeIf { id -> workspaces.any { it.sharedWorkspaceId == id } }
                val caps = runCatching { PeerClient.getCapabilities(hostId, selectedWs) }.getOrNull()
                ensureThreadIndexSubscription(hostId, caps)
                val pageData = fetchHomePage(
                    hostId = hostId,
                    caps = caps,
                    workspaceId = selectedWs,
                    harness = _homeState.value.selectedHarness,
                    mode = _homeState.value.boardMode,
                    cursor = null,
                )
                Triple(workspaces, caps, pageData)
            }.onSuccess { (workspaces, caps, pageData) ->
                if (homeRefreshCounter.get() != gen) return@onSuccess
                _homeState.update {
                    it.copy(
                        workspaces = workspaces,
                        capabilities = caps,
                        indexRows = pageData.rows,
                        attentionRows = pageData.attentionRows,
                        attentionThreadCount = pageData.attentionCount,
                        unclassifiedCount = pageData.unclassifiedCount,
                        automationCount = pageData.automationCount,
                        nextCursor = pageData.nextCursor,
                        hasMore = pageData.hasMore,
                        isLegacyHost = pageData.isLegacy,
                        isRefreshing = false,
                        errorMessage = null,
                    )
                }
            }.onFailure { err ->
                if (homeRefreshCounter.get() != gen) return@onFailure
                _homeState.update {
                    it.copy(isRefreshing = false, errorMessage = err.message ?: "刷新失败")
                }
            }
        }
    }

    fun refreshThreadsOnly() {
        val hostId = selectedHostId.value ?: return
        val snapshot = _homeState.value
        val gen = homeRefreshCounter.incrementAndGet()
        _homeState.update { it.copy(isRefreshing = true, errorMessage = null) }

        viewModelScope.launch {
            runCatching {
                fetchHomePage(
                    hostId = hostId,
                    caps = snapshot.capabilities,
                    workspaceId = snapshot.selectedWorkspaceId,
                    harness = snapshot.selectedHarness,
                    mode = snapshot.boardMode,
                    cursor = null,
                )
            }.onSuccess { pageData ->
                if (homeRefreshCounter.get() != gen) return@onSuccess
                _homeState.update {
                    it.copy(
                        indexRows = pageData.rows,
                        attentionRows = pageData.attentionRows,
                        attentionThreadCount = pageData.attentionCount,
                        unclassifiedCount = pageData.unclassifiedCount,
                        automationCount = pageData.automationCount,
                        nextCursor = pageData.nextCursor,
                        hasMore = pageData.hasMore,
                        isLegacyHost = pageData.isLegacy,
                        isRefreshing = false,
                        errorMessage = null,
                    )
                }
            }.onFailure { err ->
                if (homeRefreshCounter.get() != gen) return@onFailure
                _homeState.update { it.copy(isRefreshing = false, errorMessage = err.message) }
            }
        }
    }

    fun loadMoreHomeThreads() {
        val hostId = selectedHostId.value ?: return
        val snapshot = _homeState.value
        val cursor = snapshot.nextCursor ?: return
        if (!snapshot.hasMore || snapshot.isLoadingMore || snapshot.isRefreshing) return
        _homeState.update { it.copy(isLoadingMore = true) }

        viewModelScope.launch {
            runCatching {
                fetchHomePage(
                    hostId = hostId,
                    caps = snapshot.capabilities,
                    workspaceId = snapshot.selectedWorkspaceId,
                    harness = snapshot.selectedHarness,
                    mode = snapshot.boardMode,
                    cursor = cursor,
                )
            }.onSuccess { pageData ->
                _homeState.update { st ->
                    val existingKeys = st.indexRows.map { it.key }.toSet()
                    val merged = st.indexRows + pageData.rows.filterNot { it.key in existingKeys }
                    st.copy(
                        indexRows = merged,
                        nextCursor = pageData.nextCursor,
                        hasMore = pageData.hasMore,
                        isLoadingMore = false,
                    )
                }
            }.onFailure { err ->
                _homeState.update { it.copy(isLoadingMore = false, errorMessage = err.message) }
            }
        }
    }

    private data class HomePageFetchResult(
        val rows: List<RemoteThreadIndexRow>,
        val attentionRows: List<RemoteThreadIndexRow>,
        val attentionCount: Int,
        val unclassifiedCount: Int,
        val automationCount: Int,
        val nextCursor: String?,
        val hasMore: Boolean,
        val isLegacy: Boolean,
    )

    private suspend fun fetchHomePage(
        hostId: String,
        caps: RemoteCapabilities?,
        workspaceId: String?,
        harness: String?,
        mode: HomeBoardMode,
        cursor: String?,
    ): HomePageFetchResult {
        val supportsIndex = caps?.supportsThreadIndex == true
        if (supportsIndex) {
            try {
                val (view, originGroup) = when (mode) {
                    HomeBoardMode.MAIN -> ThreadIndexView.MAIN to null
                    HomeBoardMode.ALL -> ThreadIndexView.ALL to null
                    HomeBoardMode.AUTOMATION -> ThreadIndexView.ALL to ThreadOriginGroup.AUTOMATION
                    HomeBoardMode.UNCLASSIFIED -> ThreadIndexView.ALL to ThreadOriginGroup.UNCLASSIFIED
                    HomeBoardMode.DELEGATED -> ThreadIndexView.ALL to ThreadOriginGroup.DELEGATED
                }
                val res = PeerClient.listThreadIndex(
                    hostId = hostId,
                    view = view,
                    sharedWorkspaceId = workspaceId,
                    originGroup = originGroup,
                    harness = harness,
                    cursor = cursor,
                    limit = 50,
                )
                // Always fetch independent attention list on first page so hidden sub-session
                // approvals/questions are immediately reachable and counted accurately!
                val attnRes = if (cursor == null) {
                    runCatching {
                        PeerClient.listThreadIndex(
                            hostId = hostId,
                            view = ThreadIndexView.ATTENTION,
                            sharedWorkspaceId = workspaceId,
                            limit = 50,
                        )
                    }.getOrNull()
                } else {
                    null
                }
                val attnRows = attnRes?.rows ?: _homeState.value.attentionRows
                val attnCount = res.attentionThreadCount ?: attnRows.size
                val unclassCount = res.unclassifiedCount ?: _homeState.value.unclassifiedCount
                val autoCount = res.automationCount ?: _homeState.value.automationCount
                return HomePageFetchResult(
                    rows = res.rows,
                    attentionRows = attnRows,
                    attentionCount = attnCount,
                    unclassifiedCount = unclassCount,
                    automationCount = autoCount,
                    nextCursor = res.nextCursor,
                    hasMore = res.hasMore,
                    isLegacy = false,
                )
            } catch (err: PeerBridgeException) {
                if (err.code != "unknown_method") throw err
                // Graceful fallback to legacy `list_threads` ONLY on `unknown_method`
            }
        }

        // Legacy host fallback: fetch `list_threads`, locally de-noise marked delegated children
        val legacy = PeerClient.listThreads(
            hostId = hostId,
            sharedWorkspaceId = workspaceId,
            cursor = cursor,
            limit = 50,
        )
        val allDistinct = legacy.threads.distinctBy { it.key }
        val childrenByParentId = allDistinct
            .filter { !it.parentThreadId.isNullOrBlank() }
            .groupBy { it.parentThreadId!! }

        val mappedAll = allDistinct.map { summary ->
            val knownKids = childrenByParentId[summary.threadId].orEmpty()
            val rollup = legacy.threadRollups[summary.threadId]
            RemoteThreadIndexRow(
                summary = summary,
                creationOrigin = rollup?.creationOrigin ?: "unknown",
                isDelegated = rollup?.isDelegated ?: summary.isMarkedDelegated,
                directChildCount = rollup?.directChildCount ?: knownKids.size.takeIf { it > 0 },
                childCount = rollup?.childCount ?: knownKids.size.takeIf { it > 0 },
                runningChildCount = rollup?.runningChildCount ?: knownKids.count { it.state.isRunning }.takeIf { knownKids.isNotEmpty() },
                attentionChildCount = rollup?.attentionChildCount ?: knownKids.count { it.selfNeedsAttention }.takeIf { knownKids.isNotEmpty() },
                automationRunCount = rollup?.automationRunCount ?: 0,
            )
        }
        val filteredRows = when (mode) {
            HomeBoardMode.MAIN -> mappedAll.filterNot { it.isDelegated }
            HomeBoardMode.DELEGATED -> mappedAll.filter { it.isDelegated }
            HomeBoardMode.ALL, HomeBoardMode.AUTOMATION, HomeBoardMode.UNCLASSIFIED -> mappedAll
        }.filter { row ->
            harness.isNullOrBlank() || row.summary.harness.equals(harness, ignoreCase = true)
        }
        val attnRows = mappedAll.filter { it.selfNeedsAttention }
        return HomePageFetchResult(
            rows = filteredRows,
            attentionRows = attnRows,
            attentionCount = attnRows.size,
            unclassifiedCount = 0,
            automationCount = 0,
            nextCursor = legacy.nextCursor,
            hasMore = legacy.hasMore,
            isLegacy = true,
        )
    }

    // -----------------------------------------------------------------------
    // Isolated Search (view = ALL, never overwrites Home main list!)
    // -----------------------------------------------------------------------

    fun updateSearchQuery(query: String) {
        _searchState.update { it.copy(query = query) }
        scheduleSearch()
    }

    fun updateSearchFilters(harness: String? = _searchState.value.selectedHarness, workspaceId: String? = _searchState.value.selectedWorkspaceId) {
        _searchState.update { it.copy(selectedHarness = harness, selectedWorkspaceId = workspaceId) }
        scheduleSearch()
    }

    fun clearSearchFilters() {
        _searchState.update { SearchUiState() }
    }

    private fun scheduleSearch() {
        searchDebounceJob?.cancel()
        val st = _searchState.value
        val phrase = st.query.trim()
        if (phrase.isEmpty() && st.selectedHarness == null && st.selectedWorkspaceId == null) {
            _searchState.update { it.copy(results = emptyList(), isSearching = false, errorMessage = null) }
            return
        }
        searchDebounceJob = viewModelScope.launch {
            delay(300L)
            executeSearch()
        }
    }

    private suspend fun executeSearch() {
        val hostId = selectedHostId.value ?: return
        val st = _searchState.value
        val phrase = st.query.trim()
        val gen = searchRefreshCounter.incrementAndGet()
        _searchState.update { it.copy(isSearching = true, errorMessage = null) }

        val caps = _homeState.value.capabilities
        runCatching {
            if (caps?.supportsThreadIndex == true) {
                PeerClient.listThreadIndex(
                    hostId = hostId,
                    view = ThreadIndexView.ALL,
                    sharedWorkspaceId = st.selectedWorkspaceId,
                    search = phrase.takeIf { it.isNotEmpty() },
                    harness = st.selectedHarness,
                    limit = 50,
                ).rows
            } else {
                val legacy = PeerClient.listThreads(
                    hostId = hostId,
                    sharedWorkspaceId = st.selectedWorkspaceId,
                    search = phrase.takeIf { it.isNotEmpty() },
                    limit = 50,
                )
                legacy.threads
                    .filter { st.selectedHarness == null || it.harness.equals(st.selectedHarness, ignoreCase = true) }
                    .map { RemoteThreadIndexRow(summary = it, isDelegated = it.isMarkedDelegated) }
            }
        }.onSuccess { rows ->
            if (searchRefreshCounter.get() != gen) return@onSuccess
            _searchState.update { it.copy(results = rows, isSearching = false, errorMessage = null) }
        }.onFailure { err ->
            if (searchRefreshCounter.get() != gen) return@onFailure
            _searchState.update { it.copy(isSearching = false, errorMessage = err.message ?: "搜索失败") }
        }
    }

    fun createThread(
        sharedWorkspaceId: String,
        harness: String,
        modelId: String?,
        thinkingLevel: String?,
        firstPrompt: String,
    ) {
        val hostId = selectedHostId.value ?: return
        if (firstPrompt.isBlank()) return
        val caps = _homeState.value.capabilities
        val creationIntent = if (caps?.supportsCreationIntent == true) "interactive" else null
        _homeState.update { it.copy(isCreatingThread = true, errorMessage = null) }
        viewModelScope.launch {
            runCatching {
                PeerClient.createThread(
                    hostId = hostId,
                    sharedWorkspaceId = sharedWorkspaceId,
                    harness = harness,
                    firstPrompt = firstPrompt.trim(),
                    modelId = modelId,
                    thinkingLevel = thinkingLevel,
                    creationIntent = creationIntent,
                )
            }.onSuccess { created ->
                _homeState.update { it.copy(isCreatingThread = false) }
                openThread(
                    hostId = created.hostId,
                    threadId = created.threadId,
                    sharedWorkspaceId = created.sharedWorkspaceId,
                )
            }.onFailure { err ->
                _homeState.update {
                    it.copy(isCreatingThread = false, errorMessage = err.message ?: "新建会话失败")
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Thread Detail, Ancestry Path & Sub-sessions Panel
    // -----------------------------------------------------------------------

    fun openThread(hostId: String, threadId: String, sharedWorkspaceId: String?, initialTitle: String? = null) {
        openThreadInternal(
            hostId = hostId,
            threadId = threadId,
            sharedWorkspaceId = sharedWorkspaceId,
            knownStack = null,
            knownTitle = initialTitle,
        )
    }

    fun openChildFromSubSessionsSheet(row: RemoteThreadIndexRow, pathToRow: List<ThreadRef>) {
        closeSubSessionsSheet()
        openThreadInternal(
            hostId = row.summary.hostId,
            threadId = row.summary.threadId,
            sharedWorkspaceId = row.summary.sharedWorkspaceId,
            knownStack = pathToRow,
            knownTitle = row.summary.title,
        )
    }

    private fun openThreadInternal(
        hostId: String,
        threadId: String,
        sharedWorkspaceId: String?,
        knownStack: List<ThreadRef>?,
        knownTitle: String?,
    ) {
        closeFileViewer()
        unsubscribeActiveIfAny()
        transcriptBySeq.clear()
        val gen = openGenerationCounter.incrementAndGet()

        val initialStack = knownStack?.takeIf { it.isNotEmpty() }
            ?: listOf(ThreadRef(hostId, threadId, sharedWorkspaceId, knownTitle))

        // Seed rollup immediately if this root is already known in Home state
        val seedRootId = initialStack.first().threadId
        val seededRollup = _homeState.value.indexRows.firstOrNull {
            it.summary.hostId == hostId && it.summary.threadId == seedRootId
        }

        _route.value = SbRoute.ThreadDetail(hostId, threadId, sharedWorkspaceId)
        _threadState.value = ThreadDetailUiState(
            hostId = hostId,
            threadId = threadId,
            sharedWorkspaceId = sharedWorkspaceId,
            detailStack = initialStack,
            pathComplete = true,
            isLoadingPath = true,
            rootRollup = seededRollup,
            isLoading = true,
        )
        _filesState.value = FilesDrawerState()
        SbNotificationHelper.cancelThreadActionNotifications(app, hostId, threadId)

        viewModelScope.launch {
            runCatching {
                PeerClient.ensureInitialized(app)
                val host = hostStore.findHost(hostId)
                val status = runCatching { PeerClient.hostConnectionStatus(hostId) }.getOrNull()
                if (status?.connected != true && host != null) {
                    PeerClient.connectHost(host)
                }
                val sub = PeerClient.subscribeThread(
                    hostId = hostId,
                    threadId = threadId,
                    sharedWorkspaceId = sharedWorkspaceId,
                    tailLimit = 60,
                )
                val caps = runCatching {
                    PeerClient.getCapabilities(hostId, sub.thread.sharedWorkspaceId)
                }.getOrNull()
                Pair(sub, caps)
            }.onSuccess { (sub, caps) ->
                if (openGenerationCounter.get() != gen) {
                    // Stale open completed after user navigated elsewhere — cleanly unsubscribe!
                    runCatching {
                        PeerClient.unsubscribeThread(
                            hostId = hostId,
                            subscriptionId = sub.subscriptionId,
                            connectionEpoch = sub.connectionEpoch.takeIf { it > 0L },
                        )
                    }
                    return@onSuccess
                }
                transcriptBySeq.clear()
                sub.snapshot.items.forEach { transcriptBySeq[it.itemSeq] = it }
                _threadState.update { st ->
                    val updatedStack = st.detailStack.map { ref ->
                        if (ref.hostId == hostId && ref.threadId == threadId) {
                            ref.copy(
                                sharedWorkspaceId = sub.thread.sharedWorkspaceId,
                                title = sub.thread.title,
                            )
                        } else ref
                    }
                    st.copy(
                        sharedWorkspaceId = sub.thread.sharedWorkspaceId,
                        subscriptionId = sub.subscriptionId,
                        connectionEpoch = sub.connectionEpoch,
                        summary = sub.thread,
                        detailStack = updatedStack,
                        items = transcriptBySeq.values.toList(),
                        pendingInteractions = sub.pendingInteractions,
                        hasMoreHistory = sub.snapshot.hasMore,
                        isLoading = false,
                        errorMessage = null,
                        capabilities = caps,
                    )
                }

                // Concurrently load authoritative ancestry path (`get_thread_path`) if v2 supported
                if (caps?.supportsThreadIndex == true) {
                    launch { loadThreadPath(hostId, threadId, sub.thread.sharedWorkspaceId, gen) }
                    launch { ensureThreadIndexSubscription(hostId, caps) }
                } else {
                    _threadState.update { it.copy(isLoadingPath = false) }
                }
            }.onFailure { err ->
                if (openGenerationCounter.get() != gen) return@onFailure
                _threadState.update {
                    it.copy(isLoading = false, isLoadingPath = false, errorMessage = err.message ?: "加载会话失败")
                }
            }
        }
    }

    private suspend fun loadThreadPath(
        hostId: String,
        threadId: String,
        sharedWorkspaceId: String?,
        expectedGen: Long,
    ) {
        val pathRes = runCatching {
            PeerClient.getThreadPath(
                hostId = hostId,
                threadId = threadId,
                sharedWorkspaceId = sharedWorkspaceId,
            )
        }
        if (openGenerationCounter.get() != expectedGen) return
        pathRes.onSuccess { res ->
            val nodes = res.nodes.map { n ->
                ThreadRef(
                    hostId = res.hostId.ifBlank { hostId },
                    threadId = n.threadId,
                    sharedWorkspaceId = n.sharedWorkspaceId,
                    title = n.title,
                )
            }
            if (nodes.isNotEmpty()) {
                _threadState.update { st ->
                    st.copy(
                        detailStack = nodes,
                        pathComplete = res.complete,
                        isLoadingPath = false,
                    )
                }
                val rootId = nodes.first().threadId
                refreshDetailRootRollup(hostId, rootId)
            } else {
                _threadState.update { it.copy(pathComplete = res.complete, isLoadingPath = false) }
            }
        }.onFailure {
            _threadState.update { it.copy(isLoadingPath = false) }
        }
    }

    private suspend fun refreshDetailRootRollup(hostId: String, rootThreadId: String) {
        val cached = _homeState.value.indexRows.firstOrNull {
            it.summary.hostId == hostId && it.summary.threadId == rootThreadId
        }
        if (cached != null) {
            _threadState.update { it.copy(rootRollup = cached) }
        }
        val caps = _threadState.value.capabilities ?: _homeState.value.capabilities
        if (caps?.supportsThreadIndex != true) return
        runCatching {
            PeerClient.listThreadIndex(
                hostId = hostId,
                view = ThreadIndexView.CHILDREN,
                parentThreadId = rootThreadId,
                limit = 50,
            )
        }.onSuccess { childrenRes ->
            val currentDetail = _threadState.value
            val currentRootId = currentDetail.detailStack.firstOrNull()?.threadId ?: currentDetail.threadId
            if (currentDetail.hostId == hostId && currentRootId == rootThreadId) {
                val directCount = childrenRes.rows.size
                val totalKids = childrenRes.rows.sumOf { 1 + (it.childCount ?: 0) }
                val runningKids = childrenRes.rows.sumOf {
                    (if (it.summary.state.isRunning) 1 else 0) + (it.runningChildCount ?: 0)
                }
                val attentionKids = childrenRes.rows.sumOf {
                    (if (it.selfNeedsAttention) 1 else 0) + (it.attentionChildCount ?: 0)
                }
                val rootSummary = currentDetail.rootRollup?.summary
                    ?: currentDetail.summary
                    ?: return@onSuccess
                _threadState.update { st ->
                    st.copy(
                        rootRollup = (st.rootRollup ?: RemoteThreadIndexRow(summary = rootSummary)).copy(
                            directChildCount = directCount,
                            childCount = totalKids,
                            runningChildCount = runningKids,
                            attentionChildCount = attentionKids,
                        )
                    )
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Sub-sessions Secondary BottomSheet
    // -----------------------------------------------------------------------

    fun openSubSessionsSheet() {
        val detail = _threadState.value
        val rootRef = detail.detailStack.firstOrNull()
            ?: ThreadRef(detail.hostId, detail.threadId, detail.sharedWorkspaceId, detail.summary?.title)
        val rootTitle = rootRef.title?.takeIf { it.isNotBlank() }
            ?: detail.rootRollup?.summary?.title
            ?: detail.summary?.title
            ?: "主会话"

        _subSessionsState.value = SubSessionsState(
            isOpen = true,
            rootHostId = rootRef.hostId,
            rootThreadId = rootRef.threadId,
            rootTitle = rootTitle,
            rootWorkspaceId = rootRef.sharedWorkspaceId ?: detail.sharedWorkspaceId,
            filterMode = SubSessionFilterMode.ALL,
            expandedParents = setOf(rootRef.threadId),
        )
        loadChildrenForParent(parentThreadId = rootRef.threadId, cursor = null)
    }

    fun closeSubSessionsSheet() {
        _subSessionsState.update { it.copy(isOpen = false) }
    }

    fun setSubSessionFilterMode(mode: SubSessionFilterMode) {
        val current = _subSessionsState.value
        if (current.filterMode == mode) return
        _subSessionsState.update {
            it.copy(
                filterMode = mode,
                childrenByParent = emptyMap(),
                expandedParents = setOf(it.rootThreadId),
            )
        }
        if (mode == SubSessionFilterMode.AUTOMATION) {
            loadAutomationSessionsForSheet()
        } else {
            loadChildrenForParent(parentThreadId = current.rootThreadId, cursor = null)
        }
    }

    fun toggleSubSessionParentExpanded(parentThreadId: String) {
        val current = _subSessionsState.value
        val expanded = parentThreadId in current.expandedParents
        if (expanded) {
            _subSessionsState.update { it.copy(expandedParents = it.expandedParents - parentThreadId) }
        } else {
            _subSessionsState.update { it.copy(expandedParents = it.expandedParents + parentThreadId) }
            if (current.childrenByParent[parentThreadId] == null) {
                loadChildrenForParent(parentThreadId = parentThreadId, cursor = null)
            }
        }
    }

    fun loadMoreSubSessionChildren(parentThreadId: String) {
        val page = _subSessionsState.value.childrenByParent[parentThreadId] ?: return
        val cursor = page.nextCursor ?: return
        if (!page.hasMore || page.isLoading) return
        loadChildrenForParent(parentThreadId = parentThreadId, cursor = cursor)
    }

    fun refreshOpenSubSessions() {
        val st = _subSessionsState.value
        if (!st.isOpen) return
        if (st.filterMode == SubSessionFilterMode.AUTOMATION) {
            loadAutomationSessionsForSheet()
        } else {
            st.expandedParents.forEach { parentId ->
                loadChildrenForParent(parentThreadId = parentId, cursor = null)
            }
        }
    }

    private fun loadChildrenForParent(parentThreadId: String, cursor: String?) {
        val st = _subSessionsState.value
        val hostId = st.rootHostId.ifBlank { _threadState.value.hostId }
        if (hostId.isBlank()) return
        val statusFilter = if (st.filterMode == SubSessionFilterMode.ATTENTION) ThreadStatusFilter.ATTENTION else null
        val prevPage = st.childrenByParent[parentThreadId] ?: SubSessionChildrenPage()

        _subSessionsState.update { cur ->
            cur.copy(
                childrenByParent = cur.childrenByParent + (
                    parentThreadId to prevPage.copy(isLoading = true, errorMessage = null)
                )
            )
        }

        viewModelScope.launch {
            val caps = _threadState.value.capabilities ?: _homeState.value.capabilities
            runCatching {
                if (caps?.supportsThreadIndex == true) {
                    PeerClient.listThreadIndex(
                        hostId = hostId,
                        view = ThreadIndexView.CHILDREN,
                        parentThreadId = parentThreadId,
                        status = statusFilter,
                        cursor = cursor,
                        limit = 50,
                    )
                } else {
                    // Legacy fallback: scan list_threads and match parentThreadId locally
                    val legacy = PeerClient.listThreads(hostId = hostId, limit = 100)
                    val matching = legacy.threads
                        .filter { it.parentThreadId == parentThreadId }
                        .filter { statusFilter != ThreadStatusFilter.ATTENTION || it.selfNeedsAttention }
                        .map { RemoteThreadIndexRow(summary = it, isDelegated = true) }
                    com.schrodingerbox.mobile.data.ListThreadIndexResult(
                        hostId = hostId,
                        rows = matching,
                        nextCursor = null,
                        hasMore = false,
                        attentionThreadCount = null,
                        unclassifiedCount = null,
                        automationCount = null,
                    )
                }
            }.onSuccess { res ->
                _subSessionsState.update { cur ->
                    val existing = if (cursor != null) cur.childrenByParent[parentThreadId]?.rows.orEmpty() else emptyList()
                    val existingIds = existing.map { it.summary.threadId }.toSet()
                    val merged = existing + res.rows.filterNot { it.summary.threadId in existingIds }
                    cur.copy(
                        childrenByParent = cur.childrenByParent + (
                            parentThreadId to SubSessionChildrenPage(
                                rows = merged,
                                nextCursor = res.nextCursor,
                                hasMore = res.hasMore,
                                isLoading = false,
                                errorMessage = null,
                            )
                        )
                    )
                }
            }.onFailure { err ->
                _subSessionsState.update { cur ->
                    cur.copy(
                        childrenByParent = cur.childrenByParent + (
                            parentThreadId to prevPage.copy(
                                isLoading = false,
                                errorMessage = err.message ?: "加载子会话失败",
                            )
                        )
                    )
                }
            }
        }
    }

    private fun loadAutomationSessionsForSheet() {
        val st = _subSessionsState.value
        val hostId = st.rootHostId.ifBlank { _threadState.value.hostId }
        if (hostId.isBlank()) return
        _subSessionsState.update { it.copy(isLoadingAutomation = true, automationError = null) }

        viewModelScope.launch {
            runCatching {
                PeerClient.listThreadIndex(
                    hostId = hostId,
                    view = ThreadIndexView.ALL,
                    sharedWorkspaceId = st.rootWorkspaceId,
                    originGroup = ThreadOriginGroup.AUTOMATION,
                    limit = 50,
                ).rows
            }.onSuccess { rows ->
                _subSessionsState.update {
                    it.copy(automationRows = rows, isLoadingAutomation = false, automationError = null)
                }
            }.onFailure { err ->
                _subSessionsState.update {
                    it.copy(isLoadingAutomation = false, automationError = err.message ?: "加载定时会话失败")
                }
            }
        }
    }

    private fun resubscribeActiveThread(
        hostId: String,
        threadId: String,
        sharedWorkspaceId: String?,
        afterSeq: Long?,
    ) {
        val gen = openGenerationCounter.get()
        viewModelScope.launch {
            runCatching {
                PeerClient.subscribeThread(
                    hostId = hostId,
                    threadId = threadId,
                    sharedWorkspaceId = sharedWorkspaceId,
                    afterSeq = afterSeq,
                    tailLimit = 60,
                )
            }.onSuccess { sub ->
                if (openGenerationCounter.get() != gen || _threadState.value.threadId != threadId) return@onSuccess
                sub.snapshot.items.forEach { transcriptBySeq[it.itemSeq] = it }
                _threadState.update {
                    it.copy(
                        subscriptionId = sub.subscriptionId,
                        connectionEpoch = sub.connectionEpoch,
                        summary = sub.thread,
                        items = transcriptBySeq.values.toList(),
                        pendingInteractions = sub.pendingInteractions,
                        errorMessage = null,
                    )
                }
            }
        }
    }

    private fun unsubscribeActiveIfAny() {
        val current = _threadState.value
        val subId = current.subscriptionId ?: return
        val hostId = current.hostId
        val epoch = current.connectionEpoch.takeIf { it > 0L }
        _threadState.update { it.copy(subscriptionId = null) }
        viewModelScope.launch {
            runCatching { PeerClient.unsubscribeThread(hostId, subId, epoch) }
        }
    }

    fun loadOlderHistory() {
        val current = _threadState.value
        if (current.isLoadingOlder || !current.hasMoreHistory) return
        val earliest = transcriptBySeq.firstKeyOrNull() ?: return
        val gen = openGenerationCounter.get()
        _threadState.update { it.copy(isLoadingOlder = true) }
        viewModelScope.launch {
            runCatching {
                // Ordinary backward pagination MUST NOT pass ackSubscriptionId
                PeerClient.loadTranscriptSnapshot(
                    hostId = current.hostId,
                    threadId = current.threadId,
                    sharedWorkspaceId = current.sharedWorkspaceId,
                    beforeSeq = earliest,
                    limit = 40,
                )
            }.onSuccess { page ->
                if (openGenerationCounter.get() != gen) return@onSuccess
                page.items.forEach { transcriptBySeq[it.itemSeq] = it }
                _threadState.update {
                    it.copy(
                        items = transcriptBySeq.values.toList(),
                        hasMoreHistory = page.hasMore,
                        isLoadingOlder = false,
                    )
                }
            }.onFailure { err ->
                if (openGenerationCounter.get() != gen) return@onFailure
                _threadState.update { it.copy(isLoadingOlder = false, errorMessage = err.message) }
            }
        }
    }

    fun sendMessage(text: String) {
        val current = _threadState.value
        val trimmed = text.trim()
        if (trimmed.isEmpty() || current.isSending) return
        _threadState.update { it.copy(isSending = true, errorMessage = null) }
        viewModelScope.launch {
            runCatching {
                PeerClient.sendMessage(
                    hostId = current.hostId,
                    threadId = current.threadId,
                    message = trimmed,
                    sharedWorkspaceId = current.sharedWorkspaceId,
                )
            }.onSuccess {
                _threadState.update { it.copy(isSending = false) }
            }.onFailure { err ->
                _threadState.update {
                    it.copy(isSending = false, errorMessage = err.message ?: "发送失败")
                }
            }
        }
    }

    fun stopCurrentThread() {
        val current = _threadState.value
        viewModelScope.launch {
            runCatching {
                PeerClient.stopThread(
                    hostId = current.hostId,
                    threadId = current.threadId,
                    sharedWorkspaceId = current.sharedWorkspaceId,
                )
            }.onFailure { err ->
                _threadState.update { it.copy(errorMessage = err.message ?: "停止失败") }
            }
        }
    }

    fun updateThreadConfig(modelId: String?, thinkingLevel: String?) {
        val current = _threadState.value
        viewModelScope.launch {
            runCatching {
                PeerClient.updateThreadConfig(
                    hostId = current.hostId,
                    threadId = current.threadId,
                    sharedWorkspaceId = current.sharedWorkspaceId,
                    modelId = modelId,
                    thinkingLevel = thinkingLevel,
                )
            }.onSuccess { res ->
                _threadState.update { st ->
                    st.copy(
                        summary = st.summary?.copy(
                            modelId = res.modelId ?: st.summary.modelId,
                            thinkingLevel = res.thinkingLevel ?: st.summary.thinkingLevel,
                        )
                    )
                }
            }.onFailure { err ->
                _threadState.update { it.copy(errorMessage = err.message ?: "更新配置失败") }
            }
        }
    }

    fun resolveApproval(interactionId: String, approved: Boolean, forSession: Boolean = false) {
        val current = _threadState.value
        _threadState.update { it.copy(isResolvingInteractionId = interactionId, errorMessage = null) }
        val note = if (approved && forSession) "__workbench_approve_for_session__" else null
        viewModelScope.launch {
            runCatching {
                PeerClient.resolveApproval(
                    hostId = current.hostId,
                    threadId = current.threadId,
                    interactionId = interactionId,
                    approved = approved,
                    note = note,
                    sharedWorkspaceId = current.sharedWorkspaceId,
                )
            }.onSuccess { res ->
                applyInteractionResolutionLocal(
                    interactionId = interactionId,
                    label = when {
                        res.alreadyResolved -> "已在其他端处理"
                        approved && forSession -> "已批准（本会话生效）"
                        approved -> "已批准"
                        else -> "已拒绝"
                    },
                    nextState = res.state,
                    pending = res.pendingInteractions,
                )
                showToast(if (approved) "已批准操作" else "已拒绝操作", SbToastKind.Success)
            }.onFailure { err ->
                _threadState.update {
                    it.copy(isResolvingInteractionId = null, errorMessage = err.message ?: "审批提交失败")
                }
            }
        }
    }

    fun resolveSingleQuestion(
        interactionId: String,
        selectedOptions: List<String>,
        freeText: String?,
        cancel: Boolean = false,
    ) {
        val current = _threadState.value
        _threadState.update { it.copy(isResolvingInteractionId = interactionId, errorMessage = null) }
        viewModelScope.launch {
            runCatching {
                PeerClient.resolveQuestion(
                    hostId = current.hostId,
                    threadId = current.threadId,
                    interactionId = interactionId,
                    selectedOptions = selectedOptions,
                    freeText = freeText,
                    cancel = cancel,
                    sharedWorkspaceId = current.sharedWorkspaceId,
                )
            }.onSuccess { res ->
                applyInteractionResolutionLocal(
                    interactionId = interactionId,
                    label = when {
                        res.alreadyResolved -> "已在其他端处理"
                        cancel -> "已取消"
                        else -> "已提交回答"
                    },
                    nextState = res.state,
                    pending = res.pendingInteractions,
                )
                showToast(if (cancel) "已取消提问" else "已提交回答", SbToastKind.Success)
            }.onFailure { err ->
                _threadState.update {
                    it.copy(isResolvingInteractionId = null, errorMessage = err.message ?: "提交回答失败")
                }
            }
        }
    }

    fun resolveMultiQuestion(
        interactionId: String,
        answers: List<Triple<String, List<String>, String?>>,
        cancel: Boolean = false,
    ) {
        val current = _threadState.value
        _threadState.update { it.copy(isResolvingInteractionId = interactionId, errorMessage = null) }
        viewModelScope.launch {
            runCatching {
                PeerClient.resolveMultiQuestion(
                    hostId = current.hostId,
                    threadId = current.threadId,
                    interactionId = interactionId,
                    answers = answers,
                    cancel = cancel,
                    sharedWorkspaceId = current.sharedWorkspaceId,
                )
            }.onSuccess { res ->
                applyInteractionResolutionLocal(
                    interactionId = interactionId,
                    label = when {
                        res.alreadyResolved -> "已在其他端处理"
                        cancel -> "已取消"
                        else -> "已提交回答"
                    },
                    nextState = res.state,
                    pending = res.pendingInteractions,
                )
                showToast(if (cancel) "已跳过提问" else "已提交全部回答", SbToastKind.Success)
            }.onFailure { err ->
                _threadState.update {
                    it.copy(isResolvingInteractionId = null, errorMessage = err.message ?: "提交回答失败")
                }
            }
        }
    }

    private fun applyInteractionResolutionLocal(
        interactionId: String,
        label: String,
        nextState: ThreadRunState,
        pending: List<PendingInteractionRef>,
    ) {
        val key = transcriptBySeq.entries.lastOrNull {
            val item = it.value.item
            item is TranscriptItem.Interaction && item.card.id == interactionId
        }?.key
        if (key != null) {
            val existing = transcriptBySeq[key]!!
            val inter = existing.item as TranscriptItem.Interaction
            transcriptBySeq[key] = existing.copy(
                item = inter.copy(card = inter.card.copy(resolutionLabel = label))
            )
        }
        _threadState.update { st ->
            st.copy(
                summary = st.summary?.copy(state = nextState, pendingInteractionCount = pending.size),
                items = transcriptBySeq.values.toList(),
                pendingInteractions = pending,
                isResolvingInteractionId = null,
            )
        }
    }

    // -----------------------------------------------------------------------
    // Read-only Files, Changes Drawer & Native 4-Format File Viewer
    // -----------------------------------------------------------------------

    fun openFilesDrawer() {
        val caps = _threadState.value.capabilities
        if (caps?.canReadFiles != false) {
            loadFilesDir("")
        }
        if (caps?.canReadDiff != false) {
            loadThreadChanges()
        }
    }

    fun loadFilesDir(relPath: String) {
        val current = _threadState.value
        val wsId = current.sharedWorkspaceId ?: current.summary?.sharedWorkspaceId ?: return
        _filesState.update {
            it.copy(currentPath = relPath, isLoadingDir = true, errorMessage = null)
        }
        viewModelScope.launch {
            runCatching {
                PeerClient.listDir(
                    hostId = current.hostId,
                    sharedWorkspaceId = wsId,
                    relPath = relPath.takeIf { it.isNotBlank() },
                )
            }.onSuccess { res ->
                _filesState.update {
                    it.copy(
                        currentPath = res.relativePath,
                        entries = res.entries,
                        isLoadingDir = false,
                    )
                }
            }.onFailure { err ->
                _filesState.update {
                    it.copy(isLoadingDir = false, errorMessage = err.message ?: "读取目录失败")
                }
            }
        }
    }

    fun loadThreadChanges() {
        val current = _threadState.value
        _filesState.update { it.copy(isLoadingChanges = true) }
        viewModelScope.launch {
            runCatching {
                PeerClient.listChanges(
                    hostId = current.hostId,
                    threadId = current.threadId,
                    sharedWorkspaceId = current.sharedWorkspaceId,
                )
            }.onSuccess { res ->
                _filesState.update { it.copy(changes = res.changes, isLoadingChanges = false) }
            }.onFailure { err ->
                _filesState.update {
                    it.copy(isLoadingChanges = false, errorMessage = err.message ?: "读取变更失败")
                }
            }
        }
    }

    /**
     * Opens the unified native 4-format file viewer for a workspace-relative path.
     * Uses chunked `read_file_bytes` (192 KiB chunks, <= 16 MiB, SHA-256 verified) when the host
     * advertises `file_bytes_v1`, or surfaces a clear permission guidance card with optional
     * legacy text preview fallback.
     */
    fun openNativeFileViewer(relativePath: String, forceRefresh: Boolean = false) {
        val current = _threadState.value
        val wsId = current.sharedWorkspaceId ?: current.summary?.sharedWorkspaceId
        if (current.hostId.isBlank() || wsId.isNullOrBlank()) {
            showToast("当前会话缺少工作区信息，无法读取文件", SbToastKind.Warning)
            return
        }
        val cleanPath = relativePath.trim().replace('\\', '/').trimStart('/')
        if (cleanPath.isBlank() || cleanPath.contains("..")) {
            showToast("无效的相对文件路径", SbToastKind.Warning)
            return
        }

        fileTransferJob?.cancel()
        val caps = current.capabilities ?: _homeState.value.capabilities
        val hostSupportsFileBytes = caps?.supportsFileBytes == true

        _fileViewerState.value = FileViewerUiState(
            isOpen = true,
            hostId = current.hostId,
            sharedWorkspaceId = wsId,
            relativePath = cleanPath,
            isLoading = true,
            receivedBytes = 0L,
            totalBytes = 0L,
        )

        fileTransferJob = viewModelScope.launch {
            val effectiveCaps = if (forceRefresh || caps == null || !hostSupportsFileBytes) {
                runCatching { PeerClient.getCapabilities(current.hostId, wsId) }
                    .onSuccess { fresh ->
                        _threadState.update { st ->
                            if (st.hostId == current.hostId) st.copy(capabilities = fresh) else st
                        }
                        if (selectedHostId.value == current.hostId) {
                            _homeState.update { it.copy(capabilities = fresh) }
                        }
                    }
                    .getOrNull() ?: caps
            } else {
                caps
            }

            if (effectiveCaps != null && !effectiveCaps.supportsFileBytes && effectiveCaps.supportsThreadIndex) {
                _fileViewerState.update {
                    it.copy(
                        isLoading = false,
                        error = RemoteFileException(
                            kind = RemoteFileErrorKind.PERMISSION_DENIED_FILE_BYTES,
                            code = "permission_denied",
                            message = "桌面端尚未为当前设备开启文件原件读取权限。请在桌面端「设置 → 远程访问」中显式勾选「允许读取文件原件（最高 16 MiB）」，然后点击重试。",
                            canFallbackToTextPreview = effectiveCaps.canReadFiles && RemoteFileTransfer.looksLikeTextExtension(cleanPath),
                        ),
                    )
                }
                return@launch
            }

            try {
                val cached = RemoteFileTransfer.fetchOriginalToCache(
                    context = app,
                    hostId = current.hostId,
                    sharedWorkspaceId = wsId,
                    relativePath = cleanPath,
                    forceRefresh = forceRefresh,
                    onProgress = { received, total ->
                        _fileViewerState.update { st ->
                            if (st.isOpen && st.relativePath == cleanPath) {
                                st.copy(receivedBytes = received, totalBytes = total)
                            } else st
                        }
                    },
                )
                _fileViewerState.update { st ->
                    if (st.isOpen && st.relativePath == cleanPath) {
                        st.copy(
                            isLoading = false,
                            receivedBytes = cached.totalBytes,
                            totalBytes = cached.totalBytes,
                            cachedFile = cached,
                            error = null,
                        )
                    } else st
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: RemoteFileException) {
                _fileViewerState.update { st ->
                    if (st.isOpen && st.relativePath == cleanPath) {
                        st.copy(isLoading = false, error = e)
                    } else st
                }
            } catch (e: Exception) {
                _fileViewerState.update { st ->
                    if (st.isOpen && st.relativePath == cleanPath) {
                        st.copy(
                            isLoading = false,
                            error = RemoteFileException(
                                kind = RemoteFileErrorKind.GENERIC,
                                code = "transfer_error",
                                message = e.message ?: "读取文件失败",
                                canFallbackToTextPreview = RemoteFileTransfer.looksLikeTextExtension(cleanPath),
                            ),
                        )
                    } else st
                }
            }
        }
    }

    fun loadLegacyTextPreviewInViewer(maxBytes: Int = 128 * 1024) {
        val st = _fileViewerState.value
        if (!st.isOpen || st.hostId.isBlank() || st.sharedWorkspaceId.isBlank()) return
        fileTransferJob?.cancel()
        _fileViewerState.update { it.copy(isLoading = true, error = null) }
        fileTransferJob = viewModelScope.launch {
            runCatching {
                RemoteFileTransfer.fetchLegacyTextPreview(
                    context = app,
                    hostId = st.hostId,
                    sharedWorkspaceId = st.sharedWorkspaceId,
                    relativePath = st.relativePath,
                    maxBytes = maxBytes,
                )
            }.onSuccess { (preview, format) ->
                _fileViewerState.update { cur ->
                    cur.copy(
                        isLoading = false,
                        legacyPreview = preview,
                        legacyFormat = format,
                        error = null,
                    )
                }
            }.onFailure { err ->
                _fileViewerState.update { cur ->
                    cur.copy(
                        isLoading = false,
                        error = RemoteFileException(
                            kind = RemoteFileErrorKind.GENERIC,
                            code = "read_file_failed",
                            message = err.message ?: "读取文本预览失败",
                        ),
                    )
                }
            }
        }
    }

    fun cancelFileViewerLoad() {
        fileTransferJob?.cancel()
        fileTransferJob = null
        _fileViewerState.update { it.copy(isLoading = false) }
        closeFileViewer()
    }

    fun closeFileViewer() {
        fileTransferJob?.cancel()
        fileTransferJob = null
        _fileViewerState.value = FileViewerUiState()
    }

    fun saveCurrentViewerFileToDownloadsApi29Plus() {
        val cached = _fileViewerState.value.cachedFile ?: run {
            showToast("请先完成原件拉取后再保存到本地", SbToastKind.Warning)
            return
        }
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return
        if (_fileViewerState.value.isSavingDownload) return

        _fileViewerState.update { it.copy(isSavingDownload = true) }
        viewModelScope.launch {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
                _fileViewerState.update { it.copy(isSavingDownload = false) }
                return@launch
            }
            runCatching {
                RemoteFileTransfer.saveToPublicDownloadsApi29Plus(app, cached)
            }.onSuccess { saved ->
                val nextCount = _savedDownloadsCount.value + 1
                _savedDownloadsCount.value = nextCount
                uiPrefs.edit().putInt(KEY_SAVED_DOWNLOADS_COUNT, nextCount).apply()
                _fileViewerState.update { it.copy(isSavingDownload = false, savedResult = saved) }
                showToast("已保存至 ${saved.locationLabel}", SbToastKind.Success)
            }.onFailure { err ->
                _fileViewerState.update { it.copy(isSavingDownload = false) }
                showToast(err.message ?: "保存到下载目录失败", SbToastKind.Error)
            }
        }
    }

    fun saveCurrentViewerFileToSafUri(destUri: Uri) {
        val cached = _fileViewerState.value.cachedFile ?: return
        _fileViewerState.update { it.copy(isSavingDownload = true) }
        viewModelScope.launch {
            runCatching {
                RemoteFileTransfer.copyCachedFileToUri(app, cached, destUri)
            }.onSuccess { saved ->
                val nextCount = _savedDownloadsCount.value + 1
                _savedDownloadsCount.value = nextCount
                uiPrefs.edit().putInt(KEY_SAVED_DOWNLOADS_COUNT, nextCount).apply()
                _fileViewerState.update { it.copy(isSavingDownload = false, savedResult = saved) }
                showToast("已保存文件：${saved.displayName}", SbToastKind.Success)
            }.onFailure { err ->
                _fileViewerState.update { it.copy(isSavingDownload = false) }
                showToast(err.message ?: "保存文件失败", SbToastKind.Error)
            }
        }
    }

    fun openCurrentViewerFileExternally(shareMode: Boolean) {
        val st = _fileViewerState.value
        val cached = st.cachedFile ?: run {
            showToast("仅支持对已完整校验的原件进行外部打开或分享", SbToastKind.Warning)
            return
        }
        viewModelScope.launch {
            runCatching {
                val uri = RemoteFileTransfer.resolveShareUri(
                    context = app,
                    cached = cached,
                    existingPublicUri = st.savedResult?.uri,
                )
                val launched = if (shareMode) {
                    RemoteFileTransfer.shareWithOtherApp(app, uri, cached.mimeType, cached.displayName)
                } else {
                    RemoteFileTransfer.openWithSystemApp(app, uri, cached.mimeType, cached.displayName)
                }
                if (!launched) {
                    showToast("未找到可处理该文件类型的系统应用", SbToastKind.Warning)
                }
            }.onFailure { err ->
                showToast(err.message ?: "调起系统应用失败", SbToastKind.Error)
            }
        }
    }

    override fun onCleared() {
        fileTransferJob?.cancel()
        searchDebounceJob?.cancel()
        indexInvalidationDebounceJob?.cancel()
        unsubscribeActiveIfAny()
        unsubscribeIndexIfAny()
        super.onCleared()
    }

    companion object {
        private const val KEY_THEME_PREF = "sb_theme_preference"
        private const val KEY_SAVED_DOWNLOADS_COUNT = "sb_saved_downloads_count"
    }
}

private fun <K, V> TreeMap<K, V>.firstKeyOrNull(): K? = if (isEmpty()) null else firstKey()
private fun <K, V> TreeMap<K, V>.lastKeyOrNull(): K? = if (isEmpty()) null else lastKey()
