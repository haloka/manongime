package link.socie.ime

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.graphics.ImageFormat
import android.graphics.Matrix
import android.graphics.SurfaceTexture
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
import android.view.Gravity
import android.view.Surface
import android.view.TextureView
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import java.util.concurrent.atomic.AtomicBoolean
import uniffi.ime_ffi.decodeQrLuma

/**
 * Minimal Camera2 + `rqrr` grayscale QR scanner for `cnime://pair?v=2...` pairing tickets.
 * Zero dependency on Google Play Services / ML Kit.
 */
class QrScanActivity : Activity() {
    private lateinit var textureView: TextureView
    private val cameraLock = Any()
    private var cameraThread: HandlerThread? = null
    private var cameraHandler: Handler? = null
    private var cameraDevice: CameraDevice? = null
    private var captureSession: CameraCaptureSession? = null
    private var imageReader: ImageReader? = null
    private var previewSurface: Surface? = null
    private var cameraOpening = false
    private var sensorOrientation = 90
    @Volatile
    private var isResumed = false

    private val found = AtomicBoolean(false)
    private var lastDecodeElapsed = 0L

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        textureView = TextureView(this)
        val pad = (16 * resources.displayMetrics.density).toInt()
        val baseBottomMargin = (32 * resources.displayMetrics.density).toInt()
        lateinit var banner: LinearLayout
        lateinit var cancelBtn: Button
        val root = FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
            addView(textureView, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))

            banner = LinearLayout(this@QrScanActivity).apply {
                orientation = LinearLayout.VERTICAL
                setBackgroundColor(0x99000000.toInt())
                setPadding(pad, pad * 2, pad, pad)
                addView(
                    TextView(this@QrScanActivity).apply {
                        text = "请对准电脑「关于 → 配对新手机」二维码"
                        setTextColor(Color.WHITE)
                        textSize = 15f
                        gravity = Gravity.CENTER
                    },
                )
            }
            addView(
                banner,
                FrameLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT, Gravity.TOP),
            )

            cancelBtn = Button(this@QrScanActivity).apply {
                text = "取消"
                setOnClickListener {
                    setResult(RESULT_CANCELED)
                    finish()
                }
            }
            addView(
                cancelBtn,
                FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL).apply {
                    bottomMargin = baseBottomMargin
                },
            )
        }
        ViewCompat.setOnApplyWindowInsetsListener(root) { _, insets ->
            val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
            banner.setPadding(pad + bars.left, pad * 2 + bars.top, pad + bars.right, pad)
            val lp = cancelBtn.layoutParams as FrameLayout.LayoutParams
            lp.bottomMargin = baseBottomMargin + bars.bottom
            cancelBtn.layoutParams = lp
            insets
        }
        setContentView(root)
    }

    override fun onResume() {
        super.onResume()
        isResumed = true
        startBackgroundThread()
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
        isResumed = false
        textureView.surfaceTextureListener = null
        closeCamera()
        stopBackgroundThread()
        super.onPause()
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray,
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode == REQ_CAMERA_PERM && grantResults.firstOrNull() != PackageManager.PERMISSION_GRANTED) {
            Toast.makeText(this, "未授予相机权限，可使用「粘贴配对链接」配对", Toast.LENGTH_LONG).show()
            setResult(RESULT_CANCELED)
            finish()
        }
        // When granted, Android immediately follows up with onResume(), which starts cameraThread and opens the camera once.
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

    private fun startBackgroundThread() {
        if (cameraThread != null) return
        val t = HandlerThread("cnime-qr-cam").apply { start() }
        cameraThread = t
        cameraHandler = Handler(t.looper)
    }

    private fun stopBackgroundThread() {
        cameraThread?.quitSafely()
        runCatching { cameraThread?.join(500) }
        cameraThread = null
        cameraHandler = null
    }

    @SuppressLint("MissingPermission")
    private fun openCamera() {
        val handler = cameraHandler ?: return
        synchronized(cameraLock) {
            if (!isResumed || cameraDevice != null || cameraOpening) return
            cameraOpening = true
        }
        val manager = getSystemService(Context.CAMERA_SERVICE) as CameraManager
        val cameraId = selectCamera(manager) ?: run {
            synchronized(cameraLock) { cameraOpening = false }
            Toast.makeText(this, "未检测到可用摄像头", Toast.LENGTH_SHORT).show()
            finish()
            return
        }
        runCatching {
            val chars = manager.getCameraCharacteristics(cameraId)
            val orientation = chars.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 90
            sensorOrientation = orientation
            configureTransform(textureView.width, textureView.height, orientation)
            manager.openCamera(
                cameraId,
                object : CameraDevice.StateCallback() {
                    override fun onOpened(camera: CameraDevice) {
                        val shouldUse = synchronized(cameraLock) {
                            cameraOpening = false
                            if (!isResumed) {
                                false
                            } else {
                                cameraDevice = camera
                                true
                            }
                        }
                        if (!shouldUse) {
                            runCatching { camera.close() }
                            return
                        }
                        runCatching { createPreviewSession(camera) }.onFailure { err ->
                            Log.w(TAG, "createPreviewSession failed", err)
                            closeCamera()
                            runOnUiThread {
                                if (!isFinishing && !isDestroyed) {
                                    Toast.makeText(this@QrScanActivity, "相机预览启动失败", Toast.LENGTH_SHORT).show()
                                    finish()
                                }
                            }
                        }
                    }

                    override fun onDisconnected(camera: CameraDevice) {
                        synchronized(cameraLock) {
                            cameraOpening = false
                            if (cameraDevice === camera) cameraDevice = null
                        }
                        runCatching { camera.close() }
                    }

                    override fun onError(camera: CameraDevice, error: Int) {
                        synchronized(cameraLock) {
                            cameraOpening = false
                            if (cameraDevice === camera) cameraDevice = null
                        }
                        runCatching { camera.close() }
                        runOnUiThread {
                            if (!isFinishing && !isDestroyed) {
                                Toast.makeText(this@QrScanActivity, "相机打开失败（$error）", Toast.LENGTH_SHORT).show()
                                finish()
                            }
                        }
                    }
                },
                handler,
            )
        }.onFailure {
            synchronized(cameraLock) { cameraOpening = false }
            Log.w(TAG, "openCamera failed", it)
            Toast.makeText(this, "无法启动相机", Toast.LENGTH_SHORT).show()
            finish()
        }
    }

    private fun selectCamera(manager: CameraManager): String? {
        val ids = runCatching { manager.cameraIdList }.getOrNull() ?: return null
        for (id in ids) {
            val facing = manager.getCameraCharacteristics(id).get(CameraCharacteristics.LENS_FACING)
            if (facing == CameraCharacteristics.LENS_FACING_BACK) return id
        }
        return ids.firstOrNull()
    }

    private fun createPreviewSession(camera: CameraDevice) {
        val handler = cameraHandler ?: return
        val texture = textureView.surfaceTexture ?: return
        texture.setDefaultBufferSize(SCAN_W, SCAN_H)
        val surface = Surface(texture)

        val reader = ImageReader.newInstance(SCAN_W, SCAN_H, ImageFormat.YUV_420_888, 2).apply {
            setOnImageAvailableListener({ r ->
                val image = runCatching { r.acquireLatestImage() }.getOrNull() ?: return@setOnImageAvailableListener
                try {
                    if (found.get()) return@setOnImageAvailableListener
                    val now = SystemClock.elapsedRealtime()
                    if (now - lastDecodeElapsed < DECODE_INTERVAL_MS) return@setOnImageAvailableListener
                    lastDecodeElapsed = now

                    val yPlane = image.planes[0]
                    val buf = yPlane.buffer
                    val yBytes = ByteArray(buf.remaining())
                    buf.get(yBytes)
                    val decoded = decodeQrLuma(
                        image.width.toUInt(),
                        image.height.toUInt(),
                        yPlane.rowStride.toUInt(),
                        yPlane.pixelStride.toUInt(),
                        yBytes,
                    )
                    if (decoded != null && decoded.startsWith("cnime://pair?") && found.compareAndSet(false, true)) {
                        runOnUiThread {
                            setResult(RESULT_OK, Intent().putExtra(EXTRA_PAIRING_URI, decoded))
                            finish()
                        }
                    }
                } catch (t: Throwable) {
                    Log.w(TAG, "qr decode error", t)
                } finally {
                    image.close()
                }
            }, handler)
        }
        synchronized(cameraLock) {
            if (!isResumed || cameraDevice !== camera) {
                runCatching { surface.release() }
                runCatching { reader.close() }
                return
            }
            previewSurface?.let { runCatching { it.release() } }
            imageReader?.let { runCatching { it.close() } }
            previewSurface = surface
            imageReader = reader
        }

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
                    val active = synchronized(cameraLock) {
                        if (!isResumed || cameraDevice !== camera) {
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
                    runOnUiThread {
                        if (!isFinishing && !isDestroyed) {
                            Toast.makeText(this@QrScanActivity, "相机预览配置失败", Toast.LENGTH_SHORT).show()
                            finish()
                        }
                    }
                }
            },
            handler,
        )
    }

    private fun configureTransform(viewWidth: Int, viewHeight: Int, orientation: Int = sensorOrientation) {
        if (viewWidth <= 0 || viewHeight <= 0) return
        val rotated = orientation == 90 || orientation == 270
        val bufAspect = if (rotated) SCAN_H.toFloat() / SCAN_W.toFloat() else SCAN_W.toFloat() / SCAN_H.toFloat()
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

    private fun closeCamera() {
        val oldSession: CameraCaptureSession?
        val oldDevice: CameraDevice?
        val oldReader: ImageReader?
        val oldSurface: Surface?
        synchronized(cameraLock) {
            cameraOpening = false
            oldSession = captureSession
            captureSession = null
            oldDevice = cameraDevice
            cameraDevice = null
            oldReader = imageReader
            imageReader = null
            oldSurface = previewSurface
            previewSurface = null
        }
        runCatching { oldSession?.close() }
        runCatching { oldDevice?.close() }
        runCatching { oldReader?.close() }
        runCatching { oldSurface?.release() }
    }

    companion object {
        const val EXTRA_PAIRING_URI = "pairing_uri"
        private const val TAG = "CnimeQrScan"
        private const val REQ_CAMERA_PERM = 701
        private const val SCAN_W = 640
        private const val SCAN_H = 480
        private const val DECODE_INTERVAL_MS = 120L
    }
}
