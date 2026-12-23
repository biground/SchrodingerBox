@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package com.schrodingerbox.mobile.ui

import androidx.activity.BackEventCompat
import androidx.activity.compose.BackHandler
import androidx.activity.compose.PredictiveBackHandler
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.interaction.DragInteraction
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.Difference
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material.icons.rounded.Tune
import androidx.compose.material3.Button
import androidx.compose.material3.CenterAlignedTopAppBar
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.schrodingerbox.mobile.SbViewModel
import com.schrodingerbox.mobile.data.SequencedTranscriptItem
import com.schrodingerbox.mobile.data.ThreadRunState
import com.schrodingerbox.mobile.data.ToolCallRecord
import com.schrodingerbox.mobile.data.TranscriptItem
import com.schrodingerbox.mobile.ui.theme.chatInk
import com.schrodingerbox.mobile.ui.theme.chatTertiary
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.launch

private const val SCROLL_END_OFFSET = 1_000_000

private sealed interface DisplayTranscriptEntry {
    val key: String

    data class User(val seq: Long, val content: String) : DisplayTranscriptEntry {
        override val key: String get() = "u-$seq"
    }

    data class Assistant(val seq: Long, val content: String, val isStreaming: Boolean) : DisplayTranscriptEntry {
        override val key: String get() = "a-$seq"
    }

    data class ProcessGroup(val firstSeq: Long, val records: List<ToolCallRecord>) : DisplayTranscriptEntry {
        override val key: String get() = "p-$firstSeq"
    }

    data class Interaction(val seq: Long, val item: TranscriptItem.Interaction) : DisplayTranscriptEntry {
        override val key: String get() = "i-$seq-${item.card.id}"
    }

