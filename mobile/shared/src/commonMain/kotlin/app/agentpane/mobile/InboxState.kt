package app.agentpane.mobile

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.coroutines.CancellationException
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.decodeFromJsonElement

@Serializable
internal sealed interface InboxQuery {
    @Serializable @SerialName("count")
    data object Count : InboxQuery

    @Serializable @SerialName("tasks")
    data class Tasks(val offset: Int = 0, val boundary: String = "") : InboxQuery

    @Serializable @SerialName("journal")
    data class Journal(val filter: CompanionTarget, val offset: Int = 0, val boundary: String = "") : InboxQuery

    @Serializable @SerialName("check")
    data class Check(val task: TaskId) : InboxQuery
}

private val inboxDigest = Regex("[0-9a-f]{64}")

@Serializable
internal data class InboxPage<T>(
    val boundary: String,
    val total: Int,
    val offset: Int,
    val gap: Boolean,
    val rows: List<T>,
) {
    init {
        require(inboxDigest.matches(boundary) && total in 0..2000 && offset in 0..total)
        require(rows.size == minOf(30, total - offset))
    }

    fun append(previous: InboxFeed<T>?): InboxFeed<T> {
        require(offset == (previous?.rows?.size ?: 0))
        require(previous == null || (previous.boundary == boundary && previous.total == total && previous.gap == gap))
        return InboxFeed(boundary, total, gap, previous?.rows.orEmpty() + rows)
    }
}

internal class InboxFeed<T>(val boundary: String, val total: Int, val gap: Boolean, val rows: List<T>) {
    val complete get() = rows.size == total
}

@Serializable
internal enum class InboxWait(val label: String) {
    PERMISSION("Tool permission requested"),
    QUESTION("Manager question"),
    PLAN("Plan approval needed"),
    CHANGES("File changes need approval"),
    REVIEW("Human review needed"),
    RECOVERY("Recovery needed"),
    WATCH("Open Watch on the Mac"),
    PAUSED("Pause requested or active"),
    BLOCKED("Check the blocker on the Mac"),
    CLEAR("No current request"),
}

@Serializable
internal data class InboxFact(
    val task: TaskId,
    val title: String,
    val updated: Long,
    val completed: Boolean,
    val attempts: Int,
    val wait: InboxWait,
    val since: Long?,
    val episode: String?,
    val key: String,
    val revision: String,
    val work: String,
    val gap: Boolean,
) {
    init {
        require(updated >= 0 && (since == null || since >= 0))
        require(attempts in 0..129 && gap == (attempts > 128))
        require((episode == null) == (wait == InboxWait.CLEAR))
        require(listOfNotNull(key, revision, work, episode).all(inboxDigest::matches))
    }

    // Keep 128 bits of each fingerprint. No task IDs or titles go into the marker.
    val markerKey get() = key.take(32)
    val markerValue get() = revision.take(32) + work.take(32) + attempts.toString().padStart(3, '0') +
        if (completed) "1" else "0"
}

@Serializable
internal data class InboxEvent(val task: TaskId?, val title: String, val at: Long, val outcome: String) {
    init { require(at >= 0 && outcome.isNotBlank() && outcome.length <= 128) }
}

@Serializable
internal data class InboxCheck(val visible: Boolean, val episode: String?) {
    init { require(episode == null || (visible && inboxDigest.matches(episode))) }

    fun message(expected: String?): String? = when {
        !visible -> "This task is no longer available. Refresh the inbox."
        expected == episode -> null
        episode == null -> "This request cleared. Open the current task to check the outcome."
        else -> "The request changed. Check the current task before deciding."
    }
}

internal enum class AwayChange(val label: String) {
    COMPLETED("Completed"),
    ATTEMPTED("Attempted"),
    UNCHANGED("Unchanged"),
    NEVER_STARTED("Never started"),
    UPDATED("Task changed · no new attempt activity"),
    GAP("Incomplete history"),
}

