#if DEBUG
import Foundation
import Testing
@testable import IskraFeatures

struct IskraXGroupWireTests {
    @Test("Shared contents omit deleted items, distinguish files from media, and keep only web links")
    func roomContentTabs() throws {
        let response = Data("""
        {"version":1,"data":{"messages":[
          {"id":"a","text":"https://example.org/a https://example.org/a","sender_id":"p","outgoing":false,"edited":false,"deleted":false,"reactions":[]},
          {"id":"b","attachment":{"filename":"map.pdf","bytes":42},"sender_id":"p","outgoing":false,"edited":false,"deleted":false,"reactions":[]},
          {"id":"c","attachment":{"filename":"voice.m4a","bytes":42},"sender_id":"p","outgoing":false,"edited":false,"deleted":false,"reactions":[]},
          {"id":"d","attachment":{"filename":"photo.jpg","bytes":42},"sender_id":"p","outgoing":false,"edited":false,"deleted":false,"reactions":[]},
          {"id":"e","text":"https://example.org/private","sender_id":"p","outgoing":false,"edited":false,"deleted":true,"reactions":[]},
          {"id":"f","attachment":{"filename":"face.png","bytes":42,"sticker":true},"sender_id":"p","outgoing":false,"edited":false,"deleted":false,"reactions":[]}]}}
        """.utf8)
        let lines = try #require(IskraXGroupWire.decode(response).messages)
        let contents = IskraXRoomContents(lines: lines, showsFiles: true)
        #expect(contents.tabs(includesMembers: true) == [.members, .media, .voice, .files, .links])
        #expect(contents.files[.files]?.map(\.id) == ["b"])
        #expect(contents.files[.media]?.map(\.id) == ["d"])
        #expect(contents.links.map(\.url.absoluteString) == ["https://example.org/a"])
        #expect(IskraXRoomContents(lines: lines, showsFiles: false).tabs(includesMembers: false) == [.links])
    }

    @Test("Room search finds hidden thread replies, scopes a thread and skips deleted text")
    func roomSearch() throws {
        let response = Data("""
        {"version":1,"data":{"messages":[
          {"id":"a","text":"Café","sender_id":"p","outgoing":false,"edited":false,"deleted":false,"reactions":[]},
          {"id":"b","text":"CAFÉ","thread_root":"a","sender_id":"p","outgoing":false,"edited":false,"deleted":false,"reactions":[]},
          {"id":"c","text":"cafe","sender_id":"p","outgoing":false,"edited":false,"deleted":true,"reactions":[]},
          {"id":"d","attachment":{"filename":"cafe.jpg","bytes":42},"sender_id":"p","outgoing":false,"edited":false,"deleted":false,"reactions":[]}]}}
        """.utf8)
        let lines = try #require(IskraXGroupWire.decode(response).messages)
        #expect(IskraXGroupWire.searchResults(in: lines, thread: nil, term: "cafe").map(\.id) == ["d", "b", "a"])
        #expect(IskraXGroupWire.searchResults(in: lines, thread: "a", term: "cafe").map(\.id) == ["b", "a"])
        #expect(IskraXGroupWire.searchResults(in: lines, thread: nil, term: "").isEmpty)
    }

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

