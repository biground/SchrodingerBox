package com.schrodingerbox.mobile.data

import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import android.util.Base64
import androidx.annotation.RequiresApi
import androidx.core.content.FileProvider
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.nio.ByteBuffer
import java.nio.charset.CharacterCodingException
import java.nio.charset.CodingErrorAction
import java.security.MessageDigest
import java.text.Normalizer
import java.util.Locale
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import kotlin.coroutines.coroutineContext

enum class RemoteFileFormat(val badge: String) {
    IMAGE("IMG"),
    PDF("PDF"),
    MARKDOWN("MD"),
    JSON("JSON"),
    TEXT_CODE("CODE"),
    HTML("HTML"),
    BINARY("BIN"),
}

enum class RemoteFileErrorKind {
    PERMISSION_DENIED_FILE_BYTES,
    FILE_TOO_LARGE,
    FILE_CHANGED_OR_CORRUPT,
    NOT_FOUND,
    UNSUPPORTED_LEGACY_HOST,
    GENERIC,
}

class RemoteFileException(
    val kind: RemoteFileErrorKind,
    val code: String,
    override val message: String,
    val canFallbackToTextPreview: Boolean = false,
) : Exception(message)

data class CachedRemoteFile(
    val hostId: String,
    val sharedWorkspaceId: String,
    val relativePath: String,
    val displayName: String,
    val revision: String,
    val totalBytes: Long,
    val sha256: String,
    val mimeType: String,
    val format: RemoteFileFormat,
    val file: File,
    val fromLegacyPreview: Boolean = false,
    val truncated: Boolean = false,
)

data class SavedDownloadResult(
    val uri: Uri,
    val displayName: String,
    val locationLabel: String,
)

/**
 * Chunked binary file transfer, strict SHA-256 verification, magic-byte sniffing,
 * bounded private cache (`cacheDir/peer-preview`), public MediaStore Downloads export
 * (`Download/SchrodingerBox/`), and scoped FileProvider sharing (`cacheDir/peer-share`).
 */
object RemoteFileTransfer {
    const val CHUNK_SIZE_BYTES = 192 * 1024 // 196,608 bytes
    const val MAX_FILE_BYTES = 16L * 1024L * 1024L // 16 MiB
    const val MAX_HTML_PREVIEW_BYTES = 512L * 1024L // 512 KiB strict cap for sandboxed HTML rendering
    private const val MAX_PREVIEW_CACHE_BYTES = 48L * 1024L * 1024L // 48 MiB total cache budget
    private const val PREVIEW_DIR_NAME = "peer-preview"
    private const val SHARE_DIR_NAME = "peer-share"
    private const val DOWNLOAD_SUBDIR = "SchrodingerBox"
    private const val SHARE_RETENTION_MS = 24L * 60L * 60L * 1000L

