package app.agentpane.mobile

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import app.agentpane.delivery.DeliveryReview
import kotlin.uuid.Uuid
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.decodeFromJsonElement

internal fun List<SavedOperation>.terminalOperation(key: CompanionKey) =
    singleOrNull { it.key == key }?.takeUnless { it.unresolved }

internal fun SavedOperation.label(): String = when (state) {
    Outcome.PENDING -> "Request pending. Check request status for updates."
    Outcome.APPLIED -> "The Mac recorded the change. Refresh to see the latest state."
    Outcome.REFUSED -> if (key.feature in Destination.DELIVERY.features)
        "The Mac refused this delivery request. Finish on the Mac."
        else "Request refused. Refresh and review the current details."
    Outcome.UNCERTAIN -> if (chatAcknowledged) "Earlier delivery is still uncertain. You acknowledged it when starting a new conversation."
        else "Outcome unknown. Check request status or check the Mac before trying again."
}

// Keep the Check notice outside the lifetime of the feed it invalidates.
internal class InboxFacts {
    class Change(val task: TaskId, val result: InboxCheck, val message: String)

    private var feed: InboxFeed<InboxFact>? = null
    var change by mutableStateOf<Change?>(null)
        private set
    var opening by mutableStateOf<TaskId?>(null)
        private set

    fun page(page: InboxPage<*>) {
        val rows = page.rows.filterIsInstance<InboxFact>()
        require(rows.size == page.rows.size)
        feed = InboxPage(page.boundary, page.total, page.offset, page.gap, rows)
            .append(if (page.offset == 0) null else feed)
    }

    fun check(task: TaskId, result: InboxCheck): Boolean {
        val previous = change
        val expected = if (previous != null) {
            if (task != previous.task || !previous.result.visible) return false
            previous.result.episode
        } else {
            val fact = feed?.rows?.singleOrNull { it.task == task } ?: return true
            fact.episode
        }
        val message = result.message(expected)
        if (message != null) {
            feed = null
            change = Change(task, result, message)
        } else if (previous != null) {
            opening = task
        } else return true
        return false
    }

    fun dismiss() {
        opening = null
        change = null
    }

    fun canSave(raw: String): Boolean {
        val current = feed ?: return false
        if (!current.complete || current.gap) return false
        val marker = inboxRecord<InboxBaseline>(raw) ?: return false
        return raw == requestJson.encodeToString(InboxBaseline.capture(current.rows, marker.checked))
    }
}

internal class CompanionState(private val owner: MobileState, val binding: CompanionBinding) {
    private var chatAvailability: ConversationAvailability? = null
    private var chatRecovery: String? = null
    private var displayedRecovery by mutableStateOf<CompanionKey?>(null)
    val chatRecoveryNotice get() = displayedRecovery?.takeIf { current }?.let(owner::chatRecoveryNotice)
    val inboxFacts = InboxFacts()
    val route get() = binding.route
    var idea: String
        get() = owner.idea(binding)
        set(value) = owner.editIdea(binding, value)
    val current get() = owner.binding == binding
    val busy get() = owner.busy
    val alerts get() = owner.alerts.takeIf { current && allows(CompanionFeature.HISTORY) }
    val operations get() = owner.requests.filter {
        current && it.host == binding.host && it.grant == binding.grant && it.key.project == route.project &&
            it.key.target == route.target && allows(it.key.feature)
    }
    val online get() = current && owner.online
    val hasWriteCapacity get() = owner.requests.size < 128 &&
        owner.requests.none { it.host == binding.host && it.grant == binding.grant && it.unresolved }
    val canWrite get() = online && !busy && hasWriteCapacity

    private fun recoverable(operation: String) =
        chatAvailability == ConversationAvailability.RECOVERABLE && chatRecovery == operation

