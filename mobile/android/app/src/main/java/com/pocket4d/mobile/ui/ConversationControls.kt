@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package com.pocket4d.mobile.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.Difference
import androidx.compose.material.icons.rounded.FolderOpen
import androidx.compose.material.icons.rounded.Memory
import androidx.compose.material.icons.rounded.Psychology
import androidx.compose.material.icons.rounded.StopCircle
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.pocket4d.mobile.ui.theme.p4dColors

private val controlThinkingChoices = listOf(
    "off" to "关闭",
    "low" to "低",
    "medium" to "中",
    "high" to "高",
    "xhigh" to "极高",
    "max" to "Max",
    "ultra" to "Ultra",
)

@Composable
internal fun ConversationControlsSheet(
    currentModel: String?,
    currentThinking: String?,
    availableModels: List<String>,
    isRunning: Boolean,
    canChangeConfig: Boolean = true,
    canStop: Boolean = true,
    canReadFiles: Boolean,
    canReadDiff: Boolean = canReadFiles,
    onUpdateConfig: (modelId: String?, thinkingLevel: String?) -> Unit,
    onStop: () -> Unit,
    onOpenChanges: () -> Unit,
    onOpenFiles: () -> Unit,
    onDismiss: () -> Unit,
) {
    val p4d = p4dColors()
    var page by remember { mutableStateOf("root") }
    val thinkingDisplay = controlThinkingChoices
        .firstOrNull { it.first.equals(currentThinking, ignoreCase = true) }
        ?.second ?: currentThinking?.takeIf { it.isNotBlank() } ?: "默认"

    P4dSheet(dismiss = onDismiss, containerColor = p4d.floating) {
        BackHandler(page != "root") { page = "root" }
        when (page) {
            "models" -> {
                ControlSheetHeader(title = "选择模型", back = { page = "root" })
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .verticalScroll(rememberScrollState())
                        .padding(horizontal = 16.dp, vertical = 8.dp),
                ) {
                    InsetCard {
                        availableModels.forEachIndexed { idx, modelId ->
                            OptionLine(
                                title = modelId,
                                trailing = if (modelId == currentModel) {
                                    { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = p4d.brand) }
                                } else null,
                                action = {
                                    onUpdateConfig(modelId, currentThinking)
                                    onDismiss()
                                },
                            )
                            if (idx < availableModels.lastIndex) {
                                HorizontalDivider(Modifier.padding(start = 14.dp), thickness = 1.dp, color = p4d.lineSubtle)
                            }
                        }
                    }
                    Spacer(Modifier.height(16.dp))
                }
            }

            "thinking" -> {
                ControlSheetHeader(title = "思考档位", back = { page = "root" })
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .verticalScroll(rememberScrollState())
                        .padding(horizontal = 16.dp, vertical = 8.dp),
                ) {
                    InsetCard {
                        controlThinkingChoices.forEachIndexed { idx, (id, label) ->
                            OptionLine(
                                title = label,
                                trailing = if (id.equals(currentThinking, ignoreCase = true)) {
                                    { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = p4d.brand) }
                                } else null,
                                action = {
                                    onUpdateConfig(currentModel, id)
                                    onDismiss()
                                },
                            )
                            if (idx < controlThinkingChoices.lastIndex) {
                                HorizontalDivider(Modifier.padding(start = 14.dp), thickness = 1.dp, color = p4d.lineSubtle)
                            }
                        }
                    }
                    Spacer(Modifier.height(16.dp))
                }
            }

            else -> {
                SheetHeader(title = "会话控制", dismiss = onDismiss)
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .verticalScroll(rememberScrollState())
                        .padding(horizontal = 16.dp, vertical = 10.dp),
                ) {
                    SectionLabel("模型与推理", top = 2)
                    InsetCard {
                        ComposerCommandRow(
                            title = "模型",
                            icon = Icons.Rounded.Memory,
                            value = currentModel ?: "默认",
                            enabled = canChangeConfig && availableModels.isNotEmpty(),
                            action = { page = "models" },
                        )
                        HorizontalDivider(Modifier.padding(start = 48.dp), thickness = 1.dp, color = p4d.lineSubtle)
                        ComposerCommandRow(
                            title = "思考档位",
                            icon = Icons.Rounded.Psychology,
                            value = thinkingDisplay,
                            enabled = canChangeConfig,
                            action = { page = "thinking" },
                        )
                    }

                    SectionLabel("工作区与控制", top = 16)
                    InsetCard {
                        ComposerCommandRow(
                            title = "查看本次变更 Diff",
                            icon = Icons.Rounded.Difference,
                            enabled = canReadDiff,
                            action = {
                                onDismiss()
                                onOpenChanges()
                            },
                        )
                        HorizontalDivider(Modifier.padding(start = 48.dp), thickness = 1.dp, color = p4d.lineSubtle)
                        ComposerCommandRow(
                            title = "浏览工作区文件",
                            icon = Icons.Rounded.FolderOpen,
                            enabled = canReadFiles,
                            action = {
                                onDismiss()
                                onOpenFiles()
                            },
                        )
                        if (isRunning && canStop) {
                            HorizontalDivider(Modifier.padding(start = 48.dp), thickness = 1.dp, color = p4d.lineSubtle)
                            ComposerCommandRow(
                                title = "停止当前运行",
                                icon = Icons.Rounded.StopCircle,
                                tint = p4d.bad,
                                chevron = false,
                                action = {
                                    onDismiss()
                                    onStop()
                                },
                            )
                        }
                    }
                    Spacer(Modifier.height(16.dp))
                }
            }
        }
    }
}

