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
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.key
import androidx.compose.runtime.remember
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

@Composable
internal fun Guidance(state: MobileState, snapshot: Snapshot, detail: Detail) {
    val allowed = Feature.GUIDANCE in snapshot.features && detail.canGuide()
    val editor = remember(state, state.epoch, snapshot.selection.task, allowed, detail.manager,
        detail.question, detail.questionText) { taskActions(state, Screen.GUIDE) }
    DisposableEffect(editor) { onDispose(editor::close) }
    val busy = state.busy
    SideEffect { editor.reconcile(busy) }
    val view = editor.view
    GuidanceContent(snapshot, detail, allowed, view, state.now, state.online, state.taskActionPending, state.canAct) {
        editor.accept(view, snapshot, it)
    }
}

@Composable
private fun GuidanceContent(
    snapshot: Snapshot,
    detail: Detail,
    allowed: Boolean,
    view: TaskActionView,
    now: Long,
    online: Boolean,
    pending: Boolean,
    canAct: Boolean,
    accept: (TaskIntent) -> Unit,
) {
    val manager = detail.manager
    val message = view.editing
    val available = message == null || (!view.expired && detail.canEdit(message))
    TaskHeading(snapshot, detail.summary)
    if (online) detail.questionText?.let {
        Panel("Manager asks") { Text(it, style = MaterialTheme.typography.titleMedium) }
    }
    if (detail.question != null && (!online || pending)) {
        Text(if (online) "Check request status before replying again." else "Refresh to check the current question.")
    } else if (allowed && manager != null && available) {
        val kind = view.kind(detail)
        val draft = view.draft
        val valid = view.valid
        Panel("To Manager · generation ${manager.generation}") {
            Caption("Session ${manager.session.value} · Sending may use provider credits.")
            OutlinedTextField(
                value = draft,
                onValueChange = { accept(TaskIntent.Type(it)) },
                enabled = online && !view.sending,
                label = { Text(if (kind == Kind.REPLY) "Your answer" else "Guidance") },
                minLines = 3,
                maxLines = 8,
                keyboardOptions = KeyboardOptions(autoCorrectEnabled = false, imeAction = ImeAction.Default),
                modifier = Modifier.fillMaxWidth(),
            )
            if (draft.isNotBlank() && !valid) Text("Shorten this message to 8,192 bytes.")
            Button(
                enabled = canAct && !view.sending && valid && draft != message?.text,
                onClick = { accept(TaskIntent.Send) },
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
    if (message != null) {
        TextButton(enabled = !view.sending, onClick = { accept(TaskIntent.StopEditing) }) { Text("Stop editing") }
    }
    Section("From this phone")
    if (detail.guidance.isEmpty()) Caption("No recent messages for this task.")
    for (entry in detail.guidance) {
        Panel(entry.state.label(entry.reason)) {
            Text(entry.text)
            Caption("Revision ${entry.revision} · ${age(entry.updatedAt, now)}")
            if (allowed && detail.canEdit(entry)) {
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedButton(
                        enabled = canAct && !view.sending,
                        onClick = { accept(TaskIntent.Edit(entry)) },
                    ) { Text("Edit") }
                    TextButton(
                        enabled = canAct && !view.sending,
                        onClick = { accept(TaskIntent.Cancel(entry)) },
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
    if (permission.denyOnly) Text("This task uses the original project folder. You can only deny this request.")
}

@Composable
internal fun Permissions(state: MobileState, snapshot: Snapshot, detail: Detail) {
    val editor = remember(state, state.epoch, snapshot.selection.task) { taskActions(state, Screen.TOOLS) }
    DisposableEffect(editor) { onDispose(editor::close) }
    val busy = state.busy
    SideEffect { editor.reconcile(busy) }
    val view = editor.view
    val valid = !view.expired && state.online && view.confirming?.revalidate(snapshot) != null
    PermissionsContent(snapshot, detail, view, valid, state.now, state.online, state.canAct) {
        editor.accept(view, snapshot, it)
    }
}

@Composable
private fun PermissionsContent(
    snapshot: Snapshot,
    detail: Detail,
    view: TaskActionView,
    valid: Boolean,
    now: Long,
    online: Boolean,
    canAct: Boolean,
    accept: (TaskIntent) -> Unit,
) {
    TaskHeading(snapshot, detail.summary)
    if (!online) {
        Text("Refresh to check task permissions.")
        return
    }
    if (Feature.PERMISSION !in snapshot.features) {
        Text("Tool decisions are off. Check Mobile access on the Mac.")
        return
    }
    if (detail.permissions.isEmpty()) {
        Text("No actionable requests here. Check Watch on the Mac for terminal requests.")
    }
    for ((index, permission) in detail.permissions.withIndex()) {
        key(permission.target) {
            Panel("Request ${index + 1} · ${permission.role}") {
                Caption("${permission.provider} · ${age(permission.createdAt, now)}")
                Text("Check the command and workspace before confirming.")
                for (decision in permission.decisions) {
                    OutlinedButton(
                        onClick = { accept(TaskIntent.Decide(permission, decision)) },
                        enabled = canAct && !view.sending && detail.summary.wait != Wait.UNKNOWN,
                        modifier = Modifier.fillMaxWidth(),
                    ) { Text("Review · ${decision.title()}") }
                }
            }
        }
    }
    val review = view.confirming ?: return
    val title = requireNotNull(review.decision).title()
    AlertDialog(
        onDismissRequest = { accept(TaskIntent.Back) },
        title = { Text(if (valid) "$title?" else "Review again") },
        text = {
            Column(
                Modifier.verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                if (valid) {
                    TaskHeading(snapshot, detail.summary)
                    Command(requireNotNull(review.permission), now)
                    Text("This decision applies only to this request. No rule will be saved.")
                    Text("Check the command outcome on the Mac.")
                } else Text("This request changed or the Mac is unavailable.")
            }
        },
        confirmButton = {
            Button(
                enabled = valid && canAct,
                onClick = { accept(TaskIntent.Confirm) },
            ) { Text(title) }
        },
        dismissButton = { TextButton(onClick = { accept(TaskIntent.Back) }) { Text("Go back") } },
    )
}
