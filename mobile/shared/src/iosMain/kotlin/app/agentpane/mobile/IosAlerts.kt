@file:OptIn(kotlinx.cinterop.ExperimentalForeignApi::class, ExperimentalUnsignedTypes::class)

package app.agentpane.mobile

import kotlin.coroutines.resume
import kotlin.coroutines.suspendCoroutine
import kotlin.time.Duration.Companion.seconds
import kotlinx.cinterop.addressOf
import kotlinx.cinterop.usePinned
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.async
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import platform.CoreCrypto.CC_SHA256
import platform.Foundation.*

enum class IosPermission { UNKNOWN, ASK, ALLOWED, DENIED }

interface IosInboxHost {
    fun authorization(prompt: Boolean, reply: (IosPermission) -> Unit)
    fun schedule(): Boolean
    fun resetInbox()
    fun reconcile(keys: List<String>): Boolean
    fun episodes(key: String): List<String>?
    fun saveEpisodes(key: String, episodes: List<String>): Boolean
    fun post(key: String, message: String, reply: (Boolean) -> Unit)
    fun removeAlert(key: String)
    fun updateWidget(count: Int, checked: Long)
}

private fun AlertSubscription.cacheKey(): String {
    val fields = listOf(host.instance, host.boot, grant.value, project.value, settings)
    val data = fields.joinToString("\u0000").encodeToByteArray()
    val digest = UByteArray(32)
    data.usePinned { input ->
        digest.usePinned { output ->
            checkNotNull(CC_SHA256(input.addressOf(0), data.size.toUInt(), output.addressOf(0)))
        }
    }
    return digest.asByteArray().toHexString()
}

internal class IosAlerts(private val host: IosInboxHost) : InboxNotifications {
    private val lock = Mutex()
    private var foreground: Job? = null
    private var worker: Job? = null

    fun start() {
        stop()
        foreground = CoroutineScope(Dispatchers.Main).launch { refresh() }
    }

    fun stop() {
        foreground?.cancel()
        foreground = null
    }

    fun background(finished: (Boolean) -> Unit) {
        expire()
        worker = CoroutineScope(Dispatchers.Main.immediate).launch {
            var success = false
            try {
                success = refresh()
            } finally {
                finished(success)
            }
        }
    }

    fun expire() {
        worker?.cancel()
        worker = null
    }

    private suspend fun authorization(prompt: Boolean): InboxPermission {
        val status = suspendCancellableCoroutine<IosPermission> { continuation ->
            host.authorization(prompt) { continuation.resume(it) }
        }
        return when (status) {
            IosPermission.UNKNOWN -> InboxPermission.UNKNOWN
            IosPermission.ASK -> InboxPermission.ASK
            IosPermission.ALLOWED -> InboxPermission.ALLOWED
            IosPermission.DENIED -> InboxPermission.DENIED
        }
    }

    override suspend fun permission() = authorization(false)
    override suspend fun enable() = authorization(true) == InboxPermission.ALLOWED

    override suspend fun settingsChanged() {
        stop()
        val pending = CoroutineScope(Dispatchers.Main).async { refresh() }
        foreground = pending
        check(pending.await())
    }

    override suspend fun clear() {
        stop()
        expire()
        withContext(NonCancellable + Dispatchers.Default) { lock.withLock { host.resetInbox() } }
    }

    private suspend fun refresh(): Boolean = withContext(Dispatchers.Default) {
        lock.withLock {
            try {
                withTimeoutOrNull(22.seconds) { reconcile(iosBackground()) } ?: false
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                false
            }
        }
    }

    private suspend fun reconcile(reader: BackgroundReader): Boolean {
        val expected = reader.subscriptions()
        val subscriptions = expected.filter { inboxSettings(it.settings) != null }
        if (subscriptions.isEmpty()) {
            return reader.publishIfCurrent(expected) { host.resetInbox() }
        }
        val keys = subscriptions.associateBy { it.cacheKey() }
        var scheduled = false
        val prepared = reader.publishIfCurrent(expected) {
            scheduled = host.schedule()
            check(host.reconcile(keys.keys.toList()))
        }
        if (!prepared) return false
        var total = 0
        var oldest = Long.MAX_VALUE
        var complete = true
        for ((key, subscription) in keys) {
            val result = try {
                reader.inboxCount(subscription)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                if (failure is Rejected && failure.failure == Failure.REVOKED) {
                    withContext(NonCancellable) {
                        reader.publishIfCurrent(emptyList()) { host.resetInbox() }
                    }
                    return false
                }
                complete = false
                continue
            }
            oldest = minOf(oldest, nowMillis())
            total += result.count
            val seen = checkNotNull(host.episodes(key)).toSet()
            val access = permission()
            val admitted = reader.publishIfCurrent(expected) {
                val time = NSCalendar.currentCalendar.components(NSCalendarUnitHour or NSCalendarUnitMinute, NSDate())
                val next = result.presentation(
                    inboxSettings(subscription.settings), access, time.hour.toInt() * 60 + time.minute.toInt(), seen,
                )
                if (next.message != null) {
                    // Finish an admitted notification before releasing the lock to revocation.
                    val posted = suspendCoroutine<Boolean> { continuation ->
                        host.post(key, next.message) { continuation.resume(it) }
                    }
                    if (!posted) {
                        complete = false
                        return@publishIfCurrent
                    }
                } else if (result.count == 0 || !seen.all { it in next.seen }) {
                    host.removeAlert(key)
                }
                check(host.saveEpisodes(key, next.seen.toList()))
            }
            if (!admitted) return false
        }
        if (!complete) return false
        return reader.publishIfCurrent(expected) {
            val count = inboxWidgetCount(total, oldest, nowMillis())
            host.updateWidget(count ?: -1, oldest)
        } && scheduled
    }
}