@Composable
private fun ControlSheetHeader(title: String, back: (() -> Unit)?) {
    val p4d = p4dColors()
    Column(Modifier.fillMaxWidth()) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .height(48.dp)
                .padding(horizontal = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (back != null) {
                TextButton(onClick = back) {
                    Icon(
                        Icons.AutoMirrored.Rounded.ArrowBack,
                        contentDescription = "返回",
                        modifier = Modifier.size(18.dp),
                        tint = p4d.textMuted,
                    )
                    Spacer(Modifier.width(6.dp))
                    Text(
                        text = title,
                        fontSize = 15.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = p4d.text,
                    )
                }
            } else {
                Text(
                    text = title,
                    modifier = Modifier.padding(start = 8.dp),
                    fontSize = 15.5.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = p4d.text,
                )
            }
        }
        HorizontalDivider(thickness = 1.dp, color = p4d.line)
    }
}

@Composable
private fun ComposerCommandRow(
    title: String,
    icon: ImageVector,
    value: String? = null,
    tint: Color = Color.Unspecified,
    chevron: Boolean = true,
    enabled: Boolean = true,
    action: () -> Unit,
) {
    val p4d = p4dColors()
    val resolvedTint = when {
        tint != Color.Unspecified -> tint
        enabled -> p4d.text
        else -> p4d.textGhost
    }
    Surface(
        onClick = action,
        enabled = enabled,
        modifier = Modifier.fillMaxWidth(),
        color = p4d.panel,
    ) {
        Row(
            modifier = Modifier
                .height(54.dp)
                .padding(horizontal = 14.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(icon, contentDescription = null, modifier = Modifier.size(20.dp), tint = resolvedTint)
            Text(
                text = title,
                modifier = Modifier
                    .padding(start = 12.dp)
                    .weight(1f),
                fontSize = 14.5.sp,
                color = resolvedTint,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            value?.let {
                Text(
                    text = it,
                    modifier = Modifier.widthIn(max = 140.dp),
                    fontSize = 13.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    color = p4d.textMuted,
                )
            }
            if (chevron) {
                Spacer(Modifier.width(6.dp))
                Icon(
                    Icons.AutoMirrored.Rounded.KeyboardArrowRight,
                    contentDescription = null,
                    modifier = Modifier.size(18.dp),
                    tint = p4d.textFaint,
                )
            }
        }
    }
}
