package app.agentpane.mobile

import kotlin.jvm.JvmInline
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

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
internal data class QueueInput(
    val offset: Int,
    val limit: Int,
    val needsOnly: Boolean,
    val queueViewVersion: Int? = null,
    val group: QueueGroup? = null,
    val priority: Long? = null,
) {
    init {
        require(offset >= 0 && limit in 1..50)
        require(queueViewVersion == 1 || (queueViewVersion == null && group == null && priority == null))
        require(!needsOnly || group == null || group == QueueGroup.NEEDS)
    }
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
@Serializable internal enum class QueueGroup { RUNNING, NEEDS, WAITING, DONE }
@Serializable internal enum class TaskOwner { USER, MAC, MANAGER, AGENT, NONE, UNKNOWN }
@Serializable internal enum class TaskNext {
    REVIEW_PERMISSION, CHECK_QUESTION, REPLY, WATCH, REVIEW_PLAN, REVIEW_RESULT, REVIEW_AGAIN, OPEN_MAC, WAIT, COMPLETE, UNKNOWN
}
@Serializable internal enum class ReviewReason { REVIEWER_EXITED, DELIVERY_FAILED }
internal enum class TaskAccess {
    WAITING, ACTIVE, ADVANCING, PAUSED, BLOCKED, DECIDING, ACCEPTED_LOCALLY, DECLINED, WITHDRAWN, EXPIRED, UNKNOWN
}
internal enum class AccessReason { WITHDRAWN, PERMISSION, CHANGED, REVIEW, CHECKS, HOLD, UNCONFIRMED }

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
    val group: QueueGroup? = null,
    val priority: Long? = null,
    val owner: TaskOwner? = null,
    val next: TaskNext? = null,
    val reviewReason: ReviewReason? = null,
    @SerialName("access") private val accessName: String? = null,
    @SerialName("accessReason") private val accessReasonName: String? = null,
    val changeAt: Long? = null,
    val change: String? = null,
) {
    val wait: Wait? get() = waitName?.let { name -> Wait.entries.find { it.name == name } ?: Wait.UNKNOWN }
    val access: TaskAccess?
        get() = accessName?.let { name -> TaskAccess.entries.find { it.name == name } ?: TaskAccess.UNKNOWN }
    val accessReason: AccessReason?
        get() = accessReasonName?.let { name -> AccessReason.entries.find { it.name == name } ?: AccessReason.UNCONFIRMED }

    init {
        require(slots >= 0 && updatedAt >= 0)
        if (group == null) {
            require(priority == null && owner == null && next == null && reviewReason == null)
            require(changeAt == null && change == null)
        } else {
            require(priority != null && owner != null && next != null)
            require((group == QueueGroup.NEEDS) == (wait != null))
            require(reviewReason == null || group == QueueGroup.NEEDS)
            require((changeAt == null) == (change == null))
            if (change != null) {
                require(requireNotNull(changeAt) >= 0 && change.isNotBlank())
                require(change.encodeToByteArray().size <= 128 && change.none { it.isISOControl() })
            }
        }
    }
}

@Serializable
internal data class Page(
    val features: List<String>,
    val projects: List<Project>,
    val total: Int,
    val needsCount: Int,
    val offset: Int,
    val tasks: List<Task>,
    val queueViewVersion: Int? = null,
    val scopedTotal: Int? = null,
) {
    init {
        require(total >= tasks.size && offset >= 0)
        require(projects.size <= 64 && tasks.size <= 50)
        require(tasks.all { task -> projects.any { it.project == task.project } })
        require(projects.distinctBy { it.project }.size == projects.size)
        require(tasks.distinctBy { it.project to it.task }.size == tasks.size)
        if (queueViewVersion == null) {
            require(scopedTotal == null && needsCount in 0..total && tasks.all { it.group == null })
        } else {
            require(queueViewVersion == 1 && scopedTotal != null && total <= scopedTotal)
            require(needsCount in 0..scopedTotal && (scopedTotal == 0 || projects.isNotEmpty()))
            require(tasks.all { it.group != null })
        }
    }

    fun validate(input: QueueInput) {
        require(offset == input.offset && tasks.size == minOf(input.limit, (total - offset).coerceAtLeast(0)))
        require(input.queueViewVersion == null || queueViewVersion == input.queueViewVersion)
        val waits = tasks.count { it.wait != null }
        require(waits <= needsCount && tasks.size - waits <= (scopedTotal ?: total) - needsCount)
        if (scopedTotal == null) {
            require(!input.needsOnly || total == needsCount)
            return
        }
        val group = if (input.needsOnly) QueueGroup.NEEDS else input.group
        require(tasks.all { (group == null || it.group == group) && (input.priority == null || it.priority == input.priority) })
        when (group) {
            null -> require(input.priority != null || total == scopedTotal)
            QueueGroup.NEEDS -> require(total <= needsCount && (input.priority != null || total == needsCount))
            QueueGroup.RUNNING, QueueGroup.WAITING, QueueGroup.DONE -> require(total <= scopedTotal - needsCount)
        }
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
    val denyOnly: Boolean = false,
) {
    val decisions: List<Decision> get() = if (denyOnly) listOf(Decision.DENY) else Decision.entries

    init {
        require(command.isNotBlank() && command.encodeToByteArray().size <= 8192)
        require(workspace.isNotBlank() && workspace.encodeToByteArray().size <= 1024)
    }
}

internal enum class FrozenDecisionStatus { FROZEN, OMITTED }

internal data class FrozenDecisions(val status: FrozenDecisionStatus, val count: Int, val frozenAt: Long) {
    companion object {
        // Optional history must never make the rest of the task unreadable.
        fun read(element: JsonElement?): FrozenDecisions? {
            val fields = element as? JsonObject ?: return null
            fun integer(name: String) =
                (fields[name] as? JsonPrimitive)?.takeUnless { it.isString }?.content?.toLongOrNull()

            val name = (fields["status"] as? JsonPrimitive)?.takeIf { it.isString }?.content
            val status = FrozenDecisionStatus.entries.find { it.name == name } ?: return null
            val counts = when (status) {
                FrozenDecisionStatus.FROZEN -> 1L..16L
                FrozenDecisionStatus.OMITTED -> 0L..0L
            }
            val count = integer("count")?.takeIf { it in counts } ?: return null
            val frozenAt = integer("frozenAt")?.takeIf { it >= 0 } ?: return null
            return FrozenDecisions(status, count.toInt(), frozenAt)
        }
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
    val watchRequired: Boolean = false,
    val recoveryRequired: Boolean = false,
    @SerialName("frozenDecisions") private val frozenDecisionsJson: JsonElement? = null,
) {
    val frozenDecisions: FrozenDecisions?
        get() = if (summary.attempt == null) null else FrozenDecisions.read(frozenDecisionsJson)

    init {
        require(team.size <= 64 && guidance.size <= 50 && permissions.size <= 32)
        require(question == null || manager != null)
        require(manager?.binding == null || question != null)
        require((question == null) == (questionText == null))
        questionText?.let(::checkText)
        require(manager == null || manager.attempt == summary.attempt)
        require(permissions.all { it.target.attempt == summary.attempt })
        if (summary.group != null && summary.group != QueueGroup.NEEDS) {
            require(permissions.isEmpty() && question == null && !watchRequired && !recoveryRequired)
        }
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
    val decisionRecorded: Boolean? = null,
) {
    val reason: Reason? get() = reasonName?.let { name -> Reason.entries.find { it.name == name } ?: Reason.UNKNOWN }
}
