package wtf.iskra.x.foundation

import com.sun.jna.Library
import com.sun.jna.Native
import com.sun.jna.Pointer
import java.io.Closeable

interface IskraAccountAbi : Library {
    fun iskra_x_account_open(path: String, key: ByteArray): Long
    fun iskra_x_account_open_recovery(path: String, key: ByteArray): Long
    fun iskra_x_account_request(id: Long, bytes: ByteArray, length: Long): Pointer?
    fun iskra_x_account_free(result: Pointer)
    fun iskra_x_account_close(id: Long)
}

/** Versioned account SDK. Credentials belong in protected storage and are never logged here. */
class AccountSession private constructor(private val abi: IskraAccountAbi, private var handle: Long) : Closeable {
    @Synchronized
    fun request(commandJson: ByteArray): ByteArray {
        check(handle != 0L)
        val result = checkNotNull(abi.iskra_x_account_request(handle, commandJson, commandJson.size.toLong()))
        return try {
            val length = result.indexOf(0, 0)
            check(length in 1..16L * 1024 * 1024)
            result.getByteArray(0, length.toInt())
        } finally {
            abi.iskra_x_account_free(result)
        }
    }

    @Synchronized
    override fun close() {
        if (handle != 0L) abi.iskra_x_account_close(handle)
        handle = 0
    }

    companion object {
        fun open(library: String, path: String, storageKey: ByteArray, recoveryOnly: Boolean = false): AccountSession {
            require(Native.SIZE_T_SIZE == 8)
            require(storageKey.size == 32)
            val abi = Native.load(library, IskraAccountAbi::class.java)
            val copy = storageKey.copyOf()
            val handle = try {
                if (recoveryOnly) abi.iskra_x_account_open_recovery(path, copy)
                else abi.iskra_x_account_open(path, copy)
            } finally {
                copy.fill(0)
            }
            check(handle != 0L) { "Could not open account storage" }
            return AccountSession(abi, handle)
        }
    }
}
