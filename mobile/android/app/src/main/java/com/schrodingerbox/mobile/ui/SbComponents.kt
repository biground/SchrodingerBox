@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package com.schrodingerbox.mobile.ui

import android.content.Context
import android.database.ContentObserver
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import androidx.activity.compose.BackHandler
import androidx.annotation.DrawableRes
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.progressSemantics
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.SheetValue
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ColorFilter
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.rotate
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.boundsInWindow
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntRect
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.roundToIntRect
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Popup
import androidx.compose.ui.window.PopupPositionProvider
import androidx.compose.ui.window.PopupProperties
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.schrodingerbox.mobile.R
import com.schrodingerbox.mobile.data.RemoteThreadIndexRow
import com.schrodingerbox.mobile.data.RemoteThreadSummary
import com.schrodingerbox.mobile.ui.theme.SbColors
import com.schrodingerbox.mobile.ui.theme.sbColors
import com.schrodingerbox.mobile.ui.theme.sbIsDark
import kotlinx.coroutines.delay
import java.text.DateFormat
import java.text.SimpleDateFormat
import java.util.Calendar
import java.util.Date
import java.util.Locale

// ---------------------------------------------------------------------------
// Restrained 4-tone Architectural Avatar Tiles (1:1 with android-v2-design-demo.html)
// ---------------------------------------------------------------------------

internal fun avatarInitials(title: String): String {
    val value = title.trim()
    if (value.isEmpty()) return "魔"
    Regex("^[A-Za-z0-9]+").find(value)?.value?.let {
        return (if (it.length <= 3) it else it.take(2)).uppercase(Locale.ROOT)
    }
    Regex("^\\p{IsHan}{1,2}").find(value)?.let { return it.value }
    val count = minOf(value.codePointCount(0, value.length), 2)
    return String(value.codePoints().limit(2).toArray(), 0, count)
}

internal fun avatarToneIndex(title: String): Int {
    var hash = 0L
    title.codePoints().forEach { hash = (hash * 31 + it) and 0xffffffffL }
    return (hash % 4).toInt()
}

private data class TilePalette(val bg: Color, val fg: Color, val border: Color)

private fun resolveTilePalette(sb: SbColors, index: Int): TilePalette = when (index) {
    0 -> TilePalette(sb.accentSoft, sb.accentInk, sb.wishBorder)
    1 -> TilePalette(sb.sigRunSoft, sb.sigRun, sb.line)
    2 -> TilePalette(sb.goodSoft, sb.good, sb.line)
    else -> TilePalette(sb.raised, sb.text, sb.line)
}

@Composable
internal fun TitleTile(title: String, size: Int) {
    val sb = sbColors()
    val palette = resolveTilePalette(sb, avatarToneIndex(title))
    val shape = RoundedCornerShape(10.dp)
    Box(
        modifier = Modifier
            .size(size.dp)
            .clip(shape)
            .background(palette.bg)
            .border(1.dp, palette.border, shape),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text = avatarInitials(title),
            fontSize = (size * 0.33f).sp,
            fontWeight = FontWeight.SemiBold,
            color = palette.fg,
            maxLines = 1,
        )
    }
}

@Composable
internal fun TitleAvatar(
    thread: RemoteThreadSummary,
    size: Int,
    hasPendingDescendant: Boolean = false,
    hasRunningDescendant: Boolean = false,
) {
    val statusKind = when {
        thread.selfNeedsAttention || hasPendingDescendant -> "pending"
        thread.state.isRunning || hasRunningDescendant -> "running"
        else -> "idle"
    }
    Box(Modifier.size(size.dp)) {
        TitleTile(thread.title, size)
        AvatarStatusDot(status = statusKind)
    }
}

@Composable
internal fun BoxScope.AvatarStatusDot(status: String) {
    if (status != "pending" && status != "running") return
    val sb = sbColors()
    val dotColor = if (status == "pending") sb.caution else sb.sigRun
    val pulseAlpha = if (status == "running" && motionOn()) {
        rememberInfiniteTransition(label = "dot-pulse").animateFloat(
            initialValue = 1f,
            targetValue = 0.42f,
            animationSpec = infiniteRepeatable(tween(900), RepeatMode.Reverse),
            label = "dot-alpha",
        ).value
    } else {
        1f
    }
    // P2-R1-03: 9dp outer diameter (2dp halo border + 5dp dot) matching Demo `.status-dot`
    Box(
        modifier = Modifier
            .align(Alignment.TopEnd)
            .offset(x = 2.dp, y = (-2).dp)
            .size(9.dp)
            .background(sb.panel, CircleShape)
            .padding(2.dp)
            .graphicsLayer { alpha = pulseAlpha }
            .background(dotColor, CircleShape),
    )
}

