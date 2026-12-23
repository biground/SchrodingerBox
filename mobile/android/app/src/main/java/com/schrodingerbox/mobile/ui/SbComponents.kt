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
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.requiredHeight
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.progressSemantics
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material3.BottomSheetDefaults
import androidx.compose.material3.CenterAlignedTopAppBar
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.SheetValue
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.State
import androidx.compose.runtime.LaunchedEffect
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
import androidx.compose.ui.draw.shadow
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
import com.schrodingerbox.mobile.data.RemoteThreadSummary
import com.schrodingerbox.mobile.data.ThreadRunState
import com.schrodingerbox.mobile.ui.theme.SbStyle
import com.schrodingerbox.mobile.ui.theme.chatSecondary
import kotlinx.coroutines.delay
import java.text.DateFormat
import java.text.SimpleDateFormat
import java.util.Calendar
import java.util.Date
import java.util.Locale
import kotlin.math.sqrt

// ---------------------------------------------------------------------------
// 12-tone letter avatar system (1:1 parity with dudu ConnectorAvatar & Models)
// ---------------------------------------------------------------------------

internal val avatarTones = listOf(
    0xFFE8F0FE to 0xFF2F5FD0,
    0xFFE6F4EA to 0xFF177A3C,
    0xFFFDF1D6 to 0xFF8A5300,
    0xFFFCE8EC to 0xFFB3294A,
    0xFFEEE9FD to 0xFF5B3FC4,
    0xFFE0F4F3 to 0xFF0F766E,
    0xFFECEEF1 to 0xFF4B5563,
    0xFFE0F2FB to 0xFF0B6A94,
    0xFFFDE9DC to 0xFFA4410B,
    0xFFEDF5D6 to 0xFF4F6B0A,
    0xFFFBE6F5 to 0xFFA0198A,
    0xFFF3EBE3 to 0xFF6B4F3A,
)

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
    return (hash % avatarTones.size).toInt()
}

@Composable
internal fun TitleTile(title: String, size: Int) {
    val tone = avatarTones[avatarToneIndex(title)]
    Box(
        modifier = Modifier
            .size(size.dp)
            .clip(RoundedCornerShape((size / 4f).dp))
            .background(Color(tone.first)),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text = avatarInitials(title),
            fontSize = (size * 0.37f).sp,
            fontWeight = FontWeight.Medium,
            color = Color(tone.second),
            maxLines = 1,
        )
    }
}

@Composable
internal fun TitleAvatar(thread: RemoteThreadSummary, size: Int) {
    val statusKind = when {
        thread.state.isRunning -> "processing"
        thread.pendingInteractionCount > 0 || thread.state is ThreadRunState.NeedsAttention -> "unread"
        else -> "idle"
    }
    Box(Modifier.size(size.dp)) {
        TitleTile(thread.title, size)
        AvatarStatus(state = statusKind, size = size, roundedSquare = true)
    }
}

@Composable
internal fun BoxScope.AvatarStatus(state: String, size: Int, roundedSquare: Boolean = false) {
    if (state != "processing" && state != "unread") return
    val mark = maxOf(6f, size * 13f / 49f)
    val center = size / 2f + (size / 2f - 0.5f) / sqrt(2f)
    val x = if (roundedSquare) size - 2f else center
    val y = if (roundedSquare) 2f else size - center
    val haloColor = MaterialTheme.colorScheme.surface
    Box(
        Modifier
            .align(Alignment.TopStart)
            .offset(x = (x - mark / 2f).dp, y = (y - mark / 2f).dp)
            .size(mark.dp),
    ) {
        Canvas(Modifier.fillMaxSize()) {
            drawCircle(
                color = haloColor,
                radius = this.size.minDimension / 2f + maxOf(1f, size * 1.6f / 49f).dp.toPx(),
            )
            if (state == "unread") {
                drawCircle(color = SbStyle.DangerRed)
            }
        }
        if (state == "processing") {
            WorkingMark(mark.dp)
        }
    }
}

// ---------------------------------------------------------------------------
// Agent Marks (SB harnesses: Codex / Pi / Agy / Claude)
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
        key.contains("claude") ->
            SbAgentMark("Claude", R.drawable.agent_claude, inkTint = false)
        else -> null
    }
}

internal fun harnessDisplayName(harness: String?): String =
    resolveAgentMark(harness)?.displayName ?: harness?.takeIf { it.isNotBlank() } ?: "Agent"

