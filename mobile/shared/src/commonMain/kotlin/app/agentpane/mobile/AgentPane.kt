package app.agentpane.mobile

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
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
    val active by platform.foreground.collectAsState()
    val scope = rememberCoroutineScope()
    // Native scanners can temporarily background the app. Keep only their transient result here.
    var scanning by remember(platform) { mutableStateOf(false) }
    var scan by remember(platform) { mutableStateOf<ScanResult?>(null) }
    LaunchedEffect(state) { state.observe() }
    MaterialTheme(colorScheme = if (isSystemInDarkTheme()) night else day) {
        Surface(Modifier.fillMaxSize()) {
            if (active) {
                Shell(state) {
                    val scanner = platform.scanner
                    val start: (() -> Unit)? = if (scanner == null) null else {
                        {
                            if (!scanning) {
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
    Column(Modifier.fillMaxSize().safeDrawingPadding()) {
        Row(
            Modifier.fillMaxWidth().padding(horizontal = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (state.hasTask) {
                TextButton(enabled = !state.busy, onClick = {
                    state.show(if (state.screen == Screen.TEAM) state.listScreen else Screen.TEAM)
                }) { Text("Back") }
            }
            Text(
                if (endpoint == null) "AgentPane" else state.screen.title,
                modifier = Modifier.weight(1f).semantics { heading() },
                style = MaterialTheme.typography.titleMedium,
            )
            TextButton(enabled = !state.busy, onClick = state::refresh) {
                Text(if (state.busy) "Checking…" else "Refresh")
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
        PullToRefreshBox(
            isRefreshing = state.busy,
            onRefresh = state::refresh,
            modifier = Modifier.weight(1f).fillMaxWidth(),
        ) {
            key(state.screen, state.offset, state.hasTask) {
                Column(
                    Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    state.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
                    state.notice?.let { Text(it, color = MaterialTheme.colorScheme.tertiary) }
                    if (state.requests.isNotEmpty() && (endpoint == null || state.screen == Screen.MAC)) {
                        CompanionReminders(state)
                    }
                    if ((state.unresolved.isNotEmpty() || state.requests.isNotEmpty()) && endpoint != null && state.screen != Screen.MAC) {
                        TextButton(onClick = { state.show(Screen.MAC) }, enabled = !state.busy) {
                            Text("Check request status · ${state.unresolved.size + state.requests.size}")
                        }
                    }
                    when {
                        !state.ready -> if (state.busy) Caption("Opening secure storage…")
                        endpoint == null -> {
                            pairing()
                            Reminders(state)
                        }
                        state.screen == Screen.MAC -> {
                            Mac(state, endpoint)
                            if (state.companionFeatures.isNotEmpty()) {
                                Panel("Additional permissions") {
                                    for (feature in state.companionFeatures) Caption(feature.label)
                                }
                            }
                            Reminders(state)
                        }
                        snapshot == null -> if (state.busy) Caption("Loading from the Mac…")
                        !state.hasTask -> {
                            if (state.screen == Screen.TEAM) Section("Select a task to see its team")
                            Queue(state, snapshot)
                        }
                        detail == null -> Text("Task unavailable. Return to the queue and refresh.")
                        state.screen == Screen.GUIDE -> Guidance(state, snapshot, detail)
                        state.screen == Screen.TOOLS -> Permissions(state, snapshot, detail)
                        else -> Team(state, snapshot, detail)
                    }
                }
            }
        }
        if (endpoint != null) Navigation(state)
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
