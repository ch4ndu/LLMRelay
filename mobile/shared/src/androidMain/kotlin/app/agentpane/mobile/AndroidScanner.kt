package app.agentpane.mobile

import android.app.Activity
import android.app.Application
import android.os.Bundle
import com.google.mlkit.common.MlKitException
import com.google.mlkit.vision.barcode.common.Barcode
import com.google.mlkit.vision.codescanner.GmsBarcodeScannerOptions
import com.google.mlkit.vision.codescanner.GmsBarcodeScanning
import kotlin.coroutines.resume
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext

internal class AndroidScanner(
    private val activity: Activity,
    private val foreground: StateFlow<Boolean>,
) : Scanner {
    override suspend fun scan(): ScanResult = withContext(Dispatchers.Main.immediate) {
        if (!foreground.value || activity.isFinishing || activity.isDestroyed) {
            return@withContext ScanResult.Cancelled
        }
        val lifecycle = object : Application.ActivityLifecycleCallbacks {
            override fun onActivityDestroyed(owner: Activity) {
                if (owner === activity) this@withContext.cancel()
            }

            override fun onActivityCreated(owner: Activity, state: Bundle?) = Unit
            override fun onActivityStarted(owner: Activity) = Unit
            override fun onActivityResumed(owner: Activity) = Unit
            override fun onActivityPaused(owner: Activity) = Unit
            override fun onActivityStopped(owner: Activity) = Unit
            override fun onActivitySaveInstanceState(owner: Activity, state: Bundle) = Unit
        }
        activity.application.registerActivityLifecycleCallbacks(lifecycle)
        try {
            val result = startScan()
            // The delegated camera pauses MainActivity. Keep its result private until resume.
            if (activity.isFinishing || activity.isDestroyed) return@withContext ScanResult.Cancelled
            foreground.first { it }
            if (activity.isFinishing || activity.isDestroyed) ScanResult.Cancelled else result
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (failure: Exception) {
            scanFailure(failure)
        } finally {
            activity.application.unregisterActivityLifecycleCallbacks(lifecycle)
        }
    }

    private suspend fun startScan(): ScanResult = suspendCancellableCoroutine { continuation ->
        val options = GmsBarcodeScannerOptions.Builder().setBarcodeFormats(Barcode.FORMAT_QR_CODE).build()
        // Activity-scoped task listeners are removed when the camera stops the calling activity.
        GmsBarcodeScanning.getClient(activity, options).startScan().addOnCompleteListener { task ->
            if (!continuation.isActive) return@addOnCompleteListener
            val result = when {
                task.isCanceled -> ScanResult.Cancelled
                !task.isSuccessful -> scanFailure(task.exception)
                else -> task.result.rawValue?.let { ScanResult.Code(it) } ?: ScanResult.Unavailable
            }
            continuation.resume(result)
        }
    }
}

private fun scanFailure(failure: Exception?): ScanResult = when {
    failure is SecurityException -> ScanResult.Denied
    failure !is MlKitException -> ScanResult.Unavailable
    failure.errorCode == MlKitException.CODE_SCANNER_CAMERA_PERMISSION_NOT_GRANTED -> ScanResult.Denied
    failure.errorCode == MlKitException.CODE_SCANNER_CANCELLED -> ScanResult.Cancelled
    else -> ScanResult.Unavailable
}
