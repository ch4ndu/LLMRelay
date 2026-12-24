package app.agentpane.mobile

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.FilterChip
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import kotlin.time.Instant
import kotlinx.coroutines.launch

@Composable
internal fun InboxScreen(state: CompanionState) {
    if (!state.allows(CompanionFeature.HISTORY) || state.route.target != CompanionTarget.Project) {
        Caption("Select a shared project with decision history access.")
        return
    }
    val inbox = remember(state.binding) { InboxState(state) }
    val saved = inbox.savedAlerts
    val raw = inbox.baseline
    val marker = remember(raw) { inboxRecord<InboxBaseline>(raw) }
    var confirm by remember(inbox, inbox.tasks, inbox.tab, raw) { mutableStateOf(false) }
    LaunchedEffect(inbox, state.busy, inbox.opening) {
        if (!state.busy) {
            inbox.finishOpen()
            if (inbox.tasks == null && inbox.tab == InboxTab.NEEDS && inbox.notice == null) inbox.loadTasks()
        }
    }
    LaunchedEffect(inbox, saved) { inbox.syncAlerts() }
    LaunchedEffect(inbox, inbox.tab) {
        if (inbox.tab == InboxTab.ALERTS) inbox.permissionStatus()
    }
    key(inbox, inbox.tab, inbox.filter) {
        LazyColumn(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            item("tabs") {
                Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    for (tab in InboxTab.entries) {
                        FilterChip(
                            selected = inbox.tab == tab,
                            onClick = { inbox.select(tab) },
                            label = { Text(tab.label) },
                            enabled = inbox.ready,
                            modifier = Modifier.heightIn(min = 48.dp),
                        )
                    }
                }
            }
            if (state.busy || inbox.requesting) item("busy") { Caption("Checking…") }
            when (inbox.tab) {
                InboxTab.NEEDS, InboxTab.AWAY -> taskList(inbox, marker, raw != null) { confirm = true }
                InboxTab.HISTORY -> history(inbox)
                InboxTab.ALERTS -> item("alerts") { AlertSettings(inbox, saved) }
            }
        }
    }
    inbox.changed?.let { (task, result) ->
        AlertDialog(
            onDismissRequest = inbox::dismissChange,
            title = { Text("Task status changed") },
            text = { Text(inbox.notice.orEmpty()) },
            confirmButton = {
                if (result.visible) {
                    Button(enabled = inbox.ready, onClick = { inbox.check(task, result.episode) }) {
                        Text("Open current task")
                    }
                } else {
                    Button(enabled = inbox.ready, onClick = {
                        inbox.select(InboxTab.NEEDS)
                        inbox.loadTasks()
                    }) { Text("Refresh inbox") }
                }
            },
            dismissButton = { TextButton(onClick = inbox::dismissChange) { Text("Close") } },
        )
    }
    if (confirm) {
        AlertDialog(
            onDismissRequest = { confirm = false },
            title = { Text("Mark reviewed on this phone?") },
            text = { Text("Replace the previous review with the loaded task facts. The Mac review stays unchanged.") },
            confirmButton = {
                Button(enabled = inbox.ready, onClick = {
                    confirm = false
                    inbox.markReviewed()
                }) { Text("Mark reviewed") }
            },
            dismissButton = { TextButton(onClick = { confirm = false }) { Text("Cancel") } },
        )
    }
}

private fun timestamp(at: Long) = Instant.fromEpochMilliseconds(at).toString()
    .substringBefore('.').removeSuffix("Z").replace('T', ' ') + " UTC"

@Composable
private fun Notice(inbox: InboxState) {
    inbox.notice?.let { Text(it) }
}

