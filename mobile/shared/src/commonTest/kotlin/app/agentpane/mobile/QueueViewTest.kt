package app.agentpane.mobile

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlinx.serialization.encodeToString

class QueueViewTest {
    private val project = Project(ProjectId("orchard"), "Orchard")
    private val host = Identity("mac", "boot")
    private val grant = GrantId("phone")
    private val needs = Task(
        project.project, TaskId("water"), "Water", "review", 120_000, 1, waitName = "BLOCKED",
        group = QueueGroup.NEEDS, priority = Long.MIN_VALUE, owner = TaskOwner.USER,
        next = TaskNext.REVIEW_AGAIN, reviewReason = ReviewReason.REVIEWER_EXITED,
        change = "review_finished", changeAt = 60_000,
    )
    private val page = Page(listOf("monitor"), listOf(project), 1, 3, 0, listOf(needs), 1, 6)
    private val filtered = QueueInput(0, 25, true, 1, priority = Long.MIN_VALUE)

    @Test
    fun discoveryOmitsAllExtensionsAndLegacyPagesKeepTheirCountBounds() {
        val discovery = QueueInput(0, 25, false)
        assertEquals("""{"offset":0,"limit":25,"needsOnly":false}""", requestJson.encodeToString(discovery))
        assertEquals(
            """{"offset":0,"limit":25,"needsOnly":false,"queueViewVersion":1,"group":"WAITING"}""",
            requestJson.encodeToString(discovery.copy(queueViewVersion = 1, group = QueueGroup.WAITING)),
        )
        val legacy = Page(listOf("monitor"), listOf(project), 0, 0, 0, emptyList())
        val reply = decodeMonitorReply<Page>(requestJson.encodeToString(Reply(1, host, grant, legacy)))
        reply.value().validate(discovery)
        assertNull(reply.value().queueViewVersion)
        assertFailsWith<IllegalArgumentException> { legacy.copy(needsCount = 1) }
        assertFailsWith<IllegalArgumentException> { legacy.validate(filtered) }
        assertFailsWith<IllegalArgumentException> { discovery.copy(group = QueueGroup.DONE) }
        assertFailsWith<IllegalArgumentException> { filtered.copy(group = QueueGroup.RUNNING) }
    }

    @Test
    fun priorityFiltersPreserveTheGlobalWaitCountAndTheHostChangeTime() {
        assertEquals(
            """{"offset":0,"limit":25,"needsOnly":true,"queueViewVersion":1,"priority":-9223372036854775808}""",
            requestJson.encodeToString(filtered),
        )
        val received = decodeMonitorReply<Page>(requestJson.encodeToString(Reply(1, host, grant, page))).value()
        received.validate(filtered)
        val task = received.tasks.single()
        assertEquals(Long.MIN_VALUE, task.priority)
        assertEquals("Review finished · 1 min ago", task.lastChange(120_000))
        assertEquals("Last change and time unknown", task.copy(change = null, changeAt = null).lastChange(120_000))
        val selection = Selection(needs = true, filters = QueueFilters(priority = task.priority))
        val snapshot = Snapshot(selection, received, null, setOf(Feature.MONITOR))
        assertEquals("Showing 1 of 3", snapshot.queueSummary(true))
        assertEquals("Task counts unconfirmed", snapshot.queueSummary(false))
        val empty = received.copy(total = 0, tasks = emptyList(), offset = 25)
        empty.validate(filtered.copy(offset = 25))
        assertEquals(0, empty.previousOffset)
        assertNull(empty.nextOffset)
        assertFailsWith<IllegalArgumentException> { received.validate(filtered.copy(priority = null)) }
        assertFailsWith<IllegalArgumentException> { received.validate(filtered.copy(priority = Long.MAX_VALUE)) }
        assertFailsWith<IllegalArgumentException> { received.validate(QueueInput(0, 25, false, 1, QueueGroup.RUNNING)) }
        assertFailsWith<IllegalArgumentException> { received.copy(tasks = emptyList()).validate(filtered) }
        assertFailsWith<IllegalArgumentException> { received.copy(scopedTotal = 2) }
    }

    @Test
    fun equalTitlesAndShortKeysKeepDistinctTaskTargets() {
        val other = Project(ProjectId("other"), project.title)
        val rows = listOf(needs, needs.copy(project = other.project))
        val labels = page.copy(projects = listOf(project, other), total = 2, tasks = rows).rowLabels()
        assertEquals(2, labels.values.toSet().size)
        assertEquals(rows.map { TaskInput(it.project, it.task) }.toSet(), labels.keys)
    }

    @Test
    fun watchIsOptionalAndOnlyAddsAnInstructionWhenSecondary() {
        val permission = needs.copy(waitName = "PERMISSION", next = TaskNext.REVIEW_PERMISSION)
        val detail = Detail(permission, emptyList(), emptyList(), emptyList(), watchRequired = true)
        val raw = requestJson.encodeToString(Reply(1, host, grant, detail))
        val mixed = decodeMonitorReply<Detail>(raw).value()
        assertEquals("Open Watch on the Mac", mixed.additionalWatch)
        val primary = mixed.copy(summary = needs.copy(waitName = "WATCH", next = TaskNext.WATCH))
        assertEquals("You · Open Watch on the Mac", primary.summary.nextStep(setOf(Feature.MONITOR), primary))
        assertNull(primary.additionalWatch)
        val legacy = decodeMonitorReply<Detail>(raw.replace(",\"watchRequired\":true", "")).value()
        assertFalse(legacy.watchRequired)
        assertNull(legacy.additionalWatch)
        assertFailsWith<IllegalArgumentException> {
            decodeMonitorReply<Detail>(raw.replace("\"watchRequired\":true", "\"watchRequired\":\"true\""))
        }
    }

