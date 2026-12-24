package app.agentpane.mobile

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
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

internal class EvidenceState(val owner: CompanionState) {
    val review get() = owner.allows(CompanionFeature.REVIEW)
    val feedback get() = review && owner.allows(CompanionFeature.FEEDBACK)
    val output get() = owner.allows(CompanionFeature.OUTPUT)
    val ready get() = owner.online && !owner.busy
    var query by mutableStateOf<EvidenceQuery?>(null)
        private set
    var result by mutableStateOf<Projection<EvidencePage>?>(null)
        private set
    var files by mutableStateOf<EvidencePage?>(null)
        private set
    var listQuery by mutableStateOf(EvidenceQuery.Files())
        private set
    var reports = EvidenceQuery.Reports()
    var lineQuery: EvidenceQuery.Lines? = null
    var waiting by mutableStateOf(false)
    var priorOperations = emptySet<String>()
    var paused by mutableStateOf(false)
        private set
    var updating by mutableStateOf(false)
        private set
    var split by mutableStateOf(false)
    var selected by mutableStateOf<EvidenceRange?>(null)
    var draft by mutableStateOf("")
    var confirming by mutableStateOf(false)
    private var serial = 0L

    fun follows(role: String, after: Long): Boolean {
        val watch = query as? EvidenceQuery.Watch ?: return false
        val page = result?.value ?: return false
        return output && !paused && watch.role == role && page.after == after &&
            !page.more && page.notice == null
    }

    fun pause() {
        paused = !paused
        updating = false
        serial++
    }

    fun close() {
        serial++
        updating = false
        waiting = false
        query = null
        files = null
        result = null
        paused = false
        clearDraft()
    }

    fun clearDraft() {
        selected = null
        draft = ""
        confirming = false
    }

    fun load(next: EvidenceQuery, follow: Boolean = false) {
        if (!ready || next is EvidenceQuery.Comment) return
        waiting = false
        val feature = when (next) {
            is EvidenceQuery.Watch, EvidenceQuery.Roles -> CompanionFeature.OUTPUT
            is EvidenceQuery.Comments -> CompanionFeature.FEEDBACK
            is EvidenceQuery.Lines -> if (feedback) CompanionFeature.FEEDBACK else CompanionFeature.REVIEW
            else -> CompanionFeature.REVIEW
        }
        val previous = query
        val request = ++serial
        if (next !is EvidenceQuery.Lines || previous !is EvidenceQuery.Lines || previous.file != next.file) clearDraft()
        if (next is EvidenceQuery.Files) {
            listQuery = next
            files = null
        }
        if (next is EvidenceQuery.Reports) reports = next
        if (next is EvidenceQuery.Lines) lineQuery = next
        if (previous !is EvidenceQuery.Watch || next !is EvidenceQuery.Watch) paused = false
        query = next
        updating = follow
        if (!follow) result = null
        val started = owner.read<EvidenceQuery, EvidencePage>(feature, next) { projection ->
            if (serial != request || query != next) return@read
            updating = false
            val page = projection.value
            if (next is EvidenceQuery.Files) {
                listQuery = next.copy(revision = page.revision)
                files = page
            }
            if (follow && page.text.isBlank() && !page.gap && page.notice == null && page.after == (next as? EvidenceQuery.Watch)?.after) {
                val old = result?.value
                if (old != null) {
                    result = Projection(projection.project, projection.target, projection.feature, projection.projectVersion,
                        projection.version, page.copy(text = old.text, gap = old.gap), projection.binding)
                    return@read
                }
            }
            result = projection
        }
        if (!started) {
            result = null
            updating = false
        }
    }

    fun send() {
        val lines = query as? EvidenceQuery.Lines ?: return
        val projection = result ?: return
        val range = selected ?: return
        if (!confirming || !feedback || projection.value.stale || draft.isBlank()) return
        priorOperations = owner.operations.map { it.key.operation }.toSet()
        if (owner.submit<EvidenceQuery>(projection, EvidenceQuery.Comment(lines.file, range, draft))) {
            waiting = true
            clearDraft()
            result = null
        }
    }
}
