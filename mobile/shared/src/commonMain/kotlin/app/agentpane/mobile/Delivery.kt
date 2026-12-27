package app.agentpane.mobile

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import app.agentpane.delivery.DeliveryAction
import app.agentpane.delivery.DeliveryChange
import app.agentpane.delivery.DeliveryReview
import kotlinx.coroutines.delay

private val DeliveryAction.label get() = when (this) {
    DeliveryAction.PUSH -> "Push commits"
    DeliveryAction.OPEN -> "Open pull request"
    DeliveryAction.UPDATE -> "Update pull request"
    DeliveryAction.MERGE -> "Merge pull request"
}

private val DeliveryAction.effect get() = when (this) {
    DeliveryAction.PUSH -> "Publish these commits to the task branch. Opening a pull request needs separate approval."
    DeliveryAction.OPEN -> "Create a pull request with the reviewed title and body. The target branch stays unchanged."
    DeliveryAction.UPDATE -> "Push these new commits to the task branch and update the existing pull request."
    DeliveryAction.MERGE -> "Create a merge commit on the shared target branch."
}

private val DeliveryHold.message get() = when (this) {
    DeliveryHold.REVIEW_ON_MAC -> "The Mac could not prepare a complete review in time or within phone limits. Finish on the Mac."
    DeliveryHold.UNAVAILABLE -> "No action is available. Check the task and GitHub access on the Mac."
    DeliveryHold.PENDING_OUTCOME -> "An earlier change is unresolved. Use Check outcome in Mobile access on the Mac before trying again."
    DeliveryHold.STALE -> "The review expired or changed. Check again for a new review."
}

@Composable
internal fun DeliveryScreen(state: CompanionState) {
    val features = Destination.DELIVERY.features.filter(state::allows)
    val task = state.deliveryTask
    if (task == null || features.isEmpty() || !state.allows(CompanionFeature.REVIEW)) {
        Panel("Delivery unavailable") {
            Text("Open an accepted task with access to saved changes and permission to publish or merge.")
        }
        return
    }
    val requests = state.operations.filter { it.key.feature in features }
    val blocked = requests.filter { it.state == Outcome.REFUSED || it.unresolved }.map { it.key.feature }.toSet()
    var selected by remember(state.binding) { mutableStateOf<DeliveryRead?>(null) }
    val read = selected
    var confirm by remember(read) { mutableStateOf(false) }
    DisposableEffect(read) {
        onDispose {
            if (selected === read) selected = null
            read?.stop()
        }
    }
    var elapsed by remember(read) { mutableStateOf(0L) }
    LaunchedEffect(read, read?.ready, read?.sending, blocked) {
        if (read == null) return@LaunchedEffect
        if (read.feature in blocked && (!read.sending || requests.any {
                it.key.feature == read.feature && it.state == Outcome.REFUSED
            })) {
            confirm = false
            selected = null
            return@LaunchedEffect
        }
        fun active() = selected === read && state.online && state.deliveryTask == read.task
        while (active() && !read.expired && read.hold == null) {
            elapsed = read.elapsedSeconds
            if (read.sending) {
                if (!state.busy && read.ready?.submitted == true) {
                    selected = null
                    return@LaunchedEffect
                }
                if (!state.busy) break
            } else if (read.pending && !state.busy) {
                if (!state.readDelivery(read, ::active)) break
            } else if (read.ready?.let { !state.matchesDelivery(it) } == true) break
            delay(read.nextWakeMs())
        }
        confirm = false
        if (read.sending && read.ready?.submitted == true) {
            selected = null
        } else {
            read.stop(read.hold ?: if ((read.pending || read.sending) && read.expired)
                DeliveryHold.REVIEW_ON_MAC else DeliveryHold.STALE)
        }
    }

    val shown = read?.ready?.takeIf { read.feature !in blocked && read.task == task && !read.sending && !read.expired && state.matchesDelivery(it) }
    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        item {
            Panel("GitHub delivery") {
                Caption("The Mac checks the accepted task and GitHub destination. Each change needs your approval.")
                features.forEach { choice ->
                    if (choice in blocked || (read?.feature == choice && read.hold != null && read.hold != DeliveryHold.STALE)) return@forEach
                    OutlinedButton(
                        enabled = state.online && !state.busy && read?.sending != true &&
                            !(read?.pending == true && read.feature == choice),
                        modifier = Modifier.heightIn(min = 48.dp),
                        onClick = {
                            if (selected === read && state.online && !state.busy && read?.sending != true &&
                                state.deliveryTask == task) selected = DeliveryRead(choice, task)
                        },
                    ) {
                        Text(if (choice == CompanionFeature.PUBLISH) "Check publication" else "Check merge")
                    }
                }
                when {
                    !state.online -> Caption("Reconnect to the Mac and check again.")
                    read?.hold != null -> read.hold?.let { Caption(it.message) }
                    read?.sending == true -> Caption("Checking the request with the Mac…")
                    read?.pending == true -> Caption("Preparing review on the Mac · $elapsed of $PREPARATION_SECONDS seconds")
                }
            }
        }
        items(requests, key = { "request/" + it.key.operation }) { request ->
            Panel(request.key.feature.label) {
                Text(if (request.state == Outcome.APPLIED) "The Mac confirmed this change. Check again for the next step."
                    else request.label())
                Caption(request.key.operation)
                if (request.unresolved) {
                    Caption("Use Check outcome in Mobile access on the Mac. Do not repeat this request.")
                } else {
                    TextButton(enabled = !state.busy, onClick = { state.acknowledge(request) }) { Text("Dismiss") }
                }
            }
        }
        if (read != null && shown != null) {
            val value = shown.value
            item { DeliverySummary(value) }
            inventory(value)
            item {
                Panel("Next step") {
                    Text(value.action.effect)
                    Button(enabled = state.canWrite, onClick = {
                        if (selected === read && state.canWrite && state.matchesDelivery(shown) &&
                            read.approval(shown) != null) confirm = true
                    }) { Text(value.action.label) }
                }
            }
        }
    }
    if (confirm && read != null && shown != null) {
        val value = shown.value
        AlertDialog(
            onDismissRequest = { confirm = false },
            title = { Text("${value.action.label}?") },
            text = {
                Text(buildString {
                    appendLine(value.action.effect)
                    appendLine("${value.repository} · ${value.visibility} · @${value.account}")
                    appendLine("${value.branch} → ${value.target}")
                    appendLine(value.head)
                    value.pullUrl?.let { appendLine(it) }
                    if (value.action == DeliveryAction.OPEN) {
                        appendLine(value.title)
                        append(value.body.ifEmpty { "Empty pull request body" })
                    }
                }, modifier = Modifier.verticalScroll(rememberScrollState()))
            },
            dismissButton = { TextButton(onClick = { confirm = false }) { Text("Cancel") } },
            confirmButton = {
                Button(enabled = state.canWrite, onClick = {
                    if (confirm && selected === read) {
                        confirm = false
                        read.submit(state, shown) {
                            selected === read && state.deliveryTask == task && (read.ready === shown || read.expired)
                        }
                    }
                }) { Text(value.action.label) }
            },
        )
    }
}

