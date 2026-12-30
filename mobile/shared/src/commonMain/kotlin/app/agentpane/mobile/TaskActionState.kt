package app.agentpane.mobile

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue

private fun Permission.matches(other: Permission) =
    target == other.target && command == other.command && workspace == other.workspace &&
        provider == other.provider && role == other.role && createdAt == other.createdAt &&
        denyOnly == other.denyOnly

internal fun Detail.canGuide() = manager != null && when (summary.wait) {
    // Watch can belong to another worker while the Manager's verified question still accepts a reply.
    Wait.QUESTION, Wait.WATCH -> question != null
    // A pending human approval can coexist with a running, eligible Manager.
    null, Wait.PERMISSION, Wait.BLOCKED -> true
    Wait.UNKNOWN -> false
}

internal fun Message.canEdit() = editable && state == Delivery.QUEUED && reason == null

internal fun Detail.canEdit(message: Message) =
    canGuide() && summary.wait != Wait.WATCH && message.canEdit() && message in guidance

private fun Snapshot.sameManager(current: Snapshot): Boolean {
    val before = detail ?: return false
    val after = current.detail ?: return false
    return selection == current.selection && Feature.GUIDANCE in features &&
        Feature.GUIDANCE in current.features && before.canGuide() && after.canGuide() &&
        before.manager == after.manager && before.question == after.question && before.questionText == after.questionText
}

internal class Review(
    val epoch: Long,
    private val original: Snapshot,
    val kind: Kind,
    private val text: String = "",
    private val message: Message? = null,
    val permission: Permission? = null,
    val decision: Decision? = null,
) {
    private val before = requireNotNull(original.detail)

    fun revalidate(current: Snapshot): Change? {
        val detail = current.detail ?: return null
        val task = detail.summary
        if (original.selection != current.selection ||
            current.selection.task != TaskInput(task.project, task.task) ||
            task.project != before.summary.project || task.task != before.summary.task ||
            task.attempt != before.summary.attempt || task.title != before.summary.title ||
            current.project(task) != original.project(before.summary) || task.wait == Wait.UNKNOWN ||
            before.summary.wait == Wait.UNKNOWN || Feature.MONITOR !in original.features || Feature.MONITOR !in current.features
        ) return null
        if (kind == Kind.DECIDE) {
            if (Feature.PERMISSION !in original.features || Feature.PERMISSION !in current.features ||
                permission == null || decision == null || decision !in permission.decisions ||
                before.permissions.none { permission.matches(it) } ||
                detail.permissions.none { permission.matches(it) }
            ) return null
            return Change.Decide(permission.target, decision)
        }
        val manager = detail.manager ?: return null
        if (!original.sameManager(current)) return null
        if (kind != Kind.CANCEL && (text.isBlank() || text.encodeToByteArray().size > 8192)) return null
        return when (kind) {
            Kind.GUIDE -> if (detail.question == null) Change.Guide(manager, text) else null
            Kind.REPLY -> detail.question?.let { Change.Reply(manager, it, text) }
            Kind.EDIT, Kind.CANCEL -> {
                if (message == null || !before.canEdit(message) || !detail.canEdit(message)) return null
                if (kind == Kind.EDIT) Change.Edit(manager, message.guidance, message.revision, text)
                else Change.Cancel(manager, message.guidance, message.revision)
            }
            Kind.DECIDE -> null
        }
    }

    fun action(change: Change, id: String) =
        Action(Operation(id, before.summary.project, before.summary.task, kind), change)
}

internal sealed interface TaskIntent {
    class Type(val text: String) : TaskIntent
    data class Edit(val message: Message) : TaskIntent
    data object StopEditing : TaskIntent
    data object Send : TaskIntent
    data class Cancel(val message: Message) : TaskIntent
    data class Decide(val permission: Permission, val decision: Decision) : TaskIntent
    data object Confirm : TaskIntent
    data object Back : TaskIntent
}

internal data class TaskActionView(
    val draft: String = "",
    val editing: Message? = null,
    val confirming: Review? = null,
    val expired: Boolean = false,
    val sending: Boolean = false,
) {
    val valid = draft.isNotBlank() && draft.encodeToByteArray().size <= 8192

    fun kind(detail: Detail) = when {
        editing != null -> Kind.EDIT
        detail.question != null -> Kind.REPLY
        else -> Kind.GUIDE
    }

    override fun toString() = "TaskActionView([private])"
}

internal fun taskActions(state: MobileState, screen: Screen): TaskActionState {
    val epoch = state.epoch
    return TaskActionState(
        epoch,
        current = { state.taskSnapshot(screen, epoch) },
        canAct = { state.canAct },
        submit = state::submit,
    )
}

internal class TaskActionState(
    private val epoch: Long,
    private val current: () -> Snapshot?,
    private val canAct: () -> Boolean,
    private val submit: (Review, () -> Boolean) -> Boolean,
) {
    var view by mutableStateOf(TaskActionView())
        private set
    private var closed = false

    fun close() {
        closed = true
        view = TaskActionView()
    }

    fun reconcile(busy: Boolean) {
        if (closed) return
        if (!busy && view.sending) view = view.copy(sending = false)
        if (view.expired) return
        val review = view.confirming
        val message = view.editing
        if (review != null && current()?.let(review::revalidate) == null) view = view.copy(expired = true)
        if (message != null && current()?.detail?.guidance?.contains(message) == false) {
            view = view.copy(draft = "", expired = true)
        }
    }

    fun accept(shown: TaskActionView, snapshot: Snapshot, intent: TaskIntent) {
        if (closed || view.sending) return
        if (shown !== view && (intent !is TaskIntent.Type || shown.editing != view.editing)) return
        val live = current()
        if (view.confirming != null && intent != TaskIntent.Confirm && intent != TaskIntent.Back) return
        when (intent) {
            TaskIntent.Back, TaskIntent.StopEditing -> view = TaskActionView()
            is TaskIntent.Type -> {
                if (live != null && !view.expired && snapshot.sameManager(live)) {
                    view = view.copy(draft = intent.text)
                }
            }
            is TaskIntent.Edit -> {
                val message = intent.message
                if (live != null && canAct() && snapshot.sameManager(live) &&
                    snapshot.detail?.canEdit(message) == true && live.detail?.canEdit(message) == true) {
                    view = TaskActionView(message.text, message)
                }
            }
            TaskIntent.Send -> {
                val detail = snapshot.detail ?: return
                if (!view.expired && view.valid && view.draft != view.editing?.text) {
                    send(Review(epoch, snapshot, view.kind(detail), view.draft, view.editing), live)
                }
            }
            is TaskIntent.Cancel -> send(Review(epoch, snapshot, Kind.CANCEL, message = intent.message), live)
            is TaskIntent.Decide -> {
                val review = Review(epoch, snapshot, Kind.DECIDE, permission = intent.permission, decision = intent.decision)
                if (canAct() && live?.let(review::revalidate) != null) view = TaskActionView(confirming = review)
            }
            TaskIntent.Confirm -> if (!view.expired) view.confirming?.let { send(it, live) }
        }
    }

    private fun send(review: Review, live: Snapshot?) {
        if (live?.let(review::revalidate) == null) {
            if (view.confirming != null) view = view.copy(expired = true)
            return
        }
        if (!canAct()) return
        val pending = view.copy(sending = true, confirming = null)
        view = pending
        val admitted = submit(review) { !closed && view === pending }
        if (!admitted && !closed) view = pending.copy(sending = false)
    }
}
