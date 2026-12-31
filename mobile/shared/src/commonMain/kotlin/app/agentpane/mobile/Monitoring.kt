package app.agentpane.mobile

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.key
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp

internal fun age(time: Long, now: Long): String {
    if (time <= 0 || time > now) return "Time unknown"
    val seconds = (now - time) / 1000
    return when {
        seconds < 60 -> "Just now"
        seconds < 3600 -> "${seconds / 60} min ago"
        seconds < 86400 -> "${seconds / 3600} h ago"
        else -> "${seconds / 86400} d ago"
    }
}

internal fun Snapshot.project(task: Task) = page.projects.single { it.project == task.project }.title

internal fun Page.rowLabels(): Map<TaskInput, String> {
    val titles = projects.associate { it.project to it.title }
    val labels = tasks.associate { task ->
        TaskInput(task.project, task.task) to "${titles.getValue(task.project)} · ${task.task.value.takeLast(8)}"
    }
    val counts = labels.values.groupingBy { it }.eachCount()
    return labels.mapValues { (input, label) ->
        if (counts.getValue(label) == 1) label
        else "${titles.getValue(input.project)} · Project ${input.project.value} · Task ${input.task.value}"
    }
}

@Composable
internal fun Caption(text: String) {
    Text(text, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
}

@Composable
internal fun Section(title: String) {
    Text(title, style = MaterialTheme.typography.titleMedium, color = MaterialTheme.colorScheme.primary)
}

@Composable
internal fun Panel(title: String, content: @Composable ColumnScope.() -> Unit) {
    Card(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Section(title)
            content()
        }
    }
}

@Composable
internal fun TaskHeading(snapshot: Snapshot, task: Task) {
    Caption(snapshot.project(task))
    Text(task.title, style = MaterialTheme.typography.titleLarge)
    Caption("Project ${task.project.value} · Task ${task.task.value}")
}

private fun String.plainLabel() = replace('_', ' ').replace('.', ' ').replaceFirstChar { it.uppercaseChar() }

internal fun Task.lastChange(now: Long): String {
    if (change == null || changeAt == null) return "Last change and time unknown"
    return "${change.plainLabel()} · ${age(changeAt, now)}"
}

private const val OPEN_WATCH = "Open Watch on the Mac"

internal val Detail.additionalWatch: String?
    get() = OPEN_WATCH.takeIf { watchRequired && summary.wait != Wait.WATCH && summary.next != TaskNext.WATCH }

private const val RESOLVE_RECOVERY = "Recovery needed · Open the task on the Mac"

private val Detail.recoveryIsNextStep: Boolean
    get() = recoveryRequired && summary.wait == Wait.BLOCKED && summary.next == TaskNext.OPEN_MAC

internal val Detail.additionalRecovery: String?
    get() = RESOLVE_RECOVERY.takeIf { recoveryRequired && !recoveryIsNextStep }

internal fun Detail.guidanceLabel(features: Set<Feature>, pending: Boolean) = when {
    !pending && Feature.GUIDANCE in features && question != null && canGuide() -> "Reply to Manager"
    summary.wait == Wait.QUESTION || question != null -> "View guidance status"
    else -> "Manager guidance"
}

private val Task.serviceStep: String?
    get() = when {
        group == QueueGroup.WAITING && owner == TaskOwner.MAC && next == TaskNext.WAIT -> when (access) {
            TaskAccess.ADVANCING -> "Mac · Recording a plan step your permission covers"
            TaskAccess.DECIDING -> "Mac · Checking the result for local acceptance"
            else -> null
        }
        group == QueueGroup.DONE && access == TaskAccess.ACCEPTED_LOCALLY ->
            "The Mac accepted this result locally. This does not mean it was published or merged."
        else -> null
    }

private val Task.accessNote: String?
    get() = when (access) {
        TaskAccess.BLOCKED -> "The Mac cannot use the task permission. ${accessReason.explanation()}"
        TaskAccess.DECLINED -> "The Mac declined local acceptance. ${accessReason.explanation()}"
        TaskAccess.PAUSED -> "The task permission is paused."
        TaskAccess.WITHDRAWN -> "The task permission was withdrawn."
        TaskAccess.EXPIRED -> "The task permission expired."
        TaskAccess.WAITING, TaskAccess.ACTIVE, TaskAccess.ADVANCING, TaskAccess.DECIDING,
        TaskAccess.ACCEPTED_LOCALLY, TaskAccess.UNKNOWN, null -> null
    }

private fun AccessReason?.explanation() = when (this) {
    AccessReason.WITHDRAWN -> "The choice for a local decision ended before the handoff."
    AccessReason.PERMISSION -> "A required permission could not be confirmed."
    AccessReason.CHANGED -> "The task, files or setup could not be matched to the reviewed work."
    AccessReason.REVIEW -> "The plan, review or Manager handoff could not be confirmed."
    AccessReason.CHECKS -> "A required check has no current passing result."
    AccessReason.HOLD -> "A request, exception or recovery is still open."
    AccessReason.UNCONFIRMED, null -> "The saved evidence could not be confirmed."
}

