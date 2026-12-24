package com.schrodingerbox.mobile.data

import org.json.JSONArray
import org.json.JSONObject

class PeerBridgeException(
    val code: String,
    override val message: String,
) : Exception("[$code] $message")

data class MobileIdentityInfo(
    val mobileHostId: String,
    val mobileCertFp: String,
)

data class InvitePreview(
    val inviteId: String,
    val issuerHostId: String,
    val issuerDisplayName: String,
    val issuerCertFp: String,
    val workspaceCount: Int,
    val harnessCount: Int,
    val modelCount: Int,
    val capabilityTags: List<String>,
    val expiresAtMs: Long,
    val expired: Boolean,
    val hasDirectEndpoints: Boolean,
    val hasRelay: Boolean,
    val grantDigest: String,
)

data class PairedHostRecord(
    val hostId: String,
    val displayName: String,
    val certSha256: String,
    val endpoints: List<String>,
    val relayUrl: String?,
    val grantVersion: Long?,
    val grantDigest: String?,
    val pairedAtMs: Long,
) {
    fun toJson(): JSONObject = JSONObject().apply {
        put("host_id", hostId)
        put("display_name", displayName)
        put("cert_sha256", certSha256)
        put("endpoints", JSONArray(endpoints))
        if (relayUrl != null) put("relay_url", relayUrl)
        if (grantVersion != null) put("grant_version", grantVersion)
        if (grantDigest != null) put("grant_digest", grantDigest)
        put("paired_at_ms", pairedAtMs)
    }

    companion object {
        fun fromJson(obj: JSONObject): PairedHostRecord = PairedHostRecord(
            hostId = obj.optString("host_id"),
            displayName = obj.optString("display_name").ifBlank { obj.optString("host_id") },
            certSha256 = obj.optString("cert_sha256"),
            endpoints = obj.optJSONArray("endpoints").toStringList(),
            relayUrl = obj.optNullableString("relay_url"),
            grantVersion = obj.optNullableLong("grant_version"),
            grantDigest = obj.optNullableString("grant_digest"),
            pairedAtMs = obj.optLong("paired_at_ms", 0L),
        )
    }
}

enum class SbThemePreference(val wire: String, val label: String) {
    SYSTEM("system", "跟随系统"),
    DARK("dark", "深色 · 石墨暖珀"),
    LIGHT("light", "浅色 · 温润纸灰");

    companion object {
        fun fromWire(raw: String?): SbThemePreference =
            entries.firstOrNull { it.wire.equals(raw, ignoreCase = true) } ?: SYSTEM
    }
}

data class ThreadKey(
    val hostId: String,
    val threadId: String,
)

data class ThreadRef(
    val hostId: String,
    val threadId: String,
    val sharedWorkspaceId: String? = null,
    val title: String? = null,
) {
    val key: ThreadKey get() = ThreadKey(hostId, threadId)
}

data class HostConnectionStatus(
    val hostId: String,
    val displayName: String,
    val connected: Boolean,
    val transport: String?,
    val reconnectAttempts: Int,
    val lastError: String?,
    val connectionEpoch: Long = 0L,
)

data class RemoteSharedWorkspaceInfo(
    val sharedWorkspaceId: String,
    val name: String,
)

data class ThreadScrollAnchor(
    val anchorItemSeq: Long? = null,
    val firstVisibleIndex: Int = 0,
    val firstVisibleOffset: Int = 0,
)

data class RemoteCapabilities(
    val hostId: String,
    val sharedWorkspaceId: String?,
    val harnesses: List<String>,
    val modelsByHarness: Map<String, List<String>>,
    val canListThreads: Boolean = false,
    val canReadThread: Boolean = false,
    val canCreateThread: Boolean = false,
    val canSendMessage: Boolean = false,
    val canStop: Boolean = false,
    val canChangeConfig: Boolean = false,
    val canApprove: Boolean = false,
    val canAnswerQuestion: Boolean = false,
    val canReadFiles: Boolean = false,
    val canReadDiff: Boolean = false,
    val features: Set<String> = emptySet(),
) {
    val canCreateAndSend: Boolean get() = canCreateThread && canSendMessage
    val supportsThreadIndex: Boolean get() = FEATURE_THREAD_INDEX_V1 in features
    val supportsThreadIndexEvents: Boolean get() = FEATURE_THREAD_INDEX_EVENTS_V1 in features
    val supportsCreationIntent: Boolean get() = FEATURE_CREATION_INTENT_V1 in features
    val supportsFileBytes: Boolean get() = FEATURE_FILE_BYTES_V1 in features

    companion object {
        const val FEATURE_THREAD_INDEX_V1 = "thread_index_v1"
        const val FEATURE_THREAD_INDEX_EVENTS_V1 = "thread_index_events_v1"
        const val FEATURE_CREATION_INTENT_V1 = "creation_intent_v1"
        const val FEATURE_FILE_BYTES_V1 = "file_bytes_v1"
    }
}

sealed class ThreadRunState {
    data object Idle : ThreadRunState()
    data class Running(val actionSummary: String) : ThreadRunState()
    data object NeedsAttention : ThreadRunState()
    data object Completed : ThreadRunState()

    val isRunning: Boolean get() = this is Running

    fun label(): String = when (this) {
        Idle -> "空闲"
        is Running -> if (actionSummary.isNotBlank()) actionSummary else "运行中"
        NeedsAttention -> "待审批"
        Completed -> "已完成"
    }
}

