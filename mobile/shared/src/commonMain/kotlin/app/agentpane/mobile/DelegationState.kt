package app.agentpane.mobile

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlin.time.Instant
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

@Serializable
internal enum class DraftCadence {
    @SerialName("daily") DAILY,
    @SerialName("weekly") WEEKLY,
}

@Serializable
internal class RecipePin(val recipe: String, val revision: String, val version: Long) {
    init {
        checkId(recipe)
        checkId(revision)
        require(version > 0)
    }
}

@Serializable
internal sealed interface WorkRequest {
    @Serializable @SerialName("inspect") data object Inspect : WorkRequest
    @Serializable @SerialName("configurations") class Configurations(val offset: Int) : WorkRequest
    @Serializable @SerialName("recipes") class Recipes(val offset: Int) : WorkRequest
    @Serializable @SerialName("schedules") class Schedules(val offset: Int) : WorkRequest
    @Serializable @SerialName("create") class Create(val template: RecipePin) : WorkRequest
    @Serializable @SerialName("update") class Update(val title: String, val description: String) : WorkRequest
    @Serializable @SerialName("start") class Start(val scope: String) : WorkRequest

    @Serializable @SerialName("schedule")
    class Schedule(val template: RecipePin, val name: String, val cadence: DraftCadence, val anchor: Long) : WorkRequest

    @Serializable @SerialName("setSchedule")
    class SetSchedule(val schedule: String, val version: Long, val paused: Boolean) : WorkRequest

    @Serializable @SerialName("setQueue") class SetQueue(val paused: Boolean, val impact: String) : WorkRequest
    @Serializable @SerialName("pause") class Pause(val attempt: AttemptId) : WorkRequest
    @Serializable @SerialName("resume") class Resume(val attempt: AttemptId) : WorkRequest

    @Serializable @SerialName("resolve")
    class Resolve(val attempt: AttemptId, val recovery: String, val session: SessionId) : WorkRequest
}

@Serializable
internal class WorkCapacity(
    val project: String,
    val paused: Boolean,
    val active: Int,
    val limit: Int,
    val automaticHeld: Boolean,
    val checksHeld: Boolean,
)

@Serializable
internal class WorkAgent(val role: String, val provider: String, val model: String, val effort: String) {
    fun label() = "${role.replace('_', ' ')} · $provider · $model · $effort"
}

@Serializable
internal enum class WorkFamily(val label: String) {
    @SerialName("trip") TRIP("TRIP"),
    @SerialName("single_agent") SINGLE("Single agent"),
}

@Serializable
internal class SavedRecipe(
    val template: RecipePin,
    val name: String,
    val number: Long,
    val title: String,
    val family: WorkFamily,
    val configuration: Long,
    val team: List<WorkAgent>,
    val checks: Int,
    val workflow: String,
    val profile: String?,
    val profileRevision: Long?,
) {
    fun label() = "$name · revision $number · ${family.label} $workflow · configuration $configuration"
}

@Serializable
internal class DraftSchedule(
    val schedule: String,
    val version: Long,
    val name: String,
    val cadence: DraftCadence,
    val anchor: Long,
    val next: Long?,
    val paused: Boolean,
    val recipe: String,
    val number: Long,
) {
    init {
        checkId(schedule)
        require(version > 0 && anchor >= 0 && paused == (next == null))
    }

    fun timing() = "${cadence.name.lowercase()} from ${Instant.fromEpochMilliseconds(anchor)}"
}

@Serializable
internal class SavedWorkProfile(
    val family: WorkFamily,
    val name: String,
    val profile: String,
    val revision: Long,
    val configuration: Long?,
    val team: List<WorkAgent>,
) {
    init { checkId(profile) }
}

@Serializable
internal class WorkProfiles(val capacity: WorkCapacity, val configurations: List<SavedWorkProfile>, val more: Boolean)

@Serializable internal class RecipePage(val capacity: WorkCapacity, val recipes: List<SavedRecipe>, val more: Boolean)
@Serializable internal class SchedulePage(val capacity: WorkCapacity, val schedules: List<DraftSchedule>, val more: Boolean)

