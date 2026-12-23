@file:OptIn(
    androidx.compose.material3.ExperimentalMaterial3Api::class,
    androidx.compose.foundation.ExperimentalFoundationApi::class,
)

package com.schrodingerbox.mobile.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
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
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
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
import com.schrodingerbox.mobile.ui.theme.sbColors
import kotlinx.coroutines.delay
import java.util.Locale
import kotlin.math.abs
import kotlin.math.cos
import kotlin.math.floor
import kotlin.math.sin

private val REFERENCED_FILE_REGEX = Regex(
    """(?:`|\()([A-Za-z0-9_.\-/]+?\.(?:png|jpe?g|webp|gif|pdf|html?|md|markdown|json|kt|kts|java|rs|ts|tsx|js|jsx|py|go|toml|yaml|yml|xml|css|sh|sql|txt|csv|log))(?:`|\))""",
    RegexOption.IGNORE_CASE,
)

private fun extractReferencedRelativePaths(content: String): List<String> {
    if (content.isBlank()) return emptyList()
    val out = linkedSetOf<String>()
    REFERENCED_FILE_REGEX.findAll(content).forEach { match ->
        val raw = match.groupValues[1].trim()
        if (raw.isEmpty() || raw.length > 260) return@forEach
        if (raw.startsWith("/") || raw.startsWith("~") || raw.contains("://") || raw.contains("..")) return@forEach
        if (raw.startsWith("http", ignoreCase = true) || raw.startsWith("www.", ignoreCase = true)) return@forEach
        out.add(raw)
        if (out.size >= 6) return out.toList()
    }
    return out.toList()
}

/**
 * 1:1 with `.wish-slip` in `android-v2-design-demo.html`:
 * Warm matte Wish Slip user message card with `sb.wishBg`, 1px `sb.wishBorder`,
 * 2.5dp solid `sb.brand` left edge accent bar, and asymmetric `(6, 12, 4, 12)` dp corners.
 */