    fun canSendChat(acknowledged: String?): Boolean {
        if (acknowledged == null) return canWrite
        if (!online || busy || !owner.storageCurrent || owner.requests.size >= 128 || !allows(CompanionFeature.CHAT) ||
            route.destination != Destination.CONVERSATION || route.target != CompanionTarget.Project) return false
        if (chatAvailability != null && !recoverable(acknowledged)) return false
        val old = owner.requests.singleOrNull { it.host == binding.host && it.grant == binding.grant && it.unresolved }
        return old != null && old.state == Outcome.UNCERTAIN && old.key.operation == acknowledged &&
            old.key.feature == CompanionFeature.CHAT && old.key.project == route.project &&
            old.key.target == route.target && !owner.checkFailed(old.key)
    }

    fun checkConversation(operation: String, checked: () -> Unit) {
        if (!allows(CompanionFeature.CHAT) || route.destination != Destination.CONVERSATION || !recoverable(operation)) return
        val key = CompanionKey(operation, route.project, route.target, CompanionFeature.CHAT)
        owner.perform(binding) { client, received ->
            val status = client.status(key)
            currentCoroutineContext().ensureActive()
            if (!online || !owner.storageCurrent || !recoverable(operation)) return@perform
            if (status == null) {
                owner.noteUnconfirmed(key)
                return@perform
            }
            val saved = operations.singleOrNull { it.key == key } ?: run {
                val restored = SavedOperation(binding.host, binding.grant, key, status.state,
                    status.entity, status.chatAcknowledged == true)
                if (!restored.unresolved || restored.state != Outcome.UNCERTAIN || owner.requests.size >= 128) {
                    owner.noteConfirmed(restored)
                    return@perform
                }
                owner.save(owner.stored.copy(requests = owner.requests + restored))
                restored
            }
            val result = owner.recordCompanion(saved, status) ?: return@perform
            if (online && owner.storageCurrent && recoverable(operation) && result.unresolved &&
                result.state == Outcome.UNCERTAIN && result in operations) {
                received()
                checked()
            }
        }
    }

    fun sendChat(
        review: Projection<ConversationData>,
        send: ConversationRequest.Send,
        valid: () -> Boolean,
    ): Boolean = admit(review, companionBody<ConversationRequest>(CompanionFeature.CHAT, send),
        valid, acknowledged = send.acknowledge) != null

    fun allows(feature: CompanionFeature) = current && feature in binding.features
    fun back() { if (current) owner.closeCompanion() }
    fun open(next: CompanionRoute) {
        if (current && next.project == route.project) owner.open(next)
    }
    fun task(task: TaskId) { if (current) owner.show(Screen.TEAM, TaskInput(route.project, task)) }
    fun acknowledge(item: SavedOperation) { if (item in operations) owner.acknowledge(item) }

    inline fun <reified I, reified O : Any> read(
        feature: CompanionFeature,
        payload: I,
        crossinline accept: (Projection<O>) -> Unit,
    ): Boolean = load(companionBody(feature, payload)) { result ->
        val value = replyJson.decodeFromJsonElement<O>(result.value)
        if (payload is InboxQuery.Check && value is InboxCheck && !inboxFacts.check(payload.task, value)) {
            return@load
        }
        if (feature == CompanionFeature.CHAT && value is ConversationData) {
            if (!owner.storageCurrent) return@load
            chatAvailability = value.availability
            chatRecovery = value.recovery
            displayedRecovery = value.recovery?.takeIf { recoverable(it) && value.profile?.supported == true }
                ?.let { CompanionKey(it, result.project, result.target, feature) }
        }
        accept(Projection(result.project, result.target, result.feature, result.projectVersion, result.version, value, binding))
        if (payload is InboxQuery.Tasks && value is InboxPage<*>) inboxFacts.page(value)
    }

    fun load(body: CompanionBody, accept: (Projection<kotlinx.serialization.json.JsonObject>) -> Unit): Boolean {
        if (!allows(body.feature)) return false
        if (body.feature == CompanionFeature.CHAT) displayedRecovery = null
        return owner.perform(binding) { client, received ->
            val result = client.read(route.project, route.target, body)
            currentCoroutineContext().ensureActive()
            if (online) {
                accept(result)
                received()
            }
        }
    }

