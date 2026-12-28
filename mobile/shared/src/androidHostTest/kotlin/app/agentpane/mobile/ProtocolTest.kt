package app.agentpane.mobile

import io.ktor.client.HttpClient
import io.ktor.client.engine.okhttp.OkHttp
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlin.time.Duration.Companion.seconds
import kotlin.time.TestTimeSource
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.decodeFromJsonElement
import kotlinx.serialization.json.encodeToJsonElement
import kotlinx.serialization.json.jsonObject
import okhttp3.Interceptor
import okhttp3.Protocol
import okhttp3.Response
import okhttp3.ResponseBody.Companion.toResponseBody
import okio.Buffer

class ProtocolTest {
    @Test
    fun activeVpnOverWifiExplainsWhyTheLanRequestCannotStart() {
        val failure = assertFailsWith<RouteUnavailable> {
            requireAndroidTransport(ConnectionRoute.LAN, vpn = true, ordinary = false, local = true)
        }
        assertEquals(RouteUnavailable.Reason.VPN_ON_LAN, failure.reason)
        assertTrue("VPN" in connectionMessage(failure))
        assertFalse("private" in connectionMessage(java.io.IOException("private")))
        requireAndroidTransport(ConnectionRoute.LAN, vpn = false, ordinary = true, local = true)
        requireAndroidTransport(ConnectionRoute.TAILSCALE, vpn = true, ordinary = false, local = false)
        assertEquals(RouteUnavailable.Reason.LOCAL_NETWORK_REQUIRED, assertFailsWith<RouteUnavailable> {
            requireAndroidTransport(ConnectionRoute.LAN, vpn = false, ordinary = true, local = false)
        }.reason)
        assertEquals(RouteUnavailable.Reason.TUNNEL_REQUIRED, assertFailsWith<RouteUnavailable> {
            requireAndroidTransport(ConnectionRoute.TAILSCALE, vpn = false, ordinary = true, local = true)
        }.reason)
    }

    private val examples = checkNotNull(javaClass.getResourceAsStream("/examples.json")).bufferedReader().use {
        replyJson.parseToJsonElement(it.readText()).jsonObject
    }

    @Test
    fun chatProfileAndSetupStatusAreBoundedAndOptionalOnOldHosts() {
        val profile = replyJson.decodeFromJsonElement<ConversationProfile>(examples.getValue("chatProfile"))
        assertTrue(profile.supported)
        val empty = Project(ProjectId("project"), "Shared")
        assertNull(empty.setupNotice)
        assertTrue(checkNotNull(empty.copy(setup = "checking").setupNotice).contains("progress"))
        assertTrue(checkNotNull(empty.copy(setup = "mac").setupNotice).contains("Mac"))
    }

    @Test
    fun deliveryUsesTheSameReadPollAndApprovalAsTheHost() {
        fun projection(name: String) = deliveryProjection(examples.getValue(name).jsonObject)
        val pending = projection("deliveryPending")
        assertEquals(setOf("id", "phase"), pending.value.keys)
        assertFailsWith<IllegalArgumentException> {
            deliveryResult(JsonObject(pending.value + ("elapsed" to JsonPrimitive(1))))
        }
        assertEquals(PREPARATION_SECONDS.toString(), examples.getValue("deliveryPreparationSeconds").toString())
        val id = assertIs<DeliveryResult.Pending>(deliveryResult(pending.value)).id
        fun input(request: DeliveryRequest) = CompanionInput(
            Mode.READ, pending.project, pending.target, companionBody(pending.feature, request),
        )
        assertEquals(examples.getValue("deliveryReview"), requestJson.encodeToJsonElement(input(DeliveryRequest.Review(id))))
        assertEquals(examples.getValue("deliveryPoll"), requestJson.encodeToJsonElement(input(DeliveryRequest.Poll(id))))
        val held = assertIs<DeliveryResult.Held>(deliveryResult(projection("deliveryHeld").value))
        assertEquals(id, held.id)
        assertEquals(DeliveryHold.REVIEW_ON_MAC, held.reason)
        val ready = projection("deliveryReady")
        val result = assertIs<DeliveryResult.Ready>(deliveryResult(ready.value))
        assertEquals(id, result.id)
        val review = result.review
        assertEquals("first\n", review.bodies[checkNotNull(review.commits.first().files.single().after)])
        val sample = examples.getValue("deliveryConfirm")
        val key = requestJson.decodeFromJsonElement<CompanionKey>(sample.jsonObject.getValue("key"))
        val approval = DeliveryRequest.Approve(id, review.action, review.proof)
        val write = CompanionInput(Mode.WRITE, key = key, projectVersion = ready.projectVersion, version = ready.version,
            body = companionBody<DeliveryRequest>(ready.feature, approval))
        assertEquals(sample, requestJson.encodeToJsonElement(write))
    }

