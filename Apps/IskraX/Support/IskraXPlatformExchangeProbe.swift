#if DEBUG && ISKRA_X_STANDALONE && os(macOS)
import Foundation

@MainActor
enum IskraXPlatformExchangeProbe {
    private typealias Wire = IskraXGroupWire

    private enum Phase: String {
        case seed, invite, stage, retry, receive, reopen, remove, clean
    }

    private struct Failure: Error {
        let stage: String
    }

    private struct Relay: Decodable {
        let relay: String
        let address: String
        let caDer: String
    }

    private struct Fixture: Decodable {
        let relay: Relay
        let backup: Relay
        let witness: String
        let peerRoot: String
        let peerCard: String
        let peerFingerprint: String
    }

    private nonisolated static let flag = "--probe-iskra-x-platform-exchange"
    private static let outgoing = "Synthetic Apple to Android delivery"
    private static let incoming = "Android verified guest delivery"
    private static let afterRemoval = "Android private text after removal"

    nonisolated static var wasRequested: Bool { CommandLine.arguments.contains(flag) }

    nonisolated static func runAndExit() -> Never {
        Task { @MainActor in
            do {
                try await run()
                write("Iskra X platform exchange: verified")
                exit(0)
            } catch let failure as Failure {
                write("Iskra X platform exchange: failed at \(failure.stage)")
                exit(1)
            } catch {
                write("Iskra X platform exchange: request failed")
                exit(1)
            }
        }
        Task.detached {
            try? await Task.sleep(for: .seconds(90))
            write("Iskra X platform exchange: timed out")
            exit(2)
        }
        dispatchMain()
    }

