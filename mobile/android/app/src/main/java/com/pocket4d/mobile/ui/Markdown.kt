package com.pocket4d.mobile.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.ClipboardManager
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withLink
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.pocket4d.mobile.data.RemoteFileTransfer
import com.pocket4d.mobile.ui.theme.p4dColors
import kotlinx.coroutines.delay
import kotlin.math.min

private const val MAX_MD_CODE_LINES_PER_BLOCK = 100
private const val MAX_MD_CODE_CHARS_PER_BLOCK = 6_000
private const val MAX_MD_LANGUAGE_CHARS = 64
private const val MAX_MD_PARAGRAPH_CHARS_PER_BLOCK = 2_400
private const val MAX_MD_TABLE_ROWS_PER_BLOCK = 24
private const val MAX_MD_TABLE_RAW_ROWS = 48
private const val MAX_MD_TABLE_CELLS_PER_BLOCK = 120
private const val MAX_MD_FALLBACK_CHUNK_LINES = 48
private const val MAX_MD_FALLBACK_CHUNK_CHARS = 3_200
private const val MAX_MD_SINGLE_LINE_CHARS = 1_500

/**
 * Unified bounded clipboard copy (`P1-R2-10`) preventing Binder `TransactionTooLargeException`
 * across all Markdown and file-viewer copy triggers.
 *
 * @return `true` when [rawText] was truncated to [RemoteFileTransfer.MAX_CLIPBOARD_CHARS].
 */
internal fun copyBoundedToClipboard(clipboard: ClipboardManager, rawText: String): Boolean {
    return if (rawText.length > RemoteFileTransfer.MAX_CLIPBOARD_CHARS) {
        clipboard.setText(AnnotatedString(rawText.substring(0, RemoteFileTransfer.MAX_CLIPBOARD_CHARS)))
        true
    } else {
        clipboard.setText(AnnotatedString(rawText))
        false
    }
}

private object ChatTypography {
    val size = 15.sp
    val lineHeight = 25.sp
    val tracking = (-0.1).sp
    val blockGap = 12.dp
    val beforeHeading = 18.dp
    val afterHeading = 6.dp
}

data class MarkdownBlock(
    val kind: String,
    val text: String,
    val language: String = "",
)

@Composable
internal fun MarkdownContent(
    text: String,
    compact: Boolean = false,
    selectable: Boolean = true,
) {
    val blocks = remember(text) { parseMarkdownBlocks(text) }
    Column(Modifier.fillMaxWidth()) {
        blocks.forEachIndexed { index, block ->
            if (index > 0) {
                Spacer(
                    Modifier.height(
                        when {
                            compact -> 6.dp
                            block.kind.toIntOrNull() != null -> ChatTypography.beforeHeading
                            blocks[index - 1].kind.toIntOrNull() != null -> ChatTypography.afterHeading
                            else -> ChatTypography.blockGap
                        }
                    )
                )
            }
            MarkdownBlockItem(block = block, compact = compact, selectable = selectable)
        }
    }
}