@Serializable
internal class InboxBaseline(
    val checked: Long,
    val partial: Boolean,
    private val marks: Map<String, String>,
) {
    init {
        require(checked >= 0 && marks.size <= MAX_MARKS)
        require(marks.all { (key, value) ->
            key.length == 32 && value.length == 68 && value.last() in "01" &&
                value.substring(64, 67).toIntOrNull()?.let { it in 0..128 } == true &&
                inboxDigest.matches(key + value.take(32)) && inboxDigest.matches(value.take(64))
        })
    }

    fun missing(facts: List<InboxFact>) = marks.keys.minus(facts.map { it.markerKey }.toSet()).size

    fun change(fact: InboxFact): AwayChange {
        val before = marks[fact.markerKey]
        val previousAttempts = before?.substring(64, 67)?.toInt() ?: 0
        return when {
            fact.gap || (before == null && partial) || previousAttempts > fact.attempts -> AwayChange.GAP
            before == fact.markerValue -> AwayChange.UNCHANGED
            fact.completed && before?.last() != '1' -> AwayChange.COMPLETED
            fact.attempts == 0 -> AwayChange.NEVER_STARTED
            before == null || before.substring(32, 64) != fact.work.take(32) -> AwayChange.ATTEMPTED
            else -> AwayChange.UPDATED
        }
    }

    companion object {
        // A 16 KiB encrypted record holds 150 entries including JSON framing.
        const val MAX_MARKS = 150

        fun capture(facts: List<InboxFact>, checked: Long): InboxBaseline {
            val saved = facts.filterNot { it.gap }.take(MAX_MARKS).associate { it.markerKey to it.markerValue }
            return InboxBaseline(checked, saved.size != facts.size, saved)
        }
    }
}

internal inline fun <reified T> inboxRecord(raw: String?): T? = try {
    raw?.let { requestJson.decodeFromString<T>(it) }
} catch (_: IllegalArgumentException) {
    null
}

@Serializable
internal data class InboxAlerts(
    val preview: Boolean = false,
    val quiet: Boolean = false,
    val start: Int = 22 * 60,
    val end: Int = 7 * 60,
    val version: Int = 1,
) {
    init { require(version == 1 && start in 0..1439 && end in 0..1439 && start != end) }

    fun muted(minute: Int): Boolean {
        require(minute in 0..1439)
        return quiet && if (start < end) minute in start until end else minute >= start || minute < end
    }
}

internal enum class InboxPermission { UNKNOWN, ASK, ALLOWED, DENIED }

internal interface InboxNotifications : NotificationBridge {
    suspend fun permission(): InboxPermission
    suspend fun settingsChanged()
}

@Serializable
internal data class InboxCount(val count: Int, val episodes: List<String>) {
    init {
        require(count in 0..1000 && episodes.size == count && episodes.toSet().size == count)
        require(episodes.all(inboxDigest::matches))
    }
}

internal fun inboxCountPayload(): JsonObject =
    companionBody<InboxQuery>(CompanionFeature.HISTORY, InboxQuery.Count).payload

internal suspend fun BackgroundReader.inboxCount(subscription: AlertSubscription): InboxCount {
    require(inboxSettings(subscription.settings) != null)
    return requestJson.decodeFromJsonElement<InboxCount>(history(subscription, inboxCountPayload()).value)
}

internal fun inboxSettings(raw: String?): InboxAlerts? =
    inboxRecord<InboxAlerts>(raw)?.takeIf { requestJson.encodeToString(it) == raw }

internal data class InboxPresentation(val message: String?, val seen: Set<String>)

internal fun InboxCount.presentation(
    settings: InboxAlerts?,
    permission: InboxPermission,
    minute: Int,
    seen: Set<String>,
): InboxPresentation {
    if (settings == null) return InboxPresentation(null, emptySet())
    val active = episodes.toSet()
    val retained = active.intersect(seen)
    if (permission != InboxPermission.ALLOWED || settings.muted(minute) || retained == active) {
        return InboxPresentation(null, retained)
    }
    val message = when {
        !settings.preview -> "Open AgentPane to check your inbox."
        count == 1 -> "1 task needs attention."
        else -> "$count tasks need attention."
    }
    return InboxPresentation(message, active)
}

internal const val INBOX_WIDGET_TTL_MS = 30L * 60 * 1000

internal fun inboxWidgetCount(count: Int?, checked: Long, now: Long): Int? =
    count?.takeIf { it in 0..1000 && checked > 0 && now >= checked && now - checked < INBOX_WIDGET_TTL_MS }


internal enum class InboxTab(val label: String) {
    NEEDS("Needs you"), AWAY("While away"), HISTORY("History"), ALERTS("Alerts")
}

internal class InboxState(private val owner: CompanionState) {
    var tab by mutableStateOf(InboxTab.NEEDS)
        private set
    var tasks by mutableStateOf<InboxFeed<InboxFact>?>(null)
        private set
    var journal by mutableStateOf<InboxFeed<InboxEvent>?>(null)
        private set
    var filter by mutableStateOf<InboxFact?>(null)
        private set
    var checked by mutableStateOf(0L)
        private set
    var notice by mutableStateOf<String?>(null)
        private set
    var opening by mutableStateOf<TaskId?>(null)
        private set
    var changed by mutableStateOf<Pair<TaskId, InboxCheck>?>(null)
        private set
    var permission by mutableStateOf(InboxPermission.UNKNOWN)
        private set
    var requesting by mutableStateOf(false)
        private set
    var earlier by mutableStateOf(false)
        private set
    val ready get() = owner.online && !owner.busy && !requesting && opening == null
    val baseline get() = owner.record(RecordKind.BASELINE, includeEarlierBaseline = earlier)
    val canCompareEarlier get() = baseline == null && owner.record(RecordKind.BASELINE, true) != null
    val savedAlerts get() = owner.record(RecordKind.ALERTS)
    val available get() = owner.alerts != null

