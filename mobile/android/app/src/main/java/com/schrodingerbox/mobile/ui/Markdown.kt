package com.schrodingerbox.mobile.ui

import androidx.compose.foundation.background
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
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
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
import androidx.compose.ui.text.withLink
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.delay

/**
 * 1:1 parity with dudu Markdown.kt ChatTypography:
 * 17sp body, 24sp lineHeight, -0.41sp letterSpacing, 16dp block gap,
 * 24dp before headings, 8dp after headings.
 */
private object ChatTypography {
    val size = 17.sp
    val lineHeight = 24.sp
    val tracking = (-0.41).sp
    val blockGap = 16.dp
    val beforeHeading = 24.dp
    val afterHeading = 8.dp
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
            when (block.kind) {
                "code" -> MarkdownCodeBlock(block.text, block.language)
                "table" -> {
                    val rows = remember(block.text) {
                        block.text.lines()
                            .filterNot { it.matches(Regex("[| :\\-]+")) }
                            .map { it.trim().trim('|').split('|').map(String::trim) }
                    }
                    Column(Modifier.horizontalScroll(rememberScrollState())) {
                        rows.forEachIndexed { rowIdx, row ->
                            Row(
                                Modifier.background(
                                    if (rowIdx == 0) MaterialTheme.colorScheme.surfaceContainer
                                    else MaterialTheme.colorScheme.surface,
                                )
                            ) {
                                row.forEach { cell ->
                                    Text(
                                        text = inlineMarkdown(cell),
                                        modifier = Modifier
                                            .widthIn(min = 96.dp, max = 240.dp)
                                            .padding(10.dp),
                                        fontSize = 14.sp,
                                        fontWeight = if (rowIdx == 0) FontWeight.Medium else FontWeight.Normal,
                                    )
                                }
                            }
                            HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                        }
                    }
                }
                "rule" -> HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                else -> {
                    val heading = block.kind.toIntOrNull()
                    val paragraph: @Composable () -> Unit = {
                        Text(
                            text = inlineMarkdown(block.text),
                            modifier = if (block.kind == "quote") {
                                Modifier
                                    .fillMaxWidth()
                                    .background(MaterialTheme.colorScheme.surfaceContainer, RoundedCornerShape(8.dp))
                                    .padding(12.dp)
                            } else {
                                Modifier
                            },
                            fontSize = when (heading) {
                                1 -> 24.sp
                                2 -> 21.sp
                                3 -> ChatTypography.size
                                else -> if (compact) 14.sp else ChatTypography.size
                            },
                            lineHeight = if (compact) 22.sp else when (heading) {
                                1 -> 31.sp
                                2 -> 27.sp
                                else -> ChatTypography.lineHeight
                            },
                            letterSpacing = if (compact) TextUnit.Unspecified else ChatTypography.tracking,
                            fontWeight = if (heading != null) FontWeight.SemiBold else FontWeight.Normal,
                            color = MaterialTheme.colorScheme.onSurface,
                        )
                    }
                    if (selectable) SelectionContainer { paragraph() } else paragraph()
                }
            }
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
                result.add(MarkdownBlock("code", code.joinToString("\n"), language))
            }
            line.isBlank() -> Unit
            line.trim().matches(Regex("([-*_])(?:\\s*\\1){2,}")) -> result.add(MarkdownBlock("rule", ""))
            line.matches(Regex("^#{1,6} .*")) -> result.add(
                MarkdownBlock(line.takeWhile { it == '#' }.length.toString(), line.substringAfter(' '))
            )
            line.contains('|') && i + 1 < lines.size && lines[i + 1].matches(Regex("[| :\\-]+")) -> {
                val rows = mutableListOf(line)
                i++
                while (i < lines.size && lines[i].contains('|')) {
                    rows.add(lines[i])
                    i++
                }
                i--
                result.add(MarkdownBlock("table", rows.joinToString("\n")))
            }
            line.startsWith(">") -> result.add(MarkdownBlock("quote", line.removePrefix(">").trimStart()))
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
                result.add(MarkdownBlock("text", paragraph.joinToString("\n")))
            }
        }
        i++
    }
    return result
}

@Composable
private fun inlineMarkdown(text: String): AnnotatedString {
    val linkColor = MaterialTheme.colorScheme.secondary
    val codeColor = MaterialTheme.colorScheme.surfaceContainerHigh
    return remember(text, linkColor, codeColor) {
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
                        SpanStyle(fontFamily = FontFamily.Monospace, background = codeColor)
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
    val clipboard = LocalClipboardManager.current
    var copied by remember { mutableStateOf(false) }
    LaunchedEffect(copied) {
        if (copied) {
            delay(1_800L)
            copied = false
        }
    }
    Column(
        Modifier
            .fillMaxWidth()
            .background(MaterialTheme.colorScheme.surfaceContainer, RoundedCornerShape(12.dp)),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(start = 12.dp, end = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = language.ifBlank { "code" },
                modifier = Modifier.weight(1f),
                style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            IconButton(
                onClick = {
                    clipboard.setText(AnnotatedString(text))
                    copied = true
                },
                modifier = Modifier.size(36.dp),
            ) {
                Icon(
                    if (copied) Icons.Rounded.Check else Icons.Rounded.ContentCopy,
                    contentDescription = "复制代码",
                    modifier = Modifier.size(16.dp),
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }
        SelectionContainer {
            Text(
                text = text,
                modifier = Modifier
                    .horizontalScroll(rememberScrollState())
                    .padding(start = 12.dp, end = 12.dp, bottom = 12.dp),
                fontFamily = FontFamily.Monospace,
                fontSize = 13.sp,
                lineHeight = 20.sp,
            )
        }
    }
}
