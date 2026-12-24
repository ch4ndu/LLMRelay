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
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp

@Composable
internal fun Changes(screen: EvidenceState, query: EvidenceQuery, page: EvidencePage) {
    BoxWithConstraints(Modifier.fillMaxSize()) {
        val wide = maxWidth >= 720.dp
        Row(Modifier.fillMaxSize(), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            if (wide || query is EvidenceQuery.Files) {
                screen.files?.let { FileBrowser(screen, it, Modifier.weight(1f)) }
            }
            if (query is EvidenceQuery.Lines) {
                ChangeDetail(screen, query, page, Modifier.weight(2f))
            } else if (wide) {
                Text("Choose a file to inspect its saved changes.", Modifier.weight(2f))
            }
        }
    }
}

@Composable
private fun FileBrowser(screen: EvidenceState, page: EvidencePage, modifier: Modifier) {
    val query = screen.listQuery
    var search by remember(query) { mutableStateOf(query.search) }
    LazyColumn(modifier, verticalArrangement = Arrangement.spacedBy(6.dp)) {
        item {
            Section("Saved changes")
            Caption(if (page.prior.isEmpty()) "Compared with the baseline" else "Compared with the previous review")
            EvidenceNotice(page)
            if (page.previous != null || query.prior.isNotEmpty()) {
                EvidenceButton(if (query.prior.isEmpty()) "Compare with previous review" else "Compare with baseline", screen.ready) {
                    screen.load(EvidenceQuery.Files(prior = page.previous.orEmpty(), search = query.search))
                }
            }
            OutlinedTextField(search, { if (it.encodeToByteArray().size <= 256) search = it },
                Modifier.fillMaxWidth(), singleLine = true, label = { Text("Find a file") })
            EvidenceButton("Search files", screen.ready && page.notice == null) {
                screen.load(query.copy(search = search, offset = 0))
            }
            if (page.hidden) Caption("Some names or links are hidden.")
            if (page.items.isEmpty() && page.notice == null) Text("No matching changes.")
        }
        itemsIndexed(page.items, key = { index, item -> item.file?.id ?: index.toString() }) { _, item ->
            val file = item.file
            val selected = (screen.query as? EvidenceQuery.Lines)?.file == file
            Column(Modifier.fillMaxWidth().selectable(selected, enabled = file != null && screen.ready) {
                if (file != null) screen.load(EvidenceQuery.Lines(file))
            }.background(if (selected) MaterialTheme.colorScheme.secondaryContainer else MaterialTheme.colorScheme.surface)
                .heightIn(min = 48.dp).padding(8.dp)) {
                Text(item.name.orEmpty(), style = MaterialTheme.typography.titleSmall)
                Caption("${item.status} · ${item.before} → ${item.bytes} bytes")
                if (item.permissions) Caption("File permissions changed")
                item.setup?.let { Caption("Project setup · $it") }
                PreviewNotice(item.preview)
            }
        }
        item { EvidencePaging(page, screen.ready) { screen.load(query.copy(offset = it)) } }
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
private fun ChangeDetail(screen: EvidenceState, query: EvidenceQuery.Lines, page: EvidencePage, modifier: Modifier) {
    val editable = screen.feedback && !page.stale && page.preview == "text"
    LazyColumn(modifier, verticalArrangement = Arrangement.spacedBy(4.dp)) {
        item {
            EvidenceButton("All files", screen.ready) { screen.load(screen.listQuery) }
            Section(page.name)
            Caption("Review ${query.file.revision.take(12)}")
            Caption(if (query.file.prior.isEmpty()) "Old · Baseline   New · Saved result" else "Old · Previous review   New · Saved result")
            EvidenceNotice(page)
            PreviewNotice(page.preview)
            if (page.preview == "text") {
                if (page.lines.isEmpty()) Text("No text to display. Check file size and permissions on the Mac.")
                Row {
                    TextButton({ screen.split = false }, Modifier.weight(1f).semantics { selected = !screen.split }) {
                        Text(if (!screen.split) "✓ Unified" else "Unified")
                    }
                    TextButton({ screen.split = true }, Modifier.weight(1f).semantics { selected = screen.split }) {
                        Text(if (screen.split) "✓ Split" else "Split")
                    }
                }
                if (editable) {
                    Caption("Select an old or new line to comment. Select another line on that side in the same hunk to extend the range.")
                    screen.selected?.let { Caption("${it.label()} selected. Write your comment below the lines.") }
                    EvidenceButton("Comments on this file", screen.ready) { screen.load(EvidenceQuery.Comments(query.file)) }
                }
                if (page.total > 0) Caption("Rows ${page.offset + 1}–${page.offset + page.lines.size} of ${page.total}")
                page.previousChange?.let { TextButton({ screen.load(query.copy(offset = (it - 3).coerceAtLeast(0))) }, enabled = screen.ready) { Text("Earlier change") } }
            }
        }
        itemsIndexed(page.lines, key = { index, _ -> index + page.offset }) { index, line ->
            if (index == 0 || page.lines[index - 1].hunk != line.hunk) Section("Hunk ${line.hunk}")
            if (screen.split) {
                Row(Modifier.fillMaxWidth()) {
                    LineCell(screen, line, EvidenceSide.OLD, editable, Modifier.weight(1f))
                    LineCell(screen, line, EvidenceSide.NEW, editable, Modifier.weight(1f))
                }
            } else if (!line.changed) {
                LineCell(screen, line, EvidenceSide.NEW, editable, Modifier.fillMaxWidth(), context = true)
            } else {
                if (line.old != null) LineCell(screen, line, EvidenceSide.OLD, editable, Modifier.fillMaxWidth())
                if (line.new != null) LineCell(screen, line, EvidenceSide.NEW, editable, Modifier.fillMaxWidth())
            }
        }
        item {
            page.nextChange?.let { TextButton({ screen.load(query.copy(offset = (it - 3).coerceAtLeast(page.offset + 1))) }, enabled = screen.ready) { Text("Next change") } }
            EvidencePaging(page, screen.ready) { screen.load(query.copy(offset = it)) }
            if (editable && screen.selected != null) CommentEditor(screen, page.name)
        }
    }
}

@Composable
private fun LineCell(
    screen: EvidenceState, line: EvidenceLine, side: EvidenceSide, editable: Boolean, modifier: Modifier, context: Boolean = false,
) {
    val old = side == EvidenceSide.OLD
    val number = if (old) line.old else line.new
    val content = if (old) line.left else line.right
    val range = screen.selected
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
    val canSelect = editable && number != null && content != "[Content hidden]" && screen.ready
    val target = if (canSelect && number != null) modifier.selectable(selected) {
        screen.selected = if (range?.side == side && range.hunk == line.hunk &&
            maxOf(range.last, number) - minOf(range.first, number) < 100) range.extend(number)
        else EvidenceRange(line.hunk, side, number, number)
    }.heightIn(min = 48.dp) else modifier
    Column(target.background(background).padding(5.dp)) {
        if (number != null) {
            Caption(marker)
            Text(content.orEmpty(), fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
        }
    }
}
