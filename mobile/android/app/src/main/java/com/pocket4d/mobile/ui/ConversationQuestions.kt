@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package com.pocket4d.mobile.ui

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
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.pocket4d.mobile.data.ApprovalDetail
import com.pocket4d.mobile.data.InteractionCard
import com.pocket4d.mobile.data.InteractionPayload
import com.pocket4d.mobile.data.QuestionDetail
import com.pocket4d.mobile.data.QuestionOption
import com.pocket4d.mobile.data.UnifiedDiffFile
import com.pocket4d.mobile.ui.theme.p4dColors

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
 * 1:1 with `.approval-card` in `android-v2-design-demo.html` + structured single/multi-question sheet.
 * Respects independent `canResolveApproval` and `canAnswerQuestion` peer grant capabilities.
 */
@Composable
internal fun InteractionCardView(
    card: InteractionCard,
    isResolving: Boolean,
    canResolveApproval: Boolean,
    canAnswerQuestion: Boolean,
    onResolveApproval: (approved: Boolean, forSession: Boolean) -> Unit,
    onResolveSingleQuestion: (selectedOptions: List<String>, freeText: String?, cancel: Boolean) -> Unit,
    onResolveMultiQuestion: (answers: List<Triple<String, List<String>, String?>>, cancel: Boolean) -> Unit,
) {
    when (val payload = card.payload) {
        is InteractionPayload.Approval -> ApprovalCardView(
            card = card,
            detail = payload.detail,
            isResolving = isResolving,
            canResolveApproval = canResolveApproval,
            onResolve = onResolveApproval,
        )
        is InteractionPayload.Question -> QuestionCardView(
            card = card,
            detail = payload.detail,
            isResolving = isResolving,
            canAnswerQuestion = canAnswerQuestion,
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
    canResolveApproval: Boolean,
    onResolve: (approved: Boolean, forSession: Boolean) -> Unit,
) {
    val p4d = p4dColors()
    var showDiffSheet by remember { mutableStateOf(false) }
    val cardShape = RoundedCornerShape(10.dp)
    val btnShape = RoundedCornerShape(6.dp)

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .alpha(if (isResolving) 0.7f else 1f)
            .clip(cardShape)
            .background(p4d.panel)
            .border(1.dp, if (card.isPending) p4d.brand else p4d.good.copy(alpha = 0.55f), cardShape),
    ) {
        // Header strip
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(if (card.isPending) p4d.cautionSoft else p4d.goodSoft)
                .padding(horizontal = 12.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (card.isPending) {
                if (isResolving) DeliveryLoadingMark(12, p4d.accentInk)
                else P4dStatusDot(color = p4d.caution, size = 7.dp)
            } else {
                Icon(Icons.Rounded.CheckCircleOutline, null, Modifier.size(15.dp), tint = p4d.good)
            }
            Text(
                text = if (card.isPending) "待你审批 · ${detail.target}" else (card.resolutionLabel ?: "已处理"),
                modifier = Modifier.weight(1f),
                fontSize = 12.sp,
                fontWeight = FontWeight.SemiBold,
                color = if (card.isPending) p4d.accentInk else p4d.good,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            if (detail.diffFiles.isNotEmpty()) {
                Row(
                    modifier = Modifier
                        .clickable(role = Role.Button) { showDiffSheet = true },
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    Text(
                        text = if (detail.diffFiles.size > 1) "查看 Diff (${detail.diffFiles.size})" else "查看 Diff",
                        fontSize = 12.sp,
                        color = p4d.textMuted,
                    )
                    Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, null, Modifier.size(15.dp), tint = p4d.textMuted)
                }
            }
        }

        // Body
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(start = 12.dp, end = 12.dp, top = 11.dp, bottom = if (card.isPending) 4.dp else 12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(
                text = card.title,
                fontSize = 14.5.sp,
                fontWeight = FontWeight.SemiBold,
                color = p4d.text,
            )
            if (card.summary.isNotBlank() && card.summary != card.title) {
                Text(
                    text = card.summary,
                    fontSize = 13.sp,
                    lineHeight = 19.sp,
                    color = p4d.textMuted,
                )
            }
            if (!detail.command.isNullOrBlank()) {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(6.dp))
                        .background(p4d.inset)
                        .border(1.dp, p4d.line, RoundedCornerShape(6.dp))
                        .padding(horizontal = 10.dp, vertical = 8.dp),
                ) {
                    Text(
                        text = detail.command,
                        fontSize = 12.sp,
                        lineHeight = 18.sp,
                        fontFamily = FontFamily.Monospace,
                        color = p4d.text,
                    )
                }
            }
            if (!detail.reason.isNullOrBlank()) {
                Text(
                    text = detail.reason,
                    fontSize = 12.5.sp,
                    lineHeight = 18.sp,
                    color = p4d.textMuted,
                )
            }
            if (card.isPending && !canResolveApproval) {
                Text(
                    text = "当前设备授权未开启远程审批权限，仅可查看",
                    fontSize = 11.5.sp,
                    color = p4d.textFaint,
                )
            }
        }

        // Action buttons
        if (card.isPending) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(12.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Box(
                    modifier = Modifier
                        .height(34.dp)
                        .clip(btnShape)
                        .background(p4d.raised)
                        .border(1.dp, p4d.lineStrong, btnShape)
                        .clickable(enabled = !isResolving && canResolveApproval, role = Role.Button) {
                            onResolve(false, false)
                        }
                        .padding(horizontal = 12.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text("拒绝", fontSize = 12.5.sp, fontWeight = FontWeight.SemiBold, color = p4d.text)
                }
                Box(
                    modifier = Modifier
                        .height(34.dp)
                        .clip(btnShape)
                        .background(p4d.accentSoft)
                        .border(1.dp, p4d.wishBorder, btnShape)
                        .clickable(enabled = !isResolving && canResolveApproval, role = Role.Button) {
                            onResolve(true, true)
                        }
                        .padding(horizontal = 12.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text("本会话允许", fontSize = 12.5.sp, fontWeight = FontWeight.SemiBold, color = p4d.accentInk)
                }
                Box(
                    modifier = Modifier
                        .height(34.dp)
                        .clip(btnShape)
                        .background(p4d.brand)
                        .clickable(enabled = !isResolving && canResolveApproval, role = Role.Button) {
                            onResolve(true, false)
                        }
                        .padding(horizontal = 14.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text("批准", fontSize = 12.5.sp, fontWeight = FontWeight.SemiBold, color = p4d.brandFg)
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
    canReadFiles: Boolean = false,
    onOpenFile: ((String) -> Unit)? = null,
    dismiss: () -> Unit,
) {
    val p4d = p4dColors()
    var selectedIdx by remember(files) { mutableIntStateOf(0) }
    val current = files.getOrNull(selectedIdx) ?: files.first()
    P4dSheet(dismiss = dismiss, containerColor = p4d.floating) {
        SheetHeader(
            title = if (files.size > 1) "变更 Diff (${selectedIdx + 1}/${files.size})" else current.path.substringAfterLast('/'),
            subtitle = current.path,
            dismiss = dismiss,
            action = if (canReadFiles && onOpenFile != null && !current.path.startsWith("/") && !current.path.contains("..")) {
                {
                    TextButton(onClick = { onOpenFile(current.path) }) {
                        Text("查看原件", fontSize = 12.5.sp, fontWeight = FontWeight.SemiBold, color = p4d.accentInk)
                    }
                }
            } else null,
        )
        if (files.size > 1) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState())
                    .padding(horizontal = 14.dp, vertical = 8.dp),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                files.forEachIndexed { idx, file ->
                    val chosen = idx == selectedIdx
                    val shape = RoundedCornerShape(6.dp)
                    Row(
                        modifier = Modifier
                            .clip(shape)
                            .background(if (chosen) p4d.accentSoft else p4d.inset)
                            .border(1.dp, if (chosen) p4d.brand else p4d.line, shape)
                            .clickable { selectedIdx = idx }
                            .padding(horizontal = 10.dp, vertical = 5.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Text(
                            text = file.path.substringAfterLast('/'),
                            fontSize = 12.sp,
                            fontWeight = if (chosen) FontWeight.SemiBold else FontWeight.Normal,
                            color = if (chosen) p4d.accentInk else p4d.text,
                            maxLines = 1,
                        )
                        FileChangeCounts(file.additions, file.deletions)
                    }
                }
            }
        }
        Box(Modifier.fillMaxWidth().heightIn(min = 320.dp, max = 540.dp)) {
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
    canAnswerQuestion: Boolean,
    onResolveSingle: (selectedOptions: List<String>, freeText: String?, cancel: Boolean) -> Unit,
    onResolveMulti: (answers: List<Triple<String, List<String>, String?>>, cancel: Boolean) -> Unit,
) {
    val p4d = p4dColors()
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

    LaunchedEffect(card.id, card.isPending) {
        if (card.isPending && canAnswerQuestion && QuestionAutoOpenTracker.claim(card.id)) {
            sheetOpen = true
        }
    }

    if (!card.isPending) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(8.dp))
                .background(p4d.panel)
                .border(1.dp, p4d.line, RoundedCornerShape(8.dp))
                .padding(horizontal = 12.dp, vertical = 9.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Icon(Icons.Rounded.CheckCircleOutline, null, Modifier.size(16.dp), tint = p4d.good)
            Text(
                text = card.resolutionLabel ?: "已回答问题",
                fontSize = 13.5.sp,
                color = p4d.textMuted,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
        }
        return
    }

    // Inline trigger card
    Surface(
        onClick = { sheetOpen = true },
        shape = RoundedCornerShape(10.dp),
        color = p4d.panel,
        border = BorderStroke(1.dp, p4d.brand),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 11.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            P4dStatusDot(color = p4d.caution, size = 7.dp)
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text("需要回答提问", fontSize = 13.5.sp, fontWeight = FontWeight.SemiBold, color = p4d.accentInk)
                Text(
                    text = card.summary.ifBlank { card.title },
                    fontSize = 12.5.sp,
                    color = p4d.textMuted,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            P4dEngineTag(text = "${index + 1} / ${questions.size}", textColor = p4d.accentInk)
            Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, null, Modifier.size(16.dp), tint = p4d.accentInk)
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

        P4dSheet(
            dismiss = { sheetOpen = false },
            containerColor = p4d.floating,
            canDismiss = !isResolving,
        ) {
            SheetHeader(
                title = current.header.ifBlank { "回答问题" },
                subtitle = if (!canAnswerQuestion) "当前设备授权未开启回答提问权限" else null,
                dismiss = { sheetOpen = false },
                enabled = !isResolving,
            )

            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f, fill = false)
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = 16.dp, vertical = 12.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                if (current.prompt.isNotBlank()) {
                    Text(current.prompt, fontSize = 15.sp, fontWeight = FontWeight.Medium, color = p4d.text)
                }

                InsetCard {
                    current.options.forEach { option ->
                        val chosenSet = selectedMap[current.id].orEmpty()
                        val selected = option.id in chosenSet || option.label in chosenSet
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .selectable(
                                    selected = selected,
                                    enabled = !isResolving && canAnswerQuestion,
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
                                .heightIn(min = 50.dp)
                                .padding(horizontal = 14.dp, vertical = 10.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                                Text(option.label, fontSize = 14.5.sp, color = p4d.text)
                                option.description?.takeIf { it.isNotBlank() }?.let {
                                    Text(it, fontSize = 12.5.sp, color = p4d.textMuted)
                                }
                            }
                            if (current.multiSelect) {
                                Checkbox(
                                    checked = selected,
                                    onCheckedChange = null,
                                    modifier = Modifier.size(20.dp),
                                    colors = CheckboxDefaults.colors(
                                        checkedColor = p4d.brand,
                                        checkmarkColor = p4d.brandFg,
                                        uncheckedColor = p4d.textFaint,
                                    ),
                                )
                            } else {
                                RadioButton(
                                    selected = selected,
                                    onClick = null,
                                    modifier = Modifier.size(20.dp),
                                    colors = RadioButtonDefaults.colors(
                                        selectedColor = p4d.brand,
                                        unselectedColor = p4d.textFaint,
                                    ),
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
                            enabled = !isResolving && canAnswerQuestion,
                            modifier = Modifier.fillMaxWidth(),
                            textStyle = TextStyle(fontSize = 14.5.sp, color = p4d.text),
                            minLines = if (current.options.isEmpty()) 3 else 1,
                            maxLines = 8,
                            cursorBrush = SolidColor(p4d.brand),
                            decorationBox = { inner ->
                                Box(
                                    Modifier
                                        .fillMaxWidth()
                                        .heightIn(min = if (current.options.isEmpty()) 96.dp else 48.dp)
                                        .background(p4d.inset)
                                        .padding(14.dp),
                                ) {
                                    if (customText.isEmpty()) {
                                        Text(
                                            text = current.placeholder?.ifBlank { null } ?: "输入你的答案",
                                            fontSize = 14.sp,
                                            color = p4d.textGhost,
                                        )
                                    }
                                    inner()
                                }
                            },
                        )
                    }
                }

                validationError?.let {
                    Text(it, color = p4d.bad, fontSize = 13.sp)
                }
            }

            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp)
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
                        shape = RoundedCornerShape(8.dp),
                        border = BorderStroke(1.dp, p4d.lineStrong),
                        contentPadding = PaddingValues(horizontal = 14.dp),
                        modifier = Modifier.heightIn(min = 40.dp),
                    ) {
                        Text("上一题", fontSize = 13.5.sp, fontWeight = FontWeight.Medium, color = p4d.text)
                    }
                    Spacer(Modifier.width(12.dp))
                }
                Text(
                    text = "${index + 1} / ${questions.size}",
                    fontSize = 12.sp,
                    fontFamily = FontFamily.Monospace,
                    color = p4d.textFaint,
                )
                Spacer(Modifier.weight(1f))
                TextButton(
                    onClick = {
                        focus.clearFocus()
                        validationError = null
                        submitAll(cancel = true)
                    },
                    enabled = !isResolving && canAnswerQuestion,
                    colors = ButtonDefaults.textButtonColors(contentColor = p4d.textMuted),
                ) {
                    Text(if (questions.size > 1) "跳过全部" else "取消", fontSize = 13.5.sp)
                }
                Spacer(Modifier.width(6.dp))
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
                    enabled = !isResolving && canAnswerQuestion,
                    shape = RoundedCornerShape(8.dp),
                    colors = ButtonDefaults.buttonColors(containerColor = p4d.brand, contentColor = p4d.brandFg),
                    contentPadding = PaddingValues(horizontal = 18.dp),
                    modifier = Modifier.widthIn(min = 84.dp).heightIn(min = 40.dp),
                ) {
                    if (isResolving) {
                        DeliveryLoadingMark(16, p4d.brandFg)
                    } else {
                        Text(
                            text = if (index == questions.lastIndex) "提交" else "下一题",
                            fontSize = 13.5.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                }
            }
        }
    }
}
