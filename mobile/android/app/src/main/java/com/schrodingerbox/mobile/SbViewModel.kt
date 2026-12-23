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
import com.schrodingerbox.mobile.data.SubscribeThreadResult
import com.schrodingerbox.mobile.data.ThreadIndexView
import com.schrodingerbox.mobile.data.ThreadKey
import com.schrodingerbox.mobile.data.ThreadOriginGroup
import com.schrodingerbox.mobile.data.ThreadRef
import com.schrodingerbox.mobile.data.ThreadRunState
import com.schrodingerbox.mobile.data.ThreadScrollAnchor
import com.schrodingerbox.mobile.data.ThreadStatusFilter
import com.schrodingerbox.mobile.data.ToolCallRecord
import com.schrodingerbox.mobile.data.ToolPayload
import com.schrodingerbox.mobile.data.TranscriptItem
import com.schrodingerbox.mobile.service.SbNotificationHelper
import com.schrodingerbox.mobile.service.SbRelayForegroundService
import com.schrodingerbox.mobile.ui.SbHomeTab
import com.schrodingerbox.mobile.ui.SbToast
import com.schrodingerbox.mobile.ui.SbToastKind
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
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

enum class HomeBoardScope(val label: String) {
    ALL("全部"),
    RUNNING("进行中"),
    ATTENTION("待处理"),
}

data class HomeUiState(
    val selectedWorkspaceId: String? = null,
    val selectedHarness: String? = null,
    val boardMode: HomeBoardMode = HomeBoardMode.MAIN,
    val boardScope: HomeBoardScope = HomeBoardScope.ALL,
    val attentionAllWorkspaces: Boolean = false,
    val workspaces: List<RemoteSharedWorkspaceInfo> = emptyList(),
    val capabilities: RemoteCapabilities? = null,
    val capabilitiesError: String? = null,
    val mainRows: List<RemoteThreadIndexRow> = emptyList(),
    val mainHasMore: Boolean = false,
    val indexRows: List<RemoteThreadIndexRow> = emptyList(),
    val attentionRows: List<RemoteThreadIndexRow> = emptyList(),
    val attentionNextCursor: String? = null,
    val attentionHasMore: Boolean = false,
    val attentionIsLoading: Boolean = false,
    val attentionIsLoadingMore: Boolean = false,
    val attentionError: String? = null,
    val attentionThreadCount: Int = 0,
    val attentionCountIsExact: Boolean = true,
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
    val nextCursor: String? = null,
    val hasMore: Boolean = false,
    val isSearching: Boolean = false,
    val isLoadingMore: Boolean = false,
    val errorMessage: String? = null,
)

