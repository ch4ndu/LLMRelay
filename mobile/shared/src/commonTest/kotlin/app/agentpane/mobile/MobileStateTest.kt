package app.agentpane.mobile

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlin.time.TestTimeSource
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch

class MobileStateTest {
    private val task = Task(ProjectId("garden"), TaskId("water"), "Water", "running", 100, 2, AttemptId("a"))
    private val manager = Recipient(AttemptId("a"), 2, SessionId("s"), 7)
    private val message = Message(GuidanceId("g"), 1, "First", 100, true, Delivery.QUEUED)
    private val detail = Detail(task, emptyList(), listOf(message), emptyList(), manager)
    private val selection = Selection(task = TaskInput(task.project, task.task))
    private val page = Page(listOf("monitor", "guidance", "permission"), listOf(Project(task.project, "Garden")), 1, 0, 0, listOf(task))
    private val snapshot = Snapshot(selection, page, detail, Feature.supported(page.features))
    private val host = Identity("mac", "boot")
    private val grant = Grant(GrantId("phone"), Secret("a".repeat(64)), page.features)
    private val endpoint = Endpoint("10.0.0.1", 1234, "b".repeat(64))
    private val key = Operation("bb34e32d-a710-4d51-8114-643ebc5806a3", task.project, task.task, Kind.GUIDE)

    @Test
    fun interruptedIconChangeNeedsAnExplicitRequestFromAnIdleCurrentWindow() {
        assertEquals(Accent.JADE, Accent.restored(null))
        assertEquals(Accent.JADE, Accent.restored("unknown"))
        val platform = object : MobilePlatform() {}.apply { setForeground(true) }
        val window = platform.window
        val state = MobileState(platform).apply { restore(PhoneState()) }
        val editor = PairingEditor(true, { platform.window }, { true }, state::pair)
        fun eligible() = state.canChangeIcon(window, platform.window, editor.takeIf { state.endpoint == null })
        var submissions = 0
        fun request(admitted: Boolean = eligible(), launcher: Launcher = Launcher(Accent.JADE)) {
            launcher.request(Accent.PERIWINKLE, admitted, ::eligible) { submissions++ }
        }

        val idle = eligible()
        request()
        assertEquals(1, submissions)
        editor.accept(window, editor.view, PairingIntent.Edit("manual"))
        val typed = eligible()
        request(idle)
        editor.accept(window, editor.view, PairingIntent.Edit(""))
        request(typed)
        editor.accept(window, editor.view, PairingIntent.Scan)
        request()
        editor.scanned(editor.view, ScanResult.Code("scanned"))
        request()
        val features = listOf("monitor", "chat")
        val phone = PhoneState(Pairing(endpoint, host, Grant(grant.grant, grant.credential, features)))
        state.restore(phone)
        val chat = Snapshot(Selection(), page.copy(features = features), null, Feature.supported(features), TestTimeSource().markNow())
        state.acceptRead(state.beginRead(), chat)
        state.show(Screen.MAC)
        assertTrue(eligible())
        val unsupported = Launcher(Accent.JADE, supported = false)
        request(launcher = unsupported)
        assertTrue(unsupported.pending(Accent.PERIWINKLE))
        state.open(CompanionRoute(Destination.CONVERSATION, task.project))
        assertEquals(Destination.CONVERSATION, state.destination)
        request()
        state.closeCompanion()

        val callbacks = mutableListOf<CompletableDeferred<Boolean>>()
        val native = object : PhoneAppearance {
            var installed = Accent.JADE
            override val iconNote = ""
            override val iconWaitHintAfter = Duration.ZERO
            override fun image(name: String) = null
            override suspend fun readAccent() = "Periwinkle"
            override suspend fun saveAccent(accent: Accent) = Unit
            override suspend fun launcher() = Launcher(installed)
            override suspend fun applyIcon(accent: Accent, current: () -> Boolean) =
                CompletableDeferred<Boolean>().also { callbacks.add(it) }.await()
        }
        val scope = CoroutineScope(Dispatchers.Unconfined)
        val appearance = AppearanceState(native, scope) { platform.window }
        fun resume() {
            assertTrue(scope.launch { appearance.restore(platform.window) }.isCompleted)
            appearance.open(platform.window)
        }
        fun send(intent: AppearanceIntent) = appearance.accept(checkNotNull(appearance.dialog), appearance.view, intent) {
            state.canChangeIcon(platform.window, platform.window, null)
        }
        resume()
        assertEquals(Accent.PERIWINKLE, appearance.view.accent)
        assertTrue(appearance.view.pending)
        send(AppearanceIntent.ApplyIcon)
        assertEquals(AppearanceProgress.WAITING_FOR_ICON, appearance.view.progress)
        send(AppearanceIntent.Close)
        send(AppearanceIntent.Select(Accent.VERMILION))
        assertTrue(appearance.view.changingIcon)
        platform.setForeground(false)
        platform.setForeground(true)
        state.restore(phone)
        assertTrue(state.canChangeIcon(platform.window, platform.window, null))
        request(idle)
        assertEquals(1, submissions)
        native.installed = Accent.PERIWINKLE
        assertTrue(appearance.reconcilingIcon(platform.window))
        resume()
        assertFalse(appearance.view.changingIcon || appearance.view.pending)
        assertEquals(1, callbacks.size)
        send(AppearanceIntent.Select(Accent.VERMILION))
        callbacks.first().complete(true)
        assertTrue(appearance.view.changingIcon)
        assertEquals(Accent.VERMILION, appearance.view.accent)
        native.installed = Accent.VERMILION
        callbacks[1].complete(true)
        assertFalse(appearance.view.changingIcon || appearance.view.pending)
    }

