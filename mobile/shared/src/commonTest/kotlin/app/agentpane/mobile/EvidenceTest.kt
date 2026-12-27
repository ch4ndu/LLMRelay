package app.agentpane.mobile

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue
import kotlin.time.Duration.Companion.seconds
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive

class EvidenceTest {
    @Test
    fun followSurvivesForegroundRefreshAndStopsOnPause() {
        var now = 0.seconds
        var busy = false
        var paused = false
        val reads = mutableListOf<Long>()
        fun followUntilPause(pauseAt: Long) {
            followWatch(
                active = { !paused },
                ready = { !busy },
                wait = { interval ->
                    val end = now + interval
                    while (now < end) {
                        now += 1.seconds
                        busy = now.inWholeSeconds % 5 == 0L
                        if (now.inWholeSeconds == pauseAt) paused = true
                    }
                },
            ) { reads.add(now.inWholeSeconds) }
        }
        followUntilPause(41)
        assertEquals(listOf(6L, 12L, 18L, 24L, 36L), reads)
        now = 54.seconds
        paused = false
        followUntilPause(70)
        assertEquals(listOf(6L, 12L, 18L, 24L, 36L, 66L), reads)
    }

    @Test
    fun feedbackBindsSideRangeAndExactFileFromSavedListing() {
        val listing = replyJson.decodeFromString<EvidencePage>(
            """{"items":[{"name":"answer","file":{"revision":"publication-a","prior":"","index":4,"id":"file-a"}}]}""",
        )
        val file = checkNotNull(listing.items.single().file)
        val range = EvidenceRange("2", EvidenceSide.OLD, 5, 5).extend(3)
        val comment = EvidenceQuery.Comment(file, range, "Review the example")
        val payload = companionBody<EvidenceQuery>(CompanionFeature.FEEDBACK, comment).payload
        assertEquals("comment", payload.getValue("kind").jsonPrimitive.content)
        assertEquals("old", payload.getValue("range").jsonObject.getValue("side").jsonPrimitive.content)
        assertEquals(3, range.first)
        assertEquals(5, range.last)
        assertFalse("path" in payload.getValue("file").jsonObject)
        assertEquals(comment, requestJson.decodeFromString<EvidenceQuery>(payload.toString()))
        assertEquals("publication-a", payload.getValue("file").jsonObject.getValue("revision").jsonPrimitive.content)
    }

    @Test
    fun outputAndFeedbackDoNotImplyReviewAndLoseAuthorityInBackground() {
        val platform = object : MobilePlatform() {}
        platform.setForeground(true)
        val owner = MobileState(platform)
        val project = ProjectId("project")
        val names = listOf("monitor", "output", "feedback")
        val pair = Pairing(Endpoint("10.1.2.3", 8443, "a".repeat(64)), Identity("mac", "boot"),
            Grant(GrantId("phone"), Secret("b".repeat(64)), names))
        owner.restore(PhoneState(pair))
        val page = Page(names, listOf(Project(project, "Shared")), 0, 0, 0, emptyList())
        owner.acceptRead(owner.beginRead(), Snapshot(Selection(), page, null, Feature.supported(names)))
        owner.open(CompanionRoute(Destination.EVIDENCE, project, CompanionTarget.Task(TaskId("task"))))
        val state = evidenceState(CompanionState(owner, checkNotNull(owner.binding)))
        assertTrue(state.access().output)
        assertFalse(state.access().feedback)
        platform.setForeground(false)
        assertFalse(state.access().output)
        assertFalse(state.access().ready)
    }

    @Test
    fun lateConfirmationAndUnreservedAdmissionCannotSendAgain() {
        val phone = Inspect()
        val editor = phone.editor
        phone.review()
        val first = editor.view
        phone.act(EvidenceIntent.Cancel)
        phone.act(EvidenceIntent.Select(phone.line, EvidenceSide.OLD))
        phone.act(EvidenceIntent.Review)
        editor.accept(first, EvidenceIntent.Save)
        assertTrue(phone.sent.isEmpty())
        phone.admit = false
        phone.act(EvidenceIntent.Save)
        assertEquals(EvidenceSide.OLD, phone.sent.single().range.side)
        assertEquals("Comment", editor.view.draft)
        assertFalse(editor.view.confirming)

        phone.admit = true
        phone.act(EvidenceIntent.Review)
        val confirmed = editor.view
        phone.act(EvidenceIntent.Save)
        assertEquals(phone.key, editor.view.pendingKey)
        assertEquals("Comment", editor.view.draft)
        phone.live = phone.live.copy(busy = false)
        editor.reconcile()
        editor.accept(confirmed, EvidenceIntent.Save)
        assertEquals(2, phone.sent.size)
        assertEquals("Comment", editor.view.draft)
        assertFalse(editor.view.confirming)
        assertEquals(null, editor.view.pendingKey)
    }

