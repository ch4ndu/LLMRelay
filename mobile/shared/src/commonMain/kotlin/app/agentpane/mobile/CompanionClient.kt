package app.agentpane.mobile

import kotlin.uuid.Uuid
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.decodeFromJsonElement
import kotlinx.serialization.json.encodeToJsonElement
import kotlinx.serialization.json.jsonObject

internal inline fun <reified T> companionBody(feature: CompanionFeature, payload: T) =
    CompanionBody(feature, requestJson.encodeToJsonElement(payload).jsonObject)

internal fun deliveryProjection(response: JsonObject): Projection<JsonObject> =
    requestJson.decodeFromJsonElement<Projection<JsonObject>>(response).also {
        require(requestJson.encodeToJsonElement(it) == response)
    }

internal class CompanionClient(private val client: MobileClient) {
    suspend fun read(project: ProjectId, target: CompanionTarget, body: CompanionBody): Projection<JsonObject> {
        val response = client.companion(CompanionInput(Mode.READ, project, target, body)).value()
        val projection = if (body.feature in Destination.DELIVERY.features) deliveryProjection(response)
            else replyJson.decodeFromJsonElement<Projection<JsonObject>>(response)
        require(projection.project == project && projection.target == target && projection.feature == body.feature)
        return projection
    }

    suspend fun status(key: CompanionKey): CompanionReceipt {
        val response = client.companion(CompanionInput(Mode.STATUS, key = key))
        if (response.error in setOf(Failure.UNKNOWN, Failure.REPLACED, Failure.BLOCKED, Failure.EXPIRED)) {
            return CompanionReceipt(key, Outcome.UNCERTAIN)
        }
        return receipt(response.value(), key)
    }

    private fun receipt(value: JsonObject, key: CompanionKey): CompanionReceipt {
        val json = if (key.feature in Destination.DELIVERY.features) requestJson else replyJson
        return json.decodeFromJsonElement<CompanionReceipt>(value).also { require(it.key == key) }
    }

    fun checkWrite(input: CompanionInput) {
        require(input.mode == Mode.WRITE)
        if (!client.fits(input)) throw Rejected(Failure.INVALID)
    }

