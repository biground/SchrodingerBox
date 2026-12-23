@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package com.schrodingerbox.mobile.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.CheckCircleOutline
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CheckboxDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.RadioButton
import androidx.compose.material3.RadioButtonDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.schrodingerbox.mobile.data.ApprovalDetail
import com.schrodingerbox.mobile.data.InteractionCard
import com.schrodingerbox.mobile.data.InteractionPayload
import com.schrodingerbox.mobile.data.QuestionDetail
import com.schrodingerbox.mobile.data.QuestionOption
import com.schrodingerbox.mobile.data.UnifiedDiffFile
import com.schrodingerbox.mobile.ui.theme.SbStyle
import com.schrodingerbox.mobile.ui.theme.chatDivider
import com.schrodingerbox.mobile.ui.theme.chatInk
import com.schrodingerbox.mobile.ui.theme.chatSecondary
import com.schrodingerbox.mobile.ui.theme.chatTertiary

private object QuestionAutoOpenTracker {
    private val claimed = ArrayDeque<String>()
    fun claim(id: String): Boolean {
        if (id in claimed) return false
        claimed.addLast(id)
        while (claimed.size > 100) claimed.removeFirst()
        return true
    }
}

/**
 * 1:1 parity with dudu ConversationControls.kt Approval + ConversationQuestions.kt Questions,
 * bound directly to SB's resolveApproval / resolveSingleQuestion / resolveMultiQuestion APIs.
 */
@Composable
internal fun InteractionCardView(
    card: InteractionCard,
    isResolving: Boolean,
    canApprove: Boolean,
    onResolveApproval: (approved: Boolean, forSession: Boolean) -> Unit,
    onResolveSingleQuestion: (selectedOptions: List<String>, freeText: String?, cancel: Boolean) -> Unit,
    onResolveMultiQuestion: (answers: List<Triple<String, List<String>, String?>>, cancel: Boolean) -> Unit,
) {
    when (val payload = card.payload) {
        is InteractionPayload.Approval -> ApprovalCardView(
            card = card,
            detail = payload.detail,
            isResolving = isResolving,
            canApprove = canApprove,
            onResolve = onResolveApproval,
        )
        is InteractionPayload.Question -> QuestionCardView(
            card = card,
            detail = payload.detail,
            isResolving = isResolving,
            canApprove = canApprove,
            onResolveSingle = onResolveSingleQuestion,
            onResolveMulti = onResolveMultiQuestion,
        )
    }
}

