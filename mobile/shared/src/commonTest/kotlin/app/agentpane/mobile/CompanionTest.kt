package app.agentpane.mobile

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlin.time.TestTimeSource
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.serialization.encodeToString

class CompanionTest {
    private val project = ProjectId("project")
    private val host = Identity("mac", "first")
    private val names = listOf("monitor", "history")
    private val pair = Pairing(
        Endpoint("10.1.2.3", 8443, "a".repeat(64)), host,
        Grant(GrantId("phone"), Secret("b".repeat(64)), names),
    )
    private val key = CompanionKey("43ed91db-59a6-429f-805e-60660d35bcfe", project, CompanionTarget.Project, CompanionFeature.CHAT)

    @Test
    fun acknowledgedChatRecoveryOnlyUnlocksAFreshKeyForTheSameProject() {
        val old = SavedOperation(host, pair.grant.grant, key)
        val next = key.copy(operation = "b5ae9b17-6a40-4db7-ad58-b617cd39a64e")
        assertTrue(old.allowsRecovery(next, key.operation))
        assertFalse(old.allowsRecovery(key, key.operation))
        assertFalse(old.allowsRecovery(next, null))
        assertFalse(old.allowsRecovery(next.copy(project = ProjectId("other")), key.operation))
        assertFalse(old.copy(state = Outcome.PENDING).allowsRecovery(next, key.operation))
        val known = old.copy(chatAcknowledged = true)
        assertFalse(known.unresolved)
        assertEquals(Outcome.UNCERTAIN, known.state)
        assertFalse(known.allowsRecovery(next, key.operation))
        assertFailsWith<IllegalArgumentException> { known.copy(state = Outcome.APPLIED) }
        for (feature in Destination.DELIVERY.features) {
            val delivery = next.copy(feature = feature, target = CompanionTarget.Task(TaskId("task")))
            assertFalse(old.allowsRecovery(delivery, key.operation))
            val refused = SavedOperation(host, pair.grant.grant, delivery, Outcome.REFUSED)
            assertEquals("The Mac refused this delivery request. Finish on the Mac.", refused.label())
            assertFailsWith<IllegalArgumentException> { refused.copy(chatAcknowledged = true) }
        }
    }

    @Test
    @OptIn(ExperimentalCoroutinesApi::class)
    fun slowCompanionRequestKeepsTheEditorAcrossSkippedPollsButNotARealGap() {
        val clock = TestTimeSource()
        val platform = object : MobilePlatform() {}
        platform.setForeground(true)
        val owner = MobileState(platform)
        val features = listOf("monitor", "draft", "schedule")
        val grant = Grant(pair.grant.grant, pair.grant.credential, features)
        owner.restore(PhoneState(Pairing(pair.endpoint, host, grant)))
        val page = Page(features, listOf(Project(project, "Shared")), 0, 0, 0, emptyList())
        fun poll() {
            val snapshot = Snapshot(Selection(), page, null, Feature.supported(features), clock.markNow())
            owner.acceptRead(owner.beginRead(), snapshot)
        }
        poll()
        owner.open(CompanionRoute(Destination.DELEGATION, project))
        val editor = CompanionState(owner, checkNotNull(owner.binding))
        editor.idea = "Still typing"
        var result: Projection<String>? = null
        clock += 4.seconds
        CoroutineScope(Dispatchers.Unconfined).async {
            var reads = 0
            owner.performWithRefresh(editor.binding, {
                if (++reads == 2) {
                    clock += 2100.milliseconds
                    // Read the Compose key during task detail loading, 10.1 seconds after preflight.
                    assertFalse(owner.online)
                    assertFalse(editor.canWrite)
                    assertEquals(editor.binding, owner.binding)
                    assertEquals("Preview", result?.takeIf { it.binding == owner.binding }?.value)
                    assertEquals("Still typing", editor.idea)
                    clock += 200.milliseconds
                }
                poll()
            }, clock) { received ->
                clock += 8.seconds
                assertTrue(editor.online)
                result = Projection(project, editor.route.target, CompanionFeature.DRAFT, 1, 1, "Preview", editor.binding)
                received()
            }
            assertEquals(2, reads)
            assertTrue(editor.canWrite)
            clock += 700.milliseconds
            poll()
            assertEquals(editor.binding, owner.binding)
            assertEquals("Preview", result?.takeIf { it.binding == owner.binding }?.value)
            assertEquals("Still typing", editor.idea)

            // A normal return without a validated response does not bridge an expired queue.
            reads = 0
            owner.performWithRefresh(editor.binding, {
                if (++reads == 2) {
                    clock += 2.seconds
                    assertFalse(editor.current)
                }
                poll()
            }, clock) { clock += 8.seconds }
            assertFalse(editor.current)
            assertFalse(editor.canWrite)
            assertNull(result?.takeIf { it.binding == owner.binding })
            assertEquals("", editor.idea)

            val expired = checkNotNull(owner.binding)
            reads = 0
            owner.performWithRefresh(expired, {
                if (++reads == 2) clock += 10.seconds
                poll()
            }, clock) { received -> received() }
            assertFalse(expired == owner.binding)

            val fresh = checkNotNull(owner.binding)
            owner.performWithRefresh(fresh, {
                clock += 10.seconds
                poll()
            }, clock) { error("An expired review must not send") }
            assertFalse(fresh == owner.binding)
        }.getCompleted()
    }

