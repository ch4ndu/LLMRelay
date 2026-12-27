package app.agentpane.mobile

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

internal data class ScheduleForm(
    val name: String = "",
    val time: String = "",
    val cadence: DraftCadence = DraftCadence.DAILY,
) {
    val anchor = scheduleAnchor(time)
}

internal data class DraftForm(val title: String, val description: String) {
    fun changed(data: WorkPreview) = title.isNotBlank() &&
        (title.trim() != data.title || description != data.description)
}

internal sealed interface WorkIntent {
    sealed interface Command : WorkIntent
    class Load(val page: WorkPage) : Command
    data object Previous : Command
    data object Next : Command
    data object Project : Command
    class Manage(val member: QueueMember) : Command
    class OpenDraft(val item: SavedOperation) : Command
    class Dismiss(val item: SavedOperation) : WorkIntent
    class Idea(val text: String) : WorkIntent
    data object SaveIdea : WorkIntent
    class Title(val text: String) : WorkIntent
    class Description(val text: String) : WorkIntent
    data object ReplaceDescription : WorkIntent
    class Name(val recipe: SavedRecipe, val text: String) : WorkIntent
    class Time(val recipe: SavedRecipe, val text: String) : WorkIntent
    class Repeat(val recipe: SavedRecipe, val cadence: DraftCadence) : WorkIntent
    data object Cancel : WorkIntent
    data object Confirm : WorkIntent
}

internal sealed interface WorkDecision : WorkIntent.Command {
    class Create(val recipe: SavedRecipe) : WorkDecision
    class Schedule(val recipe: SavedRecipe) : WorkDecision
    class SetSchedule(val schedule: DraftSchedule) : WorkDecision
    data object Update : WorkDecision
    data object Start : WorkDecision
    data object SetQueue : WorkDecision
    data object Pause : WorkDecision
    data object Resume : WorkDecision
    class Resolve(val role: InterruptedRole) : WorkDecision
}

internal class WorkConfirmation(val request: WorkRequest, val label: String, val effect: String)

internal fun WorkPreview.source() = "Starting branch  $startingBranch\nCommit  $startingCommit\nTask branch  $taskBranch"

internal const val startEffect = "Queue this task once, even in Manual. The Mac checks the starting commit when you confirm. " +
    "If the branch advances while queued, the Mac may use a newer commit when it reserves the separate workspace. " +
    "The Mac leaves out local edits and records review commits on the task branch. " +
    "It checks setup, agents, dependencies and capacity. Work may wait. " +
    "Provider charges may apply. Existing approvals still apply. This grants no new tool access."

internal fun QueueImpact.action() = if (capacity.paused) "Resume automatic queue" else "Pause automatic queue"

internal fun QueueImpact.effect() = if (capacity.paused) {
    "Eligible queued tasks can start automatically and incur charges, including previously authorized original-folder work. Future queued tasks follow this setting."
} else {
    "Hold automatic starts for this project. Active work, explicit starts, Run next and task-specific grants can continue."
}

internal fun TaskControls.folder() = if (isolated) "Separate workspace" else "Original project folder"

internal fun InterruptedRole.subject() = "${role.replace('_', ' ')} · generation $generation"

internal fun DraftSchedule.action() = if (paused) "Resume schedule" else "Pause schedule"

internal fun WorkView.propose(decision: WorkDecision): WorkConfirmation? {
    val data = details
    when (decision) {
        is WorkDecision.Create -> {
            val recipe = decision.recipe
            if (page != WorkPage.TEMPLATES || data !is RecipePage || recipe !in data.recipes) return null
            return WorkConfirmation(WorkRequest.Create(recipe.template), "Create draft",
                "${recipe.label()}\n${recipe.title}\nSave a backlog draft on the Mac. Your phone idea stays here. No agent starts.")
        }
        is WorkDecision.Schedule -> {
            val recipe = decision.recipe
            val form = schedules[recipe] ?: return null
            val anchor = form.anchor ?: return null
            if (form.name.isBlank()) return null
            val name = form.name.trim()
            return WorkConfirmation(WorkRequest.Schedule(recipe.template, name, form.cadence, anchor), "Create paused schedule",
                "$name · ${form.cadence.name.lowercase()} from ${form.time}\n${recipe.label()}\nResume separately under Draft schedules. Each occurrence creates a draft that needs a separate start.")
        }
        is WorkDecision.SetSchedule -> {
            val row = decision.schedule
            if (data !is SchedulePage || row !in data.schedules) return null
            val effect = if (row.paused) "Create drafts from the next future occurrence. Each needs a separate start."
                else "Stop future drafts. Existing tasks stay unchanged."
            return WorkConfirmation(WorkRequest.SetSchedule(row.schedule, row.version, !row.paused), row.action(),
                "${row.name} · ${row.timing()}\n${row.recipe} · revision ${row.number}\n$effect")
        }
        WorkDecision.Update -> {
            val form = draft ?: return null
            if (data !is WorkPreview || !form.changed(data)) return null
            val title = form.title.trim()
            return WorkConfirmation(WorkRequest.Update(title, form.description), "Save draft on Mac",
                "Replace the title and description of ${data.title}. The team and queue order stay unchanged. No agent starts.\n\n$title\n${form.description}")
        }
        WorkDecision.Start -> {
            if (page != WorkPage.START || data !is WorkPreview || data.scope == null) return null
            return WorkConfirmation(WorkRequest.Start(data.scope), "Queue task",
                "${data.title} · ${data.family.label} · configuration ${data.configuration}\n${data.team.joinToString("\n") { it.label() }}\n${data.source()}\n$startEffect")
        }
        WorkDecision.SetQueue -> {
            if (data !is QueueImpact || data.impact == null) return null
            val affected = data.tasks.joinToString("\n") { "${it.title} · ${it.task.value}" }
            return WorkConfirmation(WorkRequest.SetQueue(!data.capacity.paused, data.impact), data.action(),
                "${data.capacity.project} · ${data.tasks.size} affected now\n${data.effect()}\n$affected")
        }
        WorkDecision.Pause, WorkDecision.Resume, is WorkDecision.Resolve -> {
            if (data !is TaskControls || data.attempt == null) return null
            val attempt = data.attempt
            return when {
                decision == WorkDecision.Pause && data.canPause ->
                    WorkConfirmation(WorkRequest.Pause(attempt), "Pause after role",
                        "${data.title} · ${attempt.value}\nRequest a pause at the next role boundary. Current work can continue until then.")
                decision == WorkDecision.Resume && data.canResume ->
                    WorkConfirmation(WorkRequest.Resume(attempt), "Resume task",
                        "${data.title} · ${attempt.value}\n${data.folder()}\nRelease this pause under current approvals. Work can resume and incur charges.")
                decision is WorkDecision.Resolve && decision.role in data.recoveries -> {
                    val item = decision.role
                    WorkConfirmation(WorkRequest.Resolve(attempt, item.recovery, item.session), "Verify and resolve session",
                        "${data.title} · ${item.subject()}\n${data.folder()}\nAttempt ${attempt.value}\nSession ${item.session.value}\nRecovery ${item.recovery}\nIf verified, mark this session exited and retire its access. Pending review delivery may be abandoned. Work may continue when the last hold clears and incur charges.")
                }
                else -> null
            }
        }
    }
}