@Composable
private fun ApprovalCardView(
    card: InteractionCard,
    detail: ApprovalDetail,
    isResolving: Boolean,
    canApprove: Boolean,
    onResolve: (approved: Boolean, forSession: Boolean) -> Unit,
) {
    var showDiffSheet by remember { mutableStateOf(false) }
    val warning = SbStyle.AttentionOrange
    val divider = chatDivider()
    val ink = chatInk()
    val cardShape = RoundedCornerShape(20.dp)
    val btnShape = RoundedCornerShape(14.dp)

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .alpha(if (isResolving) 0.7f else 1f)
            .clip(cardShape)
            .background(MaterialTheme.colorScheme.surface)
            .border(0.5.dp, divider, cardShape),
    ) {
        // Amber status band (1:1 dudu PlanReviewCard)
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(
                    if (card.isPending) warning.copy(alpha = 0.11f)
                    else MaterialTheme.colorScheme.surfaceContainer,
                )
                .padding(horizontal = 16.dp, vertical = 9.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (card.isPending) {
                if (isResolving) DeliveryLoadingMark(12, chatSecondary())
                else Box(Modifier.size(8.dp).background(warning, CircleShape))
            } else {
                Icon(Icons.Rounded.CheckCircleOutline, null, Modifier.size(16.dp), tint = SbStyle.StatusOnline)
            }
            Text(
                text = if (card.isPending) "待审批 · ${detail.target}" else (card.resolutionLabel ?: "已处理"),
                modifier = Modifier.weight(1f),
                fontSize = 14.sp,
                fontWeight = FontWeight.Medium,
                color = if (card.isPending) warning else chatSecondary(),
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            if (detail.diffFiles.isNotEmpty()) {
                Row(
                    modifier = Modifier
                        .heightIn(min = 28.dp)
                        .clickable(role = Role.Button) { showDiffSheet = true },
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    Text(
                        text = if (detail.diffFiles.size > 1) "查看 Diff (${detail.diffFiles.size})" else "查看 Diff",
                        fontSize = 14.sp,
                        color = chatSecondary(),
                    )
                    Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, null, Modifier.size(16.dp), tint = chatSecondary())
                }
            }
        }

        // Body: title, summary, command, reason
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(start = 16.dp, end = 16.dp, top = 14.dp, bottom = if (card.isPending) 4.dp else 14.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(
                text = card.title,
                fontSize = 17.sp,
                fontWeight = FontWeight.SemiBold,
                color = ink,
            )
            if (card.summary.isNotBlank() && card.summary != card.title) {
                Text(
                    text = card.summary,
                    fontSize = 14.sp,
                    lineHeight = 20.sp,
                    color = chatTertiary(),
                )
            }
            if (!detail.command.isNullOrBlank()) {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(10.dp))
                        .background(MaterialTheme.colorScheme.surfaceContainer)
                        .padding(horizontal = 12.dp, vertical = 10.dp),
                ) {
                    Text(
                        text = detail.command,
                        fontSize = 13.sp,
                        lineHeight = 19.sp,
                        fontFamily = FontFamily.Monospace,
                        color = ink,
                    )
                }
            }
            if (!detail.reason.isNullOrBlank()) {
                Text(
                    text = detail.reason,
                    fontSize = 13.sp,
                    lineHeight = 19.sp,
                    color = chatSecondary(),
                )
            }
        }

        // Action buttons (only while pending)
        if (card.isPending) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(14.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Box(
                    modifier = Modifier
                        .height(42.dp)
                        .clip(btnShape)
                        .border(1.dp, divider, btnShape)
                        .clickable(enabled = !isResolving && canApprove, role = Role.Button) {
                            onResolve(false, false)
                        }
                        .padding(horizontal = 16.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text("拒绝", fontSize = 15.sp, fontWeight = FontWeight.Medium, color = ink)
                }
                Box(
                    modifier = Modifier
                        .height(42.dp)
                        .clip(btnShape)
                        .border(1.dp, divider, btnShape)
                        .clickable(enabled = !isResolving && canApprove, role = Role.Button) {
                            onResolve(true, true)
                        }
                        .padding(horizontal = 14.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text("本会话允许", fontSize = 14.sp, fontWeight = FontWeight.Medium, color = SbStyle.BrandBlue)
                }
                Box(
                    modifier = Modifier
                        .height(42.dp)
                        .clip(btnShape)
                        .background(ink)
                        .clickable(enabled = !isResolving && canApprove, role = Role.Button) {
                            onResolve(true, false)
                        }
                        .padding(horizontal = 18.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = "同意",
                        fontSize = 15.sp,
                        fontWeight = FontWeight.Medium,
                        color = MaterialTheme.colorScheme.surface,
                    )
                }
            }
        }
    }

    if (showDiffSheet && detail.diffFiles.isNotEmpty()) {
        MultiFileDiffSheet(
            files = detail.diffFiles,
            dismiss = { showDiffSheet = false },
        )
    }
}

