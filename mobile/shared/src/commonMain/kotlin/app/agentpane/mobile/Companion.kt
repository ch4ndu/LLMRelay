package app.agentpane.mobile

import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.JsonObject

@Serializable
internal enum class CompanionFeature(val label: String) {
    @SerialName("history") HISTORY("Decision history"),
    @SerialName("review") REVIEW("Reports and saved changes"),
    @SerialName("output") OUTPUT("Agent output"),
    @SerialName("feedback") FEEDBACK("Line comments"),
    @SerialName("chat") CHAT("Claude conversation"),
    @SerialName("draft") DRAFT("Task drafts"),
    @SerialName("start") START("Start tasks"),
    @SerialName("schedule") SCHEDULE("Draft schedules"),
    @SerialName("control") CONTROL("Work controls"),
    @SerialName("publish") PUBLISH("Push commits and open or update pull requests"),
    @SerialName("merge") MERGE("Merge pull requests");

    companion object {
        fun supported(names: List<String>) = entries.filter { it.name.lowercase() in names }.toSet()
    }
}

@Serializable
internal sealed interface CompanionTarget {
    @Serializable @SerialName("project")
    data object Project : CompanionTarget

    @Serializable @SerialName("task")
    data class Task(val task: TaskId) : CompanionTarget
}

internal enum class Destination(val title: String, vararg permissions: CompanionFeature) {
    INBOX("Inbox", CompanionFeature.HISTORY),
    EVIDENCE("Inspect work", CompanionFeature.REVIEW, CompanionFeature.OUTPUT, CompanionFeature.FEEDBACK),
    CONVERSATION("Conversation", CompanionFeature.CHAT),
    DELEGATION("Manage work", CompanionFeature.DRAFT, CompanionFeature.START, CompanionFeature.SCHEDULE, CompanionFeature.CONTROL),
    DELIVERY("Delivery", CompanionFeature.PUBLISH, CompanionFeature.MERGE);

    val features = permissions.toSet()

    fun permissionsFor(target: CompanionTarget, granted: Set<CompanionFeature>, online: Boolean): Set<CompanionFeature> {
        val task = target is CompanionTarget.Task
        val available = features intersect granted
        if (!online) return available intersect setOf(CompanionFeature.DRAFT)
        return when (this) {
            INBOX, CONVERSATION -> if (task) emptySet() else available
            EVIDENCE -> when {
                !task -> emptySet()
                CompanionFeature.REVIEW in available -> available
                else -> available intersect setOf(CompanionFeature.OUTPUT)
            }
            DELEGATION -> available - if (task) CompanionFeature.SCHEDULE else CompanionFeature.START
            DELIVERY -> if (task && CompanionFeature.REVIEW in granted && available.isNotEmpty()) {
                available + CompanionFeature.REVIEW
            } else emptySet()
        }
    }
}

internal data class CompanionRoute(
    val destination: Destination,
    val project: ProjectId,
    val target: CompanionTarget = CompanionTarget.Project,
)

internal data class CompanionBinding(
    val host: Identity,
    val grant: GrantId,
    val endpoint: Endpoint,
    val route: CompanionRoute,
    val epoch: Long,
    val features: Set<CompanionFeature>,
)

@Serializable
internal data class CompanionKey(
    val operation: String,
    val project: ProjectId,
    val target: CompanionTarget,
    val feature: CompanionFeature,
) {
    init {
        require(Regex("[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}").matches(operation))
        require(feature in setOf(CompanionFeature.FEEDBACK, CompanionFeature.CHAT, CompanionFeature.DRAFT, CompanionFeature.START,
            CompanionFeature.SCHEDULE, CompanionFeature.CONTROL, CompanionFeature.PUBLISH, CompanionFeature.MERGE))
    }
}

@Serializable
internal class CompanionBody(val feature: CompanionFeature, val payload: JsonObject) {
    init { require(Destination.entries.any { feature in it.features }) }
}

@Serializable
internal enum class Mode {
    @SerialName("read") READ,
    @SerialName("write") WRITE,
    @SerialName("status") STATUS,
}

@Serializable
internal class CompanionInput(
    val mode: Mode,
    val project: ProjectId? = null,
    val target: CompanionTarget? = null,
    val body: CompanionBody? = null,
    val key: CompanionKey? = null,
    val projectVersion: Long? = null,
    val version: Long? = null,
) {
    init {
        when (mode) {
            Mode.READ -> require(project != null && target != null && body != null &&
                key == null && projectVersion == null && version == null)
            Mode.WRITE -> require(project == null && target == null && key != null && key.feature == body?.feature &&
                projectVersion != null && projectVersion >= 0 && version != null && version >= 0)
            Mode.STATUS -> require(project == null && target == null && key != null &&
                body == null && projectVersion == null && version == null)
        }
    }

    fun permission() = key?.feature ?: checkNotNull(body).feature
}