    @Test
    @OptIn(ExperimentalCoroutinesApi::class)
    fun failedFollowUpReadKeepsTheReceiptAndStopsAutomaticReload() {
        val platform = object : MobilePlatform() {}
        platform.setForeground(true)
        val owner = MobileState(platform)
        val features = listOf("monitor", "chat")
        val grant = Grant(pair.grant.grant, pair.grant.credential, features)
        val pending = SavedOperation(host, grant.grant, key, Outcome.PENDING)
        owner.restore(PhoneState(Pairing(pair.endpoint, host, grant), requests = listOf(pending)))
        val page = Page(features, listOf(Project(project, "Shared")), 0, 0, 0, emptyList())
        val snapshot = Snapshot(Selection(), page, null, Feature.supported(features))
        owner.acceptRead(owner.beginRead(), snapshot)
        owner.open(CompanionRoute(Destination.CONVERSATION, project))
        val original = checkNotNull(owner.binding)
        assertFalse(owner.perform(original) { _, _ -> error("No foreground session") })
        CoroutineScope(Dispatchers.Unconfined).async {
            assertFailsWith<Rejected> {
                owner.performWithRefresh(original, { throw Rejected(Failure.INVALID) }) {
                    error("Failed preflight reached the request")
                }
            }
        }.getCompleted()
        assertNull(owner.destination)
        assertEquals(listOf(pending), owner.requests)
        owner.open(original.route)
        assertFalse(CompanionState(owner, original).current)
        var reads = 0
        CoroutineScope(Dispatchers.Unconfined).async {
            owner.performWithRefresh(checkNotNull(owner.binding), {
                if (++reads == 2) throw Rejected(Failure.UNKNOWN)
                owner.acceptRead(owner.beginRead(), snapshot)
            }) {
                owner.recordCompanion(pending, CompanionReceipt(key, Outcome.PENDING))
            }
        }.getCompleted()
        assertEquals(2, reads)
        assertEquals(pending.label(), owner.notice)
        assertEquals(pending, owner.requests.single())
        assertFalse(owner.online)
        assertNull(owner.destination)
    }

