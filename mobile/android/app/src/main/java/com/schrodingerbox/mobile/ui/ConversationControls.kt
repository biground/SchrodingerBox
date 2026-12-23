@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package com.schrodingerbox.mobile.ui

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
import androidx.compose.material3.MaterialTheme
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
import com.schrodingerbox.mobile.ui.theme.SbStyle
import com.schrodingerbox.mobile.ui.theme.composerSheetCanvas

private val controlThinkingChoices = listOf(
    "off" to "关闭",
    "low" to "低",
    "medium" to "中",
    "high" to "高",
    "xhigh" to "极高",
    "max" to "Max",
    "ultra" to "Ultra",
)

/**
 * 1:1 parity with dudu ConversationControls.kt ComposerMenu:
 * #F4F4F4 sheet canvas + 27dp rounded InsetCards + sub-pages for Model & Thinking selection,
 * plus File/Diff entry and Stop Running action.
 */
@Composable
internal fun ConversationControlsSheet(
    currentModel: String?,
    currentThinking: String?,
    availableModels: List<String>,
    isRunning: Boolean,
    canReadFiles: Boolean,
    onUpdateConfig: (modelId: String?, thinkingLevel: String?) -> Unit,
    onStop: () -> Unit,
    onOpenChanges: () -> Unit,
    onOpenFiles: () -> Unit,
    onDismiss: () -> Unit,
) {
    var page by remember { mutableStateOf("root") }
    val thinkingDisplay = controlThinkingChoices
        .firstOrNull { it.first.equals(currentThinking, ignoreCase = true) }
        ?.second ?: currentThinking?.takeIf { it.isNotBlank() } ?: "默认"

    SbSheet(dismiss = onDismiss, containerColor = composerSheetCanvas()) {
        BackHandler(page != "root") { page = "root" }
        when (page) {
            "models" -> {
                ControlSheetHeader(title = "模型", back = { page = "root" })
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .verticalScroll(rememberScrollState())
                        .padding(horizontal = 20.dp, vertical = 8.dp),
                ) {
                    InsetCard(radius = 22) {
                        availableModels.forEachIndexed { idx, modelId ->
                            OptionLine(
                                title = modelId,
                                trailing = if (modelId == currentModel) {
                                    { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = SbStyle.BrandBlue) }
                                } else null,
                                action = {
                                    onUpdateConfig(modelId, currentThinking)
                                    onDismiss()
                                },
                            )
                            if (idx < availableModels.lastIndex) {
                                HorizontalDivider(Modifier.padding(start = 16.dp), thickness = 0.5.dp)
                            }
                        }
                    }
                    Spacer(Modifier.height(20.dp))
                }
            }

            "thinking" -> {
                ControlSheetHeader(title = "思考档位", back = { page = "root" })
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .verticalScroll(rememberScrollState())
                        .padding(horizontal = 20.dp, vertical = 8.dp),
                ) {
                    InsetCard(radius = 22) {
                        controlThinkingChoices.forEachIndexed { idx, (id, label) ->
                            OptionLine(
                                title = label,
                                trailing = if (id.equals(currentThinking, ignoreCase = true)) {
                                    { Icon(Icons.Rounded.Check, null, Modifier.size(18.dp), tint = SbStyle.BrandBlue) }
                                } else null,
                                action = {
                                    onUpdateConfig(currentModel, id)
                                    onDismiss()
                                },
                            )
                            if (idx < controlThinkingChoices.lastIndex) {
                                HorizontalDivider(Modifier.padding(start = 16.dp), thickness = 0.5.dp)
                            }
                        }
                    }
                    Spacer(Modifier.height(20.dp))
                }
            }

            else -> {
                ControlSheetHeader(title = "会话控制", back = null)
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .verticalScroll(rememberScrollState())
                        .padding(horizontal = 16.dp)
                        .padding(bottom = 20.dp),
                ) {
                    Text(
                        text = "模型与推理",
                        modifier = Modifier.padding(start = 20.dp, top = 4.dp, bottom = 8.dp),
                        fontSize = 14.sp,
                        fontWeight = FontWeight.Medium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    InsetCard(radius = 27) {
                        ComposerCommandRow(
                            title = "模型",
                            icon = Icons.Rounded.Memory,
                            value = currentModel ?: "默认",
                            enabled = availableModels.isNotEmpty(),
                            action = { page = "models" },
                        )
                        HorizontalDivider(Modifier.padding(start = 51.dp, end = 17.dp), thickness = 0.5.dp)
                        ComposerCommandRow(
                            title = "思考档位",
                            icon = Icons.Rounded.Psychology,
                            value = thinkingDisplay,
                            action = { page = "thinking" },
                        )
                    }

                    Text(
                        text = "工作区与控制",
                        modifier = Modifier.padding(start = 20.dp, top = 20.dp, bottom = 8.dp),
                        fontSize = 14.sp,
                        fontWeight = FontWeight.Medium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    InsetCard(radius = 27) {
                        ComposerCommandRow(
                            title = "查看本次变更 Diff",
                            icon = Icons.Rounded.Difference,
                            enabled = canReadFiles,
                            action = {
                                onDismiss()
                                onOpenChanges()
                            },
                        )
                        HorizontalDivider(Modifier.padding(start = 51.dp, end = 17.dp), thickness = 0.5.dp)
                        ComposerCommandRow(
                            title = "浏览工作区文件",
                            icon = Icons.Rounded.FolderOpen,
                            enabled = canReadFiles,
                            action = {
                                onDismiss()
                                onOpenFiles()
                            },
                        )
                        if (isRunning) {
                            HorizontalDivider(Modifier.padding(start = 51.dp, end = 17.dp), thickness = 0.5.dp)
                            ComposerCommandRow(
                                title = "停止当前运行",
                                icon = Icons.Rounded.StopCircle,
                                tint = MaterialTheme.colorScheme.error,
                                chevron = false,
                                action = {
                                    onDismiss()
                                    onStop()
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
private fun ControlSheetHeader(title: String, back: (() -> Unit)?) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(54.dp)
            .padding(start = if (back == null) 32.dp else 16.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (back != null) {
            TextButton(onClick = back) {
                Icon(
                    Icons.AutoMirrored.Rounded.ArrowBack,
                    contentDescription = "返回",
                    modifier = Modifier.size(18.dp),
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Spacer(Modifier.width(6.dp))
                Text(
                    text = title,
                    fontSize = 17.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        } else {
            Text(
                text = title,
                fontSize = 17.sp,
                fontWeight = FontWeight.SemiBold,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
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
    val resolvedTint = when {
        tint != Color.Unspecified -> tint
        enabled -> MaterialTheme.colorScheme.onSurface
        else -> MaterialTheme.colorScheme.onSurfaceVariant
    }
    Surface(
        onClick = action,
        enabled = enabled,
        modifier = Modifier.fillMaxWidth(),
        color = MaterialTheme.colorScheme.surface,
    ) {
        Row(
            modifier = Modifier
                .height(60.dp)
                .padding(start = 16.dp, end = 16.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(icon, contentDescription = null, modifier = Modifier.size(22.dp), tint = resolvedTint)
            Text(
                text = title,
                modifier = Modifier
                    .padding(start = 13.dp)
                    .weight(1f),
                fontSize = 16.sp,
                color = resolvedTint,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            value?.let {
                Text(
                    text = it,
                    modifier = Modifier.widthIn(max = 140.dp),
                    fontSize = 14.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            if (chevron) {
                Spacer(Modifier.width(6.dp))
                Icon(
                    Icons.AutoMirrored.Rounded.KeyboardArrowRight,
                    contentDescription = null,
                    modifier = Modifier.size(18.dp),
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }
    }
}