data class RemoteThreadSummary(
    val hostId: String,
    val sharedWorkspaceId: String,
    val threadId: String,
    val title: String,
    val harness: String,
    val modelId: String?,
    val thinkingLevel: String?,
    val state: ThreadRunState,
    val updatedLabel: String,
    val updatedAtMs: Long,
    val totalTranscriptItems: Int,
    val pendingInteractionCount: Int,
    val parentThreadId: String? = null,
    val delegationRequestId: String? = null,
    val delegationPhase: String? = null,
) {
    val key: ThreadKey get() = ThreadKey(hostId, threadId)
    val isMarkedDelegated: Boolean
        get() = !parentThreadId.isNullOrBlank() || !delegationRequestId.isNullOrBlank()
    val selfNeedsAttention: Boolean
        get() = pendingInteractionCount > 0 || state is ThreadRunState.NeedsAttention
}

data class RemoteThreadRollup(
    val creationOrigin: String = "unknown",
    val isDelegated: Boolean = false,
    val directChildCount: Int = 0,
    val childCount: Int = 0,
    val runningChildCount: Int = 0,
    val attentionChildCount: Int = 0,
    val automationRunCount: Int = 0,
)

data class RemotePendingInteraction(
    val hostId: String,
    val sharedWorkspaceId: String,
    val threadId: String,
    val threadTitle: String,
    val harness: String,
    val interactionId: String,
    val kind: String,
    val summary: String,
    val updatedAtMs: Long,
)

data class ListThreadsResult(
    val hostId: String,
    val threads: List<RemoteThreadSummary>,
    val nextCursor: String?,
    val hasMore: Boolean,
    val pendingInteractions: List<RemotePendingInteraction>,
    val threadRollups: Map<String, RemoteThreadRollup> = emptyMap(),
)

enum class ThreadIndexView(val wire: String) {
    MAIN("main"),
    CHILDREN("children"),
    ATTENTION("attention"),
    ALL("all"),
}

enum class ThreadOriginGroup(val wire: String, val label: String) {
    UNCLASSIFIED("unclassified", "来源未确认"),
    AUTOMATION("automation", "定时与自动"),
    DELEGATED("delegated", "其他委派"),
}

enum class ThreadStatusFilter(val wire: String) {
    RUNNING("running"),
    ATTENTION("attention"),
}

data class RemoteThreadIndexRow(
    val summary: RemoteThreadSummary,
    val creationOrigin: String = "unknown",
    val isDelegated: Boolean = false,
    val directChildCount: Int? = null,
    val childCount: Int? = null,
    val runningChildCount: Int? = null,
    val attentionChildCount: Int? = null,
    val automationRunCount: Int = 0,
    val automationGroupKey: String? = null,
    val pendingInteractions: List<RemotePendingInteraction> = emptyList(),
    val pendingMore: Boolean = false,
    val pendingCursor: String? = null,
) {
    val key: ThreadKey get() = summary.key
    val selfNeedsAttention: Boolean get() = summary.selfNeedsAttention
    val hasAnyAttention: Boolean get() = selfNeedsAttention || (attentionChildCount ?: 0) > 0
    val hasAnyRunning: Boolean get() = summary.state.isRunning || (runningChildCount ?: 0) > 0
    val hasSubSessions: Boolean get() = (childCount ?: 0) > 0 || (directChildCount ?: 0) > 0
}

data class ListThreadIndexResult(
    val hostId: String,
    val rows: List<RemoteThreadIndexRow>,
    val nextCursor: String?,
    val hasMore: Boolean,
    val attentionThreadCount: Int?,
    val unclassifiedCount: Int?,
    val automationCount: Int?,
)

data class RemoteThreadPathNode(
    val threadId: String,
    val sharedWorkspaceId: String,
    val title: String,
)

data class GetThreadPathResult(
    val hostId: String,
    val nodes: List<RemoteThreadPathNode>,
    val complete: Boolean,
)

data class SubscribeThreadIndexResult(
    val hostId: String,
    val subscriptionId: Long,
    val connectionEpoch: Long,
)

data class PendingInteractionRef(
    val id: String,
    val kind: String,
    val summary: String,
)

data class DiffLine(
    val kind: String,
    val oldLine: Int?,
    val newLine: Int?,
    val content: String,
)

data class DiffHunk(
    val header: String,
    val lines: List<DiffLine>,
)

data class UnifiedDiffFile(
    val path: String,
    val hunks: List<DiffHunk>,
    val additions: Int,
    val deletions: Int,
    val confirmed: Boolean,
)

sealed class ToolPayload {
    data class Command(
        val command: String,
        val output: String,
        val exitCode: Int?,
        val cwd: String?,
    ) : ToolPayload()

    data class Diff(val files: List<UnifiedDiffFile>) : ToolPayload()

    data class ReadResult(
        val path: String,
        val lineRange: String?,
        val preview: String,
    ) : ToolPayload()

    data class Text(val detail: String) : ToolPayload()
}

data class ToolCallRecord(
    val id: String,
    val category: String,
    val toolName: String,
    val summary: String,
    val status: String,
    val lineCount: Int?,
    val durationMs: Long?,
    val payload: ToolPayload,
    val expanded: Boolean,
) {
    val isThinking: Boolean
        get() = toolName.contains("reason", ignoreCase = true) ||
            toolName.contains("think", ignoreCase = true) ||
            summary.startsWith("思考")
}

data class QuestionOption(
    val id: String,
    val label: String,
    val description: String?,
)

data class QuestionPromptItem(
    val id: String,
    val header: String,
    val question: String,
    val isMultiSelect: Boolean,
    val options: List<QuestionOption>,
    val allowFreeText: Boolean,
    val multiline: Boolean,
    val freeTextPlaceholder: String?,
)

data class ApprovalDetail(
    val target: String,
    val command: String?,
    val cwd: String?,
    val diffFiles: List<UnifiedDiffFile>,
    val reason: String?,
)

data class QuestionDetail(
    val prompt: String,
    val multiSelect: Boolean,
    val options: List<QuestionOption>,
    val allowFreeText: Boolean,
    val multiline: Boolean,
    val freeTextPlaceholder: String?,
    val prompts: List<QuestionPromptItem>,
)

