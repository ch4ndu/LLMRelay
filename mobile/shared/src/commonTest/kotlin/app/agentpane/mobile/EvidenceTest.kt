package app.agentpane.mobile

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive

class EvidenceTest {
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
