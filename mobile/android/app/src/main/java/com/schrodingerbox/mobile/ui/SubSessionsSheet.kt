@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package com.schrodingerbox.mobile.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.schrodingerbox.mobile.SubSessionFilterMode
import com.schrodingerbox.mobile.SubSessionsState
import com.schrodingerbox.mobile.data.RemoteSharedWorkspaceInfo
import com.schrodingerbox.mobile.data.RemoteThreadIndexRow
import com.schrodingerbox.mobile.data.ThreadRef
import com.schrodingerbox.mobile.ui.theme.sbColors

private sealed interface FlatSubTreeEntry {
    val key: String

    data class Node(
        val row: RemoteThreadIndexRow,
        val depth: Int,
        val pathToRow: List<ThreadRef>,
        val hasExpandableChildren: Boolean,
        val isExpanded: Boolean,
    ) : FlatSubTreeEntry {
        override val key: String get() = "node-${row.summary.hostId}-${row.summary.threadId}"
    }

    data class Loading(val parentId: String, val depth: Int) : FlatSubTreeEntry {
        override val key: String get() = "loading-$parentId"
    }

    data class Error(val parentId: String, val depth: Int, val message: String) : FlatSubTreeEntry {
        override val key: String get() = "err-$parentId"
    }

    data class LoadMore(val parentId: String, val depth: Int) : FlatSubTreeEntry {
        override val key: String get() = "more-$parentId"
    }
}

/**
 * 1:1 with Overlay 1 (`sheet-subthreads`) in `android-v2-design-demo.html`:
 * Secondary BottomSheet showing hierarchical L1/L2+ delegated sub-sessions with
 * filtering (`全部子会话` / `待处理` / `定时与自动`), lazy child expansion,
 * hairline L-shaped tree connectors, and one-tap navigation into any node.
 */
