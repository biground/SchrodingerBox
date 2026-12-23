package com.schrodingerbox.mobile.data

import android.content.Context
import android.os.Build
import com.schrodingerbox.mobile.bridge.NativePeerBridge
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.concurrent.atomic.AtomicReference
import kotlin.coroutines.coroutineContext

/**
 * Thread-safe coroutine wrapper around [NativePeerBridge].
 *
 * Every JNI invocation runs strictly on [Dispatchers.IO] to satisfy the Rust bridge's
 * non-main-thread blocking contract.
 */
object PeerClient {
    private val initMutex = Mutex()
    private val cleanupScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    @Volatile
    private var initializedIdentity: MobileIdentityInfo? = null

    suspend fun ensureInitialized(context: Context): MobileIdentityInfo {
        initializedIdentity?.let { return it }
        return initMutex.withLock {
            initializedIdentity?.let { return it }
            val peerDir = File(context.applicationContext.filesDir, "peer").apply { mkdirs() }
            val identity = init(peerDir.absolutePath)
            initializedIdentity = identity
            identity
        }
    }

    private fun invokeBlocking(command: JSONObject): JSONObject {
        val rawResponse = NativePeerBridge.nativeInvoke(command.toString())
            ?: throw PeerBridgeException("jni_null", "NativePeerBridge.nativeInvoke returned null")
        val envelope = runCatching { JSONObject(rawResponse) }.getOrElse {
            throw PeerBridgeException("invalid_json", "Bridge returned malformed JSON: ${it.message}")
        }
        if (!envelope.optBoolean("ok", false)) {
            throw PeerBridgeException(
                code = envelope.optString("error_code", "unknown_error"),
                message = envelope.optString("error_message", "Unknown native bridge error"),
            )
        }
        return envelope.optJSONObject("data") ?: JSONObject()
    }

    private suspend fun invoke(command: JSONObject): JSONObject = withContext(Dispatchers.IO) {
        invokeBlocking(command)
    }

    fun unsubscribeThreadFireAndForget(
        hostId: String,
        subscriptionId: Long,
        connectionEpoch: Long? = null,
    ) {
        if (subscriptionId <= 0L) return
        cleanupScope.launch {
            runCatching {
                val cmd = JSONObject()
                    .put("cmd", "unsubscribe_thread")
                    .put("host_id", hostId)
                    .put("subscription_id", subscriptionId)
                if (connectionEpoch != null && connectionEpoch > 0L) {
                    cmd.put("connection_epoch", connectionEpoch)
                }
                invokeBlocking(cmd)
            }
        }
    }

    fun unsubscribeThreadIndexFireAndForget(
        hostId: String,
        subscriptionId: Long,
        connectionEpoch: Long? = null,
    ) {
        if (subscriptionId <= 0L) return
        cleanupScope.launch {
            runCatching {
                val cmd = JSONObject()
                    .put("cmd", "unsubscribe_thread_index")
                    .put("host_id", hostId)
                    .put("subscription_id", subscriptionId)
                if (connectionEpoch != null && connectionEpoch > 0L) {
                    cmd.put("connection_epoch", connectionEpoch)
                }
                invokeBlocking(cmd)
            }
        }
    }

    suspend fun init(dataDir: String): MobileIdentityInfo {
        val data = invoke(JSONObject().put("cmd", "init").put("data_dir", dataDir))
        return ModelParsers.parseIdentity(data)
    }

    suspend fun previewInvite(code: String): InvitePreview {
        val data = invoke(JSONObject().put("cmd", "preview_invite").put("code", code.trim()))
        return ModelParsers.parseInvitePreview(data)
    }

    suspend fun enrollInvite(
        code: String,
        deviceName: String = "${Build.MANUFACTURER} ${Build.MODEL}".trim().ifBlank { "Android" },
    ): PairedHostRecord {
        val data = invoke(
            JSONObject()
                .put("cmd", "enroll_invite")
                .put("code", code.trim())
                .put("device_name", deviceName)
        )
        return PairedHostRecord.fromJson(data)
    }

    suspend fun connectHost(host: PairedHostRecord): HostConnectionStatus {
        val data = invoke(
            JSONObject()
                .put("cmd", "connect_host")
                .put("host", host.toJson())
        )
        return ModelParsers.parseHostStatus(data)
    }