    @Test
    fun foregroundRouteIsBoundToTheCurrentGrantAndSubscription() {
        val platform = object : MobilePlatform() {}
        platform.setForeground(true)
        val owner = MobileState(platform)
        owner.restore(PhoneState(pair))
        val page = Page(names, listOf(Project(project, "Shared")), 0, 0, 0, emptyList())
        owner.acceptRead(owner.beginRead(), Snapshot(Selection(), page, null, Feature.supported(names)))
        owner.open(CompanionRoute(Destination.CONVERSATION, project))
        assertNull(owner.binding)
        owner.open(CompanionRoute(Destination.INBOX, project))
        val state = CompanionState(owner, checkNotNull(owner.binding))
        assertTrue(state.allows(CompanionFeature.HISTORY))
        platform.setForeground(false)
        assertFalse(state.current)
        owner.invalidate()
        platform.setForeground(true)
        assertFalse(state.current)
        owner.restore(PhoneState(Pairing(pair.endpoint, host.copy(boot = "second"), pair.grant)))
        assertNull(owner.binding)
    }

    @Test
    fun activationRequiresItsOwnStorageReadBeforeRestoringAnUnsentIdea() {
        val platform = object : MobilePlatform() {}
        val owner = MobileState(platform)
        val grant = Grant(pair.grant.grant, pair.grant.credential, listOf("monitor", "draft"))
        val idea = PrivateRecord(RecordKind.IDEA, host.instance, project, grant.grant, "Saved")
        val phone = PhoneState(Pairing(pair.endpoint, host, grant), records = listOf(idea))
        platform.setForeground(true)
        val first = platform.window
        assertFalse(owner.ready)
        assertFalse(owner.canRetryStorage)
        assertTrue(owner.restore(phone, first))
        owner.open(CompanionRoute(Destination.DELEGATION, project))
        val old = CompanionState(owner, checkNotNull(owner.binding))
        old.idea = "Unsent"

        // Both lifecycle changes can precede the observer's cancellation callback.
        platform.setForeground(false)
        platform.setForeground(true)
        val resumed = platform.window
        assertFalse(owner.ready)
        assertNull(owner.endpoint)
        assertNull(owner.binding)
        assertEquals("", old.idea)
        old.idea = "Stale callback"
        assertFalse(owner.restore(phone, first))
        owner.storageFailed(first)
        assertFalse(owner.canRetryStorage)

        owner.storageFailed(resumed)
        assertTrue(owner.canRetryStorage)
        assertNull(owner.localIdea(project))
        assertTrue(owner.savedIdeas.isEmpty())
        assertTrue(owner.restore(phone, resumed))
        assertFalse(owner.canRetryStorage)
        assertFalse(old.current)
        val restored = CompanionState(owner, checkNotNull(owner.binding))
        assertEquals("Unsent", restored.idea)
        assertFalse(restored.canWrite)

        platform.setForeground(false)
        val revoked = checkNotNull(phone.revokedBy(checkNotNull(phone.pairing)))
        platform.setForeground(true)
        assertEquals("", restored.idea)
        assertFalse(owner.restore(phone, resumed))
        assertTrue(owner.restore(revoked, platform.window))
        assertNull(owner.binding)
        assertNull(owner.localIdea(project))
        assertTrue(owner.savedIdeas.isEmpty())
    }

    @Test
    fun backgroundRevocationClosesContentBeforeTheForegroundReload() {
        val platform = object : MobilePlatform() {
            override val revocations = MutableStateFlow(0L)
        }
        platform.setForeground(true)
        val owner = MobileState(platform)
        val phone = PhoneState(pair)
        val initial = platform.window
        owner.restore(phone)
        val page = Page(names, listOf(Project(project, "Private")), 0, 0, 0, emptyList())
        val snapshot = Snapshot(Selection(), page, null, Feature.supported(names))
        owner.acceptRead(owner.beginRead(), snapshot)
        owner.open(CompanionRoute(Destination.INBOX, project))
        val session = CompanionState(owner, checkNotNull(owner.binding))
        val pending = owner.beginRead()

        platform.revocations.value++
        assertFalse(owner.ready)
        assertFalse(owner.canAct)
        assertNull(owner.snapshot)
        assertFalse(session.current)
        assertFalse(owner.restore(phone, initial))
        owner.acceptRead(pending, snapshot)
        assertNull(owner.snapshot)
        assertTrue(owner.restore(phone.disconnected(), platform.window))
        assertTrue(owner.ready)
        assertNull(owner.binding)
        assertNull(owner.endpoint)
        assertNull(owner.snapshot)
    }

