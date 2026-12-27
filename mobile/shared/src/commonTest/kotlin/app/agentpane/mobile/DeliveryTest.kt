package app.agentpane.mobile

import app.agentpane.delivery.DeliveryAction
import app.agentpane.delivery.DeliveryChange
import app.agentpane.delivery.DeliveryCommit
import app.agentpane.delivery.DeliveryReview
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlin.time.Duration.Companion.seconds
import kotlin.time.TestTimeSource
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.encodeToJsonElement
import kotlinx.serialization.json.jsonObject

class DeliveryTest {
    private val base = "a".repeat(40)
    private val head = "b".repeat(40)
    private val change = DeliveryChange("file", null, 0)
    private val task = Task(ProjectId("project"), TaskId("task"), "Task", "done", 0, 0, AttemptId("attempt"))
    private val target = CompanionTarget.Task(task.task)
    private val binding = CompanionBinding(
        Identity("mac", "boot"), GrantId("phone"), Endpoint("10.1.2.3", 8443, "a".repeat(64)),
        CompanionRoute(Destination.DELIVERY, task.project, target), 1,
        setOf(CompanionFeature.REVIEW, CompanionFeature.PUBLISH, CompanionFeature.MERGE),
    )
    private val clock = TestTimeSource()

    private fun review(
        action: DeliveryAction = DeliveryAction.PUSH,
        files: List<DeliveryChange> = listOf(change),
        bodies: List<String> = listOf(""),
    ): DeliveryReview {
        val remote = when (action) {
            DeliveryAction.PUSH -> null
            DeliveryAction.UPDATE -> "c".repeat(40)
            else -> head
        }
        val pull = if (action == DeliveryAction.UPDATE || action == DeliveryAction.MERGE)
            "https://github.com/team/sample/pull/8" else null
        return DeliveryReview(
            version = 1, repository = "team/sample", visibility = "private", account = "developer",
            branch = "agentpane/task-0123456789abcdefabcd", target = "main", base = base, targetHead = base, head = head,
            remoteHead = remote, snapshot = "00000000-0000-4000-8000-000000000001", candidate = "d".repeat(64), title = "Task changes",
            body = "", pullUrl = pull, method = if (action == DeliveryAction.MERGE) "merge" else null,
            checks = listOf("Unit tests"), reviews = listOf("Approved"),
            commits = listOf(DeliveryCommit(head, if (action == DeliveryAction.UPDATE) requireNotNull(remote) else base,
                "Record changes", files)),
            changes = files, state = action.expectedState, action = action, proof = "e".repeat(64),
            bodies = bodies, attempt = "attempt",
        )
    }

    private fun result(read: DeliveryRead, value: DeliveryResult, version: Long = 7): Projection<JsonObject> {
        val json = Json { classDiscriminator = "phase" }
        return Projection(task.project, target, read.feature, 1, version, json.encodeToJsonElement(value).jsonObject)
    }

    private fun editor(
        access: () -> DeliveryAccess? = { DeliveryAccess(true, false, true, emptyList()) },
        write: WriteDelivery,
    ) = DeliveryEditor(
        task, Destination.DELIVERY.features.toList(), access,
        read = { read, active ->
            assertTrue(active())
            read.accept(result(read, DeliveryResult.Ready(read.id, 3000, review())), binding, read.markSent())
            true
        },
        matches = { it.binding == binding },
        write = write,
        dismiss = { error("Unexpected dismissal") },
        clock = clock,
    )

    private fun DeliveryEditor.prepare(): DeliveryConfirmation {
        dispatch(DeliveryIntent.Check(CompanionFeature.PUBLISH, view?.id))
        advance()
        dispatch(DeliveryIntent.Review(checkNotNull(view?.review)))
        return checkNotNull(view?.confirmation)
    }

    @Test
    fun onlyTheCurrentDialogCanSendAndTheHandoffLosesAuthorityOnClose() {
        var writes = 0
        var valid: (() -> Boolean)? = null
        val editor = editor { shown, approval, current, _ ->
            writes++
            assertEquals(shown.value.proof, approval.proof)
            valid = current
            true
        }
        val first = editor.prepare()
        editor.dispatch(DeliveryIntent.Cancel(first))
        editor.dispatch(DeliveryIntent.Review(first.value))
        val second = checkNotNull(editor.view?.confirmation)
        editor.dispatch(DeliveryIntent.Confirm(first))
        editor.dispatch(DeliveryIntent.Cancel(first))
        assertEquals(0, writes)
        assertEquals(second, editor.view?.confirmation)
        editor.dispatch(DeliveryIntent.Confirm(second))
        editor.dispatch(DeliveryIntent.Confirm(second))
        assertEquals(1, writes)
        val stillCurrent = checkNotNull(valid)
        assertTrue(stillCurrent())
        editor.close()
        assertFalse(stillCurrent())
        assertNull(editor.view)
    }