    fun compareEarlier() {
        if (ready && canCompareEarlier && tasks != null) earlier = true
    }

    fun select(next: InboxTab, task: InboxFact? = null) {
        if (!ready) return
        notice = null
        changed = null
        tab = next
        if (next == InboxTab.HISTORY) {
            filter = task
            loadJournal()
        } else if (tasks == null && next != InboxTab.ALERTS) {
            loadTasks()
        }
    }

    fun loadTasks(more: Boolean = false) {
        if (!ready) return
        val previous = tasks.takeIf { more }
        if (previous?.complete == true) return
        changed = null
        notice = null
        if (!more) tasks = null
        val query = InboxQuery.Tasks(previous?.rows?.size ?: 0, previous?.boundary.orEmpty())
        if (!owner.read<InboxQuery, InboxPage<InboxFact>>(CompanionFeature.HISTORY, query) {
                val feed = it.value.append(previous)
                require(feed.rows.distinctBy { row -> row.task }.size == feed.rows.size)
                tasks = feed
                checked = nowMillis()
            }) notice = "Could not check the inbox. Refresh to try again."
    }

    fun loadJournal(more: Boolean = false) {
        if (!ready) return
        val previous = journal.takeIf { more }
        if (previous?.complete == true) return
        notice = null
        changed = null
        if (!more) journal = null
        val task = filter?.task
        val target = task?.let { CompanionTarget.Task(it) } ?: CompanionTarget.Project
        val query = InboxQuery.Journal(target, previous?.rows?.size ?: 0, previous?.boundary.orEmpty())
        if (!owner.read<InboxQuery, InboxPage<InboxEvent>>(CompanionFeature.HISTORY, query) {
                require(task == null || it.value.rows.all { event -> event.task == task })
                journal = it.value.append(previous)
            }) notice = "Could not check history. Refresh to try again."
    }

    fun check(task: TaskId, expected: String?) {
        if (!ready) return
        changed = null
        notice = null
        if (!owner.read<InboxQuery, InboxCheck>(CompanionFeature.HISTORY, InboxQuery.Check(task)) {
                val result = it.value
                notice = result.message(expected)
                if (notice == null) opening = task else changed = task to result
            }) notice = "Could not check this task. Refresh the inbox."
    }

    fun dismissChange() {
        changed = null
        notice = null
    }

    // MobileState.show ignores navigation while it still owns the read.
    fun finishOpen() {
        val task = opening ?: return
        if (owner.busy) return
        opening = null
        if (owner.online) owner.task(task)
    }

    fun markReviewed() {
        val feed = tasks ?: return
        if (!ready || !feed.complete || feed.gap) return
        val marker = InboxBaseline.capture(feed.rows, checked)
        val stored = owner.store(RecordKind.BASELINE, requestJson.encodeToString(marker)) {
            earlier = false
            notice = if (marker.partial) "Saved a partial review on this phone." else "Review saved on this phone."
        }
        if (!stored) notice = "Could not save this review. Refresh and try again."
    }

    suspend fun permissionStatus() {
        val bridge = owner.alerts as? InboxNotifications ?: return
        val status = try {
            bridge.permission()
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            InboxPermission.UNKNOWN
        }
        if (owner.current) permission = status
    }

    suspend fun configure(settings: InboxAlerts?) {
        if (!ready) return
        val bridge = owner.alerts
        requesting = true
        notice = null
        try {
            if (settings != null) {
                if (bridge == null || !bridge.enable()) {
                    permission = InboxPermission.DENIED
                    notice = "Alerts are unavailable. Check notification access in Settings, then try again."
                    return
                }
                permission = InboxPermission.ALLOWED
            }
            if (!owner.current) return
            val value = settings?.let { requestJson.encodeToString(it) }
            if (!owner.store(RecordKind.ALERTS, value) {
                    notice = if (settings == null) "Alerts off for this project." else "Alert settings saved."
                }) notice = "Could not save alerts. Check the current settings and try again."
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            permission = InboxPermission.UNKNOWN
            notice = "Could not check notification access. Check Settings and try again."
        } finally {
            requesting = false
        }
    }

    suspend fun syncAlerts() {
        val bridge = owner.alerts as? InboxNotifications ?: return
        try {
            bridge.settingsChanged()
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            if (owner.current) notice = "Could not refresh alerts. Check Settings and reopen the inbox."
        }
    }
}
