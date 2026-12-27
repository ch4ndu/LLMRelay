package app.agentpane.mobile

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.serialization.encodeToString

internal sealed interface InboxIntent {
    data class Select(val tab: InboxTab, val task: InboxFact? = null) : InboxIntent
    data class Open(val task: TaskId, val episode: String?) : InboxIntent
    data object Dismiss : InboxIntent
    data object Refresh : InboxIntent
    data object More : InboxIntent
    data object Compare : InboxIntent
    data object Review : InboxIntent
    data object Confirm : InboxIntent
    sealed interface Alerts : InboxIntent
    data object Preview : Alerts
    data object Quiet : Alerts
    data class Start(val text: String) : Alerts
    data class End(val text: String) : Alerts
    data object Enable : Alerts
    data object Disable : Alerts
}

private val clockPattern = Regex("([01][0-9]|2[0-3]):[0-5][0-9]")

private fun minutes(text: String): Int? {
    if (!clockPattern.matches(text)) return null
    return text.take(2).toInt() * 60 + text.takeLast(2).toInt()
}

private fun clockText(minute: Int) =
    (minute / 60).toString().padStart(2, '0') + ":" + (minute % 60).toString().padStart(2, '0')

internal data class AlertDraft(
    val saved: String?,
    val settings: InboxAlerts? = inboxSettings(saved),
    val initial: InboxAlerts = settings ?: InboxAlerts(),
    val preview: Boolean = initial.preview,
    val quiet: Boolean = initial.quiet,
    val start: String = clockText(initial.start),
    val end: String = clockText(initial.end),
) {
    fun value(): InboxAlerts? {
        if (!quiet) return initial.copy(preview = preview, quiet = false)
        val from = minutes(start) ?: return null
        val to = minutes(end) ?: return null
        if (from == to) return null
        return InboxAlerts(preview, true, from, to)
    }
}

internal class AlertRequest(val settings: InboxAlerts?)
internal class InboxReview(val baseline: String?)

internal class InboxTasks(val feed: InboxFeed<InboxFact>, val checked: Long) {
    val requests = feed.rows.filter { it.wait != InboxWait.CLEAR }
    val partial = feed.rows.size > InboxBaseline.MAX_MARKS || feed.rows.any { it.gap }
    val reviewable get() = feed.complete && !feed.gap
}

internal data class InboxView(
    val tab: InboxTab = InboxTab.NEEDS,
    val tasks: InboxTasks? = null,
    val journal: InboxFeed<InboxEvent>? = null,
    val filter: InboxFact? = null,
    val notice: String? = null,
    val opening: TaskId? = null,
    val changed: InboxFacts.Change? = null,
    val review: InboxReview? = null,
    val pending: InboxQuery? = null,
    val draft: AlertDraft? = null,
    val permission: InboxPermission = InboxPermission.UNKNOWN,
    val request: AlertRequest? = null,
)

