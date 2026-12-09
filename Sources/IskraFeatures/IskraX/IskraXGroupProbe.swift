#if DEBUG
import Foundation
#if !ISKRA_X_STANDALONE
import IskraCore
#endif

@MainActor
public enum IskraXGroupProbe {
    public nonisolated static var wasRequested: Bool {
        CommandLine.arguments.contains("--probe-iskra-x-groups")
    }

    public nonisolated static func runAndExit() -> Never {
        Task { @MainActor in
            do {
                let verifyDelivery = CommandLine.arguments.contains("--verify-native-group-delivery")
                let verifyActions = CommandLine.arguments.contains("--verify-native-group-actions")
                let verifyDrafts = CommandLine.arguments.contains("--verify-native-group-drafts")
                let verifyRoster = CommandLine.arguments.contains("--verify-native-group-roster")
                let verifyOrganization = CommandLine.arguments.contains("--verify-native-group-organization")
                let verifyDirectPolicy = CommandLine.arguments.contains("--verify-native-direct-policy")
                let verifySearch = CommandLine.arguments.contains("--verify-native-group-search")
                try await run(verifyDelivery: verifyDelivery, verifyActions: verifyActions, verifyDrafts: verifyDrafts,
                              verifyRoster: verifyRoster, verifyOrganization: verifyOrganization,
                              verifyDirectPolicy: verifyDirectPolicy, verifySearch: verifySearch)
                FileHandle.standardOutput.write(Data("Iskra X native groups: queued text, reopen and group database erasure verified\n".utf8))
                if verifyDelivery {
                    FileHandle.standardOutput.write(Data("Iskra X native groups: missing relay kept queued text unchanged\n".utf8))
                }
                if verifyActions {
                    FileHandle.standardOutput.write(Data("Iskra X native groups: queued edit, emoji, delete, replay and reopen verified\n".utf8))
                }
                if verifyDrafts {
                    FileHandle.standardOutput.write(Data("Iskra X native groups: newest draft, private settings group, reopen and clear verified\n".utf8))
                }
                if verifyRoster {
                    FileHandle.standardOutput.write(Data("Iskra X native groups: verified roster, local ownership and rekey verified\n".utf8))
                }
                if verifyOrganization {
                    FileHandle.standardOutput.write(Data("Iskra X native groups: archive, ordered pins, unread, folders and verified saved/read references persisted\n".utf8))
                }
                if verifyDirectPolicy {
                    FileHandle.standardOutput.write(Data("Iskra X native direct: unverified peer refused; group receipt and block refused\n".utf8))
                }
                if verifySearch {
                    FileHandle.standardOutput.write(Data("Iskra X native groups: local search survived reopen, edit and deletion\n".utf8))
                }
                if CommandLine.arguments.contains("--verify-emergency-pin") {
                    try await IskraXAccountsWire.probeEmergency()
                    FileHandle.standardOutput.write(Data("Iskra X emergency PIN: files and keys erased, new account setup verified\n".utf8))
                }
                exit(0)
            } catch {
                FileHandle.standardOutput.write(Data("Iskra X native groups: verification failed\n".utf8))
                exit(1)
            }
        }
        Task.detached {
            try? await Task.sleep(for: .seconds(90))
            FileHandle.standardOutput.write(Data("Iskra X native groups: verification timed out\n".utf8))
            exit(2)
        }
        dispatchMain()
    }

