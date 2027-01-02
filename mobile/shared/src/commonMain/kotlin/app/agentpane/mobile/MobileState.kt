package app.agentpane.mobile

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlin.time.Clock
import kotlin.time.TimeMark
import kotlin.time.TimeSource
import kotlin.uuid.Uuid
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

internal enum class Screen(val title: String) {
    QUEUE("Monitor"), TEAM("Task and team"), NEEDS("Needs you"), MAC("Mac"),
    GUIDE("Manager guidance"), TOOLS("Task permissions")
}

internal data class Selection(
    val needs: Boolean = false,
    val offset: Int = 0,
    val task: TaskInput? = null,
    val filters: QueueFilters = QueueFilters(),
)

internal data class ReadTicket(val selection: Selection, val epoch: Long, val queueView: Boolean = false) {
    fun accepts(selection: Selection, epoch: Long, active: Boolean) =
        active && this.selection == selection && this.epoch == epoch

    fun input(): QueueInput {
        val filters = selection.filters
        if (!filters.active) return QueueInput(selection.offset, QUEUE_LIMIT, selection.needs)
        if (!queueView) return QueueInput(0, QUEUE_LIMIT, selection.needs)
        return QueueInput(selection.offset, QUEUE_LIMIT, selection.needs, 1, filters.group, filters.priority)
    }
}

private fun TimeMark.recent() = elapsedNow().inWholeSeconds < 10

private data class CompanionResponse(val binding: CompanionBinding, val received: TimeMark)

private const val UNCONFIRMED_REQUEST = "The Mac did not confirm this request. Choose Check request status again."
private const val REFRESH_FAILED = "Could not refresh the task list. Refresh to check the latest activity."

internal data class Snapshot(
    val selection: Selection,
    val page: Page,
    val detail: Detail?,
    val features: Set<Feature>,
    val received: TimeMark = TimeSource.Monotonic.markNow(),
) {
    fun current(selection: Selection) = this.selection == selection && received.recent()
}

internal fun Unresolved.belongsTo(pair: Pairing?) = pair != null && pair.host == host && pair.grant.grant == grant

internal fun Receipt.confirmedFor(key: Operation): Boolean {
    if (this.key != key || reason == Reason.UNKNOWN) return false
    if (key.kind == Kind.DECIDE && guidance != null) return false
    if (reason == Reason.REPLACED) {
        return when (key.kind) {
            Kind.DECIDE -> state == Delivery.REFUSED
            Kind.GUIDE, Kind.REPLY, Kind.EDIT, Kind.CANCEL -> state == Delivery.CANCELLED
        }
    }
    return when (state) {
        Delivery.REFUSED -> key.kind != Kind.DECIDE || reason == null
        Delivery.DELIVERED -> key.kind == Kind.DECIDE && reason == null
        Delivery.CANCELLED -> key.kind != Kind.DECIDE
        Delivery.QUEUED, Delivery.WRITTEN, Delivery.SUBMITTED, Delivery.ACKNOWLEDGED ->
            key.kind != Kind.DECIDE && key.kind != Kind.CANCEL && guidance != null
        Delivery.RECORDED, Delivery.UNKNOWN, Delivery.UNCERTAIN -> false
    }
}

internal fun PhoneState.reconciled(item: Unresolved, receipt: Receipt): PhoneState? {
    if (!item.belongsTo(pairing) || item !in unresolved || !receipt.confirmedFor(item.key)) return null
    return copy(unresolved = unresolved - item)
}

internal fun Receipt.statusLabel(confirmed: Boolean): String = when {
    confirmed && key.kind == Kind.DECIDE && state == Delivery.DELIVERED ->
        "Decision delivered · Command outcome unconfirmed"
    confirmed || state == Delivery.UNCERTAIN -> state.label(reason)
    key.kind == Kind.DECIDE && state == Delivery.RECORDED && guidance == null && reason == null -> state.label()
    key.kind == Kind.DECIDE && state == Delivery.UNKNOWN && decisionRecorded == true && guidance == null && reason == null ->
        "Decision saved on the Mac · Delivery unknown · Command outcome unconfirmed"
    else -> Delivery.UNKNOWN.label(reason)
}

internal fun Receipt.followUp(): String? =
    if (key.kind != Kind.DECIDE && state == Delivery.UNCERTAIN && reason == Reason.REPLACED) {
        "This message was later changed or replaced, so its delivery can’t be confirmed. " +
            "Check its status again, or check the Mac and remove the reminder. Nothing will be sent again."
    } else null

internal fun nowMillis() = Clock.System.now().toEpochMilliseconds()

internal suspend fun dispatchOnce(
    item: Unresolved,
    persist: suspend (Unresolved) -> Unit,
    stillCurrent: () -> Boolean,
    send: suspend () -> Reply<Receipt>,
    lookup: suspend (Unresolved) -> Unit,
): Reply<Receipt>? {
    persist(item)
    currentCoroutineContext().ensureActive()
    if (!stillCurrent()) return null
    val result = try {
        send()
    } catch (cancelled: CancellationException) {
        throw cancelled
    } catch (_: Exception) {
        currentCoroutineContext().ensureActive()
        null
    }
    // A final peer check can fail even after the Mac has committed the action.
    if (result != null && result.error != Failure.UNKNOWN && result.error != Failure.BLOCKED) return result
    currentCoroutineContext().ensureActive()
    lookup(item)
    return null
}

internal class Rejected(val failure: Failure) : Exception()
private class StorageFailure : Exception()
internal fun <T : Any> Reply<T>.value(): T = data ?: throw Rejected(error ?: Failure.UNKNOWN)

