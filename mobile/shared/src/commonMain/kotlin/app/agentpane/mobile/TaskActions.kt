package app.agentpane.mobile

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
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
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextDirection
import androidx.compose.ui.unit.dp

internal fun Kind.label() = when (this) {
    Kind.GUIDE -> "Guidance"
    Kind.REPLY -> "Reply"
    Kind.EDIT -> "Edit"
    Kind.CANCEL -> "Cancellation"
    Kind.DECIDE -> "Tool decision"
}

internal fun Delivery.label(reason: Reason? = null): String {
    val state = when (this) {
        Delivery.QUEUED -> "Queued"
        Delivery.WRITTEN -> "Written"
        Delivery.SUBMITTED -> "Submitted"
        Delivery.ACKNOWLEDGED -> "Acknowledged"
        Delivery.UNCERTAIN -> "Delivery uncertain"
        Delivery.CANCELLED -> "Cancelled"
        Delivery.RECORDED -> "Recorded · delivery pending"
        Delivery.DELIVERED -> "Delivered"
        Delivery.REFUSED -> "Refused"
        Delivery.UNKNOWN -> "Status unknown"
    }
    return state + when (reason) {
        Reason.WATCH -> " · Open Watch on the Mac"
        Reason.ENDED -> " · Session ended"
        Reason.REPLACED -> " · Request replaced"
        Reason.DISCONNECTED -> " · Connection lost"
        Reason.HELD -> " · On hold"
        Reason.UNKNOWN -> " · Check the Mac"
        null -> ""
    }
}

private fun Permission.matches(other: Permission) =
    target == other.target && command == other.command && workspace == other.workspace &&
        provider == other.provider && role == other.role && createdAt == other.createdAt

private fun Detail.canGuide() = manager != null && when (summary.wait) {
    Wait.QUESTION -> question != null
    // A pending human approval can coexist with a running, eligible Manager.
    null, Wait.PERMISSION, Wait.BLOCKED -> true
    Wait.WATCH, Wait.UNKNOWN -> false
}

private fun Message.canEdit() = editable && state == Delivery.QUEUED && reason == null

internal class Review(
    val epoch: Long,
    private val original: Snapshot,
    val kind: Kind,
    private val text: String = "",
    private val message: Message? = null,
    val permission: Permission? = null,
    val decision: Decision? = null,
) {
    private val before = requireNotNull(original.detail)

    fun revalidate(current: Snapshot): Change? {
        val detail = current.detail ?: return null
        val task = detail.summary
        if (original.selection.task != current.selection.task ||
            task.project != before.summary.project || task.task != before.summary.task ||
            task.attempt != before.summary.attempt || task.title != before.summary.title ||
            current.project(task) != original.project(before.summary) || task.wait == Wait.UNKNOWN ||
            Feature.MONITOR !in current.features
        ) return null
        if (kind == Kind.DECIDE) {
            if (Feature.PERMISSION !in current.features || permission == null || decision == null ||
                before.permissions.none { permission.matches(it) } ||
                detail.permissions.none { permission.matches(it) }
            ) return null
            return Change.Decide(permission.target, decision)
        }
        val manager = detail.manager ?: return null
        if (Feature.GUIDANCE !in current.features || !detail.canGuide() || manager != before.manager ||
            detail.question != before.question || detail.questionText != before.questionText
        ) return null
        if (kind != Kind.CANCEL && (text.isBlank() || text.encodeToByteArray().size > 8192)) return null
        return when (kind) {
            Kind.GUIDE -> if (detail.question == null) Change.Guide(manager, text) else null
            Kind.REPLY -> detail.question?.let { Change.Reply(manager, it, text) }
            Kind.EDIT, Kind.CANCEL -> {
                if (message == null || !message.canEdit() || message !in detail.guidance) return null
                if (kind == Kind.EDIT) Change.Edit(manager, message.guidance, message.revision, text)
                else Change.Cancel(manager, message.guidance, message.revision)
            }
            Kind.DECIDE -> null
        }
    }

    fun action(change: Change, id: String) =
        Action(Operation(id, before.summary.project, before.summary.task, kind), change)
}