    suspend fun send(input: CompanionInput, current: () -> Boolean): CompanionReceipt? {
        val key = checkNotNull(input.key)
        try {
            val reply = client.companion(input)
            if (reply.grant != null && reply.error in setOf(Failure.REPLACED, Failure.INVALID, Failure.UNSUPPORTED)) {
                return CompanionReceipt(key, Outcome.REFUSED)
            }
            if (reply.error == Failure.REVOKED) throw Rejected(Failure.REVOKED)
            reply.data?.let { return receipt(it, key) }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (revoked: Rejected) {
            throw revoked
        } catch (_: Exception) {
            // A lost or malformed response can follow a successful commit.
        }
        currentCoroutineContext().ensureActive()
        return if (current()) status(key) else null
    }
}

// Native background work and recreated activities can own different storage
// objects. Compare the persisted generation before replacing the entire record.
private val phoneLock = Mutex()
private val writes = MutableStateFlow<String?>(null)
internal val phoneWrites = writes.asStateFlow()
private val revokedGrants = MutableStateFlow(emptySet<GrantIdentity>())
private val revocations = MutableStateFlow(0L)
internal val backgroundRevocations = revocations.asStateFlow()

internal fun Pairing.sameGrant(other: Pairing?) =
    other != null && host == other.host && grant.grant == other.grant.grant &&
        grant.credential == other.grant.credential

internal fun PhoneState.revokedBy(pair: Pairing): PhoneState? =
    if (pair.sameGrant(pairing)) disconnected().copy(stamp = Uuid.random().toString()) else null

internal val Pairing.revoked get() = grantIdentity in revokedGrants.value

// Fence the grant before waiting for storage. Retries must not restart foreground collection.
private fun invalidateGrant(pair: Pairing) {
    while (true) {
        val previous = revokedGrants.value
        if (pair.grantIdentity in previous) return
        if (revokedGrants.compareAndSet(previous, previous + pair.grantIdentity)) {
            revocations.update { it + 1 }
            return
        }
    }
}

// The result tells the caller whether the local alerts belong to this grant.
// A storage failure leaves the grant blocked until cleanup can be retried.
internal suspend fun SecureStorage.revoke(pair: Pairing): Boolean {
    invalidateGrant(pair)
    return withContext(NonCancellable) {
        phoneLock.withLock {
            var matched = false
            try {
                val removed = load().revokedBy(pair) ?: return@withLock false
                matched = true
                save(removed)
            } catch (_: Exception) {
                // Preserve the verified refusal. Every subsequent snapshot retries removal.
            }
            matched
        }
    }
}

internal suspend fun SecureStorage.snapshot() = phoneLock.withLock {
    val stored = load()
    val pair = stored.pairing ?: return@withLock stored
    if (!pair.revoked) return@withLock stored
    val removed = checkNotNull(stored.revokedBy(pair))
    save(removed)
    removed
}

internal suspend fun SecureStorage.replace(previous: PhoneState, next: PhoneState): PhoneState =
    withContext(NonCancellable) {
        phoneLock.withLock {
            val stored = load()
            check(stored.pairing?.revoked != true && next.pairing?.revoked != true)
            check(stored.stamp == previous.stamp && stored.pairing.sameBinding(previous.pairing))
            val updated = next.copy(stamp = Uuid.random().toString())
            // Signal under the lock so a successor waits even if save commits after cancellation.
            writes.value = updated.stamp
            save(updated)
            updated
        }
    }

internal fun Pairing?.sameBinding(other: Pairing?): Boolean {
    if (this == null || other == null) return this == null && other == null
    return sameGrant(other) && endpoint == other.endpoint && grant.features == other.grant.features
}

internal fun PhoneState.subscriptions(): List<AlertSubscription> {
    val pair = pairing ?: return emptyList()
    if (pair.revoked) return emptyList()
    if (Feature.MONITOR !in Feature.supported(pair.grant.features) ||
        CompanionFeature.HISTORY !in CompanionFeature.supported(pair.grant.features)) return emptyList()
    return records.filter {
        it.kind == RecordKind.ALERTS && it.instance == pair.host.instance && it.grant == pair.grant.grant
    }.map { AlertSubscription(pair.host, pair.grant.grant, it.project, it.value, pair.endpoint, stamp) }
}

internal inline fun PhoneState.presentAlerts(expected: List<AlertSubscription>, present: () -> Unit): Boolean {
    if (subscriptions() != expected) return false
    present()
    return true
}

internal class BackgroundReader(private val storage: SecureStorage, private val transport: PinnedTransport) {
    // Only local presentation and episode bookkeeping may run under the storage lock.
    suspend fun publishIfCurrent(expected: List<AlertSubscription>, publish: suspend () -> Unit): Boolean =
        phoneLock.withLock {
            storage.load().presentAlerts(expected) {
                currentCoroutineContext().ensureActive()
                publish()
            }
        }

    suspend fun subscriptions(): List<AlertSubscription> = storage.snapshot().subscriptions()

    suspend fun history(subscription: AlertSubscription, payload: JsonObject): Projection<JsonObject> {
        val before = storage.snapshot()
        val pair = checkNotNull(before.pairing)
        require(subscription in before.subscriptions())
        val project = subscription.project
        val result = try {
            MobileClient(transport, pair.endpoint, pair.host, pair.grant).use { client ->
                val body = CompanionBody(CompanionFeature.HISTORY, payload)
                CompanionClient(client).read(project, CompanionTarget.Project, body)
            }
        } catch (failure: Rejected) {
            if (failure.failure == Failure.REVOKED) storage.revoke(pair)
            throw failure
        }
        currentCoroutineContext().ensureActive()
        val latest = storage.snapshot()
        check(before.stamp == latest.stamp && pair.sameBinding(latest.pairing))
        return result
    }
}
