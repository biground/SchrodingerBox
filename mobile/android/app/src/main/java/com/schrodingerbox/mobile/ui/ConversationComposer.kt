package com.schrodingerbox.mobile.ui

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
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material.icons.rounded.KeyboardArrowUp
import androidx.compose.material.icons.rounded.Stop
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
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
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.layout.layoutId
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.schrodingerbox.mobile.ui.theme.sbColors

private enum class ComposerPart { Plus, Text, Trailing }

@Composable
internal fun ComposerRow(
    wraps: (Int) -> Boolean,
    modifier: Modifier = Modifier,
    plus: @Composable () -> Unit,
    text: @Composable () -> Unit,
    trailing: @Composable () -> Unit,
) {
    Layout(
        content = {
            Box(Modifier.layoutId(ComposerPart.Plus)) { plus() }
            Box(Modifier.layoutId(ComposerPart.Text), propagateMinConstraints = true) { text() }
            Box(Modifier.layoutId(ComposerPart.Trailing)) { trailing() }
        },
        modifier = modifier,
    ) { measurables, constraints ->
        // P2-R1-06: Exact 42dp composer base height matching Demo `.composer-box`
        val action = 42.dp.roundToPx()
        val textInset = 12.dp.roundToPx()
        val actionInset = 5.dp.roundToPx()
        val width = constraints.maxWidth
        fun part(id: ComposerPart) = measurables.first { it.layoutId == id }
        val trailingPlaceable = part(ComposerPart.Trailing).measure(
            Constraints(maxWidth = width, minHeight = action, maxHeight = action)
        )
        val compact = (width - action - trailingPlaceable.width).coerceAtLeast(1)
        val expanded = wraps(compact)
        val textWidth = if (expanded) (width - textInset * 2).coerceAtLeast(1) else compact
        val fieldPlaceable = part(ComposerPart.Text).measure(
            Constraints(minWidth = textWidth, maxWidth = textWidth, minHeight = action)
        )
        val plusPlaceable = part(ComposerPart.Plus).measure(Constraints.fixed(action, action))
        val height = if (expanded) fieldPlaceable.height + action + actionInset else maxOf(action, fieldPlaceable.height)
        layout(width, height) {
            val inset = if (expanded) actionInset else 0
            val actionY = if (expanded) height - action - inset else (height - action) / 2
            plusPlaceable.place(inset, actionY)
            fieldPlaceable.place(if (expanded) textInset else action, 0)
            trailingPlaceable.place(width - trailingPlaceable.width - inset, actionY)
        }
    }
}

