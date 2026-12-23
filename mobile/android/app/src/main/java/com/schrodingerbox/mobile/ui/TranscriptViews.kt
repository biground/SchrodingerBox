@file:OptIn(
    androidx.compose.material3.ExperimentalMaterial3Api::class,
    androidx.compose.foundation.ExperimentalFoundationApi::class,
)

package com.schrodingerbox.mobile.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.Code
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material.icons.rounded.Description
import androidx.compose.material.icons.rounded.Edit
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material.icons.rounded.KeyboardArrowUp
import androidx.compose.material.icons.rounded.Psychology
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material.icons.rounded.SelectAll
import androidx.compose.material.icons.rounded.Terminal
import androidx.compose.material.icons.rounded.Visibility
import androidx.compose.material3.CenterAlignedTopAppBar
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.schrodingerbox.mobile.data.ToolCallRecord
import com.schrodingerbox.mobile.data.ToolPayload
import com.schrodingerbox.mobile.ui.theme.SbStyle
import com.schrodingerbox.mobile.ui.theme.chatInk
import com.schrodingerbox.mobile.ui.theme.chatRunning
import com.schrodingerbox.mobile.ui.theme.chatRunningHighlight
import com.schrodingerbox.mobile.ui.theme.chatSecondary
import com.schrodingerbox.mobile.ui.theme.chatTertiary
import kotlinx.coroutines.delay
import java.util.Locale
import kotlin.math.abs
import kotlin.math.cos
import kotlin.math.floor
import kotlin.math.sin

/**
 * 1:1 parity with dudu UserBubbleRow:
 * Right-aligned max 320dp, #EDF2FE light / secondaryContainer dark,
 * asymmetric (24, 24, 4, 24) dp corners, 17sp / 26sp lineHeight, long-press copy & select sheet.
 */
@Composable
internal fun UserMessageBubble(content: String) {
    val clipboard = LocalClipboardManager.current
    var menuOpen by remember { mutableStateOf(false) }
    var selecting by remember { mutableStateOf(false) }
    val dark = isSystemInDarkTheme()

    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
        Box {
            Text(
                text = content,
                modifier = Modifier
                    .widthIn(max = 320.dp)
                    .background(
                        color = if (dark) MaterialTheme.colorScheme.secondaryContainer else SbStyle.UserBubbleLight,
                        shape = RoundedCornerShape(
                            topStart = 24.dp,
                            topEnd = 24.dp,
                            bottomEnd = 4.dp,
                            bottomStart = 24.dp,
                        ),
                    )
                    .combinedClickable(
                        onClick = {},
                        onLongClick = { menuOpen = true },
                    )
                    .padding(horizontal = 16.dp, vertical = 12.dp),
                fontSize = 17.sp,
                lineHeight = 26.sp,
                color = MaterialTheme.colorScheme.onSurface,
            )
            DropdownMenu(expanded = menuOpen, onDismissRequest = { menuOpen = false }) {
                DropdownMenuItem(
                    text = { Text("复制") },
                    leadingIcon = { Icon(Icons.Rounded.ContentCopy, null, Modifier.size(18.dp)) },
                    onClick = {
                        menuOpen = false
                        clipboard.setText(AnnotatedString(content))
                    },
                )
                DropdownMenuItem(
                    text = { Text("选择") },
                    leadingIcon = { Icon(Icons.Rounded.SelectAll, null, Modifier.size(18.dp)) },
                    onClick = {
                        menuOpen = false
                        selecting = true
                    },
                )
            }
        }
    }

    if (selecting) {
        MessageSelectionSheet(text = content) { selecting = false }
    }
}

