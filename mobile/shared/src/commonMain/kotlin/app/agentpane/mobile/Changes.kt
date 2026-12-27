package app.agentpane.mobile

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.selection.selectable
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp

@Composable
internal fun Changes(
    screen: EvidenceView, live: EvidenceAccess, query: EvidenceQuery, page: EvidencePage,
    accept: (EvidenceIntent) -> Unit,
) {
    BoxWithConstraints(Modifier.fillMaxSize()) {
        val wide = maxWidth >= 720.dp
        Row(Modifier.fillMaxSize(), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            if (wide || query is EvidenceQuery.Files) {
                screen.files?.let { FileBrowser(screen, it, live.ready, accept, Modifier.weight(1f)) }
            }
            if (query is EvidenceQuery.Lines) {
                ChangeDetail(screen, live, query, page, accept, Modifier.weight(2f))
            } else if (wide) {
                Text("Choose a file to inspect its saved changes.", Modifier.weight(2f))
            }
        }
    }
}

@Composable
private fun FileBrowser(
    screen: EvidenceView, page: EvidencePage, ready: Boolean, accept: (EvidenceIntent) -> Unit, modifier: Modifier,
) {
    fun load(query: EvidenceQuery) = accept(EvidenceIntent.Load(query))
    val query = screen.listQuery
    LazyColumn(modifier, verticalArrangement = Arrangement.spacedBy(6.dp)) {
        item {
            Section("Saved changes")
            Caption(if (page.prior.isEmpty()) "Compared with the baseline" else "Compared with the previous review")
            EvidenceNotice(page)
            if (page.previous != null || query.prior.isNotEmpty()) {
                EvidenceButton(if (query.prior.isEmpty()) "Compare with previous review" else "Compare with baseline", ready) {
                    load(EvidenceQuery.Files(prior = if (query.prior.isEmpty()) page.previous.orEmpty() else "", search = query.search))
                }
            }
            OutlinedTextField(screen.search, { accept(EvidenceIntent.Search(it)) },
                Modifier.fillMaxWidth(), singleLine = true, label = { Text("Find a file") })
            EvidenceButton("Search files", ready && page.notice == null) {
                load(query.copy(search = screen.search, offset = 0))
            }
            if (page.hidden) Caption("Some names or links are hidden.")
            if (page.items.isEmpty() && page.notice == null) Text("No matching changes.")
        }
        itemsIndexed(page.items, key = { index, item -> item.file?.id ?: index }) { _, item ->
            val file = item.file
            val selected = file != null && (screen.query as? EvidenceQuery.Lines)?.file == file
            Column(Modifier.fillMaxWidth().selectable(selected, enabled = file != null && ready) {
                if (file != null) load(EvidenceQuery.Lines(file))
            }.background(if (selected) MaterialTheme.colorScheme.secondaryContainer else MaterialTheme.colorScheme.surface)
                .heightIn(min = 48.dp).padding(8.dp)) {
                Text(item.name.orEmpty(), style = MaterialTheme.typography.titleSmall)
                Caption("${item.status} · ${item.before} → ${item.bytes} bytes")
                if (item.permissions) Caption("File permissions changed")
                item.setup?.let { Caption("Project setup · $it") }
                PreviewNotice(item.preview)
            }
        }
        item { EvidencePaging(page, ready) { load(query.copy(offset = it)) } }
    }
}

@Composable
private fun PreviewNotice(preview: String?) {
    when (preview) {
        "text" -> Unit
        "binary" -> Caption("Binary file · No line preview")
        "too_large", "line_limit" -> Caption("Too large for a line preview")
        else -> Caption("Preview unavailable")
    }
}

