package app.agentpane.mobile

import app.agentpane.delivery.DeliveryReview
import kotlin.time.TimeSource
import kotlin.uuid.Uuid
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.serialization.json.decodeFromJsonElement

internal fun SavedOperation.label(): String = when (state) {
    Outcome.PENDING -> "Request pending. Check request status for updates."
    Outcome.APPLIED -> "The Mac recorded the change. Refresh to see the latest state."
    Outcome.REFUSED -> "Request refused. Refresh and review the current details."
    Outcome.UNCERTAIN -> "Outcome unknown. Check request status or check the Mac before trying again."
}

internal class CompanionState(private val owner: MobileState, val binding: CompanionBinding) {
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
    val canWrite get() = online && !busy && owner.requests.size < 128 &&
        owner.requests.none { it.host == binding.host && it.grant == binding.grant && it.unresolved }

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
        accept(Projection(result.project, result.target, result.feature, result.projectVersion, result.version, value, binding))
    }

    fun load(body: CompanionBody, accept: (Projection<kotlinx.serialization.json.JsonObject>) -> Unit): Boolean {
        if (!allows(body.feature)) return false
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
        write(review, companionBody(review.feature, payload))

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
                read.stop()
                return@perform
            }
            val sent = TimeSource.Monotonic.markNow()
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
        valid: () -> Boolean = { true },
        expired: () -> Boolean = { false },
    ): Boolean {
        if (!canWrite || review.submitted || review.binding != binding || !allows(body.feature) || review.feature != body.feature ||
            review.project != route.project || review.target != route.target) return false
        val key = CompanionKey(Uuid.random().toString(), route.project, route.target, body.feature)
        val item = SavedOperation(binding.host, binding.grant, key)
        val input = CompanionInput(Mode.WRITE, body = body, key = key,
            projectVersion = review.projectVersion, version = review.version)
        return owner.perform(binding) { client, received ->
            if (!valid() || expired()) return@perform
            client.checkWrite(input)
            fun inScope() = online && valid()
            val receipt = owner.dispatchCompanion(item, ::inScope, expired) {
                review.submitted = true
                client.send(input, ::inScope)
            }
            if (current && receipt != null) {
                if (receipt.state == Outcome.APPLIED || receipt.state == Outcome.PENDING) received()
                owner.recordCompanion(item, receipt)
            }
        }
    }

    fun record(kind: RecordKind, includeEarlierBaseline: Boolean = false): String? {
        if (kind == RecordKind.IDEA && current) return owner.localIdea(route.project)
        if (!allows(kind.feature)) return null
        return owner.stored.records.singleOrNull {
            it.kind == kind && it.instance == binding.host.instance && it.project == route.project &&
                (it.grant == binding.grant || (kind == RecordKind.BASELINE && includeEarlierBaseline))
        }?.value
    }

    fun store(kind: RecordKind, value: String?, saved: () -> Unit = {}): Boolean =
        owner.updateRecord(binding, kind, value, saved)
}
