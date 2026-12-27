package app.agentpane.mobile

import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember

@Composable
internal fun DelegationScreen(state: CompanionState) {
    val editor = remember(state.binding) { workEditor(state) }
    DisposableEffect(editor) { onDispose(editor::close) }
    val live = editor.access()
    val view = editor.view
    LaunchedEffect(editor, live, view.reading, view.sending) { editor.reconcile() }
    if (live.current) {
        DelegationContent(editor.route, editor.choices, live, view, editor.idea(), editor.savedIdea()) {
            editor.accept(view, it)
        }
    }
}

internal fun workEditor(state: CompanionState) = WorkEditor(
    binding = state.binding,
    access = {
        WorkAccess(state.current, state.online, state.busy, state.hasWriteCapacity, state.deliveryTask,
            state.operations.filter { it.key.feature in Destination.DELEGATION.features })
    },
    idea = { state.idea },
    savedIdea = { state.record(RecordKind.IDEA).orEmpty() },
    editIdea = { state.idea = it },
    saveIdea = { state.store(RecordKind.IDEA, it.ifEmpty { null }) },
    open = { state.open(CompanionRoute(Destination.DELEGATION, state.route.project, it)) },
    dismiss = state::acknowledge,
    read = { page, offset, accept ->
        when (page) {
            WorkPage.CONFIGURATIONS ->
                state.read<WorkRequest, WorkProfiles>(page.permission, WorkRequest.Configurations(offset), accept)
            WorkPage.TEMPLATES, WorkPage.NEW_SCHEDULE ->
                state.read<WorkRequest, RecipePage>(page.permission, WorkRequest.Recipes(offset), accept)
            WorkPage.SCHEDULES ->
                state.read<WorkRequest, SchedulePage>(page.permission, WorkRequest.Schedules(offset), accept)
            WorkPage.EDIT, WorkPage.START ->
                state.read<WorkRequest, WorkPreview>(page.permission, WorkRequest.Inspect, accept)
            WorkPage.QUEUE ->
                state.read<WorkRequest, QueueImpact>(page.permission, WorkRequest.Inspect, accept)
            WorkPage.CONTROLS ->
                state.read<WorkRequest, TaskControls>(page.permission, WorkRequest.Inspect, accept)
        }
    },
    submit = { review, request, valid ->
        // Task preflight refreshes the selected attempt before the session reserves the key.
        if (review.target == CompanionTarget.Project) state.submitKey<WorkRequest>(review, request)
        else state.admit(review, companionBody<WorkRequest>(review.feature, request), valid)
    },
)
