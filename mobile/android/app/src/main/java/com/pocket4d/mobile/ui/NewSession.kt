@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package com.pocket4d.mobile.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.FolderOpen
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material.icons.rounded.Memory
import androidx.compose.material.icons.rounded.Psychology
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.Surface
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
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.pocket4d.mobile.data.RemoteCapabilities
import com.pocket4d.mobile.data.RemoteSharedWorkspaceInfo
import com.pocket4d.mobile.ui.theme.p4dColors

private val p4dThinkingLevels = listOf(
    "" to "默认",
    "off" to "关闭",
    "low" to "低",
    "medium" to "中",
    "high" to "高",
    "xhigh" to "极高",
    "max" to "Max",
    "ultra" to "Ultra",
)

@Composable
internal fun NewSessionSheet(
    workspaces: List<RemoteSharedWorkspaceInfo>,
    initialWorkspaceId: String?,
    capabilities: RemoteCapabilities?,
    isCreating: Boolean,
    errorMessage: String?,
    onDismiss: () -> Unit,
    onCreate: (workspaceId: String, harness: String, modelId: String?, thinkingLevel: String?, prompt: String) -> Unit,
) {
    val p4d = p4dColors()
    val availableHarnesses = remember(capabilities) {
        capabilities?.harnesses?.takeIf { it.isNotEmpty() } ?: listOf("Codex", "Pi", "Agy")
    }
    var selectedWorkspaceId by remember {
        mutableStateOf(
            initialWorkspaceId?.takeIf { id -> workspaces.any { it.sharedWorkspaceId == id } }
                ?: workspaces.firstOrNull()?.sharedWorkspaceId
                ?: ""
        )
    }
    LaunchedEffect(workspaces) {
        if (selectedWorkspaceId.isBlank() || workspaces.none { it.sharedWorkspaceId == selectedWorkspaceId }) {
            selectedWorkspaceId = initialWorkspaceId?.takeIf { id -> workspaces.any { it.sharedWorkspaceId == id } }
                ?: workspaces.firstOrNull()?.sharedWorkspaceId
                ?: ""
        }
    }
    var selectedHarness by remember {
        mutableStateOf(availableHarnesses.first())
    }
    LaunchedEffect(availableHarnesses) {
        if (availableHarnesses.none { it.equals(selectedHarness, ignoreCase = true) }) {
            selectedHarness = availableHarnesses.first()
        }
    }
    val modelsForHarness = remember(capabilities, selectedHarness) {
        capabilities?.modelsByHarness?.entries
            ?.firstOrNull { it.key.equals(selectedHarness, ignoreCase = true) }
            ?.value
            .orEmpty()
    }
    var selectedModel by remember {
        mutableStateOf(modelsForHarness.firstOrNull().orEmpty())
    }
    LaunchedEffect(selectedHarness, modelsForHarness) {
        if (selectedModel.isBlank() || selectedModel !in modelsForHarness) {
            selectedModel = modelsForHarness.firstOrNull().orEmpty()
        }
    }
    var selectedThinking by remember { mutableStateOf("") }
    var prompt by remember { mutableStateOf("") }
    var activePicker by remember { mutableStateOf<String?>(null) }

    val selectedWsName = workspaces.firstOrNull { it.sharedWorkspaceId == selectedWorkspaceId }?.name ?: "选择工作区"
    // P1-R1-16: Strictly require both create_thread AND send_message permissions
    val hasCreateAndSendPerm = capabilities?.canCreateAndSend == true
    val canCreate = hasCreateAndSendPerm && selectedWorkspaceId.isNotBlank() && prompt.isNotBlank() && !isCreating

    P4dSheet(
        dismiss = onDismiss,
        containerColor = p4d.floating,
        canDismiss = !isCreating,
    ) {
        SheetHeader(
            title = "新建主会话",
            subtitle = "创建顶层交互会话，后续派生子会话将自动收拢至会话内面板",
            dismiss = onDismiss,
            enabled = !isCreating,
        )

        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .imePadding()
                .padding(horizontal = 16.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            if (isCreating) {
                LinearProgressIndicator(
                    modifier = Modifier.fillMaxWidth().height(3.dp),
                    color = p4d.brand,
                    trackColor = p4d.inset,
                )
            }

            // P2-R1-14: Restrained direct header prompt instead of decorative slogan
            Text(
                text = if (hasCreateAndSendPerm) {
                    "选择工作区与执行引擎，输入首条指令即可启动新主会话"
                } else {
                    "当前主机未同时授予新建会话与发送消息权限，无法发起新会话"
                },
                fontSize = 12.5.sp,
                lineHeight = 18.sp,
                color = if (hasCreateAndSendPerm) p4d.textMuted else p4d.bad,
                modifier = Modifier.padding(vertical = 2.dp),
            )

            errorMessage?.let { err ->
                Text(text = err, fontSize = 12.5.sp, color = p4d.bad)
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                SelectorPill(
                    label = selectedWsName,
                    modifier = Modifier.weight(1.15f),
                    enabled = !isCreating && workspaces.isNotEmpty(),
                    leading = {
                        Icon(
                            Icons.Rounded.FolderOpen,
                            contentDescription = null,
                            modifier = Modifier.size(15.dp),
                            tint = p4d.textMuted,
                        )
                    },
                    onClick = { activePicker = "workspace" },
                )
                SelectorPill(
                    label = harnessDisplayName(selectedHarness),
                    modifier = Modifier.weight(1f),
                    enabled = !isCreating,
                    leading = { AgentLogo(selectedHarness, 16) },
                    onClick = { activePicker = "harness" },
                )
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                SelectorPill(
                    label = selectedModel.ifBlank { "默认模型" },
                    modifier = Modifier.weight(1.25f),
                    enabled = !isCreating && modelsForHarness.isNotEmpty(),
                    leading = {
                        Icon(
                            Icons.Rounded.Memory,
                            contentDescription = null,
                            modifier = Modifier.size(15.dp),
                            tint = p4d.textMuted,
                        )
                    },
                    onClick = { activePicker = "model" },
                )
                val thinkingLabel = p4dThinkingLevels.firstOrNull { it.first == selectedThinking }?.second ?: "默认"
                SelectorPill(
                    label = "思考: $thinkingLabel",
                    modifier = Modifier.weight(0.9f),
                    enabled = !isCreating,
                    leading = {
                        Icon(
                            Icons.Rounded.Psychology,
                            contentDescription = null,
                            modifier = Modifier.size(15.dp),
                            tint = p4d.textMuted,
                        )
                    },
                    onClick = { activePicker = "thinking" },
                )
            }

            Surface(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(16.dp),
                color = p4d.panel,
                border = BorderStroke(1.dp, p4d.lineStrong),
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 48.dp)
                        .padding(start = 14.dp, end = 6.dp, top = 5.dp, bottom = 5.dp),
                    verticalAlignment = Alignment.Bottom,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    BasicTextField(
                        value = prompt,
                        onValueChange = { prompt = it },
                        enabled = !isCreating,
                        modifier = Modifier
                            .weight(1f)
                            .padding(vertical = 8.dp),
                        textStyle = TextStyle(fontSize = 14.5.sp, lineHeight = 21.sp, color = p4d.text),
                        maxLines = 5,
                        cursorBrush = SolidColor(p4d.brand),
                        decorationBox = { inner ->
                            Box {
                                if (prompt.isEmpty()) {
                                    Text(
                                        text = "描述你的任务，发起新主会话…",
                                        fontSize = 14.5.sp,
                                        color = p4d.textGhost,
                                    )
                                }
                                inner()
                            }
                        },
                    )
                    Box(
                        modifier = Modifier
                            .size(36.dp)
                            .clip(CircleShape)
                            .background(if (canCreate) p4d.brand else p4d.raised)
                            .clickable(enabled = canCreate) {
                                onCreate(
                                    selectedWorkspaceId,
                                    selectedHarness,
                                    selectedModel.takeIf { it.isNotBlank() },
                                    selectedThinking.takeIf { it.isNotBlank() },
                                    prompt.trim(),
                                )
                            },
                        contentAlignment = Alignment.Center,
                    ) {
                        if (isCreating) {
                            DeliveryLoadingMark(16, p4d.brandFg)
                        } else {
                            Icon(
                                Icons.Rounded.ArrowUpward,
                                contentDescription = "发送",
                                modifier = Modifier.size(18.dp),
                                tint = if (canCreate) p4d.brandFg else p4d.textFaint,
                            )
                        }
                    }
                }
            }

            Spacer(Modifier.height(10.dp))
        }
    }

    activePicker?.let { kind ->
        P4dSheet(dismiss = { activePicker = null }, containerColor = p4d.floating) {
            SheetHeader(
                title = when (kind) {
                    "workspace" -> "选择工作区"
                    "harness" -> "选择引擎"
                    "model" -> "选择模型"
                    else -> "思考档位"
                },
                dismiss = { activePicker = null },
            )
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = 16.dp, vertical = 10.dp),
            ) {
                InsetCard {
                    when (kind) {
                        "workspace" -> workspaces.forEachIndexed { idx, ws ->
                            OptionLine(
                                title = ws.name,
                                trailing = if (ws.sharedWorkspaceId == selectedWorkspaceId) {
                                    { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = p4d.brand) }
                                } else null,
                                action = {
                                    selectedWorkspaceId = ws.sharedWorkspaceId
                                    activePicker = null
                                },
                            )
                            if (idx < workspaces.lastIndex) HorizontalDivider(Modifier.padding(start = 14.dp), thickness = 1.dp, color = p4d.lineSubtle)
                        }
                        "harness" -> availableHarnesses.forEachIndexed { idx, h ->
                            OptionLine(
                                title = harnessDisplayName(h),
                                leading = { AgentLogo(h, 19) },
                                trailing = if (h.equals(selectedHarness, ignoreCase = true)) {
                                    { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = p4d.brand) }
                                } else null,
                                action = {
                                    selectedHarness = h
                                    activePicker = null
                                },
                            )
                            if (idx < availableHarnesses.lastIndex) HorizontalDivider(Modifier.padding(start = 14.dp), thickness = 1.dp, color = p4d.lineSubtle)
                        }
                        "model" -> modelsForHarness.forEachIndexed { idx, m ->
                            OptionLine(
                                title = m,
                                trailing = if (m == selectedModel) {
                                    { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = p4d.brand) }
                                } else null,
                                action = {
                                    selectedModel = m
                                    activePicker = null
                                },
                            )
                            if (idx < modelsForHarness.lastIndex) HorizontalDivider(Modifier.padding(start = 14.dp), thickness = 1.dp, color = p4d.lineSubtle)
                        }
                        "thinking" -> p4dThinkingLevels.forEachIndexed { idx, (value, label) ->
                            OptionLine(
                                title = label,
                                trailing = if (value == selectedThinking) {
                                    { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = p4d.brand) }
                                } else null,
                                action = {
                                    selectedThinking = value
                                    activePicker = null
                                },
                            )
                            if (idx < p4dThinkingLevels.lastIndex) HorizontalDivider(Modifier.padding(start = 14.dp), thickness = 1.dp, color = p4d.lineSubtle)
                        }
                    }
                }
                Spacer(Modifier.height(16.dp))
            }
        }
    }
}

@Composable
private fun SelectorPill(
    label: String,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    leading: @Composable () -> Unit,
    onClick: () -> Unit,
) {
    val p4d = p4dColors()
    Surface(
        onClick = onClick,
        enabled = enabled,
        shape = RoundedCornerShape(8.dp),
        color = p4d.panel,
        border = BorderStroke(1.dp, p4d.line),
        modifier = modifier,
    ) {
        Row(
            modifier = Modifier
                .height(36.dp)
                .padding(horizontal = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            leading()
            Text(
                text = label,
                modifier = Modifier.weight(1f),
                fontSize = 12.5.sp,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                color = p4d.text,
            )
            Icon(
                Icons.Rounded.KeyboardArrowDown,
                contentDescription = null,
                modifier = Modifier.size(15.dp),
                tint = p4d.textFaint,
            )
        }
    }
}
