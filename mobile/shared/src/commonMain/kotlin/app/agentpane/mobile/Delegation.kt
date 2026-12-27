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
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import kotlin.time.Instant

@Composable
internal fun DelegationContent(
    route: CompanionRoute,
    choices: List<WorkPage>,
    live: WorkAccess,
    view: WorkView,
    idea: String,
    savedIdea: String,
    send: (WorkIntent) -> Unit,
) {
    val task = route.target as? CompanionTarget.Task
    val page = view.page
    val online = live.online
    val busy = live.busy || view.sending || view.reading
    val canWrite = live.canWrite && !busy

    LazyColumn(
        Modifier.fillMaxSize().padding(horizontal = 12.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        item {
            Column {
                Section(if (task == null) "Project work" else "Selected task")
                Caption("Project ${route.project.value}")
                if (task != null) {
                    Caption("Task ${task.task.value}")
                    TextButton(enabled = !busy, onClick = { send(WorkIntent.Project) }) {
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
                        onClick = { send(WorkIntent.Load(choice)) },
                    ) { Text(if (page == choice) "Refresh · ${choice.label}" else choice.label) }
                }
                if (busy) Caption("Working…")
                if (online && !busy && !canWrite) Caption("Check outstanding requests under Mac before sending another change.")
            }
        }
        if (choices.any { it.permission == CompanionFeature.DRAFT } && (task == null || !online || page == WorkPage.EDIT)) {
            item("idea") { LocalIdea(idea, savedIdea, busy, send) }
        }
        items(live.records, key = { it.key.operation }) { item ->
            Panel(item.key.feature.label) {
                Text(item.label())
                Caption("Request ${item.key.operation}")
                item.entity?.let { Caption("Record $it") }
                if (task == null && item.key.feature == CompanionFeature.DRAFT &&
                    item.state == Outcome.APPLIED && item.entity != null) {
                    Button(enabled = online && !busy, onClick = { send(WorkIntent.OpenDraft(item)) }) {
                        Text("Open created draft")
                    }
                }
                if (!item.unresolved) {
                    TextButton(enabled = !busy, onClick = { send(WorkIntent.Dismiss(item)) }) { Text("Dismiss") }
                } else Caption("Use Check request status under Mac.")
            }
        }
        if (online && page != null && view.details == null && !busy) {
            item { Text("No current details. Refresh ${page.label} to review the latest state.") }
        }
        if (online && page != null && view.details != null && !view.sending) {
            when (val data = view.details) {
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
                    paging(view, busy, send)
                }
                is RecipePage -> {
                    item { Capacity(data.capacity) }
                    if (data.recipes.isEmpty()) item { Text("No supported recipes here. Save a current recipe on the Mac.") }
                    items(data.recipes, key = { "recipe-${it.template.recipe}-${it.template.revision}" }) { recipe ->
                        RecipeCard(recipe, view.schedules[recipe], canWrite, send)
                    }
                    paging(view, busy, send)
                }
                is SchedulePage -> {
                    item { Capacity(data.capacity) }
                    if (data.schedules.isEmpty()) item { Text("No draft schedules here.") }
                    items(data.schedules, key = { "schedule-${it.schedule}" }) { schedule -> ScheduleCard(schedule, canWrite, send) }
                    paging(view, busy, send)
                }
                is WorkPreview -> item { TaskPreview(data, page, view.draft, savedIdea, WorkPage.START in choices, busy, canWrite, send) }
                is QueueImpact -> queueImpact(data, busy, canWrite, send)
                is TaskControls -> item { TaskSupervision(data, canWrite, send) }
                else -> item { Text("These details are unavailable. Refresh or check the Mac.") }
            }
        }
    }
    view.confirmation?.let { choice ->
        AlertDialog(
            onDismissRequest = { send(WorkIntent.Cancel) },
            title = { Text(choice.label) },
            text = {
                Column(Modifier.verticalScroll(rememberScrollState())) {
                    Caption("Project ${route.project.value} · version ${view.projectVersion}")
                    if (task != null) Caption("Task ${task.task.value} · version ${view.version}")
                    Text(choice.effect)
                }
            },
            confirmButton = {
                Button(enabled = canWrite, onClick = { send(WorkIntent.Confirm) }) { Text(choice.label) }
            },
            dismissButton = { TextButton(onClick = { send(WorkIntent.Cancel) }) { Text("Cancel") } },
        )
    }
}

private fun LazyListScope.paging(view: WorkView, busy: Boolean, send: (WorkIntent) -> Unit) {
    if (view.offset > 0) item {
        TextButton(enabled = !busy, onClick = { send(WorkIntent.Previous) }) { Text("Previous page") }
    }
    if (view.nextOffset != null) item {
        TextButton(enabled = !busy, onClick = { send(WorkIntent.Next) }) { Text("Next page") }
    }
}

@Composable
private fun LocalIdea(idea: String, savedIdea: String, busy: Boolean, send: (WorkIntent) -> Unit) {
    Panel("Unsent project idea") {
        Caption("Stored on this phone for this pairing. Save before leaving. Apply it later in Edit draft.")
        OutlinedTextField(
            value = idea,
            onValueChange = { send(WorkIntent.Idea(it)) },
            label = { Text("Idea") },
            modifier = Modifier.fillMaxWidth(),
        )
        if (idea != savedIdea) {
            Button(enabled = !busy, onClick = { send(WorkIntent.SaveIdea) }) {
                Text(if (idea.isEmpty()) "Remove saved idea" else "Save on phone")
            }
        } else if (idea.isNotEmpty()) Caption("Saved on phone")
    }
}

