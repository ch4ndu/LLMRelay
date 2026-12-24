package app.agentpane.mobile

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.serialization.encodeToString

class RouteTest {
    private val tunnel = Tunnel("utun4", "100.64.1.2", "100.99.2.3")
    private val pin = "b".repeat(64)
    private val lan = Endpoint("192.168.1.10", 8443, pin, tunnel)

    @Test
    fun oldEndpointStaysLocalAndOnlyApprovedDualAddressesCanSwitch() {
        val old = requestJson.decodeFromString<Endpoint>(
            """{"address":"192.168.1.10","port":8443,"fingerprint":"$pin"}"""
        )
        assertEquals(ConnectionRoute.LAN, old.route)
        assertFailsWith<IllegalArgumentException> { old.copy(route = ConnectionRoute.TAILSCALE) }
        assertFailsWith<IllegalArgumentException> { old.copy(lan = tunnel.address) }
        assertFailsWith<IllegalArgumentException> { tunnel.copy(name = "en0") }
        for (invalid in listOf("100.63.0.1", "100.128.0.1", "100.64.0.01", "10.0.0.1", tunnel.address)) {
            assertFailsWith<IllegalArgumentException> { tunnel.copy(phone = invalid) }
        }
    }

    @Test
    fun dualLeafRequiresBothAddressesAndTheSelectedPeer() {
        val vpn = lan.copy(route = ConnectionRoute.TAILSCALE)
        val names = listOf(lan.address, vpn.address)
        for (endpoint in listOf(lan, vpn)) {
            assertTrue(endpoint.accepts(endpoint.address, pin, names, 10, 20, 15))
            assertFalse(endpoint.accepts(endpoint.address, pin, listOf(endpoint.address), 10, 20, 15))
            assertFalse(endpoint.accepts(endpoint.address, "c".repeat(64), names, 10, 20, 15))
        }
        assertFalse(vpn.accepts(lan.address, pin, names, 10, 20, 15))
        assertFalse(lan.accepts(vpn.address, pin, names, 10, 20, 15))
    }

    @Test
    fun completedHistoryCannotPublishAfterRouteSwitchButRevocationFollowsTheGrant() {
        val host = Identity("mac", "boot")
        val grant = Grant(GrantId("phone"), Secret("a".repeat(64)), listOf("monitor", "history"))
        val pair = Pairing(lan, host, grant)
        val alert = PrivateRecord(RecordKind.ALERTS, host.instance, ProjectId("project"), grant.grant, "settings")
        val phone = PhoneState(pair, records = listOf(alert))
        val completed = phone.subscriptions()
        assertEquals(lan, completed.single().endpoint)
        val switched = checkNotNull(phone.selectRoute(lan, ConnectionRoute.TAILSCALE))
        var posts = 0
        assertFalse(switched.presentAlerts(completed) { posts++ })
        assertFalse(phone.copy(stamp = "new").presentAlerts(completed) { posts++ })
        assertTrue(switched.presentAlerts(switched.subscriptions()) { posts++ })
        assertEquals(1, posts)

        val replacement = Grant(grant.grant, Secret("c".repeat(64)), grant.features)
        assertNull(switched.revokedBy(Pairing(lan, host, replacement)))
        assertNull(switched.revokedBy(Pairing(lan, host.copy(boot = "next"), grant)))
        val revoked = checkNotNull(switched.revokedBy(pair))
        assertNull(revoked.pairing)
        assertTrue(revoked.records.isEmpty())
        val platform = object : MobilePlatform() {}
        platform.setForeground(true)
        val owner = MobileState(platform)
        owner.restore(switched)
        val pending = owner.beginRead()
        owner.restore(revoked)
        val page = Page(grant.features, emptyList(), 0, 0, 0, emptyList())
        owner.acceptRead(pending, Snapshot(Selection(), page, null, Feature.supported(grant.features)))
        assertNull(owner.endpoint)
        assertNull(owner.snapshot)
    }

    @Test
    fun switchingPreservesPendingIdsAndAlertsButFencesOldReadsAndBindings() {
        val host = Identity("mac", "boot")
        val project = ProjectId("project")
        val grant = Grant(GrantId("phone"), Secret("a".repeat(64)), listOf("monitor", "history"))
        val pair = Pairing(lan, host, grant)
        val id = "43ed91db-59a6-429f-805e-60660d35bcfe"
        val legacy = Unresolved(host, grant.grant, Operation(id, project, TaskId("task"), Kind.GUIDE))
        val key = CompanionKey(id, project, CompanionTarget.Project, CompanionFeature.CHAT)
        val saved = SavedOperation(host, grant.grant, key)
        val alerts = PrivateRecord(RecordKind.ALERTS, host.instance, project, grant.grant, "settings")
        val phone = PhoneState(pair, listOf(legacy), listOf(saved), listOf(alerts))
        val platform = object : MobilePlatform() {}
        platform.setForeground(true)
        val state = MobileState(platform)
        state.restore(phone)
        val page = Page(grant.features, listOf(Project(project, "Shared")), 0, 0, 0, emptyList())
        val snapshot = Snapshot(Selection(), page, null, Feature.supported(grant.features))
        state.acceptRead(state.beginRead(), snapshot)
        state.open(CompanionRoute(Destination.INBOX, project))
        val previous = CompanionState(state, checkNotNull(state.binding))
        val pending = state.beginRead()

        val next = checkNotNull(phone.selectRoute(lan, ConnectionRoute.TAILSCALE))
        val restored = requestJson.decodeFromString<PhoneState>(requestJson.encodeToString(next))
        state.restore(restored)
        state.acceptRead(pending, snapshot)
        assertNull(state.snapshot)
        assertNull(state.binding)
        assertFalse(previous.current)
        assertFalse(pair.sameBinding(restored.pairing))
        assertEquals(tunnel.address, state.endpoint?.address)
        assertTrue(state.canCheck(legacy))
        assertEquals(saved, state.requests.single())
        assertTrue(saved.belongsTo(restored.pairing))
        assertEquals("settings", restored.records.single().value)
        assertNull(restored.selectRoute(lan, ConnectionRoute.TAILSCALE))
        val back = checkNotNull(restored.selectRoute(checkNotNull(state.endpoint), ConnectionRoute.LAN))
        assertTrue(pair.sameBinding(back.pairing))
    }
}
