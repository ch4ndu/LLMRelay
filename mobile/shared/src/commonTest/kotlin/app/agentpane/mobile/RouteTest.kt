package app.agentpane.mobile

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.serialization.encodeToString

class RouteTest {
    private val tunnel = Tunnel("utun4", "100.64.1.2", "100.99.2.3")
    private val pin = "b".repeat(64)
    private val lan = Endpoint("192.168.1.10", 8443, pin, tunnel)

    private fun offer() = requestJson.encodeToString(
        Offer(1, Identity("mac", "boot"), lan.lan, lan.port, pin, Secret("a".repeat(64)), Long.MAX_VALUE, tunnel)
    )

    @Test
    fun changingTheOfferResetsTheRouteAndRejectsStaleAndDuplicateRequests() {
        val active = AccessWindow(Activation(), 0)
        val requests = mutableListOf<ConnectionRoute>()
        val editor = PairingEditor(false, { active }, { true }) { _, route -> requests += route }
        fun send(intent: PairingIntent) = editor.accept(active, editor.view, intent)

        send(PairingIntent.Edit(offer()))
        send(PairingIntent.Choose(ConnectionRoute.TAILSCALE))
        val reviewed = editor.view
        assertEquals(tunnel.address, reviewed.endpoint?.address)
        send(PairingIntent.Edit("invalid"))
        assertNull(editor.view.endpoint)
        editor.accept(active, reviewed, PairingIntent.Request)
        assertTrue(requests.isEmpty())
        send(PairingIntent.Edit(offer()))
        assertEquals(lan, editor.view.endpoint)
        send(PairingIntent.Choose(ConnectionRoute.TAILSCALE))
        val selected = editor.view
        send(PairingIntent.Request)
        editor.accept(active, selected, PairingIntent.Request)
        assertEquals(listOf(ConnectionRoute.TAILSCALE), requests)
        assertTrue(editor.view.raw.isEmpty())
    }

    @Test
    fun onlyThePendingCameraRequestCanReturnAcrossActivation() {
        var active = AccessWindow(Activation(), 0)
        val editor = PairingEditor(true, { active }, { true }) { _, _ -> error("Unexpected submission") }
        fun send(intent: PairingIntent) = editor.accept(active, editor.view, intent)

        send(PairingIntent.Scan)
        val pending = editor.view
        active = AccessWindow(null, 0)
        editor.syncWindow()
        active = AccessWindow(Activation(), 0)
        editor.scanned(pending, ScanResult.Code(offer()))
        assertEquals(lan, editor.visible(active)?.endpoint)
        active = AccessWindow(Activation(), 0)
        assertNull(editor.visible(active))
        editor.syncWindow()
        assertTrue(editor.view.raw.isEmpty())

        for (failure in listOf(ScanResult.Denied, ScanResult.Cancelled, ScanResult.Unavailable)) {
            send(PairingIntent.Scan)
            val next = editor.view
            editor.scanned(pending, ScanResult.Code(offer()))
            assertTrue(editor.view.scanning)
            editor.scanned(next, failure)
            assertEquals(failure, editor.view.scan)
            send(PairingIntent.Edit(offer()))
            assertTrue(editor.view.canRequest)
        }
        send(PairingIntent.Scan)
        val revoked = editor.view
        active = AccessWindow(Activation(), 1)
        editor.scanned(revoked, ScanResult.Code(offer()))
        assertTrue(editor.view.raw.isEmpty())
    }

    @Test
    fun closedPairingCannotAcceptLateCameraResults() {
        val active = AccessWindow(Activation(), 0)
        val editor = PairingEditor(true, { active }, { true }) { _, _ -> error("Unexpected submission") }
        editor.accept(active, editor.view, PairingIntent.Scan)
        val retired = editor.view
        editor.close()
        editor.scanned(retired, ScanResult.Code(offer()))
        assertTrue(editor.view.raw.isEmpty())
    }