sealed class InteractionPayload {
    data class Approval(val detail: ApprovalDetail) : InteractionPayload()
    data class Question(val detail: QuestionDetail) : InteractionPayload()
}

data class InteractionCard(
    val id: String,
    val relatedToolId: String?,
    val title: String,
    val summary: String,
    val payload: InteractionPayload,
    val resolutionLabel: String?,
) {
    val isPending: Boolean get() = resolutionLabel == null
}

sealed class TranscriptItem {
    abstract val id: String

    data class UserMessage(
        override val id: String,
        val content: String,
        val timestamp: String,
    ) : TranscriptItem()

    data class AssistantMessage(
        override val id: String,
        val content: String,
        val timestamp: String,
        val isStreaming: Boolean,
    ) : TranscriptItem()

    data class ToolCall(val record: ToolCallRecord) : TranscriptItem() {
        override val id: String get() = record.id
    }

    data class Interaction(
        val itemId: String,
        val card: InteractionCard,
    ) : TranscriptItem() {
        override val id: String get() = itemId
    }

    data class SystemNotice(
        override val id: String,
        val content: String,
        val timestamp: String,
    ) : TranscriptItem()
}

data class SequencedTranscriptItem(
    val itemSeq: Long,
    val item: TranscriptItem,
)

data class TranscriptPage(
    val threadId: String,
    val items: List<SequencedTranscriptItem>,
    val earliestSeq: Long?,
    val latestSeq: Long?,
    val totalItems: Int,
    val hasMore: Boolean,
    val hasNewer: Boolean = false,
)

data class SubscribeThreadResult(
    val hostId: String,
    val subscriptionId: Long,
    val thread: RemoteThreadSummary,
    val snapshot: TranscriptPage,
    val pendingInteractions: List<PendingInteractionRef>,
    val connectionEpoch: Long = 0L,
)

data class RemoteCreateThreadResult(
    val hostId: String,
    val threadId: String,
    val sharedWorkspaceId: String,
    val harness: String,
    val modelId: String?,
    val thinkingLevel: String?,
    val userItemSeq: Long,
)

data class RemoteUpdateThreadConfigResult(
    val hostId: String,
    val threadId: String,
    val modelId: String?,
    val thinkingLevel: String?,
)

data class RemoteResolveInteractionResult(
    val hostId: String,
    val threadId: String,
    val interactionId: String,
    val resolved: Boolean,
    val alreadyResolved: Boolean,
    val resolutionLabel: String? = null,
    val state: ThreadRunState,
    val pendingInteractions: List<PendingInteractionRef>,
)

data class RemoteDirEntry(
    val name: String,
    val relativePath: String,
    val isDir: Boolean,
    val sizeBytes: Long?,
)

data class RemoteListDirResult(
    val hostId: String,
    val sharedWorkspaceId: String,
    val relativePath: String,
    val entries: List<RemoteDirEntry>,
    val truncated: Boolean,
)

data class RemoteReadFileResult(
    val hostId: String,
    val sharedWorkspaceId: String,
    val relativePath: String,
    val content: String,
    val totalBytes: Long,
    val truncated: Boolean,
    val isBinary: Boolean,
)

data class RemoteReadFileBytesChunk(
    val hostId: String,
    val sharedWorkspaceId: String,
    val relativePath: String,
    val revision: String,
    val offset: Long,
    val bytesRead: Int,
    val totalBytes: Long,
    val eof: Boolean,
    val mimeHint: String,
    val contentSha256: String?,
    val dataBase64: String,
)

data class RemoteChangeSummary(
    val relativePath: String,
    val additions: Int,
    val deletions: Int,
    val diffPreview: String?,
)

data class RemoteListChangesResult(
    val hostId: String,
    val sharedWorkspaceId: String,
    val threadId: String,
    val changes: List<RemoteChangeSummary>,
)

enum class NotificationKind {
    TASK_COMPLETED,
    APPROVAL_REQUIRED,
    QUESTION_REQUIRED,
}

data class MobileNotificationPayload(
    val notificationId: String,
    val hostId: String,
    val hostName: String,
    val threadId: String,
    val threadTitle: String,
    val kind: NotificationKind,
    val summary: String,
    val createdAtMs: Long,
    val isFallback: Boolean = false,
    val interactionId: String? = null,
)

sealed class MobileBridgeEvent {
    data class HostStateChanged(
        val hostId: String,
        val connected: Boolean,
        val detail: String,
        val connectionEpoch: Long = 0L,
    ) : MobileBridgeEvent()

    data class ThreadStreamEvent(
        val hostId: String,
        val subscriptionId: Long,
        val threadId: String,
        val eventJson: JSONObject,
        val connectionEpoch: Long = 0L,
    ) : MobileBridgeEvent()

    data class ThreadIndexInvalidated(
        val hostId: String,
        val subscriptionId: Long,
        val connectionEpoch: Long = 0L,
    ) : MobileBridgeEvent()

    data class ThreadIndexClosed(
        val hostId: String,
        val subscriptionId: Long,
        val reason: String,
        val connectionEpoch: Long = 0L,
    ) : MobileBridgeEvent()

    data class Notification(
        val payload: MobileNotificationPayload,
    ) : MobileBridgeEvent()
}

// ---------------------------------------------------------------------------
// JSON Parsing Helpers
// ---------------------------------------------------------------------------

internal object ModelParsers {

    fun parseIdentity(obj: JSONObject): MobileIdentityInfo = MobileIdentityInfo(
        mobileHostId = obj.optString("mobile_host_id"),
        mobileCertFp = obj.optString("mobile_cert_fp"),
    )

