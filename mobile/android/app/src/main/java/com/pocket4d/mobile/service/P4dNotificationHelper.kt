package com.pocket4d.mobile.service

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import com.pocket4d.mobile.MainActivity
import com.pocket4d.mobile.R
import com.pocket4d.mobile.data.MobileNotificationPayload
import com.pocket4d.mobile.data.NotificationKind

/**
 * Manages the 3 notification channels and deep-link PendingIntents for Pocket4D.
 *
 * Security & Deduplication guarantees:
 * - `P1-R1-17`: Action/task notifications use `VISIBILITY_PRIVATE` + sanitized lockscreen
 *   `publicVersion` so commands, file contents, and approval details never leak on lockscreen.
 * - `P1-R1-18` / `P2-R3-03`: Distinguishes generic `NeedsAttention` fallback notifications
 *   ([NOTIF_ID_APPROVAL_FALLBACK]) from concrete approval prompts ([NOTIF_ID_APPROVAL_CONCRETE]).
 *   When `QUESTION_REQUIRED` arrives for `(hostId, threadId)`, ONLY the generic fallback for that
 *   exact `(hostId, threadId)` is cancelled — any concurrent concrete approval alert is preserved!
 */
object P4dNotificationHelper {
    const val CHANNEL_KEEPALIVE = "p4d_keepalive"
    const val CHANNEL_TASK_COMPLETED = "p4d_task_completed"
    const val CHANNEL_ACTION_REQUIRED = "p4d_action_required"

    private const val LEGACY_CHANNEL_KEEPALIVE = "sb_keepalive"
    private const val LEGACY_CHANNEL_TASK_COMPLETED = "sb_task_completed"
    private const val LEGACY_CHANNEL_ACTION_REQUIRED = "sb_action_required"

    const val EXTRA_HOST_ID = "com.pocket4d.mobile.EXTRA_HOST_ID"
    const val EXTRA_THREAD_ID = "com.pocket4d.mobile.EXTRA_THREAD_ID"
    const val EXTRA_INTERACTION_ID = "com.pocket4d.mobile.EXTRA_INTERACTION_ID"

    const val LEGACY_EXTRA_HOST_ID = "com.schrodingerbox.mobile.EXTRA_HOST_ID"
    const val LEGACY_EXTRA_THREAD_ID = "com.schrodingerbox.mobile.EXTRA_THREAD_ID"
    const val LEGACY_EXTRA_INTERACTION_ID = "com.schrodingerbox.mobile.EXTRA_INTERACTION_ID"

    const val KEEPALIVE_NOTIFICATION_ID = 1001

    const val NOTIF_ID_TASK_COMPLETED = 2000
    const val NOTIF_ID_APPROVAL_FALLBACK = 2001
    const val NOTIF_ID_APPROVAL_CONCRETE = 2002
    const val NOTIF_ID_QUESTION_REQUIRED = 2003

    // Tracks the concrete interaction ID & monotonic post version per `(tag, notifId)` so delayed
    // click-through or snapshot reconciliation NEVER wipes a newer interaction (`P1-R4-06` / `P1-R6-03` / `P1-R7-03`).
    private val activeSlotInteractionIds = java.util.concurrent.ConcurrentHashMap<String, String>()
    private val slotPostVersions = java.util.concurrent.ConcurrentHashMap<String, Long>()
    private val slotVersionCounter = java.util.concurrent.atomic.AtomicLong(0L)

    // P1-R5-04: Per-tag striped locks serialize slot identity checks, map updates, notify, and cancel
    // across ForegroundService (Dispatchers.IO) and ViewModel (Main) with zero memory growth.
    private val slotLocks = Array(64) { Any() }

    private fun slotLockFor(tag: String): Any =
        slotLocks[(tag.hashCode() and 0x7fffffff) % slotLocks.size]

    fun currentNotificationVersion(): Long = slotVersionCounter.get()

    fun buildThreadDeepLinkUri(hostId: String, threadId: String): Uri =
        Uri.Builder()
            .scheme("p4d")
            .authority("remote")
            .appendPath(hostId)
            .appendPath("threads")
            .appendPath(threadId)
            .build()

