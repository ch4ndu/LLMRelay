package app.agentpane.mobile

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.key
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp

@Composable
internal fun EvidenceContent(
    screen: EvidenceView,
    live: EvidenceAccess,
    now: Long,
    accept: (EvidenceIntent) -> Unit,
) {
    val query = screen.query
    val page = screen.page
    val ready = live.ready && screen.pendingKey == null
    val load: (EvidenceQuery) -> Unit = { accept(EvidenceIntent.Load(it)) }
    Column(Modifier.fillMaxSize().padding(horizontal = 12.dp)) {
        if (query == null) {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                if (live.review) {
                    EvidenceButton("Reports", ready) { load(EvidenceQuery.Reports()) }
                    EvidenceButton("Requirements and checks", ready) { load(EvidenceQuery.Checks()) }
                    EvidenceButton("Saved changes", ready) { load(EvidenceQuery.Files()) }
                    Caption(if (live.feedback) "Open a text change to leave a line comment." else "Line comments require feedback access.")
                } else {
                    Caption("Reports, changes and comments require review access on the Mac.")
                }
                if (live.output) EvidenceButton("Watch", ready) { load(EvidenceQuery.Roles) }
                else Caption("Watch requires agent output access on the Mac.")
                live.operations.forEach { FeedbackReceipt(it, !live.busy, accept) }
            }
            return@Column
        }
        Row(Modifier.fillMaxWidth()) {
            TextButton(onClick = { accept(EvidenceIntent.Close) }, modifier = Modifier.weight(1f)) { Text("Inspect work") }
            TextButton(onClick = {
                load(if (query is EvidenceQuery.Files) EvidenceQuery.Files(search = query.search) else query)
            }, enabled = ready && !screen.paused, modifier = Modifier.weight(1f)) { Text("Refresh") }
        }
        if (query is EvidenceQuery.Lines || query is EvidenceQuery.Comments) {
            val key = screen.pendingKey ?: screen.receiptKey
            live.operations.singleOrNull { it.key == key }?.let {
                FeedbackReceipt(it, !live.busy && screen.pendingKey == null, accept)
            }
        }
        if (page == null || screen.pendingKey != null) {
            Text(when {
                live.busy -> "Waiting for the Mac…"
                screen.pendingKey != null -> "Check request status before trying again."
                else -> "This view could not be read. Refresh or reopen it from Inspect work."
            })
            return@Column
        }
        key(if (query is EvidenceQuery.Watch) query.role else query) {
            when (query) {
                is EvidenceQuery.Files, is EvidenceQuery.Lines -> Changes(screen, live, query, page, accept)
                is EvidenceQuery.Watch, EvidenceQuery.Roles -> Watch(query, page, ready, screen.paused, screen.updating, now, load) {
                    accept(EvidenceIntent.Pause)
                }
                is EvidenceQuery.Comments -> FeedbackHistory(screen.lineQuery, query, page, ready, now, load)
                is EvidenceQuery.Reports, is EvidenceQuery.Document, is EvidenceQuery.Checks ->
                    Reports(screen.reports, query, page, ready, now, load)
                is EvidenceQuery.Comment -> Unit
            }
        }
    }
}

@Composable
internal fun EvidenceButton(label: String, enabled: Boolean = true, action: () -> Unit) {
    OutlinedButton(onClick = action, enabled = enabled, modifier = Modifier.fillMaxWidth()) { Text(label) }
}

@Composable
internal fun EvidenceNotice(page: EvidencePage) {
    if (page.stale) Text("This is earlier evidence. It may no longer describe the current result.")
    when (page.notice) {
        null -> Unit
        "missing" -> Text("No saved result is available for this attempt.")
        "restricted" -> Text("This content is hidden. Review the attachment on the Mac.")
        "too_large" -> Text("This attachment is too large. Open it on the Mac.")
        "stale" -> Text("This report changed. Reopen Reports.")
        else -> Text("The saved content is unavailable. Refresh or check the Mac.")
    }
}

@Composable
internal fun EvidencePaging(page: EvidencePage, ready: Boolean, move: (Int) -> Unit) {
    if (page.offset > 0 || page.more) {
        Row(Modifier.fillMaxWidth()) {
            TextButton({ move((page.offset - 16).coerceAtLeast(0)) }, Modifier.weight(1f), enabled = ready && page.offset > 0) {
                Text("Previous")
            }
            TextButton({ move(page.offset + 16) }, Modifier.weight(1f), enabled = ready && page.more) { Text("Next") }
        }
    }
}

@Composable
private fun Reports(
    reports: EvidenceQuery.Reports, query: EvidenceQuery, page: EvidencePage,
    ready: Boolean, now: Long, load: (EvidenceQuery) -> Unit,
) {
    LazyColumn(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        item {
            when (query) {
                is EvidenceQuery.Document -> {
                    EvidenceButton("Back to reports", ready) { load(reports) }
                    Section(page.name)
                    Caption("Saved text only. Links and images are disabled.")
                }
                is EvidenceQuery.Checks -> {
                    Section("Requirements and checks")
                    Caption("Reported results and Mac checks are separate. A check covers only its listed requirements.")
                    if (page.waived) Text("The checks gate was waived. Skipped checks did not pass.")
                }
                else -> Section("Role reports · Latest attempt")
            }
            EvidenceNotice(page)
            if (page.notice == null && page.items.isEmpty()) Text("No saved entries.")
        }
        itemsIndexed(page.items, key = { index, _ -> index + page.offset }) { _, item ->
            if (query is EvidenceQuery.Document) Text(item.text.ifEmpty { " " })
            else Panel(item.label.replace('_', ' ')) {
                Text(item.status.replace('_', ' '))
                if (item.stale) Caption("Earlier evidence · May have been replaced")
                item.at?.let { Caption(age(it, now)) }
                item.selection?.let { Caption("Check selection $it") }
                item.required?.let { Caption(if (it) "Required" else "Optional") }
                item.code?.let { Caption("Exit code $it") }
                if (item.check) Caption(if (item.text == "[]") "No coverage listed" else "Coverage · ${item.text}")
                else if (item.text.isNotEmpty()) Text(item.text)
                item.evidence?.let {
                    Caption("Reported evidence · Excerpt")
                    Text(it)
                }
                if (item.partial) Caption("More details are available on the Mac.")
                item.name?.let { name ->
                    Caption(name)
                    item.bytes?.let { Caption("$it bytes") }
                    if (item.id != null && item.digest != null) {
                        EvidenceButton("Open attachment", ready) { load(EvidenceQuery.Document(item.id, item.digest)) }
                    }
                }
            }
        }
        item {
            EvidencePaging(page, ready) { offset ->
                when (query) {
                    is EvidenceQuery.Document -> load(query.copy(offset = offset))
                    is EvidenceQuery.Reports -> load(query.copy(offset = offset))
                    is EvidenceQuery.Checks -> load(query.copy(offset = offset))
                    else -> Unit
                }
            }
        }
    }
}
