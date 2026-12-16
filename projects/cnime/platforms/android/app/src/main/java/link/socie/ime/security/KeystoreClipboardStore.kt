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
import java.security.MessageDigest
import java.util.UUID
import javax.crypto.AEADBadTagException
import javax.crypto.BadPaddingException
import javax.crypto.Cipher
import javax.crypto.IllegalBlockSizeException
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import org.json.JSONArray
import org.json.JSONObject

data class ClipboardEntry(
    val id: String,
    val text: String,
    val sha384Hex: String,
    val source: String,
    val originDeviceName: String,
    val createdUnixMs: Long,
    val pinned: Boolean,
) {
    val isRemotePc: Boolean get() = source == SOURCE_REMOTE_PC

    companion object {
        const val SOURCE_LOCAL = "LOCAL"
        const val SOURCE_REMOTE_PC = "REMOTE_PC"
    }
}

/**
 * Hardware-backed encrypted clipboard history stored in Android CE storage
 * (`context.filesDir/clipboard-history.enc`), sealed with an independent non-exportable
 * Keystore AES-256-GCM key (`cnime_clipboard_aes256_v1`) and GCM AAD (`CNIMECB1` + v1).
 *
 * Limits (spec 05 §2.4):
 * - Normal items: max 30, auto-expired after 24 hours.
 * - Pinned items: max 20, never auto-expired.
 * - Single item max: 64 KiB UTF-8; serialized JSON cap: 512 KiB.
 * - Excluded from cloud backup & D2D transfer via `data_extraction_rules.xml`.
 */
class KeystoreClipboardStore(context: Context) {
    private val appFilesDir = context.applicationContext.filesDir
    private val dataFile = File(appFilesDir, DATA_FILE_NAME)
    private val corruptFile = File(appFilesDir, "$DATA_FILE_NAME.corrupt")

    fun loadEntries(nowMs: Long = System.currentTimeMillis()): List<ClipboardEntry> = synchronized(storeLock) {
        val raw = loadRawLocked() ?: return emptyList()
        val parsed = parseEntries(raw)
        val pruned = pruneEntries(parsed, nowMs)
        if (pruned.size != parsed.size) {
            runCatching { saveEntriesLocked(pruned) }
        }
        pruned
    }

    fun latestSha384Hex(nowMs: Long = System.currentTimeMillis()): String =
        loadEntries(nowMs).firstOrNull()?.sha384Hex.orEmpty()

    fun upsert(
        text: String,
        source: String,
        originDeviceName: String,
        createdUnixMs: Long = System.currentTimeMillis(),
        sha384Hex: String? = null,
        id: String? = null,
    ): ClipboardEntry? = synchronized(storeLock) {
        val utf8 = text.toByteArray(StandardCharsets.UTF_8)
        if (utf8.isEmpty() || utf8.size > MAX_SINGLE_TEXT_BYTES) return null
        val hash = sha384Hex?.takeIf { it.isNotBlank() } ?: sha384Hex(utf8)
        val nowMs = System.currentTimeMillis()
        val existing = loadRawLocked()?.let { parseEntries(it) }.orEmpty()
        val prev = existing.firstOrNull { it.sha384Hex.equals(hash, ignoreCase = true) }
        val entry = ClipboardEntry(
            id = prev?.id ?: id?.takeIf { it.isNotBlank() } ?: UUID.randomUUID().toString(),
            text = text,
            sha384Hex = hash,
            source = source,
            originDeviceName = originDeviceName.ifBlank {
                if (source == ClipboardEntry.SOURCE_REMOTE_PC) "PC" else "本机"
            },
            createdUnixMs = maxOf(createdUnixMs, prev?.createdUnixMs ?: 0L).coerceAtLeast(1L),
            pinned = prev?.pinned ?: false,
        )
        val next = ArrayList<ClipboardEntry>(existing.size + 1)
        next.add(entry)
        for (item in existing) {
            if (!item.sha384Hex.equals(hash, ignoreCase = true)) {
                next.add(item)
            }
        }
        val pruned = pruneEntries(next, nowMs)
        saveEntriesLocked(pruned)
        entry
    }

    fun togglePin(id: String): List<ClipboardEntry> = synchronized(storeLock) {
        val nowMs = System.currentTimeMillis()
        val current = loadRawLocked()?.let { parseEntries(it) }.orEmpty()
        val pinnedCount = current.count { it.pinned }
        val updated = current.map { entry ->
            if (entry.id != id) {
                entry
            } else if (!entry.pinned && pinnedCount >= MAX_PINNED_ITEMS) {
                entry
            } else {
                entry.copy(pinned = !entry.pinned)
            }
        }
        val pruned = pruneEntries(updated, nowMs)
        saveEntriesLocked(pruned)
        pruned
    }

    fun delete(id: String): List<ClipboardEntry> = synchronized(storeLock) {
        val nowMs = System.currentTimeMillis()
        val current = loadRawLocked()?.let { parseEntries(it) }.orEmpty()
        val remaining = pruneEntries(current.filterNot { it.id == id }, nowMs)
        saveEntriesLocked(remaining)
        remaining
    }

    fun clearUnpinned(): List<ClipboardEntry> = synchronized(storeLock) {
        val nowMs = System.currentTimeMillis()
        val current = loadRawLocked()?.let { parseEntries(it) }.orEmpty()
        val kept = pruneEntries(current.filter { it.pinned }, nowMs)
        saveEntriesLocked(kept)
        kept
    }

