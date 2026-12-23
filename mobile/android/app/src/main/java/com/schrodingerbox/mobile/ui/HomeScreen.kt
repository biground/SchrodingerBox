@file:OptIn(
    androidx.compose.material3.ExperimentalMaterial3Api::class,
    androidx.compose.foundation.ExperimentalFoundationApi::class,
)

package com.schrodingerbox.mobile.ui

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
import androidx.compose.material.icons.rounded.Computer
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.FilterList
import androidx.compose.material.icons.rounded.Menu
import androidx.compose.material.icons.rounded.MoreHoriz
import androidx.compose.material.icons.rounded.QrCodeScanner
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material.icons.rounded.Tune
import androidx.compose.material3.DrawerValue
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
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
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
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
import com.schrodingerbox.mobile.HomeBoardMode
import com.schrodingerbox.mobile.HomeBoardScope
import com.schrodingerbox.mobile.HomeUiState
import com.schrodingerbox.mobile.SbViewModel
import com.schrodingerbox.mobile.data.HostConnectionStatus
import com.schrodingerbox.mobile.data.PairedHostRecord
import com.schrodingerbox.mobile.data.RemoteSharedWorkspaceInfo
import com.schrodingerbox.mobile.data.RemoteThreadIndexRow
import com.schrodingerbox.mobile.data.RemoteThreadSummary
import com.schrodingerbox.mobile.data.SbThemePreference
import com.schrodingerbox.mobile.ui.theme.sbColors
import com.schrodingerbox.mobile.ui.theme.sbIsDark
import kotlinx.coroutines.launch