    inline fun <reified I> submit(review: Projection<*>, payload: I): Boolean =
        submitKey(review, payload) != null

    inline fun <reified I> submitKey(review: Projection<*>, payload: I): CompanionKey? =
        admit(review, companionBody(review.feature, payload))

    val deliveryTask get() = owner.snapshot?.detail?.summary?.takeIf {
        it.project == route.project && it.task == (route.target as? CompanionTarget.Task)?.task
    }

    fun matchesDelivery(review: Projection<DeliveryReview>) = online && review.binding == binding &&
        deliveryTask?.attempt?.value == review.value.attempt && allows(CompanionFeature.REVIEW) && allows(review.feature)

    fun readDelivery(read: DeliveryRead, active: () -> Boolean): Boolean {
        if (!allows(read.feature) || !allows(CompanionFeature.REVIEW)) return false
        return owner.perform(binding) { client, received ->
            if (!read.pending) return@perform
            if (!active() || read.expired) {
                read.stop(if (read.expired) DeliveryHold.REVIEW_ON_MAC else DeliveryHold.STALE)
                return@perform
            }
            val sent = read.markSent()
            val result = client.read(route.project, route.target, companionBody(read.feature, read.request()))
            currentCoroutineContext().ensureActive()
            if (online && active()) {
                read.accept(result, binding, sent)
                received()
            } else read.stop()
        }
    }

    fun write(
        review: Projection<*>,
        body: CompanionBody,
        valid: () -> Boolean,
        expired: () -> Boolean,
    ): Boolean = admit(review, body, valid, expired) != null

    fun admit(
        review: Projection<*>,
        body: CompanionBody,
        valid: () -> Boolean = { true },
        expired: () -> Boolean = { false },
        acknowledged: String? = null,
    ): CompanionKey? {
        if (acknowledged != null && (body.feature != CompanionFeature.CHAT || !recoverable(acknowledged))) return null
        if (!canSendChat(acknowledged) ||
            review.submitted || review.binding != binding || !allows(body.feature) || review.feature != body.feature ||
            review.project != route.project || review.target != route.target) return null
        val key = CompanionKey(Uuid.random().toString(), route.project, route.target, body.feature)
        val item = SavedOperation(binding.host, binding.grant, key)
        val input = CompanionInput(Mode.WRITE, body = body, key = key,
            projectVersion = review.projectVersion, version = review.version)
        val admitted = owner.perform(binding) { client, received ->
            if (!valid()) return@perform
            if (expired()) {
                owner.noteUnsent(item)
                return@perform
            }
            client.checkWrite(input)
            fun inScope() = online && valid()
            val receipt = try {
                owner.dispatchCompanion(item, ::inScope, expired, acknowledged) {
                    review.submitted = true
                    client.send(input, ::inScope)
                }
            } finally {
                // Cancellation can follow durable reservation but precede transport.
                if (item in owner.requests) review.submitted = true
            }
            if (current) {
                if (receipt?.state == Outcome.APPLIED || receipt?.state == Outcome.PENDING) received()
                owner.recordCompanion(item, receipt)
            }
        }
        return key.takeIf { admitted }
    }

    fun record(kind: RecordKind, includeEarlierBaseline: Boolean = false): String? {
        if (kind == RecordKind.IDEA && current) return owner.localIdea(route.project)
        if (!allows(kind.feature)) return null
        return owner.stored.records.singleOrNull {
            it.kind == kind && it.instance == binding.host.instance && it.project == route.project &&
                (it.grant == binding.grant || (kind == RecordKind.BASELINE && includeEarlierBaseline))
        }?.value
    }

    fun store(kind: RecordKind, value: String?, saved: () -> Unit = {}): Boolean {
        if (kind == RecordKind.BASELINE && value != null && !inboxFacts.canSave(value)) return false
        return owner.updateRecord(binding, kind, value, saved)
    }
}
