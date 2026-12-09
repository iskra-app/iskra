#if DEBUG
import CryptoKit
import Foundation

@MainActor
enum IskraXAttachmentProbe {
    nonisolated static func runAndExit() -> Never {
        Task { @MainActor in
            do {
                try await run()
                print("Iskra X attachments: sealed cache, cross-room isolation, verified restore and emergency erasure verified")
                exit(0)
            } catch let failure as CheckFailure {
                print("Iskra X attachments: verification failed at \(failure.check)")
                exit(1)
            } catch {
                print("Iskra X attachments: verification failed")
                exit(1)
            }
        }
        Task.detached {
            try? await Task.sleep(for: .seconds(90))
            print("Iskra X attachments: verification timed out")
            exit(2)
        }
        dispatchMain()
    }

    private struct CheckFailure: Error {
        let check: String
    }

    private static func run() async throws {
        let manager = FileManager.default
        let probeID = UUID()
        let folder = manager.temporaryDirectory.appending(component: "Iskra-X-Attachment-Probe-\(probeID)",
                                                          directoryHint: .isDirectory)
        try manager.createDirectory(at: folder, withIntermediateDirectories: false,
                                    attributes: [.posixPermissions: 0o700])
        defer { try? manager.removeItem(at: folder) }
        let client = try IskraXAccountClient()
        try await client.open(probeID: probeID)
        do {
            _ = try await IskraXClassicProbe.activate(client, kit: folder.appending(component: "recovery.iskra"),
                                                     name: "Attachment probe")
            try await client.openGroupWorkspace()
            let created = try await IskraXGroupWire.send(.init(command: "create", name: "Test attachment room"), via: client)
            let other = try await IskraXGroupWire.send(.init(command: "create", name: "Different attachment room"), via: client)
            guard let room = created.room?.id, let otherRoom = other.room?.id, room != otherRoom else {
                throw CheckFailure(check: "group setup")
            }
            try await client.openAttachmentWorkspace()
            let filename = "sample.bin"
            let source = folder.appending(component: filename)
            let fixture = Data(repeating: 0xa2, count: 250_003)
            try fixture.write(to: source, options: .atomic)
            let operation = try IskraXNativeConversationClient.nonce()
            let fields: [String: Any] = ["operation": operation, "room": room]
            var prepare = fields
            prepare["source"] = source.path
            let staged = try await request("prepare", to: client, fields: prepare)
            guard staged["chunks"] as? Int == 1, staged["bytes"] as? Int == fixture.count,
                  staged["uploaded"] as? Bool == false else { throw CheckFailure(check: "staging") }

            let erasure = try await client.erasureProbeState(probeID)
            guard let stored = erasure.locations.first, erasure.hasKey else { throw CheckFailure(check: "scoped key") }
            let root = stored.appending(component: "attachments").resolvingSymlinksInPath()
            try checkSealedCache(root, fixture: fixture)

            await client.closeAttachmentWorkspace()
            try await client.openAttachmentWorkspace()
            let reopened = try await request("status", to: client, fields: fields)
            guard reopened["bytes"] as? Int == fixture.count else { throw CheckFailure(check: "reopened manifest") }
            let crossRoom = try await reply("restore", to: client, fields: [
                "operation": operation, "room": otherRoom, "routes": [String](), "filename": filename
            ])
            guard crossRoom["error"] is String, crossRoom["data"] == nil else {
                throw CheckFailure(check: "cross-room restore")
            }
            var restore = fields
            restore["routes"] = [String]()
            restore["filename"] = filename
            let restored = try await request("restore", to: client, fields: restore)
            guard let path = restored["path"] as? String else { throw CheckFailure(check: "restore path") }
            let copy = URL(filePath: path).resolvingSymlinksInPath()
            guard copy.pathComponents.starts(with: root.pathComponents),
                  try Data(contentsOf: copy) == fixture,
                  try permissions(copy) == 0o600 else {
                throw CheckFailure(check: "private verified export")
            }
            try await client.emergencyLock()
            let erased = try await client.erasureProbeState(probeID)
            guard !erased.hasKey, !manager.fileExists(atPath: root.path), try Data(contentsOf: source) == fixture else {
                throw CheckFailure(check: "emergency erasure boundary")
            }
            do {
                _ = try await request("status", to: client, fields: fields)
                throw CheckFailure(check: "pre-erasure attachment handle")
            } catch IskraXFixtureClient.Failure.storage {}
            await client.close()
            try await client.open(probeID: probeID)
            guard await client.isEmergencyLocked() else { throw CheckFailure(check: "recovery-only reopen") }
            do {
                try await client.openAttachmentWorkspace()
                throw CheckFailure(check: "attachment access in recovery mode")
            } catch IskraXFixtureClient.Failure.storage {}
            await client.close()
            try await client.removeProbeData(probeID)
        } catch {
            await client.close()
            try? await client.removeProbeData(probeID)
            throw error
        }
    }

    private static func checkSealedCache(_ root: URL, fixture: Data) throws {
        let manager = FileManager.default
        let children = try manager.contentsOfDirectory(at: root, includingPropertiesForKeys: nil)
        guard children.count == 1, let workspace = children.first else { throw CheckFailure(check: "attachment scope") }
        let cache = workspace.appending(component: "ciphertext", directoryHint: .isDirectory)
        let exports = workspace.appending(component: "verified-exports", directoryHint: .isDirectory)
        let entries = try manager.contentsOfDirectory(at: cache, includingPropertiesForKeys: nil)
        let preparedExports = try manager.contentsOfDirectory(at: exports, includingPropertiesForKeys: nil)
        guard preparedExports.isEmpty, entries.count == 1, let chunk = entries.first else {
            throw CheckFailure(check: "ciphertext-only staging")
        }
        let ciphertext = try Data(contentsOf: chunk)
        let address = SHA256.hash(data: ciphertext).map { String(format: "%02x", $0) }.joined()
        guard ciphertext.count == fixture.count + 16, ciphertext.range(of: Data(fixture.prefix(64))) == nil,
              address == chunk.lastPathComponent, try permissions(chunk) == 0o600 else {
            throw CheckFailure(check: "private content-addressed ciphertext")
        }
    }

    private static func permissions(_ file: URL) throws -> Int? {
        (try FileManager.default.attributesOfItem(atPath: file.path)[.posixPermissions] as? NSNumber)?.intValue
    }

    private static func request(_ command: String, to client: IskraXAccountClient,
                                fields: [String: Any]) async throws -> [String: Any] {
        let response = try await reply(command, to: client, fields: fields)
        guard let contents = response["data"] as? [String: Any] else { throw CheckFailure(check: command) }
        return contents
    }

    private static func reply(_ command: String, to client: IskraXAccountClient,
                              fields: [String: Any]) async throws -> [String: Any] {
        var object = fields
        object["command"] = command
        let body = try JSONSerialization.data(withJSONObject: object)
        let result = try await client.requestAttachmentWorkspace(body)
        guard let reply = try JSONSerialization.jsonObject(with: result) as? [String: Any],
              reply["version"] as? Int == 1 else {
            throw CheckFailure(check: command)
        }
        return reply
    }
}
#endif
