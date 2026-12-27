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

    private val binding = CompanionBinding(
        Identity("mac", "boot"), GrantId("phone"), Endpoint("10.1.2.3", 8443, "a".repeat(64)),
        CompanionRoute(Destination.CONVERSATION, ProjectId("project")), 1, setOf(CompanionFeature.CHAT),
    )
    private val ready = ConversationData(ConversationAvailability.READY, epoch, 2, listOf(turn), false, profile)
    private var live = ConversationAccess(true, true, false, emptyList())
    private fun projection(data: ConversationData = ready, version: Long = 1) =
        Projection(binding.route.project, binding.route.target, CompanionFeature.CHAT, version, version, data, binding)

    private fun editor(
        read: ((Projection<ConversationData>) -> Unit) -> Boolean = { it(projection()); true },
        send: (Projection<ConversationData>, ConversationRequest.Send, () -> Boolean) -> Boolean,
    ) = ConversationEditor(binding, { live }, read, { _, checked -> checked() },
        { live.online && !live.busy }, send, { error("Unexpected dismissal") }).also { it.reconcile() }

    private fun ConversationEditor.tap(intent: ConversationIntent) = accept(view, intent)

    @Test
    fun admissionKeepsTextUntilTheReviewedProjectionIsConsumed() {
        var attempts = 0
        var submitted: Projection<ConversationData>? = null
        val editor = editor { current, request, valid ->
            assertTrue(valid())
            assertEquals("three", request.message)
            submitted = current
            attempts++
            live = live.copy(busy = attempts > 1)
            attempts > 1
        }
        editor.tap(ConversationIntent.Edit("three"))
        val review = ConversationIntent.Review(ConversationMode.CONTINUE)
        editor.tap(review)
        editor.tap(ConversationIntent.Confirm)
        assertEquals("three", editor.view.draft)
        assertNull(editor.view.mode)
        editor.tap(review)
        editor.tap(ConversationIntent.Confirm)
        editor.tap(ConversationIntent.Confirm)
        assertTrue(editor.view.sending)
        assertEquals("three", editor.view.draft)
        val other = CompanionKey(epoch, binding.route.project, binding.route.target, CompanionFeature.CHAT)
        live = live.copy(busy = false, requests = listOf(
            SavedOperation(binding.host, binding.grant, other, Outcome.APPLIED),
        ))
        editor.reconcile()
        assertEquals("three", editor.view.draft)
        assertNull(editor.view.mode)
        editor.tap(review)
        val shown = editor.view
        editor.tap(ConversationIntent.Confirm)
        checkNotNull(submitted).submitted = true
        editor.reconcile()
        assertEquals("", editor.view.draft)
        live = live.copy(busy = false)
        editor.reconcile()
        editor.accept(shown, ConversationIntent.Confirm)
        assertEquals(3, attempts)
        assertNull(editor.view.mode)
    }

    @Test
    fun replacedHistoryRequiresNewConsentAndRecoveryClearsOldText() {
        val old = "b5ae9b17-6a40-4db7-ad58-b617cd39a64e"
        var result = projection()
        val editor = editor(read = { it(result); true }) { current, request, _ ->
            assertTrue(current === result)
            assertEquals(old, request.acknowledge)
            assertEquals("fresh", request.message)
            current.submitted = true
            true
        }
        editor.tap(ConversationIntent.Edit("previous"))
        editor.tap(ConversationIntent.Review(ConversationMode.CONTINUE))
        val prior = editor.view
        result = projection(ConversationData(ConversationAvailability.RECOVERABLE, epoch, 3,
            listOf(turn), true, profile, old), 2)
        editor.tap(ConversationIntent.Refresh)
        editor.accept(prior, ConversationIntent.Confirm)
        assertNull(editor.view.mode)
        assertEquals("previous", editor.view.draft)
        editor.tap(ConversationIntent.Prepare)
        assertNull(editor.view.acknowledged)
        editor.tap(ConversationIntent.Check)
        editor.tap(ConversationIntent.Prepare)
        assertEquals("", editor.view.draft)
        editor.tap(ConversationIntent.Edit("fresh"))
        editor.tap(ConversationIntent.Review(ConversationMode.NEW))
        editor.tap(ConversationIntent.Confirm)
        assertTrue(result.submitted)
        assertEquals("", editor.view.draft)
    }

    @Test
    fun lateReadsAndOldSendGuardsCannotTakeOverAReplacement() {
        val replies = mutableListOf<(Projection<ConversationData>) -> Unit>()
        var guard: (() -> Boolean)? = null
        val first = editor(read = {
            replies.add(it)
            live = live.copy(busy = true)
            true
        }) { _, _, valid ->
            guard = valid
            live = live.copy(busy = true)
            true
        }
        live = live.copy(busy = false)
        first.reconcile()
        assertFalse(first.view.loading)
        first.tap(ConversationIntent.Refresh)
        replies.first()(projection())
        assertNull(first.view.history)
        replies.last()(projection())
        live = live.copy(busy = false)
        first.tap(ConversationIntent.Edit("old"))
        first.tap(ConversationIntent.Review(ConversationMode.NEW))
        first.tap(ConversationIntent.Confirm)
        first.close()
        live = live.copy(busy = false)
        val replacement = editor { _, _, _ -> error("No new consent") }
        replacement.tap(ConversationIntent.Edit("different"))
        assertFalse(checkNotNull(guard).invoke())
        replies.last()(projection())
        assertEquals("", first.view.draft)
        assertEquals("different", replacement.view.draft)
        live = live.copy(current = false)
        replacement.reconcile()
        assertEquals("", replacement.view.draft)
    }
}