    @Test
    fun foregroundReadsExpireAndCannotOverwriteResumedState() {
        val platform = object : MobilePlatform() {}
        val state = MobileState(platform)
        state.restore(PhoneState(Pairing(endpoint, host, grant)))
        platform.setForeground(true)
        val clock = TestTimeSource()
        val view = snapshot.copy(selection = Selection(), detail = null, received = clock.markNow())
        state.acceptRead(state.beginRead(), view)
        assertTrue(state.online)
        clock += 10.seconds
        assertFalse(state.online)
        val beforeSleep = state.beginRead()
        platform.setForeground(false)
        state.invalidate()
        platform.setForeground(true)
        state.acceptRead(beforeSleep, view.copy(received = clock.markNow()))
        assertFalse(state.online)
        val slow = state.beginRead()
        val resumed = view.copy(received = clock.markNow())
        state.acceptRead(state.beginRead(), resumed)
        state.acceptRead(slow, view)
        assertTrue(state.online)
        assertEquals(resumed, state.snapshot)
        platform.setForeground(false)
        assertFalse(state.canAct)
    }

    @Test
    fun unresolvedIdentitySurvivesRevocationButCannotCrossGrantsOrBoots() {
        val item = Unresolved(host, grant.grant, key)
        val platform = object : MobilePlatform() {}
        val state = MobileState(platform)
        val pair = Pairing(endpoint, host, grant)
        state.restore(PhoneState(pair, listOf(item)))
        platform.setForeground(true)
        state.acceptRead(state.beginRead(), snapshot.copy(selection = Selection(), detail = null))
        val pending = state.beginRead()
        assertNull(state.applyRevocation(pair, Failure.UNAUTHORIZED))
        assertNull(state.applyRevocation(Pairing(endpoint, host, grant), Failure.REVOKED))
        assertTrue(state.online)
        val revoked = checkNotNull(state.applyRevocation(pair, Failure.REVOKED))
        state.acceptRead(pending, snapshot.copy(selection = Selection(), detail = null))
        assertNull(state.snapshot)
        assertNull(state.endpoint)
        assertFalse(state.online)
        val restored = requestJson.decodeFromString<PhoneState>(requestJson.encodeToString(revoked))
        assertEquals(item, restored.unresolved.single())
        assertFalse(item.belongsTo(restored.pairing))
        assertTrue(item.belongsTo(Pairing(endpoint, host, grant)))
        assertFalse(item.belongsTo(Pairing(endpoint, host.copy(boot = "next"), grant)))
        assertFalse(item.belongsTo(Pairing(endpoint, host.copy(instance = "other"), grant)))
        assertFalse(item.belongsTo(Pairing(endpoint, host, Grant(GrantId("other"), grant.credential, page.features))))
    }

