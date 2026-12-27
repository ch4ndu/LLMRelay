package app.agentpane.mobile

import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import kotlinx.coroutines.delay

@Composable
internal fun EvidenceScreen(state: CompanionState) {
    if (state.route.target !is CompanionTarget.Task) {
        Text("Open a task to inspect its work.")
        return
    }
    if (!state.current) {
        Text("Reconnect to the Mac to inspect work.")
        return
    }
    val screen = remember(state) { evidenceState(state) }
    DisposableEffect(screen) { onDispose(screen::close) }
    val live = screen.access()
    val view = screen.view
    if (view.pendingKey != null) {
        LaunchedEffect(screen, live, view.pendingKey) { screen.reconcile() }
    }
    val watch = view.query as? EvidenceQuery.Watch
    val after = view.followCursor
    if (watch != null && live.output && after != null) {
        LaunchedEffect(screen, watch.role, after) {
            screen.follow(watch.role, after) { delay(it) }
        }
    }
    EvidenceContent(view, live, nowMillis()) { screen.accept(view, it) }
}