    @Test
    fun deliveryRejectsUnknownFieldsWrongTypesAndInconsistentReviews() {
        val sample = examples.getValue("deliveryReady").jsonObject
        val extra = "extra" to JsonPrimitive(true)
        assertFailsWith<IllegalArgumentException> { deliveryProjection(JsonObject(sample + extra)) }
        val value = sample.getValue("value").jsonObject
        assertFailsWith<IllegalArgumentException> { deliveryResult(JsonObject(value + extra)) }
        val review = value.getValue("review").jsonObject
        val valid = JsonObject(review + ("repository" to JsonPrimitive("team/-tools")) +
            ("snapshot" to JsonPrimitive("ABCDEF01-0000-4000-8000-000000000001")))
        val ready = assertIs<DeliveryResult.Ready>(deliveryResult(JsonObject(value + ("review" to valid))))
        assertEquals("team/-tools", ready.review.repository)
        for (invalid in listOf(
            review + extra, review - "remoteHead", review + ("version" to JsonPrimitive(2)),
            review + ("version" to JsonPrimitive("1")), review + ("state" to JsonPrimitive("open")),
            review + ("proof" to JsonPrimitive("invalid")),
            review + ("repository" to JsonPrimitive("-team/tools")),
            review + ("repository" to JsonPrimitive("team-/tools")),
            review + ("repository" to JsonPrimitive("a".repeat(40) + "/tools")),
            review + ("repository" to JsonPrimitive("team/" + "a".repeat(101))),
            review + ("repository" to JsonPrimitive("team/tools.GiT")),
            review + ("repository" to JsonPrimitive("team/tools.")),
            review + ("branch" to JsonPrimitive("agentpane/task-0123456789abcdefabcD")),
            review + ("branch" to JsonPrimitive("agentpane/task")),
            review + ("snapshot" to JsonPrimitive("00000000-0000-0000-0000-000000000000")),
            review + ("snapshot" to JsonPrimitive("00000000000040008000000000000001")),
            review + ("changes" to JsonArray(emptyList())),
        )) {
            assertFailsWith<IllegalArgumentException> {
                deliveryResult(JsonObject(value + ("review" to JsonObject(invalid))))
            }
        }
    }

