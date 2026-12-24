package app.agentpane.mobile

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.decodeFromJsonElement
import kotlinx.serialization.json.encodeToJsonElement
import kotlinx.serialization.json.jsonObject

class ProtocolTest {
    private val examples = checkNotNull(javaClass.getResourceAsStream("/examples.json")).bufferedReader().use {
        replyJson.parseToJsonElement(it.readText()).jsonObject
    }

    @Test
    fun stalePhoneOwnerCannotOverwriteAnotherOwnersReceipt() = runBlocking {
        var saved = PhoneState()
        val storage = object : SecureStorage {
            override suspend fun load() = saved
            override suspend fun save(state: PhoneState) { saved = state }
        }
        val old = storage.snapshot()
        val example = requestJson.decodeFromJsonElement<Request<CompanionInput>>(examples.getValue("companionStatus"))
        val item = SavedOperation(example.host, checkNotNull(example.grant), checkNotNull(example.input.key))
        storage.replace(old, old.copy(requests = listOf(item)))
        assertFailsWith<IllegalStateException> { storage.replace(old, PhoneState()) }
        assertEquals(item, saved.requests.single())
    }

    @Test
    fun companionStatusMatchesPendingReceiptAndUsesOnlyThePinnedRoute() {
        val example = examples.getValue("companionStatus")
        val request = requestJson.decodeFromJsonElement<Request<CompanionInput>>(example)
        assertEquals(example, requestJson.encodeToJsonElement(request))
        val reply = replyJson.decodeFromJsonElement<Reply<CompanionReceipt>>(examples.getValue("companionPending"))
        assertTrue(reply.matchesScope(request.host, request.grant))
        assertEquals(request.input.key, reply.data?.key)
        assertEquals(Outcome.PENDING, reply.data?.state)
        assertEquals(setOf("pair", "claim", "queue", "task", "action", "status", "companion")
            .map { "/mobile/v1/$it" }.toSet(), mobilePaths)
    }

    @Test
    fun scopedPageAndFailures() {
        val reply = replyJson.decodeFromJsonElement<Reply<Page>>(examples.getValue("success"))
        assertEquals(Identity("mac", "boot-1"), reply.host)
        assertEquals(GrantId("phone"), reply.grant)
        val page = checkNotNull(reply.data)
        assertEquals(setOf(Feature.MONITOR), Feature.supported(page.features))
        assertEquals(page.projects.single().project, page.tasks.single().project)
        assertEquals(Wait.UNKNOWN, page.tasks.single().wait)
        for (error in listOf(Failure.EXPIRED, Failure.UNAUTHORIZED, Failure.UNSUPPORTED, Failure.REPLACED, Failure.UNKNOWN)) {
            val failure = replyJson.decodeFromJsonElement<Reply<Page>>(examples.getValue(error.name.lowercase()))
            assertEquals(error, failure.error)
        }
    }

    @Test
    fun actionRejectsUnknownInputAndKindMismatch() {
        val sample = examples.getValue("action")
        val request = requestJson.decodeFromJsonElement<Request<Action>>(sample)
        assertEquals(QuestionId("q1"), assertIs<Change.Reply>(request.input.change).question)
        assertEquals(sample, requestJson.parseToJsonElement(requestJson.encodeToString(request)))
        val json = sample.toString()
        assertFailsWith<IllegalArgumentException> {
            requestJson.decodeFromString<Request<Action>>(json.replace("\"text\":", "\"command\":1,\"text\":"))
        }
        assertFailsWith<IllegalArgumentException> {
            requestJson.decodeFromString<Request<Action>>(json.replaceFirst("\"reply\"", "\"guide\""))
        }
    }

    @Test
    fun allowOnceRoundTripsWithItsRecordedReceipt() {
        val request = requestJson.decodeFromJsonElement<Request<Action>>(examples.getValue("decide"))
        val reply = replyJson.decodeFromJsonElement<Reply<Receipt>>(examples.getValue("recorded"))
        val receipt = checkNotNull(reply.data)
        assertEquals(Decision.ALLOW_ONCE, assertIs<Change.Decide>(request.input.change).decision)
        assertEquals(request.input.key, receipt.key)
        assertEquals(Delivery.RECORDED, receipt.state)
        assertEquals(examples.getValue("decide"), requestJson.encodeToJsonElement(request))
        assertEquals(examples.getValue("recorded"), replyJson.encodeToJsonElement(reply))
    }