internal class MobileState(private val platform: MobilePlatform) {
    private var phone by mutableStateOf<PhoneState?>(null)
    private var observedWrite = phoneWrites.value
    internal val storageCurrent get() = observedWrite == phoneWrites.value
    private var session: CoroutineScope? = null
    private var sessionWindow: AccessWindow? = null
    private var restoredWindow by mutableStateOf<AccessWindow?>(null)
    private var failedWindow by mutableStateOf<AccessWindow?>(null)
    private var readWindow by mutableStateOf<AccessWindow?>(null)
    private class Enrollment(val endpoint: Endpoint, val host: Identity, val pending: Pending)
    private var enrollment by mutableStateOf<Enrollment?>(null)
    private var statusIndex = 0
    private var revision by mutableStateOf(0L)
    private var selected by mutableStateOf(Selection())
    private var last by mutableStateOf<Snapshot?>(null)
    private var pendingRead: ReadTicket? = null
    private var pendingWindow: AccessWindow? = null
    private var queueViewWindow: AccessWindow? = null
    private var connected by mutableStateOf(false)
    private var route by mutableStateOf<CompanionRoute?>(null)
    private var companionIndex = 0
    private var response by mutableStateOf<CompanionResponse?>(null)
    // After starting a fresh conversation, the earlier reminder can still await acknowledgement.
    private val failedChecks = mutableStateMapOf<CompanionKey, CompanionBinding>()
    internal val inboxTap get() = platform.inboxTap
    var choosing by mutableStateOf<Destination?>(null)
        private set
    val destination get() = route?.destination
    private var parent: CompanionRoute? = null
    private var fromInbox: CompanionRoute? = null

    internal val stored get() = checkNotNull(phone)
    internal val alerts get() = platform.alerts
    val requests get() = phone?.requests.orEmpty()
    val companionFeatures: Set<CompanionFeature>
        get() = CompanionFeature.supported(snapshot?.page?.features.orEmpty()) intersect
            CompanionFeature.supported(phone?.pairing?.grant?.features.orEmpty())

    // A scoped reply can keep this screen alive during refresh. Only the queue grants fresh actions.
    private fun continuingBinding(page: Page?): CompanionBinding? {
        val reply = response ?: return null
        val expected = reply.binding
        val pair = phone?.pairing ?: return null
        if (!ready || !connected || !reply.received.recent() || expected.epoch != revision ||
            expected.route != route || expected.host != pair.host || expected.grant != pair.grant.grant ||
            expected.endpoint != pair.endpoint || page == null ||
            Feature.MONITOR !in Feature.supported(page.features) ||
            page.projects.none { it.project == expected.route.project }) return null
        val granted = CompanionFeature.supported(page.features) intersect CompanionFeature.supported(pair.grant.features)
        val allowed = expected.route.destination.permissionsFor(expected.route.target, granted, true)
        return expected.takeIf { allowed == it.features }
    }

    val binding: CompanionBinding?
        get() {
            val current = route ?: return null
            val pair = phone?.pairing ?: return null
            if (!ready) return null
            if (!online) continuingBinding(snapshot?.page)?.let { return it }
            val allowed = permissions(current)
            if (allowed.isEmpty()) return null
            return CompanionBinding(pair.host, pair.grant.grant, pair.endpoint, current, revision, allowed)
        }

    val savedIdeas: List<ProjectId>
        get() = if (ready && snapshot == null) phone?.offlineProjects().orEmpty() else emptyList()

    // Only the local text survives a new binding. Reviews and write authority never do.
    private val ideaBuffers = mutableStateMapOf<ProjectId, String>()

    internal fun idea(expected: CompanionBinding): String {
        if (binding != expected || CompanionFeature.DRAFT !in expected.features) return ""
        return ideaBuffers[expected.route.project] ?: localIdea(expected.route.project).orEmpty()
    }

    internal fun editIdea(expected: CompanionBinding, text: String) {
        if (binding == expected && CompanionFeature.DRAFT in expected.features) {
            ideaBuffers[expected.route.project] = text
        }
    }

    private fun permissions(next: CompanionRoute): Set<CompanionFeature> {
        if (snapshot == null && next.destination == Destination.DELEGATION &&
            next.target == CompanionTarget.Project && next.project in savedIdeas) {
            return setOf(CompanionFeature.DRAFT)
        }
        if (!pageHasProject(next.project)) return emptySet()
        return next.destination.permissionsFor(next.target, companionFeatures, online)
    }

    internal fun localIdea(project: ProjectId): String? {
        val pair = phone?.pairing ?: return null
        if (!ready || CompanionFeature.DRAFT !in CompanionFeature.supported(pair.grant.features)) return null
        return stored.records.singleOrNull { it.kind == RecordKind.IDEA && it.instance == pair.host.instance &&
            it.project == project && it.grant == pair.grant.grant }?.value
    }

    internal fun updateRecord(expected: CompanionBinding, kind: RecordKind, value: String?, saved: () -> Unit): Boolean {
        if (kind.feature !in expected.features || binding != expected) return false
        return tryRunOnce {
            val previous = stored
            val kept = previous.records.filterNot {
                it.instance == expected.host.instance && it.project == expected.route.project && it.kind == kind
            }
            val records = if (value == null) kept else kept + PrivateRecord(
                kind, expected.host.instance, expected.route.project, expected.grant, value,
            )
            require(records.size <= 192 && records.sumOf { it.value.encodeToByteArray().size } <= 256 * 1024)
            save(previous.copy(records = records))
            if (storageCurrent && binding == expected) saved()
        }
    }

