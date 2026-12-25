@file:OptIn(
    androidx.compose.material3.ExperimentalMaterial3Api::class,
    androidx.compose.foundation.ExperimentalFoundationApi::class,
)

package com.pocket4d.mobile.ui

import android.os.Build
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.FilterList
import androidx.compose.material.icons.rounded.Menu
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material3.DrawerValue
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.ModalNavigationDrawer
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.material3.rememberDrawerState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.pocket4d.mobile.HomeBoardMode
import com.pocket4d.mobile.HomeBoardScope
import com.pocket4d.mobile.HomeScrollAnchor
import com.pocket4d.mobile.HomeUiState
import com.pocket4d.mobile.P4dViewModel
import com.pocket4d.mobile.data.HostConnectionStatus
import com.pocket4d.mobile.data.PairedHostRecord
import com.pocket4d.mobile.data.RemoteSharedWorkspaceInfo
import com.pocket4d.mobile.data.RemoteThreadIndexRow
import com.pocket4d.mobile.data.RemoteThreadSummary
import com.pocket4d.mobile.data.P4dThemePreference
import com.pocket4d.mobile.ui.theme.p4dColors
import com.pocket4d.mobile.ui.theme.p4dIsDark
import kotlinx.coroutines.launch

@Composable
fun HomeScreen(viewModel: P4dViewModel) {
    val hosts by viewModel.hosts.collectAsState()
    val selectedHostId by viewModel.selectedHostId.collectAsState()
    val hostStatuses by viewModel.hostStatuses.collectAsState()
    val homeState by viewModel.homeState.collectAsState()
    val searchState by viewModel.searchState.collectAsState()
    val activeTab by viewModel.activeHomeTab.collectAsState()
    val pinnedIds by viewModel.pinnedThreadIds.collectAsState()
    val searchHistory by viewModel.searchHistory.collectAsState()
    val themePref by viewModel.themePreference.collectAsState()
    val savedDownloadsCount by viewModel.savedDownloadsCount.collectAsState()

    val currentHost = hosts.firstOrNull { it.hostId == selectedHostId } ?: hosts.firstOrNull()
    val currentStatus = currentHost?.let { hostStatuses[it.hostId] }

    var showNewSessionSheet by remember { mutableStateOf(false) }
    var showHostPickerSheet by remember { mutableStateOf(false) }

    val drawerState = rememberDrawerState(DrawerValue.Closed)
    val scope = rememberCoroutineScope()
    val p4d = p4dColors()

    BackHandler(drawerState.isOpen) {
        scope.launch { drawerState.close() }
    }
    BackHandler(!drawerState.isOpen && activeTab != P4dHomeTab.Sessions) {
        viewModel.selectHomeTab(P4dHomeTab.Sessions)
    }

    val offlineHostCount = remember(hosts, hostStatuses) {
        if (hosts.isEmpty()) 0
        else hosts.count { host -> hostStatuses[host.hostId]?.connected == false }
    }

    ModalNavigationDrawer(
        drawerState = drawerState,
        scrimColor = p4d.scrim,
        drawerContent = {
            P4dSidebar(
                currentHost = currentHost,
                homeState = homeState,
                isPinned = { hId, tId -> viewModel.isThreadPinned(hId, tId) },
                onNewSession = { showNewSessionSheet = true },
                onOpenSearch = { viewModel.selectHomeTab(P4dHomeTab.Search) },
                onSelectWorkspace = { viewModel.selectWorkspace(it) },
                onOpenThread = { thread ->
                    viewModel.openThread(thread.hostId, thread.threadId, thread.sharedWorkspaceId, thread.title)
                },
                onTogglePin = { hId, tId -> viewModel.togglePinThread(hId, tId) },
                onOpenComputers = { showHostPickerSheet = true },
                onOpenSettings = { viewModel.selectHomeTab(P4dHomeTab.Settings) },
                onClose = { scope.launch { drawerState.close() } },
            )
        },
    ) {
        Scaffold(
            containerColor = p4d.bg,
            contentWindowInsets = WindowInsets(0),
            bottomBar = {
                HomeTabBar(
                    selection = activeTab,
                    attentionCount = homeState.attentionThreadCount,
                    attentionCountIsExact = homeState.attentionCountIsExact,
                    offlineHostCount = if (currentStatus?.connected == false) offlineHostCount else 0,
                    onSelect = { viewModel.selectHomeTab(it) },
                )
            },
        ) { insets ->
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .padding(bottom = insets.calculateBottomPadding())
                    .consumeWindowInsets(insets),
            ) {
                when (activeTab) {
                    P4dHomeTab.Sessions -> SessionsBoardPage(
                        currentHost = currentHost,
                        currentStatus = currentStatus,
                        homeState = homeState,
                        initialScrollAnchor = remember { viewModel.getHomeScrollAnchor() },
                        onSaveScrollAnchor = { tid, idx, off -> viewModel.saveHomeScrollAnchor(tid, idx, off) },
                        onNotifyUserScrolled = { viewModel.notifyHomeUserScrolled() },
                        onClearHomeAnchorTarget = { viewModel.clearHomeAnchorTarget() },
                        onFlushScrollAnchor = { viewModel.flushPersistedScrollAnchors() },
                        pinnedIds = pinnedIds,
                        isPinned = { hId, tId -> viewModel.isThreadPinned(hId, tId) },
                        onOpenDrawer = { scope.launch { drawerState.open() } },
                        onOpenSearch = { viewModel.selectHomeTab(P4dHomeTab.Search) },
                        onOpenNewSession = { showNewSessionSheet = true },
                        onOpenHostPicker = { showHostPickerSheet = true },
                        onRefresh = { viewModel.refreshHome() },
                        onLoadMore = { viewModel.loadMoreHomeThreads() },
                        onRefreshAttention = { viewModel.refreshAttentionList() },
                        onLoadMoreAttention = { viewModel.loadMoreAttentionThreads() },
                        onToggleAttentionAllWorkspaces = { viewModel.setAttentionAllWorkspaces(it) },
                        onReconnect = { currentHost?.let { viewModel.reconnectHost(it.hostId) } },
                        onSelectWorkspace = { viewModel.selectWorkspace(it) },
                        onSelectHarness = { viewModel.selectHarnessFilter(it) },
                        onSelectBoardMode = { viewModel.selectHomeBoardMode(it) },
                        onSelectBoardScope = { viewModel.selectHomeBoardScope(it) },
                        onResetFilters = { viewModel.resetHomeFilters() },
                        onTogglePin = { hId, tId -> viewModel.togglePinThread(hId, tId) },
                        onStopThread = { thread ->
                            viewModel.stopThreadById(thread.hostId, thread.threadId, thread.sharedWorkspaceId)
                        },
                        onOpenThread = { thread ->
                            viewModel.openThread(thread.hostId, thread.threadId, thread.sharedWorkspaceId, thread.title)
                        },
                    )
                    P4dHomeTab.Hosts -> ComputersTabScreen(
                        hosts = hosts,
                        selectedHostId = selectedHostId,
                        hostStatuses = hostStatuses,
                        capabilities = homeState.capabilities,
                        onOpenDrawer = { scope.launch { drawerState.open() } },
                        onSelectHost = { viewModel.selectHost(it) },
                        onReconnectHost = { viewModel.reconnectHost(it) },
                        onRemoveHost = { viewModel.removeHost(it) },
                        onAddHost = { viewModel.openPairing() },
                    )
                    P4dHomeTab.Search -> SearchScreen(
                        searchState = searchState,
                        recentMainRows = homeState.mainRows,
                        workspaces = homeState.workspaces,
                        availableHarnesses = remember(homeState.capabilities, homeState.mainRows) {
                            (homeState.capabilities?.harnesses.orEmpty() + homeState.mainRows.map { it.summary.harness }).distinct()
                        },
                        history = searchHistory,
                        onQueryChange = { viewModel.updateSearchQuery(it) },
                        onSelectHarness = { viewModel.updateSearchFilters(harness = it) },
                        onSelectWorkspace = { viewModel.updateSearchFilters(workspaceId = it) },
                        onRememberSearch = { viewModel.rememberSearch(it) },
                        onClearHistory = { viewModel.clearSearchHistory() },
                        onLoadMore = { viewModel.loadMoreSearch() },
                        onOpenThread = { thread ->
                            viewModel.openThread(thread.hostId, thread.threadId, thread.sharedWorkspaceId, thread.title)
                        },
                        onCancel = {
                            viewModel.clearSearchFilters()
                            viewModel.selectHomeTab(P4dHomeTab.Sessions)
                        },
                    )
                    P4dHomeTab.Settings -> SettingsTabScreen(
                        themePreference = themePref,
                        savedDownloadsCount = savedDownloadsCount,
                        isLegacyHost = homeState.isLegacyHost,
                        onSelectTheme = { viewModel.setThemePreference(it) },
                        onOpenDrawer = { scope.launch { drawerState.open() } },
                    )
                }
            }
        }
    }

    if (showNewSessionSheet) {
        NewSessionSheet(
            workspaces = homeState.workspaces,
            initialWorkspaceId = homeState.selectedWorkspaceId,
            capabilities = homeState.capabilities,
            isCreating = homeState.isCreatingThread,
            errorMessage = homeState.errorMessage,
            onDismiss = { showNewSessionSheet = false },
            onCreate = { wsId, harness, modelId, thinking, prompt ->
                showNewSessionSheet = false
                viewModel.createThread(wsId, harness, modelId, thinking, prompt)
            },
        )
    }

    if (showHostPickerSheet) {
        ComputerPickerSheet(
            hosts = hosts,
            selectedHostId = selectedHostId,
            hostStatuses = hostStatuses,
            onDismiss = { showHostPickerSheet = false },
            onSelectHost = { viewModel.selectHost(it) },
            onReconnectHost = { viewModel.reconnectHost(it) },
            onRemoveHost = { viewModel.removeHost(it) },
            onAddHost = { viewModel.openPairing() },
        )
    }
}