@Composable
internal fun SbStatusDot(
    color: Color,
    pulse: Boolean = false,
    size: Dp = 6.dp,
) {
    val alpha = if (pulse && motionOn()) {
        rememberInfiniteTransition(label = "status-dot").animateFloat(
            initialValue = 1f,
            targetValue = 0.42f,
            animationSpec = infiniteRepeatable(tween(900), RepeatMode.Reverse),
            label = "status-dot-alpha",
        ).value
    } else {
        1f
    }
    Box(
        modifier = Modifier
            .size(size)
            .graphicsLayer { this.alpha = alpha }
            .background(color, CircleShape),
    )
}

/** 1:1 with `.eng-tag` in android-v2-design-demo.html (18dp height, 4dp radius, 1px hairline). */
@Composable
internal fun SbEngineTag(
    text: String,
    modifier: Modifier = Modifier,
    textColor: Color? = null,
    backgroundColor: Color? = null,
    borderColor: Color? = null,
) {
    val sb = sbColors()
    val shape = RoundedCornerShape(4.dp)
    Box(
        modifier = modifier
            .height(18.dp)
            .clip(shape)
            .background(backgroundColor ?: sb.inset)
            .border(1.dp, borderColor ?: sb.line, shape)
            .padding(horizontal = 5.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text = text,
            fontSize = 10.sp,
            lineHeight = 12.sp,
            fontWeight = FontWeight.SemiBold,
            color = textColor ?: sb.textMuted,
            maxLines = 1,
            style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
        )
    }
}

/**
 * 1:1 with `.sub-micro` in android-v2-design-demo.html:
 * Ultra-restrained 19dp micro pill on main thread rows for descendant rollup / merged runs.
 */
@Composable
internal fun SbSubSessionMicroPill(
    row: RemoteThreadIndexRow,
    modifier: Modifier = Modifier,
) {
    val sb = sbColors()
    val total = row.childCount ?: row.directChildCount ?: 0
    val pending = row.attentionChildCount ?: 0
    val running = row.runningChildCount ?: 0
    val shape = RoundedCornerShape(4.dp)

    when {
        total > 0 -> {
            val (bg, border, fg, dotColor) = when {
                pending > 0 -> QuadColor(sb.cautionSoft, sb.wishBorder, sb.accentInk, sb.caution)
                running > 0 -> QuadColor(sb.sigRunSoft, sb.line, sb.sigRun, sb.sigRun)
                else -> QuadColor(sb.inset, sb.line, sb.textMuted, null)
            }
            // P2-R1-03: Concise Demo `.sub-micro` running pill (`⑂ $total` with 6dp running dot) to preserve summary space
            val label = when {
                pending > 0 -> "⑂ $total · $pending 待处理"
                else -> "⑂ $total"
            }
            Row(
                modifier = modifier
                    .height(19.dp)
                    .clip(shape)
                    .background(bg)
                    .border(1.dp, border, shape)
                    .padding(horizontal = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                if (dotColor != null) {
                    SbStatusDot(color = dotColor, pulse = pending == 0 && running > 0, size = 6.dp)
                }
                Text(
                    text = label,
                    fontSize = 11.sp,
                    lineHeight = 13.sp,
                    fontWeight = if (pending > 0) FontWeight.SemiBold else FontWeight.Medium,
                    color = fg,
                    maxLines = 1,
                    style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
                )
            }
        }
        row.automationRunCount > 1 -> {
            Row(
                modifier = modifier
                    .height(19.dp)
                    .clip(shape)
                    .background(sb.inset)
                    .border(1.dp, sb.line, shape)
                    .padding(horizontal = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "↻ ${row.automationRunCount} 次归并",
                    fontSize = 11.sp,
                    lineHeight = 13.sp,
                    color = sb.textMuted,
                    maxLines = 1,
                    style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
                )
            }
        }
    }
}

private data class QuadColor(val bg: Color, val border: Color, val fg: Color, val dot: Color?)

// ---------------------------------------------------------------------------
// Agent Marks (SB harnesses: Codex / Pi / Agy)
// ---------------------------------------------------------------------------

internal data class SbAgentMark(
    val displayName: String,
    @DrawableRes val drawable: Int,
    val inkTint: Boolean = false,
)

internal fun resolveAgentMark(harness: String?): SbAgentMark? {
    val key = harness?.trim()?.lowercase(Locale.ROOT) ?: return null
    return when {
        key.contains("codex") || key.contains("openai") ->
            SbAgentMark("Codex", R.drawable.agent_codex, inkTint = true)
        key == "pi" || key.contains("pi-") || key.startsWith("pi ") ->
            SbAgentMark("Pi", R.drawable.agent_pi, inkTint = false)
        key.contains("agy") || key.contains("antigravity") ->
            SbAgentMark("Agy", R.drawable.agent_antigravity, inkTint = false)
        else -> null
    }
}

internal fun harnessDisplayName(harness: String?): String =
    resolveAgentMark(harness)?.displayName ?: harness?.takeIf { it.isNotBlank() } ?: "Agent"

internal fun delegationPhaseLabel(phase: String?): String? = when (phase?.trim()?.lowercase(Locale.ROOT)) {
    "registered" -> "已登记"
    "dispatching" -> "派发中"
    "accepted" -> "已受理"
    "succeeded" -> "已完成"
    "failed" -> "失败"
    "cancelled" -> "已取消"
    "unknown_dispatch" -> "派发未确认"
    else -> null
}

@Composable
internal fun AgentLogo(harness: String?, size: Int = 20) {
    val mark = resolveAgentMark(harness)
    val sb = sbColors()
    if (mark != null) {
        Image(
            painter = painterResource(mark.drawable),
            contentDescription = mark.displayName,
            modifier = Modifier.size(size.dp),
            colorFilter = if (mark.inkTint) {
                ColorFilter.tint(sb.text)
            } else {
                null
            },
        )
    } else {
        Box(
            modifier = Modifier
                .size(size.dp)
                .background(sb.inset, CircleShape)
                .border(1.dp, sb.line, CircleShape),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = harnessDisplayName(harness).take(1).uppercase(Locale.ROOT),
                fontSize = (size * 0.52f).sp,
                fontWeight = FontWeight.SemiBold,
                color = sb.textMuted,
            )
        }
    }
}