@Composable
internal fun UserMessageBubble(content: String) {
    val sb = sbColors()
    val clipboard = LocalClipboardManager.current
    var menuOpen by remember { mutableStateOf(false) }
    var selecting by remember { mutableStateOf(false) }
    val shape = RoundedCornerShape(
        topStart = 6.dp,
        topEnd = 12.dp,
        bottomEnd = 4.dp,
        bottomStart = 12.dp,
    )

    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
        Box {
            Box(
                modifier = Modifier
                    .widthIn(max = 320.dp)
                    .clip(shape)
                    .background(sb.wishBg)
                    .border(1.dp, sb.wishBorder, shape)
                    .drawWithContent {
                        drawContent()
                        drawRect(
                            color = sb.brand,
                            topLeft = Offset.Zero,
                            size = Size(2.5.dp.toPx(), size.height),
                        )
                    }
                    .combinedClickable(
                        onClick = {},
                        onLongClick = { menuOpen = true },
                    )
                    .padding(start = 14.dp, end = 13.dp, top = 10.dp, bottom = 10.dp),
            ) {
                Text(
                    text = content,
                    fontSize = 15.sp,
                    lineHeight = 24.sp,
                    color = sb.text,
                )
            }
            DropdownMenu(
                expanded = menuOpen,
                onDismissRequest = { menuOpen = false },
                containerColor = sb.floating,
            ) {
                DropdownMenuItem(
                    text = { Text("复制", color = sb.text) },
                    leadingIcon = { Icon(Icons.Rounded.ContentCopy, null, Modifier.size(18.dp), tint = sb.textMuted) },
                    onClick = {
                        menuOpen = false
                        clipboard.setText(AnnotatedString(content))
                    },
                )
                DropdownMenuItem(
                    text = { Text("选择", color = sb.text) },
                    leadingIcon = { Icon(Icons.Rounded.SelectAll, null, Modifier.size(18.dp), tint = sb.textMuted) },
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
internal fun AssistantMessageRow(
    content: String,
    isStreaming: Boolean,
    canOpenFiles: Boolean = true,
    onOpenFile: ((String) -> Unit)? = null,
) {
    val sb = sbColors()
    val clipboard = LocalClipboardManager.current
    var menuOpen by remember { mutableStateOf(false) }
    var selecting by remember { mutableStateOf(false) }

    val referencedFiles = remember(content, isStreaming, canOpenFiles) {
        if (isStreaming || !canOpenFiles || onOpenFile == null) emptyList()
        else extractReferencedRelativePaths(content)
    }

    Box(Modifier.fillMaxWidth()) {
        Column(
            modifier = Modifier
                .widthIn(max = 800.dp)
                .combinedClickable(
                    enabled = !isStreaming && content.isNotBlank(),
                    onClick = {},
                    onLongClick = { menuOpen = true },
                ),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            if (content.isNotBlank()) {
                MarkdownContent(text = content, selectable = false)
            }
            if (isStreaming && content.isBlank()) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    DeliveryLoadingMark(14, sb.sigRun)
                    Text("正在生成回复…", fontSize = 13.sp, color = sb.textFaint)
                }
            }

            // Inline referenced file attachment cards (1:1 `.att-grid` / `.att-card`)
            if (referencedFiles.isNotEmpty() && onOpenFile != null) {
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text(
                        text = "消息提及的工作区文件（点此预览或下载）",
                        fontSize = 11.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = sb.textFaint,
                    )
                    referencedFiles.forEach { relPath ->
                        InlineFileAttachmentCard(
                            relativePath = relPath,
                            onClick = { onOpenFile(relPath) },
                        )
                    }
                }
            }
        }
        DropdownMenu(
            expanded = menuOpen,
            onDismissRequest = { menuOpen = false },
            containerColor = sb.floating,
        ) {
            DropdownMenuItem(
                text = { Text("复制", color = sb.text) },
                leadingIcon = { Icon(Icons.Rounded.ContentCopy, null, Modifier.size(18.dp), tint = sb.textMuted) },
                onClick = {
                    menuOpen = false
                    clipboard.setText(AnnotatedString(content))
                },
            )
            DropdownMenuItem(
                text = { Text("选择", color = sb.text) },
                leadingIcon = { Icon(Icons.Rounded.SelectAll, null, Modifier.size(18.dp), tint = sb.textMuted) },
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
private fun InlineFileAttachmentCard(
    relativePath: String,
    onClick: () -> Unit,
) {
    val sb = sbColors()
    Surface(
        onClick = onClick,
        shape = RoundedCornerShape(8.dp),
        color = sb.panel,
        border = BorderStroke(1.dp, sb.line),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 11.dp, vertical = 9.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            FileExtBadge(relativePath)
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(
                    text = relativePath.substringAfterLast('/'),
                    fontSize = 13.5.sp,
                    fontWeight = FontWeight.Medium,
                    color = sb.text,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = relativePath,
                    fontSize = 11.5.sp,
                    fontFamily = FontFamily.Monospace,
                    color = sb.textFaint,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            SbEngineTag(text = "查看")
        }
    }
}

@Composable
internal fun MessageSelectionSheet(text: String, dismiss: () -> Unit) {
    val sb = sbColors()
    SbSheet(dismiss = dismiss, containerColor = sb.floating) {
        CenterAlignedTopAppBar(
            title = { Text("选择文本", maxLines = 1, fontSize = 15.5.sp, fontWeight = FontWeight.SemiBold, color = sb.text) },
            expandedHeight = 48.dp,
            windowInsets = WindowInsets(0),
            colors = TopAppBarDefaults.centerAlignedTopAppBarColors(containerColor = Color.Transparent),
            actions = {
                TextButton(onClick = dismiss) {
                    Text("完成", color = sb.accentInk, fontWeight = FontWeight.SemiBold)
                }
            },
        )
        HorizontalDivider(thickness = 1.dp, color = sb.line)
        SelectionContainer(Modifier.weight(1f, fill = false)) {
            Text(
                text = text,
                modifier = Modifier
                    .fillMaxWidth()
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = 18.dp, vertical = 14.dp),
                fontSize = 15.sp,
                lineHeight = 24.sp,
                color = sb.text,
            )
        }
    }
}

/**
 * 1:1 with `.proc-group` in `android-v2-design-demo.html`:
 * Collapsible timeline with 1.5dp `sb.lineStrong` left rail.
 */
@Composable
internal fun ProcessGroupView(
    groupKey: String,
    records: List<ToolCallRecord>,
    isRunning: Boolean,
    onOpenTool: (ToolCallRecord) -> Unit,
) {
    val sb = sbColors()
    var expanded by remember(groupKey) { mutableStateOf(isRunning) }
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
                else -> "已完成 $toolCount 步工具调用"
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

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .drawWithContent {
                drawContent()
                drawRect(
                    color = sb.lineStrong,
                    topLeft = Offset.Zero,
                    size = Size(1.5.dp.toPx(), size.height),
                )
            }
            .padding(start = 10.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 24.dp)
                .clickable(role = Role.Button) { expanded = !expanded },
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Icon(
                imageVector = if (expanded) Icons.Rounded.KeyboardArrowDown else Icons.AutoMirrored.Rounded.KeyboardArrowRight,
                contentDescription = null,
                modifier = Modifier.size(16.dp),
                tint = sb.textFaint,
            )
            Text(
                text = headerTitle,
                modifier = Modifier
                    .weight(1f)
                    .graphicsLayer { alpha = if (isRunning) pulse else 1f },
                fontSize = 13.sp,
                lineHeight = 19.sp,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                color = sb.textFaint,
            )
        }

        if (expanded) {
            Column(
                modifier = Modifier.padding(start = 2.dp, top = 2.dp),
                verticalArrangement = Arrangement.spacedBy(5.dp),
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
    val sb = sbColors()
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
                .heightIn(min = 22.dp)
                .clickable(role = Role.Button) { open = !open },
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Icon(Icons.Rounded.Psychology, null, Modifier.size(14.dp), tint = sb.textFaint)
            Text("思考", fontSize = 12.5.sp, color = sb.textMuted)
            if (!open && summaryLine.isNotEmpty()) {
                ProcessDot()
                Text(
                    text = summaryLine,
                    modifier = Modifier.weight(1f),
                    fontSize = 12.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    color = sb.textFaint,
                )
            }
        }
        if (open && detailText.isNotBlank()) {
            SelectionContainer {
                Text(
                    text = detailText,
                    modifier = Modifier.padding(start = 20.dp, top = 2.dp, bottom = 2.dp),
                    fontSize = 13.sp,
                    lineHeight = 20.sp,
                    color = sb.textMuted,
                )
            }
        }
    }
}

@Composable
private fun ToolCallTimelineRow(record: ToolCallRecord, onOpen: () -> Unit) {
    val sb = sbColors()
    val isError = record.status.equals("Failed", ignoreCase = true) || record.status.equals("Error", ignoreCase = true)
    val dotColor = if (isError) sb.bad else sb.good
    val textColor = if (isError) sb.bad else sb.textMuted
    val detail = record.summary.takeIf { it.isNotBlank() } ?: when (val p = record.payload) {
        is ToolPayload.Command -> p.command
        is ToolPayload.ReadResult -> p.path
        is ToolPayload.Diff -> p.files.firstOrNull()?.path
        is ToolPayload.Text -> p.detail.lineSequence().firstOrNull()
    }

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 22.dp)
            .clickable(role = Role.Button, onClick = onOpen),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        SbStatusDot(color = dotColor, size = 5.5.dp)
        Text(
            text = toolActionLabel(record),
            fontSize = 12.sp,
            fontFamily = FontFamily.Monospace,
            color = textColor,
            maxLines = 1,
        )
        if (!detail.isNullOrBlank()) {
            ProcessDot()
            Text(
                text = detail,
                modifier = Modifier.weight(1f),
                fontSize = 12.sp,
                fontFamily = FontFamily.Monospace,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                color = sb.textFaint,
            )
        }
    }
}

@Composable
private fun ProcessDot() {
    Box(
        Modifier
            .padding(horizontal = 1.dp)
            .size(2.dp)
            .background(sbColors().textGhost, CircleShape),
    )
}

@Composable
internal fun RunningStatusRow(actionSummary: String, startedAtMs: Long?) {
    val sb = sbColors()
    var now by remember { mutableLongStateOf(System.currentTimeMillis()) }
    LaunchedEffect(Unit) {
        while (true) {
            delay(1_000L)
            now = System.currentTimeMillis()
        }
    }
    val label = remember(actionSummary, startedAtMs, now) {
        val base = actionSummary.ifBlank { "执行中" }
        if (startedAtMs == null) "$base ···"
        else "$base · 用时 ${formatDurationZh(maxOf(1_000L, now - startedAtMs))}"
    }

    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        HorizontalDivider(thickness = 1.dp, color = sb.lineSubtle)
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            WorkingMark(14.dp, sb.sigRun)
            ShimmerStatusText(label, sb.sigRun, sb.brand)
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
            fontSize = 13.sp,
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
                fontSize = 13.sp,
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
    val sb = sbColors()
    Surface(
        onClick = onOpen,
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(8.dp),
        color = sb.panel,
        border = BorderStroke(1.dp, sb.line),
    ) {
        Row(
            modifier = Modifier
                .heightIn(min = 52.dp)
                .padding(horizontal = 12.dp, vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Box(
                modifier = Modifier
                    .size(34.dp)
                    .clip(RoundedCornerShape(6.dp))
                    .background(sb.inset)
                    .border(1.dp, sb.line, RoundedCornerShape(6.dp)),
                contentAlignment = Alignment.Center,
            ) {
                Icon(Icons.Rounded.Description, null, Modifier.size(18.dp), tint = sb.accentInk)
            }
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Text(
                    text = singleFileName ?: "本轮已变更 $fileCount 个文件",
                    fontSize = 13.5.sp,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    color = sb.text,
                )
                FileChangeCounts(additions, deletions)
            }
            Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, null, Modifier.size(16.dp), tint = sb.textFaint)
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
        fontSize = 12.sp,
        lineHeight = 18.sp,
        color = sbColors().textFaint,
        textAlign = TextAlign.Center,
    )
}

@Composable
internal fun ToolDetailSheet(
    record: ToolCallRecord,
    canReadFiles: Boolean = true,
    onOpenFile: ((String) -> Unit)? = null,
    dismiss: () -> Unit,
) {
    val sb = sbColors()
    val payload = record.payload
    if (payload is ToolPayload.Diff && payload.files.isNotEmpty()) {
        MultiFileDiffSheet(
            files = payload.files,
            canReadFiles = canReadFiles,
            onOpenFile = onOpenFile,
            dismiss = dismiss,
        )
        return
    }
    SbSheet(dismiss = dismiss, containerColor = sb.floating) {
        SheetHeader(
            title = "${toolActionLabel(record)} · ${record.toolName}",
            dismiss = dismiss,
            action = if (payload is ToolPayload.ReadResult && canReadFiles && onOpenFile != null && !payload.path.startsWith("/") && !payload.path.contains("..")) {
                {
                    TextButton(onClick = { onOpenFile(payload.path) }) {
                        Text("查看原件", fontSize = 12.5.sp, fontWeight = FontWeight.SemiBold, color = sb.accentInk)
                    }
                }
            } else null,
        )
        when (val p = payload) {
            is ToolPayload.Diff -> {
                Text("无差异内容", Modifier.padding(20.dp), color = sb.textMuted)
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
                        fontSize = 12.5.sp,
                        fontFamily = FontFamily.Monospace,
                        color = sb.textMuted,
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
                            .padding(horizontal = 18.dp, vertical = 14.dp),
                        fontSize = 13.5.sp,
                        lineHeight = 20.sp,
                        color = sb.text,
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
        name.contains("bash") || name.contains("shell") || name.contains("exec") || name.contains("command") -> "exec"
        name.contains("edit") || name.contains("patch") -> "edit_file"
        name.contains("write") -> "write_file"
        name.contains("read") || name.contains("view") -> "read_file"
        name.contains("grep") || name.contains("search") -> "search"
        name.contains("glob") || name.contains("find") -> "find"
        else -> record.toolName.ifBlank { "tool" }
    }
}