    fun clearAll(): List<ClipboardEntry> = synchronized(storeLock) {
        saveEntriesLocked(emptyList())
        emptyList()
    }

    private fun pruneEntries(entries: List<ClipboardEntry>, nowMs: Long): List<ClipboardEntry> {
        val cutoff = nowMs - NORMAL_TTL_MS
        val dedup = LinkedHashMap<String, ClipboardEntry>()
        for (item in entries.sortedByDescending { it.createdUnixMs }) {
            if (item.text.isEmpty() || item.text.toByteArray(StandardCharsets.UTF_8).size > MAX_SINGLE_TEXT_BYTES) {
                continue
            }
            if (!item.pinned && item.createdUnixMs < cutoff) continue
            val key = item.sha384Hex.lowercase()
            if (key !in dedup) dedup[key] = item
        }
        val pinned = dedup.values.filter { it.pinned }.sortedByDescending { it.createdUnixMs }.take(MAX_PINNED_ITEMS)
        val normal = dedup.values.filterNot { it.pinned }.sortedByDescending { it.createdUnixMs }.take(MAX_NORMAL_ITEMS)
        val combined = (pinned + normal).sortedByDescending { it.createdUnixMs }.toMutableList()

        // Enforce serialized JSON byte cap (512 KiB), evicting oldest unpinned items first.
        while (combined.isNotEmpty() && serializeEntries(combined).size > MAX_STORE_JSON_BYTES) {
            val dropIdx = combined.indexOfLast { !it.pinned }
            if (dropIdx >= 0) {
                combined.removeAt(dropIdx)
            } else {
                combined.removeAt(combined.lastIndex)
            }
        }
        return combined
    }

    private fun serializeEntries(entries: List<ClipboardEntry>): ByteArray {
        val arr = JSONArray()
        for (e in entries) {
            arr.put(
                JSONObject().apply {
                    put("id", e.id)
                    put("text", e.text)
                    put("sha384", e.sha384Hex)
                    put("source", e.source)
                    put("device", e.originDeviceName)
                    put("ts", e.createdUnixMs)
                    put("pinned", e.pinned)
                },
            )
        }
        return arr.toString().toByteArray(StandardCharsets.UTF_8)
    }

    private fun parseEntries(bytes: ByteArray): List<ClipboardEntry> {
        val text = String(bytes, StandardCharsets.UTF_8)
        val arr = runCatching { JSONArray(text) }.getOrNull() ?: return emptyList()
        val out = ArrayList<ClipboardEntry>(arr.length())
        for (i in 0 until arr.length()) {
            val obj = arr.optJSONObject(i) ?: continue
            val body = obj.optString("text", "")
            if (body.isEmpty()) continue
            val sha = obj.optString("sha384", "").ifBlank { sha384Hex(body.toByteArray(StandardCharsets.UTF_8)) }
            out.add(
                ClipboardEntry(
                    id = obj.optString("id", "").ifBlank { UUID.randomUUID().toString() },
                    text = body,
                    sha384Hex = sha,
                    source = obj.optString("source", ClipboardEntry.SOURCE_LOCAL),
                    originDeviceName = obj.optString("device", "本机"),
                    createdUnixMs = obj.optLong("ts", System.currentTimeMillis()),
                    pinned = obj.optBoolean("pinned", false),
                ),
            )
        }
        return out
    }

    private fun saveEntriesLocked(entries: List<ClipboardEntry>) {
        val plaintext = serializeEntries(entries)
        val key = getOrCreateMasterKeyLocked()
        val header = ByteBuffer.allocate(MAGIC_BYTES.size + 4)
            .put(MAGIC_BYTES)
            .putInt(FORMAT_VERSION_V1)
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

    private fun loadRawLocked(): ByteArray? {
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
        if (version != FORMAT_VERSION_V1) {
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
            val aad = ByteBuffer.allocate(MAGIC_BYTES.size + 4)
                .put(MAGIC_BYTES)
                .putInt(version)
                .array()
            cipher.updateAAD(aad)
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
        private const val DATA_FILE_NAME = "clipboard-history.enc"
        private const val ANDROID_KEYSTORE = "AndroidKeyStore"
        private const val KEY_ALIAS = "cnime_clipboard_aes256_v1"
        private const val TRANSFORMATION = "AES/GCM/NoPadding"
        private val MAGIC_BYTES = "CNIMECB1".toByteArray(StandardCharsets.US_ASCII)
        private const val FORMAT_VERSION_V1 = 1
        private const val GCM_IV_BYTES = 12
        private const val GCM_TAG_BITS = 128

        const val MAX_NORMAL_ITEMS = 30
        const val MAX_PINNED_ITEMS = 20
        const val MAX_SINGLE_TEXT_BYTES = 64 * 1024
        const val MAX_STORE_JSON_BYTES = 512 * 1024
        const val NORMAL_TTL_MS = 24L * 3600L * 1000L

        fun sha384Hex(text: String): String = sha384Hex(text.toByteArray(StandardCharsets.UTF_8))

        fun sha384Hex(bytes: ByteArray): String {
            val digest = MessageDigest.getInstance("SHA-384").digest(bytes)
            val sb = StringBuilder(digest.size * 2)
            for (b in digest) {
                sb.append(HEX[(b.toInt() ushr 4) and 0xF])
                sb.append(HEX[b.toInt() and 0xF])
            }
            return sb.toString()
        }

        private const val HEX = "0123456789abcdef"
    }
}
