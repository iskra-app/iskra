#if DEBUG || ISKRA_X_STANDALONE
import Darwin
import Foundation
import Security

/// The synthetic MLS conversation store has its own Keychain item and database.
/// It does not open a Matrix account or a real Iskra X account.
public actor IskraXNativeConversationClient {
    public struct RoomPreferences: Decodable, Sendable {
        public let room: String
        public let revision: UInt32
        public let draft: String?
        public let archived: Bool
        public let pinOrder: UInt32?
        public let markedUnread: Bool
        public let lastRead: String?
    }

    public struct Snapshot: Decodable, Sendable {
        fileprivate struct Preferences: Decodable, Sendable {
            let state: RoomPreferences?
        }

        public struct Room: Decodable, Identifiable, Sendable {
            public let id: String
            public let name: String
            /// The debug native store never requests fallback to a different profile.
            public let profile: String
            public let lastMessage: Line?
        }

        public struct Line: Decodable, Equatable, Identifiable, Sendable {
            public enum Status: String, Decodable, Sendable {
                case queued, sent, read, failed
            }

            public struct Reaction: Decodable, Equatable, Sendable {
                public let emoji: String
                public let count: Int
                public let selected: Bool
            }

            public let id: String
            public let text: String?
            public let outgoing: Bool
            public let status: Status?
            public let edited: Bool
            public let deleted: Bool
            public let replyTo: String?
            public let reactions: [Reaction]?
            public let timestampMs: Int64
            public let senderId: String
            public let senderName: String
        }

        public struct SearchHit: Decodable, Equatable, Identifiable, Sendable {
            public struct ID: Hashable, Sendable {
                public let room: String
                public let message: String

                public init(room: String, message: String) {
                    self.room = room
                    self.message = message
                }
            }

            public let room: String
            public let message: String
            public let text: String

            public var id: ID { ID(room: room, message: message) }
        }

        public let rooms: [Room]?
        public let messages: [Line]?
        public let offline: Bool?
        public let actions: [String]?
        public let matches: [SearchHit]?
        fileprivate let preferences: Preferences?
        fileprivate let organization: Organization?
        fileprivate let contact: Contact?
    }

    public struct Organization: Decodable, Sendable {
        public struct Folder: Decodable, Identifiable, Sendable {
            public let id: String
            public let name: String
            public let rooms: [String]
        }

        public let folders: [Folder]
        public let favorites: [Snapshot.SearchHit]
    }

    public enum OrganizationChange: Sendable {
        case createFolder(id: String, name: String)
        case deleteFolder(id: String)
        case setFolderRoom(id: String, room: String, present: Bool)
        case setFavorite(room: String, id: String, present: Bool)
    }

    public struct Contact: Decodable, Sendable {
        public enum Status: String, Decodable, Sendable { case accepted, pending, declined, blocked }
        public let room: String
        public let peer: String
        public let status: Status
        public let acceptsRequests: Bool
    }

    public enum ContactChange: Sendable {
        case decide(accept: Bool)
        case block(Bool)
        case allowRequests(Bool)
    }

    public enum Mutation: Equatable, Sendable {
        case send(text: String, replyTo: String?)
        case edit(id: String, text: String)
        case delete(id: String)
        case react(id: String, emoji: String, present: Bool)
    }

    public enum Failure: Error, Equatable {
        case invalidResponse
        case rejected(String)
        case unavailable
    }

    #if DEBUG
    private struct Reply: Decodable {
        let version: Int
        let data: Snapshot?
        let error: String?
    }

    private struct Request: Encodable {
        let command: String
        var room: String?
        var id: String?
        var text: String?
        var nonce: String?
        var replyTo: String?
        var offline: Bool?
        var emoji: String?
        var present: Bool?
        var query: String?
        var revision: UInt32?
        var change: PreferenceChange?
        var name: String?
        var accept: Bool?
        var blocked: Bool?
        var allowed: Bool?
    }
    #endif

    public enum PreferenceChange: Encodable, Sendable {
        case draft(String?)
        case archive(Bool)
        case pin(Bool)
        case markUnread(Bool)
        case markRead(id: String)

        enum CodingKeys: String, CodingKey { case kind, text, archived, pinned, markedUnread, id }

        public func encode(to encoder: Encoder) throws {
            var container = encoder.container(keyedBy: CodingKeys.self)
            switch self {
            case let .draft(text):
                try container.encode("draft", forKey: .kind)
                try container.encode(text, forKey: .text)
            case let .archive(archived):
                try container.encode("archive", forKey: .kind)
                try container.encode(archived, forKey: .archived)
            case let .pin(pinned):
                try container.encode("pin", forKey: .kind)
                try container.encode(pinned, forKey: .pinned)
            case let .markUnread(marked):
                try container.encode("mark_unread", forKey: .kind)
                try container.encode(marked, forKey: .markedUnread)
            case let .markRead(id):
                try container.encode("mark_read", forKey: .kind)
                try container.encode(id, forKey: .id)
            }
        }
    }

    public nonisolated static func nonce() throws -> String {
        var random = [UInt8](repeating: 0, count: 32)
        let status = random.withUnsafeMutableBytes { bytes in
            SecRandomCopyBytes(kSecRandomDefault, bytes.count, bytes.baseAddress!)
        }
        guard status == errSecSuccess else { throw Failure.unavailable }
        return random.map { String(format: "%02x", $0) }.joined()
    }

    #if DEBUG
    private let library: IskraXLibrary
    private var handle: UInt64 = 0

    public init() throws {
        library = try IskraXLibrary(scope: "native")
    }

    public func open(probeID: UUID? = nil) throws {
        guard handle == 0 else { return }
        let directory = probeID.map { "Iskra-X-Native-Lab-\($0.uuidString)" } ?? "Iskra-X-Native-Lab"
        let keychain = Keychain(service: "wtf.iskra.x.native-lab")
        handle = try library.openStore(directory: directory, filename: "conversations.sqlite3",
                                       keychain: keychain, keyName: probeID?.uuidString ?? "storage-v1")
    }

    public func close() {
        guard handle != 0 else { return }
        library.close(handle)
        handle = 0
    }

    public func removeProbeData(_ id: UUID) throws {
        guard handle == 0 else { throw Failure.unavailable }
        try Keychain(service: "wtf.iskra.x.native-lab").removeItem(for: id.uuidString)
        let folder = URL.applicationSupportDirectory.appending(component: "Iskra-X-Native-Lab-\(id.uuidString)",
                                                               directoryHint: .isDirectory)
        if FileManager.default.fileExists(atPath: folder.path) {
            try FileManager.default.removeItem(at: folder)
        }
    }

    public func list() throws -> Snapshot {
        try request(.init(command: "list"))
    }

    public func timeline(room: String) throws -> Snapshot {
        try request(.init(command: "timeline", room: room))
    }

    public func search(_ query: String) throws -> [Snapshot.SearchHit] {
        let snapshot = try request(.init(command: "search", query: query))
        guard let matches = snapshot.matches else { throw Failure.invalidResponse }
        return matches
    }

    public func organization(change: OrganizationChange? = nil) throws -> Organization {
        let command: Request = switch change {
        case let .createFolder(id, name):
            .init(command: "create_folder", id: id, name: name)
        case let .deleteFolder(id):
            .init(command: "delete_folder", id: id)
        case let .setFolderRoom(id, room, present):
            .init(command: "set_folder_room", room: room, id: id, present: present)
        case let .setFavorite(room, id, present):
            .init(command: "set_favorite", room: room, id: id, present: present)
        case nil:
            .init(command: "organization")
        }
        guard let result = try request(command).organization else { throw Failure.invalidResponse }
        return result
    }

    public func contact(room: String, change: ContactChange? = nil) throws -> Contact {
        let command: Request = switch change {
        case let .decide(accept): .init(command: "decide_request", room: room, accept: accept)
        case let .block(blocked): .init(command: "block_peer", room: room, blocked: blocked)
        case let .allowRequests(allowed): .init(command: "set_requests_allowed", room: room, allowed: allowed)
        case nil: .init(command: "request_state", room: room)
        }
        guard let contact = try request(command).contact, contact.room == room, contact.peer.utf8.count == 64,
              contact.peer.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }) else {
            throw Failure.invalidResponse
        }
        return contact
    }

    public func roomPreferences(room: String) throws -> RoomPreferences {
        try preferencesResponse(.init(command: "room_preferences", room: room), room: room)
    }

    public func updateRoomPreferences(room: String, revision: UInt32, change: PreferenceChange) throws -> RoomPreferences {
        try preferencesResponse(.init(command: "update_room_preferences", room: room, revision: revision,
                                      change: change), room: room)
    }

    private func preferencesResponse(_ command: Request, room: String) throws -> RoomPreferences {
        let snapshot = try request(command)
        guard let state = snapshot.preferences?.state, state.room == room else { throw Failure.invalidResponse }
        return state
    }

    public func refresh(room: String) throws -> Snapshot {
        try request(.init(command: "refresh", room: room))
    }

    public func setOffline(_ offline: Bool) throws -> Snapshot {
        try request(.init(command: "set_offline", offline: offline))
    }

    @discardableResult
    public func mutate(_ operation: Mutation, room: String, nonce: String) throws -> Snapshot {
        let command: Request = switch operation {
        case let .send(text, replyTo):
            .init(command: "send", room: room, text: text, nonce: nonce, replyTo: replyTo)
        case let .edit(id, text):
            .init(command: "edit", room: room, id: id, text: text, nonce: nonce)
        case let .delete(id):
            .init(command: "delete", room: room, id: id, nonce: nonce)
        case let .react(id, emoji, present):
            .init(command: "react", room: room, id: id, nonce: nonce, emoji: emoji, present: present)
        }
        return try request(command)
    }

    @discardableResult
    public func retry(room: String, id: String) throws -> Snapshot {
        try request(.init(command: "retry", room: room, id: id))
    }

    private func request(_ command: Request) throws -> Snapshot {
        try Task.checkCancellation()
        guard handle != 0 else { throw Failure.unavailable }
        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        var body = try encoder.encode(command)
        defer { body.resetBytes(in: 0..<body.count) }
        let output = body.withUnsafeBytes { bytes in
            library.request(handle, bytes.bindMemory(to: UInt8.self).baseAddress, bytes.count)
        }
        guard let output else { throw Failure.invalidResponse }
        defer { library.free(output) }
        var data = Data(bytes: output, count: strlen(output))
        defer { data.resetBytes(in: 0..<data.count) }
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        let reply = try decoder.decode(Reply.self, from: data)
        guard reply.version == 1 else { throw Failure.invalidResponse }
        if let error = reply.error { throw Failure.rejected(error) }
        guard let snapshot = reply.data else { throw Failure.invalidResponse }
        return snapshot
    }

    deinit { if handle != 0 { library.close(handle) } }
    #endif
}
#endif