@Composable
internal fun MultiFileDiffSheet(
    files: List<UnifiedDiffFile>,
    dismiss: () -> Unit,
) {
    var selectedIdx by remember(files) { mutableIntStateOf(0) }
    val current = files.getOrNull(selectedIdx) ?: files.first()
    SbSheet(dismiss = dismiss, containerColor = MaterialTheme.colorScheme.surface) {
        SheetHeader(
            title = if (files.size > 1) "变更 Diff (${selectedIdx + 1}/${files.size})" else current.path.substringAfterLast('/'),
            dismiss = dismiss,
        )
        if (files.size > 1) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState())
                    .padding(horizontal = 16.dp, vertical = 6.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                files.forEachIndexed { idx, file ->
                    val chosen = idx == selectedIdx
                    Row(
                        modifier = Modifier
                            .clip(CircleShape)
                            .background(
                                if (chosen) SbStyle.BrandBlue.copy(alpha = 0.14f)
                                else MaterialTheme.colorScheme.surfaceContainer,
                            )
                            .clickable { selectedIdx = idx }
                            .padding(horizontal = 12.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Text(
                            text = file.path.substringAfterLast('/'),
                            fontSize = 13.sp,
                            fontWeight = if (chosen) FontWeight.SemiBold else FontWeight.Normal,
                            color = if (chosen) SbStyle.BrandBlue else chatInk(),
                            maxLines = 1,
                        )
                        FileChangeCounts(file.additions, file.deletions)
                    }
                }
            }
        }
        Box(Modifier.fillMaxWidth().heightIn(min = 320.dp, max = 560.dp)) {
            UnifiedDiffViewer(current)
        }
    }
}

private data class NormalizedQuestion(
    val id: String,
    val header: String,
    val prompt: String,
    val multiSelect: Boolean,
    val options: List<QuestionOption>,
    val allowFreeText: Boolean,
    val placeholder: String?,
)

