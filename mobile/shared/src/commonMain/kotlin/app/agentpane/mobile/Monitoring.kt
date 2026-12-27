package app.agentpane.mobile

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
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
}

@Composable
private fun Activity(task: Task, now: Long) {
    Caption("${task.phase} · Updated ${age(task.updatedAt, now)} · Slots ${task.slots}")
    Text(task.progress ?: "Progress unknown", style = MaterialTheme.typography.bodyMedium)
    task.wait?.let {
        Text(
            when (it) {
                Wait.QUESTION -> "Question waiting"
                Wait.PERMISSION -> "Tool permission requested"
                Wait.WATCH -> "Open Watch on the Mac"
                Wait.BLOCKED -> "Blocked · Check the Mac"
                Wait.UNKNOWN -> "Unknown wait · Check the Mac"
            },
            style = MaterialTheme.typography.labelLarge,
            color = MaterialTheme.colorScheme.tertiary,
        )
    }
}

@Composable
internal fun Queue(state: MobileState, snapshot: Snapshot) {
    QueueContent(
        page = snapshot.page,
        needs = snapshot.selection.needs,
        online = state.online,
        busy = state.busy,
        now = state.now,
        onTask = { state.show(Screen.TEAM, it) },
        onPage = { state.show(state.listScreen, offset = it) },
    )
}

@Composable
private fun QueueContent(
    page: Page,
    needs: Boolean,
    online: Boolean,
    busy: Boolean,
    now: Long,
    onTask: (TaskInput) -> Unit,
    onPage: (Int) -> Unit,
) {
    if (online) for (project in page.projects) {
        project.setupNotice?.let { notice ->
            key(project.project) { Panel(project.title) { Text(notice) } }
        }
    }
    Section(if (needs) "${page.needsCount} waiting" else "${page.total} tasks · ${page.needsCount} need you")
    if (page.tasks.isEmpty()) {
        Panel(when {
            page.offset > 0 -> "The queue changed"
            !online -> "Last confirmed list was empty"
            needs -> "No tasks need you"
            else -> "No tasks in these projects"
        }) {
            Caption(if (page.offset > 0) "Go back to the first page." else "Only projects shared by your Mac appear here.")
        }
    } else {
        val projects = remember(page.projects) { page.projects.groupBy { it.project } }
        for (task in page.tasks) {
            val input = TaskInput(task.project, task.task)
            key(input) {
                QueueTask(task, projects.getValue(task.project).single().title, now, enabled = !busy) {
                    onTask(input)
                }
            }
        }
    }
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        if (page.offset > 0) {
            TextButton(enabled = !busy, onClick = {
                onPage((page.offset - 25).coerceAtLeast(0))
            }) { Text("Previous") }
        }
        val end = page.offset + page.tasks.size
        if (page.tasks.isNotEmpty() && end < page.total) {
            OutlinedButton(enabled = !busy, onClick = { onPage(end) }) {
                Text("Next · ${end + 1} of ${page.total}")
            }
        }
    }
}

@Composable
private fun QueueTask(task: Task, projectTitle: String, now: Long, enabled: Boolean, onClick: () -> Unit) {
    Card(onClick = onClick, enabled = enabled, modifier = Modifier.fillMaxWidth()) {
        Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Caption(projectTitle)
            Text(task.title, style = MaterialTheme.typography.titleMedium)
            Activity(task, now)
        }
    }
}

@Composable
internal fun Team(state: MobileState, snapshot: Snapshot, detail: Detail) {
    TeamContent(
        snapshot = snapshot,
        detail = detail,
        busy = state.busy,
        now = state.now,
        onGuidance = { state.show(Screen.GUIDE) },
        onPermissions = { state.show(Screen.TOOLS) },
    )
}

@Composable
private fun TeamContent(
    snapshot: Snapshot,
    detail: Detail,
    busy: Boolean,
    now: Long,
    onGuidance: () -> Unit,
    onPermissions: () -> Unit,
) {
    TaskHeading(snapshot, detail.summary)
    Activity(detail.summary, now)
    detail.questionText?.let { Panel("Manager asks") { Text(it) } }
    if (detail.summary.wait == Wait.QUESTION && detail.question == null) {
        Text("Check Watch on the Mac. If you already sent an answer, check its status before replying again.")
    }
    Button(
        enabled = !busy,
        onClick = onGuidance,
        modifier = Modifier.fillMaxWidth(),
    ) { Text(when {
        detail.question != null -> "Reply to Manager"
        detail.summary.wait == Wait.QUESTION -> "View guidance status"
        else -> "Manager guidance"
    }) }
    OutlinedButton(
        enabled = !busy,
        onClick = onPermissions,
        modifier = Modifier.fillMaxWidth(),
    ) { Text("Task permissions · ${detail.permissions.size}") }
    Section("Team · ${detail.team.size}")
    if (detail.team.isEmpty()) Caption("No team activity reported for this attempt.")
    for (member in detail.team) {
        Panel("${member.role} · ${member.provider}") {
            Caption("${member.phase} · Updated ${age(member.updatedAt, now)}")
        }
    }
}