    data class Notice(val seq: Long, val content: String) : DisplayTranscriptEntry {
        override val key: String get() = "n-$seq"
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
 * 1:1 parity with dudu Conversation.kt + ConversationBack.kt:
 * 48dp centered top bar, predictive back gesture, grouped thinking/tool timeline,
 * floating island composer, upward quick-config panel, interactive approvals/questions,
 * and read-only Files/Diff sheet.
 */
@Composable
fun ThreadDetailScreen(viewModel: SbViewModel) {
    val state by viewModel.threadState.collectAsState()
    val filesState by viewModel.filesState.collectAsState()

    val coroutine = rememberCoroutineScope()
    val listState = rememberLazyListState()
    val density = LocalDensity.current

    var draft by remember(state.threadId) { mutableStateOf("") }
    var showControlsSheet by remember { mutableStateOf(false) }
    var showFilesSheet by remember { mutableStateOf(false) }
    var filesInitialTab by remember { mutableIntStateOf(0) }
    var inspectedTool by remember { mutableStateOf<ToolCallRecord?>(null) }

    val summary = state.summary
    val isRunning = summary?.state?.isRunning == true
    val runActionSummary = (summary?.state as? ThreadRunState.Running)?.actionSummary.orEmpty()
    val runStartedAt = remember(state.threadId, isRunning) {
        if (isRunning) System.currentTimeMillis() else null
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

    var following by remember(state.threadId) { mutableStateOf(true) }
    var dragging by remember(state.threadId) { mutableStateOf(false) }
    var landed by remember(state.threadId) { mutableStateOf(false) }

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
                if (it is DragInteraction.Start) dragging = true
            }
        }
        launch {
            snapshotFlow { listState.isScrollInProgress }.collect { if (!it) dragging = false }
        }
        launch {
            snapshotFlow { Triple(dragging, listState.isScrollInProgress, listState.canScrollForward) }
                .collect { (byHand, moving, more) -> if (byHand && moving) following = !more }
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

    LaunchedEffect(state.threadId, entries.isNotEmpty()) {
        if (!landed && lastEntryIndex >= 0) {
            listState.scrollToItem(lastEntryIndex, SCROLL_END_OFFSET)
            landed = true
        }
    }

    // Load older history when reaching top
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
    val backEnabled = !showControlsSheet && !showFilesSheet && inspectedTool == null

    PredictiveBackHandler(enabled = backEnabled) { events ->
        var seen = false
        try {
            events.collect { event ->
                seen = true
                backFromLeft = event.swipeEdge == BackEventCompat.EDGE_LEFT
                backProgress.snapTo(event.progress)
            }
            if (seen) backProgress.animateTo(1f, tween(110))
            viewModel.navigateHome()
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
                    shape = RoundedCornerShape(28.dp.toPx() * minOf(1f, p * 3f))
                    clip = true
                }
            ),
    ) {
        Scaffold(
            containerColor = MaterialTheme.colorScheme.background,
            topBar = {
                CenterAlignedTopAppBar(
                    title = {
                        Text(
                            text = summary?.title ?: "会话",
                            maxLines = 1,
                            fontSize = 17.sp,
                            overflow = TextOverflow.Ellipsis,
                            fontWeight = FontWeight.SemiBold,
                        )
                    },
                    expandedHeight = 48.dp,
                    colors = TopAppBarDefaults.centerAlignedTopAppBarColors(
                        containerColor = MaterialTheme.colorScheme.background,
                    ),
                    navigationIcon = {
                        IconButton(onClick = { viewModel.navigateHome() }) {
                            Icon(
                                Icons.AutoMirrored.Rounded.ArrowBack,
                                contentDescription = "返回",
                                modifier = Modifier.size(22.dp),
                            )
                        }
                    },
                    actions = {
                        if (state.capabilities?.canReadFiles != false) {
                            IconButton(
                                onClick = {
                                    filesInitialTab = 0
                                    viewModel.openFilesDrawer()
                                    showFilesSheet = true
                                },
                            ) {
                                Icon(Icons.Rounded.Difference, contentDescription = "文件与变更", modifier = Modifier.size(21.dp))
                            }
                        }
                        IconButton(onClick = { showControlsSheet = true }) {
                            Icon(Icons.Rounded.Tune, contentDescription = "会话控制", modifier = Modifier.size(21.dp))
                        }
                    },
                )
            },
            bottomBar = {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .windowInsetsPadding(WindowInsets.navigationBars.union(WindowInsets.ime))
                        .padding(horizontal = 20.dp, vertical = 8.dp),
                ) {
                    if (summary != null) {
                        QuickConfigUpwardBar(
                            harness = summary.harness,
                            currentModel = summary.modelId,
                            currentThinking = summary.thinkingLevel,
                            availableModels = availableModels,
                            onUpdateConfig = { modelId, thinking ->
                                viewModel.updateThreadConfig(modelId, thinking)
                            },
                        )
                    }
                    FloatingIslandComposer(
                        text = draft,
                        enabled = state.capabilities?.canSendMessage != false,
                        isRunning = isRunning,
                        isSending = state.isSending,
                        placeholder = if (state.capabilities?.canSendMessage == false) "当前为只读权限" else "发消息",
                        onTextChange = { draft = it },
                        onOpenPlusMenu = { showControlsSheet = true },
                        onSend = {
                            val toSend = draft.trim()
                            if (toSend.isNotEmpty()) {
                                draft = ""
                                following = true
                                viewModel.sendMessage(toSend)
                            }
                        },
                        onStop = { viewModel.stopCurrentThread() },
                    )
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
                            Surface(
                                shape = RoundedCornerShape(20.dp),
                                color = MaterialTheme.colorScheme.surfaceContainer,
                                modifier = Modifier.fillMaxWidth(),
                            ) {
                                Column(
                                    modifier = Modifier.padding(20.dp),
                                    horizontalAlignment = Alignment.CenterHorizontally,
                                    verticalArrangement = Arrangement.spacedBy(12.dp),
                                ) {
                                    Icon(
                                        Icons.Rounded.ErrorOutline,
                                        contentDescription = null,
                                        modifier = Modifier.size(32.dp),
                                        tint = MaterialTheme.colorScheme.error,
                                    )
                                    Text(
                                        text = "加载会话失败",
                                        fontSize = 16.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        color = chatInk(),
                                    )
                                    Text(
                                        text = state.errorMessage.orEmpty(),
                                        fontSize = 13.sp,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                                        OutlinedButton(onClick = { viewModel.navigateHome() }) {
                                            Text("返回")
                                        }
                                        Button(
                                            onClick = {
                                                viewModel.openThread(
                                                    hostId = state.hostId,
                                                    threadId = state.threadId,
                                                    sharedWorkspaceId = state.sharedWorkspaceId,
                                                )
                                            },
                                        ) {
                                            Text("重试")
                                        }
                                    }
                                }
                            }
                        }
                    }
                    entries.isEmpty() && !isRunning -> {
                        Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                            Text(
                                text = "探索未至之境",
                                fontSize = 24.sp,
                                fontWeight = FontWeight.Medium,
                                color = chatInk(),
                            )
                        }
                    }
                    else -> {
                        LazyColumn(
                            modifier = Modifier.fillMaxSize(),
                            state = listState,
                            contentPadding = PaddingValues(
                                start = 20.dp,
                                end = 20.dp,
                                top = 12.dp,
                                bottom = 24.dp,
                            ),
                            verticalArrangement = Arrangement.spacedBy(18.dp),
                        ) {
                            state.errorMessage?.let { err ->
                                item("error") {
                                    Text(
                                        text = err,
                                        fontSize = 13.sp,
                                        color = MaterialTheme.colorScheme.error,
                                    )
                                }
                            }

                            items(entries, key = { it.key }) { entry ->
                                when (entry) {
                                    is DisplayTranscriptEntry.User -> UserMessageBubble(entry.content)
                                    is DisplayTranscriptEntry.Assistant -> AssistantMessageRow(entry.content, entry.isStreaming)
                                    is DisplayTranscriptEntry.ProcessGroup -> ProcessGroupView(
                                        groupKey = entry.key,
                                        records = entry.records,
                                        isRunning = isRunning && entry == entries.lastOrNull(),
                                        onOpenTool = { inspectedTool = it },
                                    )
                                    is DisplayTranscriptEntry.Interaction -> InteractionCardView(
                                        card = entry.item.card,
                                        isResolving = state.isResolvingInteractionId == entry.item.card.id,
                                        canApprove = state.capabilities?.canApprove != false,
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

                            if (!isRunning && filesState.changes.isNotEmpty()) {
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

                // Older history loading indicator
                if (state.isLoadingOlder) {
                    DeliveryLoadingMark(
                        size = 18,
                        color = chatTertiary(),
                        modifier = Modifier
                            .align(Alignment.TopCenter)
                            .padding(top = 8.dp),
                    )
                }

                // 44dp circular "scroll to latest" button (1:1 dudu Conversation.kt)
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
                            .size(44.dp)
                            .graphicsLayer {
                                alpha = latestAlpha
                                scaleX = 0.85f + 0.15f * latestAlpha
                                scaleY = 0.85f + 0.15f * latestAlpha
                            },
                        shape = CircleShape,
                        color = MaterialTheme.colorScheme.surface,
                        shadowElevation = 3.dp,
                        border = BorderStroke(0.75.dp, MaterialTheme.colorScheme.outlineVariant),
                    ) {
                        Box(contentAlignment = Alignment.Center) {
                            Icon(Icons.Rounded.KeyboardArrowDown, contentDescription = "回到最新消息", modifier = Modifier.size(22.dp))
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
            canReadFiles = state.capabilities?.canReadFiles != false,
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
            onLoadDir = { viewModel.loadFilesDir(it) },
            onReadFile = { viewModel.readRemoteFile(it) },
            onCloseFile = { viewModel.closeOpenedFile() },
            onRefreshChanges = { viewModel.loadThreadChanges() },
            onDismiss = {
                viewModel.closeOpenedFile()
                showFilesSheet = false
            },
        )
    }

    inspectedTool?.let { record ->
        ToolDetailSheet(record = record) { inspectedTool = null }
    }
}
