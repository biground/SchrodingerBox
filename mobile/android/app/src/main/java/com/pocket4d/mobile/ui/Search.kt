@file:OptIn(androidx.compose.foundation.layout.ExperimentalLayoutApi::class)

package com.pocket4d.mobile.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.pocket4d.mobile.SearchUiState
import com.pocket4d.mobile.data.RemoteSharedWorkspaceInfo
import com.pocket4d.mobile.data.RemoteThreadIndexRow
import com.pocket4d.mobile.data.RemoteThreadSummary
import com.pocket4d.mobile.ui.theme.p4dColors

/**
 * Isolated full-scope search screen (`view = all`): searches top-level sessions,
 * delegated sub-sessions, and automation runs without mutating Home's main list.
 */
@Composable
internal fun SearchScreen(
    searchState: SearchUiState,
    recentMainRows: List<RemoteThreadIndexRow>,
    workspaces: List<RemoteSharedWorkspaceInfo>,
    availableHarnesses: List<String>,
    history: List<String>,
    onQueryChange: (String) -> Unit,
    onSelectHarness: (String?) -> Unit,
    onSelectWorkspace: (String?) -> Unit,
    onRememberSearch: (String) -> Unit,
    onClearHistory: () -> Unit,
    onLoadMore: () -> Unit,
    onOpenThread: (RemoteThreadSummary) -> Unit,
    onCancel: () -> Unit,
) {
    val p4d = p4dColors()
    val focus = LocalFocusManager.current
    val phrase = searchState.query.trim()
    val wsById = remember(workspaces) { workspaces.associateBy { it.sharedWorkspaceId } }
    val isIdle = phrase.isEmpty() && searchState.selectedHarness == null && searchState.selectedWorkspaceId == null

    Surface(Modifier.fillMaxSize(), color = p4d.bg) {
        Column(
            Modifier
                .statusBarsPadding()
                .imePadding(),
        ) {
            // Top search bar on p4d.panel
            Column(Modifier.fillMaxWidth().background(p4d.panel)) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(start = 14.dp, end = 14.dp, top = 10.dp, bottom = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    SearchInputBox(
                        value = searchState.query,
                        placeholder = "搜索主会话、子会话标题或工作区…",
                        modifier = Modifier.weight(1f),
                        onValueChange = onQueryChange,
                        onSearch = {
                            if (phrase.isNotEmpty()) onRememberSearch(phrase)
                            focus.clearFocus()
                        },
                    )
                    Box(
                        modifier = Modifier
                            .heightIn(min = 38.dp)
                            .clickable(role = Role.Button) {
                                focus.clearFocus()
                                onCancel()
                            },
                        contentAlignment = Alignment.Center,
                    ) {
                        Text("取消", fontSize = 14.5.sp, fontWeight = FontWeight.Medium, maxLines = 1, color = p4d.accentInk)
                    }
                }

                // Filter pills row
                if (availableHarnesses.isNotEmpty() || workspaces.isNotEmpty()) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .horizontalScroll(rememberScrollState())
                            .padding(start = 14.dp, end = 14.dp, bottom = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        availableHarnesses.forEach { harness ->
                            val chosen = searchState.selectedHarness.equals(harness, ignoreCase = true)
                            SearchFilterPill(
                                label = harnessDisplayName(harness),
                                chosen = chosen,
                                leading = { AgentLogo(harness, 14) },
                                onClick = { onSelectHarness(if (chosen) null else harness) },
                            )
                        }
                        workspaces.forEach { ws ->
                            val chosen = searchState.selectedWorkspaceId == ws.sharedWorkspaceId
                            SearchFilterPill(
                                label = ws.name,
                                chosen = chosen,
                                onClick = { onSelectWorkspace(if (chosen) null else ws.sharedWorkspaceId) },
                            )
                        }
                    }
                }
                Box(Modifier.fillMaxWidth().height(1.dp).background(p4d.line))
            }

            Box(Modifier.weight(1f).fillMaxWidth()) {
                when {
                    isIdle -> SearchIdleBody(
                        history = history,
                        frequent = recentMainRows.take(6),
                        wsById = wsById,
                        onPickHistory = { term ->
                            onRememberSearch(term)
                            onQueryChange(term)
                        },
                        onClearHistory = onClearHistory,
                        onOpenThread = { row ->
                            focus.clearFocus()
                            onOpenThread(row.summary)
                        },
                    )
                    searchState.isSearching && searchState.results.isEmpty() -> Box(
                        Modifier.fillMaxSize(),
                        contentAlignment = Alignment.Center,
                    ) {
                        DeliveryLoadingMark(22)
                    }
                    searchState.errorMessage != null -> SearchEmptyState(searchState.errorMessage)
                    searchState.results.isEmpty() && searchState.hasMore -> Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(top = 110.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(12.dp),
                    ) {
                        SearchMagnifier(40.dp, p4d.textGhost)
                        Text("当前已扫描分页暂无匹配会话", fontSize = 14.sp, color = p4d.textMuted)
                        if (searchState.isLoadingMore) {
                            DeliveryLoadingMark(18)
                        } else {
                            TextButton(onClick = onLoadMore) {
                                Text("继续向后扫描更多会话", fontSize = 13.sp, color = p4d.accentInk)
                            }
                        }
                    }
                    searchState.results.isEmpty() -> SearchEmptyState("没有匹配的会话或子会话")
                    else -> LazyColumn(
                        modifier = Modifier.fillMaxSize(),
                        contentPadding = PaddingValues(bottom = 24.dp),
                    ) {
                        items(searchState.results, key = { "search-${it.summary.hostId}-${it.summary.threadId}" }) { row ->
                            ConversationRow(
                                row = row,
                                workspaceName = wsById[row.summary.sharedWorkspaceId]?.name,
                                highlight = phrase,
                                showOriginBadge = true,
                                onClick = {
                                    if (phrase.isNotEmpty()) onRememberSearch(phrase)
                                    focus.clearFocus()
                                    onOpenThread(row.summary)
                                },
                            )
                        }
                        if (searchState.hasMore) {
                            item("search-load-more") {
                                Box(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .padding(vertical = 12.dp),
                                    contentAlignment = Alignment.Center,
                                ) {
                                    if (searchState.isLoadingMore) {
                                        DeliveryLoadingMark(18)
                                    } else {
                                        TextButton(onClick = onLoadMore) {
                                            Text("加载更多搜索结果", fontSize = 13.sp, color = p4d.accentInk)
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
private fun SearchInputBox(
    value: String,
    placeholder: String,
    modifier: Modifier = Modifier,
    onValueChange: (String) -> Unit,
    onSearch: () -> Unit,
) {
    val p4d = p4dColors()
    val shape = RoundedCornerShape(10.dp)
    val style = TextStyle(fontSize = 14.5.sp, color = p4d.text)

    BasicTextField(
        value = value,
        onValueChange = onValueChange,
        modifier = modifier,
        singleLine = true,
        textStyle = style,
        cursorBrush = SolidColor(p4d.brand),
        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
        keyboardActions = KeyboardActions(onSearch = { onSearch() }),
        decorationBox = { inner ->
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(38.dp)
                    .clip(shape)
                    .background(p4d.floating)
                    .border(1.dp, p4d.lineStrong, shape)
                    .padding(start = 12.dp, end = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Icon(
                    Icons.Rounded.Search,
                    contentDescription = null,
                    modifier = Modifier.size(17.dp),
                    tint = p4d.textFaint,
                )
                Box(Modifier.weight(1f), contentAlignment = Alignment.CenterStart) {
                    if (value.isEmpty()) {
                        Text(
                            text = placeholder,
                            fontSize = 14.sp,
                            color = p4d.textGhost,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    inner()
                }
                if (value.isNotEmpty()) {
                    IconButton(onClick = { onValueChange("") }, modifier = Modifier.size(30.dp)) {
                        Icon(
                            Icons.Rounded.Close,
                            contentDescription = "清除",
                            modifier = Modifier.size(15.dp),
                            tint = p4d.textFaint,
                        )
                    }
                }
            }
        },
    )
}

@Composable
private fun SearchFilterPill(
    label: String,
    chosen: Boolean,
    leading: (@Composable () -> Unit)? = null,
    onClick: () -> Unit,
) {
    val p4d = p4dColors()
    val shape = RoundedCornerShape(6.dp)
    Row(
        modifier = Modifier
            .height(29.dp)
            .clip(shape)
            .background(if (chosen) p4d.accentSoft else p4d.inset)
            .border(1.dp, if (chosen) p4d.brand else p4d.line, shape)
            .clickable(role = Role.Button, onClick = onClick)
            .padding(horizontal = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(5.dp),
    ) {
        leading?.invoke()
        Text(
            text = label,
            modifier = Modifier.widthIn(max = 140.dp),
            fontSize = 12.5.sp,
            fontWeight = if (chosen) FontWeight.SemiBold else FontWeight.Normal,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            color = if (chosen) p4d.accentInk else p4d.textMuted,
        )
        if (chosen) {
            Icon(
                Icons.Rounded.Close,
                contentDescription = "取消筛选",
                modifier = Modifier.size(13.dp),
                tint = p4d.accentInk,
            )
        }
    }
}

@Composable
private fun SearchIdleBody(
    history: List<String>,
    frequent: List<RemoteThreadIndexRow>,
    wsById: Map<String, RemoteSharedWorkspaceInfo>,
    onPickHistory: (String) -> Unit,
    onClearHistory: () -> Unit,
    onOpenThread: (RemoteThreadIndexRow) -> Unit,
) {
    val p4d = p4dColors()
    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 16.dp, vertical = 14.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        if (history.isNotEmpty()) {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text("搜索历史", modifier = Modifier.weight(1f), fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = p4d.textFaint)
                    IconButton(onClick = onClearHistory, modifier = Modifier.size(32.dp)) {
                        Icon(
                            Icons.Rounded.DeleteOutline,
                            contentDescription = "清空历史",
                            modifier = Modifier.size(17.dp),
                            tint = p4d.textFaint,
                        )
                    }
                }
                FlowRow(
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    history.forEach { term ->
                        val chipShape = RoundedCornerShape(6.dp)
                        Box(
                            modifier = Modifier
                                .height(30.dp)
                                .clip(chipShape)
                                .background(p4d.panel)
                                .border(1.dp, p4d.line, chipShape)
                                .clickable(role = Role.Button) { onPickHistory(term) }
                                .padding(horizontal = 10.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = term,
                                modifier = Modifier.widthIn(max = 240.dp),
                                fontSize = 13.sp,
                                color = p4d.text,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                }
            }
        }

        if (frequent.isNotEmpty()) {
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                Text("近期主会话", fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = p4d.textFaint)
                InsetCard {
                    frequent.forEachIndexed { idx, row ->
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clickable(role = Role.Button) { onOpenThread(row) }
                                .padding(horizontal = 12.dp, vertical = 10.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            TitleAvatar(row.summary, 36)
                            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                Text(
                                    text = row.summary.title,
                                    fontSize = 14.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = p4d.text,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                Text(
                                    text = listOfNotNull(
                                        wsById[row.summary.sharedWorkspaceId]?.name,
                                        row.summary.modelId,
                                    ).joinToString(" · "),
                                    fontSize = 11.5.sp,
                                    color = p4d.textFaint,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                            P4dEngineTag(harnessDisplayName(row.summary.harness))
                        }
                        if (idx < frequent.lastIndex) {
                            Box(Modifier.fillMaxWidth().height(1.dp).background(p4d.lineSubtle))
                        }
                    }
                }
            }
        } else {
            SearchEmptyState("输入关键词检索全部主会话与子会话")
        }
    }
}

@Composable
private fun SearchEmptyState(text: String) {
    val p4d = p4dColors()
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(top = 110.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        SearchMagnifier(40.dp, p4d.textGhost)
        Text(text, fontSize = 14.sp, color = p4d.textMuted)
    }
}

@Composable
private fun SearchMagnifier(size: Dp, color: Color) {
    Canvas(Modifier.size(size)) {
        val unit = this.size.minDimension / 24f
        val line = Stroke(width = 1.3f * unit, cap = StrokeCap.Round)
        drawCircle(color, radius = 8f * unit, center = Offset(11f * unit, 11f * unit), style = line)
        drawLine(color, Offset(21f * unit, 21f * unit), Offset(16.7f * unit, 16.7f * unit), strokeWidth = 1.3f * unit, cap = StrokeCap.Round)
    }
}