@Composable
internal fun MarkdownBlockItem(
    block: MarkdownBlock,
    compact: Boolean = false,
    selectable: Boolean = true,
) {
    val p4d = p4dColors()
    when (block.kind) {
        "code" -> MarkdownCodeBlock(block.text, block.language)
        "plain_code" -> {
            val shape = RoundedCornerShape(6.dp)
            Column(
                Modifier
                    .fillMaxWidth()
                    .clip(shape)
                    .background(p4d.inset)
                    .border(1.dp, p4d.line, shape),
            ) {
                if (block.language.isNotBlank()) {
                    Text(
                        text = block.language,
                        modifier = Modifier
                            .fillMaxWidth()
                            .background(p4d.panel)
                            .padding(horizontal = 10.dp, vertical = 5.dp),
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        color = p4d.textFaint,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    HorizontalDivider(thickness = 1.dp, color = p4d.line)
                }
                Text(
                    text = block.text,
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState())
                        .padding(10.dp),
                    fontFamily = FontFamily.Monospace,
                    fontSize = 12.sp,
                    lineHeight = 19.sp,
                    color = p4d.text,
                )
            }
        }
        "plain_text" -> {
            Text(
                text = block.text,
                fontSize = if (compact) 13.5.sp else ChatTypography.size,
                lineHeight = if (compact) 21.sp else ChatTypography.lineHeight,
                letterSpacing = if (compact) TextUnit.Unspecified else ChatTypography.tracking,
                color = p4d.text,
            )
        }
        "table" -> {
            val rows = remember(block.text) {
                block.text.lines()
                    .filterNot { it.matches(Regex("[| :\\-]+")) }
                    .map { it.trim().trim('|').split('|').map(String::trim) }
            }
            Column(
                Modifier
                    .clip(RoundedCornerShape(6.dp))
                    .border(1.dp, p4d.lineStrong, RoundedCornerShape(6.dp))
                    .horizontalScroll(rememberScrollState()),
            ) {
                rows.forEachIndexed { rowIdx, row ->
                    Row(
                        Modifier.background(if (rowIdx == 0) p4d.panel else p4d.bg),
                    ) {
                        row.forEach { cell ->
                            Text(
                                text = inlineMarkdown(cell),
                                modifier = Modifier
                                    .widthIn(min = 84.dp, max = 220.dp)
                                    .padding(horizontal = 9.dp, vertical = 7.dp),
                                fontSize = 12.5.sp,
                                color = p4d.text,
                                fontWeight = if (rowIdx == 0) FontWeight.SemiBold else FontWeight.Normal,
                            )
                        }
                    }
                    if (rowIdx < rows.lastIndex) {
                        HorizontalDivider(thickness = 1.dp, color = p4d.line)
                    }
                }
            }
        }
        "rule" -> HorizontalDivider(thickness = 1.dp, color = p4d.line)
        else -> {
            val heading = block.kind.toIntOrNull()
            val paragraph: @Composable () -> Unit = {
                Text(
                    text = inlineMarkdown(block.text),
                    modifier = if (block.kind == "quote") {
                        Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(6.dp))
                            .background(p4d.panel)
                            .border(1.dp, p4d.line, RoundedCornerShape(6.dp))
                            .padding(10.dp)
                    } else {
                        Modifier
                    },
                    fontSize = when (heading) {
                        1 -> 19.sp
                        2 -> 17.sp
                        3 -> 15.5.sp
                        else -> if (compact) 13.5.sp else ChatTypography.size
                    },
                    lineHeight = if (compact) 21.sp else when (heading) {
                        1 -> 26.sp
                        2 -> 24.sp
                        else -> ChatTypography.lineHeight
                    },
                    letterSpacing = if (compact) TextUnit.Unspecified else ChatTypography.tracking,
                    fontWeight = if (heading != null) FontWeight.SemiBold else FontWeight.Normal,
                    color = if (heading != null) p4d.accentInk else p4d.text,
                )
            }
            if (selectable) SelectionContainer { paragraph() } else paragraph()
        }
    }
}

internal fun parseMarkdownBlocks(text: String): List<MarkdownBlock> {
    val result = mutableListOf<MarkdownBlock>()
    val lines = text.lines()
    var i = 0
    while (i < lines.size) {
        val line = lines[i]
        when {
            line.startsWith("```") || line.startsWith("~~~") -> {
                val marker = line.take(3)
                val language = line.drop(3).trim()
                i++
                val code = mutableListOf<String>()
                while (i < lines.size && !lines[i].startsWith(marker)) {
                    code.add(lines[i])
                    i++
                }
                emitBoundedCodeBlocks(code, language, result)
            }
            line.isBlank() -> Unit
            line.trim().matches(Regex("([-*_])(?:\\s*\\1){2,}")) -> result.add(MarkdownBlock("rule", ""))
            line.matches(Regex("^#{1,6} .*")) -> {
                val level = line.takeWhile { it == '#' }.length.toString()
                val headingText = line.substringAfter(' ')
                if (headingText.length <= MAX_MD_PARAGRAPH_CHARS_PER_BLOCK) {
                    result.add(MarkdownBlock(level, headingText))
                } else {
                    emitBoundedPlainChunks(
                        lines = listOf(headingText),
                        kind = "plain_text",
                        firstHeader = "",
                        out = result,
                    )
                }
            }
            line.contains('|') && i + 1 < lines.size && lines[i + 1].matches(Regex("[| :\\-]+")) -> {
                val rows = mutableListOf(line)
                i++
                while (i < lines.size && lines[i].contains('|')) {
                    rows.add(lines[i])
                    i++
                }
                i--
                emitBoundedTableBlocks(rows, result)
            }
            line.startsWith(">") -> {
                val quoted = line.removePrefix(">").trimStart()
                if (quoted.length <= MAX_MD_PARAGRAPH_CHARS_PER_BLOCK) {
                    result.add(MarkdownBlock("quote", quoted))
                } else {
                    emitBoundedPlainChunks(
                        lines = listOf(quoted),
                        kind = "plain_text",
                        firstHeader = "",
                        out = result,
                    )
                }
            }
            else -> {
                val paragraph = mutableListOf(line.replace(Regex("^\\s*[-*+] "), "• "))
                while (
                    i + 1 < lines.size &&
                    lines[i + 1].isNotBlank() &&
                    !lines[i + 1].matches(Regex("^(?:#{1,6} |[-*+] |\\d+\\. |>|```|~~~).*")) &&
                    !lines[i + 1].contains('|')
                ) {
                    i++
                    paragraph.add(lines[i])
                }
                val joined = paragraph.joinToString("\n")
                if (joined.length <= MAX_MD_PARAGRAPH_CHARS_PER_BLOCK && paragraph.size <= MAX_MD_FALLBACK_CHUNK_LINES) {
                    result.add(MarkdownBlock("text", joined))
                } else {
                    emitBoundedPlainChunks(
                        lines = paragraph,
                        kind = "plain_text",
                        firstHeader = "",
                        out = result,
                    )
                }
            }
        }
        i++
    }
    return result
}

