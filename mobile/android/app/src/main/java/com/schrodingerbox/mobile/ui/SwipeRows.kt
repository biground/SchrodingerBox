package com.schrodingerbox.mobile.ui

import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.LinearOutSlowInEasing
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.wrapContentHeight
import androidx.compose.foundation.layout.wrapContentWidth
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.PushPin
import androidx.compose.material.icons.rounded.StopCircle
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.schrodingerbox.mobile.data.RemoteThreadSummary
import com.schrodingerbox.mobile.ui.theme.sbColors
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.roundToInt

/** Restrained SB v7.2 swipe action colors. */
internal object SwipeColors {
    val complete = Color(0xFF1D5940)
    val read = Color(0xFF2F5080)
    val accent = Color(0xFF77400D)
    val delete = Color(0xFF90342E)
}

internal data class RevealAction(
    val title: String,
    val icon: ImageVector,
    val color: Color,
    val enabled: Boolean = true,
    val perform: () -> Unit,
)

internal fun swipeDestination(
    start: Float,
    offset: Float,
    velocity: Float,
    unit: Float,
    trailing: Float,
    dp: Float,
): Float {
    val travel = offset - start
    if (start < 0f && (travel > 18f * dp || (travel > 4f * dp && velocity > 180f * dp))) return 0f
    if (start > 0f && (travel < -18f * dp || (travel < -4f * dp && velocity < -180f * dp))) return 0f
    if (offset > unit / 2f) return unit
    if (offset < -55f * dp) return -trailing
    return 0f
}

/**
 * 1:1 port of dudu SwipeRevealRow: smooth horizontal swipe revealing trailing actions
 * and optional leading full-swipe action.
 */