    @Test
    fun recoveryStaysVisibleBesideOtherWaitsWithoutRepeatingAPrimaryOne() {
        val monitor = setOf(Feature.MONITOR)
        val recovery = "Recovery needed · Open the task on the Mac"
        val watch = needs.copy(waitName = "WATCH", next = TaskNext.WATCH)
        val detail = Detail(watch, emptyList(), emptyList(), emptyList(), watchRequired = true, recoveryRequired = true)
        val raw = requestJson.encodeToString(Reply(1, host, grant, detail))
        val mixed = decodeMonitorReply<Detail>(raw).value()
        assertEquals("You · Open Watch on the Mac", mixed.summary.nextStep(monitor, mixed))
        assertEquals(recovery, mixed.additionalRecovery)
        val permission = mixed.copy(summary = needs.copy(waitName = "PERMISSION", next = TaskNext.OPEN_MAC))
        assertEquals("Open Watch on the Mac", permission.additionalWatch)
        assertEquals(recovery, permission.additionalRecovery)
        assertEquals("You · Open the task on the Mac", permission.summary.nextStep(monitor, permission))
        val primary = mixed.copy(summary = needs.copy(next = TaskNext.OPEN_MAC), watchRequired = false)
        assertEquals("You · $recovery", primary.summary.nextStep(monitor, primary))
        assertNull(primary.additionalRecovery)
        for (unconfirmed in listOf(null, mixed, primary.copy(recoveryRequired = false))) {
            assertEquals("You · Open the task on the Mac", primary.summary.nextStep(monitor, unconfirmed))
        }

        val flag = "\"recoveryRequired\":true"
        val legacy = decodeMonitorReply<Detail>(raw.replace(",$flag", "")).value()
        assertFalse(legacy.recoveryRequired)
        assertNull(legacy.additionalRecovery)
        for (bad in listOf("\"true\"", "null", "1")) {
            assertFailsWith<IllegalArgumentException> {
                decodeMonitorReply<Detail>(raw.replace(flag, "\"recoveryRequired\":$bad"))
            }
        }
        val done = needs.copy(waitName = null, group = QueueGroup.DONE, next = TaskNext.COMPLETE, reviewReason = null)
        assertFailsWith<IllegalArgumentException> { detail.copy(summary = done, watchRequired = false) }
    }

    @Test
    fun questionSummariesAndPastAnswersCannotPromiseAReply() {
        val question = needs.copy(waitName = "QUESTION", next = TaskNext.CHECK_QUESTION, reviewReason = null)
        val raw = requestJson.encodeToString(Reply(1, host, grant, page.copy(tasks = listOf(question))))
        val row = decodeMonitorReply<Page>(raw).value().tasks.single()
        assertEquals(TaskNext.CHECK_QUESTION, row.next)
        val monitor = setOf(Feature.MONITOR)
        assertEquals("You · Check the question on the Mac", row.nextStep(monitor))
        val older = row.copy(next = TaskNext.REPLY)
        val guidance = monitor + Feature.GUIDANCE
        val unavailable = Detail(older, emptyList(), emptyList(), emptyList())
        assertEquals("You · View guidance status", older.nextStep(guidance, unavailable))
        for (state in listOf(Delivery.ACKNOWLEDGED, Delivery.UNCERTAIN)) {
            val prior = Message(GuidanceId("answer"), 1, "Continue", 100, false, state)
            val answered = unavailable.copy(guidance = listOf(prior))
            assertEquals("You · View guidance status", older.nextStep(guidance, answered))
            assertFalse(answered.canGuide())
        }
    }

    @Test
    fun malformedExtensionsCannotDisappearDuringReplyDecoding() {
        val text = requestJson.encodeToString(Reply(1, host, grant, page))
        for (bad in listOf(
            text.replace("\"queueViewVersion\":1", "\"queueViewVersion\":null"),
            text.replace("\"queueViewVersion\":1", "\"queueViewVersion\":2"),
            text.replace(",\"scopedTotal\":6", ""),
            text.replace(Long.MIN_VALUE.toString(), "\"1\""),
            text.replace("REVIEWER_EXITED", "FUTURE"),
            text.replace("NEEDS", "DONE"),
            text.replace(",\"changeAt\":60000", ""),
        )) {
            assertFailsWith<IllegalArgumentException> { decodeMonitorReply<Page>(bad) }
        }
        val detail = Detail(needs, emptyList(), emptyList(), emptyList())
        val decoded = decodeMonitorReply<Detail>(requestJson.encodeToString(Reply(1, host, grant, detail))).value()
        assertEquals(ReviewReason.REVIEWER_EXITED, decoded.summary.reviewReason)
        assertFailsWith<IllegalArgumentException> { decoded.summary.copy(owner = null) }
    }
}