private fun emitBoundedCodeBlocks(
    codeLines: List<String>,
    language: String,
    out: MutableList<MarkdownBlock>,
) {
    val totalChars = codeLines.sumOf { it.length + 1 }
    val hasUltraLongLine = codeLines.any { it.length > MAX_MD_SINGLE_LINE_CHARS }
    // P2-R3-02: Enforce fence language header budget in addition to code body budgets!
    val languageWithinBudget = language.length <= MAX_MD_LANGUAGE_CHARS
    if (
        languageWithinBudget &&
        codeLines.size <= MAX_MD_CODE_LINES_PER_BLOCK &&
        totalChars <= MAX_MD_CODE_CHARS_PER_BLOCK &&
        !hasUltraLongLine
    ) {
        out.add(MarkdownBlock("code", codeLines.joinToString("\n"), language))
        return
    }
    val safeLabel = when {
        language.isBlank() -> "code"
        language.length > MAX_MD_LANGUAGE_CHARS -> "${language.take(32)}…"
        else -> language
    }
    emitBoundedPlainChunks(
        lines = codeLines,
        kind = "plain_code",
        firstHeader = "$safeLabel · 超长代码块已分段降级展示",
        out = out,
    )
}

private fun emitBoundedTableBlocks(
    rawRows: List<String>,
    out: MutableList<MarkdownBlock>,
) {
    // P2-R3-02: Budget raw row count, raw total chars, AND raw line widths BEFORE filtering separators!
    val rawTotalChars = rawRows.sumOf { it.length + 1 }
    val hasWideRawLine = rawRows.any { it.length > MAX_MD_SINGLE_LINE_CHARS }
    val contentRows = rawRows.filterNot { it.matches(Regex("[| :\\-]+")) }
    var totalCells = 0
    var contentChars = 0
    for (row in contentRows) {
        contentChars += row.length + 1
        val cells = row.trim().trim('|').split('|')
        totalCells += cells.size
    }
    if (
        rawRows.size <= MAX_MD_TABLE_RAW_ROWS &&
        rawTotalChars <= MAX_MD_CODE_CHARS_PER_BLOCK &&
        !hasWideRawLine &&
        contentRows.size <= MAX_MD_TABLE_ROWS_PER_BLOCK &&
        totalCells <= MAX_MD_TABLE_CELLS_PER_BLOCK &&
        contentChars <= MAX_MD_CODE_CHARS_PER_BLOCK
    ) {
        // Emit only bounded content rows (separator noise already filtered)
        out.add(MarkdownBlock("table", contentRows.joinToString("\n")))
        return
    }
    emitBoundedPlainChunks(
        lines = rawRows,
        kind = "plain_code",
        firstHeader = "table · 超大表格（${contentRows.size} 行 / $totalCells 单元格）已分段降级展示",
        out = out,
    )
}