@Composable
internal fun AgentLogo(harness: String?, size: Int = 20) {
    val mark = resolveAgentMark(harness)
    val dark = isSystemInDarkTheme()
    if (mark != null) {
        Image(
            painter = painterResource(mark.drawable),
            contentDescription = mark.displayName,
            modifier = Modifier.size(size.dp),
            colorFilter = if (mark.inkTint) {
                ColorFilter.tint(if (dark) MaterialTheme.colorScheme.onSurface else Color(0xFF17181B))
            } else {
                null
            },
        )
    } else {
        Box(
            modifier = Modifier
                .size(size.dp)
                .background(MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.15f), CircleShape),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = harnessDisplayName(harness).take(1).uppercase(Locale.ROOT),
                fontSize = (size * 0.55f).sp,
                fontWeight = FontWeight.SemiBold,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

@Composable
internal fun AgentAvatar(harness: String?, state: String, size: Int = 20) {
    Box(Modifier.size(size.dp), contentAlignment = Alignment.Center) {
        AgentLogo(harness, (size * 0.9f).toInt())
        AvatarStatus(state = state, size = size, roundedSquare = false)
    }
}

// ---------------------------------------------------------------------------
// Progress & Running Marks (1:1 parity with ProgressMarks.kt & RunningMark.kt)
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
internal fun WorkingMark(size: Dp, color: Color = MaterialTheme.colorScheme.onSurfaceVariant) {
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
    color: Color = MaterialTheme.colorScheme.onSurfaceVariant,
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
internal fun TickMark(size: Dp = 13.dp, stroke: Dp = 2.2.dp, color: Color = Color.White) {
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
// UpwardPanel (1:1 parity with UpwardPanel.kt)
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
            .height(44.dp)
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
// Toast Overlay (1:1 parity with DuduToast.kt)
// ---------------------------------------------------------------------------

enum class SbToastKind(val millis: Long) {
    Success(2_400L),
    Error(4_200L),
    Information(2_800L),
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
    topPadding: Dp = 10.dp,
) {
    var shown by remember { mutableStateOf<SbToast?>(null) }
    if (toast != null) shown = toast
    LaunchedEffect(toast?.id) {
        val current = toast ?: return@LaunchedEffect
        delay(current.kind.millis)
        onDismiss(current.id)
    }
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .padding(top = topPadding, start = 16.dp, end = 16.dp),
        contentAlignment = Alignment.TopCenter,
    ) {
        AnimatedVisibility(
            visible = toast != null,
            enter = slideInVertically(tween(250)) { -it } + fadeIn(tween(250)),
            exit = slideOutVertically(tween(250)) { -it } + fadeOut(tween(250)),
        ) {
            shown?.let { message ->
                SbToastCapsule(message) { onDismiss(message.id) }
            }
        }
    }
}

@Composable
private fun SbToastCapsule(toast: SbToast, dismiss: () -> Unit) {
    val shape = RoundedCornerShape(26.dp)
    val ink = MaterialTheme.colorScheme.onSurface
    Row(
        modifier = Modifier
            .widthIn(max = 360.dp)
            .defaultMinSize(minHeight = 54.dp)
            .shadow(8.dp, shape, ambientColor = Color.Black.copy(alpha = 0.08f), spotColor = Color.Black.copy(alpha = 0.08f))
            .background(MaterialTheme.colorScheme.background.copy(alpha = 0.97f), shape)
            .border(0.5.dp, ink.copy(alpha = 0.08f), shape)
            .padding(start = 16.dp, end = if (toast.showsClose) 4.dp else 18.dp, top = 5.dp, bottom = 5.dp)
            .semantics { liveRegion = LiveRegionMode.Polite },
        horizontalArrangement = Arrangement.spacedBy(10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(
            modifier = Modifier
                .size(20.dp)
                .background(if (toast.kind == SbToastKind.Error) SbStyle.DangerRed else ink, CircleShape),
            contentAlignment = Alignment.Center,
        ) {
            when (toast.kind) {
                SbToastKind.Success -> Icon(
                    Icons.Rounded.Check,
                    contentDescription = null,
                    modifier = Modifier.size(13.dp),
                    tint = MaterialTheme.colorScheme.background,
                )
                SbToastKind.Error -> Icon(
                    Icons.Rounded.Close,
                    contentDescription = null,
                    modifier = Modifier.size(12.dp),
                    tint = Color.White,
                )
                SbToastKind.Information -> Text(
                    "i",
                    fontSize = 13.sp,
                    fontWeight = FontWeight.Bold,
                    color = MaterialTheme.colorScheme.background,
                )
                SbToastKind.Warning -> Text(
                    "!",
                    fontSize = 13.sp,
                    fontWeight = FontWeight.Bold,
                    color = MaterialTheme.colorScheme.background,
                )
            }
        }
        Text(
            text = toast.text,
            modifier = Modifier.weight(1f, fill = false),
            fontSize = 15.sp,
            fontWeight = FontWeight.Medium,
            color = ink,
            maxLines = 2,
            overflow = TextOverflow.Ellipsis,
        )
        if (toast.showsClose) {
            IconButton(onClick = dismiss, modifier = Modifier.size(44.dp)) {
                Icon(Icons.Rounded.Close, contentDescription = "关闭提示", modifier = Modifier.size(16.dp), tint = chatSecondary())
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Sheet, InsetCard, Section, SettingsCardRow, Line (1:1 parity with FeatureKit)
// ---------------------------------------------------------------------------

@Composable
private fun SheetHandle() {
    Box(Modifier.height(24.dp), contentAlignment = Alignment.Center) {
        Box(Modifier.requiredHeight(48.dp)) { BottomSheetDefaults.DragHandle() }
    }
}

@Composable
internal fun SbSheet(
    dismiss: () -> Unit,
    containerColor: Color = MaterialTheme.colorScheme.surfaceContainer,
    canDismiss: Boolean = true,
    cornerRadius: Dp = 28.dp,
    content: @Composable ColumnScope.() -> Unit,
) {
    val maxHeight = (LocalConfiguration.current.screenHeightDp * 0.88f).dp
    ModalBottomSheet(
        onDismissRequest = { if (canDismiss) dismiss() },
        containerColor = containerColor,
        tonalElevation = 0.dp,
        shape = RoundedCornerShape(topStart = cornerRadius, topEnd = cornerRadius),
        sheetState = rememberModalBottomSheetState(
            skipPartiallyExpanded = true,
            confirmValueChange = { it != SheetValue.Hidden || canDismiss },
        ),
        dragHandle = { SheetHandle() },
    ) {
        Column(Modifier.fillMaxWidth().heightIn(max = maxHeight), content = content)
    }
}

@Composable
internal fun SheetHeader(
    title: String,
    dismiss: () -> Unit,
    enabled: Boolean = true,
    action: (@Composable () -> Unit)? = null,
) {
    CenterAlignedTopAppBar(
        title = {
            Text(
                text = title,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                fontSize = 16.sp,
                fontWeight = FontWeight.SemiBold,
            )
        },
        expandedHeight = 52.dp,
        windowInsets = WindowInsets(0),
        colors = TopAppBarDefaults.centerAlignedTopAppBarColors(containerColor = Color.Transparent),
        actions = {
            action?.invoke()
            IconButton(onClick = dismiss, enabled = enabled) {
                Icon(Icons.Rounded.Close, contentDescription = "关闭", modifier = Modifier.size(22.dp))
            }
        },
    )
}

@Composable
internal fun InsetCard(
    modifier: Modifier = Modifier,
    radius: Int = 22,
    content: @Composable ColumnScope.() -> Unit,
) {
    Surface(
        modifier = modifier.fillMaxWidth(),
        color = MaterialTheme.colorScheme.surface,
        shape = RoundedCornerShape(radius.dp),
    ) {
        Column(content = content)
    }
}

@Composable
internal fun SectionLabel(title: String, top: Int = 20) {
    Text(
        text = title,
        modifier = Modifier.padding(top = top.dp, start = 20.dp, end = 20.dp, bottom = 6.dp),
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        fontSize = 13.sp,
        fontWeight = FontWeight.Medium,
    )
}

@Composable
internal fun SettingsCardRow(
    icon: ImageVector,
    title: String,
    subtitle: String? = null,
    enabled: Boolean = true,
    titleColor: Color = MaterialTheme.colorScheme.onSurface,
    leading: (@Composable () -> Unit)? = null,
    trailing: @Composable RowScope.() -> Unit = {},
    action: (() -> Unit)? = null,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 58.dp)
            .then(if (action != null) Modifier.clickable(enabled = enabled, onClick = action) else Modifier)
            .padding(horizontal = 16.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Box(Modifier.width(28.dp), contentAlignment = Alignment.Center) {
            if (leading != null) leading() else Icon(icon, contentDescription = null, modifier = Modifier.size(22.dp), tint = titleColor)
        }
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
            Text(
                text = title,
                fontSize = 15.sp,
                fontWeight = FontWeight.Medium,
                color = titleColor,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            if (!subtitle.isNullOrBlank()) {
                Text(
                    text = subtitle,
                    fontSize = 12.sp,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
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
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .then(if (action != null) Modifier.clickable(enabled = enabled, onClick = action) else Modifier)
            .heightIn(min = 54.dp)
            .padding(horizontal = 16.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        leading?.invoke()
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
            Text(
                text = title,
                fontSize = 15.sp,
                lineHeight = 21.sp,
                color = if (enabled) MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            if (!detail.isNullOrBlank()) {
                Text(
                    text = detail,
                    fontSize = 12.sp,
                    lineHeight = 17.sp,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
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
                tint = MaterialTheme.colorScheme.onSurfaceVariant,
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
    return drawWithContent {
        drawContent()
        if (pressed) drawRect(Color.Black.copy(alpha = 0.06f))
    }
}

internal fun highlightedText(text: String, phrase: String): AnnotatedString {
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
            withStyle(SpanStyle(color = SbStyle.BrandBlue, fontWeight = FontWeight.Medium)) {
                append(text.substring(r.first, r.last + 1))
            }
            pos = r.last + 1
        }
        if (pos < text.length) append(text.substring(pos))
    }
}

internal fun formatRelativeTime(atMs: Long, fallback: String = ""): String {
    if (atMs <= 0L) return fallback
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
        seconds < 3_600L -> "${seconds / 60L}分钟"
        seconds < 86_400L -> "${seconds / 3_600L}小时"
        seconds < 172_800L -> "昨天"
        else -> SimpleDateFormat("M月d日", Locale.getDefault()).format(Date(atMs))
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