@Composable
private fun SessionsBoardPage(
    currentHost: PairedHostRecord?,
    currentStatus: HostConnectionStatus?,
    homeState: HomeUiState,
    initialScrollAnchor: HomeScrollAnchor,
    onSaveScrollAnchor: (String?, Int, Int) -> Unit,
    onNotifyUserScrolled: () -> Unit,
    onClearHomeAnchorTarget: () -> Unit,
    onFlushScrollAnchor: () -> Unit,
    pinnedIds: Set<String>,
    isPinned: (hostId: String, threadId: String) -> Boolean,
    onOpenDrawer: () -> Unit,
    onOpenSearch: () -> Unit,
    onOpenNewSession: () -> Unit,
    onOpenHostPicker: () -> Unit,
    onRefresh: () -> Unit,
    onLoadMore: () -> Unit,
    onRefreshAttention: () -> Unit,
    onLoadMoreAttention: () -> Unit,
    onToggleAttentionAllWorkspaces: (Boolean) -> Unit,
    onReconnect: () -> Unit,
    onSelectWorkspace: (String?) -> Unit,
    onSelectHarness: (String?) -> Unit,
    onSelectBoardMode: (HomeBoardMode) -> Unit,
    onSelectBoardScope: (HomeBoardScope) -> Unit,
    onResetFilters: () -> Unit,
    onTogglePin: (hostId: String, threadId: String) -> Unit,
    onStopThread: (RemoteThreadSummary) -> Unit,
    onOpenThread: (RemoteThreadSummary) -> Unit,
) {
    val p4d = p4dColors()
    val boardScope = homeState.boardScope
    var showFilterSheet by remember { mutableStateOf(false) }
    var revealedKey by remember { mutableStateOf<String?>(null) }
    var pulled by remember { mutableStateOf(false) }

    LaunchedEffect(pulled, homeState.isRefreshing, homeState.attentionIsLoading) {
        if (pulled && !homeState.isRefreshing && !homeState.attentionIsLoading) pulled = false
    }

    val listState = rememberLazyListState(
        initialFirstVisibleItemIndex = initialScrollAnchor.firstVisibleIndex,
        initialFirstVisibleItemScrollOffset = initialScrollAnchor.firstVisibleOffset,
    )
    LaunchedEffect(boardScope, homeState.boardMode) { revealedKey = null }

    DisposableEffect(Unit) {
        onDispose { onFlushScrollAnchor() }
    }

    val wsById = remember(homeState.workspaces) {
        homeState.workspaces.associateBy { it.sharedWorkspaceId }
    }

    // P1-R1-15: Pinned shelf strictly consumes top-level `mainRows`!
    val pinnedRows = remember(homeState.mainRows, pinnedIds) {
        homeState.mainRows.filter { isPinned(it.summary.hostId, it.summary.threadId) }
    }

    val runningCount = remember(homeState.mainRows, homeState.indexRows, boardScope) {
        if (boardScope == HomeBoardScope.RUNNING) homeState.indexRows.size
        else homeState.mainRows.count { it.hasAnyRunning }
    }

    // P2-R1-04: True folded count = sum of child sub-sessions rolled into main rows + automation runs
    // (never conflating unclassified sessions; hidden when legacy or unknown)
    val foldedChildAndAutomationCount = remember(homeState.mainRows, homeState.automationCount, homeState.isLegacyHost) {
        if (homeState.isLegacyHost) 0
        else homeState.mainRows.sumOf { it.childCount ?: 0 } + homeState.automationCount
    }

    // P1-R1-11: Attention scope strictly consumes dedicated `attentionRows` (no silent fallback to stale data on error!)
    val visibleRows = when (boardScope) {
        HomeBoardScope.ALL, HomeBoardScope.RUNNING -> homeState.indexRows
        HomeBoardScope.ATTENTION -> homeState.attentionRows
    }

    val isScopeLoading = when (boardScope) {
        HomeBoardScope.ATTENTION -> homeState.attentionIsLoading
        else -> homeState.isRefreshing
    }
    val scopeError = when (boardScope) {
        HomeBoardScope.ATTENTION -> homeState.attentionError
        else -> homeState.errorMessage
    }
    val scopeHasMore = when (boardScope) {
        HomeBoardScope.ATTENTION -> homeState.attentionHasMore
        else -> homeState.hasMore
    }
    val scopeIsLoadingMore = when (boardScope) {
        HomeBoardScope.ATTENTION -> homeState.attentionIsLoadingMore
        else -> homeState.isLoadingMore
    }

    val headerItemCount =
        (if (pinnedRows.isNotEmpty() && boardScope == HomeBoardScope.ALL) 1 else 0) +
        1 + // "filters"
        (if (boardScope == HomeBoardScope.ATTENTION && homeState.selectedWorkspaceId != null) 1 else 0) +
        (if (homeState.isLegacyHost) 1 else 0) +
        (if (scopeError != null) 1 else 0)

    val latestHomeState by rememberUpdatedState(homeState)
    val latestVisibleRows by rememberUpdatedState(visibleRows)
    val latestHeaderCount by rememberUpdatedState(headerItemCount)
    val latestIsScopeLoading by rememberUpdatedState(isScopeLoading)

    // P2-R5-01 / P2-R10-03 / P2-R11-02: Pause scroll writeback while an active restore target is
    // pending, but distinguish genuine cold-start restore (`coldOrExplicitRestoring`) from an
    // unconsumed ordinary background adjustment target so active user scrolling ALWAYS notifies
    // ViewModel and immediately revokes any stale background adjustment!
    LaunchedEffect(listState) {
        var lastObservedPos: Pair<Int, Int>? = null
        snapshotFlow {
            val cur = latestHomeState
            val hasPendingTarget = cur.pendingAnchorThreadId != null || cur.pendingAnchorIndex != null
            val coldOrExplicitRestoring = cur.isRestoringAnchor ||
                (hasPendingTarget && !cur.pendingAnchorIsBackgroundAdjust)
            val anyRestoring = cur.isRestoringAnchor || hasPendingTarget
            listOf(
                listState.firstVisibleItemIndex,
                listState.firstVisibleItemScrollOffset,
                listState.isScrollInProgress,
                latestIsScopeLoading,
                anyRestoring,
                coldOrExplicitRestoring,
            )
        }.collect { snap ->
            val idx = snap[0] as Int
            val off = snap[1] as Int
            val dragging = snap[2] as Boolean
            val loading = snap[3] as Boolean
            val anyRestoring = snap[4] as Boolean
            val coldOrExplicitRestoring = snap[5] as Boolean
            val curPos = idx to off
            val posChanged = lastObservedPos != null && lastObservedPos != curPos
            if (dragging || posChanged) {
                revealedKey = null
            }
            val movedWhileLoading = loading && posChanged
            if (!coldOrExplicitRestoring && (dragging || movedWhileLoading)) {
                onNotifyUserScrolled()
            }
            lastObservedPos = curPos
            if (anyRestoring || loading || latestVisibleRows.isEmpty()) return@collect
            val rowIdx = idx - latestHeaderCount
            val anchorThreadId = latestVisibleRows.getOrNull(rowIdx)?.summary?.threadId
            onSaveScrollAnchor(anchorThreadId, idx, off)
        }
    }

    // P2-R5-01 / P2-R10-03: After cold-start multi-page hydration reaches the saved target (or
    // background refresh shifts the stationary user's row), scroll ONCE by stable `ThreadKey`
    // (fallback clamped index) and clear the pending target! Never yank an actively scrolling user
    // on ordinary background refresh adjustments.
    LaunchedEffect(
        homeState.isRestoringAnchor,
        homeState.pendingAnchorThreadId,
        homeState.pendingAnchorIndex,
        homeState.pendingAnchorOffset,
        homeState.pendingAnchorIsBackgroundAdjust,
        isScopeLoading,
        visibleRows.size,
        headerItemCount,
    ) {
        val targetThreadId = homeState.pendingAnchorThreadId
        val targetIndex = homeState.pendingAnchorIndex
        if (homeState.isRestoringAnchor || isScopeLoading || (targetThreadId == null && targetIndex == null)) {
            return@LaunchedEffect
        }
        if (homeState.pendingAnchorIsBackgroundAdjust && listState.isScrollInProgress) {
            onClearHomeAnchorTarget()
            return@LaunchedEffect
        }
        if (visibleRows.isEmpty()) {
            onClearHomeAnchorTarget()
            return@LaunchedEffect
        }
        val byThreadIdx = targetThreadId?.let { tid ->
            visibleRows.indexOfFirst { it.summary.threadId == tid }.takeIf { it >= 0 }
        }
        val resolvedItemIdx = if (byThreadIdx != null) {
            headerItemCount + byThreadIdx
        } else {
            (targetIndex ?: 0).coerceIn(0, (headerItemCount + visibleRows.lastIndex).coerceAtLeast(0))
        }
        listState.scrollToItem(resolvedItemIdx, homeState.pendingAnchorOffset.coerceAtLeast(0))
        onClearHomeAnchorTarget()
    }

    val hasActiveFilters = homeState.selectedWorkspaceId != null ||
        homeState.selectedHarness != null ||
        homeState.boardMode != HomeBoardMode.MAIN
    val hostDisconnected = currentHost != null && currentStatus != null && !currentStatus.connected
    val canCreateSession = homeState.capabilities?.canCreateAndSend == true && homeState.workspaces.isNotEmpty()
    val canStopSessions = homeState.capabilities?.canStop == true

    val appBarSubtitle = buildString {
        if (currentHost != null) {
            append(currentHost.displayName)
            append(" · ")
        }
        append(
            when (homeState.boardMode) {
                HomeBoardMode.MAIN -> "顶层主会话"
                else -> homeState.boardMode.label
            }
        )
        if (homeState.workspaces.isNotEmpty()) {
            append(" · ${homeState.workspaces.size} 工作区")
        }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(p4d.bg),
    ) {
        // 1:1 border-box `.appbar`: total 48dp INCLUDING 1dp bottom hairline, 4dp title inset, no extra More button
        Surface(color = p4d.panel) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .statusBarsPadding()
                    .height(48.dp),
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f)
                        .padding(horizontal = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    IconButton(onClick = onOpenDrawer, modifier = Modifier.size(34.dp)) {
                        Icon(Icons.Rounded.Menu, contentDescription = "打开侧边栏", modifier = Modifier.size(20.dp), tint = p4d.text)
                    }
                    Column(
                        modifier = Modifier
                            .weight(1f)
                            .clickable(onClick = onOpenHostPicker)
                            .padding(horizontal = 4.dp),
                    ) {
                        Text(
                            text = "哆啦A梦的四次元口袋",
                            fontSize = 16.sp,
                            lineHeight = 20.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = p4d.text,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        // P2-R3-06: Clean 1:1 text subtitle without extra status dot (matches Demo L913)
                        Text(
                            text = appBarSubtitle,
                            fontSize = 11.5.sp,
                            lineHeight = 14.sp,
                            color = p4d.textMuted,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    IconButton(onClick = onOpenSearch, modifier = Modifier.size(34.dp)) {
                        Icon(Icons.Rounded.Search, contentDescription = "搜索会话", modifier = Modifier.size(19.dp), tint = p4d.text)
                    }
                    IconButton(
                        onClick = onOpenNewSession,
                        enabled = canCreateSession,
                        modifier = Modifier.size(34.dp),
                    ) {
                        Icon(
                            Icons.Rounded.Add,
                            contentDescription = "新建主会话",
                            modifier = Modifier.size(20.dp),
                            tint = if (canCreateSession) p4d.text else p4d.textGhost,
                        )
                    }
                }
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(1.dp)
                        .background(p4d.line),
                )
            }
        }

        if (hostDisconnected) {
            BoardConnectionNotice(
                hostName = currentHost?.displayName ?: "桌面主机",
                onClick = onReconnect,
            )
        }

        PullToRefreshBox(
            isRefreshing = pulled && isScopeLoading,
            onRefresh = {
                pulled = true
                if (boardScope == HomeBoardScope.ATTENTION) onRefreshAttention() else onRefresh()
            },
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f),
        ) {
            LazyColumn(
                modifier = Modifier.fillMaxSize(),
                state = listState,
            ) {
                // 1:1 with `.pinned-shelf`
                if (pinnedRows.isNotEmpty() && boardScope == HomeBoardScope.ALL) {
                    item("pins") {
                        BoardPinnedShelf(
                            entries = pinnedRows,
                            onOpenThread = {
                                revealedKey = null
                                onOpenThread(it.summary)
                            },
                            onUnpin = { onTogglePin(it.summary.hostId, it.summary.threadId) },
                        )
                    }
                }

                // 1:1 with `.filter-bar` + `.scope-track` + `.denoise-hint` (honest `N+` when paginated)
                item("filters") {
                    BoardFilterBar(
                        scope = boardScope,
                        allCount = homeState.mainRows.size.takeIf { homeState.boardMode == HomeBoardMode.MAIN } ?: homeState.indexRows.size,
                        allHasMore = if (homeState.boardMode == HomeBoardMode.MAIN) homeState.mainHasMore else homeState.hasMore,
                        runningCount = runningCount,
                        runningHasMore = if (boardScope == HomeBoardScope.RUNNING) homeState.hasMore else homeState.mainHasMore,
                        attentionCount = homeState.attentionThreadCount,
                        attentionIsExact = homeState.attentionCountIsExact,
                        boardMode = homeState.boardMode,
                        foldedCount = foldedChildAndAutomationCount,
                        foldedIsPartial = homeState.mainHasMore || homeState.isLegacyHost,
                        filterActive = hasActiveFilters,
                        onOpenFilters = {
                            revealedKey = null
                            showFilterSheet = true
                        },
                        onSelectScope = onSelectBoardScope,
                    )
                }

                // P1-R1-11: Dedicated "此主机全部待处理" scope switcher when viewing Attention with a workspace selected
                if (boardScope == HomeBoardScope.ATTENTION && homeState.selectedWorkspaceId != null) {
                    item("attention-scope-toggle") {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .background(p4d.panel)
                                .padding(horizontal = 16.dp, vertical = 7.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.SpaceBetween,
                        ) {
                            Text(
                                text = if (homeState.attentionAllWorkspaces) {
                                    "当前显示此主机全部工作区的待处理会话"
                                } else {
                                    "仅显示当前所选工作区的待处理会话"
                                },
                                fontSize = 11.5.sp,
                                color = p4d.textMuted,
                            )
                            Text(
                                text = if (homeState.attentionAllWorkspaces) "切回当前工作区" else "查看此主机全部待处理",
                                fontSize = 11.5.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = p4d.accentInk,
                                modifier = Modifier.clickable {
                                    onToggleAttentionAllWorkspaces(!homeState.attentionAllWorkspaces)
                                },
                            )
                        }
                        Box(Modifier.fillMaxWidth().height(1.dp).background(p4d.lineSubtle))
                    }
                }

                if (homeState.isLegacyHost) {
                    item("legacy-notice") {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .background(p4d.beacon)
                                .padding(horizontal = 16.dp, vertical = 7.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            P4dStatusDot(color = p4d.caution, size = 6.dp)
                            Text(
                                text = "旧版主机兼容模式 · 仅对已加载会话做基础降噪，统计可能不完整，完整能力需升级桌面端",
                                fontSize = 11.5.sp,
                                lineHeight = 16.sp,
                                color = p4d.accentInk,
                            )
                        }
                        Box(Modifier.fillMaxWidth().height(1.dp).background(p4d.wishBorder))
                    }
                }

                scopeError?.let { err ->
                    item("error") {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 16.dp, vertical = 8.dp)
                                .clip(RoundedCornerShape(8.dp))
                                .background(p4d.badSoft)
                                .border(1.dp, p4d.bad.copy(alpha = 0.4f), RoundedCornerShape(8.dp))
                                .padding(horizontal = 12.dp, vertical = 9.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            Text(
                                text = err,
                                modifier = Modifier.weight(1f),
                                fontSize = 12.5.sp,
                                color = p4d.bad,
                            )
                            TextButton(onClick = {
                                if (boardScope == HomeBoardScope.ATTENTION) onRefreshAttention() else onRefresh()
                            }) {
                                Text("重试", fontSize = 12.5.sp, color = p4d.accentInk, fontWeight = FontWeight.SemiBold)
                            }
                        }
                    }
                }

                if (isScopeLoading && visibleRows.isEmpty()) {
                    item("loading") {
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(top = 72.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            DeliveryLoadingMark(22)
                        }
                    }
                } else if (visibleRows.isEmpty()) {
                    item("empty") {
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 24.dp, vertical = 68.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            Text(
                                text = when (boardScope) {
                                    HomeBoardScope.RUNNING -> "当前没有运行中的会话"
                                    HomeBoardScope.ATTENTION -> if (scopeError != null) "未能加载待处理会话" else "当前没有待审批或待回答的会话"
                                    HomeBoardScope.ALL -> when (homeState.boardMode) {
                                        HomeBoardMode.MAIN -> "暂无顶层主会话"
                                        else -> "「${homeState.boardMode.label}」下暂无会话"
                                    }
                                },
                                fontSize = 14.5.sp,
                                color = p4d.textMuted,
                                textAlign = TextAlign.Center,
                            )
                            if (scopeHasMore) {
                                // P1-R1-13: Even if filtered page is empty, keep continuation reachable when server hasMore!
                                TextButton(onClick = {
                                    if (boardScope == HomeBoardScope.ATTENTION) onLoadMoreAttention() else onLoadMore()
                                }) {
                                    Text("继续向后扫描会话", color = p4d.accentInk, fontSize = 13.5.sp, fontWeight = FontWeight.SemiBold)
                                }
                            } else if (homeState.boardMode != HomeBoardMode.MAIN || hasActiveFilters) {
                                TextButton(onClick = onResetFilters) {
                                    Text("恢复默认主会话视图", color = p4d.accentInk, fontSize = 13.5.sp, fontWeight = FontWeight.SemiBold)
                                }
                            } else if (boardScope == HomeBoardScope.ALL && canCreateSession) {
                                TextButton(onClick = onOpenNewSession) {
                                    Text("新建第一个主会话", color = p4d.accentInk, fontSize = 13.5.sp, fontWeight = FontWeight.SemiBold)
                                }
                            }
                        }
                    }
                } else {
                    items(visibleRows, key = { "${it.summary.hostId}:${it.summary.threadId}" }) { row ->
                        val thread = row.summary
                        val itemKey = "${thread.hostId}:${thread.threadId}"
                        val pinned = isPinned(thread.hostId, thread.threadId)
                        HomeSwipeRow(
                            thread = thread,
                            pinned = pinned,
                            enabled = true,
                            onPinToggle = { onTogglePin(thread.hostId, thread.threadId) },
                            onStop = if (thread.state.isRunning && canStopSessions) {
                                { onStopThread(thread) }
                            } else null,
                            revealed = revealedKey == itemKey,
                            onReveal = { open ->
                                if (open) revealedKey = itemKey
                                else if (revealedKey == itemKey) revealedKey = null
                            },
                        ) { closeSwipe ->
                            ConversationRow(
                                row = row,
                                workspaceName = wsById[thread.sharedWorkspaceId]?.name,
                                showOriginBadge = boardScope == HomeBoardScope.ATTENTION || homeState.boardMode != HomeBoardMode.MAIN,
                                onClick = {
                                    if (!closeSwipe()) {
                                        revealedKey = null
                                        onOpenThread(thread)
                                    }
                                },
                                onLongClick = { onTogglePin(thread.hostId, thread.threadId) },
                            )
                        }
                    }

                    // P1-R1-11: Pagination available across ALL, RUNNING, AND ATTENTION scopes!
                    if (scopeHasMore) {
                        item("load-more") {
                            Box(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(vertical = 12.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                if (scopeIsLoadingMore) {
                                    DeliveryLoadingMark(18)
                                } else {
                                    TextButton(onClick = {
                                        if (boardScope == HomeBoardScope.ATTENTION) onLoadMoreAttention() else onLoadMore()
                                    }) {
                                        Text("加载更多会话", fontSize = 13.sp, color = p4d.accentInk)
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if (showFilterSheet) {
        BoardFilterSheet(
            workspaces = homeState.workspaces,
            selectedWorkspaceId = homeState.selectedWorkspaceId,
            harnesses = remember(homeState.mainRows, homeState.capabilities) {
                (homeState.capabilities?.harnesses.orEmpty() + homeState.mainRows.map { it.summary.harness }).distinct()
            },
            selectedHarness = homeState.selectedHarness,
            boardMode = homeState.boardMode,
            automationCount = homeState.automationCount,
            unclassifiedCount = homeState.unclassifiedCount,
            isLegacyHost = homeState.isLegacyHost,
            onSelectWorkspace = onSelectWorkspace,
            onSelectHarness = onSelectHarness,
            onSelectBoardMode = onSelectBoardMode,
            onReset = onResetFilters,
            onDismiss = { showFilterSheet = false },
        )
    }
}

@Composable
private fun BoardConnectionNotice(hostName: String, onClick: () -> Unit) {
    val p4d = p4dColors()
    Surface(
        onClick = onClick,
        modifier = Modifier
            .fillMaxWidth()
            .height(38.dp),
        color = p4d.badSoft,
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 16.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(
                Icons.Rounded.ErrorOutline,
                contentDescription = null,
                modifier = Modifier.size(16.dp),
                tint = p4d.bad,
            )
            Spacer(Modifier.width(10.dp))
            Text(
                text = "$hostName 未连接，点此重连",
                modifier = Modifier.weight(1f),
                fontSize = 13.sp,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                color = p4d.text,
            )
            DeliveryLoadingMark(14, p4d.bad)
        }
    }
}

/**
 * 1:1 with `.filter-bar` + `.scope-track` + `.denoise-hint` in `android-v2-design-demo.html`.
 */
@Composable
private fun BoardFilterBar(
    scope: HomeBoardScope,
    allCount: Int,
    allHasMore: Boolean,
    runningCount: Int,
    runningHasMore: Boolean,
    attentionCount: Int,
    attentionIsExact: Boolean,
    boardMode: HomeBoardMode,
    foldedCount: Int,
    foldedIsPartial: Boolean,
    filterActive: Boolean,
    onOpenFilters: () -> Unit,
    onSelectScope: (HomeBoardScope) -> Unit,
) {
    val p4d = p4dColors()
    val trackShape = RoundedCornerShape(8.dp)
    val pillShape = RoundedCornerShape(6.dp)

    Column(Modifier.fillMaxWidth().background(p4d.bg)) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 14.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            // Segmented scope track (honest `N+` suffix when paginated / partial)
            Row(
                modifier = Modifier
                    .clip(trackShape)
                    .background(p4d.inset)
                    .border(1.dp, p4d.line, trackShape)
                    .padding(2.dp),
                horizontalArrangement = Arrangement.spacedBy(2.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                HomeBoardScope.entries.forEach { option ->
                    val selected = option == scope
                    val (count, isPartial) = when (option) {
                        HomeBoardScope.ALL -> allCount to allHasMore
                        HomeBoardScope.RUNNING -> runningCount to runningHasMore
                        HomeBoardScope.ATTENTION -> attentionCount to !attentionIsExact
                    }
                    val suffix = if (isPartial) "+" else ""
                    val label = if (count > 0) "${option.label} $count$suffix" else option.label
                    Box(
                        modifier = Modifier
                            .height(28.dp)
                            .clip(pillShape)
                            .background(if (selected) p4d.panel else Color.Transparent)
                            .then(if (selected) Modifier.border(1.dp, p4d.line, pillShape) else Modifier)
                            .clickable { onSelectScope(option) }
                            // P2-R3-07: Match Demo `.scope-btn` 10px horizontal padding & 12.5px font size
                            .padding(horizontal = 10.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(
                            text = label,
                            fontSize = 12.5.sp,
                            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
                            color = if (selected) p4d.text else p4d.textMuted,
                            maxLines = 1,
                            style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
                        )
                    }
                }
            }

            Spacer(Modifier.weight(1f))

            // Restrained denoise / view mode trigger pill (honest `N+` when main rows are paginated)
            val hintText = when {
                boardMode != HomeBoardMode.MAIN -> boardMode.label
                foldedCount > 0 && foldedIsPartial -> "仅主会话 · 折叠 ${foldedCount}+"
                foldedCount > 0 -> "仅主会话 · 折叠 $foldedCount"
                else -> "仅主会话"
            }
            Row(
                modifier = Modifier
                    .height(28.dp)
                    .clip(pillShape)
                    .background(if (filterActive) p4d.accentSoft else Color.Transparent)
                    .then(if (filterActive) Modifier.border(1.dp, p4d.wishBorder, pillShape) else Modifier)
                    .clickable(onClick = onOpenFilters)
                    .padding(horizontal = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Text(
                    text = hintText,
                    fontSize = 11.sp,
                    color = if (filterActive) p4d.accentInk else p4d.textFaint,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
                )
                Icon(
                    Icons.Rounded.FilterList,
                    contentDescription = "筛选与视图",
                    modifier = Modifier.size(14.dp),
                    tint = if (filterActive) p4d.accentInk else p4d.textFaint,
                )
            }
        }
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(1.dp)
                .background(p4d.lineSubtle),
        )
    }
}

/**
 * 1:1 with `.pinned-shelf` in `android-v2-design-demo.html`:
 * Horizontal shelf of 42dp rounded-10dp avatar tiles + 11sp titles on `p4d.panel`.
 */
@Composable
private fun BoardPinnedShelf(
    entries: List<RemoteThreadIndexRow>,
    onOpenThread: (RemoteThreadIndexRow) -> Unit,
    onUnpin: (RemoteThreadIndexRow) -> Unit,
) {
    val p4d = p4dColors()
    Column(Modifier.fillMaxWidth().background(p4d.panel)) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .horizontalScroll(rememberScrollState())
                .padding(horizontal = 16.dp, vertical = 10.dp),
            horizontalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            entries.forEach { row ->
                Column(
                    modifier = Modifier
                        .width(56.dp)
                        .combinedClickable(
                            interactionSource = remember { MutableInteractionSource() },
                            indication = null,
                            onClick = { onOpenThread(row) },
                            onLongClick = { onUnpin(row) },
                        ),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(5.dp),
                ) {
                    TitleAvatar(
                        thread = row.summary,
                        size = 42,
                        hasPendingDescendant = (row.attentionChildCount ?: 0) > 0,
                        hasRunningDescendant = (row.runningChildCount ?: 0) > 0,
                    )
                    Text(
                        text = row.summary.title,
                        fontSize = 11.sp,
                        lineHeight = 14.sp,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        color = p4d.textMuted,
                    )
                }
            }
        }
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(1.dp)
                .background(p4d.lineSubtle),
        )
    }
}

/**
 * 1:1 with `.thread-row` in `android-v2-design-demo.html`:
 * `p4d.panel` surface, 1px `p4d.lineSubtle` hairline divider, 44dp TitleAvatar,
 * 15.5sp medium title + 12sp mono tabular time, 13sp preview + ~19dp `.sub-micro` rollup pill + 18dp `.eng-tag`.
 */
@Composable
internal fun ConversationRow(
    row: RemoteThreadIndexRow,
    workspaceName: String? = null,
    highlight: String = "",
    showOriginBadge: Boolean = false,
    onClick: () -> Unit,
    onLongClick: (() -> Unit)? = null,
) {
    val p4d = p4dColors()
    val thread = row.summary
    val interaction = remember { MutableInteractionSource() }
    val timeText = formatRelativeTime(thread.updatedAtMs, fallback = thread.updatedLabel)

    val previewText = remember(row, workspaceName) {
        buildString {
            if (row.pendingInteractions.isNotEmpty()) {
                append("待处理：")
                append(row.pendingInteractions.first().summary.ifBlank { "需要人工确认" })
            } else {
                append(thread.state.label())
                if (!thread.modelId.isNullOrBlank()) {
                    append(" · ")
                    append(thread.modelId)
                }
                if (!workspaceName.isNullOrBlank()) {
                    append(" · ")
                    append(workspaceName)
                }
            }
        }
    }

    val previewColor = when {
        row.hasAnyAttention -> p4d.accentInk
        row.hasAnyRunning -> p4d.sigRun
        else -> p4d.textMuted
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(p4d.panel),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .combinedClickable(
                    interactionSource = interaction,
                    indication = null,
                    onClick = onClick,
                    onLongClick = onLongClick,
                )
                .pressShade(interaction)
                .padding(horizontal = 16.dp, vertical = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            TitleAvatar(
                thread = thread,
                size = 44,
                hasPendingDescendant = (row.attentionChildCount ?: 0) > 0,
                hasRunningDescendant = (row.runningChildCount ?: 0) > 0,
            )

            Column(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(
                        text = highlightedText(thread.title, highlight),
                        modifier = Modifier.weight(1f),
                        fontSize = 15.5.sp,
                        lineHeight = 20.sp,
                        fontWeight = FontWeight.Medium,
                        color = p4d.text,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    if (timeText.isNotEmpty()) {
                        Text(
                            text = timeText,
                            fontSize = 12.sp,
                            fontFamily = FontFamily.Monospace,
                            color = p4d.textFaint,
                            maxLines = 1,
                            style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
                        )
                    }
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Text(
                        text = highlightedText(previewText, highlight),
                        modifier = Modifier.weight(1f),
                        fontSize = 13.sp,
                        lineHeight = 18.sp,
                        color = previewColor,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )

                    if (showOriginBadge && row.isDelegated) {
                        P4dEngineTag(
                            text = "子会话",
                            textColor = p4d.accentInk,
                            backgroundColor = p4d.accentSoft,
                            borderColor = p4d.wishBorder,
                        )
                    } else if (showOriginBadge && row.creationOrigin in setOf("scheduled_once", "scheduled_repeat", "automation")) {
                        P4dEngineTag(text = "定时")
                    }

                    P4dSubSessionMicroPill(row = row)
                    P4dEngineTag(text = harnessDisplayName(thread.harness))
                }
            }
        }

        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(1.dp)
                .background(p4d.lineSubtle),
        )
    }
}

@Composable
private fun BoardFilterSheet(
    workspaces: List<RemoteSharedWorkspaceInfo>,
    selectedWorkspaceId: String?,
    harnesses: List<String>,
    selectedHarness: String?,
    boardMode: HomeBoardMode,
    automationCount: Int,
    unclassifiedCount: Int,
    isLegacyHost: Boolean,
    onSelectWorkspace: (String?) -> Unit,
    onSelectHarness: (String?) -> Unit,
    onSelectBoardMode: (HomeBoardMode) -> Unit,
    onReset: () -> Unit,
    onDismiss: () -> Unit,
) {
    val p4d = p4dColors()
    P4dSheet(dismiss = onDismiss, containerColor = p4d.floating) {
        SheetHeader(
            title = "视图与会话筛选",
            subtitle = "默认首页仅显示顶层主动会话；可按需切换查看定时或全部会话",
            dismiss = onDismiss,
            action = {
                if (selectedWorkspaceId != null || selectedHarness != null || boardMode != HomeBoardMode.MAIN) {
                    TextButton(onClick = {
                        onReset()
                        onDismiss()
                    }) {
                        Text("重置", color = p4d.accentInk, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
                    }
                }
            },
        )
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp, vertical = 10.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            SectionLabel("会话视图分组", top = 2)
            InsetCard {
                val modes = if (isLegacyHost) {
                    listOf(HomeBoardMode.MAIN, HomeBoardMode.ALL, HomeBoardMode.DELEGATED)
                } else {
                    HomeBoardMode.entries
                }
                modes.forEachIndexed { idx, mode ->
                    val detail = when (mode) {
                        HomeBoardMode.MAIN -> "降噪默认：仅用户主动发起的顶层会话"
                        HomeBoardMode.ALL -> "包含主会话、派生子会话与定时任务"
                        HomeBoardMode.AUTOMATION -> "定时与外部自动运行" + if (automationCount > 0) "（$automationCount）" else ""
                        HomeBoardMode.UNCLASSIFIED -> "历史来源未确认的会话" + if (unclassifiedCount > 0) "（$unclassifiedCount）" else ""
                        HomeBoardMode.DELEGATED -> "全部委派子会话"
                    }
                    OptionLine(
                        title = mode.label,
                        detail = detail,
                        trailing = if (boardMode == mode) {
                            { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = p4d.brand) }
                        } else null,
                        action = {
                            onSelectBoardMode(mode)
                            onDismiss()
                        },
                    )
                    if (idx < modes.lastIndex) {
                        HorizontalDivider(Modifier.padding(start = 14.dp), thickness = 1.dp, color = p4d.lineSubtle)
                    }
                }
            }

            if (workspaces.isNotEmpty()) {
                SectionLabel("工作区", top = 4)
                InsetCard {
                    OptionLine(
                        title = "全部工作区",
                        trailing = if (selectedWorkspaceId == null) {
                            { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = p4d.brand) }
                        } else null,
                        action = {
                            onSelectWorkspace(null)
                            onDismiss()
                        },
                    )
                    workspaces.forEach { ws ->
                        HorizontalDivider(Modifier.padding(start = 14.dp), thickness = 1.dp, color = p4d.lineSubtle)
                        OptionLine(
                            title = ws.name,
                            trailing = if (selectedWorkspaceId == ws.sharedWorkspaceId) {
                                { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = p4d.brand) }
                            } else null,
                            action = {
                                onSelectWorkspace(ws.sharedWorkspaceId)
                                onDismiss()
                            },
                        )
                    }
                }
            }

            if (harnesses.isNotEmpty()) {
                SectionLabel("引擎", top = 4)
                InsetCard {
                    OptionLine(
                        title = "全部引擎",
                        trailing = if (selectedHarness == null) {
                            { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = p4d.brand) }
                        } else null,
                        action = {
                            onSelectHarness(null)
                            onDismiss()
                        },
                    )
                    harnesses.forEach { h ->
                        HorizontalDivider(Modifier.padding(start = 14.dp), thickness = 1.dp, color = p4d.lineSubtle)
                        OptionLine(
                            title = harnessDisplayName(h),
                            leading = { AgentLogo(h, 18) },
                            trailing = if (selectedHarness.equals(h, ignoreCase = true)) {
                                { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = p4d.brand) }
                            } else null,
                            action = {
                                onSelectHarness(h)
                                onDismiss()
                            },
                        )
                    }
                }
            }
            Spacer(Modifier.height(14.dp))
        }
    }
}

