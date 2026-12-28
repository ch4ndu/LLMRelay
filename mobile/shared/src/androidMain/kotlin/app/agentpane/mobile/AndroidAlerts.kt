package app.agentpane.mobile

import android.Manifest
import android.app.Activity
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.job.JobInfo
import android.app.job.JobParameters
import android.app.job.JobScheduler
import android.app.job.JobService
import android.content.ComponentName
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import java.security.MessageDigest
import java.time.LocalTime
import kotlin.coroutines.resume
import kotlin.time.Duration.Companion.minutes
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellableContinuation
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

interface AndroidInboxHost {
    fun inboxIntent(): PendingIntent
    fun widget(count: Int?, checked: Long)
}

private const val CHANNEL = "inbox"
private const val REFRESH = 3701
private val refreshLock = Mutex()

fun recentInboxCount(count: Int, checked: Long) = inboxWidgetCount(count, checked, nowMillis())
fun inboxExpiry(checked: Long) = checked + INBOX_WIDGET_TTL_MS

fun AndroidPlatform.alertPermissionResult() = alerts.result()
fun AndroidPlatform.refreshAlerts() = alerts.start()
fun AndroidPlatform.stopAlertRefresh() = alerts.stop()

internal class AndroidAlerts(private val activity: Activity, private val ask: () -> Unit) : InboxNotifications {
    private val inbox = AndroidInbox(activity.applicationContext)
    private var prompt: CancellableContinuation<Boolean>? = null
    private var foreground: Job? = null

    fun start() {
        stop()
        foreground = CoroutineScope(Dispatchers.IO).launch { inbox.refresh() }
    }

    fun stop() {
        foreground?.cancel()
        foreground = null
    }

    override suspend fun permission(): InboxPermission {
        val permission = inbox.permission()
        if (permission != InboxPermission.ASK || Build.VERSION.SDK_INT < 33) return permission
        val asked = activity.getSharedPreferences("permissions", Context.MODE_PRIVATE).getBoolean(CHANNEL, false)
        return if (asked && !activity.shouldShowRequestPermissionRationale(Manifest.permission.POST_NOTIFICATIONS)) {
            InboxPermission.DENIED
        } else InboxPermission.ASK
    }

    override suspend fun enable(): Boolean {
        inbox.channel()
        if (Build.VERSION.SDK_INT >= 33 && inbox.permission() == InboxPermission.ASK) {
            if (prompt != null) return false
            return suspendCancellableCoroutine { continuation ->
                prompt = continuation
                try {
                    ask()
                } catch (failure: Exception) {
                    prompt = null
                    throw failure
                }
            }
        }
        return inbox.permission() == InboxPermission.ALLOWED
    }

    fun result() {
        activity.getSharedPreferences("permissions", Context.MODE_PRIVATE).edit().putBoolean(CHANNEL, true).apply()
        val pending = prompt
        prompt = null
        pending?.resume(inbox.permission() == InboxPermission.ALLOWED)
    }

    override suspend fun settingsChanged() {
        stop()
        val refresh = CoroutineScope(Dispatchers.IO).async { inbox.refresh() }
        foreground = refresh
        check(refresh.await())
    }

    override suspend fun clear() {
        stop()
        withContext(NonCancellable + Dispatchers.IO) {
            inbox.cancelJob()
            refreshLock.withLock { inbox.clear() }
        }
    }
}

class InboxRefreshService : JobService() {
    private var worker: Job? = null

    override fun onStartJob(params: JobParameters): Boolean {
        worker = CoroutineScope(Dispatchers.Main).launch {
            AndroidInbox(applicationContext).refresh()
            jobFinished(params, false)
        }
        return true
    }

    override fun onStopJob(params: JobParameters): Boolean {
        worker?.cancel()
        worker = null
        return false
    }

    override fun onDestroy() {
        worker?.cancel()
        super.onDestroy()
    }
}

