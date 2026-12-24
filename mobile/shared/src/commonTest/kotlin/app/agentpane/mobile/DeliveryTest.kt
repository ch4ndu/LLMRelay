package app.agentpane.mobile

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.jsonObject

class DeliveryTest {
    private val pull = DeliveryPull("https://github.com/team/sample/pull/8", PullState.OPEN, true, true, true, DeliveryConflict.NO)
    private val review = DeliveryReview(
        repo = "team/sample", account = "developer", branch = "agentpane/task", target = "main",
        base = "a".repeat(40), currentBase = "a".repeat(40), tree = "c".repeat(40), snapshot = "saved",
        hash = "d".repeat(64), head = "b".repeat(40), title = "Apply accepted result",
        reviews = listOf("Final · Approved"), checks = listOf("Unit tests"), changes = listOf(DeliveryChange("file", "old", "new")),
        step = DeliveryStep.MERGE, source = "e".repeat(64), proof = "f".repeat(64), available = true, ready = true, pull = pull,
    )

    @Test
    fun mergeConfirmsOnlyReviewedIdentityUnderSeparatePermission() {
        assertNull(review.confirmation(CompanionFeature.PUBLISH))
        val confirmation = assertNotNull(review.confirmation(CompanionFeature.MERGE))
        val encoded = requestJson.encodeToString<DeliveryRequest>(confirmation)
        val fields = requestJson.parseToJsonElement(encoded).jsonObject
        assertEquals(setOf("kind", "step", "source", "proof"), fields.keys)
        assertEquals("\"confirm\"", fields["kind"].toString())
        assertEquals("\"merge\"", fields["step"].toString())
        assertEquals(review.proof, confirmation.proof)
        val publication = review.copy(step = DeliveryStep.PULL, pull = null)
        assertNull(publication.confirmation(CompanionFeature.MERGE))
        assertNotNull(publication.confirmation(CompanionFeature.PUBLISH))
    }

    @Test
    fun staleOrUncertainOrConflictingPreviewCannotConfirm() {
        listOf(
            review.copy(currentBase = "1".repeat(40)),
            review.copy(available = false),
            review.copy(ready = false),
            review.copy(pull = pull.copy(state = PullState.CLOSED)),
            review.copy(pull = pull.copy(green = false)),
            review.copy(pull = pull.copy(conflicts = DeliveryConflict.UNKNOWN)),
        ).forEach { assertNull(it.confirmation(CompanionFeature.MERGE)) }
        assertFailsWith<IllegalArgumentException> { review.copy(pull = pull.copy(url = "https://github.com/other/project/pull/8")) }
    }
}
