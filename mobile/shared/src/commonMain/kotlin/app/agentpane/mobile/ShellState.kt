package app.agentpane.mobile

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue

internal data class ShellHeader(
    val title: String,
    val back: Boolean,
    val refresh: String?,
    val connection: String?,
    val online: Boolean,
    val busy: Boolean,
)

internal fun MobileState.header(): ShellHeader {
    val address = endpoint?.address
    val destination = this.destination
    val online = this.online
    return ShellHeader(
        title = if (address == null) "Argus Prime" else destination?.title ?: choosing?.title ?: screen.title,
        back = hasTask || destination != null || choosing != null,
        refresh = when {
            busy -> "Checking…"
            destination == null -> "Refresh"
            !online -> "Reconnect"
            else -> null
        },
        connection = when {
            address == null -> null
            online -> "$address  ·  Connected"
            busy -> "Checking $address…"
            snapshot == null -> "Offline · No confirmed data"
            else -> "Offline · Last confirmed activity only"
        },
        online = online,
        busy = busy,
    )
}

internal sealed interface MacConfirmation {
    data object Forget : MacConfirmation
    data object Renew : MacConfirmation
    data class Remove(val item: Unresolved) : MacConfirmation
    data class Resolve(val item: SavedOperation) : MacConfirmation
}

internal sealed interface MacIntent {
    data object Reconnect : MacIntent
    class Switch(val route: ConnectionRoute, val epoch: Long) : MacIntent
    class Check(val item: Unresolved) : MacIntent
    class CheckRequest(val item: SavedOperation) : MacIntent
    class Dismiss(val item: SavedOperation) : MacIntent
    class Review(val action: MacConfirmation) : MacIntent
    class Cancel(val action: MacConfirmation) : MacIntent
    class Confirm(val action: MacConfirmation) : MacIntent
}

internal data class MacBinding(val identity: GrantIdentity, val endpoint: Endpoint, val features: List<String>)

internal fun MobileState.macBinding() = stored.pairing?.let { MacBinding(it.grantIdentity, it.endpoint, it.grant.features) }

internal fun macControls(state: MobileState, binding: MacBinding?, inWindow: () -> Boolean) = MacControls(
    current = {
        inWindow() && state.ready && state.macBinding() == binding &&
            (binding == null || state.screen == Screen.MAC) && state.destination == null && state.choosing == null
    },
    available = { action ->
        when (action) {
            MacConfirmation.Forget -> binding != null
            MacConfirmation.Renew -> binding != null && state.stored.records.any { it.kind == RecordKind.BASELINE }
            is MacConfirmation.Remove -> action.item in state.unresolved
            is MacConfirmation.Resolve -> action.item in state.requests && action.item.unresolved &&
                action.item.state == Outcome.UNCERTAIN && action.item.belongsTo(state.stored.pairing)
        }
    },
    busy = { state.busy },
    refresh = state::refresh,
    switch = { intent ->
        if (binding != null && state.epoch == intent.epoch) state.switchRoute(binding.endpoint, intent.epoch, intent.route)
    },
    check = { if (state.canCheck(it)) state.check(it) },
    checkRequest = { if (it in state.requests && it.unresolved && it.belongsTo(state.stored.pairing)) state.check(it) },
    dismiss = { if (it in state.requests && (!it.unresolved || !it.belongsTo(state.stored.pairing))) state.acknowledge(it) },
    confirm = { action ->
        when (action) {
            MacConfirmation.Forget -> state.forget()
            MacConfirmation.Renew -> state.renewPairing()
            is MacConfirmation.Remove -> state.acknowledge(action.item)
            is MacConfirmation.Resolve -> state.reconciledOnMac(action.item)
        }
    },
)

internal class MacControls(
    private val current: () -> Boolean,
    private val available: (MacConfirmation) -> Boolean,
    private val busy: () -> Boolean,
    private val refresh: () -> Unit,
    private val switch: (MacIntent.Switch) -> Unit,
    private val check: (Unresolved) -> Unit,
    private val checkRequest: (SavedOperation) -> Unit,
    private val dismiss: (SavedOperation) -> Unit,
    private val confirm: (MacConfirmation) -> Unit,
) {
    private var closed = false

    // Each open confirmation has its own lifetime, even when a different reminder disappears.
    var reviewing by mutableStateOf(emptyMap<MacConfirmation, MacIntent.Review>())
        private set

    fun reconcile() {
        if (closed || !current()) return close()
        if (reviewing.keys.any { !available(it) }) reviewing = reviewing.filterKeys(available)
    }

    fun accept(shown: Map<MacConfirmation, MacIntent.Review>, intent: MacIntent) {
        reconcile()
        if (closed) return
        fun displayed(action: MacConfirmation) = action in shown && shown[action] === reviewing[action]
        when (intent) {
            is MacIntent.Review -> if (intent.action !in reviewing && available(intent.action)) {
                reviewing += intent.action to intent
            }
            is MacIntent.Cancel -> if (displayed(intent.action)) reviewing -= intent.action
            is MacIntent.Confirm -> if (!busy() && displayed(intent.action)) {
                reviewing -= intent.action
                confirm(intent.action)
            }
            MacIntent.Reconnect -> if (!busy()) refresh()
            is MacIntent.Switch -> if (!busy()) switch(intent)
            is MacIntent.Check -> if (!busy()) check(intent.item)
            is MacIntent.CheckRequest -> if (!busy()) checkRequest(intent.item)
            is MacIntent.Dismiss -> if (!busy()) dismiss(intent.item)
        }
    }

    fun close() {
        closed = true
        reviewing = emptyMap()
    }
}
