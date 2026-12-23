@file:OptIn(androidx.compose.foundation.layout.ExperimentalLayoutApi::class)

package com.schrodingerbox.mobile.ui

import androidx.compose.foundation.Canvas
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
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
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
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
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
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.schrodingerbox.mobile.data.RemoteSharedWorkspaceInfo
import com.schrodingerbox.mobile.data.RemoteThreadSummary
import com.schrodingerbox.mobile.ui.theme.SbStyle

/**
 * 1:1 parity with dudu Search.kt:
 * Capsule search field + blue Cancel, horizontal filter pills (harness / workspace),
 * idle state with search history chips & "常用" card on #F3F4F6 canvas,
 * and highlighted ConversationRow results.
 */
@Composable
internal fun SearchScreen(
    query: String,
    threads: List<RemoteThreadSummary>,
    workspaces: List<RemoteSharedWorkspaceInfo>,
    history: List<String>,
    onQueryChange: (String) -> Unit,
    onRememberSearch: (String) -> Unit,
    onClearHistory: () -> Unit,
    onOpenThread: (RemoteThreadSummary) -> Unit,
    onCancel: () -> Unit,
) {
    val focus = LocalFocusManager.current
    var selectedHarness by remember { mutableStateOf<String?>(null) }
    var selectedWorkspaceId by remember { mutableStateOf<String?>(null) }
    val phrase = query.trim()

    val harnesses = remember(threads) { threads.map { it.harness }.distinct() }
    val wsById = remember(workspaces) { workspaces.associateBy { it.sharedWorkspaceId } }

    val filtered = remember(threads, phrase, selectedHarness, selectedWorkspaceId) {
        threads.filter { t ->
            val matchHarness = selectedHarness == null || t.harness.equals(selectedHarness, ignoreCase = true)
            val matchWs = selectedWorkspaceId == null || t.sharedWorkspaceId == selectedWorkspaceId
            val matchQuery = phrase.isEmpty() ||
                t.title.contains(phrase, ignoreCase = true) ||
                t.harness.contains(phrase, ignoreCase = true) ||
                (t.modelId?.contains(phrase, ignoreCase = true) == true) ||
                (wsById[t.sharedWorkspaceId]?.name?.contains(phrase, ignoreCase = true) == true)
            matchHarness && matchWs && matchQuery
        }
    }

    val isIdle = phrase.isEmpty() && selectedHarness == null && selectedWorkspaceId == null

    Surface(Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.surface) {
        Column(
            Modifier
                .statusBarsPadding()
                .imePadding(),
        ) {
            // Top search bar
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 16.dp, end = 16.dp, top = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                CapsuleSearchField(
                    value = query,
                    placeholder = "搜索会话、引擎或工作区",
                    modifier = Modifier.weight(1f),
                    onValueChange = onQueryChange,
                    onSearch = {
                        if (phrase.isNotEmpty()) onRememberSearch(phrase)
                        focus.clearFocus()
                    },
                )
                Box(
                    modifier = Modifier
                        .heightIn(min = 44.dp)
                        .clickable(role = Role.Button) {
                            focus.clearFocus()
                            onQueryChange("")
                            selectedHarness = null
                            selectedWorkspaceId = null
                            onCancel()
                        },
                    contentAlignment = Alignment.Center,
                ) {
                    Text("取消", fontSize = 16.sp, maxLines = 1, color = SbStyle.BrandBlue)
                }
            }

            Spacer(Modifier.height(14.dp))

            // Filter pills row
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState())
                    .padding(horizontal = 16.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                harnesses.forEach { harness ->
                    val chosen = selectedHarness == harness
                    SearchFilterPill(
                        label = harnessDisplayName(harness),
                        chosen = chosen,
                        leading = { AgentLogo(harness, 15) },
                        onClick = { selectedHarness = if (chosen) null else harness },
                    )
                }
                workspaces.forEach { ws ->
                    val chosen = selectedWorkspaceId == ws.sharedWorkspaceId
                    SearchFilterPill(
                        label = ws.name,
                        chosen = chosen,
                        onClick = { selectedWorkspaceId = if (chosen) null else ws.sharedWorkspaceId },
                    )
                }
            }

            Spacer(Modifier.height(8.dp))

            Box(Modifier.weight(1f).fillMaxWidth()) {
                if (isIdle) {
                    SearchIdleBody(
                        history = history,
                        frequent = threads.take(6),
                        onPickHistory = { term ->
                            onRememberSearch(term)
                            onQueryChange(term)
                        },
                        onClearHistory = onClearHistory,
                        onOpenThread = { row ->
                            focus.clearFocus()
                            onOpenThread(row)
                        },
                    )
                } else if (filtered.isEmpty()) {
                    SearchEmptyState("没有匹配的会话")
                } else {
                    LazyColumn(
                        modifier = Modifier.fillMaxSize(),
                        contentPadding = PaddingValues(bottom = 24.dp),
                    ) {
                        items(filtered, key = { "search-${it.threadId}" }) { thread ->
                            ConversationRow(
                                thread = thread,
                                workspaceName = wsById[thread.sharedWorkspaceId]?.name,
                                highlight = phrase,
                                onClick = {
                                    if (phrase.isNotEmpty()) onRememberSearch(phrase)
                                    focus.clearFocus()
                                    onOpenThread(thread)
                                },
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun CapsuleSearchField(
    value: String,
    placeholder: String,
    modifier: Modifier = Modifier,
    onValueChange: (String) -> Unit,
    onSearch: () -> Unit,
) {
    val style = MaterialTheme.typography.bodyLarge.copy(
        fontSize = 16.sp,
        color = MaterialTheme.colorScheme.onSurface,
    )
    BasicTextField(
        value = value,
        onValueChange = onValueChange,
        modifier = modifier,
        singleLine = true,
        textStyle = style,
        cursorBrush = SolidColor(SbStyle.BrandBlue),
        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
        keyboardActions = KeyboardActions(onSearch = { onSearch() }),
        decorationBox = { inner ->
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(42.dp)
                    .clip(CircleShape)
                    .background(MaterialTheme.colorScheme.surfaceContainer)
                    .padding(start = 14.dp, end = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Icon(
                    Icons.Rounded.Search,
                    contentDescription = null,
                    modifier = Modifier.size(18.dp),
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Box(Modifier.weight(1f), contentAlignment = Alignment.CenterStart) {
                    if (value.isEmpty()) {
                        Text(
                            text = placeholder,
                            fontSize = 15.sp,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    inner()
                }
                if (value.isNotEmpty()) {
                    IconButton(onClick = { onValueChange("") }, modifier = Modifier.size(32.dp)) {
                        Icon(
                            Icons.Rounded.Close,
                            contentDescription = "清除",
                            modifier = Modifier.size(16.dp),
                            tint = MaterialTheme.colorScheme.onSurfaceVariant,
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
    Row(
        modifier = Modifier
            .height(34.dp)
            .clip(CircleShape)
            .background(
                if (chosen) SbStyle.BrandBlue.copy(alpha = 0.12f)
                else MaterialTheme.colorScheme.surfaceContainer,
            )
            .clickable(role = Role.Button, onClick = onClick)
            .padding(horizontal = 13.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        leading?.invoke()
        Text(
            text = label,
            modifier = Modifier.widthIn(max = 150.dp),
            fontSize = 14.sp,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            color = if (chosen) SbStyle.BrandBlue else MaterialTheme.colorScheme.onSurface,
        )
        if (chosen) {
            Icon(
                Icons.Rounded.Close,
                contentDescription = "取消筛选",
                modifier = Modifier.size(14.dp),
                tint = SbStyle.BrandBlue,
            )
        }
    }
}

@Composable
private fun SearchIdleBody(
    history: List<String>,
    frequent: List<RemoteThreadSummary>,
    onPickHistory: (String) -> Unit,
    onClearHistory: () -> Unit,
    onOpenThread: (RemoteThreadSummary) -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    val dark = isSystemInDarkTheme()
    val card = if (dark) colors.surfaceContainerHigh else Color.White

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(if (dark) colors.surfaceContainerLow else SbStyle.SearchBodyLight)
            .verticalScroll(rememberScrollState())
            .padding(top = 14.dp, bottom = 24.dp),
        verticalArrangement = Arrangement.spacedBy(20.dp),
    ) {
        if (history.isNotEmpty()) {
            Column(Modifier.padding(horizontal = 16.dp)) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 30.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text("搜索历史", modifier = Modifier.weight(1f), fontSize = 17.sp, fontWeight = FontWeight.SemiBold)
                    IconButton(onClick = onClearHistory, modifier = Modifier.size(38.dp)) {
                        Icon(
                            Icons.Rounded.DeleteOutline,
                            contentDescription = "清空历史",
                            modifier = Modifier.size(20.dp),
                            tint = colors.onSurfaceVariant,
                        )
                    }
                }
                Spacer(Modifier.height(4.dp))
                FlowRow(
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    history.forEach { term ->
                        Box(
                            modifier = Modifier
                                .height(32.dp)
                                .clip(CircleShape)
                                .background(card)
                                .clickable(role = Role.Button) { onPickHistory(term) }
                                .padding(horizontal = 13.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = term,
                                modifier = Modifier.widthIn(max = 260.dp),
                                fontSize = 14.sp,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                }
            }
        }

        if (frequent.isNotEmpty()) {
            Column(
                modifier = Modifier
                    .padding(horizontal = 8.dp)
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(12.dp))
                    .background(card)
                    .padding(start = 16.dp, end = 16.dp, top = 14.dp, bottom = 8.dp),
            ) {
                Text("常用", modifier = Modifier.height(28.dp), fontSize = 17.sp, fontWeight = FontWeight.Medium)
                Spacer(Modifier.height(4.dp))
                frequent.forEach { thread ->
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(62.dp)
                            .clickable(role = Role.Button) { onOpenThread(thread) },
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(12.dp),
                    ) {
                        TitleAvatar(thread, 44)
                        Text(
                            text = thread.title,
                            modifier = Modifier.weight(1f),
                            fontSize = 16.sp,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        AgentLogo(thread.harness, 16)
                    }
                }
            }
        } else {
            SearchEmptyState("输入关键词或使用筛选查找会话")
        }
    }
}

@Composable
private fun SearchEmptyState(text: String) {
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(top = 120.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        SearchMagnifier(44.dp, if (isSystemInDarkTheme()) muted.copy(alpha = 0.5f) else Color(0xFFC9CBD0))
        Text(text, fontSize = 15.sp, color = muted)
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
