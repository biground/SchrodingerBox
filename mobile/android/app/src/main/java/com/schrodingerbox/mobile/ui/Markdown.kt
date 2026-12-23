package com.schrodingerbox.mobile.ui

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
import com.schrodingerbox.mobile.ui.theme.sbColors
import kotlinx.coroutines.delay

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
    val sb = sbColors()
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
                    Column(
                        Modifier
                            .clip(RoundedCornerShape(6.dp))
                            .border(1.dp, sb.lineStrong, RoundedCornerShape(6.dp))
                            .horizontalScroll(rememberScrollState()),
                    ) {
                        rows.forEachIndexed { rowIdx, row ->
                            Row(
                                Modifier.background(if (rowIdx == 0) sb.panel else sb.bg),
                            ) {
                                row.forEach { cell ->
                                    Text(
                                        text = inlineMarkdown(cell),
                                        modifier = Modifier
                                            .widthIn(min = 84.dp, max = 220.dp)
                                            .padding(horizontal = 9.dp, vertical = 7.dp),
                                        fontSize = 12.5.sp,
                                        color = sb.text,
                                        fontWeight = if (rowIdx == 0) FontWeight.SemiBold else FontWeight.Normal,
                                    )
                                }
                            }
                            if (rowIdx < rows.lastIndex) {
                                HorizontalDivider(thickness = 1.dp, color = sb.line)
                            }
                        }
                    }
                }
                "rule" -> HorizontalDivider(thickness = 1.dp, color = sb.line)
                else -> {
                    val heading = block.kind.toIntOrNull()
                    val paragraph: @Composable () -> Unit = {
                        Text(
                            text = inlineMarkdown(block.text),
                            modifier = if (block.kind == "quote") {
                                Modifier
                                    .fillMaxWidth()
                                    .clip(RoundedCornerShape(6.dp))
                                    .background(sb.panel)
                                    .border(1.dp, sb.line, RoundedCornerShape(6.dp))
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
                            color = if (heading != null) sb.accentInk else sb.text,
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
    val sb = sbColors()
    val linkColor = sb.accentInk
    val codeBg = sb.inset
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
    val sb = sbColors()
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
            .background(sb.inset)
            .border(1.dp, sb.line, shape),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(sb.panel)
                .padding(start = 10.dp, end = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = language.ifBlank { "code" },
                modifier = Modifier.weight(1f),
                fontSize = 11.sp,
                fontFamily = FontFamily.Monospace,
                color = sb.textFaint,
            )
            IconButton(
                onClick = {
                    clipboard.setText(AnnotatedString(text))
                    copied = true
                },
                modifier = Modifier.size(32.dp),
            ) {
                Icon(
                    if (copied) Icons.Rounded.Check else Icons.Rounded.ContentCopy,
                    contentDescription = "复制代码",
                    modifier = Modifier.size(15.dp),
                    tint = if (copied) sb.good else sb.textMuted,
                )
            }
        }
        HorizontalDivider(thickness = 1.dp, color = sb.line)
        SelectionContainer {
            Text(
                text = text,
                modifier = Modifier
                    .horizontalScroll(rememberScrollState())
                    .padding(10.dp),
                fontFamily = FontFamily.Monospace,
                fontSize = 12.sp,
                lineHeight = 19.sp,
                color = sb.text,
            )
        }
    }
}
