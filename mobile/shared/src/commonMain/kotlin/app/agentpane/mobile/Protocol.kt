package app.agentpane.mobile

import kotlin.jvm.JvmInline
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

internal val requestJson = Json {
    classDiscriminator = "kind"
    explicitNulls = false
    encodeDefaults = true
}

internal val replyJson = Json(requestJson) {
    ignoreUnknownKeys = true
    coerceInputValues = true
}

internal fun checkId(value: String) {
    require(value.isNotBlank() && value.encodeToByteArray().size <= 128 && value.none { it.isISOControl() })
}

@Serializable @JvmInline internal value class ProjectId(val value: String) { init { checkId(value) } }
@Serializable @JvmInline internal value class TaskId(val value: String) { init { checkId(value) } }
@Serializable @JvmInline internal value class GrantId(val value: String) { init { checkId(value) } }
@Serializable @JvmInline internal value class SessionId(val value: String) { init { checkId(value) } }
@Serializable @JvmInline internal value class AttemptId(val value: String) { init { checkId(value) } }
@Serializable @JvmInline internal value class QuestionId(val value: String) { init { checkId(value) } }
@Serializable @JvmInline internal value class GuidanceId(val value: String) { init { checkId(value) } }
@Serializable @JvmInline internal value class RequestId(val value: String) { init { checkId(value) } }

@Serializable
internal data class Identity(val instance: String, val boot: String) {
    init {
        checkId(instance)
        checkId(boot)
    }
}

private val hex64 = Regex("[0-9a-f]{64}")

@Serializable
@JvmInline
internal value class Secret(val value: String) {
    init { require(hex64.matches(value)) }
    override fun toString() = "[private]"
}

private fun ipv4(address: String): List<Int>? {
    val parts = address.split('.')
    if (parts.size != 4) return null
    return parts.map {
        val number = it.toIntOrNull() ?: return null
        if (number !in 0..255 || number.toString() != it) return null
        number
    }
}

internal fun isLanAddress(address: String): Boolean {
    val parts = ipv4(address) ?: return false
    return parts[0] == 10 || (parts[0] == 172 && parts[1] in 16..31) ||
        (parts[0] == 192 && parts[1] == 168)
}

private fun isTunnelAddress(address: String) =
    ipv4(address)?.let { it[0] == 100 && it[1] in 64..127 } == true

@Serializable
internal data class Tunnel(@SerialName("interface") val name: String, val address: String, val phone: String) {
    init {
        require(Regex("utun[0-9]+").matches(name))
        require(isTunnelAddress(address) && isTunnelAddress(phone) && address != phone)
    }
}

@Serializable
internal enum class ConnectionRoute { LAN, TAILSCALE }

@Serializable
internal data class Endpoint(
    @SerialName("address") val lan: String,
    val port: Int,
    val fingerprint: String,
    val tailscale: Tunnel? = null,
    val route: ConnectionRoute = ConnectionRoute.LAN,
) {
    init {
        require(isLanAddress(lan) && port in 1..65535 && hex64.matches(fingerprint))
        require(route == ConnectionRoute.LAN || tailscale != null)
    }

    val address: String get() = when (route) {
        ConnectionRoute.LAN -> lan
        ConnectionRoute.TAILSCALE -> requireNotNull(tailscale).address
    }

    fun matchesAddresses(ipAddresses: Collection<String>) =
        lan in ipAddresses && (tailscale == null || tailscale.address in ipAddresses)

    fun accepts(
        peerAddress: String,
        leafSha256: String,
        ipAddresses: Collection<String>,
        notBefore: Long,
        notAfter: Long,
        now: Long,
    ): Boolean = peerAddress == address && matchesAddresses(ipAddresses) &&
        fingerprint == leafSha256 && now in notBefore..notAfter
}

@Serializable
internal class Offer(
    val version: Int,
    val host: Identity,
    val address: String,
    val port: Int,
    val fingerprint: String,
    val offer: Secret,
    val expiresAt: Long,
    val tailscale: Tunnel? = null,
) {
    @kotlinx.serialization.Transient
    val endpoint = Endpoint(address, port, fingerprint, tailscale)
    init {
        require(version == 1)
    }
}

