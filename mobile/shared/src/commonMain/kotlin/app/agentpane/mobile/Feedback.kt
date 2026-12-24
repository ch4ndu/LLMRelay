package app.agentpane.mobile

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp

@Composable
internal fun CommentEditor(screen: EvidenceState, name: String) {
    val range = screen.selected ?: return
    Panel(range.label()) {
        OutlinedTextField(screen.draft, { if (it.encodeToByteArray().size <= 2048) screen.draft = it },
            Modifier.fillMaxWidth(), label = { Text("Task comment") }, minLines = 2, maxLines = 6)
        Caption("Keep credentials and private paths out of comments. Only visible lines can be selected.")
        EvidenceButton("Review comment", screen.owner.canWrite && screen.draft.isNotBlank()) { screen.confirming = true }
        TextButton({ screen.clearDraft() }) { Text("Clear selection and draft") }
    }
    if (screen.confirming) {
        AlertDialog(
            onDismissRequest = { screen.confirming = false },
            title = { Text("Save this task comment?") },
            text = {
                Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(name)
                    screen.lineQuery?.let { Caption("Review ${it.file.revision.take(12)}") }
                    Text(range.label())
                    Caption(if (screen.lineQuery?.file?.prior.isNullOrEmpty()) "Compared with baseline" else "Compared with previous review")
                    Text(screen.draft)
                    Text("The Mac will save this comment with this review. It will not send instructions or change task progress.")
                }
            },
            confirmButton = {
                TextButton({ screen.send() }, enabled = screen.owner.canWrite) { Text("Save comment") }
            },
            dismissButton = { TextButton({ screen.confirming = false }) { Text("Edit") } },
        )
    }
}

@Composable
internal fun FeedbackHistory(screen: EvidenceState, query: EvidenceQuery.Comments, page: EvidencePage) {
    LazyColumn(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        item {
            EvidenceButton("Back to changes", screen.ready) { screen.load(screen.lineQuery ?: EvidenceQuery.Lines(query.file)) }
            Section(page.name)
            Caption("Review ${query.file.revision.take(12)}")
            Caption("Comments on this comparison only")
            if (page.items.isEmpty()) Text("No comments on this file.")
        }
        itemsIndexed(page.items, key = { index, _ -> index + page.offset }) { _, comment ->
            Panel(comment.range?.label() ?: "Comment") {
                Text(comment.text)
                comment.at?.let { Caption(age(it, nowMillis())) }
            }
        }
        item { EvidencePaging(page, screen.ready) { screen.load(query.copy(offset = it)) } }
    }
}

@Composable
internal fun FeedbackReceipt(state: CompanionState, item: SavedOperation) {
    Column {
        Text(item.label())
        Caption("Comment request ${item.key.operation}")
        if (!item.unresolved) {
            TextButton({ state.acknowledge(item) }, enabled = !state.busy) { Text("Dismiss result") }
        }
    }
}
