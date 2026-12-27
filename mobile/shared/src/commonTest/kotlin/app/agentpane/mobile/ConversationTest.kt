package app.agentpane.mobile

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

class ConversationTest {
    private val epoch = "43ed91db-59a6-429f-805e-60660d35bcfe"
    private val turn = ConversationTurn("one", "two")
    private val profile = ConversationProfile("claude-opus-5-6", "high", "print-v1/claude-opus-5-6/high")

    @Test
    fun confirmedContinuationUsesReviewedVersionWithoutCopyingHistoryToTheRequest() {
        val data = ConversationData(ConversationAvailability.READY, epoch, 2, listOf(turn), false, profile)
        val send = checkNotNull(data.confirmed(ConversationMode.CONTINUE, "three"))
        val wire = companionBody<ConversationRequest>(CompanionFeature.CHAT, send)
        assertEquals(
            requestJson.parseToJsonElement(
                """{"kind":"send","epoch":"$epoch","revision":2,"mode":"continue","message":"three","consent":true,"profile":"${profile.id}"}""",
            ),
            wire.payload,
        )
        assertTrue(data.canContinue)
        assertNull(data.confirmed(ConversationMode.NEW, "é".repeat(1025)))
        assertNull(data.confirmed(ConversationMode.CONTINUE, "\u001b[1m"))
    }

    @Test
    fun missingReplyRequiresStartingOverAndUnavailableHostBlocksBothChoices() {
        val lost = ConversationData(ConversationAvailability.READY, epoch, 3, listOf(turn), true, profile)
        assertFalse(lost.canContinue)
        assertNull(lost.confirmed(ConversationMode.CONTINUE, "three"))
        assertEquals(3, lost.confirmed(ConversationMode.NEW, "three")?.revision)
        val busy = ConversationData(ConversationAvailability.BUSY, epoch, 2, listOf(turn), false, profile)
        for (mode in ConversationMode.entries) assertNull(busy.confirmed(mode, "three"))
        assertFailsWith<IllegalArgumentException> {
            ConversationData(ConversationAvailability.READY, epoch, 2, listOf(turn), true)
        }
    }

    @Test
    fun recoveryNeedsSeparateNewConsentAndTheReviewedProfile() {
        val old = "b5ae9b17-6a40-4db7-ad58-b617cd39a64e"
        val data = ConversationData(ConversationAvailability.RECOVERABLE, epoch, 2, listOf(turn), false, profile, old)
        assertFalse(data.canContinue)
        assertNull(data.confirmed(ConversationMode.CONTINUE, "different", old))
        assertNull(data.confirmed(ConversationMode.NEW, "different"))
        assertNull(data.confirmed(ConversationMode.NEW, "different", epoch))
        assertEquals(old, data.confirmed(ConversationMode.NEW, "different", old)?.acknowledge)
        for (choice in listOf(null, profile.copy(effort = "medium"), profile.copy(id = "old"))) {
            val stale = ConversationData(ConversationAvailability.READY, epoch, 2, listOf(turn), false, choice)
            assertNull(stale.confirmed(ConversationMode.NEW, "different"))
        }
    }
}
