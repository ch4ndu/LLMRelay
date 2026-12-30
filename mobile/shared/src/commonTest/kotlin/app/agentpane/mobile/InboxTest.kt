package app.agentpane.mobile

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.serialization.encodeToString

class InboxTest {
    private val first = "a".repeat(64)
    private val second = "b".repeat(64)
    private val fact = InboxFact(
        TaskId("task"), "Sensitive title", 100, false, 1, InboxWait.CLEAR, null, null,
        first, first, first, false,
    )

    @Test
    fun explicitMarkerSeparatesAttemptChangesFromEditsAndMissingWork() {
        val raw = requestJson.encodeToString(InboxBaseline.capture(listOf(fact), 200))
        assertFalse(raw.contains("Sensitive title"))
        val baseline = assertNotNull(inboxRecord<InboxBaseline>(raw))
        assertEquals(AwayChange.UNCHANGED, baseline.change(fact))
        assertEquals(AwayChange.UPDATED, baseline.change(fact.copy(revision = second)))
        assertEquals(AwayChange.ATTEMPTED, baseline.change(fact.copy(work = second)))
        assertEquals(AwayChange.COMPLETED, baseline.change(fact.copy(completed = true)))
        assertEquals(AwayChange.NEVER_STARTED, baseline.change(fact.copy(key = second, attempts = 0)))
        assertEquals(AwayChange.GAP, baseline.change(fact.copy(attempts = 0)))
        assertEquals(AwayChange.GAP, baseline.change(fact.copy(attempts = 129, gap = true)))
        assertEquals(1, baseline.missing(emptyList()))
        val many = (0..InboxBaseline.MAX_MARKS).map { fact.copy(key = it.toString(16).padStart(32, '0') + first.take(32)) }
        val partial = InboxBaseline.capture(many, 300)
        assertTrue(requestJson.encodeToString(partial).encodeToByteArray().size <= 16 * 1024)
        assertEquals(AwayChange.GAP, partial.change(many.last()))
    }

    @Test
    fun returnedDraftKeepsHistoryAndRetiresTheApprovalAlert() {
        val held = fact.copy(wait = InboxWait.PLAN, episode = first)
        val marked = InboxBaseline.capture(listOf(held), 200)
        val returned = fact.copy(work = second, revision = second)
        assertEquals(AwayChange.ATTEMPTED, marked.change(returned))
        assertNotNull(InboxCheck(true, returned.episode).message(first))
        val clear = InboxCount(0, emptyList()).presentation(InboxAlerts(), InboxPermission.ALLOWED, 720, setOf(first))
        assertTrue(clear.seen.isEmpty())
        assertNull(clear.message)
        assertNotNull(InboxCount(1, listOf(second)).presentation(InboxAlerts(), InboxPermission.ALLOWED, 720, clear.seen).message)
    }

    @Test
    fun checkedChangeRetiresTheFeedAndRequiresFreshFactsForWhileAway() {
        fun review(rows: List<InboxFact>) = requestJson.encodeToString(InboxBaseline.capture(rows, 200))
        for (hold in listOf(InboxWait.PLAN, InboxWait.CHANGES)) {
            val held = fact.copy(wait = hold, episode = first)
            val old = review(listOf(held))
            val saved = assertNotNull(inboxRecord<InboxBaseline>(old))
            val facts = InboxFacts()
            facts.page(InboxPage(first, 1, 0, false, listOf(held)))
            assertTrue(facts.check(held.task, InboxCheck(true, first)))
            assertTrue(facts.canSave(old))
            assertFalse(facts.check(held.task, InboxCheck(true, null)))
            assertTrue(assertNotNull(facts.change).result.visible)
            assertNull(facts.opening)
            assertFalse(facts.canSave(old))
            facts.dismiss()
            assertNull(facts.change)
            assertFalse(facts.canSave(old))

            val returned = fact.copy(revision = second, work = second)
            val fresh = review(listOf(returned))
            val rows = List(31) { index ->
                returned.copy(task = TaskId("task-$index"), key = index.toString(16).padStart(32, '0') + first.take(32))
            }
            facts.page(InboxPage(second, rows.size, 0, false, rows.take(30)))
            assertFalse(facts.canSave(review(rows.take(30))))
            facts.page(InboxPage(second, rows.size, 30, false, rows.drop(30)))
            assertTrue(facts.canSave(review(rows)))
            facts.page(InboxPage(second, 1, 0, true, listOf(returned)))
            assertFalse(facts.canSave(fresh))
            facts.page(InboxPage(second, 1, 0, false, listOf(returned)))
            assertFalse(facts.canSave(old))
            assertTrue(facts.canSave(fresh))
            assertEquals(AwayChange.ATTEMPTED, saved.change(returned))
            val replacement = returned.copy(attempts = 2)
            facts.page(InboxPage(first, 1, 0, false, listOf(replacement)))
            assertTrue(facts.check(fact.task, InboxCheck(true, null)))
            assertFalse(facts.check(fact.task, InboxCheck(true, second)))
            assertEquals(second, facts.change?.result?.episode)
            assertFalse(facts.canSave(review(listOf(replacement))))
            assertFalse(facts.check(fact.task, InboxCheck(true, second)))
            assertEquals(fact.task, facts.opening)
            facts.dismiss()
            val nextHold = replacement.copy(wait = hold, episode = second)
            facts.page(InboxPage(second, 1, 0, false, listOf(nextHold)))
            assertTrue(facts.check(fact.task, InboxCheck(true, second)))
            assertFalse(facts.check(fact.task, InboxCheck(false, null)))
            assertFalse(assertNotNull(facts.change).result.visible)
            assertNull(facts.opening)
            facts.dismiss()
            assertFalse(facts.canSave(review(listOf(nextHold))))
            assertEquals(AwayChange.UNCHANGED, saved.change(held))
        }
    }

