@file:OptIn(
    androidx.compose.material3.ExperimentalMaterial3Api::class,
    androidx.compose.foundation.ExperimentalFoundationApi::class,
)

package com.schrodingerbox.mobile.ui

import androidx.activity.compose.BackHandler
import androidx.compose.animation.core.AnimationSpec
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.animateIntAsState
import androidx.compose.animation.core.snap
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.isSystemInDarkTheme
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
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.requiredWidth
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.Computer
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.FilterList
import androidx.compose.material.icons.rounded.Info
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material.icons.rounded.KeyboardArrowUp
import androidx.compose.material.icons.rounded.Menu
import androidx.compose.material.icons.rounded.MoreHoriz
import androidx.compose.material.icons.rounded.NotificationsActive
import androidx.compose.material.icons.rounded.PushPin
import androidx.compose.material.icons.rounded.QrCodeScanner
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material3.CenterAlignedTopAppBar
import androidx.compose.material3.DrawerValue
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalNavigationDrawer
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.material3.rememberDrawerState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInParent
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.schrodingerbox.mobile.HomeUiState
import com.schrodingerbox.mobile.SbViewModel
import com.schrodingerbox.mobile.data.HostConnectionStatus
import com.schrodingerbox.mobile.data.PairedHostRecord
import com.schrodingerbox.mobile.data.RemoteSharedWorkspaceInfo
import com.schrodingerbox.mobile.data.RemoteThreadSummary
import com.schrodingerbox.mobile.data.ThreadRunState
import com.schrodingerbox.mobile.ui.theme.SbStyle
import com.schrodingerbox.mobile.ui.theme.chatBorder
import com.schrodingerbox.mobile.ui.theme.chatSecondary
import com.schrodingerbox.mobile.ui.theme.settingsCanvas
import kotlinx.coroutines.launch
import kotlin.math.roundToInt

private enum class BoardScope(val label: String) {
    All("全部"),
    Running("进行中"),
    Attention("待处理"),
}

private object BoardLayout {
    const val PINNED_ROW_HEIGHT = 72
    const val HORIZONTAL_INSET = 16
    const val AGENT_SIZE = 14
    const val TITLE_LINE_HEIGHT = 22
    const val LINE_SPACING = 6
}

/**
 * 1:1 parity with dudu Home.kt + BoardFilter.kt + BoardRows.kt + Settings.kt:
 * ModalNavigationDrawer + 4-tab flat bottom bar + Sessions board / Hosts / Search / Settings.
 */
