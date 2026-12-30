package app.agentpane.mobile

import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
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
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CancellationException

internal fun MobileState.canChangeIcon(active: AccessWindow, current: AccessWindow, editor: PairingEditor?): Boolean {
    if (active.activation == null || active != current || !ready || busy || inboxTap.value ||
        destination != null || choosing != null || pending != null || hasTask
    ) return false
    if (endpoint != null) return editor == null && screen == Screen.MAC
    val view = editor?.visible(active) ?: return false
    return view.manual.isEmpty() && view.scan !is ScanResult.Code && !view.scanning
}

@Composable
fun AgentPane(platform: MobilePlatform) {
    val state = remember(platform) { MobileState(platform) }
    val activation by platform.activation.collectAsState()
    val revocation by platform.revocations.collectAsState()
    val window = AccessWindow(activation, revocation)
    val scope = key(platform) { rememberCoroutineScope() }
    val appearance = remember(platform, scope) {
        platform.appearance?.let { AppearanceState(it, scope) { platform.window } }
    }
    LaunchedEffect(appearance) { appearance?.loadImages() }
    LaunchedEffect(appearance, window) { appearance?.restore(window) }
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
    val currentEditor by rememberUpdatedState(editor)
    LaunchedEffect(state) { state.observe() }
    val accent = appearance?.view?.accent ?: Accent.JADE
    MaterialTheme(colorScheme = accent.colors(isSystemInDarkTheme())) {
        Surface(Modifier.fillMaxSize()) {
            if (activation != null && window == platform.window) key(window) {
                if (appearance?.reconcilingIcon(window) == true) {
                    Text(
                        AppearanceProgress.WAITING_FOR_ICON.message,
                        Modifier.safeDrawingPadding().verticalScroll(rememberScrollState()).padding(16.dp),
                    )
                } else if (!state.ready) {
                    Column(Modifier.safeDrawingPadding().verticalScroll(rememberScrollState()).padding(16.dp)) {
                        if (state.canRetryStorage) {
                            Text("Secure storage is unavailable. Unlock your phone and try again.")
                            Text("Check the Mac for pending requests.")
                            OutlinedButton(onClick = state::retryStorage) { Text("Try again") }
                        } else {
                            Text("Opening secure storage…")
                        }
                    }
                } else Shell(state, { platform.window == window }, appearance, { appearance?.open(window) }) {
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
                            val artwork = if (state.error == null) appearance?.artwork else null
                            PairingEntry(view, state.busy, editor.canScan, artwork) {
                                if (appearance?.view?.changingIcon != true) editor.accept(window, view, it)
                            }
                        }
                    }
                }
                val session = appearance?.dialog
                if (appearance != null && session != null && session.window == window) {
                    val epoch = state.epoch
                    val eligible = {
                        epoch == state.epoch && currentEditor === editor &&
                            state.canChangeIcon(window, platform.window, editor)
                    }
                    val shown = appearance.view
                    AppearanceDialog(shown, eligible(), appearance.iconNote) {
                        appearance.accept(session, shown, it, eligible)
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
private fun Shell(
    state: MobileState,
    inWindow: () -> Boolean,
    appearance: AppearanceState?,
    settings: () -> Unit,
    pairing: @Composable () -> Unit,
) {
    val endpoint = state.endpoint
    val snapshot = state.snapshot
    val detail = snapshot?.detail
    val tapped by state.inboxTap.collectAsState()
    val changingIcon = appearance?.view?.changingIcon == true
    LaunchedEffect(tapped, state.ready, state.busy, changingIcon) {
        if (tapped && state.ready && !state.busy && !changingIcon) state.followInboxTap()
    }
    val destination = state.destination
    val picker = state.choosing
    val epoch = state.epoch
    Column(Modifier.fillMaxSize().safeDrawingPadding()) {
        Header(state.header(), appearance?.artwork, appearance?.view, state::back, state::refresh, settings)
        if (destination != null && endpoint != null) {
            Column(Modifier.weight(1f).fillMaxWidth().padding(horizontal = 12.dp)) {
                CompanionContent(state)
            }
        } else PullToRefreshBox(
            isRefreshing = state.busy,
            onRefresh = state::refresh,
            modifier = Modifier.weight(1f).fillMaxWidth(),
        ) {
            key(endpoint, state.screen, state.offset, state.filters, snapshot?.selection?.task, picker) {
                Column(
                    Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    state.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
                    state.notice?.let { Text(it, color = MaterialTheme.colorScheme.tertiary) }
                    if (!state.online && state.filters.active && !state.hasTask && picker == null && state.screen != Screen.MAC) {
                        TextButton(enabled = !state.busy, onClick = {
                            if (state.epoch == epoch) state.clearFilters()
                        }) { Text("Clear filters") }
                    }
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
                            Queue(state, snapshot) { CompanionLinks(state, snapshot, null, appearance?.artwork) }
                        }
                        detail == null -> Text("Task unavailable. Go back and refresh the list.")
                        state.screen == Screen.GUIDE -> Guidance(state, snapshot, detail)
                        state.screen == Screen.TOOLS -> Permissions(state, snapshot, detail)
                        else -> Team(state, snapshot, detail) {
                            CompanionLinks(state, snapshot, detail.summary, appearance?.artwork)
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
private fun CompanionLinks(state: MobileState, snapshot: Snapshot, task: Task?, artwork: Artwork?) {
    val target = task?.let { CompanionTarget.Task(it.task) } ?: CompanionTarget.Project
    val features = state.companionFeatures
    val online = state.online
    val choices = Destination.entries.filter { it.permissionsFor(target, features, true).isNotEmpty() }
    val epoch = state.epoch
    if (snapshot.page.projects.isEmpty()) {
        if (online && state.error == null) Lookout(artwork)
        Caption(if (online) "No shared projects. Check Mobile access on the Mac." else "Shared projects unconfirmed.")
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
    val session = remember(state, binding) { binding?.let { CompanionState(state, it) } }
    val chatNotice = session?.chatRecoveryNotice
    val pending = state.pendingCompanionReminder()
    if (pending != null) {
        TextButton(onClick = { state.show(Screen.MAC) }, enabled = !state.busy) {
            Text(if (pending.state == Outcome.PENDING) "Pending · Check request status" else "Outcome unknown · Check request status")
        }
    }
    state.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
    if (chatNotice == null) state.companionNotice(pending)?.let { Caption(it) }
    if (binding == null || session == null) {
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
        chatNotice?.let { Caption(it) }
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
private fun Header(
    header: ShellHeader,
    artwork: Artwork?,
    appearance: AppearanceView?,
    back: () -> Unit,
    refresh: () -> Unit,
    settings: () -> Unit,
) {
    Row(
        Modifier.fillMaxWidth().padding(horizontal = 12.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        artwork?.scope?.let {
            Image(
                it, contentDescription = null,
                modifier = Modifier.size(32.dp).background(Color(0xFF303236), RoundedCornerShape(8.dp)),
            )
        }
        Text(
            header.title,
            modifier = Modifier.weight(1f).semantics { heading() },
            style = MaterialTheme.typography.titleMedium,
        )
        if (appearance != null) {
            TextButton(onClick = settings, modifier = Modifier.heightIn(min = 48.dp)) {
                Column(horizontalAlignment = Alignment.CenterHorizontally) {
                    Text("Settings")
                    if (appearance.progress == null) {
                        val status = when {
                            appearance.pending && !appearance.launcher.supported -> "Colors only"
                            appearance.pending -> "Icon pending"
                            appearance.error != null -> "Check color"
                            else -> null
                        }
                        if (status != null) Text(status, style = MaterialTheme.typography.labelSmall)
                    }
                }
            }
        }
    }
    BoxWithConstraints(Modifier.fillMaxWidth().padding(horizontal = 8.dp)) {
        val actionWidth = if (header.back && header.refresh != null) 340.dp else 260.dp
        val wrap = maxWidth < actionWidth * LocalDensity.current.fontScale
        Column {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                if (header.back) {
                    TextButton(enabled = !header.busy, onClick = back) { Text("Back") }
                }
                if (!wrap) Connection(header, Modifier.weight(1f))
                if (header.refresh != null) {
                    TextButton(enabled = !header.busy, onClick = refresh) { Text(header.refresh) }
                }
            }
            if (wrap) Connection(header, Modifier.fillMaxWidth())
        }
    }
    HorizontalDivider()
}

@Composable
private fun Connection(header: ShellHeader, modifier: Modifier) {
    val text = header.connection ?: return
    Text(
        text,
        color = if (header.online) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.tertiary,
        style = MaterialTheme.typography.labelMedium,
        modifier = modifier.padding(horizontal = 8.dp),
    )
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
                contentColor = when {
                    busy -> MaterialTheme.colorScheme.onSurfaceVariant
                    selected -> MaterialTheme.colorScheme.onPrimaryContainer
                    else -> MaterialTheme.colorScheme.onSurface
                },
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