    @Test
    fun onlyVerifiedDeliveryClosesDecision() {
        assertEquals("Cancelled · Open Watch on the Mac", Delivery.CANCELLED.label(Reason.WATCH))
        val decision = key.copy(kind = Kind.DECIDE)
        for (state in listOf(Delivery.RECORDED, Delivery.UNCERTAIN, Delivery.UNKNOWN, Delivery.ACKNOWLEDGED)) {
            assertFalse(Receipt(decision, state).confirmedFor(decision))
        }
        assertTrue(Receipt(decision, Delivery.DELIVERED).confirmedFor(decision))
        assertTrue(Receipt(decision, Delivery.REFUSED).confirmedFor(decision))
        assertFalse(Receipt(decision, Delivery.DELIVERED).confirmedFor(key))
        assertTrue(Receipt(key, Delivery.REFUSED).confirmedFor(key))
        for (state in listOf(Delivery.QUEUED, Delivery.ACKNOWLEDGED)) {
            assertFalse(Receipt(key, state).confirmedFor(key))
            assertTrue(Receipt(key, state, message.guidance).confirmedFor(key))
        }
        assertEquals("Recorded · delivery pending", Delivery.RECORDED.label())
        assertEquals("Written", Delivery.WRITTEN.label())
        assertEquals("Submitted", Delivery.SUBMITTED.label())
        assertEquals("Acknowledged", Delivery.ACKNOWLEDGED.label())
        assertEquals("Delivery uncertain · Connection lost", Delivery.UNCERTAIN.label(Reason.DISCONNECTED))
    }

    @Test
    fun onlyMatchingDecisionReceiptsReleaseTaskActions() {
        val decision = Unresolved(host, grant.grant, key.copy(kind = Kind.DECIDE))
        val phone = PhoneState(Pairing(endpoint, host, grant), listOf(decision))
        val platform = object : MobilePlatform() {}
        platform.setForeground(true)
        val state = MobileState(platform)
        state.restore(phone)
        state.show(Screen.TOOLS, selection.task)
        state.acceptRead(state.beginRead(), snapshot.copy(received = TestTimeSource().markNow()))
        assertTrue(state.online)
        assertTrue(state.canCheck(decision))
        assertFalse(state.canAct)

        val pending = Receipt(decision.key, Delivery.RECORDED)
        for ((receipt, label) in listOf(
            pending to "Recorded · delivery pending",
            pending.copy(reasonName = "REPLACED") to "Status unknown · Request replaced",
            pending.copy(reasonName = "UNKNOWN") to "Status unknown · Check the Mac",
            pending.copy(reasonName = "DISCONNECTED") to "Status unknown · Connection lost",
            pending.copy(guidance = message.guidance) to "Status unknown",
        )) {
            val reconciled = phone.reconciled(decision, receipt)
            assertEquals(label, receipt.statusLabel(confirmed = reconciled != null))
            assertNull(reconciled)
        }

        val delivered = Receipt(decision.key, Delivery.DELIVERED)
        val other = decision.key.copy(operation = "1212ed34-a710-4d51-8114-643ebc5806a3")
        assertNull(phone.reconciled(decision, delivered.copy(key = other)))
        assertNull(phone.reconciled(decision, delivered.copy(reasonName = "REPLACED")))
        assertNull(phone.reconciled(decision, Receipt(decision.key, Delivery.ACKNOWLEDGED, message.guidance)))
        for (receipt in listOf(delivered, Receipt(decision.key, Delivery.REFUSED))) {
            assertNull(phone.reconciled(decision, receipt.copy(reasonName = "DISCONNECTED")))
            assertNull(phone.reconciled(decision, receipt.copy(guidance = message.guidance)))
        }

        state.restore(checkNotNull(phone.reconciled(decision, delivered)))
        assertFalse(state.canCheck(decision))
        assertTrue(state.canAct)
    }

    @Test
    fun replacementClosesOnlyTheMatchingTerminalOperation() {
        val guidance = Unresolved(host, grant.grant, key)
        val decisionKey = key.copy(operation = "1212ed34-a710-4d51-8114-643ebc5806a3", kind = Kind.DECIDE)
        val decision = guidance.copy(key = decisionKey)
        val phone = PhoneState(Pairing(endpoint, host, grant), listOf(guidance, decision))
        val cancelled = Receipt(key, Delivery.CANCELLED, message.guidance, "REPLACED")
        val refused = Receipt(decision.key, Delivery.REFUSED, reasonName = "REPLACED")
        val uncertain = cancelled.copy(state = Delivery.UNCERTAIN)

        val afterCancellation = phone.reconciled(guidance, cancelled)
        assertEquals("Cancelled · Request replaced", cancelled.statusLabel(afterCancellation != null))
        assertEquals(listOf(decision), checkNotNull(afterCancellation).unresolved)
        val afterRefusal = phone.reconciled(decision, refused)
        assertEquals("Refused · Request replaced", refused.statusLabel(afterRefusal != null))
        assertEquals(listOf(guidance), checkNotNull(afterRefusal).unresolved)
        assertEquals(afterRefusal, phone.reconciled(decision, refused.copy(reasonName = null)))
        assertNull(phone.reconciled(decision, refused.copy(guidance = message.guidance)))

        val superseded = phone.reconciled(guidance, uncertain)
        assertEquals("Delivery uncertain · Request replaced", uncertain.statusLabel(superseded != null))
        assertNull(superseded)
        assertNull(phone.reconciled(guidance, cancelled.copy(state = Delivery.ACKNOWLEDGED)))
        assertNull(phone.reconciled(guidance, refused))
        assertNull(phone.reconciled(decision, refused.copy(state = Delivery.CANCELLED)))
        assertNull(phone.reconciled(guidance, cancelled.copy(state = Delivery.REFUSED)))
    }

