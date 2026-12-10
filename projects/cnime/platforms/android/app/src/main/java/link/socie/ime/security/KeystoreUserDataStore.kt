package link.socie.ime.security

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.charset.StandardCharsets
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
 * Stores serialized `CNIMEUD1` user-data snapshots inside Android's Credential Encrypted (CE)
 * directory (`context.filesDir/user-data.enc`), sealed with a non-exportable hardware-backed
 * AES-256-GCM key in Android Keystore.
 *
 * ADR-02: Direct Boot (DE storage) is intentionally not used.
 */
class KeystoreUserDataStore(context: Context) {
    private val appFilesDir = context.applicationContext.filesDir
    private val dataFile = File(appFilesDir, DATA_FILE_NAME)
    private val corruptFile = File(appFilesDir, "$DATA_FILE_NAME.corrupt")

    fun save(plaintext: ByteArray) = synchronized(storeLock) {
        val key = getOrCreateMasterKeyLocked()
        val header = ByteBuffer.allocate(MAGIC_BYTES.size + 4)
            .put(MAGIC_BYTES)
            .putInt(FORMAT_VERSION_V2)
            .array()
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

        val tmp = File(appFilesDir, "$DATA_FILE_NAME.${UUID.randomUUID()}.tmp")
        try {
            FileOutputStream(tmp).use { fos ->
                fos.write(out.array())
                fos.fd.sync()
            }
            if (!tmp.renameTo(dataFile)) {
                throw IOException("atomic rename failed for $DATA_FILE_NAME")
            }
        } catch (t: Throwable) {
            tmp.delete()
            throw t
        }
    }

    fun load(): ByteArray? = synchronized(storeLock) {
        if (!dataFile.exists()) return null
        val raw = dataFile.readBytes()
        val headerLen = MAGIC_BYTES.size + 4 + GCM_IV_BYTES
        if (raw.size <= headerLen) {
            quarantineCorruptFileLocked()
            return null
        }

        val buf = ByteBuffer.wrap(raw)
        val magic = ByteArray(MAGIC_BYTES.size)
        buf.get(magic)
        if (!magic.contentEquals(MAGIC_BYTES)) {
            quarantineCorruptFileLocked()
            return null
        }
        val version = buf.int
        if (version != FORMAT_VERSION_V1 && version != FORMAT_VERSION_V2) {
            quarantineCorruptFileLocked()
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
                val aad = ByteBuffer.allocate(MAGIC_BYTES.size + 4)
                    .put(MAGIC_BYTES)
                    .putInt(version)
                    .array()
                cipher.updateAAD(aad)
            }
            cipher.doFinal(ciphertext)
        } catch (_: AEADBadTagException) {
            quarantineCorruptFileLocked()
            null
        } catch (_: BadPaddingException) {
            quarantineCorruptFileLocked()
            null
        } catch (_: IllegalBlockSizeException) {
            quarantineCorruptFileLocked()
            null
        } catch (_: IllegalArgumentException) {
            quarantineCorruptFileLocked()
            null
        }
    }

    fun clear() = synchronized(storeLock) {
        if (dataFile.exists()) dataFile.delete()
    }

    private fun quarantineCorruptFileLocked() {
        if (!dataFile.exists()) return
        if (corruptFile.exists()) corruptFile.delete()
        if (!dataFile.renameTo(corruptFile)) {
            dataFile.delete()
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
        private const val DATA_FILE_NAME = "user-data.enc"
        private const val ANDROID_KEYSTORE = "AndroidKeyStore"
        private const val KEY_ALIAS = "cnime_user_data_aes256_v1"
        private const val TRANSFORMATION = "AES/GCM/NoPadding"
        private val MAGIC_BYTES = "CNIMEUE1".toByteArray(StandardCharsets.US_ASCII)
        private const val FORMAT_VERSION_V1 = 1
        private const val FORMAT_VERSION_V2 = 2
        private const val GCM_IV_BYTES = 12
        private const val GCM_TAG_BITS = 128
    }
}