@Composable
internal fun AssistantMessageRow(content: String, isStreaming: Boolean) {
    val clipboard = LocalClipboardManager.current
    var menuOpen by remember { mutableStateOf(false) }
    var selecting by remember { mutableStateOf(false) }

    Box(Modifier.fillMaxWidth()) {
        Column(
            modifier = Modifier
                .widthIn(max = 800.dp)
                .combinedClickable(
                    enabled = !isStreaming && content.isNotBlank(),
                    onClick = {},
                    onLongClick = { menuOpen = true },
                ),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (content.isNotBlank()) {
                MarkdownContent(text = content, selectable = false)
            }
            if (isStreaming && content.isBlank()) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    DeliveryLoadingMark(14, chatRunning())
                    Text("正在生成回复…", fontSize = 13.sp, color = chatTertiary())
                }
            }
        }
        DropdownMenu(expanded = menuOpen, onDismissRequest = { menuOpen = false }) {
            DropdownMenuItem(
                text = { Text("复制") },
                leadingIcon = { Icon(Icons.Rounded.ContentCopy, null, Modifier.size(18.dp)) },
                onClick = {
                    menuOpen = false
                    clipboard.setText(AnnotatedString(content))
                },
            )
            DropdownMenuItem(
                text = { Text("选择") },
                leadingIcon = { Icon(Icons.Rounded.SelectAll, null, Modifier.size(18.dp)) },
                onClick = {
                    menuOpen = false
                    selecting = true
                },
            )
        }
    }

    if (selecting) {
        MessageSelectionSheet(text = content) { selecting = false }
    }
}

@Composable
internal fun MessageSelectionSheet(text: String, dismiss: () -> Unit) {
    SbSheet(
        dismiss = dismiss,
        containerColor = if (isSystemInDarkTheme()) MaterialTheme.colorScheme.surface else Color.White,
    ) {
        CenterAlignedTopAppBar(
            title = { Text("选择", maxLines = 1, fontSize = 16.sp, fontWeight = FontWeight.SemiBold) },
            expandedHeight = 52.dp,
            windowInsets = WindowInsets(0),
            colors = TopAppBarDefaults.centerAlignedTopAppBarColors(containerColor = Color.Transparent),
            actions = {
                TextButton(onClick = dismiss) {
                    Text("完成", color = MaterialTheme.colorScheme.onSurface, fontWeight = FontWeight.SemiBold)
                }
            },
        )
        SelectionContainer(Modifier.weight(1f, fill = false)) {
            Text(
                text = text,
                modifier = Modifier
                    .fillMaxWidth()
                    .verticalScroll(rememberScrollState())
                    .padding(start = 20.dp, end = 20.dp, top = 16.dp, bottom = 32.dp),
                fontSize = 17.sp,
                lineHeight = 24.sp,
                color = chatInk(),
            )
        }
    }
}

/**
 * 1:1 parity with dudu ProcessGroup:
 * Collapsible timeline of consecutive thinking & tool calls with 20fps sine pulse when running.
 */
@Composable
internal fun ProcessGroupView(
    groupKey: String,
    records: List<ToolCallRecord>,
    isRunning: Boolean,
    onOpenTool: (ToolCallRecord) -> Unit,
) {
    var expanded by remember(groupKey) { mutableStateOf(isRunning) }
    val tertiary = chatTertiary()
    val latest = records.lastOrNull()
    val headerTitle = remember(records, isRunning) {
        if (isRunning && latest != null) {
            val prefix = if (latest.isThinking) "正在思考" else "正在${toolActionLabel(latest)}"
            val detail = latest.summary.lineSequence().firstOrNull { it.isNotBlank() }.orEmpty().trim()
            if (detail.isNotEmpty() && detail != prefix) "$prefix · $detail" else prefix
        } else {
            val thinkCount = records.count { it.isThinking }
            val toolCount = records.size - thinkCount
            when {
                thinkCount > 0 && toolCount > 0 -> "已思考并调用 $toolCount 次工具"
                thinkCount > 0 -> "已深度思考"
                toolCount == 1 -> "${toolActionLabel(records.first())} · ${records.first().summary.take(28)}"
                else -> "已完成 $toolCount 步执行"
            }
        }
    }

    var pulse by remember { mutableFloatStateOf(1f) }
    if (isRunning && motionOn()) {
        LaunchedEffect(Unit) {
            while (true) {
                pulse = (0.68 + 0.32 * (0.5 + 0.5 * sin(System.nanoTime() / 1e9 * 3.2))).toFloat()
                delay(50)
            }
        }
    }

    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 24.dp)
                .clickable(role = Role.Button) { expanded = !expanded },
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Icon(
                imageVector = if (expanded) Icons.Rounded.KeyboardArrowUp else toolIcon(latest),
                contentDescription = null,
                modifier = Modifier.size(16.dp),
                tint = tertiary,
            )
            Text(
                text = headerTitle,
                modifier = Modifier
                    .weight(1f)
                    .graphicsLayer { alpha = if (isRunning) pulse else 1f },
                fontSize = 15.sp,
                lineHeight = 21.sp,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                color = tertiary,
            )
        }

        if (expanded) {
            Column(
                modifier = Modifier.padding(start = 2.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                records.forEach { record ->
                    if (record.isThinking) {
                        ThoughtTimelineRow(record)
                    } else {
                        ToolCallTimelineRow(record) { onOpenTool(record) }
                    }
                }
            }
        }
    }
}