private fun emitBoundedPlainChunks(
    lines: List<String>,
    kind: String,
    firstHeader: String,
    out: MutableList<MarkdownBlock>,
) {
    val normalized = ArrayList<String>(lines.size)
    for (raw in lines) {
        if (raw.length <= MAX_MD_SINGLE_LINE_CHARS) {
            normalized.add(raw)
        } else {
            var pos = 0
            while (pos < raw.length) {
                val end = min(pos + MAX_MD_SINGLE_LINE_CHARS, raw.length)
                normalized.add(raw.substring(pos, end))
                pos = end
            }
        }
    }
    if (normalized.isEmpty()) {
        out.add(MarkdownBlock(kind, "", firstHeader))
        return
    }

    val chunk = ArrayList<String>()
    var chunkChars = 0
    var chunkIndex = 0

    fun flushChunk() {
        if (chunk.isEmpty()) return
        val header = if (chunkIndex == 0) firstHeader else ""
        out.add(MarkdownBlock(kind, chunk.joinToString("\n"), header))
        chunk.clear()
        chunkChars = 0
        chunkIndex++
    }

    for (line in normalized) {
        val nextChars = chunkChars + line.length + 1
        if (
            chunk.isNotEmpty() &&
            (chunk.size >= MAX_MD_FALLBACK_CHUNK_LINES || nextChars > MAX_MD_FALLBACK_CHUNK_CHARS)
        ) {
            flushChunk()
        }
        chunk.add(line)
        chunkChars += line.length + 1
    }
    flushChunk()
}

@Composable
private fun inlineMarkdown(text: String): AnnotatedString {
    val p4d = p4dColors()
    val linkColor = p4d.accentInk
    val codeBg = p4d.inset
    return remember(text, linkColor, codeBg) {
        buildAnnotatedString {
            val regex = Regex("!?\\[([^]]+)]\\(([^)]+)\\)|`([^`]+)`|\\*\\*([^*]+)\\*\\*|__([^_]+)__|~~([^~]+)~~|\\*([^*]+)\\*")
            var from = 0
            regex.findAll(text).forEach { match ->
                append(text.substring(from, match.range.first))
                when {
                    match.groups[1] != null -> {
                        val url = match.groupValues[2]
                        val isWebLink = !match.value.startsWith('!') && runCatching {
                            java.net.URI(url).scheme in listOf("https", "http", "mailto")
                        }.getOrDefault(false)
                        if (isWebLink) {
                            withLink(LinkAnnotation.Url(url, TextLinkStyles(SpanStyle(color = linkColor)))) {
                                append(match.groupValues[1])
                            }
                        } else {
                            append(match.groupValues[1])
                        }
                    }
                    match.groups[3] != null -> withStyle(
                        SpanStyle(fontFamily = FontFamily.Monospace, background = codeBg)
                    ) {
                        append(match.groupValues[3])
                    }
                    match.groups[4] != null || match.groups[5] != null -> withStyle(
                        SpanStyle(fontWeight = FontWeight.Bold)
                    ) {
                        append(match.groupValues[4].ifEmpty { match.groupValues[5] })
                    }
                    match.groups[6] != null -> withStyle(
                        SpanStyle(textDecoration = TextDecoration.LineThrough)
                    ) {
                        append(match.groupValues[6])
                    }
                    else -> withStyle(SpanStyle(fontStyle = FontStyle.Italic)) {
                        append(match.groupValues[7])
                    }
                }
                from = match.range.last + 1
            }
            append(text.substring(from))
        }
    }
}

@Composable
internal fun MarkdownCodeBlock(text: String, language: String = "") {
    val p4d = p4dColors()
    val clipboard = LocalClipboardManager.current
    var copied by remember { mutableStateOf(false) }
    LaunchedEffect(copied) {
        if (copied) {
            delay(1_800L)
            copied = false
        }
    }
    val shape = RoundedCornerShape(8.dp)
    Column(
        Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(p4d.inset)
            .border(1.dp, p4d.line, shape),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(p4d.panel)
                .padding(start = 10.dp, end = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = language.ifBlank { "code" }.take(MAX_MD_LANGUAGE_CHARS),
                modifier = Modifier.weight(1f),
                fontSize = 11.sp,
                fontFamily = FontFamily.Monospace,
                color = p4d.textFaint,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            IconButton(
                onClick = {
                    copyBoundedToClipboard(clipboard, text)
                    copied = true
                },
                modifier = Modifier.size(32.dp),
            ) {
                Icon(
                    if (copied) Icons.Rounded.Check else Icons.Rounded.ContentCopy,
                    contentDescription = "复制代码",
                    modifier = Modifier.size(15.dp),
                    tint = if (copied) p4d.good else p4d.textMuted,
                )
            }
        }
        HorizontalDivider(thickness = 1.dp, color = p4d.line)
        SelectionContainer {
            Text(
                text = text,
                modifier = Modifier
                    .horizontalScroll(rememberScrollState())
                    .padding(10.dp),
                fontFamily = FontFamily.Monospace,
                fontSize = 12.sp,
                lineHeight = 19.sp,
                color = p4d.text,
            )
        }
    }
}
