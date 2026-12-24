package app.agentpane.mobile

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp

@Composable
internal fun DeliveryScreen(state: CompanionState) {
    val features = Destination.DELIVERY.features.filter(state::allows)
    if (state.route.target !is CompanionTarget.Task || features.isEmpty() || !state.allows(CompanionFeature.REVIEW)) {
        Panel("Delivery unavailable") {
            Text("Open an accepted task with access to saved changes and permission to publish or merge.")
        }
        return
    }
    val requests = state.operations.filter { it.key.feature in features }
    var feature by remember(state.binding) { mutableStateOf(features.first()) }
    var review by remember(state.binding) { mutableStateOf<Projection<DeliveryReview>?>(null) }
    var attempted by remember(state.binding) { mutableStateOf(false) }
    var confirm by remember(state.binding, review) { mutableStateOf(false) }
    fun refresh() {
        if (!state.online || state.busy) return
        review = null
        attempted = true
        val selected = feature
        state.read<DeliveryRequest, DeliveryReview>(selected, DeliveryRequest.Preview) {
            if (selected == feature && state.online) review = it
        }
    }
    val applied = requests.filter { it.state == Outcome.APPLIED }.map { it.key.operation }
    var refreshed by remember(state.binding) { mutableStateOf(applied) }
    LaunchedEffect(applied, state.busy, state.online) {
        if (!state.busy && state.online) {
            if (applied.any { it !in refreshed }) refresh()
            refreshed = applied
        }
    }

    val shown = review
    val value = shown?.value
    val action = value?.confirmation(feature)
    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        item {
            Panel("GitHub delivery") {
                Caption("Only accepted, verified work from a separate workspace can be sent. The Mac checks GitHub using its current account.")
                if (CompanionFeature.MERGE in features) {
                    Caption("Phone merge requires exactly WRITE access on GitHub. Accounts with MAINTAIN or ADMIN cannot merge from the phone.")
                }
                if (!state.online && !state.busy) Text("Reconnect to the Mac to check this task.")
                features.forEach { choice ->
                    OutlinedButton(enabled = state.online && !state.busy, onClick = {
                        if (choice != feature) {
                            feature = choice
                            review = null
                        }
                        refresh()
                    }) {
                        Text(if (choice == CompanionFeature.PUBLISH) "Check publication" else "Check merge")
                    }
                }
                if (state.busy) Caption("Waiting for the Mac…")
                else if (attempted && shown == null && state.online && requests.none { it.unresolved }) {
                    Caption("No current preview. Check acceptance, repository access, saved files and checks on the Mac. Then check again.")
                }
            }
        }
        items(requests, key = { "request/" + it.key.operation }) { request ->
            Panel(request.key.feature.label) {
                Text(request.label())
                Caption(request.key.operation)
                if (request.unresolved) {
                    Caption("Use Check outcome in Mobile access on the Mac. Do not repeat this request.")
                } else {
                    TextButton(enabled = !state.busy, onClick = { state.acknowledge(request) }) { Text("Dismiss") }
                }
            }
        }
        if (value != null) {
            item { DeliverySummary(value) }
            items(value.changes, key = { "file/" + it.path }) { change ->
                Panel(change.path) {
                    FileText("Before", change.before)
                    FileText("After", change.after)
                }
            }
            item {
                Panel("Next step") {
                    when {
                        value.pull?.state == PullState.MERGED -> Text("GitHub reports this pull request was merged.")
                        value.pull?.state == PullState.CLOSED -> Text("This pull request is closed.")
                        value.base != value.currentBase -> Text("The target changed. Review a new result on the Mac.")
                        !value.available -> Text("The delivery record is missing, changed or unresolved. Check Mobile access on the Mac.")
                        value.step.feature != feature -> Text("This step needs ${value.step.feature.label}. Check that permission separately.")
                        action == null -> Text("Check GitHub account access, checks, reviews and branch rules, then refresh.")
                        else -> {
                            Text(value.step.effect)
                            Button(enabled = state.canWrite, onClick = { confirm = true }) { Text(value.step.action) }
                        }
                    }
                }
            }
        }
    }
    if (confirm && shown != null && value != null && action != null) {
        AlertDialog(
            onDismissRequest = { confirm = false },
            title = { Text("${value.step.action}?") },
            text = {
                Text("${value.repo} · @${value.account}\n${value.branch} → ${value.target}\n" +
                    "${value.head.ifEmpty { value.base }}\n${value.step.effect}")
            },
            dismissButton = { TextButton(onClick = { confirm = false }) { Text("Cancel") } },
            confirmButton = {
                Button(enabled = state.canWrite, onClick = {
                    confirm = false
                    if (state.submit<DeliveryRequest>(shown, action)) {
                        review = null
                        attempted = false
                    }
                }) { Text(value.step.action) }
            },
        )
    }
}

@Composable
private fun DeliverySummary(value: DeliveryReview) {
    Panel(value.repo) {
        Text("GitHub account · @${value.account}")
        Text("${value.branch} → ${value.target}")
        Caption("Accepted snapshot · ${value.snapshot}\n${value.hash}")
        value.reviews.forEach { Caption(it) }
        Text("${value.checks.size} required Mac checks passed")
        value.checks.forEach { Caption("Passed · $it") }
        Caption("Base · ${value.base}\nCurrent target · ${value.currentBase}")
        Text(if (value.head.isEmpty() || value.head == value.base) "Proposed commit" else "One published commit")
        Text(value.title)
        if (value.head.isNotEmpty()) Caption("Branch head · ${value.head}")
        Caption("File tree · ${value.tree}")
        value.pull?.let { pull ->
            Text(pull.url)
            Text("Pull request · ${pull.state.name.lowercase()}")
            Text(if (pull.green) "GitHub checks passed" else "GitHub checks have not all passed")
            Text(if (pull.approved) "Review approved" else "Approval not confirmed")
            Text("Conflicts · ${pull.conflicts.name.lowercase()}")
        }
        Caption("All ${value.changes.size} changed files follow. Compare each full file before confirming.")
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