    @Test
    @OptIn(ExperimentalCoroutinesApi::class)
    fun failedRevocationCannotReopenAnOfflineGrantOrRemoveItsReplacement() {
        val features = listOf("monitor", "draft", "history")
        val grant = Grant(GrantId("failed-removal"), pair.grant.credential, features)
        val original = Pairing(pair.endpoint, host, grant)
        val saved = PhoneState(original, records = listOf(
            PrivateRecord(RecordKind.IDEA, host.instance, project, grant.grant, "Saved"),
            PrivateRecord(RecordKind.ALERTS, host.instance, project, grant.grant, "settings"),
        ))
        val encoded = requestJson.encodeToString(saved)
        assertFalse("grantIdentity" in encoded)
        var disk = requestJson.decodeFromString<PhoneState>(encoded)
        var writable = false
        val storage = object : SecureStorage {
            override suspend fun load() = disk
            override suspend fun save(state: PhoneState) {
                check(writable)
                disk = state
            }
        }
        val platform = object : MobilePlatform() {}
        platform.setForeground(true)
        val owner = MobileState(platform)
        owner.restore(saved)
        val page = Page(features, listOf(Project(project, "Shared")), 0, 0, 0, emptyList())
        owner.acceptRead(owner.beginRead(), Snapshot(Selection(), page, null, Feature.supported(features)))
        owner.open(CompanionRoute(Destination.DELEGATION, project))
        val editor = CompanionState(owner, checkNotNull(owner.binding))
        assertEquals("Saved", editor.idea)
        assertTrue(editor.canWrite)
        val subscriptions = saved.subscriptions()
        assertEquals(1, subscriptions.size)
        val before = platform.window
        // The fixture completes synchronously and never contacts a Mac.
        CoroutineScope(Dispatchers.Unconfined).async {
            assertTrue(storage.revoke(original))
            assertFalse(owner.ready)
            assertFalse(editor.canWrite)
            assertEquals("", editor.idea)
            assertNull(owner.snapshot)
            assertTrue(disk.subscriptions().isEmpty())
            assertFalse(disk.presentAlerts(subscriptions) { error("Revoked alert") })
            val blocked = platform.window
            assertTrue(before != blocked)
            assertFailsWith<IllegalStateException> { storage.snapshot() }
            assertFalse(owner.restore(storage.load()))
            assertTrue(owner.canRetryStorage)
            assertNull(owner.binding)
            assertFailsWith<IllegalStateException> { storage.replace(saved, saved) }

            writable = true
            assertTrue(owner.restore(storage.snapshot()))
            assertNull(disk.pairing)
            assertTrue(disk.records.isEmpty())
            assertNull(owner.endpoint)
            assertTrue(owner.savedIdeas.isEmpty())
            val replacement = Grant(grant.grant, Secret("c".repeat(64)), features)
            disk = PhoneState(Pairing(pair.endpoint, host, replacement))
            assertFalse(storage.revoke(original))
            assertEquals(blocked, platform.window)
            assertTrue(owner.restore(storage.snapshot()))
            assertEquals(pair.endpoint, owner.endpoint)
            assertEquals(replacement, owner.stored.pairing?.grant)
        }.getCompleted()
    }