private class AndroidInbox(private val context: Context) {
    private val host = context as AndroidInboxHost
    private val notifications = checkNotNull(context.getSystemService(NotificationManager::class.java))
    private val scheduler = checkNotNull(context.getSystemService(JobScheduler::class.java))
    private val cache by lazy { context.getSharedPreferences("inbox-episodes", Context.MODE_PRIVATE) }

    fun channel() {
        notifications.createNotificationChannel(
            NotificationChannel(CHANNEL, "Inbox", NotificationManager.IMPORTANCE_DEFAULT).apply {
                lockscreenVisibility = Notification.VISIBILITY_PRIVATE
            }
        )
    }

    fun permission(): InboxPermission = when {
        Build.VERSION.SDK_INT >= 33 &&
            context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED ->
            InboxPermission.ASK
        !notifications.areNotificationsEnabled() ||
            notifications.getNotificationChannel(CHANNEL)?.importance == NotificationManager.IMPORTANCE_NONE ->
            InboxPermission.DENIED
        else -> InboxPermission.ALLOWED
    }

    fun cancelJob() = scheduler.cancel(REFRESH)

    fun clear() {
        cancelJob()
        notifications.cancelAll()
        host.widget(null, 0)
        cache.edit().clear().commit()
    }

    suspend fun refresh(): Boolean = withContext(Dispatchers.IO) {
        refreshLock.withLock {
            try {
                withTimeoutOrNull(25.seconds) { reconcile(androidBackground(context)) } ?: false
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
            return reader.publishIfCurrent(expected) { clear() }
        }
        channel()
        val keys = subscriptions.associateBy { subscription ->
            val id = with(subscription) { listOf(this.host.instance, this.host.boot, grant.value, project.value, settings) }
            MessageDigest.getInstance("SHA-256").digest(id.joinToString("\u0000").encodeToByteArray()).toHexString()
        }
        var scheduled = false
        val prepared = reader.publishIfCurrent(expected) {
            val previous = cache.all.keys
            if (previous != keys.keys) {
                host.widget(null, 0)
                val edit = cache.edit()
                for (key in previous - keys.keys) {
                    notifications.cancel(key, REFRESH)
                    edit.remove(key)
                }
                for (key in keys.keys - previous) edit.putStringSet(key, emptySet())
                check(edit.commit())
            }
            scheduled = scheduler.getPendingJob(REFRESH) != null || scheduler.schedule(
                JobInfo.Builder(REFRESH, ComponentName(context, InboxRefreshService::class.java))
                    .setPeriodic(15.minutes.inWholeMilliseconds)
                    .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY)
                    .setPersisted(true)
                    .build()
            ) == JobScheduler.RESULT_SUCCESS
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
                        reader.publishIfCurrent(emptyList()) { clear() }
                    }
                    return false
                }
                complete = false
                continue
            }
            oldest = minOf(oldest, nowMillis())
            total += result.count
            val access = permission()
            val admitted = reader.publishIfCurrent(expected) {
                val time = LocalTime.now()
                val seen = cache.getStringSet(key, emptySet()).orEmpty()
                val next = result.presentation(
                    inboxSettings(subscription.settings), access, time.hour * 60 + time.minute, seen,
                )
                if (next.message != null) {
                    val notification = Notification.Builder(context, CHANNEL)
                        .setSmallIcon(android.R.drawable.ic_dialog_info)
                        .setContentTitle("Argus Prime")
                        .setContentText(next.message)
                        .setContentIntent(host.inboxIntent())
                        .setVisibility(Notification.VISIBILITY_PRIVATE)
                        .setAutoCancel(true)
                        .setTimeoutAfter(INBOX_WIDGET_TTL_MS)
                        .build()
                    notifications.notify(key, REFRESH, notification)
                } else if (result.count == 0 || !seen.all { it in next.seen }) {
                    notifications.cancel(key, REFRESH)
                }
                check(cache.edit().putStringSet(key, next.seen).commit())
            }
            if (!admitted) return false
        }
        if (!complete) return false
        return reader.publishIfCurrent(expected) {
            host.widget(inboxWidgetCount(total, oldest, nowMillis()), oldest)
        } && scheduled
    }
}
