package com.pocket4d.mobile.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material.icons.rounded.KeyboardArrowUp
import androidx.compose.material.icons.rounded.Stop
import androidx.compose.material.icons.rounded.Tune
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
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
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.pocket4d.mobile.ui.theme.p4dColors

/**
 * 1:1 with `.composer-box` & `.send-btn` in `android-v2-design-demo.html`:
 * `p4d.floating` matte surface, 16dp radius, 1px `p4d.lineStrong` border, 42dp base height,
 * text starting at 12dp left inset (no permanent `+` shift), and 32dp warm amber circular send button.
 */
@Composable
internal fun FloatingIslandComposer(
    text: String,
    enabled: Boolean,
    canStop: Boolean = true,
    isRunning: Boolean,
    isSending: Boolean,
    placeholder: String,
    onTextChange: (String) -> Unit,
    onSend: () -> Unit,
    onStop: () -> Unit,
) {
    val p4d = p4dColors()
    val boxStyle = TextStyle(
        fontSize = 14.5.sp,
        lineHeight = 20.sp,
        color = p4d.text,
    )
    val canSend = text.isNotBlank() && enabled && !isSending

    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(16.dp),
        color = p4d.floating,
        border = BorderStroke(1.dp, p4d.lineStrong),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 42.dp)
                .padding(start = 12.dp, end = 6.dp, top = 4.dp, bottom = 4.dp),
            verticalAlignment = Alignment.Bottom,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Box(
                modifier = Modifier
                    .weight(1f)
                    .heightIn(min = 34.dp),
                contentAlignment = Alignment.CenterStart,
            ) {
                BasicTextField(
                    value = text,
                    onValueChange = onTextChange,
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(vertical = 6.dp),
                    textStyle = boxStyle,
                    cursorBrush = SolidColor(p4d.brand),
                    maxLines = 5,
                    enabled = enabled && !isSending,
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Default),
                    decorationBox = { inner ->
                        Box {
                            if (text.isEmpty()) {
                                Text(
                                    text = placeholder,
                                    style = boxStyle.copy(color = p4d.textGhost),
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                            inner()
                        }
                    },
                )
            }

            if (isRunning && canStop && text.isBlank()) {
                Box(
                    modifier = Modifier
                        .padding(bottom = 1.dp)
                        .size(32.dp)
                        .clip(CircleShape)
                        .background(p4d.bad)
                        .clickable(role = Role.Button, onClick = onStop),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        Icons.Rounded.Stop,
                        contentDescription = "停止运行",
                        modifier = Modifier.size(16.dp),
                        tint = p4d.brandFg,
                    )
                }
            } else {
                // P2-R3-08: Default brand-colored send button matching Demo L625-635 while preserving
                // strict `canSend` click gating (empty input never submits; read-only dims to raised)
                val showBrandStyle = enabled || isSending
                Box(
                    modifier = Modifier
                        .padding(bottom = 1.dp)
                        .size(32.dp)
                        .clip(CircleShape)
                        .background(if (showBrandStyle) p4d.brand else p4d.raised)
                        .clickable(enabled = canSend, role = Role.Button, onClick = onSend),
                    contentAlignment = Alignment.Center,
                ) {
                    if (isSending) {
                        DeliveryLoadingMark(15, p4d.brandFg)
                    } else {
                        Icon(
                            Icons.Rounded.ArrowUpward,
                            contentDescription = "发送",
                            modifier = Modifier.size(17.dp),
                            tint = if (showBrandStyle) p4d.brandFg else p4d.textFaint,
                        )
                    }
                }
            }
        }
    }
}

/**
 * 1:1 with `.quick-cfg` in `android-v2-design-demo.html` (`P2-R1-06`, `P1-R1-16`):
 * Compact 32dp upward-expanding model & thinking bar gated by `canChangeConfig`,
 * with optional compact trailing control-sheet trigger so thread controls stay 1-tap reachable
 * without crowding the Top AppBar or shifting Composer text.
 */
