package com.schrodingerbox.mobile.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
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
import androidx.compose.material.icons.rounded.Tune
import androidx.compose.material3.HorizontalDivider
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
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.layout.layoutId
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.schrodingerbox.mobile.ui.theme.SbStyle
import com.schrodingerbox.mobile.ui.theme.chatBorder
import com.schrodingerbox.mobile.ui.theme.chatInk
import com.schrodingerbox.mobile.ui.theme.chatPanel
import com.schrodingerbox.mobile.ui.theme.chatSecondary
import com.schrodingerbox.mobile.ui.theme.chatTertiary

private enum class ComposerPart { Plus, Text, Trailing }

/**
 * 1:1 parity with dudu ConversationComposer.kt ComposerRow:
 * Single 44dp row when input fits on 1 line; smoothly wraps into full-width text above
 * corner-aligned action buttons when input spans 2+ lines without losing focus/IME state.
 */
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
        val action = 44.dp.roundToPx()
        val textInset = 14.dp.roundToPx()
        val actionInset = 6.dp.roundToPx()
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
 * Floating island composer matching dudu Conversation.kt (28dp rounded surface + 0.75dp border).
 */
@Composable
internal fun FloatingIslandComposer(
    text: String,
    enabled: Boolean,
    isRunning: Boolean,
    isSending: Boolean,
    placeholder: String,
    onTextChange: (String) -> Unit,
    onOpenPlusMenu: () -> Unit,
    onSend: () -> Unit,
    onStop: () -> Unit,
) {
    val density = LocalDensity.current
    val measurer = rememberTextMeasurer()
    val boxStyle = MaterialTheme.typography.bodyLarge.copy(
        color = MaterialTheme.colorScheme.onSurface,
        lineHeight = 20.sp,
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
        shape = RoundedCornerShape(28.dp),
        color = MaterialTheme.colorScheme.surface,
        border = BorderStroke(0.75.dp, MaterialTheme.colorScheme.outlineVariant),
        shadowElevation = 1.dp,
    ) {
        ComposerRow(
            wraps = wraps,
            plus = {
                IconButton(
                    onClick = onOpenPlusMenu,
                    modifier = Modifier.size(44.dp),
                    enabled = !isSending,
                ) {
                    Icon(Icons.Rounded.Add, contentDescription = "控制与工具", modifier = Modifier.size(24.dp))
                }
            },
            text = {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(start = 1.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    BasicTextField(
                        value = text,
                        onValueChange = onTextChange,
                        modifier = Modifier
                            .weight(1f)
                            .padding(vertical = 12.dp),
                        textStyle = boxStyle,
                        cursorBrush = SolidColor(SbStyle.BrandBlue),
                        maxLines = 5,
                        enabled = enabled && !isSending,
                        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Default),
                        decorationBox = { inner ->
                            Box {
                                if (text.isEmpty()) {
                                    Text(
                                        text = placeholder,
                                        style = boxStyle.copy(color = MaterialTheme.colorScheme.onSurfaceVariant),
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
                    modifier = Modifier.padding(end = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    if (isRunning && text.isBlank()) {
                        Box(
                            modifier = Modifier
                                .size(34.dp)
                                .clip(CircleShape)
                                .background(MaterialTheme.colorScheme.primary)
                                .clickable(role = Role.Button, onClick = onStop),
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(
                                Icons.Rounded.Stop,
                                contentDescription = "停止运行",
                                modifier = Modifier.size(18.dp),
                                tint = MaterialTheme.colorScheme.onPrimary,
                            )
                        }
                    } else {
                        Box(
                            modifier = Modifier
                                .size(34.dp)
                                .clip(CircleShape)
                                .background(
                                    if (canSend) MaterialTheme.colorScheme.primary
                                    else MaterialTheme.colorScheme.surfaceContainerHigh,
                                )
                                .clickable(enabled = canSend, role = Role.Button, onClick = onSend),
                            contentAlignment = Alignment.Center,
                        ) {
                            if (isSending) {
                                DeliveryLoadingMark(16, MaterialTheme.colorScheme.onPrimary)
                            } else {
                                Icon(
                                    Icons.Rounded.ArrowUpward,
                                    contentDescription = "发送",
                                    modifier = Modifier.size(18.dp),
                                    tint = if (canSend) MaterialTheme.colorScheme.onPrimary
                                    else MaterialTheme.colorScheme.onSurfaceVariant,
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
 * Compact upward-expanding model & thinking quick panel anchored above the composer
 * (1:1 pattern with dudu TaskPanel + UpwardPanel).
 */
@Composable
internal fun QuickConfigUpwardBar(
    harness: String,
    currentModel: String?,
    currentThinking: String?,
    availableModels: List<String>,
    onUpdateConfig: (modelId: String?, thinkingLevel: String?) -> Unit,
) {
    var expanded by remember { mutableStateOf(false) }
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
        expanded = expanded,
        dismiss = { expanded = false },
        modifier = Modifier
            .fillMaxWidth()
            .padding(bottom = 8.dp),
    ) {
        Surface(
            modifier = Modifier.fillMaxWidth(),
            shape = RoundedCornerShape(16.dp),
            color = chatPanel(),
            border = BorderStroke(0.5.dp, chatBorder()),
            shadowElevation = if (expanded) 4.dp else 0.dp,
        ) {
            Column {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 44.dp)
                        .clickable(role = Role.Button) { expanded = !expanded }
                        .padding(horizontal = 14.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    AgentLogo(harness, 16)
                    Text(
                        text = currentModel?.takeIf { it.isNotBlank() } ?: harnessDisplayName(harness),
                        modifier = Modifier.weight(1f),
                        fontSize = 13.sp,
                        fontWeight = FontWeight.Medium,
                        color = chatInk(),
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = "思考: $thinkingLabel",
                        fontSize = 12.sp,
                        color = chatTertiary(),
                        maxLines = 1,
                    )
                    Icon(
                        if (expanded) Icons.Rounded.KeyboardArrowDown else Icons.Rounded.KeyboardArrowUp,
                        contentDescription = null,
                        modifier = Modifier.size(18.dp),
                        tint = chatTertiary(),
                    )
                }

                if (expanded) {
                    HorizontalDivider(thickness = 0.5.dp, color = chatBorder())
                    Column(
                        modifier = Modifier
                            .heightIn(max = 260.dp)
                            .verticalScroll(rememberScrollState())
                            .padding(horizontal = 14.dp, vertical = 10.dp),
                        verticalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        // Thinking level segmented pills (horizontally scrollable for 7 levels)
                        Text("思考档位", fontSize = 12.sp, color = chatTertiary(), fontWeight = FontWeight.Medium)
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .horizontalScroll(rememberScrollState()),
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            thinkingOptions.forEach { (id, label) ->
                                val selected = id.equals(currentThinking, ignoreCase = true)
                                Box(
                                    modifier = Modifier
                                        .height(32.dp)
                                        .clip(RoundedCornerShape(10.dp))
                                        .background(
                                            if (selected) SbStyle.BrandBlue.copy(alpha = 0.14f)
                                            else MaterialTheme.colorScheme.surface,
                                        )
                                        .clickable {
                                            onUpdateConfig(currentModel, id)
                                            expanded = false
                                        }
                                        .padding(horizontal = 12.dp),
                                    contentAlignment = Alignment.Center,
                                ) {
                                    Text(
                                        text = label,
                                        fontSize = 12.sp,
                                        maxLines = 1,
                                        fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
                                        color = if (selected) SbStyle.BrandBlue else chatSecondary(),
                                    )
                                }
                            }
                        }

                        if (availableModels.isNotEmpty()) {
                            Text("切换模型", fontSize = 12.sp, color = chatTertiary(), fontWeight = FontWeight.Medium)
                            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                availableModels.forEach { modelId ->
                                    val selected = modelId == currentModel
                                    Row(
                                        modifier = Modifier
                                            .fillMaxWidth()
                                            .clip(RoundedCornerShape(10.dp))
                                            .clickable {
                                                onUpdateConfig(modelId, currentThinking)
                                                expanded = false
                                            }
                                            .padding(horizontal = 8.dp, vertical = 8.dp),
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        Text(
                                            text = modelId,
                                            modifier = Modifier.weight(1f),
                                            fontSize = 13.sp,
                                            color = if (selected) SbStyle.BrandBlue else chatInk(),
                                            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                        if (selected) {
                                            Icon(Icons.Rounded.Check, null, Modifier.size(16.dp), tint = SbStyle.BrandBlue)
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
