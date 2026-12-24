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
import com.schrodingerbox.mobile.data.ApprovalDetail
import com.schrodingerbox.mobile.data.InteractionCard
import com.schrodingerbox.mobile.data.InteractionPayload
import com.schrodingerbox.mobile.data.QuestionDetail
import com.schrodingerbox.mobile.data.QuestionOption
import com.schrodingerbox.mobile.data.UnifiedDiffFile
import com.schrodingerbox.mobile.ui.theme.sbColors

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
    val sb = sbColors()
    var showDiffSheet by remember { mutableStateOf(false) }
    val cardShape = RoundedCornerShape(10.dp)
    val btnShape = RoundedCornerShape(6.dp)

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .alpha(if (isResolving) 0.7f else 1f)
            .clip(cardShape)
            .background(sb.panel)
            .border(1.dp, if (card.isPending) sb.brand else sb.good.copy(alpha = 0.55f), cardShape),
    ) {
        // Header strip
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(if (card.isPending) sb.cautionSoft else sb.goodSoft)
                .padding(horizontal = 12.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (card.isPending) {
                if (isResolving) DeliveryLoadingMark(12, sb.accentInk)
                else SbStatusDot(color = sb.caution, size = 7.dp)
            } else {
                Icon(Icons.Rounded.CheckCircleOutline, null, Modifier.size(15.dp), tint = sb.good)
            }
            Text(
                text = if (card.isPending) "待你审批 · ${detail.target}" else (card.resolutionLabel ?: "已处理"),
                modifier = Modifier.weight(1f),
                fontSize = 12.sp,
                fontWeight = FontWeight.SemiBold,
                color = if (card.isPending) sb.accentInk else sb.good,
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
                        color = sb.textMuted,
                    )
                    Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, null, Modifier.size(15.dp), tint = sb.textMuted)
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
                color = sb.text,
            )
            if (card.summary.isNotBlank() && card.summary != card.title) {
                Text(
                    text = card.summary,
                    fontSize = 13.sp,
                    lineHeight = 19.sp,
                    color = sb.textMuted,
                )
            }
            if (!detail.command.isNullOrBlank()) {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(6.dp))
                        .background(sb.inset)
                        .border(1.dp, sb.line, RoundedCornerShape(6.dp))
                        .padding(horizontal = 10.dp, vertical = 8.dp),
                ) {
                    Text(
                        text = detail.command,
                        fontSize = 12.sp,
                        lineHeight = 18.sp,
                        fontFamily = FontFamily.Monospace,
                        color = sb.text,
                    )
                }
            }
            if (!detail.reason.isNullOrBlank()) {
                Text(
                    text = detail.reason,
                    fontSize = 12.5.sp,
                    lineHeight = 18.sp,
                    color = sb.textMuted,
                )
            }
            if (card.isPending && !canResolveApproval) {
                Text(
                    text = "当前设备授权未开启远程审批权限，仅可查看",
                    fontSize = 11.5.sp,
                    color = sb.textFaint,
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
                        .background(sb.raised)
                        .border(1.dp, sb.lineStrong, btnShape)
                        .clickable(enabled = !isResolving && canResolveApproval, role = Role.Button) {
                            onResolve(false, false)
                        }
                        .padding(horizontal = 12.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text("拒绝", fontSize = 12.5.sp, fontWeight = FontWeight.SemiBold, color = sb.text)
                }
                Box(
                    modifier = Modifier
                        .height(34.dp)
                        .clip(btnShape)
                        .background(sb.accentSoft)
                        .border(1.dp, sb.wishBorder, btnShape)
                        .clickable(enabled = !isResolving && canResolveApproval, role = Role.Button) {
                            onResolve(true, true)
                        }
                        .padding(horizontal = 12.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text("本会话允许", fontSize = 12.5.sp, fontWeight = FontWeight.SemiBold, color = sb.accentInk)
                }
                Box(
                    modifier = Modifier
                        .height(34.dp)
                        .clip(btnShape)
                        .background(sb.brand)
                        .clickable(enabled = !isResolving && canResolveApproval, role = Role.Button) {
                            onResolve(true, false)
                        }
                        .padding(horizontal = 14.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Text("批准", fontSize = 12.5.sp, fontWeight = FontWeight.SemiBold, color = sb.brandFg)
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
    val sb = sbColors()
    var selectedIdx by remember(files) { mutableIntStateOf(0) }
    val current = files.getOrNull(selectedIdx) ?: files.first()
    SbSheet(dismiss = dismiss, containerColor = sb.floating) {
        SheetHeader(
            title = if (files.size > 1) "变更 Diff (${selectedIdx + 1}/${files.size})" else current.path.substringAfterLast('/'),
            subtitle = current.path,
            dismiss = dismiss,
            action = if (canReadFiles && onOpenFile != null && !current.path.startsWith("/") && !current.path.contains("..")) {
                {
                    TextButton(onClick = { onOpenFile(current.path) }) {
                        Text("查看原件", fontSize = 12.5.sp, fontWeight = FontWeight.SemiBold, color = sb.accentInk)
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
                            .background(if (chosen) sb.accentSoft else sb.inset)
                            .border(1.dp, if (chosen) sb.brand else sb.line, shape)
                            .clickable { selectedIdx = idx }
                            .padding(horizontal = 10.dp, vertical = 5.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Text(
                            text = file.path.substringAfterLast('/'),
                            fontSize = 12.sp,
                            fontWeight = if (chosen) FontWeight.SemiBold else FontWeight.Normal,
                            color = if (chosen) sb.accentInk else sb.text,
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
    val sb = sbColors()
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
                .background(sb.panel)
                .border(1.dp, sb.line, RoundedCornerShape(8.dp))
                .padding(horizontal = 12.dp, vertical = 9.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Icon(Icons.Rounded.CheckCircleOutline, null, Modifier.size(16.dp), tint = sb.good)
            Text(
                text = card.resolutionLabel ?: "已回答问题",
                fontSize = 13.5.sp,
                color = sb.textMuted,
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
        color = sb.panel,
        border = BorderStroke(1.dp, sb.brand),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 11.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            SbStatusDot(color = sb.caution, size = 7.dp)
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text("需要回答提问", fontSize = 13.5.sp, fontWeight = FontWeight.SemiBold, color = sb.accentInk)
                Text(
                    text = card.summary.ifBlank { card.title },
                    fontSize = 12.5.sp,
                    color = sb.textMuted,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            SbEngineTag(text = "${index + 1} / ${questions.size}", textColor = sb.accentInk)
            Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, null, Modifier.size(16.dp), tint = sb.accentInk)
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
            containerColor = sb.floating,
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
                    Text(current.prompt, fontSize = 15.sp, fontWeight = FontWeight.Medium, color = sb.text)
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
                                Text(option.label, fontSize = 14.5.sp, color = sb.text)
                                option.description?.takeIf { it.isNotBlank() }?.let {
                                    Text(it, fontSize = 12.5.sp, color = sb.textMuted)
                                }
                            }
                            if (current.multiSelect) {
                                Checkbox(
                                    checked = selected,
                                    onCheckedChange = null,
                                    modifier = Modifier.size(20.dp),
                                    colors = CheckboxDefaults.colors(
                                        checkedColor = sb.brand,
                                        checkmarkColor = sb.brandFg,
                                        uncheckedColor = sb.textFaint,
                                    ),
                                )
                            } else {
                                RadioButton(
                                    selected = selected,
                                    onClick = null,
                                    modifier = Modifier.size(20.dp),
                                    colors = RadioButtonDefaults.colors(
                                        selectedColor = sb.brand,
                                        unselectedColor = sb.textFaint,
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
                            textStyle = TextStyle(fontSize = 14.5.sp, color = sb.text),
                            minLines = if (current.options.isEmpty()) 3 else 1,
                            maxLines = 8,
                            cursorBrush = SolidColor(sb.brand),
                            decorationBox = { inner ->
                                Box(
                                    Modifier
                                        .fillMaxWidth()
                                        .heightIn(min = if (current.options.isEmpty()) 96.dp else 48.dp)
                                        .background(sb.inset)
                                        .padding(14.dp),
                                ) {
                                    if (customText.isEmpty()) {
                                        Text(
                                            text = current.placeholder?.ifBlank { null } ?: "输入你的答案",
                                            fontSize = 14.sp,
                                            color = sb.textGhost,
                                        )
                                    }
                                    inner()
                                }
                            },
                        )
                    }
                }

                validationError?.let {
                    Text(it, color = sb.bad, fontSize = 13.sp)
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
                        border = BorderStroke(1.dp, sb.lineStrong),
                        contentPadding = PaddingValues(horizontal = 14.dp),
                        modifier = Modifier.heightIn(min = 40.dp),
                    ) {
                        Text("上一题", fontSize = 13.5.sp, fontWeight = FontWeight.Medium, color = sb.text)
                    }
                    Spacer(Modifier.width(12.dp))
                }
                Text(
                    text = "${index + 1} / ${questions.size}",
                    fontSize = 12.sp,
                    fontFamily = FontFamily.Monospace,
                    color = sb.textFaint,
                )
                Spacer(Modifier.weight(1f))
                TextButton(
                    onClick = {
                        focus.clearFocus()
                        validationError = null
                        submitAll(cancel = true)
                    },
                    enabled = !isResolving && canAnswerQuestion,
                    colors = ButtonDefaults.textButtonColors(contentColor = sb.textMuted),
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
                    colors = ButtonDefaults.buttonColors(containerColor = sb.brand, contentColor = sb.brandFg),
                    contentPadding = PaddingValues(horizontal = 18.dp),
                    modifier = Modifier.widthIn(min = 84.dp).heightIn(min = 40.dp),
                ) {
                    if (isResolving) {
                        DeliveryLoadingMark(16, sb.brandFg)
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