@Composable
private fun ChangeDetail(
    screen: EvidenceView, live: EvidenceAccess, query: EvidenceQuery.Lines, page: EvidencePage,
    accept: (EvidenceIntent) -> Unit, modifier: Modifier,
) {
    fun load(query: EvidenceQuery) = accept(EvidenceIntent.Load(query))
    val ready = live.ready
    val editable = live.feedback && screen.editable
    LazyColumn(modifier, verticalArrangement = Arrangement.spacedBy(4.dp)) {
        item {
            EvidenceButton("All files", ready) { load(screen.listQuery) }
            Section(page.name)
            Caption("Review ${query.file.revision.take(12)}")
            Caption(if (query.file.prior.isEmpty()) "Old · Baseline   New · Saved result" else "Old · Previous review   New · Saved result")
            EvidenceNotice(page)
            PreviewNotice(page.preview)
            if (page.preview == "text") {
                if (page.lines.isEmpty()) Text("No text to display. Check file size and permissions on the Mac.")
                Row {
                    TextButton({ accept(EvidenceIntent.Split(false)) }, Modifier.weight(1f).semantics { selected = !screen.split }) {
                        Text(if (!screen.split) "✓ Unified" else "Unified")
                    }
                    TextButton({ accept(EvidenceIntent.Split(true)) }, Modifier.weight(1f).semantics { selected = screen.split }) {
                        Text(if (screen.split) "✓ Split" else "Split")
                    }
                }
                if (editable) {
                    Caption("Select an old or new line to comment. Select another line on that side in the same hunk to extend the range.")
                    screen.selected?.let { Caption("${it.label()} selected. Write your comment below the lines.") }
                    EvidenceButton("Comments on this file", ready) { load(EvidenceQuery.Comments(query.file)) }
                }
                if (page.total > 0) Caption("Rows ${page.offset + 1}–${page.offset + page.lines.size} of ${page.total}")
                page.previousChange?.let { TextButton({ load(query.copy(offset = (it - 3).coerceAtLeast(0))) }, enabled = ready) { Text("Earlier change") } }
            }
        }
        itemsIndexed(page.lines, key = { index, _ -> index + page.offset }) { index, line ->
            if (index == 0 || page.lines[index - 1].hunk != line.hunk) Section("Hunk ${line.hunk}")
            if (screen.split) {
                Row(Modifier.fillMaxWidth()) {
                    LineCell(screen.selected, line, EvidenceSide.OLD, editable && ready, accept, Modifier.weight(1f))
                    LineCell(screen.selected, line, EvidenceSide.NEW, editable && ready, accept, Modifier.weight(1f))
                }
            } else if (!line.changed) {
                LineCell(screen.selected, line, EvidenceSide.NEW, editable && ready, accept, Modifier.fillMaxWidth(), context = true)
            } else {
                if (line.old != null) LineCell(screen.selected, line, EvidenceSide.OLD, editable && ready, accept, Modifier.fillMaxWidth())
                if (line.new != null) LineCell(screen.selected, line, EvidenceSide.NEW, editable && ready, accept, Modifier.fillMaxWidth())
            }
        }
        item {
            page.nextChange?.let { TextButton({ load(query.copy(offset = (it - 3).coerceAtLeast(page.offset + 1))) }, enabled = ready) { Text("Next change") } }
            EvidencePaging(page, ready) { load(query.copy(offset = it)) }
            if (editable && screen.selected != null) CommentEditor(screen, query.file, page.name, live.canWrite, accept)
        }
    }
}

@Composable
private fun LineCell(
    range: EvidenceRange?, line: EvidenceLine, side: EvidenceSide, editable: Boolean,
    accept: (EvidenceIntent) -> Unit, modifier: Modifier, context: Boolean = false,
) {
    val old = side == EvidenceSide.OLD
    val number = if (old) line.old else line.new
    val content = if (old) line.left else line.right
    val selected = number != null && range?.side == side && range.hunk == line.hunk && number in range.first..range.last
    val colors = MaterialTheme.colorScheme
    val background = when {
        selected -> colors.primaryContainer
        number == null || !line.changed -> colors.surface
        old -> colors.errorContainer
        else -> colors.tertiaryContainer
    }
    val marker = when {
        context -> "Old ${line.old} · New $number"
        number == null -> ""
        !line.changed -> "${side.title} $number"
        old -> "− Old $number"
        else -> "+ New $number"
    }
    val canSelect = editable && number != null && content != null && content != "[Content hidden]"
    val target = if (canSelect) modifier.selectable(selected) {
        accept(EvidenceIntent.Select(line, side))
    }.heightIn(min = 48.dp) else modifier
    Column(target.background(background).padding(5.dp)) {
        if (number != null) {
            Caption(marker)
            Text(content.orEmpty(), fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
        }
    }
}
