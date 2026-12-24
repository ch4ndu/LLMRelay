package app.agentpane.mobile

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue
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
}
