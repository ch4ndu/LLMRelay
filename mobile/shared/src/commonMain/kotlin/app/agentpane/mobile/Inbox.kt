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
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import kotlin.time.Instant

@Composable
internal fun InboxContent(
    inbox: InboxView,
    ready: Boolean,
    busy: Boolean,
    marker: InboxBaseline?,
    stored: Boolean,
    canCompareEarlier: Boolean,
    available: Boolean,
    send: (InboxIntent) -> Unit,
) {
    LazyColumn(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        item("tabs") {
            Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                for (tab in InboxTab.entries) {
                    FilterChip(
                        selected = inbox.tab == tab,
                        onClick = { send(InboxIntent.Select(tab)) },
                        label = { Text(tab.label) },
                        enabled = ready,
                        modifier = Modifier.heightIn(min = 48.dp),
                    )
                }
            }
        }
        if (busy || inbox.request != null) item("busy") { Caption("Checking…") }
        when (inbox.tab) {
            InboxTab.NEEDS, InboxTab.AWAY -> taskList(
                inbox, marker, stored, canCompareEarlier, ready, send,
            )
            InboxTab.HISTORY -> history(inbox, ready, send)
            InboxTab.ALERTS -> item("alerts") { AlertSettings(inbox, ready, available, send) }
        }
    }
    inbox.changed?.let { change ->
        AlertDialog(
            onDismissRequest = { send(InboxIntent.Dismiss) },
            title = { Text("Task status changed") },
            text = { Text(change.message) },
            confirmButton = {
                if (change.result.visible) {
                    Button(enabled = ready, onClick = { send(InboxIntent.Open(change.task, change.result.episode)) }) {
                        Text("Open current task")
                    }
                } else {
                    Button(enabled = ready, onClick = {
                        send(InboxIntent.Refresh)
                    }) { Text("Refresh inbox") }
                }
            },
            dismissButton = { TextButton(onClick = { send(InboxIntent.Dismiss) }) { Text("Close") } },
        )
    }
    if (inbox.review != null) {
        AlertDialog(
            onDismissRequest = { send(InboxIntent.Dismiss) },
            title = { Text("Mark reviewed on this phone?") },
            text = { Text("Replace the previous review with the loaded task facts. The Mac review stays unchanged.") },
            confirmButton = {
                Button(enabled = ready, onClick = {
                    send(InboxIntent.Confirm)
                }) { Text("Mark reviewed") }
            },
            dismissButton = { TextButton(onClick = { send(InboxIntent.Dismiss) }) { Text("Cancel") } },
        )
    }
}

private fun timestamp(at: Long) = Instant.fromEpochMilliseconds(at).toString()
    .substringBefore('.').removeSuffix("Z").replace('T', ' ') + " UTC"

private fun LazyListScope.taskList(
    inbox: InboxView,
    marker: InboxBaseline?,
    stored: Boolean,
    canCompareEarlier: Boolean,
    ready: Boolean,
    send: (InboxIntent) -> Unit,
) {
    val tasks = inbox.tasks
    val away = inbox.tab == InboxTab.AWAY
    item("summary") {
        Panel(if (away) "While away" else "Project requests") {
            if (tasks != null) {
                val feed = tasks.feed
                Caption("Last checked ${timestamp(tasks.checked)}")
                Caption("Checked ${feed.rows.size} of ${feed.total} project tasks")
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
                    if (canCompareEarlier) {
                        OutlinedButton(enabled = ready, onClick = { send(InboxIntent.Compare) }) {
                            Text("Compare with my earlier pairing")
                        }
                    }
                    if (tasks.partial) {
                        Caption("Only the first 150 tasks with complete attempt history fit. Other comparisons will show a gap.")
                    }
                    if (tasks.reviewable) {
                        Button(enabled = ready, onClick = { send(InboxIntent.Review) }) { Text("Mark reviewed") }
                    } else Caption("Load all tasks before marking reviewed.")
                } else {
                    if (!tasks.reviewable) Caption("The check is incomplete. Other tasks may need you.")
                    Caption("Open a task to check its current requests before deciding.")
                }
            }
            OutlinedButton(enabled = ready, onClick = { send(InboxIntent.Refresh) }) { Text("Refresh inbox") }
            inbox.notice?.let { Text(it) }
        }
    }
    if (tasks == null) return
    val feed = tasks.feed
    val rows = if (away) feed.rows else tasks.requests
    if (rows.isEmpty() && tasks.reviewable) item("empty") {
        Caption(if (away) "No visible tasks at last check." else "No requests at last check.")
    }
    items(rows, key = { "task-${it.key}" }, contentType = { "task" }) { fact ->
        Panel(fact.title) {
            if (away) {
                val status = when {
                    fact.completed -> "Completed"
                    fact.attempts > 0 -> "Attempted"
                    else -> "Never started"
                }
                val change = marker?.change(fact)
                Text(change?.label ?: status)
                if (change != null && change != AwayChange.GAP) Caption("Current status · $status")
                if (!fact.gap && fact.attempts > 0) Caption("Recorded attempts · ${fact.attempts}")
                if (fact.gap) Caption("Earlier attempts are missing from this comparison.")
                Caption("Updated ${timestamp(fact.updated)}")
            }
            if (fact.wait != InboxWait.CLEAR) {
                Text(fact.wait.label)
                Caption(fact.since?.let { "Waiting since ${timestamp(it)}" } ?: "Wait start unknown")
            }
            OutlinedButton(enabled = ready, onClick = { send(InboxIntent.Open(fact.task, fact.episode)) }) { Text("Open task") }
            TextButton(enabled = ready, onClick = { send(InboxIntent.Select(InboxTab.HISTORY, fact)) }) { Text("Task history") }
        }
    }
    if (!feed.complete) item("more") {
        OutlinedButton(enabled = ready, onClick = { send(InboxIntent.More) }) { Text("Load more tasks") }
    }
}