    fun ensureChannels(context: Context) {
        val manager = context.getSystemService(NotificationManager::class.java) ?: return

        val keepalive = NotificationChannel(
            CHANNEL_KEEPALIVE,
            "后台保活连接",
            NotificationManager.IMPORTANCE_LOW,
        ).apply {
            description = "保持与桌面端 Pocket4D 的实时连接"
            setShowBadge(false)
            enableVibration(false)
            setSound(null, null)
            lockscreenVisibility = Notification.VISIBILITY_PRIVATE
        }

        val completed = NotificationChannel(
            CHANNEL_TASK_COMPLETED,
            "任务完成提醒",
            NotificationManager.IMPORTANCE_HIGH,
        ).apply {
            description = "远端 AI 会话执行完成时提醒"
            enableVibration(true)
            lockscreenVisibility = Notification.VISIBILITY_PRIVATE
        }

        val actionRequired = NotificationChannel(
            CHANNEL_ACTION_REQUIRED,
            "待审批与待提问提醒",
            NotificationManager.IMPORTANCE_HIGH,
        ).apply {
            description = "远端会话需要权限审批或回答提问时高优先级提醒"
            enableVibration(true)
            vibrationPattern = longArrayOf(0, 220, 120, 220)
            lockscreenVisibility = Notification.VISIBILITY_PRIVATE
        }

        manager.createNotificationChannels(listOf(keepalive, completed, actionRequired))
        // Clean up superseded legacy channel IDs on in-place upgrades.
        listOf(
            LEGACY_CHANNEL_KEEPALIVE,
            LEGACY_CHANNEL_TASK_COMPLETED,
            LEGACY_CHANNEL_ACTION_REQUIRED,
        ).forEach { legacyId ->
            runCatching { manager.deleteNotificationChannel(legacyId) }
        }
    }