internal class InboxState(
    private val online: () -> Boolean,
    private val busy: () -> Boolean,
    private val readTasks: (InboxQuery.Tasks, (InboxPage<InboxFact>) -> Unit) -> Boolean,
    private val readJournal: (InboxQuery.Journal, (InboxPage<InboxEvent>) -> Unit) -> Boolean,
    private val check: (InboxQuery.Check, (InboxCheck) -> Unit) -> Boolean,
    private val open: (TaskId) -> Unit,
    private val record: (RecordKind, Boolean) -> String?,
    private val store: (RecordKind, String?, () -> Unit) -> Boolean,
    private val alerts: () -> NotificationBridge?,
    private val now: () -> Long,
) {
    var view by mutableStateOf(InboxView())
        private set
    private var closed = false
    private var initial = true
    private var earlier by mutableStateOf<String?>(null)
    private var permissionRead: Any? = null
    private val active get() = !closed && online()
    val ready get() = active && !busy() && view.pending == null && view.request == null && view.opening == null
    val baseline get() = record(RecordKind.BASELINE, false)
        ?: earlier?.takeIf { it == record(RecordKind.BASELINE, true) }
    val canCompareEarlier get() = baseline == null && record(RecordKind.BASELINE, true) != null
    val savedAlerts get() = record(RecordKind.ALERTS, false)

    fun close() {
        closed = true
        earlier = null
        view = InboxView()
    }

    // A guarded read can finish without delivering a projection. Retry only on a tap.
    fun reconcile() {
        if (!active || busy()) return
        view.pending?.let { failed(it) }
        val task = view.opening
        if (task != null) {
            view = view.copy(opening = null)
            open(task)
        } else if (initial) {
            initial = false
            loadTasks()
        }
    }

    fun accept(rendered: InboxView, intent: InboxIntent) {
        if (!active) return
        if (rendered.changed !== view.changed || rendered.review !== view.review) return
        if (intent == InboxIntent.Dismiss) {
            view = view.copy(changed = null, review = null, notice = null)
            return
        }
        if (!ready || rendered.tab != view.tab) return
        if (rendered.tasks !== view.tasks || rendered.journal !== view.journal || rendered.filter !== view.filter) return
        if (rendered.draft?.initial !== view.draft?.initial) return
        if (rendered.draft != view.draft && intent !is InboxIntent.Start && intent !is InboxIntent.End) return
        initial = false
        when (intent) {
            is InboxIntent.Select -> select(intent.tab, intent.task)
            is InboxIntent.Open -> checkTask(intent)
            InboxIntent.Refresh, InboxIntent.More -> {
                val more = intent == InboxIntent.More
                if (view.tab == InboxTab.HISTORY && view.changed == null) loadJournal(more)
                else {
                    if (view.changed != null) view = view.copy(tab = InboxTab.NEEDS)
                    loadTasks(more)
                }
            }
            InboxIntent.Compare -> if (view.tab == InboxTab.AWAY && view.tasks != null && baseline == null) {
                earlier = record(RecordKind.BASELINE, true)
            }
            InboxIntent.Review -> if (view.tab == InboxTab.AWAY && rendered.tasks?.reviewable == true) {
                view = view.copy(review = InboxReview(baseline))
            }
            InboxIntent.Confirm -> markReviewed()
            is InboxIntent.Alerts -> editAlerts(intent)
            InboxIntent.Dismiss -> Unit
        }
    }

    private fun select(next: InboxTab, task: InboxFact? = null) {
        if (task != null && view.tasks?.feed?.rows?.any { it === task } != true) return
        if (next != InboxTab.ALERTS) permissionRead = null
        view = view.copy(tab = next, filter = task, journal = null, notice = null, changed = null, review = null,
            draft = if (next == InboxTab.ALERTS) view.draft ?: AlertDraft(savedAlerts) else null)
        if (next == InboxTab.HISTORY) loadJournal()
        else if (view.tasks == null && next != InboxTab.ALERTS) loadTasks()
    }

    private fun failed(query: InboxQuery) {
        if (view.pending !== query) return
        val message = when (query) {
            is InboxQuery.Tasks -> "Could not check the inbox. Refresh to try again."
            is InboxQuery.Journal -> "Could not check history. Refresh to try again."
            is InboxQuery.Check -> "Could not check this task. Refresh the inbox."
            InboxQuery.Count -> return
        }
        view = view.copy(pending = null, notice = message)
    }

    private fun loadTasks(more: Boolean = false) {
        val previous = view.tasks?.feed.takeIf { more }
        if (more && previous?.complete != false) return
        val query = InboxQuery.Tasks(previous?.rows?.size ?: 0, previous?.boundary.orEmpty())
        view = view.copy(tasks = view.tasks.takeIf { more }, changed = null, notice = null, review = null, pending = query)
        val accepted = readTasks(query) { page ->
            if (!active || view.pending !== query) return@readTasks
            val feed = page.append(previous)
            require(feed.rows.distinctBy { it.task }.size == feed.rows.size)
            require(feed.rows.distinctBy { it.key }.size == feed.rows.size)
            view = view.copy(tasks = InboxTasks(feed, now()), pending = null)
        }
        if (!accepted) failed(query)
    }

    private fun loadJournal(more: Boolean = false) {
        val previous = view.journal.takeIf { more }
        if (more && previous?.complete != false) return
        val task = view.filter?.task
        val target = task?.let { CompanionTarget.Task(it) } ?: CompanionTarget.Project
        val query = InboxQuery.Journal(target, previous?.rows?.size ?: 0, previous?.boundary.orEmpty())
        view = view.copy(journal = previous, notice = null, pending = query)
        val accepted = readJournal(query) { page ->
            if (!active || view.pending !== query) return@readJournal
            require(task == null || page.rows.all { it.task == task })
            view = view.copy(journal = page.append(previous), pending = null)
        }
        if (!accepted) failed(query)
    }

    private fun checkTask(intent: InboxIntent.Open) {
        val change = view.changed
        val selected = when {
            change != null -> change.result.visible && change.task == intent.task && change.result.episode == intent.episode
            view.tab == InboxTab.HISTORY -> intent.episode == null && view.journal?.rows?.any { it.task == intent.task } == true
            else -> view.tasks?.feed?.rows?.any { it.task == intent.task && it.episode == intent.episode } == true
        }
        if (!selected) return
        val query = InboxQuery.Check(intent.task)
        view = view.copy(changed = null, notice = null, pending = query)
        val accepted = check(query) { result ->
            if (!active || view.pending !== query) return@check
            val message = result.message(intent.episode)
            view = if (message == null) view.copy(opening = intent.task, pending = null)
            else view.copy(changed = InboxFacts.Change(intent.task, result, message), pending = null)
        }
        if (!accepted) failed(query)
    }

    private fun markReviewed() {
        val review = view.review ?: return
        val tasks = view.tasks ?: return
        view = view.copy(review = null)
        if (!tasks.reviewable || review.baseline != baseline) {
            view = view.copy(notice = "Could not save this review. Refresh and try again.")
            return
        }
        val marker = InboxBaseline.capture(tasks.feed.rows, tasks.checked)
        val stored = store(RecordKind.BASELINE, requestJson.encodeToString(marker)) {
            if (active && view.tasks === tasks) {
                earlier = null
                view = view.copy(notice = if (marker.partial) "Saved a partial review on this phone." else "Review saved on this phone.")
            }
        }
        if (!stored) view = view.copy(notice = "Could not save this review. Refresh and try again.")
    }

    private fun editAlerts(intent: InboxIntent.Alerts) {
        val draft = view.draft ?: return
        if (draft.saved != savedAlerts) return
        when (intent) {
            InboxIntent.Preview -> view = view.copy(draft = draft.copy(preview = !draft.preview))
            InboxIntent.Quiet -> view = view.copy(draft = draft.copy(quiet = !draft.quiet))
            is InboxIntent.Start -> if (draft.quiet) view = view.copy(draft = draft.copy(start = intent.text.take(5)))
            is InboxIntent.End -> if (draft.quiet) view = view.copy(draft = draft.copy(end = intent.text.take(5)))
            InboxIntent.Enable, InboxIntent.Disable -> {
                val settings = if (intent == InboxIntent.Enable) draft.value() ?: return else null
                permissionRead = null
                view = view.copy(request = AlertRequest(settings), notice = null)
            }
        }
    }

    suspend fun permissionStatus() {
        if (!active || view.tab != InboxTab.ALERTS) return
        if (view.draft?.saved != savedAlerts) {
            view = view.copy(draft = AlertDraft(savedAlerts), request = null)
        }
        if (view.request != null) return
        val bridge = alerts() as? InboxNotifications ?: return
        val read = Any()
        permissionRead = read
        val status = try {
            bridge.permission()
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            InboxPermission.UNKNOWN
        }
        currentCoroutineContext().ensureActive()
        if (active && permissionRead === read) view = view.copy(permission = status)
    }

    suspend fun configure(request: AlertRequest) {
        if (view.request !== request) return
        val settings = request.settings
        try {
            if (!active || view.draft?.saved != savedAlerts) return
            if (settings != null) {
                val allowed = alerts()?.enable() == true
                currentCoroutineContext().ensureActive()
                if (!active || view.request !== request || view.draft?.saved != savedAlerts) return
                if (!allowed) {
                    view = view.copy(permission = InboxPermission.DENIED,
                        notice = "Alerts are unavailable. Check notification access in Settings, then try again.")
                    return
                }
                view = view.copy(permission = InboxPermission.ALLOWED)
            }
            val value = settings?.let { requestJson.encodeToString(it) }
            val stored = store(RecordKind.ALERTS, value) {
                if (active && savedAlerts == value) {
                    view = view.copy(draft = AlertDraft(value),
                        notice = if (settings == null) "Alerts off for this project." else "Alert settings saved.")
                }
            }
            if (!stored) view = view.copy(notice = "Could not save alerts. Check the current settings and try again.")
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            if (active) view = view.copy(permission = InboxPermission.UNKNOWN,
                notice = "Could not check notification access. Check Settings and try again.")
        } finally {
            if (view.request === request) view = view.copy(request = null)
        }
    }

    suspend fun syncAlerts() {
        val bridge = alerts() as? InboxNotifications ?: return
        try {
            bridge.settingsChanged()
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            if (active) view = view.copy(notice = "Could not refresh alerts. Check Settings and reopen the inbox.")
        }
    }
}
