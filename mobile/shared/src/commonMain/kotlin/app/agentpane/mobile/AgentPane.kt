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
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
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
import kotlinx.coroutines.launch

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
    val scope = rememberCoroutineScope()
    // Native scanners can temporarily background the app. Keep only their transient result here.
    var scanning by remember(platform) { mutableStateOf(false) }
    var scan by remember(platform) { mutableStateOf<ScanResult?>(null) }
    LaunchedEffect(state) { state.observe() }
    MaterialTheme(colorScheme = if (isSystemInDarkTheme()) night else day) {
        Surface(Modifier.fillMaxSize()) {
            if (activation != null && window == platform.window) key(window) {
                if (!state.ready) {
                    Column(Modifier.safeDrawingPadding().padding(16.dp)) {
                        if (state.canRetryStorage) {
                            Text("Secure storage is unavailable. Unlock your phone and try again.")
                            Text("Check the Mac for pending requests.")
                            OutlinedButton(onClick = state::retryStorage) { Text("Try again") }
                        } else {
                            Text("Opening secure storage…")
                        }
                    }
                } else Shell(state) {
                    val scanner = platform.scanner
                    val start: (() -> Unit)? = if (scanner == null) null else {
                        {
                            if (!scanning && state.ready && window == platform.window) {
                                scanning = true
                                scan = null
                                scope.launch {
                                    try {
                                        scan = scanner.scan()
                                    } catch (cancelled: CancellationException) {
                                        throw cancelled
                                    } catch (_: Exception) {
                                        scan = ScanResult.Unavailable
                                    } finally {
                                        scanning = false
                                    }
                                }
                            }
                        }
                    }
                    PairingEntry(state, scan, scanning, start) { scan = null }
                }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Shell(state: MobileState, pairing: @Composable () -> Unit) {
    val endpoint = state.endpoint
    val snapshot = state.snapshot
    val detail = snapshot?.detail
    val tapped by state.inboxTap.collectAsState()
    LaunchedEffect(tapped, state.ready, state.busy) {
        if (tapped && state.ready && !state.busy) state.followInboxTap()
    }
    val destination = state.destination
    val picker = state.choosing
    Column(Modifier.fillMaxSize().safeDrawingPadding()) {
        Row(
            Modifier.fillMaxWidth().padding(horizontal = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (state.hasTask || destination != null || picker != null) {
                TextButton(enabled = !state.busy, onClick = state::back) { Text("Back") }
            }
            Text(
                if (endpoint == null) "AgentPane" else destination?.title ?: picker?.title ?: state.screen.title,
                modifier = Modifier.weight(1f).semantics { heading() },
                style = MaterialTheme.typography.titleMedium,
            )
            if (destination == null || !state.online || state.busy) {
                TextButton(enabled = !state.busy, onClick = state::refresh) {
                    Text(if (state.busy) "Checking…" else if (destination != null) "Reconnect" else "Refresh")
                }
            }
        }
        if (endpoint != null) {
            Text(
                when {
                    state.online -> "${endpoint.address}  ·  Connected"
                    state.busy -> "Checking ${endpoint.address}…"
                    snapshot == null -> "Offline · No confirmed data"
                    else -> "Offline · Last confirmed activity only"
                },
                color = if (state.online) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.tertiary,
                style = MaterialTheme.typography.labelMedium,
                modifier = Modifier.padding(start = 16.dp, bottom = 8.dp),
            )
        }
        HorizontalDivider()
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
                        endpoint == null -> {
                            pairing()
                            Reminders(state)
                            CompanionReminders(state)
                        }
                        state.screen == Screen.MAC -> {
                            Mac(state, endpoint)
                            Renewal(state)
                            if (state.companionFeatures.isNotEmpty()) {
                                Panel("Additional permissions") {
                                    for (feature in state.companionFeatures) Caption(feature.label)
                                }
                            }
                            Reminders(state)
                            CompanionReminders(state)
                        }
                        snapshot == null -> {
                            Caption(if (state.busy) "Loading from the Mac…" else "Refresh to check access on the Mac.")
                            for (project in state.savedIdeas) {
                                OutlinedButton(
                                    enabled = !state.busy,
                                    onClick = { state.open(CompanionRoute(Destination.DELEGATION, project)) },
                                ) { Text("Save an idea offline · ${project.value}") }
                            }
                        }
                        picker != null -> ProjectChoice(state, snapshot, picker)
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
        if (endpoint != null) Navigation(state)
    }
}

@Composable
private fun CompanionLinks(state: MobileState, snapshot: Snapshot, task: Task?) {
    val target = task?.let { CompanionTarget.Task(it.task) } ?: CompanionTarget.Project
    val choices = Destination.entries.filter {
        it.permissionsFor(target, state.companionFeatures, true).isNotEmpty()
    }
    if (snapshot.page.projects.isEmpty()) {
        Caption("No shared projects. Check Mobile access on the Mac.")
        return
    }
    if (choices.isEmpty()) {
        Caption(if (task == null) "For Inbox, conversation or project work, choose permissions in Mobile access on the Mac."
            else "For reports, agent output or task actions, choose permissions in Mobile access on the Mac.")
        return
    }
    val epoch = state.epoch
    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(4.dp)) {
        for (destination in choices) {
            val available = destination.permissionsFor(target, state.companionFeatures, state.online).isNotEmpty()
            OutlinedButton(
                enabled = available && !state.busy,
                modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
                onClick = {
                    if (state.epoch == epoch) {
                        if (task == null) state.chooseProject(destination)
                        else state.open(CompanionRoute(destination, task.project, target))
                    }
                },
            ) {
                Text(if (!state.online && available) "Save an idea offline" else destination.title)
            }
        }
    }
}

@Composable
private fun ProjectChoice(state: MobileState, snapshot: Snapshot, destination: Destination) {
    Section("Choose a project")
    val epoch = state.epoch
    val available = destination.permissionsFor(CompanionTarget.Project, state.companionFeatures, state.online).isNotEmpty()
    if (!available) Caption("Reconnect and check this permission in Mobile access on the Mac.")
    for (project in snapshot.page.projects) {
        OutlinedButton(
            enabled = !state.busy && available,
            modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
            onClick = {
                if (state.epoch == epoch) state.open(CompanionRoute(destination, project.project))
            },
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
private fun Renewal(state: MobileState) {
    if (state.stored.records.none { it.kind == RecordKind.BASELINE }) return
    var confirm by remember(state.endpoint) { mutableStateOf(false) }
    Panel("Pair again after a restart") {
        Caption("Keep reviewed activity markers for the same Mac and project. This removes the current pairing, saved ideas and alert settings. Check earlier requests on the Mac.")
        if (confirm) {
            OutlinedButton(enabled = !state.busy, onClick = state::renewPairing) { Text("Remove pairing and keep markers") }
            TextButton(onClick = { confirm = false }) { Text("Cancel") }
        } else TextButton(enabled = !state.busy, onClick = { confirm = true }) { Text("Pair again") }
    }
}

@Composable
private fun Navigation(state: MobileState) {
    HorizontalDivider()
    Row(Modifier.fillMaxWidth()) {
        for (tab in listOf(Screen.QUEUE, Screen.TEAM, Screen.NEEDS, Screen.MAC)) {
            val selected = if (state.hasTask) tab == Screen.TEAM else tab == state.screen
            Surface(
                selected = selected,
                enabled = !state.busy,
                onClick = {
                    if (tab == Screen.TEAM) state.show(tab) else state.show(tab, offset = 0)
                },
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
