package app.agentpane.mobile

import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation

@Composable
internal fun PairingEntry(
    state: MobileState,
    scan: ScanResult?,
    scanning: Boolean,
    startScan: (() -> Unit)?,
    clearScan: () -> Unit,
) {
    val comparison = state.pending
    if (comparison != null) {
        Panel("Waiting for ${state.pendingAddress}") {
            Text(comparison, style = MaterialTheme.typography.displaySmall)
            Text("Compare these six digits with Mobile access on your Mac. Approve only if they match.")
            Caption("This phone checks for approval every five seconds.")
            OutlinedButton(onClick = state::cancelPairing, enabled = !state.busy) { Text("Cancel pairing") }
        }
        return
    }
    var manual by remember { mutableStateOf("") }
    val code = (scan as? ScanResult.Code)?.text
    Text("Pair with your Mac", style = MaterialTheme.typography.headlineMedium)
    Text("Open AgentPane settings on your Mac and select Mobile access. Create a pairing code.")
    if (startScan != null) {
        OutlinedButton(onClick = {
            manual = ""
            startScan()
        }, enabled = !scanning && !state.busy, modifier = Modifier.fillMaxWidth()) {
            Text(if (scanning) "Opening camera…" else "Scan QR code")
        }
    }
    when (scan) {
        is ScanResult.Code -> {
            Text("QR code scanned. Use only a code shown on your Mac.")
            TextButton(onClick = clearScan) { Text("Discard code") }
        }
        ScanResult.Cancelled -> Caption("Scan cancelled. Scan again or enter the code.")
        ScanResult.Denied -> Text("Camera access denied. Allow camera access in Settings or enter the code.")
        ScanResult.Unavailable -> Text("Camera unavailable. Enter the code instead.")
        null -> Unit
    }
    if (code == null) {
        OutlinedTextField(
            value = manual,
            onValueChange = { manual = it.take(2049) },
            label = { Text("Paste manual pairing code") },
            visualTransformation = PasswordVisualTransformation(),
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
            enabled = !state.busy && !scanning,
            isError = manual.length > 2048,
            maxLines = 3,
            modifier = Modifier.fillMaxWidth(),
        )
        if (manual.length > 2048) Text("Code too long. Copy a new code from your Mac.")
    }
    val raw = code ?: manual
    val endpoint = remember(raw) {
        try {
            parseOffer(raw).endpoint
        } catch (_: IllegalArgumentException) {
            null
        }
    }
    var route by remember(raw) { mutableStateOf(ConnectionRoute.LAN) }
    if (endpoint != null && endpoint.tailscale != null) {
        ConnectionChoice(endpoint.copy(route = route), !state.busy && !scanning) { route = it }
    } else {
        Caption("Join the same Wi-Fi as your Mac.")
    }
    Button(
        enabled = !state.busy && !scanning && (code != null || (manual.isNotBlank() && manual.length <= 2048)),
        onClick = {
            state.pair(raw, route)
            manual = ""
            clearScan()
        },
        modifier = Modifier.fillMaxWidth(),
    ) { Text("Request pairing") }
    Caption("Allow local network access when asked. Keep your Mac awake and this app open.")
}

@Composable
private fun ConnectionChoice(endpoint: Endpoint, enabled: Boolean, choose: (ConnectionRoute) -> Unit) {
    val tunnel = endpoint.tailscale ?: return
    Text("Wi-Fi · ${endpoint.lan}")
    Text("Tailscale · Mac ${tunnel.address} · Phone ${tunnel.phone}")
    Caption("Turn on Tailscale for remote access, including over cellular. On iPhone, disconnect the VPN to use Wi-Fi directly.")
    when (endpoint.route) {
        ConnectionRoute.LAN -> {
            Text("Selected Wi-Fi")
            OutlinedButton(enabled = enabled, onClick = { choose(ConnectionRoute.TAILSCALE) }) { Text("Use Tailscale") }
        }
        ConnectionRoute.TAILSCALE -> {
            Text("Selected Tailscale")
            OutlinedButton(enabled = enabled, onClick = { choose(ConnectionRoute.LAN) }) { Text("Use Wi-Fi") }
        }
    }
}

@Composable
internal fun Mac(state: MobileState, endpoint: Endpoint) {
    val epoch = state.epoch
    var forget by remember(endpoint) { mutableStateOf(false) }
    Panel("${endpoint.address} · Port ${endpoint.port}") {
        Text(if (state.online) "Connected" else "Connection unconfirmed")
        Caption("Keep your Mac awake. If the service restarts, pair again.")
        if (endpoint.tailscale != null) {
            Caption("Switching also changes the connection for alerts. Pending requests stay saved for status checks.")
            ConnectionChoice(endpoint, !state.busy) { state.switchRoute(endpoint, epoch, it) }
        } else Caption("Use the same Wi-Fi. To add Tailscale, change Mobile access on the Mac and pair again.")
        Button(onClick = state::refresh, enabled = !state.busy) { Text("Reconnect") }
    }
    state.snapshot?.let { snapshot ->
        Panel("Access on this phone") {
            Text(snapshot.features.joinToString(" · ") {
                when (it) {
                    Feature.MONITOR -> "Monitor"
                    Feature.GUIDANCE -> "Manager guidance"
                    Feature.PERMISSION -> "Tool decisions"
                }
            })
            for (project in snapshot.page.projects) Caption(project.title)
        }
    }
    Panel("Revoke or switch Macs") {
        Text("Open Mobile access on your Mac and revoke this phone. Forget this Mac here to pair with another.")
        Caption("Forgetting removes the credential only on this phone. Unresolved request IDs stay here.")
        if (forget) {
            Button(onClick = state::forget, enabled = !state.busy) { Text("Confirm forget") }
            TextButton(onClick = { forget = false }) { Text("Keep Mac") }
        } else OutlinedButton(onClick = { forget = true }) { Text("Forget Mac") }
    }
}

@Composable
internal fun Reminders(state: MobileState) {
    for (item in state.unresolved) {
        var confirm by remember(item, state.endpoint) { mutableStateOf(false) }
        Panel("${item.key.kind.label()} · Check outcome") {
            Text("Check this request on the original Mac before trying again. This phone will never resend it.")
            Caption("Task ${item.key.task.value} · Project ${item.key.project.value}")
            Caption("Mac ${item.host.instance} · Request ${item.key.operation}")
            if (state.canCheck(item)) {
                OutlinedButton(enabled = !state.busy, onClick = { state.check(item) }) {
                    Text("Check request status")
                }
            } else Caption("Original pairing unavailable. Check the Mac directly.")
            if (confirm) {
                Text("Remove the saved request ID? The phone will stop checking it.")
                Button(enabled = !state.busy, onClick = { state.acknowledge(item) }) { Text("Remove reminder") }
                TextButton(onClick = { confirm = false }) { Text("Keep checking") }
            } else TextButton(onClick = { confirm = true }) { Text("I checked on the Mac") }
        }
    }
}
