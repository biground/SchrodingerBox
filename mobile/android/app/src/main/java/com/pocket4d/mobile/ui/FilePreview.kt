@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package com.pocket4d.mobile.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.Folder
import androidx.compose.material.icons.rounded.Visibility
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.pocket4d.mobile.FilesDrawerState
import com.pocket4d.mobile.data.RemoteChangeSummary
import com.pocket4d.mobile.ui.theme.p4dColors
import java.util.Locale

/**
 * 1:1 with Overlay 2 (`sheet-files`) in `android-v2-design-demo.html`:
 * Workspace Files & Confirmed Session Changes sheet. Clicking any file or clicking
 * "查看原件" on a change launches the unified native 4-format file viewer.
 */
@Composable
internal fun FilesAndChangesSheet(
    filesState: FilesDrawerState,
    initialTab: Int = 0, // 0 = changes, 1 = workspace files
    canReadFiles: Boolean,
    canReadDiff: Boolean,
    onLoadDir: (String) -> Unit,
    onOpenFileViewer: (path: String, siblings: List<String>) -> Unit,
    onRefreshChanges: () -> Unit,
    onDismiss: () -> Unit,
) {
    val p4d = p4dColors()
    val defaultTab = when {
        initialTab == 0 && canReadDiff -> 0
        initialTab == 1 && canReadFiles -> 1
        canReadFiles -> 1
        else -> 0
    }
    var tab by remember(initialTab, canReadFiles, canReadDiff) { mutableIntStateOf(defaultTab) }
    var selectedChange by remember { mutableStateOf<RemoteChangeSummary?>(null) }

    P4dSheet(
        dismiss = onDismiss,
        containerColor = p4d.floating,
    ) {
        if (selectedChange != null) {
            val change = selectedChange!!
            val changeSiblings = filesState.changes.map { it.relativePath }
            ChangeDiffPreviewBody(
                change = change,
                canReadFiles = canReadFiles,
                onOpenOriginal = {
                    selectedChange = null
                    onDismiss()
                    onOpenFileViewer(change.relativePath, changeSiblings)
                },
                onBack = { selectedChange = null },
                onDismiss = onDismiss,
            )
        } else {
            SheetHeader(
                title = if (tab == 0) "会话变更 (${filesState.changes.size})" else "工作区文件与产物",
                subtitle = "点击文件进入原生 4 格式查看器，支持缩放、分页与本地下载",
                dismiss = onDismiss,
            )

            // Segmented tab switch
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp, vertical = 8.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .background(p4d.inset)
                    .border(1.dp, p4d.line, RoundedCornerShape(8.dp))
                    .padding(2.dp),
                horizontalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                val tabs = listOf(
                    Triple(0, "本次变更 (${filesState.changes.size})", canReadDiff),
                    Triple(1, "工作区文件", canReadFiles),
                )
                tabs.forEach { (idx, label, enabled) ->
                    val active = tab == idx
                    Box(
                        modifier = Modifier
                            .weight(1f)
                            .height(32.dp)
                            .clip(RoundedCornerShape(6.dp))
                            .background(if (active) p4d.panel else Color.Transparent)
                            .then(if (active) Modifier.border(1.dp, p4d.line, RoundedCornerShape(6.dp)) else Modifier)
                            .clickable(enabled = enabled) {
                                tab = idx
                                if (idx == 0) onRefreshChanges() else onLoadDir(filesState.currentPath)
                            },
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(
                            text = label,
                            fontSize = 12.5.sp,
                            fontWeight = if (active) FontWeight.SemiBold else FontWeight.Normal,
                            color = when {
                                !enabled -> p4d.textGhost
                                active -> p4d.text
                                else -> p4d.textMuted
                            },
                        )
                    }
                }
            }

            filesState.errorMessage?.let { err ->
                Text(
                    text = err,
                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 4.dp),
                    fontSize = 12.5.sp,
                    color = p4d.bad,
                )
            }

            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f, fill = false)
                    .heightIn(min = 240.dp),
            ) {
                if (tab == 0) {
                    val changeSiblings = remember(filesState.changes) { filesState.changes.map { it.relativePath } }
                    ChangesListBody(
                        changes = filesState.changes,
                        isLoading = filesState.isLoadingChanges,
                        canReadDiff = canReadDiff,
                        canReadFiles = canReadFiles,
                        onSelectDiff = { selectedChange = it },
                        onOpenOriginal = { path ->
                            onDismiss()
                            onOpenFileViewer(path, changeSiblings)
                        },
                    )
                } else {
                    val dirFileSiblings = remember(filesState.entries) {
                        filesState.entries.filterNot { it.isDir }.map { it.relativePath }
                    }
                    DirectoryBrowserBody(
                        filesState = filesState,
                        canReadFiles = canReadFiles,
                        onLoadDir = onLoadDir,
                        onOpenFile = { path ->
                            onDismiss()
                            onOpenFileViewer(path, dirFileSiblings)
                        },
                    )
                }
            }
        }
    }
}

