package app.agentpane.mobile

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import kotlin.time.Instant

@Composable
internal fun DelegationScreen(state: CompanionState) {
    val work = remember(state.binding) { DelegationState(state) }
    val task = state.route.target as? CompanionTarget.Task
    val choices = WorkPage.entries.filter { it.task == (task != null) && state.allows(it.permission) }
    val records = state.operations.filter { it.key.feature in Destination.DELEGATION.features }
    val page = work.page
    val review = work.review
    val online = state.online
    val busy = state.busy
    LaunchedEffect(work, online, busy, records) {
        if (online && !busy && page == null && choices.size == 1) work.load(choices.first())
        else if (online && !busy && review == null) work.refreshApplied()
    }

    LazyColumn(
        Modifier.fillMaxSize().padding(horizontal = 12.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        item {
            Column {
                Section(if (task == null) "Project work" else "Selected task")
                Caption("Project ${state.route.project.value}")
                if (task != null) {
                    Caption("Task ${task.task.value}")
                    TextButton(enabled = !busy, onClick = { work.open(CompanionTarget.Project) }) {
                        Text("Project recipes, schedules and queue")
                    }
                } else {
                    Caption("For task actions, open a task in Queue and choose Manage work.")
                }
                if (!online) Text("Offline. Save an idea here and reconnect to review it with the Mac.")
                if (online && choices.isEmpty()) Text("No actions shared for this selection.")
                if (online) for (choice in choices) {
                    OutlinedButton(
                        enabled = !busy,
                        onClick = { work.load(choice, if (page == choice) work.offset else 0) },
                    ) { Text(if (page == choice) "Refresh · ${choice.label}" else choice.label) }
                }
                if (busy) Caption("Working…")
                if (online && !busy && !state.canWrite) Caption("Check outstanding requests under Mac before sending another change.")
            }
        }
        if (state.allows(CompanionFeature.DRAFT) && (task == null || !online || page == WorkPage.EDIT)) {
            item("idea") { LocalIdea(work) }
        }
        items(records, key = { it.key.operation }) { item ->
            Panel(item.key.feature.label) {
                Text(item.label())
                Caption("Request ${item.key.operation}")
                item.entity?.let { Caption("Record $it") }
                if (task == null && item.key.feature == CompanionFeature.DRAFT &&
                    item.state == Outcome.APPLIED && item.entity != null) {
                    Button(enabled = online && !busy, onClick = { work.open(CompanionTarget.Task(TaskId(item.entity))) }) {
                        Text("Open created draft")
                    }
                }
                if (!item.unresolved) {
                    TextButton(enabled = !busy, onClick = { state.acknowledge(item) }) { Text("Dismiss") }
                } else Caption("Use Check request status under Mac.")
            }
        }
        if (online && page != null && review == null && !busy) {
            item { Text("No current details. Refresh ${page.label} to review the latest state.") }
        }
        if (online && page != null && review != null) {
            when (val data = review.value) {
                is WorkProfiles -> {
                    item {
                        Capacity(data.capacity)
                        Caption("Current saved teams and writers. Recipes keep their own revisions. The Mac checks availability again at start.")
                        if (data.configurations.isEmpty()) Text("No saved teams or writers here.")
                    }
                    items(data.configurations, key = { "profile-${it.family}-${it.profile}-${it.configuration}" }) { profile ->
                        Panel(profile.name) {
                            Caption("${profile.family.label} · revision ${profile.revision}")
                            Text(profile.configuration?.let { "Configuration $it" } ?: "No active configuration")
                            for (member in profile.team) Caption(member.label())
                        }
                    }
                    paging(work, page, data.more)
                }
                is RecipePage -> {
                    item { Capacity(data.capacity) }
                    if (data.recipes.isEmpty()) item { Text("No supported recipes here. Save a current recipe on the Mac.") }
                    items(data.recipes, key = { "recipe-${it.template.revision}" }) { recipe ->
                        RecipeCard(work, recipe, page == WorkPage.NEW_SCHEDULE)
                    }
                    paging(work, page, data.more)
                }
                is SchedulePage -> {
                    item { Capacity(data.capacity) }
                    if (data.schedules.isEmpty()) item { Text("No draft schedules here.") }
                    items(data.schedules, key = { "schedule-${it.schedule}" }) { schedule -> ScheduleCard(work, schedule) }
                    paging(work, page, data.more)
                }
                is WorkPreview -> item { TaskPreview(work, data) }
                is QueueImpact -> queueImpact(work, data)
                is TaskControls -> item { TaskSupervision(work, data) }
                else -> item { Text("These details are unavailable. Refresh or check the Mac.") }
            }
        }
    }
    work.confirmation?.let { choice ->
        AlertDialog(
            onDismissRequest = work::dismiss,
            title = { Text(choice.label) },
            text = {
                Column(Modifier.verticalScroll(rememberScrollState())) {
                    Caption("Project ${state.route.project.value} · version ${choice.review.projectVersion}")
                    if (task != null) Caption("Task ${task.task.value} · version ${choice.review.version}")
                    Text(choice.effect)
                }
            },
            confirmButton = {
                Button(enabled = state.canWrite, onClick = { work.confirm(choice) }) { Text(choice.label) }
            },
            dismissButton = { TextButton(onClick = work::dismiss) { Text("Cancel") } },
        )
    }
}

private fun LazyListScope.paging(work: DelegationState, page: WorkPage, more: Boolean) {
    if (work.offset > 0) item {
        TextButton(enabled = !work.state.busy, onClick = { work.load(page, work.offset - 8) }) { Text("Previous page") }
    }
    if (more) item {
        TextButton(enabled = !work.state.busy, onClick = { work.load(page, work.offset + 8) }) { Text("Next page") }
    }
}

@Composable
private fun LocalIdea(work: DelegationState) {
    Panel("Unsent project idea") {
        Caption("Stored on this phone for this pairing. Save before leaving. Apply it later in Edit draft.")
        OutlinedTextField(
            value = work.idea,
            onValueChange = { if (it.encodeToByteArray().size <= 8192) work.idea = it },
            label = { Text("Idea") },
            modifier = Modifier.fillMaxWidth(),
        )
        if (work.idea != work.savedIdea) {
            Button(enabled = !work.state.busy, onClick = work::saveIdea) {
                Text(if (work.idea.isEmpty()) "Remove saved idea" else "Save on phone")
            }
        } else if (work.idea.isNotEmpty()) Caption("Saved on phone")
    }
}

@Composable
internal fun Capacity(value: WorkCapacity) {
    Panel(value.project) {
        Text("Automatic queue ${if (value.paused) "paused" else "enabled"}")
        Caption("${value.active} active or reserved here · project limit ${value.limit}. Other work can use the two shared places.")
        if (value.automaticHeld) Text("Run limits or a separate hold block automatic starts.")
        if (value.checksHeld) Text("New checks are on hold.")
        Caption("Estimated cost and remaining budget unknown.")
    }
}

@Composable
private fun RecipeCard(work: DelegationState, recipe: SavedRecipe, scheduling: Boolean) {
    Panel(recipe.label()) {
        Text(recipe.title)
        if (recipe.profile != null) Caption("${recipe.profile} · revision ${recipe.profileRevision}")
        for (agent in recipe.team) Caption(agent.label())
        Caption("${recipe.checks} required checks · separate workspace at start")
        if (scheduling) {
            ScheduleEditor(work, recipe)
        } else {
            Caption("Copies the saved template only. Open the created draft to add your idea.")
            Button(enabled = work.state.canWrite, onClick = {
                work.propose(recipe, WorkRequest.Create(recipe.template), "Create draft",
                    "${recipe.label()}\n${recipe.title}\nSave a backlog draft on the Mac. Your phone idea stays here. No agent starts.")
            }) { Text("Review draft creation") }
        }
    }
}

@Composable
private fun ScheduleEditor(work: DelegationState, recipe: SavedRecipe) {
    val form = work.schedule(recipe) ?: return
    val name = form.name
    val time = form.time
    val cadence = form.cadence
    OutlinedTextField(name, { if (it.length <= 100) form.name = it }, label = { Text("Schedule name") }, singleLine = true)
    OutlinedTextField(time, { if (it.length <= 32) form.time = it }, label = { Text("First date and time in UTC") }, singleLine = true)
    Caption("Use UTC, for example 2027-01-20T14:00:00Z. Missed dates before enabling are skipped.")
    val anchor = scheduleAnchor(time)
    Text("Repeat ${cadence.name.lowercase()}")
    OutlinedButton(onClick = {
        form.cadence = if (cadence == DraftCadence.DAILY) DraftCadence.WEEKLY else DraftCadence.DAILY
    }) { Text(if (cadence == DraftCadence.DAILY) "Switch to weekly" else "Switch to daily") }
    Button(enabled = work.state.canWrite && name.isNotBlank() && anchor != null, onClick = {
        if (anchor != null) work.propose(
            recipe, WorkRequest.Schedule(recipe.template, name.trim(), cadence, anchor), "Create paused schedule",
            "${name.trim()} · ${cadence.name.lowercase()} from $time\n${recipe.label()}\nResume separately under Draft schedules. Each occurrence creates a draft that needs a separate start.",
        )
    }) { Text("Review schedule") }
}

@Composable
private fun ScheduleCard(work: DelegationState, schedule: DraftSchedule) {
    Panel(schedule.name) {
        Text("${schedule.recipe} · revision ${schedule.number}")
        Caption(schedule.timing())
        Text(schedule.next?.let { "Next draft · ${Instant.fromEpochMilliseconds(it)}" } ?: "Paused · no next draft")
        val action = if (schedule.paused) "Resume schedule" else "Pause schedule"
        Button(enabled = work.state.canWrite, onClick = {
            val effect = if (schedule.paused) "Create drafts from the next future occurrence. Each needs a separate start."
                else "Stop future drafts. Existing tasks stay unchanged."
            work.propose(schedule, WorkRequest.SetSchedule(schedule.schedule, schedule.version, !schedule.paused), action,
                "${schedule.name} · ${schedule.timing()}\n${schedule.recipe} · revision ${schedule.number}\n$effect")
        }) { Text(action) }
    }
}

@Composable
private fun TaskPreview(work: DelegationState, data: WorkPreview) {
    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Capacity(data.capacity)
        Panel(data.title) {
            Caption("${data.lifecycle.replace('_', ' ')} · ${data.family.label} · configuration ${data.configuration ?: "unavailable"}")
            if (data.recipe != null) Caption("${data.recipe} · revision ${data.number}")
            Text(data.description ?: "Private or long task content. Review on the Mac.")
            Caption("${data.criteria} acceptance criteria · ${data.checks} configured checks")
            if (data.finish == null) Caption("Review private or long acceptance criteria on the Mac.")
            else for (criterion in data.finish) Text("• $criterion")
            for (member in data.team) Caption(member.label())
            Text(when {
                !data.isolated -> "Original folder · use the Mac"
                data.parallel -> "Separate workspace · parallel work allowed"
                else -> "Separate workspace · parallel work off"
            })
            if (data.pending) Text("Start pending. Check Queue or withdraw on the Mac.")
            if (work.page == WorkPage.EDIT) {
                if (data.editable) DraftEditor(work, data)
                else Text("Only an unstarted, visible backlog draft can be edited here.")
                if (work.state.allows(CompanionFeature.START)) {
                    OutlinedButton(enabled = !work.state.busy, onClick = { work.load(WorkPage.START) }) {
                        Text("Review saved task for start")
                    }
                }
            } else if (data.scope != null) {
                val source = "Starting branch  ${data.startingBranch}\nCommit  ${data.startingCommit}\nTask branch  ${data.taskBranch}"
                val effect = "Queue this task once, even in Manual. The Mac checks the starting commit when you confirm. " +
                    "If the branch advances while queued, the Mac may use a newer commit when it reserves the separate workspace. " +
                    "The Mac leaves out local edits and records review commits on the task branch. " +
                    "It checks setup, agents, dependencies and capacity. Work may wait. " +
                    "Provider charges may apply. Existing approvals still apply. This grants no new tool access."
                Text(source)
                Caption(effect)
                Button(enabled = work.state.canWrite, onClick = {
                    work.propose(data, WorkRequest.Start(data.scope), "Queue task",
                        "${data.title} · ${data.family.label} · configuration ${data.configuration}\n${data.team.joinToString("\n") { it.label() }}\n$source\n$effect")
                }) { Text("Queue task") }
            } else if (!data.pending) Text("Start unavailable. Review the folder, setup files, commands, hooks and holds on the Mac.")
        }
    }
}

@Composable
private fun DraftEditor(work: DelegationState, data: WorkPreview) {
    val form = work.draft ?: return
    val title = form.title
    val description = form.description
    OutlinedTextField(title, { if (it.length <= 200) form.title = it }, label = { Text("Draft title") }, singleLine = true)
    OutlinedTextField(description, { if (it.encodeToByteArray().size <= 8192) form.description = it },
        label = { Text("Draft description") }, modifier = Modifier.fillMaxWidth())
    if (work.savedIdea.isNotBlank()) {
        OutlinedButton(onClick = { form.description = work.savedIdea }) { Text("Replace description with saved idea") }
    }
    val changed = title.trim() != data.title || description != data.description
    Button(enabled = work.state.canWrite && changed && title.isNotBlank(), onClick = {
        work.propose(data, WorkRequest.Update(title.trim(), description), "Save draft on Mac",
            "Replace the title and description of ${data.title}. The team and queue order stay unchanged. No agent starts.\n\n${title.trim()}\n$description")
    }) { Text("Review changes") }
}