@Composable
internal fun Guidance(state: MobileState, snapshot: Snapshot, detail: Detail) {
    val manager = detail.manager
    val epoch = state.epoch
    val allowed = Feature.GUIDANCE in snapshot.features && detail.canGuide()
    var editing by remember(epoch) { mutableStateOf<Message?>(null) }
    val message = editing
    val available = message == null || (message in detail.guidance && message.canEdit())
    TaskHeading(snapshot, detail.summary)
    detail.questionText?.let {
        Panel("Manager asks") { Text(it, style = MaterialTheme.typography.titleMedium) }
    }
    if (allowed && manager != null && available) {
        val kind = when {
            message != null -> Kind.EDIT
            detail.question != null -> Kind.REPLY
            else -> Kind.GUIDE
        }
        var draft by remember(message, manager, detail.question, detail.questionText, epoch) {
            mutableStateOf(message?.text.orEmpty())
        }
        val valid = draft.isNotBlank() && draft.encodeToByteArray().size <= 8192
        Panel("To Manager · generation ${manager.generation}") {
            Caption("Session ${manager.session.value} · Sending may use provider credits.")
            OutlinedTextField(
                value = draft,
                onValueChange = { draft = it },
                enabled = state.online,
                label = { Text(if (kind == Kind.REPLY) "Your answer" else "Guidance") },
                minLines = 3,
                maxLines = 8,
                keyboardOptions = KeyboardOptions(autoCorrectEnabled = false, imeAction = ImeAction.Default),
                modifier = Modifier.fillMaxWidth(),
            )
            if (draft.isNotBlank() && !valid) Text("Shorten this message to 8,192 bytes.")
            Button(
                enabled = state.canAct && valid && draft != message?.text,
                onClick = {
                    state.submit(Review(epoch, snapshot, kind, draft, message))
                },
            ) {
                Text(when (kind) {
                    Kind.EDIT -> "Save changes"
                    Kind.REPLY -> "Send reply"
                    else -> "Send guidance"
                })
            }
        }
    } else {
        Text(when {
            !available -> "This message changed or the Manager has reserved it."
            Feature.GUIDANCE !in snapshot.features -> "Guidance is off. Check Mobile access on the Mac."
            detail.summary.wait == Wait.QUESTION -> "Check the answer status below. Use Watch on the Mac for any further input."
            else -> "Use Watch on the Mac. This Manager cannot receive guidance from your phone."
        })
    }
    if (message != null) TextButton(onClick = { editing = null }) { Text("Stop editing") }
    Section("From this phone")
    if (detail.guidance.isEmpty()) Caption("No recent messages for this task.")
    for (entry in detail.guidance) {
        Panel(entry.state.label(entry.reason)) {
            Text(entry.text)
            Caption("Revision ${entry.revision} · ${age(entry.updatedAt, state.now)}")
            if (allowed && entry.canEdit()) {
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedButton(enabled = state.canAct, onClick = { editing = entry }) { Text("Edit") }
                    TextButton(
                        enabled = state.canAct,
                        onClick = { state.submit(Review(epoch, snapshot, Kind.CANCEL, message = entry)) },
                    ) { Text("Cancel message") }
                }
            }
        }
    }
}

private fun Decision.title() = if (this == Decision.ALLOW_ONCE) "Allow once" else "Deny"

@Composable
private fun Command(permission: Permission, now: Long) {
    Caption("${permission.provider} · ${permission.role} · ${age(permission.createdAt, now)}")
    Caption("Workspace")
    Text(permission.workspace, fontFamily = FontFamily.Monospace)
    Caption("Command")
    Text(
        permission.command,
        style = MaterialTheme.typography.bodyMedium.copy(fontFamily = FontFamily.Monospace, textDirection = TextDirection.Ltr),
    )
}

@Composable
internal fun Permissions(state: MobileState, snapshot: Snapshot, detail: Detail) {
    val epoch = state.epoch
    var confirming by remember(epoch) { mutableStateOf<Review?>(null) }
    TaskHeading(snapshot, detail.summary)
    if (Feature.PERMISSION !in snapshot.features) {
        Text("Tool decisions are off. Check Mobile access on the Mac.")
    } else if (detail.permissions.isEmpty()) {
        Text("No actionable requests here. Check Watch on the Mac for terminal requests.")
    }
    for (permission in detail.permissions) {
        Panel("One tool request") {
            Command(permission, state.now)
            for (decision in Decision.entries) {
                OutlinedButton(
                    onClick = {
                        confirming = Review(epoch, snapshot, Kind.DECIDE, permission = permission, decision = decision)
                    },
                    enabled = state.canAct && detail.summary.wait != Wait.UNKNOWN,
                    modifier = Modifier.fillMaxWidth(),
                ) { Text(decision.title()) }
            }
        }
    }
    val review = confirming ?: return
    var expired by remember(review) { mutableStateOf(false) }
    val valid = !expired && state.online && review.revalidate(snapshot) != null
    LaunchedEffect(valid) { if (!valid) expired = true }
    val title = requireNotNull(review.decision).title()
    AlertDialog(
        onDismissRequest = { confirming = null },
        title = { Text(if (valid) "$title?" else "Review again") },
        text = {
            Column(
                Modifier.verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                if (valid) {
                    TaskHeading(snapshot, detail.summary)
                    Command(requireNotNull(review.permission), state.now)
                    Text("This decision applies only to this request. No rule will be saved.")
                } else Text("This request changed or the Mac is unavailable.")
            }
        },
        confirmButton = {
            Button(
                enabled = valid && state.canAct,
                onClick = {
                    confirming = null
                    state.submit(review)
                },
            ) { Text(title) }
        },
        dismissButton = { TextButton(onClick = { confirming = null }) { Text("Go back") } },
    )
}