@Composable
private fun ChangesListBody(
    changes: List<RemoteChangeSummary>,
    isLoading: Boolean,
    canReadDiff: Boolean,
    canReadFiles: Boolean,
    onSelectDiff: (RemoteChangeSummary) -> Unit,
    onOpenOriginal: (String) -> Unit,
) {
    val p4d = p4dColors()
    when {
        !canReadDiff -> Box(Modifier.fillMaxSize().padding(20.dp), contentAlignment = Alignment.Center) {
            Text("当前配对授权未开启 Diff 变更读取权限", fontSize = 13.5.sp, color = p4d.textMuted)
        }
        isLoading && changes.isEmpty() -> Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
            DeliveryLoadingMark(20)
        }
        changes.isEmpty() -> Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
            Text("当前会话暂无文件变更", fontSize = 13.5.sp, color = p4d.textMuted)
        }
        else -> LazyColumn(
            modifier = Modifier
                .fillMaxSize()
                .padding(horizontal = 16.dp),
            verticalArrangement = Arrangement.spacedBy(7.dp),
        ) {
            items(changes, key = { it.relativePath }) { change ->
                Surface(
                    onClick = { onSelectDiff(change) },
                    shape = RoundedCornerShape(8.dp),
                    color = p4d.panel,
                    border = BorderStroke(1.dp, p4d.line),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 11.dp, vertical = 9.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        FileExtBadge(change.relativePath)
                        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                            Text(
                                text = change.relativePath.substringAfterLast('/'),
                                fontSize = 13.5.sp,
                                fontWeight = FontWeight.Medium,
                                color = p4d.text,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                text = change.relativePath,
                                fontSize = 11.5.sp,
                                fontFamily = FontFamily.Monospace,
                                color = p4d.textFaint,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        FileChangeCounts(change.additions, change.deletions)
                        if (canReadFiles) {
                            IconButton(
                                onClick = { onOpenOriginal(change.relativePath) },
                                modifier = Modifier.size(32.dp),
                            ) {
                                Icon(
                                    Icons.Rounded.Visibility,
                                    contentDescription = "查看文件原件",
                                    modifier = Modifier.size(17.dp),
                                    tint = p4d.accentInk,
                                )
                            }
                        }
                    }
                }
            }
            item { Spacer(Modifier.height(14.dp)) }
        }
    }
}