@Composable
internal fun AgentAvatar(harness: String?, state: String, size: Int = 20) {
    Box(Modifier.size(size.dp), contentAlignment = Alignment.Center) {
        AgentLogo(harness, (size * 0.9f).toInt())
        if (state == "processing") {
            AvatarStatusDot("running")
        } else if (state == "unread") {
            AvatarStatusDot("pending")
        }
    }
}

// ---------------------------------------------------------------------------
// Progress & Running Marks
// ---------------------------------------------------------------------------

private object SystemMotion {
    private val on = mutableStateOf(true)
    private var watching = false

    fun state(context: Context): State<Boolean> {
        if (watching) return on
        watching = true
        val resolver = context.applicationContext.contentResolver
        fun read() = Settings.Global.getFloat(resolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1f) != 0f
        on.value = read()
        runCatching {
            resolver.registerContentObserver(
                Settings.Global.getUriFor(Settings.Global.ANIMATOR_DURATION_SCALE),
                false,
                object : ContentObserver(Handler(Looper.getMainLooper())) {
                    override fun onChange(selfChange: Boolean) {
                        on.value = read()
                    }
                },
            )
        }
        return on
    }
}

@Composable
internal fun motionOn(): Boolean {
    val context = LocalContext.current
    val system = remember(context) { SystemMotion.state(context) }
    val lifecycle by LocalLifecycleOwner.current.lifecycle.currentStateFlow.collectAsState()
    return lifecycle.isAtLeast(Lifecycle.State.STARTED) && system.value
}

@Composable
private fun ringRotation(): State<Float> {
    return if (motionOn()) {
        rememberInfiniteTransition(label = "ring").animateFloat(
            initialValue = 0f,
            targetValue = 360f,
            animationSpec = infiniteRepeatable(tween(1000, easing = LinearEasing)),
            label = "ring-angle",
        )
    } else {
        remember { mutableFloatStateOf(0f) }
    }
}

