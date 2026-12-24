package app.agentpane.mobile

import android.app.AlarmManager
import android.app.Application
import android.app.PendingIntent
import android.appwidget.AppWidgetManager
import android.appwidget.AppWidgetProvider
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.text.format.DateFormat
import android.widget.RemoteViews
import java.util.Date

internal const val OPEN_INBOX = "app.agentpane.mobile.OPEN_INBOX"
private const val EXPIRE = "app.agentpane.mobile.EXPIRE_INBOX"

class AgentPaneApplication : Application(), AndroidInboxHost {
    override fun inboxIntent(): PendingIntent = PendingIntent.getActivity(
        this, 0, Intent(this, MainActivity::class.java).setAction(OPEN_INBOX)
            .addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP),
        PendingIntent.FLAG_IMMUTABLE,
    )

    @Synchronized
    override fun widget(count: Int?, checked: Long) {
        val cache = getSharedPreferences("inbox-widget", MODE_PRIVATE)
        val edit = cache.edit().clear()
        if (count != null) edit.putInt("count", count).putLong("checked", checked)
        edit.apply()
        render()
    }

    @Synchronized
    fun render() {
        val manager = AppWidgetManager.getInstance(this)
        val ids = manager.getAppWidgetIds(ComponentName(this, AttentionWidget::class.java))
        val cache = getSharedPreferences("inbox-widget", MODE_PRIVATE)
        val checked = cache.getLong("checked", 0)
        val count = recentInboxCount(cache.getInt("count", -1), checked)
        val alarm = checkNotNull(getSystemService(AlarmManager::class.java))
        val expiry = PendingIntent.getBroadcast(
            this, 0, Intent(this, AttentionWidget::class.java).setAction(EXPIRE), PendingIntent.FLAG_IMMUTABLE,
        )
        if (count == null) cache.edit().clear().apply()
        if (count == null || ids.isEmpty()) alarm.cancel(expiry)
        else alarm.set(AlarmManager.RTC, inboxExpiry(checked), expiry)
        if (ids.isEmpty()) return
        val status = if (count == null) "Count unavailable" else {
            val time = DateFormat.getTimeFormat(this).format(Date(checked))
            "$count at $time"
        }
        val views = RemoteViews(packageName, R.layout.attention_widget)
        views.setTextViewText(R.id.status, status)
        views.setOnClickPendingIntent(R.id.inbox, inboxIntent())
        manager.updateAppWidget(ids, views)
    }
}

class AttentionWidget : AppWidgetProvider() {
    override fun onReceive(context: Context, intent: Intent) {
        when (intent.action) {
            EXPIRE, Intent.ACTION_TIME_CHANGED, Intent.ACTION_TIMEZONE_CHANGED,
            AppWidgetManager.ACTION_APPWIDGET_UPDATE, AppWidgetManager.ACTION_APPWIDGET_DISABLED ->
                (context.applicationContext as AgentPaneApplication).render()
            else -> super.onReceive(context, intent)
        }
    }
}