@Serializable
internal class WorkPreview(
    val capacity: WorkCapacity,
    val title: String,
    val description: String?,
    val editable: Boolean,
    val lifecycle: String,
    val family: WorkFamily,
    val team: List<WorkAgent>,
    val configuration: Long?,
    val parallel: Boolean,
    val pending: Boolean,
    val criteria: Int,
    val finish: List<String>?,
    val recipe: String?,
    val number: Long?,
    val checks: Int,
    val isolated: Boolean,
    val scope: String?,
    val startingBranch: String? = null,
    val startingCommit: String? = null,
    val taskBranch: String? = null,
) {
    init {
        require(!editable || (description != null && lifecycle == "backlog"))
        if (scope == null) {
            require(startingBranch == null && startingCommit == null && taskBranch == null)
        } else {
            require(scope.matches(Regex("[0-9a-f]{64}")) && isolated && !pending && !editable && description != null &&
                configuration != null && team.size == (if (family == WorkFamily.TRIP) 6 else 1) &&
                finish?.size == criteria && lifecycle in setOf("ready", "backlog"))
            require(!startingBranch.isNullOrBlank() && startingBranch.length <= 255 &&
                startingBranch.all { it.isLetterOrDigit() || it in "-._/" })
            require(startingCommit != null && startingCommit.matches(Regex("[0-9a-f]{40}([0-9a-f]{24})?")))
            require(taskBranch != null && taskBranch.matches(Regex("agentpane/task-[0-9a-f]{20}")))
        }
    }
}

@Serializable
internal class QueueMember(val task: TaskId, val title: String, val version: Long, val isolated: Boolean)

@Serializable
internal class QueueImpact(val capacity: WorkCapacity, val tasks: List<QueueMember>, val impact: String?, val more: Boolean) {
    init { require(!more || impact == null) }
}

@Serializable
internal class InterruptedRole(val recovery: String, val session: SessionId, val role: String, val generation: Long) {
    init { checkId(recovery) }
}

@Serializable
internal class TaskControls(
    val capacity: WorkCapacity,
    val title: String,
    val lifecycle: String,
    val attention: String,
    val attempt: AttemptId?,
    val status: String?,
    val phase: String?,
    val startPending: Boolean,
    val controlPending: Boolean,
    val needsRecovery: Boolean,
    val recoveries: List<InterruptedRole>,
    val tokens: Long?,
    val isolated: Boolean,
    val canPause: Boolean,
    val canResume: Boolean,
) {
    init {
        require(!canPause || !canResume)
        require(!(canPause || canResume) || (attempt != null && !needsRecovery && !controlPending))
        require(!canResume || (attention == "paused" && status == "held"))
        require(recoveries.isEmpty() || (attempt != null && needsRecovery))
    }
}

internal fun scheduleAnchor(text: String): Long? {
    val instant = try {
        Instant.parse(text)
    } catch (_: IllegalArgumentException) {
        return null
    }
    return instant.toEpochMilliseconds().takeIf {
        it in 0L..253402300799000L && instant.nanosecondsOfSecond == 0 && instant.toString() == text
    }
}

internal enum class WorkPage(val permission: CompanionFeature, val label: String, val task: Boolean) {
    TEMPLATES(CompanionFeature.DRAFT, "Create from recipe", false),
    CONFIGURATIONS(CompanionFeature.DRAFT, "Saved configurations", false),
    NEW_SCHEDULE(CompanionFeature.SCHEDULE, "New schedule", false),
    SCHEDULES(CompanionFeature.SCHEDULE, "Draft schedules", false),
    QUEUE(CompanionFeature.CONTROL, "Project queue", false),
    EDIT(CompanionFeature.DRAFT, "Edit draft", true),
    START(CompanionFeature.START, "Review start", true),
    CONTROLS(CompanionFeature.CONTROL, "Supervise task", true),
}

internal class WorkConfirmation(val review: Projection<*>, val request: WorkRequest, val label: String, val effect: String)