    suspend fun disconnectHost(hostId: String): HostConnectionStatus {
        val data = invoke(
            JSONObject()
                .put("cmd", "disconnect_host")
                .put("host_id", hostId)
        )
        return ModelParsers.parseHostStatus(data)
    }

    suspend fun hostConnectionStatus(hostId: String): HostConnectionStatus {
        val data = invoke(
            JSONObject()
                .put("cmd", "host_connection_status")
                .put("host_id", hostId)
        )
        return ModelParsers.parseHostStatus(data)
    }

    suspend fun listSharedWorkspaces(hostId: String): List<RemoteSharedWorkspaceInfo> {
        val data = invoke(
            JSONObject()
                .put("cmd", "list_shared_workspaces")
                .put("host_id", hostId)
        )
        return ModelParsers.parseWorkspaces(data)
    }

    suspend fun getCapabilities(
        hostId: String,
        sharedWorkspaceId: String? = null,
    ): RemoteCapabilities {
        val cmd = JSONObject()
            .put("cmd", "get_capabilities")
            .put("host_id", hostId)
        if (!sharedWorkspaceId.isNullOrBlank()) {
            cmd.put("shared_workspace_id", sharedWorkspaceId)
        }
        return ModelParsers.parseCapabilities(invoke(cmd))
    }

    suspend fun listThreads(
        hostId: String,
        sharedWorkspaceId: String? = null,
        search: String? = null,
        cursor: String? = null,
        limit: Int? = 50,
        topLevelOnly: Boolean? = null,
    ): ListThreadsResult {
        val cmd = JSONObject()
            .put("cmd", "list_threads")
            .put("host_id", hostId)
        if (!sharedWorkspaceId.isNullOrBlank()) cmd.put("shared_workspace_id", sharedWorkspaceId)
        if (!search.isNullOrBlank()) cmd.put("search", search)
        if (!cursor.isNullOrBlank()) cmd.put("cursor", cursor)
        if (limit != null) cmd.put("limit", limit)
        if (topLevelOnly != null) cmd.put("top_level_only", topLevelOnly)
        return ModelParsers.parseListThreads(invoke(cmd))
    }

    suspend fun listThreadIndex(
        hostId: String,
        view: ThreadIndexView,
        sharedWorkspaceId: String? = null,
        parentThreadId: String? = null,
        search: String? = null,
        originGroup: ThreadOriginGroup? = null,
        status: ThreadStatusFilter? = null,
        harness: String? = null,
        cursor: String? = null,
        limit: Int? = 50,
        pendingCursor: String? = null,
    ): ListThreadIndexResult {
        val cmd = JSONObject()
            .put("cmd", "list_thread_index")
            .put("host_id", hostId)
            .put("view", view.wire)
        if (!sharedWorkspaceId.isNullOrBlank()) cmd.put("shared_workspace_id", sharedWorkspaceId)
        if (!parentThreadId.isNullOrBlank()) cmd.put("parent_thread_id", parentThreadId)
        if (!search.isNullOrBlank()) cmd.put("search", search)
        if (originGroup != null) cmd.put("origin_group", originGroup.wire)
        if (status != null) cmd.put("status", status.wire)
        if (!harness.isNullOrBlank()) cmd.put("harness", harness)
        if (!cursor.isNullOrBlank()) cmd.put("cursor", cursor)
        if (limit != null) cmd.put("limit", limit)
        if (!pendingCursor.isNullOrBlank()) cmd.put("pending_cursor", pendingCursor)
        return ModelParsers.parseListThreadIndex(invoke(cmd))
    }

    suspend fun getThreadPath(
        hostId: String,
        threadId: String,
        sharedWorkspaceId: String? = null,
    ): GetThreadPathResult {
        val cmd = JSONObject()
            .put("cmd", "get_thread_path")
            .put("host_id", hostId)
            .put("thread_id", threadId)
        if (!sharedWorkspaceId.isNullOrBlank()) cmd.put("shared_workspace_id", sharedWorkspaceId)
        return ModelParsers.parseThreadPath(invoke(cmd))
    }

