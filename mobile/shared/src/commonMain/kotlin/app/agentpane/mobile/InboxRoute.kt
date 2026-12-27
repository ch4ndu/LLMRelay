package app.agentpane.mobile

import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.key
import androidx.compose.runtime.remember

internal fun inboxState(state: CompanionState) = InboxState(
    online = {
        state.online && state.route.destination == Destination.INBOX &&
            state.route.target == CompanionTarget.Project && state.allows(CompanionFeature.HISTORY) &&
            state.inboxFacts.change == null
    },
    busy = { state.busy },
    readTasks = { query, accept ->
        state.read<InboxQuery, InboxPage<InboxFact>>(CompanionFeature.HISTORY, query) { accept(it.value) }
    },
    readJournal = { query, accept ->
        state.read<InboxQuery, InboxPage<InboxEvent>>(CompanionFeature.HISTORY, query) { accept(it.value) }
    },
    check = { query, accept ->
        state.read<InboxQuery, InboxCheck>(CompanionFeature.HISTORY, query) { accept(it.value) }
    },
    open = state::task,
    record = state::record,
    store = state::store,
    alerts = { state.alerts },
    now = ::nowMillis,
)

@Composable
internal fun InboxScreen(state: CompanionState) {
    if (!state.allows(CompanionFeature.HISTORY) || state.route.target != CompanionTarget.Project) {
        Caption("Select a shared project with decision history access.")
        return
    }
    val inbox = remember(state) { inboxState(state) }
    DisposableEffect(inbox) { onDispose(inbox::close) }
    val view = inbox.view
    val raw = if (view.tab == InboxTab.AWAY) inbox.baseline else null
    val saved = inbox.savedAlerts
    val marker = remember(raw) { inboxRecord<InboxBaseline>(raw) }
    LaunchedEffect(inbox, state.online, state.busy, view.pending, view.opening) {
        inbox.reconcile()
    }
    LaunchedEffect(inbox, saved) { inbox.syncAlerts() }
    LaunchedEffect(inbox, view.tab, saved) {
        if (view.tab == InboxTab.ALERTS) inbox.permissionStatus()
    }
    view.request?.let { request ->
        LaunchedEffect(inbox, request) { inbox.configure(request) }
    }
    key(inbox, view.tab, view.filter) {
        InboxContent(
            inbox = view,
            ready = inbox.ready,
            busy = state.busy,
            marker = marker,
            stored = raw != null,
            canCompareEarlier = view.tab == InboxTab.AWAY && inbox.canCompareEarlier,
            available = state.alerts != null,
        ) { intent -> inbox.accept(view, intent) }
    }
}
