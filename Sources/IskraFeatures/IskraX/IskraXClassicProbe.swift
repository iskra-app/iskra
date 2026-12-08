#if DEBUG
import Foundation
#if !ISKRA_X_STANDALONE
import IskraCore
#endif

/// A separate signed-app store whose only network route is the local Rust fixture.
@MainActor
public enum IskraXClassicProbe {
    typealias Wire = IskraXClassicWire

    public nonisolated static var wasRequested: Bool {
        CommandLine.arguments.contains("--probe-iskra-x-classic")
    }

    public nonisolated static func runAndExit() -> Never {
        Task { @MainActor in
            do {
                try await run(arguments: CommandLine.arguments)
                FileHandle.standardOutput.write(Data("Iskra X Marmot: explicit profile, two-way WSS text and reopen verified\n".utf8))
                exit(0)
            } catch {
                FileHandle.standardOutput.write(Data("Iskra X Marmot: verification failed\n".utf8))
                exit(1)
            }
        }
        Task.detached {
            try? await Task.sleep(for: .seconds(90))
            FileHandle.standardOutput.write(Data("Iskra X Marmot: verification timed out\n".utf8))
            exit(2)
        }
        dispatchMain()
    }

    static func run(arguments: [String]) async throws {
        guard let index = arguments.firstIndex(of: "--probe-iskra-x-classic"), arguments.count > index + 3,
              let relay = Wire.relay(arguments[index + 1]), let peer = Wire.publicKey(arguments[index + 3]) else {
            throw Wire.Failure.invalid
        }
        let certificate = arguments[index + 2]
        let client = try IskraXAccountClient()
        let probeID = UUID()
        let folder = FileManager.default.temporaryDirectory.appending(component: "Iskra-X-Classic-\(probeID)")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false,
                                                 attributes: [.posixPermissions: 0o700])
        defer { try? FileManager.default.removeItem(at: folder) }
        do {
            try await client.open(probeID: probeID)
            let account = try await activate(client, kit: folder.appending(component: "recovery.iskra"))
            try await client.openClassicFixture(relay: relay, certificate: certificate)
            let room = try await exchange(client, peer: peer)
            await client.close()
            try await client.open(probeID: probeID)
            let listed = try await IskraXAccountsWire.send("list", to: client)
            guard listed["selected"] as? String == account else { throw Wire.Failure.invalid }
            try await client.openClassicFixture(relay: relay, certificate: certificate)
            let restored = try await snapshot(client, command: "snapshot", room: room)
            guard verifiedExchange(restored, peer: peer) else { throw Wire.Failure.invalid }
            await client.close()
            try await client.removeProbeData(probeID)
        } catch {
            await client.close()
            try? await client.removeProbeData(probeID)
            throw error
        }
    }

    private static let body = "A synthetic Iskra X classic message"

    static func activate(_ client: IskraXAccountClient, kit: URL, name: String = "Marmot probe") async throws -> String {
        let password = "Synthetic classic recovery fixture"
        let exported = try await IskraXAccountsWire.send("register", to: client, fields: [
            "name": name, "device": "Probe device", "password": password
        ])
        guard let key = exported["recovery_key"] as? String else { throw Wire.Failure.invalid }
        try IskraXAccountsWire.bytes(exported, key: "file").write(to: kit, options: [.atomic])
        let reread = try IskraXAccountsWire.read(kit).base64EncodedString()
        let active = try await IskraXAccountsWire.send("confirm_export", to: client, fields: [
            "file": reread, "password": password, "recovery_key": key
        ])
        guard let account = active["selected"] as? String else { throw Wire.Failure.invalid }
        return account
    }

    private static func exchange(_ client: IskraXAccountClient, peer: String) async throws -> String {
        let created = try await Wire.send(.init(command: "create", operation: IskraXNativeConversationClient.nonce(),
                                                title: "Synthetic Marmot chat", peers: [peer],
                                                consent: Wire.Profile.marmotClassic.rawValue),
                                            via: client, expecting: "room")
        guard let room = created.room else { throw Wire.Failure.invalid }
        _ = try await Wire.send(.init(command: "send", room: room, operation: IskraXNativeConversationClient.nonce(),
                                      text: body), via: client, expecting: "accepted")
        for _ in 0..<12 {
            let synced = try await snapshot(client, command: "sync", room: room)
            if verifiedExchange(synced, peer: peer) { return room }
            try await Task.sleep(for: .milliseconds(500))
        }
        throw Wire.Failure.invalid
    }

    private static func snapshot(_ client: IskraXAccountClient, command: String, room: String) async throws -> [Wire.Line] {
        let reply = try await Wire.send(.init(command: command, room: room), via: client, expecting: "snapshot")
        guard reply.rooms?.contains(where: { $0.id == room && $0.profile == .marmotClassic }) == true,
              let messages = reply.messages, messages.allSatisfy({ $0.room == room }) else { throw Wire.Failure.invalid }
        return messages
    }

    private static func verifiedExchange(_ lines: [Wire.Line], peer: String) -> Bool {
        lines.contains { $0.outgoing && $0.text == body && $0.delivery == .sent } &&
            lines.contains { !$0.outgoing && $0.author == peer && $0.text == "Classic loopback received the message" }
    }
}
#endif
