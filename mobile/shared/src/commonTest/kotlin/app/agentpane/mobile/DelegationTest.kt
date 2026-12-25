package app.agentpane.mobile

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonPrimitive

class DelegationTest {
    @Test
    fun savedIdeaStaysWithItsProjectAndOutOfRecipeCreation() {
        val first = ProjectId("first")
        val second = ProjectId("second")
        val features = listOf("monitor", "draft")
        val pair = Pairing(
            Endpoint("10.1.2.3", 8443, "a".repeat(64)), Identity("mac", "boot"),
            Grant(GrantId("phone"), Secret("b".repeat(64)), features),
        )
        val platform = object : MobilePlatform() {}
        platform.setForeground(true)
        val owner = MobileState(platform)
        val idea = PrivateRecord(RecordKind.IDEA, pair.host.instance, first, pair.grant.grant, "Improve search")
        owner.restore(PhoneState(pair, records = listOf(idea)))
        val page = Page(features, listOf(Project(first, "First"), Project(second, "Second")), 0, 0, 0, emptyList())
        owner.acceptRead(owner.beginRead(), Snapshot(Selection(), page, null, Feature.supported(features)))
        owner.open(CompanionRoute(Destination.DELEGATION, first))
        val work = DelegationState(CompanionState(owner, checkNotNull(owner.binding)))
        assertEquals("Improve search", work.idea)
        work.idea = "Unsent revision"
        assertEquals("Improve search", work.savedIdea)
        val body = companionBody<WorkRequest>(CompanionFeature.DRAFT, WorkRequest.Create(RecipePin("recipe", "revision", 2)))
        assertEquals(setOf("kind", "template"), body.payload.keys)
        assertEquals(JsonPrimitive("create"), body.payload["kind"])
        owner.open(CompanionRoute(Destination.DELEGATION, second))
        assertFalse(work.state.current)
        assertTrue(DelegationState(CompanionState(owner, checkNotNull(owner.binding))).idea.isEmpty())
    }

    @Test
    fun unsavedIdeaSurvivesDisconnectAndReconnectOnlyForTheSameGrant() {
        val project = ProjectId("project")
        val features = listOf("monitor", "draft")
        val pair = Pairing(
            Endpoint("10.1.2.3", 8443, "a".repeat(64)), Identity("mac", "boot"),
            Grant(GrantId("phone"), Secret("b".repeat(64)), features),
        )
        val platform = object : MobilePlatform() {}
        platform.setForeground(true)
        val owner = MobileState(platform)
        val page = Page(features, listOf(Project(project, "Project")), 0, 0, 0, emptyList())
        fun connect() = owner.acceptRead(owner.beginRead(), Snapshot(Selection(), page, null, Feature.supported(features)))
        fun editor() = DelegationState(CompanionState(owner, checkNotNull(owner.binding)))
        owner.restore(PhoneState(pair).withDraftProjects(page))
        connect()
        owner.open(CompanionRoute(Destination.DELEGATION, project))
        val live = editor()
        live.idea = "Typing"
        owner.invalidate()
        val offline = editor()
        live.idea = "Stale callback"
        assertEquals("Typing", offline.idea)
        assertFalse(offline.state.canWrite)
        offline.idea = "Finished offline"
        connect()
        assertFalse(offline.state.current)
        assertEquals("Finished offline", editor().idea)
        assertEquals("", editor().savedIdea)
        assertTrue(owner.requests.isEmpty())

        val grant = Grant(GrantId("replacement"), pair.grant.credential, features)
        owner.restore(PhoneState(Pairing(pair.endpoint, pair.host, grant)))
        connect()
        owner.open(CompanionRoute(Destination.DELEGATION, project))
        assertEquals("", editor().idea)
    }