    fun parseInvitePreview(obj: JSONObject): InvitePreview = InvitePreview(
        inviteId = obj.optString("invite_id"),
        issuerHostId = obj.optString("issuer_host_id"),
        issuerDisplayName = obj.optString("issuer_display_name").ifBlank { obj.optString("issuer_host_id") },
        issuerCertFp = obj.optString("issuer_cert_fp"),
        workspaceCount = obj.optInt("workspace_count", 0),
        harnessCount = obj.optInt("harness_count", 0),
        modelCount = obj.optInt("model_count", 0),
        capabilityTags = obj.optJSONArray("capability_tags").toStringList(),
        expiresAtMs = obj.optLong("expires_at_ms", 0L),
        expired = obj.optBoolean("expired", false),
        hasDirectEndpoints = obj.optBoolean("has_direct_endpoints", false),
        hasRelay = obj.optBoolean("has_relay", false),
        grantDigest = obj.optString("grant_digest"),
    )

    fun parseHostStatus(obj: JSONObject): HostConnectionStatus = HostConnectionStatus(
        hostId = obj.optString("host_id"),
        displayName = obj.optString("display_name").ifBlank { obj.optString("host_id") },
        connected = obj.optBoolean("connected", false),
        transport = obj.optNullableString("transport"),
        reconnectAttempts = obj.optInt("reconnect_attempts", 0),
        lastError = obj.optNullableString("last_error"),
        connectionEpoch = obj.optLong("connection_epoch", 0L),
    )

    fun parseWorkspaces(obj: JSONObject): List<RemoteSharedWorkspaceInfo> {
        val arr = obj.optJSONArray("workspaces") ?: return emptyList()
        return List(arr.length()) { idx ->
            val item = arr.getJSONObject(idx)
            RemoteSharedWorkspaceInfo(
                sharedWorkspaceId = item.optString("shared_workspace_id"),
                name = item.optString("name").ifBlank { item.optString("shared_workspace_id") },
            )
        }
    }

    fun parseCapabilities(obj: JSONObject): RemoteCapabilities {
        val harnesses = obj.optJSONArray("harnesses").toStringList()
        val modelsObj = obj.optJSONObject("models_by_harness")
        val modelsByHarness = linkedMapOf<String, List<String>>()
        if (modelsObj != null) {
            val keys = modelsObj.keys()
            while (keys.hasNext()) {
                val key = keys.next()
                modelsByHarness[key] = modelsObj.optJSONArray(key).toStringList()
            }
        }
        val caps = obj.optJSONObject("capabilities")
        val features = obj.optJSONArray("features").toStringList().toSet()
        return RemoteCapabilities(
            hostId = obj.optString("host_id"),
            sharedWorkspaceId = obj.optNullableString("shared_workspace_id"),
            harnesses = harnesses,
            modelsByHarness = modelsByHarness,
            canListThreads = caps?.optBoolean("allow_list_threads", false) ?: false,
            canReadThread = caps?.optBoolean("allow_read_thread", false) ?: false,
            canCreateThread = caps?.optBoolean("allow_create_thread", false) ?: false,
            canSendMessage = caps?.optBoolean("allow_send", false) ?: false,
            canStop = caps?.optBoolean("allow_stop", false) ?: false,
            canChangeConfig = caps?.optBoolean("allow_change_config", false) ?: false,
            canApprove = caps?.optBoolean("allow_resolve_approval", false) ?: false,
            canAnswerQuestion = caps?.optBoolean("allow_answer_question", false) ?: false,
            canReadFiles = caps?.optBoolean("allow_read_files", false) ?: false,
            canReadDiff = caps?.optBoolean("allow_read_diff", false) ?: false,
            features = features,
        )
    }

    fun parseThreadRunState(raw: Any?): ThreadRunState = when (raw) {
        is String -> when (raw) {
            "NeedsAttention" -> ThreadRunState.NeedsAttention
            "Completed" -> ThreadRunState.Completed
            else -> ThreadRunState.Idle
        }
        is JSONObject -> {
            val running = raw.optJSONObject("Running")
            if (running != null) {
                ThreadRunState.Running(running.optString("action_summary"))
            } else {
                ThreadRunState.Idle
            }
        }
        else -> ThreadRunState.Idle
    }

    fun parseThreadSummary(obj: JSONObject): RemoteThreadSummary = RemoteThreadSummary(
        hostId = obj.optString("host_id"),
        sharedWorkspaceId = obj.optString("shared_workspace_id"),
        threadId = obj.optString("thread_id"),
        title = obj.optString("title").ifBlank { "未命名会话" },
        harness = obj.optString("harness", "Codex"),
        modelId = obj.optNullableString("model_id"),
        thinkingLevel = obj.optNullableString("thinking_level"),
        state = parseThreadRunState(obj.opt("state")),
        updatedLabel = obj.optString("updated_label"),
        updatedAtMs = obj.optLong("updated_at_ms", 0L),
        totalTranscriptItems = obj.optInt("total_transcript_items", 0),
        pendingInteractionCount = obj.optInt("pending_interaction_count", 0),
        parentThreadId = obj.optNullableString("parent_thread_id"),
        delegationRequestId = obj.optNullableString("delegation_request_id"),
        delegationPhase = obj.optNullableString("delegation_phase"),
    )

    fun parsePendingInteractionRef(obj: JSONObject): PendingInteractionRef = PendingInteractionRef(
        id = obj.optString("id"),
        kind = obj.optString("kind", "Approval"),
        summary = obj.optString("summary"),
    )

    fun parsePendingInteractionList(arr: JSONArray?): List<RemotePendingInteraction> {
        if (arr == null) return emptyList()
        return List(arr.length()) { idx ->
            val p = arr.getJSONObject(idx)
            RemotePendingInteraction(
                hostId = p.optString("host_id"),
                sharedWorkspaceId = p.optString("shared_workspace_id"),
                threadId = p.optString("thread_id"),
                threadTitle = p.optString("thread_title"),
                harness = p.optString("harness"),
                interactionId = p.optString("interaction_id"),
                kind = p.optString("kind", "Approval"),
                summary = p.optString("summary"),
                updatedAtMs = p.optLong("updated_at_ms", 0L),
            )
        }
    }

