package app.agentpane.mobile

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

@Serializable
internal enum class ConversationMode {
    @SerialName("new") NEW,
    @SerialName("continue") CONTINUE,
}

@Serializable
internal enum class ConversationAvailability {
    @SerialName("ready") READY,
    @SerialName("busy") BUSY,
    @SerialName("recovery") RECOVERY,
    @SerialName("recoverable") RECOVERABLE,
    @SerialName("unavailable") UNAVAILABLE,
}

@Serializable
internal sealed interface ConversationRequest {
    @Serializable @SerialName("read")
    data object Read : ConversationRequest

    @Serializable @SerialName("send")
    class Send(
        val epoch: String,
        val revision: Int,
        val mode: ConversationMode,
        val message: String,
        val consent: Boolean,
        val profile: String,
        val acknowledge: String? = null,
    ) : ConversationRequest
}

internal fun String.validConversationText(limit: Int = 2048): Boolean =
    isNotBlank() && encodeToByteArray().size <= limit && none {
        (it.isISOControl() && it !in "\n\t\r") || it in '\u202a'..'\u202e' || it in '\u2066'..'\u2069'
    }

@Serializable
internal class ConversationTurn(val message: String, val reply: String) {
    init { require(message.validConversationText() && reply.validConversationText(8192)) }
}

@Serializable
internal data class ConversationProfile(val model: String, val effort: String, val id: String) {
    val supported get() = model == "claude-opus-5-6" && effort == "high" && id == "print-v1/$model/$effort"
}

@Serializable
internal class ConversationData(
    val availability: ConversationAvailability,
    val epoch: String,
    val revision: Int,
    val turns: List<ConversationTurn>,
    val interrupted: Boolean,
    val profile: ConversationProfile? = null,
    val recovery: String? = null,
) {
    init {
        require(availability != ConversationAvailability.RECOVERABLE || recovery != null)
        require(recovery == null || Regex("[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}").matches(recovery))
        require(turns.size <= 6)
        require(revision == 2 * turns.size + (if (interrupted) 1 else 0))
        if (turns.isEmpty() && !interrupted) {
            require(epoch == "00000000-0000-0000-0000-000000000000")
        } else {
            require(Regex("[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}").matches(epoch))
        }
    }

    val canContinue get() = recovery == null && !interrupted && turns.size in 1..5

    fun confirmed(mode: ConversationMode, message: String, acknowledged: String? = null): ConversationRequest.Send? {
        if (profile?.supported != true || !message.validConversationText() || recovery != acknowledged) return null
        val required = if (recovery == null) ConversationAvailability.READY else ConversationAvailability.RECOVERABLE
        if (availability != required) return null
        if (mode == ConversationMode.CONTINUE && !canContinue) return null
        return ConversationRequest.Send(epoch, revision, mode, message, true, profile.id, acknowledged)
    }
}
