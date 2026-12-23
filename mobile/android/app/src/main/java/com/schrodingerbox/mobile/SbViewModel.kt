package com.schrodingerbox.mobile

import android.app.Application
import android.content.Context
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import com.schrodingerbox.mobile.ui.SbToast
import com.schrodingerbox.mobile.ui.SbToastKind
import com.schrodingerbox.mobile.data.HostConnectionStatus
import com.schrodingerbox.mobile.data.InvitePreview
import com.schrodingerbox.mobile.data.MobileBridgeEvent
import com.schrodingerbox.mobile.data.ModelParsers
import com.schrodingerbox.mobile.data.PairedHostRecord
import com.schrodingerbox.mobile.data.PeerClient
import com.schrodingerbox.mobile.data.PendingInteractionRef
import com.schrodingerbox.mobile.data.RemoteCapabilities
import com.schrodingerbox.mobile.data.RemoteChangeSummary
import com.schrodingerbox.mobile.data.RemoteDirEntry
import com.schrodingerbox.mobile.data.RemoteReadFileResult
import com.schrodingerbox.mobile.data.RemoteSharedWorkspaceInfo
import com.schrodingerbox.mobile.data.RemoteThreadSummary
import com.schrodingerbox.mobile.data.SequencedTranscriptItem
import com.schrodingerbox.mobile.data.ThreadRunState
import com.schrodingerbox.mobile.data.ToolPayload
import com.schrodingerbox.mobile.data.TranscriptItem
import com.schrodingerbox.mobile.service.SbRelayForegroundService
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import java.util.TreeMap

sealed class SbRoute {
    data object Home : SbRoute()
    data object Pairing : SbRoute()
    data class ThreadDetail(
        val hostId: String,
        val threadId: String,
        val sharedWorkspaceId: String? = null,
    ) : SbRoute()
}

data class HomeUiState(
    val selectedWorkspaceId: String? = null,
    val workspaces: List<RemoteSharedWorkspaceInfo> = emptyList(),
    val capabilities: RemoteCapabilities? = null,
    val searchQuery: String = "",
    val threads: List<RemoteThreadSummary> = emptyList(),
    val isRefreshing: Boolean = false,
    val isCreatingThread: Boolean = false,
    val errorMessage: String? = null,
)

data class PairingUiState(
    val codeInput: String = "",
    val isPreviewLoading: Boolean = false,
    val isEnrolling: Boolean = false,
    val preview: InvitePreview? = null,
    val errorMessage: String? = null,
)

data class FilesDrawerState(
    val currentPath: String = "",
    val entries: List<RemoteDirEntry> = emptyList(),
    val isLoadingDir: Boolean = false,
    val openedFile: RemoteReadFileResult? = null,
    val isLoadingFile: Boolean = false,
    val changes: List<RemoteChangeSummary> = emptyList(),
    val isLoadingChanges: Boolean = false,
    val errorMessage: String? = null,
)

data class ThreadDetailUiState(
    val hostId: String = "",
    val threadId: String = "",
    val sharedWorkspaceId: String? = null,
    val subscriptionId: Long? = null,
    val summary: RemoteThreadSummary? = null,
    val items: List<SequencedTranscriptItem> = emptyList(),
    val pendingInteractions: List<PendingInteractionRef> = emptyList(),
    val hasMoreHistory: Boolean = false,
    val isLoading: Boolean = false,
    val isLoadingOlder: Boolean = false,
    val isSending: Boolean = false,
    val isResolvingInteractionId: String? = null,
    val errorMessage: String? = null,
    val capabilities: RemoteCapabilities? = null,
)

class SbViewModel(application: Application) : AndroidViewModel(application) {
    private val app = application as SbApplication
    val hostStore = app.hostStore

    val hosts: StateFlow<List<PairedHostRecord>> = hostStore.hosts
    val selectedHostId: StateFlow<String?> = hostStore.selectedHostId
    val hostStatuses: StateFlow<Map<String, HostConnectionStatus>> = SbRelayForegroundService.hostStatuses