    @Test("Direct chat requires a verified peer and read receipt permission without changing group composition")
    func directPolicy() throws {
        typealias Wire = IskraXGroupWire
        let payload = Data("""
        {"version":1,"data":{"rooms":[
          {"id":"a","name":"Group","profile":"native","epoch":1,"status":"active","member_count":2},
          {"id":"b","name":"Pending direct","profile":"native","epoch":0,"status":"active","member_count":1,
           "direct":{"peer":"peer","receipts":false,"blocked":false,"peer_member":false}},
          {"id":"c","name":"Blocked direct","profile":"native","epoch":1,"status":"active","member_count":2,
           "direct":{"peer":"peer","receipts":false,"blocked":true,"peer_member":true}},
          {"id":"d","name":"Active direct","profile":"native","epoch":1,"status":"active","member_count":2,
           "direct":{"peer":"peer","receipts":true,"blocked":false,"peer_member":true}},
          {"id":"e","name":"Older bridge","profile":"native","epoch":0,"status":"active","member_count":1,
           "direct":{"peer":"peer","receipts":false,"blocked":false}}],
         "messages":[
          {"id":"1","text":"Peer","sender_id":"peer","timestamp_ms":1000,"outgoing":false,"edited":false,"deleted":false,"reactions":[]},
          {"id":"2","text":"Own","sender_id":"own","timestamp_ms":2000,"outgoing":true,"edited":false,"deleted":false,"reactions":[],"status":"read"},
          {"id":"3","sender_id":"peer","timestamp_ms":3000,"outgoing":false,"edited":false,"deleted":true,"reactions":[]},
          {"id":"4","text":"Another author","sender_id":"another","timestamp_ms":4000,"outgoing":false,"edited":false,"deleted":false,"reactions":[]}]}}
        """.utf8)
        let state = try Wire.decode(payload)
        let lines = try #require(state.messages)
        let rooms = try #require(state.rooms)
        let chats = rooms.map { IskraXGroupPresentation(room: $0, lines: lines, capabilities: ["native_direct"]) }
        #expect(chats.map(\.canCompose) == [true, false, false, true, false])
        #expect(rooms.map(\.needsDirectInvitation) == [false, true, false, false, true])
        #expect(chats.map(\.disclosesRead) == [false, false, false, true, false])
        #expect(lines.map(chats[3].canSendReadReceipt) == [true, false, false, false])
        #expect(chats[3].lastReadReceipt == "2")
        #expect(chats[2].lastReadReceipt == nil)
        #expect(lines[1].message(quoted: nil)?.delivery == .sent)
        let read = lines[1].message(quoted: nil, disclosesRead: true, carriesReadMark: true)
        #expect(read?.delivery == .read && read?.carriesReadMark == true)
    }

    @Test("Direct receipt keeps the target and nonce separate from local read settings")
    func directReceiptRequest() throws {
        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        let receipt = IskraXGroupWire.Request(command: "send_read_receipt", room: "room", nonce: "stable", eventId: "incoming")
        let flags = IskraXGroupWire.Request(command: "set_direct_receipts", room: "room", enabled: false)
        let body = try #require(JSONSerialization.jsonObject(with: encoder.encode(receipt)) as? [String: String])
        let policy = try #require(JSONSerialization.jsonObject(with: encoder.encode(flags)) as? [String: AnyHashable])
        #expect(body == ["command": "send_read_receipt", "room": "room", "nonce": "stable", "event_id": "incoming"])
        #expect(policy == ["command": "set_direct_receipts", "room": "room", "enabled": false])
    }

    @Test("Visible native attachments allow reactions and owner deletion without exposing text receipts or editing")
    func attachmentPolicy() throws {
        typealias Wire = IskraXGroupWire
        let payload = Data("""
        {"version":1,"data":{"room":
          {"id":"a","name":"Direct","profile":"native","epoch":1,"status":"active","member_count":2,
           "direct":{"peer":"peer","receipts":true,"blocked":false,"peer_member":true}},
          "messages":[
          {"id":"1","sender_id":"owner","outgoing":true,"edited":false,"deleted":false,"reactions":[],
           "attachment":{"filename":"own.bin","bytes":100}},
          {"id":"2","sender_id":"peer","outgoing":false,"edited":false,"deleted":false,"reactions":[],
           "attachment":{"filename":"peer.bin","bytes":120}},
          {"id":"3","sender_id":"owner","outgoing":true,"edited":false,"deleted":true,"reactions":[],
           "attachment":{"filename":"stale.bin","bytes":140}}]}}
        """.utf8)
        let data = try Wire.decode(payload)
        let room = try #require(data.room)
        let lines = try #require(data.messages)
        let details = IskraXGroupPresentation(room: room, lines: lines,
                                               capabilities: ["native_attachments", "native_direct", "group_message_actions"])
        let unavailable = IskraXGroupPresentation(room: room, lines: lines)
        let delete = Wire.MessageChange.delete
        let reaction = Wire.MessageChange.reaction(emoji: "👍", present: true)
        let edit = Wire.MessageChange.edit("Replacement")
        #expect(lines.map { details.visibleAttachment(for: $0)?.filename } == ["own.bin", "peer.bin", nil])
        #expect(lines.allSatisfy { unavailable.visibleAttachment(for: $0) == nil })
        #expect(lines.map(details.canEditOrDelete) == [true, false, false])
        #expect(lines.map(details.canReact) == [true, true, false])
        #expect(lines.map(delete.isAuthorized) == [true, false, true])
        #expect(delete.isApplied(to: lines[2]))
        #expect(lines.map(reaction.isAuthorized) == [true, true, false])
        #expect(!lines.contains(where: edit.isAuthorized))
        #expect(!lines.contains(where: details.canSendReadReceipt))
    }
}
#endif
