@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package com.pocket4d.mobile.ui

import android.annotation.SuppressLint
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas as AndroidCanvas
import android.graphics.Color as AndroidColor
import android.graphics.Matrix
import android.graphics.pdf.PdfRenderer
import android.media.ExifInterface
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.view.View
import android.view.ViewGroup
import android.webkit.CookieManager
import android.webkit.JsPromptResult
import android.webkit.JsResult
import android.webkit.PermissionRequest
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContract
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.detectTransformGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.Download
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.Lock
import androidx.compose.material.icons.rounded.OpenInNew
import androidx.compose.material.icons.rounded.Shield
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import com.pocket4d.mobile.FileViewerUiState
import com.pocket4d.mobile.data.CachedRemoteFile
import com.pocket4d.mobile.data.RemoteFileErrorKind
import com.pocket4d.mobile.data.RemoteFileException
import com.pocket4d.mobile.data.RemoteFileFormat
import com.pocket4d.mobile.data.RemoteFileTransfer
import com.pocket4d.mobile.ui.theme.p4dColors
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayInputStream
import java.io.File
import java.util.UUID
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import kotlin.math.min
import kotlin.math.roundToInt

/**
 * Dynamic-MIME SAF CreateDocument contract for API 28 (`P1-R1-04`), ensuring the saved
 * file carries the verified MIME type instead of a generic wildcard MIME type.
 */
private class CreateDocumentWithMimeContract : ActivityResultContract<Pair<String, String>, Uri?>() {
    override fun createIntent(context: Context, input: Pair<String, String>): Intent {
        val (displayName, mimeType) = input
        return Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
            addCategory(Intent.CATEGORY_OPENABLE)
            type = mimeType.ifBlank { "application/octet-stream" }
            putExtra(Intent.EXTRA_TITLE, displayName)
        }
    }

    override fun parseResult(resultCode: Int, intent: Intent?): Uri? =
        if (resultCode == android.app.Activity.RESULT_OK) intent?.data else null
}

/**
 * Full-screen unified native 4-format file viewer & downloader
 * (1:1 with Overlay 3 `overlay-viewer` & Overlay 4 `sheet-share` in `android-v2-design-demo.html`):
 * - Multi-file quick-switch tabs (`.viewer-tabs`)
 * - Image (PNG / JPG / WebP / GIF): EXIF orientation + BitmapFactory safe decode + allocationByteCount check + focal pinch/pan/double-tap + checkerboard
 * - PDF: Background `PdfRenderer` init + hard memory budget against extreme aspect ratios + page-jump dialog + race-free page tracking
 * - Text / Code / Markdown / JSON: 128 KiB fast preview + expandable 512 KiB + background parsing + virtualized LazyColumn + chunked long lines + clipboard size guard
 * - HTML: Client-owned CSP wrapper prepended BEFORE all untrusted bytes + strict WebView sandbox + crash/construction fallback + resilient step-by-step destroy
 * - Local Save to `Download/Pocket4D/` (MediaStore API 29+ / SAF API 28 with real byte progress) + identity-bound `FileProvider` Open / Share
 */