    /**
     * Cancellable atomic-handoff index subscription (`P1-R3-03`):
     * Publishes the created subscription into [createdRef] on the IO thread BEFORE returning
     * across `withContext` so coroutine cancellation during or right after blocking JNI NEVER
     * leaks a registered index subscription.
     */
    suspend fun subscribeThreadIndex(
        hostId: String,
        createdRef: AtomicReference<SubscribeThreadIndexResult?>? = null,
    ): SubscribeThreadIndexResult = withContext(Dispatchers.IO) {
        val cmd = JSONObject()
            .put("cmd", "subscribe_thread_index")
            .put("host_id", hostId)
        val result = ModelParsers.parseSubscribeThreadIndex(invokeBlocking(cmd))
        if (!coroutineContext.isActive) {
            if (result.subscriptionId > 0L) {
                unsubscribeThreadIndexFireAndForget(hostId, result.subscriptionId, result.connectionEpoch)
            }
            throw CancellationException("subscribe_thread_index cancelled during JNI handoff")
        }
        createdRef?.set(result)
        if (!coroutineContext.isActive) {
            val orphan = createdRef?.getAndSet(null) ?: result
            if (orphan.subscriptionId > 0L) {
                unsubscribeThreadIndexFireAndForget(hostId, orphan.subscriptionId, orphan.connectionEpoch)
            }
            throw CancellationException("subscribe_thread_index cancelled during JNI handoff")
        }
        result
    }

    suspend fun unsubscribeThreadIndex(
        hostId: String,
        subscriptionId: Long,
        connectionEpoch: Long? = null,
    ): Boolean {
        val cmd = JSONObject()
            .put("cmd", "unsubscribe_thread_index")
            .put("host_id", hostId)
            .put("subscription_id", subscriptionId)
        if (connectionEpoch != null && connectionEpoch > 0L) {
            cmd.put("connection_epoch", connectionEpoch)
        }
        val data = invoke(cmd)
        return data.optBoolean("unsubscribed", false)
    }

    /**
     * Cancellable atomic-handoff thread subscription (`P1-R3-03`):
     * Guarantees every subscription created on the blocking JNI thread is either claimed via
     * [createdRef] by the active caller OR immediately unsubscribed via
     * [unsubscribeThreadFireAndForget] if the coroutine was cancelled mid-call.
     */
    suspend fun subscribeThread(
        hostId: String,
        threadId: String,
        sharedWorkspaceId: String? = null,
        afterSeq: Long? = null,
        tailLimit: Int? = 60,
        createdRef: AtomicReference<SubscribeThreadResult?>? = null,
    ): SubscribeThreadResult = withContext(Dispatchers.IO) {
        val cmd = JSONObject()
            .put("cmd", "subscribe_thread")
            .put("host_id", hostId)
            .put("thread_id", threadId)
        if (!sharedWorkspaceId.isNullOrBlank()) cmd.put("shared_workspace_id", sharedWorkspaceId)
        if (afterSeq != null) cmd.put("after_seq", afterSeq)
        if (tailLimit != null) cmd.put("tail_limit", tailLimit)
        val result = ModelParsers.parseSubscribeThread(invokeBlocking(cmd))
        if (!coroutineContext.isActive) {
            if (result.subscriptionId > 0L) {
                unsubscribeThreadFireAndForget(hostId, result.subscriptionId, result.connectionEpoch)
            }
            throw CancellationException("subscribe_thread cancelled during JNI handoff")
        }
        createdRef?.set(result)
        if (!coroutineContext.isActive) {
            val orphan = createdRef?.getAndSet(null) ?: result
            if (orphan.subscriptionId > 0L) {
                unsubscribeThreadFireAndForget(hostId, orphan.subscriptionId, orphan.connectionEpoch)
            }
            throw CancellationException("subscribe_thread cancelled during JNI handoff")
        }
        result
    }

    suspend fun unsubscribeThread(
        hostId: String,
        subscriptionId: Long,
        connectionEpoch: Long? = null,
    ): Boolean {
        val cmd = JSONObject()
            .put("cmd", "unsubscribe_thread")
            .put("host_id", hostId)
            .put("subscription_id", subscriptionId)
        if (connectionEpoch != null && connectionEpoch > 0L) {
            cmd.put("connection_epoch", connectionEpoch)
        }
        val data = invoke(cmd)
        return data.optBoolean("unsubscribed", false)
    }