@Composable
private fun QuestionCardView(
    card: InteractionCard,
    detail: QuestionDetail,
    isResolving: Boolean,
    canApprove: Boolean,
    onResolveSingle: (selectedOptions: List<String>, freeText: String?, cancel: Boolean) -> Unit,
    onResolveMulti: (answers: List<Triple<String, List<String>, String?>>, cancel: Boolean) -> Unit,
) {
    val questions = remember(detail) {
        if (detail.prompts.isNotEmpty()) {
            detail.prompts.map {
                NormalizedQuestion(
                    id = it.id,
                    header = it.header.ifBlank { card.title },
                    prompt = it.question,
                    multiSelect = it.isMultiSelect,
                    options = it.options,
                    allowFreeText = it.allowFreeText,
                    placeholder = it.freeTextPlaceholder,
                )
            }
        } else {
            listOf(
                NormalizedQuestion(
                    id = "single",
                    header = card.title,
                    prompt = detail.prompt.ifBlank { card.summary },
                    multiSelect = detail.multiSelect,
                    options = detail.options,
                    allowFreeText = detail.allowFreeText,
                    placeholder = detail.freeTextPlaceholder,
                )
            )
        }
    }

    var sheetOpen by remember(card.id) { mutableStateOf(false) }
    var index by remember(card.id) { mutableIntStateOf(0) }
    val selectedMap = remember(card.id) { mutableStateMapOf<String, Set<String>>() }
    val customMap = remember(card.id) { mutableStateMapOf<String, String>() }
    var validationError by remember(card.id) { mutableStateOf<String?>(null) }

    // Auto-open once when a pending question appears (1:1 dudu QuestionAutoOpen)
    LaunchedEffect(card.id, card.isPending) {
        if (card.isPending && canApprove && QuestionAutoOpenTracker.claim(card.id)) {
            sheetOpen = true
        }
    }

    if (!card.isPending) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(14.dp))
                .background(MaterialTheme.colorScheme.surfaceContainer)
                .padding(horizontal = 14.dp, vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Icon(Icons.Rounded.CheckCircleOutline, null, Modifier.size(16.dp), tint = SbStyle.StatusOnline)
            Text(
                text = card.resolutionLabel ?: "已回答问题",
                fontSize = 14.sp,
                color = chatSecondary(),
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
        }
        return
    }

    // Inline trigger row matching dudu ConversationQuestions.kt
    TextButton(
        onClick = { sheetOpen = true },
        contentPadding = PaddingValues(0.dp),
        colors = ButtonDefaults.textButtonColors(contentColor = SbStyle.BrandBlue),
        modifier = Modifier.heightIn(min = 48.dp),
    ) {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Text("回答问题", fontSize = 15.sp, fontWeight = FontWeight.Medium)
            Text(
                text = "${index + 1} / ${questions.size}",
                fontSize = 12.sp,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, null, Modifier.size(16.dp), tint = SbStyle.BrandBlue)
        }
    }

    if (sheetOpen) {
        val current = questions[index.coerceIn(0, questions.lastIndex)]
        val focus = LocalFocusManager.current

        fun submitAll(cancel: Boolean) {
            sheetOpen = false
            if (detail.prompts.isNotEmpty()) {
                val answers = questions.map { q ->
                    Triple(
                        q.id,
                        selectedMap[q.id].orEmpty().toList(),
                        customMap[q.id]?.trim()?.takeIf { it.isNotEmpty() },
                    )
                }
                onResolveMulti(answers, cancel)
            } else {
                val q = questions.first()
                onResolveSingle(
                    selectedMap[q.id].orEmpty().toList(),
                    customMap[q.id]?.trim()?.takeIf { it.isNotEmpty() },
                    cancel,
                )
            }
        }

        SbSheet(
            dismiss = { sheetOpen = false },
            containerColor = MaterialTheme.colorScheme.surfaceContainer,
            canDismiss = !isResolving,
        ) {
            SheetHeader(title = current.header.ifBlank { "回答问题" }, dismiss = { sheetOpen = false }, enabled = !isResolving)

            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f, fill = false)
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = 20.dp)
                    .padding(top = 8.dp, bottom = 20.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                if (current.prompt.isNotBlank()) {
                    Text(current.prompt, fontSize = 16.sp, fontWeight = FontWeight.Medium, color = chatInk())
                }

                Surface(shape = RoundedCornerShape(16.dp), color = MaterialTheme.colorScheme.surface) {
                    Column {
                        current.options.forEach { option ->
                            val chosenSet = selectedMap[current.id].orEmpty()
                            val selected = option.id in chosenSet || option.label in chosenSet
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .selectable(
                                        selected = selected,
                                        enabled = !isResolving,
                                        role = if (current.multiSelect) Role.Checkbox else Role.RadioButton,
                                    ) {
                                        focus.clearFocus()
                                        validationError = null
                                        val key = option.id.ifBlank { option.label }
                                        selectedMap[current.id] = if (current.multiSelect) {
                                            if (key in chosenSet) chosenSet - key else chosenSet + key
                                        } else {
                                            setOf(key)
                                        }
                                    }
                                    .heightIn(min = 52.dp)
                                    .padding(horizontal = 16.dp, vertical = 12.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(12.dp),
                            ) {
                                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                                    Text(option.label, fontSize = 16.sp)
                                    option.description?.takeIf { it.isNotBlank() }?.let {
                                        Text(it, fontSize = 13.sp, color = MaterialTheme.colorScheme.onSurfaceVariant)
                                    }
                                }
                                if (current.multiSelect) {
                                    Checkbox(
                                        checked = selected,
                                        onCheckedChange = null,
                                        modifier = Modifier.size(20.dp),
                                        colors = CheckboxDefaults.colors(uncheckedColor = MaterialTheme.colorScheme.onSurfaceVariant),
                                    )
                                } else {
                                    RadioButton(
                                        selected = selected,
                                        onClick = null,
                                        modifier = Modifier.size(20.dp),
                                        colors = RadioButtonDefaults.colors(unselectedColor = MaterialTheme.colorScheme.onSurfaceVariant),
                                    )
                                }
                            }
                        }

                        if (current.allowFreeText || current.options.isEmpty()) {
                            val customText = customMap[current.id].orEmpty()
                            BasicTextField(
                                value = customText,
                                onValueChange = {
                                    customMap[current.id] = it
                                    validationError = null
                                },
                                enabled = !isResolving,
                                modifier = Modifier.fillMaxWidth(),
                                textStyle = MaterialTheme.typography.bodyLarge.copy(color = MaterialTheme.colorScheme.onSurface),
                                minLines = if (current.options.isEmpty()) 3 else 1,
                                maxLines = 8,
                                cursorBrush = SolidColor(SbStyle.BrandBlue),
                                decorationBox = { inner ->
                                    Box(
                                        Modifier
                                            .fillMaxWidth()
                                            .heightIn(min = if (current.options.isEmpty()) 112.dp else 52.dp)
                                            .padding(16.dp),
                                    ) {
                                        if (customText.isEmpty()) {
                                            Text(
                                                text = current.placeholder?.ifBlank { null } ?: "输入你的答案",
                                                style = MaterialTheme.typography.bodyLarge,
                                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                            )
                                        }
                                        inner()
                                    }
                                },
                            )
                        }
                    }
                }

                validationError?.let {
                    Text(it, color = MaterialTheme.colorScheme.error, fontSize = 14.sp)
                }
            }

            // Bottom navigation row (1:1 dudu QuestionSheet footer)
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 20.dp)
                    .padding(bottom = 16.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                if (index > 0) {
                    OutlinedButton(
                        onClick = {
                            focus.clearFocus()
                            validationError = null
                            index--
                        },
                        enabled = !isResolving,
                        shape = CircleShape,
                        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline),
                        colors = ButtonDefaults.outlinedButtonColors(containerColor = MaterialTheme.colorScheme.surface),
                        contentPadding = PaddingValues(horizontal = 16.dp),
                        modifier = Modifier.widthIn(min = 84.dp).heightIn(min = 48.dp),
                    ) {
                        Text("上一题", fontSize = 15.sp, fontWeight = FontWeight.Medium)
                    }
                    Spacer(Modifier.width(16.dp))
                }
                Text(
                    text = "${index + 1} / ${questions.size}",
                    fontSize = 13.sp,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Spacer(Modifier.weight(1f))
                TextButton(
                    onClick = {
                        focus.clearFocus()
                        validationError = null
                        submitAll(cancel = true)
                    },
                    enabled = !isResolving && canApprove,
                    colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.onSurfaceVariant),
                    modifier = Modifier.heightIn(min = 48.dp),
                ) {
                    Text(if (questions.size > 1) "跳过全部" else "取消", fontSize = 15.sp, fontWeight = FontWeight.Medium)
                }
                Spacer(Modifier.width(8.dp))
                Button(
                    onClick = {
                        focus.clearFocus()
                        val hasSelection = selectedMap[current.id].orEmpty().isNotEmpty()
                        val hasCustom = !customMap[current.id].isNullOrBlank()
                        if (!hasSelection && !hasCustom) {
                            validationError = "请选择一个选项或填写自定义答案。"
                            return@Button
                        }
                        if (index < questions.lastIndex) {
                            validationError = null
                            index++
                        } else {
                            // Cross-question validation before submitting to prevent incomplete 400 payload
                            val firstUnanswered = questions.indexOfFirst { q ->
                                selectedMap[q.id].orEmpty().isEmpty() && customMap[q.id].isNullOrBlank()
                            }
                            if (firstUnanswered >= 0) {
                                index = firstUnanswered
                                validationError = "第 ${firstUnanswered + 1} 题尚未作答，请选择选项或填写回答。"
                            } else {
                                validationError = null
                                submitAll(cancel = false)
                            }
                        }
                    },
                    enabled = !isResolving && canApprove,
                    shape = CircleShape,
                    contentPadding = PaddingValues(horizontal = 18.dp),
                    modifier = Modifier.widthIn(min = 96.dp).heightIn(min = 48.dp),
                ) {
                    if (isResolving) {
                        DeliveryLoadingMark(18, MaterialTheme.colorScheme.onPrimary)
                    } else {
                        Text(
                            text = if (index == questions.lastIndex) "提交" else "下一题",
                            fontSize = 15.sp,
                            fontWeight = FontWeight.Medium,
                        )
                    }
                }
            }
        }
    }
}