    private val WINDOWS_RESERVED_NAMES = setOf(
        "CON", "PRN", "AUX", "NUL",
        "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
        "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    )

    private val HEX_SHA256_REGEX = Regex("^[0-9a-f]{64}$")

    private data class CacheKey(
        val hostId: String,
        val sharedWorkspaceId: String,
        val relativePath: String,
    )

    private val verifiedCache = ConcurrentHashMap<CacheKey, CachedRemoteFile>()

    fun previewCacheDir(context: Context): File =
        File(context.applicationContext.cacheDir, PREVIEW_DIR_NAME).apply { mkdirs() }

    fun shareCacheDir(context: Context): File =
        File(context.applicationContext.cacheDir, SHARE_DIR_NAME).apply { mkdirs() }

    fun cleanupStaleCaches(context: Context) {
        val now = System.currentTimeMillis()
        runCatching {
            val previewDir = previewCacheDir(context)
            previewDir.listFiles()?.forEach { f ->
                if (f.name.endsWith(".part") || (f.isFile && now - f.lastModified() > SHARE_RETENTION_MS * 3)) {
                    f.delete()
                }
            }
            prunePreviewCache(previewDir)
        }
        runCatching {
            val shareDir = shareCacheDir(context)
            shareDir.listFiles()?.forEach { entry ->
                if (now - entry.lastModified() > SHARE_RETENTION_MS) {
                    entry.deleteRecursively()
                }
            }
        }
    }

    fun clearHostCache(hostId: String) {
        val toRemove = verifiedCache.entries.filter { it.key.hostId == hostId }
        toRemove.forEach { (key, value) ->
            verifiedCache.remove(key)
            runCatching { value.file.delete() }
        }
    }

    fun looksLikeTextExtension(relPath: String): Boolean {
        val ext = relPath.substringAfterLast('/', relPath).substringAfterLast('.', "").lowercase(Locale.ROOT)
        return ext in setOf(
            "txt", "md", "markdown", "json", "yaml", "yml", "toml", "xml", "html", "htm",
            "css", "js", "jsx", "ts", "tsx", "kt", "kts", "java", "rs", "py", "go", "c", "h",
            "cpp", "hpp", "cs", "sh", "bash", "zsh", "ps1", "sql", "gradle", "properties",
            "ini", "cfg", "conf", "csv", "tsv", "log", "env", "gitignore", "dockerfile", "makefile",
        )
    }

    /**
     * Fetches a verified original file into `cacheDir/peer-preview/` via chunked `read_file_bytes`
     * (192 KiB per chunk, <= 16 MiB total), checking revision consistency and SHA-256 integrity.
     */
    suspend fun fetchOriginalToCache(
        context: Context,
        hostId: String,
        sharedWorkspaceId: String,
        relativePath: String,
        forceRefresh: Boolean = false,
        onProgress: (receivedBytes: Long, totalBytes: Long) -> Unit = { _, _ -> },
    ): CachedRemoteFile = withContext(Dispatchers.IO) {
        val key = CacheKey(hostId, sharedWorkspaceId, relativePath)
        if (!forceRefresh) {
            val existing = verifiedCache[key]
            if (existing != null && !existing.fromLegacyPreview && existing.file.isFile && existing.file.length() == existing.totalBytes) {
                val revalidated = runCatching {
                    PeerClient.readFileBytes(
                        hostId = hostId,
                        sharedWorkspaceId = sharedWorkspaceId,
                        relPath = relativePath,
                        offset = 0L,
                        length = 1,
                        expectedRevision = existing.revision,
                    )
                }
                if (revalidated.isSuccess) {
                    val probe = revalidated.getOrThrow()
                    if (probe.revision == existing.revision && probe.totalBytes == existing.totalBytes) {
                        onProgress(existing.totalBytes, existing.totalBytes)
                        return@withContext existing
                    }
                } else {
                    val err = revalidated.exceptionOrNull()
                    if (err is PeerBridgeException && err.code in setOf("permission_denied", "path_escapes_root", "symlink_forbidden", "not_found")) {
                        verifiedCache.remove(key)
                        runCatching { existing.file.delete() }
                        throw mapBridgeError(err, relativePath)
                    }
                    // If file_changed or other transient mismatch, proceed to clean re-download
                    verifiedCache.remove(key)
                    runCatching { existing.file.delete() }
                }
            }
        }

        val dir = previewCacheDir(context)
        val partFile = File(dir, "${UUID.randomUUID()}.part")
        var currentOffset = 0L
        var expectedRevision: String? = null
        var expectedSha256: String? = null
        var totalBytes = -1L
        var canonicalPath = relativePath
        var mimeHint = "application/octet-stream"
        val digest = MessageDigest.getInstance("SHA-256")

        try {
            FileOutputStream(partFile).use { fos ->
                while (true) {
                    coroutineContext.ensureActive()
                    val chunk = try {
                        PeerClient.readFileBytes(
                            hostId = hostId,
                            sharedWorkspaceId = sharedWorkspaceId,
                            relPath = relativePath,
                            offset = currentOffset,
                            length = CHUNK_SIZE_BYTES,
                            expectedRevision = expectedRevision,
                        )
                    } catch (err: PeerBridgeException) {
                        throw mapBridgeError(err, relativePath)
                    }

                    if (chunk.hostId != hostId || chunk.sharedWorkspaceId != sharedWorkspaceId) {
                        throw RemoteFileException(
                            RemoteFileErrorKind.FILE_CHANGED_OR_CORRUPT,
                            "integrity_failed",
                            "文件块归属主机或工作区不匹配，已终止读取。",
                        )
                    }
                    if (chunk.offset != currentOffset) {
                        throw RemoteFileException(
                            RemoteFileErrorKind.FILE_CHANGED_OR_CORRUPT,
                            "integrity_failed",
                            "文件分块偏移量不一致，请重新拉取。",
                        )
                    }
                    if (chunk.totalBytes < 0L || chunk.totalBytes > MAX_FILE_BYTES) {
                        throw RemoteFileException(
                            RemoteFileErrorKind.FILE_TOO_LARGE,
                            "file_too_large",
                            "文件超过 16 MiB 原件传输上限。",
                            canFallbackToTextPreview = looksLikeTextExtension(relativePath),
                        )
                    }
                    if (chunk.bytesRead < 0 || chunk.bytesRead > CHUNK_SIZE_BYTES) {
                        throw RemoteFileException(
                            RemoteFileErrorKind.FILE_CHANGED_OR_CORRUPT,
                            "integrity_failed",
                            "单块字节长度超出协议上限（192 KiB）。",
                        )
                    }

                    if (currentOffset == 0L) {
                        if (chunk.revision.isBlank()) {
                            throw RemoteFileException(
                                RemoteFileErrorKind.FILE_CHANGED_OR_CORRUPT,
                                "integrity_failed",
                                "首块缺少文件版本标识（revision）。",
                            )
                        }
                        val sha = chunk.contentSha256?.trim()
                        if (sha == null || !HEX_SHA256_REGEX.matches(sha)) {
                            throw RemoteFileException(
                                RemoteFileErrorKind.FILE_CHANGED_OR_CORRUPT,
                                "integrity_failed",
                                "首块缺少合法的 SHA-256 校验摘要。",
                            )
                        }
                        expectedRevision = chunk.revision
                        expectedSha256 = sha
                        totalBytes = chunk.totalBytes
                        canonicalPath = chunk.relativePath.ifBlank { relativePath }
                        mimeHint = chunk.mimeHint
                    } else {
                        if (chunk.revision != expectedRevision || chunk.totalBytes != totalBytes) {
                            throw RemoteFileException(
                                RemoteFileErrorKind.FILE_CHANGED_OR_CORRUPT,
                                "file_changed",
                                "传输过程中远端文件已变更，请重新拉取。",
                            )
                        }
                    }

                    if (!chunk.eof && chunk.bytesRead == 0) {
                        throw RemoteFileException(
                            RemoteFileErrorKind.FILE_CHANGED_OR_CORRUPT,
                            "integrity_failed",
                            "收到非 EOF 的空分块，已中止传输。",
                        )
                    }

                    val expectedB64Len = ((chunk.bytesRead + 2) / 3) * 4
                    if (chunk.dataBase64.length != expectedB64Len || chunk.dataBase64.any { it.isWhitespace() }) {
                        throw RemoteFileException(
                            RemoteFileErrorKind.FILE_CHANGED_OR_CORRUPT,
                            "integrity_failed",
                            "分块 Base64 编码长度或格式异常。",
                        )
                    }
                    val bytes = if (chunk.bytesRead == 0) {
                        ByteArray(0)
                    } else {
                        try {
                            Base64.decode(chunk.dataBase64, Base64.DEFAULT)
                        } catch (_: IllegalArgumentException) {
                            throw RemoteFileException(
                                RemoteFileErrorKind.FILE_CHANGED_OR_CORRUPT,
                                "integrity_failed",
                                "分块 Base64 解码失败。",
                            )
                        }
                    }
                    if (bytes.size != chunk.bytesRead) {
                        throw RemoteFileException(
                            RemoteFileErrorKind.FILE_CHANGED_OR_CORRUPT,
                            "integrity_failed",
                            "分块解码字节数与声明不符。",
                        )
                    }

                    val nextOffset = currentOffset + bytes.size.toLong()
                    if (nextOffset > totalBytes) {
                        throw RemoteFileException(
                            RemoteFileErrorKind.FILE_CHANGED_OR_CORRUPT,
                            "integrity_failed",
                            "累计写入字节超过声明的文件总长度。",
                        )
                    }

                    if (bytes.isNotEmpty()) {
                        fos.write(bytes)
                        digest.update(bytes)
                    }
                    currentOffset = nextOffset
                    onProgress(currentOffset, totalBytes)

                    if (chunk.eof) {
                        if (currentOffset != totalBytes) {
                            throw RemoteFileException(
                                RemoteFileErrorKind.FILE_CHANGED_OR_CORRUPT,
                                "integrity_failed",
                                "文件提前结束（EOF 与声明长度不一致）。",
                            )
                        }
                        break
                    }
                }
                fos.flush()
            }

            val actualSha = digest.digest().joinToString("") { "%02x".format(it) }
            if (actualSha != expectedSha256) {
                throw RemoteFileException(
                    RemoteFileErrorKind.FILE_CHANGED_OR_CORRUPT,
                    "integrity_failed",
                    "SHA-256 校验不通过，文件可能已变更或损坏，已丢弃临时缓存。",
                )
            }

            val finalFile = File(dir, "${UUID.randomUUID()}.bin")
            if (!partFile.renameTo(finalFile)) {
                partFile.copyTo(finalFile, overwrite = true)
                partFile.delete()
            }

            val (format, verifiedMime) = sniffFileFormat(finalFile, canonicalPath, mimeHint)
            val safeName = sanitizeDownloadFileName(canonicalPath, verifiedMime)
            val result = CachedRemoteFile(
                hostId = hostId,
                sharedWorkspaceId = sharedWorkspaceId,
                relativePath = canonicalPath,
                displayName = safeName,
                revision = expectedRevision.orEmpty(),
                totalBytes = totalBytes.coerceAtLeast(0L),
                sha256 = actualSha,
                mimeType = verifiedMime,
                format = format,
                file = finalFile,
                fromLegacyPreview = false,
                truncated = false,
            )

            verifiedCache.put(key, result)?.let { old ->
                if (old.file.absolutePath != finalFile.absolutePath) {
                    runCatching { old.file.delete() }
                }
            }
            prunePreviewCache(dir)
            result
        } catch (t: Throwable) {
            runCatching { partFile.delete() }
            throw t
        }
    }

    /**
     * Fallback for legacy hosts or when file_bytes_v1 is disabled on text/code files:
     * reads bounded UTF-8 text preview via legacy `read_file`.
     */
    suspend fun fetchLegacyTextPreview(
        context: Context,
        hostId: String,
        sharedWorkspaceId: String,
        relativePath: String,
        maxBytes: Int = 128 * 1024,
    ): Pair<RemoteReadFileResult, RemoteFileFormat> = withContext(Dispatchers.IO) {
        val result = PeerClient.readFile(
            hostId = hostId,
            sharedWorkspaceId = sharedWorkspaceId,
            relPath = relativePath,
            maxBytes = maxBytes,
        )
        val ext = relativePath.substringAfterLast('/', relativePath)
            .substringAfterLast('.', "")
            .lowercase(Locale.ROOT)
        val format = when {
            result.isBinary -> RemoteFileFormat.BINARY
            ext == "html" || ext == "htm" -> RemoteFileFormat.HTML
            ext == "md" || ext == "markdown" -> RemoteFileFormat.MARKDOWN
            ext == "json" -> RemoteFileFormat.JSON
            else -> RemoteFileFormat.TEXT_CODE
        }
        result to format
    }

    /**
     * Magic-byte verification + strict UTF-8 sniff (never blindly trust remote mime_hint or extension).
     */
    fun sniffFileFormat(file: File, relativePath: String, mimeHint: String): Pair<RemoteFileFormat, String> {
        val header = ByteArray(8192)
        val readLen = runCatching {
            FileInputStream(file).use { it.read(header) }.coerceAtLeast(0)
        }.getOrDefault(0)

        // 1. PNG: 89 50 4E 47 0D 0A 1A 0A
        if (readLen >= 8 &&
            header[0] == 0x89.toByte() && header[1] == 0x50.toByte() &&
            header[2] == 0x4E.toByte() && header[3] == 0x47.toByte() &&
            header[4] == 0x0D.toByte() && header[5] == 0x0A.toByte() &&
            header[6] == 0x1A.toByte() && header[7] == 0x0A.toByte()
        ) {
            return RemoteFileFormat.IMAGE to "image/png"
        }

        // 2. JPEG: FF D8 FF
        if (readLen >= 3 &&
            header[0] == 0xFF.toByte() && header[1] == 0xD8.toByte() && header[2] == 0xFF.toByte()
        ) {
            return RemoteFileFormat.IMAGE to "image/jpeg"
        }

        // 3. WebP: RIFF....WEBP
        if (readLen >= 12 &&
            header[0] == 'R'.code.toByte() && header[1] == 'I'.code.toByte() &&
            header[2] == 'F'.code.toByte() && header[3] == 'F'.code.toByte() &&
            header[8] == 'W'.code.toByte() && header[9] == 'E'.code.toByte() &&
            header[10] == 'B'.code.toByte() && header[11] == 'P'.code.toByte()
        ) {
            return RemoteFileFormat.IMAGE to "image/webp"
        }

        // 4. GIF: GIF87a / GIF89a
        if (readLen >= 6 &&
            header[0] == 'G'.code.toByte() && header[1] == 'I'.code.toByte() && header[2] == 'F'.code.toByte() &&
            header[3] == '8'.code.toByte() && (header[4] == '7'.code.toByte() || header[4] == '9'.code.toByte()) &&
            header[5] == 'a'.code.toByte()
        ) {
            return RemoteFileFormat.IMAGE to "image/gif"
        }

        // 5. PDF: %PDF-
        if (readLen >= 5 &&
            header[0] == '%'.code.toByte() && header[1] == 'P'.code.toByte() &&
            header[2] == 'D'.code.toByte() && header[3] == 'F'.code.toByte() &&
            header[4] == '-'.code.toByte()
        ) {
            return RemoteFileFormat.PDF to "application/pdf"
        }

        val ext = relativePath.substringAfterLast('/', relativePath)
            .substringAfterLast('.', "")
            .lowercase(Locale.ROOT)

        // Reject SVG / archives / executables as safe binary downloads only
        if (ext in setOf("svg", "zip", "gz", "tar", "7z", "rar", "apk", "exe", "dll", "so", "bin")) {
            return RemoteFileFormat.BINARY to "application/octet-stream"
        }

        // 6. Check if valid text / UTF-8
        val isLikelyText = if (readLen == 0) {
            looksLikeTextExtension(relativePath) || mimeHint.startsWith("text/")
        } else {
            var nulFound = false
            var suspiciousControl = 0
            for (i in 0 until readLen) {
                val b = header[i].toInt() and 0xFF
                if (b == 0) {
                    nulFound = true
                    break
                }
                if (b < 0x20 && b != 0x09 && b != 0x0A && b != 0x0D) {
                    suspiciousControl++
                }
            }
            if (nulFound || suspiciousControl * 10 > readLen) {
                false
            } else {
                isStrictUtf8Prefix(header, readLen)
            }
        }

        if (!isLikelyText) {
            return RemoteFileFormat.BINARY to "application/octet-stream"
        }

        return when (ext) {
            "html", "htm" -> RemoteFileFormat.HTML to "text/html"
            "md", "markdown" -> RemoteFileFormat.MARKDOWN to "text/markdown"
            "json" -> RemoteFileFormat.JSON to "application/json"
            else -> RemoteFileFormat.TEXT_CODE to "text/plain"
        }
    }

    private fun isStrictUtf8Prefix(bytes: ByteArray, length: Int): Boolean {
        val decoder = Charsets.UTF_8.newDecoder()
            .onMalformedInput(CodingErrorAction.REPORT)
            .onUnmappableCharacter(CodingErrorAction.REPORT)
        // Trim up to 3 trailing bytes in case the 8 KiB prefix cut a multi-byte UTF-8 sequence
        for (trim in 0..minOf(3, length)) {
            val tryLen = length - trim
            if (tryLen <= 0) return true
            try {
                decoder.reset()
                decoder.decode(ByteBuffer.wrap(bytes, 0, tryLen))
                return true
            } catch (_: CharacterCodingException) {
                // try trimming one more trailing byte
            }
        }
        return false
    }

    fun readVerifiedUtf8Text(file: File, maxBytes: Long = MAX_FILE_BYTES): String? {
        if (!file.isFile || file.length() > maxBytes) return null
        val bytes = runCatching { file.readBytes() }.getOrNull() ?: return null
        val decoder = Charsets.UTF_8.newDecoder()
            .onMalformedInput(CodingErrorAction.REPORT)
            .onUnmappableCharacter(CodingErrorAction.REPORT)
        return runCatching {
            val text = decoder.decode(ByteBuffer.wrap(bytes)).toString()
            if (text.startsWith("\uFEFF")) text.substring(1) else text
        }.getOrNull()
    }

    fun sanitizeDownloadFileName(relativePath: String, verifiedMime: String): String {
        val rawLeaf = relativePath.replace('\\', '/').substringAfterLast('/')
        val normalized = Normalizer.normalize(rawLeaf, Normalizer.Form.NFC)
        val cleaned = buildString {
            for (ch in normalized) {
                val code = ch.code
                val isBidi = code in 0x202A..0x202E || code in 0x2066..0x2069 || code == 0x200E || code == 0x200F
                if (code < 0x20 || code == 0x7F || isBidi) continue
                when (ch) {
                    '/', '\\', ':', '*', '?', '"', '<', '>', '|' -> append('_')
                    else -> append(ch)
                }
            }
        }.trim().trimStart('.').trimEnd('.', ' ')

        val expectedExt = when (verifiedMime) {
            "image/png" -> "png"
            "image/jpeg" -> "jpg"
            "image/webp" -> "webp"
            "image/gif" -> "gif"
            "application/pdf" -> "pdf"
            "text/html" -> "html"
            "text/markdown" -> "md"
            "application/json" -> "json"
            "text/plain" -> null
            else -> "bin"
        }

        val baseCandidate = if (cleaned.isBlank() || cleaned == "." || cleaned == "..") {
            "file-${UUID.randomUUID().toString().take(8)}"
        } else {
            cleaned
        }

        val dotIdx = baseCandidate.lastIndexOf('.')
        var stem = if (dotIdx > 0) baseCandidate.substring(0, dotIdx) else baseCandidate
        var ext = if (dotIdx > 0 && dotIdx < baseCandidate.lastIndex) {
            baseCandidate.substring(dotIdx + 1).lowercase(Locale.ROOT)
        } else {
            ""
        }

        if (stem.uppercase(Locale.ROOT) in WINDOWS_RESERVED_NAMES || stem.isBlank()) {
            stem = "file_${stem.ifBlank { UUID.randomUUID().toString().take(6) }}"
        }

        if (expectedExt != null) {
            val allowedExts = when (expectedExt) {
                "jpg" -> setOf("jpg", "jpeg")
                "html" -> setOf("html", "htm")
                "md" -> setOf("md", "markdown")
                else -> setOf(expectedExt)
            }
            if (ext !in allowedExts) {
                ext = expectedExt
            }
        }

        val suffix = if (ext.isNotBlank()) ".$ext" else ""
        val maxStemBytes = (120 - suffix.toByteArray(Charsets.UTF_8).size).coerceAtLeast(16)
        val trimmedStem = truncateUtf8(stem, maxStemBytes).trimEnd('.', ' ').ifBlank { "file" }
        return "$trimmedStem$suffix"
    }

    private fun truncateUtf8(input: String, maxBytes: Int): String {
        if (input.toByteArray(Charsets.UTF_8).size <= maxBytes) return input
        val out = StringBuilder()
        var used = 0
        for (ch in input) {
            val b = ch.toString().toByteArray(Charsets.UTF_8).size
            if (used + b > maxBytes) break
            out.append(ch)
            used += b
        }
        return out.toString()
    }

    /**
     * Saves a verified cached original to `Download/SchrodingerBox/` via MediaStore.Downloads (API 29+).
     * Guarantees atomic publish (`IS_PENDING = 1 -> 0`) and cleans up unfinished entries on error/cancel.
     */
    @RequiresApi(Build.VERSION_CODES.Q)
    suspend fun saveToPublicDownloadsApi29Plus(
        context: Context,
        cached: CachedRemoteFile,
    ): SavedDownloadResult = withContext(Dispatchers.IO) {
        check(Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            "MediaStore.Downloads requires Android 10 (API 29) or higher"
        }
        val resolver = context.applicationContext.contentResolver
        val safeName = sanitizeDownloadFileName(cached.relativePath, cached.mimeType)
        val relDir = "${Environment.DIRECTORY_DOWNLOADS}/$DOWNLOAD_SUBDIR/"
        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, safeName)
            put(MediaStore.MediaColumns.MIME_TYPE, cached.mimeType)
            put(MediaStore.MediaColumns.RELATIVE_PATH, relDir)
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }
        val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
            ?: throw IllegalStateException("无法在系统 Download/$DOWNLOAD_SUBDIR/ 创建文件")

