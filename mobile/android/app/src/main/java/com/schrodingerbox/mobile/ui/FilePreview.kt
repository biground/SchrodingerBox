@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package com.schrodingerbox.mobile.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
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
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material.icons.rounded.Description
import androidx.compose.material.icons.rounded.Folder
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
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
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.schrodingerbox.mobile.FilesDrawerState
import com.schrodingerbox.mobile.data.RemoteChangeSummary
import com.schrodingerbox.mobile.data.RemoteReadFileResult
import com.schrodingerbox.mobile.ui.theme.SbStyle
import com.schrodingerbox.mobile.ui.theme.chatInk
import com.schrodingerbox.mobile.ui.theme.chatSecondary
import com.schrodingerbox.mobile.ui.theme.chatTertiary

/**
 * 1:1 parity with dudu FilePreview.kt + Changes Sheet, bound to SB read-only files & changes RPCs.
 */
@Composable
internal fun FilesAndChangesSheet(
    filesState: FilesDrawerState,
    initialTab: Int = 0, // 0 = changes, 1 = workspace files
    onLoadDir: (String) -> Unit,
    onReadFile: (String) -> Unit,
    onCloseFile: () -> Unit,
    onRefreshChanges: () -> Unit,
    onDismiss: () -> Unit,
) {
    var tab by remember(initialTab) { mutableIntStateOf(initialTab) }
    var selectedChange by remember { mutableStateOf<RemoteChangeSummary?>(null) }

    SbSheet(
        dismiss = onDismiss,
        containerColor = MaterialTheme.colorScheme.surface,
    ) {
        val openedFile = filesState.openedFile
        when {
            openedFile != null -> {
                RemoteFilePreviewBody(
                    file = openedFile,
                    onBack = onCloseFile,
                    onDismiss = onDismiss,
                )
            }
            selectedChange != null -> {
                val change = selectedChange!!
                ChangeDiffPreviewBody(
                    change = change,
                    onBack = { selectedChange = null },
                    onDismiss = onDismiss,
                )
            }
            else -> {
                SheetHeader(
                    title = if (tab == 0) "文件变更" else "工作区文件",
                    dismiss = onDismiss,
                )

                // Segmented pill switch
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 16.dp, vertical = 6.dp)
                        .clip(CircleShape)
                        .background(MaterialTheme.colorScheme.surfaceContainerHigh)
                        .padding(3.dp),
                ) {
                    listOf("本次变更 (${filesState.changes.size})", "工作区文件").forEachIndexed { idx, label ->
                        val active = tab == idx
                        Box(
                            modifier = Modifier
                                .weight(1f)
                                .height(34.dp)
                                .clip(CircleShape)
                                .background(if (active) MaterialTheme.colorScheme.surface else Color.Transparent)
                                .clickable {
                                    tab = idx
                                    if (idx == 0) onRefreshChanges() else onLoadDir(filesState.currentPath)
                                },
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = label,
                                fontSize = 13.sp,
                                fontWeight = if (active) FontWeight.SemiBold else FontWeight.Normal,
                                color = if (active) MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    }
                }

                filesState.errorMessage?.let { err ->
                    Text(
                        text = err,
                        modifier = Modifier.padding(horizontal = 16.dp, vertical = 6.dp),
                        fontSize = 13.sp,
                        color = MaterialTheme.colorScheme.error,
                    )
                }

                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 320.dp, max = 560.dp),
                ) {
                    if (tab == 0) {
                        ChangesListBody(
                            changes = filesState.changes,
                            isLoading = filesState.isLoadingChanges,
                            onSelect = { selectedChange = it },
                        )
                    } else {
                        DirectoryBrowserBody(
                            filesState = filesState,
                            onLoadDir = onLoadDir,
                            onReadFile = onReadFile,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun ChangesListBody(
    changes: List<RemoteChangeSummary>,
    isLoading: Boolean,
    onSelect: (RemoteChangeSummary) -> Unit,
) {
    when {
        isLoading && changes.isEmpty() -> {
            Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                DeliveryLoadingMark(22)
            }
        }
        changes.isEmpty() -> {
            Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                Text("当前会话暂无文件变更", fontSize = 14.sp, color = chatSecondary())
            }
        }
        else -> {
            LazyColumn(Modifier.fillMaxSize()) {
                items(changes, key = { it.relativePath }) { change ->
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clickable { onSelect(change) }
                            .heightIn(min = 56.dp)
                            .padding(horizontal = 16.dp, vertical = 12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(12.dp),
                    ) {
                        Icon(
                            Icons.Rounded.Description,
                            contentDescription = null,
                            modifier = Modifier.size(20.dp),
                            tint = chatSecondary(),
                        )
                        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                            Text(
                                text = change.relativePath.substringAfterLast('/'),
                                fontSize = 15.sp,
                                fontWeight = FontWeight.Medium,
                                color = chatInk(),
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                text = change.relativePath,
                                fontSize = 12.sp,
                                color = chatTertiary(),
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        FileChangeCounts(change.additions, change.deletions)
                        Icon(
                            Icons.AutoMirrored.Rounded.KeyboardArrowRight,
                            contentDescription = null,
                            modifier = Modifier.size(16.dp),
                            tint = chatTertiary(),
                        )
                    }
                    HorizontalDivider(
                        modifier = Modifier.padding(start = 48.dp),
                        thickness = 0.5.dp,
                        color = MaterialTheme.colorScheme.outlineVariant,
                    )
                }
            }
        }
    }
}

@Composable
private fun DirectoryBrowserBody(
    filesState: FilesDrawerState,
    onLoadDir: (String) -> Unit,
    onReadFile: (String) -> Unit,
) {
    Column(Modifier.fillMaxSize()) {
        // Breadcrumb bar
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 16.dp, vertical = 6.dp),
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
                    Icon(Icons.AutoMirrored.Rounded.ArrowBack, null, Modifier.size(16.dp))
                    Spacer(Modifier.width(4.dp))
                    Text("上级目录", fontSize = 13.sp)
                }
            }
            Text(
                text = "/${filesState.currentPath}",
                modifier = Modifier.weight(1f),
                fontSize = 12.sp,
                fontFamily = FontFamily.Monospace,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }

        HorizontalDivider(thickness = 0.5.dp, color = MaterialTheme.colorScheme.outlineVariant)

        when {
            filesState.isLoadingDir || filesState.isLoadingFile -> {
                Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                    DeliveryLoadingMark(22)
                }
            }
            filesState.entries.isEmpty() -> {
                Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                    Text("目录为空", fontSize = 14.sp, color = chatSecondary())
                }
            }
            else -> {
                LazyColumn(Modifier.fillMaxSize()) {
                    items(filesState.entries, key = { it.relativePath }) { entry ->
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clickable {
                                    if (entry.isDir) onLoadDir(entry.relativePath)
                                    else onReadFile(entry.relativePath)
                                }
                                .heightIn(min = 52.dp)
                                .padding(horizontal = 16.dp, vertical = 10.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(12.dp),
                        ) {
                            Icon(
                                if (entry.isDir) Icons.Rounded.Folder else Icons.Rounded.Description,
                                contentDescription = null,
                                modifier = Modifier.size(20.dp),
                                tint = if (entry.isDir) SbStyle.BrandBlue else chatSecondary(),
                            )
                            Text(
                                text = entry.name,
                                modifier = Modifier.weight(1f),
                                fontSize = 15.sp,
                                color = chatInk(),
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            if (!entry.isDir && entry.sizeBytes != null) {
                                Text(
                                    text = formatFileSize(entry.sizeBytes),
                                    fontSize = 12.sp,
                                    color = chatTertiary(),
                                )
                            }
                            Icon(
                                Icons.AutoMirrored.Rounded.KeyboardArrowRight,
                                contentDescription = null,
                                modifier = Modifier.size(16.dp),
                                tint = chatTertiary(),
                            )
                        }
                        HorizontalDivider(
                            modifier = Modifier.padding(start = 48.dp),
                            thickness = 0.5.dp,
                            color = MaterialTheme.colorScheme.outlineVariant,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun RemoteFilePreviewBody(
    file: RemoteReadFileResult,
    onBack: () -> Unit,
    onDismiss: () -> Unit,
) {
    val clipboard = LocalClipboardManager.current
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(52.dp)
            .padding(horizontal = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        IconButton(onClick = onBack) {
            Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回目录", modifier = Modifier.size(20.dp))
        }
        Text(
            text = file.relativePath.substringAfterLast('/'),
            modifier = Modifier.weight(1f),
            fontSize = 16.sp,
            fontWeight = FontWeight.SemiBold,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        IconButton(onClick = { clipboard.setText(AnnotatedString(file.relativePath)) }) {
            Icon(Icons.Rounded.ContentCopy, contentDescription = "复制路径", modifier = Modifier.size(18.dp))
        }
        TextButton(onClick = onDismiss) { Text("完成", fontWeight = FontWeight.SemiBold) }
    }
    HorizontalDivider(thickness = 0.5.dp, color = MaterialTheme.colorScheme.outlineVariant)
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 320.dp, max = 560.dp),
    ) {
        if (file.isBinary) {
            Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                Text("二进制文件，暂不支持文本预览（${formatFileSize(file.totalBytes)}）", fontSize = 14.sp, color = chatSecondary())
            }
        } else {
            SelectionContainer {
                Text(
                    text = file.content,
                    modifier = Modifier
                        .fillMaxSize()
                        .verticalScroll(rememberScrollState())
                        .horizontalScroll(rememberScrollState())
                        .padding(16.dp),
                    fontSize = 13.sp,
                    lineHeight = 20.sp,
                    fontFamily = FontFamily.Monospace,
                    softWrap = false,
                    color = chatInk(),
                )
            }
        }
    }
}

@Composable
private fun ChangeDiffPreviewBody(
    change: RemoteChangeSummary,
    onBack: () -> Unit,
    onDismiss: () -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(52.dp)
            .padding(horizontal = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        IconButton(onClick = onBack) {
            Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回列表", modifier = Modifier.size(20.dp))
        }
        Column(Modifier.weight(1f)) {
            Text(
                text = change.relativePath.substringAfterLast('/'),
                fontSize = 15.sp,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            FileChangeCounts(change.additions, change.deletions)
        }
        TextButton(onClick = onDismiss) { Text("完成", fontWeight = FontWeight.SemiBold) }
    }
    HorizontalDivider(thickness = 0.5.dp, color = MaterialTheme.colorScheme.outlineVariant)
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 320.dp, max = 560.dp),
    ) {
        if (!change.diffPreview.isNullOrBlank()) {
            RawDiffViewer(change.diffPreview)
        } else {
            Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                Text("该变更未附带行级 Diff 预览", fontSize = 14.sp, color = chatSecondary())
            }
        }
    }
}

private fun formatFileSize(bytes: Long): String = when {
    bytes < 1024L -> "${bytes}B"
    bytes < 1024L * 1024L -> "${bytes / 1024L}KB"
    else -> String.format("%.1fMB", bytes / (1024.0 * 1024.0))
}