@Composable
private fun DirectoryBrowserBody(
    filesState: FilesDrawerState,
    canReadFiles: Boolean,
    onLoadDir: (String) -> Unit,
    onOpenFile: (String) -> Unit,
) {
    val p4d = p4dColors()
    if (!canReadFiles) {
        Box(Modifier.fillMaxSize().padding(20.dp), contentAlignment = Alignment.Center) {
            Text("当前配对授权未开启工作区文件读取权限", fontSize = 13.5.sp, color = p4d.textMuted)
        }
        return
    }

    Column(Modifier.fillMaxSize()) {
        // Breadcrumb bar
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 16.dp, vertical = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (filesState.currentPath.isNotBlank()) {
                TextButton(
                    onClick = {
                        val parent = filesState.currentPath.substringBeforeLast('/', "")
                        onLoadDir(parent)
                    },
                ) {
                    Icon(Icons.AutoMirrored.Rounded.ArrowBack, null, Modifier.size(15.dp), tint = p4d.accentInk)
                    Spacer(Modifier.width(4.dp))
                    Text("上级目录", fontSize = 12.5.sp, color = p4d.accentInk)
                }
            }
            Text(
                text = "/${filesState.currentPath}",
                modifier = Modifier.weight(1f),
                fontSize = 11.5.sp,
                fontFamily = FontFamily.Monospace,
                color = p4d.textFaint,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }

        HorizontalDivider(thickness = 1.dp, color = p4d.lineSubtle)

        when {
            filesState.isLoadingDir -> Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                DeliveryLoadingMark(20)
            }
            filesState.entries.isEmpty() -> Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                Text("目录为空", fontSize = 13.5.sp, color = p4d.textMuted)
            }
            else -> LazyColumn(
                modifier = Modifier
                    .fillMaxSize()
                    .padding(horizontal = 16.dp, vertical = 8.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                items(filesState.entries, key = { it.relativePath }) { entry ->
                    Surface(
                        onClick = {
                            if (entry.isDir) onLoadDir(entry.relativePath)
                            else onOpenFile(entry.relativePath)
                        },
                        shape = RoundedCornerShape(8.dp),
                        color = p4d.panel,
                        border = BorderStroke(1.dp, p4d.line),
                    ) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 11.dp, vertical = 9.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            if (entry.isDir) {
                                Box(
                                    modifier = Modifier
                                        .size(34.dp)
                                        .clip(RoundedCornerShape(6.dp))
                                        .background(p4d.accentSoft)
                                        .border(1.dp, p4d.wishBorder, RoundedCornerShape(6.dp)),
                                    contentAlignment = Alignment.Center,
                                ) {
                                    Icon(Icons.Rounded.Folder, null, Modifier.size(18.dp), tint = p4d.accentInk)
                                }
                            } else {
                                FileExtBadge(entry.name)
                            }
                            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                Text(
                                    text = entry.name,
                                    fontSize = 13.5.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = p4d.text,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                if (!entry.isDir && entry.sizeBytes != null) {
                                    Text(
                                        text = formatByteSize(entry.sizeBytes),
                                        fontSize = 11.sp,
                                        fontFamily = FontFamily.Monospace,
                                        color = p4d.textFaint,
                                    )
                                }
                            }
                            if (entry.isDir) {
                                Icon(
                                    Icons.AutoMirrored.Rounded.KeyboardArrowRight,
                                    contentDescription = null,
                                    modifier = Modifier.size(16.dp),
                                    tint = p4d.textFaint,
                                )
                            } else {
                                P4dEngineTag(text = "查看")
                            }
                        }
                    }
                }
                item { Spacer(Modifier.height(14.dp)) }
            }
        }
    }
}

@Composable
internal fun FileExtBadge(path: String) {
    val p4d = p4dColors()
    val ext = path.substringAfterLast('/', path).substringAfterLast('.', "").uppercase(Locale.ROOT)
    val badgeText = when {
        ext.isBlank() -> "FILE"
        ext.length > 4 -> ext.take(4)
        else -> ext
    }
    val tint = when (ext) {
        "PDF" -> p4d.bad
        "HTML", "HTM" -> p4d.good
        "PNG", "JPG", "JPEG", "WEBP", "GIF" -> p4d.accentInk
        "MD", "KT", "RS", "TS", "JS", "PY", "JSON" -> p4d.sigRun
        else -> p4d.textMuted
    }
    Box(
        modifier = Modifier
            .size(34.dp)
            .clip(RoundedCornerShape(6.dp))
            .background(p4d.inset)
            .border(1.dp, p4d.line, RoundedCornerShape(6.dp)),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text = badgeText,
            fontSize = 9.5.sp,
            fontFamily = FontFamily.Monospace,
            fontWeight = FontWeight.Bold,
            color = tint,
            maxLines = 1,
        )
    }
}

@Composable
private fun ChangeDiffPreviewBody(
    change: RemoteChangeSummary,
    canReadFiles: Boolean,
    onOpenOriginal: () -> Unit,
    onBack: () -> Unit,
    onDismiss: () -> Unit,
) {
    val p4d = p4dColors()
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(50.dp)
            .padding(horizontal = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        IconButton(onClick = onBack, modifier = Modifier.size(36.dp)) {
            Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回列表", modifier = Modifier.size(19.dp), tint = p4d.text)
        }
        Column(Modifier.weight(1f)) {
            Text(
                text = change.relativePath.substringAfterLast('/'),
                fontSize = 14.5.sp,
                fontWeight = FontWeight.SemiBold,
                color = p4d.text,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            FileChangeCounts(change.additions, change.deletions)
        }
        if (canReadFiles) {
            TextButton(onClick = onOpenOriginal) {
                Text("查看原件", fontSize = 12.5.sp, fontWeight = FontWeight.SemiBold, color = p4d.accentInk)
            }
        }
        TextButton(onClick = onDismiss) {
            Text("完成", fontSize = 12.5.sp, color = p4d.textMuted)
        }
    }
    HorizontalDivider(thickness = 1.dp, color = p4d.line)
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 300.dp, max = 520.dp),
    ) {
        if (!change.diffPreview.isNullOrBlank()) {
            RawDiffViewer(change.diffPreview)
        } else {
            Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                Text("该变更未附带行级 Diff 预览", fontSize = 13.5.sp, color = p4d.textMuted)
            }
        }
    }
}
