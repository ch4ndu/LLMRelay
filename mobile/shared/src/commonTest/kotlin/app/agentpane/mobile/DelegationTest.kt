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
        val work = workEditor(CompanionState(owner, checkNotNull(owner.binding)))
        assertEquals("Improve search", work.idea())
        work.accept(work.view, WorkIntent.Idea("Unsent revision"))
        assertEquals("Improve search", work.savedIdea())
        val body = companionBody<WorkRequest>(CompanionFeature.DRAFT, WorkRequest.Create(RecipePin("recipe", "revision", 2)))
        assertEquals(setOf("kind", "template"), body.payload.keys)
        assertEquals(JsonPrimitive("create"), body.payload["kind"])
        owner.open(CompanionRoute(Destination.DELEGATION, second))
        assertFalse(work.access().current)
        assertTrue(workEditor(CompanionState(owner, checkNotNull(owner.binding))).idea().isEmpty())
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
        fun editor() = workEditor(CompanionState(owner, checkNotNull(owner.binding)))
        owner.restore(PhoneState(pair).withDraftProjects(page))
        connect()
        owner.open(CompanionRoute(Destination.DELEGATION, project))
        val live = editor()
        live.accept(live.view, WorkIntent.Idea("Typing"))
        owner.invalidate()
        val offline = editor()
        live.accept(live.view, WorkIntent.Idea("Stale callback"))
        assertEquals("Typing", offline.idea())
        assertFalse(offline.access().canWrite)
        offline.accept(offline.view, WorkIntent.Idea("Finished offline"))
        connect()
        assertFalse(offline.access().current)
        assertEquals("Finished offline", editor().idea())
        assertEquals("", editor().savedIdea())
        assertTrue(owner.requests.isEmpty())

        val grant = Grant(GrantId("replacement"), pair.grant.credential, features)
        owner.restore(PhoneState(Pairing(pair.endpoint, pair.host, grant)))
        connect()
        owner.open(CompanionRoute(Destination.DELEGATION, project))
        assertEquals("", editor().idea())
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

    @Test
    fun replacedAttemptAndRetiredEntryCannotConfirmRecovery() {
        val role = InterruptedRole("record", SessionId("session"), "manager", 1)
        val attempt = AttemptId("attempt")
        val controls = TaskControls(WorkCapacity("Sample", true, 0, 2, false, false), "Task", "in_progress",
            "needs_recovery", attempt, "held", "planning", false, false, true, listOf(role), null, true, false, false)
        val fixture = TaskEditor(CompanionFeature.CONTROL, controls)
        val task = Task(fixture.route.project, fixture.target.task, "Task", "planning", 1, 1, attempt)
        fixture.live = fixture.live.copy(task = task)
        val editor = fixture.editor
        editor.reconcile()
        editor.accept(editor.view, WorkDecision.Resolve(InterruptedRole("other", role.session, role.role, 2)))
        assertNull(editor.view.confirmation)
        editor.accept(editor.view, WorkDecision.Resolve(role))
        val shown = editor.view
        assertTrue(shown.confirmation?.request is WorkRequest.Resolve)
        fixture.live = fixture.live.copy(task = task.copy(attempt = AttemptId("replacement")))
        editor.accept(shown, WorkIntent.Confirm)
        assertNull(editor.view.details)
        fixture.live = fixture.live.copy(task = task)
        editor.accept(editor.view, WorkIntent.Load(WorkPage.CONTROLS))
        editor.accept(editor.view, WorkDecision.Resolve(role))
        editor.accept(shown, WorkIntent.Confirm)
        assertTrue(editor.view.confirmation != null)
        fixture.live = fixture.live.copy(current = false)
        editor.accept(editor.view, WorkIntent.Confirm)
        assertNull(editor.view.confirmation)
        assertEquals(0, fixture.submissions)
    }

    @Test
    fun runningOutputKeepsPauseBoundToTheReviewedAttemptThroughPreflight() {
        val attempt = AttemptId("running")
        val controls = TaskControls(WorkCapacity("Sample", false, 1, 2, false, false), "Task", "in_progress",
            "none", attempt, "running", "planning", false, false, false, emptyList(), null, true, true, false)
        val fixture = TaskEditor(CompanionFeature.CONTROL, controls)
        val task = Task(fixture.route.project, fixture.target.task, "Task", "planning", 1, 1, attempt)
        fixture.live = fixture.live.copy(task = task)
        val editor = fixture.editor
        editor.reconcile()
        fixture.live = fixture.live.copy(task = task.copy(updatedAt = 2, progress = "started"))
        editor.reconcile()
        editor.accept(editor.view, WorkDecision.Pause)
        val shown = editor.view
        assertTrue(shown.confirmation?.request is WorkRequest.Pause)
        fixture.live = fixture.live.copy(task = task.copy(updatedAt = 3, slots = 2, progress = "working"))
        editor.reconcile()
        assertTrue(editor.view === shown)
        fixture.preflight = { task.copy(updatedAt = 4, phase = "executing", progress = "writing") }
        editor.accept(shown, WorkIntent.Confirm)
        editor.accept(shown, WorkIntent.Confirm)
        assertEquals(1, fixture.submissions)
        fixture.live = fixture.live.copy(busy = false)
        editor.reconcile()
        editor.accept(editor.view, WorkDecision.Pause)
        fixture.preflight = { task.copy(attempt = AttemptId("replacement")) }
        editor.accept(editor.view, WorkIntent.Confirm)
        assertNull(editor.view.details)
        assertEquals(1, fixture.submissions)
    }

    private fun editedDraft(): TaskEditor {
        val preview = WorkPreview(WorkCapacity("Sample", true, 0, 2, false, false), "Task", "Original", true,
            "backlog", WorkFamily.SINGLE, emptyList(), 1, false, false, 0, emptyList(), null, null, 0, true, null)
        val fixture = TaskEditor(CompanionFeature.DRAFT, preview)
        val editor = fixture.editor
        editor.reconcile()
        editor.accept(editor.view, WorkIntent.Description("Edited"))
        return fixture
    }

    @Test
    fun passiveQueueRefreshKeepsConfirmationUntilOneDeliberateIdleTap() {
        val fixture = editedDraft()
        val editor = fixture.editor
        editor.accept(editor.view, WorkDecision.Update)
        val shown = editor.view
        assertTrue(shown.confirmation != null)
        fixture.live = fixture.live.copy(busy = true)
        assertFalse(fixture.live.canWrite)
        editor.reconcile()
        editor.accept(shown, WorkIntent.Confirm)
        assertTrue(editor.view === shown)
        fixture.live = fixture.live.copy(busy = false)
        editor.reconcile()
        assertEquals(0, fixture.submissions)
        editor.accept(shown, WorkIntent.Confirm)
        editor.accept(shown, WorkIntent.Confirm)
        assertEquals(1, fixture.submissions)
    }

    @Test
    fun followUpRefreshRetainsPreviewButConflictsAndRealGapsInvalidateReview() {
        val fixture = editedDraft()
        val editor = fixture.editor
        val preview = editor.view
        fixture.live = fixture.live.copy(online = false, busy = true)
        editor.reconcile()
        editor.accept(preview, WorkDecision.Update)
        assertTrue(editor.view === preview)
        fixture.live = fixture.live.copy(online = true, busy = false)
        editor.reconcile()
        editor.accept(preview, WorkDecision.Update)
        val shown = editor.view
        assertTrue(shown.confirmation != null)

        // A conflicting request on another target is absent from this route's records.
        fixture.live = fixture.live.copy(busy = true, hasWriteCapacity = false)
        editor.reconcile()
        assertNull(editor.view.confirmation)
        fixture.live = fixture.live.copy(busy = false, hasWriteCapacity = true)
        editor.accept(shown, WorkIntent.Confirm)
        assertEquals(0, fixture.submissions)
        assertEquals("Edited", editor.view.draft?.description)
        fixture.live = fixture.live.copy(online = false, current = false, busy = true)
        editor.reconcile()
        assertNull(editor.view.details)
        assertNull(editor.view.draft)
    }

    @Test
    fun admissionKeepsEditsUntilReservationAndOnlyExactAppliedReceiptRefreshes() {
        val fixture = editedDraft()
        val editor = fixture.editor
        editor.accept(editor.view, WorkDecision.Update)
        val shown = editor.view
        editor.accept(shown, WorkIntent.Confirm)
        editor.accept(shown, WorkIntent.Confirm)
        assertEquals(1, fixture.submissions)
        assertEquals("Edited", editor.view.draft?.description)
        fixture.live = fixture.live.copy(busy = false)
        editor.reconcile()
        assertNull(editor.view.confirmation)
        assertEquals("Edited", editor.view.draft?.description)
        editor.accept(editor.view, WorkDecision.Update)
        editor.accept(editor.view, WorkIntent.Confirm)
        assertEquals(2, fixture.submissions)
        val original = SavedOperation(fixture.binding.host, fixture.binding.grant, fixture.key)
        val other = original.copy(key = fixture.key.copy(operation = "9afd046d-e186-4968-b6fc-cd244e5743fe"),
            state = Outcome.APPLIED)
        fixture.live = fixture.live.copy(busy = false, hasWriteCapacity = false, records = listOf(other, original))
        editor.reconcile()
        assertNull(editor.view.draft)
        assertEquals(1, fixture.reads)
        fixture.live = fixture.live.copy(hasWriteCapacity = true, records = listOf(other, original.copy(state = Outcome.APPLIED)))
        editor.reconcile()
        editor.reconcile()
        assertEquals(2, fixture.reads)
        assertEquals("Original", editor.view.draft?.description)
        assertEquals(2, fixture.submissions)
    }

    private class TaskEditor(private val feature: CompanionFeature, data: Any) {
        val target = CompanionTarget.Task(TaskId("task"))
        val route = CompanionRoute(Destination.DELEGATION, ProjectId("project"), target)
        val binding = CompanionBinding(Identity("mac", "boot"), GrantId("phone"),
            Endpoint("10.1.2.3", 8443, "a".repeat(64)), route, 1, setOf(feature))
        val key get() = CompanionKey("43ed91db-59a6-429f-805e-60660d35bcf$submissions", route.project, target, feature)
        var live = WorkAccess(true, true, false, true, null, emptyList())
        var preflight: () -> Task? = { live.task }
        var reads = 0
        var submissions = 0
        val editor = WorkEditor(
            binding, { live }, { "" }, { "" }, {}, {}, {}, {},
            read = { page, _, accept ->
                reads++
                accept(Projection(route.project, target, page.permission, 4, 2, data, binding))
                true
            },
            submit = submit@{ review, request, valid ->
                live = live.copy(task = preflight())
                if (!valid()) return@submit null
                assertEquals(4L, review.projectVersion)
                assertEquals(2L, review.version)
                if (request is WorkRequest.Pause) assertEquals(live.task?.attempt, request.attempt)
                else assertEquals("Edited", (request as WorkRequest.Update).description)
                submissions++
                live = live.copy(busy = true)
                key
            },
        )
    }
}