private fun LazyListScope.taskList(
    inbox: InboxState,
    marker: InboxBaseline?,
    stored: Boolean,
    review: () -> Unit,
) {
    val feed = inbox.tasks
    val away = inbox.tab == InboxTab.AWAY
    item("summary") {
        Panel(if (away) "While away" else "Current requests") {
            if (feed != null) {
                Caption("Last checked ${timestamp(inbox.checked)} · ${feed.rows.size} of ${feed.total} tasks")
                if (away) {
                    when {
                        marker != null -> {
                            Caption("Compared with ${timestamp(marker.checked)}")
                            if (marker.partial) Caption("The previous review was partial. Some comparisons are unavailable.")
                            if (feed.complete) {
                                val missing = marker.missing(feed.rows)
                                if (missing > 0) Caption("$missing earlier tasks are no longer visible. Their outcomes are unknown.")
                            }
                        }
                        stored -> Caption("Could not read the saved review. Showing current facts only.")
                        else -> Caption("No review selected. Showing current facts only.")
                    }
                    if (inbox.canCompareEarlier) {
                        OutlinedButton(enabled = inbox.ready, onClick = inbox::compareEarlier) {
                            Text("Compare with my earlier pairing")
                        }
                    }
                    if (feed.rows.size > InboxBaseline.MAX_MARKS || feed.rows.any { it.gap }) {
                        Caption("Only the first 150 tasks with complete attempt history fit. Other comparisons will show a gap.")
                    }
                    if (feed.complete && !feed.gap) {
                        Button(enabled = inbox.ready, onClick = review) { Text("Mark reviewed") }
                    } else Caption("Load all tasks before marking reviewed.")
                } else Caption("Requests can change. Open a task to check it before deciding.")
            }
            OutlinedButton(enabled = inbox.ready, onClick = { inbox.loadTasks() }) { Text("Refresh inbox") }
            Notice(inbox)
        }
    }
    if (feed == null) return
    val rows = if (away) feed.rows else feed.rows.filter { it.wait != InboxWait.CLEAR }
    if (rows.isEmpty() && feed.complete) item("empty") {
        Caption(if (away) "No visible tasks in this project." else "No tasks need attention.")
    }
    items(rows, key = { "task-${it.key}" }) { fact ->
        Panel(fact.title) {
            if (away) {
                val status = when {
                    fact.completed -> "Completed"
                    fact.attempts > 0 -> "Attempted"
                    else -> "Never started"
                }
                Text(marker?.change(fact)?.label ?: status)
                if (marker != null && marker.change(fact) != AwayChange.GAP) Caption("Current status · $status")
                if (!fact.gap && fact.attempts > 0) Caption("Recorded attempts · ${fact.attempts}")
                if (fact.gap) Caption("Earlier attempts are missing from this comparison.")
                Caption("Updated ${timestamp(fact.updated)}")
            }
            if (fact.wait != InboxWait.CLEAR) {
                Text(fact.wait.label)
                Caption(fact.since?.let { "Waiting since ${timestamp(it)}" } ?: "Wait start unknown")
            }
            OutlinedButton(enabled = inbox.ready, onClick = { inbox.check(fact.task, fact.episode) }) { Text("Open task") }
            TextButton(enabled = inbox.ready, onClick = { inbox.select(InboxTab.HISTORY, fact) }) { Text("Task history") }
        }
    }
    if (!feed.complete) item("more") {
        OutlinedButton(enabled = inbox.ready, onClick = { inbox.loadTasks(true) }) { Text("Load more tasks") }
    }
}

private fun LazyListScope.history(inbox: InboxState) {
    val feed = inbox.journal
    item("history") {
        Panel(inbox.filter?.title ?: "Project history") {
            Caption("Newest first. Earlier events may lack a task link. Private details stay on the Mac.")
            if (feed?.gap == true) Caption("Only the latest 2,000 events are available.")
            if (inbox.filter != null) {
                TextButton(enabled = inbox.ready, onClick = { inbox.select(InboxTab.HISTORY) }) { Text("All project history") }
            }
            OutlinedButton(enabled = inbox.ready, onClick = { inbox.loadJournal() }) { Text("Refresh history") }
            Notice(inbox)
        }
    }
    if (feed == null) return
    if (feed.rows.isEmpty()) item("empty") { Caption("No decisions or attempts recorded.") }
    itemsIndexed(feed.rows, key = { index, _ -> "${feed.boundary}-$index" }) { _, event ->
        Panel(event.title) {
            Text(event.outcome)
            Caption(timestamp(event.at))
            event.task?.let { task ->
                TextButton(enabled = inbox.ready, onClick = { inbox.check(task, null) }) { Text("Open current task") }
            }
        }
    }
    if (!feed.complete) item("more") {
        OutlinedButton(enabled = inbox.ready, onClick = { inbox.loadJournal(true) }) { Text("Load older events") }
    }
}