internal class ScheduleForm {
    var name by mutableStateOf("")
    var time by mutableStateOf("")
    var cadence by mutableStateOf(DraftCadence.DAILY)
}

internal class DraftForm(preview: WorkPreview) {
    var title by mutableStateOf(preview.title)
    var description by mutableStateOf(preview.description.orEmpty())
}

internal class DelegationState(val state: CompanionState) {
    var page by mutableStateOf<WorkPage?>(null)
        private set
    var offset by mutableStateOf(0)
        private set
    var review by mutableStateOf<Projection<*>?>(null)
        private set
    var confirmation by mutableStateOf<WorkConfirmation?>(null)
        private set
    var idea: String
        get() = state.idea
        set(value) { state.idea = value }
    val savedIdea get() = state.record(RecordKind.IDEA).orEmpty()
    private var previousOperations: Set<String>? = null
    private val schedules = mutableMapOf<SavedRecipe, ScheduleForm>()
    var draft: DraftForm? = null
        private set

    fun schedule(recipe: SavedRecipe) = schedules[recipe]

    fun saveIdea() {
        val text = idea
        state.store(RecordKind.IDEA, text.ifEmpty { null })
    }

    fun load(next: WorkPage, start: Int = 0) {
        if (!state.online || state.busy || !state.allows(next.permission) ||
            next.task != (state.route.target is CompanionTarget.Task)) return
        page = next
        offset = start
        review = null
        confirmation = null
        fun accept(result: Projection<*>) {
            if (!state.current || page != next || offset != start) return
            schedules.clear()
            draft = null
            when (val value = result.value) {
                is RecipePage -> if (next == WorkPage.NEW_SCHEDULE) {
                    for (recipe in value.recipes) schedules[recipe] = ScheduleForm()
                }
                is WorkPreview -> if (value.editable) draft = DraftForm(value)
            }
            review = result
        }
        when (next) {
            WorkPage.CONFIGURATIONS ->
                state.read<WorkRequest, WorkProfiles>(next.permission, WorkRequest.Configurations(start), ::accept)
            WorkPage.TEMPLATES, WorkPage.NEW_SCHEDULE ->
                state.read<WorkRequest, RecipePage>(next.permission, WorkRequest.Recipes(start), ::accept)
            WorkPage.SCHEDULES ->
                state.read<WorkRequest, SchedulePage>(next.permission, WorkRequest.Schedules(start), ::accept)
            WorkPage.EDIT, WorkPage.START ->
                state.read<WorkRequest, WorkPreview>(next.permission, WorkRequest.Inspect, ::accept)
            WorkPage.QUEUE ->
                state.read<WorkRequest, QueueImpact>(next.permission, WorkRequest.Inspect, ::accept)
            WorkPage.CONTROLS ->
                state.read<WorkRequest, TaskControls>(next.permission, WorkRequest.Inspect, ::accept)
        }
    }

    fun propose(subject: Any, request: WorkRequest, label: String, effect: String) {
        val current = review ?: return
        val matches = when (val value = current.value) {
            is RecipePage -> value.recipes.any { it === subject }
            is SchedulePage -> value.schedules.any { it === subject }
            else -> value === subject
        }
        if (matches && state.canWrite) confirmation = WorkConfirmation(current, request, label, effect)
    }

    fun dismiss() { confirmation = null }

    fun confirm(choice: WorkConfirmation) {
        if (choice !== confirmation || choice.review !== review || !state.canWrite) return
        confirmation = null
        val previous = state.operations.map { it.key.operation }.toSet()
        if (state.submit<WorkRequest>(choice.review, choice.request)) {
            previousOperations = previous
            review = null
        }
    }

    fun refreshApplied() {
        val prior = previousOperations ?: return
        val current = page ?: return
        val latest = state.operations.firstOrNull {
            it.key.operation !in prior && it.key.feature == current.permission
        } ?: return
        if (latest.unresolved) return
        previousOperations = null
        if (latest.state == Outcome.APPLIED) load(current, offset)
    }

    fun open(target: CompanionTarget) {
        state.open(CompanionRoute(Destination.DELEGATION, state.route.project, target))
    }
}