internal fun Task.statusLabel(): String {
    val phaseLabel = phase.plainLabel()
    // The saved phase still names a person's approval while the Mac takes that step.
    if (group == null || phaseLabel == group.label()) return phaseLabel
    return if (serviceStep != null) group.label() else "${group.label()} · $phaseLabel"
}

internal fun Task.nextStep(features: Set<Feature>, detail: Detail? = null, pending: Boolean = false): String {
    serviceStep?.let { return it }
    val actor = when (owner) {
        TaskOwner.USER -> "You"
        TaskOwner.MAC -> "Mac"
        TaskOwner.MANAGER -> "Manager"
        TaskOwner.AGENT -> "Agent"
        TaskOwner.UNKNOWN -> "Owner unknown"
        TaskOwner.NONE, null -> null
    }
    val step = when (next) {
        TaskNext.REVIEW_PERMISSION -> if (Feature.PERMISSION in features && detail?.permissions?.isEmpty() != true)
            "Review task permissions" else "Check the tool request on the Mac"
        TaskNext.CHECK_QUESTION, TaskNext.REPLY -> when {
            Feature.GUIDANCE !in features -> "Check the question on the Mac"
            detail == null || detail.summary != this -> "Check the question or answer status"
            else -> detail.guidanceLabel(features, pending)
        }
        TaskNext.WATCH -> OPEN_WATCH
        TaskNext.REVIEW_PLAN -> "Review the plan on the Mac"
        TaskNext.REVIEW_RESULT -> "Review the result on the Mac"
        TaskNext.REVIEW_AGAIN -> "Check the review on the Mac"
        TaskNext.OPEN_MAC -> if (detail != null && detail.summary == this && detail.recoveryIsNextStep) RESOLVE_RECOVERY
            else "Open the task on the Mac"
        TaskNext.WAIT -> "Waiting"
        TaskNext.COMPLETE -> "No further action"
        TaskNext.UNKNOWN, null -> "Next step unknown"
    }
    val action = if (actor == null) step else "$actor · $step"
    return accessNote?.let { "$action. $it" } ?: action
}

internal fun FrozenDecisions.historyLabel(now: Long): String {
    val outcome = when (status) {
        FrozenDecisionStatus.FROZEN -> if (count == 1) "1 decision included" else "$count decisions included"
        FrozenDecisionStatus.OMITTED -> "0 decisions included · Selected decisions omitted"
    }
    return "$outcome · Saved ${age(frozenAt, now)}"
}

internal fun ReviewReason.explanation() = when (this) {
    ReviewReason.REVIEWER_EXITED -> "The reviewer stopped without a verdict."
    ReviewReason.DELIVERY_FAILED -> "The review request could not be delivered."
}

@Composable
private fun Activity(
    task: Task, features: Set<Feature>, now: Long, online: Boolean, detail: Detail? = null, pending: Boolean = false,
) {
    if (!online) {
        Caption("Last known status · ${task.phase.plainLabel()}")
        Caption("Refresh to check the latest action.")
        return
    }
    val group = task.group
    if (group == null) {
        Caption("${task.phase.plainLabel()} · Updated ${age(task.updatedAt, now)}")
        Text(task.progress?.plainLabel() ?: "Progress unknown", style = MaterialTheme.typography.bodyMedium)
    } else {
        Caption("${task.statusLabel()} · Priority ${task.priority}")
        Caption(task.lastChange(now))
        Text(task.nextStep(features, detail, pending), style = MaterialTheme.typography.bodyMedium)
    }
    val attention = when (task.wait) {
        Wait.QUESTION -> if (task.next == TaskNext.REPLY || task.next == TaskNext.CHECK_QUESTION) null else "Question waiting"
        Wait.PERMISSION -> if (task.next != TaskNext.REVIEW_PERMISSION) "Tool permission requested" else null
        Wait.WATCH -> if (task.next != TaskNext.WATCH) OPEN_WATCH else null
        Wait.BLOCKED -> if (task.next == null || task.next == TaskNext.UNKNOWN) "Blocked · Check the Mac" else null
        Wait.UNKNOWN -> "Unknown wait · Check the Mac"
        null -> null
    }
    if (attention != null) {
        Text(attention, style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.tertiary)
    }
}

@Composable
internal fun Queue(state: MobileState, snapshot: Snapshot, links: @Composable () -> Unit) {
    QueueContent(
        snapshot = snapshot,
        online = state.online,
        busy = state.busy,
        now = state.now,
        links = links,
        accept = { state.monitor(snapshot, it) },
    )
}