@Composable
internal fun NativeFileViewerOverlay(
    state: FileViewerUiState,
    canFetchOriginal: Boolean,
    onSwitchFile: (String) -> Unit,
    onRetryOriginal: () -> Unit,
    onFetchFullOriginal: () -> Unit,
    onExpandTextPreview: () -> Unit,
    onLoadTextFallback: () -> Unit,
    onCancelLoad: () -> Unit,
    onSaveDownloadsApi29Plus: () -> Unit,
    onPrepareSafExport: () -> CachedRemoteFile?,
    onClearPendingSafExport: () -> Unit,
    onSaveSafUri: (Uri) -> Unit,
    onOpenWithSystem: () -> Unit,
    onShareFile: () -> Unit,
    onCopyToast: (String) -> Unit,
    onClose: () -> Unit,
) {
    val p4d = p4dColors()
    val clipboard = LocalClipboardManager.current
    var showShareSheet by remember(state.viewerGen) { mutableStateOf(false) }
    var showHtmlExternalWarning by remember(state.viewerGen) { mutableStateOf(false) }

    val safCreateLauncher = rememberLauncherForActivityResult(
        contract = CreateDocumentWithMimeContract(),
    ) { uri ->
        if (uri != null) {
            onSaveSafUri(uri)
        } else {
            onClearPendingSafExport()
        }
    }

    val safeCopyToClipboard: (String, String) -> Unit = { rawText, label ->
        if (copyBoundedToClipboard(clipboard, rawText)) {
            onCopyToast("文本过大，已复制前 256 KiB；完整内容请保存到本地")
        } else {
            onCopyToast(label)
        }
    }

    BackHandler(enabled = state.isOpen) {
        when {
            showHtmlExternalWarning -> showHtmlExternalWarning = false
            showShareSheet -> showShareSheet = false
            state.isLoading -> onCancelLoad()
            else -> onClose()
        }
    }

    val fileName = state.cachedFile?.displayName
        ?: state.relativePath.substringAfterLast('/').ifBlank { "文件预览" }
    val format = state.cachedFile?.format ?: state.legacyFormat

    val headerMeta = remember(state.cachedFile, state.legacyPreview, state.totalBytes) {
        val cached = state.cachedFile
        val legacy = state.legacyPreview
        when {
            cached != null -> "${cached.format.badge} · ${formatByteSize(cached.totalBytes)} · SHA-256 已校验"
            legacy != null -> {
                val truncNote = if (legacy.truncated) " · 仅前段预览" else ""
                "TEXT · ${formatByteSize(legacy.totalBytes)}$truncNote"
            }
            state.totalBytes > 0L -> formatByteSize(state.totalBytes)
            else -> state.relativePath
        }
    }

    Surface(
        modifier = Modifier.fillMaxSize(),
        color = p4d.bg,
    ) {
        Column(modifier = Modifier.fillMaxSize()) {
            // Top AppBar (1:1 border-box `.appbar`: total 48dp INCLUDING 1dp hairline, 4dp title inset, no extra permanent button)
            Surface(color = p4d.panel) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .statusBarsPadding()
                        .height(48.dp),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .weight(1f)
                            .padding(horizontal = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        IconButton(
                            onClick = { if (state.isLoading) onCancelLoad() else onClose() },
                            modifier = Modifier.size(34.dp),
                        ) {
                            Icon(
                                Icons.AutoMirrored.Rounded.ArrowBack,
                                contentDescription = "关闭查看器",
                                modifier = Modifier.size(20.dp),
                                tint = p4d.text,
                            )
                        }
                        Column(
                            modifier = Modifier
                                .weight(1f)
                                .padding(horizontal = 4.dp),
                        ) {
                            Text(
                                text = fileName,
                                fontSize = 16.sp,
                                lineHeight = 20.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = p4d.text,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                text = headerMeta,
                                fontSize = 11.5.sp,
                                lineHeight = 14.sp,
                                fontFamily = FontFamily.Monospace,
                                color = p4d.textMuted,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
                            )
                        }
                    }
                    Box(Modifier.fillMaxWidth().height(1.dp).background(p4d.line))
                }
            }

            // Multi-file quick-switch tab bar (1:1 `.viewer-tabs` & `.v-tab.active` weak-emphasis style)
            if (state.siblingPaths.size > 1) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .background(p4d.panel)
                        .horizontalScroll(rememberScrollState())
                        .padding(horizontal = 12.dp, vertical = 6.dp),
                    horizontalArrangement = Arrangement.spacedBy(5.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    state.siblingPaths.forEach { path ->
                        val active = path == state.relativePath
                        val tabLabel = formatViewerTabLabel(path)
                        val shape = RoundedCornerShape(5.dp)
                        Box(
                            modifier = Modifier
                                .clip(shape)
                                .background(if (active) p4d.accentSoft else p4d.inset)
                                .border(1.dp, if (active) p4d.brand else p4d.line, shape)
                                .clickable(enabled = !active) { onSwitchFile(path) }
                                .padding(horizontal = 9.dp, vertical = 4.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = tabLabel,
                                fontSize = 11.5.sp,
                                lineHeight = 14.sp,
                                fontWeight = if (active) FontWeight.SemiBold else FontWeight.Normal,
                                color = if (active) p4d.accentInk else p4d.textMuted,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                }
                Box(Modifier.fillMaxWidth().height(1.dp).background(p4d.line))
            }

            // Main Stage
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f)
                    .background(p4d.inset),
            ) {
                when {
                    state.isLoading -> ChunkTransferLoadingStage(
                        relativePath = state.relativePath,
                        receivedBytes = state.receivedBytes,
                        totalBytes = state.totalBytes,
                        onCancel = onCancelLoad,
                    )
                    state.error != null -> FileViewerErrorStage(
                        error = state.error,
                        relativePath = state.relativePath,
                        onRetry = onRetryOriginal,
                        onLoadTextFallback = onLoadTextFallback,
                    )
                    state.cachedFile != null -> {
                        val cached = state.cachedFile
                        when (cached.format) {
                            RemoteFileFormat.IMAGE -> ImageViewerStage(cached = cached)
                            RemoteFileFormat.PDF -> PdfViewerStage(
                                cached = cached,
                                onOpenExternal = { showShareSheet = true },
                            )
                            RemoteFileFormat.HTML -> HtmlViewerStage(
                                cached = cached,
                                rawTextOverride = null,
                                truncated = false,
                                onCopy = { text -> safeCopyToClipboard(text, "已复制 HTML 源码到剪贴板") },
                            )
                            RemoteFileFormat.MARKDOWN,
                            RemoteFileFormat.JSON,
                            RemoteFileFormat.TEXT_CODE -> TextCodeViewerStage(
                                file = cached.file,
                                fileIdentityKey = cached.identity.toString(),
                                rawTextOverride = null,
                                format = cached.format,
                                previewLimitBytes = state.textPreviewLimitBytes,
                                truncatedOverride = null,
                                totalBytes = cached.totalBytes,
                                canExpandPreview = state.textPreviewLimitBytes < RemoteFileTransfer.EXPANDED_TEXT_PREVIEW_BYTES &&
                                    cached.totalBytes > state.textPreviewLimitBytes.toLong(),
                                onExpandPreview = onExpandTextPreview,
                                onFetchOriginal = null,
                                onCopy = { text -> safeCopyToClipboard(text, "已复制文本到剪贴板") },
                            )
                            RemoteFileFormat.BINARY -> BinaryFileFallbackStage(
                                cached = cached,
                                onSaveLocal = {
                                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                                        onSaveDownloadsApi29Plus()
                                    } else {
                                        onPrepareSafExport()?.let { bound ->
                                            safCreateLauncher.launch(bound.displayName to bound.mimeType)
                                        }
                                    }
                                },
                                onCopySha256 = {
                                    safeCopyToClipboard(
                                        "${cached.displayName}\nSHA-256: ${cached.sha256}",
                                        "已复制文件名与 SHA-256 指纹",
                                    )
                                },
                            )
                        }
                    }
                    state.legacyPreview != null -> {
                        val legacy = state.legacyPreview
                        val legacyFmt = format ?: RemoteFileFormat.TEXT_CODE
                        when {
                            legacy.isBinary -> Box(Modifier.fillMaxSize().padding(24.dp), contentAlignment = Alignment.Center) {
                                Column(
                                    horizontalAlignment = Alignment.CenterHorizontally,
                                    verticalArrangement = Arrangement.spacedBy(10.dp),
                                ) {
                                    Text(
                                        text = "二进制文件（${formatByteSize(legacy.totalBytes)}）",
                                        fontSize = 15.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        color = p4d.text,
                                    )
                                    Text(
                                        text = "旧版文本接口无法预览或导出二进制原件，请在桌面端开启文件原件读取权限后重试。",
                                        fontSize = 13.sp,
                                        color = p4d.textMuted,
                                        textAlign = TextAlign.Center,
                                    )
                                    OutlinedButton(onClick = onFetchFullOriginal) {
                                        Text("尝试拉取原件", color = p4d.accentInk)
                                    }
                                }
                            }
                            legacyFmt == RemoteFileFormat.HTML -> HtmlViewerStage(
                                cached = null,
                                rawTextOverride = legacy.content,
                                truncated = legacy.truncated,
                                onCopy = { text -> safeCopyToClipboard(text, "已复制 HTML 源码到剪贴板") },
                            )
                            else -> TextCodeViewerStage(
                                file = null,
                                fileIdentityKey = "${state.viewerGen}:${state.relativePath}:${state.textPreviewLimitBytes}",
                                rawTextOverride = legacy.content,
                                format = legacyFmt,
                                previewLimitBytes = state.textPreviewLimitBytes,
                                truncatedOverride = legacy.truncated,
                                totalBytes = legacy.totalBytes,
                                canExpandPreview = legacy.truncated &&
                                    state.textPreviewLimitBytes < RemoteFileTransfer.EXPANDED_TEXT_PREVIEW_BYTES,
                                onExpandPreview = onExpandTextPreview,
                                onFetchOriginal = if (canFetchOriginal) onFetchFullOriginal else null,
                                onCopy = { text -> safeCopyToClipboard(text, "已复制预览内容到剪贴板") },
                            )
                        }
                    }
                }
            }

            // Unified Bottom Download & Open/Share Action Dock (1:1 `.viewer-bottom`, 38dp buttons)
            val showActionDock = state.cachedFile != null ||
                (state.legacyPreview != null && !state.legacyPreview.isBinary && canFetchOriginal)
            if (showActionDock) {
                val cached = state.cachedFile
                val matchingSaved = state.savedResult?.takeIf { saved ->
                    cached != null && saved.fileIdentity == cached.identity
                }
                Surface(color = p4d.panel) {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .navigationBarsPadding(),
                    ) {
                        Box(Modifier.fillMaxWidth().height(1.dp).background(p4d.line))
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(start = 14.dp, end = 14.dp, top = 10.dp, bottom = 14.dp),
                            verticalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            if (state.isSavingDownload) {
                                val saveTotal = state.saveTotalBytes.coerceAtLeast(cached?.totalBytes ?: 0L)
                                val saveProgress = if (saveTotal > 0L) {
                                    (state.saveWrittenBytes.toFloat() / saveTotal.toFloat()).coerceIn(0f, 1f)
                                } else null
                                val savePct = saveProgress?.let { (it * 100f).roundToInt() }
                                Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                                    Row(
                                        modifier = Modifier.fillMaxWidth(),
                                        horizontalArrangement = Arrangement.SpaceBetween,
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        Text(
                                            text = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                                                "正在保存至 Download/Pocket4D/${cached?.displayName ?: fileName}"
                                            } else {
                                                "正在写入所选文件位置…"
                                            },
                                            modifier = Modifier.weight(1f),
                                            fontSize = 11.sp,
                                            fontFamily = FontFamily.Monospace,
                                            color = p4d.textMuted,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                        if (savePct != null) {
                                            Text(
                                                text = "${formatByteSize(state.saveWrittenBytes)} / ${formatByteSize(saveTotal)} ($savePct%)",
                                                fontSize = 11.sp,
                                                fontFamily = FontFamily.Monospace,
                                                color = p4d.accentInk,
                                                style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
                                            )
                                        }
                                    }
                                    if (saveProgress != null) {
                                        LinearProgressIndicator(
                                            progress = { saveProgress },
                                            modifier = Modifier
                                                .fillMaxWidth()
                                                .height(4.dp)
                                                .clip(RoundedCornerShape(2.dp)),
                                            color = p4d.brand,
                                            trackColor = p4d.inset,
                                        )
                                    } else {
                                        LinearProgressIndicator(
                                            modifier = Modifier
                                                .fillMaxWidth()
                                                .height(4.dp)
                                                .clip(RoundedCornerShape(2.dp)),
                                            color = p4d.brand,
                                            trackColor = p4d.inset,
                                        )
                                    }
                                }
                            } else if (matchingSaved != null) {
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                                ) {
                                    P4dStatusDot(color = p4d.good, size = 6.dp)
                                    Text(
                                        text = "已保存：${matchingSaved.locationLabel}",
                                        fontSize = 11.5.sp,
                                        fontFamily = FontFamily.Monospace,
                                        color = p4d.good,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                            }

                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                Button(
                                    onClick = {
                                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                                            onSaveDownloadsApi29Plus()
                                        } else if (cached != null) {
                                            onPrepareSafExport()?.let { bound ->
                                                safCreateLauncher.launch(bound.displayName to bound.mimeType)
                                            }
                                        } else {
                                            onFetchFullOriginal()
                                        }
                                    },
                                    enabled = !state.isSavingDownload && !state.isSharing,
                                    modifier = Modifier
                                        .weight(1f)
                                        .height(38.dp),
                                    shape = RoundedCornerShape(8.dp),
                                    colors = ButtonDefaults.buttonColors(
                                        containerColor = p4d.brand,
                                        contentColor = p4d.brandFg,
                                    ),
                                    contentPadding = PaddingValues(horizontal = 10.dp),
                                ) {
                                    Icon(
                                        if (matchingSaved != null) Icons.Rounded.Check else Icons.Rounded.Download,
                                        contentDescription = null,
                                        modifier = Modifier.size(16.dp),
                                    )
                                    Spacer(Modifier.width(6.dp))
                                    Text(
                                        text = when {
                                            matchingSaved != null -> "已保存（再存一份）"
                                            cached == null && Build.VERSION.SDK_INT < Build.VERSION_CODES.Q -> "拉取原件以保存"
                                            else -> "保存到本地"
                                        },
                                        fontSize = 13.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        maxLines = 1,
                                    )
                                }

                                // P2-R2-02: Unknown/format-conflict binaries are save-only; never expose Open / Share
                                if (cached?.format != RemoteFileFormat.BINARY) {
                                    OutlinedButton(
                                        onClick = {
                                            if (cached != null) {
                                                showShareSheet = true
                                            } else {
                                                onFetchFullOriginal()
                                            }
                                        },
                                        enabled = !state.isSavingDownload && !state.isSharing,
                                        modifier = Modifier
                                            .weight(1f)
                                            .height(38.dp),
                                        shape = RoundedCornerShape(8.dp),
                                        border = BorderStroke(1.dp, p4d.lineStrong),
                                        colors = ButtonDefaults.outlinedButtonColors(
                                            containerColor = p4d.raised,
                                            contentColor = p4d.text,
                                        ),
                                        contentPadding = PaddingValues(horizontal = 10.dp),
                                    ) {
                                        Icon(Icons.Rounded.OpenInNew, contentDescription = null, modifier = Modifier.size(16.dp))
                                        Spacer(Modifier.width(6.dp))
                                        Text(
                                            text = if (cached != null) "打开 / 分享" else "拉取完整原件",
                                            fontSize = 13.sp,
                                            fontWeight = FontWeight.SemiBold,
                                            maxLines = 1,
                                        )
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Overlay 4: System Open / Share Sheet (1:1 `sheet-share` in demo; never shown for BINARY)
    if (showShareSheet && state.cachedFile != null && state.cachedFile.format != RemoteFileFormat.BINARY) {
        val cached = state.cachedFile
        val matchingSaved = state.savedResult?.takeIf { it.fileIdentity == cached.identity }
        P4dSheet(dismiss = { showShareSheet = false }, containerColor = p4d.floating) {
            SheetHeader(
                title = cached.displayName,
                subtitle = matchingSaved?.locationLabel ?: "导出前将再次向桌面端核验授权与 SHA-256",
                dismiss = { showShareSheet = false },
            )
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp, vertical = 12.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                // P1-R1-03: Unknown/conflict binaries do NOT offer direct ACTION_VIEW execution
                if (cached.format != RemoteFileFormat.BINARY) {
                    ViewerShareActionCard(
                        badge = "OPEN",
                        badgeColor = p4d.accentInk,
                        title = "系统默认应用打开",
                        subtitle = if (cached.format == RemoteFileFormat.HTML) {
                            "将在沙箱外使用外部浏览器/应用打开（需二次确认）"
                        } else {
                            "通过 FileProvider 授予临时只读权限（${cached.mimeType}）"
                        },
                        onClick = {
                            showShareSheet = false
                            if (cached.format == RemoteFileFormat.HTML) {
                                showHtmlExternalWarning = true
                            } else {
                                onOpenWithSystem()
                            }
                        },
                    )
                }
                ViewerShareActionCard(
                    badge = "SHARE",
                    badgeColor = p4d.good,
                    title = "分享给其他应用",
                    subtitle = "调起系统分享面板发送已校验原件",
                    onClick = {
                        showShareSheet = false
                        onShareFile()
                    },
                )
                if (matchingSaved != null) {
                    ViewerShareActionCard(
                        badge = "PATH",
                        badgeColor = p4d.sigRun,
                        title = "复制本地保存位置",
                        subtitle = matchingSaved.locationLabel,
                        onClick = {
                            showShareSheet = false
                            clipboard.setText(AnnotatedString(matchingSaved.locationLabel))
                            onCopyToast("已复制本地保存位置")
                        },
                    )
                } else {
                    ViewerShareActionCard(
                        badge = "SHA",
                        badgeColor = p4d.sigRun,
                        title = "复制文件名与 SHA-256 指纹",
                        subtitle = cached.sha256.take(24) + "…",
                        onClick = {
                            showShareSheet = false
                            clipboard.setText(
                                AnnotatedString("${cached.displayName}\nSHA-256: ${cached.sha256}")
                            )
                            onCopyToast("已复制文件名与 SHA-256 指纹")
                        },
                    )
                }
                Spacer(Modifier.height(10.dp))
            }
        }
    }

    // P1-R1-03: Explicit security confirmation before opening active HTML outside the offline sandbox
    if (showHtmlExternalWarning) {
        AlertDialog(
            onDismissRequest = { showHtmlExternalWarning = false },
            containerColor = p4d.floating,
            titleContentColor = p4d.text,
            textContentColor = p4d.textMuted,
            title = { Text("在沙箱外打开 HTML 文件？", fontSize = 16.sp, fontWeight = FontWeight.SemiBold) },
            text = {
                Text(
                    text = "应用内预览默认禁止 JavaScript 与外部网络请求。交由系统浏览器或其他应用打开后，该 HTML 中的脚本、跳转链接和外链资源将脱离本应用的离线沙箱限制，请确认来源可信后再继续。",
                    fontSize = 13.5.sp,
                    lineHeight = 20.sp,
                )
            },
            confirmButton = {
                Button(
                    onClick = {
                        showHtmlExternalWarning = false
                        onOpenWithSystem()
                    },
                    colors = ButtonDefaults.buttonColors(containerColor = p4d.brand, contentColor = p4d.brandFg),
                ) {
                    Text("确认用外部应用打开")
                }
            },
            dismissButton = {
                TextButton(onClick = { showHtmlExternalWarning = false }) {
                    Text("取消", color = p4d.textMuted)
                }
            },
        )
    }
}

@Composable
private fun ViewerShareActionCard(
    badge: String,
    badgeColor: Color,
    title: String,
    subtitle: String,
    onClick: () -> Unit,
) {
    val p4d = p4dColors()
    Surface(
        onClick = onClick,
        shape = RoundedCornerShape(8.dp),
        color = p4d.panel,
        border = BorderStroke(1.dp, p4d.line),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Box(
                modifier = Modifier
                    .size(36.dp)
                    .clip(RoundedCornerShape(6.dp))
                    .background(p4d.inset)
                    .border(1.dp, p4d.line, RoundedCornerShape(6.dp)),
                contentAlignment = Alignment.Center,
            ) {
                Text(badge, fontSize = 9.5.sp, fontFamily = FontFamily.Monospace, fontWeight = FontWeight.Bold, color = badgeColor)
            }
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(title, fontSize = 13.5.sp, fontWeight = FontWeight.Medium, color = p4d.text)
                Text(subtitle, fontSize = 11.5.sp, color = p4d.textFaint, maxLines = 1, overflow = TextOverflow.Ellipsis)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Loading & Error Stages
// ---------------------------------------------------------------------------

@Composable
private fun ChunkTransferLoadingStage(
    relativePath: String,
    receivedBytes: Long,
    totalBytes: Long,
    onCancel: () -> Unit,
) {
    val p4d = p4dColors()
    val progress = if (totalBytes > 0L) (receivedBytes.toFloat() / totalBytes.toFloat()).coerceIn(0f, 1f) else null
    val pct = progress?.let { (it * 100f).roundToInt() }

    Box(
        modifier = Modifier
            .fillMaxSize()
            .padding(24.dp),
        contentAlignment = Alignment.Center,
    ) {
        InsetCard(modifier = Modifier.fillMaxWidth()) {
            Column(
                modifier = Modifier.padding(18.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    DeliveryLoadingMark(18, p4d.brand)
                    Column(Modifier.weight(1f)) {
                        Text("正在读取文件…", fontSize = 14.sp, fontWeight = FontWeight.SemiBold, color = p4d.text)
                        Text(
                            text = relativePath,
                            fontSize = 11.5.sp,
                            fontFamily = FontFamily.Monospace,
                            color = p4d.textFaint,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }

                if (progress != null) {
                    LinearProgressIndicator(
                        progress = { progress },
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(5.dp)
                            .clip(RoundedCornerShape(3.dp)),
                        color = p4d.brand,
                        trackColor = p4d.inset,
                    )
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Text(
                            text = "${formatByteSize(receivedBytes)} / ${formatByteSize(totalBytes)}",
                            fontSize = 11.5.sp,
                            fontFamily = FontFamily.Monospace,
                            color = p4d.textMuted,
                            style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
                        )
                        Text(
                            text = "${pct}%",
                            fontSize = 11.5.sp,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.SemiBold,
                            color = p4d.accentInk,
                            style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
                        )
                    }
                } else {
                    LinearProgressIndicator(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(5.dp)
                            .clip(RoundedCornerShape(3.dp)),
                        color = p4d.brand,
                        trackColor = p4d.inset,
                    )
                }

                Text(
                    text = "端到端 mTLS 传输 · 原件 192 KiB 分块落盘前自动校验 SHA-256",
                    fontSize = 11.5.sp,
                    color = p4d.textFaint,
                )

                Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
                    OutlinedButton(
                        onClick = onCancel,
                        shape = RoundedCornerShape(8.dp),
                        border = BorderStroke(1.dp, p4d.lineStrong),
                    ) {
                        Text("取消", fontSize = 13.sp, color = p4d.text)
                    }
                }
            }
        }
    }
}

@Composable
private fun FileViewerErrorStage(
    error: RemoteFileException,
    relativePath: String,
    onRetry: () -> Unit,
    onLoadTextFallback: () -> Unit,
) {
    val p4d = p4dColors()
    val (title, icon) = when (error.kind) {
        RemoteFileErrorKind.PERMISSION_DENIED_FILE_BYTES ->
            "桌面端未开启文件原件读取权限" to Icons.Rounded.Lock
        RemoteFileErrorKind.PERMISSION_DENIED_READ_FILE ->
            "桌面端未开启工作区文件只读权限" to Icons.Rounded.Lock
        RemoteFileErrorKind.SECURITY_PATH_REJECTED ->
            "路径被服务端安全策略拒绝" to Icons.Rounded.Shield
        RemoteFileErrorKind.FILE_TOO_LARGE ->
            "文件超过 16 MiB 原件传输上限" to Icons.Rounded.ErrorOutline
        RemoteFileErrorKind.FILE_CHANGED_OR_CORRUPT ->
            "远端文件已变更或校验未通过" to Icons.Rounded.ErrorOutline
        RemoteFileErrorKind.NOT_FOUND ->
            "文件不存在或不在共享工作区内" to Icons.Rounded.ErrorOutline
        RemoteFileErrorKind.UNSUPPORTED_LEGACY_HOST ->
            "桌面端版本暂不支持二进制原件读取" to Icons.Rounded.ErrorOutline
        RemoteFileErrorKind.BUSY ->
            "桌面端文件通道繁忙" to Icons.Rounded.ErrorOutline
        RemoteFileErrorKind.GENERIC ->
            "文件加载失败" to Icons.Rounded.ErrorOutline
    }
    val isPermissionDenied = error.kind == RemoteFileErrorKind.PERMISSION_DENIED_FILE_BYTES ||
        error.kind == RemoteFileErrorKind.PERMISSION_DENIED_READ_FILE

    Box(
        modifier = Modifier
            .fillMaxSize()
            .padding(24.dp),
        contentAlignment = Alignment.Center,
    ) {
        InsetCard(
            borderColor = if (isPermissionDenied) p4d.wishBorder else p4d.lineStrong,
        ) {
            Column(
                modifier = Modifier.padding(18.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Icon(
                        imageVector = icon,
                        contentDescription = null,
                        modifier = Modifier.size(22.dp),
                        tint = if (isPermissionDenied) p4d.caution else p4d.bad,
                    )
                    Text(
                        text = title,
                        fontSize = 15.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = p4d.text,
                    )
                }

                Text(
                    text = error.message,
                    fontSize = 13.sp,
                    lineHeight = 20.sp,
                    color = p4d.textMuted,
                )

                if (isPermissionDenied) {
                    val hintText = if (error.kind == RemoteFileErrorKind.PERMISSION_DENIED_FILE_BYTES) {
                        "开启路径：桌面端「设置 → 远程访问 → 已配对设备权限 → 允许读取文件原件（16 MiB）」"
                    } else {
                        "开启路径：桌面端「设置 → 远程访问 → 已配对设备权限 → 允许读取工作区文件」"
                    }
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(6.dp))
                            .background(p4d.beacon)
                            .border(1.dp, p4d.wishBorder, RoundedCornerShape(6.dp))
                            .padding(horizontal = 10.dp, vertical = 8.dp),
                    ) {
                        Text(
                            text = hintText,
                            fontSize = 12.sp,
                            lineHeight = 18.sp,
                            color = p4d.accentInk,
                        )
                    }
                }

                Text(
                    text = relativePath,
                    fontSize = 11.sp,
                    fontFamily = FontFamily.Monospace,
                    color = p4d.textFaint,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End),
                ) {
                    if (error.canFallbackToTextPreview) {
                        OutlinedButton(
                            onClick = onLoadTextFallback,
                            shape = RoundedCornerShape(8.dp),
                            border = BorderStroke(1.dp, p4d.lineStrong),
                        ) {
                            Text("文本预览 (128 KiB)", fontSize = 12.5.sp, color = p4d.text)
                        }
                    }
                    if (error.kind != RemoteFileErrorKind.SECURITY_PATH_REJECTED) {
                        Button(
                            onClick = onRetry,
                            shape = RoundedCornerShape(8.dp),
                            colors = ButtonDefaults.buttonColors(
                                containerColor = p4d.brand,
                                contentColor = p4d.brandFg,
                            ),
                        ) {
                            Text("重试", fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Format 1: IMAGE (PNG / JPG / WebP / GIF) (`P2-R1-10`)
// ---------------------------------------------------------------------------

private data class DecodedImageInfo(
    val bitmap: Bitmap,
    val displayWidth: Int,
    val displayHeight: Int,
    val sampleSize: Int,
)

/**
 * P2-R3-10: Computes exact `ContentScale.Fit` drawn bounds inside `(box - 2 * insetPx)` using the
 * EXIF-rotated bitmap's real pixel dimensions, clamping X and Y independently so wide/tall images
 * can NEVER be dragged outside the visible viewport!
 */
private fun clampImageOffset(
    candidate: Offset,
    targetScale: Float,
    box: IntSize,
    imgWidth: Int,
    imgHeight: Int,
    insetPx: Float,
): Offset {
    if (targetScale <= 1f || box.width <= 0 || box.height <= 0 || imgWidth <= 0 || imgHeight <= 0) {
        return Offset.Zero
    }
    val availW = (box.width - insetPx * 2f).coerceAtLeast(1f)
    val availH = (box.height - insetPx * 2f).coerceAtLeast(1f)
    val fitScale = min(availW / imgWidth.toFloat(), availH / imgHeight.toFloat())
    val fitW = imgWidth.toFloat() * fitScale
    val fitH = imgHeight.toFloat() * fitScale
    val maxX = ((fitW * targetScale - box.width.toFloat()) / 2f).coerceAtLeast(0f)
    val maxY = ((fitH * targetScale - box.height.toFloat()) / 2f).coerceAtLeast(0f)
    return Offset(
        x = candidate.x.coerceIn(-maxX, maxX),
        y = candidate.y.coerceIn(-maxY, maxY),
    )
}

@Composable
private fun ImageViewerStage(cached: CachedRemoteFile) {
    val p4d = p4dColors()
    val config = LocalConfiguration.current
    val density = LocalDensity.current
    val imageInsetPx = with(density) { 12.dp.toPx() }
    val maxTargetPx = remember(config, density) {
        val w = with(density) { config.screenWidthDp.dp.roundToPx() }
        val h = with(density) { config.screenHeightDp.dp.roundToPx() }
        (maxOf(w, h) * 2).coerceIn(1024, 4096)
    }

    var decoded by remember(cached.identity) { mutableStateOf<DecodedImageInfo?>(null) }
    var decodeError by remember(cached.identity) { mutableStateOf<String?>(null) }
    var scale by remember(cached.identity) { mutableFloatStateOf(1f) }
    var offset by remember(cached.identity) { mutableStateOf(Offset.Zero) }
    var containerSize by remember(cached.identity) { mutableStateOf(IntSize.Zero) }
    var showCheckerboard by remember(cached.identity) { mutableStateOf(false) }

    val latestDecoded by rememberUpdatedState(decoded)

    fun clampForCurrent(candidate: Offset, targetScale: Float, box: IntSize = containerSize): Offset {
        val bmp = latestDecoded?.bitmap ?: return Offset.Zero
        return clampImageOffset(
            candidate = candidate,
            targetScale = targetScale,
            box = box,
            imgWidth = bmp.width,
            imgHeight = bmp.height,
            insetPx = imageInsetPx,
        )
    }

    LaunchedEffect(cached.identity, maxTargetPx) {
        decoded = null
        decodeError = null
        val res = withContext(Dispatchers.IO) { decodeImageSafely(cached.file, cached.mimeType, maxTargetPx) }
        res.onSuccess { decoded = it }
            .onFailure { decodeError = it.message ?: "图片解码失败" }
    }

    // Re-clamp pan offset whenever viewport size, decoded bitmap, or zoom scale changes
    LaunchedEffect(containerSize, scale, decoded) {
        offset = clampForCurrent(offset, scale, containerSize)
    }

    DisposableEffect(cached.identity) {
        onDispose {
            decoded = null
        }
    }

    Column(Modifier.fillMaxSize()) {
        // Toolbar (1:1 `.viewer-toolbar`, 25% step per Demo `P2-R1-10`)
        ViewerToolbarStrip {
            Text(
                text = "双指/按钮缩放 · ${(scale * 100f).roundToInt()}%",
                fontSize = 11.5.sp,
                fontFamily = FontFamily.Monospace,
                color = p4d.textMuted,
                style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
            )
            Row(horizontalArrangement = Arrangement.spacedBy(5.dp), verticalAlignment = Alignment.CenterVertically) {
                ViewerToolPill(
                    label = "棋盘底",
                    active = showCheckerboard,
                    onClick = { showCheckerboard = !showCheckerboard },
                )
                ViewerToolPill(label = "－", onClick = {
                    val prev = scale
                    val next = (prev - 0.25f).coerceIn(1f, 5f)
                    scale = next
                    offset = if (next <= 1f) {
                        Offset.Zero
                    } else {
                        clampForCurrent(offset * (next / prev), next, containerSize)
                    }
                })
                ViewerToolPill(label = "100%", active = scale == 1f, onClick = {
                    scale = 1f
                    offset = Offset.Zero
                })
                ViewerToolPill(label = "＋", onClick = {
                    val next = (scale + 0.25f).coerceIn(1f, 5f)
                    scale = next
                    offset = clampForCurrent(offset, next, containerSize)
                })
            }
        }

        Box(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f)
                .clipToBounds()
                .onSizeChanged { containerSize = it }
                .pointerInput(cached.identity) {
                    detectTapGestures(
                        onDoubleTap = { tapPos ->
                            if (scale > 1.05f) {
                                scale = 1f
                                offset = Offset.Zero
                            } else {
                                // P2-R1-10 + P2-R3-10: Double-tap 100% <-> 175% clamped by real ContentScale.Fit bounds
                                val nextScale = 1.75f
                                val center = Offset(size.width / 2f, size.height / 2f)
                                val focusDelta = (center - tapPos) * (nextScale - 1f)
                                scale = nextScale
                                offset = clampForCurrent(focusDelta, nextScale, size)
                            }
                        },
                    )
                }
                .pointerInput(cached.identity) {
                    detectTransformGestures { centroid, pan, zoom, _ ->
                        val prevScale = scale
                        val nextScale = (prevScale * zoom).coerceIn(1f, 5f)
                        scale = nextScale
                        offset = if (nextScale <= 1f) {
                            Offset.Zero
                        } else {
                            // P2-R1-10 + P2-R3-10: Focal pinch zoom clamped by real ContentScale.Fit bounds
                            val center = Offset(size.width / 2f, size.height / 2f)
                            val scaleFactor = nextScale / prevScale
                            val focusedOffset = (offset - (centroid - center)) * scaleFactor + (centroid - center) + pan
                            clampForCurrent(focusedOffset, nextScale, size)
                        }
                    }
                },
            contentAlignment = Alignment.Center,
        ) {
            if (showCheckerboard) {
                CheckerboardBackground(Modifier.fillMaxSize())
            }

            when {
                decodeError != null -> Text(
                    text = decodeError!!,
                    fontSize = 13.5.sp,
                    color = p4d.bad,
                    modifier = Modifier.padding(20.dp),
                )
                decoded == null -> DeliveryLoadingMark(22)
                else -> {
                    val info = decoded!!
                    // Bitmap is already transformed into its true EXIF orientation on IO thread,
                    // so `ContentScale.Fit` fits the exact rotated aspect ratio cleanly without clipping.
                    Image(
                        bitmap = info.bitmap.asImageBitmap(),
                        contentDescription = cached.displayName,
                        contentScale = ContentScale.Fit,
                        modifier = Modifier
                            .fillMaxSize()
                            .padding(12.dp)
                            .graphicsLayer {
                                scaleX = scale
                                scaleY = scale
                                translationX = offset.x
                                translationY = offset.y
                            },
                    )
                    // Metadata footer badge
                    Box(
                        modifier = Modifier
                            .align(Alignment.BottomCenter)
                            .padding(bottom = 10.dp)
                            .clip(RoundedCornerShape(5.dp))
                            .background(p4d.panel.copy(alpha = 0.92f))
                            .border(1.dp, p4d.line, RoundedCornerShape(5.dp))
                            .padding(horizontal = 10.dp, vertical = 4.dp),
                    ) {
                        val sampleNote = if (info.sampleSize > 1) " · 采样 1/${info.sampleSize}" else ""
                        Text(
                            text = "${info.displayWidth}×${info.displayHeight} px · ${cached.mimeType.substringAfter('/').uppercase()} · ${formatByteSize(cached.totalBytes)}$sampleNote · 双击复位",
                            fontSize = 10.5.sp,
                            fontFamily = FontFamily.Monospace,
                            color = p4d.textMuted,
                            style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
                        )
                    }
                }
            }
        }
    }
}

private fun decodeImageSafely(file: File, mimeType: String, maxTargetPx: Int): Result<DecodedImageInfo> = runCatching {
    val bounds = BitmapFactory.Options().apply {
        inJustDecodeBounds = true
    }
    BitmapFactory.decodeFile(file.absolutePath, bounds)
    val rawW = bounds.outWidth
    val rawH = bounds.outHeight
    require(rawW > 0 && rawH > 0) { "无法识别图片尺寸，文件可能已损坏" }
    require(rawW <= 32_768 && rawH <= 32_768) { "图片像素尺寸异常过大（${rawW}×${rawH}），已停止解码以防止内存溢出" }

    // Read EXIF orientation and build real Matrix so portrait/90/270-rotated images fit their true aspect ratio
    val exifMatrix = Matrix()
    var swapsDimensions = false
    if (mimeType == "image/jpeg" || mimeType == "image/webp") {
        runCatching {
            val exif = ExifInterface(file.absolutePath)
            when (exif.getAttributeInt(ExifInterface.TAG_ORIENTATION, ExifInterface.ORIENTATION_NORMAL)) {
                ExifInterface.ORIENTATION_ROTATE_90 -> {
                    exifMatrix.postRotate(90f)
                    swapsDimensions = true
                }
                ExifInterface.ORIENTATION_ROTATE_180 -> exifMatrix.postRotate(180f)
                ExifInterface.ORIENTATION_ROTATE_270 -> {
                    exifMatrix.postRotate(270f)
                    swapsDimensions = true
                }
                ExifInterface.ORIENTATION_FLIP_HORIZONTAL -> exifMatrix.postScale(-1f, 1f)
                ExifInterface.ORIENTATION_FLIP_VERTICAL -> exifMatrix.postScale(1f, -1f)
                ExifInterface.ORIENTATION_TRANSPOSE -> {
                    exifMatrix.postRotate(90f)
                    exifMatrix.postScale(-1f, 1f)
                    swapsDimensions = true
                }
                ExifInterface.ORIENTATION_TRANSVERSE -> {
                    exifMatrix.postRotate(270f)
                    exifMatrix.postScale(-1f, 1f)
                    swapsDimensions = true
                }
            }
        }
    }

    val needsTransform = !exifMatrix.isIdentity
    val budgetBytes = min(24L * 1024L * 1024L, Runtime.getRuntime().maxMemory() / 8L)
    // Reserve headroom for temporary coexistence during Matrix transform
    val decodeBudgetBytes = if (needsTransform) (budgetBytes / 2L).coerceAtLeast(2L * 1024L * 1024L) else budgetBytes

    var sampleSize = 1
    while (true) {
        val sw = (rawW / sampleSize).coerceAtLeast(1)
        val sh = (rawH / sampleSize).coerceAtLeast(1)
        val estBytes = sw.toLong() * sh.toLong() * 4L
        if (estBytes <= decodeBudgetBytes && sw <= maxTargetPx && sh <= maxTargetPx) {
            break
        }
        sampleSize *= 2
        if (sampleSize >= 64) break
    }

    // Decode and verify actual post-decode `allocationByteCount` against memory budget (`P2-R1-10`)
    var bmp: Bitmap? = null
    while (sampleSize <= 64) {
        val decodeOpts = BitmapFactory.Options().apply {
            inSampleSize = sampleSize
            inScaled = false
            inPreferredConfig = Bitmap.Config.ARGB_8888
        }
        val candidate = BitmapFactory.decodeFile(file.absolutePath, decodeOpts)
            ?: error("系统图片解码器返回空结果，请保存到本地后使用系统相册打开")
        if (candidate.allocationByteCount.toLong() <= decodeBudgetBytes) {
            bmp = candidate
            break
        }
        candidate.recycle()
        sampleSize *= 2
    }

    val decodedBitmap = bmp ?: error("图片解码后内存占用超出安全预算，请保存到本地后使用系统相册打开")
    val finalBitmap = if (needsTransform) {
        try {
            val transformed = Bitmap.createBitmap(
                decodedBitmap,
                0,
                0,
                decodedBitmap.width,
                decodedBitmap.height,
                exifMatrix,
                true,
            )
            if (transformed !== decodedBitmap) {
                decodedBitmap.recycle()
            }
            if (transformed.allocationByteCount.toLong() > budgetBytes) {
                transformed.recycle()
                error("旋转后图片内存占用超出安全预算，请保存到本地后使用系统相册打开")
            }
            transformed
        } catch (err: Throwable) {
            if (!decodedBitmap.isRecycled) decodedBitmap.recycle()
            throw err
        }
    } else {
        decodedBitmap
    }

    DecodedImageInfo(
        bitmap = finalBitmap,
        displayWidth = if (swapsDimensions) rawH else rawW,
        displayHeight = if (swapsDimensions) rawW else rawH,
        sampleSize = sampleSize,
    )
}

@Composable
private fun CheckerboardBackground(modifier: Modifier = Modifier) {
    val c1 = Color(0xFFCCCCCC)
    val c2 = Color(0xFF999999)
    Canvas(modifier = modifier) {
        val tile = 12.dp.toPx()
        var y = 0f
        var row = 0
        while (y < size.height) {
            var x = 0f
            var col = 0
            while (x < size.width) {
                drawRect(
                    color = if ((row + col) % 2 == 0) c1 else c2,
                    topLeft = Offset(x, y),
                    size = Size(tile, tile),
                )
                x += tile
                col++
            }
            y += tile
            row++
        }
    }
}

// ---------------------------------------------------------------------------
// Format 2: PDF (Native Android `android.graphics.pdf.PdfRenderer`, `P1-R1-06`, `P2-R1-11`)
// ---------------------------------------------------------------------------

private data class RenderedPdfPage(
    val pageIndex: Int,
    val bitmap: Bitmap,
)

private class PdfSessionHolder(
    private val fileDescriptor: ParcelFileDescriptor,
    private val renderer: PdfRenderer,
) {
    private val lock = Any()
    private val closedFlag = AtomicBoolean(false)
    val pageCount: Int = renderer.pageCount

    fun renderPage(pageIndex: Int, baseWidthPx: Int): Result<Bitmap?> = runCatching {
        synchronized(lock) {
            if (closedFlag.get()) return@runCatching null
            renderer.openPage(pageIndex).use { page ->
                require(page.width > 0 && page.height > 0) { "PDF 页面尺寸无效（${page.width}×${page.height}）" }
                val ratio = page.height.toDouble() / page.width.toDouble()
                // P1-R1-06: Account for old + new page bitmap coexistence -> half of 16 MiB / heap cap per bitmap
                val totalBudgetBytes = min(16L * 1024L * 1024L, Runtime.getRuntime().maxMemory() / 10L)
                val perPageBudgetBytes = (totalBudgetBytes / 2L).coerceAtLeast(2L * 1024L * 1024L)
                val maxDimensionPx = 4096

                var targetW = baseWidthPx.coerceAtMost(maxDimensionPx)
                var targetH = (targetW * ratio).roundToInt().coerceAtLeast(1)
                if (targetH > maxDimensionPx) {
                    targetH = maxDimensionPx
                    targetW = (targetH / ratio).roundToInt().coerceAtLeast(1)
                }
                while (targetW.toLong() * targetH.toLong() * 4L > perPageBudgetBytes && targetW > 240 && targetH > 240) {
                    targetW = (targetW * 3) / 4
                    targetH = (targetW * ratio).roundToInt().coerceAtLeast(1)
                }

                val finalBytes = targetW.toLong() * targetH.toLong() * 4L
                if (finalBytes > perPageBudgetBytes || targetW <= 0 || targetH <= 0 || targetW > maxDimensionPx || targetH > maxDimensionPx) {
                    error("该 PDF 页面比例异常（${page.width}×${page.height}），超出单页安全内存预算，请使用外部 PDF 应用打开。")
                }

                val bmp = Bitmap.createBitmap(targetW, targetH, Bitmap.Config.ARGB_8888)
                val canvas = AndroidCanvas(bmp)
                canvas.drawColor(AndroidColor.WHITE)
                page.render(bmp, null, null, PdfRenderer.Page.RENDER_MODE_FOR_DISPLAY)
                bmp
            }
        }
    }

    fun closeAsync() {
        if (!closedFlag.compareAndSet(false, true)) return
        CoroutineScope(Dispatchers.IO).launch {
            synchronized(lock) {
                runCatching { renderer.close() }
                runCatching { fileDescriptor.close() }
            }
        }
    }
}

@Composable
private fun PdfViewerStage(
    cached: CachedRemoteFile,
    onOpenExternal: () -> Unit,
) {
    val p4d = p4dColors()
    val config = LocalConfiguration.current
    val density = LocalDensity.current
    val baseRenderWidthPx = remember(config, density) {
        with(density) { (config.screenWidthDp.dp - 28.dp).roundToPx() }.coerceIn(480, 1800)
    }

    var session by remember(cached.identity) { mutableStateOf<PdfSessionHolder?>(null) }
    var isOpeningPdf by remember(cached.identity) { mutableStateOf(true) }
    var initError by remember(cached.identity) { mutableStateOf<String?>(null) }
    var pageRenderError by remember(cached.identity) { mutableStateOf<String?>(null) }
    var currentPage by remember(cached.identity) { mutableIntStateOf(0) }
    var zoomScale by remember(cached.identity) { mutableFloatStateOf(1f) }
    var renderedPage by remember(cached.identity) { mutableStateOf<RenderedPdfPage?>(null) }
    var isRenderingPage by remember(cached.identity) { mutableStateOf(false) }
    var showJumpDialog by remember(cached.identity) { mutableStateOf(false) }

    // P1-R2-08: Atomic ownership handoff across IO init + DisposableEffect cleanup so coroutine
    // cancellation during `withContext(Dispatchers.IO)` NEVER orphans a `PdfRenderer` or FD.
    val sessionOwnerRef = remember(cached.identity) { AtomicReference<PdfSessionHolder?>(null) }
    val disposedFlag = remember(cached.identity) { AtomicBoolean(false) }

    LaunchedEffect(cached.identity) {
        isOpeningPdf = true
        initError = null
        pageRenderError = null
        renderedPage = null
        try {
            val opened = withContext(Dispatchers.IO) {
                var pfd: ParcelFileDescriptor? = null
                var holder: PdfSessionHolder? = null
                try {
                    pfd = ParcelFileDescriptor.open(cached.file, ParcelFileDescriptor.MODE_READ_ONLY)
                    val renderer = PdfRenderer(pfd)
                    holder = PdfSessionHolder(pfd, renderer)
                    // Publish ownership BEFORE leaving Dispatchers.IO and re-check `disposedFlag`
                    // under sequentially consistent atomics so at least one side guarantees `closeAsync()`.
                    if (disposedFlag.get() || !sessionOwnerRef.compareAndSet(null, holder)) {
                        holder.closeAsync()
                        holder = null
                        Result.success(null)
                    } else if (disposedFlag.get()) {
                        sessionOwnerRef.getAndSet(null)?.closeAsync()
                        holder = null
                        Result.success(null)
                    } else {
                        val published = holder
                        holder = null
                        Result.success(published)
                    }
                } catch (err: Exception) {
                    if (holder != null) {
                        holder.closeAsync()
                    } else {
                        runCatching { pfd?.close() }
                    }
                    Result.failure(err)
                }
            }
            isOpeningPdf = false
            opened.onSuccess { holder ->
                if (holder == null) return@onSuccess
                if (disposedFlag.get()) {
                    sessionOwnerRef.getAndSet(null)?.closeAsync()
                } else {
                    session = holder
                }
            }.onFailure { err ->
                initError = "无法解析该 PDF（可能受密码保护或格式损坏）：${err.message ?: "PdfRenderer 错误"}"
            }
        } catch (ce: CancellationException) {
            sessionOwnerRef.getAndSet(null)?.closeAsync()
            throw ce
        }
    }

    DisposableEffect(cached.identity) {
        onDispose {
            disposedFlag.set(true)
            renderedPage = null
            sessionOwnerRef.getAndSet(null)?.closeAsync()
            session = null
        }
    }

    // Render active page on Dispatchers.IO; clears old pageRenderError & tracks exact pageIndex (`P1-R1-06`)
    LaunchedEffect(session, currentPage, baseRenderWidthPx) {
        val activeSession = session ?: return@LaunchedEffect
        if (activeSession.pageCount <= 0) return@LaunchedEffect
        val targetIdx = currentPage.coerceIn(0, activeSession.pageCount - 1)
        isRenderingPage = true
        pageRenderError = null
        val rendered = withContext(Dispatchers.IO) {
            activeSession.renderPage(targetIdx, baseRenderWidthPx)
        }
        if (currentPage.coerceIn(0, activeSession.pageCount - 1) != targetIdx) {
            return@LaunchedEffect
        }
        isRenderingPage = false
        rendered.onSuccess { bmp ->
            if (bmp != null) {
                renderedPage = RenderedPdfPage(targetIdx, bmp)
                pageRenderError = null
            }
        }.onFailure { err ->
            pageRenderError = "渲染第 ${targetIdx + 1} 页失败：${err.message}"
        }
    }

    val totalPages = session?.pageCount ?: 0

    Column(Modifier.fillMaxSize()) {
        // PDF Toolbar (1:1 Demo D:1666-1675: short docs <= 12 pages use a SINGLE row with P1..PN + prev/next;
        // long docs > 12 pages preserve dedicated quick-jump & zoom controls)
        if (totalPages in 1..12) {
            ViewerToolbarStrip {
                Row(
                    modifier = Modifier
                        .weight(1f)
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    for (i in 0 until totalPages) {
                        ViewerToolPill(
                            label = "P${i + 1}",
                            active = i == currentPage,
                            onClick = { currentPage = i },
                        )
                    }
                }
                Spacer(Modifier.width(8.dp))
                Row(
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    ViewerToolPill(
                        label = "‹",
                        enabled = currentPage > 0,
                        onClick = { currentPage = (currentPage - 1).coerceAtLeast(0) },
                    )
                    Text(
                        text = "${currentPage + 1} / $totalPages",
                        fontSize = 12.sp,
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.SemiBold,
                        color = p4d.text,
                        modifier = if (totalPages > 1) Modifier.clickable { showJumpDialog = true } else Modifier,
                        style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
                    )
                    ViewerToolPill(
                        label = "›",
                        enabled = currentPage + 1 < totalPages,
                        onClick = { currentPage = (currentPage + 1).coerceAtMost((totalPages - 1).coerceAtLeast(0)) },
                    )
                }
            }
        } else {
            ViewerToolbarStrip {
                Row(
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    ViewerToolPill(
                        label = "‹",
                        enabled = currentPage > 0,
                        onClick = { currentPage = (currentPage - 1).coerceAtLeast(0) },
                    )
                    ViewerToolPill(
                        label = if (totalPages > 0) "${currentPage + 1} / $totalPages" else "0 / 0",
                        enabled = totalPages > 1,
                        onClick = { if (totalPages > 1) showJumpDialog = true },
                    )
                    ViewerToolPill(
                        label = "›",
                        enabled = currentPage + 1 < totalPages,
                        onClick = { currentPage = (currentPage + 1).coerceAtMost((totalPages - 1).coerceAtLeast(0)) },
                    )
                }
                Row(horizontalArrangement = Arrangement.spacedBy(4.dp), verticalAlignment = Alignment.CenterVertically) {
                    ViewerToolPill(label = "－", onClick = { zoomScale = (zoomScale - 0.25f).coerceIn(0.75f, 3f) })
                    ViewerToolPill(
                        label = "${(zoomScale * 100f).roundToInt()}%",
                        active = zoomScale == 1f,
                        onClick = { zoomScale = 1f },
                    )
                    ViewerToolPill(label = "＋", onClick = { zoomScale = (zoomScale + 0.25f).coerceIn(0.75f, 3f) })
                }
            }
            if (totalPages > 12) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .background(p4d.panel)
                        .padding(horizontal = 12.dp, vertical = 6.dp),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Row(horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                        ViewerToolPill(label = "首页", active = currentPage == 0, onClick = { currentPage = 0 })
                        ViewerToolPill(label = "-10", enabled = currentPage > 0, onClick = { currentPage = (currentPage - 10).coerceAtLeast(0) })
                        ViewerToolPill(label = "+10", enabled = currentPage + 1 < totalPages, onClick = { currentPage = (currentPage + 10).coerceAtMost(totalPages - 1) })
                        ViewerToolPill(label = "末页", active = currentPage == totalPages - 1, onClick = { currentPage = totalPages - 1 })
                    }
                    ViewerToolPill(label = "跳转页码", onClick = { showJumpDialog = true })
                }
                Box(Modifier.fillMaxWidth().height(1.dp).background(p4d.line))
            }
        }

        Box(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f)
                .clipToBounds()
                .pointerInput(cached.identity) {
                    detectTapGestures(
                        onDoubleTap = {
                            zoomScale = if (zoomScale > 1.05f) 1f else 1.75f
                        },
                    )
                },
            contentAlignment = Alignment.Center,
        ) {
            val activeError = initError ?: pageRenderError
            val matchingPage = renderedPage?.takeIf { it.pageIndex == currentPage }
            when {
                isOpeningPdf -> DeliveryLoadingMark(22)
                activeError != null -> Column(
                    modifier = Modifier.padding(24.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Text(activeError, fontSize = 13.5.sp, color = p4d.bad, textAlign = TextAlign.Center)
                    OutlinedButton(onClick = onOpenExternal) {
                        Text("尝试用外部 PDF 应用打开", color = p4d.accentInk)
                    }
                }
                matchingPage == null -> DeliveryLoadingMark(22)
                else -> {
                    Column(
                        modifier = Modifier
                            .fillMaxSize()
                            .verticalScroll(rememberScrollState())
                            .horizontalScroll(rememberScrollState())
                            .padding(14.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        val pageWidthDp = with(density) { (baseRenderWidthPx * zoomScale).toDp() }
                        Surface(
                            shape = RoundedCornerShape(6.dp),
                            border = BorderStroke(1.dp, p4d.lineStrong),
                            color = Color.White,
                        ) {
                            Image(
                                bitmap = matchingPage.bitmap.asImageBitmap(),
                                contentDescription = "PDF 第 ${matchingPage.pageIndex + 1} 页",
                                contentScale = ContentScale.FillWidth,
                                modifier = Modifier.width(pageWidthDp),
                            )
                        }
                        Text(
                            text = if (isRenderingPage) {
                                "正在渲染第 ${currentPage + 1} 页…"
                            } else {
                                "PdfRenderer 原生渲染 · 第 ${matchingPage.pageIndex + 1} 页，共 $totalPages 页"
                            },
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            color = p4d.textFaint,
                            style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
                        )
                    }
                }
            }
        }
    }

    if (showJumpDialog && totalPages > 1) {
        var input by remember(totalPages, currentPage) { mutableStateOf("${currentPage + 1}") }
        AlertDialog(
            onDismissRequest = { showJumpDialog = false },
            containerColor = p4d.floating,
            titleContentColor = p4d.text,
            textContentColor = p4d.textMuted,
            title = { Text("跳转页码（1 ~ $totalPages）", fontSize = 15.5.sp, fontWeight = FontWeight.SemiBold) },
            text = {
                OutlinedTextField(
                    value = input,
                    onValueChange = { raw -> input = raw.filter { it.isDigit() }.take(6) },
                    singleLine = true,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                    label = { Text("输入页码") },
                )
            },
            confirmButton = {
                Button(
                    onClick = {
                        val parsed = input.toIntOrNull()
                        if (parsed != null && parsed in 1..totalPages) {
                            currentPage = parsed - 1
                            showJumpDialog = false
                        }
                    },
                    colors = ButtonDefaults.buttonColors(containerColor = p4d.brand, contentColor = p4d.brandFg),
                ) {
                    Text("跳转")
                }
            },
            dismissButton = {
                TextButton(onClick = { showJumpDialog = false }) {
                    Text("取消", color = p4d.textMuted)
                }
            },
        )
    }
}

// ---------------------------------------------------------------------------
// Format 3: TEXT / CODE / MARKDOWN / JSON (`P1-R1-05`)
// ---------------------------------------------------------------------------

private const val MAX_JSON_PRETTY_PRINT_CHARS = 256 * 1024
private const val MAX_CODE_SEGMENT_CHARS = 2_000

private data class CodeVisualLine(
    val lineLabel: String,
    val content: String,
)

@Composable
private fun TextCodeViewerStage(
    file: File?,
    fileIdentityKey: String,
    rawTextOverride: String?,
    format: RemoteFileFormat,
    previewLimitBytes: Int,
    truncatedOverride: Boolean?,
    totalBytes: Long,
    canExpandPreview: Boolean,
    onExpandPreview: () -> Unit,
    onFetchOriginal: (() -> Unit)?,
    onCopy: (String) -> Unit,
) {
    val p4d = p4dColors()
    var loadedText by remember(fileIdentityKey, rawTextOverride, previewLimitBytes) { mutableStateOf(rawTextOverride) }
    var loadedTruncated by remember(fileIdentityKey, rawTextOverride, previewLimitBytes) {
        mutableStateOf(truncatedOverride ?: false)
    }
    var loadError by remember(fileIdentityKey, rawTextOverride, previewLimitBytes) { mutableStateOf<String?>(null) }

    val supportsRenderedView = format == RemoteFileFormat.MARKDOWN || format == RemoteFileFormat.JSON
    var renderMode by remember(fileIdentityKey, format) { mutableStateOf(supportsRenderedView) }
    var softWrap by remember(fileIdentityKey) { mutableStateOf(false) }

    // Background IO bounded UTF-8 prefix read (`P1-R1-05` — NEVER `readBytes()` on 16 MiB!)
    LaunchedEffect(fileIdentityKey, rawTextOverride, previewLimitBytes) {
        if (rawTextOverride != null) {
            loadedText = rawTextOverride
            loadedTruncated = truncatedOverride ?: false
            loadError = null
            return@LaunchedEffect
        }
        if (file != null) {
            val res = withContext(Dispatchers.IO) {
                RemoteFileTransfer.readVerifiedUtf8Prefix(file, previewLimitBytes)
            }
            if (res == null) {
                loadError = "文件不是有效的 UTF-8 文本编码，请保存到本地后查看。"
            } else {
                loadedText = res.first
                loadedTruncated = res.second
                loadError = null
            }
        }
    }

    val text = loadedText

    // Background JSON formatting (`<= 256 KiB`) on Dispatchers.Default (NEVER synchronously in remember!)
    var formattedJson by remember(fileIdentityKey, text, format) { mutableStateOf<String?>(null) }
    LaunchedEffect(text, format) {
        formattedJson = if (format == RemoteFileFormat.JSON && !text.isNullOrBlank() && text.length <= MAX_JSON_PRETTY_PRINT_CHARS) {
            withContext(Dispatchers.Default) {
                runCatching {
                    val trimmed = text.trim()
                    when {
                        trimmed.startsWith("{") -> JSONObject(trimmed).toString(2)
                        trimmed.startsWith("[") -> JSONArray(trimmed).toString(2)
                        else -> null
                    }
                }.getOrNull()
            }
        } else {
            null
        }
    }

    // Background Markdown block parsing on Dispatchers.Default for virtualized LazyColumn (`P1-R1-05`)
    var markdownBlocks by remember(fileIdentityKey, text, format, renderMode) { mutableStateOf<List<MarkdownBlock>?>(null) }
    LaunchedEffect(text, format, renderMode) {
        markdownBlocks = if (format == RemoteFileFormat.MARKDOWN && renderMode && !text.isNullOrEmpty()) {
            withContext(Dispatchers.Default) { parseMarkdownBlocks(text) }
        } else {
            null
        }
    }

    val displayedCode = remember(text, format, renderMode, formattedJson) {
        if (format == RemoteFileFormat.JSON && renderMode && formattedJson != null) {
            formattedJson!!
        } else {
            text.orEmpty()
        }
    }

    Column(Modifier.fillMaxSize()) {
        // Toolbar (1:1 `.viewer-toolbar`)
        ViewerToolbarStrip {
            Row(horizontalArrangement = Arrangement.spacedBy(4.dp), verticalAlignment = Alignment.CenterVertically) {
                if (format == RemoteFileFormat.MARKDOWN) {
                    ViewerToolPill(label = "排版渲染", active = renderMode, onClick = { renderMode = true })
                    ViewerToolPill(label = "等宽源码", active = !renderMode, onClick = { renderMode = false })
                } else if (format == RemoteFileFormat.JSON) {
                    ViewerToolPill(
                        label = "格式化",
                        active = renderMode,
                        enabled = (text?.length ?: 0) <= MAX_JSON_PRETTY_PRINT_CHARS,
                        onClick = { renderMode = true },
                    )
                    ViewerToolPill(label = "原始源码", active = !renderMode, onClick = { renderMode = false })
                } else {
                    Text(
                        text = "等宽源码 · 行号",
                        fontSize = 11.5.sp,
                        fontFamily = FontFamily.Monospace,
                        color = p4d.textMuted,
                    )
                }
            }
            Row(horizontalArrangement = Arrangement.spacedBy(5.dp), verticalAlignment = Alignment.CenterVertically) {
                if (!renderMode || format == RemoteFileFormat.JSON) {
                    ViewerToolPill(label = "换行", active = softWrap, onClick = { softWrap = !softWrap })
                }
                if (!text.isNullOrEmpty()) {
                    ViewerToolPill(label = "复制内容", onClick = { onCopy(text) })
                }
            }
        }

        if (loadedTruncated) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .background(p4d.beacon)
                    .padding(horizontal = 12.dp, vertical = 7.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text(
                    text = "预览前 ${formatByteSize(previewLimitBytes.toLong())}（总计 ${formatByteSize(totalBytes)}）",
                    modifier = Modifier.weight(1f),
                    fontSize = 11.5.sp,
                    color = p4d.accentInk,
                    style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
                )
                if (canExpandPreview) {
                    Text(
                        text = "扩至 512 KiB",
                        fontSize = 11.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = p4d.accentInk,
                        modifier = Modifier.clickable(onClick = onExpandPreview),
                    )
                }
                if (onFetchOriginal != null) {
                    Text(
                        text = "拉取原件",
                        fontSize = 11.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = p4d.brand,
                        modifier = Modifier.clickable(onClick = onFetchOriginal),
                    )
                }
            }
            Box(Modifier.fillMaxWidth().height(1.dp).background(p4d.wishBorder))
        }

        Box(Modifier.fillMaxWidth().weight(1f)) {
            when {
                loadError != null -> Box(Modifier.fillMaxSize().padding(20.dp), contentAlignment = Alignment.Center) {
                    Text(loadError!!, fontSize = 13.5.sp, color = p4d.bad)
                }
                text == null -> Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                    DeliveryLoadingMark(20)
                }
                text.isEmpty() -> Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                    Text("空文件（0 B）", fontSize = 13.5.sp, color = p4d.textMuted)
                }
                format == RemoteFileFormat.MARKDOWN && renderMode -> {
                    val blocks = markdownBlocks
                    if (blocks == null) {
                        Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                            DeliveryLoadingMark(20)
                        }
                    } else {
                        // P1-R1-05: Virtualized LazyColumn rendering for Markdown documents
                        LazyColumn(
                            modifier = Modifier
                                .fillMaxSize()
                                .background(p4d.bg),
                            contentPadding = PaddingValues(16.dp),
                            verticalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            items(blocks) { block ->
                                MarkdownBlockItem(block = block, compact = false, selectable = true)
                            }
                        }
                    }
                }
                else -> {
                    LineNumberedCodeView(
                        code = displayedCode,
                        softWrap = softWrap,
                    )
                }
            }
        }
    }
}

/**
 * Virtualized line-numbered code viewer (`P1-R1-05`):
 * - Splits lines and chunks ultra-long single lines (`> 2,000 chars`) on `Dispatchers.Default`
 *   so a 16 MiB single-line JSON never freezes UI text layout!
 * - Uses per-line horizontal scroll states so long lines never corrupt short lines' scroll positions.
 */
@Composable
private fun LineNumberedCodeView(
    code: String,
    softWrap: Boolean,
) {
    val p4d = p4dColors()
    var visualLines by remember(code) { mutableStateOf<List<CodeVisualLine>?>(null) }

    LaunchedEffect(code) {
        visualLines = withContext(Dispatchers.Default) {
            val out = ArrayList<CodeVisualLine>()
            var lineNumber = 1
            var start = 0
            val len = code.length
            while (start <= len) {
                val nl = code.indexOf('\n', start)
                val end = if (nl == -1) len else nl
                val rawLine = code.substring(start, end).removeSuffix("\r").replace("\t", "    ")
                if (rawLine.length <= MAX_CODE_SEGMENT_CHARS) {
                    out.add(CodeVisualLine(lineNumber.toString(), rawLine.ifEmpty { " " }))
                } else {
                    var segStart = 0
                    while (segStart < rawLine.length) {
                        val segEnd = min(segStart + MAX_CODE_SEGMENT_CHARS, rawLine.length)
                        val label = if (segStart == 0) lineNumber.toString() else "↪"
                        out.add(CodeVisualLine(label, rawLine.substring(segStart, segEnd)))
                        segStart = segEnd
                    }
                }
                lineNumber++
                if (nl == -1) break
                start = nl + 1
            }
            out
        }
    }

    val rows = visualLines
    if (rows == null) {
        Box(Modifier.fillMaxSize().background(p4d.inset), contentAlignment = Alignment.Center) {
            DeliveryLoadingMark(20)
        }
        return
    }

    val lineNumWidth = remember(rows.size) {
        when {
            rows.size >= 10_000 -> 50.dp
            rows.size >= 1_000 -> 44.dp
            else -> 38.dp
        }
    }

    SelectionContainer {
        LazyColumn(
            modifier = Modifier
                .fillMaxSize()
                .background(p4d.inset),
            contentPadding = PaddingValues(vertical = 8.dp),
        ) {
            items(rows) { row ->
                val rowScroll = rememberScrollState()
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.Top,
                ) {
                    Text(
                        text = row.lineLabel,
                        modifier = Modifier
                            .width(lineNumWidth)
                            .padding(end = 8.dp, start = 4.dp),
                        textAlign = TextAlign.End,
                        fontSize = 12.sp,
                        lineHeight = 19.sp,
                        fontFamily = FontFamily.Monospace,
                        color = p4d.textGhost,
                        style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
                    )
                    Box(
                        modifier = Modifier
                            .width(1.dp)
                            .height(19.dp)
                            .background(p4d.line),
                    )
                    Text(
                        text = row.content,
                        modifier = Modifier
                            .weight(1f)
                            .then(if (!softWrap) Modifier.horizontalScroll(rowScroll) else Modifier)
                            .padding(horizontal = 10.dp),
                        fontSize = 12.5.sp,
                        lineHeight = 19.sp,
                        fontFamily = FontFamily.Monospace,
                        color = p4d.text,
                        softWrap = softWrap,
                    )
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Format 4: HTML (Strictly Sandboxed WebView <-> HTML Source, `P1-R1-01`)
// ---------------------------------------------------------------------------

@Composable
private fun HtmlViewerStage(
    cached: CachedRemoteFile?,
    rawTextOverride: String?,
    truncated: Boolean,
    onCopy: (String) -> Unit,
) {
    val p4d = p4dColors()
    val stateKey = cached?.identity?.toString() ?: rawTextOverride.hashCode().toString()
    var htmlText by remember(stateKey) { mutableStateOf(rawTextOverride) }
    var loadError by remember(stateKey) { mutableStateOf<String?>(null) }
    // Security default (Architecture Section 6.2): start in HTML Source mode; user toggles into Sandboxed Preview.
    var previewMode by remember(stateKey) { mutableStateOf(false) }
    var softWrap by remember(stateKey) { mutableStateOf(false) }
    var sandboxNotice by remember(stateKey) { mutableStateOf<String?>(null) }

    val fileSize = cached?.totalBytes ?: rawTextOverride?.toByteArray()?.size?.toLong() ?: 0L
    val tooLargeForSandbox = fileSize > RemoteFileTransfer.MAX_HTML_PREVIEW_BYTES
    val isVerifiedEligibleOriginal = cached != null && cached.htmlPreviewEligible && !cached.fromLegacyPreview

    LaunchedEffect(stateKey) {
        if (rawTextOverride != null) {
            htmlText = rawTextOverride
            return@LaunchedEffect
        }
        val file = cached?.file
        if (file != null) {
            val decoded = withContext(Dispatchers.IO) {
                RemoteFileTransfer.readVerifiedUtf8Prefix(file, RemoteFileTransfer.MAX_HTML_PREVIEW_BYTES.toInt())
            }
            if (decoded == null) {
                loadError = "HTML 文件包含无效的 UTF-8 编码，无法预览。"
            } else {
                htmlText = decoded.first
            }
        }
    }

    // P1-R1-01: Sandbox preview ONLY for complete, strictly UTF-8, verified HTML originals <= 512 KiB!
    // Legacy `read_file` previews stay strictly Source-only.
    val canPreview = isVerifiedEligibleOriginal &&
        !htmlText.isNullOrBlank() &&
        !truncated &&
        !tooLargeForSandbox &&
        loadError == null

    Column(Modifier.fillMaxSize()) {
        ViewerToolbarStrip {
            Row(horizontalArrangement = Arrangement.spacedBy(4.dp), verticalAlignment = Alignment.CenterVertically) {
                ViewerToolPill(
                    label = "HTML 源码",
                    active = !previewMode,
                    onClick = { previewMode = false },
                )
                ViewerToolPill(
                    label = "隔离预览",
                    active = previewMode,
                    enabled = canPreview,
                    onClick = {
                        sandboxNotice = null
                        previewMode = true
                    },
                )
            }
            Row(horizontalArrangement = Arrangement.spacedBy(5.dp), verticalAlignment = Alignment.CenterVertically) {
                if (!previewMode) {
                    ViewerToolPill(label = "换行", active = softWrap, onClick = { softWrap = !softWrap })
                } else {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        P4dStatusDot(color = p4d.good, size = 5.5.dp)
                        Text("无 JS · 禁网沙箱", fontSize = 10.5.sp, color = p4d.good)
                    }
                }
                if (!htmlText.isNullOrEmpty()) {
                    ViewerToolPill(label = "复制源码", onClick = { onCopy(htmlText!!) })
                }
            }
        }

        val bannerText = when {
            sandboxNotice != null -> sandboxNotice
            cached == null -> "文本预览模式仅展示 HTML 源码；拉取完整校验原件（≤ 512 KiB）后可启用静态沙箱预览。"
            truncated -> "截断的 HTML 片段仅展示源码，请拉取完整原件后再启用沙箱预览。"
            tooLargeForSandbox -> "HTML 体积超过 512 KiB 沙箱限制，仅展示源码（可保存到本地查看）。"
            !cached.htmlPreviewEligible -> "未检测到可安全静态渲染的 HTML 文档结构，仅展示源码。"
            else -> null
        }

        if (bannerText != null) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .background(p4d.beacon)
                    .padding(horizontal = 12.dp, vertical = 6.dp),
            ) {
                Text(bannerText, fontSize = 11.5.sp, color = p4d.accentInk)
            }
            Box(Modifier.fillMaxWidth().height(1.dp).background(p4d.wishBorder))
        }

        Box(Modifier.fillMaxWidth().weight(1f)) {
            when {
                loadError != null -> Box(Modifier.fillMaxSize().padding(20.dp), contentAlignment = Alignment.Center) {
                    Text(loadError!!, fontSize = 13.5.sp, color = p4d.bad)
                }
                htmlText == null -> Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                    DeliveryLoadingMark(20)
                }
                previewMode && canPreview -> SandboxedHtmlWebView(
                    rawHtml = htmlText!!,
                    onFallbackToSource = { reason ->
                        previewMode = false
                        sandboxNotice = reason
                    },
                )
                else -> LineNumberedCodeView(
                    code = htmlText!!,
                    softWrap = softWrap,
                )
            }
        }
    }
}

@SuppressLint("SetJavaScriptEnabled")
@Composable
private fun SandboxedHtmlWebView(
    rawHtml: String,
    onFallbackToSource: (String) -> Unit,
) {
    val p4d = p4dColors()
    val ephemeralBaseUrl = remember(rawHtml) {
        "https://p4d-preview-${UUID.randomUUID()}.invalid/"
    }

    // P1-R1-01: ALWAYS wrap in a client-controlled document head placing CSP BEFORE EVERY byte of
    // untrusted HTML. Never regex-hunt `<head>` (which comments, `<header>`, attributes, or early
    // `<base>`/`<meta http-equiv="refresh">` could bypass).
    val wrappedHtml = remember(rawHtml) {
        val cspMeta = """<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'none'; style-src 'unsafe-inline'; img-src 'none'; font-src 'none'; connect-src 'none'; media-src 'none'; object-src 'none'; frame-src 'none'; base-uri 'none'; form-action 'none';">"""
        val cleanPayload = rawHtml.removePrefix("\uFEFF")
        "<!DOCTYPE html><html><head><meta charset=\"UTF-8\">$cspMeta</head><body>$cleanPayload</body></html>"
    }

    var webViewRef by remember { mutableStateOf<WebView?>(null) }

    // P1-R1-01: Independent runCatching blocks so earlier failures NEVER skip `destroy()`!
    DisposableEffect(ephemeralBaseUrl) {
        onDispose {
            webViewRef?.let { wv ->
                runCatching { wv.stopLoading() }
                runCatching { wv.loadUrl("about:blank") }
                runCatching { (wv.parent as? ViewGroup)?.removeView(wv) }
                runCatching { wv.clearHistory() }
                runCatching { wv.removeAllViews() }
                runCatching { wv.destroy() }
            }
            webViewRef = null
        }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(p4d.inset)
            .padding(10.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = "离线静态沙箱（禁脚本 / 禁外链 / 禁本地文件与网络加载）",
                fontSize = 11.sp,
                color = p4d.textMuted,
            )
            Text("CSP: strict", fontSize = 10.5.sp, fontFamily = FontFamily.Monospace, color = p4d.textFaint)
        }

        Surface(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f),
            shape = RoundedCornerShape(8.dp),
            border = BorderStroke(1.dp, p4d.lineStrong),
            color = p4d.panel,
        ) {
            AndroidView(
                modifier = Modifier.fillMaxSize(),
                factory = { ctx ->
                    try {
                        WebView(ctx).apply {
                            webViewRef = this
                            setBackgroundColor(AndroidColor.TRANSPARENT)

                            // Strict Sandbox Settings (ALL required locks applied before loading)
                            settings.javaScriptEnabled = false
                            settings.javaScriptCanOpenWindowsAutomatically = false
                            settings.allowFileAccess = false
                            settings.allowContentAccess = false
                            @Suppress("DEPRECATION")
                            settings.allowFileAccessFromFileURLs = false
                            @Suppress("DEPRECATION")
                            settings.allowUniversalAccessFromFileURLs = false
                            settings.blockNetworkLoads = true
                            settings.blockNetworkImage = true
                            settings.domStorageEnabled = false
                            settings.databaseEnabled = false
                            settings.cacheMode = WebSettings.LOAD_NO_CACHE
                            settings.mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
                            settings.setSupportMultipleWindows(false)
                            settings.setGeolocationEnabled(false)
                            settings.builtInZoomControls = true
                            settings.displayZoomControls = false
                            runCatching {
                                CookieManager.getInstance().setAcceptThirdPartyCookies(this, false)
                            }

                            var initialLoadConsumed = false

                            webViewClient = object : WebViewClient() {
                                override fun shouldOverrideUrlLoading(
                                    view: WebView?,
                                    request: WebResourceRequest?,
                                ): Boolean = true

                                @Suppress("DEPRECATION")
                                override fun shouldOverrideUrlLoading(view: WebView?, url: String?): Boolean = true

                                override fun shouldInterceptRequest(
                                    view: WebView?,
                                    request: WebResourceRequest?,
                                ): WebResourceResponse = WebResourceResponse(
                                    "text/plain",
                                    "utf-8",
                                    403,
                                    "Blocked by Sandbox",
                                    emptyMap(),
                                    ByteArrayInputStream(ByteArray(0)),
                                )

                                override fun onPageStarted(view: WebView?, url: String?, favicon: Bitmap?) {
                                    // P1-R1-01: Allow ONLY the single initial synthetic load of `ephemeralBaseUrl`!
                                    if (!initialLoadConsumed && url == ephemeralBaseUrl) {
                                        initialLoadConsumed = true
                                    } else {
                                        view?.stopLoading()
                                    }
                                }

                                override fun onRenderProcessGone(
                                    view: WebView?,
                                    detail: RenderProcessGoneDetail?,
                                ): Boolean {
                                    Handler(Looper.getMainLooper()).post {
                                        onFallbackToSource("渲染进程异常退出，已安全回退至 HTML 源码视图。")
                                    }
                                    return true
                                }
                            }

                            webChromeClient = object : WebChromeClient() {
                                override fun onPermissionRequest(request: PermissionRequest?) {
                                    request?.deny()
                                }

                                override fun onJsAlert(view: WebView?, url: String?, message: String?, result: JsResult?): Boolean {
                                    result?.cancel()
                                    return true
                                }

                                override fun onJsConfirm(view: WebView?, url: String?, message: String?, result: JsResult?): Boolean {
                                    result?.cancel()
                                    return true
                                }

                                override fun onJsPrompt(
                                    view: WebView?,
                                    url: String?,
                                    message: String?,
                                    defaultValue: String?,
                                    result: JsPromptResult?,
                                ): Boolean {
                                    result?.cancel()
                                    return true
                                }
                            }

                            loadDataWithBaseURL(
                                ephemeralBaseUrl,
                                wrappedHtml,
                                "text/html",
                                "UTF-8",
                                null,
                            )
                        }
                    } catch (err: Throwable) {
                        // P1-R1-01: Graceful fallback if system WebView provider is missing/updating
                        Handler(Looper.getMainLooper()).post {
                            onFallbackToSource("当前设备系统 WebView 暂不可用，已回退至 HTML 源码视图（${err.message ?: "初始化失败"}）。")
                        }
                        View(ctx)
                    }
                },
            )
        }
    }
}

