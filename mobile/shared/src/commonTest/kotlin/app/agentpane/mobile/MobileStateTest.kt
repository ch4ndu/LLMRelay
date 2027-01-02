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
    fun monitorFiltersFollowPagingRefreshPermissionReviewAndBack() {
        val platform = object : MobilePlatform() {}.apply { setForeground(true) }
        val state = MobileState(platform)
        state.restore(PhoneState(Pairing(endpoint, host, grant)))
        val waiting = task.copy(
            group = QueueGroup.NEEDS, waitName = "PERMISSION", priority = -7L, owner = TaskOwner.USER,
            next = TaskNext.REVIEW_PERMISSION, reviewReason = ReviewReason.DELIVERY_FAILED,
        )
        val first = page.copy(
            total = 26, needsCount = 26, scopedTotal = 26, queueViewVersion = 1,
            tasks = List(25) { waiting.copy(task = TaskId("item-$it")) },
        )
        val second = first.copy(offset = 25, tasks = listOf(waiting))
        fun receive(page: Page, detail: Detail? = null): Snapshot {
            val ticket = state.beginRead()
            page.validate(ticket.input())
            val view = Snapshot(ticket.selection, page, detail, snapshot.features)
            state.acceptRead(ticket, view)
            return checkNotNull(state.snapshot)
        }

        val original = receive(first)
        val late = state.beginRead()
        val filters = QueueFilters(QueueGroup.NEEDS, -7)
        state.monitor(original, MonitorIntent.Filter(filters))
        state.acceptRead(late, original)
        assertNull(state.snapshot)
        assertEquals(QueueInput(0, 25, false, 1, QueueGroup.NEEDS, -7), state.beginRead().input())
        val filtered = receive(first)
        state.monitor(original, MonitorIntent.Next)
        assertEquals(0, state.offset)
        state.monitor(filtered, MonitorIntent.Next)
        assertEquals(25, state.offset)
        val refreshed = receive(second)
        state.monitor(refreshed, MonitorIntent.Open(TaskInput(task.project, task.task)))
        val tool = Tool(manager.attempt, 2, manager.session, RequestId("one"), host.boot, 1)
        val permissions = listOf(tool, tool.copy(request = RequestId("two"))).map {
            Permission(it, "provider", "worker", "git status", "Separate working copy · .", 100)
        }
        val current = receive(second, detail.copy(summary = waiting, permissions = permissions, watchRequired = true))
        assertEquals(1, current.page.tasks.size)
        assertEquals("26 of 26 tasks · 26 need you", current.queueSummary(state.online))
        assertEquals(permissions, current.detail?.permissions)
        assertEquals("Open Watch on the Mac", current.detail?.additionalWatch)
        assertEquals("The review request could not be delivered.", current.detail?.summary?.reviewReason?.explanation())
        state.monitor(current, MonitorIntent.Permissions)
        assertEquals(Screen.TOOLS, state.screen)
        val editor = taskActions(state, Screen.TOOLS)
        editor.accept(editor.view, current, TaskIntent.Decide(permissions.last(), Decision.ALLOW_ONCE))
        val review = checkNotNull(editor.view.confirming)
        assertEquals("git status", review.permission?.command)
        assertEquals("Separate working copy · .", review.permission?.workspace)
        val change = assertIs<Change.Decide>(review.revalidate(current))
        assertEquals(permissions.last().target, change.target)
        assertEquals(key.copy(kind = Kind.DECIDE), review.action(change, key.operation).key)
        assertNull(review.revalidate(current.copy(selection = selection)))
        assertNull(review.revalidate(current.copy(features = setOf(Feature.MONITOR))))
        state.back()
        assertEquals(Screen.TEAM, state.screen)
        assertEquals("Open Watch on the Mac", state.snapshot?.detail?.additionalWatch)
        val macOnly = detail.copy(summary = waiting.copy(next = TaskNext.OPEN_MAC), manager = null, watchRequired = true)
        val held = receive(second, macOnly.copy(recoveryRequired = true))
        assertEquals("Recovery needed · Open the task on the Mac", held.detail?.additionalRecovery)
        val beforeRecovery = state.beginRead()
        val recovered = receive(second, macOnly)
        state.acceptRead(beforeRecovery, held)
        assertEquals(recovered, state.snapshot)
        assertNull(state.snapshot?.detail?.additionalRecovery)
        assertEquals("Open Watch on the Mac", state.snapshot?.detail?.additionalWatch)
        state.back()
        assertEquals(Screen.QUEUE, state.screen)
        assertEquals(filters, state.filters)
        assertEquals(25, state.offset)
        state.monitor(receive(second), MonitorIntent.Filter(QueueFilters()))
        assertEquals(QueueInput(0, 25, false), state.beginRead().input())
    }

    @Test
    fun onlyCurrentQuestionDetailCanOfferAReplyAcrossBackAndReload() {
        val state = MobileState(object : MobilePlatform() {}.apply { setForeground(true) })
        val pair = Pairing(endpoint, host, grant)
        state.restore(PhoneState(pair))
        val row = task.copy(
            waitName = "QUESTION", group = QueueGroup.NEEDS, priority = 0,
            owner = TaskOwner.USER, next = TaskNext.CHECK_QUESTION,
        )
        val list = page.copy(tasks = listOf(row), needsCount = 1, scopedTotal = 1, queueViewVersion = 1)
        val listed = Snapshot(Selection(), list, null, snapshot.features)
        state.acceptRead(state.beginRead(), listed)
        val check = "You · Check the question or answer status"
        assertEquals(check, list.tasks.single().nextStep(listed.features))
        state.monitor(listed, MonitorIntent.Open(TaskInput(task.project, task.task)))
        val answerable = detail.copy(
            summary = row.copy(next = TaskNext.REPLY), question = QuestionId("current"),
            questionText = "Continue?", guidance = emptyList(),
        )
        val opened = listed.copy(selection = selection, detail = answerable)
        state.acceptRead(state.beginRead(), opened)
        fun label(): String? {
            val current = state.taskSnapshot(Screen.TEAM, state.epoch) ?: return null
            val shown = current.detail ?: return null
            return shown.summary.nextStep(current.features, shown, state.taskActionPending)
        }
        assertEquals("You · Reply to Manager", label())
        state.monitor(opened, MonitorIntent.Guidance)
        val guide = checkNotNull(state.taskSnapshot(Screen.GUIDE, state.epoch))
        val reply = Review(state.epoch, guide, Kind.REPLY, "Continue")
        assertEquals(answerable.question, assertIs<Change.Reply>(reply.revalidate(guide)).question)
        val monitorOnly = setOf(Feature.MONITOR)
        assertEquals("You · Check the question on the Mac", answerable.summary.nextStep(monitorOnly, answerable))
        assertNull(reply.revalidate(guide.copy(features = monitorOnly)))
        val watching = answerable.copy(
            summary = row.copy(waitName = "WATCH", next = TaskNext.WATCH), watchRequired = true, guidance = listOf(message),
        )
        val watched = guide.copy(detail = watching)
        assertEquals("You · Open Watch on the Mac", watching.summary.nextStep(watched.features, watching))
        assertEquals("Reply to Manager", watching.guidanceLabel(watched.features, pending = false))
        assertEquals("View guidance status", watching.guidanceLabel(monitorOnly, pending = false))
        val sent = mutableListOf<Change?>()
        val editor = TaskActionState(state.epoch, { watched }, { true }) { review, _ -> sent.add(review.revalidate(watched)) }
        editor.accept(editor.view, watched, TaskIntent.Edit(message))
        assertNull(editor.view.editing)
        editor.accept(editor.view, watched, TaskIntent.Type("Continue"))
        editor.accept(editor.view, watched, TaskIntent.Send)
        val answer = assertIs<Change.Reply>(sent.single())
        assertEquals(manager, answer.recipient)
        assertEquals(watching.question, answer.question)
        for (kind in listOf(Kind.GUIDE, Kind.EDIT, Kind.CANCEL)) {
            assertNull(Review(state.epoch, watched, kind, "Other", message).revalidate(watched))
        }
        val watchOnly = watching.copy(question = null, questionText = null)
        val watchedReply = Review(state.epoch, watched, Kind.REPLY, "Continue")
        for (changed in listOf(
            watchOnly, watchOnly.copy(manager = null), watching.copy(manager = manager.copy(generation = 3)),
            watching.copy(question = QuestionId("other")),
        )) assertNull(watchedReply.revalidate(watched.copy(detail = changed)))
        val watchOnlyView = watched.copy(detail = watchOnly)
        assertNull(Review(state.epoch, watchOnlyView, Kind.GUIDE, "Other").revalidate(watchOnlyView))
        state.back()
        assertEquals("You · Reply to Manager", label())
        val slow = state.beginRead()
        val answered = opened.copy(detail = detail.copy(summary = answerable.summary))
        state.acceptRead(state.beginRead(), answered)
        state.acceptRead(slow, opened)
        assertEquals("You · View guidance status", label())
        assertNull(reply.revalidate(answered))
        state.invalidate()
        assertNull(label())
        val pending = Unresolved(host, grant.grant, key.copy(kind = Kind.REPLY))
        state.restore(PhoneState(pair, listOf(pending)))
        state.acceptRead(state.beginRead(), opened)
        assertFalse(state.canAct)
        assertEquals("You · View guidance status", label())
        state.back()
        val oldList = listed.copy(page = list.copy(tasks = listOf(answerable.summary)))
        state.acceptRead(state.beginRead(), oldList)
        assertEquals(check, checkNotNull(state.snapshot).page.tasks.single().nextStep(oldList.features))
    }

    @Test
    fun frozenDecisionsStayHistoricalAndNeverHideTheTask() {
        fun reply(metadata: String?): Reply<Detail> {
            val field = if (metadata == null) "" else ",\"frozenDecisions\":$metadata"
            val summary = """{"project":"garden","task":"water","title":"Water","phase":"ready","updatedAt":100,"slots":0,
                "attempt":"a","group":"WAITING","priority":0,"owner":"MAC","next":"WAIT"}"""
            return decodeMonitorReply<Detail>(
                """{"version":1,"host":{"instance":"mac","boot":"boot"},"grant":"phone",
                    "data":{"summary":$summary,"team":[],"guidance":[],"permissions":[]$field}}""",
            )
        }
        fun read(metadata: String?) = checkNotNull(reply(metadata).data)

        val plain = read(null)
        assertNull(plain.frozenDecisions)
        val success = reply("""{"status":"FROZEN","count":2,"frozenAt":60000,"later":"ignored"}""")
        assertTrue(success.matchesScope(host, grant.grant))
        assertFalse(success.matchesScope(host.copy(boot = "new"), grant.grant))
        assertFalse(success.matchesScope(host, GrantId("other")))
        assertFalse(success.matchesScope(host, null))
        val recorded = checkNotNull(success.data)
        assertEquals(FrozenDecisions(FrozenDecisionStatus.FROZEN, 2, 60_000), recorded.frozenDecisions)
        assertEquals("2 decisions included · Saved 1 min ago", recorded.frozenDecisions?.historyLabel(120_000))
        val omitted = read("""{"status":"OMITTED","count":0,"frozenAt":60000}""")
        assertEquals(
            "0 decisions included · Selected decisions omitted · Saved 1 min ago",
            omitted.frozenDecisions?.historyLabel(120_000),
        )
        for (invalid in listOf(
            "null", "[]", "\"FROZEN\"", "{}",
            """{"status":"CURRENT","count":1,"frozenAt":1}""",
            """{"status":null,"count":1,"frozenAt":1}""",
            """{"status":"FROZEN","count":0,"frozenAt":1}""",
            """{"status":"FROZEN","count":17,"frozenAt":1}""",
            """{"status":"FROZEN","count":"1","frozenAt":1}""",
            """{"status":"FROZEN","count":1.5,"frozenAt":1}""",
            """{"status":"OMITTED","count":1,"frozenAt":1}""",
            """{"status":"FROZEN","count":1}""",
            """{"status":"FROZEN","count":1,"frozenAt":null}""",
            """{"status":"FROZEN","count":1,"frozenAt":-1}""",
        )) {
            val shown = read(invalid)
            assertNull(shown.frozenDecisions, invalid)
            assertEquals(plain.summary, shown.summary)
        }
        assertNull(recorded.copy(summary = recorded.summary.copy(attempt = null)).frozenDecisions)

        val features = setOf(Feature.MONITOR)
        for (detail in listOf(plain, recorded, omitted)) {
            assertEquals("Mac · Waiting", detail.summary.nextStep(features, detail))
        }

        val state = MobileState(object : MobilePlatform() {}.apply { setForeground(true) })
        state.restore(PhoneState(Pairing(endpoint, host, grant)))
        state.show(Screen.TEAM, selection.task)
        fun view(detail: Detail) = snapshot.copy(detail = detail, features = features)
        val late = state.beginRead()
        state.acceptRead(state.beginRead(), view(plain))
        state.acceptRead(late, view(recorded))
        assertNull(state.snapshot?.detail?.frozenDecisions)
        state.acceptRead(state.beginRead(), view(recorded))
        assertEquals(2, state.taskSnapshot(Screen.TEAM, state.epoch)?.detail?.frozenDecisions?.count)
        state.invalidate()
        assertFalse(state.online)
        assertNull(state.taskSnapshot(Screen.TEAM, state.epoch))

        for (pair in listOf(
            Pairing(endpoint, host.copy(boot = "new"), grant),
            Pairing(endpoint, host, Grant(GrantId("other"), grant.credential, grant.features)),
        )) {
            val previous = state.beginRead()
            state.restore(PhoneState(pair))
            state.show(Screen.TEAM, selection.task)
            state.acceptRead(previous, view(recorded))
            assertNull(state.snapshot)
        }
    }

    @Test
    fun needsYouWorksWithMonitorAloneAndRediscoversSupportAfterDisconnect() {
        val platform = object : MobilePlatform() {}.apply { setForeground(true) }
        val state = MobileState(platform)
        val features = listOf("monitor")
        val pair = Pairing(endpoint, host, Grant(grant.grant, grant.credential, features))
        state.restore(PhoneState(pair))
        state.show(Screen.NEEDS, offset = 0)
        val blocked = task.copy(
            waitName = "BLOCKED", group = QueueGroup.NEEDS, priority = Long.MAX_VALUE,
            owner = TaskOwner.USER, next = TaskNext.OPEN_MAC,
        )
        val tasks = page.copy(features = features, tasks = listOf(blocked), needsCount = 1, queueViewVersion = 1, scopedTotal = 4)
        val ticket = state.beginRead()
        assertEquals(QueueInput(0, 25, true), ticket.input())
        val shown = Snapshot(ticket.selection, tasks, null, setOf(Feature.MONITOR))
        state.acceptRead(ticket, shown)
        assertEquals("You · Open the task on the Mac", blocked.nextStep(shown.features))
        state.monitor(shown, MonitorIntent.Open(TaskInput(blocked.project, blocked.task)))
        assertEquals(Screen.TEAM, state.screen)
        val opened = state.beginRead()
        val readOnly = Detail(blocked, emptyList(), emptyList(), emptyList())
        state.acceptRead(opened, shown.copy(selection = opened.selection, detail = readOnly))
        state.back()
        assertEquals(Screen.NEEDS, state.screen)
        state.acceptRead(state.beginRead(), shown)
        state.monitor(shown, MonitorIntent.Filter(QueueFilters(priority = Long.MAX_VALUE)))
        val pending = state.beginRead()
        assertEquals(QueueInput(0, 25, true, 1, priority = Long.MAX_VALUE), pending.input())
        state.invalidate()
        state.acceptRead(pending, shown.copy(selection = pending.selection))
        assertNull(state.snapshot)
        assertEquals(QueueInput(0, 25, true), state.beginRead().input())
        state.restore(PhoneState(Pairing(endpoint, host.copy(boot = "new"), grant)))
        assertFalse(state.filters.active)
        val empty = tasks.copy(total = 0, needsCount = 0, tasks = emptyList())
        val clear = Snapshot(Selection(), empty.copy(scopedTotal = 0), null, shown.features)
        state.acceptRead(state.beginRead(), clear)
        assertEquals("0 tasks · 0 need you", clear.queueSummary(state.online))
        state.invalidate()
        assertEquals("Task counts unconfirmed", clear.queueSummary(state.online))
        assertEquals("Task counts unconfirmed", clear.copy(features = emptySet()).queueSummary(true))
    }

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
        val saved = Receipt(decision.key, decisionRecorded = true)
        for ((receipt, label) in listOf(
            saved to "Decision saved on the Mac · Delivery unknown · Command outcome unconfirmed",
            saved.copy(decisionRecorded = null) to "Status unknown",
            saved.copy(guidance = message.guidance) to "Status unknown",
            saved.copy(reasonName = "REPLACED") to "Status unknown · Request replaced",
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
        assertEquals("Decision delivered · Command outcome unconfirmed", delivered.statusLabel(confirmed = true))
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
        assertTrue(checkNotNull(uncertain.followUp()).endsWith("Nothing will be sent again."))
        assertNull(cancelled.followUp())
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
        fun view(
            target: Tool = tool,
            command: String = "check",
            workspace: String = "Original checkout · .",
            denyOnly: Boolean = false,
        ) = snapshot.copy(
            detail = detail.copy(
                permissions = listOf(Permission(target, "provider", "worker", command, workspace, 100, denyOnly)),
            ),
        )
        val original = view()
        val restricted = view(denyOnly = true)
        val restrictedPermission = checkNotNull(restricted.detail).permissions.single()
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
            assertNull(review.revalidate(restricted))
            val denial = Review(1, restricted, Kind.DECIDE, permission = restrictedPermission, decision = decision)
            assertEquals(decision == Decision.DENY, denial.revalidate(restricted) != null)
            assertNull(denial.revalidate(original))
        }
        var live = restricted
        val editor = TaskActionState(1, { live }, { true }) { _, _ -> error("Unsupported decision") }
        editor.accept(editor.view, restricted, TaskIntent.Decide(restrictedPermission, Decision.ALLOW_ONCE))
        assertNull(editor.view.confirming)
        val forged = checkNotNull(original.detail).permissions.single()
        editor.accept(editor.view, restricted, TaskIntent.Decide(forged, Decision.ALLOW_ONCE))
        assertNull(editor.view.confirming)
        editor.accept(editor.view, restricted, TaskIntent.Decide(restrictedPermission, Decision.DENY))
        assertEquals(Decision.DENY, editor.view.confirming?.decision)
        live = original
        editor.accept(editor.view, restricted, TaskIntent.Confirm)
        assertTrue(editor.view.expired)
    }
}