    @Test
    fun generatedReplyMatchesWireExampleAndCannotFollowAnotherQuestion() {
        val reply = replyJson.decodeFromJsonElement<Reply<Detail>>(examples.getValue("detail"))
        val detail = checkNotNull(reply.data)
        val task = detail.summary
        val page = checkNotNull(replyJson.decodeFromJsonElement<Reply<Page>>(examples.getValue("success")).data)
        val snapshot = Snapshot(
            Selection(task = TaskInput(task.project, task.task)), page, detail, setOf(Feature.MONITOR, Feature.GUIDANCE),
        )
        val review = Review(1, snapshot, Kind.REPLY, "Continue")
        val action = review.action(checkNotNull(review.revalidate(snapshot)), "bb34e32d-a710-4d51-8114-643ebc5806a3")
        val request = Request(reply.host, action, reply.grant, 1)
        assertEquals(examples.getValue("action"), requestJson.encodeToJsonElement(request))
        assertNull(review.revalidate(snapshot.copy(detail = detail.copy(question = QuestionId("next")))))
        assertNull(review.revalidate(snapshot.copy(detail = detail.copy(questionText = "Another question?"))))
        assertNull(Review(1, snapshot, Kind.GUIDE, "Continue").revalidate(snapshot))
    }

    @Test
    fun lostResponseChecksOnlyOriginalOperationAfterPersistence() = runBlocking {
        val request = requestJson.decodeFromJsonElement<Request<Action>>(examples.getValue("action"))
        val item = Unresolved(request.host, checkNotNull(request.grant), request.input.key)
        val events = mutableListOf<String>()
        val result = dispatchOnce(
            item,
            persist = {
                assertEquals(item, it)
                events += "save"
            },
            stillCurrent = { true },
            send = {
                events += "send"
                throw java.io.IOException()
            },
            lookup = {
                assertEquals(item, it)
                events += "status"
            },
        )
        assertNull(result)
        assertEquals(listOf("save", "send", "status"), events)
    }

    @Test
    fun ambiguousCommitKeepsOriginalUntilVerifiedStatus() = runBlocking {
        val request = requestJson.decodeFromJsonElement<Request<Action>>(examples.getValue("action"))
        val item = Unresolved(request.host, checkNotNull(request.grant), request.input.key)
        val prior = item.copy(host = item.host.copy(boot = "prior"))
        val pair = Pairing(
            Endpoint("10.0.0.1", 8443, "a".repeat(64)), item.host,
            Grant(item.grant, Secret("b".repeat(64)), listOf("monitor", "guidance")),
        )
        var saved = PhoneState(pair, listOf(prior))
        val platform = object : MobilePlatform() {
            override val storage = object : SecureStorage {
                override suspend fun load() = saved
                override suspend fun save(state: PhoneState) { saved = state }
            }
        }
        val state = MobileState(platform)
        fun failure(reason: Failure) = Reply<Receipt>(1, item.host, item.grant, errorName = reason.name)
        val acknowledged = Receipt(item.key, Delivery.ACKNOWLEDGED, GuidanceId("g1"))
        for (reason in listOf(Failure.BLOCKED, Failure.UNKNOWN)) {
            var sends = 0
            var checks = 0
            val result = dispatchOnce(
                item,
                persist = {
                    saved = PhoneState(pair, listOf(prior, it))
                    state.restore(saved)
                },
                stillCurrent = { true },
                send = {
                    sends++
                    failure(reason)
                },
                lookup = {
                    checks++
                    assertEquals(item, it)
                    state.applyStatus(it, failure(Failure.UNKNOWN))
                },
            )
            assertNull(result)
            assertEquals(1, sends)
            assertEquals(1, checks)
            assertFalse(state.canCheck(prior))
            state.applyStatus(item, failure(Failure.REPLACED))
            state.applyStatus(item, Reply(1, prior.host, item.grant, acknowledged))
            state.applyStatus(item, Reply(1, item.host, GrantId("other"), acknowledged))
            assertEquals(listOf(prior, item), saved.unresolved)
            assertTrue(state.canCheck(item))
            assertFalse(state.notice.orEmpty().contains("Acknowledged"))
            state.applyStatus(item, Reply(1, item.host, item.grant, acknowledged))
            assertEquals(listOf(prior), saved.unresolved)
            assertTrue(state.notice.orEmpty().contains("Acknowledged"))
        }
    }

