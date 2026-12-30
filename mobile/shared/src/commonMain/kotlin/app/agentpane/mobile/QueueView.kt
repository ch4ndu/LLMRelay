package app.agentpane.mobile

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp

internal const val QUEUE_LIMIT = 25

internal data class QueueFilters(val group: QueueGroup? = null, val priority: Long? = null) {
    val active get() = group != null || priority != null
}

internal sealed interface MonitorIntent {
    data class Filter(val filters: QueueFilters) : MonitorIntent
    data class Open(val task: TaskInput) : MonitorIntent
    data object Next : MonitorIntent
    data object Previous : MonitorIntent
    data object Guidance : MonitorIntent
    data object Permissions : MonitorIntent
}

internal val Page.nextOffset: Int?
    get() = (offset + tasks.size).takeIf { tasks.isNotEmpty() && it < total }

internal val Page.previousOffset: Int?
    get() = if (offset == 0) null else if (tasks.isEmpty()) 0 else (offset - QUEUE_LIMIT).coerceAtLeast(0)

internal fun QueueGroup.label() = when (this) {
    QueueGroup.RUNNING -> "Running"
    QueueGroup.NEEDS -> "Needs you"
    QueueGroup.WAITING -> "Waiting"
    QueueGroup.DONE -> "Done"
}

internal fun Snapshot.queueSummary(online: Boolean): String {
    if (!online || Feature.MONITOR !in features) return "Task counts unconfirmed"
    val needs = page.needsCount
    val count = if (selection.filters.active) {
        val scope = if (selection.needs) needs else page.scopedTotal ?: return "Task counts unconfirmed"
        "${page.total} of $scope"
    } else page.total.toString()
    if (selection.needs) return if (selection.filters.active) "Showing $count" else "Needs you · $count"
    val tasks = if (count == "1") "1 task" else "$count tasks"
    return if (needs == 1) "$tasks · 1 needs you" else "$tasks · $needs need you"
}

@Composable
internal fun QueueFilterButton(selection: Selection, busy: Boolean, apply: (QueueFilters) -> Unit) {
    val filters = selection.filters
    var editing by remember(selection) { mutableStateOf(false) }
    val priority = filters.priority?.toString() ?: "Any"
    OutlinedButton(
        enabled = !busy,
        onClick = { editing = true },
        modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
    ) {
        Text(if (selection.needs) "Filter by priority · $priority"
            else "Filter · Status ${filters.group?.label() ?: "All"} · Priority $priority")
    }
    if (filters.active) {
        TextButton(enabled = !busy, onClick = { apply(QueueFilters()) }) { Text("Clear filters") }
    }
    if (!editing) return
    var group by remember(filters) { mutableStateOf(filters.group) }
    var number by remember(filters) { mutableStateOf(filters.priority?.toString().orEmpty()) }
    val value = number.trim().toLongOrNull()
    val invalid = number.isNotBlank() && value == null
    AlertDialog(
        onDismissRequest = { editing = false },
        title = { Text("Filter tasks") },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                if (!selection.needs) {
                    Section("Status")
                    Column(Modifier.selectableGroup()) {
                        for (choice in listOf<QueueGroup?>(null) + QueueGroup.entries) {
                            val selected = group == choice
                            Row(
                                Modifier.fillMaxWidth().heightIn(min = 48.dp)
                                    .selectable(selected, role = Role.RadioButton) { group = choice },
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(12.dp),
                            ) {
                                RadioButton(selected, onClick = null)
                                Text(choice?.label() ?: "All statuses")
                            }
                        }
                    }
                }
                OutlinedTextField(
                    number, { number = it }, label = { Text("Priority") },
                    singleLine = true, isError = invalid, modifier = Modifier.fillMaxWidth(),
                )
                Caption(if (invalid) "Enter a whole number from ${Long.MIN_VALUE} to ${Long.MAX_VALUE}."
                    else "Leave blank for any priority.")
            }
        },
        confirmButton = {
            Button(enabled = !busy && !invalid, onClick = {
                editing = false
                apply(QueueFilters(group, value))
            }) { Text("Apply") }
        },
        dismissButton = { TextButton(onClick = { editing = false }) { Text("Cancel") } },
    )
}