@Composable
internal fun Capacity(value: WorkCapacity) {
    Panel(value.project) {
        Text("Automatic queue ${if (value.paused) "paused" else "enabled"}")
        Caption("${value.active} in use here · project limit ${value.limit}. All projects share the app limit.")
        if (value.automaticHeld) Text("Run limits or a separate hold block automatic starts.")
        if (value.checksHeld) Text("New checks are on hold.")
        Caption("Estimated cost and remaining budget unknown.")
    }
}

@Composable
private fun RecipeCard(recipe: SavedRecipe, form: ScheduleForm?, canWrite: Boolean, send: (WorkIntent) -> Unit) {
    Panel(recipe.label()) {
        Text(recipe.title)
        if (recipe.profile != null) Caption("${recipe.profile} · revision ${recipe.profileRevision}")
        for (agent in recipe.team) Caption(agent.label())
        Caption("${recipe.checks} required checks · separate workspace at start")
        if (form != null) {
            ScheduleEditor(recipe, form, canWrite, send)
        } else {
            Caption("Copies the saved template only. Open the created draft to add your idea.")
            Button(enabled = canWrite, onClick = { send(WorkDecision.Create(recipe)) }) { Text("Review draft creation") }
        }
    }
}

@Composable
private fun ScheduleEditor(recipe: SavedRecipe, form: ScheduleForm, canWrite: Boolean, send: (WorkIntent) -> Unit) {
    val name = form.name
    val time = form.time
    val cadence = form.cadence
    OutlinedTextField(name, { send(WorkIntent.Name(recipe, it)) }, label = { Text("Schedule name") }, singleLine = true)
    OutlinedTextField(time, { send(WorkIntent.Time(recipe, it)) }, label = { Text("First date and time in UTC") }, singleLine = true)
    Caption("Use UTC, for example 2027-01-20T14:00:00Z. Missed dates before enabling are skipped.")
    Text("Repeat ${cadence.name.lowercase()}")
    OutlinedButton(onClick = {
        send(WorkIntent.Repeat(recipe, if (cadence == DraftCadence.DAILY) DraftCadence.WEEKLY else DraftCadence.DAILY))
    }) { Text(if (cadence == DraftCadence.DAILY) "Switch to weekly" else "Switch to daily") }
    Button(enabled = canWrite && name.isNotBlank() && form.anchor != null, onClick = {
        send(WorkDecision.Schedule(recipe))
    }) { Text("Review schedule") }
}

@Composable
private fun ScheduleCard(schedule: DraftSchedule, canWrite: Boolean, send: (WorkIntent) -> Unit) {
    Panel(schedule.name) {
        Text("${schedule.recipe} · revision ${schedule.number}")
        Caption(schedule.timing())
        Text(schedule.next?.let { "Next draft · ${Instant.fromEpochMilliseconds(it)}" } ?: "Paused · no next draft")
        Button(enabled = canWrite, onClick = { send(WorkDecision.SetSchedule(schedule)) }) { Text(schedule.action()) }
    }
}

@Composable
private fun TaskPreview(
    data: WorkPreview,
    page: WorkPage,
    draft: DraftForm?,
    savedIdea: String,
    allowStart: Boolean,
    busy: Boolean,
    canWrite: Boolean,
    send: (WorkIntent) -> Unit,
) {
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
            if (page == WorkPage.EDIT) {
                if (draft != null) DraftEditor(draft, data, savedIdea, canWrite, send)
                else Text("Only an unstarted, visible backlog draft can be edited here.")
                if (allowStart) {
                    OutlinedButton(enabled = !busy, onClick = { send(WorkIntent.Load(WorkPage.START)) }) {
                        Text("Review saved task for start")
                    }
                }
            } else if (data.scope != null) {
                Text(data.source())
                Caption(startEffect)
                Button(enabled = canWrite, onClick = { send(WorkDecision.Start) }) { Text("Queue task") }
            } else if (!data.pending) Text("Start unavailable. Review the folder, setup files, commands, hooks and holds on the Mac.")
        }
    }
}

@Composable
private fun DraftEditor(
    form: DraftForm,
    data: WorkPreview,
    savedIdea: String,
    canWrite: Boolean,
    send: (WorkIntent) -> Unit,
) {
    val title = form.title
    val description = form.description
    OutlinedTextField(title, { send(WorkIntent.Title(it)) }, label = { Text("Draft title") }, singleLine = true)
    OutlinedTextField(description, { send(WorkIntent.Description(it)) },
        label = { Text("Draft description") }, modifier = Modifier.fillMaxWidth())
    if (savedIdea.isNotBlank()) {
        OutlinedButton(onClick = { send(WorkIntent.ReplaceDescription) }) { Text("Replace description with saved idea") }
    }
    Button(enabled = canWrite && form.changed(data), onClick = { send(WorkDecision.Update) }) { Text("Review changes") }
}
