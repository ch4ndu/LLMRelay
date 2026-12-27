package app.agentpane.mobile

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import app.agentpane.delivery.DeliveryAction
import app.agentpane.delivery.DeliveryChange
import app.agentpane.delivery.DeliveryReview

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
internal fun DeliveryUnavailable() {
    Panel("Delivery unavailable") {
        Text("Open an accepted task with access to saved changes and permission to publish or merge.")
    }
}

@Composable
internal fun DeliveryContent(view: DeliveryView, dispatch: (DeliveryIntent) -> Unit) {
    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        item(key = "delivery") {
            Panel("GitHub delivery") {
                Caption("The Mac checks the accepted task and GitHub destination. Each change needs your approval.")
                view.choices.forEach { choice ->
                    OutlinedButton(
                        enabled = view.canCheck(choice),
                        modifier = Modifier.heightIn(min = 48.dp),
                        onClick = { dispatch(DeliveryIntent.Check(choice, view.id)) },
                    ) {
                        Text(if (choice == CompanionFeature.PUBLISH) "Check publication" else "Check merge")
                    }
                }
                when {
                    !view.access.online -> Caption("Reconnect to the Mac and check again.")
                    view.hold != null -> Caption(view.hold.message)
                    view.sending -> Caption("Checking the request with the Mac…")
                    view.pending != null -> Caption("Preparing review on the Mac · ${view.elapsed} of $PREPARATION_SECONDS seconds")
                }
            }
        }
        items(view.access.requests, key = { "request/" + it.key.operation }, contentType = { "request" }) { request ->
            Panel(request.key.feature.label) {
                Text(if (request.state == Outcome.APPLIED) "The Mac confirmed this change. Check again for the next step."
                    else request.label())
                Caption(request.key.operation)
                if (request.unresolved) {
                    Caption("Use Check outcome in Mobile access on the Mac. Do not repeat this request.")
                } else {
                    TextButton(enabled = !view.access.busy, onClick = { dispatch(DeliveryIntent.Dismiss(request)) }) {
                        Text("Dismiss")
                    }
                }
            }
        }
        view.review?.let { value ->
            item(key = "summary/${view.id}") { DeliverySummary(value) }
            inventory(value, view.id)
            item(key = "step/${view.id}") {
                Panel("Next step") {
                    Text(value.action.effect)
                    Button(enabled = view.access.canWrite, onClick = { dispatch(DeliveryIntent.Review(value)) }) {
                        Text(value.action.label)
                    }
                }
            }
        }
    }
    view.confirmation?.let { dialog ->
        val value = dialog.value
        val cancel = { dispatch(DeliveryIntent.Cancel(dialog)) }
        AlertDialog(
            onDismissRequest = cancel,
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
            dismissButton = { TextButton(onClick = cancel) { Text("Cancel") } },
            confirmButton = {
                Button(enabled = view.access.canWrite, onClick = { dispatch(DeliveryIntent.Confirm(dialog)) }) {
                    Text(value.action.label)
                }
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

private fun LazyListScope.inventory(value: DeliveryReview, id: String?) {
    item(key = "effective") { Section("Effective changes · ${value.changes.size} files") }
    files("effective/$id", value.changes, value.bodies)
    val series = when (value.action) {
        DeliveryAction.OPEN, DeliveryAction.MERGE -> "Published commits"
        DeliveryAction.PUSH, DeliveryAction.UPDATE -> "Outgoing commits"
    }
    item(key = "series") { Section("$series · oldest first") }
    value.commits.forEachIndexed { index, entry ->
        item(key = entry.commit, contentType = "commit") {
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
    itemsIndexed(changes, key = { index, _ -> "$group/$index" }, contentType = { _, _ -> "file" }) { _, change ->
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
