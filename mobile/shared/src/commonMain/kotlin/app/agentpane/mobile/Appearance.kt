package app.agentpane.mobile

import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import kotlin.time.Duration
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

internal enum class Accent(val title: String) {
    JADE("Jade"), VERMILION("Vermilion"), PERIWINKLE("Periwinkle");

    val icon get() = "Switchboard$title"

    companion object {
        fun restored(value: String?) = entries.firstOrNull { it.title == value } ?: JADE
    }
}

internal interface PhoneAppearance {
    val iconNote: String
    val iconWaitHintAfter: Duration? get() = null
    suspend fun readAccent(): String?
    suspend fun saveAccent(accent: Accent)
    suspend fun launcher(): Launcher
    suspend fun applyIcon(accent: Accent, current: () -> Boolean): Boolean
    fun image(name: String): ImageBitmap?
}

internal data class Launcher(val active: Accent?, val supported: Boolean = true, val duplicates: Boolean = false) {
    fun pending(accent: Accent) = active != accent || duplicates

    inline fun request(accent: Accent, admitted: Boolean, current: () -> Boolean, submit: () -> Unit) {
        if (admitted && supported && pending(accent) && current()) submit()
    }
}

internal data class Artwork(val scope: ImageBitmap?, val lookout: ImageBitmap?)

internal enum class AppearanceProgress(val message: String) {
    READING("Checking appearance…"),
    SAVING("Saving color…"),
    CHANGING_ICON("Changing icon…"),
    WAITING_FOR_ICON(
        "Waiting for your iPhone to confirm the icon. If this takes too long, go to the Home Screen. " +
            "Reopen Argus Prime to check the icon.",
    ),
}

internal data class AppearanceView(
    val accent: Accent = Accent.JADE,
    val colorKnown: Boolean = true,
    val launcher: Launcher = Launcher(null),
    val progress: AppearanceProgress? = AppearanceProgress.READING,
    val error: String? = null,
) {
    val changingIcon get() = progress == AppearanceProgress.CHANGING_ICON || progress == AppearanceProgress.WAITING_FOR_ICON
    val pending get() = colorKnown && launcher.pending(accent)
}

internal class AppearanceSession(val window: AccessWindow)

internal sealed interface AppearanceIntent {
    class Select(val accent: Accent) : AppearanceIntent
    data object ApplyIcon : AppearanceIntent
    data object Close : AppearanceIntent
}

// Activity recreation can overlap a preference write or a launcher change from the prior window.
private val appearanceLock = Mutex()