@Composable
private fun ThoughtTimelineRow(record: ToolCallRecord) {
    var open by remember(record.id) { mutableStateOf(record.expanded) }
    val detailText = when (val p = record.payload) {
        is ToolPayload.Text -> p.detail
        else -> ""
    }.ifBlank { record.summary }
    val summaryLine = detailText.lineSequence().firstOrNull { it.isNotBlank() }.orEmpty().replace("**", "").trim()

    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 24.dp)
                .clickable(role = Role.Button) { open = !open },
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Icon(Icons.Rounded.Psychology, null, Modifier.size(16.dp), tint = chatTertiary())
            Text("思考", fontSize = 15.sp, color = chatTertiary())
            if (!open && summaryLine.isNotEmpty()) {
                ProcessDot()
                Text(
                    text = summaryLine,
                    modifier = Modifier.weight(1f),
                    fontSize = 13.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    color = chatTertiary(),
                )
            }
        }
        if (open && detailText.isNotBlank()) {
            SelectionContainer {
                Text(
                    text = detailText,
                    modifier = Modifier.padding(start = 22.dp, top = 2.dp, bottom = 2.dp),
                    fontSize = 14.sp,
                    lineHeight = 21.sp,
                    color = chatSecondary(),
                )
            }
        }
    }
}

@Composable
private fun ToolCallTimelineRow(record: ToolCallRecord, onOpen: () -> Unit) {
    val isError = record.status.equals("Failed", ignoreCase = true) || record.status.equals("Error", ignoreCase = true)
    val tint = if (isError) MaterialTheme.colorScheme.error else chatTertiary()
    val detail = record.summary.takeIf { it.isNotBlank() } ?: when (val p = record.payload) {
        is ToolPayload.Command -> p.command
        is ToolPayload.ReadResult -> p.path
        is ToolPayload.Diff -> p.files.firstOrNull()?.path
        is ToolPayload.Text -> p.detail.lineSequence().firstOrNull()
    }

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 24.dp)
            .clickable(role = Role.Button, onClick = onOpen),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Icon(toolIcon(record), null, Modifier.size(14.dp), tint = tint)
        Text(
            text = toolActionLabel(record),
            fontSize = 15.sp,
            lineHeight = 21.sp,
            color = tint,
            maxLines = 1,
        )
        if (!detail.isNullOrBlank()) {
            ProcessDot()
            Text(
                text = detail,
                modifier = Modifier.weight(1f),
                fontSize = 13.sp,
                lineHeight = 19.sp,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                color = tint,
            )
        }
    }
}

@Composable
private fun ProcessDot() {
    Box(
        Modifier
            .padding(horizontal = 2.dp)
            .size(2.dp)
            .background(chatTertiary().copy(alpha = 0.6f), CircleShape),
    )
}

