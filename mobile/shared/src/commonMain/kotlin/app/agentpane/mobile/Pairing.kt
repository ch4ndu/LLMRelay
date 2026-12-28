package app.agentpane.mobile

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp

@Composable
internal fun PairingComparison(comparison: String, address: String?, busy: Boolean, cancel: () -> Unit) {
    Panel("Waiting for $address") {
        Text(comparison, style = MaterialTheme.typography.displaySmall)
        Text("Compare these six digits with Mobile access on your Mac. Approve only if they match.")
        Caption("This phone checks for approval every five seconds.")
        OutlinedButton(onClick = cancel, enabled = !busy) { Text("Cancel pairing") }
    }
}

@Composable
internal fun PairingEntry(
    view: PairingView,
    busy: Boolean,
    canScan: Boolean,
    artwork: Artwork?,
    accept: (PairingIntent) -> Unit,
) {
    val enabled = !busy && !view.scanning
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        Lookout(artwork)
        Text("Pair with your Mac", style = MaterialTheme.typography.headlineMedium)
    }
    Text("Open Settings in Argus Prime on your Mac. Select Mobile access. Create a pairing code.")
    if (canScan) {
        OutlinedButton(onClick = { accept(PairingIntent.Scan) }, enabled = enabled, modifier = Modifier.fillMaxWidth()) {
            Text(if (view.scanning) "Opening camera…" else "Scan QR code")
        }
    }
    when (view.scan) {
        is ScanResult.Code -> {
            Text("QR code scanned. Use only a code shown on your Mac.")
            TextButton(onClick = { accept(PairingIntent.Discard) }) { Text("Discard code") }
        }
        ScanResult.Cancelled -> Caption("Scan cancelled. Scan again or enter the code.")
        ScanResult.Denied -> Text("Camera access denied. Allow camera access in Settings or enter the code.")
        ScanResult.Unavailable -> Text("Camera unavailable. Enter the code instead.")
        null -> Unit
    }
    if (view.scan !is ScanResult.Code) {
        OutlinedTextField(
            value = view.manual,
            onValueChange = { accept(PairingIntent.Edit(it)) },
            label = { Text("Paste manual pairing code") },
            visualTransformation = PasswordVisualTransformation(),
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
            enabled = enabled,
            isError = view.tooLong,
            maxLines = 3,
            modifier = Modifier.fillMaxWidth(),
        )
        if (view.tooLong) Text("Code too long. Copy a new code from your Mac.")
    }
    val endpoint = view.endpoint
    if (endpoint?.tailscale != null) {
        ConnectionChoice(endpoint, enabled) { accept(PairingIntent.Choose(it)) }
    } else {
        Caption("Join the same Wi-Fi as your Mac.")
    }
    Button(
        enabled = !busy && view.canRequest,
        onClick = { accept(PairingIntent.Request) },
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
internal fun Mac(
    endpoint: Endpoint,
    epoch: Long,
    online: Boolean,
    busy: Boolean,
    features: Set<Feature>?,
    projects: List<Project>,
    forget: Boolean,
    accept: (MacIntent) -> Unit,
) {
    Panel("${endpoint.address} · Port ${endpoint.port}") {
        Text(if (online) "Connected" else "Connection unconfirmed")
        Caption("Keep your Mac awake. If the service restarts, pair again.")
        if (endpoint.tailscale != null) {
            Caption("Switching also changes the connection for alerts. Pending requests stay saved for status checks.")
            ConnectionChoice(endpoint, !busy) { accept(MacIntent.Switch(it, epoch)) }
        } else Caption("Use the same Wi-Fi. To add Tailscale, change Mobile access on the Mac and pair again.")
        Button(onClick = { accept(MacIntent.Reconnect) }, enabled = !busy) { Text("Reconnect") }
    }
    if (features != null) {
        Panel("Access on this phone") {
            Text(features.joinToString(" · ") {
                when (it) {
                    Feature.MONITOR -> "Monitor"
                    Feature.GUIDANCE -> "Manager guidance"
                    Feature.PERMISSION -> "Tool decisions"
                }
            })
            for (project in projects) Caption(project.title)
        }
    }
    val action = MacConfirmation.Forget
    Panel("Revoke or switch Macs") {
        Text("Open Mobile access on your Mac and revoke this phone. Forget this Mac here to pair with another.")
        Caption("Forgetting removes the credential only on this phone. Unresolved request IDs stay here.")
        if (forget) {
            Button(onClick = { accept(MacIntent.Confirm(action)) }, enabled = !busy) { Text("Confirm forget") }
            TextButton(onClick = { accept(MacIntent.Cancel(action)) }) { Text("Keep Mac") }
        } else OutlinedButton(onClick = { accept(MacIntent.Review(action)) }) { Text("Forget Mac") }
    }
}

@Composable
internal fun Renewal(busy: Boolean, confirm: Boolean, accept: (MacIntent) -> Unit) {
    val action = MacConfirmation.Renew
    Panel("Pair again after a restart") {
        Caption("Keep reviewed activity markers for the same Mac and project. This removes the current pairing, saved ideas and alert settings. Check earlier requests on the Mac.")
        if (confirm) {
            OutlinedButton(enabled = !busy, onClick = { accept(MacIntent.Confirm(action)) }) {
                Text("Remove pairing and keep markers")
            }
            TextButton(onClick = { accept(MacIntent.Cancel(action)) }) { Text("Cancel") }
        } else TextButton(enabled = !busy, onClick = { accept(MacIntent.Review(action)) }) { Text("Pair again") }
    }
}

@Composable
internal fun Reminder(
    item: Unresolved,
    canCheck: Boolean,
    busy: Boolean,
    confirm: Boolean,
    accept: (MacIntent) -> Unit,
) {
    val action = MacConfirmation.Remove(item)
    Panel("${item.key.kind.label()} · Check outcome") {
        Text("Check this request on the original Mac before trying again. This phone will never resend it.")
        Caption("Task ${item.key.task.value} · Project ${item.key.project.value}")
        Caption("Mac ${item.host.instance} · Request ${item.key.operation}")
        if (canCheck) {
            OutlinedButton(enabled = !busy, onClick = { accept(MacIntent.Check(item)) }) {
                Text("Check request status")
            }
        } else Caption("Original pairing unavailable. Check the Mac directly.")
        if (confirm) {
            Text("Remove the saved request ID? The phone will stop checking it.")
            Button(enabled = !busy, onClick = { accept(MacIntent.Confirm(action)) }) { Text("Remove reminder") }
            TextButton(onClick = { accept(MacIntent.Cancel(action)) }) { Text("Keep checking") }
        } else TextButton(onClick = { accept(MacIntent.Review(action)) }) { Text("I checked on the Mac") }
    }
}
