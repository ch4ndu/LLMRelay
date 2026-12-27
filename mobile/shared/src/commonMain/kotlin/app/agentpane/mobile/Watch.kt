package app.agentpane.mobile

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp

@Composable
internal fun Watch(
    query: EvidenceQuery, page: EvidencePage, ready: Boolean, paused: Boolean, updating: Boolean,
    now: Long, load: (EvidenceQuery) -> Unit, pause: () -> Unit,
) {
    LazyColumn(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        item {
            Section("Confirmed task progress")
            Text(page.progress?.replace('_', ' ')?.replace('.', ' ') ?: "No confirmed progress available")
            page.at?.let { Caption(age(it, now)) }
            page.activity.forEach { Caption("${it.label} · ${it.count} · ${age(it.at, now)}") }
        }
        if (query is EvidenceQuery.Watch) {
            item {
                EvidenceButton("Choose another role", ready) { load(EvidenceQuery.Roles) }
                Section(page.name.replace('_', ' '))
                EvidenceButton(if (paused) "Resume display" else "Pause display") { pause() }
                Caption("Pausing stops display updates only. The task continues on the Mac.")
                if (updating && ready) Text("Updates stopped. Refresh or select the role again.")
                EvidenceButton("Earliest retained excerpt", ready && !paused) {
                    load(EvidenceQuery.Watch(query.role, recent = false))
                }
                EvidenceButton("Recent output", ready && !paused) { load(EvidenceQuery.Watch(query.role)) }
                EvidenceNotice(page)
                if (page.more) {
                    EvidenceButton("Next excerpt", ready && !paused) { load(query.copy(after = page.after, recent = false)) }
                }
                if (page.gap) Text("Some output is missing or hidden.")
                if (page.notice == null) {
                    Caption("Read-only excerpt · Output does not confirm progress")
                    Text(page.text.ifBlank { "No visible output in this excerpt." })
                }
            }
        } else {
            item {
                Section("Active roles")
                EvidenceNotice(page)
                if (page.notice == null && page.items.isEmpty()) Text("No active roles available to watch.")
            }
            itemsIndexed(page.items, key = { index, role -> role.id ?: index }) { index, role ->
                val id = role.id
                EvidenceButton("${index + 1} · ${role.label.replace('_', ' ')} · ${role.status}", ready && id != null) {
                    if (id != null) load(EvidenceQuery.Watch(id))
                }
            }
        }
    }
}
