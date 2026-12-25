@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class, androidx.compose.foundation.layout.ExperimentalLayoutApi::class)

package com.pocket4d.mobile.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.border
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
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.outlined.Info
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.Menu
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.pocket4d.mobile.data.HostConnectionStatus
import com.pocket4d.mobile.data.PairedHostRecord
import com.pocket4d.mobile.data.RemoteCapabilities
import com.pocket4d.mobile.ui.theme.p4dColors
import kotlinx.coroutines.delay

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
    val p4d = p4dColors()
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
                        Text("已配对桌面主机", fontSize = 16.sp, lineHeight = 20.sp, fontWeight = FontWeight.SemiBold, color = p4d.text)
                        Text("mTLS 双向证书认证 · 共 ${hosts.size} 台", fontSize = 11.5.sp, lineHeight = 14.sp, color = p4d.textMuted)
                    }
                    IconButton(onClick = onAddHost, modifier = Modifier.size(34.dp)) {
                        Icon(Icons.Rounded.Add, contentDescription = "扫码添加主机", modifier = Modifier.size(20.dp), tint = p4d.text)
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
            SectionLabel("已配对主机 (左滑可解绑)", top = 0)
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
    val p4d = p4dColors()
    P4dSheet(dismiss = onDismiss, containerColor = p4d.floating) {
        SheetHeader(
            title = "切换桌面主机",
            subtitle = "mTLS 双向认证 · 点击切换当前控制主机",
            dismiss = onDismiss,
            action = {
                IconButton(onClick = { onDismiss(); onAddHost() }, modifier = Modifier.size(34.dp)) {
                    Icon(Icons.Rounded.Add, contentDescription = "扫码添加主机", modifier = Modifier.size(19.dp), tint = p4d.accentInk)
                }
            },
        )
        Column(
            modifier = Modifier
                .weight(1f, fill = false)
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp, vertical = 10.dp),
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
            Spacer(Modifier.height(14.dp))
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
    val p4d = p4dColors()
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
                    fontSize = 13.5.sp,
                    color = p4d.textMuted,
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
                            color = p4d.bad,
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
                    Surface(color = p4d.panel) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .heightIn(min = 62.dp)
                                .clickable {
                                    if (!closeSwipe()) {
                                        onSelectHost(host.hostId)
                                    }
                                }
                                .padding(start = 14.dp, end = 8.dp, top = 11.dp, bottom = 11.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            P4dStatusDot(
                                color = if (connected) p4d.good else p4d.textFaint,
                                size = 7.dp,
                            )
                            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                                Text(
                                    text = host.displayName,
                                    fontSize = 14.5.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = p4d.text,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                Text(
                                    text = if (connected) "已连接 · $transportLabel" else transportLabel,
                                    color = if (connected) p4d.good else p4d.textFaint,
                                    fontSize = 11.5.sp,
                                    fontFamily = FontFamily.Monospace,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                            if (active) {
                                P4dEngineTag(
                                    text = "当前主机",
                                    textColor = p4d.accentInk,
                                    backgroundColor = p4d.accentSoft,
                                    borderColor = p4d.wishBorder,
                                )
                            } else {
                                P4dEngineTag(text = if (connected) "在线" else "待机")
                            }
                            if (onOpenDetail != null) {
                                Box(
                                    modifier = Modifier
                                        .size(38.dp)
                                        .clickable {
                                            revealedId = null
                                            onOpenDetail(host)
                                        },
                                    contentAlignment = Alignment.Center,
                                ) {
                                    Icon(
                                        Icons.Outlined.Info,
                                        contentDescription = "${host.displayName} 的连接详情",
                                        modifier = Modifier.size(18.dp),
                                        tint = p4d.textFaint,
                                    )
                                }
                            }
                        }
                    }
                }
                if (index < hosts.lastIndex) {
                    HorizontalDivider(
                        modifier = Modifier.padding(start = 32.dp),
                        thickness = 1.dp,
                        color = p4d.lineSubtle,
                    )
                }
            }
        }
    }

    if (!selectedHostId.isNullOrBlank()) {
        Spacer(Modifier.height(10.dp))
        InsetCard {
            SettingsCardRow(
                icon = Icons.Rounded.Refresh,
                title = "重新连接当前主机",
                action = onReconnect,
            )
        }
    }

    confirmRemove?.let { host ->
        AlertDialog(
            onDismissRequest = { confirmRemove = null },
            containerColor = p4d.floating,
            title = { Text("解绑主机？", fontSize = 16.sp, fontWeight = FontWeight.SemiBold, color = p4d.text) },
            text = { Text("确定解绑「${host.displayName}」吗？解绑后需要重新扫码配对。", color = p4d.textMuted) },
            confirmButton = {
                TextButton(onClick = {
                    confirmRemove = null
                    onRemoveHost(host.hostId)
                }) {
                    Text("解绑", color = p4d.bad, fontWeight = FontWeight.SemiBold)
                }
            },
            dismissButton = {
                TextButton(onClick = { confirmRemove = null }) { Text("取消", color = p4d.textMuted) }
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
    val p4d = p4dColors()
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
                    IconButton(onClick = onBack, modifier = Modifier.size(34.dp)) {
                        Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回", modifier = Modifier.size(20.dp), tint = p4d.text)
                    }
                    Text(
                        text = host.displayName,
                        modifier = Modifier
                            .weight(1f)
                            .padding(horizontal = 4.dp),
                        fontSize = 16.sp,
                        lineHeight = 20.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = p4d.text,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Box(Modifier.fillMaxWidth().height(1.dp).background(p4d.line))
            }
        }

        Column(
            modifier = Modifier
                .fillMaxSize()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp, vertical = 14.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            InsetCard {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(14.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Text("连接状态", modifier = Modifier.weight(1f), fontSize = 14.sp, color = p4d.text)
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        P4dStatusDot(color = if (connected) p4d.good else p4d.textFaint, size = 6.dp)
                        Text(
                            text = when {
                                connected -> "已连接 · ${formatHostAddressLabel(host, status)}"
                                !status?.lastError.isNullOrBlank() -> "未连接 · ${status?.lastError}"
                                else -> "未连接"
                            },
                            fontSize = 12.5.sp,
                            color = p4d.textMuted,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }

            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                SectionLabel("连接地址与身份标识", top = 0)
                InsetCard {
                    Column(Modifier.padding(horizontal = 14.dp)) {
                        Column(
                            Modifier
                                .fillMaxWidth()
                                .padding(vertical = 12.dp),
                            verticalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            Text("主机标识", fontSize = 14.sp, color = p4d.text)
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                Text(
                                    text = host.hostId,
                                    fontSize = 11.5.sp,
                                    fontFamily = FontFamily.Monospace,
                                    color = p4d.textMuted,
                                    modifier = Modifier.weight(1f, fill = false),
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                IconButton(
                                    onClick = {
                                        clipboard.setText(AnnotatedString(host.hostId))
                                        copiedId = true
                                    },
                                    modifier = Modifier.size(30.dp),
                                ) {
                                    Icon(
                                        if (copiedId) Icons.Rounded.Check else Icons.Rounded.ContentCopy,
                                        contentDescription = "复制主机 ID",
                                        modifier = Modifier.size(15.dp),
                                        tint = if (copiedId) p4d.good else p4d.textFaint,
                                    )
                                }
                            }
                        }

                        host.endpoints.forEach { ep ->
                            HorizontalDivider(thickness = 1.dp, color = p4d.lineSubtle)
                            Column(
                                Modifier
                                    .fillMaxWidth()
                                    .padding(vertical = 12.dp),
                                verticalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                Row(verticalAlignment = Alignment.CenterVertically) {
                                    Text("直连地址", modifier = Modifier.weight(1f), fontSize = 14.sp, color = p4d.text)
                                    if (connected && status?.transport?.contains("direct", ignoreCase = true) == true) {
                                        P4dEngineTag(text = "使用中", textColor = p4d.good, backgroundColor = p4d.goodSoft)
                                    }
                                }
                                SelectionContainer {
                                    Text(
                                        text = ep,
                                        fontSize = 11.5.sp,
                                        fontFamily = FontFamily.Monospace,
                                        color = p4d.textMuted,
                                    )
                                }
                            }
                        }

                        if (!host.relayUrl.isNullOrBlank()) {
                            HorizontalDivider(thickness = 1.dp, color = p4d.lineSubtle)
                            Column(
                                Modifier
                                    .fillMaxWidth()
                                    .padding(vertical = 12.dp),
                                verticalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                Row(verticalAlignment = Alignment.CenterVertically) {
                                    Text("WSS 中继", modifier = Modifier.weight(1f), fontSize = 14.sp, color = p4d.text)
                                    if (connected && status?.transport?.contains("relay", ignoreCase = true) == true) {
                                        P4dEngineTag(text = "使用中", textColor = p4d.good, backgroundColor = p4d.goodSoft)
                                    }
                                }
                                SelectionContainer {
                                    Text(
                                        text = host.relayUrl,
                                        fontSize = 11.5.sp,
                                        fontFamily = FontFamily.Monospace,
                                        color = p4d.textMuted,
                                    )
                                }
                            }
                        }
                    }
                }
            }

            if (capabilities != null) {
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    SectionLabel("已授权能力与协议特性", top = 0)
                    InsetCard {
                        Column(
                            Modifier
                                .fillMaxWidth()
                                .padding(14.dp),
                            verticalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            if (capabilities.harnesses.isNotEmpty()) {
                                FlowRow(
                                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                                    verticalArrangement = Arrangement.spacedBy(6.dp),
                                ) {
                                    capabilities.harnesses.forEach { harness ->
                                        Row(
                                            modifier = Modifier
                                                .clip(RoundedCornerShape(6.dp))
                                                .background(p4d.inset)
                                                .border(1.dp, p4d.line, RoundedCornerShape(6.dp))
                                                .padding(horizontal = 8.dp, vertical = 5.dp),
                                            verticalAlignment = Alignment.CenterVertically,
                                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                                        ) {
                                            AgentLogo(harness, 14)
                                            Text(harnessDisplayName(harness), fontSize = 12.sp, fontWeight = FontWeight.Medium, color = p4d.text)
                                        }
                                    }
                                }
                            }
                            val perms = buildList {
                                if (capabilities.canCreateThread) add("新建会话")
                                if (capabilities.canSendMessage) add("发送消息")
                                if (capabilities.canStop) add("停止运行")
                                if (capabilities.canChangeConfig) add("切换配置")
                                if (capabilities.canApprove) add("远程审批")
                                if (capabilities.canAnswerQuestion) add("回答提问")
                                if (capabilities.canReadFiles) add("只读文件")
                                if (capabilities.canReadDiff) add("查看 Diff")
                                if (capabilities.supportsFileBytes) add("文件原件 (16 MiB)")
                                if (capabilities.supportsThreadIndex) add("v2 主会话索引")
                            }
                            if (perms.isNotEmpty()) {
                                FlowRow(
                                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                                    verticalArrangement = Arrangement.spacedBy(6.dp),
                                ) {
                                    perms.forEach { tag ->
                                        P4dEngineTag(
                                            text = tag,
                                            textColor = p4d.accentInk,
                                            backgroundColor = p4d.accentSoft,
                                            borderColor = p4d.wishBorder,
                                        )
                                    }
                                }
                            }
                        }
                    }
                }
            }

            InsetCard {
                SettingsCardRow(
                    icon = Icons.Rounded.Refresh,
                    title = if (active) "重新连接" else "切换并连接此主机",
                    action = if (active) onReconnect else onSwitchAndConnect,
                )
                HorizontalDivider(
                    modifier = Modifier.padding(start = 50.dp),
                    thickness = 1.dp,
                    color = p4d.lineSubtle,
                )
                SettingsCardRow(
                    icon = Icons.Rounded.DeleteOutline,
                    title = "解绑此主机",
                    titleColor = p4d.bad,
                    action = { confirmRemove = true },
                )
            }
        }
    }

    if (confirmRemove) {
        AlertDialog(
            onDismissRequest = { confirmRemove = false },
            containerColor = p4d.floating,
            title = { Text("解绑主机？", fontSize = 16.sp, fontWeight = FontWeight.SemiBold, color = p4d.text) },
            text = { Text("确定解绑「${host.displayName}」吗？", color = p4d.textMuted) },
            confirmButton = {
                TextButton(onClick = {
                    confirmRemove = false
                    onRemove()
                }) { Text("解绑", color = p4d.bad, fontWeight = FontWeight.SemiBold) }
            },
            dismissButton = {
                TextButton(onClick = { confirmRemove = false }) { Text("取消", color = p4d.textMuted) }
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
