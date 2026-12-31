package link.socie.ime

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.app.AlertDialog
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.ColorStateList
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.ImageFormat
import android.graphics.Matrix
import android.graphics.Paint
import android.graphics.PorterDuff
import android.graphics.PorterDuffXfermode
import android.graphics.RectF
import android.graphics.SurfaceTexture
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.media.ImageReader
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import android.util.Log
import android.util.Size
import android.util.TypedValue
import android.view.Gravity
import android.view.Surface
import android.view.TextureView
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.math.abs
import kotlin.math.min
import link.socie.ime.p2p.NetProtocolV2Ui
import uniffi.ime_ffi.decodeQrLuma
import uniffi.ime_ffi.inspectPairingQrVersion

/**
 * Minimal Camera2 + `rqrr` grayscale QR scanner for `cnime://pair?v=3&pv=2...` pairing tickets
 * with zero-packet protocol version pre-check (`inspectPairingQrVersion`).
 * Zero dependency on Google Play Services / ML Kit.
 *
 * Selects a crisp ~720p YUV stream (capped at 1280x960) so dense v2 pairing QR tickets decode
 * reliably on desktop monitors while keeping decode latency well under 15 ms on ARM64.
 */
class QrScanActivity : Activity() {
    private lateinit var textureView: TextureView
    private var activeAlertDialog: AlertDialog? = null
    private val cameraStateLock = Any()
    private val imageReaderLock = Any()
    private var activeOpenToken = 0L
    private var cameraThread: HandlerThread? = null
    private var cameraHandler: Handler? = null
    private var cameraDevice: CameraDevice? = null
    private var captureSession: CameraCaptureSession? = null
    private var imageReader: ImageReader? = null
    private var previewSurface: Surface? = null
    private var cameraOpening = false
    private var sensorOrientation = 90
    private var scanWidth = DEFAULT_SCAN_W
    private var scanHeight = DEFAULT_SCAN_H
    @Volatile
    private var isResumed = false

    private val found = AtomicBoolean(false)
    private var lastDecodeElapsed = 0L

    private fun dp(v: Float): Int = (v * resources.displayMetrics.density + 0.5f).toInt()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        WindowCompat.setDecorFitsSystemWindows(window, false)
        window.attributes = window.attributes.apply {
            layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
        }
        @Suppress("DEPRECATION")
        window.statusBarColor = Color.TRANSPARENT
        @Suppress("DEPRECATION")
        window.navigationBarColor = Color.TRANSPARENT
        WindowCompat.getInsetsController(window, window.decorView).apply {
            isAppearanceLightStatusBars = false
            isAppearanceLightNavigationBars = false
        }

        textureView = TextureView(this)
        val pad = dp(16f)
        val baseBottomMargin = dp(28f)
        lateinit var banner: LinearLayout
        lateinit var bottomActions: LinearLayout

        val root = FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
            addView(textureView, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
            addView(ScanViewfinderView(this@QrScanActivity), FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))