    @Test
    fun renewalRequiresExplicitComparisonAndDoesNotCrossProjects() {
        val project = ProjectId("shared")
        val names = listOf("monitor", "history")
        val pair = Pairing(Endpoint("10.1.2.3", 8443, first), Identity("mac", "second"),
            Grant(GrantId("new"), Secret(second), names))
        val platform = object : MobilePlatform() {}
        platform.setForeground(true)
        val owner = MobileState(platform)
        val old = PrivateRecord(RecordKind.BASELINE, "mac", project, GrantId("old"), "saved")
        val other = PrivateRecord(RecordKind.BASELINE, "mac", ProjectId("other"), GrantId("old"), "other")
        owner.restore(PhoneState(pair, records = listOf(old, other)))
        val page = Page(names, listOf(Project(project, "Shared")), 0, 0, 0, emptyList())
        owner.acceptRead(owner.beginRead(), Snapshot(Selection(), page, null, Feature.supported(names)))
        owner.open(CompanionRoute(Destination.INBOX, project))
        val state = CompanionState(owner, checkNotNull(owner.binding))
        assertNull(inboxState(state).baseline)
        assertEquals("saved", state.record(RecordKind.BASELINE, includeEarlierBaseline = true))
        owner.invalidate()
        assertNull(state.record(RecordKind.BASELINE, includeEarlierBaseline = true))
    }

    @Test
    fun pagesAndTaskTapsFailClosedAfterReplacement() {
        val page = InboxPage(first, 31, 0, false, List(30) { it }).append(null)
        assertTrue(InboxPage(first, 31, 30, false, listOf(30)).append(page).complete)
        assertFailsWith<IllegalArgumentException> {
            InboxPage(second, 31, 30, false, listOf(30)).append(page)
        }
        assertNull(InboxCheck(true, first).message(first))
        assertNotNull(InboxCheck(true, null).message(first))
        assertNotNull(InboxCheck(true, second).message(first))
        assertNotNull(InboxCheck(false, null).message(null))
    }

    private fun editor(
        online: () -> Boolean = { true },
        alerts: NotificationBridge? = null,
        store: (RecordKind, String?, () -> Unit) -> Boolean = { _, _, _ -> error("Unexpected save") },
        read: (InboxQuery.Tasks, (InboxPage<InboxFact>) -> Unit) -> Boolean = { _, _ -> error("Unexpected read") },
    ) = InboxState(
        online = online, busy = { false }, readTasks = read,
        readJournal = { _, _ -> error("Unexpected history") },
        check = { _, _ -> error("Unexpected check") },
        open = { error("Unexpected navigation") },
        record = { _, _ -> null }, store = store,
        alerts = { alerts }, now = { 200L },
    )