    @Test
    fun newerMessageAcknowledgementCannotUpdateEarlierReceipt() = runBlocking {
        val request = requestJson.decodeFromJsonElement<Request<Action>>(examples.getValue("action"))
        val item = Unresolved(request.host, checkNotNull(request.grant), request.input.key.copy(kind = Kind.GUIDE))
        val detail = checkNotNull(replyJson.decodeFromJsonElement<Reply<Detail>>(examples.getValue("detail")).data)
        val page = checkNotNull(replyJson.decodeFromJsonElement<Reply<Page>>(examples.getValue("success")).data)
        val message = detail.guidance.single()
        val pair = Pairing(
            Endpoint("10.0.0.1", 8443, "a".repeat(64)), item.host,
            Grant(item.grant, Secret("b".repeat(64)), listOf("monitor", "guidance")),
        )
        val platform = object : MobilePlatform() {
            override val storage = object : SecureStorage {
                override suspend fun load() = PhoneState(pair, listOf(item))
                override suspend fun save(state: PhoneState) { assertTrue(state.unresolved.isEmpty()) }
            }
        }
        val state = MobileState(platform)
        platform.setForeground(true)
        state.restore(platform.storage.load())
        val task = TaskInput(item.key.project, item.key.task)
        state.show(Screen.TEAM, task)
        val queued = Receipt(item.key, Delivery.QUEUED, message.guidance)
        state.applyStatus(item, Reply(1, item.host, item.grant, queued))
        val edited = message.copy(revision = 2, text = "Edited", state = Delivery.ACKNOWLEDGED)
        for (messages in listOf(emptyList(), listOf(edited))) {
            val latest = detail.copy(guidance = messages)
            state.acceptRead(state.beginRead(), Snapshot(Selection(task = task), page, latest, Feature.supported(pair.grant.features)))
            assertEquals(messages, state.snapshot?.detail?.guidance)
            assertTrue(state.notice.orEmpty().contains("Queued"))
            assertFalse(state.notice.orEmpty().contains("Acknowledged"))
        }
    }

    @Test
    fun cancelledSendDoesNotStartLookup() = runBlocking {
        val request = requestJson.decodeFromJsonElement<Request<Action>>(examples.getValue("action"))
        val item = Unresolved(request.host, checkNotNull(request.grant), request.input.key)
        assertFailsWith<CancellationException> {
            dispatchOnce(item, {}, { true }, { throw CancellationException("sleep") }, { error("unexpected lookup") })
        }
        Unit
    }

    @Test
    fun storageFailureOrSleepPreventsDispatch() = runBlocking {
        val request = requestJson.decodeFromJsonElement<Request<Action>>(examples.getValue("action"))
        val item = Unresolved(request.host, checkNotNull(request.grant), request.input.key)
        var sends = 0
        suspend fun attempt(fail: Boolean) = dispatchOnce(
            item,
            persist = { if (fail) throw java.io.IOException() },
            stillCurrent = { fail },
            send = {
                sends++
                error("unexpected send")
            },
            lookup = { error("unexpected lookup") },
        )
        assertFailsWith<java.io.IOException> { attempt(true) }
        assertNull(attempt(false))
        assertEquals(0, sends)
    }

    @Test
    fun replyUsesReviewedManagerAndTaskVersion() {
        val detail = replyJson.decodeFromJsonElement<Reply<Detail>>(examples.getValue("detail"))
        val reviewed = checkNotNull(detail.data)
        val action = requestJson.decodeFromJsonElement<Request<Action>>(examples.getValue("action"))
        val reply = assertIs<Change.Reply>(action.input.change)
        assertEquals(reviewed.manager, reply.recipient)
        assertEquals(reviewed.question, reply.question)
        assertEquals(7L, reply.recipient.taskVersion)
        assertFailsWith<IllegalArgumentException> { reply.recipient.copy(taskVersion = -1) }
        val manager = examples.getValue("detail").jsonObject.getValue("data").jsonObject.getValue("manager")
        assertFailsWith<IllegalArgumentException> {
            replyJson.decodeFromJsonElement<Recipient>(JsonObject(manager.jsonObject - "taskVersion"))
        }
    }