    fun buildKeepaliveNotification(
        context: Context,
        connectedCount: Int,
        totalCount: Int,
    ): Notification {
        ensureChannels(context)
        val openAppIntent = Intent(context, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP
        }
        val pendingIntent = PendingIntent.getActivity(
            context,
            0,
            openAppIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val contentText = when {
            totalCount == 0 -> "尚未配对桌面端主机"
            connectedCount > 0 -> "已连接 $connectedCount / $totalCount 台桌面端主机"
            else -> "正在重连桌面端主机（共 $totalCount 台）"
        }
        return NotificationCompat.Builder(context, CHANNEL_KEEPALIVE)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle("哆啦A梦的四次元口袋 · 后台运行中")
            .setContentText(contentText)
            .setOngoing(true)
            .setSilent(true)
            .setPriority(NotificationCompat.PRIORITY_LOW)
            .setCategory(NotificationCompat.CATEGORY_SERVICE)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setContentIntent(pendingIntent)
            .build()
    }

    fun buildThreadPendingIntent(
        context: Context,
        hostId: String,
        threadId: String,
        requestCode: Int,
        interactionId: String? = null,
    ): PendingIntent {
        val deepLink = buildThreadDeepLinkUri(hostId, threadId)
        val intent = Intent(Intent.ACTION_VIEW, deepLink, context, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or
                Intent.FLAG_ACTIVITY_SINGLE_TOP or
                Intent.FLAG_ACTIVITY_CLEAR_TOP
            putExtra(EXTRA_HOST_ID, hostId)
            putExtra(EXTRA_THREAD_ID, threadId)
            if (!interactionId.isNullOrBlank()) {
                putExtra(EXTRA_INTERACTION_ID, interactionId)
            }
        }
        return PendingIntent.getActivity(
            context,
            requestCode,
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
    }

    fun canPostNotifications(context: Context): Boolean {
        if (!NotificationManagerCompat.from(context).areNotificationsEnabled()) return false
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            return ContextCompat.checkSelfPermission(
                context,
                Manifest.permission.POST_NOTIFICATIONS,
            ) == PackageManager.PERMISSION_GRANTED
        }
        return true
    }

    // P1-R2-07: Strictly classify fallback by the explicit Rust `is_fallback` flag (never by summary text!)
    private fun isGenericFallbackApproval(payload: MobileNotificationPayload): Boolean =
        payload.kind == NotificationKind.APPROVAL_REQUIRED && payload.isFallback

    private fun sanitizeNotificationText(raw: String, maxLen: Int): String =
        raw.replace(Regex("[\\r\\n\\t\\p{Cntrl}]+"), " ").trim().take(maxLen)

    fun showEventNotification(context: Context, payload: MobileNotificationPayload) {
        if (!canPostNotifications(context)) return
        ensureChannels(context)

        val safeTitle = sanitizeNotificationText(payload.threadTitle, 64).ifBlank { "远端会话" }
        val safeHost = sanitizeNotificationText(payload.hostName, 40).ifBlank { "桌面主机" }
        val isGenericFallback = isGenericFallbackApproval(payload)

        val (channelId, badgeTitle, priority, defaults, notifId, publicText) = when (payload.kind) {
            NotificationKind.APPROVAL_REQUIRED -> NotifSpec(
                channelId = CHANNEL_ACTION_REQUIRED,
                title = "需要审批 · $safeTitle",
                priority = NotificationCompat.PRIORITY_MAX,
                defaults = NotificationCompat.DEFAULT_ALL,
                notifId = if (isGenericFallback) NOTIF_ID_APPROVAL_FALLBACK else NOTIF_ID_APPROVAL_CONCRETE,
                publicText = "远端会话需要权限审批，解锁后查看详情",
            )
            NotificationKind.QUESTION_REQUIRED -> NotifSpec(
                channelId = CHANNEL_ACTION_REQUIRED,
                title = "需要回答 · $safeTitle",
                priority = NotificationCompat.PRIORITY_MAX,
                defaults = NotificationCompat.DEFAULT_ALL,
                notifId = NOTIF_ID_QUESTION_REQUIRED,
                publicText = "远端会话等待你的回答，解锁后查看详情",
            )
            NotificationKind.TASK_COMPLETED -> NotifSpec(
                channelId = CHANNEL_TASK_COMPLETED,
                title = "任务完成 · $safeTitle",
                priority = NotificationCompat.PRIORITY_HIGH,
                defaults = NotificationCompat.DEFAULT_SOUND or NotificationCompat.DEFAULT_VIBRATE,
                notifId = NOTIF_ID_TASK_COMPLETED,
                publicText = "远端会话任务已完成，解锁后查看详情",
            )
        }

        // Unlocked private body omits arbitrary command dumps / oversized approval bodies (`P1-R1-17`)
        val bodyText = when (payload.kind) {
            NotificationKind.APPROVAL_REQUIRED -> "$safeHost · 请进入会话核对并处理审批请求"
            NotificationKind.QUESTION_REQUIRED -> "$safeHost · 请进入会话查看并回答提问"
            NotificationKind.TASK_COMPLETED -> "$safeHost · 任务已执行完成"
        }

        val requestCode = "${payload.hostId}:${payload.threadId}:$notifId".hashCode()
        val pendingIntent = buildThreadPendingIntent(
            context = context,
            hostId = payload.hostId,
            threadId = payload.threadId,
            requestCode = requestCode,
            interactionId = payload.interactionId,
        )

        val publicVersion = NotificationCompat.Builder(context, channelId)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle("哆啦A梦的四次元口袋")
            .setContentText(publicText)
            .setAutoCancel(true)
            .build()

        val notification = NotificationCompat.Builder(context, channelId)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(badgeTitle)
            .setContentText(bodyText)
            .setPriority(priority)
            .setDefaults(defaults)
            .setAutoCancel(true)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setPublicVersion(publicVersion)
            .setCategory(
                if (payload.kind == NotificationKind.TASK_COMPLETED) {
                    NotificationCompat.CATEGORY_STATUS
                } else {
                    NotificationCompat.CATEGORY_REMINDER
                }
            )
            .setWhen(payload.createdAtMs)
            .setContentIntent(pendingIntent)
            .build()

        val tag = "p4d:${payload.hostId}:${payload.threadId}"
        val manager = NotificationManagerCompat.from(context)
        val slotKey = "$tag#$notifId"
        val concreteId = payload.interactionId?.trim()?.takeIf { it.isNotEmpty() }
        // P1-R5-04 / P1-R7-03: Serialize fallback cancel, activeSlotInteractionIds/slotPostVersions
        // updates, and notify per thread tag; track versions ONLY for action slots (2001..2003)!
        synchronized(slotLockFor(tag)) {
            // P2-R3-03 + P1-R1-18: Cancel ONLY the generic NeedsAttention fallback notification when
            // a concrete QuestionRequired or concrete ApprovalRequired notification arrives for the
            // exact same `(hostId, threadId)`, preserving any concurrent concrete approval alert!
            if (payload.kind == NotificationKind.QUESTION_REQUIRED ||
                (payload.kind == NotificationKind.APPROVAL_REQUIRED && !isGenericFallback)
            ) {
                slotPostVersions.remove("$tag#$NOTIF_ID_APPROVAL_FALLBACK")
                runCatching {
                    manager.cancel(tag, NOTIF_ID_APPROVAL_FALLBACK)
                }
            }
            val isActionSlot = notifId == NOTIF_ID_APPROVAL_FALLBACK ||
                notifId == NOTIF_ID_APPROVAL_CONCRETE ||
                notifId == NOTIF_ID_QUESTION_REQUIRED
            if (isActionSlot) {
                if (concreteId != null) {
                    activeSlotInteractionIds[slotKey] = concreteId
                } else {
                    activeSlotInteractionIds.remove(slotKey)
                }
                slotPostVersions[slotKey] = slotVersionCounter.incrementAndGet()
            }
            runCatching {
                manager.notify(tag, notifId, notification)
            }
        }
    }

    /**
     * Cancels ONLY the generic NeedsAttention fallback notification (`2001`) for `(hostId, threadId)`,
     * never touching concrete approval (`2002`) or concrete question (`2003`) slots, and honoring
     * [maxVersionToCancel] so a newer `NeedsAttention` fallback round is NEVER wiped (`P1-R7-04`).
     */
    fun cancelFallbackNotification(
        context: Context,
        hostId: String,
        threadId: String,
        maxVersionToCancel: Long? = null,
    ) {
        val tag = "p4d:$hostId:$threadId"
        val manager = NotificationManagerCompat.from(context)
        synchronized(slotLockFor(tag)) {
            val fallbackKey = "$tag#$NOTIF_ID_APPROVAL_FALLBACK"
            val fallbackVer = slotPostVersions[fallbackKey] ?: 0L
            if (maxVersionToCancel == null || fallbackVer <= maxVersionToCancel) {
                slotPostVersions.remove(fallbackKey)
                runCatching { manager.cancel(tag, NOTIF_ID_APPROVAL_FALLBACK) }
            }
        }
    }

    /**
     * Cancels a concrete notification slot ONLY if the notification currently posted in that slot
     * still matches [interactionId] (`P1-R4-06` / `P1-R5-04` / `P1-R6-03`), serialized per thread
     * tag so a concurrent ForegroundService post for a newer interaction can NEVER be cancelled!
     */
    fun cancelNotificationIfMatchingInteraction(
        context: Context,
        hostId: String,
        threadId: String,
        interactionId: String,
    ) {
        val cleanId = interactionId.trim()
        if (cleanId.isEmpty()) return
        val tag = "p4d:$hostId:$threadId"
        val manager = NotificationManagerCompat.from(context)
        synchronized(slotLockFor(tag)) {
            for (slot in listOf(NOTIF_ID_APPROVAL_CONCRETE, NOTIF_ID_QUESTION_REQUIRED)) {
                val slotKey = "$tag#$slot"
                if (activeSlotInteractionIds[slotKey] == cleanId) {
                    activeSlotInteractionIds.remove(slotKey)
                    slotPostVersions.remove(slotKey)
                    runCatching { manager.cancel(tag, slot) }
                }
            }
        }
    }

    /**
     * Reconciles thread action notifications against an authoritative post-replay pending set
     * (`P1-R3-08` / `P1-R4-06` / `P1-R5-04` / `P1-R6-03`):
     * - Cancels generic fallback.
     * - Cancels concrete approval (`2002`) / question (`2003`) ONLY when zero interactions of that
     *   category remain AND the slot's posted version does NOT exceed [maxVersionToCancel] (protecting
     *   brand-new notifications posted by ForegroundService after the snapshot was requested!).
     */
    fun syncThreadActionNotifications(
        context: Context,
        hostId: String,
        threadId: String,
        hasPendingApproval: Boolean,
        hasPendingQuestion: Boolean,
        maxVersionToCancel: Long? = null,
    ) {
        val tag = "p4d:$hostId:$threadId"
        val manager = NotificationManagerCompat.from(context)
        synchronized(slotLockFor(tag)) {
            runCatching {
                val fallbackKey = "$tag#$NOTIF_ID_APPROVAL_FALLBACK"
                val fallbackVer = slotPostVersions[fallbackKey] ?: 0L
                if (maxVersionToCancel == null || fallbackVer <= maxVersionToCancel) {
                    slotPostVersions.remove(fallbackKey)
                    manager.cancel(tag, NOTIF_ID_APPROVAL_FALLBACK)
                }
                if (!hasPendingApproval) {
                    val approvalKey = "$tag#$NOTIF_ID_APPROVAL_CONCRETE"
                    val approvalVer = slotPostVersions[approvalKey] ?: 0L
                    if (maxVersionToCancel == null || approvalVer <= maxVersionToCancel) {
                        activeSlotInteractionIds.remove(approvalKey)
                        slotPostVersions.remove(approvalKey)
                        manager.cancel(tag, NOTIF_ID_APPROVAL_CONCRETE)
                    }
                }
                if (!hasPendingQuestion) {
                    val questionKey = "$tag#$NOTIF_ID_QUESTION_REQUIRED"
                    val questionVer = slotPostVersions[questionKey] ?: 0L
                    if (maxVersionToCancel == null || questionVer <= maxVersionToCancel) {
                        activeSlotInteractionIds.remove(questionKey)
                        slotPostVersions.remove(questionKey)
                        manager.cancel(tag, NOTIF_ID_QUESTION_REQUIRED)
                    }
                }
            }
        }
    }

    fun cancelThreadActionNotifications(context: Context, hostId: String, threadId: String) {
        val tag = "p4d:$hostId:$threadId"
        val legacyTag = "sb:$hostId:$threadId"
        val manager = NotificationManagerCompat.from(context)
        synchronized(slotLockFor(tag)) {
            activeSlotInteractionIds.remove("$tag#$NOTIF_ID_APPROVAL_CONCRETE")
            activeSlotInteractionIds.remove("$tag#$NOTIF_ID_QUESTION_REQUIRED")
            slotPostVersions.remove("$tag#$NOTIF_ID_APPROVAL_FALLBACK")
            slotPostVersions.remove("$tag#$NOTIF_ID_APPROVAL_CONCRETE")
            slotPostVersions.remove("$tag#$NOTIF_ID_QUESTION_REQUIRED")
            runCatching {
                manager.cancel(tag, NOTIF_ID_APPROVAL_FALLBACK)
                manager.cancel(tag, NOTIF_ID_APPROVAL_CONCRETE)
                manager.cancel(tag, NOTIF_ID_QUESTION_REQUIRED)
                manager.cancel(legacyTag, NOTIF_ID_APPROVAL_FALLBACK)
                manager.cancel(legacyTag, NOTIF_ID_APPROVAL_CONCRETE)
                manager.cancel(legacyTag, NOTIF_ID_QUESTION_REQUIRED)
            }
        }
    }

    private data class NotifSpec(
        val channelId: String,
        val title: String,
        val priority: Int,
        val defaults: Int,
        val notifId: Int,
        val publicText: String,
    )
}
