package wtf.iskra.x.foundation

import com.sun.jna.Library
import com.sun.jna.Native
import com.sun.jna.Pointer
import java.io.Closeable

interface IskraRustAbi : Library {
    fun iskra_x_fixture_open(path: String, key: ByteArray): Long
    fun iskra_x_fixture_request(id: Long, bytes: ByteArray, length: Long): Pointer?
    fun iskra_x_fixture_free(result: Pointer)
    fun iskra_x_fixture_close(id: Long)
}

/** Local fixture SDK for 64-bit Android and desktop tests. The host owns the storage key. */
class FixtureSession private constructor(private val abi: IskraRustAbi, private var handle: Long) : Closeable {
    @Synchronized
    fun request(commandJson: String): String {
        check(handle != 0L)
        val input = commandJson.toByteArray(Charsets.UTF_8)
        val output = checkNotNull(abi.iskra_x_fixture_request(handle, input, input.size.toLong()))
        return try {
            output.getString(0, Charsets.UTF_8.name())
        } finally {
            abi.iskra_x_fixture_free(output)
        }
    }

    @Synchronized
    override fun close() {
        if (handle != 0L) abi.iskra_x_fixture_close(handle)
        handle = 0
    }

    companion object {
        fun open(library: String, path: String, storageKey: ByteArray): FixtureSession {
            require(Native.SIZE_T_SIZE == 8)
            require(storageKey.size == 32)
            val abi = Native.load(library, IskraRustAbi::class.java)
            val copy = storageKey.copyOf()
            val handle = try {
                abi.iskra_x_fixture_open(path, copy)
            } finally {
                copy.fill(0)
            }
            check(handle != 0L) { "Could not open fixture storage" }
            return FixtureSession(abi, handle)
        }
    }
}