    @Test
    fun guidanceReviewRequiresCompleteBoundedText() {
        val detail = checkNotNull(replyJson.decodeFromJsonElement<Reply<Detail>>(examples.getValue("detail")).data)
        val message = detail.guidance.single()
        assertEquals("Should I continue?", detail.questionText)
        assertEquals("Start with roses", message.text)
        assertFailsWith<IllegalArgumentException> { detail.copy(questionText = null) }
        assertFailsWith<IllegalArgumentException> { detail.copy(question = null) }
        assertFailsWith<IllegalArgumentException> { detail.copy(manager = null) }
        val oversized = "é".repeat(4097)
        for (invalid in listOf(" ", oversized)) {
            assertFailsWith<IllegalArgumentException> { detail.copy(questionText = invalid) }
            assertFailsWith<IllegalArgumentException> { message.copy(text = invalid) }
        }
        val missingText = JsonObject(replyJson.encodeToJsonElement(message).jsonObject - "text")
        assertFailsWith<IllegalArgumentException> { replyJson.decodeFromJsonElement<Message>(missingText) }
    }

    @Test
    fun dualRoutePairEchoesTheConfiguredPhoneAndMac() {
        val raw = examples.getValue("routeOffer").toString()
        val offer = parseOffer(raw, 1)
        assertEquals(ConnectionRoute.LAN, offer.endpoint.route)
        assertEquals("100.64.1.2", offer.endpoint.copy(route = ConnectionRoute.TAILSCALE).address)
        val input = PairInput(offer.offer, "AgentPane phone", offer.tailscale)
        val request = Request(offer.host, input, null, 1)
        assertEquals(examples.getValue("routePair"), requestJson.encodeToJsonElement(request))
        assertFailsWith<IllegalArgumentException> { parseOffer(raw.replace("100.99.2.3", "100.64.1.2"), 1) }
    }

    @Test
    fun manualCodeRequiresCurrentOfferAndExactTransferFields() {
        val code = """
            {"version":1,"host":{"instance":"mac","boot":"boot-1"},
             "address":"10.1.2.3","port":8443,"fingerprint":"${"f".repeat(64)}",
             "offer":"${"a".repeat(64)}","expiresAt":30}
        """.trimIndent()
        val offer = parseOffer(code, now = 29)
        assertEquals("10.1.2.3", offer.endpoint.address)
        assertEquals("a".repeat(64), offer.offer.value)
        assertFailsWith<IllegalArgumentException> { parseOffer(code, now = 30) }
        assertFailsWith<IllegalArgumentException> { parseOffer(code.replace("10.1.2.3", "127.0.0.1"), 29) }
        assertFailsWith<IllegalArgumentException> { parseOffer(code.replace("\"port\"", "\"proxy\":1,\"port\""), 29) }
    }

    @Test
    fun pinnedIdentityRequiresExactPeerAddressSanFingerprintAndLifetime() {
        val pin = "a".repeat(64)
        val address = "192.168.1.23"
        val endpoint = Endpoint(address, 8443, pin)
        fun accepted(peer: String = address, hash: String = pin, san: String = address, now: Long = 15) =
            endpoint.accepts(peer, hash, listOf(san), 10, 20, now)

        assertTrue(accepted())
        assertFalse(accepted(hash = "b".repeat(64)))
        assertFalse(accepted(peer = "192.168.1.24"))
        assertFalse(accepted(san = "192.168.1.24"))
        assertFalse(accepted(now = 21))
        assertFalse(accepted(now = 9))
        for (invalid in listOf("127.0.0.1", "192.168.1.023", "172.32.0.1", "10.0.0.1/path")) {
            assertFailsWith<IllegalArgumentException> { Endpoint(invalid, 8443, pin) }
        }
    }
}
