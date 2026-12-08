#if DEBUG
import Foundation

@MainActor
enum IskraXAttachmentProbe {
    nonisolated static func runAndExit() -> Never {
        Task { @MainActor in
            do {
                try await run()
                print("Iskra X attachments: encrypted staging, cached restore, reopen and emergency erasure verified")
                exit(0)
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
            guard let room = created.room?.id else { throw IskraXAccountsWire.Failure.invalid }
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
                  staged["uploaded"] as? Bool == false else { throw IskraXAccountsWire.Failure.invalid }

            await client.closeAttachmentWorkspace()
            try await client.openAttachmentWorkspace()
            let reopened = try await request("status", to: client, fields: fields)
            guard reopened["bytes"] as? Int == fixture.count else { throw IskraXAccountsWire.Failure.invalid }
            var restore = fields
            restore["routes"] = [String]()
            restore["filename"] = filename
            let restored = try await request("restore", to: client, fields: restore)
            let erasure = try await client.erasureProbeState(probeID)
            guard let stored = erasure.locations.first, let path = restored["path"] as? String else {
                throw IskraXAccountsWire.Failure.invalid
            }
            let root = stored.appending(component: "attachments").resolvingSymlinksInPath()
            let copy = URL(filePath: path).resolvingSymlinksInPath()
            guard copy.pathComponents.starts(with: root.pathComponents), try Data(contentsOf: copy) == fixture else {
                throw IskraXAccountsWire.Failure.invalid
            }
            try await client.emergencyLock()
            guard !manager.fileExists(atPath: root.path), try Data(contentsOf: source) == fixture else {
                throw IskraXAccountsWire.Failure.invalid
            }
            do {
                _ = try await request("status", to: client, fields: fields)
                throw IskraXAccountsWire.Failure.invalid
            } catch IskraXFixtureClient.Failure.storage {}
            await client.close()
            try await client.removeProbeData(probeID)
        } catch {
            await client.close()
            try? await client.removeProbeData(probeID)
            throw error
        }
    }

    private static func request(_ command: String, to client: IskraXAccountClient,
                                fields: [String: Any]) async throws -> [String: Any] {
        var object = fields
        object["command"] = command
        let body = try JSONSerialization.data(withJSONObject: object)
        let result = try await client.requestAttachmentWorkspace(body)
        guard let reply = try JSONSerialization.jsonObject(with: result) as? [String: Any],
              reply["version"] as? Int == 1, let contents = reply["data"] as? [String: Any] else {
            throw IskraXAccountsWire.Failure.invalid
        }
        return contents
    }
}
#endif