    private static func run(verifyDelivery: Bool, verifyActions: Bool, verifyDrafts: Bool, verifyRoster: Bool,
                            verifyOrganization: Bool, verifyDirectPolicy: Bool, verifySearch: Bool) async throws {
        typealias Wire = IskraXGroupWire
        let client = try IskraXAccountClient()
        let probeID = UUID()
        let folder = FileManager.default.temporaryDirectory.appending(component: "Iskra-X-Groups-\(probeID)")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false,
                                                 attributes: [.posixPermissions: 0o700])
        defer { try? FileManager.default.removeItem(at: folder) }
        do {
            try await client.open(probeID: probeID)
            _ = try await IskraXClassicProbe.activate(client, kit: folder.appending(component: "recovery.iskra"),
                                                     name: "Native group probe")
            try await client.openGroupWorkspace()
            let initial = try await Wire.send(.init(command: "list"), via: client)
            guard initial.capabilities?.contains("native_groups") == true, initial.rooms?.isEmpty == true else {
                throw Wire.Failure.invalid
            }
            let name = "Synthetic native group"
            let created = try await Wire.send(.init(command: "create", name: name), via: client)
            guard let room = created.room, room.name == name, room.profile == .native,
                  room.status == .active, room.memberCount == 1, created.rooms?.contains(room) == true else {
                throw Wire.Failure.invalid
            }
            let text = "A synthetic queued native group message"
            let sent = try await Wire.send(.init(command: "send", room: room.id, nonce: IskraXNativeConversationClient.nonce(),
                                                 text: text), via: client)
            guard let line = sent.messages?.first(where: { $0.outgoing && $0.text == text }),
                  line.status == .queued, line.timestampMs != nil else { throw Wire.Failure.invalid }
            if verifyDirectPolicy {
                guard initial.capabilities?.contains("native_direct") == true, room.direct == nil else { throw Wire.Failure.invalid }
                try await checkDirectPolicy(group: room, message: line.id, via: client)
            }
            if verifyDelivery {
                guard initial.capabilities?.contains("group_delivery") == true else { throw Wire.Failure.invalid }
                let attempt = try await Wire.send(.init(command: "sync", room: room.id), via: client)
                guard attempt.room == room, let report = attempt.sync,
                      report.status == .routeRequired, report.published == 0, report.received == 0,
                      report.queued == 1,
                      attempt.messages?.contains(where: { $0.id == line.id && $0.status == .queued }) == true else {
                    throw Wire.Failure.invalid
                }
            }
            await client.close()
            try await client.open(probeID: probeID)
            try await client.openGroupWorkspace()
            let reopened = try await IskraXGroupPresentation.read(room: room.id, via: client)
            guard reopened.room == room, reopened.canCompose, reopened.queuedCount == 1,
                  reopened.lines.contains(where: { $0.id == line.id && $0.text == text && $0.status == .queued }) else {
                throw Wire.Failure.invalid
            }
            if verifyActions {
                guard reopened.canChangeMessages else { throw Wire.Failure.invalid }
                try await checkActions(on: line, in: room, via: client, probeID: probeID)
            }
            if verifyDrafts { try await checkDrafts(in: room, via: client, probeID: probeID) }
            if verifyRoster { try await checkRoster(via: client) }
            if verifyOrganization { try await checkOrganization(in: room, via: client, probeID: probeID) }
            if verifySearch { try await checkSearch(via: client, probeID: probeID) }
            let draft = "Synthetic draft to erase"
            let saved = try await Wire.send(.init(command: "set_draft", room: room.id,
                                                  nonce: IskraXNativeConversationClient.nonce(), text: draft), via: client)
            guard saved.draft == draft else { throw Wire.Failure.invalid }
            let before = try await client.erasureProbeState(probeID)
            guard let accounts = before.locations.first, before.hasKey else { throw Wire.Failure.invalid }
            let databases = accounts.appending(component: "native-groups")
            let files = try FileManager.default.contentsOfDirectory(at: databases, includingPropertiesForKeys: nil)
            guard files.contains(where: { $0.pathExtension == "sqlite3" }) else { throw Wire.Failure.invalid }
            try await client.emergencyLock()
            let after = try await client.erasureProbeState(probeID)
            guard !after.hasKey, !FileManager.default.fileExists(atPath: accounts.path) else {
                throw Wire.Failure.invalid
            }
            do {
                _ = try await Wire.send(.init(command: "list"), via: client)
                throw Wire.Failure.invalid
            } catch IskraXFixtureClient.Failure.storage {}
            await client.close()
            try await client.removeProbeData(probeID)
        } catch {
            await client.close()
            try? await client.removeProbeData(probeID)
            throw error
        }
    }

    private static func checkSearch(via client: IskraXAccountClient, probeID: UUID) async throws {
        typealias Wire = IskraXGroupWire
        let list = try await Wire.send(.init(command: "list"), via: client)
        guard list.capabilities?.contains("group_search") == true else { throw Wire.Failure.invalid }
        let created = try await Wire.send(.init(command: "create", name: "Synthetic search group"), via: client)
        guard let room = created.room else { throw Wire.Failure.invalid }
        let original = "Searchable synthetic achillea"
        let sent = try await Wire.send(.init(command: "send", room: room.id, nonce: IskraXNativeConversationClient.nonce(),
                                             text: original), via: client)
        guard let message = sent.messages?.first(where: { $0.text == original }) else { throw Wire.Failure.invalid }
        await client.close()
        try await client.open(probeID: probeID)
        try await client.openGroupWorkspace()
        let found = try await Wire.send(.init(command: "search", query: "achill"), via: client)
        guard let hits = found.hits, hits.count == 1, let hit = hits.first,
              hit.room == room.id, hit.message == message.id, hit.text == original else { throw Wire.Failure.invalid }

        let edited = "Searchable synthetic magnolia"
        _ = try await Wire.send(.init(command: "change_message", room: room.id, nonce: IskraXNativeConversationClient.nonce(),
                                       eventId: message.id, change: .edit(edited)), via: client)
        let originalHits = try await Wire.send(.init(command: "search", query: "achill"), via: client)
        let editedHits = try await Wire.send(.init(command: "search", query: "magnol"), via: client)
        guard originalHits.hits?.isEmpty == true, editedHits.hits?.map(\.message) == [message.id] else {
            throw Wire.Failure.invalid
        }
        _ = try await Wire.send(.init(command: "change_message", room: room.id, nonce: IskraXNativeConversationClient.nonce(),
                                       eventId: message.id, change: .delete), via: client)
        let deletedHits = try await Wire.send(.init(command: "search", query: "magnol"), via: client)
        guard deletedHits.hits?.isEmpty == true else { throw Wire.Failure.invalid }
    }

    private static func checkDirectPolicy(group: IskraXGroupWire.Room, message: String, via client: IskraXAccountClient) async throws {
        typealias Wire = IskraXGroupWire
        let attempts: [Wire.Request] = [
            .init(command: "create_direct", name: "Unknown synthetic peer", account: String(repeating: "d", count: 64)),
            .init(command: "send_read_receipt", room: group.id, nonce: try IskraXNativeConversationClient.nonce(), eventId: message),
            .init(command: "block_direct_contact", room: group.id, blocked: true),
        ]
        for request in attempts {
            do {
                _ = try await Wire.send(request, via: client)
                throw Wire.Failure.invalid
            } catch Wire.Failure.rejected {}
        }
        let after = try await IskraXGroupPresentation.read(room: group.id, via: client)
        guard after.room == group, after.canCompose, after.lines.contains(where: { $0.id == message && $0.status == .queued }) else {
            throw Wire.Failure.invalid
        }
    }

    private static func checkOrganization(in room: IskraXGroupWire.Room, via client: IskraXAccountClient, probeID: UUID) async throws {
        typealias Wire = IskraXGroupWire
        let organization = IskraXGroupOrganization(account: client)
        await organization.refresh()
        guard organization.settings != nil, !organization.failed else { throw Wire.Failure.invalid }
        if !organization.shared {
            let created = try await Wire.send(.init(command: "create", name: "Synthetic organization settings"), via: client)
            guard let dedicated = created.room else { throw Wire.Failure.invalid }
            let enabled = try await Wire.send(.init(command: "enable_settings_sync", room: dedicated.id), via: client)
            guard enabled.settingsRoom == dedicated.id else { throw Wire.Failure.invalid }
            await organization.refresh()
        }
        guard organization.shared else { throw Wire.Failure.invalid }
        let created = try await Wire.send(.init(command: "create", name: "Second synthetic organization group"), via: client)
        guard let second = created.room else { throw Wire.Failure.invalid }
        let text = "Authenticated synthetic favorite"
        let sent = try await Wire.send(.init(command: "send", room: room.id, nonce: IskraXNativeConversationClient.nonce(), text: text),
                                       via: client)
        guard let line = sent.messages?.first(where: { $0.text == text && $0.outgoing }) else { throw Wire.Failure.invalid }
        let folder = try IskraXNativeConversationClient.nonce()
        let operations: [IskraXGroupOrganization.Change] = [
            .pin(room: room.id, pinned: true), .pin(room: second.id, pinned: true),
            .archive(room: second.id, archived: true), .manualUnread(room: room.id, unread: true),
            .readAnchor(room: room.id, message: line.id), .favorite(room: room.id, message: line.id, present: true),
            .folder(id: folder, name: "Synthetic folder"), .folderRoom(folder: folder, room: room.id, present: true),
        ]
        for operation in operations { await organization.apply(operation) }
        guard !organization.failed, let settings = organization.settings,
              settings.pinnedRooms == [second.id, room.id], settings.unreadRooms == [room.id],
              settings.visibleRooms([room, second], archived: true, folder: nil) == [second],
              settings.visibleRooms([second, room], archived: false, folder: folder) == [room],
              settings.favorites.first?.text == text,
              settings.readAnchor(in: room.id, messages: [line]) == line.id,
              settings.readAnchor(in: room.id, messages: []) == nil else { throw Wire.Failure.invalid }
        do {
            let invalid = Wire.Request(command: "change_group_organization", nonce: try IskraXNativeConversationClient.nonce(),
                                       organizationChange: .favorite(room: second.id, message: line.id, present: true))
            _ = try await Wire.send(invalid, via: client)
            throw Wire.Failure.invalid
        } catch Wire.Failure.rejected {}
        await client.close()
        try await client.open(probeID: probeID)
        try await client.openGroupWorkspace()
        await organization.refresh()
        guard !organization.failed, organization.settings?.favorites == settings.favorites,
              organization.settings?.readAnchors == settings.readAnchors, organization.settings?.folders == settings.folders,
              organization.settings?.archivedRooms == settings.archivedRooms, organization.settings?.pinnedRooms == settings.pinnedRooms,
              organization.settings?.unreadRooms == settings.unreadRooms else { throw Wire.Failure.invalid }
        let deleted = Wire.Request(command: "change_message", room: room.id, nonce: try IskraXNativeConversationClient.nonce(),
                                   eventId: line.id, change: .delete)
        _ = try await Wire.send(deleted, via: client)
        await organization.refresh()
        guard organization.settings?.favorites.isEmpty == true, organization.settings?.readAnchors.isEmpty == true else {
            throw Wire.Failure.invalid
        }
        await organization.apply(.folder(id: folder, name: nil))
        await organization.apply(.manualUnread(room: room.id, unread: false))
        guard !organization.failed, organization.settings?.folders.isEmpty == true,
              organization.settings?.unreadRooms.isEmpty == true else { throw Wire.Failure.invalid }
    }

    private static func checkRoster(via client: IskraXAccountClient) async throws {
        typealias Wire = IskraXGroupWire
        let added = try await Wire.send(.init(command: "create", name: "Synthetic roster group"), via: client)
        guard let room = added.room else { throw Wire.Failure.invalid }
        let request = Wire.Request(command: "group_members", room: room.id)
        let before = try await Wire.Roster(Wire.send(request, via: client))
        guard before.members.count == 1, let actor = before.members.first, actor.local, actor.owner,
              !before.mayRemove(actor) else { throw Wire.Failure.invalid }
        let rekey = try await Wire.send(.init(command: "rekey_group", room: room.id), via: client)
        guard rekey.room?.id == room.id, rekey.room?.epoch == room.epoch + 1,
              rekey.room?.status == .active, rekey.sync?.status == .synchronized else { throw Wire.Failure.invalid }
        let after = try await Wire.Roster(Wire.send(request, via: client))
        guard after.members == before.members else { throw Wire.Failure.invalid }
    }

    private static func checkDrafts(in room: IskraXGroupWire.Room, via client: IskraXAccountClient, probeID: UUID) async throws {
        typealias Wire = IskraXGroupWire
        let drafts = IskraXGroupDrafts(account: client)
        try await drafts.restore(room.id)
        drafts.change("First draft", in: room.id)
        drafts.change("Newest draft", in: room.id)
        guard await drafts.flush(room.id) else { throw Wire.Failure.invalid }
        let local = try await Wire.send(.init(command: "get_draft", room: room.id), via: client)
        guard local.draft == "Newest draft", local.shared == false else { throw Wire.Failure.invalid }
        let settings = try await Wire.send(.init(command: "create", name: "Synthetic settings group"), via: client)
        guard let settingsRoom = settings.room else { throw Wire.Failure.invalid }
        let enabled = try await Wire.send(.init(command: "enable_settings_sync", room: settingsRoom.id), via: client)
        guard enabled.settingsRoom == settingsRoom.id else { throw Wire.Failure.invalid }
        let rooms = try await Wire.send(.init(command: "list"), via: client)
        guard rooms.rooms?.map(\.id) == [room.id] else { throw Wire.Failure.invalid }
        drafts.change("Shared draft", in: room.id)
        guard await drafts.flush(room.id) else { throw Wire.Failure.invalid }
        await client.close()
        try await client.open(probeID: probeID)
        try await client.openGroupWorkspace()
        let reopened = try await Wire.send(.init(command: "get_draft", room: room.id), via: client)
        guard reopened.shared == true, reopened.draft == "Shared draft" else { throw Wire.Failure.invalid }
        let sync = try await Wire.send(.init(command: "sync_settings"), via: client)
        guard sync.settingsSync == .init(status: .routeRequired, published: 0, received: 0) else { throw Wire.Failure.invalid }
        drafts.change("", in: room.id)
        guard await drafts.flush(room.id) else { throw Wire.Failure.invalid }
        let cleared = try await Wire.send(.init(command: "get_draft", room: room.id), via: client)
        guard cleared.shared == true, cleared.draft == nil else { throw Wire.Failure.invalid }
    }

    private static func checkActions(on line: IskraXGroupWire.Line, in room: IskraXGroupWire.Room,
                                     via client: IskraXAccountClient, probeID: UUID) async throws {
        typealias Wire = IskraXGroupWire
        func check(_ change: Wire.MessageChange, repetitions: Int = 1) async throws {
            let request = Wire.Request(command: "change_message", room: room.id, nonce: try IskraXNativeConversationClient.nonce(),
                                       eventId: line.id, change: change)
            for _ in 0..<repetitions {
                let result = try await Wire.send(request, via: client)
                guard let changed = result.messages?.first(where: { $0.id == line.id }),
                      changed.timestampMs == line.timestampMs, change.isApplied(to: changed) else { throw Wire.Failure.invalid }
            }
        }
        try await check(.edit("Edited with a second\nline"), repetitions: 2)
        try await check(.reaction(emoji: "👩🏽‍🚀", present: true))
        try await check(.reaction(emoji: "👩🏽‍🚀", present: false))
        try await check(.delete, repetitions: 2)
        await client.close()
        try await client.open(probeID: probeID)
        try await client.openGroupWorkspace()
        let reopened = try await IskraXGroupPresentation.read(room: room.id, via: client)
        guard let deleted = reopened.lines.first(where: { $0.id == line.id }), deleted.deleted,
              deleted.text == nil, deleted.reactions.isEmpty, deleted.timestampMs == line.timestampMs else {
            throw Wire.Failure.invalid
        }
    }
}
#endif