/** 28% arc, 30% track, 1 linear turn per second. */
@Composable
internal fun WorkingMark(size: Dp, color: Color = sbColors().sigRun) {
    val rotation = ringRotation()
    Canvas(Modifier.size(size).graphicsLayer { rotationZ = rotation.value }) {
        val line = 1.5.dp.toPx()
        val radius = (this.size.minDimension - line).coerceAtLeast(0f) / 2f
        drawCircle(color.copy(alpha = color.alpha * 0.3f), radius, style = Stroke(line))
        drawArc(
            color = color,
            startAngle = 0f,
            sweepAngle = 360f * 0.28f,
            useCenter = false,
            topLeft = Offset(line / 2f, line / 2f),
            size = Size(radius * 2f, radius * 2f),
            style = Stroke(line, cap = StrokeCap.Round),
        )
    }
}

/** Thin fading sweep arc used for loading indicators. */
@Composable
internal fun DeliveryLoadingMark(
    size: Int = 22,
    color: Color = sbColors().brand,
    modifier: Modifier = Modifier,
) {
    val rotation = ringRotation()
    Canvas(modifier.size(size.dp).progressSemantics().graphicsLayer { rotationZ = rotation.value }) {
        val unit = this.size.minDimension / 24f
        val radius = 9f * unit
        val brush = Brush.sweepGradient(
            0f to color.copy(alpha = 0f),
            0.08f to color.copy(alpha = 0f),
            0.24f to color.copy(alpha = color.alpha * 0.2f),
            0.62f to color.copy(alpha = color.alpha * 0.7f),
            1f to color,
            center = center,
        )
        rotate(-90f) {
            drawArc(
                brush = brush,
                startAngle = 28.8f,
                sweepAngle = 331.2f,
                useCenter = false,
                topLeft = center - Offset(radius, radius),
                size = Size(radius * 2f, radius * 2f),
                style = Stroke(1.8f * unit, cap = StrokeCap.Round),
            )
        }
    }
}

@Composable
internal fun TickMark(size: Dp = 13.dp, stroke: Dp = 2.2.dp, color: Color = sbColors().brandFg) {
    Canvas(Modifier.size(size)) {
        val unit = this.size.minDimension / 24f
        val path = Path().apply {
            moveTo(4f * unit, 12f * unit)
            lineTo(9f * unit, 17f * unit)
            lineTo(20f * unit, 6f * unit)
        }
        drawPath(path, color, style = Stroke(width = stroke.toPx(), cap = StrokeCap.Round, join = StrokeJoin.Round))
    }
}

// ---------------------------------------------------------------------------
// UpwardPanel
// ---------------------------------------------------------------------------