@Composable
internal fun QuickConfigUpwardBar(
    harness: String,
    currentModel: String?,
    currentThinking: String?,
    availableModels: List<String>,
    canChangeConfig: Boolean = true,
    onOpenControls: (() -> Unit)? = null,
    onUpdateConfig: (modelId: String?, thinkingLevel: String?) -> Unit,
) {
    val p4d = p4dColors()
    var expanded by remember { mutableStateOf(false) }
    val effectiveExpanded = expanded && canChangeConfig
    val thinkingOptions = listOf(
        "off" to "关闭",
        "low" to "低",
        "medium" to "中",
        "high" to "高",
        "xhigh" to "极高",
        "max" to "Max",
        "ultra" to "Ultra",
    )
    val thinkingLabel = thinkingOptions.firstOrNull { it.first.equals(currentThinking, ignoreCase = true) }?.second
        ?: currentThinking?.takeIf { it.isNotBlank() }
        ?: "默认"

    UpwardPanel(
        expanded = effectiveExpanded,
        dismiss = { expanded = false },
        modifier = Modifier
            .fillMaxWidth()
            .padding(bottom = 6.dp),
    ) {
        Surface(
            modifier = Modifier.fillMaxWidth(),
            shape = RoundedCornerShape(8.dp),
            color = p4d.panel,
            border = BorderStroke(1.dp, p4d.line),
            shadowElevation = if (effectiveExpanded) 6.dp else 0.dp,
        ) {
            Column {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 32.dp)
                        .clickable(enabled = canChangeConfig, role = Role.Button) { expanded = !expanded }
                        .padding(horizontal = 11.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    AgentLogo(harness, 15)
                    Text(
                        text = buildString {
                            append(harnessDisplayName(harness))
                            if (!currentModel.isNullOrBlank()) {
                                append(" · ")
                                append(currentModel)
                            }
                        },
                        modifier = Modifier.weight(1f),
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        color = p4d.text,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = "思考: $thinkingLabel",
                        fontSize = 11.5.sp,
                        color = p4d.textMuted,
                        maxLines = 1,
                    )
                    if (canChangeConfig) {
                        Icon(
                            if (effectiveExpanded) Icons.Rounded.KeyboardArrowDown else Icons.Rounded.KeyboardArrowUp,
                            contentDescription = null,
                            modifier = Modifier.size(16.dp),
                            tint = p4d.textFaint,
                        )
                    }
                    if (onOpenControls != null) {
                        Box(
                            modifier = Modifier
                                .size(24.dp)
                                .clip(RoundedCornerShape(5.dp))
                                .clickable(role = Role.Button, onClick = onOpenControls),
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(
                                Icons.Rounded.Tune,
                                contentDescription = "会话控制",
                                modifier = Modifier.size(15.dp),
                                tint = p4d.textFaint,
                            )
                        }
                    }
                }

                if (effectiveExpanded) {
                    HorizontalDivider(thickness = 1.dp, color = p4d.line)
                    Column(
                        modifier = Modifier
                            .heightIn(max = 260.dp)
                            .verticalScroll(rememberScrollState())
                            .padding(horizontal = 12.dp, vertical = 10.dp),
                        verticalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        Text("思考档位", fontSize = 11.5.sp, color = p4d.textFaint, fontWeight = FontWeight.SemiBold)
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .horizontalScroll(rememberScrollState()),
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            thinkingOptions.forEach { (id, label) ->
                                val selected = id.equals(currentThinking, ignoreCase = true)
                                val chipShape = RoundedCornerShape(6.dp)
                                Box(
                                    modifier = Modifier
                                        .height(30.dp)
                                        .clip(chipShape)
                                        .background(if (selected) p4d.accentSoft else p4d.inset)
                                        .border(1.dp, if (selected) p4d.brand else p4d.line, chipShape)
                                        .clickable {
                                            onUpdateConfig(currentModel, id)
                                            expanded = false
                                        }
                                        .padding(horizontal = 10.dp),
                                    contentAlignment = Alignment.Center,
                                ) {
                                    Text(
                                        text = label,
                                        fontSize = 12.sp,
                                        maxLines = 1,
                                        fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
                                        color = if (selected) p4d.accentInk else p4d.textMuted,
                                    )
                                }
                            }
                        }

                        if (availableModels.isNotEmpty()) {
                            Text("切换模型", fontSize = 11.5.sp, color = p4d.textFaint, fontWeight = FontWeight.SemiBold)
                            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                availableModels.forEach { modelId ->
                                    val selected = modelId == currentModel
                                    Row(
                                        modifier = Modifier
                                            .fillMaxWidth()
                                            .clip(RoundedCornerShape(6.dp))
                                            .clickable {
                                                onUpdateConfig(modelId, currentThinking)
                                                expanded = false
                                            }
                                            .padding(horizontal = 8.dp, vertical = 7.dp),
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        Text(
                                            text = modelId,
                                            modifier = Modifier.weight(1f),
                                            fontSize = 12.5.sp,
                                            color = if (selected) p4d.accentInk else p4d.text,
                                            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                        if (selected) {
                                            Icon(Icons.Rounded.Check, null, Modifier.size(16.dp), tint = p4d.brand)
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
