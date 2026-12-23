@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package com.schrodingerbox.mobile.ui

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
import androidx.compose.material3.MaterialTheme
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
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.schrodingerbox.mobile.data.RemoteCapabilities
import com.schrodingerbox.mobile.data.RemoteSharedWorkspaceInfo
import com.schrodingerbox.mobile.ui.theme.SbStyle
import com.schrodingerbox.mobile.ui.theme.chatInk
import com.schrodingerbox.mobile.ui.theme.composerSheetCanvas

private val sbThinkingLevels = listOf(
    "" to "默认",
    "off" to "关闭",
    "low" to "低",
    "medium" to "中",
    "high" to "高",
    "xhigh" to "极高",
    "max" to "Max",
    "ultra" to "Ultra",
)

/**
 * 1:1 parity with dudu NewSession.kt adapted as a clean sheet for SchrodingerBox:
 * Minimal "探索未至之境" hero + workspace/harness/model/thinking pill selectors
 * + 28dp floating island composer to launch a new thread directly.
 */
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
    val canCreate = selectedWorkspaceId.isNotBlank() && prompt.isNotBlank() && !isCreating

    SbSheet(
        dismiss = onDismiss,
        containerColor = MaterialTheme.colorScheme.background,
        canDismiss = !isCreating,
    ) {
        SheetHeader(title = "新建会话", dismiss = onDismiss, enabled = !isCreating)

        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .imePadding()
                .padding(horizontal = 20.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            if (isCreating) {
                LinearProgressIndicator(Modifier.fillMaxWidth(), color = SbStyle.BrandBlue)
            }

            // Hero minimal tagline (matching dudu NewSession)
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(vertical = 22.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = "探索未至之境",
                    fontSize = 24.sp,
                    fontWeight = FontWeight.Medium,
                    color = chatInk(),
                )
            }

            errorMessage?.let { err ->
                Text(
                    text = err,
                    fontSize = 13.sp,
                    color = MaterialTheme.colorScheme.error,
                )
            }

            // Row 1: Workspace + Harness pills (1:1 dudu NewSession layout)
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
                            modifier = Modifier.size(16.dp),
                            tint = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    },
                    onClick = { activePicker = "workspace" },
                )
                SelectorPill(
                    label = harnessDisplayName(selectedHarness),
                    modifier = Modifier.weight(1f),
                    enabled = !isCreating,
                    leading = { AgentLogo(selectedHarness, 17) },
                    onClick = { activePicker = "harness" },
                )
            }

            // Row 2: Model + Thinking pills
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
                            modifier = Modifier.size(16.dp),
                            tint = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    },
                    onClick = { activePicker = "model" },
                )
                val thinkingLabel = sbThinkingLevels.firstOrNull { it.first == selectedThinking }?.second ?: "默认"
                SelectorPill(
                    label = "思考: $thinkingLabel",
                    modifier = Modifier.weight(0.9f),
                    enabled = !isCreating,
                    leading = {
                        Icon(
                            Icons.Rounded.Psychology,
                            contentDescription = null,
                            modifier = Modifier.size(16.dp),
                            tint = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    },
                    onClick = { activePicker = "thinking" },
                )
            }

            // 28dp floating island prompt input (1:1 dudu NewSession composer)
            Surface(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(28.dp),
                color = MaterialTheme.colorScheme.surface,
                border = BorderStroke(0.75.dp, MaterialTheme.colorScheme.outlineVariant),
                shadowElevation = 2.dp,
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 52.dp)
                        .padding(start = 18.dp, end = 6.dp, top = 6.dp, bottom = 6.dp),
                    verticalAlignment = Alignment.Bottom,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    BasicTextField(
                        value = prompt,
                        onValueChange = { prompt = it },
                        enabled = !isCreating,
                        modifier = Modifier
                            .weight(1f)
                            .padding(vertical = 10.dp),
                        textStyle = MaterialTheme.typography.bodyLarge.copy(
                            color = MaterialTheme.colorScheme.onSurface,
                            lineHeight = 22.sp,
                        ),
                        maxLines = 5,
                        cursorBrush = SolidColor(SbStyle.BrandBlue),
                        decorationBox = { inner ->
                            Box {
                                if (prompt.isEmpty()) {
                                    Text(
                                        text = "描述你的任务，开始新会话…",
                                        fontSize = 15.sp,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                                inner()
                            }
                        },
                    )
                    Box(
                        modifier = Modifier
                            .size(40.dp)
                            .clip(CircleShape)
                            .background(
                                if (canCreate) MaterialTheme.colorScheme.primary
                                else MaterialTheme.colorScheme.surfaceContainerHigh,
                            )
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
                            DeliveryLoadingMark(18, MaterialTheme.colorScheme.onPrimary)
                        } else {
                            Icon(
                                Icons.Rounded.ArrowUpward,
                                contentDescription = "发送",
                                modifier = Modifier.size(20.dp),
                                tint = if (canCreate) MaterialTheme.colorScheme.onPrimary
                                else MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    }
                }
            }

            Spacer(Modifier.height(14.dp))
        }
    }

    // Sub-picker sheet
    activePicker?.let { kind ->
        SbSheet(dismiss = { activePicker = null }, containerColor = composerSheetCanvas()) {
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
                    .padding(horizontal = 20.dp, vertical = 8.dp),
            ) {
                InsetCard {
                    when (kind) {
                        "workspace" -> workspaces.forEachIndexed { idx, ws ->
                            OptionLine(
                                title = ws.name,
                                trailing = if (ws.sharedWorkspaceId == selectedWorkspaceId) {
                                    { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = SbStyle.BrandBlue) }
                                } else null,
                                action = {
                                    selectedWorkspaceId = ws.sharedWorkspaceId
                                    activePicker = null
                                },
                            )
                            if (idx < workspaces.lastIndex) HorizontalDivider(Modifier.padding(start = 16.dp), thickness = 0.5.dp)
                        }
                        "harness" -> availableHarnesses.forEachIndexed { idx, h ->
                            OptionLine(
                                title = harnessDisplayName(h),
                                leading = { AgentLogo(h, 21) },
                                trailing = if (h.equals(selectedHarness, ignoreCase = true)) {
                                    { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = SbStyle.BrandBlue) }
                                } else null,
                                action = {
                                    selectedHarness = h
                                    activePicker = null
                                },
                            )
                            if (idx < availableHarnesses.lastIndex) HorizontalDivider(Modifier.padding(start = 16.dp), thickness = 0.5.dp)
                        }
                        "model" -> modelsForHarness.forEachIndexed { idx, m ->
                            OptionLine(
                                title = m,
                                trailing = if (m == selectedModel) {
                                    { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = SbStyle.BrandBlue) }
                                } else null,
                                action = {
                                    selectedModel = m
                                    activePicker = null
                                },
                            )
                            if (idx < modelsForHarness.lastIndex) HorizontalDivider(Modifier.padding(start = 16.dp), thickness = 0.5.dp)
                        }
                        "thinking" -> sbThinkingLevels.forEachIndexed { idx, (value, label) ->
                            OptionLine(
                                title = label,
                                trailing = if (value == selectedThinking) {
                                    { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = SbStyle.BrandBlue) }
                                } else null,
                                action = {
                                    selectedThinking = value
                                    activePicker = null
                                },
                            )
                            if (idx < sbThinkingLevels.lastIndex) HorizontalDivider(Modifier.padding(start = 16.dp), thickness = 0.5.dp)
                        }
                    }
                }
                Spacer(Modifier.height(20.dp))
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
    Surface(
        onClick = onClick,
        enabled = enabled,
        shape = RoundedCornerShape(50),
        color = MaterialTheme.colorScheme.background,
        border = BorderStroke(0.5.dp, MaterialTheme.colorScheme.outlineVariant),
        modifier = modifier,
    ) {
        Row(
            modifier = Modifier
                .height(38.dp)
                .padding(horizontal = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            leading()
            Text(
                text = label,
                modifier = Modifier.weight(1f),
                fontSize = 13.sp,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Icon(
                Icons.Rounded.KeyboardArrowDown,
                contentDescription = null,
                modifier = Modifier.size(15.dp),
                tint = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}
