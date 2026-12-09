package wtf.iskra.x.foundation

import com.sun.jna.Library
import com.sun.jna.Native
import com.sun.jna.Pointer
import java.io.Closeable
import java.util.concurrent.atomic.AtomicLong

interface IskraAccountAbi : Library {
    fun iskra_x_account_open(path: String, key: ByteArray): Long
    fun iskra_x_account_open_recovery(path: String, key: ByteArray): Long
    fun iskra_x_account_request(id: Long, bytes: ByteArray, length: Long): Pointer?
    fun iskra_x_account_free(result: Pointer)
    fun iskra_x_account_close(id: Long)
    fun iskra_x_group_workspace_open(account: Long, path: String, key: ByteArray): Long
    fun iskra_x_group_workspace_request(id: Long, bytes: ByteArray, length: Long): Pointer?
    fun iskra_x_group_workspace_free(result: Pointer)
    fun iskra_x_group_workspace_close(id: Long)
}

private fun readReply(pointer: Pointer?, free: (Pointer) -> Unit): ByteArray {
    val result = checkNotNull(pointer)
    return try {
        val length = result.indexOf(0, 0)
        check(length in 1..16L * 1024 * 1024)
        result.getByteArray(0, length.toInt())
    } finally {
        free(result)
    }
}

/** Versioned account SDK. Credentials belong in protected storage and are never logged here. */
class AccountSession private constructor(private val abi: IskraAccountAbi, private var handle: Long) : Closeable {
    @Synchronized
    fun request(commandJson: ByteArray): ByteArray {
        check(handle != 0L)
        return readReply(abi.iskra_x_account_request(handle, commandJson, commandJson.size.toLong()),
            abi::iskra_x_account_free)
    }

    /** The workspace checks the active account and its ledger on every request. */
    @Synchronized
    fun openGroupWorkspace(path: String, storageKey: ByteArray): GroupWorkspaceSession {
        check(handle != 0L)
        require(storageKey.size == 32)
        val copy = storageKey.copyOf()
        val workspace = try { abi.iskra_x_group_workspace_open(handle, path, copy) } finally { copy.fill(0) }
        check(workspace != 0L) { "Could not open group workspace" }
        return GroupWorkspaceSession(abi, workspace)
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

/** Close the workspace before closing the account that owns it. */
class GroupWorkspaceSession internal constructor(private val abi: IskraAccountAbi, handle: Long) : Closeable {
    private val handle = AtomicLong(handle)

    fun request(commandJson: ByteArray): ByteArray {
        val id = handle.get()
        check(id != 0L)
        return readReply(abi.iskra_x_group_workspace_request(id, commandJson, commandJson.size.toLong()),
            abi::iskra_x_group_workspace_free)
    }

    // Rust accepts concurrent close and observes cancellation during relay I/O.
    override fun close() {
        val id = handle.getAndSet(0)
        if (id != 0L) abi.iskra_x_group_workspace_close(id)
    }
}
