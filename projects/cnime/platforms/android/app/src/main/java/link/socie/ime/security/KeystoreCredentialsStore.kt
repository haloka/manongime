package link.socie.ime.security

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.nio.ByteBuffer
import java.security.KeyStore
import java.util.UUID
import javax.crypto.AEADBadTagException
import javax.crypto.BadPaddingException
import javax.crypto.Cipher
import javax.crypto.IllegalBlockSizeException
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Stores DeviceCredentialsBlob (32B ML-DSA-87 seed, 32B Bearer token, trusted_peers)
 * inside Android's default Credential Encrypted (CE) directory (`context.filesDir`),
 * sealed with a non-exportable hardware-backed AES-256-GCM key in Android Keystore.
 *
 * ADR-02: Direct Boot (DE storage) is intentionally not used.
 */
class KeystoreCredentialsStore(context: Context) {
    private val appFilesDir = context.applicationContext.filesDir
    private val blobFile = File(appFilesDir, BLOB_FILE_NAME)

    fun save(plaintext: ByteArray) = synchronized(storeLock) {
        saveLocked(plaintext)
    }

    fun load(): ByteArray? = synchronized(storeLock) {
        loadLocked()
    }

    /**
     * Executes an atomic Read-Modify-Write transaction while holding [storeLock] across both
     * decrypt-load and encrypt-save, preventing lost updates between concurrent pairing, Hub link,
     * peer removal, and Hub HTTP 401 revocation writers.
     *
     * The loaded [current] plaintext buffer is automatically zeroized in `finally`.
     */
    fun <R> updateLocked(block: (current: ByteArray?, save: (ByteArray) -> Unit) -> R): R =
        synchronized(storeLock) {
            val current = loadLocked()
            try {
                block(current) { nextPlaintext ->
                    saveLocked(nextPlaintext)
                }
            } finally {
                current?.fill(0)
            }
        }

    fun clear() = synchronized(storeLock) {
        clearLocked()
    }

    /**
     * Atomically inspects the stored credentials under [storeLock] and deletes the blob ONLY when
     * [predicate] returns `true` (zeroizing the decrypted buffer in `finally`), eliminating TOCTOU
     * races between version inspection and legacy-blob cleanup.
     */
    fun clearIfLocked(predicate: (current: ByteArray?) -> Boolean): Boolean =
        synchronized(storeLock) {
            val current = loadLocked()
            try {
                if (!predicate(current)) return@synchronized false
                clearLocked()
                true
            } finally {
                current?.fill(0)
            }
        }

    private fun saveLocked(plaintext: ByteArray) {
        val key = getOrCreateMasterKeyLocked()
        val header = ByteBuffer.allocate(4).putInt(FORMAT_VERSION_V2).array()
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, key)
        cipher.updateAAD(header)
        val iv = cipher.iv
        require(iv.size == GCM_IV_BYTES) { "unexpected GCM IV size: ${iv.size}" }
        val ciphertext = cipher.doFinal(plaintext)

        val out = ByteBuffer.allocate(header.size + GCM_IV_BYTES + ciphertext.size)
        out.put(header)
        out.put(iv)
        out.put(ciphertext)

        val tmp = File(appFilesDir, "$BLOB_FILE_NAME.${UUID.randomUUID()}.tmp")
        try {
            FileOutputStream(tmp).use { fos ->
                fos.write(out.array())
                fos.fd.sync()
            }
            if (!tmp.renameTo(blobFile)) {
                throw IOException("atomic rename failed for $BLOB_FILE_NAME")
            }
        } catch (t: Throwable) {
            tmp.delete()
            throw t
        }
    }

    private fun loadLocked(): ByteArray? {
        if (!blobFile.exists()) return null
        val raw = blobFile.readBytes()
        if (raw.size <= 4 + GCM_IV_BYTES) {
            clearLocked()
            return null
        }

        val buf = ByteBuffer.wrap(raw)
        val version = buf.int
        if (version != FORMAT_VERSION_V1 && version != FORMAT_VERSION_V2) {
            clearLocked()
            return null
        }

        val iv = ByteArray(GCM_IV_BYTES)
        buf.get(iv)
        val ciphertext = ByteArray(buf.remaining())
        buf.get(ciphertext)

        val key = getOrCreateMasterKeyLocked()
        val cipher = Cipher.getInstance(TRANSFORMATION)
        return try {
            cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(GCM_TAG_BITS, iv))
            if (version == FORMAT_VERSION_V2) {
                val aad = ByteBuffer.allocate(4).putInt(version).array()
                cipher.updateAAD(aad)
            }
            cipher.doFinal(ciphertext)
        } catch (_: AEADBadTagException) {
            clearLocked()
            null
        } catch (_: BadPaddingException) {
            clearLocked()
            null
        } catch (_: IllegalBlockSizeException) {
            clearLocked()
            null
        } catch (_: IllegalArgumentException) {
            clearLocked()
            null
        }
    }

    private fun clearLocked() {
        if (blobFile.exists()) {
            blobFile.delete()
        }
    }

    private fun getOrCreateMasterKeyLocked(): SecretKey {
        val ks = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        val existing = ks.getKey(KEY_ALIAS, null) as? SecretKey
        if (existing != null) return existing

        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE)
        val spec = KeyGenParameterSpec.Builder(
            KEY_ALIAS,
            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
        )
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .setUserAuthenticationRequired(false)
            .build()
        generator.init(spec)
        return generator.generateKey()
    }

    companion object {
        private val storeLock = Any()
        private const val BLOB_FILE_NAME = "p2p_credentials_pqc.bin"
        private const val ANDROID_KEYSTORE = "AndroidKeyStore"
        private const val KEY_ALIAS = "cnime_pqc_credentials_aes256_v1"
        private const val TRANSFORMATION = "AES/GCM/NoPadding"
        private const val FORMAT_VERSION_V1 = 1
        private const val FORMAT_VERSION_V2 = 2
        private const val GCM_IV_BYTES = 12
        private const val GCM_TAG_BITS = 128
    }
}