    @Test
    fun freshChatPersistsBothKeysAndNeedsTheHostToRetireTheOldReminder() = runBlocking {
        val features = listOf("monitor", "chat")
        val pair = Pairing(Endpoint("10.0.0.1", 8443, "a".repeat(64)), Identity("mac", "boot"),
            Grant(GrantId("chat"), Secret("b".repeat(64)), features))
        val project = ProjectId("project")
        val key = CompanionKey("b5ae9b17-6a40-4db7-ad58-b617cd39a64e", project,
            CompanionTarget.Project, CompanionFeature.CHAT)
        val old = SavedOperation(pair.host, pair.grant.grant, key)
        val fresh = old.copy(key = key.copy(operation = "bb34e32d-a710-4d51-8114-643ebc5806a3"))
        var saved = PhoneState(pair, requests = listOf(old))
        val platform = object : MobilePlatform() {
            override val storage = object : SecureStorage {
                override suspend fun load() = saved
                override suspend fun save(state: PhoneState) { saved = state }
            }
        }
        platform.setForeground(true)
        val owner = MobileState(platform)
        owner.restore(saved)
        val page = Page(features, listOf(Project(project, "Shared")), 0, 0, 0, emptyList())
        owner.acceptRead(owner.beginRead(), Snapshot(Selection(), page, null, Feature.supported(features)))
        owner.open(CompanionRoute(Destination.CONVERSATION, project))
        val state = CompanionState(owner, checkNotNull(owner.binding))
        assertFalse(state.canWrite)
        assertFalse(state.canSendChat(fresh.key.operation))
        assertTrue(state.canSendChat(key.operation))
        assertFailsWith<IllegalArgumentException> {
            owner.dispatchCompanion(fresh, { true }, { false }) { error("Missing acknowledgement") }
        }
        var sent = 0
        owner.dispatchCompanion(fresh, { state.online }, { false }, key.operation) {
            assertEquals(listOf(old, fresh), saved.requests)
            sent++
            null
        }
        assertEquals(1, sent)
        assertFalse(state.canSendChat(key.operation))
        fun visibleNotice(): String? {
            val pending = owner.pendingCompanionReminder()
            return owner.companionNotice(pending)
        }
        val failure = "The Mac did not confirm this request. Choose Check request status again."
        owner.recordCompanion(fresh, null)
        assertEquals(listOf(old, fresh), saved.requests)
        assertTrue(owner.checkFailed(fresh.key))
        assertEquals(failure, visibleNotice())
        owner.recordCompanion(old, CompanionReceipt(key, Outcome.UNCERTAIN))
        assertEquals(failure, visibleNotice())
        owner.recordCompanion(fresh, CompanionReceipt(fresh.key, Outcome.APPLIED))
        assertFalse(owner.checkFailed(fresh.key))
        assertNull(visibleNotice())
        assertFalse(state.canWrite)
        owner.recordCompanion(old, CompanionReceipt(key, Outcome.UNCERTAIN, chatAcknowledged = true))
        assertTrue(state.canWrite)
        assertEquals(Outcome.UNCERTAIN, saved.requests.first().state)
        assertTrue(saved.requests.first().chatAcknowledged)
    }

    @Test
    fun expiredReviewReleasesOnlyAnUnsentReservation() = runBlocking {
        val input = requestJson.decodeFromJsonElement<CompanionInput>(examples.getValue("deliveryConfirm"))
        val key = checkNotNull(input.key)
        val features = listOf("monitor", "review", "publish")
        val pair = Pairing(Endpoint("10.0.0.1", 8443, "a".repeat(64)), Identity("mac", "boot"),
            Grant(GrantId("delivery"), Secret("b".repeat(64)), features))
        val clock = TestTimeSource()
        var saved = PhoneState(pair)
        val platform = object : MobilePlatform() {
            override val storage = object : SecureStorage {
                override suspend fun load() = saved
                override suspend fun save(state: PhoneState) {
                    saved = state
                    clock += 1.seconds
                }
            }
        }
        platform.setForeground(true)
        val owner = MobileState(platform)
        owner.restore(saved)
        val page = Page(features, listOf(Project(key.project, "Shared")), 0, 0, 0, emptyList())
        owner.acceptRead(owner.beginRead(), Snapshot(Selection(), page, null, Feature.supported(features), clock.markNow()))
        owner.open(CompanionRoute(Destination.DELIVERY, key.project, key.target))
        val state = CompanionState(owner, checkNotNull(owner.binding))
        val item = SavedOperation(pair.host, pair.grant.grant, key)
        val deadline = clock.markNow() + 1.seconds
        owner.dispatchCompanion(item, { state.online }, { deadline.hasPassedNow() }) {
            error("Expired review reached transport")
        }
        assertTrue(deadline.hasPassedNow())
        assertTrue(owner.notice.orEmpty().contains("Finish on the Mac"))
        assertTrue(saved.requests.isEmpty())
        assertTrue(state.canWrite)

        val next = item.copy(key = key.copy(operation = "bb34e32d-a710-4d51-8114-643ebc5806a3"))
        val later = clock.markNow() + 2.seconds
        assertFailsWith<java.io.IOException> {
            owner.dispatchCompanion(next, { state.online }, { later.hasPassedNow() }) {
                assertEquals(next, saved.requests.single())
                clock += 1.seconds
                throw java.io.IOException()
            }
        }
        assertEquals(next, saved.requests.single())
        assertFalse(state.canWrite)
    }

