package com.schrodingerbox.mobile.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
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
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.InsertDriveFile
import androidx.compose.material.icons.automirrored.rounded.Send
import androidx.compose.material.icons.rounded.Build
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Description
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.Folder
import androidx.compose.material.icons.rounded.FolderOpen
import androidx.compose.material.icons.rounded.Psychology
import androidx.compose.material.icons.rounded.Stop
import androidx.compose.material.icons.rounded.Tune
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Tab
import androidx.compose.material3.TabRow
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.schrodingerbox.mobile.FilesDrawerState
import com.schrodingerbox.mobile.SbViewModel
import com.schrodingerbox.mobile.data.InteractionCard
import com.schrodingerbox.mobile.data.InteractionPayload
import com.schrodingerbox.mobile.data.RemoteCapabilities
import com.schrodingerbox.mobile.data.RemoteThreadSummary
import com.schrodingerbox.mobile.data.ThreadRunState
import com.schrodingerbox.mobile.data.ToolCallRecord
import com.schrodingerbox.mobile.data.ToolPayload
import com.schrodingerbox.mobile.data.TranscriptItem
import com.schrodingerbox.mobile.ui.theme.SbStyle

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ThreadDetailScreen(viewModel: SbViewModel) {
    val state by viewModel.threadState.collectAsState()
    val filesState by viewModel.filesState.collectAsState()
    val listState = rememberLazyListState()
    var composerText by remember { mutableStateOf("") }
    var showConfigDialog by remember { mutableStateOf(false) }
    var showFilesDrawer by remember { mutableStateOf(false) }

    // Keep pinned to bottom when new items arrive while already near bottom
    LaunchedEffect(state.items.size) {
        if (state.items.isNotEmpty()) {
            val lastVisible = listState.layoutInfo.visibleItemsInfo.lastOrNull()?.index ?: 0
            if (lastVisible >= state.items.size - 3) {
                listState.animateScrollToItem(state.items.size - 1)
            }
        }
    }

    val summary = state.summary
    val isRunning = summary?.state is ThreadRunState.Running

    Scaffold(
        topBar = {
            TopAppBar(
                navigationIcon = {
                    IconButton(onClick = { viewModel.navigateHome() }) {
                        Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回")
                    }
                },
                title = {
                    Column {
                        Text(
                            text = summary?.title ?: "会话详情",
                            style = MaterialTheme.typography.titleMedium,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        val subtitle = buildList {
                            summary?.harness?.let { add(it) }
                            summary?.modelId?.let { add(it) }
                            summary?.thinkingLevel?.let { add("思考:$it") }
                        }.joinToString(" · ")
                        if (subtitle.isNotBlank()) {
                            Text(
                                text = subtitle,
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                },
                actions = {
                    IconButton(onClick = { showConfigDialog = true }) {
                        Icon(Icons.Rounded.Tune, contentDescription = "切换模型与思考档位")
                    }
                    IconButton(
                        onClick = {
                            showFilesDrawer = true
                            viewModel.openFilesDrawer()
                        }
                    ) {
                        Icon(Icons.Rounded.FolderOpen, contentDescription = "查看文件与变更")
                    }
                },
            )
        },
        bottomBar = {
            ComposerBar(
                text = composerText,
                onTextChange = { composerText = it },
                isRunning = isRunning,
                isSending = state.isSending,
                onSend = {
                    val toSend = composerText
                    composerText = ""
                    viewModel.sendMessage(toSend)
                },
                onStop = { viewModel.stopCurrentThread() },
            )
        },
    ) { innerPadding ->
        Box(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding),
        ) {
            if (state.isLoading && state.items.isEmpty()) {
                CircularProgressIndicator(modifier = Modifier.align(Alignment.Center))
            } else {
                LazyColumn(
                    state = listState,
                    modifier = Modifier.fillMaxSize(),
                    contentPadding = PaddingValues(horizontal = 16.dp, vertical = 12.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    if (state.hasMoreHistory) {
                        item(key = "load-older") {
                            Box(
                                modifier = Modifier.fillMaxWidth(),
                                contentAlignment = Alignment.Center,
                            ) {
                                TextButton(
                                    onClick = { viewModel.loadOlderHistory() },
                                    enabled = !state.isLoadingOlder,
                                ) {
                                    if (state.isLoadingOlder) {
                                        CircularProgressIndicator(
                                            modifier = Modifier.size(16.dp),
                                            strokeWidth = 2.dp,
                                        )
                                        Spacer(Modifier.width(8.dp))
                                    }
                                    Text("加载更早历史")
                                }
                            }
                        }
                    }

                    state.errorMessage?.let { err ->
                        item(key = "error-banner") {
                            Card(
                                colors = CardDefaults.cardColors(
                                    containerColor = MaterialTheme.colorScheme.error.copy(alpha = 0.1f)
                                ),
                                shape = RoundedCornerShape(12.dp),
                            ) {
                                Text(
                                    text = err,
                                    color = MaterialTheme.colorScheme.error,
                                    style = MaterialTheme.typography.bodySmall,
                                    modifier = Modifier.padding(12.dp),
                                )
                            }
                        }
                    }

                    items(state.items, key = { it.itemSeq }) { seqItem ->
                        when (val item = seqItem.item) {
                            is TranscriptItem.UserMessage -> UserBubble(item.content, item.timestamp)
                            is TranscriptItem.AssistantMessage -> AssistantMessageBlock(
                                content = item.content,
                                isStreaming = item.isStreaming,
                            )
                            is TranscriptItem.ToolCall -> ToolCallCardView(item.record)
                            is TranscriptItem.Interaction -> InteractionCardView(
                                card = item.card,
                                isSubmitting = state.isResolvingInteractionId == item.card.id,
                                onApprove = { forSession ->
                                    viewModel.resolveApproval(item.card.id, approved = true, forSession = forSession)
                                },
                                onReject = {
                                    viewModel.resolveApproval(item.card.id, approved = false)
                                },
                                onSubmitSingleQuestion = { opts, freeText, cancel ->
                                    viewModel.resolveSingleQuestion(item.card.id, opts, freeText, cancel)
                                },
                                onSubmitMultiQuestion = { answers, cancel ->
                                    viewModel.resolveMultiQuestion(item.card.id, answers, cancel)
                                },
                            )
                            is TranscriptItem.SystemNotice -> SystemNoticeRow(item.content)
                        }
                    }

                    if (isRunning) {
                        item(key = "running-indicator") {
                            val runSummary = (summary?.state as? ThreadRunState.Running)?.actionSummary
                            RunningIndicatorRow(runSummary)
                        }
                    }
                }
            }
        }
    }

    if (showConfigDialog) {
        ThreadConfigDialog(
            summary = summary,
            capabilities = state.capabilities,
            onDismiss = { showConfigDialog = false },
            onSave = { modelId, thinking ->
                showConfigDialog = false
                viewModel.updateThreadConfig(modelId, thinking)
            },
        )
    }

    if (showFilesDrawer) {
        FilesAndChangesSheet(
            state = filesState,
            onNavigateDir = { viewModel.loadFilesDir(it) },
            onOpenFile = { viewModel.readRemoteFile(it) },
            onCloseFile = { viewModel.closeOpenedFile() },
            onRefreshChanges = { viewModel.loadThreadChanges() },
            onDismiss = { showFilesDrawer = false },
        )
    }
}

@Composable
private fun UserBubble(content: String, timestamp: String) {
    val dark = isSystemInDarkTheme()
    val bubbleBg = if (dark) SbStyle.UserBubbleDark else SbStyle.UserBubbleLight
    Column(
        modifier = Modifier.fillMaxWidth(),
        horizontalAlignment = Alignment.End,
    ) {
        SelectionContainer {
            Box(
                modifier = Modifier
                    .widthIn(max = 310.dp)
                    .clip(RoundedCornerShape(18.dp, 18.dp, 4.dp, 18.dp))
                    .background(bubbleBg)
                    .padding(horizontal = 14.dp, vertical = 10.dp),
            ) {
                Text(
                    text = content,
                    style = MaterialTheme.typography.bodyLarge,
                    color = MaterialTheme.colorScheme.onSurface,
                )
            }
        }
        if (timestamp.isNotBlank()) {
            Text(
                text = timestamp,
                style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(top = 3.dp, end = 4.dp),
            )
        }
    }
}

@Composable
private fun AssistantMessageBlock(content: String, isStreaming: Boolean) {
    SelectionContainer {
        Column(modifier = Modifier.fillMaxWidth()) {
            Text(
                text = if (isStreaming) "$content ▍" else content,
                style = MaterialTheme.typography.bodyLarge,
                color = MaterialTheme.colorScheme.onSurface,
            )
        }
    }
}

@Composable
private fun ToolCallCardView(record: ToolCallRecord) {
    var expanded by remember(record.id) { mutableStateOf(record.expanded) }
    val dark = isSystemInDarkTheme()

    Card(
        shape = RoundedCornerShape(14.dp),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainer),
        border = BorderStroke(0.5.dp, MaterialTheme.colorScheme.outlineVariant),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .clickable { expanded = !expanded }
                    .padding(horizontal = 12.dp, vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Icon(
                    imageVector = if (record.isThinking) Icons.Rounded.Psychology else Icons.Rounded.Build,
                    contentDescription = null,
                    modifier = Modifier.size(17.dp),
                    tint = if (record.isThinking) SbStyle.BrandBlue else MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Text(
                    text = record.summary.ifBlank { record.toolName },
                    style = MaterialTheme.typography.titleSmall,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                when (record.status) {
                    "Running" -> CircularProgressIndicator(modifier = Modifier.size(14.dp), strokeWidth = 2.dp)
                    "Failed" -> Icon(
                        Icons.Rounded.ErrorOutline,
                        contentDescription = "失败",
                        tint = MaterialTheme.colorScheme.error,
                        modifier = Modifier.size(16.dp),
                    )
                    else -> Icon(
                        Icons.Rounded.CheckCircle,
                        contentDescription = "完成",
                        tint = SbStyle.StatusOnline,
                        modifier = Modifier.size(16.dp),
                    )
                }
                Icon(
                    imageVector = if (expanded) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore,
                    contentDescription = null,
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.size(18.dp),
                )
            }

            AnimatedVisibility(visible = expanded) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(start = 12.dp, end = 12.dp, bottom = 12.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                    when (val payload = record.payload) {
                        is ToolPayload.Command -> {
                            if (payload.command.isNotBlank()) {
                                CodeBlockBox("$ ${payload.command}")
                            }
                            if (payload.output.isNotBlank()) {
                                CodeBlockBox(payload.output.take(6000))
                            }
                        }
                        is ToolPayload.Text -> {
                            SelectionContainer {
                                Text(
                                    text = payload.detail.ifBlank { "(无详细输出)" },
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                        }
                        is ToolPayload.ReadResult -> {
                            Text(
                                text = payload.path + (payload.lineRange?.let { " ($it)" } ?: ""),
                                style = MaterialTheme.typography.labelSmall,
                                fontFamily = FontFamily.Monospace,
                            )
                            if (payload.preview.isNotBlank()) {
                                CodeBlockBox(payload.preview.take(6000))
                            }
                        }
                        is ToolPayload.Diff -> {
                            payload.files.forEach { file ->
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                ) {
                                    Text(
                                        text = file.path,
                                        style = MaterialTheme.typography.labelSmall,
                                        fontFamily = FontFamily.Monospace,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                        modifier = Modifier.weight(1f),
                                    )
                                    Text(
                                        text = "+${file.additions} -${file.deletions}",
                                        style = MaterialTheme.typography.labelSmall,
                                        color = if (file.additions >= file.deletions) SbStyle.DiffAddText else SbStyle.DiffDelText,
                                    )
                                }
                                file.hunks.take(3).forEach { hunk ->
                                    Column(
                                        modifier = Modifier
                                            .fillMaxWidth()
                                            .clip(RoundedCornerShape(8.dp))
                                            .background(MaterialTheme.colorScheme.surface)
                                            .horizontalScroll(rememberScrollState())
                                            .padding(6.dp),
                                    ) {
                                        hunk.lines.take(40).forEach { line ->
                                            val bg = when (line.kind) {
                                                "Added" -> if (dark) SbStyle.DiffAddBgDark else SbStyle.DiffAddBgLight
                                                "Removed" -> if (dark) SbStyle.DiffDelBgDark else SbStyle.DiffDelBgLight
                                                else -> Color.Transparent
                                            }
                                            val prefix = when (line.kind) {
                                                "Added" -> "+"
                                                "Removed" -> "-"
                                                else -> " "
                                            }
                                            Text(
                                                text = "$prefix${line.content}",
                                                fontFamily = FontFamily.Monospace,
                                                fontSize = 11.sp,
                                                modifier = Modifier
                                                    .fillMaxWidth()
                                                    .background(bg)
                                                    .padding(horizontal = 4.dp, vertical = 1.dp),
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
    }
}

@Composable
private fun CodeBlockBox(text: String) {
    SelectionContainer {
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(10.dp))
                .background(MaterialTheme.colorScheme.surface)
                .horizontalScroll(rememberScrollState())
                .padding(10.dp),
        ) {
            Text(
                text = text,
                fontFamily = FontFamily.Monospace,
                fontSize = 12.sp,
                lineHeight = 17.sp,
            )
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun InteractionCardView(
    card: InteractionCard,
    isSubmitting: Boolean,
    onApprove: (forSession: Boolean) -> Unit,
    onReject: () -> Unit,
    onSubmitSingleQuestion: (selectedOptions: List<String>, freeText: String?, cancel: Boolean) -> Unit,
    onSubmitMultiQuestion: (answers: List<Triple<String, List<String>, String?>>, cancel: Boolean) -> Unit,
) {
    val dark = isSystemInDarkTheme()
    val containerColor = if (card.isPending) {
        if (dark) SbStyle.AttentionBgDark else SbStyle.AttentionBgLight
    } else {
        MaterialTheme.colorScheme.surfaceContainer
    }
    val borderColor = if (card.isPending) SbStyle.AttentionOrange else MaterialTheme.colorScheme.outlineVariant

    Card(
        shape = RoundedCornerShape(16.dp),
        colors = CardDefaults.cardColors(containerColor = containerColor),
        border = BorderStroke(1.dp, borderColor),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(
            modifier = Modifier.padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
                modifier = Modifier.fillMaxWidth(),
            ) {
                Text(
                    text = card.title,
                    style = MaterialTheme.typography.titleSmall,
                    color = if (card.isPending) SbStyle.AttentionOrange else MaterialTheme.colorScheme.onSurface,
                    fontWeight = FontWeight.SemiBold,
                )
                if (!card.isPending) {
                    Text(
                        text = card.resolutionLabel.orEmpty(),
                        style = MaterialTheme.typography.labelSmall,
                        color = SbStyle.StatusOnline,
                    )
                }
            }

            if (card.summary.isNotBlank()) {
                Text(text = card.summary, style = MaterialTheme.typography.bodyMedium)
            }

            when (val payload = card.payload) {
                is InteractionPayload.Approval -> {
                    payload.detail.command?.takeIf { it.isNotBlank() }?.let { cmd ->
                        CodeBlockBox(cmd)
                    }
                    payload.detail.reason?.takeIf { it.isNotBlank() }?.let { reason ->
                        Text(
                            text = reason,
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    if (card.isPending) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            OutlinedButton(
                                onClick = onReject,
                                enabled = !isSubmitting,
                                modifier = Modifier.weight(1f),
                                colors = ButtonDefaults.outlinedButtonColors(
                                    contentColor = MaterialTheme.colorScheme.error
                                ),
                            ) {
                                Text("拒绝")
                            }
                            OutlinedButton(
                                onClick = { onApprove(true) },
                                enabled = !isSubmitting,
                                modifier = Modifier.weight(1.2f),
                            ) {
                                Text("本会话允许")
                            }
                            Button(
                                onClick = { onApprove(false) },
                                enabled = !isSubmitting,
                                modifier = Modifier.weight(1f),
                            ) {
                                Text("允许")
                            }
                        }
                    }
                }

                is InteractionPayload.Question -> {
                    val q = payload.detail
                    if (q.prompt.isNotBlank()) {
                        Text(text = q.prompt, style = MaterialTheme.typography.bodyMedium)
                    }
                    if (card.isPending) {
                        if (q.prompts.isNotEmpty()) {
                            // Multi-question card
                            val selectedMap = remember(card.id) { mutableStateMapOf<String, List<String>>() }
                            val textMap = remember(card.id) { mutableStateMapOf<String, String>() }

                            q.prompts.forEach { promptItem ->
                                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                                    Text(
                                        text = if (promptItem.header.isNotBlank()) "[${promptItem.header}] ${promptItem.question}" else promptItem.question,
                                        style = MaterialTheme.typography.titleSmall,
                                    )
                                    val chosen = selectedMap[promptItem.id].orEmpty()
                                    if (promptItem.options.isNotEmpty()) {
                                        FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                                            promptItem.options.forEach { opt ->
                                                val isSelected = opt.id in chosen
                                                FilterChip(
                                                    selected = isSelected,
                                                    onClick = {
                                                        selectedMap[promptItem.id] = if (promptItem.isMultiSelect) {
                                                            if (isSelected) chosen - opt.id else chosen + opt.id
                                                        } else {
                                                            if (isSelected) emptyList() else listOf(opt.id)
                                                        }
                                                    },
                                                    label = { Text(opt.label) },
                                                )
                                            }
                                        }
                                    }
                                    if (promptItem.allowFreeText) {
                                        OutlinedTextField(
                                            value = textMap[promptItem.id].orEmpty(),
                                            onValueChange = { textMap[promptItem.id] = it },
                                            modifier = Modifier.fillMaxWidth(),
                                            placeholder = { Text(promptItem.freeTextPlaceholder ?: "输入补充回答…") },
                                            singleLine = !promptItem.multiline,
                                        )
                                    }
                                }
                            }
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                OutlinedButton(
                                    onClick = { onSubmitMultiQuestion(emptyList(), true) },
                                    enabled = !isSubmitting,
                                    modifier = Modifier.weight(1f),
                                ) {
                                    Text("取消")
                                }
                                Button(
                                    onClick = {
                                        val answers = q.prompts.map { p ->
                                            Triple(
                                                p.id,
                                                selectedMap[p.id].orEmpty(),
                                                textMap[p.id]?.takeIf { it.isNotBlank() },
                                            )
                                        }
                                        onSubmitMultiQuestion(answers, false)
                                    },
                                    enabled = !isSubmitting,
                                    modifier = Modifier.weight(1.4f),
                                ) {
                                    Text("提交全部回答")
                                }
                            }
                        } else {
                            // Single-question card
                            var selected by remember(card.id) { mutableStateOf<List<String>>(emptyList()) }
                            var freeText by remember(card.id) { mutableStateOf("") }

                            if (q.options.isNotEmpty()) {
                                FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                                    q.options.forEach { opt ->
                                        val isSelected = opt.id in selected
                                        FilterChip(
                                            selected = isSelected,
                                            onClick = {
                                                selected = if (q.multiSelect) {
                                                    if (isSelected) selected - opt.id else selected + opt.id
                                                } else {
                                                    if (isSelected) emptyList() else listOf(opt.id)
                                                }
                                            },
                                            label = { Text(opt.label) },
                                        )
                                    }
                                }
                            }
                            if (q.allowFreeText) {
                                OutlinedTextField(
                                    value = freeText,
                                    onValueChange = { freeText = it },
                                    modifier = Modifier.fillMaxWidth(),
                                    placeholder = { Text(q.freeTextPlaceholder ?: "输入回答内容…") },
                                    singleLine = !q.multiline,
                                )
                            }
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                OutlinedButton(
                                    onClick = { onSubmitSingleQuestion(emptyList(), null, true) },
                                    enabled = !isSubmitting,
                                    modifier = Modifier.weight(1f),
                                ) {
                                    Text("取消")
                                }
                                Button(
                                    onClick = { onSubmitSingleQuestion(selected, freeText.takeIf { it.isNotBlank() }, false) },
                                    enabled = !isSubmitting && (selected.isNotEmpty() || freeText.isNotBlank()),
                                    modifier = Modifier.weight(1.4f),
                                ) {
                                    Text("提交回答")
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun SystemNoticeRow(content: String) {
    Box(
        modifier = Modifier.fillMaxWidth(),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text = content,
            style = MaterialTheme.typography.labelSmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier
                .background(MaterialTheme.colorScheme.surfaceContainerHigh, RoundedCornerShape(99.dp))
                .padding(horizontal = 12.dp, vertical = 4.dp),
        )
    }
}

@Composable
private fun RunningIndicatorRow(actionSummary: String?) {
    val transition = rememberInfiniteTransition(label = "running-row")
    val alpha by transition.animateFloat(
        initialValue = 0.35f,
        targetValue = 1f,
        animationSpec = infiniteRepeatable(tween(750), RepeatMode.Reverse),
        label = "running-alpha",
    )
    Row(
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        modifier = Modifier.padding(vertical = 4.dp),
    ) {
        Box(
            modifier = Modifier
                .size(10.dp)
                .alpha(alpha)
                .clip(CircleShape)
                .background(SbStyle.BrandBlue)
        )
        Text(
            text = actionSummary?.takeIf { it.isNotBlank() } ?: "远端 Agent 执行中…",
            style = MaterialTheme.typography.bodySmall,
            color = SbStyle.BrandBlue,
        )
    }
}

@Composable
private fun ComposerBar(
    text: String,
    onTextChange: (String) -> Unit,
    isRunning: Boolean,
    isSending: Boolean,
    onSend: () -> Unit,
    onStop: () -> Unit,
) {
    Surface(
        tonalElevation = 2.dp,
        color = MaterialTheme.colorScheme.surface,
        modifier = Modifier
            .fillMaxWidth()
            .navigationBarsPadding()
            .imePadding(),
    ) {
        Column {
            HorizontalDivider(thickness = 0.5.dp, color = MaterialTheme.colorScheme.outlineVariant)
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 12.dp, vertical = 8.dp),
                verticalAlignment = Alignment.Bottom,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                OutlinedTextField(
                    value = text,
                    onValueChange = onTextChange,
                    modifier = Modifier.weight(1f),
                    placeholder = { Text("发送指令到远端会话…") },
                    maxLines = 4,
                    shape = RoundedCornerShape(20.dp),
                )
                if (isRunning) {
                    IconButton(
                        onClick = onStop,
                        colors = IconButtonDefaults.filledIconButtonColors(
                            containerColor = MaterialTheme.colorScheme.error,
                            contentColor = Color.White,
                        ),
                        modifier = Modifier.size(48.dp),
                    ) {
                        Icon(Icons.Rounded.Stop, contentDescription = "停止运行")
                    }
                } else {
                    IconButton(
                        onClick = onSend,
                        enabled = text.isNotBlank() && !isSending,
                        colors = IconButtonDefaults.filledIconButtonColors(
                            containerColor = SbStyle.BrandBlue,
                            contentColor = Color.White,
                        ),
                        modifier = Modifier.size(48.dp),
                    ) {
                        if (isSending) {
                            CircularProgressIndicator(
                                modifier = Modifier.size(20.dp),
                                strokeWidth = 2.dp,
                                color = Color.White,
                            )
                        } else {
                            Icon(Icons.AutoMirrored.Rounded.Send, contentDescription = "发送")
                        }
                    }
                }
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun ThreadConfigDialog(
    summary: RemoteThreadSummary?,
    capabilities: RemoteCapabilities?,
    onDismiss: () -> Unit,
    onSave: (modelId: String?, thinkingLevel: String?) -> Unit,
) {
    val harness = summary?.harness ?: "Codex"
    val models = capabilities?.modelsByHarness?.get(harness).orEmpty()
    var selectedModel by remember { mutableStateOf(summary?.modelId) }
    var selectedThinking by remember { mutableStateOf(summary?.thinkingLevel) }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("会话模型与思考档位") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                if (models.isNotEmpty()) {
                    Text("模型（$harness）", style = MaterialTheme.typography.labelMedium)
                    FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        models.forEach { m ->
                            FilterChip(
                                selected = selectedModel == m,
                                onClick = { selectedModel = m },
                                label = { Text(m) },
                            )
                        }
                    }
                } else {
                    Text("当前无可选模型列表，仅可调整思考档位。", style = MaterialTheme.typography.bodySmall)
                }

                Text("思考档位", style = MaterialTheme.typography.labelMedium)
                FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    listOf("Off", "Low", "Medium", "High", "XHigh").forEach { lvl ->
                        FilterChip(
                            selected = selectedThinking.equals(lvl, ignoreCase = true),
                            onClick = { selectedThinking = lvl },
                            label = { Text(lvl) },
                        )
                    }
                }
            }
        },
        confirmButton = {
            Button(onClick = { onSave(selectedModel, selectedThinking) }) {
                Text("应用")
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) { Text("取消") }
        },
    )
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun FilesAndChangesSheet(
    state: FilesDrawerState,
    onNavigateDir: (String) -> Unit,
    onOpenFile: (String) -> Unit,
    onCloseFile: () -> Unit,
    onRefreshChanges: () -> Unit,
    onDismiss: () -> Unit,
) {
    var tabIndex by remember { mutableIntStateOf(0) }

    ModalBottomSheet(onDismissRequest = onDismiss) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .height(520.dp),
        ) {
            TabRow(selectedTabIndex = tabIndex) {
                Tab(
                    selected = tabIndex == 0,
                    onClick = { tabIndex = 0 },
                    text = { Text("工作区文件") },
                    icon = { Icon(Icons.Rounded.Folder, contentDescription = null, modifier = Modifier.size(18.dp)) },
                )
                Tab(
                    selected = tabIndex == 1,
                    onClick = {
                        tabIndex = 1
                        onRefreshChanges()
                    },
                    text = { Text("变更 Diff (${state.changes.size})") },
                    icon = { Icon(Icons.Rounded.Description, contentDescription = null, modifier = Modifier.size(18.dp)) },
                )
            }

            state.errorMessage?.let { err ->
                Text(
                    text = err,
                    color = MaterialTheme.colorScheme.error,
                    style = MaterialTheme.typography.bodySmall,
                    modifier = Modifier.padding(12.dp),
                )
            }

            if (tabIndex == 0) {
                val opened = state.openedFile
                if (opened != null) {
                    Column(
                        modifier = Modifier
                            .fillMaxSize()
                            .padding(12.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.SpaceBetween,
                        ) {
                            Text(
                                text = opened.relativePath,
                                style = MaterialTheme.typography.titleSmall,
                                fontFamily = FontFamily.Monospace,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.weight(1f),
                            )
                            IconButton(onClick = onCloseFile) {
                                Icon(Icons.Rounded.Close, contentDescription = "关闭文件")
                            }
                        }
                        if (opened.isBinary) {
                            Text("二进制文件（${opened.totalBytes} 字节），暂不支持文本预览。")
                        } else {
                            SelectionContainer {
                                Box(
                                    modifier = Modifier
                                        .fillMaxSize()
                                        .clip(RoundedCornerShape(10.dp))
                                        .background(MaterialTheme.colorScheme.surfaceContainer)
                                        .verticalScroll(rememberScrollState())
                                        .horizontalScroll(rememberScrollState())
                                        .padding(10.dp),
                                ) {
                                    Text(
                                        text = opened.content,
                                        fontFamily = FontFamily.Monospace,
                                        fontSize = 12.sp,
                                        lineHeight = 17.sp,
                                    )
                                }
                            }
                        }
                    }
                } else {
                    Column(modifier = Modifier.fillMaxSize()) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 14.dp, vertical = 8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.SpaceBetween,
                        ) {
                            Text(
                                text = "/${state.currentPath}",
                                style = MaterialTheme.typography.labelMedium,
                                fontFamily = FontFamily.Monospace,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                            if (state.currentPath.isNotBlank()) {
                                TextButton(
                                    onClick = {
                                        val parent = state.currentPath.substringBeforeLast('/', "")
                                        onNavigateDir(parent)
                                    }
                                ) {
                                    Text("上级目录")
                                }
                            }
                        }
                        if (state.isLoadingDir || state.isLoadingFile) {
                            Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                                CircularProgressIndicator()
                            }
                        } else {
                            LazyColumn(
                                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 4.dp),
                                verticalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                items(state.entries, key = { it.relativePath }) { entry ->
                                    Row(
                                        modifier = Modifier
                                            .fillMaxWidth()
                                            .clip(RoundedCornerShape(10.dp))
                                            .clickable {
                                                if (entry.isDir) onNavigateDir(entry.relativePath)
                                                else onOpenFile(entry.relativePath)
                                            }
                                            .padding(horizontal = 10.dp, vertical = 10.dp),
                                        verticalAlignment = Alignment.CenterVertically,
                                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                                    ) {
                                        Icon(
                                            imageVector = if (entry.isDir) Icons.Rounded.Folder else Icons.AutoMirrored.Rounded.InsertDriveFile,
                                            contentDescription = null,
                                            tint = if (entry.isDir) SbStyle.BrandBlue else MaterialTheme.colorScheme.onSurfaceVariant,
                                            modifier = Modifier.size(20.dp),
                                        )
                                        Text(
                                            text = entry.name,
                                            style = MaterialTheme.typography.bodyMedium,
                                            modifier = Modifier.weight(1f),
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                        entry.sizeBytes?.let { sz ->
                                            Text(
                                                text = formatBytes(sz),
                                                style = MaterialTheme.typography.labelSmall,
                                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                            )
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                if (state.isLoadingChanges) {
                    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                        CircularProgressIndicator()
                    }
                } else if (state.changes.isEmpty()) {
                    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                        Text("当前会话暂无已确认的文件变更", color = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                } else {
                    LazyColumn(
                        contentPadding = PaddingValues(12.dp),
                        verticalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        items(state.changes, key = { it.relativePath }) { change ->
                            Card(
                                shape = RoundedCornerShape(12.dp),
                                colors = CardDefaults.cardColors(
                                    containerColor = MaterialTheme.colorScheme.surfaceContainer
                                ),
                                modifier = Modifier.fillMaxWidth(),
                            ) {
                                Column(
                                    modifier = Modifier.padding(12.dp),
                                    verticalArrangement = Arrangement.spacedBy(6.dp),
                                ) {
                                    Row(
                                        modifier = Modifier.fillMaxWidth(),
                                        horizontalArrangement = Arrangement.SpaceBetween,
                                    ) {
                                        Text(
                                            text = change.relativePath,
                                            style = MaterialTheme.typography.titleSmall,
                                            fontFamily = FontFamily.Monospace,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                            modifier = Modifier.weight(1f),
                                        )
                                        Text(
                                            text = "+${change.additions} -${change.deletions}",
                                            style = MaterialTheme.typography.labelSmall,
                                            color = SbStyle.DiffAddText,
                                        )
                                    }
                                    change.diffPreview?.takeIf { it.isNotBlank() }?.let { diff ->
                                        CodeBlockBox(diff.take(4000))
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

private fun formatBytes(bytes: Long): String = when {
    bytes < 1024 -> "${bytes}B"
    bytes < 1024 * 1024 -> "${bytes / 1024}KB"
    else -> String.format(java.util.Locale.US, "%.1fMB", bytes / (1024.0 * 1024.0))
}