    @Test
    fun cancelledRemovalDropsThePreviousEditorBeforeAnotherGrantCanClaimTheProject() {
        val project = ProjectId("shared")
        val features = listOf("monitor", "draft")
        val page = Page(features, listOf(Project(project, "Shared")), 0, 0, 0, emptyList())
        val endpoint = Endpoint("10.1.2.3", 8443, "a".repeat(64))
        fun pairing(id: String) = Pairing(endpoint, Identity("mac", "boot"),
            Grant(GrantId(id), Secret("b".repeat(64)), features))
        var disk = PhoneState(pairing("original")).withDraftProjects(page)
        val commit = CompletableDeferred<Unit>()
        val platform = object : MobilePlatform() {
            override val storage = object : SecureStorage {
                override suspend fun load() = disk
                override suspend fun save(state: PhoneState) {
                    commit.await()
                    disk = state
                }
            }
        }
        platform.setForeground(true)
        val owner = MobileState(platform)
        owner.restore(disk)
        owner.acceptRead(owner.beginRead(), Snapshot(Selection(), page, null, Feature.supported(features)))
        val route = CompanionRoute(Destination.DELEGATION, project)
        owner.open(route)
        val editor = CompanionState(owner, checkNotNull(owner.binding))
        editor.idea = "Private to original"
        val scope = CoroutineScope(Dispatchers.Unconfined)
        val removal = scope.launch { owner.removePairing(disk.disconnected(), "Forgot Mac") }
        assertFalse(removal.isCompleted)
        platform.setForeground(false)
        removal.cancel()
        commit.complete(Unit)
        assertTrue(removal.isCompleted && removal.isCancelled)
        assertNull(disk.pairing)
        assertNull(owner.stored.pairing)
        assertNull(owner.destination)

        platform.setForeground(true)
        owner.restore(disk)
        assertNull(owner.snapshot)
        val claim = scope.launch { owner.save(disk.copy(pairing = pairing("replacement"))) }
        assertTrue(claim.isCompleted && !claim.isCancelled)
        owner.acceptRead(owner.beginRead(), Snapshot(Selection(), page, null, Feature.supported(features)))
        owner.open(route)
        assertFalse(editor.current)
        assertEquals("", CompanionState(owner, checkNotNull(owner.binding)).idea)
    }

    @Test
    fun queueNeedsTheReviewedBranchesAndCommitAndOnlyEchoesScope() {
        val token = "a".repeat(64)
        fun preview(commit: String?) = WorkPreview(
            WorkCapacity("Sample", true, 0, 2, false, false), "Request", "Description", false,
            "backlog", WorkFamily.SINGLE, listOf(WorkAgent("Writer", "codex", "sample", "medium")),
            1, false, false, 1, listOf("Check"), null, null, 0, true, token,
            "release/2", commit, "agentpane/task-" + "b".repeat(20),
        )
        assertFailsWith<IllegalArgumentException> { preview(null) }
        assertFailsWith<IllegalArgumentException> { preview("abc") }
        val review = preview("c".repeat(40))
        val body = companionBody<WorkRequest>(CompanionFeature.START, WorkRequest.Start(checkNotNull(review.scope)))
        assertEquals(setOf("kind", "scope"), body.payload.keys)
        assertEquals(JsonPrimitive(token), body.payload["scope"])
    }

    @Test
    fun schedulesSendWholeUtcSecondsAndNeverExecutionAuthority() {
        val anchor = checkNotNull(scheduleAnchor("2027-01-01T00:00:00Z"))
        assertEquals(1798761600000L, anchor)
        assertNull(scheduleAnchor("2027-01-01T00:00:00.123Z"))
        assertNull(scheduleAnchor("2027-01-01T00:00:00-06:00"))
        assertNull(scheduleAnchor("2027-02-30T00:00:00Z"))
        val body = companionBody<WorkRequest>(CompanionFeature.SCHEDULE,
            WorkRequest.Schedule(RecipePin("recipe", "revision", 1), "Weekly", DraftCadence.WEEKLY, anchor))
        assertEquals(setOf("kind", "template", "name", "cadence", "anchor"), body.payload.keys)
        assertEquals(JsonPrimitive("weekly"), body.payload["cadence"])
        assertEquals(JsonPrimitive(anchor), body.payload["anchor"])
    }

    @Test
    fun partialQueueCannotBeConfirmedAndRecoveryNamesOneSession() {
        val capacity = WorkCapacity("Sample", true, 0, 2, false, false)
        assertFailsWith<IllegalArgumentException> { QueueImpact(capacity, emptyList(), "incomplete", more = true) }
        val body = companionBody<WorkRequest>(CompanionFeature.CONTROL,
            WorkRequest.Resolve(AttemptId("attempt"), "record", SessionId("session")))
        assertEquals(requestJson.parseToJsonElement(
            """{"kind":"resolve","attempt":"attempt","recovery":"record","session":"session"}"""), body.payload)
    }
}