    private val _route = MutableStateFlow<SbRoute>(
        if (hostStore.currentHosts().isEmpty()) SbRoute.Pairing else SbRoute.Home
    )
    val route: StateFlow<SbRoute> = _route.asStateFlow()

    private val _homeState = MutableStateFlow(HomeUiState())
    val homeState: StateFlow<HomeUiState> = _homeState.asStateFlow()

    private val _pairingState = MutableStateFlow(PairingUiState())
    val pairingState: StateFlow<PairingUiState> = _pairingState.asStateFlow()

    private val _threadState = MutableStateFlow(ThreadDetailUiState())
    val threadState: StateFlow<ThreadDetailUiState> = _threadState.asStateFlow()

    private val _filesState = MutableStateFlow(FilesDrawerState())
    val filesState: StateFlow<FilesDrawerState> = _filesState.asStateFlow()

    private val uiPrefs = application.applicationContext.getSharedPreferences("sb_ui_prefs", Context.MODE_PRIVATE)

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
    private var searchDebounceJob: Job? = null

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

    private fun observeServiceEvents() {
        viewModelScope.launch {
            SbRelayForegroundService.events.collect { event ->
                when (event) {
                    is MobileBridgeEvent.HostStateChanged -> handleHostStateChanged(event)
                    is MobileBridgeEvent.ThreadStreamEvent -> handleThreadStreamEvent(event)
                    is MobileBridgeEvent.Notification -> {
                        if (_route.value is SbRoute.Home && event.payload.hostId == selectedHostId.value) {
                            refreshThreadsOnly()
                        }
                    }
                }
            }
        }
    }

    private fun handleHostStateChanged(event: MobileBridgeEvent.HostStateChanged) {
        if (!event.connected) return

        // WO-131 P1-3 contract: re-subscribe active thread immediately after mTLS reconnect.
        val currentRoute = _route.value
        if (currentRoute is SbRoute.ThreadDetail && currentRoute.hostId == event.hostId) {
            val afterSeq = transcriptBySeq.lastKeyOrNull()
            resubscribeActiveThread(
                hostId = currentRoute.hostId,
                threadId = currentRoute.threadId,
                sharedWorkspaceId = _threadState.value.sharedWorkspaceId ?: currentRoute.sharedWorkspaceId,
                afterSeq = afterSeq,
            )
        } else if (currentRoute is SbRoute.Home && selectedHostId.value == event.hostId) {
            refreshHome()
        }
    }