private fun minutes(text: String): Int? {
    if (!Regex("([01][0-9]|2[0-3]):[0-5][0-9]").matches(text)) return null
    return text.take(2).toInt() * 60 + text.takeLast(2).toInt()
}

private fun clockText(minute: Int) =
    (minute / 60).toString().padStart(2, '0') + ":" + (minute % 60).toString().padStart(2, '0')

@Composable
private fun AlertSettings(inbox: InboxState, raw: String?) {
    val scope = rememberCoroutineScope()
    val settings = remember(raw) { inboxSettings(raw) }
    val initial = settings ?: InboxAlerts()
    var preview by remember(raw) { mutableStateOf(initial.preview) }
    var quiet by remember(raw) { mutableStateOf(initial.quiet) }
    var start by remember(raw) { mutableStateOf(clockText(initial.start)) }
    var end by remember(raw) { mutableStateOf(clockText(initial.end)) }
    val from = minutes(start)
    val toMinute = minutes(end)
    val valid = from != null && toMinute != null && from != toMinute
    Panel("Private alerts") {
        Text(when {
            settings != null -> "On for this project"
            raw != null -> "Saved settings unavailable. Replace or remove them."
            else -> "Off for this project"
        })
        Caption(when (inbox.permission) {
            InboxPermission.ALLOWED -> "Notification permission granted."
            InboxPermission.DENIED -> "Notifications blocked. Allow AgentPane notifications in phone Settings, then try again."
            InboxPermission.ASK -> "Your phone will ask before showing notifications."
            InboxPermission.UNKNOWN -> "Notification permission unconfirmed."
        })
        if (!inbox.available) Caption("Notifications are unavailable on this phone.")
        Caption("Alerts are hints. Your phone may delay checks while locked or offline. Open the inbox to check the latest requests.")
        Caption("The widget opens the inbox. Supported widgets show only a recent count and check time.")
        FilterChip(selected = preview, onClick = { preview = !preview }, enabled = inbox.ready,
            label = { Text("Show count in notifications") }, modifier = Modifier.heightIn(min = 48.dp))
        Caption(if (preview) "Preview · 1 task needs attention." else "Preview · Open AgentPane to check your inbox.")
        FilterChip(selected = quiet, onClick = { quiet = !quiet }, enabled = inbox.ready,
            label = { Text("Quiet hours") }, modifier = Modifier.heightIn(min = 48.dp))
        if (quiet) {
            Caption("Use local phone time. Alerts resume at the end time.")
            OutlinedTextField(value = start, onValueChange = { start = it.take(5) }, enabled = inbox.ready,
                label = { Text("Start (HH:mm)") }, singleLine = true)
            OutlinedTextField(value = end, onValueChange = { end = it.take(5) }, enabled = inbox.ready,
                label = { Text("End (HH:mm)") }, singleLine = true)
            if (!valid) Caption("Enter two different times between 00:00 and 23:59.")
        }
        Button(enabled = inbox.available && inbox.ready && (!quiet || valid), onClick = {
            val next = InboxAlerts(
                preview = preview,
                quiet = quiet,
                start = if (quiet) from ?: return@Button else initial.start,
                end = if (quiet) toMinute ?: return@Button else initial.end,
            )
            scope.launch { inbox.configure(next) }
        }) { Text(if (settings == null) "Enable alerts" else "Check permission and save") }
        if (raw != null) {
            OutlinedButton(enabled = inbox.ready, onClick = { scope.launch { inbox.configure(null) } }) {
                Text("Turn off for this project")
            }
        }
        Notice(inbox)
    }
}
