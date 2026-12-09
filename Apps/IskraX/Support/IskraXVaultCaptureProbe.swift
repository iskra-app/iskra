#if DEBUG && ISKRA_X_STANDALONE
import Foundation

@MainActor
enum IskraXVaultCaptureProbe {
    private typealias Wire = IskraXVaultCaptureWire
    static var wasRequested: Bool { CommandLine.arguments.contains("--probe-iskra-x-vault-capture") }

    private struct Failure: Error {
        let stage: String
    }

    nonisolated static func runAndExit() -> Never {
        Task { @MainActor in await runInScene() }
        while true { RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.1)) }
    }

    static func runInScene() async -> Never {
        Task.detached {
            try? await Task.sleep(for: .seconds(90))
            print("Iskra X Vault capture: verification timed out")
            exit(2)
        }
        do {
            try await run()
            print("Iskra X Vault capture: resumed archive, verified ciphertext export and Recovery Kit after emergency erasure")
            exit(0)
        } catch let failure as Failure {
            print("Iskra X Vault capture: verification failed at \(failure.stage)")
            exit(1)
        } catch {
            print("Iskra X Vault capture: verification failed")
            exit(1)
        }
    }

    private static func run() async throws {
        let manager = FileManager.default
        let mirror = try webDAVFixture()
        let probeID = UUID()
        // The folder represents an explicit export to a destination outside the account's erasure tree.
        let folder = manager.temporaryDirectory.appending(component: "Iskra-X-Vault-Capture-Probe-\(probeID)",
                                                          directoryHint: .isDirectory)
        try manager.createDirectory(at: folder, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
        #if targetEnvironment(simulator)
        var retainFixture = false
        defer { if !retainFixture { try? manager.removeItem(at: folder) } }
        #else
        defer { try? manager.removeItem(at: folder) }
        #endif
        let output = folder.appending(component: "Export", directoryHint: .isDirectory)
        try manager.createDirectory(at: output, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])

        let client = try IskraXAccountClient()
        do {
            try await client.open(probeID: probeID)
            guard await client.supportsVaultCapture() else { throw Failure(stage: "Vault SDK availability") }
            let kit = folder.appending(component: "recovery.iskra")
            let password = "Synthetic Vault recovery fixture"
            let registration = try await IskraXAccountsWire.send("register", to: client, fields: [
                "name": "Vault capture probe", "device": "Probe device", "password": password
            ])
            guard let key = registration["recovery_key"] as? String else { throw Failure(stage: "Recovery Kit creation") }
            try IskraXAccountsWire.bytes(registration, key: "file").write(to: kit, options: [.atomic])
            let originalKit = try IskraXAccountsWire.read(kit)
            let proof = ["file": originalKit.base64EncodedString(), "recovery_key": key, "password": password]
            let account = try await IskraXAccountsWire.send("confirm_export", to: client, fields: proof)
            guard let rootID = account["selected"] as? String else { throw Failure(stage: "Recovery Kit verification") }

            try await client.openGroupWorkspace()
            let created = try await IskraXGroupWire.send(.init(command: "create", name: "Vault probe history"), via: client)
            guard let room = created.room, room.profile == .native else { throw Failure(stage: "native chat") }
            let texts = (0..<18).map { "Synthetic Vault probe text \($0)\nEnd of encrypted sample" }
            for text in texts {
                let result = try await IskraXGroupWire.send(.init(command: "send", room: room.id,
                                                                 nonce: IskraXNativeConversationClient.nonce(), text: text),
                                                            via: client)
                guard result.messages?.contains(where: { $0.text == text && $0.outgoing }) == true else {
                    throw Failure(stage: "local message projection")
                }
            }

            let (lease, head) = try await capture(room: room.id, rootID: rootID, probeID: probeID, client: client, output: output)
            if let mirror {
                try await Wire.synchronize(mirror, head: head, lease: lease, to: client)
                try await Wire.synchronize(mirror, head: head, lease: lease, to: client)
            }
            let exported = output.appending(component: Wire.filename(head))
            let ciphertext = try await export(head, with: lease, client: client, to: output, texts: texts)
            try await verifyRecovery(proof, file: exported, head: head, client: client, texts: texts, checkWrongHash: true)

            let before = try await client.erasureProbeState(probeID)
            guard let storage = before.locations.first, before.hasKey else { throw Failure(stage: "scoped journal key") }
            let journal = storage.appending(component: "native-vault", directoryHint: .isDirectory)
            let files = try manager.contentsOfDirectory(at: journal, includingPropertiesForKeys: nil)
            guard files.contains(where: { $0.pathExtension == "sqlite3" }) else { throw Failure(stage: "local Vault journal") }
            try await client.emergencyLock()
            let erased = try await client.erasureProbeState(probeID)
            guard !erased.hasKey, !manager.fileExists(atPath: journal.path),
                  try IskraXAccountsWire.read(exported) == ciphertext,
                  try IskraXAccountsWire.read(kit) == originalKit else { throw Failure(stage: "emergency export boundary") }
            do {
                _ = try await Wire.send("status", lease: lease, to: client)
                throw Failure(stage: "purged capture handle")
            } catch IskraXFixtureClient.Failure.storage {}

            await client.close()
            try await client.open(probeID: probeID)
            guard !(await client.isEmergencyLocked()) else {
                throw Failure(stage: "fresh reopen after erasure")
            }
            do {
                _ = try await client.openVaultCapture()
                throw Failure(stage: "Vault access without an account")
            } catch IskraXFixtureClient.Failure.storage {}
            try await verifyRecovery(proof, file: exported, head: head, client: client, texts: texts, checkWrongHash: false)
            if let mirror {
                try await verifyMirrorRecovery(mirror, proof: proof, head: head, client: client, texts: texts)
                print("Iskra X Vault capture: WebDAV sync, exact replay and mirror-only Recovery Kit preview verified")
            }
            let recovered = try await IskraXAccountsWire.send("list", to: client)
            guard recovered["selected"] is NSNull,
                  (recovered["accounts"] as? [[String: Any]])?.isEmpty == true,
                  !manager.fileExists(atPath: journal.path) else { throw Failure(stage: "archive-only recovery boundary") }
            await client.close()
            try await client.removeProbeData(probeID)
            #if targetEnvironment(simulator)
            if CommandLine.arguments.contains("--retain-synthetic-vault-fixture") {
                let fixture: [String: Any] = [
                    "root": rootID, "kit": kit.lastPathComponent, "recovery_key": key, "password": password,
                    "vault": "\(output.lastPathComponent)/\(exported.lastPathComponent)",
                    "revision": head.revision, "hash": head.hash
                ]
                try JSONSerialization.data(withJSONObject: fixture, options: [.sortedKeys])
                    .write(to: folder.appending(component: "fixture.json"), options: [.atomic])
                retainFixture = true
                print("Iskra X Vault capture: retained synthetic fixture \(folder.path)")
            }
            #endif
        } catch {
            await client.close()
            try? await client.removeProbeData(probeID)
            throw error
        }
    }

    private static func capture(room: String, rootID: String, probeID: UUID, client: IskraXAccountClient, output: URL) async throws
        -> (lease: UInt64, head: Wire.Head) {
        let first = try await client.openVaultCapture()
        let initial = try await Wire.send("status", lease: first, to: client)
        guard initial.complete == true, initial.head == nil, initial.pending == nil else {
            throw Failure(stage: "empty Vault")
        }
        let partial = try await Wire.send("step", lease: first, to: client, room: room)
        guard partial.complete == false, let pending = partial.pending, pending.room == room,
              let partialHead = partial.head, pending.head == partialHead else { throw Failure(stage: "first bounded page") }
        do {
            _ = try await Wire.send("export", lease: first, to: client, expected: partialHead, folder: output)
            throw Failure(stage: "unfinished export refusal")
        } catch Wire.Failure.rejected {}
        guard try FileManager.default.contentsOfDirectory(atPath: output.path).isEmpty else {
            throw Failure(stage: "unfinished export file")
        }

        await client.closeVaultCapture(first)
        await client.close()
        try await client.open(probeID: probeID)
        let account = try await IskraXAccountsWire.send("list", to: client)
        guard account["selected"] as? String == rootID else { throw Failure(stage: "reopened account") }
        try await client.openGroupWorkspace()
        let lease = try await client.openVaultCapture()
        let reopened = try await Wire.send("status", lease: lease, to: client)
        guard lease != first, reopened.complete == false, reopened.pending == pending, reopened.head == partialHead else {
            throw Failure(stage: "durable incomplete cursor")
        }
        let finish = try await Wire.send("step", lease: lease, to: client, room: room, expected: partialHead)
        guard finish.complete == true, finish.pending == nil, let head = finish.head, head.revision > partialHead.revision else {
            throw Failure(stage: "completed resumed archive")
        }

        let repeated = try await Wire.send("step", lease: lease, to: client, room: room, expected: head)
        guard let scan = repeated.pending, scan.room == room, scan.head == head else {
            throw Failure(stage: "repeat scan over committed archive")
        }
        let discarded = try await Wire.send("discard", lease: lease, to: client, room: room, expected: head, cursor: scan.cursor)
        guard discarded.complete == true, discarded.pending == nil, discarded.head == head else {
            throw Failure(stage: "discard preserves completed archive")
        }
        print("Iskra X Vault capture: incomplete cursor survived reopening, and discard preserved the completed checkpoint")
        return (lease, head)
    }

    private static func export(_ head: Wire.Head, with lease: UInt64, client: IskraXAccountClient, to folder: URL,
                               texts: [String]) async throws -> Data {
        let file = folder.appending(component: Wire.filename(head))
        let sentinel = Data("Synthetic preexisting file".utf8)
        try sentinel.write(to: file, options: [.withoutOverwriting])
        do {
            _ = try await Wire.send("export", lease: lease, to: client, expected: head, folder: folder)
            throw Failure(stage: "existing file refusal")
        } catch Wire.Failure.fileExists {}
        guard try IskraXAccountsWire.read(file) == sentinel else { throw Failure(stage: "existing file preservation") }
        try FileManager.default.removeItem(at: file)

        let result = try await Wire.send("export", lease: lease, to: client, expected: head, folder: folder)
        let bytes = try IskraXAccountsWire.read(file)
        guard result.head == head, bytes.starts(with: Data("ISKRVLT1".utf8)),
              texts.allSatisfy({ bytes.range(of: Data($0.utf8)) == nil }),
              try FileManager.default.contentsOfDirectory(atPath: folder.path) == [file.lastPathComponent] else {
            throw Failure(stage: "encrypted export representation")
        }
        return bytes
    }

    private static func verifyRecovery(_ proof: [String: String], file: URL, head: Wire.Head, client: IskraXAccountClient,
                                       texts: [String], checkWrongHash: Bool) async throws {
        let recovery = try await IskraXAccountsWire.send("open_recovery", to: client, fields: proof)
        guard recovery["access"] as? String == "archive_only" else { throw Failure(stage: "Recovery Kit opens archive") }
        if checkWrongHash {
            let alternate = (head.hash.first == "0" ? "1" : "0") + String(head.hash.dropFirst())
            do {
                var invalid = try await client.previewVaultFile(file, revision: head.revision, hash: alternate)
                _ = try IskraXAccountsWire.decodeVaultPreview(&invalid)
                throw Failure(stage: "incorrect trusted hash refusal")
            } catch IskraXAccountsWire.Failure.refused("checkpoint") {}
        }
        var response = try await client.previewVaultFile(file, revision: head.revision, hash: head.hash)
        let preview = try IskraXAccountsWire.decodeVaultPreview(&response)
        guard preview.missing == 0, preview.total == texts.count, preview.messages.count == texts.count,
              Set(preview.messages.map(\.text)) == Set(texts), preview.messages.allSatisfy({ !$0.truncated }) else {
            throw Failure(stage: "complete authentic Recovery Kit preview")
        }
        _ = try await IskraXAccountsWire.send("close_recovery", to: client)
    }

    private static func webDAVFixture() throws -> IskraXVaultMirrorConfiguration? {
        let arguments = CommandLine.arguments
        guard let index = arguments.firstIndex(of: "--probe-vault-webdav") else { return nil }
        guard arguments.count >= index + 4 else { throw Failure(stage: "WebDAV fixture arguments") }
        let collection = arguments[index + 1]
        let address = arguments[index + 2]
        let certificate = arguments[index + 3]
        guard let url = URLComponents(string: collection), url.scheme == "https",
              url.host == "vault-apple.fixture.invalid", address.hasPrefix("127.0.0.1:") else {
            throw Failure(stage: "local WebDAV fixture")
        }
        return .init(collection: collection, address: address, certificate: certificate,
                     slot: String(repeating: "9", count: 64),
                     auth: .init(kind: .basic, username: "fixture", password: "synthetic vault fixture"))
    }

    private static func verifyMirrorRecovery(_ mirror: IskraXVaultMirrorConfiguration, proof: [String: String],
                                              head: Wire.Head, client: IskraXAccountClient, texts: [String]) async throws {
        let recovery = try await IskraXAccountsWire.send("open_recovery", to: client, fields: proof)
        guard recovery["access"] as? String == "archive_only", recovery["webdav"] as? Bool == true else {
            throw Failure(stage: "WebDAV Recovery Kit capability")
        }
        let preview = try await mirror.preview(revision: head.revision, hash: head.hash, transport: .direct, with: client)
        guard preview.missing == 0, preview.total == texts.count, Set(preview.messages.map(\.text)) == Set(texts) else {
            throw Failure(stage: "mirror-only Recovery Kit preview")
        }
        _ = try await IskraXAccountsWire.send("close_recovery", to: client)
    }
}
#endif
