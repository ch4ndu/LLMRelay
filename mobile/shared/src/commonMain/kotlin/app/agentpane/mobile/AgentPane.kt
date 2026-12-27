package app.agentpane.mobile

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException

private val day = lightColorScheme(
    primary = Color(0xFF006B63), onPrimary = Color.White,
    surface = Color(0xFFF5F8FA), onSurface = Color(0xFF12263B),
    surfaceContainerHighest = Color.White, onSurfaceVariant = Color(0xFF4C6072),
    primaryContainer = Color(0xFFCEF3ED), onPrimaryContainer = Color(0xFF004E48),
    tertiary = Color(0xFF875400), outline = Color(0xFF6A7F8F),
)
private val night = darkColorScheme(
    primary = Color(0xFF74DED0), onPrimary = Color(0xFF003733),
    surface = Color(0xFF0D1826), onSurface = Color(0xFFE4EDF6),
    surfaceContainerHighest = Color(0xFF192A3C), onSurfaceVariant = Color(0xFFB0C2D2),
    primaryContainer = Color(0xFF12453F), onPrimaryContainer = Color(0xFFB0F3E6),
    tertiary = Color(0xFFFFCC73), outline = Color(0xFF8297A9),
)

@Composable
fun AgentPane(platform: MobilePlatform) {
    val state = remember(platform) { MobileState(platform) }
    val activation by platform.activation.collectAsState()
    val revocation by platform.revocations.collectAsState()
    val window = AccessWindow(activation, revocation)
    val editor = if (state.endpoint == null && state.pending == null && !state.canRetryStorage) {
        val scanner = platform.scanner
        val pairing = remember(state, revocation) {
            PairingEditor(
                canScan = scanner != null,
                window = { platform.window },
                editable = { state.ready && !state.busy && state.endpoint == null && state.pending == null },
                request = state::pair,
            )
        }
        DisposableEffect(pairing) { onDispose(pairing::close) }
        SideEffect { pairing.syncWindow() }
        if (scanner != null) CameraRequest(pairing, scanner)
        pairing
    } else null
    LaunchedEffect(state) { state.observe() }
    MaterialTheme(colorScheme = if (isSystemInDarkTheme()) night else day) {
        Surface(Modifier.fillMaxSize()) {
            if (activation != null && window == platform.window) key(window) {
                if (!state.ready) {
                    Column(Modifier.safeDrawingPadding().verticalScroll(rememberScrollState()).padding(16.dp)) {
                        if (state.canRetryStorage) {
                            Text("Secure storage is unavailable. Unlock your phone and try again.")
                            Text("Check the Mac for pending requests.")
                            OutlinedButton(onClick = state::retryStorage) { Text("Try again") }
                        } else {
                            Text("Opening secure storage…")
                        }
                    }
                } else Shell(state, { platform.window == window }) {
                    val comparison = state.pending
                    if (comparison != null) {
                        val address = state.pendingAddress
                        val epoch = state.epoch
                        PairingComparison(comparison, address, state.busy) {
                            if (platform.window == window && state.epoch == epoch &&
                                state.pending == comparison && state.pendingAddress == address
                            ) state.cancelPairing()
                        }
                    } else if (editor != null) {
                        editor.visible(window)?.let { view ->
                            PairingEntry(view, state.busy, editor.canScan) { editor.accept(window, view, it) }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun CameraRequest(editor: PairingEditor, scanner: Scanner) {
    val pending = editor.view
    if (!pending.scanning) return
    LaunchedEffect(editor, pending) {
        val result = try {
            scanner.scan()
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            ScanResult.Unavailable
        }
        editor.scanned(pending, result)
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Shell(state: MobileState, inWindow: () -> Boolean, pairing: @Composable () -> Unit) {
    val endpoint = state.endpoint
    val snapshot = state.snapshot
    val detail = snapshot?.detail
    val tapped by state.inboxTap.collectAsState()
    LaunchedEffect(tapped, state.ready, state.busy) {
        if (tapped && state.ready && !state.busy) state.followInboxTap()
    }
    val destination = state.destination
    val picker = state.choosing
    val epoch = state.epoch
    Column(Modifier.fillMaxSize().safeDrawingPadding()) {
        Header(state.header(), state::back, state::refresh)
        if (destination != null && endpoint != null) {
            Column(Modifier.weight(1f).fillMaxWidth().padding(horizontal = 12.dp)) {
                CompanionContent(state)
            }
        } else PullToRefreshBox(
            isRefreshing = state.busy,
            onRefresh = state::refresh,
            modifier = Modifier.weight(1f).fillMaxWidth(),
        ) {
            key(endpoint, state.screen, state.offset, snapshot?.selection?.task, picker) {
                Column(
                    Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    state.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
                    state.notice?.let { Text(it, color = MaterialTheme.colorScheme.tertiary) }
                    if ((state.unresolved.isNotEmpty() || state.requests.isNotEmpty()) && endpoint != null && state.screen != Screen.MAC) {
                        TextButton(onClick = { state.show(Screen.MAC) }, enabled = !state.busy) {
                            Text("Check request status · ${state.unresolved.size + state.requests.size}")
                        }
                    }
                    when {
                        endpoint == null || state.screen == Screen.MAC -> {
                            if (endpoint == null) pairing()
                            MacRoute(state, endpoint, inWindow)
                        }
                        snapshot == null -> {
                            Caption(if (state.busy) "Loading from the Mac…" else "Refresh to check access on the Mac.")
                            for (project in state.savedIdeas) {
                                OutlinedButton(
                                    enabled = !state.busy,
                                    onClick = {
                                        if (state.epoch == epoch) state.open(CompanionRoute(Destination.DELEGATION, project))
                                    },
                                ) { Text("Save an idea offline · ${project.value}") }
                            }
                        }
                        picker != null -> {
                            val available = picker.permissionsFor(
                                CompanionTarget.Project, state.companionFeatures, state.online,
                            ).isNotEmpty()
                            ProjectChoice(snapshot.page.projects, available, state.busy) { project ->
                                if (state.epoch == epoch) state.open(CompanionRoute(picker, project))
                            }
                        }
                        !state.hasTask -> {
                            if (state.screen == Screen.TEAM) Section("Select a task to see its team")
                            CompanionLinks(state, snapshot, null)
                            Queue(state, snapshot)
                        }
                        detail == null -> Text("Task unavailable. Return to the queue and refresh.")
                        state.screen == Screen.GUIDE -> Guidance(state, snapshot, detail)
                        state.screen == Screen.TOOLS -> Permissions(state, snapshot, detail)
                        else -> {
                            CompanionLinks(state, snapshot, detail.summary)
                            Team(state, snapshot, detail)
                        }
                    }
                }
            }
        }
        if (endpoint != null) {
            Navigation(if (state.hasTask) Screen.TEAM else state.screen, state.busy) { tab ->
                if (tab == Screen.TEAM) state.show(tab) else state.show(tab, offset = 0)
            }
        }
    }
}

@Composable
private fun CompanionLinks(state: MobileState, snapshot: Snapshot, task: Task?) {
    val target = task?.let { CompanionTarget.Task(it.task) } ?: CompanionTarget.Project
    val features = state.companionFeatures
    val online = state.online
    val choices = Destination.entries.filter { it.permissionsFor(target, features, true).isNotEmpty() }
    val epoch = state.epoch
    if (snapshot.page.projects.isEmpty()) {
        Caption("No shared projects. Check Mobile access on the Mac.")
        return
    }
    if (choices.isEmpty()) {
        Caption(if (task == null) "For Inbox, conversation or project work, choose permissions in Mobile access on the Mac."
            else "For reports, agent output or task actions, choose permissions in Mobile access on the Mac.")
        return
    }
    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(4.dp)) {
        for (destination in choices) {
            val available = online || destination.permissionsFor(target, features, false).isNotEmpty()
            val title = if (!online && available) "Save an idea offline" else destination.title
            OutlinedButton(
                enabled = available && !state.busy,
                modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
                onClick = {
                    if (state.epoch == epoch) {
                        if (task == null) state.chooseProject(destination)
                        else state.open(CompanionRoute(destination, task.project, target))
                    }
                },
            ) { Text(title) }
        }
    }
}

@Composable
private fun ProjectChoice(projects: List<Project>, available: Boolean, busy: Boolean, select: (ProjectId) -> Unit) {
    Section("Choose a project")
    if (!available) Caption("Reconnect and check this permission in Mobile access on the Mac.")
    for (project in projects) {
        OutlinedButton(
            enabled = !busy && available,
            modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
            onClick = { select(project.project) },
        ) {
            Column {
                Text(project.title)
                Caption(project.project.value)
            }
        }
    }
}

@Composable
private fun CompanionContent(state: MobileState) {
    val binding = state.binding
    val pending = state.requests.firstOrNull { it.belongsTo(state.stored.pairing) && it.unresolved }
    if (pending != null) {
        TextButton(onClick = { state.show(Screen.MAC) }, enabled = !state.busy) {
            Text(if (pending.state == Outcome.PENDING) "Pending · Check request status" else "Outcome unknown · Check request status")
        }
    }
    state.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
    if (pending == null) state.notice?.let { Caption(it) }
    if (binding == null) {
        Caption(if (state.busy) "Checking access…" else "Reconnect or go back and select a shared project again.")
        return
    }
    val project = binding.route.project
    if (state.online) {
        state.snapshot?.page?.projects?.singleOrNull { it.project == project }?.setupNotice?.let { Caption(it) }
    }
    val projectTitle = state.snapshot?.page?.projects?.singleOrNull { it.project == project }?.title
        ?: "Offline project · ${project.value}"
    val task = binding.route.target as? CompanionTarget.Task
    val title = state.snapshot?.detail?.summary?.takeIf { it.task == task?.task && it.project == project }?.title
    Text(
        if (task == null) projectTitle else "$projectTitle · ${title ?: task.task.value}",
        style = MaterialTheme.typography.labelLarge,
        maxLines = 2,
        overflow = TextOverflow.Ellipsis,
        modifier = Modifier.padding(bottom = 8.dp),
    )
    key(binding) {
        val session = remember(binding) { CompanionState(state, binding) }
        Box(Modifier.fillMaxSize()) {
            when (binding.route.destination) {
                Destination.INBOX -> CurrentInbox(session)
                Destination.EVIDENCE -> EvidenceScreen(session)
                Destination.CONVERSATION -> ConversationScreen(session)
                Destination.DELEGATION -> DelegationScreen(session)
                Destination.DELIVERY -> DeliveryScreen(session)
            }
        }
    }
}

@Composable
private fun CurrentInbox(session: CompanionState) {
    val facts = session.inboxFacts
    val change = facts.change
    if (change == null) {
        InboxScreen(session)
        return
    }
    // Removing InboxScreen discards its remembered pages and review dialog.
    // Close and Refresh both return to an empty feed and a new Tasks read.
    LaunchedEffect(session, session.busy, facts.opening) {
        if (!session.busy && session.online) facts.opening?.let(session::task)
    }
    AlertDialog(
        onDismissRequest = facts::dismiss,
        title = { Text("Task status changed") },
        text = { Text(change.message) },
        confirmButton = {
            if (change.result.visible) {
                Button(enabled = session.online && !session.busy, onClick = {
                    if (facts.change === change) {
                        session.read<InboxQuery, InboxCheck>(CompanionFeature.HISTORY, InboxQuery.Check(change.task)) {}
                    }
                }) { Text("Open current task") }
            } else {
                Button(onClick = facts::dismiss) { Text("Refresh inbox") }
            }
        },
        dismissButton = { TextButton(onClick = facts::dismiss) { Text("Close") } },
    )
}

@Composable
private fun Header(header: ShellHeader, back: () -> Unit, refresh: () -> Unit) {
    Row(
        Modifier.fillMaxWidth().padding(horizontal = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (header.back) {
            TextButton(enabled = !header.busy, onClick = back) { Text("Back") }
        }
        Text(
            header.title,
            modifier = Modifier.weight(1f).semantics { heading() },
            style = MaterialTheme.typography.titleMedium,
        )
        if (header.refresh != null) {
            TextButton(enabled = !header.busy, onClick = refresh) {
                Text(header.refresh)
            }
        }
    }
    if (header.connection != null) {
        Text(
            header.connection,
            color = if (header.online) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.tertiary,
            style = MaterialTheme.typography.labelMedium,
            modifier = Modifier.padding(start = 16.dp, bottom = 8.dp),
        )
    }
    HorizontalDivider()
}

@Composable
private fun MacRoute(state: MobileState, endpoint: Endpoint?, inWindow: () -> Boolean) {
    val binding = state.macBinding()
    val controls = remember(state, binding) { macControls(state, binding, inWindow) }
    SideEffect { controls.reconcile() }
    DisposableEffect(controls) { onDispose(controls::close) }
    val reviewing = controls.reviewing
    val accept: (MacIntent) -> Unit = { controls.accept(reviewing, it) }
    if (endpoint != null) {
        val snapshot = state.snapshot
        Mac(
            endpoint, state.epoch, state.online, state.busy, snapshot?.features, snapshot?.page?.projects.orEmpty(),
            MacConfirmation.Forget in reviewing, accept,
        )
        if (state.stored.records.any { it.kind == RecordKind.BASELINE }) {
            Renewal(state.busy, MacConfirmation.Renew in reviewing, accept)
        }
        val features = state.companionFeatures
        if (features.isNotEmpty()) {
            Panel("Additional permissions") {
                for (feature in features) Caption(feature.label)
            }
        }
    }
    for (item in state.unresolved) {
        key(item) {
            Reminder(item, state.canCheck(item), state.busy, MacConfirmation.Remove(item) in reviewing, accept)
        }
    }
    CompanionReminders(state, reviewing.keys, accept)
}

@Composable
private fun Navigation(current: Screen, busy: Boolean, select: (Screen) -> Unit) {
    HorizontalDivider()
    Row(Modifier.fillMaxWidth()) {
        for (tab in listOf(Screen.QUEUE, Screen.TEAM, Screen.NEEDS, Screen.MAC)) {
            val selected = tab == current
            Surface(
                selected = selected,
                enabled = !busy,
                onClick = { select(tab) },
                color = if (selected) MaterialTheme.colorScheme.primaryContainer else MaterialTheme.colorScheme.surface,
                modifier = Modifier.weight(1f).heightIn(min = 56.dp),
            ) {
                Text(
                    when (tab) {
                        Screen.TEAM -> "Team"
                        Screen.NEEDS -> "Needs you"
                        else -> tab.title
                    },
                    textAlign = TextAlign.Center,
                    style = MaterialTheme.typography.labelLarge,
                    fontWeight = if (selected) FontWeight.Bold else FontWeight.Normal,
                    modifier = Modifier.padding(vertical = 18.dp),
                )
            }
        }
    }
}
