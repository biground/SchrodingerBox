package com.pocket4d.mobile.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.interaction.MutableInteractionSource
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
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.ChatBubbleOutline
import androidx.compose.material.icons.outlined.Computer
import androidx.compose.material.icons.outlined.Search
import androidx.compose.material.icons.outlined.Settings
import androidx.compose.material.icons.rounded.ChatBubble
import androidx.compose.material.icons.rounded.Computer
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material.icons.rounded.Settings
import androidx.compose.material3.Icon
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.pocket4d.mobile.ui.theme.p4dColors

enum class P4dHomeTab(val label: String) {
    Sessions("会话"),
    Hosts("主机"),
    Search("搜索"),
    Settings("设置"),
}

/**
 * 1:1 with `.tabbar` in `android-v2-design-demo.html`:
 * Flat 56dp bar on `p4d.panel`, 1dp `p4d.line` hairline divider above,
 * warm amber `p4d.accentInk` active tint, `p4d.textFaint` idle tint,
 * and warm amber `p4d.brand` / `p4d.brandFg` badge pill.
 */
@Composable
internal fun HomeTabBar(
    selection: P4dHomeTab,
    attentionCount: Int,
    attentionCountIsExact: Boolean = true,
    offlineHostCount: Int,
    onSelect: (P4dHomeTab) -> Unit,
) {
    val p4d = p4dColors()

    Surface(Modifier.fillMaxWidth(), color = p4d.panel) {
        // P2-R1-02: Border-box exact 56dp height (1dp hairline included inside the 56dp total)
        Column(
            Modifier
                .navigationBarsPadding()
                .height(56.dp),
        ) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(1.dp)
                    .background(p4d.line),
            )
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f),
                contentAlignment = Alignment.Center,
            ) {
                Row(
                    modifier = Modifier
                        .widthIn(max = 600.dp)
                        .fillMaxWidth()
                        .fillMaxHeight()
                        .selectableGroup(),
                ) {
                    P4dHomeTab.entries.forEach { tab ->
                        val chosen = tab == selection
                        val tint = if (chosen) p4d.accentInk else p4d.textFaint
                        val badgeCount = when (tab) {
                            P4dHomeTab.Sessions -> attentionCount
                            P4dHomeTab.Hosts -> offlineHostCount
                            else -> 0
                        }
                        val badgeExact = if (tab == P4dHomeTab.Sessions) attentionCountIsExact else true
                        val badgeText = when {
                            badgeCount > 99 -> "99+"
                            !badgeExact -> "${badgeCount}+"
                            else -> badgeCount.toString()
                        }
                        val badgeBg = if (tab == P4dHomeTab.Hosts) p4d.bad else p4d.brand
                        val icon = when (tab) {
                            P4dHomeTab.Sessions -> if (chosen) Icons.Rounded.ChatBubble else Icons.Outlined.ChatBubbleOutline
                            P4dHomeTab.Hosts -> if (chosen) Icons.Rounded.Computer else Icons.Outlined.Computer
                            P4dHomeTab.Search -> if (chosen) Icons.Rounded.Search else Icons.Outlined.Search
                            P4dHomeTab.Settings -> if (chosen) Icons.Rounded.Settings else Icons.Outlined.Settings
                        }

                        Column(
                            modifier = Modifier
                                .weight(1f)
                                .fillMaxHeight()
                                .semantics { if (badgeCount > 0) stateDescription = badgeText }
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
                            Box(Modifier.size(22.dp), contentAlignment = Alignment.Center) {
                                Icon(
                                    imageVector = icon,
                                    contentDescription = tab.label,
                                    modifier = Modifier.size(20.dp),
                                    tint = tint,
                                )
                                if (badgeCount > 0) {
                                    Box(
                                        modifier = Modifier
                                            .align(Alignment.TopEnd)
                                            .offset(x = 10.dp, y = (-4).dp)
                                            .heightIn(min = 15.dp)
                                            .widthIn(min = 15.dp)
                                            .clip(RoundedCornerShape(8.dp))
                                            .background(badgeBg)
                                            .padding(horizontal = 4.dp)
                                            .clearAndSetSemantics {},
                                        contentAlignment = Alignment.Center,
                                    ) {
                                        Text(
                                            text = badgeText,
                                            color = p4d.brandFg,
                                            fontSize = 10.sp,
                                            lineHeight = 13.sp,
                                            fontWeight = FontWeight.Bold,
                                            maxLines = 1,
                                            style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
                                        )
                                    }
                                }
                            }
                            Spacer(Modifier.height(3.dp))
                            Text(
                                text = tab.label,
                                color = tint,
                                fontSize = 11.sp,
                                lineHeight = 13.sp,
                                fontWeight = if (chosen) FontWeight.SemiBold else FontWeight.Normal,
                                maxLines = 1,
                            )
                        }
                    }
                }
            }
        }
    }
}