    fun parseListThreads(obj: JSONObject): ListThreadsResult {
        val threadsArr = obj.optJSONArray("threads")
        val threads = if (threadsArr != null) {
            List(threadsArr.length()) { parseThreadSummary(threadsArr.getJSONObject(it)) }
        } else {
            emptyList()
        }
        val pending = parsePendingInteractionList(obj.optJSONArray("pending_interactions"))
        val rollupsObj = obj.optJSONObject("thread_rollups")
        val rollups = linkedMapOf<String, RemoteThreadRollup>()
        if (rollupsObj != null) {
            val keys = rollupsObj.keys()
            while (keys.hasNext()) {
                val key = keys.next()
                val r = rollupsObj.optJSONObject(key) ?: continue
                rollups[key] = RemoteThreadRollup(
                    creationOrigin = r.optString("creation_origin", "unknown"),
                    isDelegated = r.optBoolean("is_delegated", false),
                    directChildCount = r.optInt("direct_child_count", 0),
                    childCount = r.optInt("child_count", 0),
                    runningChildCount = r.optInt("running_child_count", 0),
                    attentionChildCount = r.optInt("attention_child_count", 0),
                    automationRunCount = r.optInt("automation_run_count", 0),
                )
            }
        }
        return ListThreadsResult(
            hostId = obj.optString("host_id"),
            threads = threads,
            nextCursor = obj.optNullableString("next_cursor"),
            hasMore = obj.optBoolean("has_more", false),
            pendingInteractions = pending,
            threadRollups = rollups,
        )
    }

    fun parseThreadIndexRow(obj: JSONObject): RemoteThreadIndexRow {
        val summaryObj = obj.optJSONObject("summary") ?: obj
        return RemoteThreadIndexRow(
            summary = parseThreadSummary(summaryObj),
            creationOrigin = obj.optString("creation_origin", "unknown"),
            isDelegated = obj.optBoolean("is_delegated", false),
            directChildCount = obj.optNullableInt("direct_child_count"),
            childCount = obj.optNullableInt("child_count"),
            runningChildCount = obj.optNullableInt("running_child_count"),
            attentionChildCount = obj.optNullableInt("attention_child_count"),
            automationRunCount = obj.optInt("automation_run_count", 0),
            automationGroupKey = obj.optNullableString("automation_group_key"),
            pendingInteractions = parsePendingInteractionList(obj.optJSONArray("pending_interactions")),
            pendingMore = obj.optBoolean("pending_more", false),
            pendingCursor = obj.optNullableString("pending_cursor"),
        )
    }

    fun parseListThreadIndex(obj: JSONObject): ListThreadIndexResult {
        val rowsArr = obj.optJSONArray("rows")
        val rows = if (rowsArr != null) {
            List(rowsArr.length()) { parseThreadIndexRow(rowsArr.getJSONObject(it)) }
        } else {
            emptyList()
        }
        return ListThreadIndexResult(
            hostId = obj.optString("host_id"),
            rows = rows,
            nextCursor = obj.optNullableString("next_cursor"),
            hasMore = obj.optBoolean("has_more", false),
            attentionThreadCount = obj.optNullableInt("attention_thread_count"),
            unclassifiedCount = obj.optNullableInt("unclassified_count"),
            automationCount = obj.optNullableInt("automation_count"),
        )
    }

    fun parseThreadPath(obj: JSONObject): GetThreadPathResult {
        val nodesArr = obj.optJSONArray("nodes")
        val nodes = if (nodesArr != null) {
            List(nodesArr.length()) { idx ->
                val n = nodesArr.getJSONObject(idx)
                RemoteThreadPathNode(
                    threadId = n.optString("thread_id"),
                    sharedWorkspaceId = n.optString("shared_workspace_id"),
                    title = n.optString("title").ifBlank { "未命名会话" },
                )
            }
        } else {
            emptyList()
        }
        return GetThreadPathResult(
            hostId = obj.optString("host_id"),
            nodes = nodes,
            complete = obj.optBoolean("complete", true),
        )
    }

    fun parseSubscribeThreadIndex(obj: JSONObject): SubscribeThreadIndexResult =
        SubscribeThreadIndexResult(
            hostId = obj.optString("host_id"),
            subscriptionId = obj.optLong("subscription_id", 0L),
            connectionEpoch = obj.optLong("connection_epoch", 0L),
        )

    fun parseDiffFile(obj: JSONObject): UnifiedDiffFile {
        val hunksArr = obj.optJSONArray("hunks")
        val hunks = if (hunksArr != null) {
            List(hunksArr.length()) { hIdx ->
                val h = hunksArr.getJSONObject(hIdx)
                val linesArr = h.optJSONArray("lines")
                val lines = if (linesArr != null) {
                    List(linesArr.length()) { lIdx ->
                        val l = linesArr.getJSONObject(lIdx)
                        val rawKind = l.optString("kind", "Context")
                        val normalizedKind = when (rawKind.lowercase()) {
                            "added", "add", "+" -> "Added"
                            "removed", "remove", "delete", "deleted", "-" -> "Removed"
                            else -> "Context"
                        }
                        DiffLine(
                            kind = normalizedKind,
                            oldLine = l.optNullableInt("old_line"),
                            newLine = l.optNullableInt("new_line"),
                            content = l.optString("content"),
                        )
                    }
                } else {
                    emptyList()
                }
                DiffHunk(header = h.optString("header"), lines = lines)
            }
        } else {
            emptyList()
        }
        return UnifiedDiffFile(
            path = obj.optString("path"),
            hunks = hunks,
            additions = obj.optInt("additions", 0),
            deletions = obj.optInt("deletions", 0),
            confirmed = obj.optBoolean("confirmed", true),
        )
    }

