package app.agentpane.mobile

import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import kotlinx.coroutines.delay

@Composable
internal fun DeliveryScreen(state: CompanionState) {
    val task = state.deliveryTask
    val editor = remember(state, task) { task?.let { deliveryEditor(state, it) } }
    val view = editor?.view
    if (editor == null || view == null) {
        DeliveryUnavailable()
        return
    }
    DisposableEffect(editor) { onDispose(editor::close) }
    val awaitingWrite = view.sending && view.access.busy
    LaunchedEffect(editor, view.id, view.review, view.sending, awaitingWrite, view.access.online) {
        while (true) {
            val wait = editor.advance() ?: return@LaunchedEffect
            delay(wait)
        }
    }
    DeliveryContent(view, editor::dispatch)
}