        var published = false
        try {
            var copied = 0L
            resolver.openOutputStream(uri)?.use { out ->
                FileInputStream(cached.file).use { input ->
                    val buf = ByteArray(64 * 1024)
                    while (true) {
                        coroutineContext.ensureActive()
                        val n = input.read(buf)
                        if (n <= 0) break
                        out.write(buf, 0, n)
                        copied += n
                    }
                    out.flush()
                }
            } ?: throw IllegalStateException("无法打开系统下载输出流")

            if (copied != cached.file.length()) {
                throw IllegalStateException("写入字节长度不完整（$copied / ${cached.file.length()}）")
            }

            val finalizeValues = ContentValues().apply {
                put(MediaStore.MediaColumns.IS_PENDING, 0)
            }
            val updated = resolver.update(uri, finalizeValues, null, null)
            if (updated <= 0) {
                throw IllegalStateException("无法发布下载文件到系统相册/下载目录")
            }
            published = true
            SavedDownloadResult(
                uri = uri,
                displayName = safeName,
                locationLabel = "Download/$DOWNLOAD_SUBDIR/$safeName",
            )
        } finally {
            if (!published) {
                runCatching { resolver.delete(uri, null, null) }
            }
        }
    }

    /**
     * Copies a verified cached original to a user-chosen SAF document URI (API 28 fallback).
     */
    suspend fun copyCachedFileToUri(
        context: Context,
        cached: CachedRemoteFile,
        destUri: Uri,
    ): SavedDownloadResult = withContext(Dispatchers.IO) {
        val resolver = context.applicationContext.contentResolver
        var copied = 0L
        resolver.openOutputStream(destUri)?.use { out ->
            FileInputStream(cached.file).use { input ->
                val buf = ByteArray(64 * 1024)
                while (true) {
                    coroutineContext.ensureActive()
                    val n = input.read(buf)
                    if (n <= 0) break
                    out.write(buf, 0, n)
                    copied += n
                }
                out.flush()
            }
        } ?: throw IllegalStateException("无法写入所选目标位置")
        if (copied != cached.file.length()) {
            throw IllegalStateException("写入字节长度不完整")
        }
        SavedDownloadResult(
            uri = destUri,
            displayName = cached.displayName,
            locationLabel = cached.displayName,
        )
    }

    /**
     * Creates a scoped read-only `content://` URI for system Open / Share.
     * Reuses an already-published MediaStore/SAF URI if available, otherwise copies into
     * `cacheDir/peer-share/<random>/` and issues a `FileProvider` URI.
     */
    suspend fun resolveShareUri(
        context: Context,
        cached: CachedRemoteFile,
        existingPublicUri: Uri? = null,
    ): Uri = withContext(Dispatchers.IO) {
        if (existingPublicUri != null) return@withContext existingPublicUri
        val bucket = File(shareCacheDir(context), UUID.randomUUID().toString()).apply { mkdirs() }
        val safeName = sanitizeDownloadFileName(cached.relativePath, cached.mimeType)
        val shareFile = File(bucket, safeName)
        cached.file.copyTo(shareFile, overwrite = true)
        FileProvider.getUriForFile(
            context.applicationContext,
            "${context.applicationContext.packageName}.fileprovider",
            shareFile,
        )
    }

    fun openWithSystemApp(context: Context, uri: Uri, mimeType: String, title: String): Boolean {
        val viewIntent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(uri, mimeType)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            clipData = ClipData.newRawUri(title, uri)
        }
        val chooser = Intent.createChooser(viewIntent, "用其他应用打开").apply {
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        return try {
            context.startActivity(chooser)
            true
        } catch (_: ActivityNotFoundException) {
            false
        }
    }

    fun shareWithOtherApp(context: Context, uri: Uri, mimeType: String, title: String): Boolean {
        val sendIntent = Intent(Intent.ACTION_SEND).apply {
            type = mimeType
            putExtra(Intent.EXTRA_STREAM, uri)
            putExtra(Intent.EXTRA_SUBJECT, title)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            clipData = ClipData.newRawUri(title, uri)
        }
        val chooser = Intent.createChooser(sendIntent, "分享文件").apply {
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        return try {
            context.startActivity(chooser)
            true
        } catch (_: ActivityNotFoundException) {
            false
        }
    }

    private fun prunePreviewCache(dir: File) {
        val files = dir.listFiles()?.filter { it.isFile && !it.name.endsWith(".part") } ?: return
        var total = files.sumOf { it.length() }
        if (total <= MAX_PREVIEW_CACHE_BYTES) return
        val activePaths = verifiedCache.values.map { it.file.absolutePath }.toSet()
        val sorted = files.sortedBy { it.lastModified() }
        for (f in sorted) {
            if (total <= MAX_PREVIEW_CACHE_BYTES) break
            if (f.absolutePath !in activePaths) {
                val len = f.length()
                if (f.delete()) total -= len
            }
        }
    }

    private fun mapBridgeError(err: PeerBridgeException, relativePath: String): RemoteFileException {
        val canTextFallback = looksLikeTextExtension(relativePath)
        return when (err.code) {
            "permission_denied", "path_escapes_root", "symlink_forbidden" -> RemoteFileException(
                kind = RemoteFileErrorKind.PERMISSION_DENIED_FILE_BYTES,
                code = err.code,
                message = "桌面端未开启文件原件读取权限。请在桌面端「设置 → 远程访问」中为当前移动设备显式开启「文件原件读取（最高 16 MiB）」权限后重试。",
                canFallbackToTextPreview = canTextFallback,
            )
            "file_too_large" -> RemoteFileException(
                kind = RemoteFileErrorKind.FILE_TOO_LARGE,
                code = err.code,
                message = "该文件超过 16 MiB 原件传输上限，无法整件拉取。",
                canFallbackToTextPreview = canTextFallback,
            )
            "file_changed", "integrity_failed" -> RemoteFileException(
                kind = RemoteFileErrorKind.FILE_CHANGED_OR_CORRUPT,
                code = err.code,
                message = "远端文件在拉取期间已发生变化或完整性校验未通过，请重新加载。",
            )
            "not_found" -> RemoteFileException(
                kind = RemoteFileErrorKind.NOT_FOUND,
                code = err.code,
                message = "远端文件不存在，或当前授权不包含此共享工作区。",
            )
            "unknown_method" -> RemoteFileException(
                kind = RemoteFileErrorKind.UNSUPPORTED_LEGACY_HOST,
                code = err.code,
                message = "当前桌面端主机版本较旧，不支持二进制文件原件读取协议（file_bytes_v1）。",
                canFallbackToTextPreview = canTextFallback,
            )
            else -> RemoteFileException(
                kind = RemoteFileErrorKind.GENERIC,
                code = err.code,
                message = err.message,
                canFallbackToTextPreview = canTextFallback,
            )
        }
    }
}