    private fun handleThreadStreamEvent(event: MobileBridgeEvent.ThreadStreamEvent) {
        val active = _threadState.value
        if (active.hostId != event.hostId || active.threadId != event.threadId) return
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
                        st.copy(summary = st.summary?.copy(title = title))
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
                viewModelScope.launch {
                    runCatching {
                        PeerClient.loadTranscriptSnapshot(
                            hostId = active.hostId,
                            threadId = active.threadId,
                            sharedWorkspaceId = active.sharedWorkspaceId,
                            afterSeq = afterSeq,
                            limit = 80,
                        )
                    }.onSuccess { page ->
                        page.items.forEach { transcriptBySeq[it.itemSeq] = it }
                        publishTranscript()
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
    // Navigation & Deep Link
    // -----------------------------------------------------------------------

    fun openPairing() {
        _pairingState.value = PairingUiState()
        _route.value = SbRoute.Pairing
    }

    fun navigateHome() {
        unsubscribeActiveIfAny()
        _route.value = SbRoute.Home
        refreshHome()
    }

    fun openDeepLink(hostId: String, threadId: String) {
        if (hostId.isBlank() || threadId.isBlank()) return
        if (hostStore.findHost(hostId) != null) {
            hostStore.selectHost(hostId)
        }
        SbRelayForegroundService.startOrSync(app)
        openThread(hostId = hostId, threadId = threadId, sharedWorkspaceId = null)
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
    // Hosts & Home
    // -----------------------------------------------------------------------

    fun selectHost(hostId: String) {
        hostStore.selectHost(hostId)
        _homeState.update {
            it.copy(
                selectedWorkspaceId = null,
                workspaces = emptyList(),
                threads = emptyList(),
                capabilities = null,
                errorMessage = null,
            )
        }
        refreshHome()
    }

    fun showToast(text: String, kind: SbToastKind = SbToastKind.Information) {
        _toast.value = SbToast(text = text, kind = kind)
    }

    fun dismissToast(id: Long) {
        if (_toast.value?.id == id) _toast.value = null
    }

    fun togglePinThread(threadId: String) {
        val next = if (threadId in _pinnedThreadIds.value) {
            _pinnedThreadIds.value - threadId
        } else {
            _pinnedThreadIds.value + threadId
        }
        _pinnedThreadIds.value = next
        uiPrefs.edit().putStringSet("pinned_threads", next).apply()
        showToast(if (threadId in next) "已置顶会话" else "已取消置顶", SbToastKind.Success)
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
        _homeState.update { it.copy(selectedWorkspaceId = workspaceId) }
        refreshThreadsOnly()
    }

    fun updateSearchQuery(query: String) {
        _homeState.update { it.copy(searchQuery = query) }
        searchDebounceJob?.cancel()
        searchDebounceJob = viewModelScope.launch {
            delay(300L)
            refreshThreadsOnly()
        }
    }

    fun refreshHome() {
        val hostId = selectedHostId.value ?: return
        val host = hostStore.findHost(hostId)
        _homeState.update { it.copy(isRefreshing = true, errorMessage = null) }
        viewModelScope.launch {
            runCatching {
                PeerClient.ensureInitialized(app)
                val status = PeerClient.hostConnectionStatus(hostId)
                if (!status.connected && host != null) {
                    PeerClient.connectHost(host)
                }
                val workspaces = PeerClient.listSharedWorkspaces(hostId)
                val selectedWs = _homeState.value.selectedWorkspaceId
                    ?.takeIf { id -> workspaces.any { it.sharedWorkspaceId == id } }
                val caps = runCatching { PeerClient.getCapabilities(hostId, selectedWs) }.getOrNull()
                val threadsRes = PeerClient.listThreads(
                    hostId = hostId,
                    sharedWorkspaceId = selectedWs,
                    search = _homeState.value.searchQuery.takeIf { it.isNotBlank() },
                    limit = 50,
                )
                Triple(workspaces, caps, threadsRes.threads)
            }.onSuccess { (workspaces, caps, threads) ->
                _homeState.update {
                    it.copy(
                        workspaces = workspaces,
                        capabilities = caps,
                        threads = threads,
                        isRefreshing = false,
                        errorMessage = null,
                    )
                }
            }.onFailure { err ->
                _homeState.update {
                    it.copy(isRefreshing = false, errorMessage = err.message ?: "刷新失败")
                }
            }
        }
    }

    private fun refreshThreadsOnly() {
        val hostId = selectedHostId.value ?: return
        val wsId = _homeState.value.selectedWorkspaceId
        val search = _homeState.value.searchQuery.takeIf { it.isNotBlank() }
        _homeState.update { it.copy(isRefreshing = true, errorMessage = null) }
        viewModelScope.launch {
            runCatching {
                PeerClient.listThreads(
                    hostId = hostId,
                    sharedWorkspaceId = wsId,
                    search = search,
                    limit = 50,
                )
            }.onSuccess { res ->
                _homeState.update { it.copy(threads = res.threads, isRefreshing = false) }
            }.onFailure { err ->
                _homeState.update { it.copy(isRefreshing = false, errorMessage = err.message) }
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
        if (firstPrompt.isBlank()) return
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
    // Thread Detail & Live Stream
    // -----------------------------------------------------------------------

    fun openThread(hostId: String, threadId: String, sharedWorkspaceId: String?) {
        unsubscribeActiveIfAny()
        transcriptBySeq.clear()
        _route.value = SbRoute.ThreadDetail(hostId, threadId, sharedWorkspaceId)
        _threadState.value = ThreadDetailUiState(
            hostId = hostId,
            threadId = threadId,
            sharedWorkspaceId = sharedWorkspaceId,
            isLoading = true,
        )
        _filesState.value = FilesDrawerState()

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
                if (_threadState.value.threadId != threadId) return@onSuccess
                transcriptBySeq.clear()
                sub.snapshot.items.forEach { transcriptBySeq[it.itemSeq] = it }
                _threadState.update {
                    it.copy(
                        sharedWorkspaceId = sub.thread.sharedWorkspaceId,
                        subscriptionId = sub.subscriptionId,
                        summary = sub.thread,
                        items = transcriptBySeq.values.toList(),
                        pendingInteractions = sub.pendingInteractions,
                        hasMoreHistory = sub.snapshot.hasMore,
                        isLoading = false,
                        errorMessage = null,
                        capabilities = caps,
                    )
                }
            }.onFailure { err ->
                _threadState.update {
                    it.copy(isLoading = false, errorMessage = err.message ?: "加载会话失败")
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
                if (_threadState.value.threadId != threadId) return@onSuccess
                sub.snapshot.items.forEach { transcriptBySeq[it.itemSeq] = it }
                _threadState.update {
                    it.copy(
                        subscriptionId = sub.subscriptionId,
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
        _threadState.update { it.copy(subscriptionId = null) }
        viewModelScope.launch {
            runCatching { PeerClient.unsubscribeThread(hostId, subId) }
        }
    }

    fun loadOlderHistory() {
        val current = _threadState.value
        if (current.isLoadingOlder || !current.hasMoreHistory) return
        val earliest = transcriptBySeq.firstKeyOrNull() ?: return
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
                page.items.forEach { transcriptBySeq[it.itemSeq] = it }
                _threadState.update {
                    it.copy(
                        items = transcriptBySeq.values.toList(),
                        hasMoreHistory = page.hasMore,
                        isLoadingOlder = false,
                    )
                }
            }.onFailure { err ->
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
                        approved && forSession -> "已批准（本会话生效）"
                        approved -> "已批准"
                        else -> "已拒绝"
                    },
                    nextState = res.state,
                    pending = res.pendingInteractions,
                )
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
                    label = if (cancel) "已取消" else "已提交回答",
                    nextState = res.state,
                    pending = res.pendingInteractions,
                )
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
                    label = if (cancel) "已取消" else "已提交回答",
                    nextState = res.state,
                    pending = res.pendingInteractions,
                )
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
    // Read-only Files & Changes Drawer
    // -----------------------------------------------------------------------

    fun openFilesDrawer() {
        loadFilesDir("")
        loadThreadChanges()
    }

    fun loadFilesDir(relPath: String) {
        val current = _threadState.value
        val wsId = current.sharedWorkspaceId ?: current.summary?.sharedWorkspaceId ?: return
        _filesState.update {
            it.copy(currentPath = relPath, isLoadingDir = true, openedFile = null, errorMessage = null)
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

    fun readRemoteFile(relPath: String) {
        val current = _threadState.value
        val wsId = current.sharedWorkspaceId ?: current.summary?.sharedWorkspaceId ?: return
        _filesState.update { it.copy(isLoadingFile = true, errorMessage = null) }
        viewModelScope.launch {
            runCatching {
                PeerClient.readFile(
                    hostId = current.hostId,
                    sharedWorkspaceId = wsId,
                    relPath = relPath,
                )
            }.onSuccess { file ->
                _filesState.update { it.copy(openedFile = file, isLoadingFile = false) }
            }.onFailure { err ->
                _filesState.update {
                    it.copy(isLoadingFile = false, errorMessage = err.message ?: "读取文件失败")
                }
            }
        }
    }

    fun closeOpenedFile() {
        _filesState.update { it.copy(openedFile = null) }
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

    override fun onCleared() {
        unsubscribeActiveIfAny()
        super.onCleared()
    }
}

private fun <K, V> TreeMap<K, V>.firstKeyOrNull(): K? = if (isEmpty()) null else firstKey()
private fun <K, V> TreeMap<K, V>.lastKeyOrNull(): K? = if (isEmpty()) null else lastKey()
