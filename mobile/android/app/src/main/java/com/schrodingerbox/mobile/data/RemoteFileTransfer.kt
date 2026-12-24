package com.schrodingerbox.mobile.data

import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.DocumentsContract
import android.provider.MediaStore
import android.util.Base64
import androidx.annotation.RequiresApi
import androidx.core.content.FileProvider
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.isActive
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
import java.util.concurrent.atomic.AtomicLong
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
    PERMISSION_DENIED_READ_FILE,
    SECURITY_PATH_REJECTED,
    FILE_TOO_LARGE,
    FILE_CHANGED_OR_CORRUPT,
    NOT_FOUND,
    UNSUPPORTED_LEGACY_HOST,
    BUSY,
    GENERIC,
}

class RemoteFileException(
    val kind: RemoteFileErrorKind,
    val code: String,
    override val message: String,
    val canFallbackToTextPreview: Boolean = false,
) : Exception(message)

/** Immutable cryptographic identity of a verified cached original file (`P0-R1-01`/`P0-R1-02`). */
data class RemoteFileIdentity(
    val hostId: String,
    val sharedWorkspaceId: String,
    val relativePath: String,
    val revision: String,
    val totalBytes: Long,
    val sha256: String,
)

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
    val htmlPreviewEligible: Boolean = false,
    val fromLegacyPreview: Boolean = false,
    val truncated: Boolean = false,
) {
    val identity: RemoteFileIdentity
        get() = RemoteFileIdentity(
            hostId = hostId,
            sharedWorkspaceId = sharedWorkspaceId,
            relativePath = relativePath,
            revision = revision,
            totalBytes = totalBytes,
            sha256 = sha256,
        )
}

data class SavedDownloadResult(
    val uri: Uri,
    val displayName: String,
    val locationLabel: String,
    val fileIdentity: RemoteFileIdentity,
)

/**
 * Chunked binary file transfer, strict SHA-256 & revision revalidation (`P0-R1-01`),
 * immutable identity binding (`P0-R1-02`), ref-counted 48 MiB LRU cache (`P1-R1-02`),
 * conflict-safe magic-byte & filename sanitization (`P1-R1-03`), crash-recoverable
 * MediaStore / SAF publishing (`P1-R1-04`), and scoped FileProvider sharing.
 */
object RemoteFileTransfer {
    const val CHUNK_SIZE_BYTES = 192 * 1024 // 196,608 bytes
    const val MAX_FILE_BYTES = 16L * 1024L * 1024L // 16 MiB
    const val MAX_HTML_PREVIEW_BYTES = 512L * 1024L // 512 KiB strict cap for sandboxed HTML rendering
    const val DEFAULT_TEXT_PREVIEW_BYTES = 128 * 1024 // 128 KiB fast text preview default (`P1-R1-05`)
    const val EXPANDED_TEXT_PREVIEW_BYTES = 512 * 1024 // 512 KiB expanded text preview cap
    const val MAX_CLIPBOARD_CHARS = 256 * 1024 // Binder transaction safety cap (~512 KB UTF-16)

    private const val MAX_PREVIEW_CACHE_BYTES = 48L * 1024L * 1024L // 48 MiB total cache budget
    private const val MAX_SHARE_CACHE_BYTES = 16L * 1024L * 1024L // 16 MiB runtime share cache cap
    private const val PREVIEW_DIR_NAME = "peer-preview"
    private const val SHARE_DIR_NAME = "peer-share"
    private const val DOWNLOAD_SUBDIR = "SchrodingerBox"
    private const val SHARE_RETENTION_MS = 30L * 60L * 1000L // 30 minutes runtime retention
    private const val PENDING_PREFS_NAME = "sb_pending_downloads"
    private const val KEY_PENDING_URIS = "pending_mediastore_uris"

    private val BUSY_BACKOFF_MS = longArrayOf(300L, 700L, 1_500L)

