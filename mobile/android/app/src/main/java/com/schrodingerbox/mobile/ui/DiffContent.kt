package com.schrodingerbox.mobile.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.schrodingerbox.mobile.data.UnifiedDiffFile
import com.schrodingerbox.mobile.ui.theme.sbColors

private data class RenderedDiffRow(
    val isHeader: Boolean,
    val oldLine: Int?,
    val newLine: Int?,
    val prefix: String,
    val text: String,
)

@Composable
internal fun UnifiedDiffViewer(
    file: UnifiedDiffFile,
    modifier: Modifier = Modifier,
) {
    val rows = remember(file) {
        file.hunks.flatMap { hunk ->
            val header = listOf(RenderedDiffRow(true, null, null, "", hunk.header))
            val body = hunk.lines.map { line ->
                // P1-R1-20: Support Rust `Added`/`Removed` alongside legacy aliases
                val prefix = when {
                    line.kind.equals("Added", ignoreCase = true) ||
                        line.kind.equals("Add", ignoreCase = true) ||
                        line.kind == "+" -> "+"
                    line.kind.equals("Removed", ignoreCase = true) ||
                        line.kind.equals("Remove", ignoreCase = true) ||
                        line.kind.equals("Delete", ignoreCase = true) ||
                        line.kind == "-" -> "-"
                    else -> " "
                }
                RenderedDiffRow(
                    isHeader = false,
                    oldLine = line.oldLine,
                    newLine = line.newLine,
                    prefix = prefix,
                    text = line.content.replace("\t", "    "),
                )
            }
            header + body
        }
    }
    DiffRowsLazyList(rows = rows, modifier = modifier)
}

@Composable
internal fun RawDiffViewer(
    diffText: String,
    modifier: Modifier = Modifier,
) {
    val rows = remember(diffText) {
        val result = mutableListOf<RenderedDiffRow>()
        var oldNum = 0
        var newNum = 0
        val hunkRegex = Regex("^@@\\s*-(\\d+)(?:,\\d+)?\\s+\\+(\\d+)(?:,\\d+)?\\s*@@.*")
        for (rawLine in diffText.lines()) {
            val clean = rawLine.replace("\t", "    ")
            val match = hunkRegex.matchEntire(clean)
            when {
                match != null -> {
                    oldNum = match.groupValues[1].toIntOrNull() ?: 1
                    newNum = match.groupValues[2].toIntOrNull() ?: 1
                    result.add(RenderedDiffRow(true, null, null, "", clean))
                }
                clean.startsWith("+++") || clean.startsWith("---") || clean.startsWith("diff ") -> {
                    result.add(RenderedDiffRow(true, null, null, "", clean))
                }
                clean.startsWith("+") -> {
                    result.add(RenderedDiffRow(false, null, newNum++, "+", clean.drop(1)))
                }
                clean.startsWith("-") -> {
                    result.add(RenderedDiffRow(false, oldNum++, null, "-", clean.drop(1)))
                }
                else -> {
                    val o = if (oldNum > 0) oldNum++ else null
                    val n = if (newNum > 0) newNum++ else null
                    result.add(RenderedDiffRow(false, o, n, " ", clean.removePrefix(" ")))
                }
            }
        }
        result
    }
    DiffRowsLazyList(rows = rows, modifier = modifier)
}

@Composable
private fun DiffRowsLazyList(
    rows: List<RenderedDiffRow>,
    modifier: Modifier = Modifier,
) {
    val sb = sbColors()
    val style = TextStyle(fontFamily = FontFamily.Monospace, fontSize = 12.sp, lineHeight = 18.sp, fontFeatureSettings = "tnum")
    val measurer = rememberTextMeasurer()
    val density = LocalDensity.current
    val largest = remember(rows) { rows.maxOfOrNull { maxOf(it.oldLine ?: 0, it.newLine ?: 0) } ?: 0 }
    val numberWidth = with(density) {
        maxOf(24.dp, measurer.measure(largest.toString(), style).size.width.toDp() + 6.dp)
    }

    LazyColumn(
        modifier = modifier
            .fillMaxSize()
            .background(sb.inset),
        contentPadding = PaddingValues(12.dp),
    ) {
        if (rows.isEmpty()) {
            item {
                Text(
                    text = "暂无差异内容",
                    modifier = Modifier.padding(16.dp),
                    fontSize = 13.5.sp,
                    color = sb.textMuted,
                )
            }
        }
        items(rows) { row ->
            SelectionContainer {
                if (row.isHeader) {
                    Text(
                        text = row.text,
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 28.dp)
                            .padding(vertical = 6.dp),
                        style = style,
                        color = sb.textFaint,
                    )
                } else {
                    val bg = when (row.prefix) {
                        "+" -> sb.diffAddBg
                        "-" -> sb.diffDelBg
                        else -> Color.Transparent
                    }
                    val textColor = when (row.prefix) {
                        "-" -> sb.diffDelText
                        "+" -> sb.diffAddText
                        else -> sb.text
                    }
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .background(bg)
                            .padding(vertical = 2.dp, horizontal = 4.dp),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Text(
                            text = row.oldLine?.toString().orEmpty(),
                            modifier = Modifier.width(numberWidth),
                            style = style,
                            textAlign = TextAlign.End,
                            color = sb.textGhost,
                        )
                        Text(
                            text = row.newLine?.toString().orEmpty(),
                            modifier = Modifier.width(numberWidth),
                            style = style,
                            textAlign = TextAlign.End,
                            color = sb.textGhost,
                        )
                        Text(
                            text = "${row.prefix}${row.text}",
                            modifier = Modifier
                                .weight(1f)
                                .horizontalScroll(rememberScrollState()),
                            style = style,
                            color = textColor,
                            softWrap = false,
                        )
                    }
                }
            }
        }
    }
}

@Composable
internal fun FileChangeCounts(added: Int, deleted: Int) {
    val sb = sbColors()
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(
            text = "+$added",
            fontSize = 11.5.sp,
            lineHeight = 16.sp,
            fontFamily = FontFamily.Monospace,
            color = sb.diffAddText,
            style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
        )
        Text(
            text = "−$deleted",
            fontSize = 11.5.sp,
            lineHeight = 16.sp,
            fontFamily = FontFamily.Monospace,
            color = sb.diffDelText,
            style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
        )
    }
}