    fun chooseProject(destination: Destination) {
        if (busy || !ready) return
        selectProject(destination)
    }

    private fun selectProject(destination: Destination) {
        val projects = snapshot?.page?.projects.orEmpty()
        if (projects.isEmpty() || destination.permissionsFor(CompanionTarget.Project, companionFeatures, online).isEmpty()) {
            notice = "No shared project has this permission. Check Mobile access on the Mac."
            return
        }
        val project = projects.singleOrNull()
        if (project == null) {
            choosing = destination
            revision++
        } else enter(CompanionRoute(destination, project.project))
    }

    fun open(next: CompanionRoute) {
        if (!busy) enter(next)
    }

    private fun enter(next: CompanionRoute) {
        if (!ready || permissions(next).isEmpty()) {
            notice = "This action is unavailable. Check the connection and permissions in Mobile access on the Mac."
            return
        }
        parent = route?.takeUnless { it == next }
        choosing = null
        failedChecks.clear()
        route = next
        revision++
        notice = null
        error = null
    }

    fun closeCompanion() {
        if (!ready || busy || (route == null && choosing == null)) return
        failedChecks.clear()
        route = parent
        parent = null
        choosing = null
        revision++
    }

    fun back() {
        if (!ready || busy) return
        when {
            route != null || choosing != null -> closeCompanion()
            screen != Screen.TEAM -> show(Screen.TEAM)
            else -> {
                val inbox = fromInbox
                show(listScreen)
                if (inbox != null) route = inbox
            }
        }
    }

    fun followInboxTap() = runOnce {
        if (!inboxTap.compareAndSet(true, false)) return@runOnce
        if (endpoint == null) {
            notice = "Pair with a Mac to open the live inbox."
            return@runOnce
        }
        route = null
        parent = null
        choosing = null
        fromInbox = null
        selected = Selection(needs = true)
        screen = Screen.NEEDS
        last = null
        notice = null
        invalidate()
        withMac { client, pair ->
            read(client, pair)
            if (online && pair === stored.pairing) selectProject(Destination.INBOX)
        }
    }

    internal fun perform(
        expected: CompanionBinding,
        block: suspend (CompanionClient, () -> Unit) -> Unit,
    ): Boolean {
        if (binding != expected) return false
        return tryOnline {
            withMac { client, pair ->
                performWithRefresh(expected, { read(client, pair) }) { received ->
                    block(CompanionClient(client), received)
                }
            }
        }
    }

