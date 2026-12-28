@file:OptIn(kotlinx.cinterop.ExperimentalForeignApi::class)

package app.agentpane.mobile

import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.toComposeImageBitmap
import kotlin.time.Duration.Companion.seconds
import kotlinx.cinterop.readBytes
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.jetbrains.skia.Image
import platform.Foundation.*
import platform.UIKit.*

private const val ACCENT = "appearanceAccent"

internal class IosAppearance : PhoneAppearance {
    override val iconNote = "Your iPhone may show a notice when the icon changes."
    override val iconWaitHintAfter = 5.seconds

    private fun savedAccent(): String? {
        val domain = checkNotNull(NSBundle.mainBundle.bundleIdentifier)
        return NSUserDefaults.standardUserDefaults.persistentDomainForName(domain)?.get(ACCENT) as? String
    }

    override suspend fun readAccent() = withContext(Dispatchers.Default) { savedAccent() }

    override suspend fun saveAccent(accent: Accent) = withContext(Dispatchers.Default) {
        NSUserDefaults.standardUserDefaults.setObject(accent.title, forKey = ACCENT)
        check(savedAccent() == accent.title)
    }

    override fun image(name: String): ImageBitmap? {
        val path = NSBundle.mainBundle.pathForResource(name, ofType = "png") ?: return null
        val data = NSFileManager.defaultManager.contentsAtPath(path) ?: return null
        val bytes = data.bytes?.readBytes(data.length.toInt()) ?: return null
        return Image.makeFromEncoded(bytes).toComposeImageBitmap()
    }

    override suspend fun launcher() = withContext(Dispatchers.Main.immediate) {
        val app = UIApplication.sharedApplication
        val name = app.alternateIconName
        val active = if (name == null) Accent.JADE else Accent.entries.firstOrNull { it.icon == name }
        Launcher(active, supported = app.supportsAlternateIcons)
    }

    override suspend fun applyIcon(accent: Accent, current: () -> Boolean) = withContext(Dispatchers.Main.immediate) {
        val app = UIApplication.sharedApplication
        val active = app.connectedScenes.filterIsInstance<UIWindowScene>()
            .any { it.activationState == UISceneActivationStateForegroundActive }
        if (!active || !app.supportsAlternateIcons || !current()) return@withContext false
        val result = CompletableDeferred<Boolean>()
        app.setAlternateIconName(if (accent == Accent.JADE) null else accent.icon) { error ->
            result.complete(error == null)
        }
        result.await()
    }
}
