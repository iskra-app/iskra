package wtf.iskra.x.foundation

import java.nio.file.Files
import java.security.SecureRandom

fun main(args: Array<String>) {
    val key = ByteArray(32).also(SecureRandom()::nextBytes)
    val directory = Files.createTempDirectory("iskra-x-kotlin-").toFile()
    try {
        val path = directory.resolve("fixture.sqlite3").absolutePath
        FixtureSession.open(args.single(), path, key).use {
            check(it.request("""{"command":"set_offline","offline":true}""").contains("accepted"))
            check(it.request("""{"command":"send","room":"fixture-native","operation":"kotlin-1","text":"fixture"}""").contains("accepted"))
            check(it.request("""{"command":"tick","room":"fixture-native"}""").contains("\"delivery\":\"queued\""))
        }
        FixtureSession.open(args.single(), path, key).use {
            val snapshot = it.request("""{"command":"tick","room":"fixture-native"}""")
            check(snapshot.contains("\"delivery\":\"sent\""))
            check(snapshot.contains("remote-reply-kotlin-1"))
        }
        println("Kotlin fixture: queued, reopened, acknowledged and received")
    } finally {
        key.fill(0)
        directory.deleteRecursively()
    }
}