    @Test
    fun routesRequireTheirExactTargetAndReviewPrerequisites() {
        val task = CompanionTarget.Task(TaskId("task"))
        val review = CompanionFeature.REVIEW
        val output = CompanionFeature.OUTPUT
        val feedback = CompanionFeature.FEEDBACK
        val evidence = Destination.EVIDENCE
        assertEquals(setOf(output), evidence.permissionsFor(task, setOf(output, feedback), true))
        assertEquals(setOf(review, feedback), evidence.permissionsFor(task, setOf(review, feedback), true))
        val delivery = Destination.DELIVERY
        assertTrue(delivery.permissionsFor(task, setOf(review), true).isEmpty())
        for (permission in listOf(CompanionFeature.PUBLISH, CompanionFeature.MERGE)) {
            val valid = setOf(review, permission)
            assertTrue(delivery.permissionsFor(task, setOf(permission), true).isEmpty())
            assertTrue(delivery.permissionsFor(CompanionTarget.Project, valid, true).isEmpty())
            assertEquals(valid, delivery.permissionsFor(task, valid, true))
        }
        val all = CompanionFeature.entries.toSet()
        assertEquals(setOf(CompanionFeature.DRAFT), Destination.DELEGATION.permissionsFor(task, all, false))
        assertFalse(CompanionFeature.START in Destination.DELEGATION.permissionsFor(CompanionTarget.Project, all, true))
        assertFalse(CompanionFeature.SCHEDULE in Destination.DELEGATION.permissionsFor(task, all, true))
    }

    @Test
    fun projectPickerWorksWithoutTasksAndDoesNotCarryAccessAcrossProjects() {
        val platform = object : MobilePlatform() {}
        platform.setForeground(true)
        val owner = MobileState(platform)
        owner.restore(PhoneState(pair))
        val other = ProjectId("second")
        val page = Page(names, listOf(Project(project, "One"), Project(other, "Two")), 0, 0, 0, emptyList())
        owner.acceptRead(owner.beginRead(), Snapshot(Selection(), page, null, Feature.supported(names)))
        owner.chooseProject(Destination.INBOX)
        assertEquals(Destination.INBOX, owner.choosing)
        owner.open(CompanionRoute(Destination.INBOX, ProjectId("hidden")))
        assertNull(owner.binding)
        owner.open(CompanionRoute(Destination.INBOX, other))
        val selected = checkNotNull(owner.binding)
        assertEquals(other, selected.route.project)
        owner.closeCompanion()
        assertFalse(CompanionState(owner, selected).current)
        val single = page.copy(projects = page.projects.take(1))
        owner.acceptRead(owner.beginRead(), Snapshot(Selection(), single, null, Feature.supported(names)))
        owner.chooseProject(Destination.INBOX)
        assertEquals(project, owner.binding?.route?.project)
    }

    @Test
    fun coldOfflineCaptureUsesOnlyPreviouslySharedDraftProjects() {
        val features = listOf("monitor", "draft", "control")
        val grant = Grant(pair.grant.grant, pair.grant.credential, features)
        val phone = PhoneState(Pairing(pair.endpoint, host, grant))
        val page = Page(features, listOf(Project(project, "Private title")), 0, 0, 0, emptyList())
        val encoded = requestJson.encodeToString(phone.withDraftProjects(page))
        assertFalse(encoded.contains("Private title"))
        val restored = requestJson.decodeFromString<PhoneState>(encoded)
        val platform = object : MobilePlatform() {}
        platform.setForeground(true)
        val owner = MobileState(platform)
        owner.restore(restored)
        assertNull(owner.snapshot)
        assertEquals(listOf(project), owner.savedIdeas)
        owner.open(CompanionRoute(Destination.DELEGATION, ProjectId("other")))
        assertNull(owner.binding)
        owner.open(CompanionRoute(Destination.DELEGATION, project))
        val editor = CompanionState(owner, checkNotNull(owner.binding))
        assertEquals(setOf(CompanionFeature.DRAFT), editor.binding.features)
        editor.idea = "Offline only"
        assertFalse(editor.canWrite)
        assertTrue(owner.stored.records.isEmpty())
        assertTrue(owner.requests.isEmpty())
        assertNull(restored.disconnected().drafts)
        assertTrue(restored.withDraftProjects(page.copy(projects = emptyList())).offlineProjects().isEmpty())
        assertTrue(restored.withDraftProjects(page.copy(features = names)).offlineProjects().isEmpty())
        val replacement = Grant(GrantId("other"), grant.credential, features)
        owner.restore(restored.copy(pairing = Pairing(pair.endpoint, host, replacement)))
        assertTrue(owner.savedIdeas.isEmpty())
        assertFalse(editor.current)
        assertEquals("", editor.idea)
    }

