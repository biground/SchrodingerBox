package com.pocket4d.mobile.ui

import android.Manifest
import android.content.pm.PackageManager
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.camera.core.CameraSelector
import androidx.camera.core.ExperimentalGetImage
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.Preview
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.ContentPaste
import androidx.compose.material.icons.rounded.QrCodeScanner
import androidx.compose.material.icons.rounded.Security
import androidx.compose.material3.AssistChip
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.google.mlkit.vision.barcode.BarcodeScannerOptions
import com.google.mlkit.vision.barcode.BarcodeScanning
import com.google.mlkit.vision.barcode.common.Barcode
import com.google.mlkit.vision.common.InputImage
import com.pocket4d.mobile.P4dViewModel
import com.pocket4d.mobile.data.InvitePreview
import com.pocket4d.mobile.ui.theme.p4dColors
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun PairingScreen(viewModel: P4dViewModel) {
    val state by viewModel.pairingState.collectAsState()
    val hosts by viewModel.hosts.collectAsState()
    val clipboard = LocalClipboardManager.current
    val p4d = p4dColors()
    var scanMode by remember { mutableStateOf(true) }

    Scaffold(
        containerColor = p4d.bg,
        topBar = {
            TopAppBar(
                title = { Text("配对桌面端主机", color = p4d.text) },
                colors = androidx.compose.material3.TopAppBarDefaults.topAppBarColors(
                    containerColor = p4d.panel,
                    titleContentColor = p4d.text,
                    navigationIconContentColor = p4d.text,
                ),
                navigationIcon = {
                    if (hosts.isNotEmpty()) {
                        IconButton(onClick = { viewModel.navigateHome() }) {
                            Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回")
                        }
                    }
                },
            )
        }
    ) { innerPadding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding)
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            Text(
                text = "在桌面端「哆啦A梦的四次元口袋」中生成配对二维码或 p4dpair2: 配对码，扫描或粘贴即可建立 mTLS 加密直连。",
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )

            SingleChoiceSegmentedButtonRow(modifier = Modifier.fillMaxWidth()) {
                SegmentedButton(
                    selected = scanMode,
                    onClick = { scanMode = true },
                    shape = SegmentedButtonDefaults.itemShape(index = 0, count = 2),
                    icon = { Icon(Icons.Rounded.QrCodeScanner, contentDescription = null, modifier = Modifier.size(18.dp)) },
                ) {
                    Text("扫码配对")
                }
                SegmentedButton(
                    selected = !scanMode,
                    onClick = { scanMode = false },
                    shape = SegmentedButtonDefaults.itemShape(index = 1, count = 2),
                    icon = { Icon(Icons.Rounded.ContentPaste, contentDescription = null, modifier = Modifier.size(18.dp)) },
                ) {
                    Text("粘贴配对码")
                }
            }

            if (scanMode && state.preview == null) {
                QrScannerCard(
                    onCodeScanned = { code ->
                        scanMode = false
                        viewModel.previewInvite(code)
                    },
                )
            } else {
                OutlinedTextField(
                    value = state.codeInput,
                    onValueChange = { viewModel.updatePairingCode(it) },
                    modifier = Modifier.fillMaxWidth(),
                    label = { Text("配对码（p4dpair2:，兼容 sbpair2:/wbpair2:）") },
                    placeholder = { Text("粘贴桌面端复制的配对码") },
                    minLines = 3,
                    maxLines = 5,
                    singleLine = false,
                )

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    OutlinedButton(
                        onClick = {
                            val text = clipboard.getText()?.text.orEmpty().trim()
                            if (text.isNotEmpty()) {
                                viewModel.previewInvite(text)
                            }
                        },
                        modifier = Modifier.weight(1f),
                    ) {
                        Icon(Icons.Rounded.ContentPaste, contentDescription = null, modifier = Modifier.size(18.dp))
                        Spacer(Modifier.width(6.dp))
                        Text("从剪贴板解析")
                    }

                    Button(
                        onClick = { viewModel.previewInvite() },
                        enabled = state.codeInput.isNotBlank() && !state.isPreviewLoading && !state.isEnrolling,
                        modifier = Modifier.weight(1f),
                    ) {
                        if (state.isPreviewLoading) {
                            CircularProgressIndicator(
                                modifier = Modifier.size(18.dp),
                                strokeWidth = 2.dp,
                                color = MaterialTheme.colorScheme.onPrimary,
                            )
                            Spacer(Modifier.width(8.dp))
                        }
                        Text("解析权限")
                    }
                }
            }

            state.errorMessage?.let { error ->
                Card(
                    colors = CardDefaults.cardColors(
                        containerColor = MaterialTheme.colorScheme.error.copy(alpha = 0.10f),
                    ),
                    shape = RoundedCornerShape(14.dp),
                ) {
                    Text(
                        text = error,
                        color = MaterialTheme.colorScheme.error,
                        style = MaterialTheme.typography.bodyMedium,
                        modifier = Modifier.padding(14.dp),
                    )
                }
            }

            state.preview?.let { preview ->
                // P1-R1-19: Confirm button strictly bound to matching previewedCode & codeInput
                val previewMatchesInput = state.previewedCode != null &&
                    state.previewedCode == state.codeInput.trim()
                InvitePreviewCard(
                    preview = preview,
                    isEnrolling = state.isEnrolling,
                    confirmEnabled = previewMatchesInput && !preview.expired && !state.isEnrolling,
                    onConfirm = { viewModel.confirmEnrollInvite() },
                    onRescan = {
                        viewModel.resetPairingForRescan()
                        scanMode = true
                    },
                )
            }
        }
    }
}