/**
 * 1:1 parity with dudu RunningStatus + ShimmerText:
 * 0.5dp hairline + rotating working mark + 105-degree shimmer text with tabular figures timer.
 */
@Composable
internal fun RunningStatusRow(actionSummary: String, startedAtMs: Long?) {
    var now by remember { mutableLongStateOf(System.currentTimeMillis()) }
    LaunchedEffect(Unit) {
        while (true) {
            delay(1_000L)
            now = System.currentTimeMillis()
        }
    }
    val label = remember(actionSummary, startedAtMs, now) {
        val base = actionSummary.ifBlank { "深度思考中" }
        if (startedAtMs == null) "$base ···"
        else "$base，用时 ${formatDurationZh(maxOf(1_000L, now - startedAtMs))} ···"
    }

    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        HorizontalDivider(thickness = 0.5.dp, color = MaterialTheme.colorScheme.onSurface.copy(alpha = 0.10f))
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            WorkingMark(15.dp, chatRunning())
            ShimmerStatusText(label, chatRunning(), chatRunningHighlight())
        }
    }
}

@Composable
private fun ShimmerStatusText(text: String, color: Color, highlight: Color) {
    var box by remember { mutableStateOf(IntSize.Zero) }
    var progress by remember { mutableFloatStateOf(0f) }
    val moving = motionOn()

    LaunchedEffect(moving) {
        if (!moving) {
            progress = 0f
            return@LaunchedEffect
        }
        val began = withFrameNanos { it }
        while (true) {
            val elapsed = (withFrameNanos { it } - began) / 1e9 - 0.3
            progress = if (elapsed < 0.0) 0f else (floor(minOf(1.0, (elapsed % 1.5) / 1.0) * 48.0) / 48.0).toFloat()
        }
    }

    Box {
        Text(
            text = text,
            modifier = Modifier.onSizeChanged { box = it },
            fontSize = 14.sp,
            color = color,
            style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
        )
        if (moving && box.width > 0) {
            val w = box.width.toFloat()
            val h = box.height.toFloat()
            val angle = Math.toRadians(105.0)
            val dx = sin(angle).toFloat()
            val dy = -cos(angle).toFloat()
            val length = abs(w * dx) + abs(h * dy)
            val shift = (progress * 2f - 1f) * w
            val band = Brush.linearGradient(
                0f to Color.Transparent,
                0.4f to highlight,
                0.6f to highlight,
                1f to Color.Transparent,
                start = Offset(w / 2f - dx * length / 2f + shift, h / 2f - dy * length / 2f),
                end = Offset(w / 2f + dx * length / 2f + shift, h / 2f + dy * length / 2f),
            )
            Text(
                text = text,
                modifier = Modifier.clearAndSetSemantics { },
                fontSize = 14.sp,
                style = LocalTextStyle.current.copy(brush = band, fontFeatureSettings = "tnum"),
            )
        }
    }
}

@Composable
internal fun TurnChangesSummaryCard(
    fileCount: Int,
    additions: Int,
    deletions: Int,
    singleFileName: String? = null,
    onOpen: () -> Unit,
) {
    val dark = isSystemInDarkTheme()
    Surface(
        onClick = onOpen,
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(16.dp),
        color = if (dark) MaterialTheme.colorScheme.surfaceContainer else Color(0xFFF9FAFB),
        border = BorderStroke(0.5.dp, if (dark) MaterialTheme.colorScheme.outlineVariant else Color.Black.copy(alpha = 0.04f)),
    ) {
        Row(
            modifier = Modifier
                .heightIn(min = 56.dp)
                .padding(14.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Icon(Icons.Rounded.Description, null, Modifier.size(22.dp), tint = SbStyle.BrandBlue)
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Text(
                    text = singleFileName ?: "已编辑 $fileCount 个文件",
                    fontSize = 15.sp,
                    lineHeight = 20.sp,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    color = MaterialTheme.colorScheme.onSurface,
                )
                FileChangeCounts(additions, deletions)
            }
            Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, null, Modifier.size(16.dp), tint = chatTertiary())
        }
    }
}

