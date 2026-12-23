package com.schrodingerbox.mobile.ui

import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Computer
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.NotificationsActive
import androidx.compose.material.icons.rounded.QrCodeScanner
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.schrodingerbox.mobile.SbViewModel
import com.schrodingerbox.mobile.data.HostConnectionStatus
import com.schrodingerbox.mobile.data.PairedHostRecord
import com.schrodingerbox.mobile.data.RemoteCapabilities
import com.schrodingerbox.mobile.data.RemoteSharedWorkspaceInfo
import com.schrodingerbox.mobile.data.RemoteThreadSummary
import com.schrodingerbox.mobile.data.ThreadRunState
import com.schrodingerbox.mobile.ui.theme.SbStyle

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun HomeScreen(viewModel: SbViewModel) {
    val hosts by viewModel.hosts.collectAsState()
    val selectedHostId by viewModel.selectedHostId.collectAsState()
    val statuses by viewModel.hostStatuses.collectAsState()
    val home by viewModel.homeState.collectAsState()

    var showHostSheet by remember { mutableStateOf(false) }
    var showCreateDialog by remember { mutableStateOf(false) }

    val selectedHost = hosts.firstOrNull { it.hostId == selectedHostId } ?: hosts.firstOrNull()
    val hostStatus = selectedHost?.let { statuses[it.hostId] }

    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text("薛定谔的魔盒", style = MaterialTheme.typography.titleLarge)
                        if (selectedHost != null) {
                            HostStatusCapsule(
                                hostName = selectedHost.displayName,
                                status = hostStatus,
                                onClick = { showHostSheet = true },
                            )
                        }
                    }
                },
                actions = {
                    IconButton(onClick = { viewModel.openPairing() }) {
                        Icon(Icons.Rounded.QrCodeScanner, contentDescription = "配对新主机")
                    }
                },
            )
        },
        floatingActionButton = {
            if (selectedHost != null && home.workspaces.isNotEmpty()) {
                ExtendedFloatingActionButton(
                    onClick = { showCreateDialog = true },
                    icon = { Icon(Icons.Rounded.Add, contentDescription = null) },
                    text = { Text("新建会话") },
                    containerColor = MaterialTheme.colorScheme.primary,
                    contentColor = MaterialTheme.colorScheme.onPrimary,
                )
            }
        },
    ) { innerPadding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding),
        ) {
            // Workspace filter strip
            if (home.workspaces.isNotEmpty()) {
                LazyRow(
                    contentPadding = PaddingValues(horizontal = 16.dp, vertical = 6.dp),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    item {
                        FilterChip(
                            selected = home.selectedWorkspaceId == null,
                            onClick = { viewModel.selectWorkspace(null) },
                            label = { Text("全部工作区") },
                        )
                    }
                    items(home.workspaces, key = { it.sharedWorkspaceId }) { ws ->
                        FilterChip(
                            selected = home.selectedWorkspaceId == ws.sharedWorkspaceId,
                            onClick = { viewModel.selectWorkspace(ws.sharedWorkspaceId) },
                            label = { Text(ws.name, maxLines = 1, overflow = TextOverflow.Ellipsis) },
                        )
                    }
                }
            }

            // Search bar
            OutlinedTextField(
                value = home.searchQuery,
                onValueChange = { viewModel.updateSearchQuery(it) },
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp, vertical = 6.dp),
                placeholder = { Text("搜索会话标题或内容…") },
                leadingIcon = { Icon(Icons.Rounded.Search, contentDescription = null) },
                singleLine = true,
                shape = RoundedCornerShape(14.dp),
            )

            home.errorMessage?.let { err ->
                Text(
                    text = err,
                    color = MaterialTheme.colorScheme.error,
                    style = MaterialTheme.typography.bodySmall,
                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 4.dp),
                )
            }

            PullToRefreshBox(
                isRefreshing = home.isRefreshing,
                onRefresh = { viewModel.refreshHome() },
                modifier = Modifier.fillMaxSize(),
            ) {
                if (hosts.isEmpty()) {
                    EmptyHomeCard(
                        title = "尚未配对桌面端",
                        subtitle = "点击右上角扫码或粘贴配对码，连接你的桌面端 SchrodingerBox。",
                        actionLabel = "立即配对",
                        onAction = { viewModel.openPairing() },
                    )
                } else if (home.threads.isEmpty() && !home.isRefreshing) {
                    EmptyHomeCard(
                        title = "暂无会话",
                        subtitle = if (hostStatus?.connected == true) "下拉刷新或点击右下角「新建会话」开始。" else "正在连接桌面端主机，请稍候下拉刷新。",
                        actionLabel = "刷新",
                        onAction = { viewModel.refreshHome() },
                    )
                } else {
                    LazyColumn(
                        contentPadding = PaddingValues(
                            start = 16.dp,
                            end = 16.dp,
                            top = 6.dp,
                            bottom = 88.dp,
                        ),
                        verticalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        items(home.threads, key = { "${it.hostId}:${it.threadId}" }) { thread ->
                            ThreadRowCard(
                                thread = thread,
                                onClick = {
                                    viewModel.openThread(
                                        hostId = thread.hostId,
                                        threadId = thread.threadId,
                                        sharedWorkspaceId = thread.sharedWorkspaceId,
                                    )
                                },
                            )
                        }
                    }
                }
            }
        }
    }

    if (showHostSheet) {
        HostSwitcherSheet(
            hosts = hosts,
            selectedHostId = selectedHostId,
            statuses = statuses,
            onSelect = {
                viewModel.selectHost(it)
                showHostSheet = false
            },
            onRemove = { viewModel.removeHost(it) },
            onAddHost = {
                showHostSheet = false
                viewModel.openPairing()
            },
            onDismiss = { showHostSheet = false },
        )
    }

    if (showCreateDialog) {
        CreateThreadDialog(
            workspaces = home.workspaces,
            initialWorkspaceId = home.selectedWorkspaceId ?: home.workspaces.firstOrNull()?.sharedWorkspaceId.orEmpty(),
            capabilities = home.capabilities,
            isSubmitting = home.isCreatingThread,
            onDismiss = { showCreateDialog = false },
            onCreate = { wsId, harness, model, thinking, prompt ->
                showCreateDialog = false
                viewModel.createThread(wsId, harness, model, thinking, prompt)
            },
        )
    }
}

