package com.pocket4d.mobile.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Computer
import androidx.compose.material.icons.rounded.FolderOpen
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material.icons.rounded.PushPin
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material.icons.rounded.Settings
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.ModalDrawerSheet
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.pocket4d.mobile.HomeUiState
import com.pocket4d.mobile.data.PairedHostRecord
import com.pocket4d.mobile.data.RemoteSharedWorkspaceInfo
import com.pocket4d.mobile.data.RemoteThreadIndexRow
import com.pocket4d.mobile.data.RemoteThreadSummary
import com.pocket4d.mobile.ui.theme.p4dColors

@Composable
internal fun P4dSidebar(
    currentHost: PairedHostRecord?,
    homeState: HomeUiState,
    isPinned: (hostId: String, threadId: String) -> Boolean,
    onNewSession: () -> Unit,
    onOpenSearch: () -> Unit,
    onSelectWorkspace: (String?) -> Unit,
    onOpenThread: (RemoteThreadSummary) -> Unit,
    onTogglePin: (hostId: String, threadId: String) -> Unit,
    onOpenComputers: () -> Unit,
    onOpenSettings: () -> Unit,
    onClose: () -> Unit,
) {
    val p4d = p4dColors()
    val width = (LocalConfiguration.current.screenWidthDp * 0.79f).coerceAtMost(350f).dp
    var collapsedWorkspaces by remember { mutableStateOf(setOf<String>()) }

    // P1-R1-15: Sidebar exclusively consumes top-level `mainRows`, never ALL/DELEGATED filter views
    val groupedRows = remember(homeState.mainRows, homeState.workspaces) {
        val sorted = homeState.mainRows.sortedWith(
            compareByDescending<RemoteThreadIndexRow> { isPinned(it.summary.hostId, it.summary.threadId) }
                .thenByDescending { it.summary.updatedAtMs }
        )
        sorted.groupBy { it.summary.sharedWorkspaceId }
    }

    ModalDrawerSheet(
        modifier = Modifier.width(width),
        drawerContainerColor = p4d.panel,
        drawerShape = RoundedCornerShape(topEnd = 16.dp, bottomEnd = 16.dp),
    ) {
        // Header: Brand title + New session button
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(start = 20.dp, end = 10.dp, top = 8.dp, bottom = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = "哆啦A梦的四次元口袋",
                modifier = Modifier.weight(1f),
                fontSize = 18.sp,
                fontWeight = FontWeight.SemiBold,
                color = p4d.text,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            IconButton(
                onClick = {
                    onClose()
                    onNewSession()
                },
                enabled = homeState.capabilities?.canCreateAndSend == true && homeState.workspaces.isNotEmpty(),
            ) {
                Icon(
                    Icons.Rounded.Add,
                    contentDescription = "新建会话",
                    modifier = Modifier.size(20.dp),
                    tint = if (homeState.capabilities?.canCreateAndSend == true && homeState.workspaces.isNotEmpty()) p4d.text else p4d.textGhost,
                )
            }
        }

        // Restrained hairline search trigger
        Surface(
            onClick = {
                onClose()
                onOpenSearch()
            },
            modifier = Modifier.padding(horizontal = 14.dp),
            shape = RoundedCornerShape(8.dp),
            color = p4d.inset,
            border = BorderStroke(1.dp, p4d.line),
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(38.dp)
                    .padding(horizontal = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Icon(
                    Icons.Rounded.Search,
                    contentDescription = null,
                    modifier = Modifier.size(16.dp),
                    tint = p4d.textFaint,
                )
                Text(
                    text = "搜索主会话与子会话…",
                    fontSize = 13.5.sp,
                    color = p4d.textFaint,
                )
            }
        }

        LazyColumn(
            modifier = Modifier
                .weight(1f)
                .padding(top = 12.dp),
        ) {
            // "All Workspaces" shortcut
            item("all-workspaces") {
                val chosen = homeState.selectedWorkspaceId == null
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 14.dp)
                        .clip(RoundedCornerShape(8.dp))
                        .background(if (chosen) p4d.accentSoft else Color.Transparent)
                        .then(if (chosen) Modifier.border(1.dp, p4d.wishBorder, RoundedCornerShape(8.dp)) else Modifier)
                        .selectable(chosen, role = Role.Button) {
                            onSelectWorkspace(null)
                            onClose()
                        }
                        .heightIn(min = 42.dp)
                        .padding(horizontal = 10.dp, vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Icon(
                        Icons.Rounded.FolderOpen,
                        contentDescription = null,
                        modifier = Modifier.size(18.dp),
                        tint = if (chosen) p4d.accentInk else p4d.textMuted,
                    )
                    Text(
                        text = "全部工作区",
                        fontSize = 14.sp,
                        fontWeight = if (chosen) FontWeight.SemiBold else FontWeight.Medium,
                        color = if (chosen) p4d.accentInk else p4d.text,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }

            item("ws-header") {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(start = 20.dp, end = 16.dp, top = 14.dp, bottom = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = "工作区 · 主会话",
                        modifier = Modifier.weight(1f),
                        fontSize = 11.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = p4d.textFaint,
                    )
                }
            }

            if (homeState.isRefreshing && homeState.mainRows.isEmpty() && homeState.workspaces.isEmpty()) {
                item("loading") {
                    Row(
                        modifier = Modifier.padding(horizontal = 20.dp, vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        DeliveryLoadingMark(16)
                        Text("正在加载会话", fontSize = 12.sp, color = p4d.textMuted)
                    }
                }
            }

            homeState.workspaces.forEach { ws: RemoteSharedWorkspaceInfo ->
                val isCollapsed = ws.sharedWorkspaceId in collapsedWorkspaces
                val wsRows = groupedRows[ws.sharedWorkspaceId].orEmpty()
                val wsSelected = homeState.selectedWorkspaceId == ws.sharedWorkspaceId
                item("ws-${ws.sharedWorkspaceId}") {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        TextButton(
                            onClick = {
                                collapsedWorkspaces = if (isCollapsed) {
                                    collapsedWorkspaces - ws.sharedWorkspaceId
                                } else {
                                    collapsedWorkspaces + ws.sharedWorkspaceId
                                }
                            },
                            contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                        ) {
                            Text(
                                text = ws.name,
                                fontSize = 13.sp,
                                fontWeight = if (wsSelected) FontWeight.SemiBold else FontWeight.Medium,
                                color = if (wsSelected) p4d.accentInk else p4d.textMuted,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            if (isCollapsed) {
                                Spacer(Modifier.width(2.dp))
                                Icon(
                                    Icons.AutoMirrored.Rounded.KeyboardArrowRight,
                                    contentDescription = null,
                                    modifier = Modifier.size(14.dp),
                                    tint = p4d.textFaint,
                                )
                            }
                        }
                        Spacer(Modifier.weight(1f))
                        TextButton(
                            onClick = {
                                onSelectWorkspace(ws.sharedWorkspaceId)
                                onClose()
                            },
                            contentPadding = PaddingValues(horizontal = 8.dp, vertical = 2.dp),
                        ) {
                            Text("筛选", fontSize = 11.5.sp, color = p4d.textFaint)
                        }
                    }
                }

                if (!isCollapsed) {
                    items(wsRows.take(8), key = { "drawer-${it.summary.hostId}-${it.summary.threadId}" }) { row ->
                        SidebarSessionRow(
                            row = row,
                            pinned = isPinned(row.summary.hostId, row.summary.threadId),
                            onOpen = {
                                onClose()
                                onOpenThread(row.summary)
                            },
                            onTogglePin = { onTogglePin(row.summary.hostId, row.summary.threadId) },
                        )
                    }
                }
            }

            if (homeState.workspaces.isEmpty() && homeState.mainRows.isEmpty() && !homeState.isRefreshing) {
                item("empty") {
                    Text(
                        text = "暂无主会话",
                        modifier = Modifier.padding(horizontal = 20.dp, vertical = 8.dp),
                        fontSize = 13.sp,
                        color = p4d.textMuted,
                    )
                }
            }
        }

        Box(Modifier.fillMaxWidth().height(1.dp).background(p4d.line))

        // Bottom bar: Host switcher pill + Settings button
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 14.dp, vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Surface(
                onClick = {
                    onClose()
                    onOpenComputers()
                },
                modifier = Modifier.weight(1f),
                shape = RoundedCornerShape(8.dp),
                color = p4d.inset,
                border = BorderStroke(1.dp, p4d.line),
            ) {
                Row(
                    modifier = Modifier
                        .height(38.dp)
                        .padding(horizontal = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Icon(
                        Icons.Rounded.Computer,
                        contentDescription = null,
                        modifier = Modifier.size(17.dp),
                        tint = p4d.textMuted,
                    )
                    Text(
                        text = currentHost?.displayName ?: "选择主机",
                        modifier = Modifier.weight(1f),
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        fontSize = 13.sp,
                        color = p4d.text,
                    )
                    Icon(
                        Icons.Rounded.KeyboardArrowDown,
                        contentDescription = null,
                        modifier = Modifier.size(16.dp),
                        tint = p4d.textFaint,
                    )
                }
            }
            IconButton(
                onClick = {
                    onClose()
                    onOpenSettings()
                },
                modifier = Modifier.size(38.dp),
            ) {
                Icon(Icons.Rounded.Settings, contentDescription = "设置", modifier = Modifier.size(20.dp), tint = p4d.textMuted)
            }
        }
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun SidebarSessionRow(
    row: RemoteThreadIndexRow,
    pinned: Boolean,
    onOpen: () -> Unit,
    onTogglePin: () -> Unit,
) {
    val p4d = p4dColors()
    val thread = row.summary
    var menuOpen by remember { mutableStateOf(false) }
    val statusKind = when {
        row.hasAnyAttention -> "unread"
        row.hasAnyRunning -> "processing"
        else -> "idle"
    }

    Box(Modifier.padding(horizontal = 14.dp)) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(8.dp))
                .combinedClickable(
                    onClick = onOpen,
                    onLongClick = { menuOpen = true },
                )
                .heightIn(min = 42.dp)
                .padding(start = 8.dp, end = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            AgentAvatar(harness = thread.harness, state = statusKind, size = 18)
            Spacer(Modifier.width(9.dp))
            Text(
                text = thread.title.ifBlank { "未命名会话" },
                modifier = Modifier.weight(1f),
                maxLines = 1,
                fontSize = 14.sp,
                color = p4d.text,
                overflow = TextOverflow.Ellipsis,
            )
            Box(Modifier.width(42.dp), contentAlignment = Alignment.CenterEnd) {
                if (pinned) {
                    Icon(
                        Icons.Rounded.PushPin,
                        contentDescription = "已置顶",
                        modifier = Modifier.size(13.dp),
                        tint = p4d.accentInk,
                    )
                } else {
                    Text(
                        text = formatDrawerTime(thread.updatedAtMs).ifBlank { thread.updatedLabel },
                        fontSize = 10.sp,
                        fontFamily = FontFamily.Monospace,
                        maxLines = 1,
                        color = p4d.textFaint,
                        style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
                    )
                }
            }
        }
        DropdownMenu(
            expanded = menuOpen,
            onDismissRequest = { menuOpen = false },
            containerColor = p4d.floating,
        ) {
            DropdownMenuItem(
                text = { Text(if (pinned) "取消置顶" else "置顶", color = p4d.text) },
                leadingIcon = { Icon(Icons.Rounded.PushPin, contentDescription = null, modifier = Modifier.size(17.dp), tint = p4d.textMuted) },
                onClick = {
                    menuOpen = false
                    onTogglePin()
                },
            )
        }
    }
}
