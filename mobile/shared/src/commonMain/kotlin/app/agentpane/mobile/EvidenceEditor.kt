package app.agentpane.mobile

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.referentialEqualityPolicy
import androidx.compose.runtime.setValue
import kotlin.time.Duration

internal fun evidenceState(state: CompanionState) = EvidenceState(
    binding = state.binding,
    access = {
        val review = state.allows(CompanionFeature.REVIEW)
        EvidenceAccess(state.current, state.online, state.busy, state.canWrite, review,
            review && state.allows(CompanionFeature.FEEDBACK), state.allows(CompanionFeature.OUTPUT),
            state.operations.filter { it.key.feature == CompanionFeature.FEEDBACK })
    },
    read = { feature, query, accept -> state.read<EvidenceQuery, EvidencePage>(feature, query, accept) },
    submit = { projection, comment -> state.submitKey<EvidenceQuery>(projection, comment) },
    dismiss = state::acknowledge,
)

internal class EvidenceState(
    private val binding: CompanionBinding,
    val access: () -> EvidenceAccess,
    private val read: (CompanionFeature, EvidenceQuery, (Projection<EvidencePage>) -> Unit) -> Boolean,
    private val submit: (Projection<EvidencePage>, EvidenceQuery.Comment) -> CompanionKey?,
    private val dismiss: (SavedOperation) -> Unit,
) {
    var view by mutableStateOf(EvidenceView(), referentialEqualityPolicy())
        private set
    private var projection: Projection<EvidencePage>? = null
    private var serial = 0L
    private var closed = false

    fun close() {
        closed = true
        reset()
    }

    private fun reset() {
        serial++
        projection = null
        view = EvidenceView(split = view.split)
    }

    private fun active(): EvidenceAccess? {
        if (closed) return null
        val live = access()
        if (live.current) return live
        close()
        return null
    }

    fun accept(shown: EvidenceView, intent: EvidenceIntent) {
        val live = active() ?: return
        if (shown !== view) {
            // Text fields can deliver several edits before the next composition.
            val sameField = when (intent) {
                is EvidenceIntent.Edit -> shown.selected === view.selected && shown.page === view.page
                is EvidenceIntent.Search -> shown.files === view.files && shown.query == view.query
                else -> false
            }
            if (!sameField || shown.confirming) return
        }
        if (view.pendingKey != null && intent != EvidenceIntent.Close) return
        if (view.confirming && intent != EvidenceIntent.Cancel && intent != EvidenceIntent.Save) return
        val editable = live.feedback && view.editable
        when (intent) {
            EvidenceIntent.Close -> reset()
            is EvidenceIntent.Load -> if (live.ready && (!view.paused || intent.query == EvidenceQuery.Roles)) {
                load(intent.query, live)
            }
            EvidenceIntent.Pause -> if (view.query is EvidenceQuery.Watch && view.page != null && live.output) {
                serial++
                view = view.copy(paused = !view.paused, updating = false)
            }
            is EvidenceIntent.Search -> if (view.files != null && intent.text.encodeToByteArray().size <= 256) {
                view = view.copy(search = intent.text)
            }
            is EvidenceIntent.Split -> if (view.query is EvidenceQuery.Lines) view = view.copy(split = intent.enabled)
            is EvidenceIntent.Select -> if (editable && live.ready) select(intent.line, intent.side)
            is EvidenceIntent.Edit -> if (editable && view.selected != null && intent.text.encodeToByteArray().size <= 2048) {
                view = view.copy(draft = intent.text)
            }
            EvidenceIntent.Clear -> view = view.clearDraft()
            EvidenceIntent.Review -> if (editable && live.canWrite && view.selected != null && view.draft.isNotBlank()) {
                view = view.copy(confirming = true)
            }
            EvidenceIntent.Cancel -> view = view.copy(confirming = false)
            EvidenceIntent.Save -> if (editable && live.ready && live.canWrite && view.confirming) send(shown)
            is EvidenceIntent.Dismiss -> if (!live.busy && !intent.item.unresolved && intent.item in live.operations) {
                dismiss(intent.item)
            }
        }
    }

    private fun select(line: EvidenceLine, side: EvidenceSide) {
        val page = view.page ?: return
        if (page.lines.none { it === line }) return
        val old = side == EvidenceSide.OLD
        val number = (if (old) line.old else line.new) ?: return
        val text = (if (old) line.left else line.right) ?: return
        if (text == "[Content hidden]") return
        val range = view.selected
        val next = if (range?.side == side && range.hunk == line.hunk &&
            maxOf(range.last, number) - minOf(range.first, number) < 100) range.extend(number)
        else EvidenceRange(line.hunk, side, number, number)
        view = view.copy(selected = next)
    }

    private fun send(shown: EvidenceView) {
        val lines = shown.query as? EvidenceQuery.Lines ?: return
        val current = projection ?: return
        val range = shown.selected ?: return
        if (current.value !== shown.page || current.submitted || current.feature != CompanionFeature.FEEDBACK ||
            shown.draft.isBlank()) return
        val sending = shown.copy(confirming = false)
        view = sending
        val key = submit(current, EvidenceQuery.Comment(lines.file, range, shown.draft))
        if (active()?.feedback != true || view !== sending || projection !== current || key == null) return
        view = sending.copy(pendingKey = key)
        reconcile()
    }

    fun reconcile() {
        val live = active() ?: return
        val key = view.pendingKey ?: return
        val lines = view.query as? EvidenceQuery.Lines ?: return
        if (!live.feedback) return
        // Until reservation, idle with no matching record leaves the original editor usable.
        if (projection != null) {
            if (projection?.submitted != true && live.operations.none { it.key == key }) {
                if (!live.busy) view = view.copy(pendingKey = null)
                return
            }
            projection = null
            view = view.clearDraft().copy(page = null)
        }
        if (!live.ready) return
        val receipt = live.operations.terminalOperation(key) ?: return
        view = view.copy(pendingKey = null, receiptKey = key)
        if (receipt.state == Outcome.APPLIED) load(EvidenceQuery.Comments(lines.file), live)
    }

    inline fun follow(role: String, after: Long, wait: (Duration) -> Unit) {
        followWatch(
            active = {
                active()?.output == true && (view.query as? EvidenceQuery.Watch)?.role == role &&
                    view.followCursor == after
            },
            ready = { !view.updating && access().ready },
            wait = wait,
        ) {
            load(EvidenceQuery.Watch(role, after, recent = false), access(), follow = true)
        }
    }

    private fun load(next: EvidenceQuery, live: EvidenceAccess, follow: Boolean = false) {
        val feature = when (next) {
            is EvidenceQuery.Watch, EvidenceQuery.Roles -> CompanionFeature.OUTPUT
            is EvidenceQuery.Comments -> {
                if (next.file != view.lineQuery?.file) return
                CompanionFeature.FEEDBACK
            }
            is EvidenceQuery.Lines -> {
                val list = view.files ?: return
                if (next.file.revision != list.revision || next.file.prior != list.prior ||
                    list.items.none { it.file == next.file }) return
                if (live.feedback) CompanionFeature.FEEDBACK else CompanionFeature.REVIEW
            }
            is EvidenceQuery.Comment -> return
            else -> CompanionFeature.REVIEW
        }
        if (!live.permits(feature)) return
        val request = ++serial
        beginRead(next, follow)
        val started = read(feature, next) { result ->
            if (request != serial || view.query != next || active()?.permits(feature) != true ||
                result.binding != binding || result.project != binding.route.project || result.target != binding.route.target ||
                result.feature != feature || result.submitted) return@read
            serial++
            show(next, result, follow)
        }
        if (!started && request == serial && active() != null) {
            serial++
            view = view.copy(page = null, updating = false)
        }
    }

    private fun beginRead(next: EvidenceQuery, follow: Boolean) {
        val previous = view.query
        projection = null
        var nextView = view.copy(query = next, updating = follow, paused = false,
            page = if (follow) view.page else null, confirming = false)
        if (next !is EvidenceQuery.Lines || previous !is EvidenceQuery.Lines || previous.file != next.file) {
            nextView = nextView.clearDraft()
        }
        view = when (next) {
            is EvidenceQuery.Files -> nextView.copy(listQuery = next, files = null, search = next.search, lineQuery = null)
            is EvidenceQuery.Reports -> nextView.copy(reports = next)
            is EvidenceQuery.Lines -> nextView.copy(lineQuery = next, receiptKey = null)
            else -> nextView
        }
    }

    private fun show(next: EvidenceQuery, result: Projection<EvidencePage>, follow: Boolean) {
        val page = result.value
        val old = view.page
        view = when {
            next is EvidenceQuery.Files -> view.copy(page = page, files = page, listQuery = next.copy(revision = page.revision))
            follow && old != null && page.text.isBlank() && !page.gap && page.notice == null &&
                page.after == old.after -> view.copy(page = page.copy(text = old.text, gap = old.gap), updating = false)
            else -> view.copy(page = page, updating = false)
        }
        if (result.feature == CompanionFeature.FEEDBACK && next is EvidenceQuery.Lines) {
            if (view.editable) projection = result else view = view.clearDraft()
        }
    }
}

private fun EvidenceAccess.permits(feature: CompanionFeature) = current && online && when (feature) {
    CompanionFeature.OUTPUT -> output
    CompanionFeature.REVIEW -> review
    CompanionFeature.FEEDBACK -> feedback
    else -> false
}