    @Test
    fun localRejectionRequiresFreshConsentAndAdmissionAloneCannotRepeatTheWrite() {
        var writes = 0
        val editor = editor { _, _, _, _ -> ++writes == 2 }
        val first = editor.prepare()
        editor.dispatch(DeliveryIntent.Confirm(first))
        editor.dispatch(DeliveryIntent.Confirm(first))
        assertEquals(1, writes)
        assertEquals(first.value, editor.view?.review)
        editor.dispatch(DeliveryIntent.Review(first.value))
        editor.dispatch(DeliveryIntent.Confirm(checkNotNull(editor.view?.confirmation)))
        editor.advance()
        assertEquals(DeliveryHold.STALE, editor.view?.hold)
        assertNull(editor.view?.review)
        assertEquals(2, writes)
    }

    @Test
    fun replacementAndExpiryRejectOldConfirmationBeforeTheNextTick() {
        val editor = editor { _, _, _, _ -> error("Unexpected write") }
        val first = editor.prepare()
        editor.dispatch(DeliveryIntent.Cancel(first))
        val next = editor.prepare()
        editor.dispatch(DeliveryIntent.Confirm(first))
        assertEquals(next, editor.view?.confirmation)
        clock += 3.seconds
        editor.dispatch(DeliveryIntent.Confirm(next))
        assertEquals(DeliveryHold.REVIEW_ON_MAC, editor.view?.hold)
        assertNull(editor.view?.review)
    }

    @Test
    fun recreatedEditorKeepsUnresolvedKeyBlockedBesideAnUnrelatedSuccess() {
        val feature = CompanionFeature.PUBLISH
        val key = CompanionKey("00000000-0000-4000-8000-000000000001", task.project, target, feature)
        val pending = SavedOperation(binding.host, binding.grant, key)
        val earlier = pending.copy(key = key.copy(operation = "00000000-0000-4000-8000-000000000002"),
            state = Outcome.APPLIED)
        var requests = listOf(pending, earlier)
        val editor = editor(
            access = { DeliveryAccess(true, false, requests.none { it.unresolved }, requests) },
            write = { _, _, _, _ -> error("Unexpected replay") },
        )
        editor.dispatch(DeliveryIntent.Dismiss(pending))
        editor.dispatch(DeliveryIntent.Check(feature, null))
        assertNull(editor.view?.id)
        assertEquals(pending, editor.view?.access?.requests?.single { it.key == key })
        requests = listOf(earlier, pending.copy(state = Outcome.REFUSED))
        assertFalse(checkNotNull(editor.view).canCheck(feature))
        requests = listOf(earlier)
        assertTrue(checkNotNull(editor.view).canCheck(feature))
        assertNull(editor.view?.id)
    }

    @Test
    fun onlyTheOfferedEffectCanBeApprovedOnceWithinTheRemainingLifetime() {
        for (action in DeliveryAction.entries) {
            val read = DeliveryRead(action.feature, task, clock)
            val sent = clock.markNow()
            clock += 2.seconds
            read.accept(result(read, DeliveryResult.Ready(read.id, 3000, review(action))), binding, sent)
            val shown = checkNotNull(read.ready)
            assertEquals(action, read.approval(shown)?.action)
            shown.submitted = true
            assertNull(read.approval(shown))
            shown.submitted = false
            clock += 1.seconds
            assertNull(read.approval(shown))
        }
        val publish = DeliveryRead(CompanionFeature.PUBLISH, task, clock)
        publish.accept(result(publish, DeliveryResult.Ready(publish.id, 1000, review(DeliveryAction.MERGE))),
            binding, clock.markNow())
        assertNull(publish.ready)
    }

    @Test
    fun firstSendStartsThePreparationClockAndPollsCannotExtendIt() {
        val read = DeliveryRead(CompanionFeature.PUBLISH, task, clock)
        clock += 2.seconds
        read.accept(result(read, DeliveryResult.Pending(read.id)), binding, read.markSent())
        clock += 89.seconds
        read.accept(result(read, DeliveryResult.Pending(read.id)), binding, read.markSent())
        assertFalse(read.expired)
        clock += 1.seconds
        assertTrue(read.expired)
        read.accept(result(read, DeliveryResult.Ready(read.id, 10000, review())), binding, read.markSent())
        assertEquals(DeliveryHold.REVIEW_ON_MAC, read.hold)
        assertNull(read.ready)
    }