    private fun parseToolPayload(obj: JSONObject?): ToolPayload {
        if (obj == null) return ToolPayload.Text("")
        obj.optJSONObject("Command")?.let { cmd ->
            return ToolPayload.Command(
                command = cmd.optString("command"),
                output = cmd.optString("output"),
                exitCode = cmd.optNullableInt("exit_code"),
                cwd = cmd.optNullableString("cwd"),
            )
        }
        obj.optJSONObject("Diff")?.let { diff ->
            val filesArr = diff.optJSONArray("files")
            val files = if (filesArr != null) {
                List(filesArr.length()) { parseDiffFile(filesArr.getJSONObject(it)) }
            } else {
                emptyList()
            }
            return ToolPayload.Diff(files)
        }
        obj.optJSONObject("ReadResult")?.let { read ->
            return ToolPayload.ReadResult(
                path = read.optString("path"),
                lineRange = read.optNullableString("line_range"),
                preview = read.optString("preview"),
            )
        }
        obj.optJSONObject("Text")?.let { text ->
            return ToolPayload.Text(text.optString("detail"))
        }
        return ToolPayload.Text(obj.toString())
    }

    private fun parseQuestionOptions(arr: JSONArray?): List<QuestionOption> {
        if (arr == null) return emptyList()
        return List(arr.length()) { idx ->
            val o = arr.getJSONObject(idx)
            QuestionOption(
                id = o.optString("id"),
                label = o.optString("label").ifBlank { o.optString("id") },
                description = o.optNullableString("description"),
            )
        }
    }

    private fun parseResolutionLabel(raw: Any?): String? {
        if (raw == null || raw === JSONObject.NULL) return null
        if (raw is String) {
            return when (raw) {
                "Cancelled" -> "已取消"
                else -> raw
            }
        }
        if (raw is JSONObject) {
            raw.optJSONObject("Approved")?.let { approved ->
                val note = approved.optNullableString("note")
                return if (note != null && note.startsWith("__workbench_approve_for_session__")) {
                    "已批准（本会话生效）"
                } else if (!note.isNullOrBlank()) {
                    "已批准：$note"
                } else {
                    "已批准"
                }
            }
            raw.optJSONObject("Rejected")?.let { rejected ->
                val note = rejected.optNullableString("note")
                return if (!note.isNullOrBlank()) "已拒绝：$note" else "已拒绝"
            }
            raw.optJSONObject("Submitted")?.let { sub ->
                val opts = sub.optJSONArray("selected_options").toStringList()
                val free = sub.optNullableString("free_text")
                val parts = buildList {
                    if (opts.isNotEmpty()) add(opts.joinToString("、"))
                    if (!free.isNullOrBlank()) add(free)
                }
                return if (parts.isEmpty()) "已提交" else "已提交：${parts.joinToString("；")}"
            }
            raw.optJSONObject("SubmittedMulti")?.let { return "已提交回答" }
            raw.optJSONObject("Settled")?.let { settled ->
                return settled.optString("reason").ifBlank { "已自动结清" }
            }
        }
        return "已处理"
    }

    private fun parseInteractionCard(obj: JSONObject): InteractionCard {
        val payloadObj = obj.optJSONObject("payload")
        val payload: InteractionPayload = when {
            payloadObj?.optJSONObject("Approval") != null -> {
                val a = payloadObj.getJSONObject("Approval")
                val diffArr = a.optJSONArray("diff_files")
                val diffFiles = if (diffArr != null) {
                    List(diffArr.length()) { parseDiffFile(diffArr.getJSONObject(it)) }
                } else {
                    emptyList()
                }
                InteractionPayload.Approval(
                    ApprovalDetail(
                        target = a.optString("target", "Command"),
                        command = a.optNullableString("command"),
                        cwd = a.optNullableString("cwd"),
                        diffFiles = diffFiles,
                        reason = a.optNullableString("reason"),
                    )
                )
            }
            payloadObj?.optJSONObject("Question") != null -> {
                val q = payloadObj.getJSONObject("Question")
                val promptsArr = q.optJSONArray("prompts")
                val prompts = if (promptsArr != null) {
                    List(promptsArr.length()) { idx ->
                        val p = promptsArr.getJSONObject(idx)
                        QuestionPromptItem(
                            id = p.optString("id"),
                            header = p.optString("header"),
                            question = p.optString("question"),
                            isMultiSelect = p.optBoolean("is_multi_select", false),
                            options = parseQuestionOptions(p.optJSONArray("options")),
                            allowFreeText = p.optBoolean("allow_free_text", true),
                            multiline = p.optBoolean("multiline", false),
                            freeTextPlaceholder = p.optNullableString("free_text_placeholder"),
                        )
                    }
                } else {
                    emptyList()
                }
                InteractionPayload.Question(
                    QuestionDetail(
                        prompt = q.optString("prompt"),
                        multiSelect = q.optBoolean("multi_select", false),
                        options = parseQuestionOptions(q.optJSONArray("options")),
                        allowFreeText = q.optBoolean("allow_free_text", true),
                        multiline = q.optBoolean("multiline", false),
                        freeTextPlaceholder = q.optNullableString("free_text_placeholder"),
                        prompts = prompts,
                    )
                )
            }
            else -> InteractionPayload.Approval(
                ApprovalDetail("Confirm", null, null, emptyList(), obj.optString("summary"))
            )
        }
        return InteractionCard(
            id = obj.optString("id"),
            relatedToolId = obj.optNullableString("related_tool_id"),
            title = obj.optString("title").ifBlank { "待处理请求" },
            summary = obj.optString("summary"),
            payload = payload,
            resolutionLabel = parseResolutionLabel(obj.opt("resolution")),
        )
    }

