package com.schrodingerbox.mobile.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.ChatBubbleOutline
import androidx.compose.material.icons.outlined.Computer
import androidx.compose.material.icons.outlined.Search
import androidx.compose.material.icons.outlined.Settings
import androidx.compose.material.icons.rounded.ChatBubble
import androidx.compose.material.icons.rounded.Computer
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material.icons.rounded.Settings
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.schrodingerbox.mobile.ui.theme.SbStyle

enum class SbHomeTab(val label: String) {
    Sessions("会话"),
    Hosts("主机"),
    Search("搜索"),
    Settings("设置"),
}

/**
 * 1:1 parity with dudu HomeTabBar.kt:
 * Full-width flat 56dp bar with 1dp hairline divider above, 24dp icons over 11sp labels,
 * and system navigation bar padding below.
 */
@Composable
internal fun HomeTabBar(
    selection: SbHomeTab,
    attentionCount: Int,
    offlineHostCount: Int,
    onSelect: (SbHomeTab) -> Unit,
) {
    val dark = isSystemInDarkTheme()
    val colors = MaterialTheme.colorScheme
    val idle = if (dark) colors.onSurfaceVariant else colors.onSurface

    Surface(Modifier.fillMaxWidth(), color = colors.surface) {
        Column(Modifier.navigationBarsPadding()) {
            HorizontalDivider(
                thickness = 1.dp,
                color = if (dark) colors.outlineVariant else Color(0xFFE3E4E8),
            )
            Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
                Row(
                    modifier = Modifier
                        .widthIn(max = 600.dp)
                        .fillMaxWidth()
                        .height(56.dp)
                        .selectableGroup(),
                ) {
                    SbHomeTab.entries.forEach { tab ->
                        val chosen = tab == selection
                        val iconTint = when {
                            chosen && tab == SbHomeTab.Sessions -> SbStyle.BrandBlue
                            chosen -> colors.onSurface
                            else -> idle
                        }
                        val labelColor = if (chosen) colors.onSurface else idle
                        val badgeCount = when (tab) {
                            SbHomeTab.Sessions -> attentionCount
                            SbHomeTab.Hosts -> offlineHostCount
                            else -> 0
                        }
                        val icon = when (tab) {
                            SbHomeTab.Sessions -> if (chosen) Icons.Rounded.ChatBubble else Icons.Outlined.ChatBubbleOutline
                            SbHomeTab.Hosts -> if (chosen) Icons.Rounded.Computer else Icons.Outlined.Computer
                            SbHomeTab.Search -> if (chosen) Icons.Rounded.Search else Icons.Outlined.Search
                            SbHomeTab.Settings -> if (chosen) Icons.Rounded.Settings else Icons.Outlined.Settings
                        }

                        Column(
                            modifier = Modifier
                                .weight(1f)
                                .fillMaxHeight()
                                .semantics { if (badgeCount > 0) stateDescription = badgeCount.toString() }
                                .selectable(
                                    selected = chosen,
                                    interactionSource = remember { MutableInteractionSource() },
                                    indication = null,
                                    role = Role.Tab,
                                    onClick = { onSelect(tab) },
                                ),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.Center,
                        ) {
                            Box(Modifier.size(24.dp)) {
                                Icon(
                                    imageVector = icon,
                                    contentDescription = tab.label,
                                    modifier = Modifier.size(24.dp),
                                    tint = iconTint,
                                )
                                if (badgeCount > 0) {
                                    Box(
                                        modifier = Modifier
                                            .align(Alignment.TopEnd)
                                            .offset(x = 10.dp, y = (-2).dp)
                                            .heightIn(min = 18.dp)
                                            .widthIn(min = 18.dp)
                                            .background(SbStyle.DangerRed, CircleShape)
                                            .border(1.5.dp, colors.surface, CircleShape)
                                            .padding(horizontal = 4.dp)
                                            .clearAndSetSemantics {},
                                        contentAlignment = Alignment.Center,
                                    ) {
                                        Text(
                                            text = if (badgeCount > 99) "99+" else badgeCount.toString(),
                                            color = Color.White,
                                            fontSize = 11.sp,
                                            lineHeight = 14.sp,
                                            fontWeight = FontWeight.Medium,
                                            maxLines = 1,
                                        )
                                    }
                                }
                            }
                            Spacer(Modifier.height(3.dp))
                            Text(
                                text = tab.label,
                                color = labelColor,
                                fontSize = 11.sp,
                                lineHeight = 13.sp,
                                fontWeight = if (chosen) FontWeight.Medium else FontWeight.Normal,
                                maxLines = 1,
                            )
                        }
                    }
                }
            }
        }
    }
}
