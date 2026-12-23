@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class, androidx.compose.foundation.layout.ExperimentalLayoutApi::class)

package com.schrodingerbox.mobile.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.outlined.Info
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.Computer
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.Menu
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CenterAlignedTopAppBar
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.schrodingerbox.mobile.data.HostConnectionStatus
import com.schrodingerbox.mobile.data.PairedHostRecord
import com.schrodingerbox.mobile.data.RemoteCapabilities
import com.schrodingerbox.mobile.ui.theme.SbStyle
import com.schrodingerbox.mobile.ui.theme.settingsCanvas
import kotlinx.coroutines.delay

/**
 * 1:1 parity with dudu Computers.kt:
 * Saved desktop hosts card with left-swipe unbind, status subtitle, check mark,
 * info button to connection details, and standalone Reconnect card.
 */
@Composable
internal fun ComputersTabScreen(
    hosts: List<PairedHostRecord>,
    selectedHostId: String?,
    hostStatuses: Map<String, HostConnectionStatus>,
    capabilities: RemoteCapabilities?,
    onOpenDrawer: () -> Unit,
    onSelectHost: (String) -> Unit,
    onReconnectHost: (String) -> Unit,
    onRemoveHost: (String) -> Unit,
    onAddHost: () -> Unit,
) {
    var detailHostId by remember { mutableStateOf<String?>(null) }
    val detailHost = hosts.firstOrNull { it.hostId == detailHostId }

    if (detailHost != null) {
        HostDetailScreen(
            host = detailHost,
            active = detailHost.hostId == selectedHostId,
            status = hostStatuses[detailHost.hostId],
            capabilities = if (detailHost.hostId == selectedHostId) capabilities else null,
            onBack = { detailHostId = null },
            onReconnect = { onReconnectHost(detailHost.hostId) },
            onSwitchAndConnect = {
                onSelectHost(detailHost.hostId)
                onReconnectHost(detailHost.hostId)
            },
            onRemove = {
                detailHostId = null
                onRemoveHost(detailHost.hostId)
            },
        )
        return
    }

    val canvas = settingsCanvas()
    Scaffold(
        containerColor = canvas,
        topBar = {
            CenterAlignedTopAppBar(
                title = {
                    Text(
                        text = "主机连接",
                        fontSize = 17.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                },
                colors = TopAppBarDefaults.centerAlignedTopAppBarColors(containerColor = canvas),
                navigationIcon = {
                    IconButton(onClick = onOpenDrawer) {
                        Icon(Icons.Rounded.Menu, contentDescription = "菜单", modifier = Modifier.size(22.dp))
                    }
                },
                actions = {
                    IconButton(onClick = onAddHost) {
                        Icon(Icons.Rounded.Add, contentDescription = "扫码添加主机", modifier = Modifier.size(22.dp))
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
                .padding(start = 18.dp, end = 18.dp, top = 12.dp, bottom = 28.dp),
        ) {
            ComputerListCard(
                hosts = hosts,
                selectedHostId = selectedHostId,
                hostStatuses = hostStatuses,
                onSelectHost = onSelectHost,
                onOpenDetail = { detailHostId = it.hostId },
                onReconnect = { selectedHostId?.let(onReconnectHost) },
                onRemoveHost = onRemoveHost,
            )
        }
    }
}

@Composable
internal fun ComputerPickerSheet(
    hosts: List<PairedHostRecord>,
    selectedHostId: String?,
    hostStatuses: Map<String, HostConnectionStatus>,
    onDismiss: () -> Unit,
    onSelectHost: (String) -> Unit,
    onReconnectHost: (String) -> Unit,
    onRemoveHost: (String) -> Unit,
    onAddHost: () -> Unit,
) {
    SbSheet(dismiss = onDismiss, containerColor = settingsCanvas()) {
        SheetHeader(
            title = "主机连接",
            dismiss = onDismiss,
            action = {
                IconButton(onClick = { onDismiss(); onAddHost() }) {
                    Icon(Icons.Rounded.Add, contentDescription = "扫码添加主机", modifier = Modifier.size(22.dp))
                }
            },
        )
        Column(
            modifier = Modifier
                .weight(1f, fill = false)
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 18.dp, vertical = 8.dp),
        ) {
            ComputerListCard(
                hosts = hosts,
                selectedHostId = selectedHostId,
                hostStatuses = hostStatuses,
                onSelectHost = {
                    onSelectHost(it)
                    onDismiss()
                },
                onOpenDetail = null,
                onReconnect = {
                    selectedHostId?.let(onReconnectHost)
                    onDismiss()
                },
                onRemoveHost = onRemoveHost,
            )
            Spacer(Modifier.height(16.dp))
        }
    }
}

@Composable
private fun ComputerListCard(
    hosts: List<PairedHostRecord>,
    selectedHostId: String?,
    hostStatuses: Map<String, HostConnectionStatus>,
    onSelectHost: (String) -> Unit,
    onOpenDetail: ((PairedHostRecord) -> Unit)?,
    onReconnect: () -> Unit,
    onRemoveHost: (String) -> Unit,
) {
    var revealedId by remember { mutableStateOf<String?>(null) }
    var confirmRemove by remember { mutableStateOf<PairedHostRecord?>(null) }

    if (hosts.isEmpty()) {
        InsetCard {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 20.dp, vertical = 28.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = "尚未配对桌面端主机，点击右上角 + 扫码添加",
                    fontSize = 14.sp,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }
    } else {
        InsetCard {
            hosts.forEachIndexed { index, host ->
                val status = hostStatuses[host.hostId]
                val connected = status?.connected == true
                val active = host.hostId == selectedHostId
                val transportLabel = formatHostAddressLabel(host, status)

                SwipeMenuRow(
                    actions = listOf(
                        RowSwipeAction(
                            title = "解绑",
                            icon = Icons.Rounded.DeleteOutline,
                            color = SwipeColors.delete,
                            perform = {
                                revealedId = null
                                confirmRemove = host
                            },
                        )
                    ),
                    enabled = true,
                    revealed = revealedId == host.hostId,
                    onReveal = { revealedId = if (it) host.hostId else null },
                ) { closeSwipe ->
                    Surface(color = MaterialTheme.colorScheme.surface) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .heightIn(min = 66.dp)
                                .clickable {
                                    if (!closeSwipe()) {
                                        onSelectHost(host.hostId)
                                    }
                                }
                                .padding(start = 20.dp, end = 8.dp, top = 12.dp, bottom = 12.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(12.dp),
                        ) {
                            Box(Modifier.width(28.dp), contentAlignment = Alignment.Center) {
                                Icon(Icons.Rounded.Computer, contentDescription = null, modifier = Modifier.size(22.dp))
                            }
                            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                                Text(
                                    text = host.displayName,
                                    fontSize = 15.sp,
                                    fontWeight = FontWeight.Medium,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                Text(
                                    text = if (connected) "已连接 · $transportLabel" else transportLabel,
                                    color = if (connected) SbStyle.StatusOnline else MaterialTheme.colorScheme.onSurfaceVariant,
                                    fontSize = 12.sp,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                            if (active) {
                                Icon(
                                    Icons.Rounded.Check,
                                    contentDescription = "当前主机",
                                    modifier = Modifier.size(20.dp),
                                    tint = SbStyle.BrandBlue,
                                )
                            }
                            if (onOpenDetail != null) {
                                Box(
                                    modifier = Modifier
                                        .size(44.dp)
                                        .clickable {
                                            revealedId = null
                                            onOpenDetail(host)
                                        },
                                    contentAlignment = Alignment.Center,
                                ) {
                                    Icon(
                                        Icons.Outlined.Info,
                                        contentDescription = "${host.displayName} 的连接详情",
                                        modifier = Modifier.size(20.dp),
                                        tint = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                            }
                        }
                    }
                }
                if (index < hosts.lastIndex) {
                    HorizontalDivider(
                        modifier = Modifier.padding(start = 64.dp),
                        thickness = 0.5.dp,
                        color = MaterialTheme.colorScheme.outlineVariant,
                    )
                }
            }
        }
    }

    if (!selectedHostId.isNullOrBlank()) {
        Spacer(Modifier.height(14.dp))
        InsetCard {
            SettingsCardRow(
                icon = Icons.Rounded.Refresh,
                title = "重新连接",
                action = onReconnect,
            )
        }
    }

    confirmRemove?.let { host ->
        AlertDialog(
            onDismissRequest = { confirmRemove = null },
            title = { Text("解绑主机？", fontSize = 17.sp, fontWeight = FontWeight.SemiBold) },
            text = { Text("确定解绑「${host.displayName}」吗？解绑后需要重新扫码配对。") },
            confirmButton = {
                TextButton(onClick = {
                    confirmRemove = null
                    onRemoveHost(host.hostId)
                }) {
                    Text("解绑", color = MaterialTheme.colorScheme.error)
                }
            },
            dismissButton = {
                TextButton(onClick = { confirmRemove = null }) { Text("取消") }
            },
        )
    }
}

@Composable
private fun HostDetailScreen(
    host: PairedHostRecord,
    active: Boolean,
    status: HostConnectionStatus?,
    capabilities: RemoteCapabilities?,
    onBack: () -> Unit,
    onReconnect: () -> Unit,
    onSwitchAndConnect: () -> Unit,
    onRemove: () -> Unit,
) {
    val canvas = settingsCanvas()
    val connected = status?.connected == true
    val clipboard = LocalClipboardManager.current
    var copiedId by remember { mutableStateOf(false) }
    var confirmRemove by remember { mutableStateOf(false) }

    LaunchedEffect(copiedId) {
        if (copiedId) {
            delay(2_000L)
            copiedId = false
        }
    }

    Scaffold(
        containerColor = canvas,
        topBar = {
            CenterAlignedTopAppBar(
                title = {
                    Text(
                        text = host.displayName,
                        fontSize = 17.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                },
                colors = TopAppBarDefaults.centerAlignedTopAppBarColors(containerColor = canvas),
                navigationIcon = {
                    IconButton(onClick = onBack) {
                        Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回", modifier = Modifier.size(22.dp))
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
                .padding(start = 18.dp, end = 18.dp, top = 16.dp, bottom = 28.dp),
            verticalArrangement = Arrangement.spacedBy(20.dp),
        ) {
            // Connection status card
            InsetCard {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(16.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Text("连接状态", modifier = Modifier.weight(1f), fontSize = 15.sp)
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Box(
                            Modifier
                                .size(6.dp)
                                .background(
                                    if (connected) SbStyle.StatusOnline else MaterialTheme.colorScheme.onSurfaceVariant,
                                    CircleShape,
                                )
                        )
                        Text(
                            text = when {
                                connected -> "已连接 · ${formatHostAddressLabel(host, status)}"
                                !status?.lastError.isNullOrBlank() -> "未连接 · ${status?.lastError}"
                                else -> "未连接"
                            },
                            fontSize = 13.sp,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }

            // Endpoints & Relay addresses
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(
                    text = "连接地址",
                    modifier = Modifier.padding(start = 16.dp),
                    fontSize = 12.sp,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                InsetCard {
                    Column(Modifier.padding(horizontal = 16.dp)) {
                        // Host ID
                        Column(
                            Modifier
                                .fillMaxWidth()
                                .padding(vertical = 14.dp),
                            verticalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            Text("主机标识", fontSize = 15.sp)
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                Text(
                                    text = host.hostId,
                                    fontSize = 12.sp,
                                    fontFamily = FontFamily.Monospace,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    modifier = Modifier.weight(1f, fill = false),
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                IconButton(
                                    onClick = {
                                        clipboard.setText(AnnotatedString(host.hostId))
                                        copiedId = true
                                    },
                                    modifier = Modifier.size(32.dp),
                                ) {
                                    Icon(
                                        if (copiedId) Icons.Rounded.Check else Icons.Rounded.ContentCopy,
                                        contentDescription = "复制主机 ID",
                                        modifier = Modifier.size(16.dp),
                                        tint = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                            }
                        }

                        host.endpoints.forEach { ep ->
                            HorizontalDivider(thickness = 0.5.dp, color = MaterialTheme.colorScheme.outlineVariant)
                            Column(
                                Modifier
                                    .fillMaxWidth()
                                    .padding(vertical = 14.dp),
                                verticalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                Row(verticalAlignment = Alignment.CenterVertically) {
                                    Text("直连地址", modifier = Modifier.weight(1f), fontSize = 15.sp)
                                    if (connected && status?.transport?.contains("direct", ignoreCase = true) == true) {
                                        Text("使用中", fontSize = 12.sp, color = SbStyle.BrandBlue)
                                    }
                                }
                                SelectionContainer {
                                    Text(
                                        text = ep,
                                        fontSize = 12.sp,
                                        fontFamily = FontFamily.Monospace,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                            }
                        }

                        if (!host.relayUrl.isNullOrBlank()) {
                            HorizontalDivider(thickness = 0.5.dp, color = MaterialTheme.colorScheme.outlineVariant)
                            Column(
                                Modifier
                                    .fillMaxWidth()
                                    .padding(vertical = 14.dp),
                                verticalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                Row(verticalAlignment = Alignment.CenterVertically) {
                                    Text("WSS 中继", modifier = Modifier.weight(1f), fontSize = 15.sp)
                                    if (connected && status?.transport?.contains("relay", ignoreCase = true) == true) {
                                        Text("使用中", fontSize = 12.sp, color = SbStyle.BrandBlue)
                                    }
                                }
                                SelectionContainer {
                                    Text(
                                        text = host.relayUrl,
                                        fontSize = 12.sp,
                                        fontFamily = FontFamily.Monospace,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                            }
                        }
                    }
                }
            }

            // Permissions & Harnesses
            if (capabilities != null) {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(
                        text = "已授权能力与引擎",
                        modifier = Modifier.padding(start = 16.dp),
                        fontSize = 12.sp,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    InsetCard {
                        Column(
                            Modifier
                                .fillMaxWidth()
                                .padding(16.dp),
                            verticalArrangement = Arrangement.spacedBy(12.dp),
                        ) {
                            if (capabilities.harnesses.isNotEmpty()) {
                                FlowRow(
                                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                                    verticalArrangement = Arrangement.spacedBy(8.dp),
                                ) {
                                    capabilities.harnesses.forEach { harness ->
                                        Row(
                                            modifier = Modifier
                                                .background(MaterialTheme.colorScheme.surfaceContainer, RoundedCornerShape(50))
                                                .padding(horizontal = 10.dp, vertical = 6.dp),
                                            verticalAlignment = Alignment.CenterVertically,
                                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                                        ) {
                                            AgentLogo(harness, 16)
                                            Text(harnessDisplayName(harness), fontSize = 13.sp, fontWeight = FontWeight.Medium)
                                        }
                                    }
                                }
                            }
                            val perms = buildList {
                                if (capabilities.canCreateThread) add("新建会话")
                                if (capabilities.canSendMessage) add("发送消息")
                                if (capabilities.canApprove) add("远程审批")
                                if (capabilities.canReadFiles) add("只读文件")
                            }
                            if (perms.isNotEmpty()) {
                                FlowRow(
                                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                                    verticalArrangement = Arrangement.spacedBy(6.dp),
                                ) {
                                    perms.forEach { tag ->
                                        Text(
                                            text = tag,
                                            fontSize = 12.sp,
                                            color = SbStyle.BrandBlue,
                                            modifier = Modifier
                                                .background(SbStyle.BrandBlue.copy(alpha = 0.10f), RoundedCornerShape(50))
                                                .padding(horizontal = 10.dp, vertical = 4.dp),
                                        )
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Reconnect & Unbind actions
            InsetCard {
                SettingsCardRow(
                    icon = Icons.Rounded.Refresh,
                    title = if (active) "重新连接" else "切换并连接此主机",
                    action = if (active) onReconnect else onSwitchAndConnect,
                )
                HorizontalDivider(
                    modifier = Modifier.padding(start = 56.dp),
                    thickness = 0.5.dp,
                    color = MaterialTheme.colorScheme.outlineVariant,
                )
                SettingsCardRow(
                    icon = Icons.Rounded.DeleteOutline,
                    title = "解绑此主机",
                    titleColor = MaterialTheme.colorScheme.error,
                    action = { confirmRemove = true },
                )
            }
        }
    }

    if (confirmRemove) {
        AlertDialog(
            onDismissRequest = { confirmRemove = false },
            title = { Text("解绑主机？", fontSize = 17.sp, fontWeight = FontWeight.SemiBold) },
            text = { Text("确定解绑「${host.displayName}」吗？") },
            confirmButton = {
                TextButton(onClick = {
                    confirmRemove = false
                    onRemove()
                }) { Text("解绑", color = MaterialTheme.colorScheme.error) }
            },
            dismissButton = {
                TextButton(onClick = { confirmRemove = false }) { Text("取消") }
            },
        )
    }
}

private fun formatHostAddressLabel(host: PairedHostRecord, status: HostConnectionStatus?): String {
    val transport = status?.transport.orEmpty()
    return when {
        transport.contains("relay", ignoreCase = true) -> "WSS 中继"
        transport.contains("direct", ignoreCase = true) -> host.endpoints.firstOrNull()?.substringAfter("://") ?: "直连"
        host.endpoints.isNotEmpty() -> host.endpoints.first().substringAfter("://")
        !host.relayUrl.isNullOrBlank() -> "WSS 中继"
        else -> host.hostId.take(12)
    }
}