// ---------------------------------------------------------------------------
// Unsupported Binary Fallback Stage (safe download only — no direct execution or share, `P2-R2-02`)
// ---------------------------------------------------------------------------

@Composable
private fun BinaryFileFallbackStage(
    cached: CachedRemoteFile,
    onSaveLocal: () -> Unit,
    onCopySha256: () -> Unit,
) {
    val p4d = p4dColors()
    Box(
        modifier = Modifier
            .fillMaxSize()
            .padding(24.dp),
        contentAlignment = Alignment.Center,
    ) {
        InsetCard {
            Column(
                modifier = Modifier.padding(18.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Text(cached.displayName, fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = p4d.text)
                Text(
                    text = "该格式或扩展名暂不支持应用内渲染，已完成分块传输与 SHA-256 校验。出于安全策略不提供外部打开或分享入口，请保存到本地后自行处理。",
                    fontSize = 13.sp,
                    lineHeight = 19.sp,
                    color = p4d.textMuted,
                )
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(6.dp))
                        .background(p4d.inset)
                        .border(1.dp, p4d.line, RoundedCornerShape(6.dp))
                        .padding(10.dp),
                ) {
                    Text(
                        text = "类型：${cached.mimeType}\n大小：${formatByteSize(cached.totalBytes)}\nSHA-256：${cached.sha256}",
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        lineHeight = 17.sp,
                        color = p4d.textMuted,
                    )
                }
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End),
                ) {
                    OutlinedButton(onClick = onCopySha256, shape = RoundedCornerShape(8.dp)) {
                        Text("复制 SHA-256", color = p4d.text)
                    }
                    Button(
                        onClick = onSaveLocal,
                        shape = RoundedCornerShape(8.dp),
                        colors = ButtonDefaults.buttonColors(containerColor = p4d.brand, contentColor = p4d.brandFg),
                    ) {
                        Text("保存到本地", fontWeight = FontWeight.SemiBold)
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Shared Viewer Toolbar Primitives
// ---------------------------------------------------------------------------

// P2-R3-09: Match Demo L1649 (`x.name.split(".")[0].slice(0, 12)`) so `report.final.pdf` -> `PDF · report`
private fun formatViewerTabLabel(path: String): String {
    val name = path.substringAfterLast('/').ifBlank { path }
    val lastDot = name.lastIndexOf('.')
    val hasExt = lastDot in 1 until name.lastIndex
    val ext = if (hasExt) name.substring(lastDot + 1).uppercase().take(6) else "FILE"
    val firstDot = name.indexOf('.')
    val stem = (if (firstDot > 0) name.substring(0, firstDot) else name).take(12)
    return "$ext · $stem"
}

/**
 * 1:1 border-box `.viewer-toolbar` (`min-height: 38px; padding: 5px 12px; border-bottom: 1px solid var(--line)`):
 * the 1dp bottom hairline sits INSIDE the `38dp` minimum height container rather than stacking outside.
 */
@Composable
private fun ViewerToolbarStrip(
    content: @Composable androidx.compose.foundation.layout.RowScope.() -> Unit,
) {
    val p4d = p4dColors()
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 38.dp)
            .background(p4d.inset),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .align(Alignment.Center)
                .padding(start = 12.dp, end = 12.dp, top = 5.dp, bottom = 6.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
            content = content,
        )
        Box(
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .fillMaxWidth()
                .height(1.dp)
                .background(p4d.line),
        )
    }
}

@Composable
private fun ViewerToolPill(
    label: String,
    active: Boolean = false,
    enabled: Boolean = true,
    onClick: () -> Unit,
) {
    val p4d = p4dColors()
    val shape = RoundedCornerShape(5.dp)
    Box(
        modifier = Modifier
            .height(26.dp)
            .clip(shape)
            .background(
                when {
                    active -> p4d.brand
                    else -> p4d.panel
                }
            )
            .border(1.dp, if (active) Color.Transparent else p4d.lineStrong, shape)
            .clickable(enabled = enabled, onClick = onClick)
            .padding(horizontal = 9.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text = label,
            fontSize = 11.5.sp,
            fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
            color = when {
                active -> p4d.brandFg
                enabled -> p4d.text
                else -> p4d.textGhost
            },
            maxLines = 1,
            style = LocalTextStyle.current.copy(fontFeatureSettings = "tnum"),
        )
    }
}