/**
 * 1:1 with Tab 4 (`tab-body-settings`) in `android-v2-design-demo.html` (`P2-R1-13`):
 * Compact single-row theme entry opening a secondary BottomSheet for System / Dark / Light selection,
 * accurate API 28 SAF wording, and restrained 3-card layout.
 */
@Composable
private fun SettingsTabScreen(
    themePreference: P4dThemePreference,
    savedDownloadsCount: Int,
    isLegacyHost: Boolean,
    onSelectTheme: (P4dThemePreference) -> Unit,
    onOpenDrawer: () -> Unit,
) {
    val p4d = p4dColors()
    val isDark = p4dIsDark()
    var showThemeSheet by remember { mutableStateOf(false) }
    val polarityLabel = if (isDark) "深色 · 石墨暖珀 (#191a1d / #f2bb7c)" else "浅色 · 温润纸灰 (#e3e0d9 / #77400d)"
    val themeSubtitle = when (themePreference) {
        P4dThemePreference.SYSTEM -> "跟随系统 · $polarityLabel"
        P4dThemePreference.DARK, P4dThemePreference.LIGHT -> polarityLabel
    }
    val downloadLocationText = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
        "Download/Pocket4D/（MediaStore）"
    } else {
        "保存时通过系统文件选择器（SAF）指定目录"
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(p4d.bg),
    ) {
        // 1:1 border-box `.appbar`: total 48dp INCLUDING 1dp bottom hairline
        Surface(color = p4d.panel) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .statusBarsPadding()
                    .height(48.dp),
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f)
                        .padding(horizontal = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    IconButton(onClick = onOpenDrawer, modifier = Modifier.size(34.dp)) {
                        Icon(Icons.Rounded.Menu, contentDescription = "菜单", modifier = Modifier.size(20.dp), tint = p4d.text)
                    }
                    Column(
                        modifier = Modifier
                            .weight(1f)
                            .padding(horizontal = 4.dp),
                    ) {
                        Text("设置", fontSize = 16.sp, lineHeight = 20.sp, fontWeight = FontWeight.SemiBold, color = p4d.text)
                        Text(
                            text = polarityLabel,
                            fontSize = 11.5.sp,
                            lineHeight = 14.sp,
                            fontFamily = FontFamily.Monospace,
                            color = p4d.textMuted,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
                Box(Modifier.fillMaxWidth().height(1.dp).background(p4d.line))
            }
        }

        Column(
            modifier = Modifier
                .fillMaxSize()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp, vertical = 14.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            SectionLabel(title = "外观与阅读质感 (v7.2)", trailing = if (isDark) "Dark" else "Light", top = 0)
            InsetCard {
                val pillShape = RoundedCornerShape(6.dp)
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clickable { showThemeSheet = true }
                        .padding(horizontal = 14.dp, vertical = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Column(
                        modifier = Modifier.weight(1f),
                        verticalArrangement = Arrangement.spacedBy(2.dp),
                    ) {
                        Text(
                            text = "界面主题极性",
                            fontSize = 14.5.sp,
                            fontWeight = FontWeight.Medium,
                            color = p4d.text,
                        )
                        Text(
                            text = themeSubtitle,
                            fontSize = 12.sp,
                            fontFamily = FontFamily.Monospace,
                            color = p4d.textMuted,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    Box(
                        modifier = Modifier
                            .height(28.dp)
                            .clip(pillShape)
                            .background(p4d.inset)
                            .border(1.dp, p4d.lineStrong, pillShape)
                            .padding(horizontal = 9.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(
                            text = "点此切换",
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = p4d.text,
                            maxLines = 1,
                        )
                    }
                }
            }

            SectionLabel(title = "文件落盘与列表降噪", top = 2)
            InsetCard {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(14.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Text(
                        text = "默认本地保存目录",
                        fontSize = 14.5.sp,
                        fontWeight = FontWeight.Medium,
                        color = p4d.text,
                    )
                    Text(
                        text = downloadLocationText,
                        fontSize = 12.sp,
                        fontFamily = FontFamily.Monospace,
                        color = p4d.textMuted,
                    )
                    Text(
                        text = "已落盘 $savedDownloadsCount 个文件",
                        fontSize = 12.sp,
                        color = p4d.good,
                        modifier = Modifier.padding(top = 2.dp),
                        style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
                    )
                }
            }

            InsetCard {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(14.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Text(
                        text = "首页列表降噪策略",
                        fontSize = 14.5.sp,
                        fontWeight = FontWeight.Medium,
                        color = p4d.text,
                    )
                    Text(
                        text = if (isLegacyHost) {
                            "兼容模式：旧版桌面端未宣告 thread_index_v1，仅对已加载会话做基础过滤"
                        } else {
                            "已开启：仅展示用户主动发起的顶层主会话，派生子会话与定时任务收拢至会话内二级抽屉"
                        },
                        fontSize = 12.5.sp,
                        lineHeight = 18.sp,
                        color = p4d.textMuted,
                    )
                }
            }

            Spacer(Modifier.height(12.dp))
        }
    }

    if (showThemeSheet) {
        P4dSheet(dismiss = { showThemeSheet = false }, containerColor = p4d.floating) {
            SheetHeader(
                title = "选择界面主题极性",
                subtitle = "支持跟随系统自动切换或手动锁定深浅质感",
                dismiss = { showThemeSheet = false },
            )
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp, vertical = 12.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                InsetCard {
                    val options = listOf(
                        Triple(P4dThemePreference.SYSTEM, "跟随系统", "自动匹配 Android 设备当前的深浅色外观"),
                        Triple(P4dThemePreference.DARK, "☾ 深色 · 石墨暖珀", "#191a1d 哑光石墨底色 / #f2bb7c 暖琥珀强调"),
                        Triple(P4dThemePreference.LIGHT, "☀ 浅色 · 温润纸灰", "#e3e0d9 暖纸张底色 / #77400d 复古铜棕强调"),
                    )
                    options.forEachIndexed { idx, (pref, title, detail) ->
                        OptionLine(
                            title = title,
                            detail = detail,
                            trailing = if (themePreference == pref) {
                                { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = p4d.brand) }
                            } else null,
                            action = {
                                onSelectTheme(pref)
                                showThemeSheet = false
                            },
                        )
                        if (idx < options.lastIndex) {
                            HorizontalDivider(Modifier.padding(start = 14.dp), thickness = 1.dp, color = p4d.lineSubtle)
                        }
                    }
                }
                Spacer(Modifier.height(10.dp))
            }
        }
    }
}
