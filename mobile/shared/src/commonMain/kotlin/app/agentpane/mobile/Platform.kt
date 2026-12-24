package app.agentpane.mobile

import io.ktor.client.HttpClient
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.serialization.Serializable

@Serializable
internal class Pairing(val endpoint: Endpoint, val host: Identity, val grant: Grant)

@Serializable
internal data class Unresolved(val host: Identity, val grant: GrantId, val key: Operation)

@Serializable
internal data class PhoneState(
    val pairing: Pairing? = null,
    val unresolved: List<Unresolved> = emptyList(),
    val requests: List<SavedOperation> = emptyList(),
    val records: List<PrivateRecord> = emptyList(),
    val stamp: String = "",
) {
    fun disconnected() = copy(pairing = null, records = emptyList())

    fun selectRoute(expected: Endpoint, route: ConnectionRoute): PhoneState? {
        val pair = pairing ?: return null
        if (pair.endpoint != expected || expected.route == route || expected.tailscale == null) return null
        return copy(pairing = Pairing(expected.copy(route = route), pair.host, pair.grant))
    }

    override fun toString() = "PhoneState([private])"
}

internal interface SecureStorage {
    // A failed read must not be interpreted as a new installation.
    suspend fun load(): PhoneState
    suspend fun save(state: PhoneState)
}

internal sealed interface ScanResult {
    class Code(val text: String) : ScanResult
    data object Cancelled : ScanResult
    data object Denied : ScanResult
    data object Unavailable : ScanResult
}

internal fun interface Scanner {
    suspend fun scan(): ScanResult
}

internal fun interface PinnedTransport {
    // One endpoint per client. Enforce direct TLS before writing headers.
    // Disable engine retries, redirects, proxies, cookies and request logging.
    fun open(endpoint: Endpoint): HttpClient
}

abstract class MobilePlatform {
    private val active = MutableStateFlow(false)
    internal val foreground: StateFlow<Boolean> = active

    fun setForeground(active: Boolean) {
        this.active.value = active
    }

    internal open val alerts: NotificationBridge? get() = null
    internal val inboxTap = MutableStateFlow(false)

    fun openInbox() {
        inboxTap.value = true
    }

    internal open val scanner: Scanner? get() = null
    internal open val storage: SecureStorage? get() = null
    internal open val transport: PinnedTransport? get() = null
}