    @Test
    fun cancellationDuringReservationReconcilesAnAlreadyLoadedSuccessor() = runBlocking {
        val example = requestJson.decodeFromJsonElement<Request<CompanionInput>>(examples.getValue("companionStatus"))
        val item = SavedOperation(example.host, checkNotNull(example.grant), checkNotNull(example.input.key))
        val grant = Grant(item.grant, Secret("b".repeat(64)), listOf("monitor", "chat"))
        var disk = PhoneState(Pairing(Endpoint("10.0.0.1", 8443, "a".repeat(64)), item.host, grant))
        val release = CompletableDeferred<Unit>()
        val platform = object : MobilePlatform() {
            override val storage = object : SecureStorage {
                override suspend fun load() = disk
                override suspend fun save(state: PhoneState) {
                    release.await()
                    disk = state
                    if (state.requests.single().state == Outcome.REFUSED) throw CancellationException()
                }
            }
        }
        platform.setForeground(true)
        val first = MobileState(platform).also { it.restore(disk) }
        val successor = MobileState(platform).also { it.restore(disk) }
        val writing = launch(start = CoroutineStart.UNDISPATCHED) {
            first.dispatchCompanion(item, { true }, { false }) { error("Cancelled before transport") }
        }
        writing.cancel()
        val refreshing = launch(start = CoroutineStart.UNDISPATCHED) { successor.refreshStorage() }
        release.complete(Unit)
        writing.join()
        refreshing.join()
        assertTrue(writing.isCancelled)
        assertEquals(item, disk.requests.single())
        assertEquals(item, successor.requests.single())
        assertFailsWith<IllegalArgumentException> {
            successor.dispatchCompanion(item, { true }, { false }) { error("Replayed reservation") }
        }
        assertFailsWith<CancellationException> {
            successor.recordCompanion(item, CompanionReceipt(item.key, Outcome.REFUSED))
        }
        assertTrue(successor.canRetryStorage)
        successor.refreshStorage()
        assertEquals(Outcome.REFUSED, successor.requests.single().state)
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
        assertTrue(reply.matchesScope(request.host, request.grant))
        assertEquals(request.input.key, receipt.key)
        assertEquals(Delivery.RECORDED, receipt.state)
        assertFalse(receipt.confirmedFor(request.input.key))
        assertEquals(examples.getValue("decide"), requestJson.encodeToJsonElement(request))
        assertEquals(examples.getValue("recorded"), replyJson.encodeToJsonElement(reply))
    }