internal class AppearanceState(
    private val native: PhoneAppearance,
    private val scope: CoroutineScope,
    private val window: () -> AccessWindow,
) {
    var view by mutableStateOf(AppearanceView())
        private set
    var dialog by mutableStateOf<AppearanceSession?>(null)
        private set
    private var loadedWindow: AccessWindow? = null
    private var iconWait: Job? = null
    private var images by mutableStateOf(emptyMap<Accent, Artwork>())
    val artwork get() = images[view.accent]
    val iconNote get() = native.iconNote

    suspend fun loadImages() {
        images = withContext(Dispatchers.Default) {
            fun load(name: String) = try {
                native.image(name)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                null
            }
            Accent.entries.associateWith { Artwork(load("ScopeDouble${it.title}"), load("Lookout${it.title}")) }
        }
    }

    fun reconcilingIcon(active: AccessWindow) =
        native.iconWaitHintAfter != null && view.changingIcon && loadedWindow != active

    suspend fun restore(active: AccessWindow) {
        if (active != window()) return
        if (view.changingIcon && loadedWindow == active) return
        // The callback wait holds appearanceLock. Only a new activation can take over without a callback.
        if (loadedWindow?.activation !== active.activation) iconWait?.cancel()
        if (dialog?.window != active) dialog = null
        if (!reconcilingIcon(active)) view = view.copy(progress = AppearanceProgress.READING)
        if (active.activation == null) return
        appearanceLock.withLock {
            if (active != window()) return
            val saved = try {
                AppearanceView(accent = Accent.restored(native.readAccent()))
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                view.copy(colorKnown = false, error = "Could not read the saved color. Choose a color to save it again.")
            }
            val launcher = readLauncher()
            if (active == window()) {
                loadedWindow = active
                view = saved.copy(launcher = launcher, progress = null)
            }
        }
    }

    private suspend fun readLauncher() = try {
        native.launcher()
    } catch (cancelled: CancellationException) {
        throw cancelled
    } catch (_: Exception) {
        Launcher(null)
    }

    fun open(active: AccessWindow) {
        if (active.activation != null && active == window() && dialog == null) dialog = AppearanceSession(active)
    }

    fun accept(session: AppearanceSession, shown: AppearanceView, intent: AppearanceIntent, eligible: () -> Boolean) {
        if (session !== dialog || session.window != window() || !scope.isActive) return
        val accent = when (intent) {
            is AppearanceIntent.Select -> intent.accent
            AppearanceIntent.ApplyIcon -> shown.accent
            AppearanceIntent.Close -> {
                if (!view.changingIcon) dialog = null
                return
            }
        }
        if (shown !== view || shown.progress != null || session.window != loadedWindow) return
        val admitted = eligible()
        if (intent == AppearanceIntent.ApplyIcon && (!admitted || !shown.pending || !shown.launcher.supported)) return
        if (intent is AppearanceIntent.Select && shown.colorKnown && accent == shown.accent) return
        view = shown.copy(progress = AppearanceProgress.SAVING, error = null)
        scope.launch(start = CoroutineStart.UNDISPATCHED) {
            appearanceLock.withLock {
                if (session.window != window()) return@withLock
                if (intent is AppearanceIntent.Select && !save(accent, session.window)) return@withLock
                if (session.window != window()) return@withLock
                view = view.copy(accent = accent, colorKnown = true, progress = null)
                val current = {
                    scope.isActive && session.window == window() && dialog === session &&
                        view.accent == accent && eligible()
                }
                view.launcher.request(accent, admitted, current) {
                    changeIcon(session, accent, current)
                }
            }
        }
    }

    private suspend fun save(accent: Accent, active: AccessWindow): Boolean = try {
        native.saveAccent(accent)
        true
    } catch (cancelled: CancellationException) {
        throw cancelled
    } catch (_: Exception) {
        if (active == window()) {
            view = view.copy(progress = null, error = "Could not save the color. The colors on this phone stayed the same. Try again.")
        }
        false
    }

    private suspend fun changeIcon(session: AppearanceSession, accent: Accent, current: () -> Boolean) {
        view = view.copy(progress = AppearanceProgress.CHANGING_ICON)
        val hint = native.iconWaitHintAfter?.let { after ->
            iconWait = currentCoroutineContext().job
            scope.launch(start = CoroutineStart.UNDISPATCHED) {
                delay(after)
                if (dialog === session && session.window == window()) {
                    view = view.copy(progress = AppearanceProgress.WAITING_FOR_ICON)
                }
            }
        }
        val accepted = try {
            native.applyIcon(accent, current)
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            false
        } finally {
            hint?.cancel()
            iconWait = null
        }
        if (session.window != window()) return
        val launcher = readLauncher()
        if (session.window != window() || dialog !== session || view.accent != accent) return
        view = view.copy(
            launcher = launcher, progress = null,
            error = if (!accepted && launcher.pending(accent)) "The phone did not confirm the icon change." else null,
        )
    }
}

private val day = lightColorScheme(
    surface = Color(0xFFF5F8FA), onSurface = Color(0xFF12263B),
    surfaceContainerHighest = Color.White, onSurfaceVariant = Color(0xFF46596B),
    tertiary = Color(0xFF805000), outline = Color(0xFF637889),
)
private val night = darkColorScheme(
    surface = Color(0xFF0D1826), onSurface = Color(0xFFE4EDF6),
    surfaceContainerHighest = Color(0xFF192A3C), onSurfaceVariant = Color(0xFFB0C2D2),
    tertiary = Color(0xFFFFCC73), outline = Color(0xFF8297A9),
)

private fun colors(dark: Boolean, primary: Color, onPrimary: Color, container: Color, onContainer: Color) =
    (if (dark) night else day).copy(
        primary = primary, onPrimary = onPrimary, surfaceTint = primary,
        primaryContainer = container, onPrimaryContainer = onContainer,
        secondary = primary, onSecondary = onPrimary,
        secondaryContainer = container, onSecondaryContainer = onContainer,
    )