data class PairingUiState(
    val codeInput: String = "",
    val previewedCode: String? = null,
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
    val rootPathComplete: Boolean = true,
    val filterMode: SubSessionFilterMode = SubSessionFilterMode.ALL,
    val childrenByParent: Map<String, SubSessionChildrenPage> = emptyMap(),
    val expandedParents: Set<String> = emptySet(),
    val automationRows: List<RemoteThreadIndexRow> = emptyList(),
    val automationNextCursor: String? = null,
    val automationHasMore: Boolean = false,
    val isLoadingAutomation: Boolean = false,
    val isLoadingMoreAutomation: Boolean = false,
    val automationError: String? = null,
    val isLegacyIncomplete: Boolean = false,
    val legacyNextCursor: String? = null,
    val legacyHasMore: Boolean = false,
    val isLoadingMoreLegacy: Boolean = false,
    val legacyScannedPages: Int = 1,
    val legacyScannedThreads: List<RemoteThreadSummary> = emptyList(),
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
    val viewerGen: Long = 0L,
    val hostId: String = "",
    val sharedWorkspaceId: String = "",
    val relativePath: String = "",
    val siblingPaths: List<String> = emptyList(),
    val isLoading: Boolean = false,
    val receivedBytes: Long = 0L,
    val totalBytes: Long = 0L,
    val cachedFile: CachedRemoteFile? = null,
    val legacyPreview: RemoteReadFileResult? = null,
    val legacyFormat: RemoteFileFormat? = null,
    val textPreviewLimitBytes: Int = RemoteFileTransfer.DEFAULT_TEXT_PREVIEW_BYTES,
    val error: RemoteFileException? = null,
    val isSavingDownload: Boolean = false,
    val saveWrittenBytes: Long = 0L,
    val saveTotalBytes: Long = 0L,
    val isSharing: Boolean = false,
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
    val pathLoadFailed: Boolean = false,
    val pathTruncatedAtLimit: Boolean = false,
    val isLoadingPath: Boolean = false,
    val rootRollup: RemoteThreadIndexRow? = null,
    val rootRollupIncomplete: Boolean = false,
    val items: List<SequencedTranscriptItem> = emptyList(),
    val pendingInteractions: List<PendingInteractionRef> = emptyList(),
    val hasMoreHistory: Boolean = false,
    val isLoading: Boolean = false,
    val isLoadingOlder: Boolean = false,
    val isLocatingPending: Boolean = false,
    val pendingLocateTargetSeq: Long? = null,
    val pendingLocateExhausted: Boolean = false,
    val anchorTargetSeq: Long? = null,
    val anchorTargetOffset: Int = 0,
    val isSending: Boolean = false,
    val isResolvingInteractionId: String? = null,
    val errorMessage: String? = null,
    val capabilities: RemoteCapabilities? = null,
    val capabilitiesError: String? = null,
) {
    val isSubSession: Boolean
        get() = detailStack.size > 1 || (!pathComplete && !pathLoadFailed) || (summary?.isMarkedDelegated == true)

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

    private val _activeHomeTab = MutableStateFlow(restoreHomeTab())
    val activeHomeTab: StateFlow<SbHomeTab> = _activeHomeTab.asStateFlow()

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

    private val _pinnedThreadIds = MutableStateFlow(migrateInitialPins())
    val pinnedThreadIds: StateFlow<Set<String>> = _pinnedThreadIds.asStateFlow()

    private val _searchHistory = MutableStateFlow(
        uiPrefs.getString("search_history", "").orEmpty()
            .split('\n')
            .map { it.trim() }
            .filter { it.isNotEmpty() }
    )
    val searchHistory: StateFlow<List<String>> = _searchHistory.asStateFlow()

    private val _draftsByThread = MutableStateFlow<Map<ThreadKey, String>>(emptyMap())
    val draftsByThread: StateFlow<Map<ThreadKey, String>> = _draftsByThread.asStateFlow()
    private val draftVersionByThread = HashMap<ThreadKey, Long>()

    private val scrollAnchorsByThread = HashMap<ThreadKey, ThreadScrollAnchor>()
    private var homeScrollAnchor: ThreadScrollAnchor = ThreadScrollAnchor()

    private val _toast = MutableStateFlow<SbToast?>(null)
    val toast: StateFlow<SbToast?> = _toast.asStateFlow()

    // P1-R2-11: Capabilities strictly isolated by (hostId, connectionEpoch, sharedWorkspaceId)
    private data class CapabilityScopeKey(
        val hostId: String,
        val connectionEpoch: Long,
        val sharedWorkspaceId: String?,
    )

    private val capabilityCache = HashMap<CapabilityScopeKey, RemoteCapabilities>()

    // P1-R2-02: Per-request isolated stream buffer & single-flight subscribe job
    private class PendingStreamBuffer {
        val events = ArrayDeque<MobileBridgeEvent.ThreadStreamEvent>()
        var overflowed = false
    }

    private val transcriptBySeq = TreeMap<Long, SequencedTranscriptItem>()
    private var isSnapshotReady = false
    private var pendingSubBuffer: Pair<Long, PendingStreamBuffer>? = null

    // Monotonic generation counters
    private val openGenerationCounter = AtomicLong(0L)
    private val threadSubscribeReqGen = AtomicLong(0L)
    private val homeRefreshCounter = AtomicLong(0L)
    private val attentionRefreshCounter = AtomicLong(0L)
    private val searchRefreshCounter = AtomicLong(0L)
    private val subSessionsGen = AtomicLong(0L)
    private val filesGen = AtomicLong(0L)
    private val filesDirReqGen = AtomicLong(0L)
    private val changesReqGen = AtomicLong(0L)
    private val fileViewerGen = AtomicLong(0L)
    private val indexSubGen = AtomicLong(0L)
    private val pairingPreviewGen = AtomicLong(0L)
    private val deepLinkGen = AtomicLong(0L)

    // Structured job handles
    private var activeThreadSubscribeJob: Job? = null
    private var deepLinkJob: Job? = null
    private var homeRefreshJob: Job? = null
    private var homeLoadMoreJob: Job? = null
    private var attentionRefreshJob: Job? = null
    private var attentionLoadMoreJob: Job? = null
    private var searchDebounceJob: Job? = null
    private var searchLoadMoreJob: Job? = null
    private var createThreadJob: Job? = null
    private var transcriptRecoveryJob: Job? = null
    private var filesDirJob: Job? = null
    private var changesJob: Job? = null
    private var subSessionsPollJob: Job? = null
    private var automationSheetJob: Job? = null
    private var automationSheetLoadMoreJob: Job? = null
    private val subSessionChildrenJobs = HashMap<String, Job>()
    private val subSessionChildReqGens = HashMap<String, AtomicLong>()
    private val indexInvalidationJobs = HashMap<String, Job>()

    private var fileTransferJob: Job? = null
    private var fileSaveJob: Job? = null
    private var fileShareJob: Job? = null
    private var pendingSafRequest: Pair<Long, CachedRemoteFile>? = null

    private data class ActiveIndexSub(
        val hostId: String,
        val subscriptionId: Long,
        val connectionEpoch: Long,
    )

    private val indexSubMutex = Mutex()
    private var activeIndexSub: ActiveIndexSub? = null

    private val cleanupScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    init {
        viewModelScope.launch {
            runCatching { PeerClient.ensureInitialized(app) }
            if (hostStore.currentHosts().isNotEmpty()) {
                SbRelayForegroundService.startOrSync(app)
                // Restore last opened thread on process recreation ONLY if still paired (re-authorizes via server)
                val restoredHost = uiPrefs.getString(KEY_LAST_DETAIL_HOST, null)
                val restoredThread = uiPrefs.getString(KEY_LAST_DETAIL_THREAD, null)
                val restoredWs = uiPrefs.getString(KEY_LAST_DETAIL_WS, null)
                if (!restoredHost.isNullOrBlank() &&
                    !restoredThread.isNullOrBlank() &&
                    hostStore.findHost(restoredHost) != null &&
                    _route.value is SbRoute.Home
                ) {
                    refreshHome()
                    openThreadInternal(
                        hostId = restoredHost,
                        threadId = restoredThread,
                        sharedWorkspaceId = restoredWs,
                        knownStack = null,
                        knownTitle = null,
                    )
                } else {
                    refreshHome()
                }
            }
        }
        observeServiceEvents()
        observeDroppedEvents()
    }

    // -----------------------------------------------------------------------
    // Scoped Capabilities Cache (`P1-R2-11`)
    // -----------------------------------------------------------------------

    private fun currentHostEpoch(hostId: String): Long =
        hostStatuses.value[hostId]?.connectionEpoch ?: 0L

    private fun getCachedCapabilities(hostId: String, sharedWorkspaceId: String?): RemoteCapabilities? =
        capabilityCache[CapabilityScopeKey(hostId, currentHostEpoch(hostId), sharedWorkspaceId)]

    private fun storeScopedCapabilities(
        hostId: String,
        sharedWorkspaceId: String?,
        caps: RemoteCapabilities,
    ) {
        val epoch = currentHostEpoch(hostId)
        capabilityCache[CapabilityScopeKey(hostId, epoch, sharedWorkspaceId)] = caps
        // Update ONLY matching scoped UI state — never leak Workspace A caps into Workspace B!
        _threadState.update { st ->
            if (st.hostId == hostId && st.sharedWorkspaceId == sharedWorkspaceId) {
                st.copy(capabilities = caps, capabilitiesError = null)
            } else st
        }
        if (selectedHostId.value == hostId && _homeState.value.selectedWorkspaceId == sharedWorkspaceId) {
            _homeState.update { it.copy(capabilities = caps, capabilitiesError = null) }
        }
    }

    private fun clearHostCapabilities(hostId: String) {
        capabilityCache.keys.removeAll { it.hostId == hostId }
    }

    // -----------------------------------------------------------------------
    // Theme, Pins (`P1-R1-15`), Drafts (`P1-R2-12`) & Scroll Anchors (`P1-R2-12`)
    // -----------------------------------------------------------------------

    private fun restoreHomeTab(): SbHomeTab {
        val saved = uiPrefs.getString(KEY_ACTIVE_HOME_TAB, null)
        return SbHomeTab.entries.firstOrNull { it.name == saved } ?: SbHomeTab.Sessions
    }

    private fun persistActiveDetailRoute(hostId: String?, threadId: String?, wsId: String?) {
        val editor = uiPrefs.edit()
        if (hostId.isNullOrBlank() || threadId.isNullOrBlank()) {
            editor.remove(KEY_LAST_DETAIL_HOST)
                .remove(KEY_LAST_DETAIL_THREAD)
                .remove(KEY_LAST_DETAIL_WS)
        } else {
            editor.putString(KEY_LAST_DETAIL_HOST, hostId)
                .putString(KEY_LAST_DETAIL_THREAD, threadId)
            if (wsId.isNullOrBlank()) editor.remove(KEY_LAST_DETAIL_WS)
            else editor.putString(KEY_LAST_DETAIL_WS, wsId)
        }
        editor.apply()
    }

    private fun migrateInitialPins(): Set<String> {
        val raw = uiPrefs.getStringSet("pinned_threads", emptySet()).orEmpty().toSet()
        if (raw.isEmpty()) return emptySet()
        val paired = hostStore.currentHosts()
        if (paired.size == 1 && raw.any { ':' !in it }) {
            val soleHostId = paired.first().hostId
            val migrated = raw.map { entry ->
                if (':' in entry) entry else "$soleHostId:$entry"
            }.toSet()
            uiPrefs.edit().putStringSet("pinned_threads", migrated).apply()
            return migrated
        }
        return raw
    }

    fun setThemePreference(pref: SbThemePreference) {
        _themePreference.value = pref
        uiPrefs.edit().putString(KEY_THEME_PREF, pref.wire).apply()
        showToast("已切换主题：${pref.label}", SbToastKind.Information)
    }

    fun selectHomeTab(tab: SbHomeTab) {
        _activeHomeTab.value = tab
        uiPrefs.edit().putString(KEY_ACTIVE_HOME_TAB, tab.name).apply()
    }

    fun isThreadPinned(hostId: String, threadId: String): Boolean =
        "$hostId:$threadId" in _pinnedThreadIds.value

    fun togglePinThread(hostId: String, threadId: String) {
        val scopedKey = "$hostId:$threadId"
        val current = _pinnedThreadIds.value
        val alreadyPinned = scopedKey in current
        val next = if (alreadyPinned) current - scopedKey else current + scopedKey
        _pinnedThreadIds.value = next
        uiPrefs.edit().putStringSet("pinned_threads", next).apply()
        showToast(if (!alreadyPinned) "已置顶会话" else "已取消置顶", SbToastKind.Success)
    }

    fun updateDraft(hostId: String, threadId: String, text: String) {
        val key = ThreadKey(hostId, threadId)
        draftVersionByThread[key] = (draftVersionByThread[key] ?: 0L) + 1L
        _draftsByThread.update { map ->
            if (text.isEmpty()) map - key else map + (key to text)
        }
    }

    fun saveScrollAnchor(
        hostId: String,
        threadId: String,
        anchorItemSeq: Long?,
        firstVisibleIndex: Int,
        firstVisibleOffset: Int,
    ) {
        scrollAnchorsByThread[ThreadKey(hostId, threadId)] = ThreadScrollAnchor(
            anchorItemSeq = anchorItemSeq,
            firstVisibleIndex = firstVisibleIndex,
            firstVisibleOffset = firstVisibleOffset,
        )
    }

    fun getScrollAnchor(hostId: String, threadId: String): ThreadScrollAnchor? =
        scrollAnchorsByThread[ThreadKey(hostId, threadId)]

    fun clearPendingLocateTarget() {
        _threadState.update { it.copy(pendingLocateTargetSeq = null) }
    }

    fun clearAnchorTarget() {
        _threadState.update { it.copy(anchorTargetSeq = null, anchorTargetOffset = 0) }
    }

    fun saveHomeScrollAnchor(firstVisibleIndex: Int, firstVisibleOffset: Int) {
        homeScrollAnchor = ThreadScrollAnchor(
            anchorItemSeq = null,
            firstVisibleIndex = firstVisibleIndex,
            firstVisibleOffset = firstVisibleOffset,
        )
    }

    fun getHomeScrollAnchor(): ThreadScrollAnchor = homeScrollAnchor

    // -----------------------------------------------------------------------
    // Foreground Resume Calibration (`P1-R1-09`)
    // -----------------------------------------------------------------------

    fun onAppForegrounded() {
        if (hostStore.currentHosts().isEmpty()) return
        SbRelayForegroundService.startOrSync(app)
        when (val current = _route.value) {
            is SbRoute.Home -> {
                if (selectedHostId.value != null) {
                    refreshHome()
                }
            }
            is SbRoute.ThreadDetail -> {
                val detail = _threadState.value
                if (detail.hostId == current.hostId &&
                    detail.threadId == current.threadId &&
                    !detail.isLoading &&
                    activeThreadSubscribeJob?.isActive != true
                ) {
                    val afterSeq = transcriptBySeq.lastKeyOrNull()?.minus(1L)?.coerceAtLeast(0L)
                    resubscribeActiveThread(
                        hostId = detail.hostId,
                        threadId = detail.threadId,
                        sharedWorkspaceId = detail.sharedWorkspaceId ?: current.sharedWorkspaceId,
                        afterSeq = afterSeq,
                    )
                    if (_subSessionsState.value.isOpen && _subSessionsState.value.rootHostId == detail.hostId) {
                        refreshOpenSubSessions()
                    }
                }
            }
            is SbRoute.Pairing -> Unit
        }
    }

    // -----------------------------------------------------------------------
    // Service Push Event Loop & Epoch-Safe Subscriptions (`P1-R2-01`, `P1-R2-02`)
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

    private fun observeDroppedEvents() {
        viewModelScope.launch {
            var lastSeen = SbRelayForegroundService.droppedEventCount.value
            SbRelayForegroundService.droppedEventCount.collect { count ->
                if (count > lastSeen) {
                    lastSeen = count
                    when (val current = _route.value) {
                        is SbRoute.ThreadDetail -> {
                            val detail = _threadState.value
                            if (detail.hostId == current.hostId && detail.threadId == current.threadId) {
                                val afterSeq = transcriptBySeq.lastKeyOrNull()?.minus(1L)?.coerceAtLeast(0L)
                                resubscribeActiveThread(
                                    hostId = detail.hostId,
                                    threadId = detail.threadId,
                                    sharedWorkspaceId = detail.sharedWorkspaceId,
                                    afterSeq = afterSeq,
                                )
                            }
                        }
                        is SbRoute.Home -> {
                            selectedHostId.value?.let { scheduleCoalescedIndexRefresh(it) }
                        }
                        is SbRoute.Pairing -> Unit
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
            clearHostCapabilities(event.hostId)
            // P1-R2-01: On disconnect, bump fileViewerGen, cancel jobs, AND invalidate open unpublished viewer state!
            val viewer = _fileViewerState.value
            if (viewer.isOpen && viewer.hostId == event.hostId) {
                fileViewerGen.incrementAndGet()
                cancelAllFileJobsAndClearSaf()
                viewer.cachedFile?.let { RemoteFileTransfer.releasePreviewRef(app, it) }
                _fileViewerState.update { st ->
                    if (st.hostId == event.hostId) {
                        st.copy(
                            isLoading = false,
                            isSavingDownload = false,
                            isSharing = false,
                            cachedFile = null,
                            legacyPreview = null,
                            savedResult = null,
                            error = RemoteFileException(
                                RemoteFileErrorKind.GENERIC,
                                "host_disconnected",
                                "主机连接已断开，已中断访问并释放未公开缓存，重连后可重试。",
                            ),
                        )
                    } else st
                }
                showToast("主机连接已断开，文件预览已中止", SbToastKind.Warning)
            }
            return
        }

        // Reconnected: re-authenticate & re-establish valid thread + index subscriptions
        clearHostCapabilities(event.hostId)
        val currentRoute = _route.value
        if (currentRoute is SbRoute.ThreadDetail && currentRoute.hostId == event.hostId) {
            val detail = _threadState.value
            val afterSeq = transcriptBySeq.lastKeyOrNull()?.minus(1L)?.coerceAtLeast(0L)
            resubscribeActiveThread(
                hostId = currentRoute.hostId,
                threadId = currentRoute.threadId,
                sharedWorkspaceId = detail.sharedWorkspaceId ?: currentRoute.sharedWorkspaceId,
                afterSeq = afterSeq,
            )
            viewModelScope.launch {
                val wsId = detail.sharedWorkspaceId ?: currentRoute.sharedWorkspaceId
                val caps = runCatching { PeerClient.getCapabilities(event.hostId, wsId) }.getOrNull()
                if (caps != null) {
                    storeScopedCapabilities(event.hostId, wsId, caps)
                    ensureThreadIndexSubscription(event.hostId, caps)
                }
            }
        } else if (currentRoute is SbRoute.Home && selectedHostId.value == event.hostId) {
            refreshHome()
        }
    }

    private fun handleThreadIndexInvalidated(event: MobileBridgeEvent.ThreadIndexInvalidated) {
        val activeSub = activeIndexSub ?: return
        if (activeSub.hostId != event.hostId) return
        if (event.subscriptionId != 0L && activeSub.subscriptionId != event.subscriptionId) return
        if (event.connectionEpoch > 0L && activeSub.connectionEpoch > 0L && event.connectionEpoch != activeSub.connectionEpoch) {
            return
        }
        scheduleCoalescedIndexRefresh(event.hostId)
    }

    private fun handleThreadIndexClosed(event: MobileBridgeEvent.ThreadIndexClosed) {
        val current = activeIndexSub
        val matchesCurrentSub = current != null &&
            current.hostId == event.hostId &&
            (event.subscriptionId == 0L || current.subscriptionId == event.subscriptionId) &&
            (event.connectionEpoch == 0L || current.connectionEpoch == 0L || current.connectionEpoch == event.connectionEpoch)

        val currentEpoch = currentHostEpoch(event.hostId)
        val isRevocationReason = event.reason in setOf("grant_changed", "grant_expired", "unauthorized")
        val isNotStaleEpoch = currentEpoch == 0L || event.connectionEpoch == 0L || event.connectionEpoch >= currentEpoch

        if (!matchesCurrentSub && !(isRevocationReason && isNotStaleEpoch)) {
            return
        }

        if (matchesCurrentSub) {
            activeIndexSub = null
        }

        if (isRevocationReason) {
            invalidateHostSensitiveStateOnRevocation(event.hostId, event.reason)
            return
        }

        if (selectedHostId.value == event.hostId && _route.value is SbRoute.Home) {
            refreshHome()
        }
    }

    /**
     * P1-R2-01: Complete sensitive state purge on `grant_changed` / `grant_expired` / `unauthorized`!
     * Immediately clears host preview + share caches, open viewer, files drawer, sub-sessions sheet,
     * active transcript/ancestry/rollup, search results, and scoped capability cache before re-verifying!
     */
    private fun invalidateHostSensitiveStateOnRevocation(hostId: String, reason: String) {
        RemoteFileTransfer.clearHostCache(app, hostId)
        clearHostCapabilities(hostId)

        // 1. Invalidate open file viewer for this host
        val viewer = _fileViewerState.value
        if (viewer.isOpen && viewer.hostId == hostId) {
            fileViewerGen.incrementAndGet()
            cancelAllFileJobsAndClearSaf()
            viewer.cachedFile?.let { RemoteFileTransfer.releasePreviewRef(app, it) }
            _fileViewerState.update { st ->
                if (st.hostId == hostId) {
                    st.copy(
                        isLoading = false,
                        isSavingDownload = false,
                        isSharing = false,
                        cachedFile = null,
                        legacyPreview = null,
                        savedResult = null,
                        error = RemoteFileException(
                            kind = RemoteFileErrorKind.PERMISSION_DENIED_FILE_BYTES,
                            code = reason,
                            message = "桌面端授权已变更或撤销，已立即清除未公开缓存并中止文件访问。请确认桌面端权限后重新打开。",
                            canFallbackToTextPreview = false,
                        ),
                    )
                } else st
            }
        }

        // 2. Close sub-sessions sheet if it displays this host's tree
        if (_subSessionsState.value.isOpen && _subSessionsState.value.rootHostId == hostId) {
            closeSubSessionsSheet()
        }

        // 3. Purge active thread detail's sensitive transcript, ancestry, rollup & files drawer, then re-verify!
        val detail = _threadState.value
        if (_route.value is SbRoute.ThreadDetail && detail.hostId == hostId) {
            activeThreadSubscribeJob?.cancel()
            transcriptRecoveryJob?.cancel()
            filesGen.incrementAndGet()
            filesDirReqGen.incrementAndGet()
            changesReqGen.incrementAndGet()
            filesDirJob?.cancel()
            changesJob?.cancel()
            unsubscribeActiveIfAny()

            transcriptBySeq.clear()
            pendingSubBuffer = null
            isSnapshotReady = false
            _filesState.value = FilesDrawerState()

            val currentRefOnly = listOf(
                ThreadRef(
                    hostId = detail.hostId,
                    threadId = detail.threadId,
                    sharedWorkspaceId = detail.sharedWorkspaceId,
                    title = null,
                )
            )
            _threadState.update { st ->
                if (st.hostId == hostId) {
                    st.copy(
                        subscriptionId = null,
                        summary = null,
                        detailStack = currentRefOnly,
                        pathComplete = false,
                        pathLoadFailed = false,
                        pathTruncatedAtLimit = false,
                        rootRollup = null,
                        rootRollupIncomplete = false,
                        items = emptyList(),
                        pendingInteractions = emptyList(),
                        hasMoreHistory = false,
                        isLoading = true,
                        capabilities = null,
                        capabilitiesError = null,
                        errorMessage = null,
                    )
                } else st
            }

            // Re-verify authorization from server (if revoked, cleanly surfaces unauthorized state with zero leftover data)
            val openGen = openGenerationCounter.get()
            subscribeAndInstallThread(
                hostId = detail.hostId,
                threadId = detail.threadId,
                sharedWorkspaceId = detail.sharedWorkspaceId,
                afterSeq = null,
                openGen = openGen,
                isInitialOpen = true,
                allowFullFallbackRetry = false,
            )
        }

        // 4. Purge search & home cached data for this host, then refresh cleanly
        if (selectedHostId.value == hostId) {
            searchDebounceJob?.cancel()
            searchLoadMoreJob?.cancel()
            searchRefreshCounter.incrementAndGet()
            _searchState.value = SearchUiState()
            _homeState.update {
                it.copy(
                    mainRows = emptyList(),
                    indexRows = emptyList(),
                    attentionRows = emptyList(),
                    capabilities = null,
                    capabilitiesError = null,
                    nextCursor = null,
                    hasMore = false,
                    attentionNextCursor = null,
                    attentionHasMore = false,
                )
            }
            refreshHome()
        }

        showToast("主机授权已变更，正在重新校验权限与会话可见范围", SbToastKind.Warning)
    }

    private fun scheduleCoalescedIndexRefresh(hostId: String) {
        indexInvalidationJobs[hostId]?.cancel()
        indexInvalidationJobs[hostId] = viewModelScope.launch {
            delay(250L)
            if (selectedHostId.value == hostId && _route.value is SbRoute.Home) {
                refreshThreadsOnly(preserveLoadedPages = true)
            }
            val subState = _subSessionsState.value
            if (subState.isOpen && subState.rootHostId == hostId) {
                refreshOpenSubSessions()
            }
            val detail = _threadState.value
            if (_route.value is SbRoute.ThreadDetail && detail.hostId == hostId) {
                // P1-R2-04: Always force remote server rollup query on invalidation so first newly spawned child surfaces!
                refreshDetailRootRollup(
                    hostId = detail.hostId,
                    rootThreadId = detail.detailStack.firstOrNull()?.threadId ?: detail.threadId,
                    expectedGen = openGenerationCounter.get(),
                    forceRemote = true,
                )
            }
        }
    }

    private suspend fun ensureThreadIndexSubscription(hostId: String, caps: RemoteCapabilities?) {
        indexSubMutex.withLock {
            if (caps?.supportsThreadIndexEvents != true) {
                unsubscribeIndexLocked()
                return
            }
            val isStillRelevant = selectedHostId.value == hostId ||
                (_route.value as? SbRoute.ThreadDetail)?.hostId == hostId
            if (!isStillRelevant) return

            val currentStatusEpoch = currentHostEpoch(hostId)
            val existing = activeIndexSub
            if (existing != null &&
                existing.hostId == hostId &&
                (currentStatusEpoch == 0L || existing.connectionEpoch == currentStatusEpoch)
            ) {
                return
            }

            unsubscribeIndexLocked()
            val reqGen = indexSubGen.incrementAndGet()
            runCatching { PeerClient.subscribeThreadIndex(hostId) }
                .onSuccess { sub ->
                    val resolvedHost = sub.hostId.ifBlank { hostId }
                    val stillRelevantNow = indexSubGen.get() == reqGen && (
                        selectedHostId.value == resolvedHost ||
                            (_route.value as? SbRoute.ThreadDetail)?.hostId == resolvedHost
                        )
                    if (!stillRelevantNow) {
                        cleanupScope.launch {
                            runCatching {
                                PeerClient.unsubscribeThreadIndex(
                                    hostId = resolvedHost,
                                    subscriptionId = sub.subscriptionId,
                                    connectionEpoch = sub.connectionEpoch.takeIf { it > 0L },
                                )
                            }
                        }
                        return@onSuccess
                    }
                    activeIndexSub = ActiveIndexSub(
                        hostId = resolvedHost,
                        subscriptionId = sub.subscriptionId,
                        connectionEpoch = sub.connectionEpoch,
                    )
                }
        }
    }

    private fun unsubscribeIndexIfAny() {
        indexSubGen.incrementAndGet()
        val current = activeIndexSub ?: return
        activeIndexSub = null
        cleanupScope.launch {
            runCatching {
                PeerClient.unsubscribeThreadIndex(
                    hostId = current.hostId,
                    subscriptionId = current.subscriptionId,
                    connectionEpoch = current.connectionEpoch.takeIf { it > 0L },
                )
            }
        }
    }

    private fun unsubscribeIndexLocked() {
        indexSubGen.incrementAndGet()
        val current = activeIndexSub ?: return
        activeIndexSub = null
        cleanupScope.launch {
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

        // P1-R2-02: Buffer into the CURRENT subscription request's dedicated buffer while snapshot loads
        if (!isSnapshotReady) {
            val buf = pendingSubBuffer?.second ?: return
            if (buf.events.size >= MAX_PRE_SNAPSHOT_BUFFER) {
                buf.events.removeFirst()
                buf.overflowed = true
            }
            buf.events.addLast(event)
            return
        }

        val activeSubId = active.subscriptionId ?: return
        if (event.subscriptionId != 0L && activeSubId != event.subscriptionId) return
        if (active.connectionEpoch > 0L && event.connectionEpoch > 0L && active.connectionEpoch != event.connectionEpoch) {
            return
        }

        applyThreadStreamEvent(event)
    }

    private fun applyThreadStreamEvent(event: MobileBridgeEvent.ThreadStreamEvent) {
        val active = _threadState.value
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
                recoverLaggedTranscript(openGenerationCounter.get())
            }
        }
    }

    /**
     * Strict multi-page catch-up for `thread_view_lagged` (`P1-R2-02`):
     * Propagates `CancellationException` directly, checks `(openGen, hostId, threadId)` after EVERY
     * suspension point (including ACK), and hands over cleanly to full tail resubscribe on overflow/failure.
     */
    private fun recoverLaggedTranscript(expectedGen: Long) {
        val active = _threadState.value
        val hostId = active.hostId
        val threadId = active.threadId
        val wsId = active.sharedWorkspaceId
        val subId = active.subscriptionId
        val epoch = active.connectionEpoch.takeIf { it > 0L }
        if (hostId.isBlank() || threadId.isBlank()) return

        fun isStillTarget(): Boolean =
            openGenerationCounter.get() == expectedGen &&
                _threadState.value.hostId == hostId &&
                _threadState.value.threadId == threadId

        transcriptRecoveryJob?.cancel()
        transcriptRecoveryJob = viewModelScope.launch {
            try {
                var cursorSeq = transcriptBySeq.lastKeyOrNull()?.minus(1L)?.coerceAtLeast(0L)
                var caughtUp = false
                for (step in 0 until MAX_CATCHUP_PAGES) {
                    if (!isStillTarget()) return@launch
                    val page = PeerClient.loadTranscriptSnapshot(
                        hostId = hostId,
                        threadId = threadId,
                        sharedWorkspaceId = wsId,
                        afterSeq = cursorSeq,
                        limit = 80,
                    )
                    if (!isStillTarget()) return@launch
                    page.items.forEach { transcriptBySeq[it.itemSeq] = it }
                    publishTranscript()
                    val latest = page.latestSeq ?: page.items.maxOfOrNull { it.itemSeq }
                    if (!page.hasNewer || latest == null || latest == cursorSeq) {
                        caughtUp = !page.hasNewer
                        break
                    }
                    cursorSeq = latest
                }

                if (!isStillTarget()) return@launch
                if (caughtUp) {
                    val ackAfterSeq = transcriptBySeq.lastKeyOrNull()?.minus(1L)?.coerceAtLeast(0L)
                    val ackPage = PeerClient.loadTranscriptSnapshot(
                        hostId = hostId,
                        threadId = threadId,
                        sharedWorkspaceId = wsId,
                        afterSeq = ackAfterSeq,
                        limit = 40,
                        ackSubscriptionId = subId,
                        connectionEpoch = epoch,
                    )
                    if (!isStillTarget()) return@launch
                    ackPage.items.forEach { transcriptBySeq[it.itemSeq] = it }
                    publishTranscript()
                    resubscribeActiveThread(
                        hostId = hostId,
                        threadId = threadId,
                        sharedWorkspaceId = wsId,
                        afterSeq = transcriptBySeq.lastKeyOrNull()?.minus(1L)?.coerceAtLeast(0L),
                    )
                } else {
                    resubscribeActiveThread(
                        hostId = hostId,
                        threadId = threadId,
                        sharedWorkspaceId = wsId,
                        afterSeq = null,
                    )
                }
            } catch (e: CancellationException) {
                throw e
            } catch (_: Throwable) {
                if (isStillTarget()) {
                    resubscribeActiveThread(
                        hostId = hostId,
                        threadId = threadId,
                        sharedWorkspaceId = wsId,
                        afterSeq = null,
                    )
                }
            }
        }
    }

    private fun updateToolItem(
        itemId: String,
        transform: (ToolCallRecord) -> ToolCallRecord,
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
    // Navigation, Ancestry Stack & Non-Destructive Deep Link (`P2-R2-03`)
    // -----------------------------------------------------------------------

    fun openPairing() {
        pairingPreviewGen.incrementAndGet()
        _pairingState.value = PairingUiState()
        _route.value = SbRoute.Pairing
    }

    fun navigateHome() {
        closeFileViewer()
        closeSubSessionsSheet()
        activeThreadSubscribeJob?.cancel()
        transcriptRecoveryJob?.cancel()
        deepLinkJob?.cancel()
        filesGen.incrementAndGet()
        filesDirReqGen.incrementAndGet()
        changesReqGen.incrementAndGet()
        filesDirJob?.cancel()
        changesJob?.cancel()
        unsubscribeActiveIfAny()
        openGenerationCounter.incrementAndGet()
        threadSubscribeReqGen.incrementAndGet()
        isSnapshotReady = false
        pendingSubBuffer = null
        persistActiveDetailRoute(null, null, null)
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

    /**
     * Non-destructive strict deep-link navigation (`P1-R1-17` / `P2-R2-03`):
     * Validates host pairing and authorizes `subscribeThread` BEFORE touching the current route,
     * selected host, or notification bar! If unavailable or unauthorized, shows a unified toast and
     * keeps the existing view/home intact.
     */
    fun openDeepLink(hostId: String, threadId: String) {
        val cleanHost = hostId.trim()
        val cleanThread = threadId.trim()
        if (cleanHost.isEmpty() || cleanThread.isEmpty()) return
        val host = hostStore.findHost(cleanHost)
        if (host == null) {
            showToast("未找到已配对主机，无法打开该会话链接", SbToastKind.Warning)
            return
        }
        SbRelayForegroundService.startOrSync(app)
        val reqGen = deepLinkGen.incrementAndGet()
        deepLinkJob?.cancel()
        deepLinkJob = viewModelScope.launch {
            try {
                PeerClient.ensureInitialized(app)
                val status = runCatching { PeerClient.hostConnectionStatus(cleanHost) }.getOrNull()
                if (status?.connected != true) {
                    PeerClient.connectHost(host)
                }
                val sub = PeerClient.subscribeThread(
                    hostId = cleanHost,
                    threadId = cleanThread,
                    sharedWorkspaceId = null,
                    tailLimit = 60,
                )
                if (deepLinkGen.get() != reqGen) {
                    cleanupOrphanSub(cleanHost, sub)
                    return@launch
                }

                // Target verified & authorized -> switch host cleanly if needed, cancel notification, install thread!
                SbNotificationHelper.cancelThreadActionNotifications(app, cleanHost, cleanThread)
                if (selectedHostId.value != cleanHost) {
                    unsubscribeIndexIfAny()
                    hostStore.selectHost(cleanHost)
                    resetHomeAndSearchStateForHostSwitch()
                }
                installPreSubscribedDeepLinkThread(cleanHost, cleanThread, sub)
            } catch (e: CancellationException) {
                throw e
            } catch (_: Throwable) {
                if (deepLinkGen.get() != reqGen) return@launch
                showToast("该会话不可访问、未授权或已归档", SbToastKind.Warning)
                if (_route.value !is SbRoute.Home && _route.value !is SbRoute.ThreadDetail) {
                    navigateHome()
                }
            }
        }
    }

    private fun installPreSubscribedDeepLinkThread(
        hostId: String,
        threadId: String,
        sub: SubscribeThreadResult,
    ) {
        closeFileViewer()
        closeSubSessionsSheet()
        activeThreadSubscribeJob?.cancel()
        transcriptRecoveryJob?.cancel()
        filesGen.incrementAndGet()
        filesDirReqGen.incrementAndGet()
        changesReqGen.incrementAndGet()
        filesDirJob?.cancel()
        changesJob?.cancel()
        unsubscribeActiveIfAny()

        val openGen = openGenerationCounter.incrementAndGet()
        val reqGen = threadSubscribeReqGen.incrementAndGet()
        val wsId = sub.thread.sharedWorkspaceId
        val initialStack = listOf(ThreadRef(hostId, threadId, wsId, sub.thread.title))

        transcriptBySeq.clear()
        sub.snapshot.items.forEach { transcriptBySeq[it.itemSeq] = it }
        isSnapshotReady = true
        pendingSubBuffer = null

        persistActiveDetailRoute(hostId, threadId, wsId)
        _route.value = SbRoute.ThreadDetail(hostId, threadId, wsId)
        _filesState.value = FilesDrawerState()
        _threadState.value = ThreadDetailUiState(
            hostId = hostId,
            threadId = threadId,
            sharedWorkspaceId = wsId,
            subscriptionId = sub.subscriptionId,
            connectionEpoch = sub.connectionEpoch,
            summary = sub.thread,
            detailStack = initialStack,
            pathComplete = true,
            isLoadingPath = true,
            items = transcriptBySeq.values.toList(),
            pendingInteractions = sub.pendingInteractions,
            hasMoreHistory = sub.snapshot.hasMore,
            isLoading = false,
            capabilities = getCachedCapabilities(hostId, wsId),
        )

        activeThreadSubscribeJob = viewModelScope.launch {
            try {
                if (sub.snapshot.hasNewer) {
                    val caught = catchUpNewerPagesIntoMap(
                        hostId = hostId,
                        threadId = threadId,
                        sharedWorkspaceId = wsId,
                        startLatestSeq = sub.snapshot.latestSeq ?: transcriptBySeq.lastKeyOrNull(),
                        targetMap = transcriptBySeq,
                        isStillValid = {
                            openGenerationCounter.get() == openGen &&
                                threadSubscribeReqGen.get() == reqGen &&
                                _threadState.value.threadId == threadId
                        },
                    )
                    if (openGenerationCounter.get() != openGen || threadSubscribeReqGen.get() != reqGen) return@launch
                    if (!caught) {
                        resubscribeActiveThread(hostId, threadId, wsId, afterSeq = null)
                        return@launch
                    }
                    publishTranscript()
                }

                val capsResult = runCatching { PeerClient.getCapabilities(hostId, wsId) }
                if (openGenerationCounter.get() != openGen || threadSubscribeReqGen.get() != reqGen) return@launch
                val caps = capsResult.getOrNull()
                if (caps != null) {
                    storeScopedCapabilities(hostId, wsId, caps)
                } else {
                    _threadState.update {
                        if (it.hostId == hostId && it.threadId == threadId) {
                            it.copy(capabilitiesError = capsResult.exceptionOrNull()?.message ?: "获取权限配置失败")
                        } else it
                    }
                }
                if (sub.pendingInteractions.isNotEmpty()) {
                    launch { locateTailOutsidePendingInteractions(openGen, maxPages = MAX_LOCATE_PENDING_PAGES) }
                }
                if (caps?.supportsThreadIndex == true) {
                    launch { loadThreadPath(hostId, threadId, openGen) }
                    launch { ensureThreadIndexSubscription(hostId, caps) }
                } else {
                    _threadState.update { it.copy(isLoadingPath = false) }
                }
            } catch (e: CancellationException) {
                throw e
            }
        }
    }

    // -----------------------------------------------------------------------
    // Pairing (`P1-R1-19`)
    // -----------------------------------------------------------------------

    fun updatePairingCode(code: String) {
        pairingPreviewGen.incrementAndGet()
        _pairingState.update {
            it.copy(
                codeInput = code,
                preview = null,
                previewedCode = null,
                isPreviewLoading = false,
                errorMessage = null,
            )
        }
    }

    fun resetPairingForRescan() {
        pairingPreviewGen.incrementAndGet()
        _pairingState.value = PairingUiState()
    }

    fun previewInvite(rawCode: String = _pairingState.value.codeInput) {
        val code = rawCode.trim()
        if (code.isEmpty()) {
            _pairingState.update { it.copy(errorMessage = "请输入或扫描配对码") }
            return
        }
        val gen = pairingPreviewGen.incrementAndGet()
        _pairingState.update {
            it.copy(
                codeInput = code,
                previewedCode = null,
                isPreviewLoading = true,
                errorMessage = null,
                preview = null,
            )
        }
        viewModelScope.launch {
            runCatching {
                PeerClient.ensureInitialized(app)
                PeerClient.previewInvite(code)
            }.onSuccess { preview ->
                if (pairingPreviewGen.get() != gen || _pairingState.value.codeInput.trim() != code) {
                    return@onSuccess
                }
                _pairingState.update {
                    it.copy(
                        isPreviewLoading = false,
                        preview = preview,
                        previewedCode = code,
                        errorMessage = null,
                    )
                }
            }.onFailure { err ->
                if (pairingPreviewGen.get() != gen) return@onFailure
                _pairingState.update {
                    it.copy(
                        isPreviewLoading = false,
                        preview = null,
                        previewedCode = null,
                        errorMessage = err.message ?: "解析配对码失败",
                    )
                }
            }
        }
    }

    fun confirmEnrollInvite() {
        val st = _pairingState.value
        val boundCode = st.previewedCode?.trim()
        val currentCode = st.codeInput.trim()
        if (st.preview == null || boundCode.isNullOrEmpty() || boundCode != currentCode) {
            _pairingState.update {
                it.copy(errorMessage = "配对码已修改，请先重新解析配对信息后再确认配对")
            }
            return
        }
        if (st.isEnrolling) return
        val expectedHostId = st.preview.issuerHostId
        val expectedCertFp = st.preview.issuerCertFp
        _pairingState.update { it.copy(isEnrolling = true, errorMessage = null) }
        viewModelScope.launch {
            runCatching {
                PeerClient.ensureInitialized(app)
                val host = PeerClient.enrollInvite(boundCode)
                if (expectedHostId.isNotBlank() && host.hostId != expectedHostId) {
                    throw IllegalStateException("配对返回的主机身份与预览不一致，已中止配对")
                }
                if (expectedCertFp.isNotBlank() && host.certSha256.isNotBlank() &&
                    !host.certSha256.equals(expectedCertFp, ignoreCase = true)
                ) {
                    throw IllegalStateException("配对返回的主机证书指纹与预览不一致，已中止配对")
                }
                hostStore.saveHost(host, select = true)
                PeerClient.connectHost(host)
                SbRelayForegroundService.startOrSync(app)
                host
            }.onSuccess {
                pairingPreviewGen.incrementAndGet()
                _pairingState.value = PairingUiState()
                resetHomeAndSearchStateForHostSwitch()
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
    // Hosts & Home (v2 Denoised Thread Index + Unified Attention Identity + Legacy)
    // -----------------------------------------------------------------------

    private fun resetHomeAndSearchStateForHostSwitch() {
        homeRefreshJob?.cancel()
        homeLoadMoreJob?.cancel()
        attentionRefreshJob?.cancel()
        attentionLoadMoreJob?.cancel()
        searchDebounceJob?.cancel()
        searchLoadMoreJob?.cancel()
        createThreadJob?.cancel()
        homeRefreshCounter.incrementAndGet()
        attentionRefreshCounter.incrementAndGet()
        searchRefreshCounter.incrementAndGet()
        homeScrollAnchor = ThreadScrollAnchor()
        _homeState.value = HomeUiState()
        _searchState.value = SearchUiState()
    }

    fun selectHost(hostId: String) {
        if (selectedHostId.value == hostId && _homeState.value.capabilities != null) return
        unsubscribeIndexIfAny()
        hostStore.selectHost(hostId)
        resetHomeAndSearchStateForHostSwitch()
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
        val caps = getCachedCapabilities(hostId, sharedWorkspaceId) ?: _homeState.value.capabilities
        if (caps?.canStop != true) {
            showToast("当前主机未授予停止会话权限", SbToastKind.Warning)
            return
        }
        viewModelScope.launch {
            runCatching {
                PeerClient.stopThread(
                    hostId = hostId,
                    threadId = threadId,
                    sharedWorkspaceId = sharedWorkspaceId,
                )
            }.onSuccess {
                showToast("已发送停止指令", SbToastKind.Information)
                if (selectedHostId.value == hostId) refreshThreadsOnly()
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
            if (_fileViewerState.value.isOpen && _fileViewerState.value.hostId == hostId) {
                closeFileViewer()
            }
            if (_route.value is SbRoute.ThreadDetail && (_route.value as SbRoute.ThreadDetail).hostId == hostId) {
                closeSubSessionsSheet()
                activeThreadSubscribeJob?.cancel()
                unsubscribeActiveIfAny()
                openGenerationCounter.incrementAndGet()
                persistActiveDetailRoute(null, null, null)
            }
            clearHostCapabilities(hostId)
            RemoteFileTransfer.clearHostCache(app, hostId)
            runCatching { PeerClient.disconnectHost(hostId) }
            hostStore.removeHost(hostId)
            resetHomeAndSearchStateForHostSwitch()
            if (hostStore.currentHosts().isEmpty()) {
                SbRelayForegroundService.stop(app)
                _route.value = SbRoute.Pairing
            } else {
                SbRelayForegroundService.startOrSync(app)
                _route.value = SbRoute.Home
                refreshHome()
            }
        }
    }

    fun selectWorkspace(workspaceId: String?) {
        _homeState.update {
            it.copy(
                selectedWorkspaceId = workspaceId,
                nextCursor = null,
                hasMore = false,
                attentionNextCursor = null,
                attentionHasMore = false,
            )
        }
        // Workspace switch requires refreshing workspace-scoped capabilities too (`P1-R2-11`)!
        refreshHome()
    }

    fun selectHarnessFilter(harness: String?) {
        _homeState.update { it.copy(selectedHarness = harness, nextCursor = null, hasMore = false) }
        refreshThreadsOnly()
    }

    fun selectHomeBoardMode(mode: HomeBoardMode) {
        if (_homeState.value.boardMode == mode) return
        _homeState.update {
            it.copy(
                boardMode = mode,
                boardScope = if (it.boardScope == HomeBoardScope.ATTENTION) HomeBoardScope.ALL else it.boardScope,
                nextCursor = null,
                hasMore = false,
            )
        }
        refreshThreadsOnly()
    }

    fun selectHomeBoardScope(scope: HomeBoardScope) {
        if (_homeState.value.boardScope == scope) return
        _homeState.update {
            it.copy(
                boardScope = scope,
                nextCursor = null,
                hasMore = false,
            )
        }
        if (scope == HomeBoardScope.ATTENTION) {
            refreshAttentionList()
        } else {
            refreshThreadsOnly()
        }
    }

    fun setAttentionAllWorkspaces(allWorkspaces: Boolean) {
        if (_homeState.value.attentionAllWorkspaces == allWorkspaces) return
        _homeState.update {
            it.copy(
                attentionAllWorkspaces = allWorkspaces,
                attentionNextCursor = null,
                attentionHasMore = false,
            )
        }
        refreshAttentionList()
    }

    fun resetHomeFilters() {
        val wsChanged = _homeState.value.selectedWorkspaceId != null
        _homeState.update {
            it.copy(
                selectedWorkspaceId = null,
                selectedHarness = null,
                boardMode = HomeBoardMode.MAIN,
                boardScope = HomeBoardScope.ALL,
                nextCursor = null,
                hasMore = false,
            )
        }
        if (wsChanged) refreshHome() else refreshThreadsOnly()
    }

    private data class AttentionQueryKey(
        val hostId: String,
        val workspaceId: String?,
    )

    private fun currentAttentionQueryKey(): AttentionQueryKey {
        val st = _homeState.value
        return AttentionQueryKey(
            hostId = selectedHostId.value.orEmpty(),
            workspaceId = if (st.attentionAllWorkspaces) null else st.selectedWorkspaceId,
        )
    }

    fun refreshHome() {
        val hostId = selectedHostId.value ?: return
        val host = hostStore.findHost(hostId)
        homeRefreshJob?.cancel()
        homeLoadMoreJob?.cancel()
        attentionRefreshJob?.cancel()
        attentionLoadMoreJob?.cancel()
        val gen = homeRefreshCounter.incrementAndGet()
        val attnGen = attentionRefreshCounter.incrementAndGet()
        _homeState.update { it.copy(isRefreshing = true, errorMessage = null, capabilitiesError = null) }

        homeRefreshJob = viewModelScope.launch {
            runCatching {
                PeerClient.ensureInitialized(app)
                val status = runCatching { PeerClient.hostConnectionStatus(hostId) }.getOrNull()
                if (status?.connected != true && host != null) {
                    PeerClient.connectHost(host)
                }
                val workspaces = PeerClient.listSharedWorkspaces(hostId)
                val selectedWs = _homeState.value.selectedWorkspaceId
                    ?.takeIf { id -> workspaces.any { it.sharedWorkspaceId == id } }
                val capsResult = runCatching { PeerClient.getCapabilities(hostId, selectedWs) }
                val caps = capsResult.getOrNull()
                val capsErr = capsResult.exceptionOrNull()?.message

                if (caps == null) {
                    return@runCatching HomeRefreshBundle(
                        workspaces = workspaces,
                        selectedWorkspaceId = selectedWs,
                        caps = null,
                        capsError = capsErr ?: "获取主机能力配置失败，请重试",
                        mainPage = null,
                        boardPage = null,
                        attentionKey = AttentionQueryKey(hostId, selectedWs),
                        attentionPage = null,
                        attentionErr = null,
                    )
                }

                storeScopedCapabilities(hostId, selectedWs, caps)
                ensureThreadIndexSubscription(hostId, caps)

                val st = _homeState.value
                val boardPage = fetchBoardPage(
                    hostId = hostId,
                    caps = caps,
                    workspaceId = selectedWs,
                    harness = st.selectedHarness,
                    mode = st.boardMode,
                    scope = st.boardScope,
                    cursor = null,
                )
                val mainPage = if (st.boardMode == HomeBoardMode.MAIN && st.boardScope == HomeBoardScope.ALL && st.selectedHarness == null) {
                    boardPage
                } else {
                    runCatching {
                        fetchBoardPage(
                            hostId = hostId,
                            caps = caps,
                            workspaceId = selectedWs,
                            harness = null,
                            mode = HomeBoardMode.MAIN,
                            scope = HomeBoardScope.ALL,
                            cursor = null,
                        )
                    }.getOrNull()
                }
                val attnWs = if (st.attentionAllWorkspaces) null else selectedWs
                val attnKey = AttentionQueryKey(hostId, attnWs)
                val attnResult = runCatching {
                    fetchAttentionPage(hostId, caps, attnWs, cursor = null)
                }
                HomeRefreshBundle(
                    workspaces = workspaces,
                    selectedWorkspaceId = selectedWs,
                    caps = caps,
                    capsError = null,
                    mainPage = mainPage,
                    boardPage = boardPage,
                    attentionKey = attnKey,
                    attentionPage = attnResult.getOrNull(),
                    attentionErr = attnResult.exceptionOrNull()?.message,
                )
            }.onSuccess { bundle ->
                if (homeRefreshCounter.get() != gen || selectedHostId.value != hostId) return@onSuccess
                if (bundle.caps == null) {
                    _homeState.update {
                        it.copy(
                            workspaces = bundle.workspaces,
                            selectedWorkspaceId = bundle.selectedWorkspaceId,
                            capabilities = null,
                            capabilitiesError = bundle.capsError,
                            isRefreshing = false,
                            errorMessage = bundle.capsError,
                        )
                    }
                    return@onSuccess
                }
                val board = bundle.boardPage!!
                val main = bundle.mainPage
                val attn = bundle.attentionPage
                // P1-R2-05: Only write attention fields if attention generation & scope key still match!
                val canWriteAttention = attentionRefreshCounter.get() == attnGen &&
                    currentAttentionQueryKey() == bundle.attentionKey

                _homeState.update { st ->
                    val attnUpdate = if (canWriteAttention) {
                        val rows = if (bundle.attentionErr == null) attn?.rows.orEmpty() else emptyList()
                        val sameScopeAuthoritativeCount = if (bundle.attentionKey.workspaceId == bundle.selectedWorkspaceId) {
                            board.attentionCount ?: main?.attentionCount
                        } else null
                        val resolvedCount = sameScopeAuthoritativeCount ?: attn?.attentionCount ?: rows.size
                        val exact = sameScopeAuthoritativeCount != null ||
                            attn?.attentionCount != null ||
                            (bundle.attentionErr == null && attn?.hasMore != true)
                        st.copy(
                            attentionRows = rows,
                            attentionNextCursor = if (bundle.attentionErr == null) attn?.nextCursor else null,
                            attentionHasMore = bundle.attentionErr == null && attn?.hasMore == true,
                            attentionError = bundle.attentionErr,
                            attentionThreadCount = resolvedCount,
                            attentionCountIsExact = exact,
                        )
                    } else st

                    attnUpdate.copy(
                        workspaces = bundle.workspaces,
                        selectedWorkspaceId = bundle.selectedWorkspaceId,
                        capabilities = bundle.caps,
                        capabilitiesError = null,
                        mainRows = main?.rows ?: st.mainRows,
                        mainHasMore = main?.hasMore ?: st.mainHasMore,
                        indexRows = board.rows,
                        nextCursor = board.nextCursor,
                        hasMore = board.hasMore,
                        unclassifiedCount = board.unclassifiedCount ?: main?.unclassifiedCount ?: st.unclassifiedCount,
                        automationCount = board.automationCount ?: main?.automationCount ?: st.automationCount,
                        isLegacyHost = board.isLegacy,
                        isRefreshing = false,
                        isLoadingMore = false,
                        errorMessage = null,
                    )
                }
            }.onFailure { err ->
                if (homeRefreshCounter.get() != gen || selectedHostId.value != hostId) return@onFailure
                _homeState.update {
                    it.copy(isRefreshing = false, errorMessage = err.message ?: "刷新失败")
                }
            }
        }
    }

    fun refreshThreadsOnly(preserveLoadedPages: Boolean = false) {
        val hostId = selectedHostId.value ?: return
        val snapshot = _homeState.value
        val caps = snapshot.capabilities
        if (caps == null) {
            refreshHome()
            return
        }
        homeRefreshJob?.cancel()
        homeLoadMoreJob?.cancel()
        val gen = homeRefreshCounter.incrementAndGet()
        val attnWs = if (snapshot.attentionAllWorkspaces) null else snapshot.selectedWorkspaceId
        val attnKey = AttentionQueryKey(hostId, attnWs)
        val attnGen = attentionRefreshCounter.incrementAndGet()
        val targetPages = if (preserveLoadedPages && snapshot.indexRows.size > 50) {
            ((snapshot.indexRows.size + 49) / 50).coerceIn(1, MAX_PRESERVE_REFRESH_PAGES)
        } else 1
        val targetAttnPages = if (preserveLoadedPages && snapshot.attentionRows.size > 50) {
            ((snapshot.attentionRows.size + 49) / 50).coerceIn(1, MAX_PRESERVE_REFRESH_PAGES)
        } else 1

        _homeState.update { it.copy(isRefreshing = true, errorMessage = null) }

        homeRefreshJob = viewModelScope.launch {
            runCatching {
                val board = fetchBoardPagesMulti(
                    hostId = hostId,
                    caps = caps,
                    workspaceId = snapshot.selectedWorkspaceId,
                    harness = snapshot.selectedHarness,
                    mode = snapshot.boardMode,
                    scope = snapshot.boardScope,
                    pageCount = targetPages,
                )
                val main = if (snapshot.boardMode == HomeBoardMode.MAIN && snapshot.boardScope == HomeBoardScope.ALL && snapshot.selectedHarness == null) {
                    board
                } else {
                    null
                }
                val attnResult = runCatching {
                    fetchAttentionPagesMulti(hostId, caps, attnWs, pageCount = targetAttnPages)
                }
                Triple(board, main, attnResult)
            }.onSuccess { (board, main, attnResult) ->
                if (homeRefreshCounter.get() != gen || selectedHostId.value != hostId) return@onSuccess
                val attn = attnResult.getOrNull()
                val attnErr = attnResult.exceptionOrNull()?.message
                val canWriteAttention = attentionRefreshCounter.get() == attnGen &&
                    currentAttentionQueryKey() == attnKey

                _homeState.update { st ->
                    val attnUpdated = if (canWriteAttention) {
                        val rows = if (attnErr == null) attn?.rows.orEmpty() else emptyList()
                        val sameScopeAuthoritativeCount = if (attnKey.workspaceId == snapshot.selectedWorkspaceId) {
                            board.attentionCount
                        } else null
                        val resolvedCount = sameScopeAuthoritativeCount ?: attn?.attentionCount ?: rows.size
                        val exact = sameScopeAuthoritativeCount != null ||
                            attn?.attentionCount != null ||
                            (attnErr == null && attn?.hasMore != true)
                        st.copy(
                            attentionRows = rows,
                            attentionNextCursor = if (attnErr == null) attn?.nextCursor else null,
                            attentionHasMore = attnErr == null && attn?.hasMore == true,
                            attentionError = attnErr,
                            attentionThreadCount = resolvedCount,
                            attentionCountIsExact = exact,
                        )
                    } else st

                    attnUpdated.copy(
                        mainRows = main?.rows ?: st.mainRows,
                        mainHasMore = main?.hasMore ?: st.mainHasMore,
                        indexRows = board.rows,
                        nextCursor = board.nextCursor,
                        hasMore = board.hasMore,
                        unclassifiedCount = board.unclassifiedCount ?: st.unclassifiedCount,
                        automationCount = board.automationCount ?: st.automationCount,
                        isLegacyHost = board.isLegacy,
                        isRefreshing = false,
                        isLoadingMore = false,
                        errorMessage = null,
                    )
                }
            }.onFailure { err ->
                if (homeRefreshCounter.get() != gen || selectedHostId.value != hostId) return@onFailure
                _homeState.update { it.copy(isRefreshing = false, errorMessage = err.message) }
            }
        }
    }

    private suspend fun fetchBoardPagesMulti(
        hostId: String,
        caps: RemoteCapabilities,
        workspaceId: String?,
        harness: String?,
        mode: HomeBoardMode,
        scope: HomeBoardScope,
        pageCount: Int,
    ): BoardPageFetchResult {
        var cursor: String? = null
        val rows = mutableListOf<RemoteThreadIndexRow>()
        val seen = HashSet<ThreadKey>()
        var last: BoardPageFetchResult? = null
        var firstMeta: BoardPageFetchResult? = null
        for (i in 0 until pageCount.coerceAtLeast(1)) {
            val page = fetchBoardPage(hostId, caps, workspaceId, harness, mode, scope, cursor)
            if (firstMeta == null) firstMeta = page
            last = page
            for (r in page.rows) {
                if (seen.add(r.key)) rows.add(r)
            }
            if (!page.hasMore || page.nextCursor.isNullOrBlank()) break
            cursor = page.nextCursor
        }
        val meta = firstMeta!!
        val tail = last!!
        return BoardPageFetchResult(
            rows = rows,
            attentionCount = meta.attentionCount,
            unclassifiedCount = meta.unclassifiedCount,
            automationCount = meta.automationCount,
            nextCursor = tail.nextCursor,
            hasMore = tail.hasMore,
            isLegacy = tail.isLegacy,
        )
    }

    private suspend fun fetchAttentionPagesMulti(
        hostId: String,
        caps: RemoteCapabilities,
        workspaceId: String?,
        pageCount: Int,
    ): BoardPageFetchResult {
        var cursor: String? = null
        val rows = mutableListOf<RemoteThreadIndexRow>()
        val seen = HashSet<ThreadKey>()
        var last: BoardPageFetchResult? = null
        var firstMeta: BoardPageFetchResult? = null
        for (i in 0 until pageCount.coerceAtLeast(1)) {
            val page = fetchAttentionPage(hostId, caps, workspaceId, cursor)
            if (firstMeta == null) firstMeta = page
            last = page
            for (r in page.rows) {
                if (seen.add(r.key)) rows.add(r)
            }
            if (!page.hasMore || page.nextCursor.isNullOrBlank()) break
            cursor = page.nextCursor
        }
        val meta = firstMeta!!
        val tail = last!!
        return BoardPageFetchResult(
            rows = rows,
            attentionCount = meta.attentionCount,
            unclassifiedCount = meta.unclassifiedCount,
            automationCount = meta.automationCount,
            nextCursor = tail.nextCursor,
            hasMore = tail.hasMore,
            isLegacy = tail.isLegacy,
        )
    }

    fun loadMoreHomeThreads() {
        val hostId = selectedHostId.value ?: return
        val snapshot = _homeState.value
        val caps = snapshot.capabilities ?: return
        val cursor = snapshot.nextCursor ?: return
        if (!snapshot.hasMore || snapshot.isLoadingMore || snapshot.isRefreshing) return

        val expectedKey = HomeQueryKey(
            hostId = hostId,
            workspaceId = snapshot.selectedWorkspaceId,
            harness = snapshot.selectedHarness,
            mode = snapshot.boardMode,
            scope = snapshot.boardScope,
        )
        val gen = homeRefreshCounter.get()
        homeLoadMoreJob?.cancel()
        _homeState.update { it.copy(isLoadingMore = true) }

        homeLoadMoreJob = viewModelScope.launch {
            runCatching {
                fetchBoardPage(
                    hostId = hostId,
                    caps = caps,
                    workspaceId = snapshot.selectedWorkspaceId,
                    harness = snapshot.selectedHarness,
                    mode = snapshot.boardMode,
                    scope = snapshot.boardScope,
                    cursor = cursor,
                )
            }.onSuccess { pageData ->
                val cur = _homeState.value
                val curKey = HomeQueryKey(
                    hostId = selectedHostId.value.orEmpty(),
                    workspaceId = cur.selectedWorkspaceId,
                    harness = cur.selectedHarness,
                    mode = cur.boardMode,
                    scope = cur.boardScope,
                )
                if (homeRefreshCounter.get() != gen || curKey != expectedKey) return@onSuccess
                _homeState.update { st ->
                    val existingKeys = st.indexRows.map { it.key }.toSet()
                    val merged = st.indexRows + pageData.rows.filterNot { it.key in existingKeys }
                    val isMainUnfiltered = st.boardMode == HomeBoardMode.MAIN &&
                        st.boardScope == HomeBoardScope.ALL &&
                        st.selectedHarness == null
                    st.copy(
                        mainRows = if (isMainUnfiltered) merged else st.mainRows,
                        mainHasMore = if (isMainUnfiltered) pageData.hasMore else st.mainHasMore,
                        indexRows = merged,
                        nextCursor = pageData.nextCursor,
                        hasMore = pageData.hasMore,
                        isLoadingMore = false,
                    )
                }
            }.onFailure { err ->
                if (homeRefreshCounter.get() != gen || selectedHostId.value != hostId) return@onFailure
                _homeState.update { it.copy(isLoadingMore = false, errorMessage = err.message) }
            }
        }
    }

    fun refreshAttentionList() {
        val hostId = selectedHostId.value ?: return
        val snapshot = _homeState.value
        val caps = snapshot.capabilities ?: run {
            refreshHome()
            return
        }
        val wsId = if (snapshot.attentionAllWorkspaces) null else snapshot.selectedWorkspaceId
        val expectedKey = AttentionQueryKey(hostId, wsId)
        attentionRefreshJob?.cancel()
        attentionLoadMoreJob?.cancel()
        val gen = attentionRefreshCounter.incrementAndGet()
        _homeState.update { it.copy(attentionIsLoading = true, attentionError = null) }

        attentionRefreshJob = viewModelScope.launch {
            runCatching {
                fetchAttentionPage(hostId, caps, wsId, cursor = null)
            }.onSuccess { page ->
                if (attentionRefreshCounter.get() != gen || currentAttentionQueryKey() != expectedKey) {
                    return@onSuccess
                }
                _homeState.update { st ->
                    // P1-R2-05: Never overwrite exact total with partial 50-row count when `hasMore == true`!
                    val resolvedCount = page.attentionCount ?: page.rows.size
                    val exact = page.attentionCount != null || !page.hasMore
                    st.copy(
                        attentionRows = page.rows,
                        attentionNextCursor = page.nextCursor,
                        attentionHasMore = page.hasMore,
                        attentionThreadCount = resolvedCount,
                        attentionCountIsExact = exact,
                        attentionIsLoading = false,
                        attentionIsLoadingMore = false,
                        attentionError = null,
                    )
                }
            }.onFailure { err ->
                if (attentionRefreshCounter.get() != gen || currentAttentionQueryKey() != expectedKey) {
                    return@onFailure
                }
                _homeState.update {
                    it.copy(
                        attentionRows = emptyList(),
                        attentionNextCursor = null,
                        attentionHasMore = false,
                        attentionIsLoading = false,
                        attentionError = err.message ?: "加载待处理会话失败",
                    )
                }
            }
        }
    }

    fun loadMoreAttentionThreads() {
        val hostId = selectedHostId.value ?: return
        val snapshot = _homeState.value
        val caps = snapshot.capabilities ?: return
        val cursor = snapshot.attentionNextCursor ?: return
        if (!snapshot.attentionHasMore || snapshot.attentionIsLoadingMore || snapshot.attentionIsLoading) return
        val wsId = if (snapshot.attentionAllWorkspaces) null else snapshot.selectedWorkspaceId
        val expectedKey = AttentionQueryKey(hostId, wsId)
        val gen = attentionRefreshCounter.get()
        attentionLoadMoreJob?.cancel()
        _homeState.update { it.copy(attentionIsLoadingMore = true) }

        attentionLoadMoreJob = viewModelScope.launch {
            runCatching {
                fetchAttentionPage(hostId, caps, wsId, cursor = cursor)
            }.onSuccess { page ->
                if (attentionRefreshCounter.get() != gen || currentAttentionQueryKey() != expectedKey) {
                    return@onSuccess
                }
                _homeState.update { st ->
                    val existing = st.attentionRows.map { it.key }.toSet()
                    val merged = st.attentionRows + page.rows.filterNot { it.key in existing }
                    val exact = st.attentionCountIsExact || !page.hasMore
                    val nextCount = when {
                        page.attentionCount != null -> page.attentionCount
                        !st.attentionCountIsExact -> merged.size
                        else -> maxOf(st.attentionThreadCount, merged.size)
                    }
                    st.copy(
                        attentionRows = merged,
                        attentionNextCursor = page.nextCursor,
                        attentionHasMore = page.hasMore,
                        attentionThreadCount = nextCount,
                        attentionCountIsExact = exact,
                        attentionIsLoadingMore = false,
                    )
                }
            }.onFailure { err ->
                if (attentionRefreshCounter.get() != gen || currentAttentionQueryKey() != expectedKey) {
                    return@onFailure
                }
                _homeState.update {
                    it.copy(attentionIsLoadingMore = false, attentionError = err.message ?: "加载更多待处理失败")
                }
            }
        }
    }

    private data class HomeQueryKey(
        val hostId: String,
        val workspaceId: String?,
        val harness: String?,
        val mode: HomeBoardMode,
        val scope: HomeBoardScope,
    )

    private data class HomeRefreshBundle(
        val workspaces: List<RemoteSharedWorkspaceInfo>,
        val selectedWorkspaceId: String?,
        val caps: RemoteCapabilities?,
        val capsError: String?,
        val mainPage: BoardPageFetchResult?,
        val boardPage: BoardPageFetchResult?,
        val attentionKey: AttentionQueryKey,
        val attentionPage: BoardPageFetchResult?,
        val attentionErr: String?,
    )

    private data class BoardPageFetchResult(
        val rows: List<RemoteThreadIndexRow>,
        val attentionCount: Int?,
        val unclassifiedCount: Int?,
        val automationCount: Int?,
        val nextCursor: String?,
        val hasMore: Boolean,
        val isLegacy: Boolean,
    )

    private suspend fun fetchBoardPage(
        hostId: String,
        caps: RemoteCapabilities,
        workspaceId: String?,
        harness: String?,
        mode: HomeBoardMode,
        scope: HomeBoardScope,
        cursor: String?,
    ): BoardPageFetchResult {
        if (caps.supportsThreadIndex) {
            try {
                val (view, originGroup) = when (mode) {
                    HomeBoardMode.MAIN -> ThreadIndexView.MAIN to null
                    HomeBoardMode.ALL -> ThreadIndexView.ALL to null
                    HomeBoardMode.AUTOMATION -> ThreadIndexView.ALL to ThreadOriginGroup.AUTOMATION
                    HomeBoardMode.UNCLASSIFIED -> ThreadIndexView.ALL to ThreadOriginGroup.UNCLASSIFIED
                    HomeBoardMode.DELEGATED -> ThreadIndexView.ALL to ThreadOriginGroup.DELEGATED
                }
                val statusFilter = if (scope == HomeBoardScope.RUNNING) ThreadStatusFilter.RUNNING else null
                val res = PeerClient.listThreadIndex(
                    hostId = hostId,
                    view = view,
                    sharedWorkspaceId = workspaceId,
                    originGroup = originGroup,
                    status = statusFilter,
                    harness = harness,
                    cursor = cursor,
                    limit = 50,
                )
                return BoardPageFetchResult(
                    rows = res.rows,
                    attentionCount = res.attentionThreadCount,
                    unclassifiedCount = res.unclassifiedCount,
                    automationCount = res.automationCount,
                    nextCursor = res.nextCursor,
                    hasMore = res.hasMore && !res.nextCursor.isNullOrBlank(),
                    isLegacy = false,
                )
            } catch (err: PeerBridgeException) {
                if (err.code != "unknown_method") throw err
            }
        }

        return fetchLegacyFilteredBoardPage(
            hostId = hostId,
            workspaceId = workspaceId,
            harness = harness,
            mode = mode,
            scope = scope,
            startCursor = cursor,
        )
    }

    private suspend fun fetchAttentionPage(
        hostId: String,
        caps: RemoteCapabilities,
        workspaceId: String?,
        cursor: String?,
    ): BoardPageFetchResult {
        if (caps.supportsThreadIndex) {
            try {
                val res = PeerClient.listThreadIndex(
                    hostId = hostId,
                    view = ThreadIndexView.ATTENTION,
                    sharedWorkspaceId = workspaceId,
                    cursor = cursor,
                    limit = 50,
                )
                return BoardPageFetchResult(
                    rows = res.rows,
                    attentionCount = res.attentionThreadCount,
                    unclassifiedCount = res.unclassifiedCount,
                    automationCount = res.automationCount,
                    nextCursor = res.nextCursor,
                    hasMore = res.hasMore && !res.nextCursor.isNullOrBlank(),
                    isLegacy = false,
                )
            } catch (err: PeerBridgeException) {
                if (err.code != "unknown_method") throw err
            }
        }

        return fetchLegacyFilteredBoardPage(
            hostId = hostId,
            workspaceId = workspaceId,
            harness = null,
            mode = HomeBoardMode.ALL,
            scope = HomeBoardScope.ATTENTION,
            startCursor = cursor,
        )
    }

    private suspend fun fetchLegacyFilteredBoardPage(
        hostId: String,
        workspaceId: String?,
        harness: String?,
        mode: HomeBoardMode,
        scope: HomeBoardScope,
        startCursor: String?,
    ): BoardPageFetchResult {
        val collected = mutableListOf<RemoteThreadIndexRow>()
        val seenKeys = HashSet<ThreadKey>()
        var nextCursor = startCursor
        var hasMore = true

        for (pageIdx in 0 until MAX_LEGACY_FILL_PAGES) {
            val legacy = PeerClient.listThreads(
                hostId = hostId,
                sharedWorkspaceId = workspaceId,
                cursor = nextCursor,
                limit = 50,
            )
            val allDistinct = legacy.threads.distinctBy { it.key }
            val childrenByParentId = allDistinct
                .filter { !it.parentThreadId.isNullOrBlank() }
                .groupBy { it.parentThreadId!! }

            val mapped = allDistinct.map { summary ->
                val knownKids = childrenByParentId[summary.threadId].orEmpty()
                val rollup = legacy.threadRollups[summary.threadId]
                RemoteThreadIndexRow(
                    summary = summary,
                    creationOrigin = rollup?.creationOrigin ?: "unknown",
                    isDelegated = rollup?.isDelegated ?: summary.isMarkedDelegated,
                    directChildCount = rollup?.directChildCount ?: knownKids.size.takeIf { it > 0 },
                    childCount = rollup?.childCount ?: knownKids.size.takeIf { it > 0 },
                    runningChildCount = rollup?.runningChildCount
                        ?: knownKids.count { it.state.isRunning }.takeIf { knownKids.isNotEmpty() },
                    attentionChildCount = rollup?.attentionChildCount
                        ?: knownKids.count { it.selfNeedsAttention }.takeIf { knownKids.isNotEmpty() },
                    automationRunCount = rollup?.automationRunCount ?: 0,
                )
            }

            val filtered = mapped.filter { row ->
                val modeMatch = when (mode) {
                    HomeBoardMode.MAIN -> !row.isDelegated
                    HomeBoardMode.DELEGATED -> row.isDelegated
                    HomeBoardMode.ALL, HomeBoardMode.AUTOMATION, HomeBoardMode.UNCLASSIFIED -> true
                }
                val harnessMatch = harness.isNullOrBlank() || row.summary.harness.equals(harness, ignoreCase = true)
                val scopeMatch = when (scope) {
                    HomeBoardScope.ALL -> true
                    HomeBoardScope.RUNNING -> row.hasAnyRunning
                    // P1-R2-11: Legacy ATTENTION strictly includes threads that themselves need attention!
                    HomeBoardScope.ATTENTION -> row.selfNeedsAttention
                }
                modeMatch && harnessMatch && scopeMatch
            }

            for (row in filtered) {
                if (seenKeys.add(row.key)) {
                    collected.add(row)
                }
            }

            nextCursor = legacy.nextCursor
            hasMore = legacy.hasMore && !nextCursor.isNullOrBlank()
            if (!hasMore || collected.size >= LEGACY_TARGET_PAGE_FILL) break
        }

        return BoardPageFetchResult(
            rows = collected,
            attentionCount = if (scope == HomeBoardScope.ATTENTION && !hasMore) collected.size else null,
            unclassifiedCount = 0,
            automationCount = 0,
            nextCursor = if (hasMore) nextCursor else null,
            hasMore = hasMore,
            isLegacy = true,
        )
    }

    // -----------------------------------------------------------------------
    // Isolated Search with Legacy Multi-Page Fill (`P1-R2-11`)
    // -----------------------------------------------------------------------

    fun updateSearchQuery(query: String) {
        _searchState.update { it.copy(query = query, nextCursor = null, hasMore = false) }
        scheduleSearch()
    }

    fun updateSearchFilters(
        harness: String? = _searchState.value.selectedHarness,
        workspaceId: String? = _searchState.value.selectedWorkspaceId,
    ) {
        _searchState.update {
            it.copy(
                selectedHarness = harness,
                selectedWorkspaceId = workspaceId,
                nextCursor = null,
                hasMore = false,
            )
        }
        scheduleSearch()
    }

    fun clearSearchFilters() {
        searchDebounceJob?.cancel()
        searchLoadMoreJob?.cancel()
        searchRefreshCounter.incrementAndGet()
        _searchState.value = SearchUiState()
    }

    private fun scheduleSearch() {
        searchDebounceJob?.cancel()
        searchLoadMoreJob?.cancel()
        val st = _searchState.value
        val phrase = st.query.trim()
        if (phrase.isEmpty() && st.selectedHarness == null && st.selectedWorkspaceId == null) {
            searchRefreshCounter.incrementAndGet()
            _searchState.update {
                it.copy(
                    results = emptyList(),
                    nextCursor = null,
                    hasMore = false,
                    isSearching = false,
                    isLoadingMore = false,
                    errorMessage = null,
                )
            }
            return
        }
        searchDebounceJob = viewModelScope.launch {
            delay(300L)
            executeSearch(cursor = null)
        }
    }

    fun loadMoreSearch() {
        val st = _searchState.value
        val cursor = st.nextCursor ?: return
        if (!st.hasMore || st.isSearching || st.isLoadingMore) return
        searchLoadMoreJob?.cancel()
        searchLoadMoreJob = viewModelScope.launch {
            executeSearch(cursor = cursor)
        }
    }

    private suspend fun executeSearch(cursor: String?) {
        val hostId = selectedHostId.value ?: return
        val st = _searchState.value
        val phrase = st.query.trim()
        val harness = st.selectedHarness
        val workspaceId = st.selectedWorkspaceId
        val gen = if (cursor == null) searchRefreshCounter.incrementAndGet() else searchRefreshCounter.get()

        if (cursor == null) {
            _searchState.update { it.copy(isSearching = true, isLoadingMore = false, errorMessage = null) }
        } else {
            _searchState.update { it.copy(isLoadingMore = true, errorMessage = null) }
        }

        val caps = getCachedCapabilities(hostId, workspaceId) ?: _homeState.value.capabilities
        runCatching {
            if (caps?.supportsThreadIndex == true) {
                val res = PeerClient.listThreadIndex(
                    hostId = hostId,
                    view = ThreadIndexView.ALL,
                    sharedWorkspaceId = workspaceId,
                    search = phrase.takeIf { it.isNotEmpty() },
                    harness = harness,
                    cursor = cursor,
                    limit = 50,
                )
                Triple(res.rows, res.nextCursor, res.hasMore && !res.nextCursor.isNullOrBlank())
            } else {
                // P1-R2-11: Loop legacy search pages when harness client-filter yields sparse/empty first page!
                val collected = mutableListOf<RemoteThreadIndexRow>()
                val seen = HashSet<ThreadKey>()
                var nextCur = cursor
                var more = true
                for (p in 0 until MAX_LEGACY_FILL_PAGES) {
                    val legacy = PeerClient.listThreads(
                        hostId = hostId,
                        sharedWorkspaceId = workspaceId,
                        search = phrase.takeIf { it.isNotEmpty() },
                        cursor = nextCur,
                        limit = 50,
                    )
                    val matched = legacy.threads
                        .filter { harness == null || it.harness.equals(harness, ignoreCase = true) }
                        .map { RemoteThreadIndexRow(summary = it, isDelegated = it.isMarkedDelegated) }
                    for (r in matched) {
                        if (seen.add(r.key)) collected.add(r)
                    }
                    nextCur = legacy.nextCursor
                    more = legacy.hasMore && !nextCur.isNullOrBlank()
                    if (!more || collected.size >= LEGACY_TARGET_PAGE_FILL || harness == null) break
                }
                Triple(collected, if (more) nextCur else null, more)
            }
        }.onSuccess { (rows, nextCursor, hasMore) ->
            val cur = _searchState.value
            if (searchRefreshCounter.get() != gen ||
                selectedHostId.value != hostId ||
                cur.query.trim() != phrase ||
                cur.selectedHarness != harness ||
                cur.selectedWorkspaceId != workspaceId
            ) {
                return@onSuccess
            }
            _searchState.update { s ->
                val merged = if (cursor == null) {
                    rows
                } else {
                    val existing = s.results.map { it.key }.toSet()
                    s.results + rows.filterNot { it.key in existing }
                }
                s.copy(
                    results = merged,
                    nextCursor = nextCursor,
                    hasMore = hasMore,
                    isSearching = false,
                    isLoadingMore = false,
                    errorMessage = null,
                )
            }
        }.onFailure { err ->
            if (searchRefreshCounter.get() != gen || selectedHostId.value != hostId) return@onFailure
            _searchState.update {
                it.copy(
                    isSearching = false,
                    isLoadingMore = false,
                    errorMessage = err.message ?: "搜索失败",
                )
            }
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
        val caps = getCachedCapabilities(hostId, sharedWorkspaceId) ?: _homeState.value.capabilities
        if (caps?.canCreateAndSend != true) {
            showToast("当前主机未授予新建并发送会话的权限", SbToastKind.Warning)
            return
        }
        val cleanPrompt = firstPrompt.trim()
        if (cleanPrompt.isEmpty()) return
        val creationIntent = if (caps.supportsCreationIntent) "interactive" else null
        createThreadJob?.cancel()
        _homeState.update { it.copy(isCreatingThread = true, errorMessage = null) }
        createThreadJob = viewModelScope.launch {
            runCatching {
                PeerClient.createThread(
                    hostId = hostId,
                    sharedWorkspaceId = sharedWorkspaceId,
                    harness = harness,
                    firstPrompt = cleanPrompt,
                    modelId = modelId,
                    thinkingLevel = thinkingLevel,
                    creationIntent = creationIntent,
                )
            }.onSuccess { created ->
                if (selectedHostId.value != hostId) return@onSuccess
                _homeState.update { it.copy(isCreatingThread = false) }
                if (_route.value is SbRoute.Home) {
                    openThread(
                        hostId = created.hostId,
                        threadId = created.threadId,
                        sharedWorkspaceId = created.sharedWorkspaceId,
                    )
                }
            }.onFailure { err ->
                if (selectedHostId.value != hostId) return@onFailure
                _homeState.update {
                    it.copy(isCreatingThread = false, errorMessage = err.message ?: "新建会话失败")
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Thread Detail, Single-Flight Subscription, Ancestry & Pending/Anchor Restore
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
        closeSubSessionsSheet()
        activeThreadSubscribeJob?.cancel()
        transcriptRecoveryJob?.cancel()
        filesGen.incrementAndGet()
        filesDirReqGen.incrementAndGet()
        changesReqGen.incrementAndGet()
        filesDirJob?.cancel()
        changesJob?.cancel()
        unsubscribeActiveIfAny()

        transcriptBySeq.clear()
        isSnapshotReady = false
        pendingSubBuffer = null

        val openGen = openGenerationCounter.incrementAndGet()
        val initialStack = knownStack?.takeIf { it.isNotEmpty() }
            ?: listOf(ThreadRef(hostId, threadId, sharedWorkspaceId, knownTitle))

        val seedRootId = initialStack.first().threadId
        val seededRollup = _homeState.value.mainRows.firstOrNull {
            it.summary.hostId == hostId && it.summary.threadId == seedRootId
        }

        persistActiveDetailRoute(hostId, threadId, sharedWorkspaceId)
        _route.value = SbRoute.ThreadDetail(hostId, threadId, sharedWorkspaceId)
        _threadState.value = ThreadDetailUiState(
            hostId = hostId,
            threadId = threadId,
            sharedWorkspaceId = sharedWorkspaceId,
            detailStack = initialStack,
            pathComplete = true,
            pathLoadFailed = false,
            pathTruncatedAtLimit = false,
            isLoadingPath = true,
            rootRollup = seededRollup,
            isLoading = true,
            capabilities = getCachedCapabilities(hostId, sharedWorkspaceId),
        )
        _filesState.value = FilesDrawerState()
        SbNotificationHelper.cancelThreadActionNotifications(app, hostId, threadId)

        subscribeAndInstallThread(
            hostId = hostId,
            threadId = threadId,
            sharedWorkspaceId = sharedWorkspaceId,
            afterSeq = null,
            openGen = openGen,
            isInitialOpen = true,
            allowFullFallbackRetry = false,
        )
    }

    private fun resubscribeActiveThread(
        hostId: String,
        threadId: String,
        sharedWorkspaceId: String?,
        afterSeq: Long?,
        allowFullFallbackRetry: Boolean = true,
    ) {
        val openGen = openGenerationCounter.get()
        subscribeAndInstallThread(
            hostId = hostId,
            threadId = threadId,
            sharedWorkspaceId = sharedWorkspaceId,
            afterSeq = afterSeq,
            openGen = openGen,
            isInitialOpen = false,
            allowFullFallbackRetry = allowFullFallbackRetry,
        )
    }

    /**
     * P1-R2-02: Single-flight, per-request isolated thread subscription handover!
     * - Allocates a unique `reqGen` + dedicated `PendingStreamBuffer`.
     * - Stages snapshot & multi-page `has_newer` catch-up into a local map BEFORE touching shared state.
     * - Checks `(openGen, reqGen, hostId, threadId)` after EVERY suspension point and BEFORE committing.
     * - Cleanly unsubscribes any orphaned subscription if superseded or if catch-up fails.
     */
    private fun subscribeAndInstallThread(
        hostId: String,
        threadId: String,
        sharedWorkspaceId: String?,
        afterSeq: Long?,
        openGen: Long,
        isInitialOpen: Boolean,
        allowFullFallbackRetry: Boolean,
    ) {
        activeThreadSubscribeJob?.cancel()
        transcriptRecoveryJob?.cancel()

        val reqGen = threadSubscribeReqGen.incrementAndGet()
        val oldSubId = _threadState.value.subscriptionId
        val oldEpoch = _threadState.value.connectionEpoch.takeIf { it > 0L }
        val localBuffer = PendingStreamBuffer()
        pendingSubBuffer = reqGen to localBuffer
        isSnapshotReady = false

        fun isCurrentRequest(): Boolean =
            openGenerationCounter.get() == openGen &&
                threadSubscribeReqGen.get() == reqGen &&
                _threadState.value.hostId == hostId &&
                _threadState.value.threadId == threadId

        activeThreadSubscribeJob = viewModelScope.launch {
            var createdSub: SubscribeThreadResult? = null
            var committed = false
            try {
                PeerClient.ensureInitialized(app)
                val host = hostStore.findHost(hostId)
                val status = runCatching { PeerClient.hostConnectionStatus(hostId) }.getOrNull()
                if (status?.connected != true && host != null) {
                    PeerClient.connectHost(host)
                }
                if (!isCurrentRequest()) return@launch

                val sub = PeerClient.subscribeThread(
                    hostId = hostId,
                    threadId = threadId,
                    sharedWorkspaceId = sharedWorkspaceId,
                    afterSeq = afterSeq,
                    tailLimit = 60,
                )
                createdSub = sub
                if (!isCurrentRequest()) {
                    cleanupOrphanSub(hostId, sub)
                    createdSub = null
                    return@launch
                }

                // Stage into a local map so failure/switch NEVER pollutes shared `transcriptBySeq`!
                val stagedMap = TreeMap<Long, SequencedTranscriptItem>()
                if (afterSeq != null) {
                    stagedMap.putAll(transcriptBySeq)
                }
                sub.snapshot.items.forEach { stagedMap[it.itemSeq] = it }

                if (sub.snapshot.hasNewer) {
                    val caughtUp = catchUpNewerPagesIntoMap(
                        hostId = hostId,
                        threadId = threadId,
                        sharedWorkspaceId = sub.thread.sharedWorkspaceId,
                        startLatestSeq = sub.snapshot.latestSeq ?: stagedMap.lastKeyOrNull(),
                        targetMap = stagedMap,
                        isStillValid = ::isCurrentRequest,
                    )
                    if (!isCurrentRequest()) {
                        cleanupOrphanSub(hostId, sub)
                        createdSub = null
                        return@launch
                    }
                    if (!caughtUp) {
                        // Catch-up failed or exhausted 20-page limit: NEVER enter ready state with a missing gap!
                        cleanupOrphanSub(hostId, sub)
                        createdSub = null
                        if (afterSeq != null && allowFullFallbackRetry) {
                            resubscribeActiveThread(
                                hostId = hostId,
                                threadId = threadId,
                                sharedWorkspaceId = sub.thread.sharedWorkspaceId,
                                afterSeq = null,
                                allowFullFallbackRetry = false,
                            )
                        } else {
                            _threadState.update { st ->
                                if (st.hostId == hostId && st.threadId == threadId) {
                                    st.copy(
                                        isLoading = false,
                                        errorMessage = "会话增量追平失败，请重试刷新",
                                    )
                                } else st
                            }
                        }
                        return@launch
                    }
                }

                // Fetch workspace-scoped capabilities on initial open (or if missing for this workspace)
                val resolvedWsId = sub.thread.sharedWorkspaceId
                var freshCaps: RemoteCapabilities? = getCachedCapabilities(hostId, resolvedWsId)
                var freshCapsErr: String? = null
                if (isInitialOpen || freshCaps == null) {
                    val capsRes = runCatching { PeerClient.getCapabilities(hostId, resolvedWsId) }
                    if (!isCurrentRequest()) {
                        cleanupOrphanSub(hostId, sub)
                        createdSub = null
                        return@launch
                    }
                    freshCaps = capsRes.getOrNull()
                    freshCapsErr = capsRes.exceptionOrNull()?.message
                    if (freshCaps != null) {
                        storeScopedCapabilities(hostId, resolvedWsId, freshCaps)
                    }
                }

                // FINAL atomic validity check right before committing state!
                if (!isCurrentRequest()) {
                    cleanupOrphanSub(hostId, sub)
                    createdSub = null
                    return@launch
                }

                if (oldSubId != null && oldSubId != sub.subscriptionId) {
                    cleanupScope.launch {
                        runCatching { PeerClient.unsubscribeThread(hostId, oldSubId, oldEpoch) }
                    }
                }

                transcriptBySeq.clear()
                transcriptBySeq.putAll(stagedMap)
                persistActiveDetailRoute(hostId, threadId, resolvedWsId)

                _threadState.update { st ->
                    val updatedStack = st.detailStack.map { ref ->
                        if (ref.hostId == hostId && ref.threadId == threadId) {
                            ref.copy(sharedWorkspaceId = resolvedWsId, title = sub.thread.title)
                        } else ref
                    }
                    st.copy(
                        sharedWorkspaceId = resolvedWsId,
                        subscriptionId = sub.subscriptionId,
                        connectionEpoch = sub.connectionEpoch,
                        summary = sub.thread,
                        detailStack = updatedStack,
                        items = transcriptBySeq.values.toList(),
                        pendingInteractions = sub.pendingInteractions,
                        hasMoreHistory = if (afterSeq == null) sub.snapshot.hasMore else st.hasMoreHistory,
                        isLoading = false,
                        errorMessage = null,
                        capabilities = freshCaps ?: st.capabilities,
                        capabilitiesError = if (freshCaps != null) null else freshCapsErr ?: st.capabilitiesError,
                    )
                }

                committed = true
                isSnapshotReady = true
                if (pendingSubBuffer?.first == reqGen) {
                    pendingSubBuffer = null
                }
                for (ev in localBuffer.events) {
                    val subMatches = ev.subscriptionId == 0L || ev.subscriptionId == sub.subscriptionId
                    val epochMatches = ev.connectionEpoch == 0L || sub.connectionEpoch == 0L || ev.connectionEpoch == sub.connectionEpoch
                    if (subMatches && epochMatches) {
                        applyThreadStreamEvent(ev)
                    }
                }
                if (localBuffer.overflowed) {
                    recoverLaggedTranscript(openGen)
                }

                if (sub.pendingInteractions.isNotEmpty()) {
                    launch { locateTailOutsidePendingInteractions(openGen, maxPages = MAX_LOCATE_PENDING_PAGES) }
                }

                // P1-R2-12: Restore saved itemSeq scroll anchor if reopening a previously scrolled thread!
                if (isInitialOpen) {
                    val savedAnchor = scrollAnchorsByThread[ThreadKey(hostId, threadId)]
                    if (savedAnchor?.anchorItemSeq != null) {
                        launch { restoreSavedScrollAnchorBySeq(openGen, savedAnchor) }
                    }
                }

                if (isInitialOpen) {
                    val effectiveCaps = freshCaps ?: _threadState.value.capabilities
                    if (effectiveCaps?.supportsThreadIndex == true) {
                        launch { loadThreadPath(hostId, threadId, openGen) }
                        launch { ensureThreadIndexSubscription(hostId, effectiveCaps) }
                    } else {
                        _threadState.update { it.copy(isLoadingPath = false) }
                    }
                }
            } catch (e: CancellationException) {
                createdSub?.let { if (!committed) cleanupOrphanSub(hostId, it) }
                throw e
            } catch (err: Throwable) {
                createdSub?.let { if (!committed) cleanupOrphanSub(hostId, it) }
                if (!isCurrentRequest()) return@launch
                if (pendingSubBuffer?.first == reqGen) {
                    pendingSubBuffer = null
                }
                if (isInitialOpen) {
                    _threadState.update {
                        it.copy(
                            isLoading = false,
                            isLoadingPath = false,
                            pathComplete = false,
                            pathLoadFailed = true,
                            errorMessage = err.message ?: "加载会话失败",
                        )
                    }
                } else {
                    isSnapshotReady = true
                }
            }
        }
    }

    private suspend fun catchUpNewerPagesIntoMap(
        hostId: String,
        threadId: String,
        sharedWorkspaceId: String?,
        startLatestSeq: Long?,
        targetMap: TreeMap<Long, SequencedTranscriptItem>,
        isStillValid: () -> Boolean,
    ): Boolean {
        var latestSeq = startLatestSeq ?: return false
        for (pageIdx in 0 until MAX_CATCHUP_PAGES) {
            if (!isStillValid()) return false
            val newerPage = try {
                PeerClient.loadTranscriptSnapshot(
                    hostId = hostId,
                    threadId = threadId,
                    sharedWorkspaceId = sharedWorkspaceId,
                    afterSeq = latestSeq,
                    limit = 80,
                )
            } catch (e: CancellationException) {
                throw e
            } catch (_: Throwable) {
                return false
            }
            if (!isStillValid()) return false
            newerPage.items.forEach { targetMap[it.itemSeq] = it }
            val nextLatest = newerPage.latestSeq ?: newerPage.items.maxOfOrNull { it.itemSeq }
            if (!newerPage.hasNewer) return true
            if (nextLatest == null || nextLatest == latestSeq) return false
            latestSeq = nextLatest
        }
        return false
    }

    private fun cleanupOrphanSub(hostId: String, sub: SubscribeThreadResult) {
        cleanupScope.launch {
            runCatching {
                PeerClient.unsubscribeThread(
                    hostId = hostId,
                    subscriptionId = sub.subscriptionId,
                    connectionEpoch = sub.connectionEpoch.takeIf { it > 0L },
                )
            }
        }
    }

    fun retryDetailCapabilities() {
        val detail = _threadState.value
        if (detail.hostId.isBlank()) return
        val gen = openGenerationCounter.get()
        val wsId = detail.sharedWorkspaceId
        viewModelScope.launch {
            runCatching { PeerClient.getCapabilities(detail.hostId, wsId) }
                .onSuccess { caps ->
                    if (openGenerationCounter.get() != gen || _threadState.value.threadId != detail.threadId) return@onSuccess
                    storeScopedCapabilities(detail.hostId, wsId, caps)
                    if (caps.supportsThreadIndex) {
                        launch { loadThreadPath(detail.hostId, detail.threadId, gen) }
                        launch { ensureThreadIndexSubscription(detail.hostId, caps) }
                    }
                }
                .onFailure { err ->
                    if (openGenerationCounter.get() != gen || _threadState.value.threadId != detail.threadId) return@onFailure
                    _threadState.update { it.copy(capabilitiesError = err.message ?: "获取权限配置失败") }
                }
        }
    }

    /**
     * P1-R2-12: Pulls older pages via `before_seq` until the saved `anchorItemSeq` is loaded into
     * `transcriptBySeq`, then exposes `anchorTargetSeq` + `anchorTargetOffset` for exact scroll restore!
     */
    private suspend fun restoreSavedScrollAnchorBySeq(
        expectedGen: Long,
        saved: ThreadScrollAnchor,
    ) {
        val targetSeq = saved.anchorItemSeq ?: return
        val detail = _threadState.value
        var hasMore = detail.hasMoreHistory
        var pages = 0
        while (hasMore && pages < MAX_ANCHOR_RESTORE_PAGES) {
            if (openGenerationCounter.get() != expectedGen) return
            val earliest = transcriptBySeq.firstKeyOrNull() ?: break
            if (targetSeq >= earliest) break
            val page = try {
                PeerClient.loadTranscriptSnapshot(
                    hostId = detail.hostId,
                    threadId = detail.threadId,
                    sharedWorkspaceId = detail.sharedWorkspaceId,
                    beforeSeq = earliest,
                    limit = 50,
                )
            } catch (e: CancellationException) {
                throw e
            } catch (_: Throwable) {
                break
            }
            if (openGenerationCounter.get() != expectedGen) return
            if (page.items.isEmpty()) break
            page.items.forEach { transcriptBySeq[it.itemSeq] = it }
            hasMore = page.hasMore
            _threadState.update {
                it.copy(
                    items = transcriptBySeq.values.toList(),
                    hasMoreHistory = hasMore,
                )
            }
            pages++
        }
        if (openGenerationCounter.get() != expectedGen) return
        if (transcriptBySeq.containsKey(targetSeq) || (transcriptBySeq.firstKeyOrNull() ?: Long.MAX_VALUE) <= targetSeq) {
            _threadState.update {
                it.copy(
                    anchorTargetSeq = targetSeq,
                    anchorTargetOffset = saved.firstVisibleOffset,
                )
            }
        }
    }

    fun continueLocatingPendingInteractions() {
        val detail = _threadState.value
        if (detail.isLocatingPending || detail.pendingInteractions.isEmpty()) return
        val gen = openGenerationCounter.get()
        viewModelScope.launch {
            locateTailOutsidePendingInteractions(gen, maxPages = 15, jumpToFound = true)
        }
    }

    /**
     * P1-R2-05: Locates pending interaction cards outside the tail window via `before_seq`.
     * Records `pendingLocateTargetSeq` when found so UI scrolls directly to the card, and sets
     * `pendingLocateExhausted = true` if still missing while `hasMoreHistory` allows user-driven continuation!
     */
    private suspend fun locateTailOutsidePendingInteractions(
        expectedGen: Long,
        maxPages: Int = MAX_LOCATE_PENDING_PAGES,
        jumpToFound: Boolean = true,
    ) {
        val current = _threadState.value
        if (current.pendingInteractions.isEmpty()) return
        val pendingIdSet = current.pendingInteractions.map { it.id }.toSet()

        fun findLocatedSeq(): Long? = transcriptBySeq.values.lastOrNull { seqItem ->
            val item = seqItem.item
            item is TranscriptItem.Interaction && item.card.id in pendingIdSet
        }?.itemSeq

        val missingIds = pendingIdSet.toMutableSet()
        for (seqItem in transcriptBySeq.values) {
            val item = seqItem.item
            if (item is TranscriptItem.Interaction) {
                missingIds.remove(item.card.id)
            }
        }
        if (missingIds.isEmpty()) {
            val found = findLocatedSeq()
            if (jumpToFound && found != null) {
                _threadState.update { it.copy(pendingLocateTargetSeq = found, pendingLocateExhausted = false) }
            }
            return
        }
        if (!current.hasMoreHistory) return

        _threadState.update { it.copy(isLocatingPending = true, pendingLocateExhausted = false) }
        try {
            var hasMore = current.hasMoreHistory
            var pages = 0
            while (missingIds.isNotEmpty() && hasMore && pages < maxPages) {
                if (openGenerationCounter.get() != expectedGen) return
                val earliest = transcriptBySeq.firstKeyOrNull() ?: break
                val page = try {
                    PeerClient.loadTranscriptSnapshot(
                        hostId = current.hostId,
                        threadId = current.threadId,
                        sharedWorkspaceId = current.sharedWorkspaceId,
                        beforeSeq = earliest,
                        limit = 40,
                    )
                } catch (e: CancellationException) {
                    throw e
                } catch (_: Throwable) {
                    break
                }
                if (openGenerationCounter.get() != expectedGen) return
                if (page.items.isEmpty()) break
                page.items.forEach { seqItem ->
                    transcriptBySeq[seqItem.itemSeq] = seqItem
                    val item = seqItem.item
                    if (item is TranscriptItem.Interaction) {
                        missingIds.remove(item.card.id)
                    }
                }
                hasMore = page.hasMore
                _threadState.update {
                    it.copy(
                        items = transcriptBySeq.values.toList(),
                        hasMoreHistory = hasMore,
                    )
                }
                pages++
            }
            if (openGenerationCounter.get() == expectedGen) {
                val found = findLocatedSeq()
                _threadState.update {
                    it.copy(
                        pendingLocateTargetSeq = if (jumpToFound) found else it.pendingLocateTargetSeq,
                        pendingLocateExhausted = missingIds.isNotEmpty() && hasMore,
                    )
                }
            }
        } finally {
            if (openGenerationCounter.get() == expectedGen) {
                _threadState.update { it.copy(isLocatingPending = false) }
            }
        }
    }

    /**
     * P1-R2-03: Authoritative server ancestry path!
     * Always replaces `detailStack` with the server's continuous authorized segment — NEVER keeps
     * stale local ancestors beyond a server truncation boundary! If root changed, invalidates old
     * rootRollup and closes any SubSessionsSheet anchored on the revoked root.
     */
    private suspend fun loadThreadPath(
        hostId: String,
        threadId: String,
        expectedGen: Long,
    ) {
        val pathRes = runCatching {
            PeerClient.getThreadPath(
                hostId = hostId,
                threadId = threadId,
                sharedWorkspaceId = null,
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
            val truncatedAtLimit = !res.complete && nodes.size >= 64
            if (nodes.isNotEmpty()) {
                val prevRootId = _threadState.value.detailStack.firstOrNull()?.threadId
                val newRootId = nodes.first().threadId
                val rootChanged = prevRootId != null && prevRootId != newRootId

                if (rootChanged && _subSessionsState.value.isOpen && _subSessionsState.value.rootThreadId == prevRootId) {
                    closeSubSessionsSheet()
                }
                _threadState.update { st ->
                    st.copy(
                        detailStack = nodes,
                        pathComplete = res.complete,
                        pathLoadFailed = false,
                        pathTruncatedAtLimit = truncatedAtLimit,
                        isLoadingPath = false,
                        rootRollup = if (rootChanged) null else st.rootRollup,
                        rootRollupIncomplete = if (rootChanged) false else st.rootRollupIncomplete,
                    )
                }
                refreshDetailRootRollup(hostId, newRootId, expectedGen, forceRemote = rootChanged)
            } else {
                _threadState.update {
                    it.copy(
                        pathComplete = res.complete,
                        pathLoadFailed = false,
                        pathTruncatedAtLimit = false,
                        isLoadingPath = false,
                    )
                }
            }
        }.onFailure {
            _threadState.update {
                it.copy(
                    pathComplete = false,
                    pathLoadFailed = true,
                    pathTruncatedAtLimit = false,
                    isLoadingPath = false,
                )
            }
        }
    }

    fun loadMoreAncestors() {
        val detail = _threadState.value
        val oldest = detail.detailStack.firstOrNull() ?: return
        if (detail.isLoadingPath || detail.pathComplete) return
        val gen = openGenerationCounter.get()
        _threadState.update { it.copy(isLoadingPath = true) }

        viewModelScope.launch {
            runCatching {
                PeerClient.getThreadPath(
                    hostId = detail.hostId,
                    threadId = oldest.threadId,
                    sharedWorkspaceId = null,
                )
            }.onSuccess { res ->
                if (openGenerationCounter.get() != gen) return@onSuccess
                val upperNodes = res.nodes.map { n ->
                    ThreadRef(
                        hostId = res.hostId.ifBlank { detail.hostId },
                        threadId = n.threadId,
                        sharedWorkspaceId = n.sharedWorkspaceId,
                        title = n.title,
                    )
                }
                // P1-R2-03: Only splice when server verifies overlap at `oldest.threadId`!
                val hasVerifiedOverlap = upperNodes.lastOrNull()?.threadId == oldest.threadId
                val prevRootId = _threadState.value.detailStack.firstOrNull()?.threadId
                _threadState.update { st ->
                    val nextStack = if (hasVerifiedOverlap) {
                        val existingIds = st.detailStack.map { it.threadId }.toSet()
                        val prefix = upperNodes.dropLast(1).filterNot { it.threadId in existingIds }
                        prefix + st.detailStack
                    } else if (upperNodes.isNotEmpty()) {
                        upperNodes
                    } else {
                        st.detailStack
                    }
                    st.copy(
                        detailStack = nextStack,
                        pathComplete = res.complete,
                        pathLoadFailed = false,
                        pathTruncatedAtLimit = !res.complete && upperNodes.size >= 64,
                        isLoadingPath = false,
                    )
                }
                val newRootId = _threadState.value.detailStack.firstOrNull()?.threadId ?: return@onSuccess
                if (newRootId != prevRootId && _subSessionsState.value.isOpen) {
                    closeSubSessionsSheet()
                }
                refreshDetailRootRollup(detail.hostId, newRootId, gen, forceRemote = true)
            }.onFailure {
                if (openGenerationCounter.get() != gen) return@onFailure
                _threadState.update { it.copy(isLoadingPath = false, pathLoadFailed = true) }
            }
        }
    }

    /**
     * P1-R2-04: Always queries the server when `forceRemote == true` (e.g. on index invalidation)
     * so a thread with 0 prior children immediately discovers its very first newly delegated child!
     */
    private suspend fun refreshDetailRootRollup(
        hostId: String,
        rootThreadId: String,
        expectedGen: Long,
        forceRemote: Boolean = false,
    ) {
        if (!forceRemote) {
            val authoritative = _homeState.value.mainRows.firstOrNull {
                it.summary.hostId == hostId && it.summary.threadId == rootThreadId && it.childCount != null
            }
            if (authoritative != null) {
                if (openGenerationCounter.get() != expectedGen) return
                _threadState.update { st ->
                    if (st.hostId == hostId && (st.detailStack.firstOrNull()?.threadId ?: st.threadId) == rootThreadId) {
                        st.copy(rootRollup = authoritative, rootRollupIncomplete = false)
                    } else st
                }
                return
            }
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
            if (openGenerationCounter.get() != expectedGen) return@onSuccess
            val currentDetail = _threadState.value
            val currentRootId = currentDetail.detailStack.firstOrNull()?.threadId ?: currentDetail.threadId
            if (currentDetail.hostId != hostId || currentRootId != rootThreadId) return@onSuccess

            val rootSummary = currentDetail.rootRollup?.summary ?: currentDetail.summary ?: return@onSuccess
            if (childrenRes.hasMore) {
                _threadState.update { st ->
                    st.copy(
                        rootRollupIncomplete = true,
                        rootRollup = (st.rootRollup ?: RemoteThreadIndexRow(summary = rootSummary)).copy(
                            directChildCount = null,
                            childCount = null,
                            runningChildCount = null,
                            attentionChildCount = null,
                        ),
                    )
                }
            } else {
                val directCount = childrenRes.rows.size
                val totalKids = childrenRes.rows.sumOf { 1 + (it.childCount ?: 0) }
                val runningKids = childrenRes.rows.sumOf {
                    (if (it.summary.state.isRunning) 1 else 0) + (it.runningChildCount ?: 0)
                }
                val attentionKids = childrenRes.rows.sumOf {
                    (if (it.selfNeedsAttention) 1 else 0) + (it.attentionChildCount ?: 0)
                }
                _threadState.update { st ->
                    st.copy(
                        rootRollupIncomplete = false,
                        rootRollup = (st.rootRollup ?: RemoteThreadIndexRow(summary = rootSummary)).copy(
                            directChildCount = directCount,
                            childCount = totalKids,
                            runningChildCount = runningKids,
                            attentionChildCount = attentionKids,
                        ),
                    )
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Sub-sessions Secondary BottomSheet (`P1-R2-04`, `P2-R2-04`)
    // -----------------------------------------------------------------------

    fun openSubSessionsSheet() {
        val detail = _threadState.value
        val rootRef = detail.detailStack.firstOrNull()
            ?: ThreadRef(detail.hostId, detail.threadId, detail.sharedWorkspaceId, detail.summary?.title)
        val rootTitle = rootRef.title?.takeIf { it.isNotBlank() }
            ?: detail.rootRollup?.summary?.title
            ?: detail.summary?.title
            ?: if (detail.pathComplete) "主会话" else "上级会话"

        cancelSubSessionsJobs()
        val sheetGen = subSessionsGen.incrementAndGet()
        val caps = detail.capabilities ?: _homeState.value.capabilities
        val isLegacy = caps != null && !caps.supportsThreadIndex

        _subSessionsState.value = SubSessionsState(
            isOpen = true,
            rootHostId = rootRef.hostId,
            rootThreadId = rootRef.threadId,
            rootTitle = rootTitle,
            rootWorkspaceId = rootRef.sharedWorkspaceId ?: detail.sharedWorkspaceId,
            rootPathComplete = detail.pathComplete,
            filterMode = SubSessionFilterMode.ALL,
            expandedParents = setOf(rootRef.threadId),
            isLegacyIncomplete = isLegacy,
        )
        loadChildrenForParent(parentThreadId = rootRef.threadId, cursor = null, expectedSheetGen = sheetGen)

        if (caps?.supportsThreadIndexEvents != true) {
            subSessionsPollJob = viewModelScope.launch {
                while (_subSessionsState.value.isOpen && subSessionsGen.get() == sheetGen) {
                    delay(5_000L)
                    if (_subSessionsState.value.isOpen && subSessionsGen.get() == sheetGen) {
                        refreshOpenSubSessions()
                    }
                }
            }
        }
    }

    fun closeSubSessionsSheet() {
        subSessionsGen.incrementAndGet()
        cancelSubSessionsJobs()
        _subSessionsState.update { it.copy(isOpen = false) }
    }

    private fun cancelSubSessionsJobs() {
        subSessionsPollJob?.cancel()
        subSessionsPollJob = null
        automationSheetJob?.cancel()
        automationSheetJob = null
        automationSheetLoadMoreJob?.cancel()
        automationSheetLoadMoreJob = null
        subSessionChildrenJobs.values.forEach { it.cancel() }
        subSessionChildrenJobs.clear()
        subSessionChildReqGens.values.forEach { it.incrementAndGet() }
    }

    fun setSubSessionFilterMode(mode: SubSessionFilterMode) {
        val current = _subSessionsState.value
        if (current.filterMode == mode) return
        val caps = _threadState.value.capabilities ?: _homeState.value.capabilities
        if (mode == SubSessionFilterMode.AUTOMATION && caps?.supportsThreadIndex != true) {
            showToast("当前主机版本不支持定时自动会话查询", SbToastKind.Warning)
            return
        }
        cancelSubSessionsJobs()
        val sheetGen = subSessionsGen.incrementAndGet()
        _subSessionsState.update {
            it.copy(
                filterMode = mode,
                childrenByParent = emptyMap(),
                expandedParents = setOf(it.rootThreadId),
                automationRows = emptyList(),
                automationNextCursor = null,
                automationHasMore = false,
                automationError = null,
            )
        }
        if (mode == SubSessionFilterMode.AUTOMATION) {
            loadAutomationSessionsForSheet(cursor = null, expectedSheetGen = sheetGen)
        } else {
            loadChildrenForParent(parentThreadId = current.rootThreadId, cursor = null, expectedSheetGen = sheetGen)
        }
        if (caps?.supportsThreadIndexEvents != true) {
            subSessionsPollJob = viewModelScope.launch {
                while (_subSessionsState.value.isOpen && subSessionsGen.get() == sheetGen) {
                    delay(5_000L)
                    if (_subSessionsState.value.isOpen && subSessionsGen.get() == sheetGen) {
                        refreshOpenSubSessions()
                    }
                }
            }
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
                loadChildrenForParent(
                    parentThreadId = parentThreadId,
                    cursor = null,
                    expectedSheetGen = subSessionsGen.get(),
                )
            }
        }
    }

    fun loadMoreSubSessionChildren(parentThreadId: String) {
        val page = _subSessionsState.value.childrenByParent[parentThreadId] ?: return
        val cursor = page.nextCursor ?: return
        if (!page.hasMore || page.isLoading) return
        loadChildrenForParent(
            parentThreadId = parentThreadId,
            cursor = cursor,
            expectedSheetGen = subSessionsGen.get(),
        )
    }

    fun loadMoreLegacySubSessions() {
        val st = _subSessionsState.value
        if (!st.isLegacyIncomplete || !st.legacyHasMore || st.isLoadingMoreLegacy) return
        val sheetGen = subSessionsGen.get()
        val hostId = st.rootHostId.ifBlank { _threadState.value.hostId }
        val cursor = st.legacyNextCursor ?: return
        _subSessionsState.update { it.copy(isLoadingMoreLegacy = true) }

        viewModelScope.launch {
            runCatching {
                PeerClient.listThreads(hostId = hostId, cursor = cursor, limit = 100)
            }.onSuccess { legacy ->
                if (subSessionsGen.get() != sheetGen || !_subSessionsState.value.isOpen) return@onSuccess
                _subSessionsState.update { cur ->
                    val existingKeys = cur.legacyScannedThreads.map { it.key }.toSet()
                    val allThreads = cur.legacyScannedThreads + legacy.threads.filterNot { it.key in existingKeys }
                    val rebuilt = rebuildLegacySubTreePages(
                        allThreads = allThreads,
                        expandedParents = cur.expandedParents,
                        attentionOnly = cur.filterMode == SubSessionFilterMode.ATTENTION,
                    )
                    cur.copy(
                        legacyScannedThreads = allThreads,
                        legacyScannedPages = cur.legacyScannedPages + 1,
                        childrenByParent = cur.childrenByParent + rebuilt,
                        legacyNextCursor = legacy.nextCursor,
                        legacyHasMore = legacy.hasMore && !legacy.nextCursor.isNullOrBlank(),
                        isLoadingMoreLegacy = false,
                    )
                }
            }.onFailure {
                if (subSessionsGen.get() != sheetGen) return@onFailure
                _subSessionsState.update { it.copy(isLoadingMoreLegacy = false) }
            }
        }
    }

    fun refreshOpenSubSessions() {
        val st = _subSessionsState.value
        if (!st.isOpen) return
        val sheetGen = subSessionsGen.get()
        if (st.filterMode == SubSessionFilterMode.AUTOMATION) {
            loadAutomationSessionsForSheet(cursor = null, expectedSheetGen = sheetGen)
        } else {
            st.expandedParents.forEach { parentId ->
                loadChildrenForParent(
                    parentThreadId = parentId,
                    cursor = null,
                    expectedSheetGen = sheetGen,
                    preserveTailOnRefresh = true,
                )
            }
        }
    }

    /**
     * P1-R2-04 & P2-R2-04:
     * - Per-parent monotonic request counter + direct `CancellationException` propagation.
     * - NEVER merges stale deleted/archived rows back into refreshed results! Instead re-fetches
     *   sequentially up to the previously loaded page depth so deletions take immediate effect.
     * - On legacy hosts, re-scans the same number of pages (`legacyScannedPages`) during 5s refresh.
     */
    private fun loadChildrenForParent(
        parentThreadId: String,
        cursor: String?,
        expectedSheetGen: Long,
        preserveTailOnRefresh: Boolean = false,
    ) {
        val st = _subSessionsState.value
        val hostId = st.rootHostId.ifBlank { _threadState.value.hostId }
        if (hostId.isBlank()) return
        val filterMode = st.filterMode
        val statusFilter = if (filterMode == SubSessionFilterMode.ATTENTION) ThreadStatusFilter.ATTENTION else null
        val prevPage = st.childrenByParent[parentThreadId] ?: SubSessionChildrenPage()
        val reqCounter = subSessionChildReqGens.getOrPut(parentThreadId) { AtomicLong(0L) }
        val reqGen = reqCounter.incrementAndGet()

        subSessionChildrenJobs[parentThreadId]?.cancel()
        _subSessionsState.update { cur ->
            if (!cur.isOpen) cur
            else cur.copy(
                childrenByParent = cur.childrenByParent + (
                    parentThreadId to prevPage.copy(isLoading = true, errorMessage = null)
                )
            )
        }

        fun isCurrentChildReq(): Boolean {
            val cur = _subSessionsState.value
            return subSessionsGen.get() == expectedSheetGen &&
                reqCounter.get() == reqGen &&
                cur.isOpen &&
                cur.rootHostId == hostId &&
                cur.filterMode == filterMode
        }

        subSessionChildrenJobs[parentThreadId] = viewModelScope.launch {
            val caps = _threadState.value.capabilities ?: _homeState.value.capabilities
            if (caps?.supportsThreadIndex == true) {
                try {
                    if (cursor == null && preserveTailOnRefresh && prevPage.rows.size > 50) {
                        val pagesToFetch = ((prevPage.rows.size + 49) / 50).coerceIn(1, MAX_PRESERVE_REFRESH_PAGES)
                        val freshRows = mutableListOf<RemoteThreadIndexRow>()
                        val seenIds = HashSet<String>()
                        var nextCur: String? = null
                        var hasMore = false
                        for (p in 0 until pagesToFetch) {
                            val res = PeerClient.listThreadIndex(
                                hostId = hostId,
                                view = ThreadIndexView.CHILDREN,
                                parentThreadId = parentThreadId,
                                status = statusFilter,
                                cursor = nextCur,
                                limit = 50,
                            )
                            if (!isCurrentChildReq()) return@launch
                            for (r in res.rows) {
                                if (seenIds.add(r.summary.threadId)) freshRows.add(r)
                            }
                            nextCur = res.nextCursor
                            hasMore = res.hasMore && !nextCur.isNullOrBlank()
                            if (!hasMore) break
                        }
                        if (!isCurrentChildReq()) return@launch
                        _subSessionsState.update { s ->
                            s.copy(
                                childrenByParent = s.childrenByParent + (
                                    parentThreadId to SubSessionChildrenPage(
                                        rows = freshRows,
                                        nextCursor = nextCur,
                                        hasMore = hasMore,
                                        isLoading = false,
                                        errorMessage = null,
                                    )
                                )
                            )
                        }
                    } else {
                        val res = PeerClient.listThreadIndex(
                            hostId = hostId,
                            view = ThreadIndexView.CHILDREN,
                            parentThreadId = parentThreadId,
                            status = statusFilter,
                            cursor = cursor,
                            limit = 50,
                        )
                        if (!isCurrentChildReq()) return@launch
                        _subSessionsState.update { s ->
                            val existingRows = if (cursor != null) s.childrenByParent[parentThreadId]?.rows.orEmpty() else emptyList()
                            val existingIds = existingRows.map { it.summary.threadId }.toSet()
                            val merged = existingRows + res.rows.filterNot { it.summary.threadId in existingIds }
                            s.copy(
                                childrenByParent = s.childrenByParent + (
                                    parentThreadId to SubSessionChildrenPage(
                                        rows = merged,
                                        nextCursor = res.nextCursor,
                                        hasMore = res.hasMore && !res.nextCursor.isNullOrBlank(),
                                        isLoading = false,
                                        errorMessage = null,
                                    )
                                )
                            )
                        }
                    }
                } catch (e: CancellationException) {
                    throw e
                } catch (err: Throwable) {
                    if (!isCurrentChildReq()) return@launch
                    _subSessionsState.update { s ->
                        s.copy(
                            childrenByParent = s.childrenByParent + (
                                parentThreadId to prevPage.copy(
                                    isLoading = false,
                                    errorMessage = err.message ?: "加载子会话失败",
                                )
                            )
                        )
                    }
                }
            } else {
                // Legacy host partial tree: preserve scanned page count across 5s refreshes (`P1-R2-04`)
                try {
                    val curSheet = _subSessionsState.value
                    val pagesToScan = if (preserveTailOnRefresh) {
                        curSheet.legacyScannedPages.coerceIn(1, MAX_PRESERVE_REFRESH_PAGES)
                    } else 1

                    val (threads, nextCursor, hasMore, scannedCount) = if (curSheet.legacyScannedThreads.isNotEmpty() && cursor == null && !preserveTailOnRefresh) {
                        LegacyScanResult(
                            curSheet.legacyScannedThreads,
                            curSheet.legacyNextCursor,
                            curSheet.legacyHasMore,
                            curSheet.legacyScannedPages,
                        )
                    } else {
                        val collected = mutableListOf<RemoteThreadSummary>()
                        val seenKeys = HashSet<ThreadKey>()
                        var nextCur: String? = null
                        var more = false
                        var pagesDone = 0
                        for (p in 0 until pagesToScan) {
                            val legacy = PeerClient.listThreads(hostId = hostId, cursor = nextCur, limit = 100)
                            if (!isCurrentChildReq()) return@launch
                            for (t in legacy.threads) {
                                if (seenKeys.add(t.key)) collected.add(t)
                            }
                            pagesDone++
                            nextCur = legacy.nextCursor
                            more = legacy.hasMore && !nextCur.isNullOrBlank()
                            if (!more) break
                        }
                        LegacyScanResult(collected, nextCur, more, pagesDone)
                    }

                    if (!isCurrentChildReq()) return@launch
                    _subSessionsState.update { s ->
                        val rebuilt = rebuildLegacySubTreePages(
                            allThreads = threads,
                            expandedParents = s.expandedParents + parentThreadId,
                            attentionOnly = filterMode == SubSessionFilterMode.ATTENTION,
                        )
                        s.copy(
                            isLegacyIncomplete = true,
                            legacyScannedThreads = threads,
                            legacyScannedPages = scannedCount,
                            legacyNextCursor = nextCursor,
                            legacyHasMore = hasMore,
                            childrenByParent = s.childrenByParent + rebuilt,
                        )
                    }
                } catch (e: CancellationException) {
                    throw e
                } catch (err: Throwable) {
                    if (!isCurrentChildReq()) return@launch
                    _subSessionsState.update { s ->
                        s.copy(
                            childrenByParent = s.childrenByParent + (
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
    }

    private data class LegacyScanResult(
        val threads: List<RemoteThreadSummary>,
        val nextCursor: String?,
        val hasMore: Boolean,
        val pagesDone: Int,
    )

    private fun rebuildLegacySubTreePages(
        allThreads: List<RemoteThreadSummary>,
        expandedParents: Set<String>,
        attentionOnly: Boolean,
    ): Map<String, SubSessionChildrenPage> {
        val byParent = allThreads
            .filter { !it.parentThreadId.isNullOrBlank() }
            .groupBy { it.parentThreadId!! }

        fun countDescendants(id: String, visited: MutableSet<String>): Triple<Int, Int, Int> {
            val kids = byParent[id].orEmpty()
            var total = 0
            var running = 0
            var attn = 0
            for (k in kids) {
                if (!visited.add(k.threadId)) continue
                total++
                if (k.state.isRunning) running++
                if (k.selfNeedsAttention) attn++
                val (subT, subR, subA) = countDescendants(k.threadId, visited)
                total += subT
                running += subR
                attn += subA
            }
            return Triple(total, running, attn)
        }

        val out = HashMap<String, SubSessionChildrenPage>()
        for (parentId in expandedParents) {
            val direct = byParent[parentId].orEmpty()
                .map { summary ->
                    val (descTotal, descRunning, descAttn) = countDescendants(summary.threadId, mutableSetOf(summary.threadId))
                    val directKids = byParent[summary.threadId].orEmpty().size
                    RemoteThreadIndexRow(
                        summary = summary,
                        isDelegated = true,
                        directChildCount = directKids.takeIf { it > 0 },
                        childCount = descTotal.takeIf { it > 0 },
                        runningChildCount = descRunning.takeIf { descTotal > 0 },
                        attentionChildCount = descAttn.takeIf { descTotal > 0 },
                    )
                }
                .filter { !attentionOnly || it.hasAnyAttention }
            out[parentId] = SubSessionChildrenPage(
                rows = direct,
                nextCursor = null,
                hasMore = false,
                isLoading = false,
                errorMessage = null,
            )
        }
        return out
    }

    fun loadMoreAutomationSessionsForSheet() {
        val st = _subSessionsState.value
        val cursor = st.automationNextCursor ?: return
        if (!st.automationHasMore || st.isLoadingAutomation || st.isLoadingMoreAutomation) return
        loadAutomationSessionsForSheet(cursor = cursor, expectedSheetGen = subSessionsGen.get())
    }

    private fun loadAutomationSessionsForSheet(cursor: String?, expectedSheetGen: Long) {
        val st = _subSessionsState.value
        val hostId = st.rootHostId.ifBlank { _threadState.value.hostId }
        if (hostId.isBlank()) return
        if (cursor == null) {
            automationSheetJob?.cancel()
            automationSheetLoadMoreJob?.cancel()
            _subSessionsState.update { it.copy(isLoadingAutomation = true, automationError = null) }
        } else {
            automationSheetLoadMoreJob?.cancel()
            _subSessionsState.update { it.copy(isLoadingMoreAutomation = true, automationError = null) }
        }

        val job = viewModelScope.launch {
            try {
                val res = PeerClient.listThreadIndex(
                    hostId = hostId,
                    view = ThreadIndexView.ALL,
                    sharedWorkspaceId = st.rootWorkspaceId,
                    originGroup = ThreadOriginGroup.AUTOMATION,
                    cursor = cursor,
                    limit = 50,
                )
                val cur = _subSessionsState.value
                if (subSessionsGen.get() != expectedSheetGen ||
                    !cur.isOpen ||
                    cur.rootHostId != hostId ||
                    cur.filterMode != SubSessionFilterMode.AUTOMATION
                ) {
                    return@launch
                }
                _subSessionsState.update { s ->
                    val merged = if (cursor == null) {
                        res.rows
                    } else {
                        val existing = s.automationRows.map { it.key }.toSet()
                        s.automationRows + res.rows.filterNot { it.key in existing }
                    }
                    s.copy(
                        automationRows = merged,
                        automationNextCursor = res.nextCursor,
                        automationHasMore = res.hasMore && !res.nextCursor.isNullOrBlank(),
                        isLoadingAutomation = false,
                        isLoadingMoreAutomation = false,
                        automationError = null,
                    )
                }
            } catch (e: CancellationException) {
                throw e
            } catch (err: Throwable) {
                if (subSessionsGen.get() != expectedSheetGen || !_subSessionsState.value.isOpen) return@launch
                _subSessionsState.update {
                    it.copy(
                        isLoadingAutomation = false,
                        isLoadingMoreAutomation = false,
                        automationError = err.message ?: "加载定时会话失败",
                    )
                }
            }
        }
        if (cursor == null) automationSheetJob = job else automationSheetLoadMoreJob = job
    }

    // -----------------------------------------------------------------------
    // Unsubscribe, Backward Pagination & Thread Mutations (`P1-R2-12`)
    // -----------------------------------------------------------------------

    private fun unsubscribeActiveIfAny() {
        val current = _threadState.value
        val subId = current.subscriptionId ?: return
        val hostId = current.hostId
        val epoch = current.connectionEpoch.takeIf { it > 0L }
        _threadState.update { it.copy(subscriptionId = null) }
        cleanupScope.launch {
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
                PeerClient.loadTranscriptSnapshot(
                    hostId = current.hostId,
                    threadId = current.threadId,
                    sharedWorkspaceId = current.sharedWorkspaceId,
                    beforeSeq = earliest,
                    limit = 40,
                )
            }.onSuccess { page ->
                if (openGenerationCounter.get() != gen || _threadState.value.threadId != current.threadId) {
                    return@onSuccess
                }
                page.items.forEach { transcriptBySeq[it.itemSeq] = it }
                _threadState.update {
                    it.copy(
                        items = transcriptBySeq.values.toList(),
                        hasMoreHistory = page.hasMore,
                        isLoadingOlder = false,
                    )
                }
            }.onFailure { err ->
                if (openGenerationCounter.get() != gen || _threadState.value.threadId != current.threadId) {
                    return@onFailure
                }
                _threadState.update { it.copy(isLoadingOlder = false, errorMessage = err.message) }
            }
        }
    }

    /**
     * P1-R2-12: Captures `(sentText, sentDraftVersion)` so a delayed send response NEVER clears
     * a brand-new draft typed by the user after switching away and returning!
     */
    fun sendMessage(text: String) {
        val current = _threadState.value
        if (current.capabilities?.canSendMessage != true) {
            showToast("当前授权不允许发送消息", SbToastKind.Warning)
            return
        }
        val trimmed = text.trim()
        if (trimmed.isEmpty() || current.isSending) return
        val gen = openGenerationCounter.get()
        val hostId = current.hostId
        val threadId = current.threadId
        val key = ThreadKey(hostId, threadId)
        val sentDraftVersion = draftVersionByThread[key] ?: 0L
        _threadState.update { it.copy(isSending = true, errorMessage = null) }
        viewModelScope.launch {
            runCatching {
                PeerClient.sendMessage(
                    hostId = hostId,
                    threadId = threadId,
                    message = trimmed,
                    sharedWorkspaceId = current.sharedWorkspaceId,
                )
            }.onSuccess {
                // Only clear draft if it STILL matches the exact version & text we submitted!
                if ((draftVersionByThread[key] ?: 0L) == sentDraftVersion &&
                    _draftsByThread.value[key]?.trim() == trimmed
                ) {
                    _draftsByThread.update { it - key }
                }
                if (openGenerationCounter.get() != gen ||
                    _threadState.value.hostId != hostId ||
                    _threadState.value.threadId != threadId
                ) return@onSuccess
                _threadState.update { it.copy(isSending = false) }
            }.onFailure { err ->
                if (openGenerationCounter.get() != gen ||
                    _threadState.value.hostId != hostId ||
                    _threadState.value.threadId != threadId
                ) return@onFailure
                _threadState.update {
                    it.copy(isSending = false, errorMessage = err.message ?: "发送失败")
                }
            }
        }
    }

    fun stopCurrentThread() {
        val current = _threadState.value
        if (current.capabilities?.canStop != true) {
            showToast("当前授权不允许停止会话", SbToastKind.Warning)
            return
        }
        val gen = openGenerationCounter.get()
        val hostId = current.hostId
        val threadId = current.threadId
        viewModelScope.launch {
            runCatching {
                PeerClient.stopThread(
                    hostId = hostId,
                    threadId = threadId,
                    sharedWorkspaceId = current.sharedWorkspaceId,
                )
            }.onFailure { err ->
                if (openGenerationCounter.get() != gen || _threadState.value.threadId != threadId) return@onFailure
                _threadState.update { it.copy(errorMessage = err.message ?: "停止失败") }
            }
        }
    }

    fun updateThreadConfig(modelId: String?, thinkingLevel: String?) {
        val current = _threadState.value
        if (current.capabilities?.canChangeConfig != true) {
            showToast("当前授权不允许切换模型或思考强度", SbToastKind.Warning)
            return
        }
        val gen = openGenerationCounter.get()
        val hostId = current.hostId
        val threadId = current.threadId
        viewModelScope.launch {
            runCatching {
                PeerClient.updateThreadConfig(
                    hostId = hostId,
                    threadId = threadId,
                    sharedWorkspaceId = current.sharedWorkspaceId,
                    modelId = modelId,
                    thinkingLevel = thinkingLevel,
                )
            }.onSuccess { res ->
                if (openGenerationCounter.get() != gen ||
                    _threadState.value.hostId != hostId ||
                    _threadState.value.threadId != threadId
                ) {
                    return@onSuccess
                }
                _threadState.update { st ->
                    st.copy(
                        summary = st.summary?.copy(
                            modelId = res.modelId ?: st.summary.modelId,
                            thinkingLevel = res.thinkingLevel ?: st.summary.thinkingLevel,
                        )
                    )
                }
            }.onFailure { err ->
                if (openGenerationCounter.get() != gen || _threadState.value.threadId != threadId) return@onFailure
                _threadState.update { it.copy(errorMessage = err.message ?: "更新配置失败") }
            }
        }
    }

    fun resolveApproval(interactionId: String, approved: Boolean, forSession: Boolean = false) {
        val current = _threadState.value
        if (current.capabilities?.canApprove != true) {
            showToast("当前授权不允许审批操作", SbToastKind.Warning)
            return
        }
        val gen = openGenerationCounter.get()
        val hostId = current.hostId
        val threadId = current.threadId
        _threadState.update { it.copy(isResolvingInteractionId = interactionId, errorMessage = null) }
        val note = if (approved && forSession) "__workbench_approve_for_session__" else null
        viewModelScope.launch {
            runCatching {
                PeerClient.resolveApproval(
                    hostId = hostId,
                    threadId = threadId,
                    interactionId = interactionId,
                    approved = approved,
                    note = note,
                    sharedWorkspaceId = current.sharedWorkspaceId,
                )
            }.onSuccess { res ->
                if (openGenerationCounter.get() != gen ||
                    _threadState.value.hostId != hostId ||
                    _threadState.value.threadId != threadId
                ) {
                    return@onSuccess
                }
                val authoritativeLabel = res.resolutionLabel
                val displayLabel = when {
                    res.alreadyResolved -> authoritativeLabel?.let { "已在其他端处理（$it）" } ?: "已在其他端处理"
                    approved && forSession -> authoritativeLabel ?: "已批准（本会话生效）"
                    approved -> authoritativeLabel ?: "已批准"
                    else -> authoritativeLabel ?: "已拒绝"
                }
                applyInteractionResolutionLocal(
                    interactionId = interactionId,
                    label = displayLabel,
                    nextState = res.state,
                    pending = res.pendingInteractions,
                )
                val toastText = if (res.alreadyResolved) {
                    authoritativeLabel?.let { "该审批已在其他端处理：$it" } ?: "该审批已在其他端处理"
                } else if (approved) {
                    "已批准操作"
                } else {
                    "已拒绝操作"
                }
                showToast(toastText, if (res.alreadyResolved) SbToastKind.Information else SbToastKind.Success)
            }.onFailure { err ->
                if (openGenerationCounter.get() != gen || _threadState.value.threadId != threadId) return@onFailure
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
        if (current.capabilities?.canAnswerQuestion != true) {
            showToast("当前授权不允许回答提问", SbToastKind.Warning)
            return
        }
        val gen = openGenerationCounter.get()
        val hostId = current.hostId
        val threadId = current.threadId
        _threadState.update { it.copy(isResolvingInteractionId = interactionId, errorMessage = null) }
        viewModelScope.launch {
            runCatching {
                PeerClient.resolveQuestion(
                    hostId = hostId,
                    threadId = threadId,
                    interactionId = interactionId,
                    selectedOptions = selectedOptions,
                    freeText = freeText,
                    cancel = cancel,
                    sharedWorkspaceId = current.sharedWorkspaceId,
                )
            }.onSuccess { res ->
                if (openGenerationCounter.get() != gen ||
                    _threadState.value.hostId != hostId ||
                    _threadState.value.threadId != threadId
                ) {
                    return@onSuccess
                }
                val authoritativeLabel = res.resolutionLabel
                val displayLabel = when {
                    res.alreadyResolved -> authoritativeLabel?.let { "已在其他端处理（$it）" } ?: "已在其他端处理"
                    cancel -> authoritativeLabel ?: "已取消"
                    else -> authoritativeLabel ?: "已提交回答"
                }
                applyInteractionResolutionLocal(
                    interactionId = interactionId,
                    label = displayLabel,
                    nextState = res.state,
                    pending = res.pendingInteractions,
                )
                val toastText = if (res.alreadyResolved) {
                    authoritativeLabel?.let { "该提问已在其他端处理：$it" } ?: "该提问已在其他端处理"
                } else if (cancel) {
                    "已取消提问"
                } else {
                    "已提交回答"
                }
                showToast(toastText, if (res.alreadyResolved) SbToastKind.Information else SbToastKind.Success)
            }.onFailure { err ->
                if (openGenerationCounter.get() != gen || _threadState.value.threadId != threadId) return@onFailure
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
        if (current.capabilities?.canAnswerQuestion != true) {
            showToast("当前授权不允许回答提问", SbToastKind.Warning)
            return
        }
        val gen = openGenerationCounter.get()
        val hostId = current.hostId
        val threadId = current.threadId
        _threadState.update { it.copy(isResolvingInteractionId = interactionId, errorMessage = null) }
        viewModelScope.launch {
            runCatching {
                PeerClient.resolveMultiQuestion(
                    hostId = hostId,
                    threadId = threadId,
                    interactionId = interactionId,
                    answers = answers,
                    cancel = cancel,
                    sharedWorkspaceId = current.sharedWorkspaceId,
                )
            }.onSuccess { res ->
                if (openGenerationCounter.get() != gen ||
                    _threadState.value.hostId != hostId ||
                    _threadState.value.threadId != threadId
                ) {
                    return@onSuccess
                }
                val authoritativeLabel = res.resolutionLabel
                val displayLabel = when {
                    res.alreadyResolved -> authoritativeLabel?.let { "已在其他端处理（$it）" } ?: "已在其他端处理"
                    cancel -> authoritativeLabel ?: "已取消"
                    else -> authoritativeLabel ?: "已提交回答"
                }
                applyInteractionResolutionLocal(
                    interactionId = interactionId,
                    label = displayLabel,
                    nextState = res.state,
                    pending = res.pendingInteractions,
                )
                val toastText = if (res.alreadyResolved) {
                    authoritativeLabel?.let { "该提问已在其他端处理：$it" } ?: "该提问已在其他端处理"
                } else if (cancel) {
                    "已跳过提问"
                } else {
                    "已提交全部回答"
                }
                showToast(toastText, if (res.alreadyResolved) SbToastKind.Information else SbToastKind.Success)
            }.onFailure { err ->
                if (openGenerationCounter.get() != gen || _threadState.value.threadId != threadId) return@onFailure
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
    // (`P1-R2-01`, `P1-R2-09`, `P1-R2-11`, `P2-R2-02`, `P2-R2-04`)
    // -----------------------------------------------------------------------

    fun openFilesDrawer() {
        val caps = _threadState.value.capabilities
        if (caps?.canReadFiles == true) {
            loadFilesDir("")
        }
        if (caps?.canReadDiff == true) {
            loadThreadChanges()
        }
    }

    fun loadFilesDir(relPath: String) {
        val current = _threadState.value
        if (current.capabilities?.canReadFiles != true) return
        val wsId = current.sharedWorkspaceId ?: current.summary?.sharedWorkspaceId ?: return
        val expectedGen = filesGen.get()
        val expectedOpenGen = openGenerationCounter.get()
        val reqGen = filesDirReqGen.incrementAndGet()
        filesDirJob?.cancel()
        _filesState.update {
            it.copy(currentPath = relPath, isLoadingDir = true, errorMessage = null)
        }
        filesDirJob = viewModelScope.launch {
            try {
                val res = PeerClient.listDir(
                    hostId = current.hostId,
                    sharedWorkspaceId = wsId,
                    relPath = relPath.takeIf { it.isNotBlank() },
                )
                if (filesGen.get() != expectedGen ||
                    openGenerationCounter.get() != expectedOpenGen ||
                    filesDirReqGen.get() != reqGen
                ) return@launch
                _filesState.update {
                    it.copy(
                        currentPath = res.relativePath,
                        entries = res.entries,
                        isLoadingDir = false,
                        errorMessage = null,
                    )
                }
            } catch (e: CancellationException) {
                throw e
            } catch (err: Throwable) {
                if (filesGen.get() != expectedGen ||
                    openGenerationCounter.get() != expectedOpenGen ||
                    filesDirReqGen.get() != reqGen
                ) return@launch
                _filesState.update {
                    it.copy(isLoadingDir = false, errorMessage = err.message ?: "读取目录失败")
                }
            }
        }
    }

    fun loadThreadChanges() {
        val current = _threadState.value
        if (current.capabilities?.canReadDiff != true) return
        val expectedGen = filesGen.get()
        val expectedOpenGen = openGenerationCounter.get()
        val reqGen = changesReqGen.incrementAndGet()
        changesJob?.cancel()
        _filesState.update { it.copy(isLoadingChanges = true) }
        changesJob = viewModelScope.launch {
            try {
                val res = PeerClient.listChanges(
                    hostId = current.hostId,
                    threadId = current.threadId,
                    sharedWorkspaceId = current.sharedWorkspaceId,
                )
                if (filesGen.get() != expectedGen ||
                    openGenerationCounter.get() != expectedOpenGen ||
                    changesReqGen.get() != reqGen
                ) return@launch
                _filesState.update { it.copy(changes = res.changes, isLoadingChanges = false) }
            } catch (e: CancellationException) {
                throw e
            } catch (err: Throwable) {
                if (filesGen.get() != expectedGen ||
                    openGenerationCounter.get() != expectedOpenGen ||
                    changesReqGen.get() != reqGen
                ) return@launch
                _filesState.update {
                    it.copy(isLoadingChanges = false, errorMessage = err.message ?: "读取变更失败")
                }
            }
        }
    }

    private fun cancelAllFileJobsAndClearSaf() {
        fileTransferJob?.cancel()
        fileTransferJob = null
        fileSaveJob?.cancel()
        fileSaveJob = null
        fileShareJob?.cancel()
        fileShareJob = null
        pendingSafRequest = null
    }

    fun openNativeFileViewer(
        relativePath: String,
        forceRefresh: Boolean = false,
        preferFullOriginal: Boolean = false,
        siblingPaths: List<String> = emptyList(),
    ) {
        val current = _threadState.value
        val wsId = current.sharedWorkspaceId ?: current.summary?.sharedWorkspaceId
        if (current.hostId.isBlank() || wsId.isNullOrBlank()) {
            showToast("当前会话缺少工作区信息，无法读取文件", SbToastKind.Warning)
            return
        }
        val validPath = RemoteFileTransfer.validateRelativePath(relativePath)
        if (validPath == null) {
            showToast("拒绝读取非法或绝对文件路径", SbToastKind.Warning)
            return
        }

        val previousState = _fileViewerState.value
        val resolvedSiblings = when {
            siblingPaths.isNotEmpty() -> siblingPaths.mapNotNull { RemoteFileTransfer.validateRelativePath(it) }.distinct()
            previousState.isOpen && previousState.hostId == current.hostId && previousState.sharedWorkspaceId == wsId ->
                previousState.siblingPaths
            else -> emptyList()
        }.let { list ->
            if (list.size > 1 && validPath !in list) listOf(validPath) + list else list
        }

        cancelAllFileJobsAndClearSaf()
        previousState.cachedFile?.let { RemoteFileTransfer.releasePreviewRef(app, it) }

        val gen = fileViewerGen.incrementAndGet()
        val hostId = current.hostId
        val scopedCachedCaps = getCachedCapabilities(hostId, wsId)

        _fileViewerState.value = FileViewerUiState(
            isOpen = true,
            viewerGen = gen,
            hostId = hostId,
            sharedWorkspaceId = wsId,
            relativePath = validPath,
            siblingPaths = resolvedSiblings,
            isLoading = true,
            receivedBytes = 0L,
            totalBytes = 0L,
            textPreviewLimitBytes = RemoteFileTransfer.DEFAULT_TEXT_PREVIEW_BYTES,
        )

        fileTransferJob = viewModelScope.launch {
            // P1-R2-11: Strictly query and cache workspace-scoped capabilities!
            val capsAttempt = if (forceRefresh || scopedCachedCaps == null || !scopedCachedCaps.supportsFileBytes) {
                runCatching { PeerClient.getCapabilities(hostId, wsId) }
                    .onSuccess { fresh -> storeScopedCapabilities(hostId, wsId, fresh) }
            } else {
                Result.success(scopedCachedCaps)
            }

            if (fileViewerGen.get() != gen) return@launch

            val effectiveCaps = capsAttempt.getOrNull() ?: scopedCachedCaps
            if (effectiveCaps == null) {
                _fileViewerState.update { st ->
                    if (st.viewerGen != gen) st
                    else st.copy(
                        isLoading = false,
                        error = RemoteFileException(
                            kind = RemoteFileErrorKind.GENERIC,
                            code = "capabilities_unavailable",
                            message = capsAttempt.exceptionOrNull()?.message ?: "无法获取当前工作区文件能力与权限配置，请点击重试。",
                            canFallbackToTextPreview = false,
                        ),
                    )
                }
                return@launch
            }

            val isTextPath = RemoteFileTransfer.looksLikeTextPath(validPath)
            val isImagePdfHtml = RemoteFileTransfer.looksLikeImageOrPdfOrHtmlPath(validPath)

            // Ordinary text/code/MD/JSON defaults to fast bounded 128 KiB preview
            if (!preferFullOriginal && isTextPath && !isImagePdfHtml && effectiveCaps.canReadFiles) {
                loadBoundedTextPreviewInternal(
                    gen = gen,
                    hostId = hostId,
                    sharedWorkspaceId = wsId,
                    validPath = validPath,
                    maxBytes = RemoteFileTransfer.DEFAULT_TEXT_PREVIEW_BYTES,
                )
                return@launch
            }

            // P1-R2-11: Independent `file_bytes_v1` negotiation — NEVER blindly call `read_file_bytes` when unadvertised!
            if (!effectiveCaps.supportsFileBytes) {
                if (!preferFullOriginal && isTextPath && effectiveCaps.canReadFiles) {
                    loadBoundedTextPreviewInternal(
                        gen = gen,
                        hostId = hostId,
                        sharedWorkspaceId = wsId,
                        validPath = validPath,
                        maxBytes = RemoteFileTransfer.DEFAULT_TEXT_PREVIEW_BYTES,
                    )
                    return@launch
                }
                val isConfirmedLegacy = effectiveCaps.features.isEmpty()
                _fileViewerState.update { st ->
                    if (st.viewerGen != gen) st
                    else st.copy(
                        isLoading = false,
                        error = if (isConfirmedLegacy) {
                            RemoteFileException(
                                kind = RemoteFileErrorKind.UNSUPPORTED_LEGACY_HOST,
                                code = "unsupported_file_bytes",
                                message = "当前桌面端未宣告 file_bytes_v1 原件传输能力（可能为旧版桌面端或未开启文件原件读取权限），请确认桌面端版本与远程访问设置后重试。",
                                canFallbackToTextPreview = effectiveCaps.canReadFiles && isTextPath,
                            )
                        } else {
                            RemoteFileException(
                                kind = RemoteFileErrorKind.PERMISSION_DENIED_FILE_BYTES,
                                code = "permission_denied",
                                message = "桌面端尚未为当前设备开启文件原件读取权限（file_bytes_v1）。请在桌面端「设置 → 远程访问」中显式勾选「允许读取文件原件（最高 16 MiB）」后点击重试。",
                                canFallbackToTextPreview = effectiveCaps.canReadFiles && isTextPath,
                            )
                        },
                    )
                }
                return@launch
            }

            fetchOriginalForCurrentGen(
                gen = gen,
                hostId = hostId,
                sharedWorkspaceId = wsId,
                validPath = validPath,
                forceRefresh = forceRefresh,
            )
        }
    }

    fun fetchFullOriginalForCurrentViewer(forceRefresh: Boolean = false) {
        val st = _fileViewerState.value
        if (!st.isOpen || st.hostId.isBlank() || st.sharedWorkspaceId.isBlank()) return
        openNativeFileViewer(
            relativePath = st.relativePath,
            forceRefresh = forceRefresh,
            preferFullOriginal = true,
            siblingPaths = st.siblingPaths,
        )
    }

    fun expandTextPreviewInViewer() {
        val st = _fileViewerState.value
        if (!st.isOpen || st.hostId.isBlank() || st.sharedWorkspaceId.isBlank()) return
        val nextLimit = RemoteFileTransfer.EXPANDED_TEXT_PREVIEW_BYTES
        if (st.cachedFile != null) {
            _fileViewerState.update {
                if (it.viewerGen == st.viewerGen) it.copy(textPreviewLimitBytes = nextLimit) else it
            }
            return
        }
        val gen = st.viewerGen
        fileTransferJob?.cancel()
        _fileViewerState.update {
            if (it.viewerGen == gen) it.copy(isLoading = true, error = null, textPreviewLimitBytes = nextLimit) else it
        }
        fileTransferJob = viewModelScope.launch {
            loadBoundedTextPreviewInternal(
                gen = gen,
                hostId = st.hostId,
                sharedWorkspaceId = st.sharedWorkspaceId,
                validPath = st.relativePath,
                maxBytes = nextLimit,
            )
        }
    }

    fun loadLegacyTextPreviewInViewer(maxBytes: Int = RemoteFileTransfer.DEFAULT_TEXT_PREVIEW_BYTES) {
        val st = _fileViewerState.value
        if (!st.isOpen || st.hostId.isBlank() || st.sharedWorkspaceId.isBlank()) return
        val gen = st.viewerGen
        fileTransferJob?.cancel()
        _fileViewerState.update {
            if (it.viewerGen == gen) it.copy(isLoading = true, error = null, textPreviewLimitBytes = maxBytes) else it
        }
        fileTransferJob = viewModelScope.launch {
            loadBoundedTextPreviewInternal(
                gen = gen,
                hostId = st.hostId,
                sharedWorkspaceId = st.sharedWorkspaceId,
                validPath = st.relativePath,
                maxBytes = maxBytes,
            )
        }
    }

    private suspend fun loadBoundedTextPreviewInternal(
        gen: Long,
        hostId: String,
        sharedWorkspaceId: String,
        validPath: String,
        maxBytes: Int,
    ) {
        try {
            val (preview, format) = RemoteFileTransfer.fetchLegacyTextPreview(
                hostId = hostId,
                sharedWorkspaceId = sharedWorkspaceId,
                relativePath = validPath,
                maxBytes = maxBytes,
            )
            if (fileViewerGen.get() != gen) return
            _fileViewerState.update { cur ->
                if (cur.viewerGen != gen) cur
                else cur.copy(
                    isLoading = false,
                    legacyPreview = preview,
                    legacyFormat = format,
                    textPreviewLimitBytes = maxBytes,
                    error = null,
                )
            }
        } catch (e: CancellationException) {
            throw e
        } catch (e: RemoteFileException) {
            if (fileViewerGen.get() != gen) return
            _fileViewerState.update { cur ->
                if (cur.viewerGen != gen) cur else cur.copy(isLoading = false, error = e)
            }
        } catch (e: Exception) {
            if (fileViewerGen.get() != gen) return
            _fileViewerState.update { cur ->
                if (cur.viewerGen != gen) cur
                else cur.copy(
                    isLoading = false,
                    error = RemoteFileException(
                        kind = RemoteFileErrorKind.GENERIC,
                        code = "read_file_failed",
                        message = e.message ?: "读取文本预览失败",
                    ),
                )
            }
        }
    }

    private suspend fun fetchOriginalForCurrentGen(
        gen: Long,
        hostId: String,
        sharedWorkspaceId: String,
        validPath: String,
        forceRefresh: Boolean,
    ): CachedRemoteFile? {
        try {
            val cached = RemoteFileTransfer.fetchOriginalToCache(
                context = app,
                hostId = hostId,
                sharedWorkspaceId = sharedWorkspaceId,
                relativePath = validPath,
                forceRefresh = forceRefresh,
                onProgress = { received, total ->
                    _fileViewerState.update { st ->
                        if (st.viewerGen == gen && st.isOpen) {
                            st.copy(receivedBytes = received, totalBytes = total)
                        } else st
                    }
                },
            )
            if (fileViewerGen.get() != gen) return null
            RemoteFileTransfer.acquirePreviewRef(cached)
            _fileViewerState.update { st ->
                if (st.viewerGen != gen) {
                    RemoteFileTransfer.releasePreviewRef(app, cached)
                    st
                } else {
                    st.cachedFile?.let { old ->
                        if (old.identity != cached.identity) {
                            RemoteFileTransfer.releasePreviewRef(app, old)
                        }
                    }
                    st.copy(
                        isLoading = false,
                        receivedBytes = cached.totalBytes,
                        totalBytes = cached.totalBytes,
                        cachedFile = cached,
                        error = null,
                    )
                }
            }
            return cached
        } catch (e: CancellationException) {
            throw e
        } catch (e: RemoteFileException) {
            if (fileViewerGen.get() != gen) return null
            if (e.kind == RemoteFileErrorKind.PERMISSION_DENIED_FILE_BYTES) {
                refreshHostCapabilitiesSilently(hostId, sharedWorkspaceId)
            }
            _fileViewerState.update { st ->
                if (st.viewerGen != gen) st else st.copy(isLoading = false, error = e)
            }
            return null
        } catch (e: Exception) {
            if (fileViewerGen.get() != gen) return null
            _fileViewerState.update { st ->
                if (st.viewerGen != gen) st
                else st.copy(
                    isLoading = false,
                    error = RemoteFileException(
                        kind = RemoteFileErrorKind.GENERIC,
                        code = "transfer_error",
                        message = e.message ?: "读取文件失败",
                        canFallbackToTextPreview = RemoteFileTransfer.looksLikeTextPath(validPath),
                    ),
                )
            }
            return null
        }
    }

    private fun refreshHostCapabilitiesSilently(hostId: String, sharedWorkspaceId: String?) {
        viewModelScope.launch {
            runCatching { PeerClient.getCapabilities(hostId, sharedWorkspaceId) }
                .onSuccess { fresh -> storeScopedCapabilities(hostId, sharedWorkspaceId, fresh) }
        }
    }

    fun cancelFileViewerLoad() {
        closeFileViewer()
    }

    fun closeFileViewer() {
        val prev = _fileViewerState.value
        fileViewerGen.incrementAndGet()
        cancelAllFileJobsAndClearSaf()
        prev.cachedFile?.let { RemoteFileTransfer.releasePreviewRef(app, it) }
        _fileViewerState.value = FileViewerUiState()
    }

    fun saveCurrentViewerFileToDownloadsApi29Plus() {
        val st = _fileViewerState.value
        if (!st.isOpen || st.isSavingDownload) return
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return

        val gen = st.viewerGen
        fileSaveJob?.cancel()
        _fileViewerState.update {
            if (it.viewerGen == gen) {
                it.copy(isSavingDownload = true, saveWrittenBytes = 0L, saveTotalBytes = it.cachedFile?.totalBytes ?: 0L)
            } else it
        }

        fileSaveJob = viewModelScope.launch {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
                _fileViewerState.update { if (it.viewerGen == gen) it.copy(isSavingDownload = false) else it }
                return@launch
            }
            val cached = st.cachedFile ?: run {
                val fetched = fetchOriginalForCurrentGen(
                    gen = gen,
                    hostId = st.hostId,
                    sharedWorkspaceId = st.sharedWorkspaceId,
                    validPath = st.relativePath,
                    forceRefresh = false,
                )
                if (fetched == null) {
                    _fileViewerState.update { if (it.viewerGen == gen) it.copy(isSavingDownload = false) else it }
                    return@launch
                }
                fetched
            }

            val expectedIdentity = cached.identity
            val isStillValid = {
                fileViewerGen.get() == gen &&
                    _fileViewerState.value.isOpen &&
                    _fileViewerState.value.cachedFile?.identity == expectedIdentity
            }

            try {
                val saved = RemoteFileTransfer.saveToPublicDownloadsApi29Plus(
                    context = app,
                    cached = cached,
                    isStillValid = isStillValid,
                    onProgress = { written, total ->
                        _fileViewerState.update { cur ->
                            if (cur.viewerGen == gen && cur.cachedFile?.identity == expectedIdentity) {
                                cur.copy(saveWrittenBytes = written, saveTotalBytes = total)
                            } else cur
                        }
                    },
                )
                if (!isStillValid()) return@launch
                val nextCount = _savedDownloadsCount.value + 1
                _savedDownloadsCount.value = nextCount
                uiPrefs.edit().putInt(KEY_SAVED_DOWNLOADS_COUNT, nextCount).apply()
                _fileViewerState.update { cur ->
                    if (cur.viewerGen == gen && cur.cachedFile?.identity == expectedIdentity) {
                        cur.copy(
                            isSavingDownload = false,
                            saveWrittenBytes = cached.totalBytes,
                            saveTotalBytes = cached.totalBytes,
                            savedResult = saved,
                        )
                    } else cur
                }
                showToast("已保存至 ${saved.locationLabel}", SbToastKind.Success)
            } catch (e: CancellationException) {
                throw e
            } catch (e: RemoteFileException) {
                handleExportRemoteFileError(gen, cached, e, isShare = false)
            } catch (err: Throwable) {
                if (fileViewerGen.get() != gen) return@launch
                _fileViewerState.update { cur ->
                    if (cur.viewerGen == gen) cur.copy(isSavingDownload = false) else cur
                }
                showToast(err.message ?: "保存到下载目录失败", SbToastKind.Error)
            }
        }
    }

    fun prepareSafExport(): CachedRemoteFile? {
        val st = _fileViewerState.value
        val cached = st.cachedFile ?: return null
        pendingSafRequest = st.viewerGen to cached
        return cached
    }

    fun clearPendingSafExport() {
        pendingSafRequest = null
    }

    fun saveCurrentViewerFileToSafUri(destUri: Uri) {
        val bound = pendingSafRequest
        pendingSafRequest = null
        if (bound == null) {
            // P1-R2-09: Always delete newly created orphan SAF document when context already changed!
            cleanupScope.launch { RemoteFileTransfer.deleteSafDocumentBestEffort(app, destUri) }
            showToast("文件上下文已变更，已取消旧的保存操作", SbToastKind.Warning)
            return
        }
        val (gen, cached) = bound
        val expectedIdentity = cached.identity
        val isStillValid = {
            fileViewerGen.get() == gen &&
                _fileViewerState.value.isOpen &&
                _fileViewerState.value.cachedFile?.identity == expectedIdentity
        }
        if (!isStillValid()) {
            cleanupScope.launch { RemoteFileTransfer.deleteSafDocumentBestEffort(app, destUri) }
            showToast("当前已切换到其他文件，已取消旧的保存操作", SbToastKind.Warning)
            return
        }

        fileSaveJob?.cancel()
        _fileViewerState.update { cur ->
            if (cur.viewerGen == gen && cur.cachedFile?.identity == expectedIdentity) {
                cur.copy(isSavingDownload = true, saveWrittenBytes = 0L, saveTotalBytes = cached.totalBytes)
            } else cur
        }

        fileSaveJob = viewModelScope.launch {
            try {
                val saved = RemoteFileTransfer.copyCachedFileToUri(
                    context = app,
                    cached = cached,
                    destUri = destUri,
                    isStillValid = isStillValid,
                    onProgress = { written, total ->
                        _fileViewerState.update { cur ->
                            if (cur.viewerGen == gen && cur.cachedFile?.identity == expectedIdentity) {
                                cur.copy(saveWrittenBytes = written, saveTotalBytes = total)
                            } else cur
                        }
                    },
                )
                if (!isStillValid()) return@launch
                val nextCount = _savedDownloadsCount.value + 1
                _savedDownloadsCount.value = nextCount
                uiPrefs.edit().putInt(KEY_SAVED_DOWNLOADS_COUNT, nextCount).apply()
                _fileViewerState.update { cur ->
                    if (cur.viewerGen == gen && cur.cachedFile?.identity == expectedIdentity) {
                        cur.copy(
                            isSavingDownload = false,
                            saveWrittenBytes = cached.totalBytes,
                            saveTotalBytes = cached.totalBytes,
                            savedResult = saved,
                        )
                    } else cur
                }
                showToast("已保存文件：${saved.displayName}", SbToastKind.Success)
            } catch (e: CancellationException) {
                throw e
            } catch (e: RemoteFileException) {
                handleExportRemoteFileError(gen, cached, e, isShare = false)
            } catch (err: Throwable) {
                if (fileViewerGen.get() != gen) return@launch
                _fileViewerState.update { cur ->
                    if (cur.viewerGen == gen) cur.copy(isSavingDownload = false) else cur
                }
                showToast(err.message ?: "保存文件失败", SbToastKind.Error)
            }
        }
    }

    fun openCurrentViewerFileExternally(shareMode: Boolean) {
        val st = _fileViewerState.value
        if (!st.isOpen || st.isSharing) return
        val gen = st.viewerGen

        fileShareJob?.cancel()
        _fileViewerState.update { if (it.viewerGen == gen) it.copy(isSharing = true) else it }

        fileShareJob = viewModelScope.launch {
            val cached = st.cachedFile ?: run {
                val fetched = fetchOriginalForCurrentGen(
                    gen = gen,
                    hostId = st.hostId,
                    sharedWorkspaceId = st.sharedWorkspaceId,
                    validPath = st.relativePath,
                    forceRefresh = false,
                )
                if (fetched == null) {
                    _fileViewerState.update { if (it.viewerGen == gen) it.copy(isSharing = false) else it }
                    return@launch
                }
                fetched
            }

            val expectedIdentity = cached.identity
            val isStillValid = {
                fileViewerGen.get() == gen &&
                    _fileViewerState.value.isOpen &&
                    _fileViewerState.value.cachedFile?.identity == expectedIdentity
            }

            // P2-R2-02: Unknown/conflict binaries are save-only (block BOTH ACTION_VIEW and ACTION_SEND!)
            if (cached.format == RemoteFileFormat.BINARY) {
                _fileViewerState.update { if (it.viewerGen == gen) it.copy(isSharing = false) else it }
                showToast("未知或格式冲突文件仅支持保存到本地", SbToastKind.Warning)
                return@launch
            }

            try {
                val matchingSaved = _fileViewerState.value.savedResult
                    ?.takeIf { it.fileIdentity == expectedIdentity }
                val uri = RemoteFileTransfer.resolveShareUri(
                    context = app,
                    cached = cached,
                    existingPublicResult = matchingSaved,
                )
                if (!isStillValid()) return@launch
                _fileViewerState.update { cur ->
                    if (cur.viewerGen == gen) cur.copy(isSharing = false) else cur
                }
                val launched = if (shareMode) {
                    RemoteFileTransfer.shareWithOtherApp(app, uri, cached.mimeType, cached.displayName)
                } else {
                    RemoteFileTransfer.openWithSystemApp(app, uri, cached.mimeType, cached.displayName)
                }
                if (!launched) {
                    showToast("未找到可处理该文件类型的系统应用", SbToastKind.Warning)
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: RemoteFileException) {
                handleExportRemoteFileError(gen, cached, e, isShare = true)
            } catch (err: Throwable) {
                if (fileViewerGen.get() != gen) return@launch
                _fileViewerState.update { cur ->
                    if (cur.viewerGen == gen) cur.copy(isSharing = false) else cur
                }
                showToast(err.message ?: "调起系统应用失败", SbToastKind.Error)
            }
        }
    }

    private fun handleExportRemoteFileError(
        gen: Long,
        cached: CachedRemoteFile,
        e: RemoteFileException,
        isShare: Boolean,
    ) {
        if (fileViewerGen.get() != gen) return
        val shouldEvict = e.kind in setOf(
            RemoteFileErrorKind.PERMISSION_DENIED_FILE_BYTES,
            RemoteFileErrorKind.SECURITY_PATH_REJECTED,
            RemoteFileErrorKind.FILE_CHANGED_OR_CORRUPT,
            RemoteFileErrorKind.NOT_FOUND,
        )
        if (shouldEvict) {
            RemoteFileTransfer.releasePreviewRef(app, cached)
            refreshHostCapabilitiesSilently(cached.hostId, cached.sharedWorkspaceId)
        }
        _fileViewerState.update { cur ->
            if (cur.viewerGen != gen) cur
            else cur.copy(
                isSavingDownload = false,
                isSharing = false,
                cachedFile = if (shouldEvict) null else cur.cachedFile,
                savedResult = if (shouldEvict) null else cur.savedResult,
                error = if (shouldEvict) e else cur.error,
            )
        }
        showToast(
            e.message.ifBlank { if (isShare) "分享前校验失败" else "保存前校验失败" },
            SbToastKind.Warning,
        )
    }

    override fun onCleared() {
        cancelAllFileJobsAndClearSaf()
        _fileViewerState.value.cachedFile?.let { RemoteFileTransfer.releasePreviewRef(app, it) }
        activeThreadSubscribeJob?.cancel()
        deepLinkJob?.cancel()
        homeRefreshJob?.cancel()
        homeLoadMoreJob?.cancel()
        attentionRefreshJob?.cancel()
        attentionLoadMoreJob?.cancel()
        searchDebounceJob?.cancel()
        searchLoadMoreJob?.cancel()
        createThreadJob?.cancel()
        transcriptRecoveryJob?.cancel()
        filesDirJob?.cancel()
        changesJob?.cancel()
        cancelSubSessionsJobs()
        indexInvalidationJobs.values.forEach { it.cancel() }
        indexInvalidationJobs.clear()
        unsubscribeActiveIfAny()
        unsubscribeIndexIfAny()
        super.onCleared()
    }

    companion object {
        private const val KEY_THEME_PREF = "sb_theme_preference"
        private const val KEY_SAVED_DOWNLOADS_COUNT = "sb_saved_downloads_count"
        private const val KEY_ACTIVE_HOME_TAB = "sb_active_home_tab"
        private const val KEY_LAST_DETAIL_HOST = "sb_last_detail_host"
        private const val KEY_LAST_DETAIL_THREAD = "sb_last_detail_thread"
        private const val KEY_LAST_DETAIL_WS = "sb_last_detail_ws"
        private const val MAX_PRE_SNAPSHOT_BUFFER = 256
        private const val MAX_CATCHUP_PAGES = 20
        private const val MAX_LOCATE_PENDING_PAGES = 10
        private const val MAX_ANCHOR_RESTORE_PAGES = 15
        private const val MAX_LEGACY_FILL_PAGES = 6
        private const val MAX_PRESERVE_REFRESH_PAGES = 6
        private const val LEGACY_TARGET_PAGE_FILL = 20
    }
}

private fun <K, V> TreeMap<K, V>.firstKeyOrNull(): K? = if (isEmpty()) null else firstKey()
private fun <K, V> TreeMap<K, V>.lastKeyOrNull(): K? = if (isEmpty()) null else lastKey()