@Composable
fun HomeScreen(viewModel: SbViewModel) {
    val hosts by viewModel.hosts.collectAsState()
    val selectedHostId by viewModel.selectedHostId.collectAsState()
    val hostStatuses by viewModel.hostStatuses.collectAsState()
    val homeState by viewModel.homeState.collectAsState()
    val pinnedIds by viewModel.pinnedThreadIds.collectAsState()
    val searchHistory by viewModel.searchHistory.collectAsState()

    val currentHost = hosts.firstOrNull { it.hostId == selectedHostId } ?: hosts.firstOrNull()
    val currentStatus = currentHost?.let { hostStatuses[it.hostId] }

    var activeTab by remember { mutableStateOf(SbHomeTab.Sessions) }
    var showNewSessionSheet by remember { mutableStateOf(false) }
    var showHostPickerSheet by remember { mutableStateOf(false) }

    val drawerState = rememberDrawerState(DrawerValue.Closed)
    val scope = rememberCoroutineScope()

    BackHandler(drawerState.isOpen) {
        scope.launch { drawerState.close() }
    }
    BackHandler(!drawerState.isOpen && activeTab != SbHomeTab.Sessions) {
        activeTab = SbHomeTab.Sessions
    }

    val attentionCount = remember(homeState.threads) {
        homeState.threads.count { it.pendingInteractionCount > 0 || it.state is ThreadRunState.NeedsAttention }
    }
    val offlineHostCount = remember(hosts, hostStatuses) {
        if (hosts.isEmpty()) 0
        else hosts.count { host -> hostStatuses[host.hostId]?.connected == false }
    }

    ModalNavigationDrawer(
        drawerState = drawerState,
        drawerContent = {
            SbSidebar(
                currentHost = currentHost,
                homeState = homeState,
                pinnedIds = pinnedIds,
                onNewSession = { showNewSessionSheet = true },
                onOpenSearch = { activeTab = SbHomeTab.Search },
                onSelectWorkspace = { viewModel.selectWorkspace(it) },
                onOpenThread = { thread ->
                    viewModel.openThread(thread.hostId, thread.threadId, thread.sharedWorkspaceId)
                },
                onTogglePin = { viewModel.togglePinThread(it) },
                onOpenComputers = { showHostPickerSheet = true },
                onOpenSettings = { activeTab = SbHomeTab.Settings },
                onClose = { scope.launch { drawerState.close() } },
            )
        },
    ) {
        Scaffold(
            containerColor = MaterialTheme.colorScheme.surface,
            contentWindowInsets = WindowInsets(0),
            bottomBar = {
                HomeTabBar(
                    selection = activeTab,
                    attentionCount = attentionCount,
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
                        onOpenDrawer = { scope.launch { drawerState.open() } },
                        onOpenSearch = { activeTab = SbHomeTab.Search },
                        onOpenNewSession = { showNewSessionSheet = true },
                        onOpenHostPicker = { showHostPickerSheet = true },
                        onOpenPairing = { viewModel.openPairing() },
                        onRefresh = { viewModel.refreshHome() },
                        onReconnect = { currentHost?.let { viewModel.reconnectHost(it.hostId) } },
                        onSelectWorkspace = { viewModel.selectWorkspace(it) },
                        onTogglePin = { viewModel.togglePinThread(it) },
                        onStopThread = { thread ->
                            viewModel.stopThreadById(thread.hostId, thread.threadId, thread.sharedWorkspaceId)
                        },
                        onOpenThread = { thread ->
                            viewModel.openThread(thread.hostId, thread.threadId, thread.sharedWorkspaceId)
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
                        query = homeState.searchQuery,
                        threads = homeState.threads,
                        workspaces = homeState.workspaces,
                        history = searchHistory,
                        onQueryChange = { viewModel.updateSearchQuery(it) },
                        onRememberSearch = { viewModel.rememberSearch(it) },
                        onClearHistory = { viewModel.clearSearchHistory() },
                        onOpenThread = { thread ->
                            viewModel.openThread(thread.hostId, thread.threadId, thread.sharedWorkspaceId)
                        },
                        onCancel = { activeTab = SbHomeTab.Sessions },
                    )
                    SbHomeTab.Settings -> SettingsTabScreen(
                        hosts = hosts,
                        currentHost = currentHost,
                        currentStatus = currentStatus,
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
    onOpenDrawer: () -> Unit,
    onOpenSearch: () -> Unit,
    onOpenNewSession: () -> Unit,
    onOpenHostPicker: () -> Unit,
    onOpenPairing: () -> Unit,
    onRefresh: () -> Unit,
    onReconnect: () -> Unit,
    onSelectWorkspace: (String?) -> Unit,
    onTogglePin: (String) -> Unit,
    onStopThread: (RemoteThreadSummary) -> Unit,
    onOpenThread: (RemoteThreadSummary) -> Unit,
) {
    var boardScope by remember { mutableStateOf(BoardScope.All) }
    var harnessFilter by remember { mutableStateOf<String?>(null) }
    var showFilterSheet by remember { mutableStateOf(false) }
    var pinsExpanded by remember { mutableStateOf(false) }
    var revealedId by remember { mutableStateOf<String?>(null) }
    var moreMenu by remember { mutableStateOf(false) }
    var pulled by remember { mutableStateOf(false) }

    LaunchedEffect(pulled, homeState.isRefreshing) {
        if (pulled && !homeState.isRefreshing) pulled = false
    }

    val listState = rememberLazyListState()
    LaunchedEffect(listState) {
        snapshotFlow { listState.firstVisibleItemIndex to listState.firstVisibleItemScrollOffset }
            .collect { revealedId = null }
    }
    LaunchedEffect(boardScope) { revealedId = null }

    val wsById = remember(homeState.workspaces) {
        homeState.workspaces.associateBy { it.sharedWorkspaceId }
    }

    val pinnedThreads = remember(homeState.threads, pinnedIds) {
        homeState.threads.filter { it.threadId in pinnedIds }
    }

    val visibleThreads = remember(homeState.threads, boardScope, harnessFilter) {
        homeState.threads.filter { t ->
            val matchScope = when (boardScope) {
                BoardScope.All -> true
                BoardScope.Running -> t.state.isRunning
                BoardScope.Attention -> t.pendingInteractionCount > 0 || t.state is ThreadRunState.NeedsAttention
            }
            val matchHarness = harnessFilter == null || t.harness.equals(harnessFilter, ignoreCase = true)
            matchScope && matchHarness
        }
    }

    val hasActiveFilters = homeState.selectedWorkspaceId != null || harnessFilter != null
    val hostDisconnected = currentHost != null && currentStatus != null && !currentStatus.connected

    Scaffold(
        containerColor = MaterialTheme.colorScheme.surface,
        topBar = {
            CenterAlignedTopAppBar(
                navigationIcon = {
                    IconButton(onClick = onOpenDrawer) {
                        Icon(Icons.Rounded.Menu, contentDescription = "打开侧边栏", modifier = Modifier.size(22.dp))
                    }
                },
                colors = TopAppBarDefaults.centerAlignedTopAppBarColors(
                    containerColor = MaterialTheme.colorScheme.surface,
                ),
                title = {},
                actions = {
                    IconButton(onClick = onOpenSearch) {
                        Icon(Icons.Rounded.Search, contentDescription = "搜索", modifier = Modifier.size(22.dp))
                    }
                    Box {
                        IconButton(onClick = { revealedId = null; moreMenu = true }) {
                            Icon(Icons.Rounded.MoreHoriz, contentDescription = "更多", modifier = Modifier.size(22.dp))
                        }
                        DropdownMenu(expanded = moreMenu, onDismissRequest = { moreMenu = false }) {
                            DropdownMenuItem(
                                text = { Text("新建会话") },
                                leadingIcon = { Icon(Icons.Rounded.Add, null, Modifier.size(18.dp)) },
                                enabled = homeState.capabilities?.canCreateThread != false && homeState.workspaces.isNotEmpty(),
                                onClick = {
                                    moreMenu = false
                                    onOpenNewSession()
                                },
                            )
                            DropdownMenuItem(
                                text = { Text("切换主机") },
                                leadingIcon = { Icon(Icons.Rounded.Computer, null, Modifier.size(18.dp)) },
                                onClick = {
                                    moreMenu = false
                                    onOpenHostPicker()
                                },
                            )
                            DropdownMenuItem(
                                text = { Text("扫码添加主机") },
                                leadingIcon = { Icon(Icons.Rounded.QrCodeScanner, null, Modifier.size(18.dp)) },
                                onClick = {
                                    moreMenu = false
                                    onOpenPairing()
                                },
                            )
                            DropdownMenuItem(
                                text = { Text("刷新列表") },
                                leadingIcon = { Icon(Icons.Rounded.Refresh, null, Modifier.size(18.dp)) },
                                onClick = {
                                    moreMenu = false
                                    onRefresh()
                                },
                            )
                        }
                    }
                },
            )
        },
    ) { insets ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(insets),
        ) {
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
                    if (pinnedThreads.isNotEmpty()) {
                        item("pins") {
                            BoardPinnedShelf(
                                entries = pinnedThreads,
                                expanded = pinsExpanded,
                                onToggleExpand = { pinsExpanded = !pinsExpanded },
                                onOpenThread = {
                                    revealedId = null
                                    onOpenThread(it)
                                },
                                onUnpin = { onTogglePin(it.threadId) },
                            )
                        }
                    }

                    item("filters") {
                        BoardFilterBar(
                            scope = boardScope,
                            filterActive = hasActiveFilters,
                            onOpenFilters = {
                                revealedId = null
                                showFilterSheet = true
                            },
                            onSelectScope = { boardScope = it },
                        )
                    }

                    homeState.errorMessage?.let { err ->
                        item("error") {
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(horizontal = 16.dp, vertical = 8.dp)
                                    .clip(RoundedCornerShape(12.dp))
                                    .background(MaterialTheme.colorScheme.error.copy(alpha = 0.08f))
                                    .padding(horizontal = 14.dp, vertical = 10.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                Text(
                                    text = err,
                                    modifier = Modifier.weight(1f),
                                    fontSize = 13.sp,
                                    color = MaterialTheme.colorScheme.error,
                                )
                                TextButton(onClick = onRefresh) {
                                    Text("重试", fontSize = 13.sp, color = SbStyle.BrandBlue)
                                }
                            }
                        }
                    }

                    if (homeState.isRefreshing && homeState.threads.isEmpty()) {
                        item("loading") {
                            Box(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(top = 80.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                DeliveryLoadingMark(22)
                            }
                        }
                    } else if (visibleThreads.isEmpty()) {
                        item("empty") {
                            Column(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(horizontal = 24.dp, vertical = 72.dp),
                                horizontalAlignment = Alignment.CenterHorizontally,
                                verticalArrangement = Arrangement.spacedBy(10.dp),
                            ) {
                                Text(
                                    text = when (boardScope) {
                                        BoardScope.Running -> "当前没有运行中的会话"
                                        BoardScope.Attention -> "当前没有待审批的会话"
                                        BoardScope.All -> "暂无会话"
                                    },
                                    fontSize = 15.sp,
                                    color = chatSecondary(),
                                    textAlign = TextAlign.Center,
                                )
                                if (boardScope == BoardScope.All && homeState.workspaces.isNotEmpty()) {
                                    TextButton(onClick = onOpenNewSession) {
                                        Text("新建第一个会话", color = SbStyle.BrandBlue, fontSize = 14.sp)
                                    }
                                }
                            }
                        }
                    } else {
                        items(visibleThreads, key = { it.threadId }) { thread ->
                            val isPinned = thread.threadId in pinnedIds
                            HomeSwipeRow(
                                thread = thread,
                                pinned = isPinned,
                                enabled = true,
                                onPinToggle = { onTogglePin(thread.threadId) },
                                onStop = if (thread.state.isRunning) {
                                    { onStopThread(thread) }
                                } else null,
                                revealed = revealedId == thread.threadId,
                                onReveal = { open ->
                                    if (open) revealedId = thread.threadId
                                    else if (revealedId == thread.threadId) revealedId = null
                                },
                            ) { closeSwipe ->
                                Surface(color = MaterialTheme.colorScheme.surface) {
                                    ConversationRow(
                                        thread = thread,
                                        workspaceName = wsById[thread.sharedWorkspaceId]?.name,
                                        onClick = {
                                            if (!closeSwipe()) {
                                                revealedId = null
                                                onOpenThread(thread)
                                            }
                                        },
                                        onLongClick = { onTogglePin(thread.threadId) },
                                    )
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
            harnesses = remember(homeState.threads, homeState.capabilities) {
                (homeState.capabilities?.harnesses.orEmpty() + homeState.threads.map { it.harness }).distinct()
            },
            selectedHarness = harnessFilter,
            onSelectWorkspace = onSelectWorkspace,
            onSelectHarness = { harnessFilter = it },
            onReset = {
                onSelectWorkspace(null)
                harnessFilter = null
            },
            onDismiss = { showFilterSheet = false },
        )
    }
}

@Composable
private fun BoardConnectionNotice(hostName: String, onClick: () -> Unit) {
    val dark = isSystemInDarkTheme()
    Surface(
        onClick = onClick,
        modifier = Modifier
            .fillMaxWidth()
            .height(40.dp),
        color = if (dark) MaterialTheme.colorScheme.errorContainer else SbStyle.DisconnectBannerLight,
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
                modifier = Modifier.size(18.dp),
                tint = MaterialTheme.colorScheme.error,
            )
            Spacer(Modifier.width(12.dp))
            Text(
                text = "$hostName 未连接，点此重连",
                modifier = Modifier.weight(1f),
                fontSize = 14.sp,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                color = if (dark) MaterialTheme.colorScheme.onErrorContainer else MaterialTheme.colorScheme.onSurface,
            )
            DeliveryLoadingMark(14)
        }
    }
}

/**
 * 1:1 parity with dudu BoardFilter.kt:
 * 32dp circular filter button + #EFF0F2 track with smoothly sliding white pill.
 */
@Composable
private fun BoardFilterBar(
    scope: BoardScope,
    filterActive: Boolean,
    onOpenFilters: () -> Unit,
    onSelectScope: (BoardScope) -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    val dark = isSystemInDarkTheme()
    val track = if (dark) colors.surfaceContainerHighest else SbStyle.ScopeTrackLight
    val density = LocalDensity.current
    val places = remember { mutableStateMapOf<BoardScope, Pair<Int, Int>>() }
    val place = places[scope]
    var placed by remember { mutableStateOf(false) }
    val move: AnimationSpec<Int> = if (placed) tween(300, easing = FastOutSlowInEasing) else snap()
    val pillX by animateIntAsState(place?.first ?: 0, move, label = "scope-pill-x")
    val pillWidth by animateIntAsState(place?.second ?: 0, move, label = "scope-pill-width")
    val pillInset = with(density) { 2.dp.roundToPx() }
    LaunchedEffect(place) { if (place != null) placed = true }

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 50.dp)
            .padding(start = 8.dp, end = 16.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        IconButton(onClick = onOpenFilters, modifier = Modifier.size(48.dp)) {
            Box(
                modifier = Modifier
                    .size(32.dp)
                    .background(
                        if (filterActive) colors.secondaryContainer
                        else if (dark) colors.surfaceContainerHigh else track,
                        CircleShape,
                    ),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    Icons.Rounded.FilterList,
                    contentDescription = "筛选",
                    modifier = Modifier.size(18.dp),
                    tint = if (filterActive) colors.onSecondaryContainer
                    else if (dark) colors.onSurfaceVariant else SbStyle.ScopeInkLight,
                )
            }
        }

        Row(
            modifier = Modifier
                .horizontalScroll(rememberScrollState())
                .selectableGroup(),
        ) {
            Box {
                Box(
                    modifier = Modifier
                        .matchParentSize()
                        .padding(vertical = 8.dp)
                        .clip(CircleShape)
                        .background(track),
                ) {
                    if (place != null) {
                        Box(
                            modifier = Modifier
                                .align(Alignment.CenterStart)
                                .offset { IntOffset(pillX + pillInset, 0) }
                                .width(with(density) { pillWidth.toDp() })
                                .height(28.dp)
                                .then(
                                    if (dark) {
                                        Modifier.border(1.dp, colors.outline, CircleShape)
                                    } else {
                                        Modifier.shadow(
                                            elevation = 3.dp,
                                            shape = CircleShape,
                                            ambientColor = Color.Black.copy(alpha = 0.08f),
                                            spotColor = Color.Black.copy(alpha = 0.08f),
                                        )
                                    }
                                )
                                .background(colors.surface, CircleShape),
                        )
                    }
                }
                Box(Modifier.padding(horizontal = 2.dp)) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        for (option in BoardScope.entries) {
                            val selected = option == scope
                            Box(
                                modifier = Modifier
                                    .widthIn(min = 44.dp)
                                    .heightIn(min = 48.dp)
                                    .onGloballyPositioned {
                                        places[option] = it.positionInParent().x.roundToInt() to it.size.width
                                    }
                                    .clip(CircleShape)
                                    .selectable(
                                        selected = selected,
                                        interactionSource = remember(option) { MutableInteractionSource() },
                                        indication = null,
                                        role = Role.Tab,
                                        onClick = { onSelectScope(option) },
                                    ),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(
                                    text = option.label,
                                    modifier = Modifier.padding(horizontal = 13.dp, vertical = 8.dp),
                                    fontSize = 13.sp,
                                    maxLines = 1,
                                    color = if (dark) colors.onSurfaceVariant else SbStyle.ScopeInkLight,
                                    fontWeight = FontWeight.Normal,
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}

/**
 * 1:1 parity with dudu BoardPinnedShelf (7-column compact pinned shelf).
 */
@Composable
private fun BoardPinnedShelf(
    entries: List<RemoteThreadSummary>,
    expanded: Boolean,
    onToggleExpand: () -> Unit,
    onOpenThread: (RemoteThreadSummary) -> Unit,
    onUnpin: (RemoteThreadSummary) -> Unit,
) {
    val overflow = entries.size > 7
    val slots = if (overflow) (if (expanded) entries.size + 1 else 7) else entries.size
    val rows = (slots + 6) / 7
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = BoardLayout.HORIZONTAL_INSET.dp)
            .padding(top = 8.dp),
    ) {
        for (row in 0 until rows) {
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                for (column in 0 until 7) {
                    val index = row * 7 + column
                    Box(
                        modifier = Modifier
                            .width(40.dp)
                            .height(BoardLayout.PINNED_ROW_HEIGHT.dp),
                        contentAlignment = Alignment.TopCenter,
                    ) {
                        if (overflow && index == 6) {
                            Column(
                                modifier = Modifier
                                    .requiredWidth(54.dp)
                                    .height(BoardLayout.PINNED_ROW_HEIGHT.dp)
                                    .clickable(
                                        interactionSource = remember { MutableInteractionSource() },
                                        indication = null,
                                        onClick = onToggleExpand,
                                    ),
                                horizontalAlignment = Alignment.CenterHorizontally,
                                verticalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                Box(
                                    modifier = Modifier
                                        .size(40.dp)
                                        .background(MaterialTheme.colorScheme.surfaceContainerHigh, CircleShape),
                                    contentAlignment = Alignment.Center,
                                ) {
                                    Icon(
                                        if (expanded) Icons.Rounded.KeyboardArrowUp else Icons.Rounded.KeyboardArrowDown,
                                        contentDescription = if (expanded) "收起" else "展开",
                                        modifier = Modifier.size(20.dp),
                                        tint = chatSecondary(),
                                    )
                                }
                                Text(
                                    text = if (expanded) "收起" else "展开",
                                    fontSize = 11.5.sp,
                                    maxLines = 1,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                        } else {
                            val itemIdx = if (overflow && index > 6) index - 1 else index
                            if (itemIdx < entries.size) {
                                val thread = entries[itemIdx]
                                Column(
                                    modifier = Modifier
                                        .requiredWidth(54.dp)
                                        .height(BoardLayout.PINNED_ROW_HEIGHT.dp)
                                        .combinedClickable(
                                            interactionSource = remember { MutableInteractionSource() },
                                            indication = null,
                                            onClick = { onOpenThread(thread) },
                                            onLongClick = { onUnpin(thread) },
                                        ),
                                    horizontalAlignment = Alignment.CenterHorizontally,
                                    verticalArrangement = Arrangement.spacedBy(8.dp),
                                ) {
                                    TitleAvatar(thread, 40)
                                    Text(
                                        text = thread.title,
                                        fontSize = 11.5.sp,
                                        lineHeight = 14.sp,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/**
 * 1:1 parity with dudu Home.kt ConversationRow:
 * 66dp height, 16dp horizontal inset, 48dp TitleAvatar with status halo,
 * 17sp title + 14sp relative time on top, 14sp preview + workspace chip + 14dp AgentLogo on bottom,
 * flat 6% black pressShade.
 */
@Composable
internal fun ConversationRow(
    thread: RemoteThreadSummary,
    workspaceName: String? = null,
    highlight: String = "",
    onClick: () -> Unit,
    onLongClick: (() -> Unit)? = null,
) {
    val interaction = remember { MutableInteractionSource() }
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    val subtitle = buildString {
        append(thread.state.label())
        if (!thread.modelId.isNullOrBlank()) {
            append(" · ")
            append(thread.modelId)
        }
    }
    val timeText = formatRelativeTime(thread.updatedAtMs, fallback = thread.updatedLabel)

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(66.dp)
            .combinedClickable(
                interactionSource = interaction,
                indication = null,
                onClick = onClick,
                onLongClick = onLongClick,
            )
            .pressShade(interaction)
            .padding(horizontal = BoardLayout.HORIZONTAL_INSET.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        TitleAvatar(thread, 48)
        Spacer(Modifier.width(12.dp))
        Column(
            modifier = Modifier.weight(1f),
            verticalArrangement = Arrangement.spacedBy(BoardLayout.LINE_SPACING.dp),
        ) {
            Row(
                modifier = Modifier.height(BoardLayout.TITLE_LINE_HEIGHT.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = highlightedText(thread.title, highlight),
                    modifier = Modifier.weight(1f),
                    fontSize = 17.sp,
                    lineHeight = 22.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                if (timeText.isNotEmpty()) {
                    Spacer(Modifier.width(8.dp))
                    Text(
                        text = timeText,
                        fontSize = 14.sp,
                        maxLines = 1,
                        color = muted,
                    )
                }
            }
            Row(
                modifier = Modifier.height(20.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text(
                    text = highlightedText(subtitle, highlight),
                    modifier = Modifier.weight(1f),
                    fontSize = 14.sp,
                    lineHeight = 20.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    color = when {
                        thread.pendingInteractionCount > 0 || thread.state is ThreadRunState.NeedsAttention -> SbStyle.AttentionOrange
                        thread.state.isRunning -> SbStyle.BrandBlue
                        else -> muted
                    },
                )
                if (!workspaceName.isNullOrBlank()) {
                    Text(
                        text = workspaceName.take(10),
                        fontSize = 11.sp,
                        lineHeight = 14.sp,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        color = chatSecondary(),
                        modifier = Modifier
                            .border(0.5.dp, chatBorder(), CircleShape)
                            .padding(horizontal = 6.dp, vertical = 1.dp),
                    )
                }
                AgentLogo(thread.harness, BoardLayout.AGENT_SIZE)
            }
        }
    }
}

@Composable
private fun BoardFilterSheet(
    workspaces: List<RemoteSharedWorkspaceInfo>,
    selectedWorkspaceId: String?,
    harnesses: List<String>,
    selectedHarness: String?,
    onSelectWorkspace: (String?) -> Unit,
    onSelectHarness: (String?) -> Unit,
    onReset: () -> Unit,
    onDismiss: () -> Unit,
) {
    SbSheet(dismiss = onDismiss, containerColor = settingsCanvas()) {
        SheetHeader(
            title = "筛选会话",
            dismiss = onDismiss,
            action = {
                if (selectedWorkspaceId != null || selectedHarness != null) {
                    TextButton(onClick = onReset) {
                        Text("重置", color = SbStyle.BrandBlue, fontSize = 14.sp)
                    }
                }
            },
        )
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 18.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            if (workspaces.isNotEmpty()) {
                SectionLabel("工作区", top = 4)
                InsetCard {
                    OptionLine(
                        title = "全部工作区",
                        trailing = if (selectedWorkspaceId == null) {
                            { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = SbStyle.BrandBlue) }
                        } else null,
                        action = { onSelectWorkspace(null) },
                    )
                    workspaces.forEach { ws ->
                        HorizontalDivider(Modifier.padding(start = 16.dp), thickness = 0.5.dp)
                        OptionLine(
                            title = ws.name,
                            trailing = if (selectedWorkspaceId == ws.sharedWorkspaceId) {
                                { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = SbStyle.BrandBlue) }
                            } else null,
                            action = { onSelectWorkspace(ws.sharedWorkspaceId) },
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
                            { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = SbStyle.BrandBlue) }
                        } else null,
                        action = { onSelectHarness(null) },
                    )
                    harnesses.forEach { h ->
                        HorizontalDivider(Modifier.padding(start = 16.dp), thickness = 0.5.dp)
                        OptionLine(
                            title = harnessDisplayName(h),
                            leading = { AgentLogo(h, 20) },
                            trailing = if (selectedHarness.equals(h, ignoreCase = true)) {
                                { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = SbStyle.BrandBlue) }
                            } else null,
                            action = { onSelectHarness(h) },
                        )
                    }
                }
            }
            Spacer(Modifier.height(16.dp))
        }
    }
}

@Composable
private fun SettingsTabScreen(
    hosts: List<PairedHostRecord>,
    currentHost: PairedHostRecord?,
    currentStatus: HostConnectionStatus?,
    onOpenDrawer: () -> Unit,
    onOpenHosts: () -> Unit,
    onAddHost: () -> Unit,
    onReconnect: () -> Unit,
) {
    val canvas = settingsCanvas()
    Scaffold(
        containerColor = canvas,
        topBar = {
            CenterAlignedTopAppBar(
                title = {
                    Text(
                        text = "设置",
                        fontSize = 17.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                },
                colors = TopAppBarDefaults.centerAlignedTopAppBarColors(containerColor = canvas),
                navigationIcon = {
                    IconButton(onClick = onOpenDrawer) {
                        Icon(Icons.Rounded.Menu, contentDescription = "菜单", modifier = Modifier.size(22.dp))
                    }
                },
            )
        },
    ) { insets ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(insets)
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 18.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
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
                            tint = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    },
                    action = onOpenHosts,
                )
                HorizontalDivider(Modifier.padding(start = 56.dp), thickness = 0.5.dp, color = MaterialTheme.colorScheme.outlineVariant)
                SettingsCardRow(
                    icon = Icons.Rounded.QrCodeScanner,
                    title = "扫码添加新主机",
                    trailing = {
                        Icon(
                            Icons.AutoMirrored.Rounded.KeyboardArrowRight,
                            contentDescription = null,
                            modifier = Modifier.size(18.dp),
                            tint = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    },
                    action = onAddHost,
                )
                if (currentHost != null) {
                    HorizontalDivider(Modifier.padding(start = 56.dp), thickness = 0.5.dp, color = MaterialTheme.colorScheme.outlineVariant)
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
                    subtitle = "已通过前台服务保持 WSS 中继长连接，审批与完成通知可直达对应会话",
                )
            }

            InsetCard {
                SettingsCardRow(
                    icon = Icons.Rounded.Info,
                    title = "关于薛定谔的魔盒",
                    subtitle = "SchrodingerBox Mobile · mTLS 端到端加密控制端",
                )
            }
        }
    }
}
