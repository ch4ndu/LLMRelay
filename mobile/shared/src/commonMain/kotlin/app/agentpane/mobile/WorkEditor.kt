package app.agentpane.mobile

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue

internal data class WorkAccess(
    val current: Boolean,
    val online: Boolean,
    val busy: Boolean,
    val hasWriteCapacity: Boolean,
    val task: Task?,
    val records: List<SavedOperation>,
) {
    val canWrite get() = current && online && !busy && hasWriteCapacity

    // A validated reply can keep this binding alive while the follow-up Queue read finishes.
    val offline get() = !online && !busy
}

internal data class WorkView(
    val page: WorkPage? = null,
    val offsets: List<Int> = listOf(0),
    val details: Any? = null,
    val projectVersion: Long = 0,
    val version: Long = 0,
    val draft: DraftForm? = null,
    val schedules: Map<SavedRecipe, ScheduleForm> = emptyMap(),
    val confirmation: WorkConfirmation? = null,
    val reading: Boolean = false,
    val sending: Boolean = false,
) {
    val offset get() = offsets.last()
    val nextOffset get() = when (val data = details) {
        is WorkProfiles -> data.configurations.size.takeIf { data.more }
        is RecipePage -> data.recipes.size.takeIf { data.more }
        is SchedulePage -> data.schedules.size.takeIf { data.more }
        else -> null
    }?.takeIf { it > 0 && it <= Int.MAX_VALUE - offset }?.plus(offset)
}