@Composable
@androidx.annotation.OptIn(ExperimentalGetImage::class)
private fun QrScannerCard(onCodeScanned: (String) -> Unit) {
    val context = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current
    var hasCameraPermission by remember {
        mutableStateOf(
            ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) ==
                PackageManager.PERMISSION_GRANTED
        )
    }
    var permissionDenied by remember { mutableStateOf(false) }

    val launcher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { granted ->
        hasCameraPermission = granted
        permissionDenied = !granted
    }

    LaunchedEffect(Unit) {
        if (!hasCameraPermission) {
            launcher.launch(Manifest.permission.CAMERA)
        }
    }

    val active = remember { AtomicBoolean(true) }
    val found = remember { AtomicBoolean(false) }
    val executor = remember { Executors.newSingleThreadExecutor() }
    val scanner = remember {
        BarcodeScanning.getClient(
            BarcodeScannerOptions.Builder()
                .setBarcodeFormats(Barcode.FORMAT_QR_CODE)
                .build()
        )
    }
    var cameraProvider by remember { mutableStateOf<ProcessCameraProvider?>(null) }

    DisposableEffect(Unit) {
        onDispose {
            active.set(false)
            cameraProvider?.unbindAll()
            scanner.close()
            executor.shutdown()
        }
    }

    Card(
        shape = RoundedCornerShape(20.dp),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainer),
        modifier = Modifier
            .fillMaxWidth()
            .height(300.dp),
    ) {
        if (!hasCameraPermission) {
            Column(
                modifier = Modifier
                    .fillMaxSize()
                    .padding(24.dp),
                verticalArrangement = Arrangement.Center,
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                Icon(
                    Icons.Rounded.QrCodeScanner,
                    contentDescription = null,
                    modifier = Modifier.size(44.dp),
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Spacer(Modifier.height(12.dp))
                Text(
                    text = if (permissionDenied) "未获得相机权限，请在系统设置中开启或切换为粘贴配对码。" else "需要相机权限以扫描配对二维码。",
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Spacer(Modifier.height(12.dp))
                OutlinedButton(onClick = { launcher.launch(Manifest.permission.CAMERA) }) {
                    Text("授予相机权限")
                }
            }
        } else {
            Box(modifier = Modifier.fillMaxSize()) {
                AndroidView(
                    modifier = Modifier.fillMaxSize(),
                    factory = { ctx ->
                        PreviewView(ctx).apply {
                            val previewView = this
                            val future = ProcessCameraProvider.getInstance(ctx)
                            future.addListener({
                                if (!active.get()) return@addListener
                                runCatching {
                                    val provider = future.get()
                                    cameraProvider = provider
                                    val preview = Preview.Builder().build().apply {
                                        surfaceProvider = previewView.surfaceProvider
                                    }
                                    val analysis = ImageAnalysis.Builder()
                                        .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
                                        .build()
                                    analysis.setAnalyzer(executor) { frame ->
                                        val mediaImage = frame.image
                                        if (!active.get() || found.get() || mediaImage == null) {
                                            frame.close()
                                        } else {
                                            val input = InputImage.fromMediaImage(
                                                mediaImage,
                                                frame.imageInfo.rotationDegrees,
                                            )
                                            scanner.process(input)
                                                .addOnSuccessListener { barcodes ->
                                                    val raw = barcodes
                                                        .mapNotNull { it.rawValue?.trim() }
                                                        .firstOrNull {
                                                            it.startsWith("p4dpair2:", ignoreCase = true) ||
                                                                it.startsWith("sbpair2:", ignoreCase = true) ||
                                                                it.startsWith("wbpair2:", ignoreCase = true)
                                                        }
                                                    if (raw != null && active.get() && found.compareAndSet(false, true)) {
                                                        onCodeScanned(raw)
                                                    }
                                                }
                                                .addOnCompleteListener { frame.close() }
                                        }
                                    }
                                    provider.unbindAll()
                                    provider.bindToLifecycle(
                                        lifecycleOwner,
                                        CameraSelector.DEFAULT_BACK_CAMERA,
                                        preview,
                                        analysis,
                                    )
                                }
                            }, ContextCompat.getMainExecutor(ctx))
                        }
                    },
                )

                // Viewfinder overlay frame
                Box(
                    modifier = Modifier
                        .align(Alignment.Center)
                        .size(200.dp)
                        .clip(RoundedCornerShape(18.dp))
                        .border(2.dp, Color.White.copy(alpha = 0.85f), RoundedCornerShape(18.dp))
                )
                Text(
                    text = "对准桌面端配对二维码",
                    color = Color.White,
                    style = MaterialTheme.typography.labelMedium,
                    modifier = Modifier
                        .align(Alignment.BottomCenter)
                        .padding(bottom = 14.dp)
                        .background(Color.Black.copy(alpha = 0.55f), RoundedCornerShape(99.dp))
                        .padding(horizontal = 12.dp, vertical = 5.dp),
                )
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun InvitePreviewCard(
    preview: InvitePreview,
    isEnrolling: Boolean,
    confirmEnabled: Boolean,
    onConfirm: () -> Unit,
    onRescan: () -> Unit,
) {
    val p4d = p4dColors()
    val expiresLabel = remember(preview.expiresAtMs) {
        if (preview.expiresAtMs <= 0L) "未知"
        else SimpleDateFormat("yyyy-MM-dd HH:mm", Locale.getDefault()).format(Date(preview.expiresAtMs))
    }

    Card(
        shape = RoundedCornerShape(12.dp),
        colors = CardDefaults.cardColors(containerColor = p4d.panel),
        border = androidx.compose.foundation.BorderStroke(1.dp, p4d.line),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(
            modifier = Modifier.padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Icon(
                    Icons.Rounded.Security,
                    contentDescription = null,
                    tint = p4d.brand,
                    modifier = Modifier.size(22.dp),
                )
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = preview.issuerDisplayName,
                        style = MaterialTheme.typography.titleMedium,
                        color = p4d.text,
                    )
                    Text(
                        text = preview.issuerHostId,
                        style = MaterialTheme.typography.bodySmall,
                        fontFamily = FontFamily.Monospace,
                        color = p4d.textMuted,
                    )
                }
                if (preview.expired) {
                    Text(
                        text = "已过期",
                        color = p4d.bad,
                        style = MaterialTheme.typography.labelMedium,
                    )
                } else {
                    Icon(
                        Icons.Rounded.CheckCircle,
                        contentDescription = null,
                        tint = p4d.good,
                        modifier = Modifier.size(20.dp),
                    )
                }
            }

            HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                MetricTile("工作区", preview.workspaceCount.toString())
                MetricTile("引擎", preview.harnessCount.toString())
                MetricTile("模型", preview.modelCount.toString())
            }

            if (preview.capabilityTags.isNotEmpty()) {
                FlowRow(
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    preview.capabilityTags.forEach { tag ->
                        AssistChip(
                            onClick = {},
                            label = { Text(tag, style = MaterialTheme.typography.labelSmall) },
                        )
                    }
                }
            }

            val transportInfo = buildList {
                if (preview.hasDirectEndpoints) add("局域网/直连 TCP")
                if (preview.hasRelay) add("WSS 中继")
            }.joinToString(" + ").ifBlank { "默认通道" }

            Text(
                text = "连接通道：$transportInfo · 有效期至 $expiresLabel",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                OutlinedButton(
                    onClick = onRescan,
                    enabled = !isEnrolling,
                    modifier = Modifier.weight(1f),
                ) {
                    Text("重新扫码")
                }
                Button(
                    onClick = onConfirm,
                    enabled = confirmEnabled,
                    modifier = Modifier.weight(1.4f),
                ) {
                    if (isEnrolling) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(18.dp),
                            strokeWidth = 2.dp,
                            color = MaterialTheme.colorScheme.onPrimary,
                        )
                        Spacer(Modifier.width(8.dp))
                        Text("握手中…")
                    } else {
                        Text("确认配对")
                    }
                }
            }
        }
    }
}

@Composable
private fun MetricTile(label: String, value: String) {
    Column(horizontalAlignment = Alignment.CenterHorizontally) {
        Text(
            text = value,
            style = MaterialTheme.typography.titleLarge,
            fontWeight = FontWeight.SemiBold,
        )
        Text(
            text = label,
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}