            banner = LinearLayout(this@QrScanActivity).apply {
                orientation = LinearLayout.VERTICAL
                gravity = Gravity.CENTER_HORIZONTAL
                setPadding(pad, dp(22f), pad, dp(14f))
                addView(
                    TextView(this@QrScanActivity).apply {
                        text = "扫描电脑配对二维码"
                        setTextColor(Color.WHITE)
                        typeface = Typeface.DEFAULT_BOLD
                        setTextSize(TypedValue.COMPLEX_UNIT_DIP, 17f)
                        gravity = Gravity.CENTER
                    },
                )
                addView(
                    TextView(this@QrScanActivity).apply {
                        text = "对准电脑设置「多端协同与备份 → 配对新手机」二维码"
                        setTextColor(0xD9FFFFFF.toInt())
                        setTextSize(TypedValue.COMPLEX_UNIT_DIP, 13f)
                        gravity = Gravity.CENTER
                    },
                    LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { topMargin = dp(4f) },
                )
            }
            addView(banner, FrameLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT, Gravity.TOP))

            bottomActions = LinearLayout(this@QrScanActivity).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER
                addView(
                    scannerPill("取消", filled = false) {
                        setResult(RESULT_CANCELED)
                        finish()
                    },
                    LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { marginEnd = dp(12f) },
                )
                addView(
                    scannerPill("改用粘贴链接", filled = true) {
                        setResult(RESULT_FALLBACK_MANUAL)
                        finish()
                    },
                )
            }
            addView(
                bottomActions,
                FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL).apply {
                    bottomMargin = baseBottomMargin
                },
            )
        }

        ViewCompat.setOnApplyWindowInsetsListener(root) { _, insets ->
            val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
            banner.setPadding(pad + bars.left, dp(18f) + bars.top, pad + bars.right, dp(14f))
            val lp = bottomActions.layoutParams as FrameLayout.LayoutParams
            lp.bottomMargin = baseBottomMargin + bars.bottom
            bottomActions.layoutParams = lp
            insets
        }
        setContentView(root)
    }

    private fun scannerPill(label: String, filled: Boolean, onClick: () -> Unit): TextView {
        val bg = GradientDrawable().apply {
            setColor(if (filled) 0xFFE06A45.toInt() else 0xA6181A20.toInt())
            cornerRadius = dp(20f).toFloat()
            if (!filled) setStroke(dp(1f), 0x66FFFFFF)
        }
        val mask = GradientDrawable().apply {
            setColor(Color.WHITE)
            cornerRadius = dp(20f).toFloat()
        }
        return TextView(this).apply {
            text = label
            setTextColor(Color.WHITE)
            typeface = Typeface.DEFAULT_BOLD
            setTextSize(TypedValue.COMPLEX_UNIT_DIP, 13.5f)
            gravity = Gravity.CENTER
            minHeight = dp(40f)
            setPadding(dp(18f), dp(8f), dp(18f), dp(8f))
            background = RippleDrawable(ColorStateList.valueOf(0x33FFFFFF), bg, mask)
            isClickable = true
            isFocusable = true
            setOnClickListener { onClick() }
        }
    }

    override fun onResume() {
        super.onResume()
        synchronized(cameraStateLock) {
            isResumed = true
        }
        if (checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(arrayOf(Manifest.permission.CAMERA), REQ_CAMERA_PERM)
            return
        }
        if (textureView.isAvailable) {
            openCamera()
        } else {
            textureView.surfaceTextureListener = surfaceListener
        }
    }

    override fun onPause() {
        textureView.surfaceTextureListener = null
        activeAlertDialog?.let { dlg ->
            runCatching { dlg.dismiss() }
            activeAlertDialog = null
        }
        closeCameraAsync()
        super.onPause()
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray,
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode == REQ_CAMERA_PERM && grantResults.firstOrNull() != PackageManager.PERMISSION_GRANTED) {
            Toast.makeText(this, "未授予相机权限，可使用「粘贴链接」配对", Toast.LENGTH_LONG).show()
            setResult(RESULT_FALLBACK_MANUAL)
            finish()
        }
    }

    private val surfaceListener = object : TextureView.SurfaceTextureListener {
        override fun onSurfaceTextureAvailable(surface: SurfaceTexture, width: Int, height: Int) {
            if (isResumed) openCamera()
        }

        override fun onSurfaceTextureSizeChanged(surface: SurfaceTexture, width: Int, height: Int) {
            configureTransform(width, height, sensorOrientation)
        }

        override fun onSurfaceTextureDestroyed(surface: SurfaceTexture): Boolean = true

        override fun onSurfaceTextureUpdated(surface: SurfaceTexture) {}
    }

    @SuppressLint("MissingPermission")
    private fun openCamera() {
        val canStart = synchronized(cameraStateLock) {
            isResumed && cameraDevice == null && !cameraOpening
        }
        if (!canStart) return

        val manager = getSystemService(Context.CAMERA_SERVICE) as CameraManager
        val cameraId = selectCamera(manager) ?: run {
            Toast.makeText(this, "未检测到可用摄像头", Toast.LENGTH_SHORT).show()
            finish()
            return
        }
        val chars = runCatching { manager.getCameraCharacteristics(cameraId) }.getOrElse { err ->
            Log.w(TAG, "getCameraCharacteristics failed for $cameraId", err)
            Toast.makeText(this, "无法启动相机", Toast.LENGTH_SHORT).show()
            finish()
            return
        }
        val orientation = chars.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 90
        sensorOrientation = orientation
        val chosen = chooseScanSize(chars)
        scanWidth = chosen.width
        scanHeight = chosen.height
        configureTransform(textureView.width, textureView.height, orientation)

        val openThread: HandlerThread
        val openHandler: Handler
        val token: Long
        synchronized(cameraStateLock) {
            if (!isResumed || cameraDevice != null || cameraOpening) return
            activeOpenToken += 1L
            token = activeOpenToken
            openThread = HandlerThread("cnime-qr-cam-$token").apply { start() }
            openHandler = Handler(openThread.looper)
            cameraOpening = true
            cameraThread = openThread
            cameraHandler = openHandler
        }

        runCatching {
            manager.openCamera(
                cameraId,
                object : CameraDevice.StateCallback() {
                    override fun onOpened(camera: CameraDevice) {
                        val shouldUse = synchronized(cameraStateLock) {
                            val current = token == activeOpenToken && isResumed
                            if (current) {
                                cameraOpening = false
                                cameraDevice = camera
                                true
                            } else {
                                if (token == activeOpenToken) {
                                    cameraOpening = false
                                }
                                false
                            }
                        }
                        if (!shouldUse) {
                            try {
                                runCatching { camera.close() }
                            } finally {
                                runCatching { openThread.quitSafely() }
                            }
                            return
                        }
                        runCatching { createPreviewSession(camera, token, openThread, openHandler) }.onFailure { err ->
                            Log.w(TAG, "createPreviewSession failed", err)
                            val wasCurrent = synchronized(cameraStateLock) { token == activeOpenToken && isResumed }
                            detachAndCloseForToken(token, fallbackDevice = camera, fallbackThread = openThread)
                            if (wasCurrent) {
                                runOnUiThread {
                                    if (!isFinishing && !isDestroyed) {
                                        Toast.makeText(this@QrScanActivity, "相机预览启动失败", Toast.LENGTH_SHORT).show()
                                        finish()
                                    }
                                }
                            }
                        }
                    }

                    override fun onDisconnected(camera: CameraDevice) {
                        detachAndCloseForToken(token, fallbackDevice = camera, fallbackThread = openThread)
                    }

                    override fun onError(camera: CameraDevice, error: Int) {
                        val wasCurrent = synchronized(cameraStateLock) { token == activeOpenToken && isResumed }
                        detachAndCloseForToken(token, fallbackDevice = camera, fallbackThread = openThread)
                        if (wasCurrent) {
                            runOnUiThread {
                                if (!isFinishing && !isDestroyed) {
                                    Toast.makeText(this@QrScanActivity, "相机打开失败（$error）", Toast.LENGTH_SHORT).show()
                                    finish()
                                }
                            }
                        }
                    }
                },
                openHandler,
            )
        }.onFailure {
            synchronized(cameraStateLock) {
                if (token == activeOpenToken) {
                    cameraOpening = false
                    if (cameraThread === openThread) {
                        cameraThread = null
                        cameraHandler = null
                    }
                }
            }
            runCatching { openThread.quitSafely() }
            Log.w(TAG, "openCamera failed", it)
            Toast.makeText(this, "无法启动相机", Toast.LENGTH_SHORT).show()
            finish()
        }
    }

    private fun selectCamera(manager: CameraManager): String? {
        val ids = runCatching { manager.cameraIdList }.getOrNull() ?: return null
        var fallbackId: String? = null
        for (id in ids) {
            val charsResult = runCatching {
                manager.getCameraCharacteristics(id)
            }.onFailure { err ->
                Log.w(TAG, "getCameraCharacteristics failed for camera $id", err)
            }
            val chars = charsResult.getOrNull() ?: continue
            if (fallbackId == null) fallbackId = id
            val facing = chars.get(CameraCharacteristics.LENS_FACING)
            if (facing == CameraCharacteristics.LENS_FACING_BACK) return id
        }
        return fallbackId
    }

    private fun chooseScanSize(chars: CameraCharacteristics): Size {
        val map = chars.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP) ?: return Size(DEFAULT_SCAN_W, DEFAULT_SCAN_H)
        val yuvSizes = map.getOutputSizes(ImageFormat.YUV_420_888)?.toList().orEmpty()
        val previewSizes = map.getOutputSizes(SurfaceTexture::class.java)?.toSet().orEmpty()
        val common = yuvSizes.filter { it in previewSizes }.ifEmpty { yuvSizes }
        val candidates = common.filter { it.width in 640..MAX_SCAN_W && it.height in 480..MAX_SCAN_H }
        return candidates.minByOrNull { size ->
            abs(size.width - TARGET_SCAN_W) + abs(size.height - TARGET_SCAN_H)
        } ?: Size(DEFAULT_SCAN_W, DEFAULT_SCAN_H)
    }

    private fun createPreviewSession(
        camera: CameraDevice,
        token: Long,
        openThread: HandlerThread,
        handler: Handler,
    ) {
        val texture = textureView.surfaceTexture ?: return
        texture.setDefaultBufferSize(scanWidth, scanHeight)
        val surface = Surface(texture)

        val reader = try {
            ImageReader.newInstance(scanWidth, scanHeight, ImageFormat.YUV_420_888, 2)
        } catch (t: Throwable) {
            runCatching { surface.release() }
            throw t
        }
        reader.setOnImageAvailableListener({ r ->
            var frameWidth = 0
            var frameHeight = 0
            var rowStride = 0
            var pixelStride = 0
            var yBytes: ByteArray? = null

            synchronized(imageReaderLock) {
                val active = synchronized(cameraStateLock) {
                    token == activeOpenToken && isResumed && imageReader === r
                }
                if (!active || found.get()) return@setOnImageAvailableListener
                val image = runCatching { r.acquireLatestImage() }.getOrNull() ?: return@setOnImageAvailableListener
                try {
                    val now = SystemClock.elapsedRealtime()
                    if (now - lastDecodeElapsed < DECODE_INTERVAL_MS) return@setOnImageAvailableListener
                    lastDecodeElapsed = now

                    val yPlane = image.planes[0]
                    val buf = yPlane.buffer
                    val copied = ByteArray(buf.remaining())
                    buf.get(copied)
                    frameWidth = image.width
                    frameHeight = image.height
                    rowStride = yPlane.rowStride
                    pixelStride = yPlane.pixelStride
                    yBytes = copied
                } catch (t: Throwable) {
                    Log.w(TAG, "qr frame capture error", t)
                } finally {
                    runCatching { image.close() }
                }
            }

            val bytes = yBytes ?: return@setOnImageAvailableListener
            val stillActive = synchronized(cameraStateLock) { token == activeOpenToken && isResumed }
            if (!stillActive || found.get()) return@setOnImageAvailableListener
            runCatching {
                val decoded = decodeQrLuma(
                    frameWidth.toUInt(),
                    frameHeight.toUInt(),
                    rowStride.toUInt(),
                    pixelStride.toUInt(),
                    bytes,
                )
                if (decoded != null && decoded.startsWith("cnime://pair?") && found.compareAndSet(false, true)) {
                    val decision = NetProtocolV2Ui.evaluatePairingQrVersion(
                        inspectPairingQrVersion(decoded),
                    )
                    runOnUiThread {
                        if (isFinishing || isDestroyed) return@runOnUiThread
                        if (decision.allowed) {
                            setResult(RESULT_OK, Intent().putExtra(EXTRA_PAIRING_URI, decoded))
                            finish()
                        } else {
                            showVersionBlockedDialog(decision)
                        }
                    }
                }
            }.onFailure { err ->
                Log.w(TAG, "qr decode error", err)
            }
        }, handler)

        var staleSurface: Surface? = null
        var staleReader: ImageReader? = null
        var keep = false
        synchronized(cameraStateLock) {
            if (token != activeOpenToken || !isResumed || cameraDevice !== camera || cameraThread !== openThread) {
                staleSurface = surface
                staleReader = reader
            } else {
                staleSurface = previewSurface
                staleReader = imageReader
                previewSurface = surface
                imageReader = reader
                keep = true
            }
        }
        staleReader?.let { readerToClose ->
            synchronized(imageReaderLock) {
                runCatching { readerToClose.setOnImageAvailableListener(null, null) }
                runCatching { readerToClose.close() }
            }
        }
        staleSurface?.let { runCatching { it.release() } }
        if (!keep) return

        val req = camera.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW).apply {
            addTarget(surface)
            addTarget(reader.surface)
            set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE)
        }
        @Suppress("DEPRECATION")
        camera.createCaptureSession(
            listOf(surface, reader.surface),
            object : CameraCaptureSession.StateCallback() {
                override fun onConfigured(session: CameraCaptureSession) {
                    val active = synchronized(cameraStateLock) {
                        if (token != activeOpenToken || !isResumed || cameraDevice !== camera) {
                            false
                        } else {
                            captureSession = session
                            true
                        }
                    }
                    if (!active) {
                        runCatching { session.close() }
                        return
                    }
                    runCatching { session.setRepeatingRequest(req.build(), null, handler) }
                }

                override fun onConfigureFailed(session: CameraCaptureSession) {
                    runCatching { session.close() }
                    val wasCurrent = synchronized(cameraStateLock) { token == activeOpenToken && isResumed }
                    detachAndCloseForToken(token, fallbackDevice = camera, fallbackThread = openThread)
                    if (wasCurrent) {
                        runOnUiThread {
                            if (!isFinishing && !isDestroyed) {
                                Toast.makeText(this@QrScanActivity, "相机预览配置失败", Toast.LENGTH_SHORT).show()
                                finish()
                            }
                        }
                    }
                }
            },
            handler,
        )
    }

    private fun showVersionBlockedDialog(decision: NetProtocolV2Ui.PairingQrPrecheckDecision) {
        activeAlertDialog?.let { runCatching { it.dismiss() } }
        val dlg = AlertDialog.Builder(this)
            .setTitle(decision.title)
            .setMessage(decision.message)
            .setCancelable(true)
            .setPositiveButton("重新扫码") { _, _ ->
                activeAlertDialog = null
                found.set(false)
            }
            .setNegativeButton("关闭") { _, _ ->
                activeAlertDialog = null
                setResult(RESULT_CANCELED)
                finish()
            }
            .setOnCancelListener {
                activeAlertDialog = null
                found.set(false)
            }
            .create()
        dlg.window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        activeAlertDialog = dlg
        dlg.show()
    }

    private fun configureTransform(viewWidth: Int, viewHeight: Int, orientation: Int = sensorOrientation) {
        if (viewWidth <= 0 || viewHeight <= 0) return
        val rotated = orientation == 90 || orientation == 270
        val bufAspect = if (rotated) scanHeight.toFloat() / scanWidth.toFloat() else scanWidth.toFloat() / scanHeight.toFloat()
        val viewAspect = viewWidth.toFloat() / viewHeight.toFloat()
        val scaleX: Float
        val scaleY: Float
        if (bufAspect > viewAspect) {
            scaleX = bufAspect / viewAspect
            scaleY = 1f
        } else {
            scaleX = 1f
            scaleY = viewAspect / bufAspect
        }
        val matrix = Matrix()
        matrix.setScale(scaleX, scaleY, viewWidth / 2f, viewHeight / 2f)
        textureView.setTransform(matrix)
    }

    private fun closeResources(
        session: CameraCaptureSession?,
        device: CameraDevice?,
        reader: ImageReader?,
        surface: Surface?,
        threadToQuit: HandlerThread?,
    ) {
        runCatching { session?.stopRepeating() }
        runCatching { session?.close() }
        runCatching { device?.close() }
        if (reader != null) {
            synchronized(imageReaderLock) {
                runCatching { reader.setOnImageAvailableListener(null, null) }
                runCatching { reader.close() }
            }
        }
        runCatching { surface?.release() }
        runCatching { threadToQuit?.quitSafely() }
    }

    /**
     * Runs on the per-open camera thread when `createPreviewSession`, `onDisconnected`,
     * `onError`, or `onConfigureFailed` tears down that specific open generation.
     */
    private fun detachAndCloseForToken(
        token: Long,
        fallbackDevice: CameraDevice,
        fallbackThread: HandlerThread,
    ) {
        val oldSession: CameraCaptureSession?
        val oldDevice: CameraDevice?
        val oldReader: ImageReader?
        val oldSurface: Surface?
        val oldThread: HandlerThread?
        synchronized(cameraStateLock) {
            if (token == activeOpenToken) {
                cameraOpening = false
                activeOpenToken += 1L
                oldSession = captureSession
                captureSession = null
                oldDevice = cameraDevice ?: fallbackDevice
                cameraDevice = null
                oldReader = imageReader
                imageReader = null
                oldSurface = previewSurface
                previewSurface = null
                oldThread = cameraThread ?: fallbackThread
                cameraThread = null
                cameraHandler = null
            } else {
                oldSession = null
                oldDevice = fallbackDevice
                oldReader = null
                oldSurface = null
                oldThread = fallbackThread
            }
        }
        closeResources(oldSession, oldDevice, oldReader, oldSurface, oldThread)
    }

    /**
     * Non-blocking main-thread teardown for `onPause()`:
     * - Invalidates [activeOpenToken] and marks `isResumed = false` immediately.
     * - If `openCamera()` is still in flight (`wasOpening && oldDevice == null`), keeps that
     *   open's dedicated [HandlerThread] alive so the late `onOpened`/`onDisconnected`/`onError`
     *   callback closes the [CameraDevice] and quits the thread cleanly without leaking.
     * - Otherwise posts asynchronous resource teardown + `quitSafely()` onto the dedicated thread
     *   (with daemon-thread fallback), guaranteeing 0 ms main-thread blocking.
     */
    private fun closeCameraAsync() {
        val wasOpening: Boolean
        val oldSession: CameraCaptureSession?
        val oldDevice: CameraDevice?
        val oldReader: ImageReader?
        val oldSurface: Surface?
        val oldThread: HandlerThread?
        val oldHandler: Handler?
        synchronized(cameraStateLock) {
            isResumed = false
            activeOpenToken += 1L
            wasOpening = cameraOpening
            cameraOpening = false
            oldSession = captureSession
            captureSession = null
            oldDevice = cameraDevice
            cameraDevice = null
            oldReader = imageReader
            imageReader = null
            oldSurface = previewSurface
            previewSurface = null
            oldThread = cameraThread
            cameraThread = null
            oldHandler = cameraHandler
            cameraHandler = null
        }

        // In-flight openCamera(): never quit oldThread prematurely — its StateCallback will close & quit.
        if (wasOpening && oldDevice == null) {
            if (oldSession != null || oldReader != null || oldSurface != null) {
                val cleanup = Runnable {
                    closeResources(oldSession, null, oldReader, oldSurface, threadToQuit = null)
                }
                if (oldHandler?.post(cleanup) != true) {
                    Thread(cleanup, "cnime-qr-close").apply {
                        isDaemon = true
                        start()
                    }
                }
            }
            return
        }

        if (oldSession == null && oldDevice == null && oldReader == null && oldSurface == null && oldThread == null) {
            return
        }
        val cleanup = Runnable {
            closeResources(oldSession, oldDevice, oldReader, oldSurface, oldThread)
        }
        if (oldHandler?.post(cleanup) != true) {
            Thread(cleanup, "cnime-qr-close").apply {
                isDaemon = true
                start()
            }
        }
    }

    /** Translucent scrim with a centered rounded viewfinder window and terracotta corner brackets. */
    private class ScanViewfinderView(context: Context) : View(context) {
        private val density = resources.displayMetrics.density
        private fun dp(v: Float) = v * density
        private val scrimPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = 0x8C000000.toInt() }
        private val clearPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            xfermode = PorterDuffXfermode(PorterDuff.Mode.CLEAR)
        }
        private val borderPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.STROKE
            strokeWidth = dp(1.2f)
            color = 0x55FFFFFF
        }
        private val cornerPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.STROKE
            strokeWidth = dp(3.5f)
            strokeCap = Paint.Cap.ROUND
            color = 0xFFE06A45.toInt()
        }
        private val box = RectF()

        init {
            setLayerType(LAYER_TYPE_SOFTWARE, null)
        }

        override fun onDraw(canvas: Canvas) {
            val w = width.toFloat()
            val h = height.toFloat()
            if (w <= 0f || h <= 0f) return
            val side = min(w * 0.68f, min(h * 0.42f, dp(256f)))
            val cx = w / 2f
            val cy = h * 0.48f
            val r = dp(18f)
            box.set(cx - side / 2f, cy - side / 2f, cx + side / 2f, cy + side / 2f)

            canvas.drawRect(0f, 0f, w, h, scrimPaint)
            canvas.drawRoundRect(box, r, r, clearPaint)
            canvas.drawRoundRect(box, r, r, borderPaint)

            val arm = dp(24f)
            val l = box.left
            val t = box.top
            val ri = box.right
            val b = box.bottom
            // Top-left
            canvas.drawLine(l + r, t, l + r + arm, t, cornerPaint)
            canvas.drawLine(l, t + r, l, t + r + arm, cornerPaint)
            // Top-right
            canvas.drawLine(ri - r - arm, t, ri - r, t, cornerPaint)
            canvas.drawLine(ri, t + r, ri, t + r + arm, cornerPaint)
            // Bottom-left
            canvas.drawLine(l + r, b, l + r + arm, b, cornerPaint)
            canvas.drawLine(l, b - r - arm, l, b - r, cornerPaint)
            // Bottom-right
            canvas.drawLine(ri - r - arm, b, ri - r, b, cornerPaint)
            canvas.drawLine(ri, b - r - arm, ri, b - r, cornerPaint)
        }
    }

    companion object {
        const val EXTRA_PAIRING_URI = "pairing_uri"
        const val RESULT_FALLBACK_MANUAL = RESULT_FIRST_USER + 1
        private const val TAG = "CnimeQrScan"
        private const val REQ_CAMERA_PERM = 701
        private const val DEFAULT_SCAN_W = 640
        private const val DEFAULT_SCAN_H = 480
        private const val TARGET_SCAN_W = 1280
        private const val TARGET_SCAN_H = 720
        private const val MAX_SCAN_W = 1280
        private const val MAX_SCAN_H = 960
        private const val DECODE_INTERVAL_MS = 120L
    }
}
