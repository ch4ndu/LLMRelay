package app.agentpane.mobile

import io.ktor.client.request.bearerAuth
import io.ktor.client.request.preparePost
import io.ktor.client.request.setBody
import io.ktor.client.statement.bodyAsChannel
import io.ktor.http.ContentType
import io.ktor.http.contentType
import io.ktor.utils.io.readBuffer
import kotlin.time.Clock
import kotlinx.io.readByteArray
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.decodeFromJsonElement
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive

internal val mobilePaths = setOf(
    "/mobile/v1/pair", "/mobile/v1/claim", "/mobile/v1/queue", "/mobile/v1/task",
    "/mobile/v1/action", "/mobile/v1/status", "/mobile/v1/companion",
)

internal fun parseOffer(raw: String, now: Long = Clock.System.now().toEpochMilliseconds()): Offer {
    require(raw.length <= 2048 && raw.encodeToByteArray().size <= 2048)
    return requestJson.decodeFromString<Offer>(raw).also { require(it.expiresAt > now) }
}

internal fun Reply<*>.matchesScope(expectedHost: Identity, expectedGrant: GrantId?): Boolean {
    val unscopedFailure = error != null && grant == null && error != Failure.REVOKED
    return host == expectedHost && (grant == expectedGrant || unscopedFailure)
}

// The general reply decoder coerces unknown enum values and accepts quoted integers.
// Neither may turn a malformed queue extension into an apparently valid older reply.
private fun JsonObject.checkIntegers(vararg names: String) {
    for (name in names) {
        val number = this[name]?.jsonPrimitive ?: continue
        require(!number.isString && number.content.toLongOrNull() != null)
    }
}

private fun JsonObject.checkBooleans(vararg names: String) {
    for (name in names) {
        val flag = this[name]?.jsonPrimitive ?: continue
        require(!flag.isString && flag.booleanOrNull != null)
    }
}

private fun JsonObject.checkSummary() {
    checkIntegers("priority", "changeAt")
    this["group"]?.let { QueueGroup.valueOf(it.jsonPrimitive.content) }
    this["owner"]?.let { TaskOwner.valueOf(it.jsonPrimitive.content) }
    this["next"]?.let { TaskNext.valueOf(it.jsonPrimitive.content) }
    this["reviewReason"]?.let { ReviewReason.valueOf(it.jsonPrimitive.content) }
    this["change"]?.let { require(it.jsonPrimitive.isString) }
}

internal inline fun <reified T> decodeMonitorReply(text: String): Reply<T> {
    val root = replyJson.parseToJsonElement(text).jsonObject
    val data = root["data"] as? JsonObject
    if (data != null) {
        if (T::class == Page::class) {
            data.checkIntegers("queueViewVersion", "scopedTotal", "total", "needsCount", "offset")
            for (task in data.getValue("tasks").jsonArray) task.jsonObject.checkSummary()
        } else {
            data.getValue("summary").jsonObject.checkSummary()
            data.checkBooleans("watchRequired", "recoveryRequired")
        }
    }
    return replyJson.decodeFromJsonElement(root)
}

internal class MobileClient(
    transport: PinnedTransport,
    private val endpoint: Endpoint,
    private val host: Identity,
    private val grant: Grant? = null,
) : AutoCloseable {
    private val client = transport.open(endpoint)

    override fun close() = client.close()

    suspend fun pair(offer: Offer, device: String): Reply<Pending> {
        require(grant == null && offer.host == host && offer.endpoint.copy(route = endpoint.route) == endpoint)
        require(offer.expiresAt > Clock.System.now().toEpochMilliseconds())
        return post("pair", PairInput(offer.offer, device, offer.tailscale))
    }

    suspend fun claim(pending: Pending): Reply<Grant> {
        require(grant == null && pending.expiresAt > Clock.System.now().toEpochMilliseconds())
        return post("claim", ClaimInput(pending.exchange))
    }

    suspend fun queue(input: QueueInput): Reply<Page> {
        requireFeature(Feature.MONITOR)
        return post<QueueInput, Page>("queue", input).also {
            it.data?.validate(input)
        }
    }

    suspend fun task(input: TaskInput): Reply<Detail> {
        requireFeature(Feature.MONITOR)
        return post<TaskInput, Detail>("task", input).also {
            val detail = it.data ?: return@also
            val task = detail.summary
            require(task.project == input.project && task.task == input.task)
            require(detail.guidance.distinctBy { message -> message.guidance }.size == detail.guidance.size)
            require(detail.permissions.all { p -> p.target.requestBoot == host.boot })
            require(detail.permissions.distinctBy { p -> p.target.request }.size == detail.permissions.size)
        }
    }

    suspend fun action(action: Action): Reply<Receipt> {
        requireFeature(if (action.key.kind == Kind.DECIDE) Feature.PERMISSION else Feature.GUIDANCE)
        return post<Action, Receipt>("action", action).also { require(it.data == null || it.data.key == action.key) }
    }

    suspend fun status(key: Operation): Reply<Receipt> {
        requireNotNull(grant)
        return post<Operation, Receipt>("status", key).also { require(it.data == null || it.data.key == key) }
    }

    fun fits(input: CompanionInput) = encode(input).size <= 16 * 1024

    suspend fun companion(input: CompanionInput): Reply<kotlinx.serialization.json.JsonObject> {
        requireFeature(Feature.MONITOR)
        require(input.permission() in CompanionFeature.supported(requireNotNull(grant).features))
        return post("companion", input)
    }

    private fun requireFeature(feature: Feature) {
        require(feature in Feature.supported(requireNotNull(grant).features))
    }

    fun fits(action: Action) = encode(action).size <= 16 * 1024

    private inline fun <reified I> encode(input: I): ByteArray {
        return requestJson.encodeToString(Request(host, input, grant?.grant, version = 1)).encodeToByteArray()
    }

    private suspend inline fun <reified I, reified O> post(path: String, input: I): Reply<O> {
        val body = encode(input)
        require(body.size <= 16 * 1024)
        return client.preparePost("https://${endpoint.address}:${endpoint.port}/mobile/v1/$path") {
            contentType(ContentType.Application.Json)
            grant?.let { bearerAuth(it.credential.value) }
            setBody(body)
        }.execute { response ->
            require(response.contentType()?.match(ContentType.Application.Json) == true)
            val limit = 256 * 1024
            val bytes = response.bodyAsChannel().readBuffer(limit.toLong() + 1).readByteArray()
            require(bytes.size <= limit)
            val text = bytes.decodeToString(throwOnInvalidSequence = true)
            val reply = if (path == "queue" || path == "task") decodeMonitorReply<O>(text)
                else replyJson.decodeFromString<Reply<O>>(text)
            require(reply.matchesScope(host, grant?.grant))
            require(if (reply.data != null) response.status.value == 200 else response.status.value in 400..599)
            reply
        }
    }
}