@Composable
fun HomeScreen(viewModel: SbViewModel) {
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
    val sb = sbColors()

    BackHandler(drawerState.isOpen) {
        scope.launch { drawerState.close() }
    }
    BackHandler(!drawerState.isOpen && activeTab != SbHomeTab.Sessions) {
        viewModel.selectHomeTab(SbHomeTab.Sessions)
    }

    val offlineHostCount = remember(hosts, hostStatuses) {
        if (hosts.isEmpty()) 0
        else hosts.count { host -> hostStatuses[host.hostId]?.connected == false }
    }

    ModalNavigationDrawer(
        drawerState = drawerState,
        scrimColor = sb.scrim,
        drawerContent = {
            SbSidebar(
                currentHost = currentHost,
                homeState = homeState,
                isPinned = { hId, tId -> viewModel.isThreadPinned(hId, tId) },
                onNewSession = { showNewSessionSheet = true },
                onOpenSearch = { viewModel.selectHomeTab(SbHomeTab.Search) },
                onSelectWorkspace = { viewModel.selectWorkspace(it) },
                onOpenThread = { thread ->
                    viewModel.openThread(thread.hostId, thread.threadId, thread.sharedWorkspaceId, thread.title)
                },
                onTogglePin = { hId, tId -> viewModel.togglePinThread(hId, tId) },
                onOpenComputers = { showHostPickerSheet = true },
                onOpenSettings = { viewModel.selectHomeTab(SbHomeTab.Settings) },
                onClose = { scope.launch { drawerState.close() } },
            )
        },
    ) {
        Scaffold(
            containerColor = sb.bg,
            contentWindowInsets = WindowInsets(0),
            bottomBar = {
                HomeTabBar(
                    selection = activeTab,
                    attentionCount = homeState.attentionThreadCount,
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
                    SbHomeTab.Sessions -> SessionsBoardPage(
                        currentHost = currentHost,
                        currentStatus = currentStatus,
                        homeState = homeState,
                        initialScrollAnchor = remember { viewModel.getHomeScrollAnchor() },
                        onSaveScrollAnchor = { idx, off -> viewModel.saveHomeScrollAnchor(idx, off) },
                        pinnedIds = pinnedIds,
                        isPinned = { hId, tId -> viewModel.isThreadPinned(hId, tId) },
                        onOpenDrawer = { scope.launch { drawerState.open() } },
                        onOpenSearch = { viewModel.selectHomeTab(SbHomeTab.Search) },
                        onOpenNewSession = { showNewSessionSheet = true },
                        onOpenHostPicker = { showHostPickerSheet = true },
                        onOpenPairing = { viewModel.openPairing() },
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
                    SbHomeTab.Hosts -> ComputersTabScreen(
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
                    SbHomeTab.Search -> SearchScreen(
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
                            viewModel.selectHomeTab(SbHomeTab.Sessions)
                        },
                    )
                    SbHomeTab.Settings -> SettingsTabScreen(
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
    initialScrollAnchor: com.schrodingerbox.mobile.data.ThreadScrollAnchor,
    onSaveScrollAnchor: (Int, Int) -> Unit,
    pinnedIds: Set<String>,
    isPinned: (hostId: String, threadId: String) -> Boolean,
    onOpenDrawer: () -> Unit,
    onOpenSearch: () -> Unit,
    onOpenNewSession: () -> Unit,
    onOpenHostPicker: () -> Unit,
    onOpenPairing: () -> Unit,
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
    val sb = sbColors()
    val boardScope = homeState.boardScope
    var showFilterSheet by remember { mutableStateOf(false) }
    var revealedKey by remember { mutableStateOf<String?>(null) }
    var moreMenu by remember { mutableStateOf(false) }
    var pulled by remember { mutableStateOf(false) }

    LaunchedEffect(pulled, homeState.isRefreshing, homeState.attentionIsLoading) {
        if (pulled && !homeState.isRefreshing && !homeState.attentionIsLoading) pulled = false
    }

    val listState = rememberLazyListState(
        initialFirstVisibleItemIndex = initialScrollAnchor.firstVisibleIndex,
        initialFirstVisibleItemScrollOffset = initialScrollAnchor.firstVisibleOffset,
    )
    LaunchedEffect(listState) {
        snapshotFlow { listState.firstVisibleItemIndex to listState.firstVisibleItemScrollOffset }
            .collect { (idx, off) ->
                revealedKey = null
                onSaveScrollAnchor(idx, off)
            }
    }
    LaunchedEffect(boardScope, homeState.boardMode) { revealedKey = null }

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
            .background(sb.bg),
    ) {
        // 1:1 with `.appbar` in android-v2-design-demo.html (`P2-R1-01`: 48dp height, 10dp pad, 34dp buttons, 6dp gap)
        Surface(color = sb.panel) {
            Column(Modifier.statusBarsPadding()) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(48.dp)
                        .padding(horizontal = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    IconButton(onClick = onOpenDrawer, modifier = Modifier.size(34.dp)) {
                        Icon(Icons.Rounded.Menu, contentDescription = "打开侧边栏", modifier = Modifier.size(20.dp), tint = sb.text)
                    }
                    Column(
                        modifier = Modifier
                            .weight(1f)
                            .clickable(onClick = onOpenHostPicker),
                    ) {
                        Text(
                            text = "薛定谔的魔盒",
                            fontSize = 16.sp,
                            lineHeight = 20.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = sb.text,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(5.dp),
                        ) {
                            SbStatusDot(
                                color = when {
                                    currentStatus?.connected == true -> sb.good
                                    currentHost != null -> sb.bad
                                    else -> sb.textFaint
                                },
                                size = 5.5.dp,
                            )
                            Text(
                                text = appBarSubtitle,
                                fontSize = 11.5.sp,
                                lineHeight = 14.sp,
                                color = sb.textMuted,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                    IconButton(onClick = onOpenSearch, modifier = Modifier.size(34.dp)) {
                        Icon(Icons.Rounded.Search, contentDescription = "搜索会话", modifier = Modifier.size(19.dp), tint = sb.text)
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
                            tint = if (canCreateSession) sb.text else sb.textGhost,
                        )
                    }
                    Box {
                        IconButton(onClick = { revealedKey = null; moreMenu = true }, modifier = Modifier.size(34.dp)) {
                            Icon(Icons.Rounded.MoreHoriz, contentDescription = "更多", modifier = Modifier.size(19.dp), tint = sb.textMuted)
                        }
                        DropdownMenu(
                            expanded = moreMenu,
                            onDismissRequest = { moreMenu = false },
                            containerColor = sb.floating,
                        ) {
                            DropdownMenuItem(
                                text = { Text("切换视图与筛选", color = sb.text) },
                                leadingIcon = { Icon(Icons.Rounded.Tune, null, Modifier.size(18.dp), tint = sb.textMuted) },
                                onClick = {
                                    moreMenu = false
                                    showFilterSheet = true
                                },
                            )
                            DropdownMenuItem(
                                text = { Text("切换桌面主机", color = sb.text) },
                                leadingIcon = { Icon(Icons.Rounded.Computer, null, Modifier.size(18.dp), tint = sb.textMuted) },
                                onClick = {
                                    moreMenu = false
                                    onOpenHostPicker()
                                },
                            )
                            DropdownMenuItem(
                                text = { Text("扫码配对新主机", color = sb.text) },
                                leadingIcon = { Icon(Icons.Rounded.QrCodeScanner, null, Modifier.size(18.dp), tint = sb.textMuted) },
                                onClick = {
                                    moreMenu = false
                                    onOpenPairing()
                                },
                            )
                            DropdownMenuItem(
                                text = { Text("刷新会话列表", color = sb.text) },
                                leadingIcon = { Icon(Icons.Rounded.Refresh, null, Modifier.size(18.dp), tint = sb.textMuted) },
                                onClick = {
                                    moreMenu = false
                                    onRefresh()
                                },
                            )
                        }
                    }
                }
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(1.dp)
                        .background(sb.line),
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

                // 1:1 with `.filter-bar` + `.scope-track` + `.denoise-hint`
                item("filters") {
                    BoardFilterBar(
                        scope = boardScope,
                        allCount = homeState.mainRows.size.takeIf { homeState.boardMode == HomeBoardMode.MAIN } ?: homeState.indexRows.size,
                        runningCount = runningCount,
                        attentionCount = homeState.attentionThreadCount,
                        boardMode = homeState.boardMode,
                        foldedCount = foldedChildAndAutomationCount,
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
                                .background(sb.panel)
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
                                color = sb.textMuted,
                            )
                            Text(
                                text = if (homeState.attentionAllWorkspaces) "切回当前工作区" else "查看此主机全部待处理",
                                fontSize = 11.5.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = sb.accentInk,
                                modifier = Modifier.clickable {
                                    onToggleAttentionAllWorkspaces(!homeState.attentionAllWorkspaces)
                                },
                            )
                        }
                        Box(Modifier.fillMaxWidth().height(1.dp).background(sb.lineSubtle))
                    }
                }

                if (homeState.isLegacyHost) {
                    item("legacy-notice") {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .background(sb.beacon)
                                .padding(horizontal = 16.dp, vertical = 7.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            SbStatusDot(color = sb.caution, size = 6.dp)
                            Text(
                                text = "旧版主机兼容模式 · 仅对已加载会话做基础降噪，统计可能不完整，完整能力需升级桌面端",
                                fontSize = 11.5.sp,
                                lineHeight = 16.sp,
                                color = sb.accentInk,
                            )
                        }
                        Box(Modifier.fillMaxWidth().height(1.dp).background(sb.wishBorder))
                    }
                }

                scopeError?.let { err ->
                    item("error") {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 16.dp, vertical = 8.dp)
                                .clip(RoundedCornerShape(8.dp))
                                .background(sb.badSoft)
                                .border(1.dp, sb.bad.copy(alpha = 0.4f), RoundedCornerShape(8.dp))
                                .padding(horizontal = 12.dp, vertical = 9.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            Text(
                                text = err,
                                modifier = Modifier.weight(1f),
                                fontSize = 12.5.sp,
                                color = sb.bad,
                            )
                            TextButton(onClick = {
                                if (boardScope == HomeBoardScope.ATTENTION) onRefreshAttention() else onRefresh()
                            }) {
                                Text("重试", fontSize = 12.5.sp, color = sb.accentInk, fontWeight = FontWeight.SemiBold)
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
                                color = sb.textMuted,
                                textAlign = TextAlign.Center,
                            )
                            if (scopeHasMore) {
                                // P1-R1-13: Even if filtered page is empty, keep continuation reachable when server hasMore!
                                TextButton(onClick = {
                                    if (boardScope == HomeBoardScope.ATTENTION) onLoadMoreAttention() else onLoadMore()
                                }) {
                                    Text("继续向后扫描会话", color = sb.accentInk, fontSize = 13.5.sp, fontWeight = FontWeight.SemiBold)
                                }
                            } else if (homeState.boardMode != HomeBoardMode.MAIN || hasActiveFilters) {
                                TextButton(onClick = onResetFilters) {
                                    Text("恢复默认主会话视图", color = sb.accentInk, fontSize = 13.5.sp, fontWeight = FontWeight.SemiBold)
                                }
                            } else if (boardScope == HomeBoardScope.ALL && canCreateSession) {
                                TextButton(onClick = onOpenNewSession) {
                                    Text("新建第一个主会话", color = sb.accentInk, fontSize = 13.5.sp, fontWeight = FontWeight.SemiBold)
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
                                        Text("加载更多会话", fontSize = 13.sp, color = sb.accentInk)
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
    val sb = sbColors()
    Surface(
        onClick = onClick,
        modifier = Modifier
            .fillMaxWidth()
            .height(38.dp),
        color = sb.badSoft,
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
                tint = sb.bad,
            )
            Spacer(Modifier.width(10.dp))
            Text(
                text = "$hostName 未连接，点此重连",
                modifier = Modifier.weight(1f),
                fontSize = 13.sp,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                color = sb.text,
            )
            DeliveryLoadingMark(14, sb.bad)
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
    runningCount: Int,
    attentionCount: Int,
    boardMode: HomeBoardMode,
    foldedCount: Int,
    filterActive: Boolean,
    onOpenFilters: () -> Unit,
    onSelectScope: (HomeBoardScope) -> Unit,
) {
    val sb = sbColors()
    val trackShape = RoundedCornerShape(8.dp)
    val pillShape = RoundedCornerShape(6.dp)

    Column(Modifier.fillMaxWidth().background(sb.bg)) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 14.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            // Segmented scope track
            Row(
                modifier = Modifier
                    .clip(trackShape)
                    .background(sb.inset)
                    .border(1.dp, sb.line, trackShape)
                    .padding(2.dp),
                horizontalArrangement = Arrangement.spacedBy(2.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                HomeBoardScope.entries.forEach { option ->
                    val selected = option == scope
                    val count = when (option) {
                        HomeBoardScope.ALL -> allCount
                        HomeBoardScope.RUNNING -> runningCount
                        HomeBoardScope.ATTENTION -> attentionCount
                    }
                    val label = if (count > 0) "${option.label} $count" else option.label
                    Box(
                        modifier = Modifier
                            .height(28.dp)
                            .clip(pillShape)
                            .background(if (selected) sb.panel else Color.Transparent)
                            .then(if (selected) Modifier.border(1.dp, sb.line, pillShape) else Modifier)
                            .clickable { onSelectScope(option) }
                            .padding(horizontal = 9.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(
                            text = label,
                            fontSize = 12.sp,
                            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
                            color = if (selected) sb.text else sb.textMuted,
                            maxLines = 1,
                            style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
                        )
                    }
                }
            }

            Spacer(Modifier.weight(1f))

            // Restrained denoise / view mode trigger pill (`P2-R1-04`: true folded count; omit when 0/legacy)
            val hintText = when {
                boardMode != HomeBoardMode.MAIN -> boardMode.label
                foldedCount > 0 -> "仅主会话 · 折叠 $foldedCount"
                else -> "仅主会话"
            }
            Row(
                modifier = Modifier
                    .height(28.dp)
                    .clip(pillShape)
                    .background(if (filterActive) sb.accentSoft else Color.Transparent)
                    .then(if (filterActive) Modifier.border(1.dp, sb.wishBorder, pillShape) else Modifier)
                    .clickable(onClick = onOpenFilters)
                    .padding(horizontal = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Text(
                    text = hintText,
                    fontSize = 11.sp,
                    color = if (filterActive) sb.accentInk else sb.textFaint,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
                )
                Icon(
                    Icons.Rounded.FilterList,
                    contentDescription = "筛选与视图",
                    modifier = Modifier.size(14.dp),
                    tint = if (filterActive) sb.accentInk else sb.textFaint,
                )
            }
        }
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(1.dp)
                .background(sb.lineSubtle),
        )
    }
}

/**
 * 1:1 with `.pinned-shelf` in `android-v2-design-demo.html`:
 * Horizontal shelf of 42dp rounded-10dp avatar tiles + 11sp titles on `sb.panel`.
 */
@Composable
private fun BoardPinnedShelf(
    entries: List<RemoteThreadIndexRow>,
    onOpenThread: (RemoteThreadIndexRow) -> Unit,
    onUnpin: (RemoteThreadIndexRow) -> Unit,
) {
    val sb = sbColors()
    Column(Modifier.fillMaxWidth().background(sb.panel)) {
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
                        color = sb.textMuted,
                    )
                }
            }
        }
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(1.dp)
                .background(sb.lineSubtle),
        )
    }
}

/**
 * 1:1 with `.thread-row` in `android-v2-design-demo.html`:
 * `sb.panel` surface, 1px `sb.lineSubtle` hairline divider, 44dp TitleAvatar,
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
    val sb = sbColors()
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
        row.hasAnyAttention -> sb.accentInk
        row.hasAnyRunning -> sb.sigRun
        else -> sb.textMuted
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(sb.panel),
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
                        color = sb.text,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    if (timeText.isNotEmpty()) {
                        Text(
                            text = timeText,
                            fontSize = 12.sp,
                            fontFamily = FontFamily.Monospace,
                            color = sb.textFaint,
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
                        SbEngineTag(
                            text = "子会话",
                            textColor = sb.accentInk,
                            backgroundColor = sb.accentSoft,
                            borderColor = sb.wishBorder,
                        )
                    } else if (showOriginBadge && row.creationOrigin in setOf("scheduled_once", "scheduled_repeat", "automation")) {
                        SbEngineTag(text = "定时")
                    }

                    SbSubSessionMicroPill(row = row)
                    SbEngineTag(text = harnessDisplayName(thread.harness))
                }
            }
        }

        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(1.dp)
                .background(sb.lineSubtle),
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
    val sb = sbColors()
    SbSheet(dismiss = onDismiss, containerColor = sb.floating) {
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
                        Text("重置", color = sb.accentInk, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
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
                            { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = sb.brand) }
                        } else null,
                        action = {
                            onSelectBoardMode(mode)
                            onDismiss()
                        },
                    )
                    if (idx < modes.lastIndex) {
                        HorizontalDivider(Modifier.padding(start = 14.dp), thickness = 1.dp, color = sb.lineSubtle)
                    }
                }
            }

            if (workspaces.isNotEmpty()) {
                SectionLabel("工作区", top = 4)
                InsetCard {
                    OptionLine(
                        title = "全部工作区",
                        trailing = if (selectedWorkspaceId == null) {
                            { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = sb.brand) }
                        } else null,
                        action = {
                            onSelectWorkspace(null)
                            onDismiss()
                        },
                    )
                    workspaces.forEach { ws ->
                        HorizontalDivider(Modifier.padding(start = 14.dp), thickness = 1.dp, color = sb.lineSubtle)
                        OptionLine(
                            title = ws.name,
                            trailing = if (selectedWorkspaceId == ws.sharedWorkspaceId) {
                                { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = sb.brand) }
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
                            { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = sb.brand) }
                        } else null,
                        action = {
                            onSelectHarness(null)
                            onDismiss()
                        },
                    )
                    harnesses.forEach { h ->
                        HorizontalDivider(Modifier.padding(start = 14.dp), thickness = 1.dp, color = sb.lineSubtle)
                        OptionLine(
                            title = harnessDisplayName(h),
                            leading = { AgentLogo(h, 18) },
                            trailing = if (selectedHarness.equals(h, ignoreCase = true)) {
                                { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = sb.brand) }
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
 * Clean 3-card restrained settings page (no studio swatch showcase grid, accurate API 28 SAF wording).
 */
@Composable
private fun SettingsTabScreen(
    themePreference: SbThemePreference,
    savedDownloadsCount: Int,
    isLegacyHost: Boolean,
    onSelectTheme: (SbThemePreference) -> Unit,
    onOpenDrawer: () -> Unit,
) {
    val sb = sbColors()
    val isDark = sbIsDark()
    val trackShape = RoundedCornerShape(8.dp)
    val btnShape = RoundedCornerShape(6.dp)
    val themeSubtitle = if (isDark) "深色 · 石墨暖珀 (#191a1d / #f2bb7c)" else "浅色 · 温润纸灰 (#e3e0d9 / #77400d)"
    val downloadLocationText = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
        "Download/SchrodingerBox/（MediaStore）"
    } else {
        "保存时通过系统文件选择器（SAF）指定目录"
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(sb.bg),
    ) {
        Surface(color = sb.panel) {
            Column(Modifier.statusBarsPadding()) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(48.dp)
                        .padding(horizontal = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    IconButton(onClick = onOpenDrawer, modifier = Modifier.size(34.dp)) {
                        Icon(Icons.Rounded.Menu, contentDescription = "菜单", modifier = Modifier.size(20.dp), tint = sb.text)
                    }
                    Column(Modifier.weight(1f)) {
                        Text("设置", fontSize = 16.sp, lineHeight = 20.sp, fontWeight = FontWeight.SemiBold, color = sb.text)
                        Text(
                            text = themeSubtitle,
                            fontSize = 11.5.sp,
                            lineHeight = 14.sp,
                            fontFamily = FontFamily.Monospace,
                            color = sb.textMuted,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
                Box(Modifier.fillMaxWidth().height(1.dp).background(sb.line))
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
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(14.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        Text(
                            text = "界面主题极性",
                            fontSize = 14.5.sp,
                            fontWeight = FontWeight.Medium,
                            color = sb.text,
                        )
                        Text(
                            text = themeSubtitle,
                            fontSize = 12.sp,
                            fontFamily = FontFamily.Monospace,
                            color = sb.textMuted,
                        )
                    }
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(trackShape)
                            .background(sb.inset)
                            .border(1.dp, sb.line, trackShape)
                            .padding(2.dp),
                        horizontalArrangement = Arrangement.spacedBy(2.dp),
                    ) {
                        val labels = listOf(
                            SbThemePreference.SYSTEM to "跟随系统",
                            SbThemePreference.DARK to "☾ 石墨暖珀",
                            SbThemePreference.LIGHT to "☀ 温润纸灰",
                        )
                        labels.forEach { (pref, text) ->
                            val selected = themePreference == pref
                            Box(
                                modifier = Modifier
                                    .weight(1f)
                                    .height(32.dp)
                                    .clip(btnShape)
                                    .background(if (selected) sb.raised else Color.Transparent)
                                    .then(if (selected) Modifier.border(1.dp, sb.lineStrong, btnShape) else Modifier)
                                    .clickable { onSelectTheme(pref) },
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(
                                    text = text,
                                    fontSize = 12.sp,
                                    fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                                    color = if (selected) sb.accentInk else sb.textMuted,
                                    maxLines = 1,
                                )
                            }
                        }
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
                        color = sb.text,
                    )
                    Text(
                        text = downloadLocationText,
                        fontSize = 12.sp,
                        fontFamily = FontFamily.Monospace,
                        color = sb.textMuted,
                    )
                    Text(
                        text = "已落盘 $savedDownloadsCount 个文件",
                        fontSize = 12.sp,
                        color = sb.good,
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
                        color = sb.text,
                    )
                    Text(
                        text = if (isLegacyHost) {
                            "兼容模式：旧版桌面端未宣告 thread_index_v1，仅对已加载会话做基础过滤"
                        } else {
                            "已开启：仅展示用户主动发起的顶层主会话，派生子会话与定时任务收拢至会话内二级抽屉"
                        },
                        fontSize = 12.5.sp,
                        lineHeight = 18.sp,
                        color = sb.textMuted,
                    )
                }
            }

            Spacer(Modifier.height(12.dp))
        }
    }
}
