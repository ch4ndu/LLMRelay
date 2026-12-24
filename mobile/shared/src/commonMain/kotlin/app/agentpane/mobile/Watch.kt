package app.agentpane.mobile

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.delay

@Composable
internal fun Watch(screen: EvidenceState, query: EvidenceQuery, page: EvidencePage) {
    if (query is EvidenceQuery.Watch && screen.follows(query.role, page.after)) {
        LaunchedEffect(screen, query.role, page.after) {
            followWatch(
                active = { screen.follows(query.role, page.after) },
                ready = { screen.ready && !screen.updating },
                wait = { delay(it) },
            ) {
                screen.load(query.copy(after = page.after, recent = false), follow = true)
            }
        }
    }
    LazyColumn(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        item {
            Section("Confirmed task progress")
            Text(page.progress?.replace('_', ' ')?.replace('.', ' ') ?: "No confirmed progress available")
            page.at?.let { Caption(age(it, nowMillis())) }
            page.activity.forEach { Caption("${it.label} · ${it.count} · ${age(it.at, nowMillis())}") }
        }
        if (query is EvidenceQuery.Watch) {
            item {
                EvidenceButton("Choose another role", screen.ready) { screen.load(EvidenceQuery.Roles) }
                Section(page.name.replace('_', ' '))
                EvidenceButton(if (screen.paused) "Resume display" else "Pause display") { screen.pause() }
                Caption("Pausing stops display updates only. The task continues on the Mac.")
                if (screen.updating && screen.ready) Text("Updates stopped. Refresh or select the role again.")
                EvidenceButton("Earliest retained excerpt", screen.ready && !screen.paused) {
                    screen.load(EvidenceQuery.Watch(query.role, recent = false))
                }
                EvidenceButton("Recent output", screen.ready && !screen.paused) { screen.load(EvidenceQuery.Watch(query.role)) }
                EvidenceNotice(page)
                if (page.more) {
                    EvidenceButton("Next excerpt", screen.ready && !screen.paused) { screen.load(query.copy(after = page.after, recent = false)) }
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
                if (page.items.isEmpty()) Text("No active roles available to watch.")
            }
            itemsIndexed(page.items, key = { index, role -> role.id ?: index.toString() }) { index, role ->
                val id = role.id
                EvidenceButton("${index + 1} · ${role.label.replace('_', ' ')} · ${role.status}", screen.ready && id != null) {
                    if (id != null) screen.load(EvidenceQuery.Watch(id))
                }
            }
        }
    }
}
