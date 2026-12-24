package app.agentpane.mobile

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

@Serializable
internal sealed interface DeliveryRequest {
    @Serializable @SerialName("preview")
    data object Preview : DeliveryRequest

    @Serializable @SerialName("confirm")
    data class Confirm(val step: DeliveryStep, val source: String, val proof: String) : DeliveryRequest
}

@Serializable
internal enum class DeliveryStep(val feature: CompanionFeature, val action: String, val effect: String) {
    @SerialName("branch")
    BRANCH(CompanionFeature.PUBLISH, "Create branch", "Create the task branch at the base commit. No files will change yet."),
    @SerialName("commit")
    COMMIT(CompanionFeature.PUBLISH, "Publish commit", "Send the files shown below to GitHub as one commit on the task branch."),
    @SerialName("pull")
    PULL(CompanionFeature.PUBLISH, "Open pull request", "Ask to merge the task branch into the target. This leaves both branches unchanged."),
    @SerialName("merge")
    MERGE(CompanionFeature.MERGE, "Merge pull request", "Merge this commit into the target branch on GitHub. This changes the shared project."),
}

@Serializable
internal data class DeliveryChange(val path: String, val before: String? = null, val after: String? = null) {
    init {
        require(path.isNotEmpty() && (before != null || after != null) && before != after)
    }
}

@Serializable
internal enum class PullState { OPEN, CLOSED, MERGED }

@Serializable
internal enum class DeliveryConflict { YES, NO, UNKNOWN }

@Serializable
internal data class DeliveryPull(
    val url: String,
    val state: PullState,
    val green: Boolean,
    val approved: Boolean,
    val clean: Boolean,
    val conflicts: DeliveryConflict,
) {
    val eligible get() = state == PullState.OPEN && green && approved && clean && conflicts == DeliveryConflict.NO
}

@Serializable
internal data class DeliveryReview(
    val repo: String,
    val account: String,
    val branch: String,
    val target: String,
    val base: String,
    val currentBase: String,
    val tree: String,
    val snapshot: String,
    val hash: String,
    val head: String,
    val title: String,
    val reviews: List<String>,
    val checks: List<String>,
    val changes: List<DeliveryChange>,
    val step: DeliveryStep,
    val source: String,
    val proof: String,
    val available: Boolean,
    val ready: Boolean,
    val pull: DeliveryPull? = null,
) {
    init {
        val oid = Regex("[0-9a-f]{40}")
        require(listOf(base, currentBase, tree).all(oid::matches))
        require(listOf(source, proof, hash).all { Regex("[0-9a-f]{64}").matches(it) })
        require(checks.size in 1..32 && reviews.size in 1..64 && changes.size in 1..16)
        require(changes.map { it.path }.distinct().size == changes.size)
        require(branch.startsWith("agentpane/") && target.isNotBlank() && account.isNotBlank())
        require((step == DeliveryStep.MERGE) == (pull != null))
        if (pull != null) {
            val prefix = "https://github.com/$repo/pull/"
            require(pull.url.startsWith(prefix) && pull.url.removePrefix(prefix).toLongOrNull()?.let { it > 0 } == true)
        }
        when (step) {
            DeliveryStep.BRANCH -> require(head.isEmpty())
            DeliveryStep.COMMIT -> require(head == base)
            DeliveryStep.PULL, DeliveryStep.MERGE -> require(oid.matches(head) && head != base)
        }
    }

    fun confirmation(feature: CompanionFeature): DeliveryRequest.Confirm? {
        if (!ready || !available || step.feature != feature || currentBase != base || pull?.eligible == false) return null
        return DeliveryRequest.Confirm(step, source, proof)
    }
}
