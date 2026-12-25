@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package com.pocket4d.mobile.ui

import androidx.activity.BackEventCompat
import androidx.activity.compose.PredictiveBackHandler
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.interaction.DragInteraction
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.Description
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.pocket4d.mobile.P4dViewModel
import com.pocket4d.mobile.ThreadDetailUiState
import com.pocket4d.mobile.data.SequencedTranscriptItem
import com.pocket4d.mobile.data.ThreadKey
import com.pocket4d.mobile.data.ThreadRunState
import com.pocket4d.mobile.data.ToolCallRecord
import com.pocket4d.mobile.data.TranscriptItem
import com.pocket4d.mobile.ui.theme.p4dColors
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.launch

private const val SCROLL_END_OFFSET = 1_000_000

private sealed interface DisplayTranscriptEntry {
    val key: String
    val anchorSeq: Long

    data class User(val seq: Long, val content: String) : DisplayTranscriptEntry {
        override val key: String get() = "u-$seq"
        override val anchorSeq: Long get() = seq
    }

    data class Assistant(val seq: Long, val content: String, val isStreaming: Boolean) : DisplayTranscriptEntry {
        override val key: String get() = "a-$seq"
        override val anchorSeq: Long get() = seq
    }

    data class ProcessGroup(val firstSeq: Long, val records: List<ToolCallRecord>) : DisplayTranscriptEntry {
        override val key: String get() = "p-$firstSeq"
        override val anchorSeq: Long get() = firstSeq
    }

    data class Interaction(val seq: Long, val item: TranscriptItem.Interaction) : DisplayTranscriptEntry {
        override val key: String get() = "i-$seq-${item.card.id}"
        override val anchorSeq: Long get() = seq
    }

    data class Notice(val seq: Long, val content: String) : DisplayTranscriptEntry {
        override val key: String get() = "n-$seq"
        override val anchorSeq: Long get() = seq
    }
}

private fun groupTranscriptItems(items: List<SequencedTranscriptItem>): List<DisplayTranscriptEntry> {
    val out = mutableListOf<DisplayTranscriptEntry>()
    val pendingTools = mutableListOf<ToolCallRecord>()
    var firstToolSeq = -1L

    fun flushTools() {
        if (pendingTools.isNotEmpty()) {
            out.add(DisplayTranscriptEntry.ProcessGroup(firstToolSeq, pendingTools.toList()))
            pendingTools.clear()
            firstToolSeq = -1L
        }
    }

    for (entry in items) {
        when (val item = entry.item) {
            is TranscriptItem.ToolCall -> {
                if (firstToolSeq < 0L) firstToolSeq = entry.itemSeq
                pendingTools.add(item.record)
            }
            is TranscriptItem.UserMessage -> {
                flushTools()
                out.add(DisplayTranscriptEntry.User(entry.itemSeq, item.content))
            }
            is TranscriptItem.AssistantMessage -> {
                flushTools()
                out.add(DisplayTranscriptEntry.Assistant(entry.itemSeq, item.content, item.isStreaming))
            }
            is TranscriptItem.Interaction -> {
                flushTools()
                out.add(DisplayTranscriptEntry.Interaction(entry.itemSeq, item))
            }
            is TranscriptItem.SystemNotice -> {
                flushTools()
                out.add(DisplayTranscriptEntry.Notice(entry.itemSeq, item.content))
            }
        }
    }
    flushTools()
    return out
}

/**
 * 1:1 with View 2 (`view-thread`) in `android-v2-design-demo.html`:
 * - Top AppBar on `p4d.panel` with `⑂ 子会话 N` secondary panel trigger & files/controls actions
 * - Contextual Ancestor Return Bar (`p4d.beacon`) when viewing a sub-session, with clickable
 *   breadcrumb levels and friendly truncation hint when `pathComplete == false`
 * - Wish Slip user message cards, collapsible process timeline, inline file attachment cards
 * - Unified Native 4-Format File Viewer & Secondary Sub-sessions BottomSheet
 */