    @Test
    fun savedIdeaWorksOfflineButTheEditorCannotSubmitAfterReconnect() {
        val platform = object : MobilePlatform() {}
        platform.setForeground(true)
        val owner = MobileState(platform)
        val grants = listOf("monitor", "draft", "control")
        val phone = Pairing(pair.endpoint, host, Grant(pair.grant.grant, pair.grant.credential, grants))
        val idea = PrivateRecord(RecordKind.IDEA, host.instance, project, phone.grant.grant, "Local idea")
        owner.restore(PhoneState(phone, records = listOf(idea)))
        assertEquals(listOf(project), owner.savedIdeas)
        owner.open(CompanionRoute(Destination.DELEGATION, project))
        val editor = CompanionState(owner, checkNotNull(owner.binding))
        assertEquals("Local idea", editor.record(RecordKind.IDEA))
        assertFalse(editor.canWrite)
        assertFalse(editor.allows(CompanionFeature.CONTROL))
        val page = Page(grants, listOf(Project(project, "One")), 0, 0, 0, emptyList())
        owner.acceptRead(owner.beginRead(), Snapshot(Selection(), page, null, Feature.supported(grants)))
        assertFalse(editor.current)
        assertFalse(editor.canWrite)
        assertTrue(CompanionFeature.CONTROL in checkNotNull(owner.binding).features)
    }

    @Test
    fun revocationPurgesPrivateRecordsAndKeepsOnlyOriginalRequestIdentity() {
        val legacy = requestJson.decodeFromString<PhoneState>("{}")
        assertTrue(legacy.requests.isEmpty() && legacy.records.isEmpty())
        val operation = SavedOperation(host, pair.grant.grant, key)
        val record = PrivateRecord(RecordKind.BASELINE, host.instance, project, pair.grant.grant, "marker")
        val owner = MobileState(object : MobilePlatform() {})
        owner.restore(PhoneState(pair, requests = listOf(operation), records = listOf(record)))
        assertNull(owner.applyRevocation(pair, Failure.UNAUTHORIZED))
        assertEquals(1, owner.stored.records.size)
        val revoked = checkNotNull(owner.applyRevocation(pair, Failure.REVOKED))
        assertTrue(revoked.records.isEmpty())
        val saved = requestJson.decodeFromString<PhoneState>(requestJson.encodeToString(revoked)).requests.single()
        assertTrue(saved.unresolved)
        assertFalse(saved.belongsTo(Pairing(pair.endpoint, host.copy(boot = "second"), pair.grant)))
        assertFalse(saved.belongsTo(Pairing(pair.endpoint, host, Grant(GrantId("new"), pair.grant.credential, names))))
        assertFailsWith<IllegalArgumentException> { key.copy(feature = CompanionFeature.REVIEW) }
        assertFailsWith<IllegalArgumentException> { CompanionInput(Mode.STATUS, project, key = key) }
    }

    @Test
    fun terminalResultsRequireTheAdmittedKeyEvenWhenAnotherWriteFinishesFirst() {
        val requested = key.copy(feature = CompanionFeature.FEEDBACK, target = CompanionTarget.Task(TaskId("task")))
        val pending = SavedOperation(host, pair.grant.grant, requested, Outcome.PENDING)
        val other = pending.copy(key = requested.copy(operation = "b5ae9b17-6a40-4db7-ad58-b617cd39a64e"),
            state = Outcome.APPLIED)
        val wrongFeature = pending.copy(key = requested.copy(feature = CompanionFeature.CONTROL), state = Outcome.APPLIED)
        assertNull(listOf(other, pending, wrongFeature).terminalOperation(requested))
        val refused = pending.copy(state = Outcome.REFUSED)
        assertEquals(refused, listOf(refused, other, wrongFeature).terminalOperation(requested))
    }
}