    @OptIn(ExperimentalCoroutinesApi::class)
    @Test
    fun permissionAfterReplacementCannotSaveEditedQuietHours() {
        var current = true
        val permission = CompletableDeferred<Boolean>()
        val bridge = object : NotificationBridge {
            override suspend fun enable() = permission.await()
            override suspend fun clear() = Unit
        }
        var writes = 0
        val inbox = editor(online = { current }, alerts = bridge, store = { _, _, _ ->
            writes++
            true
        })
        fun send(intent: InboxIntent) = inbox.accept(inbox.view, intent)
        send(InboxIntent.Select(InboxTab.ALERTS))
        send(InboxIntent.Quiet)
        send(InboxIntent.Start("07:00"))
        send(InboxIntent.Enable)
        assertNull(inbox.view.request)
        send(InboxIntent.End("08:30"))
        send(InboxIntent.Enable)
        val request = assertNotNull(inbox.view.request)
        assertEquals(InboxAlerts(quiet = true, start = 420, end = 510), request.settings)
        val saving = CoroutineScope(Dispatchers.Unconfined).async { inbox.configure(request) }
        assertFalse(saving.isCompleted)
        current = false
        permission.complete(true)
        saving.getCompleted()
        assertEquals(0, writes)
        assertEquals(InboxPermission.UNKNOWN, inbox.view.permission)
        assertNull(inbox.view.notice)
        assertNull(inbox.view.request)
        inbox.close()
        assertNull(inbox.view.draft)
    }

    @Test
    fun hiddenPageRetriesAtTheSameOffsetAndIgnoresTheFirstReply() {
        val queries = mutableListOf<InboxQuery.Tasks>()
        val replies = mutableListOf<(InboxPage<InboxFact>) -> Unit>()
        val inbox = editor { query, reply ->
            queries.add(query)
            replies.add(reply)
            true
        }
        val hidden = List(30) { fact.copy(task = TaskId("task-$it"), key = it.toString(16).padStart(64, '0')) }
        inbox.reconcile()
        replies.single()(InboxPage(first, 31, 0, false, hidden))
        assertTrue(assertNotNull(inbox.view.tasks).requests.isEmpty())
        assertFalse(assertNotNull(inbox.view.tasks).reviewable)
        inbox.accept(inbox.view, InboxIntent.More)
        inbox.accept(inbox.view, InboxIntent.More)
        inbox.reconcile()
        assertNotNull(inbox.view.notice)
        inbox.reconcile()
        assertEquals(2, queries.size)
        inbox.accept(inbox.view, InboxIntent.More)
        val next = InboxQuery.Tasks(30, first)
        assertEquals(listOf(InboxQuery.Tasks(), next, next), queries)
        replies[1](InboxPage(first, 31, 30, false, listOf(fact)))
        assertFalse(assertNotNull(inbox.view.tasks).feed.complete)
        val held = fact.copy(wait = InboxWait.REVIEW, episode = second)
        replies[2](InboxPage(first, 31, 30, false, listOf(held)))
        assertEquals(listOf(held), assertNotNull(inbox.view.tasks).requests)
        inbox.accept(inbox.view, InboxIntent.More)
        assertEquals(3, queries.size)
        inbox.accept(inbox.view, InboxIntent.Refresh)
        replies.last()(InboxPage(first, 0, 0, false, emptyList()))
        assertTrue(assertNotNull(inbox.view.tasks).reviewable)
        inbox.accept(inbox.view, InboxIntent.More)
        assertEquals(4, queries.size)
    }

    @Test
    fun quietHoursDeferNewEpisodesAndSuppressOnlyActiveDuplicates() {
        assertEquals("""{"kind":"count"}""", inboxCountPayload().toString())
        val settings = InboxAlerts(quiet = true)
        assertEquals(settings, inboxSettings(requestJson.encodeToString(settings)))
        assertNull(inboxSettings("{}"))
        val current = InboxCount(1, listOf(first))
        val allowed = InboxPermission.ALLOWED
        val quiet = current.presentation(settings, allowed, 22 * 60, emptySet())
        assertNull(quiet.message)
        assertTrue(quiet.seen.isEmpty())
        assertTrue(settings.muted(6 * 60))
        val sent = current.presentation(settings, allowed, 7 * 60, quiet.seen)
        assertEquals("Open Argus Prime to check your inbox.", sent.message)
        assertNull(current.presentation(settings, allowed, 720, sent.seen).message)
        val replacement = InboxCount(1, listOf(second))
        assertEquals("1 task needs attention.", replacement.presentation(settings.copy(preview = true), allowed, 720, sent.seen).message)
        assertNull(replacement.presentation(null, allowed, 720, sent.seen).message)
        assertNull(replacement.presentation(settings, InboxPermission.DENIED, 720, sent.seen).message)
        assertTrue(InboxCount(0, emptyList()).presentation(settings, allowed, 720, sent.seen).seen.isEmpty())
        assertFailsWith<IllegalArgumentException> { InboxCount(2, listOf(first, first)) }
        assertEquals(1, inboxWidgetCount(1, 100, 101))
        assertNull(inboxWidgetCount(1, 100, 100 + INBOX_WIDGET_TTL_MS))
        assertNull(inboxWidgetCount(1, 100, 99))
    }
}