private fun LazyListScope.history(inbox: InboxView, ready: Boolean, send: (InboxIntent) -> Unit) {
    val feed = inbox.journal
    item("history") {
        Panel(inbox.filter?.title ?: "Project history") {
            Caption("Past events, newest first. Open the current task to check what it needs now.")
            if (feed?.gap == true) Caption("Only the latest 2,000 events are available.")
            if (inbox.filter != null) {
                TextButton(enabled = ready, onClick = { send(InboxIntent.Select(InboxTab.HISTORY)) }) { Text("All project history") }
            }
            OutlinedButton(enabled = ready, onClick = { send(InboxIntent.Refresh) }) { Text("Refresh history") }
            inbox.notice?.let { Text(it) }
        }
    }
    if (feed == null) return
    if (feed.rows.isEmpty()) item("empty") { Caption("No decisions or attempts recorded.") }
    itemsIndexed(feed.rows, key = { index, _ -> "${feed.boundary}-$index" }, contentType = { _, _ -> "event" }) { _, event ->
        Panel(event.title) {
            Text(event.outcome)
            Caption(timestamp(event.at))
            event.task?.let { task ->
                TextButton(enabled = ready, onClick = { send(InboxIntent.Open(task, null)) }) { Text("Open current task") }
            }
        }
    }
    if (!feed.complete) item("more") {
        OutlinedButton(enabled = ready, onClick = { send(InboxIntent.More) }) { Text("Load older events") }
    }
}

@Composable
private fun AlertSettings(inbox: InboxView, ready: Boolean, available: Boolean, send: (InboxIntent) -> Unit) {
    val draft = inbox.draft ?: return
    val valid = draft.value() != null
    Panel("Private alerts") {
        Text(when {
            draft.settings != null -> "On for this project"
            draft.saved != null -> "Saved settings unavailable. Replace or remove them."
            else -> "Off for this project"
        })
        Caption(when (inbox.permission) {
            InboxPermission.ALLOWED -> "Notification permission granted."
            InboxPermission.DENIED -> "Notifications blocked. Allow Argus Prime notifications in phone Settings, then try again."
            InboxPermission.ASK -> "Your phone will ask before showing notifications."
            InboxPermission.UNKNOWN -> "Notification permission unconfirmed."
        })
        if (!available) Caption("Notifications are unavailable on this phone.")
        Caption("Alerts are hints. Your phone may delay checks while locked or offline. Open the inbox to check the latest requests.")
        Caption("The widget opens the inbox. Supported widgets show only a recent count and check time.")
        FilterChip(selected = draft.preview, onClick = { send(InboxIntent.Preview) }, enabled = ready,
            label = { Text("Show count in notifications") }, modifier = Modifier.heightIn(min = 48.dp))
        Caption(if (draft.preview) "Preview · 1 task needs attention." else "Preview · Open Argus Prime to check your inbox.")
        FilterChip(selected = draft.quiet, onClick = { send(InboxIntent.Quiet) }, enabled = ready,
            label = { Text("Quiet hours") }, modifier = Modifier.heightIn(min = 48.dp))
        if (draft.quiet) {
            Caption("Use local phone time. Alerts resume at the end time.")
            OutlinedTextField(value = draft.start, onValueChange = { send(InboxIntent.Start(it)) }, enabled = ready,
                label = { Text("Start (HH:mm)") }, singleLine = true)
            OutlinedTextField(value = draft.end, onValueChange = { send(InboxIntent.End(it)) }, enabled = ready,
                label = { Text("End (HH:mm)") }, singleLine = true)
            if (!valid) Caption("Enter two different times between 00:00 and 23:59.")
        }
        Button(enabled = available && ready && valid, onClick = { send(InboxIntent.Enable) }) {
            Text(if (draft.settings == null) "Enable alerts" else "Check permission and save")
        }
        if (draft.saved != null) {
            OutlinedButton(enabled = ready, onClick = { send(InboxIntent.Disable) }) {
                Text("Turn off for this project")
            }
        }
        inbox.notice?.let { Text(it) }
    }
}