@Serializable
internal class PairInput(val offer: Secret, val device: String, val tailscale: Tunnel? = null) {
    init { require(device.isNotBlank() && device.encodeToByteArray().size <= 64) }
}

@Serializable internal class ClaimInput(val exchange: Secret)

@Serializable
internal class Pending(val exchange: Secret, val comparison: String, val expiresAt: Long) {
    init { require(Regex("[0-9]{6}").matches(comparison)) }
}

@Serializable
internal enum class Feature {
    @SerialName("monitor") MONITOR,
    @SerialName("guidance") GUIDANCE,
    @SerialName("permission") PERMISSION;

    companion object {
        fun supported(names: List<String>) = entries.filter { it.name.lowercase() in names }.toSet()
    }
}

@Serializable
internal class Grant(val grant: GrantId, val credential: Secret, val features: List<String>)

@Serializable
internal class Request<T>(val host: Identity, val input: T, val grant: GrantId?, val version: Int) {
    init { require(version == 1) }
}

@Serializable
internal enum class Failure {
    EXPIRED, UNAUTHORIZED, UNSUPPORTED, REPLACED, UNKNOWN, REVOKED, PENDING, INVALID, BLOCKED, BUSY, CONFLICT
}

@Serializable
internal class Reply<T>(
    val version: Int,
    val host: Identity,
    val grant: GrantId? = null,
    val data: T? = null,
    @SerialName("error") private val errorName: String? = null,
) {
    val error: Failure? get() = errorName?.let { name -> Failure.entries.find { it.name == name } ?: Failure.UNKNOWN }
    init { require(version == 1 && ((data == null) != (errorName == null))) }
}

@Serializable
internal data class QueueInput(val offset: Int, val limit: Int, val needsOnly: Boolean) {
    init { require(offset >= 0 && limit in 1..50) }
}

@Serializable internal data class TaskInput(val project: ProjectId, val task: TaskId)
@Serializable internal data class Project(val project: ProjectId, val title: String, val setup: String? = null) {
    val setupNotice: String? get() = when (setup) {
        null -> null
        "checking" -> "Setup in progress. Keep the Mac available for setup decisions."
        else -> "Setup needs attention. Continue on the Mac."
    }
}
@Serializable internal enum class Wait { QUESTION, PERMISSION, WATCH, BLOCKED, UNKNOWN }

@Serializable
internal data class Task(
    val project: ProjectId,
    val task: TaskId,
    val title: String,
    val phase: String,
    val updatedAt: Long,
    val slots: Int,
    val attempt: AttemptId? = null,
    val progress: String? = null,
    @SerialName("wait") private val waitName: String? = null,
) {
    val wait: Wait? get() = waitName?.let { name -> Wait.entries.find { it.name == name } ?: Wait.UNKNOWN }
    init { require(slots >= 0 && updatedAt >= 0) }
}

@Serializable
internal data class Page(
    val features: List<String>,
    val projects: List<Project>,
    val total: Int,
    val needsCount: Int,
    val offset: Int,
    val tasks: List<Task>,
) {
    init {
        require(total >= tasks.size && needsCount in 0..total && offset >= 0)
        require(projects.size <= 64 && tasks.size <= 50)
        require(tasks.all { task -> projects.any { it.project == task.project } })
    }
}

@Serializable
internal data class Member(val role: String, val provider: String, val phase: String, val updatedAt: Long)

@Serializable
internal data class Recipient(
    val attempt: AttemptId,
    val generation: Long,
    val session: SessionId,
    val taskVersion: Long,
    val binding: String? = null,
) {
    init {
        require(generation >= 0 && taskVersion >= 0)
        require(binding == null || binding.matches(Regex("[a-f0-9]{64}")))
    }
}

@Serializable
internal enum class Delivery {
    QUEUED, WRITTEN, SUBMITTED, ACKNOWLEDGED, UNCERTAIN, CANCELLED, RECORDED, DELIVERED, REFUSED, UNKNOWN
}

@Serializable internal enum class Reason { WATCH, ENDED, REPLACED, DISCONNECTED, HELD, UNKNOWN }

