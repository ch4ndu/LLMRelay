package app.agentpane.mobile

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import app.agentpane.delivery.DeliveryAction
import app.agentpane.delivery.DeliveryReview
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlin.time.TimeMark
import kotlin.time.TimeSource
import kotlin.uuid.Uuid
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.decodeFromJsonElement
import kotlinx.serialization.json.encodeToJsonElement

@Serializable
internal sealed interface DeliveryRequest {
    @Serializable @SerialName("review")
    class Review(val id: String) : DeliveryRequest

    @Serializable @SerialName("poll")
    class Poll(val id: String) : DeliveryRequest

    @Serializable @SerialName("approve")
    class Approve(val id: String, val action: DeliveryAction, val proof: String) : DeliveryRequest
}

@Serializable
internal enum class DeliveryHold {
    @SerialName("review_on_mac") REVIEW_ON_MAC,
    @SerialName("unavailable") UNAVAILABLE,
    @SerialName("pending_outcome") PENDING_OUTCOME,
    @SerialName("stale") STALE,
}

@Serializable
internal sealed interface DeliveryResult {
    val id: String

    @Serializable @SerialName("pending")
    class Pending(override val id: String) : DeliveryResult

    @Serializable @SerialName("held")
    class Held(override val id: String, val reason: DeliveryHold) : DeliveryResult

    @Serializable @SerialName("ready")
    class Ready(override val id: String, val validForMs: Long, val review: DeliveryReview) : DeliveryResult {
        init { require(validForMs in 1L..180_000L) }
    }
}

private val deliveryJson = Json { classDiscriminator = "phase" }

internal fun deliveryResult(value: JsonObject): DeliveryResult {
    val result = deliveryJson.decodeFromJsonElement<DeliveryResult>(value)
    // JSON tree decoders also accept quoted numbers. Require the exact wire types.
    require(deliveryJson.encodeToJsonElement(result) == value)
    return result
}

internal val DeliveryAction.feature get() =
    if (this == DeliveryAction.MERGE) CompanionFeature.MERGE else CompanionFeature.PUBLISH

internal const val PREPARATION_SECONDS = 90

internal class DeliveryRead(
    val feature: CompanionFeature,
    val task: Task,
    private val clock: TimeSource = TimeSource.Monotonic,
) {
    val id = Uuid.random().toString()
    private var started = clock.markNow()
    private var sentOnce = false
    private var deadline: TimeMark = started + PREPARATION_SECONDS.seconds
    val elapsedSeconds get() = started.elapsedNow().inWholeSeconds
    private var versions: Pair<Long, Long>? = null
    private var scope: CompanionBinding? = null
    var ready by mutableStateOf<Projection<DeliveryReview>?>(null)
        private set
    var hold by mutableStateOf<DeliveryHold?>(null)
        private set
    var sending by mutableStateOf(false)
        private set
    val pending get() = ready == null && hold == null && !sending
    val expired get() = deadline.hasPassedNow()

    fun nextWakeMs() = (-deadline.elapsedNow()).inWholeMilliseconds.coerceIn(1L, 1_000L)

    fun markSent(): TimeMark {
        val sent = clock.markNow()
        if (!sentOnce && versions == null) {
            sentOnce = true
            started = sent
            deadline = sent + PREPARATION_SECONDS.seconds
        }
        return sent
    }

    fun request(): DeliveryRequest = if (versions == null) DeliveryRequest.Review(id) else DeliveryRequest.Poll(id)

    fun stop(reason: DeliveryHold = DeliveryHold.STALE) {
        ready = null
        hold = reason
        sending = false
    }

    fun accept(result: Projection<JsonObject>, binding: CompanionBinding, sent: TimeMark) {
        if (!pending) return
        val pair = result.projectVersion to result.version
        if (expired) return stop(DeliveryHold.REVIEW_ON_MAC)
        if ((scope != null && scope != binding) ||
            result.project != binding.route.project || result.target != binding.route.target ||
            result.feature != feature || feature !in binding.features || CompanionFeature.REVIEW !in binding.features ||
            binding.route.destination != Destination.DELIVERY || result.target !is CompanionTarget.Task ||
            task.project != result.project || task.task != result.target.task ||
            (versions != null && versions != pair)) return stop()
        val value = try {
            deliveryResult(result.value)
        } catch (_: IllegalArgumentException) {
            return stop(DeliveryHold.REVIEW_ON_MAC)
        }
        if (value.id != id) return stop()
        if (expired) return stop(DeliveryHold.REVIEW_ON_MAC)
        scope = binding
        versions = pair
        when (value) {
            is DeliveryResult.Pending -> Unit
            is DeliveryResult.Held -> stop(value.reason)
            is DeliveryResult.Ready -> {
                if (value.review.action.feature != feature || task.attempt?.value != value.review.attempt) return stop()
                // Charge the whole round trip against the host's remaining lifetime.
                deadline = sent + value.validForMs.milliseconds
                if (expired) return stop()
                ready = Projection(result.project, result.target, feature, result.projectVersion, result.version,
                    value.review, binding)
            }
        }
    }

    fun approval(shown: Projection<DeliveryReview>): DeliveryRequest.Approve? {
        if (ready !== shown || sending || expired || shown.submitted) return null
        return DeliveryRequest.Approve(id, shown.value.action, shown.value.proof)
    }

    fun submit(state: CompanionState, shown: Projection<DeliveryReview>, current: () -> Boolean): Boolean {
        val approval = approval(shown) ?: return false
        fun valid() = current() && state.matchesDelivery(shown)
        if (!valid() || !state.canWrite) return false
        sending = true
        val started = state.write(shown, companionBody<DeliveryRequest>(feature, approval), ::valid, expired = { expired })
        if (!started) sending = false
        return started
    }
}