    @Test
    fun failedRefreshRetainsForgetButCancelledAndStaleSwitchTapsCannotAct() {
        val grant = Grant(GrantId("offline"), Secret("d".repeat(64)), listOf("monitor"))
        val pair = Pairing(lan, Identity("offline-mac", "boot"), grant)
        val project = ProjectId("project")
        val marker = PrivateRecord(RecordKind.BASELINE, pair.host.instance, project, grant.grant, "marker")
        val legacy = Unresolved(pair.host, grant.grant,
            Operation("43ed91db-59a6-429f-805e-60660d35bcfe", project, TaskId("task"), Kind.GUIDE))
        val request = SavedOperation(pair.host, grant.grant,
            CompanionKey("9afd046d-e186-4968-b6fc-cd244e5743fe", project, CompanionTarget.Project, CompanionFeature.CHAT))
        var disk = PhoneState(pair, listOf(legacy), listOf(request), listOf(marker))
        val platform = object : MobilePlatform() {
            override val transport = PinnedTransport { throw RouteUnavailable(RouteUnavailable.Reason.VPN_ON_LAN) }
            override val storage = object : SecureStorage {
                override suspend fun load() = disk
                override suspend fun save(state: PhoneState) { disk = state }
            }
        }
        platform.setForeground(true)
        val state = MobileState(platform)
        val session = CoroutineScope(Dispatchers.Unconfined).launch { state.observe() }
        try {
            state.show(Screen.MAC)
            val window = platform.window
            val binding = state.macBinding()
            val controls = macControls(state, binding) { platform.window == window }
            val forget = MacConfirmation.Forget
            fun tap(intent: MacIntent) = controls.accept(controls.reviewing, intent)
            tap(MacIntent.Review(forget))
            val cancelled = controls.reviewing
            tap(MacIntent.Cancel(forget))
            tap(MacIntent.Review(forget))
            controls.accept(cancelled, MacIntent.Confirm(forget))
            assertTrue(disk.pairing === pair)

            val resolve = MacConfirmation.Resolve(request)
            val remove = MacConfirmation.Remove(legacy)
            tap(MacIntent.Review(resolve))
            tap(MacIntent.Review(remove))
            tap(MacIntent.Review(MacConfirmation.Renew))
            val shown = controls.reviewing
            val epoch = state.epoch
            state.refresh()
            assertTrue(state.epoch > epoch)
            assertEquals(binding, state.macBinding())
            controls.reconcile()
            assertEquals(setOf(forget, resolve, remove, MacConfirmation.Renew), controls.reviewing.keys)
            tap(MacIntent.Cancel(MacConfirmation.Renew))
            tap(MacIntent.Cancel(remove))
            tap(MacIntent.Cancel(resolve))
            assertEquals(listOf(request), disk.requests)
            assertEquals(listOf(legacy), disk.unresolved)
            tap(MacIntent.Switch(ConnectionRoute.TAILSCALE, epoch))
            assertEquals(lan, disk.pairing?.endpoint)
            controls.accept(shown, MacIntent.Confirm(forget))
            assertNull(disk.pairing)
        } finally {
            session.cancel()
        }
    }

    @Test
    fun macReviewEndsOnSameEndpointGrantReplacementRouteExitOrRevocation() {
        val platform = object : MobilePlatform() {}
        platform.setForeground(true)
        val state = MobileState(platform)
        val window = platform.window
        fun pairing(secret: String) = Pairing(lan, Identity("mac", "boot"),
            Grant(GrantId("phone"), Secret(secret.repeat(64)), listOf("monitor")))
        fun reviewing(): MacControls {
            state.show(Screen.MAC)
            val controls = macControls(state, state.macBinding()) { platform.window == window }
            controls.accept(controls.reviewing, MacIntent.Review(MacConfirmation.Forget))
            assertTrue(MacConfirmation.Forget in controls.reviewing)
            return controls
        }
        state.restore(PhoneState(pairing("a")))
        val old = reviewing()
        val next = pairing("c")
        state.restore(PhoneState(next))
        state.show(Screen.MAC)
        old.reconcile()
        assertTrue(old.reviewing.isEmpty())
        val leaving = reviewing()
        state.show(Screen.QUEUE)
        leaving.reconcile()
        assertTrue(leaving.reviewing.isEmpty())
        val revoked = reviewing()
        state.applyRevocation(next, Failure.REVOKED)
        revoked.reconcile()
        assertTrue(revoked.reviewing.isEmpty())
    }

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