@Serializable
internal data class Message(
    val guidance: GuidanceId,
    val revision: Long,
    val text: String,
    val updatedAt: Long,
    val editable: Boolean,
    val state: Delivery = Delivery.UNKNOWN,
    @SerialName("reason") private val reasonName: String? = null,
) {
    val reason: Reason? get() = reasonName?.let { name -> Reason.entries.find { it.name == name } ?: Reason.UNKNOWN }
    init {
        require(revision >= 0)
        checkText(text)
    }

    override fun toString() = "Message([private])"
}

@Serializable
internal data class Tool(
    val attempt: AttemptId,
    val generation: Long,
    val session: SessionId,
    val request: RequestId,
    val requestBoot: String,
    val revision: Long,
) {
    init {
        checkId(requestBoot)
        require(generation >= 0 && revision >= 0)
    }
}

@Serializable
internal class Permission(
    val target: Tool,
    val provider: String,
    val role: String,
    val command: String,
    val workspace: String,
    val createdAt: Long,
) {
    init {
        require(command.isNotBlank() && command.encodeToByteArray().size <= 8192)
        require(workspace.isNotBlank() && workspace.encodeToByteArray().size <= 1024)
    }
}

@Serializable
internal data class Detail(
    val summary: Task,
    val team: List<Member>,
    val guidance: List<Message>,
    val permissions: List<Permission>,
    val manager: Recipient? = null,
    val question: QuestionId? = null,
    val questionText: String? = null,
) {
    init {
        require(team.size <= 64 && guidance.size <= 50 && permissions.size <= 32)
        require(question == null || manager != null)
        require(manager?.binding == null || question != null)
        require((question == null) == (questionText == null))
        questionText?.let(::checkText)
        require(manager == null || manager.attempt == summary.attempt)
        require(permissions.all { it.target.attempt == summary.attempt })
    }

    override fun toString() = "Detail([private])"
}

@Serializable
internal enum class Kind {
    @SerialName("guide") GUIDE,
    @SerialName("reply") REPLY,
    @SerialName("edit") EDIT,
    @SerialName("cancel") CANCEL,
    @SerialName("decide") DECIDE
}

@Serializable
internal data class Operation(
    val operation: String,
    val project: ProjectId,
    val task: TaskId,
    val kind: Kind,
) {
    init {
        require(Regex("[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}").matches(operation))
    }
}

@Serializable internal enum class Decision { ALLOW_ONCE, DENY }

private fun checkText(text: String) {
    require(text.isNotBlank() && text.encodeToByteArray().size <= 8192)
}

@Serializable
internal sealed interface Change {
    @Serializable @SerialName("guide")
    class Guide(val recipient: Recipient, val text: String) : Change {
        init { checkText(text) }
    }

    @Serializable @SerialName("reply")
    class Reply(val recipient: Recipient, val question: QuestionId, val text: String) : Change {
        init { checkText(text) }
    }

    @Serializable @SerialName("edit")
    class Edit(val recipient: Recipient, val guidance: GuidanceId, val revision: Long, val text: String) : Change {
        init {
            require(revision >= 0)
            checkText(text)
        }
    }

    @Serializable @SerialName("cancel")
    class Cancel(val recipient: Recipient, val guidance: GuidanceId, val revision: Long) : Change {
        init { require(revision >= 0) }
    }

    @Serializable @SerialName("decide")
    class Decide(val target: Tool, val decision: Decision) : Change
}

@Serializable
internal class Action(val key: Operation, val change: Change) {
    init {
        val kind = when (change) {
            is Change.Guide -> Kind.GUIDE
            is Change.Reply -> Kind.REPLY
            is Change.Edit -> Kind.EDIT
            is Change.Cancel -> Kind.CANCEL
            is Change.Decide -> Kind.DECIDE
        }
        require(key.kind == kind)
    }
}

@Serializable
internal data class Receipt(
    val key: Operation,
    val state: Delivery = Delivery.UNKNOWN,
    val guidance: GuidanceId? = null,
    @SerialName("reason") private val reasonName: String? = null,
) {
    val reason: Reason? get() = reasonName?.let { name -> Reason.entries.find { it.name == name } ?: Reason.UNKNOWN }
}