    @Test
    fun onlyTheReservedCommentReceiptOpensHistory() {
        val phone = Inspect()
        phone.review()
        val confirmed = phone.editor.view
        phone.act(EvidenceIntent.Save)
        val pending = SavedOperation(phone.binding.host, phone.binding.grant, phone.key)
        val unrelated = pending.copy(key = phone.key.copy(operation = "43ed91db-59a6-429f-805e-60660d35bcff"), state = Outcome.APPLIED)
        phone.live = phone.live.copy(busy = false, operations = listOf(pending, unrelated))
        phone.editor.reconcile()
        phone.editor.accept(confirmed, EvidenceIntent.Save)
        assertEquals(1, phone.sent.size)
        assertEquals("", phone.editor.view.draft)
        assertEquals(phone.key, phone.editor.view.pendingKey)
        assertEquals(EvidenceQuery.Lines(phone.file), phone.editor.view.query)
        phone.live = phone.live.copy(operations = listOf(pending.copy(state = Outcome.APPLIED), unrelated))
        phone.editor.reconcile()
        assertEquals(EvidenceQuery.Comments(phone.file), phone.editor.view.query)
        assertEquals(phone.key, phone.editor.view.receiptKey)
    }

    @Test
    fun priorRevisionReceiptCannotReplaceTheNewSelection() {
        val phone = Inspect()
        phone.review()
        phone.act(EvidenceIntent.Save)
        phone.act(EvidenceIntent.Close)
        val next = phone.file.copy(revision = "new")
        phone.live = phone.live.copy(busy = false, canWrite = false)
        phone.act(EvidenceIntent.Load(EvidenceQuery.Files()))
        phone.reply(EvidencePage(revision = next.revision, items = listOf(EvidenceItem(file = next))))
        phone.act(EvidenceIntent.Load(EvidenceQuery.Lines(next)))
        phone.reply(EvidencePage(preview = "text", lines = listOf(phone.line)))
        phone.act(EvidenceIntent.Select(phone.line, EvidenceSide.NEW))
        phone.act(EvidenceIntent.Edit("Another comment"))
        val applied = SavedOperation(phone.binding.host, phone.binding.grant, phone.key, Outcome.APPLIED)
        phone.live = phone.live.copy(canWrite = true, operations = listOf(applied))
        phone.editor.reconcile()
        assertEquals(EvidenceQuery.Lines(next), phone.editor.view.query)
        assertEquals("Another comment", phone.editor.view.draft)
        assertEquals(null, phone.editor.view.receiptKey)
    }

    @Test
    fun pausedAndDisposedWatchIgnoreLateFollowEvenAtTheSameCursor() {
        val phone = Inspect()
        val editor = phone.editor
        phone.act(EvidenceIntent.Load(EvidenceQuery.Watch("role")))
        val original = EvidencePage(after = 8, text = "first", gap = true)
        phone.reply(original)
        var ticks = 0
        editor.follow("role", 8) {
            when (++ticks) {
                1 -> Unit
                2 -> phone.reply(EvidencePage(after = 8))
                3 -> phone.act(EvidenceIntent.Pause)
                else -> error("Follow continued while paused")
            }
        }
        assertTrue(editor.view.paused)
        phone.reply(EvidencePage(after = 9, text = "late"))
        assertEquals(original, editor.view.page)
        phone.act(EvidenceIntent.Pause)
        editor.follow("role", 8) {
            if (editor.view.updating) editor.close()
            check(++ticks <= 5)
        }
        phone.reply(EvidencePage(after = 10, text = "after disposal"))
        assertEquals(null, editor.view.page)
    }

    private class Inspect {
        val file = EvidenceFile("revision", "", 0, "file")
        val line = EvidenceLine("1", 1, 2, "old", "new", true)
        private val route = CompanionRoute(Destination.EVIDENCE, ProjectId("project"), CompanionTarget.Task(TaskId("task")))
        val binding = CompanionBinding(Identity("mac", "boot"), GrantId("phone"), Endpoint("10.1.2.3", 8443, "a".repeat(64)),
            route, 1, Destination.EVIDENCE.features)
        val key = CompanionKey("43ed91db-59a6-429f-805e-60660d35bcfe", route.project, route.target, CompanionFeature.FEEDBACK)
        val sent = mutableListOf<EvidenceQuery.Comment>()
        var admit = true
        var live = EvidenceAccess(current = true, online = true, busy = false, canWrite = true,
            review = true, feedback = true, output = true, operations = emptyList())
        lateinit var reply: (EvidencePage) -> Unit
        val editor = EvidenceState(binding, { live }, read = { feature, _, accept ->
            reply = { accept(Projection(route.project, route.target, feature, 1, 1, it, binding)) }
            true
        }, submit = { _, comment ->
            sent.add(comment)
            live = live.copy(busy = admit)
            key.takeIf { admit }
        }, dismiss = {})

        fun act(intent: EvidenceIntent) = editor.accept(editor.view, intent)

        fun review() {
            act(EvidenceIntent.Load(EvidenceQuery.Files()))
            reply(EvidencePage(revision = file.revision, items = listOf(EvidenceItem(file = file))))
            act(EvidenceIntent.Load(EvidenceQuery.Lines(file)))
            reply(EvidencePage(preview = "text", lines = listOf(line)))
            act(EvidenceIntent.Select(line, EvidenceSide.NEW))
            act(EvidenceIntent.Edit("Comment"))
            act(EvidenceIntent.Review)
        }
    }
}
