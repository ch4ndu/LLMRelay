package app.agentpane.mobile

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue

internal sealed interface PairingIntent {
    class Edit(val text: String) : PairingIntent
    data object Scan : PairingIntent
    data object Discard : PairingIntent
    class Choose(val route: ConnectionRoute) : PairingIntent
    data object Request : PairingIntent
}

internal class PairingView(
    val manual: String = "",
    val scan: ScanResult? = null,
    val scanning: Boolean = false,
    val endpoint: Endpoint? = null,
) {
    val raw get() = (scan as? ScanResult.Code)?.text ?: manual
    val tooLong get() = manual.length > 2048
    val canRequest get() = !scanning && (scan is ScanResult.Code || (!tooLong && manual.isNotBlank()))
}

private fun pairingInput(manual: String = "", scan: ScanResult? = null): PairingView {
    val raw = (scan as? ScanResult.Code)?.text ?: manual
    val endpoint = if (raw.isBlank()) null else try {
        parseOffer(raw).endpoint
    } catch (_: IllegalArgumentException) {
        null
    }
    return PairingView(manual, scan, endpoint = endpoint)
}

internal class PairingEditor(
    val canScan: Boolean,
    private val window: () -> AccessWindow,
    private val editable: () -> Boolean,
    private val request: (String, ConnectionRoute) -> Unit,
) {
    private val revocation = window().revocation
    private var closed = false
    private var owner: AccessWindow? = null
    var view by mutableStateOf(PairingView())
        private set

    fun visible(active: AccessWindow): PairingView? =
        view.takeIf { it.scanning || owner == null || owner == active }

    fun accept(active: AccessWindow, shown: PairingView, intent: PairingIntent) {
        if (closed || active != window() || active.activation == null || active.revocation != revocation ||
            !editable() || view.scanning
        ) return
        // Consecutive IME edits may arrive before the next frame. Actions require the exact shown offer.
        if (visible(active) == null || (intent !is PairingIntent.Edit && shown !== view)) return
        owner = active
        when (intent) {
            is PairingIntent.Edit -> if (view.scan !is ScanResult.Code) {
                val manual = intent.text.take(2049)
                if (manual != view.manual) view = pairingInput(manual, view.scan)
            }
            PairingIntent.Scan -> if (canScan) view = PairingView(scanning = true)
            PairingIntent.Discard -> view = PairingView()
            is PairingIntent.Choose -> {
                val endpoint = view.endpoint ?: return
                if (endpoint.tailscale != null) {
                    view = PairingView(view.manual, view.scan, endpoint = endpoint.copy(route = intent.route))
                }
            }
            PairingIntent.Request -> if (shown.canRequest) {
                view = PairingView()
                request(shown.raw, shown.endpoint?.route ?: ConnectionRoute.LAN)
            }
        }
    }

    fun scanned(pending: PairingView, result: ScanResult) {
        if (closed || !pending.scanning || view !== pending) return
        val current = window()
        owner = current.takeIf { it.activation != null }
        view = when {
            current.revocation != revocation -> PairingView()
            current.activation == null && result is ScanResult.Code -> PairingView()
            else -> pairingInput(scan = result)
        }
    }

    // A delegated camera or permission sheet can pause the app. Only the outstanding scan crosses windows.
    fun syncWindow() {
        if (owner != null && owner != window() && !view.scanning) {
            owner = null
            view = PairingView()
        }
    }

    fun close() {
        closed = true
        view = PairingView()
    }
}