@Composable
internal fun SystemNoticeRow(content: String) {
    Text(
        text = content,
        modifier = Modifier
            .fillMaxWidth()
            .padding(vertical = 4.dp),
        fontSize = 13.sp,
        lineHeight = 18.sp,
        color = chatTertiary(),
        textAlign = TextAlign.Center,
    )
}

@Composable
internal fun ToolDetailSheet(record: ToolCallRecord, dismiss: () -> Unit) {
    SbSheet(dismiss = dismiss, containerColor = MaterialTheme.colorScheme.surface) {
        SheetHeader(title = "${toolActionLabel(record)} · ${record.toolName}", dismiss = dismiss)
        when (val p = record.payload) {
            is ToolPayload.Diff -> {
                val first = p.files.firstOrNull()
                if (first != null) {
                    Box(Modifier.fillMaxWidth().heightIn(min = 320.dp, max = 560.dp)) {
                        UnifiedDiffViewer(first)
                    }
                } else {
                    Text("无差异内容", Modifier.padding(20.dp), color = chatSecondary())
                }
            }
            is ToolPayload.Command -> {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .verticalScroll(rememberScrollState())
                        .padding(horizontal = 16.dp, vertical = 12.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    MarkdownCodeBlock(p.command, language = p.cwd ?: "shell")
                    if (p.output.isNotBlank()) {
                        MarkdownCodeBlock(p.output, language = "output${p.exitCode?.let { " (exit $it)" } ?: ""}")
                    }
                }
            }
            is ToolPayload.ReadResult -> {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .verticalScroll(rememberScrollState())
                        .padding(horizontal = 16.dp, vertical = 12.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Text(
                        text = buildString {
                            append(p.path)
                            if (!p.lineRange.isNullOrBlank()) append(" (${p.lineRange})")
                        },
                        fontSize = 13.sp,
                        fontFamily = FontFamily.Monospace,
                        color = chatSecondary(),
                    )
                    MarkdownCodeBlock(p.preview, language = p.path.substringAfterLast('.', "text"))
                }
            }
            is ToolPayload.Text -> {
                SelectionContainer {
                    Text(
                        text = p.detail.ifBlank { record.summary },
                        modifier = Modifier
                            .fillMaxWidth()
                            .verticalScroll(rememberScrollState())
                            .padding(horizontal = 20.dp, vertical = 14.dp),
                        fontSize = 14.sp,
                        lineHeight = 21.sp,
                        color = chatInk(),
                    )
                }
            }
        }
    }
}

private fun toolIcon(record: ToolCallRecord?): ImageVector {
    if (record == null) return Icons.Rounded.Code
    if (record.isThinking) return Icons.Rounded.Psychology
    val name = record.toolName.lowercase(Locale.ROOT)
    return when {
        name.contains("bash") || name.contains("shell") || name.contains("exec") || name.contains("cmd") || name.contains("command") ->
            Icons.Rounded.Terminal
        name.contains("edit") || name.contains("patch") || name.contains("write") ->
            Icons.Rounded.Edit
        name.contains("read") || name.contains("view") ->
            Icons.Rounded.Visibility
        name.contains("grep") || name.contains("glob") || name.contains("search") || name.contains("find") ->
            Icons.Rounded.Search
        else -> Icons.Rounded.Code
    }
}

private fun toolActionLabel(record: ToolCallRecord): String {
    if (record.isThinking) return "思考"
    val name = record.toolName.lowercase(Locale.ROOT)
    return when {
        name.contains("bash") || name.contains("shell") || name.contains("exec") || name.contains("command") -> "运行命令"
        name.contains("edit") || name.contains("patch") -> "编辑文件"
        name.contains("write") -> "写入文件"
        name.contains("read") || name.contains("view") -> "读取文件"
        name.contains("grep") || name.contains("search") -> "搜索代码"
        name.contains("glob") || name.contains("find") -> "查找文件"
        else -> record.toolName.ifBlank { "调用工具" }
    }
}