    @Test
    fun managerReplyCannotFollowAnotherInvocationOrAReturnedPlan() {
        val bound = manager.copy(binding = "a".repeat(64))
        val question = detail.copy(summary = task.copy(waitName = "QUESTION"), manager = bound,
            question = QuestionId("question"), questionText = "Continue?", guidance = emptyList())
        val original = snapshot.copy(detail = question)
        val reply = Review(1, original, Kind.REPLY, "Continue")
        assertEquals(bound, assertIs<Change.Reply>(reply.revalidate(original)).recipient)
        for (recipient in listOf(manager, bound.copy(binding = "b".repeat(64)), bound.copy(generation = 3))) {
            assertNull(reply.revalidate(original.copy(detail = question.copy(manager = recipient))))
        }
        val returned = Detail(task.copy(phase = "ready", attempt = null), emptyList(), emptyList(), emptyList())
        assertNull(reply.revalidate(original.copy(detail = returned)))
    }

    @Test
    fun approvalWaitPreservesOnlyGrantedManagerActions() {
        val blocked = detail.copy(summary = task.copy(waitName = "BLOCKED"))
        val current = snapshot.copy(detail = blocked)
        val guide = Review(1, current, Kind.GUIDE, "Move on")
        val edit = Review(1, current, Kind.EDIT, "Second", message)
        val cancel = Review(1, current, Kind.CANCEL, message = message)
        assertEquals(Wait.BLOCKED, blocked.summary.wait)
        assertEquals(manager, assertIs<Change.Guide>(guide.revalidate(current)).recipient)
        assertEquals(message.revision, assertIs<Change.Edit>(edit.revalidate(current)).revision)
        assertEquals(message.guidance, assertIs<Change.Cancel>(cancel.revalidate(current)).guidance)

        val reserved = current.copy(detail = blocked.copy(guidance = listOf(message.copy(editable = false))))
        assertNull(edit.revalidate(reserved))
        assertNull(cancel.revalidate(reserved))
        for (unavailable in listOf(
            blocked.copy(manager = null),
            blocked.copy(manager = manager.copy(generation = 3)),
            blocked.copy(summary = task.copy(waitName = "WATCH")),
            blocked.copy(summary = task.copy(waitName = "UNKNOWN")),
            blocked.copy(summary = task.copy(waitName = "QUESTION")),
        )) {
            val next = current.copy(detail = unavailable)
            assertNull(guide.revalidate(next))
            assertNull(edit.revalidate(next))
            assertNull(cancel.revalidate(next))
        }
    }

    @Test
    fun guidanceRechecksRecipientAndRevisionBeforeEdits() {
        val guide = Review(1, snapshot, Kind.GUIDE, "Move on")
        assertEquals(manager, assertIs<Change.Guide>(guide.revalidate(snapshot)).recipient)
        assertNull(guide.revalidate(snapshot.copy(detail = detail.copy(manager = manager.copy(taskVersion = 8)))))
        assertNull(guide.revalidate(snapshot.copy(features = setOf(Feature.MONITOR))))
        val edit = Review(1, snapshot, Kind.EDIT, "Second", message)
        val cancel = Review(1, snapshot, Kind.CANCEL, message = message)
        assertEquals(1L, assertIs<Change.Edit>(edit.revalidate(snapshot)).revision)
        assertEquals(message.guidance, assertIs<Change.Cancel>(cancel.revalidate(snapshot)).guidance)
        for (changed in listOf(message.copy(revision = 2), message.copy(editable = false), message.copy(state = Delivery.UNKNOWN))) {
            val next = snapshot.copy(detail = detail.copy(guidance = listOf(changed)))
            assertNull(edit.revalidate(next))
            assertNull(cancel.revalidate(next))
        }
    }

