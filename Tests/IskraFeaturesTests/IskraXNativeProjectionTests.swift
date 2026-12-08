#if DEBUG
import Foundation
import Testing
import IskraCore
@testable import IskraFeatures

struct IskraXNativeProjectionTests {
    private typealias Line = IskraXNativeConversationClient.Snapshot.Line

    private func decode<T: Decodable>(_ type: T.Type, _ json: String) throws -> T {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        return try decoder.decode(type, from: Data(json.utf8))
    }

    private func messageJSON(outgoing: Bool, status: String, deleted: Bool = false) -> String {
        """
        {"id":"message","text":"fixture body","outgoing":\(outgoing),"status":"\(status)",
        "edited":true,"deleted":\(deleted),"reply_to":"original",
        "reactions":[{"emoji":"👍","count":1,"selected":true}],"timestamp_ms":1234000,
        "sender_id":"fixture-author","sender_name":"Fixture author"}
        """
    }

    private func line(outgoing: Bool, status: String, deleted: Bool = false) throws -> Line {
        try decode(Line.self, messageJSON(outgoing: outgoing, status: status, deleted: deleted))
    }

    @Test("The native UI only shows delivery marks for its own messages")
    func deliveryProjection() throws {
        let delivery: [(String, DeliveryStatus)] = [
            ("queued", .sending), ("sent", .sent), ("read", .read), ("failed", .failed(.server))
        ]
        for (status, expected) in delivery {
            let row = IskraXNativeProjection.message(try line(outgoing: true, status: status), quoted: nil)
            #expect(row.delivery == expected)
            #expect(row.carriesReadMark == (status == "read"))
        }
        let received = IskraXNativeProjection.message(try line(outgoing: false, status: "read"), quoted: nil)
        #expect(received.delivery == nil)
        #expect(!received.carriesReadMark)
        #expect(received.senderID == "fixture-author")
        #expect(received.timestamp == Date(timeIntervalSince1970: 1234))
        #expect(received.replyTo?.eventID == "original")
        #expect(received.replyTo?.senderID == nil)
        #expect(received.reactions.first?.isMine == true)
    }

    @Test("A tombstone never displays older plaintext, reactions, or delivery marks")
    func tombstoneProjection() throws {
        let row = IskraXNativeProjection.message(try line(outgoing: true, status: "read", deleted: true), quoted: nil)
        #expect(row.kind == .deleted)
        #expect(row.reactions.isEmpty)
        #expect(row.replyTo == nil)
        #expect(!row.isEdited)
        #expect(row.delivery == nil)
        #expect(!row.carriesReadMark)
    }

    @Test("Room list previews use the nested native projection and suppress deleted content")
    func roomSummaryProjection() throws {
        typealias Room = IskraXNativeConversationClient.Snapshot.Room
        let last = messageJSON(outgoing: true, status: "read")
        let room = try decode(Room.self, """
        {"id":"room","name":"Synthetic chat","profile":"native","last_message":\(last)}
        """)
        let preview = IskraXNativeProjection.summary(room, draft: "Draft")
        #expect(preview.lastMessage == "fixture body")
        #expect(preview.lastMessageMark == .read)
        #expect(preview.lastActivity == Date(timeIntervalSince1970: 1234))
        #expect(preview.draft == "Draft")

        let deleted = messageJSON(outgoing: true, status: "read", deleted: true)
        let empty = try decode(Room.self, """
        {"id":"room","name":"Synthetic chat","profile":"native","last_message":\(deleted)}
        """)
        let tombstone = IskraXNativeProjection.summary(empty, draft: "")
        #expect(tombstone.draft == nil)
        #expect(tombstone.lastMessage == String(localized: CoreStrings.Preview.deleted))
        #expect(tombstone.lastMessageMark == nil)
    }
}
#endif
