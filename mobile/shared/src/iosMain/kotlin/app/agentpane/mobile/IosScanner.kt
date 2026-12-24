@file:OptIn(kotlinx.cinterop.ExperimentalForeignApi::class, kotlinx.cinterop.BetaInteropApi::class)

package app.agentpane.mobile

import kotlinx.cinterop.ObjCAction
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.withContext
import platform.AVFoundation.*
import platform.Foundation.NSNotificationCenter
import platform.Foundation.NSOperationQueue
import platform.Foundation.NSSelectorFromString
import platform.UIKit.*
import platform.darwin.dispatch_async
import platform.darwin.dispatch_get_main_queue
import platform.darwin.dispatch_queue_create
import kotlin.coroutines.resume

internal class IosScanner(private val foreground: StateFlow<Boolean>) : Scanner {
    private val scanning = Mutex()

    override suspend fun scan(): ScanResult = withContext(Dispatchers.Main.immediate) {
        if (!foreground.value || !scanning.tryLock()) return@withContext ScanResult.Cancelled
        val result = CompletableDeferred<ScanResult>()
        val center = NSNotificationCenter.defaultCenter
        val background = center.addObserverForName(
            UIApplicationDidEnterBackgroundNotification, null, NSOperationQueue.mainQueue,
        ) { result.complete(ScanResult.Cancelled) }
        var scanner: ScannerController? = null
        val setup = launch {
            if (!cameraAllowed()) {
                result.complete(ScanResult.Denied)
                return@launch
            }
            // The permission sheet can temporarily make the scene inactive.
            foreground.first { it }
            val capture = withContext(Dispatchers.Default) { configureCamera() }
            val presenter = UIApplication.sharedApplication.connectedScenes
                .filterIsInstance<UIWindowScene>()
                .firstOrNull { it.activationState == UISceneActivationStateForegroundActive }
                ?.keyWindow?.rootViewController
            if (result.isCompleted || !foreground.value) {
                result.complete(ScanResult.Cancelled)
            } else if (capture == null || presenter == null || presenter.presentedViewController != null) {
                result.complete(ScanResult.Unavailable)
            } else {
                val controller = ScannerController(capture, result, foreground)
                scanner = controller
                controller.modalPresentationStyle = UIModalPresentationFullScreen
                presenter.presentViewController(controller, animated = false, completion = null)
                foreground.first { !it }
                result.complete(ScanResult.Cancelled)
            }
        }
        try {
            result.await()
        } finally {
            result.cancel()
            setup.cancel()
            center.removeObserver(background)
            scanner?.close()
            scanning.unlock()
        }
    }

    private suspend fun cameraAllowed(): Boolean =
        when (AVCaptureDevice.authorizationStatusForMediaType(AVMediaTypeVideo)) {
            AVAuthorizationStatusAuthorized -> true
            AVAuthorizationStatusNotDetermined -> suspendCancellableCoroutine { permission ->
                AVCaptureDevice.requestAccessForMediaType(AVMediaTypeVideo) { granted ->
                    permission.resume(granted)
                }
            }
            else -> false
        }
}

private class Camera(val session: AVCaptureSession, val output: AVCaptureMetadataOutput)

private fun configureCamera(): Camera? {
    val device = AVCaptureDevice.defaultDeviceWithMediaType(AVMediaTypeVideo) ?: return null
    val input = AVCaptureDeviceInput.deviceInputWithDevice(device, error = null) ?: return null
    val session = AVCaptureSession()
    if (!session.canAddInput(input)) return null
    session.addInput(input)
    val output = AVCaptureMetadataOutput()
    if (!session.canAddOutput(output)) return null
    session.addOutput(output)
    val qr = AVMetadataObjectTypeQRCode ?: return null
    if (qr !in output.availableMetadataObjectTypes) return null
    output.metadataObjectTypes = listOf(qr)
    return Camera(session, output)
}

private class ScannerController(
    private val camera: Camera,
    private val result: CompletableDeferred<ScanResult>,
    private val foreground: StateFlow<Boolean>,
) : UIViewController(null, null), AVCaptureMetadataOutputObjectsDelegateProtocol {
    private val preview = AVCaptureVideoPreviewLayer(session = camera.session)
    private val captureQueue = dispatch_queue_create("app.agentpane.mobile.camera", null)
    private val observers = listOf(AVCaptureSessionRuntimeErrorNotification, AVCaptureSessionWasInterruptedNotification)
        .map { name ->
            NSNotificationCenter.defaultCenter.addObserverForName(name, camera.session, NSOperationQueue.mainQueue) {
                result.complete(ScanResult.Unavailable)
            }
        }

    override fun viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = UIColor.blackColor
        preview.videoGravity = AVLayerVideoGravityResizeAspectFill
        view.layer.addSublayer(preview)
        val cancel = UIButton()
        cancel.setTitle("Cancel scan", forState = UIControlStateNormal)
        cancel.backgroundColor = UIColor.blackColor
        cancel.titleLabel?.font = UIFont.preferredFontForTextStyle(UIFontTextStyleHeadline)
        cancel.titleLabel?.adjustsFontForContentSizeCategory = true
        cancel.addTarget(this, NSSelectorFromString("cancelScan"), UIControlEventTouchUpInside)
        cancel.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(cancel)
        NSLayoutConstraint.activateConstraints(
            listOf(
                cancel.centerXAnchor.constraintEqualToAnchor(view.centerXAnchor),
                cancel.bottomAnchor.constraintEqualToAnchor(view.safeAreaLayoutGuide.bottomAnchor, constant = -16.0),
                cancel.heightAnchor.constraintGreaterThanOrEqualToConstant(48.0),
                cancel.widthAnchor.constraintGreaterThanOrEqualToConstant(160.0),
            ),
        )
    }

    override fun viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        preview.frame = view.bounds
    }

    override fun viewDidAppear(animated: Boolean) {
        super.viewDidAppear(animated)
        if (result.isCompleted) return
        camera.output.setMetadataObjectsDelegate(this, queue = dispatch_get_main_queue())
        dispatch_async(captureQueue) {
            if (!result.isCompleted && foreground.value) {
                camera.session.startRunning()
            }
        }
    }

    override fun captureOutput(
        output: AVCaptureOutput,
        didOutputMetadataObjects: List<*>,
        fromConnection: AVCaptureConnection,
    ) {
        if (!foreground.value) return
        val text = didOutputMetadataObjects.filterIsInstance<AVMetadataMachineReadableCodeObject>()
            .firstOrNull()?.stringValue ?: return
        result.complete(ScanResult.Code(text))
    }

    @ObjCAction
    fun cancelScan() {
        result.complete(ScanResult.Cancelled)
    }

    override fun viewDidDisappear(animated: Boolean) {
        super.viewDidDisappear(animated)
        cancelScan()
    }

    fun close() {
        observers.forEach { NSNotificationCenter.defaultCenter.removeObserver(it) }
        camera.output.setMetadataObjectsDelegate(null, queue = null)
        dispatch_async(captureQueue) { camera.session.stopRunning() }
        if (presentingViewController != null && view.window != null) {
            dismissViewControllerAnimated(false, completion = null)
        }
    }
}
