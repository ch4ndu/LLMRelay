package app.agentpane.mobile

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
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
        assertNull(InboxState(state).baseline)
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
        assertEquals("Open AgentPane to check your inbox.", sent.message)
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
