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
    val indexRows: List<RemoteThreadIndexRow> = emptyList(),
    val attentionRows: List<RemoteThreadIndexRow> = emptyList(),
    val attentionNextCursor: String? = null,
    val attentionHasMore: Boolean = false,
    val attentionIsLoading: Boolean = false,
    val attentionIsLoadingMore: Boolean = false,
    val attentionError: String? = null,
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

    private val _activeHomeTab = MutableStateFlow(SbHomeTab.Sessions)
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

    private val scrollAnchorsByThread = HashMap<ThreadKey, ThreadScrollAnchor>()
    private var homeScrollAnchor: ThreadScrollAnchor = ThreadScrollAnchor()

    private val _toast = MutableStateFlow<SbToast?>(null)
    val toast: StateFlow<SbToast?> = _toast.asStateFlow()

    // Transcript & pre-snapshot bounded event buffer (`P1-R1-08`)
    private val transcriptBySeq = TreeMap<Long, SequencedTranscriptItem>()
    private var isSnapshotReady = false
    private val preSnapshotBuffer = ArrayDeque<MobileBridgeEvent.ThreadStreamEvent>()
    private var preSnapshotBufferOverflow = false

    // Monotonic generation counters for strict async isolation (`P0-R1-02`, `P1-R1-09`, `P1-R1-10`, `P1-R1-19`)
    private val openGenerationCounter = AtomicLong(0L)
    private val homeRefreshCounter = AtomicLong(0L)
    private val attentionRefreshCounter = AtomicLong(0L)
    private val searchRefreshCounter = AtomicLong(0L)
    private val subSessionsGen = AtomicLong(0L)
    private val filesGen = AtomicLong(0L)
    private val fileViewerGen = AtomicLong(0L)
    private val indexSubGen = AtomicLong(0L)
    private val pairingPreviewGen = AtomicLong(0L)

    // Structured job handles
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

    // Detached scope ONLY for best-effort cleanup when ViewModel is cleared (`P1-R1-09`)
    private val cleanupScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    init {
        viewModelScope.launch {
            runCatching { PeerClient.ensureInitialized(app) }
            if (hostStore.currentHosts().isNotEmpty()) {
                SbRelayForegroundService.startOrSync(app)
                refreshHome()
            }
        }
        observeServiceEvents()
        observeDroppedEvents()
    }

    // -----------------------------------------------------------------------
    // Theme, Pins (strict host-scoped `P1-R1-15`), Drafts & Scroll Anchors
    // -----------------------------------------------------------------------

    private fun migrateInitialPins(): Set<String> {
        val raw = uiPrefs.getStringSet("pinned_threads", emptySet()).orEmpty().toSet()
        if (raw.isEmpty()) return emptySet()
        val paired = hostStore.currentHosts()
        // Only migrate legacy bare thread IDs when unambiguous (exactly 1 paired host) (`P1-R1-15`)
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
    }

    fun isThreadPinned(hostId: String, threadId: String): Boolean {
        val scopedKey = "$hostId:$threadId"
        return scopedKey in _pinnedThreadIds.value
    }

    fun togglePinThread(hostId: String, threadId: String) {
        val scopedKey = "$hostId:$threadId"
        val current = _pinnedThreadIds.value
        val alreadyPinned = scopedKey in current
        val next = if (alreadyPinned) {
            current - scopedKey
        } else {
            current + scopedKey
        }
        _pinnedThreadIds.value = next
        uiPrefs.edit().putStringSet("pinned_threads", next).apply()
        showToast(if (!alreadyPinned) "已置顶会话" else "已取消置顶", SbToastKind.Success)
    }

    fun updateDraft(hostId: String, threadId: String, text: String) {
        val key = ThreadKey(hostId, threadId)
        _draftsByThread.update { map ->
            if (text.isEmpty()) map - key else map + (key to text)
        }
    }

    fun clearDraft(hostId: String, threadId: String) {
        val key = ThreadKey(hostId, threadId)
        _draftsByThread.update { it - key }
    }

    fun saveScrollAnchor(hostId: String, threadId: String, firstVisibleIndex: Int, firstVisibleOffset: Int) {
        scrollAnchorsByThread[ThreadKey(hostId, threadId)] = ThreadScrollAnchor(firstVisibleIndex, firstVisibleOffset)
    }

    fun getScrollAnchor(hostId: String, threadId: String): ThreadScrollAnchor? =
        scrollAnchorsByThread[ThreadKey(hostId, threadId)]

    fun saveHomeScrollAnchor(firstVisibleIndex: Int, firstVisibleOffset: Int) {
        homeScrollAnchor = ThreadScrollAnchor(firstVisibleIndex, firstVisibleOffset)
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
                if (detail.hostId == current.hostId && detail.threadId == current.threadId && !detail.isLoading) {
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
    // Service Push Event Loop & Epoch-Safe Subscriptions (`P1-R1-08`, `P1-R1-09`)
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
                    // Event bus overflowed -> force clean resync of active view (`P1-R1-08`)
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
            // Cancel in-flight file transfer/save/share jobs for disconnected host (`P0-R1-01`)
            val viewer = _fileViewerState.value
            if (viewer.isOpen && viewer.hostId == event.hostId) {
                cancelAllFileJobsAndClearSaf()
                if (viewer.isLoading || viewer.isSavingDownload || viewer.isSharing) {
                    _fileViewerState.update { st ->
                        if (st.hostId == event.hostId) {
                            st.copy(
                                isLoading = false,
                                isSavingDownload = false,
                                isSharing = false,
                                error = if (st.cachedFile == null && st.legacyPreview == null) {
                                    RemoteFileException(
                                        RemoteFileErrorKind.GENERIC,
                                        "host_disconnected",
                                        "主机连接已断开，文件读取已中断，重连后可重试。",
                                    )
                                } else st.error,
                            )
                        } else st
                    }
                    showToast("主机连接已断开，文件传输已中断", SbToastKind.Warning)
                }
            }
            return
        }

        val currentRoute = _route.value
        if (currentRoute is SbRoute.ThreadDetail && currentRoute.hostId == event.hostId) {
            val afterSeq = transcriptBySeq.lastKeyOrNull()?.minus(1L)?.coerceAtLeast(0L)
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
        val activeSub = activeIndexSub ?: return
        if (activeSub.hostId != event.hostId) return
        // Strict subscriptionId + connectionEpoch matching (`P1-R1-09`)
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

        val currentEpoch = hostStatuses.value[event.hostId]?.connectionEpoch ?: 0L
        val isRevocationReason = event.reason in setOf("grant_changed", "grant_expired", "unauthorized")
        val isNotStaleEpoch = currentEpoch == 0L || event.connectionEpoch == 0L || event.connectionEpoch >= currentEpoch

        if (!matchesCurrentSub && !(isRevocationReason && isNotStaleEpoch)) {
            // Stale close event from an already superseded subscription — ignore completely (`P1-R1-09`)
            return
        }

        if (matchesCurrentSub) {
            activeIndexSub = null
        }

        if (isRevocationReason) {
            // P0-R1-01: Immediate revocation cleanup for grant_changed / grant_expired / unauthorized!
            invalidateHostSensitiveStateOnRevocation(event.hostId, event.reason)
            return
        }

        if (selectedHostId.value == event.hostId && _route.value is SbRoute.Home) {
            refreshHome()
        }
    }

    private fun invalidateHostSensitiveStateOnRevocation(hostId: String, reason: String) {
        RemoteFileTransfer.clearHostCache(app, hostId)

        // Immediately invalidate open file viewer for this host (`P0-R1-01`)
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

        // Clear sensitive cached drawer lists & refresh capabilities for active detail
        val detail = _threadState.value
        if (detail.hostId == hostId) {
            filesGen.incrementAndGet()
            filesDirJob?.cancel()
            changesJob?.cancel()
            _filesState.value = FilesDrawerState()
            val expectedGen = openGenerationCounter.get()
            viewModelScope.launch {
                runCatching { PeerClient.getCapabilities(hostId, detail.sharedWorkspaceId) }
                    .onSuccess { freshCaps ->
                        if (openGenerationCounter.get() != expectedGen) return@onSuccess
                        _threadState.update { st ->
                            if (st.hostId == hostId) {
                                st.copy(capabilities = freshCaps, capabilitiesError = null)
                            } else st
                        }
                    }
                    .onFailure { err ->
                        if (openGenerationCounter.get() != expectedGen) return@onFailure
                        _threadState.update { st ->
                            if (st.hostId == hostId) {
                                st.copy(
                                    capabilities = null,
                                    capabilitiesError = err.message ?: "权限已变更，请重新校准",
                                )
                            } else st
                        }
                    }
            }
        }

        showToast("主机授权已变更，正在重新同步权限", SbToastKind.Warning)
        if (selectedHostId.value == hostId) {
            refreshHome()
        }
    }

    private fun scheduleCoalescedIndexRefresh(hostId: String) {
        // Per-host debounce map so other hosts never cancel current host's pending refresh (`P1-R1-09`)
        indexInvalidationJobs[hostId]?.cancel()
        indexInvalidationJobs[hostId] = viewModelScope.launch {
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
                refreshDetailRootRollup(
                    hostId = detail.hostId,
                    rootThreadId = detail.detailStack.firstOrNull()?.threadId ?: detail.threadId,
                    expectedGen = openGenerationCounter.get(),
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

            val currentStatusEpoch = hostStatuses.value[hostId]?.connectionEpoch ?: 0L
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
                        // Host switched while subscribe RPC was in-flight — clean up stale sub (`P1-R1-09`)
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

        // P1-R1-08: Buffer events arriving BEFORE subscribeThread snapshot is installed!
        if (!isSnapshotReady) {
            if (preSnapshotBuffer.size >= MAX_PRE_SNAPSHOT_BUFFER) {
                preSnapshotBuffer.removeFirst()
                preSnapshotBufferOverflow = true
            }
            preSnapshotBuffer.addLast(event)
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
     * Multi-page catch-up for `thread_view_lagged` (`P1-R1-08`):
     * 1. Re-reads from `(lastSeq - 1)` to overwrite in-place updates on the last item.
     * 2. Loops while `page.hasNewer` (bounded 20 pages), sending `ackSubscriptionId` on final tail page.
     * 3. Re-calibrates authoritative `summary.state` and `pendingInteractions` via fresh subscribe handover,
     *    falling back cleanly to full tail resubscribe on overflow or failure.
     */
    private fun recoverLaggedTranscript(expectedGen: Long) {
        val active = _threadState.value
        if (active.hostId.isBlank() || active.threadId.isBlank()) return
        transcriptRecoveryJob?.cancel()
        transcriptRecoveryJob = viewModelScope.launch {
            try {
                var cursorSeq = transcriptBySeq.lastKeyOrNull()?.minus(1L)?.coerceAtLeast(0L)
                var caughtUp = false
                for (step in 0 until MAX_CATCHUP_PAGES) {
                    if (openGenerationCounter.get() != expectedGen) return@launch
                    val page = PeerClient.loadTranscriptSnapshot(
                        hostId = active.hostId,
                        threadId = active.threadId,
                        sharedWorkspaceId = active.sharedWorkspaceId,
                        afterSeq = cursorSeq,
                        limit = 80,
                    )
                    if (openGenerationCounter.get() != expectedGen) return@launch
                    page.items.forEach { transcriptBySeq[it.itemSeq] = it }
                    publishTranscript()
                    val latest = page.latestSeq ?: page.items.maxOfOrNull { it.itemSeq }
                    if (!page.hasNewer || latest == null || latest == cursorSeq) {
                        caughtUp = !page.hasNewer
                        break
                    }
                    cursorSeq = latest
                }

                if (openGenerationCounter.get() != expectedGen) return@launch
                if (caughtUp) {
                    // Send confirming ACK on current caught-up tail
                    val ackAfterSeq = transcriptBySeq.lastKeyOrNull()?.minus(1L)?.coerceAtLeast(0L)
                    runCatching {
                        PeerClient.loadTranscriptSnapshot(
                            hostId = active.hostId,
                            threadId = active.threadId,
                            sharedWorkspaceId = active.sharedWorkspaceId,
                            afterSeq = ackAfterSeq,
                            limit = 40,
                            ackSubscriptionId = active.subscriptionId,
                            connectionEpoch = active.connectionEpoch.takeIf { it > 0L },
                        )
                    }.onSuccess { tailPage ->
                        if (openGenerationCounter.get() == expectedGen) {
                            tailPage.items.forEach { transcriptBySeq[it.itemSeq] = it }
                            publishTranscript()
                        }
                    }
                    // Also re-calibrate authoritative thread state & pendingInteractions
                    resubscribeActiveThread(
                        hostId = active.hostId,
                        threadId = active.threadId,
                        sharedWorkspaceId = active.sharedWorkspaceId,
                        afterSeq = transcriptBySeq.lastKeyOrNull()?.minus(1L)?.coerceAtLeast(0L),
                    )
                } else {
                    resubscribeActiveThread(
                        hostId = active.hostId,
                        threadId = active.threadId,
                        sharedWorkspaceId = active.sharedWorkspaceId,
                        afterSeq = null,
                    )
                }
            } catch (e: CancellationException) {
                throw e
            } catch (_: Throwable) {
                if (openGenerationCounter.get() == expectedGen) {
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
    // Navigation, Ancestry Stack & Strict Deep Link (`P1-R1-17`)
    // -----------------------------------------------------------------------

    fun openPairing() {
        pairingPreviewGen.incrementAndGet()
        _pairingState.value = PairingUiState()
        _route.value = SbRoute.Pairing
    }

    fun navigateHome() {
        closeFileViewer()
        closeSubSessionsSheet()
        transcriptRecoveryJob?.cancel()
        filesGen.incrementAndGet()
        filesDirJob?.cancel()
        changesJob?.cancel()
        unsubscribeActiveIfAny()
        openGenerationCounter.incrementAndGet()
        isSnapshotReady = false
        preSnapshotBuffer.clear()
        preSnapshotBufferOverflow = false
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
     * Strict deep link handling (`P1-R1-17`):
     * Never switches selected host or cancels notifications until `subscribeThread` proves the
     * target thread on the paired host is authorized and reachable.
     */
    fun openDeepLink(hostId: String, threadId: String) {
        val cleanHost = hostId.trim()
        val cleanThread = threadId.trim()
        if (cleanHost.isEmpty() || cleanThread.isEmpty()) return
        if (hostStore.findHost(cleanHost) == null) {
            showToast("未找到已配对主机，无法打开该会话链接", SbToastKind.Warning)
            return
        }
        SbRelayForegroundService.startOrSync(app)
        openThreadInternal(
            hostId = cleanHost,
            threadId = cleanThread,
            sharedWorkspaceId = null,
            knownStack = null,
            knownTitle = null,
            fromDeepLink = true,
        )
    }

    // -----------------------------------------------------------------------
    // Pairing (`P1-R1-19` — strict code/preview binding & generation check)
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
    // Hosts & Home (v2 Denoised Thread Index + Multi-View Pagination + Legacy)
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
        val caps = _homeState.value.capabilities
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
                unsubscribeActiveIfAny()
                openGenerationCounter.incrementAndGet()
            }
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
        refreshThreadsOnly()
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
        refreshThreadsOnly()
    }

    fun refreshHome() {
        val hostId = selectedHostId.value ?: return
        val host = hostStore.findHost(hostId)
        homeRefreshJob?.cancel()
        homeLoadMoreJob?.cancel()
        val gen = homeRefreshCounter.incrementAndGet()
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
                    // P1-R1-13 & P1-R1-16: Do NOT treat transient capability failure as legacy host!
                    return@runCatching HomeRefreshBundle(
                        workspaces = workspaces,
                        selectedWorkspaceId = selectedWs,
                        caps = null,
                        capsError = capsErr ?: "获取主机能力配置失败，请重试",
                        mainPage = null,
                        boardPage = null,
                        attentionPage = null,
                        attentionErr = null,
                    )
                }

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
                // Always keep an authoritative `mainRows` copy for Pinned Shelf & Sidebar (`P1-R1-15`)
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
                _homeState.update { st ->
                    val resolvedAttnRows = attn?.rows ?: emptyList()
                    val resolvedAttnCount = board.attentionCount
                        ?: attn?.attentionCount
                        ?: if (bundle.attentionErr == null) resolvedAttnRows.size else st.attentionThreadCount
                    st.copy(
                        workspaces = bundle.workspaces,
                        selectedWorkspaceId = bundle.selectedWorkspaceId,
                        capabilities = bundle.caps,
                        capabilitiesError = null,
                        mainRows = main?.rows ?: st.mainRows,
                        indexRows = board.rows,
                        nextCursor = board.nextCursor,
                        hasMore = board.hasMore,
                        attentionRows = if (bundle.attentionErr == null) resolvedAttnRows else emptyList(),
                        attentionNextCursor = attn?.nextCursor,
                        attentionHasMore = attn?.hasMore ?: false,
                        attentionError = bundle.attentionErr,
                        attentionThreadCount = resolvedAttnCount,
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

    fun refreshThreadsOnly() {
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
        _homeState.update { it.copy(isRefreshing = true, errorMessage = null) }

        homeRefreshJob = viewModelScope.launch {
            runCatching {
                val board = fetchBoardPage(
                    hostId = hostId,
                    caps = caps,
                    workspaceId = snapshot.selectedWorkspaceId,
                    harness = snapshot.selectedHarness,
                    mode = snapshot.boardMode,
                    scope = snapshot.boardScope,
                    cursor = null,
                )
                val main = if (snapshot.boardMode == HomeBoardMode.MAIN && snapshot.boardScope == HomeBoardScope.ALL && snapshot.selectedHarness == null) {
                    board
                } else {
                    null
                }
                val attnWs = if (snapshot.attentionAllWorkspaces) null else snapshot.selectedWorkspaceId
                val attnResult = runCatching { fetchAttentionPage(hostId, caps, attnWs, cursor = null) }
                Triple(board, main, attnResult)
            }.onSuccess { (board, main, attnResult) ->
                if (homeRefreshCounter.get() != gen || selectedHostId.value != hostId) return@onSuccess
                val attn = attnResult.getOrNull()
                val attnErr = attnResult.exceptionOrNull()?.message
                _homeState.update { st ->
                    val attnRows = attn?.rows ?: emptyList()
                    val attnCount = board.attentionCount
                        ?: attn?.attentionCount
                        ?: if (attnErr == null) attnRows.size else st.attentionThreadCount
                    st.copy(
                        mainRows = main?.rows ?: st.mainRows,
                        indexRows = board.rows,
                        nextCursor = board.nextCursor,
                        hasMore = board.hasMore,
                        attentionRows = if (attnErr == null) attnRows else emptyList(),
                        attentionNextCursor = attn?.nextCursor,
                        attentionHasMore = attn?.hasMore ?: false,
                        attentionError = attnErr,
                        attentionThreadCount = attnCount,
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
                // Strict query & generation guard (`P1-R1-10`)
                if (homeRefreshCounter.get() != gen || curKey != expectedKey) return@onSuccess
                _homeState.update { st ->
                    val existingKeys = st.indexRows.map { it.key }.toSet()
                    val merged = st.indexRows + pageData.rows.filterNot { it.key in existingKeys }
                    val nextMain = if (st.boardMode == HomeBoardMode.MAIN && st.boardScope == HomeBoardScope.ALL && st.selectedHarness == null) {
                        merged
                    } else {
                        st.mainRows
                    }
                    st.copy(
                        mainRows = nextMain,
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
        attentionRefreshJob?.cancel()
        attentionLoadMoreJob?.cancel()
        val gen = attentionRefreshCounter.incrementAndGet()
        _homeState.update { it.copy(attentionIsLoading = true, attentionError = null) }

        attentionRefreshJob = viewModelScope.launch {
            runCatching {
                fetchAttentionPage(hostId, caps, wsId, cursor = null)
            }.onSuccess { page ->
                if (attentionRefreshCounter.get() != gen || selectedHostId.value != hostId) return@onSuccess
                _homeState.update { st ->
                    st.copy(
                        attentionRows = page.rows,
                        attentionNextCursor = page.nextCursor,
                        attentionHasMore = page.hasMore,
                        attentionThreadCount = page.attentionCount ?: page.rows.size,
                        attentionIsLoading = false,
                        attentionIsLoadingMore = false,
                        attentionError = null,
                    )
                }
            }.onFailure { err ->
                if (attentionRefreshCounter.get() != gen || selectedHostId.value != hostId) return@onFailure
                // P1-R1-11: Do NOT keep stale attention rows silently when query fails!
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
        val gen = attentionRefreshCounter.get()
        attentionLoadMoreJob?.cancel()
        _homeState.update { it.copy(attentionIsLoadingMore = true) }

        attentionLoadMoreJob = viewModelScope.launch {
            runCatching {
                fetchAttentionPage(hostId, caps, wsId, cursor = cursor)
            }.onSuccess { page ->
                val cur = _homeState.value
                val curWs = if (cur.attentionAllWorkspaces) null else cur.selectedWorkspaceId
                if (attentionRefreshCounter.get() != gen || selectedHostId.value != hostId || curWs != wsId) {
                    return@onSuccess
                }
                _homeState.update { st ->
                    val existing = st.attentionRows.map { it.key }.toSet()
                    st.copy(
                        attentionRows = st.attentionRows + page.rows.filterNot { it.key in existing },
                        attentionNextCursor = page.nextCursor,
                        attentionHasMore = page.hasMore,
                        attentionIsLoadingMore = false,
                    )
                }
            }.onFailure { err ->
                if (attentionRefreshCounter.get() != gen || selectedHostId.value != hostId) return@onFailure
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
                    hasMore = res.hasMore,
                    isLegacy = false,
                )
            } catch (err: PeerBridgeException) {
                if (err.code != "unknown_method") throw err
            }
        }

        // Legacy host fallback (`P1-R1-13`): loop server cursors up to 6 pages until filtered rows fill
        // (>= 20 items) or server truly reaches end so 120 delegated children never produce a fake empty home!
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
                    hasMore = res.hasMore,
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
                    HomeBoardScope.ATTENTION -> row.selfNeedsAttention || row.hasAnyAttention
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
            attentionCount = if (scope == HomeBoardScope.ATTENTION) collected.size else null,
            unclassifiedCount = 0,
            automationCount = 0,
            nextCursor = if (hasMore) nextCursor else null,
            hasMore = hasMore,
            isLegacy = true,
        )
    }

    // -----------------------------------------------------------------------
    // Isolated Search with Pagination (`P1-R1-10`, `P1-R1-11`)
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

        val caps = _homeState.value.capabilities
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
                Triple(res.rows, res.nextCursor, res.hasMore)
            } else {
                val legacy = PeerClient.listThreads(
                    hostId = hostId,
                    sharedWorkspaceId = workspaceId,
                    search = phrase.takeIf { it.isNotEmpty() },
                    cursor = cursor,
                    limit = 50,
                )
                val rows = legacy.threads
                    .filter { harness == null || it.harness.equals(harness, ignoreCase = true) }
                    .map { RemoteThreadIndexRow(summary = it, isDelegated = it.isMarkedDelegated) }
                Triple(rows, legacy.nextCursor, legacy.hasMore)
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
                    hasMore = hasMore && !nextCursor.isNullOrBlank(),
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
        val caps = _homeState.value.capabilities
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
    // Thread Detail, Ancestry Path & Sub-sessions Panel
    // -----------------------------------------------------------------------

    fun openThread(hostId: String, threadId: String, sharedWorkspaceId: String?, initialTitle: String? = null) {
        openThreadInternal(
            hostId = hostId,
            threadId = threadId,
            sharedWorkspaceId = sharedWorkspaceId,
            knownStack = null,
            knownTitle = initialTitle,
            fromDeepLink = false,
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
            fromDeepLink = false,
        )
    }

    private fun openThreadInternal(
        hostId: String,
        threadId: String,
        sharedWorkspaceId: String?,
        knownStack: List<ThreadRef>?,
        knownTitle: String?,
        fromDeepLink: Boolean = false,
    ) {
        closeFileViewer()
        closeSubSessionsSheet()
        transcriptRecoveryJob?.cancel()
        filesGen.incrementAndGet()
        filesDirJob?.cancel()
        changesJob?.cancel()
        unsubscribeActiveIfAny()

        transcriptBySeq.clear()
        isSnapshotReady = false
        preSnapshotBuffer.clear()
        preSnapshotBufferOverflow = false

        val gen = openGenerationCounter.incrementAndGet()

        val initialStack = knownStack?.takeIf { it.isNotEmpty() }
            ?: listOf(ThreadRef(hostId, threadId, sharedWorkspaceId, knownTitle))

        val seedRootId = initialStack.first().threadId
        val seededRollup = _homeState.value.mainRows.firstOrNull {
            it.summary.hostId == hostId && it.summary.threadId == seedRootId
        } ?: _homeState.value.indexRows.firstOrNull {
            it.summary.hostId == hostId && it.summary.threadId == seedRootId
        }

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
        )
        _filesState.value = FilesDrawerState()
        if (!fromDeepLink) {
            SbNotificationHelper.cancelThreadActionNotifications(app, hostId, threadId)
        }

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
                val capsResult = runCatching {
                    PeerClient.getCapabilities(hostId, sub.thread.sharedWorkspaceId)
                }
                Triple(sub, capsResult.getOrNull(), capsResult.exceptionOrNull()?.message)
            }.onSuccess { (sub, caps, capsErr) ->
                if (openGenerationCounter.get() != gen) {
                    cleanupScope.launch {
                        runCatching {
                            PeerClient.unsubscribeThread(
                                hostId = hostId,
                                subscriptionId = sub.subscriptionId,
                                connectionEpoch = sub.connectionEpoch.takeIf { it > 0L },
                            )
                        }
                    }
                    return@onSuccess
                }

                // P1-R1-17: Only after deep-link target proves authorized & subscribed do we switch host & clear notifications!
                if (fromDeepLink) {
                    SbNotificationHelper.cancelThreadActionNotifications(app, hostId, threadId)
                    if (selectedHostId.value != hostId) {
                        unsubscribeIndexIfAny()
                        hostStore.selectHost(hostId)
                        resetHomeAndSearchStateForHostSwitch()
                    }
                }

                transcriptBySeq.clear()
                sub.snapshot.items.forEach { transcriptBySeq[it.itemSeq] = it }

                // P1-R1-08: If snapshot reports `has_newer`, catch up all newer pages before opening stream
                var hasNewer = sub.snapshot.hasNewer
                var latestSeq = sub.snapshot.latestSeq ?: transcriptBySeq.lastKeyOrNull()
                var pages = 0
                while (hasNewer && latestSeq != null && pages < MAX_CATCHUP_PAGES) {
                    val newerPage = runCatching {
                        PeerClient.loadTranscriptSnapshot(
                            hostId = hostId,
                            threadId = threadId,
                            sharedWorkspaceId = sub.thread.sharedWorkspaceId,
                            afterSeq = latestSeq,
                            limit = 80,
                        )
                    }.getOrNull() ?: break
                    if (openGenerationCounter.get() != gen) return@onSuccess
                    newerPage.items.forEach { transcriptBySeq[it.itemSeq] = it }
                    val nextLatest = newerPage.latestSeq ?: newerPage.items.maxOfOrNull { it.itemSeq }
                    if (!newerPage.hasNewer || nextLatest == null || nextLatest == latestSeq) break
                    latestSeq = nextLatest
                    hasNewer = newerPage.hasNewer
                    pages++
                }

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
                        capabilitiesError = capsErr,
                    )
                }

                // Replay buffered events matching this subscription & epoch (`P1-R1-08`)
                isSnapshotReady = true
                val buffered = preSnapshotBuffer.toList()
                val overflowed = preSnapshotBufferOverflow
                preSnapshotBuffer.clear()
                preSnapshotBufferOverflow = false
                for (ev in buffered) {
                    val subMatches = ev.subscriptionId == 0L || ev.subscriptionId == sub.subscriptionId
                    val epochMatches = ev.connectionEpoch == 0L || sub.connectionEpoch == 0L || ev.connectionEpoch == sub.connectionEpoch
                    if (subMatches && epochMatches) {
                        applyThreadStreamEvent(ev)
                    }
                }
                if (overflowed) {
                    recoverLaggedTranscript(gen)
                }

                // Locate any pending interaction whose card sits earlier than the tail snapshot (`P1-R1-11`)
                if (sub.pendingInteractions.isNotEmpty()) {
                    launch { locateTailOutsidePendingInteractions(gen) }
                }

                if (caps?.supportsThreadIndex == true) {
                    launch { loadThreadPath(hostId, threadId, gen) }
                    launch { ensureThreadIndexSubscription(hostId, caps) }
                } else {
                    _threadState.update { it.copy(isLoadingPath = false) }
                }
            }.onFailure { err ->
                if (openGenerationCounter.get() != gen) return@onFailure
                isSnapshotReady = false
                preSnapshotBuffer.clear()
                preSnapshotBufferOverflow = false
                _threadState.update {
                    it.copy(
                        isLoading = false,
                        isLoadingPath = false,
                        pathComplete = false,
                        pathLoadFailed = true,
                        errorMessage = err.message ?: "加载会话失败",
                    )
                }
            }
        }
    }

    fun retryDetailCapabilities() {
        val detail = _threadState.value
        if (detail.hostId.isBlank()) return
        val gen = openGenerationCounter.get()
        viewModelScope.launch {
            runCatching { PeerClient.getCapabilities(detail.hostId, detail.sharedWorkspaceId) }
                .onSuccess { caps ->
                    if (openGenerationCounter.get() != gen) return@onSuccess
                    _threadState.update { it.copy(capabilities = caps, capabilitiesError = null) }
                    if (caps.supportsThreadIndex) {
                        launch { loadThreadPath(detail.hostId, detail.threadId, gen) }
                        launch { ensureThreadIndexSubscription(detail.hostId, caps) }
                    }
                }
                .onFailure { err ->
                    if (openGenerationCounter.get() != gen) return@onFailure
                    _threadState.update { it.copy(capabilitiesError = err.message ?: "获取权限配置失败") }
                }
        }
    }

    /**
     * P1-R1-11: Automatically pulls older pages (up to 10 pages) when `pendingInteractions`
     * references an interaction card outside the initial tail window so the user can always act on it.
     */
    private suspend fun locateTailOutsidePendingInteractions(expectedGen: Long) {
        val current = _threadState.value
        if (current.pendingInteractions.isEmpty() || !current.hasMoreHistory) return
        val missingIds = current.pendingInteractions.map { it.id }.toMutableSet()
        for (seqItem in transcriptBySeq.values) {
            val item = seqItem.item
            if (item is TranscriptItem.Interaction) {
                missingIds.remove(item.card.id)
            }
        }
        if (missingIds.isEmpty()) return

        _threadState.update { it.copy(isLocatingPending = true) }
        try {
            var hasMore = current.hasMoreHistory
            var pages = 0
            while (missingIds.isNotEmpty() && hasMore && pages < MAX_LOCATE_PENDING_PAGES) {
                if (openGenerationCounter.get() != expectedGen) return
                val earliest = transcriptBySeq.firstKeyOrNull() ?: break
                val page = runCatching {
                    PeerClient.loadTranscriptSnapshot(
                        hostId = current.hostId,
                        threadId = current.threadId,
                        sharedWorkspaceId = current.sharedWorkspaceId,
                        beforeSeq = earliest,
                        limit = 40,
                    )
                }.getOrNull() ?: break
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
        } finally {
            if (openGenerationCounter.get() == expectedGen) {
                _threadState.update { it.copy(isLocatingPending = false) }
            }
        }
    }

    /**
     * P1-R1-14: Queries `get_thread_path` WITHOUT restricting `sharedWorkspaceId` so cross-workspace
     * ancestors on the same host remain unbroken!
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
                _threadState.update { st ->
                    // If server returned a truncated path that is shorter than an already-known local stack
                    // ending at the same thread, preserve the richer stack while keeping `pathComplete = res.complete`.
                    val mergedStack = if (!res.complete &&
                        st.detailStack.size > nodes.size &&
                        st.detailStack.lastOrNull()?.threadId == nodes.last().threadId
                    ) {
                        st.detailStack
                    } else {
                        nodes
                    }
                    st.copy(
                        detailStack = mergedStack,
                        pathComplete = res.complete,
                        pathLoadFailed = false,
                        pathTruncatedAtLimit = truncatedAtLimit,
                        isLoadingPath = false,
                    )
                }
                val rootId = _threadState.value.detailStack.first().threadId
                refreshDetailRootRollup(hostId, rootId, expectedGen)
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
            // P1-R1-14: Never retain default `pathComplete = true` when path lookup fails!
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

    /**
     * P1-R1-14: Continue resolving ancestors above a 64-depth truncation boundary.
     */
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
                _threadState.update { st ->
                    val existingIds = st.detailStack.map { it.threadId }.toSet()
                    val prefix = upperNodes.dropLastWhile { it.threadId == oldest.threadId }
                        .filterNot { it.threadId in existingIds }
                    val combined = prefix + st.detailStack
                    st.copy(
                        detailStack = combined,
                        pathComplete = res.complete,
                        pathLoadFailed = false,
                        pathTruncatedAtLimit = !res.complete && upperNodes.size >= 64,
                        isLoadingPath = false,
                    )
                }
                val newRootId = _threadState.value.detailStack.firstOrNull()?.threadId ?: return@onSuccess
                refreshDetailRootRollup(detail.hostId, newRootId, gen)
            }.onFailure {
                if (openGenerationCounter.get() != gen) return@onFailure
                _threadState.update { it.copy(isLoadingPath = false, pathLoadFailed = true) }
            }
        }
    }

    /**
     * P1-R1-14: Prefers authoritative server rollup from `mainRows`. Never overwrites an authoritative
     * server total with partial first-page sums when `childrenRes.hasMore == true`.
     */
    private suspend fun refreshDetailRootRollup(
        hostId: String,
        rootThreadId: String,
        expectedGen: Long,
    ) {
        val authoritative = _homeState.value.mainRows.firstOrNull {
            it.summary.hostId == hostId && it.summary.threadId == rootThreadId
        } ?: _homeState.value.indexRows.firstOrNull {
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
                // P1-R1-14: First page is NOT the whole tree -> mark incomplete instead of fabricating total!
                _threadState.update { st ->
                    st.copy(
                        rootRollupIncomplete = true,
                        rootRollup = st.rootRollup ?: RemoteThreadIndexRow(
                            summary = rootSummary,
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
    // Sub-sessions Secondary BottomSheet (`P1-R1-09`, `P1-R1-10`, `P1-R1-11`, `P1-R1-13`, `P1-R1-14`)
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

        // P1-R1-09: Fallback 5s polling ONLY while sheet is open on hosts without `thread_index_events_v1`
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

        subSessionChildrenJobs[parentThreadId]?.cancel()
        _subSessionsState.update { cur ->
            if (!cur.isOpen) cur
            else cur.copy(
                childrenByParent = cur.childrenByParent + (
                    parentThreadId to prevPage.copy(isLoading = true, errorMessage = null)
                )
            )
        }

        subSessionChildrenJobs[parentThreadId] = viewModelScope.launch {
            val caps = _threadState.value.capabilities ?: _homeState.value.capabilities
            if (caps?.supportsThreadIndex == true) {
                runCatching {
                    PeerClient.listThreadIndex(
                        hostId = hostId,
                        view = ThreadIndexView.CHILDREN,
                        parentThreadId = parentThreadId,
                        status = statusFilter,
                        cursor = cursor,
                        limit = 50,
                    )
                }.onSuccess { res ->
                    val cur = _subSessionsState.value
                    if (subSessionsGen.get() != expectedSheetGen ||
                        !cur.isOpen ||
                        cur.rootHostId != hostId ||
                        cur.filterMode != filterMode
                    ) {
                        return@onSuccess
                    }
                    _subSessionsState.update { s ->
                        val existingPage = s.childrenByParent[parentThreadId]
                        val existingRows = existingPage?.rows.orEmpty()
                        val merged = when {
                            cursor != null -> {
                                val existingIds = existingRows.map { it.summary.threadId }.toSet()
                                existingRows + res.rows.filterNot { it.summary.threadId in existingIds }
                            }
                            preserveTailOnRefresh && existingRows.size > res.rows.size -> {
                                // P1-R1-14: Keep already-loaded continuation pages while refreshing head rows
                                val refreshedIds = res.rows.map { it.summary.threadId }.toSet()
                                res.rows + existingRows.filterNot { it.summary.threadId in refreshedIds }
                            }
                            else -> res.rows
                        }
                        val keepCursor = preserveTailOnRefresh && cursor == null &&
                            existingPage != null && existingRows.size > res.rows.size
                        s.copy(
                            childrenByParent = s.childrenByParent + (
                                parentThreadId to SubSessionChildrenPage(
                                    rows = merged,
                                    nextCursor = if (keepCursor) existingPage?.nextCursor else res.nextCursor,
                                    hasMore = if (keepCursor) (existingPage?.hasMore ?: false) else (res.hasMore && !res.nextCursor.isNullOrBlank()),
                                    isLoading = false,
                                    errorMessage = null,
                                )
                            )
                        )
                    }
                }.onFailure { err ->
                    if (subSessionsGen.get() != expectedSheetGen || !_subSessionsState.value.isOpen) return@onFailure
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
                // Legacy host partial tree (`P1-R1-13`): preserve scanned summaries, compute descendant counts,
                // and allow continuing server pagination via `loadMoreLegacySubSessions()`.
                runCatching {
                    val alreadyScanned = _subSessionsState.value.legacyScannedThreads
                    if (alreadyScanned.isNotEmpty() && cursor == null && !preserveTailOnRefresh) {
                        Triple(alreadyScanned, _subSessionsState.value.legacyNextCursor, _subSessionsState.value.legacyHasMore)
                    } else {
                        val legacy = PeerClient.listThreads(hostId = hostId, limit = 100)
                        Triple(legacy.threads, legacy.nextCursor, legacy.hasMore && !legacy.nextCursor.isNullOrBlank())
                    }
                }.onSuccess { (threads, nextCursor, hasMore) ->
                    if (subSessionsGen.get() != expectedSheetGen || !_subSessionsState.value.isOpen) return@onSuccess
                    _subSessionsState.update { s ->
                        val rebuilt = rebuildLegacySubTreePages(
                            allThreads = threads,
                            expandedParents = s.expandedParents + parentThreadId,
                            attentionOnly = filterMode == SubSessionFilterMode.ATTENTION,
                        )
                        s.copy(
                            isLegacyIncomplete = true,
                            legacyScannedThreads = threads,
                            legacyNextCursor = nextCursor,
                            legacyHasMore = hasMore,
                            childrenByParent = s.childrenByParent + rebuilt,
                        )
                    }
                }.onFailure { err ->
                    if (subSessionsGen.get() != expectedSheetGen || !_subSessionsState.value.isOpen) return@onFailure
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
            runCatching {
                PeerClient.listThreadIndex(
                    hostId = hostId,
                    view = ThreadIndexView.ALL,
                    sharedWorkspaceId = st.rootWorkspaceId,
                    originGroup = ThreadOriginGroup.AUTOMATION,
                    cursor = cursor,
                    limit = 50,
                )
            }.onSuccess { res ->
                val cur = _subSessionsState.value
                if (subSessionsGen.get() != expectedSheetGen ||
                    !cur.isOpen ||
                    cur.rootHostId != hostId ||
                    cur.filterMode != SubSessionFilterMode.AUTOMATION
                ) {
                    return@onSuccess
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
            }.onFailure { err ->
                if (subSessionsGen.get() != expectedSheetGen || !_subSessionsState.value.isOpen) return@onFailure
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
    // Resubscribe, Unsubscribe, Pagination & Thread Mutations (`P1-R1-08`, `P1-R1-09`, `P1-R1-10`, `P1-R1-16`)
    // -----------------------------------------------------------------------

    private fun resubscribeActiveThread(
        hostId: String,
        threadId: String,
        sharedWorkspaceId: String?,
        afterSeq: Long?,
    ) {
        val gen = openGenerationCounter.get()
        val oldSubId = _threadState.value.subscriptionId
        val oldEpoch = _threadState.value.connectionEpoch.takeIf { it > 0L }
        isSnapshotReady = false
        preSnapshotBuffer.clear()
        preSnapshotBufferOverflow = false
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
                if (openGenerationCounter.get() != gen ||
                    _threadState.value.hostId != hostId ||
                    _threadState.value.threadId != threadId
                ) {
                    // P1-R1-09: Cleanly unsubscribe stale reconnected subscription!
                    cleanupScope.launch {
                        runCatching {
                            PeerClient.unsubscribeThread(
                                hostId = hostId,
                                subscriptionId = sub.subscriptionId,
                                connectionEpoch = sub.connectionEpoch.takeIf { it > 0L },
                            )
                        }
                    }
                    return@onSuccess
                }

                // Unsubscribe superseded subscription on same thread if different
                if (oldSubId != null && oldSubId != sub.subscriptionId) {
                    cleanupScope.launch {
                        runCatching { PeerClient.unsubscribeThread(hostId, oldSubId, oldEpoch) }
                    }
                }

                if (afterSeq == null) {
                    transcriptBySeq.clear()
                }
                sub.snapshot.items.forEach { transcriptBySeq[it.itemSeq] = it }

                // P1-R1-08: Loop `loadTranscriptSnapshot` while `has_newer` to guarantee full catch-up!
                var hasNewer = sub.snapshot.hasNewer
                var latestSeq = sub.snapshot.latestSeq ?: transcriptBySeq.lastKeyOrNull()
                var pages = 0
                while (hasNewer && latestSeq != null && pages < MAX_CATCHUP_PAGES) {
                    val newerPage = runCatching {
                        PeerClient.loadTranscriptSnapshot(
                            hostId = hostId,
                            threadId = threadId,
                            sharedWorkspaceId = sub.thread.sharedWorkspaceId,
                            afterSeq = latestSeq,
                            limit = 80,
                        )
                    }.getOrNull() ?: break
                    if (openGenerationCounter.get() != gen) return@onSuccess
                    newerPage.items.forEach { transcriptBySeq[it.itemSeq] = it }
                    val nextLatest = newerPage.latestSeq ?: newerPage.items.maxOfOrNull { it.itemSeq }
                    if (!newerPage.hasNewer || nextLatest == null || nextLatest == latestSeq) break
                    latestSeq = nextLatest
                    hasNewer = newerPage.hasNewer
                    pages++
                }

                _threadState.update {
                    it.copy(
                        sharedWorkspaceId = sub.thread.sharedWorkspaceId,
                        subscriptionId = sub.subscriptionId,
                        connectionEpoch = sub.connectionEpoch,
                        summary = sub.thread,
                        items = transcriptBySeq.values.toList(),
                        pendingInteractions = sub.pendingInteractions,
                        hasMoreHistory = if (afterSeq == null) sub.snapshot.hasMore else it.hasMoreHistory,
                        errorMessage = null,
                    )
                }

                // Replay any stream events buffered for the new subscription during reconnect (`P1-R1-08`)
                isSnapshotReady = true
                val buffered = preSnapshotBuffer.toList()
                val overflowed = preSnapshotBufferOverflow
                preSnapshotBuffer.clear()
                preSnapshotBufferOverflow = false
                for (ev in buffered) {
                    val subMatches = ev.subscriptionId == 0L || ev.subscriptionId == sub.subscriptionId
                    val epochMatches = ev.connectionEpoch == 0L || sub.connectionEpoch == 0L || ev.connectionEpoch == sub.connectionEpoch
                    if (subMatches && epochMatches) {
                        applyThreadStreamEvent(ev)
                    }
                }
                if (overflowed) {
                    recoverLaggedTranscript(gen)
                }

                if (sub.pendingInteractions.isNotEmpty()) {
                    launch { locateTailOutsidePendingInteractions(gen) }
                }
            }.onFailure {
                if (openGenerationCounter.get() == gen) {
                    isSnapshotReady = true
                    preSnapshotBuffer.clear()
                    preSnapshotBufferOverflow = false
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
                // Ordinary backward pagination MUST NOT pass ackSubscriptionId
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
                clearDraft(hostId, threadId)
                if (openGenerationCounter.get() != gen || _threadState.value.threadId != threadId) return@onSuccess
                _threadState.update { it.copy(isSending = false) }
            }.onFailure { err ->
                if (openGenerationCounter.get() != gen || _threadState.value.threadId != threadId) return@onFailure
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
    // (`P0-R1-01`, `P0-R1-02`, `P1-R1-02`, `P1-R1-05`, `P1-R1-07`, `P1-R1-10`, `P2-R1-09`)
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
        filesDirJob?.cancel()
        _filesState.update {
            it.copy(currentPath = relPath, isLoadingDir = true, errorMessage = null)
        }
        filesDirJob = viewModelScope.launch {
            runCatching {
                PeerClient.listDir(
                    hostId = current.hostId,
                    sharedWorkspaceId = wsId,
                    relPath = relPath.takeIf { it.isNotBlank() },
                )
            }.onSuccess { res ->
                if (filesGen.get() != expectedGen || openGenerationCounter.get() != expectedOpenGen) return@onSuccess
                _filesState.update {
                    it.copy(
                        currentPath = res.relativePath,
                        entries = res.entries,
                        isLoadingDir = false,
                    )
                }
            }.onFailure { err ->
                if (filesGen.get() != expectedGen || openGenerationCounter.get() != expectedOpenGen) return@onFailure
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
        changesJob?.cancel()
        _filesState.update { it.copy(isLoadingChanges = true) }
        changesJob = viewModelScope.launch {
            runCatching {
                PeerClient.listChanges(
                    hostId = current.hostId,
                    threadId = current.threadId,
                    sharedWorkspaceId = current.sharedWorkspaceId,
                )
            }.onSuccess { res ->
                if (filesGen.get() != expectedGen || openGenerationCounter.get() != expectedOpenGen) return@onSuccess
                _filesState.update { it.copy(changes = res.changes, isLoadingChanges = false) }
            }.onFailure { err ->
                if (filesGen.get() != expectedGen || openGenerationCounter.get() != expectedOpenGen) return@onFailure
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

    /**
     * Opens the unified native 4-format file viewer with strict path validation (`P1-R1-03`),
     * independent `file_bytes_v1` negotiation (`P1-R1-07`), fast bounded 128 KiB preview for
     * ordinary text/code/MD/JSON files (`P1-R1-05`), and generation/ref-count isolation (`P0-R1-02`, `P1-R1-02`).
     */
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

        // Cancel ALL previous file jobs (transfer + save + share), clear SAF binding, and release preview ref!
        cancelAllFileJobsAndClearSaf()
        previousState.cachedFile?.let { RemoteFileTransfer.releasePreviewRef(app, it) }

        val gen = fileViewerGen.incrementAndGet()
        val hostId = current.hostId
        val caps = current.capabilities ?: _homeState.value.capabilities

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
            // Independently refresh capabilities when absent or explicitly refreshing (`P1-R1-07`)
            val capsAttempt = if (forceRefresh || caps == null || !caps.supportsFileBytes) {
                runCatching { PeerClient.getCapabilities(hostId, wsId) }
                    .onSuccess { fresh ->
                        _threadState.update { st ->
                            if (st.hostId == hostId) st.copy(capabilities = fresh, capabilitiesError = null) else st
                        }
                        if (selectedHostId.value == hostId) {
                            _homeState.update { it.copy(capabilities = fresh, capabilitiesError = null) }
                        }
                    }
            } else {
                Result.success(caps)
            }

            if (fileViewerGen.get() != gen) return@launch

            val effectiveCaps = capsAttempt.getOrNull() ?: caps
            if (effectiveCaps == null) {
                _fileViewerState.update { st ->
                    if (st.viewerGen != gen) st
                    else st.copy(
                        isLoading = false,
                        error = RemoteFileException(
                            kind = RemoteFileErrorKind.GENERIC,
                            code = "capabilities_unavailable",
                            message = capsAttempt.exceptionOrNull()?.message ?: "无法获取主机文件能力与权限配置，请点击重试。",
                            canFallbackToTextPreview = false,
                        ),
                    )
                }
                return@launch
            }

            val isTextPath = RemoteFileTransfer.looksLikeTextPath(validPath)
            val isImagePdfHtml = RemoteFileTransfer.looksLikeImageOrPdfOrHtmlPath(validPath)

            // P1-R1-05: Ordinary text/code/MD/JSON files default to fast bounded 128 KiB preview!
            // User can expand up to 512 KiB or fetch the verified full original on demand / when saving.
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

            // If host does NOT advertise `file_bytes_v1` (negotiated independently of `thread_index_v1`, `P1-R1-07`):
            if (!effectiveCaps.supportsFileBytes) {
                // For HTML files on hosts without file_bytes_v1, fall back directly to source-only text preview if allowed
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
                // If host advertises other v2 features, `file_bytes_v1` absence means desktop permission is off
                if (effectiveCaps.features.isNotEmpty()) {
                    _fileViewerState.update { st ->
                        if (st.viewerGen != gen) st
                        else st.copy(
                            isLoading = false,
                            error = RemoteFileException(
                                kind = RemoteFileErrorKind.PERMISSION_DENIED_FILE_BYTES,
                                code = "permission_denied",
                                message = "桌面端尚未为当前设备开启文件原件读取权限。请在桌面端「设置 → 远程访问」中显式勾选「允许读取文件原件（最高 16 MiB）」，然后点击重试。",
                                canFallbackToTextPreview = effectiveCaps.canReadFiles && isTextPath,
                            ),
                        )
                    }
                    return@launch
                }
                // When `features` is empty (either legacy host or minimal v2 grant), fall through to
                // `fetchOriginalToCache` so the server definitively distinguishes `unknown_method` vs `permission_denied`!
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
                .onSuccess { fresh ->
                    _threadState.update { st ->
                        if (st.hostId == hostId) st.copy(capabilities = fresh, capabilitiesError = null) else st
                    }
                    if (selectedHostId.value == hostId) {
                        _homeState.update { it.copy(capabilities = fresh, capabilitiesError = null) }
                    }
                }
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

    /**
     * P0-R1-01 + P0-R1-02 + P1-R1-04 + P2-R1-09:
     * Binds save strictly to `(gen, cached.identity)`, fetches verified original first if currently
     * viewing a fast 128 KiB text preview, revalidates authorization/revision/SHA-256 right before
     * MediaStore write, reports real byte progress, and rejects stale writes if viewer switched!
     */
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

    /**
     * P0-R1-02: Binds an API 28 SAF `CreateDocument` launch to the exact `(viewerGen, cachedFile)`.
     */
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
            showToast("文件上下文已变更，请重新点击保存", SbToastKind.Warning)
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

    /**
     * P0-R1-01 + P0-R1-02 + P1-R1-03:
     * Binds open/share strictly to `(viewerGen, cached.identity)`. Revalidates authorization/revision/
     * SHA-256 against the desktop host before exporting any unpublished cached file. Never reuses a
     * `savedResult` belonging to a different file identity.
     */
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

            // P1-R1-03: Unknown/conflict binaries should be saved locally instead of direct ACTION_VIEW execution
            if (!shareMode && cached.format == RemoteFileFormat.BINARY) {
                _fileViewerState.update { if (it.viewerGen == gen) it.copy(isSharing = false) else it }
                showToast("未知或格式冲突文件仅支持保存到本地，不直接调用系统打开", SbToastKind.Warning)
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
        // P1-R1-09: Unsubscribe on detached IO scope so cancellation of viewModelScope doesn't drop unsubscribes!
        unsubscribeActiveIfAny()
        unsubscribeIndexIfAny()
        super.onCleared()
    }

    companion object {
        private const val KEY_THEME_PREF = "sb_theme_preference"
        private const val KEY_SAVED_DOWNLOADS_COUNT = "sb_saved_downloads_count"
        private const val MAX_PRE_SNAPSHOT_BUFFER = 256
        private const val MAX_CATCHUP_PAGES = 20
        private const val MAX_LOCATE_PENDING_PAGES = 10
        private const val MAX_LEGACY_FILL_PAGES = 6
        private const val LEGACY_TARGET_PAGE_FILL = 20
    }
}

private fun <K, V> TreeMap<K, V>.firstKeyOrNull(): K? = if (isEmpty()) null else firstKey()
private fun <K, V> TreeMap<K, V>.lastKeyOrNull(): K? = if (isEmpty()) null else lastKey()