    fun parseSequencedTranscriptItem(obj: JSONObject): SequencedTranscriptItem {
        val seq = obj.optLong("item_seq", 0L)
        val rawItem = obj.optJSONObject("item") ?: JSONObject()
        val item: TranscriptItem = when {
            rawItem.optJSONObject("UserMessage") != null -> {
                val u = rawItem.getJSONObject("UserMessage")
                TranscriptItem.UserMessage(
                    id = u.optString("id").ifBlank { "user-$seq" },
                    content = u.optString("content"),
                    timestamp = u.optString("timestamp"),
                )
            }
            rawItem.optJSONObject("AssistantMessage") != null -> {
                val a = rawItem.getJSONObject("AssistantMessage")
                TranscriptItem.AssistantMessage(
                    id = a.optString("id").ifBlank { "assistant-$seq" },
                    content = a.optString("content"),
                    timestamp = a.optString("timestamp"),
                    isStreaming = a.optBoolean("is_streaming", false),
                )
            }
            rawItem.optJSONObject("ToolCall") != null -> {
                val t = rawItem.getJSONObject("ToolCall")
                TranscriptItem.ToolCall(
                    ToolCallRecord(
                        id = t.optString("id").ifBlank { "tool-$seq" },
                        category = t.optString("category", "exec"),
                        toolName = t.optString("tool_name"),
                        summary = t.optString("summary"),
                        status = t.optString("status", "Succeeded"),
                        lineCount = t.optNullableInt("line_count"),
                        durationMs = t.optNullableLong("duration_ms"),
                        payload = parseToolPayload(t.optJSONObject("payload")),
                        expanded = t.optBoolean("expanded", false),
                    )
                )
            }
            rawItem.optJSONObject("Interaction") != null -> {
                val i = rawItem.getJSONObject("Interaction")
                val card = parseInteractionCard(i.getJSONObject("card"))
                TranscriptItem.Interaction(
                    itemId = i.optString("item_id").ifBlank { card.id },
                    card = card,
                )
            }
            rawItem.optJSONObject("SystemNotice") != null -> {
                val s = rawItem.getJSONObject("SystemNotice")
                TranscriptItem.SystemNotice(
                    id = s.optString("id").ifBlank { "notice-$seq" },
                    content = s.optString("content"),
                    timestamp = s.optString("timestamp"),
                )
            }
            else -> TranscriptItem.SystemNotice(
                id = "unknown-$seq",
                content = rawItem.toString(),
                timestamp = "",
            )
        }
        return SequencedTranscriptItem(itemSeq = seq, item = item)
    }

    fun parseTranscriptPage(obj: JSONObject): TranscriptPage {
        val arr = obj.optJSONArray("items")
        val items = if (arr != null) {
            List(arr.length()) { parseSequencedTranscriptItem(arr.getJSONObject(it)) }
        } else {
            emptyList()
        }
        return TranscriptPage(
            threadId = obj.optString("thread_id"),
            items = items,
            earliestSeq = obj.optNullableLong("earliest_seq"),
            latestSeq = obj.optNullableLong("latest_seq"),
            totalItems = obj.optInt("total_items", items.size),
            hasMore = obj.optBoolean("has_more", false),
            hasNewer = obj.optBoolean("has_newer", false),
        )
    }

    fun parseSubscribeThread(obj: JSONObject): SubscribeThreadResult {
        val pendingArr = obj.optJSONArray("pending_interactions")
        val pending = if (pendingArr != null) {
            List(pendingArr.length()) { parsePendingInteractionRef(pendingArr.getJSONObject(it)) }
        } else {
            emptyList()
        }
        return SubscribeThreadResult(
            hostId = obj.optString("host_id"),
            subscriptionId = obj.optLong("subscription_id", 0L),
            thread = parseThreadSummary(obj.getJSONObject("thread")),
            snapshot = parseTranscriptPage(obj.getJSONObject("snapshot")),
            pendingInteractions = pending,
            connectionEpoch = obj.optLong("connection_epoch", 0L),
        )
    }

    fun parseCreateThread(obj: JSONObject): RemoteCreateThreadResult = RemoteCreateThreadResult(
        hostId = obj.optString("host_id"),
        threadId = obj.optString("thread_id"),
        sharedWorkspaceId = obj.optString("shared_workspace_id"),
        harness = obj.optString("harness", "Codex"),
        modelId = obj.optNullableString("model_id"),
        thinkingLevel = obj.optNullableString("thinking_level"),
        userItemSeq = obj.optLong("user_item_seq", 0L),
    )

    fun parseUpdateThreadConfig(obj: JSONObject): RemoteUpdateThreadConfigResult =
        RemoteUpdateThreadConfigResult(
            hostId = obj.optString("host_id"),
            threadId = obj.optString("thread_id"),
            modelId = obj.optNullableString("model_id"),
            thinkingLevel = obj.optNullableString("thinking_level"),
        )

    fun parseResolveInteraction(obj: JSONObject): RemoteResolveInteractionResult {
        val pendingArr = obj.optJSONArray("pending_interactions")
        val pending = if (pendingArr != null) {
            List(pendingArr.length()) { parsePendingInteractionRef(pendingArr.getJSONObject(it)) }
        } else {
            emptyList()
        }
        return RemoteResolveInteractionResult(
            hostId = obj.optString("host_id"),
            threadId = obj.optString("thread_id"),
            interactionId = obj.optString("interaction_id"),
            resolved = obj.optBoolean("resolved", false),
            alreadyResolved = obj.optBoolean("already_resolved", false),
            resolutionLabel = parseResolutionLabel(obj.opt("resolution")),
            state = parseThreadRunState(obj.opt("state")),
            pendingInteractions = pending,
        )
    }

