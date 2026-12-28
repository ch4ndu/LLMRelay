package app.agentpane.mobile

import android.content.ComponentName
import android.content.Context
import android.content.pm.PackageManager
import android.content.pm.PackageManager.COMPONENT_ENABLED_STATE_DEFAULT
import android.content.pm.PackageManager.COMPONENT_ENABLED_STATE_DISABLED
import android.content.pm.PackageManager.COMPONENT_ENABLED_STATE_ENABLED
import android.content.pm.PackageManager.DONT_KILL_APP
import android.graphics.BitmapFactory
import android.os.Build
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

private const val ACCENT = "accent"

internal class AndroidAppearance(private val context: Context) : PhoneAppearance {
    private val preferences by lazy { context.getSharedPreferences("appearance", Context.MODE_PRIVATE) }
    private val aliases = Accent.entries.associateWith { ComponentName(context, "${context.packageName}.${it.icon}") }

    override val iconNote = "Your launcher may take time to update or tint the icon. You may need to pin the shortcut again."

    override suspend fun readAccent() = withContext(Dispatchers.IO) {
        preferences.all[ACCENT] as? String
    }

    override suspend fun saveAccent(accent: Accent): Unit = withContext(Dispatchers.IO) {
        val previous = preferences.all[ACCENT] as? String
        if (!preferences.edit().putString(ACCENT, accent.title).commit()) {
            // SharedPreferences updates its in-memory cache even when the disk write fails.
            preferences.edit().putString(ACCENT, previous).commit()
            error("Could not save appearance")
        }
    }

    override fun image(name: String): ImageBitmap? = context.assets.open("$name.png").use {
        BitmapFactory.decodeStream(it)?.asImageBitmap()
    }

    private fun enabled(accent: Accent) = when (context.packageManager.getComponentEnabledSetting(aliases.getValue(accent))) {
        COMPONENT_ENABLED_STATE_DEFAULT -> accent == Accent.JADE
        COMPONENT_ENABLED_STATE_ENABLED -> true
        else -> false
    }

    override suspend fun launcher() = withContext(Dispatchers.IO) {
        val active = Accent.entries.filter(::enabled)
        Launcher(active.singleOrNull(), duplicates = active.size > 1)
    }

    override suspend fun applyIcon(accent: Accent, current: () -> Boolean): Boolean = withContext(Dispatchers.IO) {
        val manager = context.packageManager
        if (Build.VERSION.SDK_INT >= 33) {
            val changes = aliases.map { (choice, component) ->
                val state = if (choice == accent) COMPONENT_ENABLED_STATE_ENABLED else COMPONENT_ENABLED_STATE_DISABLED
                PackageManager.ComponentEnabledSetting(component, state, DONT_KILL_APP)
            }
            if (!current()) return@withContext false
            manager.setComponentEnabledSettings(changes)
        } else {
            // An interruption may leave two aliases. Never retire the old launch path first.
            if (!enabled(accent)) {
                if (!current()) return@withContext false
                manager.setComponentEnabledSetting(aliases.getValue(accent), COMPONENT_ENABLED_STATE_ENABLED, DONT_KILL_APP)
            }
            if (!enabled(accent)) return@withContext false
            for ((choice, component) in aliases) {
                if (choice == accent || !enabled(choice)) continue
                if (!current()) return@withContext false
                manager.setComponentEnabledSetting(component, COMPONENT_ENABLED_STATE_DISABLED, DONT_KILL_APP)
            }
        }
        true
    }
}