@Composable
internal fun SubSessionsSheet(
    state: SubSessionsState,
    activeThreadId: String,
    rootSummarySubtitle: String,
    workspaces: List<RemoteSharedWorkspaceInfo> = emptyList(),
    onSelectFilter: (SubSessionFilterMode) -> Unit,
    onToggleExpand: (String) -> Unit,
    onLoadMore: (String) -> Unit,
    onLoadMoreAutomation: () -> Unit,
    onLoadMoreLegacy: () -> Unit,
    onRefresh: () -> Unit,
    onOpenRoot: () -> Unit,
    onOpenChild: (RemoteThreadIndexRow, List<ThreadRef>) -> Unit,
    onDismiss: () -> Unit,
) {
    val sb = sbColors()
    val wsById = remember(workspaces) { workspaces.associateBy { it.sharedWorkspaceId } }
    val rootRef = remember(state.rootHostId, state.rootThreadId, state.rootWorkspaceId, state.rootTitle) {
        ThreadRef(
            hostId = state.rootHostId,
            threadId = state.rootThreadId,
            sharedWorkspaceId = state.rootWorkspaceId,
            title = state.rootTitle,
        )
    }

    val flatTree = remember(state.childrenByParent, state.expandedParents, state.rootThreadId, rootRef) {
        val out = mutableListOf<FlatSubTreeEntry>()
        val visited = hashSetOf(state.rootThreadId)

        fun visit(parentId: String, depth: Int, ancestorPath: List<ThreadRef>) {
            val page = state.childrenByParent[parentId] ?: return
            if (page.isLoading && page.rows.isEmpty()) {
                out.add(FlatSubTreeEntry.Loading(parentId, depth))
                return
            }
            if (page.errorMessage != null && page.rows.isEmpty()) {
                out.add(FlatSubTreeEntry.Error(parentId, depth, page.errorMessage))
                return
            }
            for (row in page.rows) {
                val tid = row.summary.threadId
                if (!visited.add(tid)) continue
                val ref = ThreadRef(
                    hostId = row.summary.hostId,
                    threadId = tid,
                    sharedWorkspaceId = row.summary.sharedWorkspaceId,
                    title = row.summary.title,
                )
                val nextPath = ancestorPath + ref
                val expandable = (row.directChildCount ?: 0) > 0 || (row.childCount ?: 0) > 0
                val expanded = tid in state.expandedParents
                out.add(
                    FlatSubTreeEntry.Node(
                        row = row,
                        depth = depth,
                        pathToRow = nextPath,
                        hasExpandableChildren = expandable,
                        isExpanded = expanded,
                    )
                )
                if (expandable && expanded) {
                    visit(tid, (depth + 1).coerceAtMost(3), nextPath)
                }
            }
            if (page.isLoading && page.rows.isNotEmpty()) {
                out.add(FlatSubTreeEntry.Loading(parentId, depth))
            } else if (page.hasMore) {
                out.add(FlatSubTreeEntry.LoadMore(parentId, depth))
            }
        }

        visit(state.rootThreadId, 1, listOf(rootRef))
        out
    }

    val rootPage = state.childrenByParent[state.rootThreadId]
    val countKnown = rootPage != null && !rootPage.isLoading && rootPage.errorMessage == null
    val totalCount = rootPage?.rows?.sumOf { 1 + (it.childCount ?: 0) }
    val pendingCount = rootPage?.rows?.sumOf {
        (if (it.selfNeedsAttention) 1 else 0) + (it.attentionChildCount ?: 0)
    }
    val runningCount = rootPage?.rows?.sumOf {
        (if (it.summary.state.isRunning) 1 else 0) + (it.runningChildCount ?: 0)
    }

    // P1-R1-14: Never misrepresent loading/error/truncated counts as authoritative 0 or complete totals!
    val headerTitle = when {
        state.filterMode == SubSessionFilterMode.AUTOMATION -> {
            if (state.isLoadingAutomation && state.automationRows.isEmpty()) "定时与自动会话"
            else if (state.automationHasMore) "定时与自动会话 (${state.automationRows.size}+)"
            else "定时与自动会话 (${state.automationRows.size})"
        }
        !countKnown || totalCount == null -> "子会话层级面板"
        rootPage?.hasMore == true || state.isLegacyIncomplete -> "子会话层级面板 (${totalCount}+)"
        else -> "子会话层级面板 ($totalCount)"
    }

    val headerSubtitle = when {
        state.filterMode == SubSessionFilterMode.AUTOMATION -> "当前工作区定时与自动运行会话 · 点击直接查看"
        state.isLegacyIncomplete -> "旧版主机局部子树 · 统计可能不完整，支持继续扫描"
        !countKnown -> "正在加载子会话层级…"
        rootPage?.hasMore == true -> "当前已加载 ${pendingCount ?: 0} 待处理 · ${runningCount ?: 0} 运行中（存在更多分页）"
        else -> "${pendingCount ?: 0} 待处理 · ${runningCount ?: 0} 运行中 · 点击任意节点切入"
    }

    SbSheet(dismiss = onDismiss, containerColor = sb.floating) {
        SheetHeader(
            title = headerTitle,
            subtitle = headerSubtitle,
            dismiss = onDismiss,
            action = {
                IconButton(onClick = onRefresh, modifier = Modifier.size(34.dp)) {
                    Icon(Icons.Rounded.Refresh, contentDescription = "刷新", modifier = Modifier.size(18.dp), tint = sb.textMuted)
                }
            },
        )

        // Filter strip: 全部子会话 / 待处理 / 定时与自动 (disable unsupported automation on legacy hosts)
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .horizontalScroll(rememberScrollState())
                .padding(horizontal = 16.dp, vertical = 10.dp),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            val availableModes = if (state.isLegacyIncomplete) {
                listOf(SubSessionFilterMode.ALL, SubSessionFilterMode.ATTENTION)
            } else {
                SubSessionFilterMode.entries
            }
            availableModes.forEach { mode ->
                val active = state.filterMode == mode
                val shape = RoundedCornerShape(6.dp)
                Box(
                    modifier = Modifier
                        .height(30.dp)
                        .clip(shape)
                        .background(if (active) sb.accentSoft else sb.inset)
                        .border(1.dp, if (active) sb.brand else sb.line, shape)
                        .clickable { onSelectFilter(mode) }
                        .padding(horizontal = 10.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = mode.label,
                        fontSize = 12.sp,
                        fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
                        color = if (active) sb.accentInk else sb.textMuted,
                        maxLines = 1,
                    )
                }
            }
        }

        // P2-R1-07 / P2-R12-05 / P2-R13-02 / P2-R13-03: Use weight(1f, fill = false) governed by
        // SbSheet's 78% maxHeight; track visible Automation reading anchor + scroll offset + user
        // drag intent, and explicitly restore index+offset once after silent refresh shifts (even
        // beyond Compose Foundation 1.8.0's NearestRangeKeyIndexMap 190-item window!).
        val listState = rememberLazyListState()
        val latestSubState by rememberUpdatedState(state)
        val programmaticScrolling = remember { java.util.concurrent.atomic.AtomicBoolean(false) }
        LaunchedEffect(listState, state.filterMode) {
            if (state.filterMode != SubSessionFilterMode.AUTOMATION) return@LaunchedEffect
            var prevDragging: Boolean? = null
            snapshotFlow {
                val cur = latestSubState
                val idx = listState.firstVisibleItemIndex
                val off = listState.firstVisibleItemScrollOffset
                val dragging = listState.isScrollInProgress
                val restoring = cur.pendingAutomationAnchorThreadId != null
                val row = if (!restoring && cur.automationError == null && !cur.isLoadingAutomation) {
                    cur.automationRows.getOrNull(idx)?.summary
                } else null
                listOf<Any?>(idx, off, dragging, restoring, row?.threadId, row?.updatedAtMs)
            }.collect { snap ->
                val idx = snap[0] as Int
                val off = snap[1] as Int
                val dragging = snap[2] as Boolean
                val restoring = snap[3] as Boolean
                val tid = snap[4] as String?
                val ts = snap[5] as Long?
                val sink = latestSubState.automationAnchorSink
                val userDragging = dragging && !programmaticScrolling.get()
                if (prevDragging != userDragging) {
                    prevDragging = userDragging
                    sink?.onUserScrollStateChanged(userDragging)
                }
                if (!restoring && tid != null) {
                    sink?.onVisible(tid, ts, idx, off)
                }
            }
        }
        LaunchedEffect(
            state.filterMode,
            state.pendingAutomationAnchorThreadId,
            state.pendingAutomationAnchorOffset,
            state.automationRows,
        ) {
            if (state.filterMode != SubSessionFilterMode.AUTOMATION) return@LaunchedEffect
            val targetTid = state.pendingAutomationAnchorThreadId ?: return@LaunchedEffect
            val sink = state.automationAnchorSink
            if (listState.isScrollInProgress && !programmaticScrolling.get()) {
                sink?.onClearPendingAnchor()
                return@LaunchedEffect
            }
            val targetIdx = state.automationRows.indexOfFirst { it.summary.threadId == targetTid }
            if (targetIdx >= 0) {
                programmaticScrolling.set(true)
                try {
                    listState.scrollToItem(targetIdx, state.pendingAutomationAnchorOffset.coerceAtLeast(0))
                } finally {
                    programmaticScrolling.set(false)
                }
            }
            sink?.onClearPendingAnchor()
        }
        LazyColumn(
            state = listState,
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f, fill = false)
                .heightIn(min = 220.dp)
                .padding(horizontal = 16.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (state.filterMode == SubSessionFilterMode.AUTOMATION) {
                if (state.isLoadingAutomation && state.automationRows.isEmpty()) {
                    item("auto-loading") {
                        Box(Modifier.fillMaxWidth().padding(vertical = 48.dp), contentAlignment = Alignment.Center) {
                            DeliveryLoadingMark(20)
                        }
                    }
                } else if (state.automationError != null) {
                    item("auto-err") {
                        SubTreeErrorRow(message = state.automationError, onRetry = onRefresh)
                    }
                } else if (state.automationRows.isEmpty()) {
                    item("auto-empty") {
                        Box(Modifier.fillMaxWidth().padding(vertical = 44.dp), contentAlignment = Alignment.Center) {
                            Text("当前工作区暂无定时或自动运行会话", fontSize = 13.sp, color = sb.textMuted)
                        }
                    }
                } else {
                    items(state.automationRows, key = { "auto-${it.summary.threadId}" }) { row ->
                        val nodeWsLabel = row.summary.sharedWorkspaceId
                            ?.takeIf { it.isNotBlank() && it != state.rootWorkspaceId }
                            ?.let { wsById[it]?.name ?: it }
                        SubTreeNodeCard(
                            row = row,
                            depth = 0,
                            isCurrent = row.summary.threadId == activeThreadId,
                            workspaceLabel = nodeWsLabel,
                            hasExpandable = false,
                            isExpanded = false,
                            onToggleExpand = {},
                            onClick = {
                                onOpenChild(
                                    row,
                                    listOf(
                                        ThreadRef(
                                            row.summary.hostId,
                                            row.summary.threadId,
                                            row.summary.sharedWorkspaceId,
                                            row.summary.title,
                                        )
                                    ),
                                )
                            },
                        )
                    }
                    // P1-R1-11: Automation tab pagination
                    if (state.automationHasMore) {
                        item("auto-load-more") {
                            Box(Modifier.fillMaxWidth().padding(vertical = 8.dp), contentAlignment = Alignment.Center) {
                                if (state.isLoadingMoreAutomation) {
                                    DeliveryLoadingMark(16)
                                } else {
                                    TextButton(onClick = onLoadMoreAutomation) {
                                        Text("加载更多定时会话", fontSize = 12.5.sp, color = sb.accentInk)
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                // Top root session node (1:1 with demo `.tree-node`, honest label when path truncated `P1-R1-14`)
                item("root-node") {
                    val isAtRoot = activeThreadId == state.rootThreadId
                    val shape = RoundedCornerShape(8.dp)
                    val rootPrefix = if (state.rootPathComplete) "主会话" else "最高可见上级"
                    Surface(
                        onClick = {
                            if (!isAtRoot) onOpenRoot() else onDismiss()
                        },
                        shape = shape,
                        color = if (isAtRoot) sb.accentSoft else sb.panel,
                        border = BorderStroke(1.dp, if (isAtRoot) sb.brand else sb.line),
                    ) {
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 12.dp, vertical = 10.dp),
                            verticalArrangement = Arrangement.spacedBy(5.dp),
                        ) {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                Text(
                                    text = "$rootPrefix · ${state.rootTitle}",
                                    modifier = Modifier.weight(1f),
                                    fontSize = 13.5.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = sb.text,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                SbEngineTag(
                                    text = if (isAtRoot) "当前所在" else if (state.rootPathComplete) "切回主会话" else "切回上级",
                                    textColor = if (isAtRoot) sb.accentInk else sb.textMuted,
                                    borderColor = if (isAtRoot) sb.wishBorder else sb.line,
                                )
                            }
                            Text(
                                text = rootSummarySubtitle.ifBlank { "顶层协调会话" },
                                fontSize = 11.5.sp,
                                color = sb.textMuted,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                }

                if (flatTree.isEmpty()) {
                    item("empty-children") {
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(vertical = 36.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = if (state.filterMode == SubSessionFilterMode.ATTENTION) {
                                    "当前没有待处理的派生子会话"
                                } else {
                                    "当前主会话暂无派生子会话"
                                },
                                fontSize = 13.sp,
                                color = sb.textMuted,
                            )
                        }
                    }
                } else {
                    items(flatTree, key = { it.key }) { entry ->
                        when (entry) {
                            is FlatSubTreeEntry.Node -> {
                                val nodeWsLabel = entry.row.summary.sharedWorkspaceId
                                    ?.takeIf { it.isNotBlank() && it != state.rootWorkspaceId }
                                    ?.let { wsById[it]?.name ?: it }
                                SubTreeNodeCard(
                                    row = entry.row,
                                    depth = entry.depth,
                                    isCurrent = entry.row.summary.threadId == activeThreadId,
                                    workspaceLabel = nodeWsLabel,
                                    hasExpandable = entry.hasExpandableChildren,
                                    isExpanded = entry.isExpanded,
                                    onToggleExpand = { onToggleExpand(entry.row.summary.threadId) },
                                    onClick = { onOpenChild(entry.row, entry.pathToRow) },
                                )
                            }
                            is FlatSubTreeEntry.Loading -> Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(start = (entry.depth * 16).dp, top = 8.dp, bottom = 8.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                DeliveryLoadingMark(16)
                                Text("正在加载子会话…", fontSize = 12.sp, color = sb.textMuted)
                            }
                            is FlatSubTreeEntry.Error -> Box(
                                modifier = Modifier.padding(start = ((entry.depth - 1).coerceAtLeast(0) * 16).dp)
                            ) {
                                SubTreeErrorRow(message = entry.message, onRetry = onRefresh)
                            }
                            is FlatSubTreeEntry.LoadMore -> Box(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(start = (entry.depth * 16).dp),
                                contentAlignment = Alignment.CenterStart,
                            ) {
                                TextButton(onClick = { onLoadMore(entry.parentId) }) {
                                    Text("加载更多子会话", fontSize = 12.5.sp, color = sb.accentInk)
                                }
                            }
                        }
                    }
                }

                // P1-R1-13: Legacy host continuation scan button
                if (state.isLegacyIncomplete && state.legacyHasMore) {
                    item("legacy-scan-more") {
                        Box(Modifier.fillMaxWidth().padding(vertical = 8.dp), contentAlignment = Alignment.Center) {
                            if (state.isLoadingMoreLegacy) {
                                DeliveryLoadingMark(16)
                            } else {
                                TextButton(onClick = onLoadMoreLegacy) {
                                    Text("继续扫描更多历史会话以补全子树", fontSize = 12.5.sp, color = sb.accentInk)
                                }
                            }
                        }
                    }
                }
            }

            item("bottom-spacer") {
                Spacer(Modifier.height(16.dp))
            }
        }
    }
}

@Composable
private fun SubTreeNodeCard(
    row: RemoteThreadIndexRow,
    depth: Int,
    isCurrent: Boolean,
    workspaceLabel: String? = null,
    hasExpandable: Boolean,
    isExpanded: Boolean,
    onToggleExpand: () -> Unit,
    onClick: () -> Unit,
) {
    val sb = sbColors()
    val clampedIndent = (depth.coerceIn(0, 2) * 16).dp
    val shape = RoundedCornerShape(8.dp)
    val summary = row.summary
    val dotColor = when {
        row.selfNeedsAttention || (row.attentionChildCount ?: 0) > 0 -> sb.caution
        summary.state.isRunning || (row.runningChildCount ?: 0) > 0 -> sb.sigRun
        else -> sb.good
    }
    val pulse = !row.selfNeedsAttention && (summary.state.isRunning || (row.runningChildCount ?: 0) > 0)
    val phaseText = delegationPhaseLabel(summary.delegationPhase)
    val detailLine = buildString {
        if (row.pendingInteractions.isNotEmpty()) {
            append("待处理：")
            append(row.pendingInteractions.first().summary.ifBlank { "等待人工确认" })
            if (!workspaceLabel.isNullOrBlank()) {
                append(" · ")
                append(workspaceLabel)
            }
        } else {
            append(summary.state.label())
            if (!summary.modelId.isNullOrBlank()) {
                append(" · ")
                append(summary.modelId)
            }
            if (!workspaceLabel.isNullOrBlank()) {
                append(" · ")
                append(workspaceLabel)
            }
            if (!phaseText.isNullOrBlank()) {
                append(" · ")
                append(phaseText)
            }
            val nested = row.childCount ?: 0
            if (nested > 0) {
                append(" · 含 $nested 下级")
            }
        }
    }

    Box(
        modifier = Modifier
            .fillMaxWidth()
            .padding(start = clampedIndent)
            .drawBehind {
                // P2-R1-07: L-shaped tree connector starting at -10dp with 4dp bottom-left corner radius
                if (depth > 0) {
                    val strokePx = 1.dp.toPx()
                    val x = (-10).dp.toPx()
                    val topY = (-10).dp.toPx()
                    val midY = size.height * 0.5f
                    val endX = (-1).dp.toPx()
                    val r = 4.dp.toPx().coerceAtMost((midY - topY) / 2f).coerceAtMost((endX - x) / 2f)
                    val path = Path().apply {
                        moveTo(x, topY)
                        lineTo(x, midY - r)
                        quadraticTo(x, midY, x + r, midY)
                        lineTo(endX, midY)
                    }
                    drawPath(
                        path = path,
                        color = sb.lineStrong,
                        style = Stroke(width = strokePx, cap = StrokeCap.Round, join = StrokeJoin.Round),
                    )
                }
            },
    ) {
        Surface(
            onClick = onClick,
            shape = shape,
            color = if (isCurrent) sb.accentSoft else sb.panel,
            border = BorderStroke(1.dp, if (isCurrent) sb.brand else sb.line),
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 12.dp, vertical = 10.dp),
                verticalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    if (hasExpandable) {
                        Box(
                            modifier = Modifier
                                .size(22.dp)
                                .clip(RoundedCornerShape(4.dp))
                                .clickable(onClick = onToggleExpand),
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(
                                imageVector = if (isExpanded) Icons.Rounded.KeyboardArrowDown else Icons.AutoMirrored.Rounded.KeyboardArrowRight,
                                contentDescription = if (isExpanded) "收起下级" else "展开下级",
                                modifier = Modifier.size(16.dp),
                                tint = sb.textMuted,
                            )
                        }
                    }
                    SbStatusDot(color = dotColor, pulse = pulse, size = 6.dp)
                    SbEngineTag(text = harnessDisplayName(summary.harness))
                    Text(
                        text = summary.title,
                        modifier = Modifier.weight(1f),
                        fontSize = 13.5.sp,
                        fontWeight = FontWeight.Medium,
                        color = sb.text,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = formatRelativeTime(summary.updatedAtMs, summary.updatedLabel),
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        color = sb.textFaint,
                        maxLines = 1,
                        style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
                    )
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Text(
                        text = detailLine,
                        modifier = Modifier.weight(1f),
                        fontSize = 12.sp,
                        color = if (row.selfNeedsAttention) sb.accentInk else sb.textMuted,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                    if (row.hasSubSessions) {
                        SbSubSessionMicroPill(row = row)
                    }
                }
            }
        }
    }
}

@Composable
private fun SubTreeErrorRow(message: String, onRetry: () -> Unit) {
    val sb = sbColors()
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(8.dp))
            .background(sb.badSoft)
            .border(1.dp, sb.bad.copy(alpha = 0.4f), RoundedCornerShape(8.dp))
            .padding(horizontal = 12.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Text(
            text = message,
            modifier = Modifier.weight(1f),
            fontSize = 12.sp,
            color = sb.bad,
            maxLines = 2,
            overflow = TextOverflow.Ellipsis,
        )
        TextButton(onClick = onRetry) {
            Text("重试", fontSize = 12.sp, color = sb.accentInk, fontWeight = FontWeight.SemiBold)
        }
    }
}