@Composable
fun ThreadDetailScreen(viewModel: P4dViewModel) {
    val state by viewModel.threadState.collectAsState()
    val filesState by viewModel.filesState.collectAsState()
    val subSessionsState by viewModel.subSessionsState.collectAsState()
    val fileViewerState by viewModel.fileViewerState.collectAsState()
    val homeState by viewModel.homeState.collectAsState()
    val draftsByThread by viewModel.draftsByThread.collectAsState()

    val p4d = p4dColors()

    // P1-R3-01: Include `detailSessionRevision` in Compose key so revocation resets local sheets & `inspectedTool`!
    key(state.hostId, state.threadId, state.detailSessionRevision) {
        val threadKey = remember(state.hostId, state.threadId) { ThreadKey(state.hostId, state.threadId) }
        val savedAnchor = remember(state.hostId, state.threadId) {
            viewModel.getScrollAnchor(state.hostId, state.threadId)
        }
        val coroutine = rememberCoroutineScope()
        val listState = rememberLazyListState(
            initialFirstVisibleItemIndex = savedAnchor?.firstVisibleIndex ?: 0,
            initialFirstVisibleItemScrollOffset = savedAnchor?.firstVisibleOffset ?: 0,
        )
        val density = LocalDensity.current

        val draft = draftsByThread[threadKey].orEmpty()
        var showControlsSheet by remember { mutableStateOf(false) }
        var showFilesSheet by remember { mutableStateOf(false) }
        var filesInitialTab by remember { mutableIntStateOf(1) }
        var inspectedTool by remember { mutableStateOf<ToolCallRecord?>(null) }

        val summary = state.summary
        val isRunning = summary?.state?.isRunning == true
        val runActionSummary = (summary?.state as? ThreadRunState.Running)?.actionSummary.orEmpty()
        val runStartedAt = remember(state.hostId, state.threadId, isRunning) {
            if (isRunning) System.currentTimeMillis() else null
        }

        val workspaceName = remember(homeState.workspaces, state.sharedWorkspaceId, summary?.sharedWorkspaceId) {
            val wsId = state.sharedWorkspaceId ?: summary?.sharedWorkspaceId
            homeState.workspaces.firstOrNull { it.sharedWorkspaceId == wsId }?.name
        }

        val entries = remember(state.items) { groupTranscriptItems(state.items) }
        val lastEntryIndex = entries.size + (if (isRunning) 1 else 0) + (if (filesState.changes.isNotEmpty() && !isRunning) 1 else 0) - 1

        val availableModels = remember(state.capabilities, summary?.harness) {
            val harness = summary?.harness.orEmpty()
            state.capabilities?.modelsByHarness?.entries
                ?.firstOrNull { it.key.equals(harness, ignoreCase = true) }
                ?.value
                .orEmpty()
        }

        // P1-R1-16: Strict `== true` capability checks (never default-allow when capabilities == null!)
        val canReadFiles = state.capabilities?.canReadFiles == true
        val canReadDiff = state.capabilities?.canReadDiff == true
        val canResolveApproval = state.capabilities?.canApprove == true
        val canAnswerQuestion = state.capabilities?.canAnswerQuestion == true
        val canSendMessage = state.capabilities?.canSendMessage == true
        val canStop = state.capabilities?.canStop == true
        val canChangeConfig = state.capabilities?.canChangeConfig == true
        val canFetchOriginal = state.capabilities?.supportsFileBytes == true

        // P1-R2-04: Hide sub-sessions button ONLY when authoritatively confirmed 0 children;
        // keep entry clickable whenever count is unknown, loading, incomplete, or on legacy hosts.
        val subCount = state.rootRollup?.childCount ?: state.rootRollup?.directChildCount
        val subPending = state.rootRollup?.attentionChildCount ?: 0
        val subRunning = state.rootRollup?.runningChildCount ?: 0
        val confirmedZeroSubSessions = !state.isSubSession &&
            !state.isLoadingPath &&
            !state.rootRollupIncomplete &&
            state.rootRollup != null &&
            subCount == 0
        val showSubSessionsButton = !confirmedZeroSubSessions

        val showAnchorExhaustedBanner = state.anchorRestoreExhausted &&
            !state.isLocatingPending &&
            !state.pendingLocateExhausted
        val headerItemCount = (if (state.errorMessage != null) 1 else 0) +
            (if (state.isLocatingPending) 1 else 0) +
            (if (state.pendingLocateExhausted && !state.isLocatingPending) 1 else 0) +
            (if (showAnchorExhaustedBanner) 1 else 0)
        val latestEntries by rememberUpdatedState(entries)
        val latestHeaderCount by rememberUpdatedState(headerItemCount)
        val latestState by rememberUpdatedState(state)

        var following by remember(state.hostId, state.threadId) {
            mutableStateOf(
                savedAnchor?.anchorItemSeq == null &&
                    !state.isRestoringAnchor &&
                    state.anchorTargetSeq == null &&
                    state.pendingLocateTargetSeq == null
            )
        }
        var dragging by remember(state.hostId, state.threadId) { mutableStateOf(false) }
        // P2-R4-01: Never mark `landed = true` while transcript is still empty / restoring saved itemSeq!
        var landed by remember(state.hostId, state.threadId) { mutableStateOf(false) }

        DisposableEffect(state.hostId, state.threadId) {
            onDispose {
                viewModel.flushPersistedScrollAnchors()
            }
        }

        val awayFromEnd by remember {
            derivedStateOf {
                val info = listState.layoutInfo
                val last = info.visibleItemsInfo.lastOrNull()
                if (info.totalItemsCount == 0 || last == null) false
                else if (last.index != info.totalItemsCount - 1) true
                else last.offset + last.size + info.afterContentPadding - info.viewportEndOffset >
                    maxOf(with(density) { 120.dp.roundToPx() }, info.viewportSize.height / 10)
            }
        }

        LaunchedEffect(listState) {
            launch {
                listState.interactionSource.interactions.collect {
                    if (it is DragInteraction.Start) {
                        dragging = true
                        // If user manually scrolls while an exhausted restore/locate banner is shown,
                        // unlock landed state so older-history top loading & fresh anchor saving work!
                        val cur = latestState
                        if (!landed && !cur.isLoading && !cur.isRestoringAnchor && !cur.isLocatingPending && latestEntries.isNotEmpty()) {
                            landed = true
                        }
                    }
                }
            }
            launch {
                snapshotFlow { listState.isScrollInProgress }.collect { if (!it) dragging = false }
            }
            launch {
                snapshotFlow { Triple(dragging, listState.isScrollInProgress, listState.canScrollForward) }
                    .collect { (byHand, moving, more) -> if (byHand && moving) following = !more }
            }
            launch {
                // P2-R4-01: Pause writeback while transcript is empty or anchor/pending restore is active,
                // and ONLY persist when the current visible item resolves a non-null `itemSeq`!
                snapshotFlow { listState.firstVisibleItemIndex to listState.firstVisibleItemScrollOffset }
                    .distinctUntilChanged()
                    .collect { (idx, off) ->
                        val cur = latestState
                        val restoreInFlight = cur.isLoading ||
                            cur.isRestoringAnchor ||
                            cur.anchorTargetSeq != null ||
                            cur.isLocatingPending ||
                            cur.pendingLocateTargetSeq != null
                        if (!landed || restoreInFlight || latestEntries.isEmpty()) return@collect
                        val entryIdx = (idx - latestHeaderCount).coerceIn(0, latestEntries.lastIndex)
                        val anchorSeq = latestEntries[entryIdx].anchorSeq
                        viewModel.saveScrollAnchor(cur.hostId, cur.threadId, anchorSeq, idx, off)
                    }
            }
            snapshotFlow {
                val layout = listState.layoutInfo
                val last = layout.visibleItemsInfo.lastOrNull()
                Triple(following && !dragging && !listState.isScrollInProgress && listState.canScrollForward, layout.totalItemsCount, last?.size)
            }.distinctUntilChanged().collect { (shouldFollow, count, _) ->
                if (shouldFollow && count > 0) {
                    listState.scrollToItem(count - 1, SCROLL_END_OFFSET)
                }
            }
        }

        // P1-R2-12 / P1-R3-08 / P2-R4-01: Restore saved `itemSeq` anchor ONLY when no pending interaction locate holds priority
        LaunchedEffect(state.hostId, state.threadId, state.anchorTargetSeq, state.pendingLocateTargetSeq, state.isLocatingPending, entries.size) {
            if (state.pendingLocateTargetSeq != null || state.isLocatingPending) return@LaunchedEffect
            val targetSeq = state.anchorTargetSeq ?: return@LaunchedEffect
            if (entries.isEmpty()) return@LaunchedEffect
            val entryIdx = entries.indexOfFirst { it.anchorSeq >= targetSeq }
                .takeIf { it >= 0 } ?: entries.lastIndex
            following = false
            listState.scrollToItem(headerItemCount + entryIdx, state.anchorTargetOffset)
            landed = true
            viewModel.clearAnchorTarget()
        }

        // P1-R2-05: Scroll directly to the located pending interaction card once found
        LaunchedEffect(state.hostId, state.threadId, state.pendingLocateTargetSeq, entries.size) {
            val targetSeq = state.pendingLocateTargetSeq ?: return@LaunchedEffect
            if (entries.isEmpty()) return@LaunchedEffect
            val exactIdx = entries.indexOfFirst {
                it is DisplayTranscriptEntry.Interaction && it.seq == targetSeq
            }
            val entryIdx = if (exactIdx >= 0) exactIdx
            else entries.indexOfFirst { it.anchorSeq >= targetSeq }.takeIf { it >= 0 } ?: entries.lastIndex
            following = false
            listState.animateScrollToItem(headerItemCount + entryIdx)
            landed = true
            viewModel.clearPendingLocateTarget()
        }

        // P2-R4-01: Only auto-scroll to bottom when NO saved `itemSeq` anchor or pending locate is active/exhausted!
        LaunchedEffect(
            state.hostId,
            state.threadId,
            state.isLoading,
            state.isRestoringAnchor,
            entries.isNotEmpty(),
            state.anchorTargetSeq,
            state.anchorRestoreExhausted,
            state.pendingLocateTargetSeq,
            state.isLocatingPending,
            state.pendingLocateExhausted,
        ) {
            if (!landed &&
                !state.isLoading &&
                !state.isRestoringAnchor &&
                state.anchorTargetSeq == null &&
                !state.anchorRestoreExhausted &&
                state.pendingLocateTargetSeq == null &&
                !state.isLocatingPending &&
                !state.pendingLocateExhausted &&
                lastEntryIndex >= 0
            ) {
                listState.scrollToItem(headerItemCount + lastEntryIndex, SCROLL_END_OFFSET)
                landed = true
            }
        }

        LaunchedEffect(listState, state.hasMoreHistory, state.isLoadingOlder) {
            snapshotFlow { landed && listState.firstVisibleItemIndex == 0 }
                .distinctUntilChanged()
                .collect { atTop ->
                    if (atTop && state.hasMoreHistory && !state.isLoadingOlder) {
                        viewModel.loadOlderHistory()
                    }
                }
        }

        val backProgress = remember { Animatable(0f) }
        var backFromLeft by remember { mutableStateOf(true) }
        val backMoving by remember { derivedStateOf { backProgress.value > 0f } }
        val backEnabled = !showControlsSheet && !showFilesSheet && inspectedTool == null &&
            !subSessionsState.isOpen && !fileViewerState.isOpen

        PredictiveBackHandler(enabled = backEnabled) { events ->
            var seen = false
            try {
                events.collect { event ->
                    seen = true
                    backFromLeft = event.swipeEdge == BackEventCompat.EDGE_LEFT
                    backProgress.snapTo(event.progress)
                }
                if (seen) backProgress.animateTo(1f, tween(110))
                viewModel.navigateBackInDetail()
            } catch (cancelled: CancellationException) {
                coroutine.launch { backProgress.animateTo(0f, tween(150)) }
                throw cancelled
            }
        }

        Box(
            modifier = Modifier
                .fillMaxSize()
                .then(
                    if (!backMoving) Modifier
                    else Modifier.graphicsLayer {
                        val p = backProgress.value.coerceIn(0f, 1f)
                        val scale = 1f - 0.08f * p
                        scaleX = scale
                        scaleY = scale
                        translationX = (if (backFromLeft) 1f else -1f) * p * size.width * 0.04f
                        alpha = if (p < 0.8f) 1f else 1f - (p - 0.8f) / 0.2f
                        shape = RoundedCornerShape(24.dp.toPx() * minOf(1f, p * 3f))
                        clip = true
                    }
                ),
        ) {
            Scaffold(
                containerColor = p4d.bg,
                topBar = {
                    Column {
                        // 1:1 border-box `.appbar`: total 48dp INCLUDING 1dp bottom hairline, 4dp title inset, controls folded into QuickConfigBar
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
                                    IconButton(
                                        onClick = { viewModel.navigateBackInDetail() },
                                        modifier = Modifier.size(34.dp),
                                    ) {
                                        Icon(
                                            Icons.AutoMirrored.Rounded.ArrowBack,
                                            contentDescription = "返回",
                                            modifier = Modifier.size(20.dp),
                                            tint = p4d.text,
                                        )
                                    }
                                    Column(
                                        modifier = Modifier
                                            .weight(1f)
                                            .padding(horizontal = 4.dp),
                                    ) {
                                        Text(
                                            text = summary?.title ?: state.detailStack.lastOrNull()?.title ?: "会话",
                                            maxLines = 1,
                                            fontSize = 16.sp,
                                            lineHeight = 20.sp,
                                            overflow = TextOverflow.Ellipsis,
                                            fontWeight = FontWeight.SemiBold,
                                            color = p4d.text,
                                        )
                                        val subLine = remember(summary, workspaceName) {
                                            listOfNotNull(
                                                summary?.harness?.let(::harnessDisplayName),
                                                summary?.modelId?.takeIf { it.isNotBlank() },
                                                workspaceName?.takeIf { it.isNotBlank() },
                                            ).joinToString(" · ")
                                        }
                                        if (subLine.isNotBlank()) {
                                            Text(
                                                text = subLine,
                                                maxLines = 1,
                                                fontSize = 11.5.sp,
                                                lineHeight = 14.sp,
                                                overflow = TextOverflow.Ellipsis,
                                                color = p4d.textMuted,
                                            )
                                        }
                                    }

                                    // Secondary Panel Entry: `⑂ 子会话 N` (`P2-R1-08`: 9dp horizontal pad, 12sp)
                                    if (showSubSessionsButton) {
                                        val hasAlert = subPending > 0
                                        val btnShape = RoundedCornerShape(6.dp)
                                        Row(
                                            modifier = Modifier
                                                .height(28.dp)
                                                .clip(btnShape)
                                                .background(if (hasAlert) p4d.cautionSoft else p4d.inset)
                                                .border(1.dp, if (hasAlert) p4d.brand else p4d.lineStrong, btnShape)
                                                .clickable { viewModel.openSubSessionsSheet() }
                                                .padding(horizontal = 9.dp),
                                            verticalAlignment = Alignment.CenterVertically,
                                            horizontalArrangement = Arrangement.spacedBy(5.dp),
                                        ) {
                                            val dotColor = when {
                                                hasAlert -> p4d.caution
                                                subRunning > 0 -> p4d.sigRun
                                                (subCount ?: 0) > 0 -> p4d.good
                                                else -> p4d.textFaint
                                            }
                                            P4dStatusDot(color = dotColor, pulse = !hasAlert && subRunning > 0, size = 5.5.dp)
                                            val label = when {
                                                state.rootRollupIncomplete -> "⑂ 子会话"
                                                (subCount ?: 0) > 0 -> "⑂ 子会话 $subCount"
                                                else -> "⑂ 子会话"
                                            }
                                            Text(
                                                text = label,
                                                fontSize = 12.sp,
                                                fontWeight = FontWeight.SemiBold,
                                                color = if (hasAlert) p4d.accentInk else p4d.text,
                                                maxLines = 1,
                                                style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
                                            )
                                        }
                                    }

                                    if (canReadFiles || canReadDiff) {
                                        IconButton(
                                            onClick = {
                                                filesInitialTab = if (canReadFiles) 1 else 0
                                                viewModel.openFilesDrawer()
                                                showFilesSheet = true
                                            },
                                            modifier = Modifier.size(34.dp),
                                        ) {
                                            Icon(Icons.Rounded.Description, contentDescription = "文件与变更", modifier = Modifier.size(19.dp), tint = p4d.text)
                                        }
                                    }
                                }
                                Box(Modifier.fillMaxWidth().height(1.dp).background(p4d.line))
                            }
                        }

                        // P1-R1-16: Surface capability failure visibly with one-tap retry instead of silently allowing/hiding
                        if (state.capabilities == null && !state.capabilitiesError.isNullOrBlank()) {
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .background(p4d.badSoft)
                                    .padding(horizontal = 14.dp, vertical = 6.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                Text(
                                    text = "权限配置暂不可用，受限操作已锁定",
                                    modifier = Modifier.weight(1f),
                                    fontSize = 11.5.sp,
                                    color = p4d.bad,
                                )
                                Text(
                                    text = "重试",
                                    fontSize = 12.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = p4d.accentInk,
                                    modifier = Modifier.clickable { viewModel.retryDetailCapabilities() },
                                )
                            }
                            Box(Modifier.fillMaxWidth().height(1.dp).background(p4d.line))
                        }

                        // Contextual Ancestor Return Bar when viewing a Sub-session (1:1 `.sub-banner`)
                        if (state.isSubSession || state.pathLoadFailed) {
                            AncestorReturnBanner(
                                state = state,
                                onJumpToAncestor = { idx -> viewModel.navigateToAncestor(idx) },
                                onRetryPath = { viewModel.retryCurrentThreadPath() },
                                onLoadMoreAncestors = { viewModel.loadMoreAncestors() },
                                onReturnMain = {
                                    if (state.detailStack.size > 1) {
                                        viewModel.popToRootThread()
                                    } else {
                                        viewModel.navigateHome()
                                    }
                                },
                            )
                        }
                    }
                },
                bottomBar = {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .background(p4d.bg)
                            .windowInsetsPadding(WindowInsets.navigationBars.union(WindowInsets.ime)),
                    ) {
                        Box(Modifier.fillMaxWidth().height(1.dp).background(p4d.lineSubtle))
                        // P2-R1-06: Dock padding calibrated to Demo (14dp horizontal, 6dp top, 12dp bottom)
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(start = 14.dp, end = 14.dp, top = 6.dp, bottom = 12.dp),
                        ) {
                            if (summary != null) {
                                QuickConfigUpwardBar(
                                    harness = summary.harness,
                                    currentModel = summary.modelId,
                                    currentThinking = summary.thinkingLevel,
                                    availableModels = availableModels,
                                    canChangeConfig = canChangeConfig,
                                    onOpenControls = { showControlsSheet = true },
                                    onUpdateConfig = { modelId, thinking ->
                                        viewModel.updateThreadConfig(modelId, thinking)
                                    },
                                )
                            }
                            FloatingIslandComposer(
                                text = draft,
                                enabled = canSendMessage,
                                canStop = canStop,
                                isRunning = isRunning,
                                isSending = state.isSending,
                                placeholder = when {
                                    state.capabilities == null -> "正在校准主机权限…"
                                    !canSendMessage -> "当前为只读权限"
                                    state.isSubSession -> "发消息控制子会话 (${harnessDisplayName(summary?.harness)})…"
                                    else -> "发消息给当前会话…"
                                },
                                onTextChange = { viewModel.updateDraft(state.hostId, state.threadId, it) },
                                onSend = {
                                    val toSend = draft.trim()
                                    if (toSend.isNotEmpty()) {
                                        following = true
                                        viewModel.sendMessage(toSend)
                                    }
                                },
                                onStop = { viewModel.stopCurrentThread() },
                            )
                        }
                    }
                },
            ) { insets ->
                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(insets),
                ) {
                    when {
                        state.isLoading && entries.isEmpty() -> {
                            Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                                DeliveryLoadingMark(24)
                            }
                        }
                        entries.isEmpty() && !isRunning && state.errorMessage != null -> {
                            Box(
                                modifier = Modifier
                                    .fillMaxSize()
                                    .padding(horizontal = 24.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                InsetCard {
                                    Column(
                                        modifier = Modifier.padding(20.dp),
                                        horizontalAlignment = Alignment.CenterHorizontally,
                                        verticalArrangement = Arrangement.spacedBy(12.dp),
                                    ) {
                                        Icon(
                                            Icons.Rounded.ErrorOutline,
                                            contentDescription = null,
                                            modifier = Modifier.size(30.dp),
                                            tint = p4d.bad,
                                        )
                                        Text(
                                            text = "会话加载失败或不可用",
                                            fontSize = 15.5.sp,
                                            fontWeight = FontWeight.SemiBold,
                                            color = p4d.text,
                                        )
                                        Text(
                                            text = state.errorMessage.orEmpty(),
                                            fontSize = 13.sp,
                                            color = p4d.textMuted,
                                        )
                                        Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                                            OutlinedButton(onClick = { viewModel.navigateBackInDetail() }) {
                                                Text("返回", color = p4d.text)
                                            }
                                            Button(
                                                onClick = {
                                                    viewModel.openThread(
                                                        hostId = state.hostId,
                                                        threadId = state.threadId,
                                                        sharedWorkspaceId = state.sharedWorkspaceId,
                                                    )
                                                },
                                                colors = ButtonDefaults.buttonColors(
                                                    containerColor = p4d.brand,
                                                    contentColor = p4d.brandFg,
                                                ),
                                            ) {
                                                Text("重试", fontWeight = FontWeight.SemiBold)
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        entries.isEmpty() && !isRunning -> {
                            // P2-R1-14: Restrained direct empty state copy
                            Box(Modifier.fillMaxSize().padding(horizontal = 24.dp), contentAlignment = Alignment.Center) {
                                Column(
                                    horizontalAlignment = Alignment.CenterHorizontally,
                                    verticalArrangement = Arrangement.spacedBy(6.dp),
                                ) {
                                    Text(
                                        text = "暂无对话记录",
                                        fontSize = 15.sp,
                                        fontWeight = FontWeight.Medium,
                                        color = p4d.textMuted,
                                    )
                                    Text(
                                        text = if (canSendMessage) "在下方输入消息即可继续当前会话" else "当前会话处于只读查看模式",
                                        fontSize = 12.5.sp,
                                        color = p4d.textFaint,
                                    )
                                }
                            }
                        }
                        else -> {
                            LazyColumn(
                                modifier = Modifier.fillMaxSize(),
                                state = listState,
                                contentPadding = PaddingValues(
                                    start = 16.dp,
                                    end = 16.dp,
                                    top = 14.dp,
                                    bottom = 20.dp,
                                ),
                                verticalArrangement = Arrangement.spacedBy(16.dp),
                            ) {
                                state.errorMessage?.let { err ->
                                    item("error") {
                                        Text(
                                            text = err,
                                            fontSize = 13.sp,
                                            color = p4d.bad,
                                        )
                                    }
                                }

                                if (state.isLocatingPending) {
                                    item("locating-pending") {
                                        Row(
                                            modifier = Modifier.fillMaxWidth(),
                                            horizontalArrangement = Arrangement.Center,
                                            verticalAlignment = Alignment.CenterVertically,
                                        ) {
                                            DeliveryLoadingMark(14, p4d.caution)
                                            Text(
                                                text = "  正在回溯历史以定位待处理交互卡片…",
                                                fontSize = 12.sp,
                                                color = p4d.accentInk,
                                            )
                                        }
                                    }
                                } else if (state.pendingLocateExhausted) {
                                    // P1-R2-05: Interactive continuation trigger when pending card lies beyond first auto-backfill batch
                                    item("locate-pending-more") {
                                        val bannerShape = RoundedCornerShape(8.dp)
                                        Row(
                                            modifier = Modifier
                                                .fillMaxWidth()
                                                .clip(bannerShape)
                                                .background(p4d.beacon)
                                                .border(1.dp, p4d.wishBorder, bannerShape)
                                                .clickable { viewModel.continueLocatingPendingInteractions() }
                                                .padding(horizontal = 12.dp, vertical = 8.dp),
                                            verticalAlignment = Alignment.CenterVertically,
                                            horizontalArrangement = Arrangement.SpaceBetween,
                                        ) {
                                            Text(
                                                text = "待处理交互位于更早历史中",
                                                fontSize = 12.sp,
                                                color = p4d.accentInk,
                                            )
                                            Text(
                                                text = "继续向上查找 ›",
                                                fontSize = 12.sp,
                                                fontWeight = FontWeight.SemiBold,
                                                color = p4d.brand,
                                            )
                                        }
                                    }
                                } else if (showAnchorExhaustedBanner) {
                                    // P2-R3-03: Interactive continuation trigger when persisted scroll anchor lies deeper than 15 pages
                                    item("restore-anchor-more") {
                                        val bannerShape = RoundedCornerShape(8.dp)
                                        Row(
                                            modifier = Modifier
                                                .fillMaxWidth()
                                                .clip(bannerShape)
                                                .background(p4d.panel)
                                                .border(1.dp, p4d.lineStrong, bannerShape)
                                                .clickable { viewModel.continueRestoringScrollAnchor() }
                                                .padding(horizontal = 12.dp, vertical = 8.dp),
                                            verticalAlignment = Alignment.CenterVertically,
                                            horizontalArrangement = Arrangement.SpaceBetween,
                                        ) {
                                            Text(
                                                text = "上次阅读位置位于更早历史中",
                                                fontSize = 12.sp,
                                                color = p4d.textMuted,
                                            )
                                            Text(
                                                text = "继续定位 ›",
                                                fontSize = 12.sp,
                                                fontWeight = FontWeight.SemiBold,
                                                color = p4d.accentInk,
                                            )
                                        }
                                    }
                                }

                                items(entries, key = { it.key }) { entry ->
                                    when (entry) {
                                        is DisplayTranscriptEntry.User -> UserMessageBubble(entry.content)
                                        is DisplayTranscriptEntry.Assistant -> AssistantMessageRow(
                                            content = entry.content,
                                            isStreaming = entry.isStreaming,
                                            canOpenFiles = canReadFiles || canFetchOriginal,
                                            onOpenFile = { path, siblings ->
                                                viewModel.openNativeFileViewer(path, siblingPaths = siblings)
                                            },
                                        )
                                        is DisplayTranscriptEntry.ProcessGroup -> ProcessGroupView(
                                            groupKey = entry.key,
                                            records = entry.records,
                                            isRunning = isRunning && entry == entries.lastOrNull(),
                                            onOpenTool = { inspectedTool = it },
                                        )
                                        is DisplayTranscriptEntry.Interaction -> InteractionCardView(
                                            card = entry.item.card,
                                            isResolving = state.isResolvingInteractionId == entry.item.card.id,
                                            canResolveApproval = canResolveApproval,
                                            canAnswerQuestion = canAnswerQuestion,
                                            onResolveApproval = { approved, forSession ->
                                                viewModel.resolveApproval(entry.item.card.id, approved, forSession)
                                            },
                                            onResolveSingleQuestion = { opts, freeText, cancel ->
                                                viewModel.resolveSingleQuestion(entry.item.card.id, opts, freeText, cancel)
                                            },
                                            onResolveMultiQuestion = { answers, cancel ->
                                                viewModel.resolveMultiQuestion(entry.item.card.id, answers, cancel)
                                            },
                                        )
                                        is DisplayTranscriptEntry.Notice -> SystemNoticeRow(entry.content)
                                    }
                                }

                                if (!isRunning && filesState.changes.isNotEmpty() && canReadDiff) {
                                    item("changes-card") {
                                        val totalAdd = filesState.changes.sumOf { it.additions }
                                        val totalDel = filesState.changes.sumOf { it.deletions }
                                        val singleName = filesState.changes.singleOrNull()?.relativePath?.substringAfterLast('/')
                                        TurnChangesSummaryCard(
                                            fileCount = filesState.changes.size,
                                            additions = totalAdd,
                                            deletions = totalDel,
                                            singleFileName = singleName,
                                            onOpen = {
                                                filesInitialTab = 0
                                                viewModel.openFilesDrawer()
                                                showFilesSheet = true
                                            },
                                        )
                                    }
                                }

                                if (isRunning) {
                                    item("running-status") {
                                        Box(Modifier.padding(top = 2.dp)) {
                                            RunningStatusRow(
                                                actionSummary = runActionSummary,
                                                startedAtMs = runStartedAt,
                                            )
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if (state.isLoadingOlder) {
                        DeliveryLoadingMark(
                            size = 18,
                            color = p4d.textFaint,
                            modifier = Modifier
                                .align(Alignment.TopCenter)
                                .padding(top = 8.dp),
                        )
                    }

                    val showLatest = awayFromEnd && !following
                    val latestAlpha by animateFloatAsState(if (showLatest) 1f else 0f, tween(200), label = "latest")
                    if (latestAlpha > 0f) {
                        Surface(
                            onClick = {
                                coroutine.launch {
                                    following = true
                                    val count = listState.layoutInfo.totalItemsCount
                                    if (count > 0) listState.animateScrollToItem(count - 1, SCROLL_END_OFFSET)
                                }
                            },
                            enabled = showLatest,
                            modifier = Modifier
                                .align(Alignment.BottomCenter)
                                .padding(bottom = 12.dp)
                                .size(40.dp)
                                .graphicsLayer {
                                    alpha = latestAlpha
                                    scaleX = 0.85f + 0.15f * latestAlpha
                                    scaleY = 0.85f + 0.15f * latestAlpha
                                },
                            shape = CircleShape,
                            color = p4d.floating,
                            shadowElevation = 4.dp,
                            border = BorderStroke(1.dp, p4d.lineStrong),
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                Icon(Icons.Rounded.KeyboardArrowDown, contentDescription = "回到最新消息", modifier = Modifier.size(20.dp), tint = p4d.text)
                            }
                        }
                    }
                }
            }
        }

        if (showControlsSheet) {
            ConversationControlsSheet(
                currentModel = summary?.modelId,
                currentThinking = summary?.thinkingLevel,
                availableModels = availableModels,
                isRunning = isRunning,
                canChangeConfig = canChangeConfig,
                canStop = canStop,
                canReadFiles = canReadFiles,
                canReadDiff = canReadDiff,
                onUpdateConfig = { modelId, thinking ->
                    viewModel.updateThreadConfig(modelId, thinking)
                },
                onStop = { viewModel.stopCurrentThread() },
                onOpenChanges = {
                    filesInitialTab = 0
                    viewModel.openFilesDrawer()
                    showFilesSheet = true
                },
                onOpenFiles = {
                    filesInitialTab = 1
                    viewModel.openFilesDrawer()
                    showFilesSheet = true
                },
                onDismiss = { showControlsSheet = false },
            )
        }

        if (showFilesSheet) {
            FilesAndChangesSheet(
                filesState = filesState,
                initialTab = filesInitialTab,
                canReadFiles = canReadFiles,
                canReadDiff = canReadDiff,
                onLoadDir = { viewModel.loadFilesDir(it) },
                onOpenFileViewer = { path, siblings ->
                    viewModel.openNativeFileViewer(path, siblingPaths = siblings)
                },
                onRefreshChanges = { viewModel.loadThreadChanges() },
                onDismiss = { showFilesSheet = false },
            )
        }

        inspectedTool?.let { record ->
            ToolDetailSheet(
                record = record,
                canReadFiles = canReadFiles || canFetchOriginal,
                onOpenFile = { path ->
                    inspectedTool = null
                    viewModel.openNativeFileViewer(path)
                },
                dismiss = { inspectedTool = null },
            )
        }

        if (subSessionsState.isOpen) {
            val rootSummary = state.rootRollup?.summary ?: summary
            val rootSub = listOfNotNull(
                rootSummary?.harness?.let(::harnessDisplayName),
                rootSummary?.modelId?.takeIf { it.isNotBlank() },
                if (subSessionsState.rootPathComplete) "顶层协调会话" else "当前最高可见上级",
            ).joinToString(" · ")
            SubSessionsSheet(
                state = subSessionsState,
                activeThreadId = state.threadId,
                rootSummarySubtitle = rootSub,
                workspaces = homeState.workspaces,
                onSelectFilter = { viewModel.setSubSessionFilterMode(it) },
                onToggleExpand = { viewModel.toggleSubSessionParentExpanded(it) },
                onLoadMore = { viewModel.loadMoreSubSessionChildren(it) },
                onLoadMoreAutomation = { viewModel.loadMoreAutomationSessionsForSheet() },
                onLoadMoreLegacy = { viewModel.loadMoreLegacySubSessions() },
                onRefresh = { viewModel.refreshOpenSubSessions() },
                onOpenRoot = {
                    viewModel.closeSubSessionsSheet()
                    viewModel.popToRootThread()
                },
                onOpenChild = { row, path -> viewModel.openChildFromSubSessionsSheet(row, path) },
                onDismiss = { viewModel.closeSubSessionsSheet() },
            )
        }

        if (fileViewerState.isOpen) {
            NativeFileViewerOverlay(
                state = fileViewerState,
                canFetchOriginal = canFetchOriginal,
                onSwitchFile = { path ->
                    viewModel.openNativeFileViewer(path, siblingPaths = fileViewerState.siblingPaths)
                },
                onRetryOriginal = {
                    viewModel.openNativeFileViewer(
                        relativePath = fileViewerState.relativePath,
                        forceRefresh = true,
                        preferFullOriginal = fileViewerState.cachedFile != null,
                        siblingPaths = fileViewerState.siblingPaths,
                    )
                },
                onFetchFullOriginal = { viewModel.fetchFullOriginalForCurrentViewer() },
                onExpandTextPreview = { viewModel.expandTextPreviewInViewer() },
                onLoadTextFallback = { viewModel.loadLegacyTextPreviewInViewer() },
                onCancelLoad = { viewModel.cancelFileViewerLoad() },
                onSaveDownloadsApi29Plus = { viewModel.saveCurrentViewerFileToDownloadsApi29Plus() },
                onPrepareSafExport = { viewModel.prepareSafExport() },
                onClearPendingSafExport = { viewModel.clearPendingSafExport() },
                onSaveSafUri = { uri -> viewModel.saveCurrentViewerFileToSafUri(uri) },
                onOpenWithSystem = { viewModel.openCurrentViewerFileExternally(shareMode = false) },
                onShareFile = { viewModel.openCurrentViewerFileExternally(shareMode = true) },
                onCopyToast = { msg -> viewModel.showToast(msg, P4dToastKind.Success) },
                onClose = { viewModel.closeFileViewer() },
            )
        }
    }
}

/**
 * 1:1 with `.sub-banner` in `android-v2-design-demo.html` (`P1-R1-14`, `P2-R1-08`):
 * Restrained warm-beacon ancestry return bar with clickable breadcrumb hierarchy,
 * honest failure/depth-limit/truncation copy, upward continuation trigger, and 8dp×3dp Return button.
 */
@Composable
private fun AncestorReturnBanner(
    state: ThreadDetailUiState,
    onJumpToAncestor: (Int) -> Unit,
    onRetryPath: () -> Unit,
    onLoadMoreAncestors: () -> Unit,
    onReturnMain: () -> Unit,
) {
    val p4d = p4dColors()
    val summary = state.summary
    val harness = harnessDisplayName(summary?.harness)
    val stateLabel = summary?.state?.label() ?: "子会话"
    val stack = state.detailStack

    val returnLabel = when {
        state.pathComplete && stack.size > 1 -> "↩ 返回主会话"
        !state.pathComplete && stack.size > 1 -> "↩ 返回可见上级"
        else -> "↩ 返回列表"
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(p4d.beacon),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 14.dp, vertical = 7.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Column(modifier = Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(
                    text = if (state.isSubSession) {
                        "⑂ L${state.depth} 子会话 · $harness ($stateLabel)"
                    } else {
                        "⑂ 层级路径状态异常"
                    },
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = p4d.accentInk,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )

                if (stack.size > 1) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .horizontalScroll(rememberScrollState()),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        stack.forEachIndexed { idx, node ->
                            val isCurrent = idx == stack.lastIndex
                            val fallbackLabel = when {
                                idx == 0 && state.pathComplete -> "主会话"
                                idx == 0 -> "可见上级"
                                else -> "L$idx"
                            }
                            Text(
                                text = node.title?.takeIf { it.isNotBlank() } ?: fallbackLabel,
                                fontSize = 11.sp,
                                fontWeight = if (isCurrent) FontWeight.SemiBold else FontWeight.Normal,
                                color = if (isCurrent) p4d.text else p4d.textMuted,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier
                                    .then(
                                        if (!isCurrent) {
                                            Modifier
                                                .clip(RoundedCornerShape(3.dp))
                                                .clickable { onJumpToAncestor(idx) }
                                                .padding(horizontal = 2.dp)
                                        } else Modifier
                                    ),
                            )
                            if (!isCurrent) {
                                Text("›", fontSize = 11.sp, color = p4d.textFaint)
                            }
                        }
                    }
                } else {
                    Text(
                        text = when {
                            state.pathLoadFailed -> "未能拉取祖先层级路径，点右侧可重试"
                            !state.pathComplete -> "上级路径因权限边界、归档或异常环截断"
                            else -> "独立委派子会话"
                        },
                        fontSize = 11.sp,
                        color = p4d.textMuted,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }

                if (state.pathLoadFailed && stack.size > 1) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Text(
                            text = "提示：服务端路径校准失败，当前仅展示本地已知层级",
                            modifier = Modifier.weight(1f, fill = false),
                            fontSize = 10.5.sp,
                            color = p4d.textFaint,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = "重试校准",
                            fontSize = 10.5.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = p4d.accentInk,
                            modifier = Modifier.clickable(onClick = onRetryPath),
                        )
                    }
                } else if (state.pathTruncatedAtLimit) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Text(
                            text = "已达单次 64 层查询上限",
                            fontSize = 10.5.sp,
                            color = p4d.textFaint,
                        )
                        Text(
                            text = "向上续查",
                            fontSize = 10.5.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = p4d.accentInk,
                            modifier = Modifier.clickable(onClick = onLoadMoreAncestors),
                        )
                    }
                } else if (!state.pathComplete && stack.size > 1) {
                    Text(
                        text = "提示：更早祖先因权限边界、归档或异常环截断，仅展示连续可见层级",
                        fontSize = 10.5.sp,
                        color = p4d.textFaint,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }

            // P2-R1-08 / P1-R4-05: Retry current path always starts from current target (not upward pagination!)
            Box(
                modifier = Modifier
                    .clip(RoundedCornerShape(4.dp))
                    .background(p4d.brand)
                    .clickable(onClick = if (state.pathLoadFailed && stack.size <= 1) onRetryPath else onReturnMain)
                    .padding(horizontal = 8.dp, vertical = 3.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = if (state.pathLoadFailed && stack.size <= 1) "重试路径" else returnLabel,
                    fontSize = 11.5.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = p4d.brandFg,
                    maxLines = 1,
                )
            }
        }
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(1.dp)
                .background(p4d.wishBorder),
        )
    }
}
