@file:OptIn(
    androidx.compose.material3.ExperimentalMaterial3Api::class,
    androidx.compose.foundation.ExperimentalFoundationApi::class,
)

package com.schrodingerbox.mobile.ui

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
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.Computer
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.FilterList
import androidx.compose.material.icons.rounded.FolderOpen
import androidx.compose.material.icons.rounded.Info
import androidx.compose.material.icons.rounded.Menu
import androidx.compose.material.icons.rounded.MoreHoriz
import androidx.compose.material.icons.rounded.NotificationsActive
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

private enum class BoardScope(val label: String) {
    All("全部"),
    Running("进行中"),
    Attention("待处理"),
}

@Composable
fun HomeScreen(viewModel: SbViewModel) {
    val hosts by viewModel.hosts.collectAsState()
    val selectedHostId by viewModel.selectedHostId.collectAsState()
    val hostStatuses by viewModel.hostStatuses.collectAsState()
    val homeState by viewModel.homeState.collectAsState()
    val searchState by viewModel.searchState.collectAsState()
    val pinnedIds by viewModel.pinnedThreadIds.collectAsState()
    val searchHistory by viewModel.searchHistory.collectAsState()
    val themePref by viewModel.themePreference.collectAsState()
    val savedDownloadsCount by viewModel.savedDownloadsCount.collectAsState()

    val currentHost = hosts.firstOrNull { it.hostId == selectedHostId } ?: hosts.firstOrNull()
    val currentStatus = currentHost?.let { hostStatuses[it.hostId] }

    var activeTab by remember { mutableStateOf(SbHomeTab.Sessions) }
    var showNewSessionSheet by remember { mutableStateOf(false) }
    var showHostPickerSheet by remember { mutableStateOf(false) }

    val drawerState = rememberDrawerState(DrawerValue.Closed)
    val scope = rememberCoroutineScope()
    val sb = sbColors()

    BackHandler(drawerState.isOpen) {
        scope.launch { drawerState.close() }
    }
    BackHandler(!drawerState.isOpen && activeTab != SbHomeTab.Sessions) {
        activeTab = SbHomeTab.Sessions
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
                onOpenSearch = { activeTab = SbHomeTab.Search },
                onSelectWorkspace = { viewModel.selectWorkspace(it) },
                onOpenThread = { thread ->
                    viewModel.openThread(thread.hostId, thread.threadId, thread.sharedWorkspaceId, thread.title)
                },
                onTogglePin = { hId, tId -> viewModel.togglePinThread(hId, tId) },
                onOpenComputers = { showHostPickerSheet = true },
                onOpenSettings = { activeTab = SbHomeTab.Settings },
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
                    onSelect = { activeTab = it },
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
                        pinnedIds = pinnedIds,
                        isPinned = { hId, tId -> viewModel.isThreadPinned(hId, tId) },
                        onOpenDrawer = { scope.launch { drawerState.open() } },
                        onOpenSearch = { activeTab = SbHomeTab.Search },
                        onOpenNewSession = { showNewSessionSheet = true },
                        onOpenHostPicker = { showHostPickerSheet = true },
                        onOpenPairing = { viewModel.openPairing() },
                        onRefresh = { viewModel.refreshHome() },
                        onLoadMore = { viewModel.loadMoreHomeThreads() },
                        onReconnect = { currentHost?.let { viewModel.reconnectHost(it.hostId) } },
                        onSelectWorkspace = { viewModel.selectWorkspace(it) },
                        onSelectHarness = { viewModel.selectHarnessFilter(it) },
                        onSelectBoardMode = { viewModel.selectHomeBoardMode(it) },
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
                        recentMainRows = homeState.indexRows,
                        workspaces = homeState.workspaces,
                        availableHarnesses = remember(homeState.capabilities, homeState.indexRows) {
                            (homeState.capabilities?.harnesses.orEmpty() + homeState.indexRows.map { it.summary.harness }).distinct()
                        },
                        history = searchHistory,
                        onQueryChange = { viewModel.updateSearchQuery(it) },
                        onSelectHarness = { viewModel.updateSearchFilters(harness = it) },
                        onSelectWorkspace = { viewModel.updateSearchFilters(workspaceId = it) },
                        onRememberSearch = { viewModel.rememberSearch(it) },
                        onClearHistory = { viewModel.clearSearchHistory() },
                        onOpenThread = { thread ->
                            viewModel.openThread(thread.hostId, thread.threadId, thread.sharedWorkspaceId, thread.title)
                        },
                        onCancel = {
                            viewModel.clearSearchFilters()
                            activeTab = SbHomeTab.Sessions
                        },
                    )
                    SbHomeTab.Settings -> SettingsTabScreen(
                        hosts = hosts,
                        currentHost = currentHost,
                        currentStatus = currentStatus,
                        themePreference = themePref,
                        savedDownloadsCount = savedDownloadsCount,
                        isLegacyHost = homeState.isLegacyHost,
                        onSelectTheme = { viewModel.setThemePreference(it) },
                        onOpenDrawer = { scope.launch { drawerState.open() } },
                        onOpenHosts = { activeTab = SbHomeTab.Hosts },
                        onAddHost = { viewModel.openPairing() },
                        onReconnect = { currentHost?.let { viewModel.reconnectHost(it.hostId) } },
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
    pinnedIds: Set<String>,
    isPinned: (hostId: String, threadId: String) -> Boolean,
    onOpenDrawer: () -> Unit,
    onOpenSearch: () -> Unit,
    onOpenNewSession: () -> Unit,
    onOpenHostPicker: () -> Unit,
    onOpenPairing: () -> Unit,
    onRefresh: () -> Unit,
    onLoadMore: () -> Unit,
    onReconnect: () -> Unit,
    onSelectWorkspace: (String?) -> Unit,
    onSelectHarness: (String?) -> Unit,
    onSelectBoardMode: (HomeBoardMode) -> Unit,
    onResetFilters: () -> Unit,
    onTogglePin: (hostId: String, threadId: String) -> Unit,
    onStopThread: (RemoteThreadSummary) -> Unit,
    onOpenThread: (RemoteThreadSummary) -> Unit,
) {
    val sb = sbColors()
    var boardScope by remember { mutableStateOf(BoardScope.All) }
    var showFilterSheet by remember { mutableStateOf(false) }
    var revealedKey by remember { mutableStateOf<String?>(null) }
    var moreMenu by remember { mutableStateOf(false) }
    var pulled by remember { mutableStateOf(false) }

    LaunchedEffect(pulled, homeState.isRefreshing) {
        if (pulled && !homeState.isRefreshing) pulled = false
    }

    val listState = rememberLazyListState()
    LaunchedEffect(listState) {
        snapshotFlow { listState.firstVisibleItemIndex to listState.firstVisibleItemScrollOffset }
            .collect { revealedKey = null }
    }
    LaunchedEffect(boardScope, homeState.boardMode) { revealedKey = null }

    val wsById = remember(homeState.workspaces) {
        homeState.workspaces.associateBy { it.sharedWorkspaceId }
    }

    val pinnedRows = remember(homeState.indexRows, pinnedIds) {
        homeState.indexRows.filter { isPinned(it.summary.hostId, it.summary.threadId) }
    }

    val runningCount = remember(homeState.indexRows) {
        homeState.indexRows.count { it.hasAnyRunning }
    }

    // Attention scope consumes the dedicated `view=attention` list so hidden child/automation
    // pending approvals and questions are ALWAYS visible directly!
    val visibleRows = remember(homeState.indexRows, homeState.attentionRows, boardScope) {
        when (boardScope) {
            BoardScope.All -> homeState.indexRows
            BoardScope.Running -> homeState.indexRows.filter { it.hasAnyRunning }
            BoardScope.Attention -> {
                if (homeState.attentionRows.isNotEmpty()) homeState.attentionRows
                else homeState.indexRows.filter { it.hasAnyAttention }
            }
        }
    }

    val hasActiveFilters = homeState.selectedWorkspaceId != null ||
        homeState.selectedHarness != null ||
        homeState.boardMode != HomeBoardMode.MAIN
    val hostDisconnected = currentHost != null && currentStatus != null && !currentStatus.connected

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
        // 1:1 with `.appbar` in android-v2-design-demo.html
        Surface(color = sb.panel) {
            Column(Modifier.statusBarsPadding()) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(50.dp)
                        .padding(horizontal = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    IconButton(onClick = onOpenDrawer, modifier = Modifier.size(36.dp)) {
                        Icon(Icons.Rounded.Menu, contentDescription = "打开侧边栏", modifier = Modifier.size(20.dp), tint = sb.text)
                    }
                    Column(
                        modifier = Modifier
                            .weight(1f)
                            .clickable(onClick = onOpenHostPicker)
                            .padding(horizontal = 4.dp),
                    ) {
                        Text(
                            text = "薛定谔的魔盒",
                            fontSize = 16.sp,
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
                                color = sb.textMuted,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                    IconButton(onClick = onOpenSearch, modifier = Modifier.size(36.dp)) {
                        Icon(Icons.Rounded.Search, contentDescription = "搜索会话", modifier = Modifier.size(19.dp), tint = sb.text)
                    }
                    IconButton(
                        onClick = onOpenNewSession,
                        enabled = homeState.capabilities?.canCreateThread != false && homeState.workspaces.isNotEmpty(),
                        modifier = Modifier.size(36.dp),
                    ) {
                        Icon(
                            Icons.Rounded.Add,
                            contentDescription = "新建主会话",
                            modifier = Modifier.size(20.dp),
                            tint = if (homeState.capabilities?.canCreateThread != false && homeState.workspaces.isNotEmpty()) sb.text else sb.textGhost,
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
            isRefreshing = pulled && homeState.isRefreshing,
            onRefresh = {
                pulled = true
                onRefresh()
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
                if (pinnedRows.isNotEmpty() && boardScope == BoardScope.All) {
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
                        allCount = homeState.indexRows.size,
                        runningCount = runningCount,
                        attentionCount = homeState.attentionThreadCount,
                        boardMode = homeState.boardMode,
                        automationCount = homeState.automationCount,
                        unclassifiedCount = homeState.unclassifiedCount,
                        filterActive = hasActiveFilters,
                        onOpenFilters = {
                            revealedKey = null
                            showFilterSheet = true
                        },
                        onSelectScope = { boardScope = it },
                    )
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
                                text = "旧版主机兼容模式 · 仅对已加载会话做基础降噪，完整子会话与原件读取需升级桌面端",
                                fontSize = 11.5.sp,
                                lineHeight = 16.sp,
                                color = sb.accentInk,
                            )
                        }
                        Box(Modifier.fillMaxWidth().height(1.dp).background(sb.wishBorder))
                    }
                }

                homeState.errorMessage?.let { err ->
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
                            TextButton(onClick = onRefresh) {
                                Text("重试", fontSize = 12.5.sp, color = sb.accentInk, fontWeight = FontWeight.SemiBold)
                            }
                        }
                    }
                }

                if (homeState.isRefreshing && visibleRows.isEmpty()) {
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
                                    BoardScope.Running -> "当前没有运行中的主会话或子会话"
                                    BoardScope.Attention -> "当前没有待审批或待回答的会话"
                                    BoardScope.All -> when (homeState.boardMode) {
                                        HomeBoardMode.MAIN -> "暂无顶层主会话"
                                        else -> "「${homeState.boardMode.label}」下暂无会话"
                                    }
                                },
                                fontSize = 14.5.sp,
                                color = sb.textMuted,
                                textAlign = TextAlign.Center,
                            )
                            if (homeState.boardMode != HomeBoardMode.MAIN || hasActiveFilters) {
                                TextButton(onClick = onResetFilters) {
                                    Text("恢复默认主会话视图", color = sb.accentInk, fontSize = 13.5.sp, fontWeight = FontWeight.SemiBold)
                                }
                            } else if (boardScope == BoardScope.All && homeState.workspaces.isNotEmpty()) {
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
                            onStop = if (thread.state.isRunning) {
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
                                showOriginBadge = boardScope == BoardScope.Attention || homeState.boardMode != HomeBoardMode.MAIN,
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

                    if (homeState.hasMore && boardScope == BoardScope.All) {
                        item("load-more") {
                            Box(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(vertical = 12.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                if (homeState.isLoadingMore) {
                                    DeliveryLoadingMark(18)
                                } else {
                                    TextButton(onClick = onLoadMore) {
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
            harnesses = remember(homeState.indexRows, homeState.capabilities) {
                (homeState.capabilities?.harnesses.orEmpty() + homeState.indexRows.map { it.summary.harness }).distinct()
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
    scope: BoardScope,
    allCount: Int,
    runningCount: Int,
    attentionCount: Int,
    boardMode: HomeBoardMode,
    automationCount: Int,
    unclassifiedCount: Int,
    filterActive: Boolean,
    onOpenFilters: () -> Unit,
    onSelectScope: (BoardScope) -> Unit,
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
                BoardScope.entries.forEach { option ->
                    val selected = option == scope
                    val count = when (option) {
                        BoardScope.All -> allCount
                        BoardScope.Running -> runningCount
                        BoardScope.Attention -> attentionCount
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

            // Restrained denoise / view mode trigger pill
            val collapsedCount = automationCount + unclassifiedCount
            val hintText = when {
                boardMode != HomeBoardMode.MAIN -> boardMode.label
                collapsedCount > 0 -> "仅主会话 · 折叠 $collapsedCount"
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
                            fontSize = 11.5.sp,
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
 * 1:1 with Tab 4 (`tab-body-settings`) in `android-v2-design-demo.html`:
 * Theme polarity switcher (System / Dark Graphite Amber / Light Warm Plaster) with live token swatches,
 * Download directory & count card, Denoise policy card, and Paired Hosts / Keepalive cards.
 */
@Composable
private fun SettingsTabScreen(
    hosts: List<PairedHostRecord>,
    currentHost: PairedHostRecord?,
    currentStatus: HostConnectionStatus?,
    themePreference: SbThemePreference,
    savedDownloadsCount: Int,
    isLegacyHost: Boolean,
    onSelectTheme: (SbThemePreference) -> Unit,
    onOpenDrawer: () -> Unit,
    onOpenHosts: () -> Unit,
    onAddHost: () -> Unit,
    onReconnect: () -> Unit,
) {
    val sb = sbColors()
    val isDark = sbIsDark()
    val trackShape = RoundedCornerShape(8.dp)
    val btnShape = RoundedCornerShape(6.dp)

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
                        .height(50.dp)
                        .padding(horizontal = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    IconButton(onClick = onOpenDrawer, modifier = Modifier.size(36.dp)) {
                        Icon(Icons.Rounded.Menu, contentDescription = "菜单", modifier = Modifier.size(20.dp), tint = sb.text)
                    }
                    Column(Modifier.weight(1f)) {
                        Text("设置", fontSize = 16.sp, fontWeight = FontWeight.SemiBold, color = sb.text)
                        Text(
                            text = if (isDark) "深色 · 石墨暖珀 (#191a1d / #f2bb7c)" else "浅色 · 温润纸灰 (#e3e0d9 / #77400d)",
                            fontSize = 11.5.sp,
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
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Text(
                        text = "界面主题极性",
                        fontSize = 14.5.sp,
                        fontWeight = FontWeight.Medium,
                        color = sb.text,
                    )
                    // 3-way segmented theme selector: 跟随系统 / 深色 / 浅色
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

                    // 4 authentic v7.2 token swatches
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        val swatches = if (isDark) {
                            listOf("bg" to "#191a1d", "panel" to "#1e1f22", "brand" to "#f2bb7c", "run" to "#91bce7")
                        } else {
                            listOf("bg" to "#e3e0d9", "panel" to "#eeece6", "brand" to "#77400d", "run" to "#2f5080")
                        }
                        val colors = listOf(sb.bg, sb.panel, sb.brand, sb.sigRun)
                        swatches.forEachIndexed { i, (name, hex) ->
                            Column(
                                modifier = Modifier
                                    .weight(1f)
                                    .clip(RoundedCornerShape(6.dp))
                                    .background(sb.bg)
                                    .border(1.dp, sb.line, RoundedCornerShape(6.dp))
                                    .padding(6.dp),
                                verticalArrangement = Arrangement.spacedBy(3.dp),
                            ) {
                                Box(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .height(14.dp)
                                        .clip(RoundedCornerShape(3.dp))
                                        .background(colors[i])
                                        .border(1.dp, sb.line, RoundedCornerShape(3.dp)),
                                )
                                Text(name, fontSize = 10.sp, fontFamily = FontFamily.Monospace, fontWeight = FontWeight.SemiBold, color = sb.text)
                                Text(hex, fontSize = 9.5.sp, fontFamily = FontFamily.Monospace, color = sb.textFaint)
                            }
                        }
                    }
                }
            }

            SectionLabel(title = "文件落盘与列表降噪", top = 4)
            InsetCard {
                SettingsCardRow(
                    icon = Icons.Rounded.FolderOpen,
                    title = "默认本地保存目录",
                    subtitle = "/storage/emulated/0/Download/SchrodingerBox/",
                    trailing = {
                        SbEngineTag(
                            text = "已存 $savedDownloadsCount 份",
                            textColor = sb.good,
                            backgroundColor = sb.goodSoft,
                            borderColor = sb.line,
                        )
                    },
                )
                HorizontalDivider(Modifier.padding(start = 50.dp), thickness = 1.dp, color = sb.lineSubtle)
                SettingsCardRow(
                    icon = Icons.Rounded.Tune,
                    title = "首页列表降噪策略",
                    subtitle = if (isLegacyHost) {
                        "兼容模式：旧版桌面端未宣告 thread_index_v1，仅对已加载会话做基础过滤"
                    } else {
                        "已开启：仅展示用户主动发起的顶层主会话，派生子会话与定时任务收拢至二级面板"
                    },
                )
            }

            SectionLabel(title = "桌面端主机与保活连接", top = 4)
            InsetCard {
                SettingsCardRow(
                    icon = Icons.Rounded.Computer,
                    title = "主机连接",
                    subtitle = currentHost?.let { host ->
                        val stateText = if (currentStatus?.connected == true) "已连接" else "未连接"
                        "${host.displayName} · $stateText（共 ${hosts.size} 台）"
                    } ?: "未配对主机",
                    trailing = {
                        Icon(
                            Icons.AutoMirrored.Rounded.KeyboardArrowRight,
                            contentDescription = null,
                            modifier = Modifier.size(18.dp),
                            tint = sb.textFaint,
                        )
                    },
                    action = onOpenHosts,
                )
                HorizontalDivider(Modifier.padding(start = 50.dp), thickness = 1.dp, color = sb.lineSubtle)
                SettingsCardRow(
                    icon = Icons.Rounded.QrCodeScanner,
                    title = "扫码添加新主机",
                    trailing = {
                        Icon(
                            Icons.AutoMirrored.Rounded.KeyboardArrowRight,
                            contentDescription = null,
                            modifier = Modifier.size(18.dp),
                            tint = sb.textFaint,
                        )
                    },
                    action = onAddHost,
                )
                if (currentHost != null) {
                    HorizontalDivider(Modifier.padding(start = 50.dp), thickness = 1.dp, color = sb.lineSubtle)
                    SettingsCardRow(
                        icon = Icons.Rounded.Refresh,
                        title = "立即重连当前主机",
                        action = onReconnect,
                    )
                }
            }

            InsetCard {
                SettingsCardRow(
                    icon = Icons.Rounded.NotificationsActive,
                    title = "后台保活与推送通知",
                    subtitle = "前台服务保持 mTLS / WSS 中继连接，子会话待审批与提问通知直达对应线程",
                )
                HorizontalDivider(Modifier.padding(start = 50.dp), thickness = 1.dp, color = sb.lineSubtle)
                SettingsCardRow(
                    icon = Icons.Rounded.Info,
                    title = "关于薛定谔的魔盒",
                    subtitle = "SchrodingerBox Mobile v2 · mTLS 端到端加密控制端",
                )
            }

            Spacer(Modifier.height(16.dp))
        }
    }
}