    @Test
    fun guidanceKeepsOnlyUnreservedInputAndRejectsDuplicateTaps() {
        val platform = object : MobilePlatform() {}
        platform.setForeground(true)
        val owner = MobileState(platform)
        owner.restore(PhoneState(Pairing(endpoint, host, grant)))
        owner.show(Screen.GUIDE, selection.task)
        owner.acceptRead(owner.beginRead(), snapshot)
        val editor = taskActions(owner, Screen.GUIDE)
        editor.accept(editor.view, snapshot, TaskIntent.Type("First draft"))
        val first = editor.view
        editor.accept(first, snapshot, TaskIntent.Type("Edited draft"))
        editor.accept(first, snapshot, TaskIntent.Send)
        assertTrue(owner.canAct)
        editor.accept(editor.view, snapshot, TaskIntent.Send)
        // A fresh snapshot alone cannot admit work without an observing foreground session.
        assertFalse(editor.view.sending)
        assertEquals("Edited draft", editor.view.draft)
        assertTrue(owner.unresolved.isEmpty())

        var calls = 0
        var active: () -> Boolean = { false }
        val pending = TaskActionState(owner.epoch, { snapshot }, { true }) { review, current ->
            calls++
            active = current
            assertEquals("Edited draft", assertIs<Change.Guide>(review.revalidate(snapshot)).text)
            true
        }
        pending.accept(pending.view, snapshot, TaskIntent.Type(editor.view.draft))
        val shown = pending.view
        pending.accept(shown, snapshot, TaskIntent.Send)
        pending.accept(shown, snapshot, TaskIntent.Send)
        pending.accept(shown, snapshot, TaskIntent.Type("Late edit"))
        pending.reconcile(busy = true)
        assertTrue(active())
        assertEquals(1, calls)
        assertEquals("Edited draft", pending.view.draft)
        pending.close()
        assertFalse(active())
        assertEquals("", pending.view.draft)
    }

    @Test
    fun changedPromptCannotRegainConsentWhenTheOriginalReturns() {
        val tool = Tool(manager.attempt, 2, manager.session, RequestId("r"), "boot", 1)
        val permission = Permission(tool, "provider", "worker", "check", "workspace", 100)
        val original = snapshot.copy(detail = detail.copy(permissions = listOf(permission)))
        var live = original
        val editor = TaskActionState(1, { live }, { true }) { _, _ -> error("Stale approval") }
        editor.accept(editor.view, original, TaskIntent.Decide(permission, Decision.ALLOW_ONCE))
        val shown = editor.view
        live = snapshot
        editor.reconcile(busy = false)
        assertTrue(editor.view.expired)
        live = original
        editor.accept(shown, original, TaskIntent.Confirm)
        editor.accept(editor.view, original, TaskIntent.Confirm)
        editor.accept(editor.view, original, TaskIntent.Back)
        assertNull(editor.view.confirming)
        editor.accept(editor.view, original, TaskIntent.Decide(permission, Decision.DENY))
        editor.accept(shown, original, TaskIntent.Confirm)
        assertEquals(Decision.DENY, editor.view.confirming?.decision)
    }

    @Test
    fun confirmationBindsBothTheToolAndDisplayedContext() {
        val tool = Tool(manager.attempt, 2, manager.session, RequestId("r"), "boot", 1)
        fun view(target: Tool = tool, command: String = "check", workspace: String = "Original checkout · .") = snapshot.copy(
            detail = detail.copy(permissions = listOf(Permission(target, "provider", "worker", command, workspace, 100))),
        )
        val original = view()
        for (decision in Decision.entries) {
            val permission = checkNotNull(original.detail).permissions.single()
            val review = Review(1, original, Kind.DECIDE, permission = permission, decision = decision)
            val change = assertIs<Change.Decide>(review.revalidate(view()))
            assertEquals(tool, change.target)
            assertEquals(decision, change.decision)
            assertNull(review.revalidate(view(tool.copy(revision = 2))))
            assertNull(review.revalidate(view(tool.copy(session = SessionId("other")))))
            assertNull(review.revalidate(view(command = "different")))
            val separate = view(workspace = "Separate working copy · .")
            assertNull(review.revalidate(separate))
            val separatePermission = checkNotNull(separate.detail).permissions.single()
            val second = Review(1, separate, Kind.DECIDE, permission = separatePermission, decision = decision)
            assertIs<Change.Decide>(second.revalidate(separate))
            assertNull(second.revalidate(original))
            assertNull(review.revalidate(snapshot))
        }
    }
}
