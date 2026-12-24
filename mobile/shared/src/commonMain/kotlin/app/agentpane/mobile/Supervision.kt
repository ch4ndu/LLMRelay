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

internal fun LazyListScope.queueImpact(work: DelegationState, data: QueueImpact) {
    item { Capacity(data.capacity) }
    val paused = data.capacity.paused
    val action = if (paused) "Resume automatic queue" else "Pause automatic queue"
    val effect = if (paused) {
        "Eligible queued tasks can start automatically and incur charges, including previously authorized original-folder work. Future queued tasks follow this setting."
    } else {
        "Hold automatic starts for this project. Active work, explicit starts, Run next and task-specific grants can continue."
    }
    item {
        Panel("Affected tasks") {
            Text(effect)
            if (data.tasks.isEmpty()) Caption("No tasks currently rely on this switch.")
            if (data.more) Text("Only the first 100 tasks are shown. Review the full queue on the Mac.")
            else if (data.impact == null) Text("Check the recovery hold on the Mac.")
        }
    }
    items(data.tasks, key = { "queue-${it.task.value}" }) { member ->
        Panel(member.title) {
            Caption("Version ${member.version} · ${if (member.isolated) "Separate workspace" else "Original folder"}")
            OutlinedButton(enabled = !work.state.busy, onClick = { work.open(CompanionTarget.Task(member.task)) }) {
                Text("Manage task")
            }
        }
    }
    if (data.impact != null) item {
        Button(enabled = work.state.canWrite, onClick = {
            val affected = data.tasks.joinToString("\n") { "${it.title} · ${it.task.value}" }
            work.propose(data, WorkRequest.SetQueue(!paused, data.impact), action,
                "${data.capacity.project} · ${data.tasks.size} affected now\n$effect\n$affected")
        }) { Text(action) }
    }
}

@Composable
internal fun TaskSupervision(work: DelegationState, data: TaskControls) {
    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Capacity(data.capacity)
        Panel(data.title) {
            val folder = if (data.isolated) "Separate workspace" else "Original project folder"
            Caption(folder)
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
                    Button(enabled = work.state.canWrite, onClick = {
                        work.propose(data, WorkRequest.Pause(attempt), "Pause after role",
                            "${data.title} · ${attempt.value}\nRequest a pause at the next role boundary. Current work can continue until then.")
                    }) { Text("Pause after role") }
                }
                if (data.canResume) {
                    Button(enabled = work.state.canWrite, onClick = {
                        work.propose(data, WorkRequest.Resume(attempt), "Resume task",
                            "${data.title} · ${attempt.value}\n$folder\nRelease this pause under current approvals. Work can resume and incur charges.")
                    }) { Text("Resume task") }
                }
                if (data.needsRecovery) {
                    Text("Recovery needed. The Mac must verify that the selected session and its processes have stopped.")
                    for (item in data.recoveries) {
                        val subject = "${item.role.replace('_', ' ')} · generation ${item.generation}"
                        Text(subject)
                        Caption("Session ${item.session.value} · recovery ${item.recovery}")
                        Button(enabled = work.state.canWrite, onClick = {
                            work.propose(data, WorkRequest.Resolve(attempt, item.recovery, item.session), "Verify and resolve session",
                                "${data.title} · $subject\n$folder\nAttempt ${attempt.value}\nSession ${item.session.value}\nRecovery ${item.recovery}\nIf verified, mark this session exited and retire its access. Pending review delivery may be abandoned. Work may continue when the last hold clears and incur charges.")
                        }) { Text("Verify and resolve session") }
                    }
                    Caption("Use the Mac for other recovery items. Refresh after each decision.")
                } else if (!data.controlPending && !data.canPause && !data.canResume) {
                    Caption("No safe phone controls available at this step. Check the Mac.")
                }
            }
        }
    }
}
