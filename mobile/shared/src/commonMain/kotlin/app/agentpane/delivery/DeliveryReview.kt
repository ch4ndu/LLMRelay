package app.agentpane.delivery

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.encodeToJsonElement

@Serializable
internal enum class DeliveryAction(val expectedState: String) {
    @SerialName("push") PUSH("ready"),
    @SerialName("open") OPEN("pushed"),
    @SerialName("update") UPDATE("revised"),
    @SerialName("merge") MERGE("open"),
}

private val oid = Regex("[0-9a-f]{40}")
private val digest = Regex("[0-9a-f]{64}")
private val login = Regex("[A-Za-z0-9](?:[A-Za-z0-9-]{0,37}[A-Za-z0-9])?")
private val repositoryName = Regex("[A-Za-z0-9_.-]{1,100}")
private val taskBranch = Regex("agentpane/task-[0-9a-f]{20}")
private val snapshotId = Regex("[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}")
private val pullNumber = Regex("[1-9][0-9]*")

private fun validRepository(repository: String): Boolean {
    val name = repository.substringAfter('/', "")
    return login.matches(repository.substringBefore('/')) && repositoryName.matches(name) &&
        !name.startsWith('.') && !name.endsWith('.') && !name.endsWith(".git", ignoreCase = true)
}

private fun String.visible() = isNotBlank() && none {
    it.isISOControl() || it.category == CharCategory.FORMAT || it.category == CharCategory.LINE_SEPARATOR ||
        it.category == CharCategory.PARAGRAPH_SEPARATOR
}

private fun String.fileText() = all { it in ' '..'~' || it == '\n' || it == '\t' }

@Serializable
internal class DeliveryChange(val path: String, val before: Int?, val after: Int?) {
    init {
        require(path.all { it in ' '..'~' && it != '\\' && it != ':' })
        require(path.split('/').all { it.isNotBlank() && it == it.trim() && !it.startsWith('.') })
        require(before != after)
    }
}

@Serializable
internal class DeliveryCommit(
    val commit: String,
    val parent: String,
    val subject: String,
    val files: List<DeliveryChange>,
) {
    init {
        require(oid.matches(commit) && oid.matches(parent) && commit != parent)
        require(subject.visible() && files.isNotEmpty())
    }
}

@Serializable
internal class DeliveryReview(
    val version: Int,
    val repository: String,
    val visibility: String,
    val account: String,
    val branch: String,
    val target: String,
    val base: String,
    val targetHead: String,
    val head: String,
    val remoteHead: String?,
    val snapshot: String,
    val candidate: String,
    val title: String,
    val body: String,
    val pullUrl: String?,
    val method: String?,
    val checks: List<String>,
    val reviews: List<String>,
    val commits: List<DeliveryCommit>,
    val changes: List<DeliveryChange>,
    val state: String,
    val action: DeliveryAction,
    val proof: String,
    val bodies: List<String>,
    val attempt: String,
) {
    init {
        require(version == 1 && state == action.expectedState && digest.matches(proof))
        require(validRepository(repository) && visibility in setOf("public", "private", "internal"))
        require(login.matches(account) && taskBranch.matches(branch))
        require(snapshotId.matches(snapshot) && snapshot != "00000000-0000-0000-0000-000000000000")
        require(listOf(target, attempt).all { field ->
            field.isNotEmpty() && field.all { it in '!'..'~' }
        })
        require(branch != target && digest.matches(candidate))
        require(listOf(base, targetHead, head).all(oid::matches) && (remoteHead == null || oid.matches(remoteHead)))
        require(base == targetHead && base != head)
        require(title.visible() && body.all {
            it == '\n' || it == '\t' || (!it.isISOControl() && it.category != CharCategory.FORMAT)
        })
        require(checks.isNotEmpty() && checks.all { it.visible() } && reviews.isNotEmpty() && reviews.all { it.visible() })
        require(method == if (action == DeliveryAction.MERGE) "merge" else null)
        if (action == DeliveryAction.UPDATE || action == DeliveryAction.MERGE) {
            val prefix = "https://github.com/$repository/pull/"
            require(pullUrl != null && pullUrl.startsWith(prefix) && pullNumber.matches(pullUrl.removePrefix(prefix)))
        } else require(pullUrl == null)
        val start = when (action) {
            DeliveryAction.UPDATE -> {
                require(remoteHead != null && remoteHead != base)
                remoteHead
            }
            DeliveryAction.OPEN, DeliveryAction.MERGE -> {
                require(remoteHead == head)
                base
            }
            DeliveryAction.PUSH -> {
                require(remoteHead == null)
                base
            }
        }
        validateInventory(start)
    }

    private fun validateInventory(start: String) {
        require(commits.isNotEmpty() && changes.isNotEmpty())
        require(bodies.all { it.fileText() } && bodies.toSet().size == bodies.size)
        val inventory = buildJsonObject {
            put("changes", Json.encodeToJsonElement(changes))
            put("commits", Json.encodeToJsonElement(commits))
            put("bodies", Json.encodeToJsonElement(bodies))
        }
        require(inventory.toString().encodeToByteArray().size <= 32_768)

        val used = mutableSetOf<Int>()
        val paths = mutableSetOf<String>()
        fun validate(files: List<DeliveryChange>) {
            require(files.map { it.path }.toSet().size == files.size)
            for (file in files) {
                paths.add(file.path)
                for (index in listOfNotNull(file.before, file.after)) {
                    require(index in bodies.indices)
                    used.add(index)
                }
            }
        }
        validate(changes)
        val revisions = mutableSetOf(base, start)
        var parent = start
        val first = mutableMapOf<String, Int?>()
        val last = mutableMapOf<String, Int?>()
        for (entry in commits) {
            require(entry.parent == parent && revisions.add(entry.commit))
            parent = entry.commit
            validate(entry.files)
            for (file in entry.files) {
                if (file.path in last) require(last[file.path] == file.before)
                else first[file.path] = file.before
                last[file.path] = file.after
            }
        }
        require(parent == head && paths.size <= 16 && used.size == bodies.size)
        // An update can include effective changes from the already published prefix.
        for (file in changes) {
            if (file.path in last) require(file.after == last[file.path])
            if (action != DeliveryAction.UPDATE) require(file.path in first && file.before == first[file.path])
        }
        if (action != DeliveryAction.UPDATE) {
            require(changes.size == first.keys.count { first[it] != last[it] })
        }
    }
}