    @Test
    fun slowReviewHandsOffBeforeAnyEffectIsOffered() {
        for (action in DeliveryAction.entries) {
            val read = DeliveryRead(action.feature, task, clock)
            val sent = clock.markNow()
            read.accept(result(read, DeliveryResult.Pending(read.id)), binding, sent)
            clock += 90.seconds
            read.accept(result(read, DeliveryResult.Pending(read.id)), binding, sent)
            assertEquals(DeliveryHold.REVIEW_ON_MAC, read.hold)
            clock += 40.seconds
            read.accept(result(read, DeliveryResult.Ready(read.id, 180000, review(action))), binding, clock.markNow())
            assertNull(read.ready)
            assertEquals(DeliveryHold.REVIEW_ON_MAC, read.hold)
            val key = CompanionKey(read.id, task.project, target, action.feature)
            assertEquals("The Mac refused this delivery request. Finish on the Mac.",
                SavedOperation(binding.host, binding.grant, key, Outcome.REFUSED).label())
        }
    }

    @Test
    fun pendingReadCannotChangeRevisionOrReviveAfterExpiry() {
        val read = DeliveryRead(CompanionFeature.PUBLISH, task, clock)
        read.accept(result(read, DeliveryResult.Pending(read.id)), binding, clock.markNow())
        assertEquals(read.id, assertIs<DeliveryRequest.Poll>(read.request()).id)
        val ready = DeliveryResult.Ready(read.id, 1000, review())
        read.accept(result(read, ready, 8), binding, clock.markNow())
        read.accept(result(read, ready), binding, clock.markNow())
        assertNull(read.ready)
        assertEquals(DeliveryHold.STALE, read.hold)
        val late = DeliveryRead(CompanionFeature.PUBLISH, task, clock)
        val sent = clock.markNow()
        clock += 120.seconds
        late.accept(result(late, DeliveryResult.Ready(late.id, 1000, review())), binding, sent)
        assertNull(late.ready)
    }

    @Test
    fun replacedBindingWrongIdAndDismissalRejectLateResults() {
        val read = DeliveryRead(CompanionFeature.PUBLISH, task, clock)
        read.accept(result(read, DeliveryResult.Pending(read.id)), binding, clock.markNow())
        val ready = DeliveryResult.Ready(read.id, 1000, review())
        read.accept(result(read, ready), binding.copy(epoch = 2), clock.markNow())
        assertNull(read.ready)
        val other = DeliveryRead(CompanionFeature.PUBLISH, task, clock)
        other.accept(result(other, ready), binding, clock.markNow())
        assertNull(other.ready)
        val dismissed = DeliveryRead(CompanionFeature.PUBLISH, task, clock)
        dismissed.stop()
        dismissed.accept(result(dismissed, DeliveryResult.Ready(dismissed.id, 1000, review())), binding, clock.markNow())
        assertNull(dismissed.ready)
    }

    @Test
    fun contradictoryUpdateRevisionsNeverBecomeActionable() {
        val update = review(DeliveryAction.UPDATE)
        val remote = requireNotNull(update.remoteHead)
        val cycle = listOf(
            DeliveryCommit(base, remote, "Return to base", listOf(DeliveryChange("other", 0, null))),
            DeliveryCommit(head, base, "Record changes", listOf(change)),
        )
        val original = Json.encodeToJsonElement(update).jsonObject
        for (invalid in listOf(
            original + ("targetHead" to JsonPrimitive(remote)),
            original + ("base" to JsonPrimitive(head)) + ("targetHead" to JsonPrimitive(head)),
            original + ("base" to JsonPrimitive(remote)) + ("targetHead" to JsonPrimitive(remote)),
            original + ("commits" to Json.encodeToJsonElement(cycle)),
        )) {
            val read = DeliveryRead(CompanionFeature.PUBLISH, task, clock)
            val ready = result(read, DeliveryResult.Ready(read.id, 1000, update))
            val value = JsonObject(ready.value + ("review" to JsonObject(invalid)))
            read.accept(Projection(task.project, target, read.feature, 1, 7, value), binding, clock.markNow())
            assertEquals(DeliveryHold.REVIEW_ON_MAC, read.hold)
            assertNull(read.ready)
        }
    }

    @Test
    fun rejectsInvalidBodyReferencesHiddenFilesAndOversizeEvidence() {
        for (index in listOf(-1, 1)) {
            assertFailsWith<IllegalArgumentException> { review(files = listOf(DeliveryChange("file", null, index))) }
        }
        assertFailsWith<IllegalArgumentException> { review(bodies = listOf("", "")) }
        assertFailsWith<IllegalArgumentException> { review(bodies = listOf("a".repeat(32_768))) }
        assertFailsWith<IllegalArgumentException> { review(bodies = listOf("a\u0000b")) }
        assertFailsWith<IllegalArgumentException> { DeliveryChange("dir/.secret", 0, null) }
    }
}
