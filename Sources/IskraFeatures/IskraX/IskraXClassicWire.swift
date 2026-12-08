#if DEBUG || ISKRA_X_STANDALONE
import Foundation
#if !ISKRA_X_STANDALONE
import IskraCore
#endif

enum IskraXClassicWire {
    enum Failure: Error { case invalid, rejected }

    enum Profile: String, Decodable, Hashable { case marmotClassic = "marmot_classic" }

    struct Room: Decodable, Hashable, Identifiable {
        let id: String
        let title: String
        let profile: Profile
    }

    struct Invitation: Decodable, Identifiable {
        let eventId: String
        let inviter: String
        var id: String { eventId }
    }

    struct Line: Decodable, Identifiable {
        enum Delivery: String, Decodable { case queued, sent }
        let id: String
        let author: String
        let text: String
        let createdAt: UInt64
        let outgoing: Bool
        let delivery: Delivery
        let room: String

        var message: Message {
            Message(id: id, kind: .text(text), senderID: author, senderName: IskraXClassicWire.npub(author),
                    senderAvatarURL: nil, isOwn: outgoing, timestamp: Date(timeIntervalSince1970: Double(createdAt)),
                    delivery: outgoing ? (delivery == .queued ? .sending : .sent) : nil,
                    isEdited: false, reactions: [])
        }
    }

    struct Reply: Decodable {
        let version: Int
        let result: String
        let rooms: [Room]?
        let messages: [Line]?
        let invitations: [Invitation]?
        let room: String?
        let offline: Bool?
    }

    struct Request: Encodable {
        let command: String
        var room: String?
        var operation: String?
        var title: String?
        var peers: [String]?
        var consent: String?
        var eventId: String?
        var inviter: String?
        var text: String?
    }

    static func send(_ request: Request, via client: IskraXAccountClient, expecting result: String) async throws -> Reply {
        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        var command = try encoder.encode(request)
        defer { command.resetBytes(in: 0..<command.count) }
        var response = try await client.requestClassic(command)
        defer { response.resetBytes(in: 0..<response.count) }
        return try decode(response, expecting: result)
    }

    static func decode(_ data: Data, expecting result: String) throws -> Reply {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        let reply = try decoder.decode(Reply.self, from: data)
        guard reply.version == 1 else { throw Failure.invalid }
        if reply.result == "error" { throw Failure.rejected }
        guard reply.result == result else { throw Failure.invalid }
        return reply
    }

    static func publicKey(_ input: String) -> String? {
        #if ISKRA_X_STANDALONE
        let trimmed = input.trimmingCharacters(in: .whitespacesAndNewlines)
        if let decoded = Bech32.decode(trimmed), decoded.prefix == "npub", decoded.bytes.count == 32 {
            return Hex.string(decoded.bytes)
        }
        guard trimmed.utf8.count == 64, let key = Hex.data(trimmed) else { return nil }
        return Hex.string(key)
        #else
        guard case let .success(key) = BridgeAddress.publicKey(from: input) else { return nil }
        return key.map { String(format: "%02x", $0) }.joined()
        #endif
    }

    static func npub(_ hex: String) -> String {
        #if ISKRA_X_STANDALONE
        guard let key = Hex.data(hex), key.count == 32 else { return hex }
        return Bech32.encode(prefix: "npub", bytes: key) ?? hex
        #else
        guard case let .success(key) = BridgeAddress.publicKey(from: hex) else { return hex }
        return BridgeAddress.npub(for: key)
        #endif
    }

    static func relay(_ text: String) -> URL? {
        let input = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let parts = URLComponents(string: input), parts.scheme?.lowercased() == "wss",
              parts.host?.isEmpty == false, parts.user == nil, parts.password == nil, parts.fragment == nil else {
            return nil
        }
        return parts.url
    }
}
#endif