@Composable
internal fun SwipeRevealRow(
    leading: RevealAction?,
    trailing: List<RevealAction>,
    enabled: Boolean,
    revealed: Boolean? = null,
    onReveal: (Boolean) -> Unit = {},
    content: @Composable (close: () -> Boolean) -> Unit,
) {
    val density = LocalDensity.current
    val dp = density.density
    val unit = 84f * dp
    val trailingWidth = unit * trailing.size
    val scope = rememberCoroutineScope()
    val offset = remember { Animatable(0f) }
    val collapse = remember { Animatable(0f) }
    val word = remember { Animatable(1f) }
    var width by remember { mutableIntStateOf(0) }
    var height by remember { mutableIntStateOf(0) }
    var start by remember { mutableFloatStateOf(0f) }
    var drag by remember { mutableStateOf<Float?>(null) }
    var completing by remember { mutableStateOf(false) }
    val free = rememberUpdatedState(enabled)
    val displayed = drag ?: offset.value
    val armed = completing || (leading != null && start >= 0f && width > 0 && displayed >= width * 2f / 3f)
    val toEdge by animateFloatAsState(
        targetValue = if (armed) 1f else 0f,
        animationSpec = tween(200, easing = LinearOutSlowInEasing),
        label = "swipe-armed",
    )

    fun close(): Boolean {
        val wasOpen = displayed != 0f
        if (wasOpen && !completing) {
            onReveal(false)
            scope.launch { offset.animateTo(0f, tween(220, easing = FastOutSlowInEasing)) }
        }
        return wasOpen
    }

    suspend fun finish() {
        val action = leading ?: return
        if (completing || !free.value || width == 0) return
        completing = true
        onReveal(false)
        offset.animateTo(width.toFloat(), tween(180, easing = LinearOutSlowInEasing))
        word.animateTo(0f, tween(60, easing = LinearOutSlowInEasing))
        collapse.animateTo(1f, tween(220, easing = FastOutSlowInEasing))
        action.perform()
        withTimeoutOrNull(400) { snapshotFlow { free.value }.first { !it } }
        offset.snapTo(0f)
        collapse.snapTo(0f)
        word.snapTo(1f)
        completing = false
    }

    LaunchedEffect(revealed) {
        if (revealed == false && !completing && drag == null && offset.value != 0f) {
            offset.animateTo(0f, tween(220, easing = FastOutSlowInEasing))
        }
    }

    LaunchedEffect(enabled) {
        if (!enabled && !completing && offset.value != 0f) {
            drag = null
            onReveal(false)
            offset.animateTo(0f, tween(220, easing = FastOutSlowInEasing))
        }
    }

    Box(
        Modifier
            .fillMaxWidth()
            .then(
                if (completing && height > 0) {
                    Modifier.height(with(density) { (height * (1f - collapse.value)).toDp() })
                } else {
                    Modifier
                }
            )
            .clipToBounds()
            .onSizeChanged { width = it.width }
            .semantics {
                if (enabled) {
                    customActions = (listOfNotNull(leading) + trailing)
                        .filter { it.enabled }
                        .map { action -> CustomAccessibilityAction(action.title) { action.perform(); true } }
                }
            },
    ) {
        if (displayed > 0f && leading != null) {
            Box(Modifier.matchParentSize()) {
                Box(
                    Modifier
                        .fillMaxHeight()
                        .width(with(density) { displayed.toDp() })
                        .clipToBounds(),
                ) {
                    Box(
                        Modifier
                            .fillMaxHeight()
                            .wrapContentWidth(Alignment.Start, unbounded = true)
                            .width(with(density) { max(unit, displayed).toDp() })
                            .background(leading.color.copy(alpha = 1f - collapse.value))
                            .clickable(enabled = enabled && !completing) { scope.launch { finish() } },
                    ) {
                        RevealBlock(
                            action = leading,
                            modifier = Modifier
                                .width(84.dp)
                                .fillMaxHeight()
                                .offset { IntOffset((toEdge * max(0f, displayed - unit)).roundToInt(), 0) }
                                .alpha(word.value),
                        )
                    }
                }
            }
        } else if (displayed < 0f && trailing.isNotEmpty()) {
            Box(Modifier.matchParentSize()) {
                Box(
                    Modifier
                        .align(Alignment.CenterEnd)
                        .fillMaxHeight()
                        .width(with(density) { (-displayed).toDp() })
                        .clipToBounds(),
                ) {
                    Row(Modifier.fillMaxHeight().wrapContentWidth(Alignment.End, unbounded = true)) {
                        trailing.forEach { action ->
                            RevealBlock(
                                action = action,
                                modifier = Modifier
                                    .width(84.dp)
                                    .fillMaxHeight()
                                    .background(action.color)
                                    .clickable(enabled = enabled && action.enabled) {
                                        close()
                                        action.perform()
                                    },
                            )
                        }
                    }
                }
            }
        }

        Box(
            Modifier
                .wrapContentHeight(Alignment.CenterVertically, unbounded = true)
                .onSizeChanged { if (!completing) height = it.height }
                .offset { IntOffset(displayed.roundToInt(), 0) }
                .draggable(
                    state = rememberDraggableState { delta ->
                        val next = ((drag ?: offset.value) + delta)
                            .coerceIn(-trailingWidth, if (leading != null) width.toFloat() else 0f)
                        drag = next
                        if (abs(next) > 8f * dp && revealed == false) onReveal(true)
                    },
                    orientation = Orientation.Horizontal,
                    enabled = enabled && !completing && (leading != null || trailing.isNotEmpty()),
                    onDragStarted = {
                        offset.stop()
                        start = offset.value
                        drag = offset.value
                    },
                    onDragStopped = { velocity ->
                        val end = drag ?: offset.value
                        offset.snapTo(end)
                        drag = null
                        if (leading != null && start >= 0f && width > 0 && end >= width * 2f / 3f) {
                            scope.launch { finish() }
                        } else {
                            val target = swipeDestination(start, end, velocity, unit, trailingWidth, dp)
                            onReveal(target != 0f)
                            offset.animateTo(target, tween(220, easing = FastOutSlowInEasing))
                        }
                    },
                ),
        ) {
            content(::close)
        }
    }
}

@Composable
private fun RevealBlock(action: RevealAction, modifier: Modifier) {
    val fg = sbColors().brandFg
    Column(
        modifier = modifier,
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        Icon(action.icon, contentDescription = action.title, modifier = Modifier.size(20.dp), tint = fg)
        Spacer(Modifier.height(4.dp))
        Text(action.title, fontSize = 13.sp, lineHeight = 16.sp, color = fg, maxLines = 1)
    }
}

