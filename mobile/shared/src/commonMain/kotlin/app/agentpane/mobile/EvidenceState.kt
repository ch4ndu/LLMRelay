package app.agentpane.mobile

import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

@Serializable
internal data class EvidenceFile(val revision: String, val prior: String, val index: Int, val id: String)

@Serializable
internal enum class EvidenceSide(val title: String) {
    @SerialName("old") OLD("Old"),
    @SerialName("new") NEW("New"),
}

@Serializable
internal data class EvidenceRange(val hunk: String, val side: EvidenceSide, val first: Int, val last: Int) {
    fun extend(line: Int) = copy(first = minOf(line, first), last = maxOf(line, last))
    fun label() = "${side.title} · " + (if (first == last) "line $first" else "lines $first–$last") + " · Hunk $hunk"
}

@Serializable
internal sealed interface EvidenceQuery {
    @Serializable @SerialName("reports")
    data class Reports(val offset: Int = 0) : EvidenceQuery
    @Serializable @SerialName("document")
    data class Document(val id: String, val digest: String, val offset: Int = 0) : EvidenceQuery
    @Serializable @SerialName("checks")
    data class Checks(val offset: Int = 0) : EvidenceQuery
    @Serializable @SerialName("files")
    data class Files(val revision: String = "", val prior: String = "", val search: String = "", val offset: Int = 0) : EvidenceQuery
    @Serializable @SerialName("lines")
    data class Lines(val file: EvidenceFile, val offset: Int = 0) : EvidenceQuery
    @Serializable @SerialName("comments")
    data class Comments(val file: EvidenceFile, val offset: Int = 0) : EvidenceQuery
    @Serializable @SerialName("comment")
    data class Comment(val file: EvidenceFile, val range: EvidenceRange, val text: String) : EvidenceQuery
    @Serializable @SerialName("roles")
    data object Roles : EvidenceQuery
    @Serializable @SerialName("watch")
    data class Watch(val role: String, val after: Long = 0, val recent: Boolean = true) : EvidenceQuery
}

@Serializable
internal data class EvidenceLine(
    val hunk: String, val old: Int?, val new: Int?, val left: String?, val right: String?, val changed: Boolean,
)

@Serializable
internal data class EvidenceItem(
    val evidence: String? = null, val partial: Boolean = false, val permissions: Boolean = false,
    val label: String = "", val status: String = "", val text: String = "", val at: Long? = null,
    val name: String? = null, val bytes: Long? = null, val before: Long? = null,
    val id: String? = null, val digest: String? = null, val stale: Boolean = false,
    val check: Boolean = false, val code: Int? = null, val selection: Long? = null, val required: Boolean? = null,
    val file: EvidenceFile? = null, val preview: String? = null, val setup: String? = null,
    val range: EvidenceRange? = null,
)

@Serializable
internal data class EvidenceActivity(val label: String, val count: Long, val at: Long)

@Serializable
internal data class EvidencePage(
    val items: List<EvidenceItem> = emptyList(), val lines: List<EvidenceLine> = emptyList(),
    val more: Boolean = false, val offset: Int = 0, val notice: String? = null,
    val hidden: Boolean = false, val stale: Boolean = false, val waived: Boolean = false,
    val revision: String = "", val prior: String = "", val previous: String? = null,
    val name: String = "", val preview: String? = null, val total: Int = 0,
    val previousChange: Int? = null, val nextChange: Int? = null,
    val progress: String? = null, val at: Long? = null, val after: Long = 0,
    val text: String = "", val gap: Boolean = false,
    val activity: List<EvidenceActivity> = emptyList(),
)

internal inline fun followWatch(
    active: () -> Boolean,
    ready: () -> Boolean,
    wait: (Duration) -> Unit,
    read: () -> Unit,
) {
    while (active()) {
        wait(6.seconds)
        if (active() && ready()) read()
    }
}

internal sealed interface EvidenceIntent {
    data class Load(val query: EvidenceQuery) : EvidenceIntent
    data object Close : EvidenceIntent
    data object Pause : EvidenceIntent
    data class Search(val text: String) : EvidenceIntent
    data class Split(val enabled: Boolean) : EvidenceIntent
    data class Select(val line: EvidenceLine, val side: EvidenceSide) : EvidenceIntent
    data class Edit(val text: String) : EvidenceIntent
    data object Clear : EvidenceIntent
    data object Review : EvidenceIntent
    data object Cancel : EvidenceIntent
    data object Save : EvidenceIntent
    data class Dismiss(val item: SavedOperation) : EvidenceIntent
}

internal data class EvidenceAccess(
    val current: Boolean,
    val online: Boolean,
    val busy: Boolean,
    val canWrite: Boolean,
    val review: Boolean,
    val feedback: Boolean,
    val output: Boolean,
    val operations: List<SavedOperation>,
) {
    val ready get() = current && online && !busy
}

internal data class EvidenceView(
    val query: EvidenceQuery? = null,
    val page: EvidencePage? = null,
    val files: EvidencePage? = null,
    val listQuery: EvidenceQuery.Files = EvidenceQuery.Files(),
    val search: String = "",
    val reports: EvidenceQuery.Reports = EvidenceQuery.Reports(),
    val lineQuery: EvidenceQuery.Lines? = null,
    val paused: Boolean = false,
    val updating: Boolean = false,
    val split: Boolean = false,
    val selected: EvidenceRange? = null,
    val draft: String = "",
    val confirming: Boolean = false,
    val pendingKey: CompanionKey? = null,
    val receiptKey: CompanionKey? = null,
) {
    val editable get() = query is EvidenceQuery.Lines && page?.preview == "text" &&
        !page.stale && page.notice == null && pendingKey == null

    val followCursor get() = if (query is EvidenceQuery.Watch && !paused &&
        page != null && !page.more && page.notice == null) page.after else null

    fun clearDraft() = copy(selected = null, draft = "", confirming = false)
}