    @Test
    fun decisionReceiptRequiresARecognizedOutcome() {
        val key = requestJson.decodeFromJsonElement<Request<Action>>(examples.getValue("decide")).input.key
        val sample = examples.getValue("recorded").jsonObject
        val recorded = sample.getValue("data").jsonObject
        fun receipt(fields: Map<String, JsonElement>): Receipt {
            val reply = JsonObject(sample + ("data" to JsonObject(fields)))
            return replyJson.decodeFromString<Reply<Receipt>>(reply.toString()).value()
        }

        val extra = "delivered" to JsonPrimitive(true)
        val delivered = recorded + ("state" to JsonPrimitive("DELIVERED"))
        assertEquals(Receipt(key, Delivery.DELIVERED), receipt(delivered + extra))
        for (fields in listOf(recorded - "state", recorded + ("state" to JsonPrimitive("FUTURE")))) {
            val unknown = receipt(fields + extra)
            assertEquals(Delivery.UNKNOWN, unknown.state)
            assertFalse(unknown.confirmedFor(key))
        }
        val refused = recorded + ("state" to JsonPrimitive("REFUSED"))
        assertTrue(receipt(refused).confirmedFor(key))
        val unknownReason = receipt(refused + ("reason" to JsonPrimitive("FUTURE")))
        assertEquals(Reason.UNKNOWN, unknownReason.reason)
        assertFalse(unknownReason.confirmedFor(key))
        assertFailsWith<IllegalArgumentException> { receipt(delivered - "key") }
        assertFailsWith<IllegalArgumentException> { receipt(delivered + ("state" to JsonObject(emptyMap()))) }
        assertFailsWith<IllegalArgumentException> {
            replyJson.decodeFromJsonElement<Reply<Receipt>>(JsonObject(sample + ("error" to JsonPrimitive("UNKNOWN"))))
        }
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
    fun taskAdmissionUsesTheLiveSessionAndRetiresAThrownPreflight() = runBlocking {
        val reply = replyJson.decodeFromJsonElement<Reply<Detail>>(examples.getValue("detail"))
        val detail = checkNotNull(reply.data)
        val page = checkNotNull(replyJson.decodeFromJsonElement<Reply<Page>>(examples.getValue("success")).data)
        val features = listOf("monitor", "guidance")
        val pair = Pairing(Endpoint("10.0.0.1", 8443, "a".repeat(64)), reply.host,
            Grant(checkNotNull(reply.grant), Secret("b".repeat(64)), features))
        val opened = CompletableDeferred<Unit>()
        var attempts = 0
        val platform = object : MobilePlatform() {
            override val storage = object : SecureStorage {
                override suspend fun load() = PhoneState(pair)
                override suspend fun save(state: PhoneState) = error("Preflight must precede reservation")
            }
            override val transport = PinnedTransport {
                attempts++
                opened.complete(Unit)
                throw Rejected(Failure.BLOCKED)
            }
        }
        platform.setForeground(true)
        val state = MobileState(platform)
        val observer = launch { state.observe() }
        try {
            opened.await()
            val task = TaskInput(detail.summary.project, detail.summary.task)
            state.show(Screen.GUIDE, task)
            val snapshot = Snapshot(Selection(task = task), page, detail, Feature.supported(features))
            state.acceptRead(state.beginRead(), snapshot)
            val review = Review(state.epoch, snapshot, Kind.REPLY, "Continue")
            val before = attempts
            assertFalse(state.submit(review) { false })
            assertEquals(before, attempts)
            assertTrue(state.submit(review) { true })
            assertEquals(before + 1, attempts)
            assertTrue(state.epoch != review.epoch)
            assertTrue(state.unresolved.isEmpty())
            assertFalse(state.submit(review) { true })

            // Both activation changes can precede the observer replacing its session.
            platform.setForeground(false)
            platform.setForeground(true)
            state.restore(PhoneState(pair))
            state.acceptRead(state.beginRead(), snapshot)
            assertTrue(state.canAct)
            val resumed = Review(state.epoch, snapshot, Kind.REPLY, "Continue")
            assertFalse(state.submit(resumed) { true })
            assertEquals(before + 1, attempts)
        } finally {
            observer.cancel()
            observer.join()
        }
    }

    @Test
    fun failedChatCheckCannotPrepareANewConversationUntilTheMacConfirmsUncertainty() {
        val example = requestJson.decodeFromJsonElement<Request<CompanionInput>>(examples.getValue("companionStatus"))
        val key = checkNotNull(example.input.key)
        val draft = key.copy(operation = "9afd046d-e186-4968-b6fc-cd244e5743fe", feature = CompanionFeature.DRAFT)
        val otherChat = "bb34e32d-a710-4d51-8114-643ebc5806a3"
        val page = Page(listOf("monitor", "chat", "draft"), listOf(Project(key.project, "Shared")), 0, 0, 0, emptyList())
        val profile = replyJson.decodeFromJsonElement<ConversationProfile>(examples.getValue("chatProfile"))
        val read = CompanionInput(Mode.READ, key.project, key.target,
            companionBody<ConversationRequest>(key.feature, ConversationRequest.Read))
        fun chatReply(
            availability: ConversationAvailability,
            operation: String = key.operation,
        ): Triple<String, JsonElement, JsonElement> {
            val history = ConversationData(availability, "b5ae9b17-6a40-4db7-ad58-b617cd39a64e",
                1, emptyList(), true, profile, operation)
            val projection = Projection(key.project, key.target, key.feature, 1, 1, history)
            return Triple("companion", requestJson.encodeToJsonElement(read), requestJson.encodeToJsonElement(projection))
        }
        val chat = chatReply(ConversationAvailability.RECOVERABLE)
        val queue = queueReply(page)
        val replies = listOf(
            queue, chat, queue,
            queue, statusReply(key, null), queue,
            queue, chat, queue,
            queue, statusReply(key, Outcome.UNCERTAIN), queue,
            queue, chat, queue,
            queue, chatReply(ConversationAvailability.BUSY), queue,
            queue, chat, queue,
            queue, statusReply(key, null), queue,
            queue, statusReply(draft, Outcome.PENDING),
            queue, chatReply(ConversationAvailability.RECOVERABLE, otherChat), queue,
            queue, chat, queue,
            queue, statusReply(key, null), queue,
            queue, statusReply(key, Outcome.APPLIED), queue,
        )
        withPendingRequest(key, page, replies) { owner, awaitClient ->
            fun openChat(): CompanionState {
                owner.chooseProject(Destination.CONVERSATION)
                return CompanionState(owner, checkNotNull(owner.binding))
            }
            val original = openChat()
            val editor = conversationEditor(original)
            editor.reconcile()
            val pending = awaitClient()
            assertEquals(key.operation, editor.view.history?.recovery)
            editor.accept(editor.view, ConversationIntent.Check)
            awaitClient()
            assertNull(editor.view.checked)
            assertEquals(pending, editor.access().requests.single())
            val failure = "The Mac did not confirm this request. Choose Check request status again."
            assertEquals(failure, owner.companionNotice(pending))
            assertNull(original.chatRecoveryNotice)
            assertNull(owner.companionNotice(pending.copy(key = key.copy(project = ProjectId("other")))))
            editor.accept(editor.view, ConversationIntent.Prepare)
            assertNull(editor.view.acknowledged)

            editor.accept(editor.view, ConversationIntent.Refresh)
            assertEquals(pending, awaitClient())
            assertEquals(failure, owner.companionNotice(pending))
            editor.accept(editor.view, ConversationIntent.Check)
            assertEquals(pending.copy(state = Outcome.UNCERTAIN), awaitClient())
            assertNull(owner.companionNotice(editor.access().requests.single()))
            editor.reconcile()
            awaitClient()
            assertEquals(key.operation, editor.view.checked)
            assertTrue(editor.writable)
            assertNull(editor.view.acknowledged)
            editor.accept(editor.view, ConversationIntent.Prepare)
            assertEquals(key.operation, editor.view.acknowledged)
            assertTrue(editor.access().requests.single().unresolved)

            editor.accept(editor.view, ConversationIntent.Refresh)
            awaitClient()
            assertEquals(key.operation, editor.view.history?.recovery)
            assertFalse(editor.writable)
            editor.accept(editor.view, ConversationIntent.Prepare)
            assertNull(editor.view.acknowledged)

            owner.show(Screen.MAC)
            val controls = macControls(owner, owner.macBinding()) { true }
            val resolve = MacConfirmation.Resolve(owner.requests.single())
            controls.accept(controls.reviewing, MacIntent.Review(resolve))
            controls.accept(controls.reviewing, MacIntent.Confirm(resolve))
            assertTrue(owner.requests.isEmpty())
            owner.show(Screen.QUEUE)
            owner.dispatchCompanion(pending.copy(key = draft, state = Outcome.UNCERTAIN), { owner.online }, { false }) { null }

            suspend fun checkRemovedChat(session: CompanionState): ConversationEditor {
                val chatEditor = conversationEditor(session)
                chatEditor.reconcile()
                val other = awaitClient()
                assertEquals(draft, other.key)
                assertEquals(key.operation, chatEditor.view.history?.recovery)
                assertNull(session.chatRecoveryNotice)
                assertNull(owner.companionNotice(other))
                chatEditor.accept(chatEditor.view, ConversationIntent.Check)
                assertEquals(other, awaitClient())
                assertEquals(other, owner.pendingCompanionReminder())
                assertTrue(owner.checkFailed(key))
                assertNull(chatEditor.view.checked)
                chatEditor.accept(chatEditor.view, ConversationIntent.Prepare)
                assertNull(chatEditor.view.acknowledged)
                assertEquals(failure, session.chatRecoveryNotice)
                return chatEditor
            }
            val session = openChat()
            val removed = checkRemovedChat(session)
            owner.refresh()
            assertEquals(pending.copy(key = draft), awaitClient())
            assertEquals(failure, session.chatRecoveryNotice)
            removed.accept(removed.view, ConversationIntent.Refresh)
            awaitClient()
            assertEquals(otherChat, removed.view.history?.recovery)
            assertTrue(owner.checkFailed(key))
            assertNull(session.chatRecoveryNotice)
            owner.closeCompanion()
            assertFalse(owner.checkFailed(key))
            val next = openChat()
            val reopened = checkRemovedChat(next)
            reopened.accept(reopened.view, ConversationIntent.Check)
            assertEquals(pending.copy(key = draft), awaitClient())
            assertFalse(owner.checkFailed(key))
            assertNull(next.chatRecoveryNotice)
            assertNull(owner.companionNotice(owner.pendingCompanionReminder()))
        }
    }

    @Test
    fun appliedStatusRefreshesTheBoundTaskAndKeepsTheReceiptIfManualRefreshFails() {
        val old = Task(ProjectId("project"), TaskId("task"), "Original", "backlog", 1, 0)
        val updated = old.copy(title = "Revised", updatedAt = 2)
        val target = CompanionTarget.Task(old.task)
        val key = CompanionKey("9afd046d-e186-4968-b6fc-cd244e5743fe", old.project, target, CompanionFeature.DRAFT)
        val page = Page(listOf("monitor", "draft"), listOf(Project(old.project, "Shared")), 1, 0, 0, listOf(old))
        val selected = TaskInput(old.project, old.task)
        fun detail(task: Task) = Triple("task", requestJson.encodeToJsonElement(selected),
            requestJson.encodeToJsonElement(Detail(task, emptyList(), emptyList(), emptyList())))
        val queue = queueReply(page)
        val applied = statusReply(key, Outcome.APPLIED)
        val replies = listOf(
            queue, detail(old), statusReply(key, Outcome.PENDING),
            queue, detail(old), applied,
            queueReply(page.copy(tasks = listOf(updated))), detail(updated),
        )
        withPendingRequest(key, page, replies) { owner, awaitClient ->
            owner.show(Screen.TEAM, selected)
            val pending = awaitClient()
            owner.open(CompanionRoute(Destination.DELEGATION, old.project, target))
            val editor = workEditor(CompanionState(owner, checkNotNull(owner.binding)))
            assertEquals(old, editor.access().task)
            owner.refresh()
            val saved = awaitClient()
            assertEquals(pending.copy(state = Outcome.APPLIED), saved)
            assertEquals(updated, owner.snapshot?.page?.tasks?.single())
            val live = editor.access()
            assertTrue(live.current && live.online && !live.busy)
            assertEquals(updated, live.task)
            assertEquals(saved, live.records.terminalOperation(key))
        }
        withPendingRequest(key, page, listOf(applied, queueReply(null))) { owner, awaitClient ->
            owner.show(Screen.MAC)
            val controls = macControls(owner, owner.macBinding()) { true }
            val pending = owner.requests.single()
            controls.accept(controls.reviewing, MacIntent.CheckRequest(pending))
            assertEquals(pending.copy(state = Outcome.APPLIED), awaitClient())
            assertTrue(owner.ready)
            assertFalse(owner.online)
            assertFalse(owner.canAct)
        }
    }

    private fun queueReply(page: Page?) = Triple("queue", requestJson.encodeToJsonElement(QueueInput(0, 25, false)),
        page?.let { requestJson.encodeToJsonElement(it) })

    private fun statusReply(key: CompanionKey, outcome: Outcome?) = Triple("companion",
        requestJson.encodeToJsonElement(CompanionInput(Mode.STATUS, key = key)),
        outcome?.let { requestJson.encodeToJsonElement(CompanionReceipt(key, it)) })

    private fun withPendingRequest(
        key: CompanionKey,
        page: Page,
        replies: List<Triple<String, JsonElement, JsonElement?>>,
        exercise: suspend (MobileState, suspend () -> SavedOperation) -> Unit,
    ) = runBlocking {
        val item = SavedOperation(Identity("mac", "boot-1"), GrantId("reconnect-phone"), key, Outcome.PENDING)
        val pair = Pairing(Endpoint("10.0.0.1", 8443, "a".repeat(64)), item.host,
            Grant(item.grant, Secret("b".repeat(64)), page.features))
        var disk = PhoneState(pair, requests = listOf(item))
        val expected = (listOf(queueReply(page), statusReply(key, item.state)) + replies).iterator()
        val unexpected = CompletableDeferred<Exception>()
        val interceptor = Interceptor { chain ->
            val request = chain.request()
            val data = try {
                val (path, input, response) = expected.next()
                check(request.method == "POST" && request.url.toString() == "https://10.0.0.1:8443/mobile/v1/$path")
                val buffer = Buffer()
                checkNotNull(request.body).writeTo(buffer)
                check(requestJson.parseToJsonElement(buffer.readUtf8()).jsonObject["input"] == input)
                response
            } catch (failure: Exception) {
                unexpected.complete(failure)
                throw java.io.IOException("Unexpected mobile request")
            }
            val reply = Reply(1, item.host, item.grant, data, errorName = if (data == null) "UNKNOWN" else null)
            Response.Builder().request(request).protocol(Protocol.HTTP_1_1).code(if (data == null) 500 else 200)
                .message("Local response").header("Content-Type", "application/json")
                .body(requestJson.encodeToString(reply).toResponseBody()).build()
        }
        val clients = Channel<Job>(1)
        val platform = object : MobilePlatform() {
            override val storage = object : SecureStorage {
                override suspend fun load() = disk
                override suspend fun save(state: PhoneState) { disk = state }
            }
            override val transport = PinnedTransport {
                HttpClient(OkHttp) { engine { config { addInterceptor(interceptor) } } }
                    .also { clients.trySend(it.coroutineContext.job).getOrThrow() }
            }
        }
        platform.setForeground(true)
        val owner = MobileState(platform)
        val observer = launch { owner.observe() }
        suspend fun awaitClient(): SavedOperation {
            clients.receive().join()
            if (unexpected.isCompleted) throw unexpected.await()
            assertFalse(owner.busy)
            assertEquals(disk.requests, owner.requests)
            return disk.requests.single()
        }
        try {
            // Finish before the foreground owner's first periodic poll.
            withTimeout(4_000) {
                assertEquals(item, awaitClient())
                assertTrue(owner.online)
                exercise(owner, ::awaitClient)
                assertFalse(owner.busy)
                assertTrue(clients.tryReceive().isFailure)
                assertFalse(expected.hasNext())
            }
        } finally {
            observer.cancelAndJoin()
        }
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