/** Board conversation row swipe wrapper matching dudu HomeSwipeRow.kt. */
@Composable
internal fun HomeSwipeRow(
    thread: RemoteThreadSummary,
    pinned: Boolean,
    enabled: Boolean,
    onPinToggle: () -> Unit,
    onStop: (() -> Unit)? = null,
    revealed: Boolean,
    onReveal: (Boolean) -> Unit,
    content: @Composable (() -> Boolean) -> Unit,
) {
    val sb = sbColors()
    val trailing = buildList {
        if (thread.state.isRunning && onStop != null) {
            add(RevealAction("停止", Icons.Rounded.StopCircle, sb.bad, perform = onStop))
        }
        add(
            RevealAction(
                title = if (pinned) "取消置顶" else "置顶",
                icon = Icons.Rounded.PushPin,
                color = sb.brand,
                perform = onPinToggle,
            )
        )
    }
    SwipeRevealRow(
        leading = null,
        trailing = trailing,
        enabled = enabled,
        revealed = revealed,
        onReveal = onReveal,
        content = content,
    )
}

internal data class RowSwipeAction(
    val title: String,
    val icon: ImageVector,
    val color: Color,
    val perform: () -> Unit,
)

/** 1:1 port of dudu SwipeMenuRow for computer list deletion. */
@Composable
internal fun SwipeMenuRow(
    actions: List<RowSwipeAction>,
    enabled: Boolean,
    revealed: Boolean,
    onReveal: (Boolean) -> Unit,
    content: @Composable (close: () -> Boolean) -> Unit,
) {
    if (actions.isEmpty()) {
        content { false }
        return
    }
    val unit = with(LocalDensity.current) { 76.dp.toPx() }
    val offset = remember { Animatable(0f) }
    val scope = rememberCoroutineScope()
    var drag by remember { mutableStateOf<Float?>(null) }

    LaunchedEffect(revealed, unit, actions.size) {
        offset.animateTo(if (revealed) -unit * actions.size else 0f, tween(180))
    }

    fun close(): Boolean {
        val wasOpen = revealed || offset.value < -1f
        if (wasOpen) {
            onReveal(false)
            scope.launch { offset.animateTo(0f, tween(180)) }
        }
        return wasOpen
    }

    Box(
        Modifier
            .fillMaxWidth()
            .height(IntrinsicSize.Min)
            .clipToBounds()
            .semantics {
                if (enabled) {
                    customActions = actions.map { action ->
                        CustomAccessibilityAction(action.title) { close(); action.perform(); true }
                    }
                }
            },
    ) {
        if ((drag ?: offset.value) < 0f) {
            Row(Modifier.align(Alignment.CenterEnd).fillMaxHeight()) {
                actions.forEach { action ->
                    Surface(
                        onClick = { close(); action.perform() },
                        enabled = enabled,
                        color = action.color,
                        modifier = Modifier.width(76.dp).fillMaxHeight(),
                    ) {
                        val fg = sbColors().brandFg
                        Column(
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.Center,
                        ) {
                            Icon(action.icon, contentDescription = action.title, modifier = Modifier.size(19.dp), tint = fg)
                            Spacer(Modifier.height(5.dp))
                            Text(action.title, color = fg, fontSize = 12.sp)
                        }
                    }
                }
            }
        }
        Box(
            Modifier
                .offset { IntOffset((drag ?: offset.value).roundToInt(), 0) }
                .draggable(
                    state = rememberDraggableState { delta ->
                        drag = ((drag ?: offset.value) + delta).coerceIn(-unit * actions.size, 0f)
                    },
                    orientation = Orientation.Horizontal,
                    enabled = enabled,
                    onDragStarted = {
                        offset.stop()
                        drag = offset.value
                    },
                    onDragStopped = {
                        val end = drag ?: offset.value
                        offset.snapTo(end)
                        drag = null
                        val open = end < -unit * 0.45f
                        onReveal(open)
                        offset.animateTo(if (open) -unit * actions.size else 0f, tween(180))
                    },
                ),
        ) {
            content(::close)
        }
    }
}