@Composable
internal fun UpwardPanel(
    expanded: Boolean,
    dismiss: () -> Unit,
    modifier: Modifier = Modifier,
    content: @Composable () -> Unit,
) {
    var anchor by remember { mutableStateOf(IntRect.Zero) }
    val density = LocalDensity.current
    Box(
        modifier
            .height(36.dp)
            .onGloballyPositioned { anchor = it.boundsInWindow().roundToIntRect() },
    ) {
        if (!expanded || anchor.width == 0) content()
    }
    BackHandler(expanded, dismiss)
    if (expanded && anchor.width > 0) {
        val position = remember(anchor) {
            object : PopupPositionProvider {
                override fun calculatePosition(
                    anchorBounds: IntRect,
                    windowSize: IntSize,
                    layoutDirection: LayoutDirection,
                    popupContentSize: IntSize,
                ): IntOffset = IntOffset(
                    anchor.left.coerceIn(0, (windowSize.width - popupContentSize.width).coerceAtLeast(0)),
                    (anchor.bottom - popupContentSize.height).coerceAtLeast(0),
                )
            }
        }
        Popup(
            popupPositionProvider = position,
            onDismissRequest = dismiss,
            properties = PopupProperties(
                focusable = false,
                dismissOnClickOutside = false,
                clippingEnabled = false,
            ),
        ) {
            Box(Modifier.width(with(density) { anchor.width.toDp() })) {
                content()
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Non-blocking Floating Toast (1:1 with .toast in android-v2-design-demo.html)
// ---------------------------------------------------------------------------

enum class SbToastKind(val millis: Long) {
    Success(2_500L),
    Error(4_200L),
    Information(2_600L),
    Warning(3_500L),
}

data class SbToast(
    val id: Long = System.nanoTime(),
    val text: String,
    val kind: SbToastKind = SbToastKind.Information,
    val showsClose: Boolean = true,
)

@Composable
fun SbToastOverlay(
    toast: SbToast?,
    onDismiss: (Long) -> Unit,
    bottomPadding: Dp = 74.dp,
) {
    var shown by remember { mutableStateOf<SbToast?>(null) }
    if (toast != null) shown = toast
    LaunchedEffect(toast?.id) {
        val current = toast ?: return@LaunchedEffect
        delay(current.kind.millis)
        onDismiss(current.id)
    }
    // P2-R1-12: Bottom-anchored 74dp above navigation bar, sliding smoothly upward from bottom
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .navigationBarsPadding()
            .padding(bottom = bottomPadding, start = 16.dp, end = 16.dp),
        contentAlignment = Alignment.BottomCenter,
    ) {
        AnimatedVisibility(
            visible = toast != null,
            enter = slideInVertically(tween(180)) { it } + fadeIn(tween(180)),
            exit = slideOutVertically(tween(180)) { it } + fadeOut(tween(180)),
        ) {
            shown?.let { message ->
                SbToastCapsule(message) { onDismiss(message.id) }
            }
        }
    }
}

@Composable
private fun SbToastCapsule(toast: SbToast, dismiss: () -> Unit) {
    val sb = sbColors()
    val shape = RoundedCornerShape(8.dp)
    val dotColor = when (toast.kind) {
        SbToastKind.Success -> sb.good
        SbToastKind.Error -> sb.bad
        SbToastKind.Warning -> sb.caution
        SbToastKind.Information -> sb.brand
    }
    val borderColor = when (toast.kind) {
        SbToastKind.Error -> sb.bad
        else -> sb.brand
    }
    Surface(
        modifier = Modifier
            .widthIn(max = 380.dp)
            .defaultMinSize(minHeight = 44.dp)
            .semantics { liveRegion = LiveRegionMode.Polite },
        shape = shape,
        color = sb.floating,
        border = BorderStroke(1.dp, borderColor),
        shadowElevation = 6.dp,
    ) {
        Row(
            modifier = Modifier.padding(start = 13.dp, end = if (toast.showsClose) 4.dp else 13.dp, top = 8.dp, bottom = 8.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            SbStatusDot(color = dotColor, size = 7.dp)
            Text(
                text = toast.text,
                modifier = Modifier.weight(1f, fill = false),
                fontSize = 13.sp,
                lineHeight = 18.sp,
                fontWeight = FontWeight.Medium,
                color = sb.text,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            if (toast.showsClose) {
                IconButton(onClick = dismiss, modifier = Modifier.size(34.dp)) {
                    Icon(Icons.Rounded.Close, contentDescription = "关闭提示", modifier = Modifier.size(15.dp), tint = sb.textMuted)
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Sheet, InsetCard, Section, SettingsCardRow, OptionLine (SB v7.2 Hairlines)
// ---------------------------------------------------------------------------

@Composable
private fun SheetHandle() {
    val sb = sbColors()
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .padding(top = 8.dp, bottom = 4.dp),
        contentAlignment = Alignment.Center,
    ) {
        Box(
            modifier = Modifier
                .width(36.dp)
                .height(4.dp)
                .clip(RoundedCornerShape(2.dp))
                .background(sb.lineStrong),
        )
    }
}

@Composable
internal fun SbSheet(
    dismiss: () -> Unit,
    containerColor: Color = sbColors().floating,
    canDismiss: Boolean = true,
    cornerRadius: Dp = 18.dp,
    content: @Composable ColumnScope.() -> Unit,
) {
    val sb = sbColors()
    // P2-R1-07: Max height 78% of screen height + 1dp top hairline border matching Demo `.sheet`
    val maxHeight = (LocalConfiguration.current.screenHeightDp * 0.78f).dp
    ModalBottomSheet(
        onDismissRequest = { if (canDismiss) dismiss() },
        containerColor = containerColor,
        scrimColor = sb.scrim,
        tonalElevation = 0.dp,
        shape = RoundedCornerShape(topStart = cornerRadius, topEnd = cornerRadius),
        sheetState = rememberModalBottomSheetState(
            skipPartiallyExpanded = true,
            confirmValueChange = { it != SheetValue.Hidden || canDismiss },
        ),
        dragHandle = {
            Column(Modifier.fillMaxWidth()) {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(1.dp)
                        .background(sb.lineStrong),
                )
                SheetHandle()
            }
        },
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(max = maxHeight),
            content = content,
        )
    }
}

@Composable
internal fun SheetHeader(
    title: String,
    subtitle: String? = null,
    dismiss: () -> Unit,
    enabled: Boolean = true,
    action: (@Composable () -> Unit)? = null,
) {
    val sb = sbColors()
    Column(Modifier.fillMaxWidth()) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(start = 16.dp, end = 12.dp, top = 6.dp, bottom = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(
                    text = title,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    fontSize = 15.5.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = sb.text,
                )
                if (!subtitle.isNullOrBlank()) {
                    Text(
                        text = subtitle,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                        fontSize = 11.5.sp,
                        color = sb.textMuted,
                    )
                }
            }
            action?.invoke()
            IconButton(onClick = dismiss, enabled = enabled, modifier = Modifier.size(34.dp)) {
                Icon(Icons.Rounded.Close, contentDescription = "关闭", modifier = Modifier.size(18.dp), tint = sb.textMuted)
            }
        }
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(1.dp)
                .background(sb.line),
        )
    }
}

@Composable
internal fun InsetCard(
    modifier: Modifier = Modifier,
    radius: Int = 12,
    containerColor: Color? = null,
    borderColor: Color? = null,
    content: @Composable ColumnScope.() -> Unit,
) {
    val sb = sbColors()
    Surface(
        modifier = modifier.fillMaxWidth(),
        color = containerColor ?: sb.panel,
        shape = RoundedCornerShape(radius.dp),
        border = BorderStroke(1.dp, borderColor ?: sb.line),
    ) {
        Column(content = content)
    }
}

@Composable
internal fun SectionLabel(
    title: String,
    trailing: String? = null,
    top: Int = 14,
) {
    val sb = sbColors()
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(top = top.dp, start = 4.dp, end = 4.dp, bottom = 6.dp),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            text = title,
            color = sb.textFaint,
            fontSize = 11.5.sp,
            fontWeight = FontWeight.SemiBold,
        )
        if (!trailing.isNullOrBlank()) {
            Text(
                text = trailing,
                color = sb.textFaint,
                fontSize = 11.sp,
                fontFamily = FontFamily.Monospace,
            )
        }
    }
}

@Composable
internal fun SettingsCardRow(
    icon: ImageVector,
    title: String,
    subtitle: String? = null,
    enabled: Boolean = true,
    titleColor: Color = sbColors().text,
    leading: (@Composable () -> Unit)? = null,
    trailing: @Composable RowScope.() -> Unit = {},
    action: (() -> Unit)? = null,
) {
    val sb = sbColors()
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 56.dp)
            .then(if (action != null) Modifier.clickable(enabled = enabled, onClick = action) else Modifier)
            .padding(horizontal = 14.dp, vertical = 11.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Box(Modifier.width(24.dp), contentAlignment = Alignment.Center) {
            if (leading != null) leading() else Icon(icon, contentDescription = null, modifier = Modifier.size(20.dp), tint = titleColor)
        }
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
            Text(
                text = title,
                fontSize = 14.5.sp,
                fontWeight = FontWeight.Medium,
                color = titleColor,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            if (!subtitle.isNullOrBlank()) {
                Text(
                    text = subtitle,
                    fontSize = 12.sp,
                    lineHeight = 16.sp,
                    color = sb.textMuted,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        trailing()
    }
}

@Composable
internal fun OptionLine(
    title: String,
    detail: String? = null,
    enabled: Boolean = true,
    leading: (@Composable () -> Unit)? = null,
    trailing: (@Composable () -> Unit)? = null,
    action: (() -> Unit)? = null,
) {
    val sb = sbColors()
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .then(if (action != null) Modifier.clickable(enabled = enabled, onClick = action) else Modifier)
            .heightIn(min = 50.dp)
            .padding(horizontal = 14.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        leading?.invoke()
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(
                text = title,
                fontSize = 14.5.sp,
                lineHeight = 20.sp,
                color = if (enabled) sb.text else sb.textFaint,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            if (!detail.isNullOrBlank()) {
                Text(
                    text = detail,
                    fontSize = 12.sp,
                    lineHeight = 16.sp,
                    color = sb.textMuted,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        if (trailing != null) {
            trailing()
        } else if (action != null) {
            Icon(
                Icons.AutoMirrored.Rounded.KeyboardArrowRight,
                contentDescription = null,
                modifier = Modifier.size(18.dp),
                tint = sb.textFaint,
            )
        }
    }
}

// ---------------------------------------------------------------------------
// Press shade, time formatting, and search highlighting
// ---------------------------------------------------------------------------

@Composable
internal fun Modifier.pressShade(interaction: MutableInteractionSource): Modifier {
    val pressed by interaction.collectIsPressedAsState()
    val overlay = if (sbIsDark()) Color.White.copy(alpha = 0.04f) else Color.Black.copy(alpha = 0.04f)
    return drawWithContent {
        drawContent()
        if (pressed) drawRect(overlay)
    }
}

@Composable
internal fun highlightedText(text: String, phrase: String): AnnotatedString {
    val accent = sbColors().accentInk
    val terms = phrase.trim().split(Regex("\\s+")).filter { it.isNotEmpty() }
    if (terms.isEmpty() || text.isEmpty()) return AnnotatedString(text)
    val lower = text.lowercase(Locale.ROOT)
    val ranges = mutableListOf<IntRange>()
    for (term in terms) {
        val needle = term.lowercase(Locale.ROOT)
        var start = 0
        while (true) {
            val idx = lower.indexOf(needle, start)
            if (idx < 0) break
            ranges.add(idx until (idx + needle.length))
            start = idx + needle.length
        }
    }
    if (ranges.isEmpty()) return AnnotatedString(text)
    val merged = mutableListOf<IntRange>()
    for (r in ranges.sortedBy { it.first }) {
        val last = merged.lastOrNull()
        if (last == null || r.first > last.last + 1) merged.add(r)
        else merged[merged.lastIndex] = last.first..maxOf(last.last, r.last)
    }
    return buildAnnotatedString {
        var pos = 0
        for (r in merged) {
            if (r.first > pos) append(text.substring(pos, r.first))
            withStyle(SpanStyle(color = accent, fontWeight = FontWeight.SemiBold)) {
                append(text.substring(r.first, r.last + 1))
            }
            pos = r.last + 1
        }
        if (pos < text.length) append(text.substring(pos))
    }
}

internal fun formatRelativeTime(atMs: Long, fallback: String = ""): String {
    if (atMs <= 0L) return fallback
    val now = System.currentTimeMillis()
    val diffSec = maxOf(0L, (now - atMs) / 1000L)
    if (diffSec < 60L) return "刚刚"
    if (diffSec < 3_600L) return "${diffSec / 60L} 分钟前"
    val locale = Locale.getDefault()
    val day = Calendar.getInstance().apply { timeInMillis = atMs }
    val today = Calendar.getInstance()
    if (day.get(Calendar.YEAR) == today.get(Calendar.YEAR) &&
        day.get(Calendar.DAY_OF_YEAR) == today.get(Calendar.DAY_OF_YEAR)
    ) {
        return DateFormat.getTimeInstance(DateFormat.SHORT, locale).format(Date(atMs))
    }
    today.add(Calendar.DAY_OF_YEAR, -1)
    if (day.get(Calendar.YEAR) == today.get(Calendar.YEAR) &&
        day.get(Calendar.DAY_OF_YEAR) == today.get(Calendar.DAY_OF_YEAR)
    ) {
        return "昨天"
    }
    return SimpleDateFormat("M月d日", locale).format(Date(atMs))
}

internal fun formatDrawerTime(atMs: Long): String {
    if (atMs <= 0L) return ""
    val seconds = maxOf(0L, (System.currentTimeMillis() - atMs) / 1000L)
    return when {
        seconds < 60L -> "刚刚"
        seconds < 3_600L -> "${seconds / 60L}分"
        seconds < 86_400L -> "${seconds / 3_600L}时"
        seconds < 172_800L -> "昨天"
        else -> SimpleDateFormat("M/d", Locale.getDefault()).format(Date(atMs))
    }
}

internal fun formatDurationZh(ms: Long): String {
    val totalSeconds = maxOf(1L, ms / 1000L)
    val minutes = totalSeconds / 60L
    val seconds = totalSeconds % 60L
    return when {
        minutes == 0L -> "${seconds}秒"
        seconds == 0L -> "${minutes}分"
        else -> "${minutes}分${seconds}秒"
    }
}

internal fun formatByteSize(bytes: Long): String = when {
    bytes < 1024L -> "$bytes B"
    bytes < 1024L * 1024L -> String.format(Locale.US, "%.1f KB", bytes / 1024.0)
    else -> String.format(Locale.US, "%.2f MB", bytes / (1024.0 * 1024.0))
}