internal class WorkEditor(
    private val binding: CompanionBinding,
    val access: () -> WorkAccess,
    val idea: () -> String,
    val savedIdea: () -> String,
    private val editIdea: (String) -> Unit,
    private val saveIdea: (String) -> Unit,
    private val open: (CompanionTarget) -> Unit,
    private val dismiss: (SavedOperation) -> Unit,
    private val read: (WorkPage, Int, (Projection<*>) -> Unit) -> Boolean,
    private val submit: (Projection<*>, WorkRequest, () -> Boolean) -> CompanionKey?,
) {
    val route = binding.route
    val choices = WorkPage.entries.filter {
        it.task == (route.target is CompanionTarget.Task) && it.permission in binding.features
    }
    var view by mutableStateOf(WorkView())
        private set
    private var review: Projection<*>? = null
    private var task: Task? = null
    private var records = access().records
    private var pendingKey: CompanionKey? = null
    private var closed = false

    fun close() {
        closed = true
        records = emptyList()
        pendingKey = null
        clear()
    }

    private fun clear(next: WorkView = WorkView()) {
        review = null
        task = null
        view = next
    }

    private fun active(): WorkAccess? {
        if (closed) return null
        val live = access()
        if (live.current) return live
        close()
        return null
    }

    private fun sameTask(expected: Task?, actual: Task?): Boolean {
        if (expected == null || actual == null) return expected == null && actual == null
        return expected.project == route.project && expected.task == (route.target as? CompanionTarget.Task)?.task &&
            actual.project == expected.project && actual.task == expected.task && actual.attempt == expected.attempt
    }

    fun reconcile() {
        val live = active() ?: return
        val page = view.page
        if (view.sending) {
            if (review?.submitted == true || (!live.busy && live.records.any { it.key == pendingKey })) {
                clear(WorkView(page, view.offsets))
            } else {
                if (live.busy) return
                pendingKey = null
                view = view.copy(sending = false)
            }
        }
        val historyChanged = records != live.records
        val newResult = historyChanged && live.records.any { it !in records }
        records = live.records
        if (newResult || live.offline || (review != null && !sameTask(task, live.task))) {
            clear(WorkView(page, view.offsets))
        } else if (view.confirmation != null && (historyChanged || !live.hasWriteCapacity)) {
            view = view.copy(confirmation = null)
        }
        if (!live.online || live.busy) return
        if (view.reading) view = view.copy(reading = false)
        val result = pendingKey?.let { records.terminalOperation(it) }
        if (result != null) {
            pendingKey = null
            if (result.state == Outcome.APPLIED && page != null) load(page, view.offsets)
        } else if (page == null && choices.size == 1) load(choices.first(), listOf(0))
    }

    private fun load(page: WorkPage, offsets: List<Int>) {
        if (page !in choices) return
        if (page != view.page || offsets != view.offsets) pendingKey = null
        clear(WorkView(page, offsets, reading = true))
        val pending = view
        val requested = access().task
        val admitted = read(page, pending.offset) { result ->
            val live = active() ?: return@read
            if (view !== pending || !live.online || !sameTask(requested, live.task) ||
                result.binding != binding || result.project != route.project ||
                result.target != route.target || result.feature != page.permission || result.submitted) return@read
            val data = result.value
            if (data is TaskControls && live.task != null && data.attempt != live.task.attempt) return@read
            val schedules = if (page == WorkPage.NEW_SCHEDULE && data is RecipePage)
                data.recipes.associateWith { ScheduleForm() } else emptyMap()
            val draft = if (page == WorkPage.EDIT && data is WorkPreview && data.editable)
                DraftForm(data.title, data.description.orEmpty()) else null
            task = live.task
            records = live.records
            review = result
            view = pending.copy(reading = false, details = data, projectVersion = result.projectVersion,
                version = result.version, draft = draft, schedules = schedules)
        }
        if (view === pending && (!admitted || !access().busy)) view = pending.copy(reading = false)
    }

    fun accept(shown: WorkView, intent: WorkIntent) {
        val live = active() ?: return
        if (view.sending && intent !is WorkIntent.Idea) return
        if (records != live.records || (review != null && (live.offline || !sameTask(task, live.task))) ||
            (view.confirmation != null && !live.hasWriteCapacity)) {
            reconcile()
            return
        }
        if (view.confirmation != null) {
            if (shown !== view) return
            if (intent == WorkIntent.Cancel) view = view.copy(confirmation = null)
            else if (intent == WorkIntent.Confirm && live.canWrite) confirm()
            return
        }
        if (review != null && !live.online) return
        val ready = shown === view && !live.busy && !view.reading
        if (intent !is WorkIntent.Idea && shown !== view && (shown.details == null || shown.details !== view.details ||
                shown.confirmation != null || shown.sending)) return
        val draft = view.draft
        when (intent) {
            is WorkIntent.Title -> if (draft != null && intent.text.length <= 200)
                view = view.copy(draft = draft.copy(title = intent.text))
            is WorkIntent.Description -> if (draft != null && intent.text.encodeToByteArray().size <= 8192)
                view = view.copy(draft = draft.copy(description = intent.text))
            is WorkIntent.Name -> if (intent.text.length <= 100) edit(intent.recipe) { copy(name = intent.text) }
            is WorkIntent.Time -> if (intent.text.length <= 32) edit(intent.recipe) { copy(time = intent.text) }
            is WorkIntent.Repeat -> edit(intent.recipe) { copy(cadence = intent.cadence) }
            WorkIntent.ReplaceDescription -> if (draft != null) view = view.copy(draft = draft.copy(description = savedIdea()))
            is WorkIntent.Idea -> if (CompanionFeature.DRAFT in binding.features &&
                intent.text.encodeToByteArray().size <= 8192) editIdea(intent.text)
            WorkIntent.SaveIdea -> if (ready && CompanionFeature.DRAFT in binding.features) saveIdea(idea())
            is WorkIntent.Dismiss -> if (ready && !intent.item.unresolved && intent.item in records) dismiss(intent.item)
            is WorkIntent.Command -> if (ready && live.online) act(live, intent)
            WorkIntent.Cancel, WorkIntent.Confirm -> return
        }
    }

    private fun edit(recipe: SavedRecipe, change: ScheduleForm.() -> ScheduleForm) {
        val form = view.schedules[recipe] ?: return
        view = view.copy(schedules = view.schedules + (recipe to form.change()))
    }

    private fun act(live: WorkAccess, intent: WorkIntent.Command) {
        val page = view.page
        when (intent) {
            is WorkIntent.Load -> load(intent.page, if (page == intent.page) view.offsets else listOf(0))
            WorkIntent.Previous -> if (page != null && view.offset > 0) load(page, view.offsets.dropLast(1))
            WorkIntent.Next -> if (page != null) view.nextOffset?.let { load(page, view.offsets + it) }
            WorkIntent.Project -> if (route.target is CompanionTarget.Task) open(CompanionTarget.Project)
            is WorkIntent.Manage -> if ((view.details as? QueueImpact)?.tasks?.contains(intent.member) == true)
                open(CompanionTarget.Task(intent.member.task))
            is WorkIntent.OpenDraft -> {
                val item = intent.item
                if (route.target == CompanionTarget.Project && item in records && item.key.feature == CompanionFeature.DRAFT &&
                    item.state == Outcome.APPLIED && item.entity != null) open(CompanionTarget.Task(TaskId(item.entity)))
            }
            is WorkDecision -> if (live.canWrite && review != null) view = view.copy(confirmation = view.propose(intent))
        }
    }

    private fun confirm() {
        val current = review ?: return
        val choice = view.confirmation ?: return
        view = view.copy(confirmation = null)
        if (current.submitted) return
        view = view.copy(sending = true)
        val key = submit(current, choice.request) {
            current.submitted || (!closed && review === current && view.sending && access().let { live ->
                live.current && live.online && sameTask(task, live.task)
            })
        }
        if (active() == null || review !== current) return
        pendingKey = key
        if (key == null) view = view.copy(sending = false)
        reconcile()
    }
}