    fun parseListDir(obj: JSONObject): RemoteListDirResult {
        val arr = obj.optJSONArray("entries")
        val entries = if (arr != null) {
            List(arr.length()) { idx ->
                val e = arr.getJSONObject(idx)
                RemoteDirEntry(
                    name = e.optString("name"),
                    relativePath = e.optString("relative_path"),
                    isDir = e.optBoolean("is_dir", false),
                    sizeBytes = e.optNullableLong("size_bytes"),
                )
            }
        } else {
            emptyList()
        }
        return RemoteListDirResult(
            hostId = obj.optString("host_id"),
            sharedWorkspaceId = obj.optString("shared_workspace_id"),
            relativePath = obj.optString("relative_path"),
            entries = entries,
            truncated = obj.optBoolean("truncated", false),
        )
    }

    fun parseReadFile(obj: JSONObject): RemoteReadFileResult = RemoteReadFileResult(
        hostId = obj.optString("host_id"),
        sharedWorkspaceId = obj.optString("shared_workspace_id"),
        relativePath = obj.optString("relative_path"),
        content = obj.optString("content"),
        totalBytes = obj.optLong("total_bytes", 0L),
        truncated = obj.optBoolean("truncated", false),
        isBinary = obj.optBoolean("is_binary", false),
    )

    fun parseReadFileBytesChunk(obj: JSONObject): RemoteReadFileBytesChunk = RemoteReadFileBytesChunk(
        hostId = obj.optString("host_id"),
        sharedWorkspaceId = obj.optString("shared_workspace_id"),
        relativePath = obj.optString("relative_path"),
        revision = obj.optString("revision"),
        offset = obj.optLong("offset", 0L),
        bytesRead = obj.optInt("bytes_read", 0),
        totalBytes = obj.optLong("total_bytes", 0L),
        eof = obj.optBoolean("eof", false),
        mimeHint = obj.optString("mime_hint", "application/octet-stream"),
        contentSha256 = obj.optNullableString("content_sha256"),
        dataBase64 = obj.optString("data_base64"),
    )

    fun parseListChanges(obj: JSONObject): RemoteListChangesResult {
        val arr = obj.optJSONArray("changes")
        val changes = if (arr != null) {
            List(arr.length()) { idx ->
                val c = arr.getJSONObject(idx)
                RemoteChangeSummary(
                    relativePath = c.optString("relative_path"),
                    additions = c.optInt("additions", 0),
                    deletions = c.optInt("deletions", 0),
                    diffPreview = c.optNullableString("diff_preview"),
                )
            }
        } else {
            emptyList()
        }
        return RemoteListChangesResult(
            hostId = obj.optString("host_id"),
            sharedWorkspaceId = obj.optString("shared_workspace_id"),
            threadId = obj.optString("thread_id"),
            changes = changes,
        )
    }

    fun parsePollEvents(obj: JSONObject): List<MobileBridgeEvent> {
        val arr = obj.optJSONArray("events") ?: return emptyList()
        val list = mutableListOf<MobileBridgeEvent>()
        for (i in 0 until arr.length()) {
            val ev = arr.optJSONObject(i) ?: continue
            when (ev.optString("type")) {
                "host_state_changed" -> list += MobileBridgeEvent.HostStateChanged(
                    hostId = ev.optString("host_id"),
                    connected = ev.optBoolean("connected", false),
                    detail = ev.optString("detail"),
                    connectionEpoch = ev.optLong("connection_epoch", 0L),
                )
                "thread_stream_event" -> list += MobileBridgeEvent.ThreadStreamEvent(
                    hostId = ev.optString("host_id"),
                    subscriptionId = ev.optLong("subscription_id", 0L),
                    threadId = ev.optString("thread_id"),
                    eventJson = ev.optJSONObject("event_json") ?: JSONObject(),
                    connectionEpoch = ev.optLong("connection_epoch", 0L),
                )
                "thread_index_invalidated" -> list += MobileBridgeEvent.ThreadIndexInvalidated(
                    hostId = ev.optString("host_id"),
                    subscriptionId = ev.optLong("subscription_id", 0L),
                    connectionEpoch = ev.optLong("connection_epoch", 0L),
                )
                "thread_index_closed" -> list += MobileBridgeEvent.ThreadIndexClosed(
                    hostId = ev.optString("host_id"),
                    subscriptionId = ev.optLong("subscription_id", 0L),
                    reason = ev.optString("reason", "closed"),
                    connectionEpoch = ev.optLong("connection_epoch", 0L),
                )
                "notification" -> {
                    val kind = when (ev.optString("kind")) {
                        "approval_required" -> NotificationKind.APPROVAL_REQUIRED
                        "question_required" -> NotificationKind.QUESTION_REQUIRED
                        else -> NotificationKind.TASK_COMPLETED
                    }
                    list += MobileBridgeEvent.Notification(
                        MobileNotificationPayload(
                            notificationId = ev.optString("notification_id"),
                            hostId = ev.optString("host_id"),
                            hostName = ev.optString("host_name").ifBlank { ev.optString("host_id") },
                            threadId = ev.optString("thread_id"),
                            threadTitle = ev.optString("thread_title").ifBlank { "远端会话" },
                            kind = kind,
                            summary = ev.optString("summary"),
                            createdAtMs = ev.optLong("created_at_ms", System.currentTimeMillis()),
                            isFallback = ev.optBoolean("is_fallback", false),
                            interactionId = ev.optNullableString("interaction_id"),
                        )
                    )
                }
            }
        }
        return list
    }

    fun parseResolutionLabelFromEvent(raw: Any?): String? = parseResolutionLabel(raw)
}

internal fun JSONArray?.toStringList(): List<String> {
    if (this == null) return emptyList()
    return List(length()) { optString(it) }
}

internal fun JSONObject.optNullableString(key: String): String? {
    if (!has(key) || isNull(key)) return null
    return optString(key).takeIf { it.isNotEmpty() }
}

internal fun JSONObject.optNullableInt(key: String): Int? {
    if (!has(key) || isNull(key)) return null
    return optInt(key)
}

internal fun JSONObject.optNullableLong(key: String): Long? {
    if (!has(key) || isNull(key)) return null
    return optLong(key)
}