    internal suspend fun performWithRefresh(
        expected: CompanionBinding,
        refreshQueue: suspend () -> Unit,
        timeSource: TimeSource = TimeSource.Monotonic,
        request: suspend (() -> Unit) -> Unit,
    ) {
        // Polling skips busy intervals. Keep the normal expiry boundary on both sides of the request.
        var requestReturned = false
        try {
            refreshQueue()
            currentCoroutineContext().ensureActive()
            if (!storageCurrent || !online || binding != expected) return
            request {
                if (storageCurrent && online && binding == expected) response = CompanionResponse(expected, timeSource.markNow())
            }
            requestReturned = true
            currentCoroutineContext().ensureActive()
            if (storageCurrent && ready && revision == expected.epoch) refreshQueue()
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (failure: Exception) {
            if (failure !is Rejected) currentCoroutineContext().ensureActive()
            // Recreating an initial-load screen on the next poll would repeat the failed request.
            route = null
            parent = null
            if (!requestReturned || failure is StorageFailure ||
                (failure is Rejected && failure.failure == Failure.REVOKED)) throw failure
            // A failed follow-up read says nothing about the operation's recorded outcome.
            invalidate()
            last = null
            error = REFRESH_FAILED
        } finally {
            response = null
        }
    }

    var screen by mutableStateOf(Screen.QUEUE)
        private set
    var busy by mutableStateOf(false)
        private set
    var error by mutableStateOf<String?>(null)
        private set
    var notice by mutableStateOf<String?>(null)
        private set
    var now by mutableStateOf(nowMillis())
        private set

    val ready get() = platform.activation.value != null && restoredWindow == platform.window &&
        phone != null && phone?.pairing?.revoked != true
    val canRetryStorage get() = !busy && failedWindow == platform.window && platform.activation.value != null
    val endpoint get() = if (ready) phone?.pairing?.endpoint else null
    val pending get() = if (ready) enrollment?.pending?.comparison else null
    val pendingAddress get() = if (ready) enrollment?.endpoint?.address else null
    val unresolved get() = phone?.unresolved.orEmpty()
    val snapshot get() = last?.takeIf { it.selection == selected && readWindow == platform.window }
    val online get() = platform.foreground.value && connected && snapshot?.current(selected) == true
    val epoch get() = revision
    val listScreen get() = if (selected.needs) Screen.NEEDS else Screen.QUEUE
    val offset get() = selected.offset
    val filters get() = selected.filters
    val hasTask get() = selected.task != null
    val taskActionPending get() = unresolved.any {
        it.belongsTo(phone?.pairing) && it.key.project == selected.task?.project && it.key.task == selected.task?.task
    }
    val canAct get() = ready && online && !busy && !taskActionPending

    suspend fun observe() {
        // Cancel in-flight work and reload even when offline editing has paused polling.
        platform.activation.combine(platform.revocations) { activation, revocation ->
            AccessWindow(activation, revocation)
        }.collectLatest { window ->
            if (window != platform.window) return@collectLatest
            discardRevokedPairing()
            if (window.activation == null) return@collectLatest
            try {
                coroutineScope {
                    session = this
                    sessionWindow = window
                    reload(window)
                    while (true) {
                        delay(5_000)
                        now = nowMillis()
                        // Leave local saves available until the user chooses Reconnect.
                        val editingOffline = !connected && binding?.features?.contains(CompanionFeature.DRAFT) == true
                        if (ready && !editingOffline && (endpoint != null || pending != null)) refresh()
                    }
                }
            } finally {
                session = null
                sessionWindow = null
                readWindow = null
                restoredWindow = null
                failedWindow = null
                invalidate()
            }
        }
    }

    internal fun invalidate() {
        queueViewWindow = null
        invalidateView()
    }

    private fun invalidateView() {
        pendingRead = null
        response = null
        failedChecks.clear()
        connected = false
        revision++
    }

    // Compare against the previous owner before publishing any replacement, including a cancelled save.
    private fun install(next: PhoneState) {
        val old = phone?.pairing
        val pair = next.pairing
        if (!old.sameBinding(pair)) {
            if (pair == null || !pair.sameGrant(old)) ideaBuffers.clear()
            selected = Selection()
            last = null
            enrollment = null
            screen = Screen.QUEUE
            notice = null
            route = null
            parent = null
            choosing = null
            fromInbox = null
            invalidate()
        }
        phone = next
    }

    private fun discardRevokedPairing() {
        val pair = phone?.pairing ?: return
        if (pair.revoked) applyRevocation(pair, Failure.REVOKED)
    }

    internal suspend fun save(next: PhoneState, previous: PhoneState = stored) {
        // A lifecycle cancellation must not split a secure write from the next foreground load.
        val window = platform.window
        try {
            withContext(NonCancellable) {
                val updated = checkNotNull(platform.storage).replace(previous, next)
                install(updated)
                observedWrite = updated.stamp
                discardRevokedPairing()
            }
        } catch (cancelled: CancellationException) {
            // Storage itself can cancel after committing, even in a live session.
            if (currentCoroutineContext().isActive) storageFailed(window)
            throw cancelled
        } catch (_: Exception) {
            throw StorageFailure()
        }
        currentCoroutineContext().ensureActive()
    }

    fun retryStorage() {
        if (canRetryStorage) reload(platform.window)
    }

    private fun reload(window: AccessWindow) = runOnce(loading = true) {
        failedWindow = null
        load(window)
        if (ready) update()
    }

    // A recreated owner may have loaded before another owner's final protected save.
    internal suspend fun refreshStorage() {
        if (!storageCurrent) load(platform.window)
    }

    private suspend fun load(window: AccessWindow) {
        val writes = phoneWrites.value
        val stored = try {
            checkNotNull(platform.storage).snapshot()
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            throw StorageFailure()
        }
        currentCoroutineContext().ensureActive()
        if (!restore(stored, window)) throw CancellationException("Storage load superseded")
        observedWrite = writes
    }

    internal fun restore(stored: PhoneState, window: AccessWindow = platform.window): Boolean {
        if (window != platform.window) return false
        if (stored.pairing?.revoked == true) {
            storageFailed(window)
            return false
        }
        if (phone?.stamp != stored.stamp && phone?.pairing.sameBinding(stored.pairing)) {
            last = null
            for (project in ideaBuffers.keys - stored.offlineProjects().toSet()) ideaBuffers.remove(project)
            invalidate()
        } else if (restoredWindow != window) {
            invalidate()
        }
        install(stored)
        if (last != null) readWindow = window
        failedWindow = null
        restoredWindow = window
        return true
    }

    internal fun storageFailed(window: AccessWindow) {
        if (window != platform.window) return
        discardRevokedPairing()
        restoredWindow = null
        failedWindow = window
        readWindow = null
        invalidate()
    }

    private fun runOnce(loading: Boolean = false, block: suspend () -> Unit) {
        tryRunOnce(loading, block)
    }

    private fun tryOnline(block: suspend () -> Unit): Boolean {
        if (!online || busy) return false
        if (!storageCurrent) {
            refresh()
            return false
        }
        return tryRunOnce(block = block)
    }

    private fun tryRunOnce(loading: Boolean = false, block: suspend () -> Unit): Boolean {
        val scope = session ?: return false
        val window = sessionWindow ?: return false
        if (!scope.isActive || busy || window != platform.window || (!loading && !ready)) return false
        busy = true
        error = null
        scope.launch(start = CoroutineStart.UNDISPATCHED) {
            try {
                block()
            } catch (_: StorageFailure) {
                storageFailed(window)
            } catch (cancelled: CancellationException) {
                if (loading && !ready) storageFailed(window)
                throw cancelled
            } catch (failure: Rejected) {
                invalidate()
                if (failure.failure in setOf(Failure.UNAUTHORIZED, Failure.REPLACED, Failure.BLOCKED)) last = null
                error = failure.failure.explanation()
            } catch (failure: Exception) {
                currentCoroutineContext().ensureActive()
                invalidate()
                error = connectionMessage(failure)
            } finally {
                busy = false
            }
        }
        return true
    }

    private suspend fun withMac(block: suspend (MobileClient, Pairing) -> Unit) {
        val pair = phone?.pairing ?: return
        MobileClient(checkNotNull(platform.transport), pair.endpoint, pair.host, pair.grant).use { client ->
            try {
                block(client, pair)
            } catch (failure: Rejected) {
                if (failure.failure != Failure.REVOKED) throw failure
                phone?.pairing?.takeIf { pair.sameGrant(it) }?.let { applyRevocation(it, failure.failure) }
                withContext(NonCancellable) {
                    if (checkNotNull(platform.storage).revoke(pair)) alerts?.clear()
                }
                throw failure
            }
        }
    }

    internal fun applyRevocation(pair: Pairing, failure: Failure): PhoneState? {
        if (failure != Failure.REVOKED || pair !== phone?.pairing) return null
        install(stored.disconnected())
        notice = "The Mac revoked access. Pair again to reconnect."
        return checkNotNull(phone)
    }

    fun refresh() = runOnce { update() }

    private suspend fun update() {
        refreshStorage()
        enrollment?.let { claim(it) }
        withMac { client, pair ->
            val keys = unresolved.filter { it.belongsTo(pair) }
            if (keys.isNotEmpty()) {
                val key = keys[statusIndex % keys.size]
                statusIndex = (statusIndex + 1) % keys.size
                lookup(client, key)
            }
            read(client, pair)
            if (!ready || !storageCurrent || pair !== stored.pairing) return@withMac
            val pending = requests.filter { it.unresolved && it.belongsTo(pair) &&
                it.key.feature in companionFeatures && pageHasProject(it.key.project) }
            if (pending.isNotEmpty()) {
                val item = pending[companionIndex % pending.size]
                companionIndex = (companionIndex + 1) % pending.size
                recoverCompanion(client, pair, item)
            }
        }
    }

    private fun pageHasProject(project: ProjectId) = snapshot?.page?.projects?.any { it.project == project } == true

    internal suspend fun dispatchCompanion(
        item: SavedOperation,
        current: () -> Boolean,
        expired: () -> Boolean,
        acknowledged: String? = null,
        send: suspend () -> CompanionReceipt?,
    ): CompanionReceipt? {
        require(item.belongsTo(stored.pairing))
        val outstanding = requests.filter { it.belongsTo(stored.pairing) && it.unresolved }
        require(if (acknowledged == null) outstanding.isEmpty()
            else outstanding.singleOrNull()?.allowsRecovery(item.key, acknowledged) == true)
        require(requests.size < 128)
        save(stored.copy(requests = requests + item))
        notice = "Result unknown. Check request status before trying again."
        currentCoroutineContext().ensureActive()
        if (!ready || !storageCurrent || !current() ||
            !item.belongsTo(stored.pairing) || requests.lastOrNull() !== item) return null
        if (!expired()) return send()

        // Only this reservation, before entering transport, is known to be unsent.
        save(stored.copy(requests = requests.dropLast(1)))
        noteUnsent(item)
        return null
    }

    internal fun noteUnsent(item: SavedOperation) {
        notice = if (item.key.feature in Destination.DELIVERY.features)
            "The review expired before this phone sent the request. Finish on the Mac."
            else "The review expired before this phone sent the request. Check again for a new review."
    }

    private fun bindingFor(key: CompanionKey) = binding?.takeIf {
        it.route.project == key.project && it.route.target == key.target && key.feature in it.features
    }

    private fun chatWithoutReminder(key: CompanionKey) = key.feature == CompanionFeature.CHAT &&
        requests.none { it.key == key && it.belongsTo(stored.pairing) }

    internal fun noteUnconfirmed(key: CompanionKey) {
        if (!ready || !storageCurrent) return
        if (route != null) {
            failedChecks[key] = bindingFor(key) ?: return
            // After local removal only the projected Chat can identify the failed request.
            if (chatWithoutReminder(key)) return
        }
        notice = UNCONFIRMED_REQUEST
    }

    internal fun checkFailed(key: CompanionKey) = failedChecks[key]?.let { it == binding && storageCurrent } == true

    internal fun pendingCompanionReminder(): SavedOperation? {
        val pair = phone?.pairing ?: return null
        var first: SavedOperation? = null
        for (item in requests) {
            if (!item.belongsTo(pair) || !item.unresolved) continue
            if (checkFailed(item.key)) return item
            if (first == null) first = item
        }
        return first
    }

    internal fun chatRecoveryNotice(key: CompanionKey) = UNCONFIRMED_REQUEST.takeIf {
        checkFailed(key) && chatWithoutReminder(key)
    }

    internal fun companionNotice(pending: SavedOperation?): String? {
        if (pending == null) return notice
        return UNCONFIRMED_REQUEST.takeIf {
            checkFailed(pending.key) && pending.unresolved && pending.belongsTo(stored.pairing) && pending in requests
        }
    }

    internal fun noteConfirmed(item: SavedOperation) {
        failedChecks.remove(item.key)
        notice = item.label()
    }

    internal suspend fun recordCompanion(item: SavedOperation, receipt: CompanionReceipt?): SavedOperation? {
        currentCoroutineContext().ensureActive()
        if (!ready || !storageCurrent || !item.belongsTo(stored.pairing) || !item.unresolved ||
            item !in requests) return null
        if (receipt == null) {
            noteUnconfirmed(item.key)
            return null
        }
        if (receipt.key != item.key) return null
        val next = item.copy(state = receipt.state, entity = receipt.entity, chatAcknowledged = receipt.chatAcknowledged == true)
        if (next != item) save(stored.copy(requests = requests.map { if (it == item) next else it }))
        if (!ready || !storageCurrent || !next.belongsTo(stored.pairing) || next !in requests) return null
        noteConfirmed(next)
        return next
    }

    fun check(item: SavedOperation) = runOnce {
        if (storageCurrent && item in requests && item.unresolved && item.belongsTo(stored.pairing)) {
            withMac { client, pair -> recoverCompanion(client, pair, item) }
        }
    }

    private suspend fun recoverCompanion(client: MobileClient, pair: Pairing, item: SavedOperation) {
        val window = platform.window
        val view = last
        val ticket = ReadTicket(selected, revision)
        fun ownsView() = last === view && platform.window == window &&
            ticket.accepts(selected, revision, ready) && stored.pairing === pair

        val receipt = CompanionClient(client).status(item.key)
        currentCoroutineContext().ensureActive()
        if (!ownsView()) return
        if (receipt?.state != Outcome.APPLIED) {
            recordCompanion(item, receipt)
            return
        }

        // The first Queue read can predate the commit. Stay busy until the replacement arrives.
        try {
            if (recordCompanion(item, receipt) != null && ownsView()) {
                val active = bindingFor(item.key)
                if (active != null && online) response = CompanionResponse(active, TimeSource.Monotonic.markNow())
                read(client, pair)
            }
        } catch (cancelled: CancellationException) {
            if (ownsView()) invalidate()
            throw cancelled
        } catch (failure: Exception) {
            if (failure is StorageFailure || (failure is Rejected && failure.failure == Failure.REVOKED)) throw failure
            currentCoroutineContext().ensureActive()
            if (!ownsView()) return
            // UNKNOWN here refers to the read, not the saved outcome.
            if (failure !is Rejected || failure.failure != Failure.UNKNOWN) throw failure
        } finally {
            response = null
        }
        // A superseded storage read can return without publishing a snapshot.
        if (ownsView()) {
            invalidate()
            error = REFRESH_FAILED
        }
    }

    fun reconciledOnMac(item: SavedOperation) = runOnce {
        if (item in requests && item.state == Outcome.UNCERTAIN && item.belongsTo(stored.pairing)) {
            save(stored.copy(requests = requests - item))
            failedChecks.remove(item.key)
            notice = "Removed the local reminder. No request was sent."
        }
    }

    fun acknowledge(item: SavedOperation) = runOnce {
        if (item in requests && (!item.unresolved || !item.belongsTo(stored.pairing))) {
            save(stored.copy(requests = requests - item))
        }
    }

    internal fun beginRead(): ReadTicket {
        if (connected && !online) queueViewWindow = null
        pendingWindow = platform.window
        return ReadTicket(selected, revision, queueViewWindow == pendingWindow).also { pendingRead = it }
    }

    private suspend fun read(client: MobileClient, pair: Pairing) {
        if (!ready || !storageCurrent || pair !== stored.pairing) return
        val ticket = beginRead()
        val selection = ticket.selection
        fun current() = pendingRead === ticket && pendingWindow == platform.window &&
            ticket.accepts(selected, revision, ready) && storageCurrent && pair === stored.pairing
        suspend fun fetch(input: QueueInput): Snapshot? {
            val page = client.queue(input).value()
            currentCoroutineContext().ensureActive()
            if (!current()) return null
            val received = TimeSource.Monotonic.markNow()
            val next = stored.withDraftProjects(page)
            if (next != stored) {
                save(next)
                if (!current()) return null
            }
            for (project in ideaBuffers.keys - next.offlineProjects().toSet()) ideaBuffers.remove(project)
            return Snapshot(selection, page, null, checkedFeatures(page, selection, pair), received)
        }
        val first = fetch(ticket.input()) ?: return
        if (first.page.queueViewVersion == null && (ticket.queueView || selection.filters.active)) {
            selected = selection.copy(offset = 0, filters = QueueFilters())
            last = null
            invalidate()
            throw Rejected(Failure.REPLACED)
        }
        // After reconnect the legacy read only discovers support. Never publish it under a filter.
        val view = if (selection.filters.active && !ticket.queueView) {
            fetch(ticket.copy(queueView = true).input()) ?: return
        } else first
        val detail = selection.task?.let { task ->
            client.task(task).value().also {
                require((it.summary.group != null) == (view.page.queueViewVersion != null))
                require(Feature.PERMISSION in view.features || it.permissions.isEmpty())
                require(Feature.GUIDANCE in view.features || (it.manager == null && it.guidance.isEmpty()))
            }
        }
        currentCoroutineContext().ensureActive()
        if (current()) acceptRead(ticket, view.copy(detail = detail))
    }

    private fun checkedFeatures(page: Page, selection: Selection, pair: Pairing): Set<Feature> {
        val features = Feature.supported(page.features) intersect Feature.supported(pair.grant.features)
        if (Feature.MONITOR !in features || last?.features?.any { it !in features } == true ||
            companionFeatures.any { it !in CompanionFeature.supported(page.features) } ||
            selection.task != null && page.projects.none { it.project == selection.task.project }
        ) throw Rejected(Failure.REPLACED)
        return features
    }

    internal fun acceptRead(ticket: ReadTicket, result: Snapshot) {
        if (ticket !== pendingRead || pendingWindow != platform.window) return
        pendingRead = null
        if (!ticket.accepts(selected, revision, platform.foreground.value) || result.selection != selected) return
        if (connected && last?.current(selected) == false && continuingBinding(result.page) == null) invalidate()
        if (!connected && route != null) revision++
        readWindow = pendingWindow
        queueViewWindow = pendingWindow.takeIf { result.page.queueViewVersion == 1 }
        last = result
        connected = true
        if (failedChecks.values.any { it != binding }) failedChecks.clear()
        now = nowMillis()
    }

    fun monitor(shown: Snapshot, intent: MonitorIntent) {
        if (snapshot !== shown || !ready || !online || !storageCurrent || busy || route != null || choosing != null ||
            Feature.MONITOR !in shown.features) return
        val list = !hasTask && (screen == listScreen || screen == Screen.TEAM)
        val team = hasTask && screen == Screen.TEAM && shown.detail != null
        val page = shown.page
        when (intent) {
            is MonitorIntent.Filter -> if (list && page.queueViewVersion == 1 &&
                (!selected.needs || intent.filters.group == null)) {
                select(selected.copy(offset = 0, filters = intent.filters))
            }
            is MonitorIntent.Open -> {
                val input = intent.task
                if (list && page.tasks.any { it.project == input.project && it.task == input.task }) {
                    show(Screen.TEAM, input)
                }
            }
            MonitorIntent.Next -> if (list) page.nextOffset?.let { show(listScreen, offset = it) }
            MonitorIntent.Previous -> if (list) page.previousOffset?.let { show(listScreen, offset = it) }
            MonitorIntent.Guidance -> if (team) show(Screen.GUIDE)
            MonitorIntent.Permissions -> if (team) show(Screen.TOOLS)
        }
    }

    fun clearFilters() {
        if (ready && !busy && !hasTask && filters.active) select(selected.copy(offset = 0, filters = QueueFilters()))
    }

    fun show(target: Screen, task: TaskInput? = selected.task, offset: Int = selected.offset) {
        if (!ready || busy) return
        if (target == Screen.TEAM && task != selected.task) {
            fromInbox = route?.takeIf { it.destination == Destination.INBOX }
        } else if (target == Screen.MAC || target == Screen.QUEUE || target == Screen.NEEDS) {
            fromInbox = null
        }
        parent = null
        closeCompanion()
        val next = when (target) {
            Screen.QUEUE, Screen.NEEDS -> if (target == listScreen) selected.copy(offset = offset, task = null)
                else Selection(target == Screen.NEEDS, offset)
            Screen.MAC -> selected.copy(task = null)
            Screen.TEAM, Screen.GUIDE, Screen.TOOLS -> selected.copy(task = task)
        }
        screen = target
        if (next.task != selected.task) {
            notice = null
        }
        select(next)
    }

    private fun select(next: Selection) {
        if (next != selected || !online) {
            if (!online) queueViewWindow = null
            selected = next
            invalidateView()
            refresh()
        }
    }

    fun switchRoute(expected: Endpoint, epoch: Long, route: ConnectionRoute) = runOnce {
        if (screen != Screen.MAC || epoch != revision || endpoint != expected) return@runOnce
        val next = stored.selectRoute(expected, route) ?: return@runOnce
        save(next)
        screen = Screen.MAC
        update()
    }

    fun renewPairing() = runOnce {
        val baselines = stored.records.filter { it.kind == RecordKind.BASELINE }
        removePairing(
            stored.disconnected().copy(records = baselines),
            "Pair again with the same Mac to review missed activity. Check earlier requests on the Mac.",
        )
    }

    fun forget() = runOnce {
        removePairing(stored.disconnected(), "Forgot the Mac on this phone. Revoke this phone in Mobile access on the Mac.")
    }

    internal suspend fun removePairing(next: PhoneState, message: String) {
        require(next.pairing == null)
        withContext(NonCancellable) {
            save(next)
            notice = message
            alerts?.clear()
        }
        currentCoroutineContext().ensureActive()
    }

    fun acknowledge(item: Unresolved) = runOnce {
        save(stored.copy(unresolved = unresolved - item))
        notice = "Removed the local reminder. This does not change the request on the Mac."
    }

    fun canCheck(item: Unresolved) = item in unresolved && item.belongsTo(phone?.pairing)

    fun check(item: Unresolved) = runOnce {
        if (canCheck(item)) withMac { client, pair ->
            lookup(client, item)
            read(client, pair)
        }
    }

    fun pair(raw: String, route: ConnectionRoute = ConnectionRoute.LAN) = runOnce {
        if (!ready || endpoint != null || pending != null) return@runOnce
        notice = null
        val offer = try {
            parseOffer(raw)
        } catch (_: IllegalArgumentException) {
            error = "Invalid or expired code. Get a new code from Mobile access on your Mac."
            return@runOnce
        }
        if (route == ConnectionRoute.TAILSCALE && offer.tailscale == null) {
            error = "This code only allows Wi-Fi. Enable Tailscale on the Mac and get a new code."
            return@runOnce
        }
        val selectedEndpoint = offer.endpoint.copy(route = route)
        val exchange = MobileClient(checkNotNull(platform.transport), selectedEndpoint, offer.host).use { client ->
            client.pair(offer, "AgentPane phone").value()
        }
        currentCoroutineContext().ensureActive()
        if (!storageCurrent) {
            refreshStorage()
            return@runOnce
        }
        if (ready) enrollment = Enrollment(selectedEndpoint, offer.host, exchange)
    }

    fun cancelPairing() {
        if (ready && !busy) {
            enrollment = null
            notice = "Pairing cancelled. Discard the request on your Mac."
            error = null
        }
    }

    private suspend fun claim(offer: Enrollment) {
        val exchange = offer.pending
        if (exchange.expiresAt <= nowMillis()) {
            enrollment = null
            throw Rejected(Failure.EXPIRED)
        }
        MobileClient(checkNotNull(platform.transport), offer.endpoint, offer.host).use { client ->
            // Only an explicit pending response permits another claim.
            val reply = try {
                client.claim(exchange)
            } catch (failure: Exception) {
                enrollment = null
                notice = "Approval is uncertain. Check Mobile access on your Mac before pairing again."
                throw failure
            }
            if (reply.error == Failure.PENDING) return
            enrollment = null
            val pair = Pairing(offer.endpoint, offer.host, reply.value())
            notice = "If pairing did not finish, revoke this phone on the Mac and pair again."
            save(stored.copy(pairing = pair))
        }
    }

    private suspend fun record(item: Unresolved, receipt: Receipt) {
        require(receipt.key == item.key)
        val reconciled = phone?.reconciled(item, receipt)
        val status = receipt.statusLabel(confirmed = reconciled != null)
        // A later edit keeps the guidance ID. Only the operation receipt describes this submission.
        notice = listOfNotNull(
            "Last request check · ${item.key.kind.label()} · $status · Task ${item.key.task.value}",
            receipt.followUp(),
        ).joinToString("\n")
        if (reconciled != null) save(reconciled)
    }

    private suspend fun lookup(client: MobileClient, item: Unresolved) {
        if (!ready || !storageCurrent || !canCheck(item)) return
        val result = client.status(item.key)
        if (result.error == Failure.REVOKED) throw Rejected(Failure.REVOKED)
        currentCoroutineContext().ensureActive()
        if (ready && storageCurrent) applyStatus(item, result)
    }

    internal suspend fun applyStatus(item: Unresolved, result: Reply<Receipt>) {
        if (!canCheck(item) || !result.matchesScope(item.host, item.grant)) return
        require(result.data == null || result.data.key == item.key)
        if (result.error in setOf(Failure.UNKNOWN, Failure.REPLACED, Failure.EXPIRED, Failure.BLOCKED)) {
            notice = "Original request unconfirmed. Check it on your Mac before trying again."
        } else record(item, result.value())
    }

    internal fun taskSnapshot(target: Screen, epoch: Long): Snapshot? =
        snapshot?.takeIf {
            ready && online && screen == target && revision == epoch && route == null && choosing == null
        }

    fun submit(review: Review) {
        submit(review) { true }
    }

    internal fun submit(review: Review, current: () -> Boolean): Boolean {
        val target = if (review.kind == Kind.DECIDE) Screen.TOOLS else Screen.GUIDE
        fun active() = taskSnapshot(target, review.epoch)?.takeIf { current() }
        if (!canAct || active()?.let(review::revalidate) == null) return false
        return tryOnline {
            withMac { client, pair ->
                read(client, pair)
                val change = active()?.takeIf { storageCurrent }?.let(review::revalidate)
                if (change == null) {
                    notice = "The task changed. Review it again on your Mac or phone."
                    return@withMac
                }
                val action = review.action(change, Uuid.random().toString())
                if (!client.fits(action)) {
                    error = "The message is too large to send. Shorten it and try again."
                    return@withMac
                }
                val item = Unresolved(pair.host, pair.grant.grant, action.key)
                val result = dispatchOnce(
                    item,
                    persist = {
                        save(stored.copy(unresolved = unresolved + it))
                        notice = "Result unknown. Check request status before trying again."
                    },
                    stillCurrent = { active() != null && storageCurrent && canCheck(item) },
                    send = {
                        invalidate()
                        client.action(action)
                    },
                    lookup = { lookup(client, it) },
                )
                // Even an expired, unsent reservation retires the original editor.
                if (revision == review.epoch) invalidate()
                if (result?.error == Failure.REVOKED) throw Rejected(Failure.REVOKED)
                currentCoroutineContext().ensureActive()
                if (!ready || !storageCurrent || pair !== stored.pairing) return@withMac
                when {
                    result == null -> Unit
                    result.error != null -> {
                        val reason = checkNotNull(result.error)
                        val refused = reason in setOf(Failure.REPLACED, Failure.INVALID, Failure.UNSUPPORTED)
                        if (refused && result.grant == pair.grant.grant) {
                            save(stored.copy(unresolved = unresolved - item))
                            notice = "Request refused. ${reason.explanation()}"
                        }
                        throw Rejected(reason)
                    }
                    else -> record(item, result.value())
                }
                read(client, pair)
            }
        }
    }
}

internal fun connectionMessage(failure: Exception): String = when ((failure as? RouteUnavailable)?.reason) {
    RouteUnavailable.Reason.VPN_ON_LAN ->
        "A VPN is active on this phone. Direct Wi-Fi needs a connection without a VPN. If the Mac offers Tailscale, select it on both devices."
    RouteUnavailable.Reason.LOCAL_NETWORK_REQUIRED ->
        "Connect to the same private Wi-Fi or Ethernet network as the Mac."
    RouteUnavailable.Reason.TUNNEL_REQUIRED ->
        "Connect this phone to Tailscale and check that its address matches Mobile access on the Mac."
    null -> "Could not verify the Mac. Check Wi-Fi or Tailscale and keep the Mac awake. If the service restarted, pair again."
}

private fun Failure.explanation() = when (this) {
    Failure.EXPIRED -> "Pairing expired. Get a new code on the Mac."
    Failure.UNAUTHORIZED, Failure.REVOKED -> "Access unavailable. Check Mobile access on the Mac and pair again."
    Failure.UNSUPPORTED -> "This Mac does not support this request. Check Mobile access and app versions."
    Failure.REPLACED -> "This task or request changed. Refresh and review it again."
    Failure.BLOCKED -> "The Mac cannot safely handle this request here. Open the task on your Mac."
    Failure.BUSY -> "The Mac is busy. Refresh to check the latest status."
    Failure.CONFLICT -> "The request does not match the Mac’s record. Check it on the Mac."
    Failure.INVALID -> "The Mac could not use this request. Check your input and refresh."
    Failure.PENDING -> "Waiting for approval on your Mac."
    Failure.UNKNOWN -> "The Mac could not confirm the result. Refresh and check the task on the Mac."
}