private val lightColors = mapOf(
    Accent.JADE to colors(false, Color(0xFF00665B), Color.White, Color(0xFFCEF3ED), Color(0xFF004E48)),
    Accent.VERMILION to colors(false, Color(0xFF9C350D), Color.White, Color(0xFFFFE4D9), Color(0xFF682000)),
    Accent.PERIWINKLE to colors(false, Color(0xFF414BA6), Color.White, Color(0xFFE5E6FF), Color(0xFF252C77)),
)
private val darkColors = mapOf(
    Accent.JADE to colors(true, Color(0xFF36DCC1), Color(0xFF003730), Color(0xFF104039), Color(0xFFB0F3E6)),
    Accent.VERMILION to colors(true, Color(0xFFFF986E), Color(0xFF491600), Color(0xFF552915), Color(0xFFFFE0D3)),
    Accent.PERIWINKLE to colors(true, Color(0xFFADB4FF), Color(0xFF111E62), Color(0xFF30396E), Color(0xFFE2E4FF)),
)

internal fun Accent.colors(dark: Boolean) = (if (dark) darkColors else lightColors).getValue(this)

@Composable
internal fun Lookout(artwork: Artwork?) {
    artwork?.lookout?.let { Image(it, contentDescription = null, modifier = Modifier.size(64.dp)) }
}

@Composable
internal fun AppearanceDialog(view: AppearanceView, eligible: Boolean, iconNote: String, accept: (AppearanceIntent) -> Unit) {
    val progress = view.progress
    val enabled = progress == null
    val close = { accept(AppearanceIntent.Close) }
    AlertDialog(
        onDismissRequest = close,
        title = { Text("Appearance") },
        text = {
            if (progress == AppearanceProgress.WAITING_FOR_ICON) {
                Text(progress.message, Modifier.verticalScroll(rememberScrollState()))
            } else Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("Choose a color and app icon for this phone. Light and dark mode follow your phone.")
                Column(Modifier.selectableGroup()) {
                    for (accent in Accent.entries) {
                        val selected = view.colorKnown && accent == view.accent
                        Row(
                            Modifier.fillMaxWidth().heightIn(min = 48.dp).selectable(
                                selected = selected, enabled = enabled, role = Role.RadioButton,
                                onClick = { accept(AppearanceIntent.Select(accent)) },
                            ),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            RadioButton(selected = selected, enabled = enabled, onClick = null)
                            Box(Modifier.size(18.dp).background(accent.colors(isSystemInDarkTheme()).primary, CircleShape))
                            Text(
                                accent.title,
                                color = if (enabled) MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    }
                }
                view.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
                if (progress == null) IconStatus(view, eligible, accept) else Text(progress.message)
                if (view.launcher.supported) Caption(iconNote)
            }
        },
        confirmButton = {
            TextButton(enabled = !view.changingIcon, onClick = close, modifier = Modifier.heightIn(min = 48.dp)) {
                Text("Close")
            }
        },
    )
}

@Composable
private fun IconStatus(view: AppearanceView, eligible: Boolean, accept: (AppearanceIntent) -> Unit) {
    val launcher = view.launcher
    if (!launcher.supported) {
        Text("This phone does not support icon changes.")
        if (view.pending) Text("The colors use ${view.accent.title}. The app icon has not changed.")
        return
    }
    if (!view.pending) return
    Text(when {
        launcher.duplicates -> "More than one app icon is enabled. Apply the selected icon to keep only that one."
        launcher.active == null -> "Icon pending. The phone could not confirm the current icon."
        else -> "Icon pending. The app icon is still ${launcher.active.title}."
    })
    if (!eligible) {
        Text("Finish or clear your input. When the Mac tab or the empty pairing screen is idle, open Settings and choose Apply icon.")
    }
    Button(enabled = eligible, onClick = { accept(AppearanceIntent.ApplyIcon) }, modifier = Modifier.heightIn(min = 48.dp)) {
        Text("Apply icon")
    }
}
