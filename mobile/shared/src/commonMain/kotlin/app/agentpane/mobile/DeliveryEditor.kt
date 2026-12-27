package app.agentpane.mobile

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import app.agentpane.delivery.DeliveryReview
import kotlin.time.TimeSource

internal sealed interface DeliveryIntent {
    data class Check(val feature: CompanionFeature, val previous: String?) : DeliveryIntent
    data class Review(val value: DeliveryReview) : DeliveryIntent
    data class Cancel(val dialog: DeliveryConfirmation) : DeliveryIntent
    data class Confirm(val dialog: DeliveryConfirmation) : DeliveryIntent
    data class Dismiss(val item: SavedOperation) : DeliveryIntent
}

internal class DeliveryConfirmation(val value: DeliveryReview)

internal data class DeliveryAccess(
    val online: Boolean,
    val busy: Boolean,
    val canWrite: Boolean,
    val requests: List<SavedOperation>,
) {
    fun blocked(feature: CompanionFeature) = requests.any {
        it.key.feature == feature && (it.state == Outcome.REFUSED || it.unresolved)
    }
}

internal data class DeliveryView(
    val id: String?,
    val access: DeliveryAccess,
    val choices: List<CompanionFeature>,
    val pending: CompanionFeature?,
    val elapsed: Long,
    val sending: Boolean,
    val hold: DeliveryHold?,
    val review: DeliveryReview?,
    val confirmation: DeliveryConfirmation?,
) {
    fun canCheck(feature: CompanionFeature) =
        access.online && !access.busy && !sending && pending != feature && confirmation == null && feature in choices
}

internal fun deliveryEditor(state: CompanionState, task: Task): DeliveryEditor? {
    val features = Destination.DELIVERY.features.filter(state::allows)
    if (features.isEmpty() || !state.allows(CompanionFeature.REVIEW)) return null
    return DeliveryEditor(
        task, features,
        access = {
            if (!state.current || state.deliveryTask != task) null
            else DeliveryAccess(state.online, state.busy, state.canWrite,
                state.operations.filter { it.key.feature in features })
        },
        read = state::readDelivery,
        matches = state::matchesDelivery,
        write = { shown, approval, valid, expired ->
            state.write(shown, companionBody<DeliveryRequest>(shown.feature, approval), valid, expired)
        },
        dismiss = state::acknowledge,
    )
}

internal class DeliveryEditor(
    private val task: Task,
    private val features: List<CompanionFeature>,
    private val access: () -> DeliveryAccess?,
    private val read: (DeliveryRead, () -> Boolean) -> Boolean,
    private val matches: (Projection<DeliveryReview>) -> Boolean,
    private val write: WriteDelivery,
    private val dismiss: (SavedOperation) -> Unit,
    private val clock: TimeSource = TimeSource.Monotonic,
) {
    private var selected by mutableStateOf<DeliveryRead?>(null)
    private var dialog by mutableStateOf<DeliveryConfirmation?>(null)
    private var elapsed by mutableStateOf(0L)
    private var closed = false

    val view: DeliveryView? get() {
        if (closed) return null
        val live = access() ?: return null
        val current = selected
        val held = current?.takeIf { it.hold != null && it.hold != DeliveryHold.STALE }?.feature
        val choices = features.filter { it != held && !live.blocked(it) }
        val review = current?.ready?.takeIf {
            it.feature in choices && live.online && current.approval(it) != null && matches(it)
        }?.value
        return DeliveryView(current?.id, live,
            choices, current?.takeIf { it.pending }?.feature, elapsed, current?.sending == true,
            current?.hold, review, dialog?.takeIf { it.value === review })
    }

    fun close() {
        closed = true
        replace(null)
    }

    private fun replace(next: DeliveryRead?) {
        selected?.stop()
        selected = next
        dialog = null
        elapsed = 0
    }

    fun dispatch(intent: DeliveryIntent) {
        val shown = view ?: return
        when (intent) {
            is DeliveryIntent.Check -> if (intent.previous == shown.id && shown.canCheck(intent.feature)) {
                replace(DeliveryRead(intent.feature, task, clock))
            }
            is DeliveryIntent.Dismiss -> {
                if (!shown.access.busy && !intent.item.unresolved && intent.item in shown.access.requests) {
                    dismiss(intent.item)
                }
            }
            is DeliveryIntent.Review -> if (shown.access.canWrite && shown.review === intent.value && dialog == null) {
                dialog = DeliveryConfirmation(intent.value)
            }
            is DeliveryIntent.Cancel -> if (dialog === intent.dialog) dialog = null
            is DeliveryIntent.Confirm -> {
                if (dialog !== intent.dialog) return
                dialog = null
                val current = selected ?: return
                val projection = current.ready ?: return
                if (current.expired) return current.stop(DeliveryHold.REVIEW_ON_MAC)
                if (!shown.access.canWrite || shown.confirmation !== intent.dialog) return
                current.submit(projection, write) {
                    selected === current && current.ready === projection &&
                        access()?.online == true && matches(projection)
                }
            }
        }
    }

    fun advance(): Long? {
        val current = selected ?: return null
        val live = access() ?: return null
        if (current.hold != null) return null
        if (current.sending && live.busy) return null
        if (current.ready?.submitted == true || live.blocked(current.feature)) {
            replace(null)
            return null
        }
        fun active() = selected === current && access()?.let { it.online && !it.blocked(current.feature) } == true
        elapsed = current.elapsedSeconds
        when {
            !live.online -> current.stop()
            current.expired -> current.stop(if (current.pending || current.sending)
                DeliveryHold.REVIEW_ON_MAC else DeliveryHold.STALE)
            current.sending || current.ready?.let { !matches(it) } == true -> current.stop()
            current.pending && !live.busy && !read(current, ::active) -> current.stop()
            else -> return current.nextWakeMs()
        }
        dialog = null
        return null
    }
}
