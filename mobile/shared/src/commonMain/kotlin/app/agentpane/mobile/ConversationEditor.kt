package app.agentpane.mobile

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue

internal sealed interface ConversationIntent {
    data object Refresh : ConversationIntent
    data class Dismiss(val item: SavedOperation) : ConversationIntent
    data object Check : ConversationIntent
    data object Prepare : ConversationIntent
    data class Edit(val text: String) : ConversationIntent
    data class Review(val mode: ConversationMode) : ConversationIntent
    data object Back : ConversationIntent
    data object Confirm : ConversationIntent
}

internal data class ConversationAccess(
    val current: Boolean,
    val online: Boolean,
    val busy: Boolean,
    val requests: List<SavedOperation>,
)

internal enum class ConversationReadPhase { NEEDED, READING, FINISHED }

internal data class ConversationView(
    val history: ConversationData? = null,
    val draft: String = "",
    val rejected: Boolean = false,
    val mode: ConversationMode? = null,
    val checked: String? = null,
    val acknowledged: String? = null,
    val read: ConversationReadPhase = ConversationReadPhase.NEEDED,
    val sending: Boolean = false,
) {
    val loading get() = read != ConversationReadPhase.FINISHED
    val valid get() = !rejected && draft.validConversationText()
}

internal fun conversationEditor(state: CompanionState) = ConversationEditor(
    binding = state.binding,
    access = {
        ConversationAccess(state.current, state.online, state.busy,
            state.operations.filter { it.key.feature == CompanionFeature.CHAT })
    },
    read = { accept ->
        state.read<ConversationRequest, ConversationData>(CompanionFeature.CHAT, ConversationRequest.Read, accept)
    },
    check = state::checkConversation,
    canSend = state::canSendChat,
    send = state::sendChat,
    dismiss = state::acknowledge,
)

internal class ConversationEditor(
    private val binding: CompanionBinding,
    val access: () -> ConversationAccess,
    private val read: ((Projection<ConversationData>) -> Unit) -> Boolean,
    private val check: (String, () -> Unit) -> Unit,
    private val canSend: (String?) -> Boolean,
    private val send: (Projection<ConversationData>, ConversationRequest.Send, () -> Boolean) -> Boolean,
    private val dismiss: (SavedOperation) -> Unit,
) {
    var view by mutableStateOf(ConversationView())
        private set
    private var projection: Projection<ConversationData>? = null
    private var requests = access().requests
    private var closed = false

    val writable get() = !view.sending && canSend(view.acknowledged ?: view.history?.recovery)

    fun close() {
        closed = true
        projection = null
        requests = emptyList()
        view = ConversationView(read = ConversationReadPhase.FINISHED)
    }

    private fun active(): ConversationAccess? {
        if (closed) return null
        val live = access()
        if (live.current) return live
        close()
        return null
    }

    fun reconcile() {
        val live = active() ?: return
        if (view.sending) {
            if (projection?.submitted == true) {
                projection = null
                view = ConversationView()
            } else {
                if (live.busy) return
                view = view.copy(sending = false, mode = null)
            }
        }
        if (live.requests != requests) {
            requests = live.requests
            invalidateHistory()
        }
        if (live.busy || !live.online || !view.loading) return
        if (view.read == ConversationReadPhase.READING) {
            view = view.copy(read = ConversationReadPhase.FINISHED)
            return
        }
        view = view.copy(read = ConversationReadPhase.READING)
        val pending = view
        val admitted = read { result ->
            if (active() == null || view !== pending || result.binding != binding ||
                result.project != binding.route.project || result.target != binding.route.target ||
                result.feature != CompanionFeature.CHAT || result.submitted) return@read
            projection = result
            view = pending.copy(history = result.value, read = ConversationReadPhase.FINISHED,
                checked = pending.checked?.takeIf { it == result.value.recovery })
        }
        val liveAfterRead = active() ?: return
        if (view === pending && (!admitted || !liveAfterRead.busy)) {
            view = view.copy(read = ConversationReadPhase.FINISHED)
        }
    }

    private fun invalidateHistory() {
        projection = null
        view = ConversationView(draft = view.draft, checked = view.checked)
    }

    fun accept(shown: ConversationView, intent: ConversationIntent) {
        val live = active() ?: return
        if (view.sending) return
        if (live.requests != requests) {
            reconcile()
            return
        }
        if (shown !== view && (intent !is ConversationIntent.Edit || shown.history !== view.history ||
                shown.acknowledged != view.acknowledged || shown.mode != null)) return
        val current = projection
        val recovery = current?.value?.recovery
        val ready = live.online && !live.busy
        when (intent) {
            ConversationIntent.Refresh -> if (ready) {
                invalidateHistory()
                reconcile()
            }
            is ConversationIntent.Dismiss -> if (!live.busy && !intent.item.unresolved && intent.item in requests) {
                dismiss(intent.item)
            }
            ConversationIntent.Check -> if (ready && recovery != null && view.checked != recovery) {
                check(recovery) {
                    if (active() != null && projection === current) view = view.copy(checked = recovery)
                }
            }
            ConversationIntent.Prepare -> if (ready && recovery != null && view.checked == recovery &&
                view.acknowledged == null && canSend(recovery)) {
                view = view.copy(draft = "", rejected = false, mode = null, acknowledged = recovery)
            }
            is ConversationIntent.Edit -> if (current != null && view.mode == null && recovery == view.acknowledged) {
                view = if (intent.text.length > 4096) view.copy(rejected = true)
                else view.copy(draft = intent.text, rejected = false)
            }
            is ConversationIntent.Review -> if (ready && current != null && view.mode == null && view.valid &&
                writable && current.value.confirmed(intent.mode, view.draft, view.acknowledged) != null) {
                view = view.copy(mode = intent.mode)
            }
            ConversationIntent.Back -> view = view.copy(mode = null)
            ConversationIntent.Confirm -> if (ready && current != null && writable) confirm(current)
        }
    }

    private fun confirm(current: Projection<ConversationData>) {
        val mode = view.mode ?: return
        val request = current.value.confirmed(mode, view.draft, view.acknowledged) ?: return
        view = view.copy(sending = true)
        val admitted = send(current, request) {
            active() != null && (current.submitted || (projection === current && view.sending))
        }
        if (!admitted && active() != null) view = view.copy(sending = false, mode = null)
        reconcile()
    }
}
