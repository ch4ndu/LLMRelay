package app.agentpane.mobile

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
    REVIEW("Check the review on the Mac"),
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
        !settings.preview -> "Open Argus Prime to check your inbox."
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
