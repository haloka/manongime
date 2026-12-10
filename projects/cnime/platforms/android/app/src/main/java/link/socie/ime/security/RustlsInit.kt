package link.socie.ime.security

import android.content.Context

object RustlsInit {
    @Volatile
    private var initialized = false

    fun ensureInitialized(context: Context) {
        if (initialized) return
        synchronized(this) {
            if (initialized) return
            System.loadLibrary("cnime_ffi")
            nativeInit(context.applicationContext)
            initialized = true
        }
    }

    @JvmStatic
    private external fun nativeInit(context: Context)
}