/**
 * 1:1 with `.composer-box` & `.send-btn` in `android-v2-design-demo.html`:
 * `sb.floating` matte surface, 16dp radius, 1px `sb.lineStrong` border,
 * and warm amber `sb.brand` / `sb.brandFg` circular send button.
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
    onOpenPlusMenu: () -> Unit,
    onSend: () -> Unit,
    onStop: () -> Unit,
) {
    val sb = sbColors()
    val density = LocalDensity.current
    val measurer = rememberTextMeasurer()
    val boxStyle = TextStyle(
        fontSize = 14.5.sp,
        lineHeight = 20.sp,
        color = sb.text,
    )
    val wraps: (Int) -> Boolean = { width ->
        text.isNotEmpty() && run {
            val available = (width - with(density) { 1.dp.roundToPx() }).coerceAtLeast(1)
            measurer.measure(text, boxStyle, constraints = Constraints(maxWidth = available)).lineCount > 1
        }
    }
    val canSend = text.isNotBlank() && enabled && !isSending

    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(16.dp),
        color = sb.floating,
        border = BorderStroke(1.dp, sb.lineStrong),
    ) {
        ComposerRow(
            wraps = wraps,
            plus = {
                IconButton(
                    onClick = onOpenPlusMenu,
                    modifier = Modifier.size(42.dp),
                    enabled = !isSending,
                ) {
                    Icon(Icons.Rounded.Add, contentDescription = "控制与工具", modifier = Modifier.size(19.dp), tint = sb.textMuted)
                }
            },
            text = {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(start = 2.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    BasicTextField(
                        value = text,
                        onValueChange = onTextChange,
                        modifier = Modifier
                            .weight(1f)
                            .padding(vertical = 10.dp),
                        textStyle = boxStyle,
                        cursorBrush = SolidColor(sb.brand),
                        maxLines = 5,
                        enabled = enabled && !isSending,
                        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Default),
                        decorationBox = { inner ->
                            Box {
                                if (text.isEmpty()) {
                                    Text(
                                        text = placeholder,
                                        style = boxStyle.copy(color = sb.textGhost),
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                                inner()
                            }
                        },
                    )
                }
            },
            trailing = {
                Row(
                    modifier = Modifier.padding(end = 5.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    if (isRunning && canStop && text.isBlank()) {
                        Box(
                            modifier = Modifier
                                .size(32.dp)
                                .clip(CircleShape)
                                .background(sb.bad)
                                .clickable(role = Role.Button, onClick = onStop),
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(
                                Icons.Rounded.Stop,
                                contentDescription = "停止运行",
                                modifier = Modifier.size(16.dp),
                                tint = sb.brandFg,
                            )
                        }
                    } else {
                        Box(
                            modifier = Modifier
                                .size(32.dp)
                                .clip(CircleShape)
                                .background(if (canSend) sb.brand else sb.raised)
                                .clickable(enabled = canSend, role = Role.Button, onClick = onSend),
                            contentAlignment = Alignment.Center,
                        ) {
                            if (isSending) {
                                DeliveryLoadingMark(15, sb.brandFg)
                            } else {
                                Icon(
                                    Icons.Rounded.ArrowUpward,
                                    contentDescription = "发送",
                                    modifier = Modifier.size(17.dp),
                                    tint = if (canSend) sb.brandFg else sb.textFaint,
                                )
                            }
                        }
                    }
                }
            },
        )
    }
}

/**
 * 1:1 with `.quick-cfg` in `android-v2-design-demo.html` (`P2-R1-06`, `P1-R1-16`):
 * Compact 32dp upward-expanding model & thinking bar gated by `canChangeConfig`.
 */
@Composable
internal fun QuickConfigUpwardBar(
    harness: String,
    currentModel: String?,
    currentThinking: String?,
    availableModels: List<String>,
    canChangeConfig: Boolean = true,
    onUpdateConfig: (modelId: String?, thinkingLevel: String?) -> Unit,
) {
    val sb = sbColors()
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
            color = sb.panel,
            border = BorderStroke(1.dp, sb.line),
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
                        color = sb.text,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = "思考: $thinkingLabel",
                        fontSize = 11.5.sp,
                        color = sb.textMuted,
                        maxLines = 1,
                    )
                    if (canChangeConfig) {
                        Icon(
                            if (effectiveExpanded) Icons.Rounded.KeyboardArrowDown else Icons.Rounded.KeyboardArrowUp,
                            contentDescription = null,
                            modifier = Modifier.size(16.dp),
                            tint = sb.textFaint,
                        )
                    }
                }

                if (effectiveExpanded) {
                    HorizontalDivider(thickness = 1.dp, color = sb.line)
                    Column(
                        modifier = Modifier
                            .heightIn(max = 260.dp)
                            .verticalScroll(rememberScrollState())
                            .padding(horizontal = 12.dp, vertical = 10.dp),
                        verticalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        Text("思考档位", fontSize = 11.5.sp, color = sb.textFaint, fontWeight = FontWeight.SemiBold)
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
                                        .background(if (selected) sb.accentSoft else sb.inset)
                                        .border(1.dp, if (selected) sb.brand else sb.line, chipShape)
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
                                        color = if (selected) sb.accentInk else sb.textMuted,
                                    )
                                }
                            }
                        }

                        if (availableModels.isNotEmpty()) {
                            Text("切换模型", fontSize = 11.5.sp, color = sb.textFaint, fontWeight = FontWeight.SemiBold)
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
                                            color = if (selected) sb.accentInk else sb.text,
                                            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                        if (selected) {
                                            Icon(Icons.Rounded.Check, null, Modifier.size(16.dp), tint = sb.brand)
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
