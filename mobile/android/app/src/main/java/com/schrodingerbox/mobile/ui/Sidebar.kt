package com.schrodingerbox.mobile.ui

import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.isSystemInDarkTheme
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
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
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
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.schrodingerbox.mobile.HomeUiState
import com.schrodingerbox.mobile.data.PairedHostRecord
import com.schrodingerbox.mobile.data.RemoteSharedWorkspaceInfo
import com.schrodingerbox.mobile.data.RemoteThreadSummary
import com.schrodingerbox.mobile.data.ThreadRunState
import com.schrodingerbox.mobile.ui.theme.SbStyle

/**
 * 1:1 parity with dudu Sidebar.kt:
 * 79% width (max 360dp), 28dp right corners, brand header + new session "+",
 * capsule search bar, workspace filter + session list, and bottom host selector + settings.
 */
@Composable
internal fun SbSidebar(
    currentHost: PairedHostRecord?,
    homeState: HomeUiState,
    pinnedIds: Set<String>,
    onNewSession: () -> Unit,
    onOpenSearch: () -> Unit,
    onSelectWorkspace: (String?) -> Unit,
    onOpenThread: (RemoteThreadSummary) -> Unit,
    onTogglePin: (String) -> Unit,
    onOpenComputers: () -> Unit,
    onOpenSettings: () -> Unit,
    onClose: () -> Unit,
) {
    val width = (LocalConfiguration.current.screenWidthDp * 0.79f).coerceAtMost(360f).dp
    var collapsedWorkspaces by remember { mutableStateOf(setOf<String>()) }
    val selectedColor = if (isSystemInDarkTheme()) {
        MaterialTheme.colorScheme.surfaceContainerHighest
    } else {
        SbStyle.SelectedRowLight
    }

    val groupedThreads = remember(homeState.threads, homeState.workspaces, pinnedIds) {
        val sorted = homeState.threads.sortedWith(
            compareByDescending<RemoteThreadSummary> { it.threadId in pinnedIds }
                .thenByDescending { it.updatedAtMs }
        )
        sorted.groupBy { it.sharedWorkspaceId }
    }

    ModalDrawerSheet(
        modifier = Modifier.width(width),
        drawerContainerColor = MaterialTheme.colorScheme.background,
        drawerShape = RoundedCornerShape(topEnd = 28.dp, bottomEnd = 28.dp),
    ) {
        // Header: Brand title + New session button
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(start = 24.dp, end = 12.dp, top = 8.dp, bottom = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = "薛定谔的魔盒",
                modifier = Modifier.weight(1f),
                fontSize = 21.sp,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            IconButton(
                onClick = {
                    onClose()
                    onNewSession()
                },
                enabled = homeState.capabilities?.canCreateThread != false && homeState.workspaces.isNotEmpty(),
            ) {
                Icon(Icons.Rounded.Add, contentDescription = "新建会话", modifier = Modifier.size(22.dp))
            }
        }

        // Capsule search trigger
        Surface(
            onClick = {
                onClose()
                onOpenSearch()
            },
            modifier = Modifier.padding(horizontal = 16.dp),
            shape = RoundedCornerShape(50),
            color = MaterialTheme.colorScheme.surfaceContainer,
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(44.dp)
                    .padding(horizontal = 14.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Icon(
                    Icons.Rounded.Search,
                    contentDescription = null,
                    modifier = Modifier.size(18.dp),
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Text(
                    text = "搜索会话内容…",
                    fontSize = 14.sp,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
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
                        .padding(horizontal = 16.dp)
                        .clip(RoundedCornerShape(12.dp))
                        .background(if (chosen) selectedColor else Color.Transparent)
                        .selectable(chosen, role = Role.Button) {
                            onSelectWorkspace(null)
                            onClose()
                        }
                        .heightIn(min = 44.dp)
                        .padding(horizontal = 10.dp, vertical = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Icon(
                        Icons.Rounded.FolderOpen,
                        contentDescription = null,
                        modifier = Modifier.size(20.dp),
                        tint = MaterialTheme.colorScheme.onSurface,
                    )
                    Text(
                        text = "全部工作区",
                        fontSize = 15.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }

            // Section header
            item("ws-header") {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(start = 24.dp, end = 16.dp, top = 16.dp, bottom = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = "工作区",
                        modifier = Modifier.weight(1f),
                        fontSize = 13.sp,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }

            if (homeState.isRefreshing && homeState.threads.isEmpty() && homeState.workspaces.isEmpty()) {
                item("loading") {
                    Row(
                        modifier = Modifier.padding(horizontal = 24.dp, vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        DeliveryLoadingMark(16)
                        Text(
                            text = "正在加载会话",
                            fontSize = 12.sp,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
            }

            // Workspaces and their sessions
            homeState.workspaces.forEach { ws: RemoteSharedWorkspaceInfo ->
                val isCollapsed = ws.sharedWorkspaceId in collapsedWorkspaces
                val wsThreads = groupedThreads[ws.sharedWorkspaceId].orEmpty()
                item("ws-${ws.sharedWorkspaceId}") {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 12.dp),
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
                            contentPadding = PaddingValues(horizontal = 12.dp, vertical = 4.dp),
                        ) {
                            Text(
                                text = ws.name,
                                fontSize = 14.sp,
                                color = if (homeState.selectedWorkspaceId == ws.sharedWorkspaceId) {
                                    SbStyle.BrandBlue
                                } else {
                                    MaterialTheme.colorScheme.onSurfaceVariant
                                },
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            if (isCollapsed) {
                                Spacer(Modifier.width(2.dp))
                                Icon(
                                    Icons.AutoMirrored.Rounded.KeyboardArrowRight,
                                    contentDescription = null,
                                    modifier = Modifier.size(14.dp),
                                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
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
                            Text(
                                text = "筛选",
                                fontSize = 12.sp,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    }
                }

                if (!isCollapsed) {
                    items(wsThreads.take(8), key = { "drawer-${it.threadId}" }) { thread ->
                        SidebarSessionRow(
                            thread = thread,
                            pinned = thread.threadId in pinnedIds,
                            onOpen = {
                                onClose()
                                onOpenThread(thread)
                            },
                            onTogglePin = { onTogglePin(thread.threadId) },
                        )
                    }
                }
            }

            if (homeState.workspaces.isEmpty() && homeState.threads.isEmpty() && !homeState.isRefreshing) {
                item("empty") {
                    Text(
                        text = "暂无会话",
                        modifier = Modifier.padding(horizontal = 24.dp, vertical = 8.dp),
                        fontSize = 13.sp,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        }

        // Bottom bar: Host switcher pill + Settings button
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 16.dp, vertical = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            FilledTonalButton(
                onClick = {
                    onClose()
                    onOpenComputers()
                },
                modifier = Modifier.weight(1f),
                colors = ButtonDefaults.filledTonalButtonColors(
                    containerColor = MaterialTheme.colorScheme.surface,
                    contentColor = MaterialTheme.colorScheme.onSurface,
                ),
            ) {
                Icon(
                    Icons.Rounded.Computer,
                    contentDescription = null,
                    modifier = Modifier.size(19.dp),
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Spacer(Modifier.width(8.dp))
                Text(
                    text = currentHost?.displayName ?: "选择主机",
                    modifier = Modifier.weight(1f, fill = false),
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    fontSize = 14.sp,
                )
                Spacer(Modifier.width(6.dp))
                Icon(
                    Icons.Rounded.KeyboardArrowDown,
                    contentDescription = null,
                    modifier = Modifier.size(16.dp),
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            Spacer(Modifier.width(8.dp))
            IconButton(
                onClick = {
                    onClose()
                    onOpenSettings()
                },
            ) {
                Icon(Icons.Rounded.Settings, contentDescription = "设置", modifier = Modifier.size(22.dp))
            }
        }
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun SidebarSessionRow(
    thread: RemoteThreadSummary,
    pinned: Boolean,
    onOpen: () -> Unit,
    onTogglePin: () -> Unit,
) {
    var menuOpen by remember { mutableStateOf(false) }
    val statusKind = when {
        thread.state.isRunning -> "processing"
        thread.pendingInteractionCount > 0 || thread.state is ThreadRunState.NeedsAttention -> "unread"
        else -> "idle"
    }

    Box(Modifier.padding(horizontal = 16.dp)) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(11.dp))
                .combinedClickable(
                    onClick = onOpen,
                    onLongClick = { menuOpen = true },
                )
                .heightIn(min = 46.dp)
                .padding(start = 10.dp, end = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            AgentAvatar(harness = thread.harness, state = statusKind, size = 20)
            Spacer(Modifier.width(10.dp))
            Text(
                text = thread.title.ifBlank { "未命名会话" },
                modifier = Modifier.weight(1f),
                maxLines = 1,
                fontSize = 15.sp,
                overflow = TextOverflow.Ellipsis,
            )
            Box(Modifier.width(44.dp), contentAlignment = Alignment.Center) {
                if (pinned) {
                    Icon(
                        Icons.Rounded.PushPin,
                        contentDescription = "已置顶",
                        modifier = Modifier.size(15.dp),
                        tint = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                } else {
                    Text(
                        text = formatDrawerTime(thread.updatedAtMs).ifBlank { thread.updatedLabel },
                        fontSize = 10.sp,
                        maxLines = 1,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        }
        DropdownMenu(expanded = menuOpen, onDismissRequest = { menuOpen = false }) {
            DropdownMenuItem(
                text = { Text(if (pinned) "取消置顶" else "置顶") },
                leadingIcon = { Icon(Icons.Rounded.PushPin, contentDescription = null, modifier = Modifier.size(18.dp)) },
                onClick = {
                    menuOpen = false
                    onTogglePin()
                },
            )
        }
    }
}