@Composable
private fun DeliverySummary(value: DeliveryReview) {
    Panel(value.action.label) {
        Text("${value.repository} · ${value.visibility}")
        Text("GitHub account · @${value.account}")
        Text("${value.branch} → ${value.target}")
        Caption("Task head · ${value.head}")
        Caption("Remote task head · ${value.remoteHead ?: "No published branch"}")
        Caption("Base · ${value.base}\nTarget head · ${value.targetHead}")
        Caption("Attempt · ${value.attempt}\nSnapshot · ${value.snapshot}\nCandidate · ${value.candidate}")
        value.pullUrl?.let { Text(it) }
        value.method?.let { Text("Merge method · $it") }
        Section("Pull request title")
        Text(value.title)
        Section("Pull request body")
        if (value.body.isEmpty()) Caption("Empty body") else Text(value.body)
        Section("Reviews")
        value.reviews.forEach { Caption(it) }
        Section("Checks")
        value.checks.forEach { Caption(it) }
    }
}

private fun LazyListScope.inventory(value: DeliveryReview) {
    item { Section("Effective changes · ${value.changes.size} files") }
    files("effective", value.changes, value.bodies)
    val series = when (value.action) {
        DeliveryAction.OPEN, DeliveryAction.MERGE -> "Published commits"
        DeliveryAction.PUSH, DeliveryAction.UPDATE -> "Outgoing commits"
    }
    item { Section("$series · oldest first") }
    value.commits.forEachIndexed { index, entry ->
        item(key = entry.commit) {
            Panel("Commit ${index + 1} of ${value.commits.size}") {
                Text(entry.subject)
                Caption(entry.commit)
                Caption("Parent · ${entry.parent}")
            }
        }
        files(entry.commit, entry.files, value.bodies)
    }
}

private fun LazyListScope.files(group: String, changes: List<DeliveryChange>, bodies: List<String>) {
    items(changes, key = { "$group/${it.path}" }) { change ->
        Panel(change.path) {
            FileText("Before", change.before?.let { bodies[it] })
            FileText("After", change.after?.let { bodies[it] })
        }
    }
}

@Composable
private fun FileText(label: String, text: String?) {
    Caption(label)
    when {
        text == null -> Text("File absent")
        text.isEmpty() -> Text("Empty file")
        else -> {
            Text(text, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
            Caption(if (text.endsWith('\n')) "Ends with a new line" else "No final new line")
        }
    }
}
