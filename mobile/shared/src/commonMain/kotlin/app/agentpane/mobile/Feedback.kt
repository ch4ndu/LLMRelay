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
internal fun CommentEditor(
    screen: EvidenceView, file: EvidenceFile, name: String, canWrite: Boolean, accept: (EvidenceIntent) -> Unit,
) {
    val range = screen.selected ?: return
    Panel(range.label()) {
        OutlinedTextField(screen.draft, { accept(EvidenceIntent.Edit(it)) },
            Modifier.fillMaxWidth(), label = { Text("Task comment") }, minLines = 2, maxLines = 6)
        Caption("Keep credentials and private paths out of comments. Only visible lines can be selected.")
        EvidenceButton("Review comment", canWrite && screen.draft.isNotBlank()) { accept(EvidenceIntent.Review) }
        TextButton({ accept(EvidenceIntent.Clear) }) { Text("Clear selection and draft") }
    }
    if (screen.confirming) {
        AlertDialog(
            onDismissRequest = { accept(EvidenceIntent.Cancel) },
            title = { Text("Save this task comment?") },
            text = {
                Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(name)
                    Caption("Review ${file.revision.take(12)}")
                    Text(range.label())
                    Caption(if (file.prior.isEmpty()) "Compared with baseline" else "Compared with previous review")
                    Text(screen.draft)
                    Text("The Mac will save this comment with this review. It will not send instructions or change task progress.")
                }
            },
            confirmButton = {
                TextButton({ accept(EvidenceIntent.Save) }, enabled = canWrite) { Text("Save comment") }
            },
            dismissButton = { TextButton({ accept(EvidenceIntent.Cancel) }) { Text("Edit") } },
        )
    }
}

@Composable
internal fun FeedbackHistory(
    lines: EvidenceQuery.Lines?, query: EvidenceQuery.Comments, page: EvidencePage,
    ready: Boolean, now: Long, load: (EvidenceQuery) -> Unit,
) {
    LazyColumn(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        item {
            EvidenceButton("Back to changes", ready) { load(lines ?: EvidenceQuery.Lines(query.file)) }
            Section(page.name)
            Caption("Review ${query.file.revision.take(12)}")
            Caption("Comments on this comparison only")
            EvidenceNotice(page)
            if (page.notice == null && page.items.isEmpty()) Text("No comments on this file.")
        }
        itemsIndexed(page.items, key = { index, _ -> index + page.offset }) { _, comment ->
            Panel(comment.range?.label() ?: "Comment") {
                Text(comment.text)
                comment.at?.let { Caption(age(it, now)) }
            }
        }
        item { EvidencePaging(page, ready) { load(query.copy(offset = it)) } }
    }
}

@Composable
internal fun FeedbackReceipt(item: SavedOperation, enabled: Boolean, accept: (EvidenceIntent) -> Unit) {
    Column {
        Text(item.label())
        Caption("Comment request ${item.key.operation}")
        if (!item.unresolved) {
            TextButton({ accept(EvidenceIntent.Dismiss(item)) }, enabled = enabled) { Text("Dismiss result") }
        }
    }
}
