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
        val state = EvidenceState(CompanionState(owner, checkNotNull(owner.binding)))
        assertTrue(state.output)
        assertFalse(state.feedback)
        state.pause()
        assertTrue(state.paused)
        platform.setForeground(false)
        assertFalse(state.output)
        assertFalse(state.ready)
    }
}
