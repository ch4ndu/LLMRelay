package app.agentpane.mobile

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Button
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.unit.dp

internal fun LazyListScope.queueImpact(data: QueueImpact, busy: Boolean, canWrite: Boolean, send: (WorkIntent) -> Unit) {
    item { Capacity(data.capacity) }
    item {
        Panel("Affected tasks") {
            Text(data.effect())
            if (data.tasks.isEmpty()) Caption("No tasks currently rely on this switch.")
            if (data.more) Text("Only the first 100 tasks are shown. Review the full queue on the Mac.")
            else if (data.impact == null) Text("Check the recovery hold on the Mac.")
        }
    }
    items(data.tasks, key = { "queue-${it.task.value}" }) { member ->
        Panel(member.title) {
            Caption("Version ${member.version} · ${if (member.isolated) "Separate workspace" else "Original folder"}")
            OutlinedButton(enabled = !busy, onClick = { send(WorkIntent.Manage(member)) }) {
                Text("Manage task")
            }
        }
    }
    if (data.impact != null) item {
        Button(enabled = canWrite, onClick = { send(WorkDecision.SetQueue) }) { Text(data.action()) }
    }
}

@Composable
internal fun TaskSupervision(data: TaskControls, canWrite: Boolean, send: (WorkIntent) -> Unit) {
    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Capacity(data.capacity)
        Panel(data.title) {
            Caption(data.folder())
            Text(data.lifecycle.replace('_', ' '))
            if (data.startPending) Text("Start pending · waiting for admission")
            if (data.controlPending) Text("Control pending · refresh to check its effect")
            data.status?.let { Text("Attempt ${it.replace('_', ' ')}") }
            data.phase?.let { Caption("Phase · ${it.replace('_', ' ')}") }
            if (data.attention != "none") Caption("Attention · ${data.attention.replace('_', ' ')}")
            Caption(data.tokens?.let { "Observed Codex usage · $it tokens in current session epochs. Other usage may be missing." }
                ?: "Usage unknown")
            val attempt = data.attempt
            if (attempt != null) {
                Caption("Attempt ${attempt.value}")
                if (data.canPause) {
                    Button(enabled = canWrite, onClick = { send(WorkDecision.Pause) }) { Text("Pause after role") }
                }
                if (data.canResume) {
                    Button(enabled = canWrite, onClick = { send(WorkDecision.Resume) }) { Text("Resume task") }
                }
                if (data.needsRecovery) {
                    Text("Recovery needed. The Mac must verify that the selected session and its processes have stopped.")
                    for (item in data.recoveries) {
                        Text(item.subject())
                        Caption("Session ${item.session.value} · recovery ${item.recovery}")
                        Button(enabled = canWrite, onClick = { send(WorkDecision.Resolve(item)) }) { Text("Verify and resolve session") }
                    }
                    Caption("Use the Mac for other recovery items. Refresh after each decision.")
                } else if (!data.controlPending && !data.canPause && !data.canResume) {
                    Caption("No safe phone controls available at this step. Check the Mac.")
                }
            }
        }
    }
}
