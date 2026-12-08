#if DEBUG
import Foundation
import Testing
@testable import IskraFeatures

struct IskraXGroupWireTests {
    @Test("Group workspace exposes only its exact native profile")
    func nativeProfile() throws {
        let native = Data("""
        {"version":1,"data":{"rooms":[{"id":"aa","name":"Synthetic group","profile":"native",
        "epoch":1,"status":"active","member_count":1}]}}
        """.utf8)
        let result = try IskraXGroupWire.decode(native)
        #expect(result.rooms?.first?.profile == .native)
        #expect(result.rooms?.first?.memberCount == 1)

        let classic = Data("""
        {"version":1,"data":{"rooms":[{"id":"aa","name":"Other group","profile":"marmot_classic",
        "epoch":1,"status":"active","member_count":1}]}}
        """.utf8)
        #expect(throws: (any Error).self) { try IskraXGroupWire.decode(classic) }
    }

    @Test("Group rows use a recorded timestamp and keep an unsent local message queued")
    func localObservation() throws {
        let data = Data("""
        {"version":1,"data":{"messages":[
        {"id":"a","text":"Queued","timestamp_ms":1234000,"sender_id":"root","sender_name":"Author",
         "outgoing":true,"status":"queued","edited":false,"deleted":false,"reactions":[]},
        {"id":"b","text":"Imported","sender_id":"root","outgoing":false,"status":null,
         "edited":false,"deleted":false,"reactions":[]}]}}
        """.utf8)
        let result = try IskraXGroupWire.decode(data)
        let first = try #require(result.messages?.first?.message(quoted: nil))
        #expect(first.timestamp == Date(timeIntervalSince1970: 1234))
        #expect(first.delivery == .sending)
        #expect(result.messages?.last?.message(quoted: nil) == nil)
    }

    @Test("Group details count only valid outgoing queue entries and gate sending on current membership")
    func groupDetails() throws {
        let payload = Data("""
        {"version":1,"data":{"rooms":[
          {"id":"a","name":"Active group","profile":"native","epoch":3,"status":"active","member_count":2},
          {"id":"b","name":"Removed group","profile":"native","epoch":8,"status":"removed","member_count":2},
          {"id":"c","name":"Conflicted group","profile":"native","epoch":9,"status":"conflict","member_count":2}],
        "messages":[
          {"id":"1","text":"Queued","sender_id":"root","outgoing":true,"status":"queued","edited":false,"deleted":false,"reactions":[]},
          {"id":"2","text":"Sent","sender_id":"root","outgoing":true,"status":"sent","edited":false,"deleted":false,"reactions":[]},
          {"id":"3","sender_id":"root","outgoing":true,"status":"queued","edited":false,"deleted":true,"reactions":[]},
          {"id":"4","text":"Peer","sender_id":"peer","outgoing":false,"status":"queued","edited":false,"deleted":false,"reactions":[]}]}}
        """.utf8)
        let decoded = try IskraXGroupWire.decode(payload)
        let rooms = try #require(decoded.rooms)
        let lines = try #require(decoded.messages)
        let details = rooms.map { IskraXGroupPresentation(room: $0, lines: lines) }
        #expect(details.map(\.canCompose) == [true, false, false])
        #expect(details.map(\.queuedCount) == [1, 1, 1])
        #expect(details.map { $0.room.epoch } == [3, 8, 9])

        #expect(!details[0].canChangeMessages)
        let actionable = rooms.map { IskraXGroupPresentation(room: $0, lines: lines, capabilities: ["group_message_actions"]) }
        #expect(actionable.map(\.canChangeMessages) == [true, false, false])
        #expect(lines.map(actionable[0].canEditOrDelete) == [true, true, false, false])
        #expect(lines.map(actionable[0].canReact) == [true, true, false, true])
    }

    @Test("Group actions encode bounded Unicode reactions and exact wire fields")
    func groupChanges() throws {
        typealias Wire = IskraXGroupWire
        let emoji = "👩🏽‍🚀"
        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        let changes: [(Wire.MessageChange, [String: AnyHashable])] = [
            (.edit("Written\nover two lines"), ["kind": "edit", "text": "Written\nover two lines"]),
            (.reaction(emoji: emoji, present: false), ["kind": "reaction", "emoji": emoji, "present": false]),
            (.delete, ["kind": "delete"]),
        ]
        for (change, expected) in changes {
            let request = Wire.Request(command: "change_message", room: "room", nonce: "stable", eventId: "message", change: change)
            let object = try #require(JSONSerialization.jsonObject(with: encoder.encode(request)) as? [String: Any])
            #expect(Set(object.keys) == ["command", "room", "nonce", "event_id", "change"])
            #expect(object["event_id"] as? String == "message")
            #expect(object["nonce"] as? String == "stable")
            #expect(object["change"] as? [String: AnyHashable] == expected)
        }
        #expect(Wire.MessageChange.acceptsEmoji(emoji))
        #expect(Wire.MessageChange.acceptsEmoji("🇸🇪"))
        #expect(Wire.MessageChange.acceptsEmoji("1️⃣"))
        #expect(!Wire.MessageChange.acceptsEmoji("🇸"))
        #expect(!Wire.MessageChange.acceptsEmoji("1"))
        #expect(!Wire.MessageChange.acceptsEmoji("😀 😀"))
        #expect(!Wire.MessageChange.acceptsEmoji("word"))
    }

    @Test("Remote refresh preserves focused local edits and discards a snapshot older than the local revision")
    @MainActor func focusedDraft() {
        var draft = IskraXGroupDrafts.Draft()
        draft.restore("Initial", readAt: 0)
        #expect(draft.text == "Initial")
        draft.focus(true)
        draft.change("Local text")
        draft.saved(revision: draft.revision)
        draft.restore("Fresh remote text", readAt: draft.revision)
        #expect(draft.text == "Local text")
        draft.focus(false)
        draft.restore("Old snapshot", readAt: 0)
        #expect(draft.text == "Local text")
        draft.restore("Fresh remote text", readAt: draft.revision)
        #expect(draft.text == "Fresh remote text")
    }

    @Test("Group roster binds removal to one verified device and local ownership")
    func groupRoster() throws {
        typealias Wire = IskraXGroupWire
        let account = String(repeating: "a", count: 64)
        let local = String(repeating: "b", count: 64)
        let peer = String(repeating: "c", count: 64)
        func payload(canRemove: Bool) -> Data {
            Data("""
            {"version":1,"data":{"members":[
            {"account":"\(account)","device":"\(local)","local":true,"owner":true},
            {"account":"\(account)","device":"\(peer)","local":false,"owner":true}
            ],"can_remove":\(canRemove)}}
            """.utf8)
        }
        let roster = try Wire.Roster(Wire.decode(payload(canRemove: true)))
        #expect(roster.members.map(\.id) == ["\(account):\(local)", "\(account):\(peer)"])
        #expect(roster.members.map(roster.mayRemove) == [false, true])
        #expect(!roster.mayRemove(.init(account: account, device: account, local: false, owner: true)))
        #expect(throws: (any Error).self) { try Wire.Roster(Wire.decode(payload(canRemove: false))) }
    }
}
#endif
