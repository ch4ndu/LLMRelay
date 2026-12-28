package app.agentpane.mobile

import io.ktor.client.HttpClient
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.io.IOException
import kotlinx.serialization.Serializable

@Serializable
internal class Pairing(val endpoint: Endpoint, val host: Identity, val grant: Grant) {
    @kotlinx.serialization.Transient
    val grantIdentity = GrantIdentity(host, grant.grant, mobileSha256(grant.credential.value.encodeToByteArray()))
}

internal expect fun mobileSha256(bytes: ByteArray): String

internal data class GrantIdentity(val host: Identity, val grant: GrantId, private val fingerprint: String) {
    override fun toString() = "GrantIdentity([private])"
}

@Serializable
internal data class Unresolved(val host: Identity, val grant: GrantId, val key: Operation)

@Serializable
internal data class DraftScope(val host: Identity, val grant: GrantId, val projects: List<ProjectId>) {
    init { require(projects.size <= 64) }
    override fun toString() = "DraftScope([private])"
}

private fun List<String>.allowsIdeas() =
    Feature.MONITOR in Feature.supported(this) && CompanionFeature.DRAFT in CompanionFeature.supported(this)

@Serializable
internal data class PhoneState(
    val pairing: Pairing? = null,
    val unresolved: List<Unresolved> = emptyList(),
    val requests: List<SavedOperation> = emptyList(),
    val records: List<PrivateRecord> = emptyList(),
    val stamp: String = "",
    val drafts: DraftScope? = null,
) {
    fun disconnected() = copy(pairing = null, records = emptyList(), drafts = null)

    fun offlineProjects(): List<ProjectId> {
        val pair = pairing ?: return emptyList()
        if (!pair.grant.features.allowsIdeas()) return emptyList()
        val scope = drafts
        if (scope != null) {
            return if (scope.host == pair.host && scope.grant == pair.grant.grant) scope.projects else emptyList()
        }
        // Earlier installations recorded authorization only with a saved idea.
        return records.filter {
            it.kind == RecordKind.IDEA && it.instance == pair.host.instance && it.grant == pair.grant.grant
        }.map { it.project }.distinct()
    }

    fun withDraftProjects(page: Page): PhoneState {
        val pair = checkNotNull(pairing)
        val projects = if (page.features.allowsIdeas() && pair.grant.features.allowsIdeas()) {
            page.projects.map { it.project }.distinct()
        } else emptyList()
        val scope = if (projects.isEmpty()) null else DraftScope(pair.host, pair.grant.grant, projects)
        return copy(drafts = scope, records = records.filter {
            it.kind != RecordKind.IDEA || (it.instance == pair.host.instance &&
                it.grant == pair.grant.grant && it.project in projects)
        })
    }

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

internal class RouteUnavailable(val reason: Reason) : IOException() {
    enum class Reason { VPN_ON_LAN, LOCAL_NETWORK_REQUIRED, TUNNEL_REQUIRED }
}

internal fun interface PinnedTransport {
    // One endpoint per client. Enforce direct TLS before writing headers.
    // Disable engine retries, redirects, proxies, cookies and request logging.
    fun open(endpoint: Endpoint): HttpClient
}

internal class Activation
internal data class AccessWindow(val activation: Activation?, val revocation: Long)

abstract class MobilePlatform {
    private val current = MutableStateFlow<Activation?>(null)
    internal val activation: StateFlow<Activation?> = current
    internal open val revocations: StateFlow<Long> get() = backgroundRevocations
    internal val window get() = AccessWindow(current.value, revocations.value)

    private val active = MutableStateFlow(false)
    internal val foreground: StateFlow<Boolean> = active

    fun setForeground(active: Boolean) {
        if (this.active.value == active) return
        current.value = if (active) Activation() else null
        this.active.value = active
    }

    internal open val alerts: NotificationBridge? get() = null
    internal val inboxTap = MutableStateFlow(false)

    fun openInbox() {
        inboxTap.value = true
    }

    internal open val scanner: Scanner? get() = null
    internal open val appearance: PhoneAppearance? get() = null
    internal open val storage: SecureStorage? get() = null
    internal open val transport: PinnedTransport? get() = null
}