    private val WINDOWS_RESERVED_NAMES = setOf(
        "CON", "PRN", "AUX", "NUL",
        "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
        "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    )

    private val SAFE_TEXT_EXTENSIONS = setOf(
        "txt", "md", "markdown", "json", "yaml", "yml", "toml", "xml", "html", "htm",
        "css", "scss", "less", "js", "mjs", "cjs", "jsx", "ts", "tsx", "kt", "kts",
        "java", "rs", "py", "go", "c", "h", "cc", "cpp", "cxx", "hpp", "cs", "swift",
        "rb", "php", "lua", "sh", "bash", "zsh", "fish", "sql", "gradle", "properties",
        "ini", "cfg", "conf", "csv", "tsv", "log", "env", "gitignore", "gitattributes",
        "editorconfig", "dockerignore", "proto", "graphql", "gql", "tf", "nix", "zig",
    )

    private val EXTENSIONLESS_TEXT_NAMES = setOf(
        "README", "LICENSE", "LICENCE", "COPYING", "NOTICE", "AUTHORS", "CHANGELOG",
        "HISTORY", "Makefile", "GNUmakefile", "Dockerfile", "Containerfile", "Vagrantfile",
        "Gemfile", "Rakefile", "Podfile", "Justfile", "Brewfile", "Procfile",
        ".gitignore", ".gitattributes", ".editorconfig", ".dockerignore", ".npmrc", ".env.example",
    )

    private val UNSUPPORTED_ACTIVE_OR_ARCHIVE_EXTENSIONS = setOf(
        "svg", "svgz", "zip", "gz", "tgz", "tar", "bz2", "xz", "7z", "rar",
        "apk", "aab", "dex", "jar", "war", "ear", "class", "exe", "dll", "so",
        "dylib", "bin", "wasm", "dmg", "iso", "msi", "bat", "cmd", "ps1", "vbs",
        "lnk", "pif", "scr", "com", "doc", "docx", "xls", "xlsx", "ppt", "pptx",
    )

    private val HTML_MARKUP_HINT = Regex(
        """<(?:!doctype\s+html|html|head|body|div|p|h[1-6]|table|section|article|main|span|style|ul|ol|pre)\b""",
        RegexOption.IGNORE_CASE,
    )

    private val HEX_SHA256_REGEX = Regex("^[0-9a-f]{64}$")

    private data class CacheKey(
        val hostId: String,
        val sharedWorkspaceId: String,
        val relativePath: String,
    )

    private data class CacheEntry(
        val cached: CachedRemoteFile,
        val lastAccessedMs: AtomicLong = AtomicLong(System.currentTimeMillis()),
    )

    private val cacheLock = Any()
    private val verifiedCache = HashMap<CacheKey, CacheEntry>()
    private val activePreviewRefCounts = HashMap<CacheKey, Int>()
    private val pendingPrefsLock = Any()
    // P1-R2-01: Monotonic per-host authorization generation preventing revoked downloads from re-registering!
    private val hostAuthGenerations = ConcurrentHashMap<String, AtomicLong>()

    fun currentHostAuthGeneration(hostId: String): Long =
        hostAuthGenerations.computeIfAbsent(hostId) { AtomicLong(0L) }.get()

    fun bumpHostAuthGeneration(hostId: String): Long =
        hostAuthGenerations.computeIfAbsent(hostId) { AtomicLong(0L) }.incrementAndGet()

    private fun shareHostPrefix(hostId: String): String {
        val digest = MessageDigest.getInstance("SHA-256").digest(hostId.toByteArray(Charsets.UTF_8))
        return "h_" + digest.take(8).joinToString("") { "%02x".format(it) } + "_"
    }

    fun previewCacheDir(context: Context): File =
        File(context.applicationContext.cacheDir, PREVIEW_DIR_NAME).apply { mkdirs() }

    fun shareCacheDir(context: Context): File =
        File(context.applicationContext.cacheDir, SHARE_DIR_NAME).apply { mkdirs() }

    /**
     * Strictly validates a workspace-relative path (`P1-R1-03`):
     * Rejects absolute paths (leading `/` or `\`, drive letters `C:`), URLs, NUL/control chars,
     * and standalone `.` / `..` traversal segments while permitting valid names such as `a..b.txt`.
     */
    fun validateRelativePath(raw: String): String? {
        val trimmed = raw.trim()
        if (trimmed.isEmpty() || trimmed.length > 4096) return null
        if (trimmed.startsWith("/") || trimmed.startsWith("\\") || trimmed.startsWith("~")) return null
        if (trimmed.contains("://") || trimmed.contains(':')) return null
        if (trimmed.any { it.code < 0x20 || it.code == 0x7F }) return null
        val normalized = trimmed.replace('\\', '/')
        val segments = normalized.split('/')
        if (segments.isEmpty()) return null
        for (seg in segments) {
            if (seg.isEmpty() || seg == "." || seg == "..") return null
        }
        return segments.joinToString("/")
    }

    fun looksLikeTextPath(relPath: String): Boolean {
        val leaf = relPath.replace('\\', '/').substringAfterLast('/')
        if (leaf in EXTENSIONLESS_TEXT_NAMES || leaf.uppercase(Locale.ROOT) in EXTENSIONLESS_TEXT_NAMES) {
            return true
        }
        val dot = leaf.lastIndexOf('.')
        if (dot <= 0 || dot == leaf.lastIndex) return false
        val ext = leaf.substring(dot + 1).lowercase(Locale.ROOT)
        return ext in SAFE_TEXT_EXTENSIONS
    }

    fun looksLikeImageOrPdfOrHtmlPath(relPath: String): Boolean {
        val leaf = relPath.replace('\\', '/').substringAfterLast('/')
        val ext = leaf.substringAfterLast('.', "").lowercase(Locale.ROOT)
        return ext in setOf("png", "jpg", "jpeg", "webp", "gif", "pdf", "html", "htm")
    }

    fun acquirePreviewRef(cached: CachedRemoteFile) {
        val key = CacheKey(cached.hostId, cached.sharedWorkspaceId, cached.relativePath)
        synchronized(cacheLock) {
            activePreviewRefCounts[key] = (activePreviewRefCounts[key] ?: 0) + 1
            verifiedCache[key]?.lastAccessedMs?.set(System.currentTimeMillis())
        }
    }

    fun releasePreviewRef(context: Context, cached: CachedRemoteFile) {
        val key = CacheKey(cached.hostId, cached.sharedWorkspaceId, cached.relativePath)
        synchronized(cacheLock) {
            val next = (activePreviewRefCounts[key] ?: 0) - 1
            if (next <= 0) {
                activePreviewRefCounts.remove(key)
            } else {
                activePreviewRefCounts[key] = next
            }
        }
        prunePreviewCache(previewCacheDir(context))
    }

    fun cleanupStaleCaches(context: Context) {
        val now = System.currentTimeMillis()
        runCatching {
            val previewDir = previewCacheDir(context)
            previewDir.listFiles()?.forEach { f ->
                if (f.name.endsWith(".part") || (f.isFile && now - f.lastModified() > 24L * 60L * 60L * 1000L)) {
                    f.delete()
                }
            }
            prunePreviewCache(previewDir)
        }
        runCatching {
            pruneShareCache(shareCacheDir(context), now)
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            runCatching { cleanupOrphanPendingDownloadsApi29Plus(context) }
        }
    }

    fun clearHostCache(context: Context? = null, hostId: String) {
        // P1-R2-01: Bump auth generation FIRST so any in-flight download finishing concurrently cannot re-register!
        bumpHostAuthGeneration(hostId)
        val removedFiles = mutableListOf<File>()
        synchronized(cacheLock) {
            val keys = verifiedCache.keys.filter { it.hostId == hostId }
            keys.forEach { key ->
                verifiedCache.remove(key)?.let { removedFiles.add(it.cached.file) }
                activePreviewRefCounts.remove(key)
            }
        }
        removedFiles.forEach { runCatching { it.delete() } }
        context?.let { ctx ->
            // P1-R2-01: Immediately purge unpublished `peer-share/` copies belonging to this revoked host
            val prefix = shareHostPrefix(hostId)
            runCatching {
                val shareRoot = shareCacheDir(ctx)
                shareRoot.listFiles()?.forEach { entry ->
                    if (entry.name.startsWith(prefix)) {
                        entry.deleteRecursively()
                    }
                }
                pruneShareCache(shareRoot, System.currentTimeMillis(), forceAll = false)
            }
        }
    }

    /** Best-effort deletion of a newly created SAF document URI on pre-copy cancellation/failure (`P1-R2-09`). */
    fun deleteSafDocumentBestEffort(context: Context, destUri: Uri) {
        runCatching {
            DocumentsContract.deleteDocument(context.applicationContext.contentResolver, destUri)
        }
    }

    /**
     * Revalidates current peer grant authorization, file revision, exact byte length, and full-file
     * SHA-256 digest against the desktop host before reusing, saving, opening, or sharing any
     * unpublished cached original (`P0-R1-01`).
     */
    suspend fun revalidateOriginal(
        context: Context,
        cached: CachedRemoteFile,
    ): Unit = withContext(Dispatchers.IO) {
        val key = CacheKey(cached.hostId, cached.sharedWorkspaceId, cached.relativePath)
        if (!cached.file.isFile || cached.file.length() != cached.totalBytes) {
            evictCacheEntry(key, cached.file)
            throw RemoteFileException(
                RemoteFileErrorKind.FILE_CHANGED_OR_CORRUPT,
                "cache_missing",
                "本地临时缓存已失效，请重新拉取文件。",
            )
        }

        val probe = try {
            readFileBytesWithBusyRetry(
                hostId = cached.hostId,
                sharedWorkspaceId = cached.sharedWorkspaceId,
                relPath = cached.relativePath,
                offset = 0L,
                length = 1,
                expectedRevision = cached.revision,
            )
        } catch (err: PeerBridgeException) {
            if (err.code in setOf("permission_denied", "path_escapes_root", "symlink_forbidden", "not_found", "file_changed")) {
                evictCacheEntry(key, cached.file)
            }
            throw mapBridgeError(err, cached.relativePath)
        }

        coroutineContext.ensureActive()

        val probeSha = probe.contentSha256?.trim()
        if (probe.hostId != cached.hostId ||
            probe.sharedWorkspaceId != cached.sharedWorkspaceId ||
            probe.revision != cached.revision ||
            probe.totalBytes != cached.totalBytes ||
            probeSha == null ||
            probeSha != cached.sha256
        ) {
            evictCacheEntry(key, cached.file)
            throw RemoteFileException(
                RemoteFileErrorKind.FILE_CHANGED_OR_CORRUPT,
                "file_changed",
                "远端文件版本或完整性校验已发生变化，已失效旧缓存，请重新拉取。",
            )
        }

        synchronized(cacheLock) {
            verifiedCache[key]?.lastAccessedMs?.set(System.currentTimeMillis())
        }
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
        val validPath = validateRelativePath(relativePath)
            ?: throw RemoteFileException(
                RemoteFileErrorKind.SECURITY_PATH_REJECTED,
                "invalid_path",
                "拒绝读取非法路径或越界路径。",
            )

        val startAuthGen = currentHostAuthGeneration(hostId)
        val key = CacheKey(hostId, sharedWorkspaceId, validPath)
        if (!forceRefresh) {
            val existing = synchronized(cacheLock) { verifiedCache[key]?.cached }
            if (existing != null && !existing.fromLegacyPreview) {
                try {
                    revalidateOriginal(context, existing)
                    onProgress(existing.totalBytes, existing.totalBytes)
                    return@withContext existing
                } catch (e: RemoteFileException) {
                    if (e.kind in setOf(
                            RemoteFileErrorKind.PERMISSION_DENIED_FILE_BYTES,
                            RemoteFileErrorKind.SECURITY_PATH_REJECTED,
                            RemoteFileErrorKind.NOT_FOUND,
                            RemoteFileErrorKind.FILE_TOO_LARGE,
                            RemoteFileErrorKind.UNSUPPORTED_LEGACY_HOST,
                        )
                    ) {
                        throw e
                    }
                    // Version changed or cache disappeared -> fall through to clean full re-fetch
                }
            }
        }

        val dir = previewCacheDir(context)
        val partFile = File(dir, "${UUID.randomUUID()}.part")
        var finalFile: File? = null
        var currentOffset = 0L
        var expectedRevision: String? = null
        var expectedSha256: String? = null
        var totalBytes = -1L
        var canonicalPath = validPath
        var mimeHint = "application/octet-stream"
        val digest = MessageDigest.getInstance("SHA-256")

        try {
            FileOutputStream(partFile).use { fos ->
                while (true) {
                    coroutineContext.ensureActive()
                    val chunk = try {
                        readFileBytesWithBusyRetry(
                            hostId = hostId,
                            sharedWorkspaceId = sharedWorkspaceId,
                            relPath = validPath,
                            offset = currentOffset,
                            length = CHUNK_SIZE_BYTES,
                            expectedRevision = expectedRevision,
                        )
                    } catch (err: PeerBridgeException) {
                        throw mapBridgeError(err, validPath)
                    }

                    // Explicit cancellation check after blocking JNI call returns (`P1-R1-07`)
                    coroutineContext.ensureActive()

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
                            canFallbackToTextPreview = looksLikeTextPath(validPath),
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
                        canonicalPath = validateRelativePath(chunk.relativePath) ?: validPath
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

            coroutineContext.ensureActive()

            val actualSha = digest.digest().joinToString("") { "%02x".format(it) }
            if (actualSha != expectedSha256) {
                throw RemoteFileException(
                    RemoteFileErrorKind.FILE_CHANGED_OR_CORRUPT,
                    "integrity_failed",
                    "SHA-256 校验不通过，文件可能已变更或损坏，已丢弃临时缓存。",
                )
            }

            val destFile = File(dir, "${UUID.randomUUID()}.bin")
            finalFile = destFile
            if (!partFile.renameTo(destFile)) {
                try {
                    partFile.copyTo(destFile, overwrite = true)
                    partFile.delete()
                } catch (copyErr: Throwable) {
                    runCatching { destFile.delete() }
                    throw copyErr
                }
            }

            val sniff = sniffFileFormat(destFile, canonicalPath, mimeHint)
            val safeName = sanitizeDownloadFileName(canonicalPath, sniff.mimeType)
            val result = CachedRemoteFile(
                hostId = hostId,
                sharedWorkspaceId = sharedWorkspaceId,
                relativePath = canonicalPath,
                displayName = safeName,
                revision = expectedRevision.orEmpty(),
                totalBytes = totalBytes.coerceAtLeast(0L),
                sha256 = actualSha,
                mimeType = sniff.mimeType,
                format = sniff.format,
                file = destFile,
                htmlPreviewEligible = sniff.htmlPreviewEligible,
                fromLegacyPreview = false,
                truncated = false,
            )

            // P1-R2-01: Final atomic check of cancellation + host authorization generation RIGHT BEFORE registration!
            var evictedOld: File? = null
            var rejectedByRevocation = false
            synchronized(cacheLock) {
                if (!coroutineContext.isActive || currentHostAuthGeneration(hostId) != startAuthGen) {
                    rejectedByRevocation = true
                } else {
                    val old = verifiedCache.put(key, CacheEntry(result))
                    if (old != null && old.cached.file.absolutePath != destFile.absolutePath) {
                        evictedOld = old.cached.file
                    }
                }
            }
            if (rejectedByRevocation) {
                runCatching { destFile.delete() }
                coroutineContext.ensureActive()
                throw RemoteFileException(
                    RemoteFileErrorKind.PERMISSION_DENIED_FILE_BYTES,
                    "grant_changed",
                    "下载完成期间主机授权已变更，已立即丢弃临时文件。",
                )
            }
            evictedOld?.let { runCatching { it.delete() } }
            prunePreviewCache(dir)
            result
        } catch (t: Throwable) {
            runCatching { partFile.delete() }
            finalFile?.let { f ->
                val registered = synchronized(cacheLock) {
                    verifiedCache[key]?.cached?.file?.absolutePath == f.absolutePath
                }
                if (!registered) {
                    runCatching { f.delete() }
                }
            }
            throw t
        }
    }

    private suspend fun readFileBytesWithBusyRetry(
        hostId: String,
        sharedWorkspaceId: String,
        relPath: String,
        offset: Long,
        length: Int,
        expectedRevision: String?,
    ): RemoteReadFileBytesChunk {
        var attempt = 0
        while (true) {
            coroutineContext.ensureActive()
            try {
                return PeerClient.readFileBytes(
                    hostId = hostId,
                    sharedWorkspaceId = sharedWorkspaceId,
                    relPath = relPath,
                    offset = offset,
                    length = length,
                    expectedRevision = expectedRevision,
                )
            } catch (err: PeerBridgeException) {
                if (err.code == "busy" && attempt < BUSY_BACKOFF_MS.size) {
                    delay(BUSY_BACKOFF_MS[attempt])
                    attempt++
                    continue
                }
                throw err
            }
        }
    }

    /**
     * Bounded UTF-8 text preview via legacy `read_file` (`P1-R1-05` & `P1-R1-07`).
     * Never used as a substitute for a verified original download.
     */
    suspend fun fetchLegacyTextPreview(
        hostId: String,
        sharedWorkspaceId: String,
        relativePath: String,
        maxBytes: Int = DEFAULT_TEXT_PREVIEW_BYTES,
    ): Pair<RemoteReadFileResult, RemoteFileFormat> = withContext(Dispatchers.IO) {
        val validPath = validateRelativePath(relativePath)
            ?: throw RemoteFileException(
                RemoteFileErrorKind.SECURITY_PATH_REJECTED,
                "invalid_path",
                "拒绝读取非法路径或越界路径。",
            )
        val result = try {
            PeerClient.readFile(
                hostId = hostId,
                sharedWorkspaceId = sharedWorkspaceId,
                relPath = validPath,
                maxBytes = maxBytes.coerceIn(1024, EXPANDED_TEXT_PREVIEW_BYTES),
            )
        } catch (err: PeerBridgeException) {
            // P1-R2-11: Distinguish legacy `read_file` permission_denied from `read_file_bytes` permission_denied!
            if (err.code == "permission_denied") {
                throw RemoteFileException(
                    kind = RemoteFileErrorKind.PERMISSION_DENIED_READ_FILE,
                    code = err.code,
                    message = "桌面端未授予工作区文件只读权限，无法预览该文本文件。",
                    canFallbackToTextPreview = false,
                )
            }
            throw mapBridgeError(err, validPath)
        }
        val leaf = validPath.substringAfterLast('/')
        val ext = leaf.substringAfterLast('.', "").lowercase(Locale.ROOT)
        val format = when {
            result.isBinary -> RemoteFileFormat.BINARY
            ext == "html" || ext == "htm" -> RemoteFileFormat.HTML
            ext == "md" || ext == "markdown" -> RemoteFileFormat.MARKDOWN
            ext == "json" -> RemoteFileFormat.JSON
            else -> RemoteFileFormat.TEXT_CODE
        }
        result to format
    }

    data class SniffedFileType(
        val format: RemoteFileFormat,
        val mimeType: String,
        val htmlPreviewEligible: Boolean = false,
    )

    /**
     * Strict magic-byte verification + extension conflict rejection (`P1-R1-03`).
     * Conflicting magic/extension, unsupported active/archive extensions, or unknown extensions
     * ALWAYS degrade to `BINARY` (`application/octet-stream`) for safe saving only.
     */
    fun sniffFileFormat(file: File, relativePath: String, mimeHint: String): SniffedFileType {
        val leaf = relativePath.replace('\\', '/').substringAfterLast('/')
        val dotIdx = leaf.lastIndexOf('.')
        val ext = if (dotIdx > 0 && dotIdx < leaf.lastIndex) {
            leaf.substring(dotIdx + 1).lowercase(Locale.ROOT)
        } else {
            ""
        }

        // 1. Hard-block active/archive/script-container extensions before magic sniffing
        if (ext in UNSUPPORTED_ACTIVE_OR_ARCHIVE_EXTENSIONS) {
            return SniffedFileType(RemoteFileFormat.BINARY, "application/octet-stream")
        }

        val header = ByteArray(8192)
        val readLen = runCatching {
            FileInputStream(file).use { it.read(header) }.coerceAtLeast(0)
        }.getOrDefault(0)

        val isPng = readLen >= 8 &&
            header[0] == 0x89.toByte() && header[1] == 0x50.toByte() &&
            header[2] == 0x4E.toByte() && header[3] == 0x47.toByte() &&
            header[4] == 0x0D.toByte() && header[5] == 0x0A.toByte() &&
            header[6] == 0x1A.toByte() && header[7] == 0x0A.toByte()
        if (isPng) {
            return if (ext.isEmpty() || ext == "png") {
                SniffedFileType(RemoteFileFormat.IMAGE, "image/png")
            } else {
                SniffedFileType(RemoteFileFormat.BINARY, "application/octet-stream")
            }
        }

        val isJpeg = readLen >= 3 &&
            header[0] == 0xFF.toByte() && header[1] == 0xD8.toByte() && header[2] == 0xFF.toByte()
        if (isJpeg) {
            return if (ext.isEmpty() || ext == "jpg" || ext == "jpeg") {
                SniffedFileType(RemoteFileFormat.IMAGE, "image/jpeg")
            } else {
                SniffedFileType(RemoteFileFormat.BINARY, "application/octet-stream")
            }
        }

        val isWebp = readLen >= 12 &&
            header[0] == 'R'.code.toByte() && header[1] == 'I'.code.toByte() &&
            header[2] == 'F'.code.toByte() && header[3] == 'F'.code.toByte() &&
            header[8] == 'W'.code.toByte() && header[9] == 'E'.code.toByte() &&
            header[10] == 'B'.code.toByte() && header[11] == 'P'.code.toByte()
        if (isWebp) {
            return if (ext.isEmpty() || ext == "webp") {
                SniffedFileType(RemoteFileFormat.IMAGE, "image/webp")
            } else {
                SniffedFileType(RemoteFileFormat.BINARY, "application/octet-stream")
            }
        }

        val isGif = readLen >= 6 &&
            header[0] == 'G'.code.toByte() && header[1] == 'I'.code.toByte() && header[2] == 'F'.code.toByte() &&
            header[3] == '8'.code.toByte() && (header[4] == '7'.code.toByte() || header[4] == '9'.code.toByte()) &&
            header[5] == 'a'.code.toByte()
        if (isGif) {
            return if (ext.isEmpty() || ext == "gif") {
                SniffedFileType(RemoteFileFormat.IMAGE, "image/gif")
            } else {
                SniffedFileType(RemoteFileFormat.BINARY, "application/octet-stream")
            }
        }

        val isPdf = readLen >= 5 &&
            header[0] == '%'.code.toByte() && header[1] == 'P'.code.toByte() &&
            header[2] == 'D'.code.toByte() && header[3] == 'F'.code.toByte() &&
            header[4] == '-'.code.toByte()
        if (isPdf) {
            return if (ext.isEmpty() || ext == "pdf") {
                SniffedFileType(RemoteFileFormat.PDF, "application/pdf")
            } else {
                SniffedFileType(RemoteFileFormat.BINARY, "application/octet-stream")
            }
        }

        // Known binary extension with non-matching magic -> reject as conflict binary
        if (ext in setOf("png", "jpg", "jpeg", "webp", "gif", "pdf")) {
            return SniffedFileType(RemoteFileFormat.BINARY, "application/octet-stream")
        }

        // Only allow whitelisted text/code extensions or known extensionless text filenames (`P1-R1-03`)
        val isAllowedTextName = (ext in SAFE_TEXT_EXTENSIONS) ||
            (ext.isEmpty() && (leaf in EXTENSIONLESS_TEXT_NAMES || leaf.uppercase(Locale.ROOT) in EXTENSIONLESS_TEXT_NAMES))
        if (!isAllowedTextName) {
            return SniffedFileType(RemoteFileFormat.BINARY, "application/octet-stream")
        }

        val isLikelyText = if (readLen == 0) {
            true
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
            !nulFound && suspiciousControl * 10 <= readLen && isStrictUtf8Prefix(header, readLen)
        }

        if (!isLikelyText) {
            return SniffedFileType(RemoteFileFormat.BINARY, "application/octet-stream")
        }

        return when (ext) {
            "html", "htm" -> {
                val prefixText = String(header, 0, readLen, Charsets.UTF_8)
                val eligible = file.length() in 1L..MAX_HTML_PREVIEW_BYTES && HTML_MARKUP_HINT.containsMatchIn(prefixText)
                SniffedFileType(RemoteFileFormat.HTML, "text/html", htmlPreviewEligible = eligible)
            }
            "md", "markdown" -> SniffedFileType(RemoteFileFormat.MARKDOWN, "text/markdown")
            "json" -> SniffedFileType(RemoteFileFormat.JSON, "application/json")
            else -> SniffedFileType(RemoteFileFormat.TEXT_CODE, "text/plain")
        }
    }

    private fun isStrictUtf8Prefix(bytes: ByteArray, length: Int): Boolean {
        val decoder = Charsets.UTF_8.newDecoder()
            .onMalformedInput(CodingErrorAction.REPORT)
            .onUnmappableCharacter(CodingErrorAction.REPORT)
        for (trim in 0..minOf(3, length)) {
            val tryLen = length - trim
            if (tryLen <= 0) return true
            try {
                decoder.reset()
                decoder.decode(ByteBuffer.wrap(bytes, 0, tryLen))
                return true
            } catch (_: CharacterCodingException) {
                // Retry trimming a potentially split trailing multi-byte sequence
            }
        }
        return false
    }

    /**
     * Reads at most `maxBytes` strictly decoded UTF-8 text from a verified cached file so
     * multi-megabyte files NEVER exhaust UI memory (`P1-R1-05`).
     */
    fun readVerifiedUtf8Prefix(file: File, maxBytes: Int = EXPANDED_TEXT_PREVIEW_BYTES): Pair<String, Boolean>? {
        if (!file.isFile) return null
        val fileLen = file.length()
        val toRead = minOf(fileLen, maxBytes.toLong()).toInt()
        val truncated = fileLen > maxBytes.toLong()
        val buf = ByteArray(toRead)
        val actual = runCatching {
            FileInputStream(file).use { input ->
                var off = 0
                while (off < toRead) {
                    val n = input.read(buf, off, toRead - off)
                    if (n <= 0) break
                    off += n
                }
                off
            }
        }.getOrNull() ?: return null

        val decoder = Charsets.UTF_8.newDecoder()
            .onMalformedInput(CodingErrorAction.REPORT)
            .onUnmappableCharacter(CodingErrorAction.REPORT)
        val maxTrim = if (truncated) minOf(3, actual) else 0
        for (trim in 0..maxTrim) {
            val tryLen = actual - trim
            if (tryLen <= 0) return "" to truncated
            try {
                decoder.reset()
                val text = decoder.decode(ByteBuffer.wrap(buf, 0, tryLen)).toString()
                val clean = if (text.startsWith("\uFEFF")) text.substring(1) else text
                return clean to truncated
            } catch (_: CharacterCodingException) {
                if (!truncated) return null
            }
        }
        return null
    }

    /**
     * Strict filename sanitization (`P1-R1-03`):
     * - Strips control / BiDi / illegal chars & collapses double extensions
     * - Binds extension strictly to verified MIME (unknown/conflict -> `.bin`, plain text -> safe whitelist or `.txt`)
     * - Enforces full UTF-8 byte length <= 120 bytes by Unicode code points (never splits surrogate pairs!)
     */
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

        val baseCandidate = if (cleaned.isBlank() || cleaned == "." || cleaned == "..") {
            "file-${UUID.randomUUID().toString().take(8)}"
        } else {
            cleaned
        }

        val dotIdx = baseCandidate.lastIndexOf('.')
        var rawStem = if (dotIdx > 0) baseCandidate.substring(0, dotIdx) else baseCandidate
        var rawExt = if (dotIdx > 0 && dotIdx < baseCandidate.lastIndex) {
            baseCandidate.substring(dotIdx + 1).lowercase(Locale.ROOT)
        } else {
            ""
        }

        // Prevent double-extension masquerading (e.g. report.pdf.html -> report_pdf)
        rawStem = rawStem.replace('.', '_').trim('_').ifBlank {
            "file_${UUID.randomUUID().toString().take(6)}"
        }
        if (rawStem.uppercase(Locale.ROOT) in WINDOWS_RESERVED_NAMES) {
            rawStem = "file_$rawStem"
        }

        val safeExt = when (verifiedMime) {
            "image/png" -> "png"
            "image/jpeg" -> if (rawExt == "jpeg") "jpeg" else "jpg"
            "image/webp" -> "webp"
            "image/gif" -> "gif"
            "application/pdf" -> "pdf"
            "text/html" -> "html"
            "text/markdown" -> "md"
            "application/json" -> "json"
            "text/plain" -> {
                if (rawExt.length in 1..12 && rawExt in SAFE_TEXT_EXTENSIONS) rawExt
                else "txt"
            }
            else -> "bin"
        }

        val suffix = ".$safeExt"
        val suffixBytes = suffix.toByteArray(Charsets.UTF_8).size
        val maxStemBytes = (120 - suffixBytes).coerceAtLeast(12)
        val trimmedStem = truncateUtf8ByCodePoint(rawStem, maxStemBytes).trimEnd('.', ' ', '_').ifBlank { "file" }
        return "$trimmedStem$suffix"
    }

    private fun truncateUtf8ByCodePoint(input: String, maxBytes: Int): String {
        if (input.toByteArray(Charsets.UTF_8).size <= maxBytes) return input
        val out = StringBuilder()
        var used = 0
        var i = 0
        while (i < input.length) {
            val cp = Character.codePointAt(input, i)
            val charCount = Character.charCount(cp)
            val piece = input.substring(i, i + charCount)
            val pieceBytes = piece.toByteArray(Charsets.UTF_8).size
            if (used + pieceBytes > maxBytes) break
            out.append(piece)
            used += pieceBytes
            i += charCount
        }
        return out.toString()
    }

    /**
     * Atomically saves a verified cached original to `Download/SchrodingerBox/` via MediaStore.Downloads
     * (API 29+): revalidates authorization/revision/SHA-256 first (`P0-R1-01`), records crash-recovery
     * pending URI (`P1-R1-04`), emits real byte progress (`P2-R1-09`), checks cancellation before
     * publishing, and queries the system-assigned `DISPLAY_NAME`.
     */
    @RequiresApi(Build.VERSION_CODES.Q)
    suspend fun saveToPublicDownloadsApi29Plus(
        context: Context,
        cached: CachedRemoteFile,
        isStillValid: () -> Boolean = { true },
        onProgress: (writtenBytes: Long, totalBytes: Long) -> Unit = { _, _ -> },
    ): SavedDownloadResult = withContext(Dispatchers.IO) {
        // P0-R1-01: Must re-verify authorization, revision, length & SHA-256 right before export!
        revalidateOriginal(context, cached)
        coroutineContext.ensureActive()
        check(isStillValid()) { "文件上下文已切换，已取消本次保存" }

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
        var recorded = false
        try {
            // P1-R3-09: Record pending URI inside try AND verify synchronous commit() succeeded;
            // if persistence fails, abort immediately so finally deletes the newly inserted row.
            recorded = recordPendingDownloadUri(context, uri)
            if (!recorded) {
                throw IllegalStateException("无法写入下载恢复记录，已中止本次保存以防止遗留未发布文件")
            }

            val expectedLen = cached.totalBytes
            var copied = 0L
            onProgress(0L, expectedLen)
            resolver.openOutputStream(uri)?.use { out ->
                FileInputStream(cached.file).use { input ->
                    val buf = ByteArray(64 * 1024)
                    while (true) {
                        coroutineContext.ensureActive()
                        if (!isStillValid()) throw IllegalStateException("文件上下文已切换，已终止保存")
                        val n = input.read(buf)
                        if (n <= 0) break
                        out.write(buf, 0, n)
                        copied += n
                        onProgress(copied, expectedLen)
                    }
                    out.flush()
                }
            } ?: throw IllegalStateException("无法打开系统下载输出流")

            if (copied != expectedLen) {
                throw IllegalStateException("写入字节长度不完整（$copied / $expectedLen）")
            }

            // Final check right before atomic IS_PENDING -> 0 publish (`P1-R1-04`)
            coroutineContext.ensureActive()
            if (!isStillValid()) throw IllegalStateException("文件上下文已切换，已终止发布")

            val finalizeValues = ContentValues().apply {
                put(MediaStore.MediaColumns.IS_PENDING, 0)
            }
            val updated = resolver.update(uri, finalizeValues, null, null)
            if (updated <= 0) {
                throw IllegalStateException("无法发布下载文件到系统下载目录")
            }
            published = true
            removePendingDownloadUri(context, uri)

            // Query actual system-assigned display name (e.g. `spec (1).pdf` on duplicate)
            val actualName = queryDisplayName(context, uri) ?: safeName
            SavedDownloadResult(
                uri = uri,
                displayName = actualName,
                locationLabel = "Download/$DOWNLOAD_SUBDIR/$actualName",
                fileIdentity = cached.identity,
            )
        } finally {
            if (!published) {
                // P1-R3-09: ONLY remove recovery record when deletion/absence is verified!
                val cleaned = deletePendingMediaStoreUriVerified(resolver, uri)
                if (recorded && cleaned) {
                    removePendingDownloadUri(context, uri)
                }
            }
        }
    }

    /**
     * Copies a verified cached original to a user-chosen SAF document URI (API 28 fallback),
     * keeping revalidation, context checks, and chunked writes ALL inside `try/finally` so any
     * revocation, cancellation, or context switch cleans up the newly created empty SAF document (`P1-R2-09`).
     */
    suspend fun copyCachedFileToUri(
        context: Context,
        cached: CachedRemoteFile,
        destUri: Uri,
        isStillValid: () -> Boolean = { true },
        onProgress: (writtenBytes: Long, totalBytes: Long) -> Unit = { _, _ -> },
    ): SavedDownloadResult = withContext(Dispatchers.IO) {
        val resolver = context.applicationContext.contentResolver
        var success = false
        try {
            revalidateOriginal(context, cached)
            coroutineContext.ensureActive()
            check(isStillValid()) { "文件上下文已切换，已取消本次保存" }

            val expectedLen = cached.totalBytes
            var copied = 0L
            onProgress(0L, expectedLen)
            resolver.openOutputStream(destUri)?.use { out ->
                FileInputStream(cached.file).use { input ->
                    val buf = ByteArray(64 * 1024)
                    while (true) {
                        coroutineContext.ensureActive()
                        if (!isStillValid()) throw IllegalStateException("文件上下文已切换，已终止保存")
                        val n = input.read(buf)
                        if (n <= 0) break
                        out.write(buf, 0, n)
                        copied += n
                        onProgress(copied, expectedLen)
                    }
                    out.flush()
                }
            } ?: throw IllegalStateException("无法写入所选目标位置")

            if (copied != expectedLen) {
                throw IllegalStateException("写入字节长度不完整（$copied / $expectedLen）")
            }
            success = true
            val actualName = queryDisplayName(context, destUri) ?: cached.displayName
            SavedDownloadResult(
                uri = destUri,
                displayName = actualName,
                locationLabel = actualName,
                fileIdentity = cached.identity,
            )
        } finally {
            if (!success) {
                runCatching { DocumentsContract.deleteDocument(resolver, destUri) }
            }
        }
    }

    /**
     * Creates a scoped read-only `content://` URI for system Open / Share (`P0-R1-01`, `P0-R1-02`,
     * `P1-R2-01`, `P2-R2-01`, `P2-R2-02`):
     * - Refuses unknown/conflict `BINARY` originals (save-only per Architecture §6.1).
     * - Reuses `existingPublicResult.uri` ONLY when `existingPublicResult.fileIdentity == cached.identity`.
     * - Otherwise revalidates authorization, revision, length & SHA-256, reserves share cache budget
     *   INCLUDING incoming file size, copies in cancellable 64 KiB chunks under a host-prefixed bucket
     *   so revocation purges it immediately, and checks host auth generation before returning URI.
     */
    suspend fun resolveShareUri(
        context: Context,
        cached: CachedRemoteFile,
        existingPublicResult: SavedDownloadResult? = null,
    ): Uri = withContext(Dispatchers.IO) {
        if (cached.format == RemoteFileFormat.BINARY) {
            throw RemoteFileException(
                RemoteFileErrorKind.GENERIC,
                "binary_save_only",
                "未知或格式冲突的二进制文件仅支持保存到本地，不支持直接外部打开或分享。",
            )
        }
        if (existingPublicResult != null && existingPublicResult.fileIdentity == cached.identity) {
            return@withContext existingPublicResult.uri
        }
        val startAuthGen = currentHostAuthGeneration(cached.hostId)
        revalidateOriginal(context, cached)
        coroutineContext.ensureActive()

        val shareRoot = shareCacheDir(context)
        val bucket = synchronized(pendingPrefsLock) {
            // P2-R3-01: Prune ONLY non-protected entries first; verify remaining quota BEFORE copying
            // so a recently handed-off share URI (15s protection window) is NEVER evicted prematurely.
            val remainingBytes = pruneShareCache(
                dir = shareRoot,
                nowMs = System.currentTimeMillis(),
                incomingBytes = cached.totalBytes,
            )
            if (remainingBytes + cached.totalBytes > MAX_SHARE_CACHE_BYTES) {
                throw RemoteFileException(
                    RemoteFileErrorKind.BUSY,
                    "share_cache_protected",
                    "上一个分享副本正处于接收应用读取保护期（15 秒），空间暂不足，请稍候几秒后再分享新文件。",
                )
            }
            val bucketName = "${shareHostPrefix(cached.hostId)}${UUID.randomUUID()}"
            File(shareRoot, bucketName).apply { mkdirs() }
        }
        val safeName = sanitizeDownloadFileName(cached.relativePath, cached.mimeType)
        val shareFile = File(bucket, safeName)
        try {
            // P2-R2-01: Chunked cancellable copy checking coroutine cancellation & host auth gen
            FileInputStream(cached.file).use { input ->
                FileOutputStream(shareFile).use { output ->
                    val buf = ByteArray(64 * 1024)
                    while (true) {
                        coroutineContext.ensureActive()
                        if (currentHostAuthGeneration(cached.hostId) != startAuthGen) {
                            throw RemoteFileException(
                                RemoteFileErrorKind.PERMISSION_DENIED_FILE_BYTES,
                                "grant_changed",
                                "主机授权已变更，已中止生成外部临时副本。",
                            )
                        }
                        val n = input.read(buf)
                        if (n <= 0) break
                        output.write(buf, 0, n)
                    }
                    output.flush()
                }
            }
            coroutineContext.ensureActive()
            if (currentHostAuthGeneration(cached.hostId) != startAuthGen) {
                throw RemoteFileException(
                    RemoteFileErrorKind.PERMISSION_DENIED_FILE_BYTES,
                    "grant_changed",
                    "主机授权已变更，已中止分享。",
                )
            }
            // Start the 15s delivery protection window at exact handoff completion
            bucket.setLastModified(System.currentTimeMillis())
            FileProvider.getUriForFile(
                context.applicationContext,
                "${context.applicationContext.packageName}.fileprovider",
                shareFile,
            )
        } catch (t: Throwable) {
            runCatching { bucket.deleteRecursively() }
            throw t
        }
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

    private fun queryDisplayName(context: Context, uri: Uri): String? = runCatching {
        context.applicationContext.contentResolver.query(
            uri,
            arrayOf(MediaStore.MediaColumns.DISPLAY_NAME),
            null,
            null,
            null,
        )?.use { cursor ->
            if (cursor.moveToFirst()) cursor.getString(0)?.takeIf { it.isNotBlank() } else null
        }
    }.getOrNull()

    private fun recordPendingDownloadUri(context: Context, uri: Uri): Boolean {
        return synchronized(pendingPrefsLock) {
            val prefs = context.applicationContext.getSharedPreferences(PENDING_PREFS_NAME, Context.MODE_PRIVATE)
            val set = prefs.getStringSet(KEY_PENDING_URIS, emptySet()).orEmpty().toMutableSet()
            set.add(uri.toString())
            // P1-R3-09: Synchronous commit() with return status checked by caller
            prefs.edit().putStringSet(KEY_PENDING_URIS, set).commit()
        }
    }

    private fun removePendingDownloadUri(context: Context, uri: Uri) {
        synchronized(pendingPrefsLock) {
            val prefs = context.applicationContext.getSharedPreferences(PENDING_PREFS_NAME, Context.MODE_PRIVATE)
            val set = prefs.getStringSet(KEY_PENDING_URIS, emptySet()).orEmpty().toMutableSet()
            if (set.remove(uri.toString())) {
                prefs.edit().putStringSet(KEY_PENDING_URIS, set).commit()
            }
        }
    }

    /**
     * Attempts to delete a pending MediaStore URI and returns `true` ONLY when deletion or
     * non-existence / published status is positively verified (`P1-R3-09`).
     * A `null` cursor, `delete() == 0` with unresolved state, or any exception returns `false`
     * so the pending URI remains persisted for future cleanup retry.
     */
    @RequiresApi(Build.VERSION_CODES.Q)
    private fun deletePendingMediaStoreUriVerified(
        resolver: android.content.ContentResolver,
        uri: Uri,
    ): Boolean {
        return try {
            val deletedRows = resolver.delete(uri, null, null)
            if (deletedRows > 0) {
                true
            } else {
                val cursor = resolver.query(
                    uri,
                    arrayOf(MediaStore.MediaColumns.IS_PENDING),
                    null,
                    null,
                    null,
                ) ?: return false
                cursor.use { c ->
                    if (!c.moveToFirst()) true
                    else c.getInt(0) == 0
                }
            }
        } catch (_: Throwable) {
            false
        }
    }

    @RequiresApi(Build.VERSION_CODES.Q)
    private fun cleanupOrphanPendingDownloadsApi29Plus(context: Context) {
        val uris = synchronized(pendingPrefsLock) {
            val prefs = context.applicationContext.getSharedPreferences(PENDING_PREFS_NAME, Context.MODE_PRIVATE)
            prefs.getStringSet(KEY_PENDING_URIS, emptySet()).orEmpty().toList()
        }
        if (uris.isEmpty()) return
        val resolver = context.applicationContext.contentResolver
        for (raw in uris) {
            val uri = runCatching { Uri.parse(raw) }.getOrNull() ?: continue
            // P1-R3-09: ONLY remove recovery record when entry is positively verified absent,
            // published (`IS_PENDING == 0`), or deleted (`delete() > 0` / verified absent).
            // Never treat a `null` cursor or `delete() == 0` as clean!
            val safeToForget = try {
                val cursor = resolver.query(
                    uri,
                    arrayOf(MediaStore.MediaColumns.IS_PENDING),
                    null,
                    null,
                    null,
                )
                if (cursor == null) {
                    false
                } else {
                    val state = cursor.use { c ->
                        if (!c.moveToFirst()) 0 // verified absent
                        else if (c.getInt(0) == 1) 1 // still pending -> must delete & verify
                        else 2 // verified published
                    }
                    when (state) {
                        0, 2 -> true
                        1 -> deletePendingMediaStoreUriVerified(resolver, uri)
                        else -> false
                    }
                }
            } catch (_: Throwable) {
                false
            }
            if (safeToForget) {
                removePendingDownloadUri(context, uri)
            }
        }
    }

    private fun evictCacheEntry(key: CacheKey, file: File) {
        synchronized(cacheLock) {
            verifiedCache.remove(key)
        }
        runCatching { file.delete() }
    }

    /**
     * Real 48 MiB LRU eviction (`P1-R1-02`): only skips entries actively held by an open viewer
     * (`refCount > 0`); idle cached entries are evicted oldest-first from BOTH memory map and disk!
     */
    private fun prunePreviewCache(dir: File) {
        val files = dir.listFiles()?.filter { it.isFile && !it.name.endsWith(".part") } ?: return
        var total = files.sumOf { it.length() }
        if (total <= MAX_PREVIEW_CACHE_BYTES) return

        val toDelete = mutableListOf<File>()
        synchronized(cacheLock) {
            val activeFilePaths = verifiedCache.entries
                .filter { (key, _) -> (activePreviewRefCounts[key] ?: 0) > 0 }
                .map { it.value.cached.file.absolutePath }
                .toSet()

            // First evict unreferenced orphan files on disk
            val knownPaths = verifiedCache.values.map { it.cached.file.absolutePath }.toSet()
            for (f in files.sortedBy { it.lastModified() }) {
                if (total <= MAX_PREVIEW_CACHE_BYTES) break
                if (f.absolutePath !in knownPaths) {
                    toDelete.add(f)
                    total -= f.length()
                }
            }

            // Then evict idle verifiedCache entries by LRU (`lastAccessedMs` ascending)
            if (total > MAX_PREVIEW_CACHE_BYTES) {
                val idleEntries = verifiedCache.entries
                    .filter { (key, entry) ->
                        (activePreviewRefCounts[key] ?: 0) <= 0 &&
                            entry.cached.file.absolutePath !in activeFilePaths
                    }
                    .sortedBy { it.value.lastAccessedMs.get() }
                for ((key, entry) in idleEntries) {
                    if (total <= MAX_PREVIEW_CACHE_BYTES) break
                    verifiedCache.remove(key)
                    toDelete.add(entry.cached.file)
                    total -= entry.cached.file.length()
                }
            }
        }
        toDelete.forEach { runCatching { it.delete() } }
    }

    private fun pruneShareCache(
        dir: File,
        nowMs: Long,
        forceAll: Boolean = false,
        incomingBytes: Long = 0L,
    ): Long {
        val entries = dir.listFiles()?.toList().orEmpty()
        var total = 0L
        val sized = entries.map { entry ->
            val size = entry.walkTopDown().filter { it.isFile }.sumOf { it.length() }
            total += size
            entry to size
        }.sortedBy { it.first.lastModified() }

        val targetLimit = (MAX_SHARE_CACHE_BYTES - incomingBytes.coerceAtLeast(0L)).coerceAtLeast(0L)
        for ((entry, size) in sized) {
            val expired = nowMs - entry.lastModified() > SHARE_RETENTION_MS
            val recentlyHandedOff = nowMs - entry.lastModified() < 15_000L
            val overBudget = total > targetLimit
            // P2-R3-01: Respect the 15s delivery protection window strictly; only explicit revocation
            // (`forceAll`) or TTL expiration may remove a protected share copy.
            if (forceAll || expired || (overBudget && !recentlyHandedOff)) {
                if (entry.deleteRecursively()) {
                    total -= size
                }
            }
        }
        return total
    }

    private fun mapBridgeError(err: PeerBridgeException, relativePath: String): RemoteFileException {
        val canTextFallback = looksLikeTextPath(relativePath)
        return when (err.code) {
            "permission_denied" -> RemoteFileException(
                kind = RemoteFileErrorKind.PERMISSION_DENIED_FILE_BYTES,
                code = err.code,
                message = "桌面端未开启文件原件读取权限。请在桌面端「设置 → 远程访问」中为当前移动设备显式开启「文件原件读取（最高 16 MiB）」后重试。",
                canFallbackToTextPreview = canTextFallback,
            )
            "path_escapes_root", "symlink_forbidden", "invalid_path" -> RemoteFileException(
                kind = RemoteFileErrorKind.SECURITY_PATH_REJECTED,
                code = err.code,
                message = "服务端安全沙箱拒绝读取该路径（符号链接或越界路径），无法通过修改授权绕过。",
                canFallbackToTextPreview = false,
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
            "busy" -> RemoteFileException(
                kind = RemoteFileErrorKind.BUSY,
                code = err.code,
                message = "桌面端文件读取通道繁忙，请稍后重试。",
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