@Composable
private fun QueueContent(
    snapshot: Snapshot,
    online: Boolean,
    busy: Boolean,
    now: Long,
    links: @Composable () -> Unit,
    accept: (MonitorIntent) -> Unit,
) {
    val page = snapshot.page
    val selection = snapshot.selection
    val enabled = online && !busy
    Section(snapshot.queueSummary(online))
    if (online) {
        if (page.queueViewVersion == 1) {
            QueueFilterButton(selection, busy) { accept(MonitorIntent.Filter(it)) }
        } else Caption("Filters are unavailable on this Mac version.")
        for (project in page.projects) {
            project.setupNotice?.let { notice ->
                key(project.project) { Panel(project.title) { Text(notice) } }
            }
        }
    }
    links()
    if (page.tasks.isEmpty()) {
        Panel(when {
            !online -> "Refresh to check the list"
            page.offset > 0 -> "The list changed"
            selection.filters.active -> "No tasks match these filters"
            selection.needs -> "No tasks need you"
            else -> "No tasks in these projects"
        }) {
            if (online && page.offset > 0) Caption("Go back to the first page.")
        }
    } else {
        val labels = remember(page.projects, page.tasks) { page.rowLabels() }
        for (task in page.tasks) {
            val input = TaskInput(task.project, task.task)
            key(input) {
                QueueTask(task, labels.getValue(input), snapshot.features, now, online, enabled) {
                    accept(MonitorIntent.Open(input))
                }
            }
        }
    }
    if (page.previousOffset != null) {
        TextButton(enabled = enabled, onClick = { accept(MonitorIntent.Previous) }) {
            Text(if (page.tasks.isEmpty()) "First page" else "Previous")
        }
    }
    if (online) page.nextOffset?.let { end ->
        OutlinedButton(enabled = enabled, onClick = { accept(MonitorIntent.Next) }) {
            Text("Next · ${end + 1} of ${page.total}")
        }
    }
}

@Composable
private fun QueueTask(
    task: Task, label: String, features: Set<Feature>, now: Long, online: Boolean, enabled: Boolean,
    onClick: () -> Unit,
) {
    Card(onClick = onClick, enabled = enabled, modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp)) {
        Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Caption(label)
            Text(task.title, style = MaterialTheme.typography.titleMedium)
            Activity(task, features, now, online)
        }
    }
}

@Composable
internal fun Team(state: MobileState, snapshot: Snapshot, detail: Detail, links: @Composable () -> Unit) {
    TeamContent(
        snapshot = snapshot,
        detail = detail,
        pending = state.taskActionPending,
        online = state.online,
        busy = state.busy,
        now = state.now,
        links = links,
        accept = { state.monitor(snapshot, it) },
    )
}

@Composable
private fun TeamContent(
    snapshot: Snapshot,
    detail: Detail,
    pending: Boolean,
    online: Boolean,
    busy: Boolean,
    now: Long,
    links: @Composable () -> Unit,
    accept: (MonitorIntent) -> Unit,
) {
    TaskHeading(snapshot, detail.summary)
    Activity(detail.summary, snapshot.features, now, online, detail, pending)
    if (!online) {
        links()
        return
    }
    detail.additionalWatch?.let { Text(it, color = MaterialTheme.colorScheme.tertiary) }
    detail.additionalRecovery?.let { Text(it, color = MaterialTheme.colorScheme.tertiary) }
    detail.summary.reviewReason?.let { reason ->
        Panel("Review on the Mac") {
            Text(reason.explanation())
            Text("Open Queue → Needs you → Review in Decisions.")
            Text("Check the saved result and remaining reviews before choosing Replace reviewer, if offered.")
        }
    }
    detail.questionText?.let { Panel("Manager asks") { Text(it) } }
    if (detail.summary.wait == Wait.QUESTION && detail.question == null) {
        Text("Check Watch on the Mac. If you already sent an answer, check its status before replying again.")
    }
    Button(
        enabled = !busy,
        onClick = { accept(MonitorIntent.Guidance) },
        modifier = Modifier.fillMaxWidth(),
    ) { Text(detail.guidanceLabel(snapshot.features, pending)) }
    OutlinedButton(
        enabled = !busy,
        onClick = { accept(MonitorIntent.Permissions) },
        modifier = Modifier.fillMaxWidth(),
    ) {
        val macOnly = Feature.PERMISSION !in snapshot.features ||
            (detail.summary.wait == Wait.PERMISSION && detail.permissions.isEmpty())
        Text(if (macOnly) "Task permissions · Mac only" else "Task permissions · ${detail.permissions.size}")
    }
    links()
    detail.frozenDecisions?.let { frozen ->
        Panel("Project decisions for this attempt") {
            Text(frozen.historyLabel(now))
            Caption("Saved history only. This does not show delivery or whether the decisions still apply.")
        }
    }
    Section("Team · ${detail.team.size}")
    if (detail.team.isEmpty()) Caption("No team activity reported for this attempt.")
    for (member in detail.team) {
        Panel("${member.role} · ${member.provider}") {
            Caption("${member.phase} · Updated ${age(member.updatedAt, now)}")
        }
    }
}
