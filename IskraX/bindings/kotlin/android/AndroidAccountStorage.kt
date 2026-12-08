package wtf.iskra.x.foundation

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.AtomicFile
import java.io.File
import java.io.FileNotFoundException
import java.io.RandomAccessFile
import java.security.KeyStore
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/** Wraps an independent SQLCipher key with a non-exportable Android Keystore key. */
class AndroidAccountStorage(context: Context) {
    private val directory = File(context.noBackupFilesDir, "iskra-x-accounts")
    private val database = File(directory, "accounts.sqlite3")
    private val envelope = AtomicFile(File(directory, "storage-key"))

    fun open(library: String, recoveryOnly: Boolean = false): AccountSession {
        check(directory.isDirectory || directory.mkdirs())
        val key = synchronized(initializationLock) {
            RandomAccessFile(File(directory, "initialize"), "rw").use { file ->
                file.channel.lock().use { loadStorageKey() }
            }
        }
        return try {
            AccountSession.open(library, database.absolutePath, key, recoveryOnly)
        } finally {
            key.fill(0)
        }
    }

    private fun loadStorageKey(): ByteArray {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        val wrappingKey = store.getKey(ALIAS, null) as? SecretKey
        val opened = try {
            envelope.openRead()
        } catch (error: FileNotFoundException) {
            if (envelope.baseFile.exists() || database.exists()) throw error
            null
        }
        if (opened != null) {
            checkNotNull(wrappingKey) { "The protected account key is unavailable" }
            val sealed = opened.use { input ->
                val bytes = ByteArray(NONCE_BYTES + KEY_BYTES + TAG_BYTES)
                val buffer = java.io.DataInputStream(input)
                buffer.readFully(bytes)
                check(buffer.read() == -1) { "Invalid protected account key" }
                bytes
            }
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.DECRYPT_MODE, wrappingKey, GCMParameterSpec(128, sealed, 0, NONCE_BYTES))
            cipher.updateAAD(DOMAIN)
            return cipher.doFinal(sealed, NONCE_BYTES, KEY_BYTES + TAG_BYTES)
        }
        check(!database.exists()) { "The protected account key is unavailable" }
        val wrapping = wrappingKey ?: KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
            .apply {
                init(KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setKeySize(256)
                    .build())
            }.generateKey()
        val key = ByteArray(KEY_BYTES).also(SecureRandom()::nextBytes)
        try {
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.ENCRYPT_MODE, wrapping)
            cipher.updateAAD(DOMAIN)
            check(cipher.iv.size == NONCE_BYTES)
            val sealed = cipher.doFinal(key)
            val output = envelope.startWrite()
            try {
                output.write(cipher.iv)
                output.write(sealed)
                envelope.finishWrite(output)
            } catch (error: Exception) {
                envelope.failWrite(output)
                throw error
            }
            return key
        } catch (error: Exception) {
            key.fill(0)
            throw error
        }
    }

    private companion object {
        const val ALIAS = "wtf.iskra.x.account-storage.v1"
        const val KEY_BYTES = 32
        const val NONCE_BYTES = 12
        const val TAG_BYTES = 16
        val DOMAIN = "Iskra X Android account storage key v1".toByteArray(Charsets.UTF_8)
        val initializationLock = Any()
    }
}