    suspend fun loadTranscriptSnapshot(
        hostId: String,
        threadId: String,
        sharedWorkspaceId: String? = null,
        beforeSeq: Long? = null,
        afterSeq: Long? = null,
        limit: Int? = 40,
        ackSubscriptionId: Long? = null,
        connectionEpoch: Long? = null,
    ): TranscriptPage {
        val cmd = JSONObject()
            .put("cmd", "load_transcript_snapshot")
            .put("host_id", hostId)
            .put("thread_id", threadId)
        if (!sharedWorkspaceId.isNullOrBlank()) cmd.put("shared_workspace_id", sharedWorkspaceId)
        if (beforeSeq != null) cmd.put("before_seq", beforeSeq)
        if (afterSeq != null) cmd.put("after_seq", afterSeq)
        if (limit != null) cmd.put("limit", limit)
        if (ackSubscriptionId != null && ackSubscriptionId > 0L) {
            cmd.put("ack_subscription_id", ackSubscriptionId)
        }
        if (connectionEpoch != null && connectionEpoch > 0L) {
            cmd.put("connection_epoch", connectionEpoch)
        }
        return ModelParsers.parseTranscriptPage(invoke(cmd))
    }

    suspend fun sendMessage(
        hostId: String,
        threadId: String,
        message: String,
        sharedWorkspaceId: String? = null,
    ): JSONObject {
        val cmd = JSONObject()
            .put("cmd", "send_message")
            .put("host_id", hostId)
            .put("thread_id", threadId)
            .put("message", message)
        if (!sharedWorkspaceId.isNullOrBlank()) cmd.put("shared_workspace_id", sharedWorkspaceId)
        return invoke(cmd)
    }

    suspend fun stopThread(
        hostId: String,
        threadId: String,
        sharedWorkspaceId: String? = null,
        reason: String? = "Stopped from Android",
    ): JSONObject {
        val cmd = JSONObject()
            .put("cmd", "stop_thread")
            .put("host_id", hostId)
            .put("thread_id", threadId)
        if (!sharedWorkspaceId.isNullOrBlank()) cmd.put("shared_workspace_id", sharedWorkspaceId)
        if (!reason.isNullOrBlank()) cmd.put("reason", reason)
        return invoke(cmd)
    }

    suspend fun createThread(
        hostId: String,
        sharedWorkspaceId: String,
        harness: String,
        firstPrompt: String,
        modelId: String? = null,
        thinkingLevel: String? = null,
        creationIntent: String? = null,
    ): RemoteCreateThreadResult {
        val cmd = JSONObject()
            .put("cmd", "create_thread")
            .put("host_id", hostId)
            .put("shared_workspace_id", sharedWorkspaceId)
            .put("harness", harness)
            .put("first_prompt", firstPrompt)
        if (!modelId.isNullOrBlank()) cmd.put("model_id", modelId)
        if (!thinkingLevel.isNullOrBlank()) cmd.put("thinking_level", thinkingLevel)
        if (!creationIntent.isNullOrBlank()) cmd.put("creation_intent", creationIntent)
        return ModelParsers.parseCreateThread(invoke(cmd))
    }

    suspend fun updateThreadConfig(
        hostId: String,
        threadId: String,
        sharedWorkspaceId: String? = null,
        modelId: String? = null,
        thinkingLevel: String? = null,
    ): RemoteUpdateThreadConfigResult {
        val cmd = JSONObject()
            .put("cmd", "update_thread_config")
            .put("host_id", hostId)
            .put("thread_id", threadId)
        if (!sharedWorkspaceId.isNullOrBlank()) cmd.put("shared_workspace_id", sharedWorkspaceId)
        if (!modelId.isNullOrBlank()) cmd.put("model_id", modelId)
        if (!thinkingLevel.isNullOrBlank()) cmd.put("thinking_level", thinkingLevel)
        return ModelParsers.parseUpdateThreadConfig(invoke(cmd))
    }

    suspend fun resolveApproval(
        hostId: String,
        threadId: String,
        interactionId: String,
        approved: Boolean,
        note: String? = null,
        sharedWorkspaceId: String? = null,
    ): RemoteResolveInteractionResult {
        val resolution = JSONObject()
            .put("kind", "approval")
            .put("approved", approved)
            .put("note", note ?: JSONObject.NULL)
        return resolveInteraction(hostId, threadId, interactionId, resolution, sharedWorkspaceId)
    }

    suspend fun resolveQuestion(
        hostId: String,
        threadId: String,
        interactionId: String,
        selectedOptions: List<String>,
        freeText: String? = null,
        cancel: Boolean = false,
        sharedWorkspaceId: String? = null,
    ): RemoteResolveInteractionResult {
        val resolution = JSONObject()
            .put("kind", "question")
            .put("selected_options", JSONArray(selectedOptions))
            .put("free_text", freeText?.takeIf { it.isNotBlank() } ?: JSONObject.NULL)
            .put("cancel", cancel)
        return resolveInteraction(hostId, threadId, interactionId, resolution, sharedWorkspaceId)
    }

