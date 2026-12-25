package app.agentpane.mobile

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.material3.Button
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp

@Composable
internal fun ConversationScreen(state: CompanionState) {
    if (!state.allows(CompanionFeature.CHAT) || state.route.target != CompanionTarget.Project) {
        Panel("Conversation unavailable") { Text("Reconnect and open a project with Claude conversation access.") }
        return
    }
    val requests = state.operations.filter { it.key.feature == CompanionFeature.CHAT }
    var draft by remember(state.binding) { mutableStateOf("") }
    var projection by remember(state.binding, requests) { mutableStateOf<Projection<ConversationData>?>(null) }
    var review by remember(state.binding, requests, projection) { mutableStateOf<ConversationMode?>(null) }
    var needsRead by remember(state.binding, requests) { mutableStateOf(true) }
    LaunchedEffect(state.binding, requests, needsRead, state.busy) {
        if (needsRead && state.online && !state.busy) {
            needsRead = false
            state.read<ConversationRequest, ConversationData>(CompanionFeature.CHAT, ConversationRequest.Read) {
                projection = it
            }
        }
    }
    val current = projection
    val mode = review
    LazyColumn(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        item("privacy") {
            Panel("Claude · Text only") {
                Text("Private to this pairing and project. AgentPane keeps up to six turns in memory. Earlier conversations cannot be recovered.")
                Caption("No task actions or task history. The Mac restricts file access but does not hide all your files. Leave out secrets.")
                OutlinedButton(enabled = state.online && !state.busy, onClick = {
                    review = null
                    projection = null
                    needsRead = true
                }) { Text("Refresh conversation") }
            }
        }
        items(requests.asReversed(), key = { it.key.operation }) { request ->
            Panel("Message request") {
                Text(request.label())
                Caption(request.key.operation)
                when (request.state) {
                    Outcome.REFUSED -> Caption("On the Mac, check your Claude Code sign-in and review limits in Settings → Chat and recordings.")
                    Outcome.UNCERTAIN -> Caption("Claude may have received the message. Check request status under Mac. Do not send it again.")
                    Outcome.PENDING -> Caption("The Mac is checking this turn. Closing this screen does not stop it.")
                    Outcome.APPLIED -> Caption("Claude replied. Only the current conversation is available.")
                }
                if (!request.unresolved) {
                    TextButton(enabled = !state.busy, onClick = { state.acknowledge(request) }) { Text("Dismiss") }
                }
            }
        }
        if (current == null) {
            item { Text(if (state.busy || needsRead) "Checking the Mac…" else "Conversation unavailable. Refresh to check the Mac.") }
            return@LazyColumn
        }
        val data = current.value
        item("history") {
            when {
                mode == ConversationMode.NEW -> Section("New conversation · No earlier messages will be sent")
                data.interrupted -> Text("The last response is missing. Check the request on the Mac before starting over.")
                data.turns.isEmpty() -> Text("No history here. Start a new conversation.")
                mode == ConversationMode.CONTINUE -> Section("Review all earlier messages to send again")
                !data.canContinue -> Text("Six turns reached. Start a new conversation to send another message.")
                else -> Section("Conversation · ${data.turns.size} of 6 turns")
            }
        }
        if (mode != ConversationMode.NEW) {
            itemsIndexed(data.turns, key = { index, _ -> "${data.epoch}-$index" }) { index, turn ->
                Panel("You · ${index + 1}") { Text(turn.message) }
                Panel("Claude") { Text(turn.reply) }
            }
        }
        item("compose") {
            when (data.availability) {
                ConversationAvailability.UNAVAILABLE -> Text("Chat needs an Apple silicon Mac with sandbox protection. On the Mac, check that Chat supports your Claude Code build and the current signed policy allows it. Then tap Refresh conversation.")
                ConversationAvailability.BUSY -> Text("Chat is full or the Mac is recovering. Check Chat on the Mac and refresh.")
                ConversationAvailability.READY -> if (mode == null) {
                    MessageDraft(draft, data.canContinue, state.canWrite, { draft = it }, { review = it })
                } else {
                    Panel("Review your message") {
                        Text(draft)
                        if (mode == ConversationMode.NEW) {
                            Text("Starting over replaces this conversation. Only this message goes to Claude.")
                        } else {
                            Text("This sends the ${data.turns.size} earlier turns above and this message to Claude.")
                        }
                        Text("The Mac uses a fresh Claude session. Its current account can change and cannot be verified. Provider charges and retention rules may apply.")
                        Caption("Use Close chat on the Mac to stop a running turn. Claude may already have received it.")
                        Button(enabled = state.canWrite, onClick = {
                            val send = data.confirmed(mode, draft)
                            if (send != null && review == mode && projection === current &&
                                state.submit<ConversationRequest>(current, send)) {
                                draft = ""
                                review = null
                                projection = null
                                needsRead = true
                            }
                        }) { Text(if (mode == ConversationMode.NEW) "Start new and send" else "Send all to Claude") }
                        TextButton(onClick = { review = null }) { Text("Back to draft") }
                    }
                }
            }
        }
    }
}

@Composable
private fun MessageDraft(
    draft: String,
    canContinue: Boolean,
    canWrite: Boolean,
    edit: (String) -> Unit,
    review: (ConversationMode) -> Unit,
) {
    var rejected by remember { mutableStateOf(false) }
    Panel("Message") {
        OutlinedTextField(
            value = draft,
            onValueChange = {
                rejected = it.length > 4096
                if (!rejected) edit(it)
            },
            modifier = Modifier.fillMaxWidth(),
            label = { Text("Ask Claude") },
            maxLines = 8,
        )
        val valid = !rejected && draft.validConversationText()
        Caption("${draft.encodeToByteArray().size} / 2048 bytes")
        if (rejected) Caption("That edit was too long. Enter a shorter message.")
        else if (!valid && draft.isNotEmpty()) Caption("Enter plain text within the limit. Remove hidden controls.")
        if (!canWrite) Caption("Wait for the Mac or check outstanding requests under Mac.")
        if (canContinue) {
            Button(enabled = valid && canWrite, onClick = { review(ConversationMode.CONTINUE) }) {
                Text("Review conversation and message")
            }
        }
        OutlinedButton(enabled = valid && canWrite, onClick = { review(ConversationMode.NEW) }) {
            Text("Review new conversation")
        }
    }
}