    private static func run() async throws {
        let arguments = CommandLine.arguments
        guard let index = arguments.firstIndex(of: flag), arguments.count == index + 3,
              let phase = Phase(rawValue: arguments[index + 1]),
              let id = UUID(uuidString: arguments[index + 2]) else { throw Failure(stage: "arguments") }
        let manager = FileManager.default
        let folder = manager.temporaryDirectory.appending(component: "Iskra-X-Platform-Exchange-\(id)", directoryHint: .isDirectory)
        if phase == .seed {
            try manager.createDirectory(at: folder, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
        }
        let client = try IskraXAccountClient()
        try await client.open(probeID: id)
        do {
            try await run(phase, folder: folder, client: client)
            await client.close()
            if phase == .clean {
                try await client.removeProbeData(id)
                try manager.removeItem(at: folder)
            }
        } catch {
            await client.close()
            throw error
        }
    }

    private static func run(_ phase: Phase, folder: URL, client: IskraXAccountClient) async throws {
        if phase == .clean { return }
        if phase == .seed {
            let kit = folder.appending(component: "recovery.iskra")
            let root = try await IskraXClassicProbe.activate(client, kit: kit, name: "Apple platform exchange")
            try FileManager.default.removeItem(at: kit)
            let exported = try await IskraXAccountsWire.send("export_ledger", to: client)
            guard let ledger = exported["ledger"] as? [String: Any] else { throw Failure(stage: "ledger") }
            try save(root, "root.txt", in: folder)
            try emit(["root": root, "ledger": ledger])
            return
        }
        guard FileManager.default.fileExists(atPath: folder.appending(component: "root.txt").path) else {
            throw Failure(stage: "synthetic scope")
        }
        let accounts = try await IskraXAccountsWire.send("list", to: client)
        let root = try read("root.txt", in: folder)
        guard accounts["selected"] as? String == root else { throw Failure(stage: "selected Root") }
        try await client.openGroupWorkspace()
        if phase == .invite {
            let inputLimit = 128 * 1024
            guard let input = try FileHandle.standardInput.read(upToCount: inputLimit + 1), input.count <= inputLimit else {
                throw Failure(stage: "fixture bounds")
            }
            let fixture = try decodeFixture(input)
            try await invite(fixture, folder, client)
            try input.write(to: folder.appending(component: "fixture.json"), options: .atomic)
            return
        }
        let fixture = try decodeFixture(IskraXAccountsWire.read(folder.appending(component: "fixture.json")))
        let room = try read("room.txt", in: folder)
        switch phase {
        case .stage:
            try await setRoutes(fixture, client, withholdingAck: true)
            let sent = try await Wire.send(.init(command: "send", room: room, nonce: IskraXNativeConversationClient.nonce(), text: outgoing), via: client)
            let staged = try sentLine(sent)
            guard staged.status == .queued else { throw Failure(stage: "stage") }
            try save(staged.id, "message.txt", in: folder)
            let result = try await synchronize(room, client)
            guard result.sync?.status == .waitingForRelay, result.sync?.published == 0, result.sync?.queued == 1,
                  try sentLine(result).id == staged.id else { throw Failure(stage: "withheld acknowledgement") }
        case .retry:
            let id = try read("message.txt", in: folder)
            let persisted = try sentLine(await Wire.send(.init(command: "timeline", room: room), via: client))
            guard persisted.id == id, persisted.status == .queued else { throw Failure(stage: "offline queue reopen") }
            try await setRoutes(fixture, client)
            let result = try await synchronize(room, client)
            let delivered = try sentLine(result)
            guard result.sync?.status == .synchronized, result.sync?.published == 1, delivered.status == .sent,
                  delivered.id == id else { throw Failure(stage: "exact redelivery") }
        case .receive, .reopen:
            let result = if phase == .receive { try await synchronize(room, client) }
                         else { try await Wire.send(.init(command: "timeline", room: room), via: client) }
            guard result.messages?.filter({ !$0.outgoing && $0.senderId == fixture.peerRoot && $0.text == incoming }).count == 1,
                  try sentLine(result).id == read("message.txt", in: folder) else { throw Failure(stage: "verified message projection") }
            if phase == .receive {
                guard result.sync?.status == .synchronized, result.sync?.received == 1,
                      try await synchronize(room, client).sync?.received == 0 else { throw Failure(stage: "receive and deduplicate") }
            }
        case .remove:
            try await remove(fixture.peerRoot, from: room, via: client)
        case .seed, .invite, .clean:
            throw Failure(stage: "phase")
        }
    }

    private static func invite(_ fixture: Fixture, _ folder: URL, _ client: IskraXAccountClient) async throws {
        try await setRoutes(fixture, client)
        guard let descriptor = try JSONSerialization.jsonObject(with: Data(fixture.peerCard.utf8)) as? [String: Any],
              let peerWitness = descriptor["witness"] as? [String: Any] else { throw Failure(stage: "Android contact witness") }
        try checkWitness(peerWitness)
        let contact = try await Wire.send(.init(command: "trust_contact", descriptor: fixture.peerCard,
                                                 expectedFingerprint: fixture.peerFingerprint), via: client)
        guard let trusted = contact.contact, let device = trusted.device else { throw Failure(stage: "verified Android contact") }
        guard trusted.account == fixture.peerRoot, trusted.fingerprint == fixture.peerFingerprint else {
            throw Failure(stage: "Android contact binding")
        }
        let created = try await Wire.send(.init(command: "create", name: "Apple and Android exchange"), via: client)
        guard let room = created.room else { throw Failure(stage: "group") }
        guard let ownWitness = try JSONSerialization.jsonObject(with: Data(fixture.witness.utf8)) as? [String: Any] else {
            throw Failure(stage: "Apple witness")
        }
        try checkWitness(ownWitness)
        let described = try await Wire.send(.init(command: "describe_group", room: room.id, witness: fixture.witness), via: client)
        guard let card = described.contactCard else { throw Failure(stage: "Apple contact card") }
        let invited = try await Wire.send(.init(command: "invite_contact", room: room.id, account: trusted.account, device: device), via: client)
        guard invited.sync?.status == .synchronized, invited.sync?.published == 1 else { throw Failure(stage: "MLS Welcome") }
        try save(room.id, "room.txt", in: folder)
        try emit(["room": room.id, "card": card.descriptor, "fingerprint": card.fingerprint])
    }

    private static func decodeFixture(_ input: Data) throws -> Fixture {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        return try decoder.decode(Fixture.self, from: input)
    }

    private static func setRoutes(_ fixture: Fixture, _ client: IskraXAccountClient, withholdingAck: Bool = false) async throws {
        for (index, source) in [fixture.relay, fixture.backup].enumerated() {
            // Лабораторный процесс может соединяться только с выбранными локальными WSS.
            guard let url = URL(string: source.relay), url.scheme == "wss", url.host == "relay-fixture.invalid",
                  let port = url.port, url.path == "/", source.address == "127.0.0.1:\(port)" else {
                throw Failure(stage: "loopback relay")
            }
            let relay = withholdingAck ? source.relay + "drop-before-ack" : source.relay
            let route = Wire.RouteInput(relay: relay, address: source.address, caDer: source.caDer)
            _ = try await Wire.send(.init(command: "set_route", route: route, slot: index + 1), via: client)
        }
    }

    private static func checkWitness(_ value: [String: Any]) throws {
        guard let origin = value["origin"] as? String, let url = URL(string: origin),
              url.scheme == "https", url.host == "relay-fixture.invalid", let port = url.port,
              value["address"] as? String == "127.0.0.1:\(port)" else { throw Failure(stage: "loopback witness") }
    }

    private static func remove(_ peer: String, from roomID: String, via client: IskraXAccountClient) async throws {
        let list = try await Wire.send(.init(command: "list"), via: client)
        let roster = try await Wire.send(.init(command: "group_members", room: roomID), via: client)
        guard let before = list.rooms?.first(where: { $0.id == roomID }), before.status == .active,
              before.memberCount == 2, roster.members?.contains(where: { $0.local && $0.owner }) == true,
              let removed = roster.members?.first(where: { $0.account == peer && !$0.local }) else {
            throw Failure(stage: "authorized removal scope")
        }
        let request = Wire.Request(command: "remove_group_member", room: roomID, account: removed.account, device: removed.device)
        let result = try await Wire.send(request, via: client)
        guard let after = result.room, after.id == roomID, after.epoch == before.epoch + 1,
              after.status == .active, after.memberCount == 1, result.sync?.status == .synchronized else {
            throw Failure(stage: "MLS removal epoch")
        }
        let remaining = try await Wire.send(.init(command: "group_members", room: roomID), via: client)
        guard let members = remaining.members, members.count == 1, members[0].local, members[0].owner else {
            throw Failure(stage: "retained owner")
        }
        let staged = try await Wire.send(.init(command: "send", room: roomID, nonce: IskraXNativeConversationClient.nonce(), text: afterRemoval), via: client)
        guard let message = staged.messages?.first(where: { $0.outgoing && $0.text == afterRemoval }), message.status == .queued else {
            throw Failure(stage: "new epoch queue")
        }
        let sent = try await synchronize(roomID, client)
        guard sent.sync?.status == .synchronized, sent.sync?.published == 1,
              sent.messages?.contains(where: { $0.id == message.id && $0.status == .sent }) == true else {
            throw Failure(stage: "new epoch publication")
        }
    }

    private static func synchronize(_ room: String, _ client: IskraXAccountClient) async throws -> Wire.Snapshot {
        for _ in 0..<2 {
            let result = try await Wire.send(.init(command: "sync", room: room), via: client)
            if result.sync?.status != .waitingForContact { return result }
        }
        return try await Wire.send(.init(command: "sync", room: room), via: client)
    }

    private static func sentLine(_ snapshot: Wire.Snapshot) throws -> Wire.Line {
        let matching = snapshot.messages?.filter { $0.outgoing && $0.text == outgoing }
        guard let matching, matching.count == 1 else { throw Failure(stage: "one outgoing message") }
        return matching[0]
    }

    private static func read(_ name: String, in folder: URL) throws -> String {
        let data = try IskraXAccountsWire.read(folder.appending(component: name))
        guard let value = String(data: data, encoding: .utf8), !value.isEmpty else { throw Failure(stage: "fixture input") }
        return value
    }

    private static func save(_ value: String, _ name: String, in folder: URL) throws {
        try Data(value.utf8).write(to: folder.appending(component: name), options: .atomic)
    }

    private static func emit(_ publicFixture: [String: Any]) throws {
        try FileHandle.standardOutput.write(contentsOf: JSONSerialization.data(withJSONObject: publicFixture, options: [.sortedKeys]))
        write("")
    }

    private nonisolated static func write(_ message: String) {
        FileHandle.standardOutput.write(Data((message + "\n").utf8))
    }
}
#endif