    suspend fun resolveMultiQuestion(
        hostId: String,
        threadId: String,
        interactionId: String,
        answers: List<Triple<String, List<String>, String?>>,
        cancel: Boolean = false,
        sharedWorkspaceId: String? = null,
    ): RemoteResolveInteractionResult {
        val arr = JSONArray()
        answers.forEach { (promptId, opts, freeText) ->
            arr.put(
                JSONObject()
                    .put("prompt_id", promptId)
                    .put("selected_options", JSONArray(opts))
                    .put("free_text", freeText?.takeIf { it.isNotBlank() } ?: JSONObject.NULL)
            )
        }
        val resolution = JSONObject()
            .put("kind", "multi_question")
            .put("answers", arr)
            .put("cancel", cancel)
        return resolveInteraction(hostId, threadId, interactionId, resolution, sharedWorkspaceId)
    }

    suspend fun resolveInteraction(
        hostId: String,
        threadId: String,
        interactionId: String,
        resolutionJson: JSONObject,
        sharedWorkspaceId: String? = null,
    ): RemoteResolveInteractionResult {
        val cmd = JSONObject()
            .put("cmd", "resolve_interaction")
            .put("host_id", hostId)
            .put("thread_id", threadId)
            .put("interaction_id", interactionId)
            .put("resolution_json", resolutionJson)
        if (!sharedWorkspaceId.isNullOrBlank()) cmd.put("shared_workspace_id", sharedWorkspaceId)
        return ModelParsers.parseResolveInteraction(invoke(cmd))
    }

    suspend fun listDir(
        hostId: String,
        sharedWorkspaceId: String,
        relPath: String? = null,
        limit: Int? = 200,
    ): RemoteListDirResult {
        val cmd = JSONObject()
            .put("cmd", "list_dir")
            .put("host_id", hostId)
            .put("shared_workspace_id", sharedWorkspaceId)
        if (!relPath.isNullOrBlank()) cmd.put("rel_path", relPath)
        if (limit != null) cmd.put("limit", limit)
        return ModelParsers.parseListDir(invoke(cmd))
    }

    suspend fun readFile(
        hostId: String,
        sharedWorkspaceId: String,
        relPath: String,
        maxBytes: Int? = 128 * 1024,
    ): RemoteReadFileResult {
        val cmd = JSONObject()
            .put("cmd", "read_file")
            .put("host_id", hostId)
            .put("shared_workspace_id", sharedWorkspaceId)
            .put("rel_path", relPath)
        if (maxBytes != null) cmd.put("max_bytes", maxBytes)
        return ModelParsers.parseReadFile(invoke(cmd))
    }

    suspend fun readFileBytes(
        hostId: String,
        sharedWorkspaceId: String,
        relPath: String,
        offset: Long,
        length: Int? = 192 * 1024,
        expectedRevision: String? = null,
    ): RemoteReadFileBytesChunk {
        val cmd = JSONObject()
            .put("cmd", "read_file_bytes")
            .put("host_id", hostId)
            .put("shared_workspace_id", sharedWorkspaceId)
            .put("rel_path", relPath)
            .put("offset", offset)
        if (length != null) cmd.put("length", length)
        if (!expectedRevision.isNullOrBlank()) cmd.put("expected_revision", expectedRevision)
        return ModelParsers.parseReadFileBytesChunk(invoke(cmd))
    }

    suspend fun listChanges(
        hostId: String,
        threadId: String,
        sharedWorkspaceId: String? = null,
    ): RemoteListChangesResult {
        val cmd = JSONObject()
            .put("cmd", "list_changes")
            .put("host_id", hostId)
            .put("thread_id", threadId)
        if (!sharedWorkspaceId.isNullOrBlank()) cmd.put("shared_workspace_id", sharedWorkspaceId)
        return ModelParsers.parseListChanges(invoke(cmd))
    }

    suspend fun pollEvents(timeoutMs: Long = 5_000L): List<MobileBridgeEvent> {
        val data = invoke(
            JSONObject()
                .put("cmd", "poll_events")
                .put("timeout_ms", timeoutMs)
        )
        return ModelParsers.parsePollEvents(data)
    }
}