@Composable
private fun HostStatusCapsule(
    hostName: String,
    status: HostConnectionStatus?,
    onClick: () -> Unit,
) {
    val dotColor = when {
        status?.connected == true -> SbStyle.StatusOnline
        (status?.reconnectAttempts ?: 0) > 0 -> SbStyle.StatusReconnecting
        else -> SbStyle.StatusOffline
    }
    val statusText = when {
        status?.connected == true -> hostName
        (status?.reconnectAttempts ?: 0) > 0 -> "$hostName · 重连中"
        else -> "$hostName · 离线"
    }

    Surface(
        onClick = onClick,
        shape = RoundedCornerShape(99.dp),
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Box(
                modifier = Modifier
                    .size(8.dp)
                    .clip(CircleShape)
                    .background(dotColor)
            )
            Text(
                text = statusText,
                style = MaterialTheme.typography.labelMedium,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Icon(
                Icons.Rounded.ExpandMore,
                contentDescription = null,
                modifier = Modifier.size(16.dp),
                tint = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

@Composable
private fun ThreadRowCard(
    thread: RemoteThreadSummary,
    onClick: () -> Unit,
) {
    val dark = isSystemInDarkTheme()
    val needsAttention = thread.state is ThreadRunState.NeedsAttention || thread.pendingInteractionCount > 0
    val cardBg = when {
        needsAttention -> if (dark) SbStyle.AttentionBgDark else SbStyle.AttentionBgLight
        else -> MaterialTheme.colorScheme.surface
    }
    val border = if (needsAttention) {
        BorderStroke(1.dp, SbStyle.AttentionOrange.copy(alpha = 0.6f))
    } else {
        BorderStroke(0.5.dp, MaterialTheme.colorScheme.outlineVariant)
    }

    Card(
        onClick = onClick,
        shape = RoundedCornerShape(16.dp),
        colors = CardDefaults.cardColors(containerColor = cardBg),
        border = border,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(
            modifier = Modifier.padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                ThreadStateDot(state = thread.state, needsAttention = needsAttention)
                Text(
                    text = thread.title,
                    style = MaterialTheme.typography.titleMedium,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                if (thread.updatedLabel.isNotBlank()) {
                    Text(
                        text = thread.updatedLabel,
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                MetaPill(thread.harness)
                thread.modelId?.let { MetaPill(it) }
                Spacer(Modifier.weight(1f))
                if (needsAttention) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                        modifier = Modifier
                            .background(SbStyle.AttentionOrange.copy(alpha = 0.16f), RoundedCornerShape(99.dp))
                            .padding(horizontal = 8.dp, vertical = 3.dp),
                    ) {
                        Icon(
                            Icons.Rounded.NotificationsActive,
                            contentDescription = null,
                            tint = SbStyle.AttentionOrange,
                            modifier = Modifier.size(13.dp),
                        )
                        Text(
                            text = if (thread.pendingInteractionCount > 0) "待处理 (${thread.pendingInteractionCount})" else "待审批",
                            style = MaterialTheme.typography.labelSmall,
                            color = SbStyle.AttentionOrange,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                } else {
                    Text(
                        text = thread.state.label(),
                        style = MaterialTheme.typography.labelSmall,
                        color = when (thread.state) {
                            is ThreadRunState.Running -> SbStyle.BrandBlue
                            ThreadRunState.Completed -> SbStyle.StatusOnline
                            else -> MaterialTheme.colorScheme.onSurfaceVariant
                        },
                    )
                }
            }
        }
    }
}

@Composable
private fun ThreadStateDot(state: ThreadRunState, needsAttention: Boolean) {
    if (state is ThreadRunState.Running) {
        val transition = rememberInfiniteTransition(label = "running-dot")
        val alpha by transition.animateFloat(
            initialValue = 0.35f,
            targetValue = 1f,
            animationSpec = infiniteRepeatable(tween(750), RepeatMode.Reverse),
            label = "dot-alpha",
        )
        Box(
            modifier = Modifier
                .size(9.dp)
                .alpha(alpha)
                .clip(CircleShape)
                .background(SbStyle.BrandBlue)
        )
    } else {
        val color = when {
            needsAttention -> SbStyle.AttentionOrange
            state is ThreadRunState.Completed -> SbStyle.StatusOnline
            else -> SbStyle.StatusOffline
        }
        Box(
            modifier = Modifier
                .size(9.dp)
                .clip(CircleShape)
                .background(color)
        )
    }
}

@Composable
private fun MetaPill(text: String) {
    Text(
        text = text,
        style = MaterialTheme.typography.labelSmall,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        maxLines = 1,
        overflow = TextOverflow.Ellipsis,
        modifier = Modifier
            .background(MaterialTheme.colorScheme.surfaceContainerHigh, RoundedCornerShape(8.dp))
            .padding(horizontal = 7.dp, vertical = 2.dp),
    )
}

@Composable
private fun EmptyHomeCard(
    title: String,
    subtitle: String,
    actionLabel: String,
    onAction: () -> Unit,
) {
    Box(
        modifier = Modifier
            .fillMaxSize()
            .padding(32.dp),
        contentAlignment = Alignment.Center,
    ) {
        Column(
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text(title, style = MaterialTheme.typography.titleMedium)
            Text(
                text = subtitle,
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Spacer(Modifier.height(4.dp))
            Button(onClick = onAction) {
                Text(actionLabel)
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun HostSwitcherSheet(
    hosts: List<PairedHostRecord>,
    selectedHostId: String?,
    statuses: Map<String, HostConnectionStatus>,
    onSelect: (String) -> Unit,
    onRemove: (String) -> Unit,
    onAddHost: () -> Unit,
    onDismiss: () -> Unit,
) {
    ModalBottomSheet(onDismissRequest = onDismiss) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 16.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Text("已配对桌面端主机", style = MaterialTheme.typography.titleMedium)
                TextButton(onClick = onAddHost) {
                    Icon(Icons.Rounded.Add, contentDescription = null, modifier = Modifier.size(18.dp))
                    Spacer(Modifier.width(4.dp))
                    Text("配对新主机")
                }
            }

            hosts.forEach { host ->
                val status = statuses[host.hostId]
                val selected = host.hostId == selectedHostId
                Card(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clickable { onSelect(host.hostId) },
                    shape = RoundedCornerShape(14.dp),
                    colors = CardDefaults.cardColors(
                        containerColor = if (selected) {
                            MaterialTheme.colorScheme.primaryContainer
                        } else {
                            MaterialTheme.colorScheme.surfaceContainer
                        }
                    ),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(14.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        Icon(Icons.Rounded.Computer, contentDescription = null)
                        Column(modifier = Modifier.weight(1f)) {
                            Text(host.displayName, style = MaterialTheme.typography.titleSmall)
                            val sub = when {
                                status?.connected == true -> "在线 · ${status.transport ?: "mTLS"}"
                                status?.lastError != null -> "重连中 · ${status.lastError}"
                                else -> "连接中…"
                            }
                            Text(
                                text = sub,
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        IconButton(onClick = { onRemove(host.hostId) }) {
                            Icon(
                                Icons.Rounded.DeleteOutline,
                                contentDescription = "解绑主机",
                                tint = MaterialTheme.colorScheme.error,
                            )
                        }
                    }
                }
            }
            Spacer(Modifier.height(20.dp))
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun CreateThreadDialog(
    workspaces: List<RemoteSharedWorkspaceInfo>,
    initialWorkspaceId: String,
    capabilities: RemoteCapabilities?,
    isSubmitting: Boolean,
    onDismiss: () -> Unit,
    onCreate: (workspaceId: String, harness: String, modelId: String?, thinking: String?, prompt: String) -> Unit,
) {
    val harnesses = capabilities?.harnesses?.ifEmpty { listOf("Codex", "Pi", "Agy") } ?: listOf("Codex", "Pi", "Agy")
    var selectedWs by remember { mutableStateOf(initialWorkspaceId.ifBlank { workspaces.firstOrNull()?.sharedWorkspaceId.orEmpty() }) }
    var selectedHarness by remember { mutableStateOf(harnesses.first()) }
    val models = capabilities?.modelsByHarness?.get(selectedHarness).orEmpty()
    var selectedModel by remember(selectedHarness, models) { mutableStateOf(models.firstOrNull()) }
    var selectedThinking by remember { mutableStateOf<String?>(null) }
    var prompt by remember { mutableStateOf("") }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("新建远端会话") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                if (workspaces.size > 1) {
                    Text("工作区", style = MaterialTheme.typography.labelMedium)
                    FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        workspaces.forEach { ws ->
                            FilterChip(
                                selected = selectedWs == ws.sharedWorkspaceId,
                                onClick = { selectedWs = ws.sharedWorkspaceId },
                                label = { Text(ws.name, maxLines = 1) },
                            )
                        }
                    }
                }

                Text("引擎", style = MaterialTheme.typography.labelMedium)
                FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    harnesses.forEach { h ->
                        FilterChip(
                            selected = selectedHarness == h,
                            onClick = { selectedHarness = h },
                            label = { Text(h) },
                        )
                    }
                }

                if (models.isNotEmpty()) {
                    Text("模型", style = MaterialTheme.typography.labelMedium)
                    FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        models.take(6).forEach { m ->
                            FilterChip(
                                selected = selectedModel == m,
                                onClick = { selectedModel = m },
                                label = { Text(m, maxLines = 1) },
                            )
                        }
                    }
                }

                Text("思考档位", style = MaterialTheme.typography.labelMedium)
                FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    listOf(null to "默认", "Low" to "Low", "Medium" to "Medium", "High" to "High").forEach { (lvl, label) ->
                        FilterChip(
                            selected = selectedThinking == lvl,
                            onClick = { selectedThinking = lvl },
                            label = { Text(label) },
                        )
                    }
                }

                HorizontalDivider()

                OutlinedTextField(
                    value = prompt,
                    onValueChange = { prompt = it },
                    modifier = Modifier.fillMaxWidth(),
                    label = { Text("首条指令") },
                    placeholder = { Text("输入要交给远端 Agent 执行的任务…") },
                    minLines = 3,
                    maxLines = 5,
                )
            }
        },
        confirmButton = {
            Button(
                onClick = { onCreate(selectedWs, selectedHarness, selectedModel, selectedThinking, prompt) },
                enabled = selectedWs.isNotBlank() && prompt.isNotBlank() && !isSubmitting,
            ) {
                if (isSubmitting) {
                    CircularProgressIndicator(modifier = Modifier.size(16.dp), strokeWidth = 2.dp)
                    Spacer(Modifier.width(6.dp))
                }
                Text("创建并发送")
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) { Text("取消") }
        },
    )
}