@Serializable
internal class Projection<T>(
    val project: ProjectId,
    val target: CompanionTarget,
    val feature: CompanionFeature,
    val projectVersion: Long,
    val version: Long,
    val value: T,
    @kotlinx.serialization.Transient val binding: CompanionBinding? = null,
) {
    init {
        require(projectVersion >= 0 && version >= 0)
        require(target != CompanionTarget.Project || projectVersion == version)
    }

    @kotlinx.serialization.Transient
    internal var submitted = false
}

@Serializable
internal enum class Outcome { PENDING, APPLIED, REFUSED, UNCERTAIN }

@Serializable
internal data class CompanionReceipt(
    val key: CompanionKey,
    val state: Outcome,
    val entity: String? = null,
    val chatAcknowledged: Boolean? = null,
) {
    init {
        require(chatAcknowledged == null ||
            (chatAcknowledged && key.feature == CompanionFeature.CHAT && state == Outcome.UNCERTAIN))
        if (entity != null) {
            require(state == Outcome.APPLIED)
            checkId(entity)
        }
    }
}

@Serializable
internal data class SavedOperation(
    val host: Identity,
    val grant: GrantId,
    val key: CompanionKey,
    val state: Outcome = Outcome.UNCERTAIN,
    val entity: String? = null,
    val chatAcknowledged: Boolean = false,
) {
    init { require(!chatAcknowledged || (key.feature == CompanionFeature.CHAT && state == Outcome.UNCERTAIN)) }
    val unresolved get() = state == Outcome.PENDING || (state == Outcome.UNCERTAIN && !chatAcknowledged)

    fun allowsRecovery(next: CompanionKey, acknowledged: String?) =
        unresolved && state == Outcome.UNCERTAIN && key.feature == CompanionFeature.CHAT &&
            key.target == CompanionTarget.Project && key.operation == acknowledged && next.operation != acknowledged &&
            key.copy(operation = next.operation) == next

    fun belongsTo(pair: Pairing?) = pair != null && host == pair.host && grant == pair.grant.grant
}

@Serializable
internal enum class RecordKind(val feature: CompanionFeature) {
    BASELINE(CompanionFeature.HISTORY), IDEA(CompanionFeature.DRAFT), ALERTS(CompanionFeature.HISTORY)
}

@Serializable
internal class PrivateRecord(
    val kind: RecordKind,
    val instance: String,
    val project: ProjectId,
    val grant: GrantId,
    val value: String,
) {
    init {
        checkId(instance)
        require(value.encodeToByteArray().size <= 16 * 1024)
    }
}

internal data class AlertSubscription(
    val host: Identity,
    val grant: GrantId,
    val project: ProjectId,
    val settings: String,
    val endpoint: Endpoint,
    val stamp: String,
) {
    override fun toString() = "AlertSubscription([private])"
}

internal interface NotificationBridge {
    suspend fun enable(): Boolean
    suspend fun clear()
}

@Composable
internal fun CompanionReminders(state: MobileState) {
    for (item in state.requests.sortedByDescending { it.unresolved }) {
        val same = item.belongsTo(state.stored.pairing)
        Panel(if (same) "Phone request · ${item.key.feature.label}" else "Earlier pairing") {
            Caption(item.label())
            Caption("Request ${item.key.operation}")
            if (same) Caption("Project ${item.key.project.value}")
            if (!same) Caption("Check the original request on the Mac. Removing this reminder does not change it.")
            if (same && item.unresolved) {
                OutlinedButton(enabled = !state.busy, onClick = { state.check(item) }) {
                    Text("Check request status")
                }
                if (item.state == Outcome.UNCERTAIN) {
                    var confirm by remember(item, state.epoch) { mutableStateOf(false) }
                    if (confirm) {
                        Caption("Check the outcome on the Mac first. Removing this reminder stops checks on this phone.")
                        TextButton(enabled = !state.busy, onClick = { state.reconciledOnMac(item) }) {
                            Text("I checked on the Mac. Remove reminder")
                        }
                        TextButton(onClick = { confirm = false }) { Text("Keep reminder") }
                    } else {
                        TextButton(onClick = { confirm = true }) { Text("Resolve on Mac") }
                    }
                }
            } else {
                TextButton(enabled = !state.busy, onClick = { state.acknowledge(item) }) {
                    Text(if (same) "Dismiss" else "Remove reminder")
                }
            }
        }
    }
}
